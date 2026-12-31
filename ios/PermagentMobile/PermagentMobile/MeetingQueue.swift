// The durable capture queue — recorded audio is the SOURCE OF TRUTH, and the
// upload is something that happens to it later.
//
// Why this file exists (2026-08-18): a real meeting was lost. The Notes
// recorder wrote its clip into `FileManager.temporaryDirectory` and then
// deleted it from a `defer` that ran on the FAILURE path exactly as it ran on
// the success path — six lines above the error the user actually saw. The app
// said "couldn't reach your hub" and destroyed the only copy of the audio in
// the same breath. There was no queue, no retry, and no retention.
//
// The rule that replaces it, and the invariant every function here upholds:
//
//   Audio is written into Application Support, it is deleted ONLY after the
//   hub has answered with a transcript for that exact segment, and nothing
//   else in the app is allowed to delete it.
//
// A queued segment can go then because its transcript is persisted here first.
// A clip from a composer has no such copy: `RetentionPolicy` keeps it until
// its words are saved.
//
// Everything unsent therefore survives app termination and device restart:
// the manifest and the audio are both on disk, and the in-memory state is a
// cache of them rather than the other way round.
//
// Foundation only, deliberately. The test target compiles this file directly
// (see `project.yml`), so the state machine is exercised without an app
// bundle, a simulator host, a microphone or a hub.

import Foundation
// `ObservableObject` and `@Published` are Combine's, not Foundation's. The
// newer SDK re-exports them so `import Foundation` alone compiles there; the
// Swift 6.0 toolchain CI runs need not, and this file is the only one in the
// test target that uses them, so there is no precedent proving the re-export.
// Naming the dependency costs nothing and cannot regress.
import Combine

// ── Vocabulary ───────────────────────────────────────────────────────────────

/// What kind of capture a recording is. The two jobs wear the same microphone
/// today; they are not the same job, and the note they produce differs.
enum RecordingKind: String, Codable {
    /// Phone on the table, runs locked, chunked, filed as a meeting note
    /// (`kind: "meeting"`, which is what makes the hub extract follow-ups).
    case meeting
    /// A quick spoken note. Single clip, reviewed before it is filed.
    case note
}

/// Where one segment of audio has got to. `pending` and `uploading` both mean
/// "the audio file is still on disk"; only `sent` authorises deletion.
enum SegmentState: String, Codable {
    /// Captured, on disk, not yet accepted by the hub.
    case pending
    /// An upload is in flight. Reverted to `pending` at launch — a process
    /// that died mid-upload must not leave a segment nobody will retry.
    case uploading
    /// The hub returned a transcript for this exact segment. The transcript is
    /// persisted BEFORE the audio is deleted, never after.
    case sent
    /// The user explicitly gave up on this one so the rest of the meeting
    /// could be filed. The audio is KEPT — skipping is not deleting.
    case skipped
}

enum CaptureText {
    /// Left in the transcript where a segment never transcribed. Deliberately
    /// the same string the desktop recorder uses
    /// (`ui/command-center/src/hooks/useMeetingDictation.ts`) so a phone note
    /// and a desktop note read identically.
    static let gapMarker = "[… a segment could not be transcribed …]"

    /// Follows the reason wherever a composer could not turn a clip into words.
    static let clipKept = "Your recording is kept, not lost: it's in Notes, under Record a meeting."

    /// e.g. "Meeting — 18 Aug 2026, 14:05". Pure, so the title a recovered
    /// recording gets is the title it would have got live.
    static func meetingTitle(startedAt: Date, calendar: Calendar = .current) -> String {
        let f = DateFormatter()
        f.calendar = calendar
        f.locale = .current
        f.setLocalizedDateFormatFromTemplate("d MMM yyyy, HH:mm")
        return "Meeting — \(f.string(from: startedAt))"
    }

    /// The title a stranded quick note gets when it is finally filed.
    static func noteTitle(startedAt: Date, calendar: Calendar = .current) -> String {
        let f = DateFormatter()
        f.calendar = calendar
        f.locale = .current
        f.setLocalizedDateFormatFromTemplate("d MMM yyyy, HH:mm")
        return "Dictated note — \(f.string(from: startedAt))"
    }

    /// h:mm:ss (or m:ss under an hour) for the elapsed readout.
    static func elapsed(_ seconds: TimeInterval) -> String {
        let s = seconds.isFinite ? Int(min(Double(Int32.max), max(0, seconds))) : 0
        let h = s / 3600, m = (s % 3600) / 60, sec = s % 60
        return h > 0
            ? String(format: "%d:%02d:%02d", h, m, sec)
            : String(format: "%d:%02d", m, sec)
    }
}

// ── WAV, and the two length fields that decide whether a segment survives ────

/// Reading and repairing the RIFF header of a recorded segment.
///
/// A WAV writer stamps the RIFF size and the `data` chunk size when it CLOSES
/// the file. Kill the app mid-segment and those two fields still say "nothing
/// written yet" — and the hub's decoder rejects such a file outright rather
/// than reading what is plainly there. Measured against the daemon's own
/// `decode_audio_simple` on 2026-08-19: a 120-second recording with a stale
/// header fails with "wav: missing data chunk" and yields zero samples; the
/// same bytes with the two fields rewritten from the real file length decode
/// to all 120 seconds.
///
/// So this is not tidying. It is the difference between losing the piece of
/// the meeting that was being written when the phone died and keeping it.
///
/// Foundation only, and pure enough to test: it takes a file and fixes it.
enum WavInspector {

    /// Byte offsets of what matters in a RIFF/WAVE file.
    struct Layout: Equatable {
        /// Offset of the `data` chunk header (the four ASCII bytes).
        let dataChunkOffset: Int
        /// The size the header CLAIMS the audio payload is.
        let declaredDataSize: Int
        /// Bytes of audio per second, from the `fmt ` chunk.
        let byteRate: Int
        /// First byte of audio.
        var payloadOffset: Int { dataChunkOffset + 8 }
    }

    /// Parse enough of the header to locate the `data` chunk. `header` need
    /// only be the first few kilobytes — writers put `fmt `/`JUNK` first and
    /// `data` last.
    static func layout(of header: Data) -> Layout? {
        guard header.count >= 44 else { return nil }
        func ascii(_ offset: Int) -> String? {
            guard offset + 4 <= header.count else { return nil }
            return String(bytes: header[header.startIndex + offset ..< header.startIndex + offset + 4], encoding: .ascii)
        }
        func u32(_ offset: Int) -> Int? {
            guard offset + 4 <= header.count else { return nil }
            var value: UInt32 = 0
            for i in (0..<4).reversed() {
                value = (value << 8) | UInt32(header[header.startIndex + offset + i])
            }
            return Int(value)
        }
        guard ascii(0) == "RIFF", ascii(8) == "WAVE" else { return nil }

        var offset = 12
        var byteRate = 0
        // Bounded: a header with more chunks than this before `data` is not a
        // file this app wrote, and walking it forever is not a recovery.
        for _ in 0..<32 {
            guard let id = ascii(offset), let size = u32(offset + 4) else { return nil }
            if id == "fmt " {
                byteRate = u32(offset + 8 + 8) ?? 0   // fmt: format, channels, rate, THEN byte rate
            }
            if id == "data" {
                return Layout(dataChunkOffset: offset, declaredDataSize: size, byteRate: byteRate)
            }
            // Chunks are word-aligned.
            offset += 8 + size + (size % 2)
            if offset <= 12 || offset + 8 > header.count { return nil }
        }
        return nil
    }

    /// Only a proven empty file or header with no payload can be discarded.
    /// A short tail may contain real speech. Failed metadata reads prove nothing.
    static func isEmptyStub(at url: URL) -> Bool {
        // URL resource values can be cached from before the recorder wrote
        // its first sample. Ask the filesystem for the final size instead.
        guard let file = try? FileManager.default.attributesOfItem(atPath: url.path),
              file[.type] as? FileAttributeType == .typeRegular,
              let size = (file[.size] as? NSNumber)?.intValue, size <= 8_192,
              let data = try? Data(contentsOf: url), data.count == size else { return false }
        if size == 0 { return true }
        guard let header = layout(of: data) else { return false }
        return header.payloadOffset == data.count && header.declaredDataSize == 0
    }

    /// Rewrite the RIFF and `data` lengths from the file's real size when they
    /// disagree with it. Returns true if the file was changed.
    @discardableResult
    static func repairHeaderIfNeeded(at url: URL) -> Bool {
        guard let handle = FileHandle(forUpdatingAtPath: url.path) else { return false }
        defer { try? handle.close() }
        guard let fileSize = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.intValue,
              let header = try? handle.read(upToCount: 8_192),
              let layout = layout(of: header)
        else { return false }

        let actualPayload = fileSize - layout.payloadOffset
        guard actualPayload > 0, actualPayload != layout.declaredDataSize else { return false }

        func littleEndian(_ value: Int) -> Data {
            let v = UInt32(clamping: value)
            return Data([UInt8(v & 0xFF), UInt8((v >> 8) & 0xFF), UInt8((v >> 16) & 0xFF), UInt8((v >> 24) & 0xFF)])
        }
        do {
            try handle.seek(toOffset: 4)
            try handle.write(contentsOf: littleEndian(fileSize - 8))
            try handle.seek(toOffset: UInt64(layout.dataChunkOffset + 4))
            try handle.write(contentsOf: littleEndian(actualPayload))
            try handle.synchronize()
            return true
        } catch {
            return false
        }
    }

    /// Length of a recorded segment, from its own header. Used where pulling
    /// in an audio framework would be the wrong dependency.
    static func duration(at url: URL) -> TimeInterval? {
        guard let handle = FileHandle(forReadingAtPath: url.path) else { return nil }
        defer { try? handle.close() }
        guard let fileSize = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.intValue,
              let header = try? handle.read(upToCount: 8_192),
              let layout = layout(of: header), layout.byteRate > 0
        else { return nil }
        let payload = min(layout.declaredDataSize, fileSize - layout.payloadOffset)
        guard payload > 0 else { return nil }
        return TimeInterval(payload) / TimeInterval(layout.byteRate)
    }
}

// ── The two records the manifest is made of ──────────────────────────────────

/// One chunk of audio. Uploaded on its own, so a dropped connection or a dead
/// battery costs at most the chunk in flight — never the meeting.
struct CapturedSegment: Codable, Identifiable, Equatable {
    let id: UUID
    /// Position in the recording. Upload order and transcript order are both
    /// this, never arrival order.
    let index: Int
    /// Bare filename inside the recording's directory.
    let filename: String
    let duration: TimeInterval
    var state: SegmentState
    var attempts: Int
    var lastError: String?
    /// Set at the same moment `state` becomes `.sent`, and persisted before
    /// the audio file is removed.
    var transcript: String?
    /// A silent response is ambiguous. Keep its bytes and wait for a manual
    /// retry instead of re-sending it every time the phone wakes up.
    var needsRetry: Bool?

    init(
        id: UUID = UUID(),
        index: Int,
        filename: String,
        duration: TimeInterval,
        state: SegmentState = .pending,
        attempts: Int = 0,
        lastError: String? = nil,
        transcript: String? = nil
    ) {
        self.id = id
        self.index = index
        self.filename = filename
        self.duration = duration
        self.state = state
        self.attempts = attempts
        self.lastError = lastError
        self.transcript = transcript
    }

    /// True while this segment's audio file must still exist on disk. The one
    /// place the retention rule is written down.
    var hasTranscript: Bool {
        state == .sent && !(transcript ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var holdsAudio: Bool { !hasTranscript }
}

/// A claim gives this phone a fresh device UUID, even on the same Mac.
/// A legacy host name or a hub ID alone cannot prove who paired this phone.
struct MeetingPairing: Codable, Equatable {
    let key: String
    let deviceId: UUID

    init?(key: String, deviceId: String?) {
        guard let deviceId, let device = UUID(uuidString: deviceId) else { return nil }
        self.key = key
        self.deviceId = device
        guard isValid else { return nil }
    }

    var isValid: Bool {
        if key == "dev:\(deviceId.uuidString.lowercased())" { return true }
        return key.hasPrefix("hub:") && UUID(uuidString: String(key.dropFirst(4))) != nil
    }

    func matches(_ current: MeetingPairing) -> Bool {
        isValid && current.isValid && deviceId == current.deviceId &&
            (key == current.key || (key.hasPrefix("dev:") && current.key.hasPrefix("hub:")))
    }

    func destination(project: String, attendee: MeetingDestination.Attendee? = nil) -> MeetingDestination {
        MeetingDestination(projectId: project, pairingKey: key, attendee: attendee, deviceId: deviceId)
    }
}

/// Bind a manual CRM selection to the exact project and paired Mac presented
/// when the owner tapped Record. No token, transcript inference or name lookup.
struct MeetingDestination: Codable, Equatable {
    struct Attendee: Codable, Equatable {
        let entityUuid: String
        let displayName: String
        let source: String

        init(entityUuid: String, displayName: String) {
            self.entityUuid = entityUuid
            self.displayName = displayName
            self.source = "manual"
        }

        var isValid: Bool {
            source == "manual" && UUID(uuidString: entityUuid)?.uuidString.lowercased() == entityUuid
                && !displayName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                && displayName.rangeOfCharacter(from: .controlCharacters) == nil
        }
    }

    let projectId: String
    let pairingKey: String
    let attendee: Attendee?
    var deviceId: UUID?

    var pairing: MeetingPairing? {
        // Older dev: entries already carry a unique pairing ID. Older hub:
        // entries need the owner's confirmation before they're sent.
        let device = deviceId?.uuidString ?? (pairingKey.hasPrefix("dev:") ? String(pairingKey.dropFirst(4)) : nil)
        return MeetingPairing(key: pairingKey, deviceId: device)
    }

    // A paired phone can learn the Mac's install ID after recording started.
    // Its original daemon-minted device ID remains valid for that migration.
    func matches(key: String, deviceId: String?) -> Bool {
        guard !pairingKey.isEmpty else { return false }
        if let expected = self.deviceId, expected != deviceId.flatMap(UUID.init(uuidString:)) { return false }
        if pairingKey == key { return true }
        guard let deviceId, !deviceId.isEmpty, key.hasPrefix("hub:") else { return false }
        return pairingKey == "dev:\(deviceId)"
    }

    static func validProject(_ id: String) -> Bool {
        !id.isEmpty && id.utf8.count <= 128 && id.utf8.allSatisfy {
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 45 || $0 == 95
        }
    }
}

/// The only durable return path for a completed meeting. Keep content (even
/// the project and person's names) out of this record. Re-read it from the
/// verified Mac. startedAt keeps a slow older retry from replacing a newer save.
struct MeetingBookmark: Identifiable, Codable, Equatable {
    let id: UUID
    let projectId: String
    let noteId: String
    let pairing: MeetingPairing
    let contactId: UUID?
    let startedAt: Date

    init?(recording: CapturedRecording, noteId: String, receipt: MeetingReceipt, pairing: MeetingPairing) {
        guard recording.kind == .meeting, recording.isReadyToFile,
              let projectId = recording.projectId, recording.canSend(to: pairing),
              receipt.matches(recording: recording.id, project: projectId, note: noteId) else { return nil }
        id = recording.id
        self.projectId = projectId
        self.noteId = noteId
        self.pairing = pairing
        self.contactId = recording.destination?.attendee.flatMap { UUID(uuidString: $0.entityUuid) }
        startedAt = recording.startedAt
        guard isValid else { return nil }
    }

    var isValid: Bool {
        pairing.isValid && MeetingDestination.validProject(projectId)
            && noteId.hasPrefix("mn-") && noteId.utf8.count == 35
            && noteId.utf8.dropFirst(3).allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}

/// Recovered audio can be explicitly assigned to a project as a quick note.
/// Its stable URL keeps a lost reply from turning one recording into two notes.
struct QuickNoteFiling: Encodable {
    let path: String
    let title: String
    let body: String

    private enum CodingKeys: CodingKey { case title, body }

    init?(_ recording: CapturedRecording) {
        guard recording.kind == .note, recording.isReadyToFile, let project = recording.projectId,
              let pairing = recording.destination?.pairing, recording.canSend(to: pairing) else { return nil }
        path = "/api/projects/\(project)/recordings/\(recording.id.uuidString.lowercased())/note"
        title = CaptureText.noteTitle(startedAt: recording.startedAt)
        body = recording.transcript
    }
}

/// The request is derived from the persisted recording. A dropped HTTP reply
/// must not create another transcript, another CRM entry or another set of cards.
struct MeetingFiling: Encodable {
    struct Metadata: Encodable {
        let startedAt: String
        let endedAt: String?
        let sides = "mic"
        let attendees: [MeetingDestination.Attendee]?
    }

    let title: String
    let body: String
    let kind = "meeting"
    let expectedProjectId: String
    let recordingId: String
    let meeting: Metadata

    init?(_ recording: CapturedRecording) {
        guard recording.kind == .meeting, recording.isReadyToFile, let project = recording.projectId,
              MeetingDestination.validProject(project),
              recording.destination.map({ $0.projectId == project && !$0.pairingKey.isEmpty }) ?? true,
              recording.destination?.attendee?.isValid != false else { return nil }
        expectedProjectId = project
        recordingId = recording.id.uuidString.lowercased()
        title = CaptureText.meetingTitle(startedAt: recording.startedAt)
        // Keep spoken text in the transcript field even when it contains the
        // desktop recorder's headings. No part of the audio is a typed note.
        let transcript = recording.transcript
        body = transcript.contains("## Your notes") ? "## Your notes\n\n## Transcript\n\n" + transcript : transcript
        let iso = ISO8601DateFormatter()
        meeting = Metadata(
            startedAt: iso.string(from: recording.startedAt),
            endedAt: recording.endedAt.flatMap { $0 >= recording.startedAt ? iso.string(from: $0) : nil },
            attendees: recording.destination?.attendee.map { [$0] }
        )
    }
}

/// A receipt is usable only for the exact note and recording that requested it.
struct MeetingReceipt: Decodable, Equatable {
    let recordingId: String
    let projectId: String
    let noteId: String
    let status: String
    let cardIds: [String]
    let idempotentRecording: Bool
    let truncated: Bool

    func matches(recording: UUID, project: String, note: String) -> Bool {
        idempotentRecording && recordingId == recording.uuidString.lowercased()
            && projectId == project && !note.isEmpty && noteId == note
    }

    var statusLine: String {
        switch status {
        case "pending": return "Write-up queued on your Mac."
        case "running": return "Preparing notes and follow-ups."
        case "completed":
            let count = Set(cardIds.filter { !$0.isEmpty }).count
            let cards = count == 0 ? "No board cards reported." : "\(count) proposed follow-up\(count == 1 ? "" : "s") on the board."
            return cards + (truncated ? " Check the shortened write-up on your Mac." : "")
        case "failed": return "Write-up failed. Open the meeting on your Mac to retry."
        case "skipped": return "Write-up skipped. Review the transcript on your Mac."
        default: return "Write-up status unavailable."
        }
    }
}

/// A read-only view of one completed write-up. The meeting endpoint also
/// returns historical proposals. Only the cards on the matching receipt
/// belong here, and drafts never become actions or durable queue entries.
struct MeetingReview {
    struct Preparation: Decodable {
        let evidence: String
        let steps: [String]

        private enum Keys: String, CodingKey { case evidence, steps }
        init(from decoder: Decoder) {
            // Malformed optional material should never hide the card itself.
            let fields = try? decoder.container(keyedBy: Keys.self)
            evidence = (try? fields?.decode(String.self, forKey: .evidence)) ?? ""
            steps = (try? fields?.decode([String].self, forKey: .steps)) ?? []
        }

        var isValid: Bool {
            func validLine(_ text: String, length: ClosedRange<Int>) -> Bool {
                length.contains(text.unicodeScalars.count)
                    && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    && text.rangeOfCharacter(from: .controlCharacters) == nil
                    && text.rangeOfCharacter(from: CharacterSet(charactersIn: "<>\u{0060}")) == nil
                    && !text.contains("://")
            }
            return validLine(evidence, length: 12...200) && (1...3).contains(steps.count)
                && steps.allSatisfy { validLine($0, length: 1...160) }
                && Set(steps).count == steps.count
        }
    }

    struct FollowUp: Identifiable {
        let id: String
        let title: String
        let closed: Bool
        let draft: String?
        let preparation: Preparation?
    }

    let cards: [FollowUp]
    let contactConfirmed: Bool
    let contactName: String?
    let projectName: String?

    init?(data: Data, receipt: MeetingReceipt, attendee: MeetingDestination.Attendee?) throws {
        try self.init(data: data, receipt: receipt, contactId: attendee?.entityUuid)
    }

    init?(data: Data, receipt: MeetingReceipt, contactId: String?) throws {
        struct Person: Decodable { let personMeetingId: String; let entityUuid: String; let displayName: String? }
        struct Card: Decodable {
            let id: String
            let title: String
            let status: String
            let archived: Bool
            let superseded: Bool
            let draft: String?
            let preparation: Preparation?
        }
        struct Detail: Decodable {
            let id: String
            let projectId: String
            let projectName: String?
            let noteId: String
            let receipt: MeetingReceipt?
            let people: [Person]
            let cards: [Card]
        }

        let detail = try JSONDecoder().decode(Detail.self, from: data)
        guard receipt.status == "completed", receipt.idempotentRecording,
              detail.id == receipt.recordingId, detail.projectId == receipt.projectId,
              detail.noteId == receipt.noteId, let latest = detail.receipt,
              latest.status == "completed", latest.idempotentRecording,
              latest.recordingId == detail.id, latest.projectId == detail.projectId,
              latest.noteId == detail.noteId, Set(latest.cardIds) == Set(receipt.cardIds) else { return nil }

        projectName = detail.projectName
        let linked = detail.people.first { $0.entityUuid == contactId && !$0.personMeetingId.isEmpty }
        contactConfirmed = linked != nil
        contactName = linked?.displayName
        let rows = Dictionary(grouping: detail.cards, by: \.id)
        var seen = Set<String>()
        // Match the server's MAX_MEETING_TODOS limit. Never pick between
        // two conflicting rows with the same ID or infer an unknown status.
        cards = latest.cardIds.prefix(20).compactMap { id in
            guard !id.isEmpty, seen.insert(id).inserted,
                  let matches = rows[id], matches.count == 1, let row = matches.first,
                  !row.archived, !row.superseded, row.status == "open" || row.status == "done",
                  !row.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
            let draft = row.draft?.trimmingCharacters(in: .whitespacesAndNewlines)
            return FollowUp(id: id, title: row.title, closed: row.status == "done",
                draft: row.status == "open" && draft?.isEmpty == false ? draft : nil,
                preparation: row.status == "open" && row.preparation?.isValid == true ? row.preparation : nil)
        }
    }
}

/// One recording: the audio, where it is going, and how far it has got.
struct CapturedRecording: Codable, Identifiable, Equatable {
    let id: UUID
    let kind: RecordingKind
    let startedAt: Date
    var endedAt: Date?
    var destination: MeetingDestination?
    /// Chosen BEFORE recording for meetings, so a recording that survives a
    /// crash already knows where it belongs. A quick note may have none yet.
    var projectId: String?
    var projectName: String?
    /// No further segments will be appended (the user stopped, or a relaunch
    /// found a recording whose process is gone).
    var isClosed: Bool
    var segments: [CapturedSegment]
    /// Set once the note has landed on the hub. A recording with a note id has
    /// nothing left to do.
    var savedNoteId: String?
    var lastError: String?
    /// Ambiguous on-disk segments stay local until their identity is clear.
    var recoveryBlocked: Bool?
    /// An undecodable row can be the only copy of a transcript. Keep it
    /// under the queue's file protection and local deletion policy, never
    /// as a destination, a segment to upload or part of a note.
    fileprivate var unreadableManifest: Data?
    var hasUnreadableManifest: Bool { unreadableManifest != nil }

    fileprivate static func heldManifest(_ bytes: Data, id: UUID = UUID(), date: Date = Date()) -> CapturedRecording {
        var local = CapturedRecording(id: id, kind: .note, startedAt: date, isClosed: true)
        local.recoveryBlocked = true
        local.unreadableManifest = bytes
        return local
    }

    init(
        id: UUID = UUID(),
        kind: RecordingKind,
        startedAt: Date,
        projectId: String? = nil,
        projectName: String? = nil,
        isClosed: Bool = false,
        segments: [CapturedSegment] = [],
        savedNoteId: String? = nil,
        lastError: String? = nil
    ) {
        self.id = id
        self.kind = kind
        self.startedAt = startedAt
        self.projectId = projectId
        self.projectName = projectName
        self.isClosed = isClosed
        self.segments = segments
        self.savedNoteId = savedNoteId
        self.lastError = lastError
    }
}

// ── The state machine: pure, and the part the regression tests pin ───────────

extension CapturedRecording {
    var ordered: [CapturedSegment] { segments.sorted { $0.index < $1.index } }

    var duration: TimeInterval { segments.reduce(0) { $0 + $1.duration } }

    var sentCount: Int { segments.filter(\.hasTranscript).count }

    /// Every delayed upload needs both an exact target and an active device claim.
    func canSend(to pairing: MeetingPairing) -> Bool {
        guard recoveryBlocked != true, let projectId, MeetingDestination.validProject(projectId),
              let destination, destination.projectId == projectId,
              destination.attendee?.isValid != false,
              destination.pairing?.matches(pairing) == true else { return false }
        return kind == .meeting || destination.attendee == nil
    }

    /// A recovered or pre-binding capture never opts itself into a new
    /// pairing. Older hub-bound items require the original hub AND an
    /// explicit confirmation. A different device ID stays held.
    func canConfirm(on pairing: MeetingPairing) -> Bool {
        guard recoveryBlocked != true, isClosed, savedNoteId == nil, pairing.isValid else { return false }
        guard let destination else { return true }
        guard destination.deviceId == nil, destination.pairing == nil,
              destination.projectId == projectId else { return false }
        return destination.pairingKey == pairing.key || destination.pairingKey.hasPrefix("host:")
    }

    /// The local-only list never exposes a prior project, contact or text.
    /// Items here have no transfer or retarget action.
    func heldLocally(for pairing: MeetingPairing?) -> Bool {
        guard isClosed, !isFinished else { return false }
        guard let pairing else { return true }
        return !canSend(to: pairing) && !canConfirm(on: pairing)
    }

    var waitingCount: Int { segments.filter { $0.state == .pending || $0.state == .uploading }.count }

    var unheardCount: Int { segments.filter { $0.state == .pending && $0.needsRetry == true }.count }

    /// A silent response holds that piece for review. Later pieces may keep
    /// transcribing, but no partial note is filed without a separate choice.
    var nextToSend: CapturedSegment? {
        guard recoveryBlocked != true, savedNoteId == nil else { return nil }
        return segments.filter { $0.state == .pending && $0.needsRetry != true }.min { $0.index < $1.index }
    }

    /// Nothing left in flight: every segment has either transcribed or been
    /// explicitly given up on.
    var isDrained: Bool {
        !segments.isEmpty && segments.allSatisfy { $0.hasTranscript || $0.state == .skipped }
    }

    /// Any real words at all. A recording of only gap markers is not a note.
    var hasWords: Bool { segments.contains(where: \.hasTranscript) }

    /// The note body: transcribed segments in index order, with a gap marker
    /// where the user gave up on one. Recovered and live recordings compose
    /// identically — a recovered transcript must never read differently.
    var transcript: String {
        ordered.compactMap { seg -> String? in
            switch seg.state {
            case .sent:
                let t = (seg.transcript ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                return t.isEmpty ? nil : t
            case .skipped:
                return CaptureText.gapMarker
            case .pending, .uploading:
                return nil
            }
        }
        .joined(separator: " ")
        .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Ready for the note to be written to the hub.
    var isReadyToFile: Bool {
        recoveryBlocked != true && isClosed && savedNoteId == nil && isDrained && hasWords && projectId != nil
    }

    /// Everything done — the note is filed and no audio is being held back.
    /// Only such a recording may be removed from the queue automatically.
    var isFinished: Bool {
        recoveryBlocked != true && savedNoteId != nil && !segments.contains { $0.holdsAudio }
    }

    /// The ONLY sanctioned answer to "which audio files may be deleted".
    /// Everything else in the app asks this; nothing else decides.
    var deletableFilenames: [String] {
        segments.filter { !$0.holdsAudio }.map(\.filename)
    }

    // ── Transitions ──────────────────────────────────────────────────────────

    mutating func apply(_ change: (inout CapturedSegment) -> Void, to segmentId: UUID) {
        guard let i = segments.firstIndex(where: { $0.id == segmentId }) else { return }
        change(&segments[i])
    }

    mutating func markUploading(_ segmentId: UUID) {
        apply({ seg in
            guard seg.state == .pending, seg.needsRetry != true else { return }
            seg.state = .uploading
            seg.attempts += 1
        }, to: segmentId)
    }

    /// The hub took this segment. The transcript is recorded here; the audio
    /// file is deleted by the store only AFTER this state has been persisted.
    mutating func markSent(_ segmentId: UUID, transcript: String) {
        apply({ seg in
            guard seg.state == .uploading || seg.state == .pending else { return }
            let hasWords = !transcript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            seg.state = hasWords ? .sent : .pending
            seg.needsRetry = hasWords ? nil : true
            seg.transcript = hasWords ? transcript : nil
            seg.lastError = nil
        }, to: segmentId)
        lastError = nil
    }

    mutating func retryUnheard() {
        for i in segments.indices where segments[i].state == .pending {
            segments[i].needsRetry = nil
        }
    }

    /// The upload failed. Back to `pending` — never to a terminal state, and
    /// never anywhere that would let the audio be deleted.
    mutating func markFailed(_ segmentId: UUID, error: String) {
        apply({ seg in
            guard seg.state == .uploading || seg.state == .pending else { return }
            seg.state = .pending
            seg.lastError = error
        }, to: segmentId)
        lastError = error
    }

    /// The user chose to file what transcribed and stop retrying the rest. The
    /// audio stays on disk: giving up on the transcript is not giving up on
    /// the recording.
    mutating func skipRemaining() {
        for i in segments.indices where segments[i].state == .pending || segments[i].state == .uploading {
            segments[i].state = .skipped
        }
    }

    /// A process that died mid-upload leaves `uploading` segments nobody would
    /// retry. Run at launch, before anything reads `nextToSend`.
    mutating func recoverInterruptedUploads() {
        for i in segments.indices {
            if segments[i].state == .uploading {
                segments[i].state = .pending
            } else if segments[i].state == .sent && !segments[i].hasTranscript {
                // Older versions accepted an empty transcription as sent.
                // Never treat it as a successful completion on upgrade.
                segments[i].state = .pending
                segments[i].needsRetry = true
                segments[i].transcript = nil
            }
        }
    }
}

/// What happens to a composer's clip.
///
/// This is the decision the lost meeting turned on, lifted out of the view so
/// it can be stated once and tested. The old code was, in effect,
/// `.deleteNow` unconditionally — a `defer` that could not tell success from
/// failure. The conditions under which a clip may be deleted are written here
/// and nowhere else.
enum ClipDisposition: Equatable, Sendable {
    case deleteNow
    case retainForRetry
}

/// How a clip ended in one of the three composers: the Dictate tab, the note
/// composer and the microphone in the chat. They report; the policy decides.
enum ClipOutcome: CaseIterable, Sendable {
    /// The Mac has created the note that holds the words.
    case wordsSaved
    /// The words are in the chat's text field, in front of the owner.
    case wordsInChatField
    /// The owner threw the recording away.
    case discarded
    /// No answer, a time-out, a refusal, or no dictation model on the Mac.
    case notTranscribed
    /// The Mac answered without words. Another try may still find some.
    case nothingHeard
    /// The screen went away before the words were saved.
    case screenClosed
}

enum RetentionPolicy {
    /// A transcript alone releases nothing: until it is saved or handed over
    /// it exists only on a screen that can close, or die with the app.
    static func disposition(after outcome: ClipOutcome) -> ClipDisposition {
        switch outcome {
        case .wordsSaved, .wordsInChatField, .discarded: return .deleteNow
        case .notTranscribed, .nothingHeard, .screenClosed: return .retainForRetry
        }
    }
}

// ── The store: the manifest and the audio, on disk ───────────────────────────

/// The durable side of the queue. `@MainActor` because every caller is UI, and
/// because a single owner is what makes "persist, then delete" an order rather
/// than a race.
@MainActor
final class RecordingStore: ObservableObject {
    static let shared = RecordingStore()

    /// Newest last. Published so "N recordings waiting to send" is never a
    /// number somebody remembered to refresh.
    @Published private(set) var recordings: [CapturedRecording] = []

    let root: URL
    private let manifestURL: URL
    /// An unreadable protected manifest may become available after unlock.
    /// Never overwrite it with a transient empty view of the queue.
    private var manifestUnavailable = false

    /// `root` is injectable so tests run against a temp directory instead of
    /// the real Application Support.
    init(root: URL? = nil) {
        let base = root ?? Self.defaultRoot()
        self.root = base
        self.manifestURL = base.appendingPathComponent("manifest.json")
        try? Self.makeDirectory(base)
        load()
    }

    /// Application Support — durable, backed up, and NOT the temporary
    /// directory iOS is free to empty whenever it likes. The `defer`-deleted
    /// clip that started all this lived in the temporary directory; even
    /// without the `defer` it was never safe there.
    static func defaultRoot() -> URL {
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        return support.appendingPathComponent("Recordings", isDirectory: true)
    }

    /// Recording must keep working with the phone face-down and locked, so the
    /// directory is created with the protection class that stays readable
    /// after the first unlock. `.complete` would make the recorder fail the
    /// moment the screen went dark — the exact scenario this feature is for.
    private static func makeDirectory(_ url: URL) throws {
        try FileManager.default.createDirectory(
            at: url,
            withIntermediateDirectories: true,
            attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        )
    }

    // ── Paths ────────────────────────────────────────────────────────────────

    func directory(for recordingId: UUID) -> URL {
        root.appendingPathComponent(recordingId.uuidString, isDirectory: true)
    }

    func audioURL(recordingId: UUID, filename: String) -> URL {
        directory(for: recordingId).appendingPathComponent(filename)
    }

    func audioURL(recordingId: UUID, segment: CapturedSegment) -> URL {
        audioURL(recordingId: recordingId, filename: segment.filename)
    }

    /// Where a clip is written while it is recorded, and where it stays while
    /// it is uploaded and its words wait to be saved.
    ///
    /// It lives inside the durable root rather than in the temporary
    /// directory, so the answer to "what happens if the app dies here" is
    /// "the file is still there at launch" instead of "iOS may have emptied
    /// the directory". `recoverAfterLaunch` adopts anything left behind.
    var stagingDirectory: URL { root.appendingPathComponent(Self.stagingFolder, isDirectory: true) }
    static let stagingFolder = "staging"
    /// Filename prefix of a segment the recorder is still writing. It becomes
    /// `segment-NNNN` once adopted, so the two are told apart on sight — which
    /// is what lets launch recovery find the piece a kill left behind.
    static let inProgressPrefix = "recording-"

    func stageURL(fileExtension: String) -> URL {
        try? Self.makeDirectory(stagingDirectory)
        return stagingDirectory.appendingPathComponent("clip-\(UUID().uuidString).\(fileExtension)")
    }

    /// Keep a clip whose words are not safe yet. It becomes a closed,
    /// project-less recording in the queue: visible, retryable, and deletable
    /// by nobody but the user.
    ///
    /// This is the replacement for the `defer { try? removeItem(at: url) }`
    /// that destroyed a meeting on 2026-08-18. The failure path now KEEPS.
    @discardableResult
    func keepStranded(clipAt url: URL, kind: RecordingKind = .note, startedAt: Date = Date()) -> UUID? {
        guard FileManager.default.fileExists(atPath: url.path) else { return nil }
        // An app that died while recording left a header that says "empty",
        // and the Mac refuses such a file. `reconcile` repairs only files the
        // manifest does not list yet, and this one is listed from here on.
        if url.pathExtension == "wav" { WavInspector.repairHeaderIfNeeded(at: url) }
        let recording = begin(kind: kind, startedAt: startedAt)
        do {
            _ = try adopt(fileAt: url, into: recording.id, index: 0, duration: WavInspector.duration(at: url) ?? 0)
            close(recording.id)
            return recording.id
        } catch {
            // Could not move it — leave the file exactly where it is and drop
            // the empty manifest entry. An un-adopted file can be recovered;
            // a deleted one cannot.
            recordings.removeAll { $0.id == recording.id }
            persist()
            return nil
        }
    }

    /// Dispose of a staged clip according to the retention policy. Harmless on
    /// a clip that is already gone, so a late answer to an upload may still
    /// report on a clip the owner has discarded.
    func retire(clipAt url: URL, after outcome: ClipOutcome, kind: RecordingKind = .note, startedAt: Date = Date()) {
        switch RetentionPolicy.disposition(after: outcome) {
        case .deleteNow:
            try? FileManager.default.removeItem(at: url)
        case .retainForRetry:
            keepStranded(clipAt: url, kind: kind, startedAt: startedAt)
        }
    }

    // ── Reading ──────────────────────────────────────────────────────────────

    func recording(_ id: UUID) -> CapturedRecording? { recordings.first { $0.id == id } }

    /// Recordings with anything still to do — the "N waiting to send" list.
    var unfinished: [CapturedRecording] { recordings.filter { !$0.isFinished } }

    /// Segments of audio that exist only on this phone, across everything.
    var segmentsWaiting: Int { recordings.reduce(0) { $0 + $1.waitingCount } }

    /// Recordings that still hold audio the hub has never seen.
    var recordingsWaiting: Int { recordings.filter { $0.waitingCount > 0 }.count }

    // ── Writing ──────────────────────────────────────────────────────────────

    @discardableResult
    func begin(
        kind: RecordingKind,
        startedAt: Date = Date(),
        projectId: String? = nil,
        projectName: String? = nil,
        destination: MeetingDestination? = nil
    ) -> CapturedRecording {
        var rec = CapturedRecording(
            kind: kind, startedAt: startedAt,
            projectId: projectId, projectName: projectName
        )
        if kind == .meeting { rec.destination = destination }
        try? Self.makeDirectory(directory(for: rec.id))
        recordings.append(rec)
        persist()
        return rec
    }

    /// Move a finished audio file into the recording's directory and record it
    /// in the manifest. If the process stops between the move and the write,
    /// reconciliation adopts the canonical file at its original index.
    @discardableResult
    func adopt(
        fileAt source: URL,
        into recordingId: UUID,
        index: Int,
        duration: TimeInterval
    ) throws -> CapturedSegment {
        guard let slot = recordings.firstIndex(where: { $0.id == recordingId }) else {
            throw CocoaError(.fileNoSuchFile)
        }
        let dir = directory(for: recordingId)
        try Self.makeDirectory(dir)
        let ext = source.pathExtension.isEmpty ? "m4a" : source.pathExtension
        guard !recordings[slot].isClosed, Self.isRegularAudio(source),
              let filename = Self.segmentName(index: index, ext: ext),
              !recordings[slot].segments.contains(where: { $0.index == index }) else {
            throw CocoaError(.fileWriteInvalidFileName)
        }
        let destination = dir.appendingPathComponent(filename)
        // Never replace an unindexed file left by an interrupted adoption.
        if source.standardizedFileURL != destination.standardizedFileURL {
            try FileManager.default.moveItem(at: source, to: destination)
        }
        let segment = CapturedSegment(index: index, filename: filename, duration: duration)
        recordings[slot].segments.append(segment)
        if !persist() {
            recordings[slot].lastError = "Audio is safe. Free some space on this phone to save progress."
        }
        return segment
    }

    /// Explicitly adopt a legacy item after the owner chooses an exact project.
    /// Never copy a previous contact to a new authorization.
    func confirmTarget(_ id: UUID, projectId: String, projectName: String, pairing: MeetingPairing) {
        guard let recording = recording(id), recording.canConfirm(on: pairing),
              MeetingDestination.validProject(projectId),
              recording.projectId == nil || recording.projectId == projectId else { return }
        mutate(id) {
            $0.projectId = projectId
            $0.projectName = projectName
            $0.destination = pairing.destination(project: projectId)
        }
    }

    func setTarget(_ recordingId: UUID, projectId: String, projectName: String) {
        mutate(recordingId) {
            if $0.projectId != projectId, let original = $0.destination {
                $0.destination = MeetingDestination(projectId: projectId, pairingKey: original.pairingKey, attendee: nil, deviceId: original.deviceId)
            }
            $0.projectId = projectId
            $0.projectName = projectName
        }
    }

    /// The recording is over; no more segments are coming.
    func close(_ recordingId: UUID) {
        guard let i = recordings.firstIndex(where: { $0.id == recordingId }) else { return }
        if !recordings[i].isClosed { recordings[i].endedAt = Date() }
        recordings[i].isClosed = true
        // A failed final move can leave recording-NNNN.wav outside the
        // manifest even when Stop succeeded. Check it before filing a prefix.
        reconcile(i)
        persist()
    }

    /// The last check before a note leaves the phone. Revalidate the on-disk
    /// inventory and persist the exact snapshot the uploader is about to send.
    func prepareToFile(_ id: UUID) -> CapturedRecording? {
        guard let i = recordings.firstIndex(where: { $0.id == id }), recordings[i].isReadyToFile else { return nil }
        reconcile(i)
        guard persist() else {
            recordings[i].lastError = "Couldn’t save the meeting here. Check your phone’s storage."
            return nil
        }
        return recordings[i].isReadyToFile ? recordings[i] : nil
    }

    @discardableResult
    func markUploading(_ recordingId: UUID, segment segmentId: UUID) -> Bool {
        guard let i = recordings.firstIndex(where: { $0.id == recordingId }),
              recordings[i].nextToSend?.id == segmentId else { return false }
        recordings[i].markUploading(segmentId)
        guard persist() else {
            recordings[i].markFailed(segmentId, error: "Couldn’t save progress. Check your phone’s storage.")
            return false
        }
        return true
    }

    /// Recheck the claim and the exact regular file immediately before
    /// reading audio. An interrupted write can never authorize a transfer.
    func beginUpload(_ id: UUID, segment: CapturedSegment, pairing: MeetingPairing) -> Data? {
        guard let item = recording(id), item.canSend(to: pairing),
              item.nextToSend == segment, Self.isCanonical(segment) else { return nil }
        let url = audioURL(recordingId: id, segment: segment)
        guard Self.isRegularAudio(url), let audio = try? Data(contentsOf: url, options: [.mappedIfSafe]) else {
            markFailed(id, segment: segment.id, error: "This piece of audio isn’t available on this phone.")
            return nil
        }
        return markUploading(id, segment: segment.id) ? audio : nil
    }

    /// The hub confirmed receipt. Transcript first (persisted), audio second —
    /// in that order, so a crash in between costs a stale file, never words.
    @discardableResult
    func confirmSent(_ recordingId: UUID, segment segmentId: UUID, transcript: String) -> Bool {
        guard let slot = recordings.firstIndex(where: { $0.id == recordingId }),
              let seg = recordings[slot].segments.first(where: { $0.id == segmentId }),
              seg.state == .pending || seg.state == .uploading,
              Self.isCanonical(seg), recordings[slot].recoveryBlocked != true
        else { return false }
        recordings[slot].markSent(segmentId, transcript: transcript)
        guard !transcript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            persist()
            return false
        }
        guard persist() else {
            // The server transcribed the segment but the note does not exist
            // yet. Retain the audio and let a later pass retry.
            recordings[slot].apply({ $0 = seg }, to: segmentId)
            recordings[slot].markFailed(segmentId, error: "Couldn’t save the transcript here. The audio is safe. Check your phone’s storage.")
            return false
        }
        // Only now, and only for this exact segment.
        let audio = audioURL(recordingId: recordingId, segment: seg)
        if Self.isRegularAudio(audio) {
            try? FileManager.default.removeItem(at: audio)
        }
        return true
    }

    /// The upload failed. Nothing is deleted, ever, on this path — this is the
    /// line the lost meeting died on.
    func markFailed(_ recordingId: UUID, segment segmentId: UUID, error: String) {
        mutate(recordingId) { $0.markFailed(segmentId, error: error) }
    }

    func retryUnheard(_ recordingId: UUID, pairing: MeetingPairing) {
        guard let recording = recording(recordingId), recording.canSend(to: pairing),
              recording.isClosed, recording.savedNoteId == nil else { return }
        mutate(recordingId) { $0.retryUnheard() }
    }

    func skipRemaining(_ recordingId: UUID) {
        mutate(recordingId) { $0.skipRemaining() }
    }

    func markNoteSaved(_ recordingId: UUID, noteId: String) {
        guard let i = recordings.firstIndex(where: { $0.id == recordingId }), !noteId.isEmpty else { return }
        // The server may already have accepted this exact ID. Keep its
        // receipt even if a late file appears, without sending a second note.
        recordings[i].savedNoteId = noteId
        recordings[i].lastError = nil
        reconcile(i)
        if persist() { retireFinished() }
    }

    func noteError(_ recordingId: UUID, _ message: String?) {
        mutate(recordingId) { $0.lastError = message }
    }

    /// Delete a recording and every byte of its audio. USER-INITIATED ONLY —
    /// nothing in the upload path may call this.
    @discardableResult
    func remove(_ recordingId: UUID) -> Bool {
        guard let i = recordings.firstIndex(where: { $0.id == recordingId }) else { return false }
        let recording = recordings.remove(at: i)
        guard persist() else {
            recordings.insert(recording, at: i)
            return false
        }
        do {
            try FileManager.default.removeItem(at: directory(for: recordingId))
        } catch let error as CocoaError where error.code == .fileNoSuchFile {
            return true
        } catch {
            recordings.insert(recording, at: i)
            persist()
            return false
        }
        return true
    }

    private func mutate(_ recordingId: UUID, _ change: (inout CapturedRecording) -> Void) {
        guard let slot = recordings.firstIndex(where: { $0.id == recordingId }) else { return }
        change(&recordings[slot])
        persist()
    }

    // ── Launch recovery ──────────────────────────────────────────────────────

    /// Recover the manifest and disk together. A missing, corrupt, or older
    /// manifest must never authorize deleting an unreferenced directory.
    func recoverAfterLaunch() {
        guard !manifestUnavailable else { return }
        discoverUnboundAudio()
        for i in recordings.indices {
            recordings[i].recoverInterruptedUploads()
            recordings[i].isClosed = true
            reconcile(i)
        }
        if persist() { retireFinished() }
        adoptStagedClips()
    }

    private static func isRegularAudio(_ url: URL) -> Bool {
        guard let file = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey]) else { return false }
        return file.isRegularFile == true && file.isSymbolicLink == false
    }

    private static func segmentName(index: Int, ext: String) -> String? {
        guard (0...Int(Int32.max)).contains(index), ext == "wav" || ext == "m4a" else { return nil }
        return String(format: "segment-%04ld.%@", index, ext)
    }

    private static func isCanonical(_ segment: CapturedSegment) -> Bool {
        let ext = (segment.filename as NSString).pathExtension
        return segmentName(index: segment.index, ext: ext) == segment.filename
    }

    /// Accept only the recorder's two filename forms. Both name the same
    /// ordinal, even when recorder callbacks arrived out of order.
    private static func audioIndex(_ file: URL) -> Int? {
        let name = file.lastPathComponent
        let prefix = name.hasPrefix(inProgressPrefix) ? inProgressPrefix : "segment-"
        let digits = file.deletingPathExtension().lastPathComponent.dropFirst(prefix.count)
        guard let index = Int(digits), let canonical = segmentName(index: index, ext: file.pathExtension),
              name == prefix + canonical.dropFirst("segment-".count) else { return nil }
        return index
    }

    private func files(in dir: URL) throws -> [URL] {
        let attributes = try dir.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
        guard attributes.isDirectory == true, attributes.isSymbolicLink == false else {
            throw CocoaError(.fileReadUnknown)
        }
        return try FileManager.default.contentsOfDirectory(
            at: dir, includingPropertiesForKeys: [.isRegularFileKey, .isSymbolicLinkKey],
            options: [.skipsHiddenFiles]
        )
    }

    /// A missing parent entry supplies no authority to use a project, a
    /// contact or a pairing. Offer recovered audio as a local note that the
    /// owner can explicitly assign. Never infer permission to create tasks.
    private func discoverUnboundAudio() {
        let known = Set(recordings.map(\.id))
        guard let directories = try? FileManager.default.contentsOfDirectory(
            at: root, includingPropertiesForKeys: [.creationDateKey], options: [.skipsHiddenFiles]
        ) else { return }
        for dir in directories {
            guard let id = UUID(uuidString: dir.lastPathComponent), !known.contains(id),
                  id.uuidString == dir.lastPathComponent,
                  let entries = try? files(in: dir),
                  entries.contains(where: { Self.audioIndex($0) != nil && Self.isRegularAudio($0) })
            else { continue }
            let created = (try? dir.resourceValues(forKeys: [.creationDateKey]))?.creationDate ?? Date()
            recordings.append(CapturedRecording(id: id, kind: .note, startedAt: created, isClosed: true))
        }
    }

    /// Reconcile a closed recording in one pass. Existing entries keep their
    /// IDs and transcripts. New files keep their recorder indices. A crash
    /// before or after renaming the tail therefore reaches the same queue.
    private func reconcile(_ slot: Int) {
        var recording = recordings[slot]
        // Ambiguous manifest rows are not evidence of a segment's state.
        // Keep the folder intact even if it looks like a completed upload.
        guard !recording.hasUnreadableManifest else { return }
        recording.recoveryBlocked = nil
        do {
            let dir = directory(for: recording.id)
            var byName: [String: CapturedSegment] = [:]
            var indexes = Set<Int>()
            var ids = Set<UUID>()
            for segment in recording.segments {
                guard Self.isCanonical(segment), indexes.insert(segment.index).inserted,
                      ids.insert(segment.id).inserted else { throw CocoaError(.fileReadCorruptFile) }
                byName[segment.filename] = segment
            }
            for file in try files(in: dir) {
                guard Self.isRegularAudio(file), let index = Self.audioIndex(file),
                      let name = Self.segmentName(index: index, ext: file.pathExtension)
                else { throw CocoaError(.fileReadCorruptFile) }
                if let existing = byName[file.lastPathComponent] {
                    // A crash after the transcript write may leave its exact
                    // confirmed file. Never queue those words a second time.
                    if existing.hasTranscript { try? FileManager.default.removeItem(at: file) }
                    continue
                }
                if WavInspector.isEmptyStub(at: file) {
                    try? FileManager.default.removeItem(at: file)
                    continue
                }
                guard indexes.insert(index).inserted else { throw CocoaError(.fileReadCorruptFile) }
                let url = dir.appendingPathComponent(name)
                if file.pathExtension == "wav" { WavInspector.repairHeaderIfNeeded(at: file) }
                if name != file.lastPathComponent {
                    try FileManager.default.moveItem(at: file, to: url)
                }
                recording.segments.append(CapturedSegment(index: index, filename: name,
                    duration: WavInspector.duration(at: url) ?? 0))
            }
            // A late tail cannot be appended by posting another note under
            // the same ID. Keep it local and never silently discard it.
            if recording.savedNoteId != nil && recording.waitingCount > 0 {
                recording.recoveryBlocked = true
            }
        } catch let error as CocoaError where recording.isFinished
                    && (error.code == .fileReadNoSuchFile || error.code == .fileNoSuchFile) {
            // A crash may follow rmdir and precede the final manifest write.
            // A confirmed, fully drained row then needs retirement only.
        } catch {
            recording.recoveryBlocked = true
        }
        if recordings[slot] != recording { recordings[slot] = recording }
    }

    /// rmdir is atomic and fails on nonempty directories. Only an explicit
    /// Delete may recursively remove a recording and its remaining bytes.
    private func retireFinished() {
        let finished = recordings.filter(\.isFinished)
        guard !finished.isEmpty else { return }
        for recording in finished {
            let dir = directory(for: recording.id)
            if rmdir(dir.path) == 0 || errno == ENOENT {
                recordings.removeAll { $0.id == recording.id }
            } else if let i = recordings.firstIndex(where: { $0.id == recording.id }) {
                recordings[i].recoveryBlocked = true
            }
        }
        persist()
    }

    /// A clip left in staging belongs to a process that died between recording
    /// it and saving its words. It is kept, not swept — the worst case is a
    /// duplicate note, and the alternative is the failure this whole feature
    /// exists to prevent.
    private func adoptStagedClips() {
        let files = (try? FileManager.default.contentsOfDirectory(
            at: stagingDirectory,
            includingPropertiesForKeys: [.creationDateKey],
            options: [.skipsHiddenFiles]
        )) ?? []
        for file in files where Self.isRegularAudio(file) && file.lastPathComponent.hasPrefix("clip-") {
            let created = (try? file.resourceValues(forKeys: [.creationDateKey]))?.creationDate ?? Date()
            keepStranded(clipAt: file, kind: .note, startedAt: created)
        }
    }

    // A separate file: a corrupt bookmark must never invalidate the queue.
    private var bookmarkURL: URL { root.appendingPathComponent("last-meeting.json") }

    func latestMeeting(for pairing: MeetingPairing) -> MeetingBookmark? {
        guard let data = try? Data(contentsOf: bookmarkURL),
              let bookmark = try? JSONDecoder().decode(MeetingBookmark.self, from: data),
              bookmark.isValid, bookmark.pairing.matches(pairing) else { return nil }
        return bookmark
    }

    func remember(_ bookmark: MeetingBookmark) throws {
        guard bookmark.isValid else { throw CocoaError(.fileWriteInvalidFileName) }
        if let current = latestMeeting(for: bookmark.pairing), current.startedAt > bookmark.startedAt { return }
        let data = try JSONEncoder().encode(bookmark)
        var url = bookmarkURL
        try data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
    }

    // ── Persistence ──────────────────────────────────────────────────────────

    @discardableResult
    private func persist() -> Bool {
        guard !manifestUnavailable else { return false }
        do {
            let encoder = JSONEncoder()
            encoder.dateEncodingStrategy = .iso8601
            let data = try encoder.encode(recordings)
            try data.write(to: manifestURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            return true
        } catch {
            return false
        }
    }

    /// Decode independent rows so one unsupported version cannot erase an
    /// unrelated meeting's words after its audio has already been retired.
    private struct ManifestRow: Decodable {
        private enum Keys: String, CodingKey { case id }
        let id: UUID
        let item: CapturedRecording?

        init(from decoder: Decoder) {
            if let row = try? CapturedRecording(from: decoder) {
                id = row.id
                if let bytes = row.unreadableManifest {
                    // A held row mixed with project data or transcribed
                    // segments is ambiguous. Preserve both without sending.
                    let held = CapturedRecording.heldManifest(bytes, id: row.id, date: row.startedAt)
                    item = row == held ? held : nil
                } else {
                    item = row
                }
            } else {
                id = (try? decoder.container(keyedBy: Keys.self).decode(UUID.self, forKey: .id)) ?? UUID()
                item = nil
            }
        }
    }

    private static func recoverManifest(_ data: Data) -> [CapturedRecording] {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        guard let rows = try? decoder.decode([ManifestRow].self, from: data) else {
            return [.heldManifest(data)]
        }
        let groups = Dictionary(grouping: rows.indices) { rows[$0].id }
        if groups.count == rows.count, rows.allSatisfy({ $0.item != nil }) {
            return rows.compactMap(\.item)
        }
        // Only the damaged rows need opaque storage. In particular, deleting
        // a healthy meeting must not leave its words in a second hidden file.
        guard let objects = try? JSONSerialization.jsonObject(with: data) as? [Any],
              objects.count == rows.count else { return [.heldManifest(data)] }
        var result: [CapturedRecording] = []
        for (index, row) in rows.enumerated() {
            guard let group = groups[row.id], group.first == index else { continue }
            if group.count == 1, let item = row.item {
                result.append(item)
            } else {
                // A duplicate recording ID is ambiguous even when both
                // entries decode. Do not choose whose words or pairing win.
                guard let bytes = try? JSONSerialization.data(withJSONObject: group.map({ objects[$0] }))
                else { return [.heldManifest(data)] }
                result.append(.heldManifest(bytes, id: row.id))
            }
        }
        return result
    }

    private func load() {
        do {
            let attributes = try FileManager.default.attributesOfItem(atPath: manifestURL.path)
            guard attributes[.type] as? FileAttributeType == .typeRegular else {
                manifestUnavailable = true
                return
            }
            recordings = Self.recoverManifest(try Data(contentsOf: manifestURL))
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile || error.code == .fileNoSuchFile {
            // First launch. Any surviving audio still needs explicit assignment.
        } catch {
            manifestUnavailable = true
        }
    }
}
