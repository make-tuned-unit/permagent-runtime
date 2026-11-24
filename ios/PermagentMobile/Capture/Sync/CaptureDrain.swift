// The drain: move captures from the phone to the Mac they belong to.
//
// Rules (owner decisions 2026-11-23):
//  - It runs in the APP only, with the pairing read from the KEYCHAIN. The Share
//    Extension never sends anything and never holds a token.
//  - A capture goes without asking only if it was saved under the current Mac
//    (its `hub_binding` equals the hub's install id). Everything else is held
//    until the owner chooses Send / Keep on phone / Delete.
//  - Syncing never deletes. A synced capture is marked, kept, and shown as "On
//    your Mac"; only the owner deletes.
//  - Failures retry with backoff; a permanent refusal (400/409) stops retrying
//    that capture; the hub refusing the phone (401/403) stops the whole pass.
//
// The network is behind `CaptureTransport` so the rules are tested without one.
// Compiled into the app and the logic tests, never into the Share Extension.

import Combine
import Foundation

enum CaptureSendResult: Equatable, Sendable {
    /// The hub stored it (201) or already had it (200 duplicate).
    case accepted(serverId: String)
    /// The hub refused this capture for good (400/409/413). Do not retry it.
    case rejected(reason: String)
    /// The hub no longer accepts this phone (401/403). Stop; nothing else will work.
    case authRefused
    /// Unreachable, a 5xx, or a hub that does not know the route yet. Retry later.
    case retry(reason: String)
}

protocol CaptureTransport: Sendable {
    func send(_ record: CaptureRecord, to config: HubConfig) async -> CaptureSendResult
}

/// What each HTTP answer to `POST /api/captures` means to the drain. Pure, so it
/// is tested without a network.
enum CaptureSendPolicy {
    static func result(statusCode: Int, body: Data) -> CaptureSendResult {
        struct Accepted: Decodable { struct Capture: Decodable { let id: String }; let capture: Capture }
        struct Failure: Decodable { let message: String? }
        switch statusCode {
        case 200, 201:
            guard let id = (try? JSONDecoder().decode(Accepted.self, from: body))?.capture.id else {
                return .retry(reason: "Your Mac answered in a way this app doesn't understand.")
            }
            return .accepted(serverId: id)
        case 401, 403:
            return .authRefused
        case 400, 409, 413, 422:
            let message = (try? JSONDecoder().decode(Failure.self, from: body))?.message
            return .rejected(reason: message ?? "Your Mac refused this capture (\(statusCode)).")
        case 404:
            // An older hub, or an address that is not a hub: not a refusal of this
            // capture, and not a success. Try again after the Mac is updated.
            return .retry(reason: "Your Mac doesn't support captures yet. Update it.")
        default:
            return .retry(reason: "Your Mac answered \(statusCode).")
        }
    }
}

struct CaptureDrainReport: Equatable, Sendable {
    var sent = 0
    var rejected = 0
    var retrying = 0
    var authRefused = false
    /// There is no readable pairing, so nothing could be sent.
    var noPairing = false
    /// Another pass was already running.
    var busy = false
    /// The sync-state directory exists but could not be listed, so the pass was skipped.
    var stateUnreadable = false
}

@MainActor
final class CaptureDrain: ObservableObject {
    @Published private(set) var isDraining = false
    /// Bumped whenever sync state changes, so views reload.
    @Published private(set) var revision = 0
    /// Held groups as of the last `refresh()`.
    @Published private(set) var held: [HeldGroup] = []
    /// True when the one-time re-pair prompt should be shown now.
    @Published private(set) var promptPending = false
    /// The Mac's name for the prompt, as of the last `refresh()`.
    @Published private(set) var hostName: String?

    var heldCount: Int { held.reduce(0) { $0 + $1.keys.count } }

    private let storeProvider: @Sendable () -> CaptureStore?
    private let pairingProvider: @Sendable () -> KeychainLoad
    private let transport: CaptureTransport
    private let clock: @Sendable () -> Date
    private var retryTask: Task<Void, Never>?
    /// A drain was asked for while one was running (an approval, a foreground): run once
    /// more when the current pass ends, so an approval is never left waiting for the
    /// next foreground.
    private var rerunRequested = false

    init(transport: CaptureTransport,
         store: @escaping @Sendable () -> CaptureStore? = { CaptureStore.appGroup() },
         pairing: @escaping @Sendable () -> KeychainLoad,
         clock: @escaping @Sendable () -> Date = { Date() }) {
        self.transport = transport
        self.storeProvider = store
        self.pairingProvider = pairing
        self.clock = clock
    }

    // ── Reading the world ────────────────────────────────────────────────────

    private struct Snapshot: Sendable {
        let store: CaptureStore
        let config: HubConfig
        let records: [CaptureRecord]
        let states: [UUID: CaptureSyncState]
        let unreadable: Set<UUID>
        /// False when the state directory exists but could not be listed: skip, don't guess.
        let listable: Bool
        let promptedFor: String?
    }

    /// The pairing from the Keychain (never the marker) plus every capture and its
    /// state, read off the main actor.
    private func snapshot() async -> Snapshot? {
        guard case .found(let config) = pairingProvider(), let store = storeProvider() else { return nil }
        let (records, read, promptedFor) = await Task.detached(priority: .userInitiated) {
            let sync = CaptureSyncStore(root: store.root)
            return (store.list(quarantining: false).records, sync.allWithUnreadable(), sync.promptedFor())
        }.value
        return Snapshot(store: store, config: config, records: records, states: read.states,
                        unreadable: read.unreadable, listable: read.listable, promptedFor: promptedFor)
    }

    /// Recompute what is held and whether the one-time prompt is due.
    func refresh() async {
        guard let snap = await snapshot() else {
            held = []; promptPending = false; hostName = nil
            return
        }
        guard snap.listable else { return }
        let current = CurrentHub(config: snap.config)
        let plan = CaptureDrainPlanner.plan(records: snap.records, states: snap.states, current: current,
                                            now: clock(), unreadable: snap.unreadable)
        held = plan.held
        hostName = HubAddress.displayHost(for: snap.config.baseURL)
        promptPending = CaptureDrainPlanner.shouldPrompt(held: plan.held, promptedFor: snap.promptedFor, current: current)
    }

    /// The prompt has been put in front of the owner: never again for this pairing
    /// (the inbox banner takes over), whatever they choose or if they dismiss it.
    func markPrompted() async {
        guard case .found(let config) = pairingProvider(), let store = storeProvider() else { return }
        try? CaptureSyncStore(root: store.root).setPromptedFor(CurrentHub(config: config).target)
        promptPending = false
    }

    // ── The drain ────────────────────────────────────────────────────────────

    /// Fire and forget: launch, foreground, a new pairing, a choice, pull to refresh.
    func requestDrain() {
        Task { _ = await drain() }
    }

    @discardableResult
    func drain() async -> CaptureDrainReport {
        var report = CaptureDrainReport()
        guard !isDraining else { rerunRequested = true; report.busy = true; return report }
        isDraining = true
        defer { isDraining = false }
        guard let snap = await snapshot() else {
            rerunRequested = false
            report.noPairing = true
            await refresh()
            return report
        }
        // The sync state could not be listed: nothing is known about what was tried or
        // approved, so this pass sends nothing and asks nothing.
        guard snap.listable else { rerunRequested = false; report.stateUnreadable = true; return report }

        let sync = CaptureSyncStore(root: snap.store.root)
        let current = CurrentHub(config: snap.config)
        var states = snap.states
        let plan = CaptureDrainPlanner.plan(records: snap.records, states: states, current: current,
                                            now: clock(), unreadable: snap.unreadable)
        let byKey = Dictionary(uniqueKeysWithValues: snap.records.map { ($0.idempotencyKey, $0) })

        for key in plan.eligible {
            guard let record = byKey[key] else { continue }
            var state = states[key] ?? CaptureSyncState()
            let now = clock()
            switch await transport.send(record, to: snap.config) {
            case .accepted(let serverId):
                state.syncedAt = now
                state.syncedToHub = snap.config.hubId ?? current.target
                state.serverId = serverId
                state.attempts = 0; state.lastError = nil; state.nextAttemptAt = nil
                report.sent += 1
            case .rejected(let reason):
                state.rejected = true
                state.lastError = reason
                report.rejected += 1
            case .authRefused:
                report.authRefused = true
            case .retry(let reason):
                state.attempts += 1
                state.lastError = reason
                state.nextAttemptAt = now.addingTimeInterval(CaptureDrainPlanner.backoff(afterAttempts: state.attempts))
                report.retrying += 1
            }
            states[key] = state
            try? sync.write(state, for: key)
            // The hub refusing the phone, or being unreachable, will not improve by
            // trying the next capture; stop and let backoff decide when to return.
            if report.authRefused || report.retrying > 0 { break }
        }
        revision += 1
        await refresh()
        // Asked for again while this pass ran (a Send tapped mid-pass): go once more.
        // The new pass starts after this one returns, so `isDraining` is false by then.
        if rerunRequested, !report.authRefused {
            rerunRequested = false
            requestDrain()
        } else {
            rerunRequested = false
            scheduleRetry(states: states, plan: plan, now: clock())
        }
        return report
    }

    /// One wake-up for the earliest backed-off capture, while the app is running.
    private func scheduleRetry(states: [UUID: CaptureSyncState], plan: CaptureDrainPlan, now: Date) {
        retryTask?.cancel()
        let next = (plan.waiting + plan.eligible)
            .compactMap { states[$0]?.nextAttemptAt }
            .filter { $0 > now }
            .min()
        guard let next else { return }
        let delay = min(max(next.timeIntervalSince(now), 1), 3_600)
        retryTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled else { return }
            _ = await self?.drain()
        }
    }

    // ── The owner's choices ──────────────────────────────────────────────────

    /// Send: the owner approves sending these to the pairing that is current NOW.
    func send(_ keys: [UUID]) async {
        guard case .found(let config) = pairingProvider(), let store = storeProvider() else { return }
        let target = CurrentHub(config: config).target
        let sync = CaptureSyncStore(root: store.root)
        for key in keys {
            var state = sync.read(key)
            guard !state.isSynced else { continue }
            state.approvedTarget = target
            state.localOnly = false
            state.rejected = false
            state.attempts = 0; state.lastError = nil; state.nextAttemptAt = nil
            try? sync.write(state, for: key)
        }
        revision += 1
        await refresh()
        requestDrain()
    }

    /// Keep on phone: sticky. Never sent, never asked about again, not even after
    /// a later re-pair. Reversed only by the owner's manual `send`.
    func keepOnPhone(_ keys: [UUID]) async {
        guard let store = storeProvider() else { return }
        let sync = CaptureSyncStore(root: store.root)
        for key in keys {
            var state = sync.read(key)
            guard !state.isSynced else { continue }
            state.localOnly = true
            state.approvedTarget = nil
            try? sync.write(state, for: key)
        }
        revision += 1
        await refresh()
    }

    /// Delete: exactly these captures and their sync state, nothing else.
    @discardableResult
    func delete(_ keys: [UUID]) async -> Int {
        guard let store = storeProvider() else { return 0 }
        let removed = await Task.detached(priority: .userInitiated) {
            let n = store.delete(keys: keys)
            CaptureSyncStore(root: store.root).remove(keys)
            return n
        }.value
        revision += 1
        await refresh()
        return removed
    }
}
