// Which captures may leave the phone, which must wait for the owner, and how each
// one should read in the inbox. Pure: no I/O, no clock of its own.
//
// The rule (owner decision 2026-11-23, audit "Gate 2"): nothing goes to a Mac
// silently unless the capture was saved under THAT Mac. A capture is bound to the
// hub install id the phone was paired to when the owner tapped Save
// (`hub_binding`). It drains without asking only when that id equals the current
// pairing's install id. Everything else is HELD until the owner chooses.

import Foundation

/// The pairing the app holds right now, read from the KEYCHAIN (never from the
/// App Group marker, which is only a cache the extension reads).
struct CurrentHub: Equatable, Sendable {
    /// The hub's install id; nil when this hub never told us (older hub).
    let hubId: String?
    /// `HubConfig.pairingKey`: changes whenever the pairing changes.
    let target: String

    init(config: HubConfig) {
        hubId = config.hubId
        target = config.pairingKey
    }
    init(hubId: String?, target: String) { self.hubId = hubId; self.target = target }
}

/// Held captures that share a binding, so the owner can act on one group at a time.
struct HeldGroup: Equatable, Identifiable, Sendable {
    /// The hub install id they were saved under; nil = saved while unpaired.
    let binding: String?
    let keys: [UUID]
    var id: String { binding ?? "unbound" }
    var isUnbound: Bool { binding == nil }
}

struct CaptureDrainPlan: Equatable, Sendable {
    /// Oldest first; send these now.
    var eligible: [UUID] = []
    /// Eligible, but backing off after a failed attempt.
    var waiting: [UUID] = []
    var held: [HeldGroup] = []

    var heldCount: Int { held.reduce(0) { $0 + $1.keys.count } }
}

enum CaptureDrainPlanner {
    /// `unreadable`: captures whose sync-state file exists but cannot be read. They are
    /// skipped for this pass (neither sent nor held), because "unknown" must never be
    /// read as "never tried" (that would lose Keep on phone).
    static func plan(records: [CaptureRecord], states: [UUID: CaptureSyncState],
                     current: CurrentHub?, now: Date, unreadable: Set<UUID> = []) -> CaptureDrainPlan {
        var plan = CaptureDrainPlan()
        // Unpaired (or the pairing could not be read): nothing leaves, nothing is "held".
        guard let current else { return plan }
        var groups: [String?: [UUID]] = [:]
        for record in records.sorted(by: { $0.createdAt < $1.createdAt }) {
            let key = record.idempotencyKey
            if unreadable.contains(key) { continue }
            let state = states[key] ?? CaptureSyncState()
            if state.isSynced || state.rejected || state.localOnly { continue }
            if isEligible(record: record, state: state, current: current) {
                if let next = state.nextAttemptAt, next > now { plan.waiting.append(key) } else { plan.eligible.append(key) }
            } else {
                groups[record.hubBinding, default: []].append(key)
            }
        }
        // Bound groups first (stable by binding), the "saved before pairing" group last.
        plan.held = groups
            .sorted { lhs, rhs in
                switch (lhs.key, rhs.key) {
                case (nil, nil): false
                case (nil, _): false
                case (_, nil): true
                case let (l?, r?): l < r
                }
            }
            .map { HeldGroup(binding: $0.key, keys: $0.value) }
        return plan
    }

    /// Saved under this hub (a REAL id on both sides: nil never matches nil), or the
    /// owner approved sending it to this pairing.
    static func isEligible(record: CaptureRecord, state: CaptureSyncState, current: CurrentHub) -> Bool {
        if let hubId = current.hubId, !hubId.isEmpty, record.hubBinding == hubId { return true }
        return state.approvedTarget == current.target
    }

    /// "Try again" on a rejected capture is a send. It goes without asking only when the
    /// capture is eligible for the CURRENT pairing; otherwise (saved for another Mac, or
    /// before this iPhone was paired, and never approved for this pairing) the owner is
    /// asked first, exactly as for a held capture.
    static func retryNeedsConfirmation(record: CaptureRecord, state: CaptureSyncState, current: CurrentHub) -> Bool {
        !isEligible(record: record, state: state, current: current)
    }

    /// Whether to show the one-time prompt now: something is held and the owner
    /// has not yet been asked about THIS pairing. After the prompt is shown (even
    /// if dismissed) the held captures are surfaced by the inbox banner instead.
    static func shouldPrompt(held: [HeldGroup], promptedFor: String?, current: CurrentHub?) -> Bool {
        guard let current, !held.isEmpty else { return false }
        return promptedFor != current.target
    }

    /// 15 s, 30 s, 60 s ... capped at one hour.
    static func backoff(afterAttempts attempts: Int) -> TimeInterval {
        guard attempts > 0 else { return 0 }
        return min(15 * pow(2, Double(min(attempts, 20) - 1)), 3_600)
    }
}

/// How one capture reads in the inbox. Saved -> "On your Mac" is the owner's
/// whole mental model; the rest explain why not yet.
enum CaptureSyncStatus: Equatable, Sendable {
    /// Not paired: it is on the phone and will go when there is a Mac.
    case savedOnPhone
    /// Eligible and not yet tried (or between attempts).
    case sending
    case retrying(error: String?, next: Date?)
    case onYourMac(Date)
    /// Waiting for the owner to choose (Send / Keep on phone / Delete).
    case held
    case localOnly
    case rejected

    static func status(record: CaptureRecord, state: CaptureSyncState, current: CurrentHub?) -> CaptureSyncStatus {
        if let at = state.syncedAt { return .onYourMac(at) }
        if state.rejected { return .rejected }
        if state.localOnly { return .localOnly }
        guard let current else { return .savedOnPhone }
        guard CaptureDrainPlanner.isEligible(record: record, state: state, current: current) else { return .held }
        if state.attempts > 0 { return .retrying(error: state.lastError, next: state.nextAttemptAt) }
        return .sending
    }

    var label: String {
        switch self {
        case .savedOnPhone: "Saved on this iPhone"
        case .sending: "Sending to your Mac"
        case .retrying: "Couldn't reach your Mac, will retry"
        case .onYourMac: "On your Mac"
        case .held: "Waiting for your choice"
        case .localOnly: "On this iPhone only"
        case .rejected: "Your Mac couldn't accept this"
        }
    }

    var isOnMac: Bool { if case .onYourMac = self { true } else { false } }
}
