// A saved capture, exactly as the Share Extension wrote it.
//
// Trust boundary (spec section 7), kept in the TYPE rather than in a comment:
//
//   first party  - `userNote`, `intent`: typed by the owner in the share sheet.
//   third party  - `sharedText`, `originalURL`: whatever the source app handed
//                  over. Never treated as an instruction by anything downstream.
//
// The two live in separate fields from day one so no later stage (the hub
// sync, the enricher, the agent tool) has to guess which words were the
// owner's. `canonicalURL` is DERIVED and may be nil; `originalURL` is the
// provenance and is never rewritten.
//
// The extension writes this once and never touches it again. State that
// changes later (synced, enriched, archived) belongs in app-owned files next
// to it, so the extension never does a read-modify-write across processes.
//
// Foundation only: compiled into the app, the Share Extension and the logic
// tests (project.yml).

import Foundation

/// What the owner asked for. Default is `save`. `research` and `task` are a
/// stated wish, not an authorisation: Gate 1 runs nothing on any intent, and
/// later gates route them through the existing approval policy.
enum CaptureIntent: String, Codable, CaseIterable, Sendable {
    case save, research, task, idea

    /// A value this build does not know (written by a newer version) decodes to
    /// `save`: the one intent that causes no work.
    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = CaptureIntent(rawValue: raw) ?? .save
    }

    /// What VoiceOver says: the full phrase, not the chip's short label.
    var spokenLabel: String { self == .save ? "Keep for later" : label }

    var label: String {
        switch self {
        // The owner's spec calls the default "Save for later". On a chip that
        // sits above a button already named "Save", the chip says "Keep".
        case .save: "Keep"
        case .research: "Research"
        case .task: "Task"
        case .idea: "Idea"
        }
    }
}

enum CaptureContentKind: String, Codable, Sendable {
    case url, text
    /// A kind written by a newer build (an image, say). Shown, never dropped.
    case unknown

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = CaptureContentKind(rawValue: raw) ?? .unknown
    }
}

struct CaptureRecord: Codable, Identifiable, Equatable, Sendable {
    static let currentSchema = 1

    var schemaVersion: Int = CaptureRecord.currentSchema
    /// Local id. Equal to the idempotency key until the hub assigns its own.
    var id: UUID
    /// One per Save tap-session. A second write with the same key is refused,
    /// so a double tap cannot create two records. The same URL shared twice is
    /// two submissions and therefore two records (spec 6.3: both intents kept).
    var idempotencyKey: UUID
    var createdAt: Date
    var contentKind: CaptureContentKind
    /// Unmodified, as received.
    var originalURL: String?
    /// Derived (tracking parameters removed). Nil when it cannot be derived
    /// reliably, e.g. a signed URL.
    var canonicalURL: String?
    /// Third-party. Whatever text the source app shared.
    var sharedText: String?
    /// True when `sharedText` was cut at the size cap.
    var sharedTextTruncated: Bool = false
    /// Third-party and UNTRUSTED, like `sharedText`: a comment or passage the
    /// owner pasted from the source ("add a comment you saw"). The owner chose to
    /// keep it, but the words are someone else's; they are never merged into
    /// `userNote` and never read as the owner's instruction. Permagent does not
    /// detect comments in other apps, so this is only ever what was pasted.
    var quotedText: String?
    /// First-party.
    var userNote: String?
    var intent: CaptureIntent
    /// Lifecycle as the EXTENSION knows it. Always `saved` here; enrichment and
    /// agent state are app-owned and do not live in this file.
    var captureStatus: String = "saved"
    /// Which pairing (Mac) this capture was saved under: an opaque, NON-SECRET
    /// identifier the app keeps in the App Group (never the token). Today it is
    /// the per-pairing device id the hub minted at claim time; older records
    /// may hold a legacy `host[:port]` string. Both are just opaque values that
    /// must match exactly. Nil when unpaired or legacy-paired. The extension
    /// stamps it; nothing in Gate 1 acts on it. The Gate 2 drain must never send
    /// a capture to a Mac whose hub install id does not match without asking
    /// (see the audit, "Gate 2: required first step" and the re-pair rules).
    var hubBinding: String?

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case id
        case idempotencyKey = "idempotency_key"
        case createdAt = "created_at"
        case contentKind = "content_kind"
        case originalURL = "original_url"
        case canonicalURL = "canonical_url"
        case sharedText = "shared_text"
        case sharedTextTruncated = "shared_text_truncated"
        case quotedText = "quoted_text"
        case userNote = "user_note"
        case intent
        case captureStatus = "capture_status"
        case hubBinding = "hub_binding"
    }

    /// Host for display, `www.` dropped. Display only: never used to decide anything.
    var sourceHost: String? {
        guard let originalURL else { return nil }
        return CaptureURL.displayHost(originalURL)
    }
}

extension CaptureRecord {
    /// Tolerant decoding. Required fields must be present; everything additive
    /// (`hub_binding` today) decodes to nil when missing, null, or of a type this
    /// build does not understand, so a record from a newer or odd writer is
    /// shown rather than quarantined.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        schemaVersion = (try? c.decodeIfPresent(Int.self, forKey: .schemaVersion)) ?? CaptureRecord.currentSchema
        id = try c.decode(UUID.self, forKey: .id)
        idempotencyKey = try c.decode(UUID.self, forKey: .idempotencyKey)
        createdAt = try c.decode(Date.self, forKey: .createdAt)
        contentKind = (try? c.decode(CaptureContentKind.self, forKey: .contentKind)) ?? .unknown
        originalURL = try c.decodeIfPresent(String.self, forKey: .originalURL)
        canonicalURL = try c.decodeIfPresent(String.self, forKey: .canonicalURL)
        sharedText = try c.decodeIfPresent(String.self, forKey: .sharedText)
        sharedTextTruncated = (try? c.decodeIfPresent(Bool.self, forKey: .sharedTextTruncated)) ?? false
        quotedText = (try? c.decodeIfPresent(String.self, forKey: .quotedText)) ?? nil
        userNote = try c.decodeIfPresent(String.self, forKey: .userNote)
        intent = (try? c.decode(CaptureIntent.self, forKey: .intent)) ?? .save
        captureStatus = (try? c.decodeIfPresent(String.self, forKey: .captureStatus)) ?? "saved"
        hubBinding = (try? c.decodeIfPresent(String.self, forKey: .hubBinding)) ?? nil
    }
}
