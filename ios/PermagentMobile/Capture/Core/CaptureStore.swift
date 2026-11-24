// The durable capture store - one file per capture, in a shared container.
//
// Why not RecordingStore's single manifest.json: that design assumes ONE
// process rewrites ONE file. A Share Extension and the app are two processes
// that can both be alive; a rewritten manifest would lose a write the other
// process made between the read and the write. Here the extension only ever
// CREATES a new file and the app only ever READS, so there is nothing to race.
//
//   <root>/captures/<idempotency-key>.json   finalised records, immutable
//   <root>/tmp/                              half-written files, never read
//   <root>/quarantine/                       files that would not decode
//
// Write protocol (what makes a "Saved" acknowledgement honest):
//   1. encode, 2. write to tmp/ with file protection, 3. F_FULLFSYNC the file,
//   4. rename into captures/ with RENAME_EXCL - atomic, and it REFUSES to
//   overwrite, which is the idempotency check, 5. F_FULLFSYNC the captures/
//   DIRECTORY, because a rename is metadata that lives in the filesystem's
//   in-memory transaction until something commits it; only after that does
//   save() return and the sheet say "Saved".
//   A reader therefore sees either no file or a complete one, and a duplicate
//   key is detected by the filesystem rather than by a check-then-write race.
//
//   Crash recovery: if the phone dies between 4 and 5 the rename can roll
//   back, leaving a COMPLETE record in tmp/. `recoverTemporaryFiles` moves
//   such a record into captures/ (same RENAME_EXCL rule); it deletes only
//   zero-length files, and quarantines anything it cannot decode.
//
// Nothing is ever deleted because it looked wrong: an undecodable file is
// MOVED to quarantine/ and counted, the way the recording queue refuses to
// treat an unreadable manifest as an empty one.
//
// File protection is `completeUntilFirstUserAuthentication` (the repo's
// convention for things written with the phone locked): a capture saved from a
// locked-then-unlocked phone is readable by the app afterwards.
//
// Foundation only; the root is injectable so tests use a temp directory.

import Foundation
#if canImport(Darwin)
import Darwin
#endif

enum CaptureStoreError: Error, Equatable {
    /// The shared container is not available (App Group not provisioned).
    case containerUnavailable
    case storageFull
    case queueFull
    case recordTooLarge
    case writeFailed(String)

    /// Words for the owner. Never mentions the cause as a code.
    var message: String {
        switch self {
        case .containerUnavailable: "Permagent's shared storage isn't available. Open Permagent once, then try again."
        case .storageFull: "This iPhone is out of storage, so nothing was saved. Free some space and try again."
        case .queueFull: "Too many captures are waiting. Open Permagent to clear some, then try again."
        case .recordTooLarge: "That's too much to save in one go."
        case .writeFailed: "Couldn't save this. Try again."
        }
    }
}

/// The non-secret pairing marker in the App Group. Holds an identifier of the
/// current pairing, a display label and a timestamp only; never the token.
struct CapturePairingMarker: Codable, Equatable {
    /// Opaque id of the pairing the app holds now. Stop-gap: the per-pairing
    /// `device.id` the hub minted at claim time (non-secret, never equal for
    /// two Macs). Gate 2 replaces it with the hub's persisted install id
    /// (audit, "Gate 2: required first step"). Records stamped earlier with a
    /// legacy `host[:port]` value are just other opaque strings.
    var hubBinding: String
    /// Human-readable `host[:port]` of the hub, for display only; never compared.
    var hubLabel: String?
    /// When THIS binding was first written (not "last launch").
    var pairedAt: Date
    enum CodingKeys: String, CodingKey {
        case hubBinding = "hub_binding", hubLabel = "hub_label", pairedAt = "paired_at"
    }
}

enum CaptureHub {
    /// Display label for a hub: lowercased `host[:port]` of its pairing URL.
    /// NOT an identity: two Macs can share an address.
    static func label(for baseURL: URL) -> String? {
        guard let host = baseURL.host?.lowercased(), !host.isEmpty else { return nil }
        return baseURL.port.map { "\(host):\($0)" } ?? host
    }
}

enum CaptureSaveOutcome: Equatable {
    case created
    /// A record with this idempotency key already exists; nothing was written.
    case duplicate
}

struct CaptureListing: Equatable {
    /// Newest first.
    var records: [CaptureRecord]
    /// Files moved to quarantine on this listing (DECODE failures only).
    var quarantined: Int
    /// Files that could not be READ right now (phone still locked, transient
    /// I/O error). Left exactly where they are; a later listing retries.
    var unreadable: Int = 0
}

/// What `recoverTemporaryFiles` did.
struct CaptureRecoveryReport: Equatable {
    var recovered = 0
    var alreadyFinalised = 0
    var quarantined = 0
    var removedEmpty = 0
}

final class CaptureStore: @unchecked Sendable {
    /// The App Group shared by the app and the Share Extension.
    static let appGroupIdentifier = "group.ai.permagent.ios"
    /// The protection class of every directory this store creates (the repo's
    /// convention for data written while the phone may be locked). Files are
    /// written with the matching `completeFileProtectionUntilFirstUserAuthentication`.
    static let directoryProtection = FileProtectionType.completeUntilFirstUserAuthentication
    /// A temp file this old is stranded, not in flight. A real save keeps a temp
    /// file for milliseconds (write, F_FULLFSYNC, rename); the extension is
    /// killed by the system within seconds of leaving the foreground, and the
    /// sheet itself finishes the write before it shows "Saved". Two minutes is
    /// far beyond any live save and short enough that a record stranded by a
    /// crash reappears the next time the app is foregrounded instead of an hour
    /// later (the recovery runs on every inbox load and foreground).
    static let strandedAfter: TimeInterval = 120
    /// App-owned per-capture sync bookkeeping lives here (`Capture/Sync`); the
    /// extension never reads or writes it. Delete removes it with the capture.
    static let stateDirectoryName = "state"
    static let maxRecords = 2_000
    static let maxRecordBytes = 256 * 1_024

    let root: URL
    private let capturesDir: URL
    private let tmpDir: URL
    private let quarantineDir: URL
    private let fm = FileManager.default
    /// Test seam: how bytes get onto disk. Default is a real, protected write.
    private let writeData: (Data, URL) throws -> Void
    /// Test seam: how the captures/ directory is committed after a rename.
    private let syncDirectory: (URL) throws -> Void
    private let maxRecords: Int

    init(root: URL, maxRecords: Int = CaptureStore.maxRecords,
         writeData: ((Data, URL) throws -> Void)? = nil,
         syncDirectory: ((URL) throws -> Void)? = nil) {
        self.root = root
        self.maxRecords = maxRecords
        self.syncDirectory = syncDirectory ?? CaptureStore.fullSyncDirectory
        self.capturesDir = root.appendingPathComponent("captures", isDirectory: true)
        self.tmpDir = root.appendingPathComponent("tmp", isDirectory: true)
        self.quarantineDir = root.appendingPathComponent("quarantine", isDirectory: true)
        self.writeData = writeData ?? CaptureStore.protectedWrite
    }

    /// The shared container, or nil when the App Group is not provisioned. A
    /// nil is surfaced as `containerUnavailable`, NEVER papered over with a
    /// private directory: the app could not see what the extension wrote there.
    static func appGroup(identifier: String = appGroupIdentifier) -> CaptureStore? {
        guard let url = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: identifier) else { return nil }
        return CaptureStore(root: url.appendingPathComponent("Capture", isDirectory: true))
    }

    // ── Write (the extension) ────────────────────────────────────────────────

    @discardableResult
    func save(_ record: CaptureRecord) throws -> CaptureSaveOutcome {
        let data: Data
        do { data = try Self.encoder.encode(record) } catch { throw CaptureStoreError.writeFailed("encode") }
        guard data.count <= Self.maxRecordBytes else { throw CaptureStoreError.recordTooLarge }
        try prepareDirectories()

        let name = record.idempotencyKey.uuidString + ".json"
        let finalURL = capturesDir.appendingPathComponent(name)
        if (try? fm.contentsOfDirectory(atPath: capturesDir.path).count) ?? 0 >= maxRecords,
           !fm.fileExists(atPath: finalURL.path) {
            throw CaptureStoreError.queueFull
        }

        let tmpURL = tmpDir.appendingPathComponent("\(record.idempotencyKey.uuidString).\(UUID().uuidString).tmp")
        do {
            try writeData(data, tmpURL)
        } catch {
            try? fm.removeItem(at: tmpURL)
            throw Self.map(error)
        }
        defer { try? fm.removeItem(at: tmpURL) }   // no-op after a successful rename

        // No check-then-write: the exclusive rename IS the idempotency check.
        let rename = Self.renameExclusive(from: tmpURL, to: finalURL)
        let outcome: CaptureSaveOutcome
        switch rename {
        case .success: outcome = .created
        case .exists: outcome = .duplicate
        case .failure(let code): throw Self.map(POSIXError(POSIXErrorCode(rawValue: code) ?? .EIO))
        }
        // Commit the rename before anyone is told "saved". A duplicate is
        // synced too: the first writer may have died before its own sync.
        do { try syncDirectory(capturesDir) } catch { throw Self.map(error) }
        return outcome
    }

    enum RenameResult: Equatable { case success, exists, failure(Int32) }

    /// `renamex_np(RENAME_EXCL)`; errno is read inside the closure, before any
    /// other call can overwrite it.
    static func renameExclusive(from: URL, to: URL) -> RenameResult {
        from.path.withCString { f in
            to.path.withCString { t in
                if renamex_np(f, t, UInt32(RENAME_EXCL)) == 0 { return .success }
                let code = errno
                return code == EEXIST ? .exists : .failure(code)
            }
        }
    }

    // ── Hub binding (non-secret) ─────────────────────────────────────────────

    /// The identifier of the pairing the app holds right now, or nil when
    /// unpaired / legacy-paired / never paired. Read by the EXTENSION at save
    /// time. It is not a token and authenticates nothing; the app writes it, the
    /// extension only reads it.
    func currentHubBinding() -> String? {
        currentPairing()?.hubBinding
    }

    func currentPairing() -> CapturePairingMarker? {
        guard let data = try? Data(contentsOf: root.appendingPathComponent(Self.pairingFileName)),
              let marker = try? Self.decoder.decode(CapturePairingMarker.self, from: data),
              !marker.hubBinding.isEmpty else { return nil }
        return marker
    }

    /// App only, and only when the PAIRING CHANGES (a claim or a legacy token
    /// pairing), never at launch: record the pairing the phone is now on, or
    /// `nil` to record "no capture-bindable pairing" (a legacy `#token=` pairing
    /// has no hub-issued id). Rewriting the same binding is a no-op, so
    /// `paired_at` keeps meaning "when this pairing began". Atomic replace.
    func setCurrentHubBinding(_ binding: String?, label: String? = nil, now: Date = Date()) throws {
        let url = root.appendingPathComponent(Self.pairingFileName)
        guard let binding, !binding.isEmpty else {
            try? fm.removeItem(at: url)
            return
        }
        if let existing = currentPairing(), existing.hubBinding == binding, existing.hubLabel == label { return }
        try Self.makeDirectory(root)
        let data = try Self.encoder.encode(CapturePairingMarker(hubBinding: binding, hubLabel: label, pairedAt: now))
        try data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }

    static let pairingFileName = "pairing.json"

    // ── Read (the app) ───────────────────────────────────────────────────────

    /// `quarantining: false` makes the call strictly read-only (the Home card).
    /// A file is quarantined ONLY when it was read and would not decode. A file
    /// that cannot be read (EPERM before first unlock, transient I/O) is left in
    /// place and counted as `unreadable`, so a listing made while the phone is
    /// locked can never move a good capture out of the inbox.
    func list(quarantining: Bool = true) -> CaptureListing {
        guard let names = try? fm.contentsOfDirectory(atPath: capturesDir.path) else {
            return CaptureListing(records: [], quarantined: 0)
        }
        var records: [CaptureRecord] = []
        var quarantined = 0, unreadable = 0
        for name in names where name.hasSuffix(".json") {
            let url = capturesDir.appendingPathComponent(name)
            let data: Data
            do { data = try Data(contentsOf: url) } catch {
                if !fm.fileExists(atPath: url.path) { continue }   // removed under us
                unreadable += 1
                continue
            }
            if let record = try? Self.decoder.decode(CaptureRecord.self, from: data) {
                records.append(record)
            } else if quarantining, quarantine(url) {
                quarantined += 1
            }
        }
        records.sort { ($0.createdAt, $0.id.uuidString) > ($1.createdAt, $1.id.uuidString) }
        return CaptureListing(records: records, quarantined: quarantined, unreadable: unreadable)
    }

    /// Cheap summary for Home: how many captures, and the newest one. Counts
    /// directory entries and decodes a single file, so cost does not grow with
    /// the number or size of captures. Read-only.
    func summary() -> (count: Int, newest: CaptureRecord?) {
        let keys: [URLResourceKey] = [.contentModificationDateKey]
        guard let urls = try? fm.contentsOfDirectory(at: capturesDir, includingPropertiesForKeys: keys) else { return (0, nil) }
        let files = urls.filter { $0.pathExtension == "json" }
        let newestURL = files.max {
            ((try? $0.resourceValues(forKeys: Set(keys)).contentModificationDate) ?? .distantPast)
                < ((try? $1.resourceValues(forKeys: Set(keys)).contentModificationDate) ?? .distantPast)
        }
        let newest = newestURL.flatMap { try? Data(contentsOf: $0) }.flatMap { try? Self.decoder.decode(CaptureRecord.self, from: $0) }
        return (files.count, newest)
    }

    func record(idempotencyKey: UUID) -> CaptureRecord? {
        let url = capturesDir.appendingPathComponent(idempotencyKey.uuidString + ".json")
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? Self.decoder.decode(CaptureRecord.self, from: data)
    }

    var quarantinedCount: Int {
        (try? fm.contentsOfDirectory(atPath: quarantineDir.path).count) ?? 0
    }

    /// Recover what a crash left in tmp/. Only files older than `age`, so an
    /// in-flight write in the other process is never touched.
    ///   - decodes            -> renamed into captures/<key>.json (RENAME_EXCL);
    ///                           if that key already exists the temp copy is a
    ///                           leftover and is removed
    ///   - zero length        -> removed (nothing was ever written)
    ///   - anything else      -> moved to quarantine/, never deleted
    @discardableResult
    func recoverTemporaryFiles(olderThan age: TimeInterval = CaptureStore.strandedAfter, now: Date = Date()) -> CaptureRecoveryReport {
        var report = CaptureRecoveryReport()
        try? prepareDirectories()   // captures/ may not exist yet if nothing was ever finalised
        guard let names = try? fm.contentsOfDirectory(atPath: tmpDir.path) else { return report }
        var moved = false
        for name in names {
            let url = tmpDir.appendingPathComponent(name)
            let values = try? url.resourceValues(forKeys: [.contentModificationDateKey, .fileSizeKey])
            guard let modified = values?.contentModificationDate, now.timeIntervalSince(modified) > age else { continue }
            if values?.fileSize == 0 { try? fm.removeItem(at: url); report.removedEmpty += 1; continue }
            guard let data = try? Data(contentsOf: url) else { continue }   // unreadable now: retry later
            if let record = try? Self.decoder.decode(CaptureRecord.self, from: data) {
                let finalURL = capturesDir.appendingPathComponent(record.idempotencyKey.uuidString + ".json")
                switch Self.renameExclusive(from: url, to: finalURL) {
                case .success: report.recovered += 1; moved = true
                case .exists: try? fm.removeItem(at: url); report.alreadyFinalised += 1
                case .failure: continue
                }
            } else if quarantine(url) {
                report.quarantined += 1
            }
        }
        if moved { try? syncDirectory(capturesDir) }
        return report
    }

    // ── Delete (the app; owner action) ───────────────────────────────────────

    struct DeleteReport: Equatable {
        /// Capture records removed from captures/.
        var deleted = 0
        /// Files that could not be removed (still on disk).
        var failed = 0
        /// Set-aside (quarantined) files removed as well.
        var setAside = 0
    }

    /// Delete every capture the owner has on this phone, including anything set
    /// aside in quarantine/ and stranded in tmp/. The pairing marker stays (it
    /// describes the pairing, not a capture). Called only after the owner
    /// confirms; the extension may still save new captures afterwards.
    func deleteAll() -> DeleteReport {
        var report = DeleteReport()
        let stateDir = root.appendingPathComponent(Self.stateDirectoryName, isDirectory: true)
        for (dir, kind) in [(capturesDir, 0), (quarantineDir, 1), (tmpDir, 2), (stateDir, 3)] {
            guard let names = try? fm.contentsOfDirectory(atPath: dir.path) else { continue }
            for name in names {
                do {
                    try fm.removeItem(at: dir.appendingPathComponent(name))
                    if kind == 0 && name.hasSuffix(".json") { report.deleted += 1 }
                    if kind == 1 { report.setAside += 1 }
                } catch { report.failed += 1 }
            }
            // Commit the removals, so a crash right after cannot bring them back.
            try? syncDirectory(dir)
        }
        return report
    }

    /// Delete exactly these captures (one group the owner chose), and nothing else.
    /// Returns how many capture files were removed. Their sync state is removed by
    /// the caller (`CaptureSyncStore.remove`).
    @discardableResult
    func delete(keys: [UUID]) -> Int {
        var removed = 0
        for key in keys {
            let url = capturesDir.appendingPathComponent(key.uuidString + ".json")
            if (try? fm.removeItem(at: url)) != nil { removed += 1 }
        }
        try? syncDirectory(capturesDir)
        return removed
    }

    // ── Internals ────────────────────────────────────────────────────────────

    private func quarantine(_ url: URL) -> Bool {
        do {
            try Self.makeDirectory(quarantineDir)
            let dest = quarantineDir.appendingPathComponent("\(Int(Date().timeIntervalSince1970))-\(url.lastPathComponent)")
            try fm.moveItem(at: url, to: dest)
            return true
        } catch { return false }
    }

    private func prepareDirectories() throws {
        do {
            try Self.makeDirectory(capturesDir)
            try Self.makeDirectory(tmpDir)
        } catch { throw Self.map(error) }
    }

    private static func makeDirectory(_ url: URL) throws {
        try FileManager.default.createDirectory(
            at: url, withIntermediateDirectories: true,
            attributes: [.protectionKey: CaptureStore.directoryProtection]
        )
    }

    /// Write, protect, and F_FULLFSYNC, so the bytes are on the drive (not just
    /// in its cache) before the rename makes them visible.
    static func protectedWrite(_ data: Data, to url: URL) throws {
        try data.write(to: url, options: [.completeFileProtectionUntilFirstUserAuthentication])
        let fd = open(url.path, O_RDONLY)
        guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        defer { close(fd) }
        try fullSync(fd)
    }

    /// Commit a directory's entries (a rename) to stable storage.
    static func fullSyncDirectory(_ url: URL) throws {
        let fd = open(url.path, O_RDONLY | O_DIRECTORY)
        guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        defer { close(fd) }
        try fullSync(fd)
    }

    /// `F_FULLFSYNC` where the filesystem supports it, plain `fsync` otherwise
    /// (Darwin's fsync alone does not flush the drive cache).
    private static func fullSync(_ fd: Int32) throws {
        if fcntl(fd, F_FULLFSYNC) == 0 { return }
        if fsync(fd) == 0 { return }
        throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }

    static func map(_ error: Error) -> CaptureStoreError {
        if let e = error as? CaptureStoreError { return e }
        let ns = error as NSError
        if (ns.domain == NSCocoaErrorDomain && ns.code == NSFileWriteOutOfSpaceError)
            || (ns.domain == NSPOSIXErrorDomain && ns.code == Int(ENOSPC))
            || (ns.domain == NSPOSIXErrorDomain && ns.code == Int(EDQUOT)) {
            return .storageFull
        }
        if let underlying = ns.userInfo[NSUnderlyingErrorKey] as? NSError, underlying !== ns {
            let mapped = map(underlying)
            if mapped == .storageFull { return mapped }
        }
        return .writeFailed("\(ns.domain) \(ns.code)")
    }

    static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.outputFormatting = [.sortedKeys, .prettyPrinted]
        e.dateEncodingStrategy = .custom { date, enc in
            var c = enc.singleValueContainer()
            try c.encode(CaptureDates.string(from: date))
        }
        return e
    }()

    static let decoder: JSONDecoder = {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .custom { dec in
            let s = try dec.singleValueContainer().decode(String.self)
            guard let date = CaptureDates.date(from: s) else {
                throw DecodingError.dataCorrupted(.init(codingPath: [], debugDescription: "bad created_at"))
            }
            return date
        }
        return d
    }()
}

/// ISO-8601 with fractional seconds, so two captures a millisecond apart sort
/// correctly. Formatters are created per call: ISO8601DateFormatter is not
/// documented as thread-safe and these run in two processes.
enum CaptureDates {
    static func string(from date: Date) -> String {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f.string(from: date)
    }
    static func date(from string: String) -> Date? {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let d = f.date(from: string) { return d }
        f.formatOptions = [.withInternetDateTime]
        return f.date(from: string)
    }
}
