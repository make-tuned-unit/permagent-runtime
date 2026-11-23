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
//   1. encode, 2. write to tmp/ with file protection, 3. fsync,
//   4. rename into captures/ with RENAME_EXCL - atomic, and it REFUSES to
//   overwrite, which is the idempotency check. A reader therefore sees either
//   no file or a complete one, and a duplicate key is detected by the
//   filesystem rather than by a check-then-write race.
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

enum CaptureSaveOutcome: Equatable {
    case created
    /// A record with this idempotency key already exists; nothing was written.
    case duplicate
}

struct CaptureListing: Equatable {
    /// Newest first.
    var records: [CaptureRecord]
    /// Files moved to quarantine on this listing.
    var quarantined: Int
}

final class CaptureStore: @unchecked Sendable {
    /// The App Group shared by the app and the Share Extension.
    static let appGroupIdentifier = "group.ai.permagent.ios"
    static let maxRecords = 2_000
    static let maxRecordBytes = 256 * 1_024

    let root: URL
    private let capturesDir: URL
    private let tmpDir: URL
    private let quarantineDir: URL
    private let fm = FileManager.default
    /// Test seam: how bytes get onto disk. Default is a real, protected write.
    private let writeData: (Data, URL) throws -> Void
    private let maxRecords: Int

    init(root: URL, maxRecords: Int = CaptureStore.maxRecords, writeData: ((Data, URL) throws -> Void)? = nil) {
        self.root = root
        self.maxRecords = maxRecords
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
        // Cheap early exit; the rename below is the real check.
        if fm.fileExists(atPath: finalURL.path) { return .duplicate }
        if (try? fm.contentsOfDirectory(atPath: capturesDir.path).count) ?? 0 >= maxRecords {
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

        let rc = tmpURL.path.withCString { from in
            finalURL.path.withCString { to in renamex_np(from, to, UInt32(RENAME_EXCL)) }
        }
        if rc == 0 { return .created }
        if errno == EEXIST { return .duplicate }
        throw Self.map(POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO))
    }

    // ── Read (the app) ───────────────────────────────────────────────────────

    func list() -> CaptureListing {
        guard let names = try? fm.contentsOfDirectory(atPath: capturesDir.path) else {
            return CaptureListing(records: [], quarantined: 0)
        }
        var records: [CaptureRecord] = []
        var quarantined = 0
        for name in names where name.hasSuffix(".json") {
            let url = capturesDir.appendingPathComponent(name)
            if let data = try? Data(contentsOf: url), let record = try? Self.decoder.decode(CaptureRecord.self, from: data) {
                records.append(record)
            } else if quarantine(url) {
                quarantined += 1
            }
        }
        records.sort { ($0.createdAt, $0.id.uuidString) > ($1.createdAt, $1.id.uuidString) }
        return CaptureListing(records: records, quarantined: quarantined)
    }

    func record(idempotencyKey: UUID) -> CaptureRecord? {
        let url = capturesDir.appendingPathComponent(idempotencyKey.uuidString + ".json")
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? Self.decoder.decode(CaptureRecord.self, from: data)
    }

    var quarantinedCount: Int {
        (try? fm.contentsOfDirectory(atPath: quarantineDir.path).count) ?? 0
    }

    /// Remove leftovers of writes that died before the rename. Only files older
    /// than `age`, so an in-flight write in the other process is never touched.
    func sweepStaleTemporaryFiles(olderThan age: TimeInterval = 3_600, now: Date = Date()) {
        guard let names = try? fm.contentsOfDirectory(atPath: tmpDir.path) else { return }
        for name in names {
            let url = tmpDir.appendingPathComponent(name)
            let modified = (try? url.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
            if let modified, now.timeIntervalSince(modified) > age { try? fm.removeItem(at: url) }
        }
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
            attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        )
    }

    /// Write, protect, and fsync, so the bytes are on disk before the rename
    /// makes them visible.
    static func protectedWrite(_ data: Data, to url: URL) throws {
        try data.write(to: url, options: [.completeFileProtectionUntilFirstUserAuthentication])
        let handle = try FileHandle(forWritingTo: url)
        defer { try? handle.close() }
        try handle.synchronize()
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
