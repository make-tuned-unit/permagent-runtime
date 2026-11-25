// What the APP knows about each capture after the Share Extension saved it:
// whether it reached the Mac, whether the owner chose to keep it on the phone,
// and how the last attempt went.
//
// The capture file itself stays immutable (the extension wrote it once). This
// bookkeeping lives beside it in `<root>/state/<key>.json` and is written ONLY by
// the app, atomically, so the extension never does a read-modify-write and a
// crash can lose a retry counter but never a capture.
//
// Compiled into the app and the logic tests, never into the Share Extension.

import Foundation

struct CaptureSyncState: Codable, Equatable, Sendable {
    /// Set when the hub acknowledged the capture. A synced capture is never sent
    /// again and is NEVER deleted because it synced (only the owner deletes).
    var syncedAt: Date?
    /// The pairing key / hub id it was sent to.
    var syncedToHub: String?
    /// The hub's own id for the row.
    var serverId: String?
    /// "Keep on phone": sticky. Never sent, never asked about again, not even after
    /// a later re-pair. The only way back is the owner's manual "Send to this Mac".
    var localOnly = false
    /// The pairing (`HubConfig.pairingKey`) the owner approved sending this capture
    /// to. Eligible for the drain only while that pairing is current.
    var approvedTarget: String?
    var attempts = 0
    var lastError: String?
    var nextAttemptAt: Date?
    /// The hub refused this capture for good (invalid or a key collision): no retry.
    var rejected = false

    var isSynced: Bool { syncedAt != nil }

    enum CodingKeys: String, CodingKey {
        case syncedAt = "synced_at", syncedToHub = "synced_to_hub", serverId = "server_id"
        case localOnly = "local_only", approvedTarget = "approved_target"
        case attempts, lastError = "last_error", nextAttemptAt = "next_attempt_at", rejected
    }

    init() {}

    /// Tolerant: every field is optional on disk, so a file from another build, or
    /// with a wrong type in one field, still yields a usable state.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        syncedAt = (try? c.decodeIfPresent(Date.self, forKey: .syncedAt)) ?? nil
        syncedToHub = (try? c.decodeIfPresent(String.self, forKey: .syncedToHub)) ?? nil
        serverId = (try? c.decodeIfPresent(String.self, forKey: .serverId)) ?? nil
        localOnly = (try? c.decodeIfPresent(Bool.self, forKey: .localOnly)) ?? false
        approvedTarget = (try? c.decodeIfPresent(String.self, forKey: .approvedTarget)) ?? nil
        attempts = (try? c.decodeIfPresent(Int.self, forKey: .attempts)) ?? 0
        lastError = (try? c.decodeIfPresent(String.self, forKey: .lastError)) ?? nil
        nextAttemptAt = (try? c.decodeIfPresent(Date.self, forKey: .nextAttemptAt)) ?? nil
        rejected = (try? c.decodeIfPresent(Bool.self, forKey: .rejected)) ?? false
    }
}

/// Reads and writes `state/<key>.json` and the one-line prompt record.
struct CaptureSyncStore: Sendable {
    let root: URL
    private var stateDir: URL { root.appendingPathComponent(CaptureStore.stateDirectoryName, isDirectory: true) }
    private var promptURL: URL { stateDir.appendingPathComponent("_prompt.json") }

    init(root: URL) { self.root = root }

    private func url(_ key: UUID) -> URL { stateDir.appendingPathComponent(key.uuidString + ".json") }

    /// What reading one state file says. A MISSING file is a fresh state ("never
    /// tried"); a file that EXISTS but cannot be read or decoded is `unreadable`, which
    /// is not the same thing: treating it as fresh would lose `local_only` (Keep on
    /// phone) and re-send or re-ask. Same split the capture store makes between a read
    /// error and a decode error.
    enum Read: Equatable { case state(CaptureSyncState), unreadable }

    func readStrict(_ key: UUID) -> Read {
        let file = url(key)
        guard FileManager.default.fileExists(atPath: file.path) else { return .state(CaptureSyncState()) }
        guard let data = try? Data(contentsOf: file),
              let state = try? CaptureStore.decoder.decode(CaptureSyncState.self, from: data) else { return .unreadable }
        return .state(state)
    }

    /// Convenience for the owner's own actions (Send, Keep on phone): they overwrite the
    /// file on purpose, so an unreadable one is simply replaced.
    func read(_ key: UUID) -> CaptureSyncState {
        if case .state(let s) = readStrict(key) { return s }
        return CaptureSyncState()
    }

    func write(_ state: CaptureSyncState, for key: UUID) throws {
        try FileManager.default.createDirectory(
            at: stateDir, withIntermediateDirectories: true,
            attributes: [.protectionKey: CaptureStore.directoryProtection])
        let data = try CaptureStore.encoder.encode(state)
        try data.write(to: url(key), options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }

    /// Every capture's state, plus the keys whose file exists but is unreadable. The
    /// drain skips those for the pass: not sent, not held, not re-asked.
    /// `listable` is false when the state directory EXISTS but cannot be listed: that is
    /// "unknown", not "never tried", so the pass must be skipped (listing nothing would
    /// make every capture look fresh and re-send or re-prompt). A directory that is
    /// simply missing is a normal first run.
    func allWithUnreadable() -> (states: [UUID: CaptureSyncState], unreadable: Set<UUID>, listable: Bool) {
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: stateDir.path) else {
            return ([:], [], !FileManager.default.fileExists(atPath: stateDir.path))
        }
        var states: [UUID: CaptureSyncState] = [:]
        var unreadable: Set<UUID> = []
        for name in names where name.hasSuffix(".json") {
            guard let key = UUID(uuidString: String(name.dropLast(5))) else { continue }
            switch readStrict(key) {
            case .state(let s): states[key] = s
            case .unreadable: unreadable.insert(key)
            }
        }
        return (states, unreadable, true)
    }

    func all() -> [UUID: CaptureSyncState] { allWithUnreadable().states }

    func remove(_ keys: [UUID]) {
        for key in keys { try? FileManager.default.removeItem(at: url(key)) }
    }

    /// Same pairing, new key (the hub id was learned): move the prompt record and every
    /// approval from `old` to `new`. Other targets are left exactly as they are.
    func migrateTarget(from old: String, to new: String) {
        guard old != new else { return }
        if promptedFor() == old { try? setPromptedFor(new) }
        for (key, var state) in all() where state.approvedTarget == old {
            state.approvedTarget = new
            try? write(state, for: key)
        }
    }

    // ── The re-pair prompt is shown once per pairing change ──────────────────

    private struct PromptRecord: Codable { var promptedFor: String
        enum CodingKeys: String, CodingKey { case promptedFor = "prompted_for" } }

    /// The pairing the owner was last asked about, if any.
    func promptedFor() -> String? {
        guard let data = try? Data(contentsOf: promptURL) else { return nil }
        return (try? JSONDecoder().decode(PromptRecord.self, from: data))?.promptedFor
    }

    func setPromptedFor(_ target: String) throws {
        try FileManager.default.createDirectory(
            at: stateDir, withIntermediateDirectories: true,
            attributes: [.protectionKey: CaptureStore.directoryProtection])
        let data = try JSONEncoder().encode(PromptRecord(promptedFor: target))
        try data.write(to: promptURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }
}
