// Turning what a source app shared into a draft capture.
//
// Pure on purpose. The Share Extension loads each attachment asynchronously
// (that part needs NSItemProvider and cannot be unit tested); everything it
// learns is reduced to `LoadedRepresentation` values and handed to
// `CapturePayloadParser.parse`, which is a plain function. Every malformed
// case - a `javascript:` URL, an empty string, a megabyte of text, nothing at
// all - is therefore a test, not a hope.
//
// Nothing here invents data. A title is only ever the text the source app
// actually shared; an author, caption or comment is never inferred from a URL.

import Foundation

enum CapturePayloadLimits {
    static let maxURLLength = 8_192
    /// Third-party text is cut here and flagged `sharedTextTruncated`.
    static let maxSharedTextLength = 20_000
    /// The owner's note.
    static let maxNoteLength = 2_000
    /// A pasted comment (third party). Input is capped, never silently cut on save.
    static let maxQuotedTextLength = 5_000
}

/// One representation of one attachment, after loading. Failure to load is a
/// value, not an exception, so the parser sees it and can explain it.
enum LoadedRepresentation: Equatable, Sendable {
    case url(String)
    case text(String)
    case failed(String)
}

/// What the sheet shows and what Save will write. Third-party fields are named
/// as such.
struct CaptureDraft: Equatable, Sendable {
    var contentKind: CaptureContentKind
    var originalURL: String? = nil
    var canonicalURL: String? = nil
    /// Third-party.
    var sharedText: String? = nil
    var sharedTextTruncated: Bool = false
}

enum CaptureParseFailure: Error, Equatable, Sendable {
    /// No attachment, or nothing usable in any of them.
    case nothingShared
    /// A URL was shared but not an http(s) one (`file:`, `javascript:`, ...).
    case unsupportedLink(scheme: String?)
    /// Every representation failed to load.
    case unreadable

    var message: String {
        switch self {
        case .nothingShared: "Nothing to save. Share a link or some text."
        case .unsupportedLink: "This kind of link can't be saved. Permagent saves web links and text."
        case .unreadable: "Permagent couldn't read what was shared. Try sharing again."
        }
    }
}

enum CapturePayloadParser {
    /// `items` are all representations of all attachments, in the order the
    /// source app offered them; `contextText` is the extension item's own
    /// accompanying text (a page title, a post caption) when there is one.
    static func parse(_ items: [LoadedRepresentation], contextText: String? = nil) -> Result<CaptureDraft, CaptureParseFailure> {
        var urlStrings: [String] = []
        var texts: [String] = []
        var failures = 0
        for item in items {
            switch item {
            case .url(let s): urlStrings.append(s)
            case .text(let s): texts.append(s)
            case .failed: failures += 1
            }
        }
        if let c = contextText { texts.append(c) }
        let cleanedTexts = texts
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }

        // 1. An explicit URL representation wins. First capturable one.
        var sawUnsupported = false
        var unsupportedScheme: String?
        for raw in urlStrings {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if let url = CaptureURL.parse(trimmed) {
                let text = distinctText(cleanedTexts, from: url.absoluteString)
                return .success(draft(url: trimmed, text: text))
            }
            sawUnsupported = true
            unsupportedScheme = URLComponents(string: trimmed)?.scheme
        }
        // 2. Text that is nothing but a URL ("https://instagram.com/p/x/").
        for t in cleanedTexts where !t.contains(where: \.isWhitespace) {
            if CaptureURL.parse(t) != nil {
                let text = distinctText(cleanedTexts.filter { $0 != t }, from: t)
                return .success(draft(url: t, text: text))
            }
        }
        // 3. Text that CONTAINS a URL: keep the whole text as shared_text and
        //    surface the first link found, which is really in the text.
        if let first = cleanedTexts.first {
            let (capped, truncated) = cap(first)
            let embedded = firstEmbeddedURL(in: first)
            return .success(CaptureDraft(
                contentKind: embedded == nil ? .text : .url,
                originalURL: embedded,
                canonicalURL: embedded.flatMap(CaptureURL.canonical),
                sharedText: capped,
                sharedTextTruncated: truncated
            ))
        }
        if sawUnsupported { return .failure(.unsupportedLink(scheme: unsupportedScheme)) }
        if failures > 0 && items.count == failures { return .failure(.unreadable) }
        return .failure(.nothingShared)
    }

    private static func draft(url: String, text: String?) -> CaptureDraft {
        let (capped, truncated) = text.map(cap) ?? (nil, false)
        return CaptureDraft(
            contentKind: .url,
            originalURL: url,
            canonicalURL: CaptureURL.canonical(url),
            sharedText: capped,
            sharedTextTruncated: truncated
        )
    }

    /// Accompanying text that adds something beyond the URL itself.
    private static func distinctText(_ texts: [String], from url: String) -> String? {
        texts.first { $0 != url && CaptureURL.parse($0) == nil }
    }

    private static func cap(_ s: String) -> (String, Bool) {
        s.count > CapturePayloadLimits.maxSharedTextLength
            ? (String(s.prefix(CapturePayloadLimits.maxSharedTextLength)), true)
            : (s, false)
    }

    private static func firstEmbeddedURL(in text: String) -> String? {
        guard let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue) else { return nil }
        let range = NSRange(text.startIndex..., in: text)
        for m in detector.matches(in: text, options: [], range: range) {
            guard let r = Range(m.range, in: text) else { continue }
            // The substring as it appears in the text, not the detector's re-encoding.
            let found = String(text[r])
            if CaptureURL.parse(found) != nil { return found }
        }
        return nil
    }

    /// The owner's note: trimmed, empty becomes nil, capped.
    static func cleanNote(_ raw: String) -> String? {
        let t = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return t.isEmpty ? nil : String(t.prefix(CapturePayloadLimits.maxNoteLength))
    }

    /// A pasted comment: trimmed, empty becomes nil, capped. Third party.
    static func cleanQuoted(_ raw: String) -> String? {
        let t = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return t.isEmpty ? nil : String(t.prefix(CapturePayloadLimits.maxQuotedTextLength))
    }

    static func record(from draft: CaptureDraft, note: String, intent: CaptureIntent,
                       key: UUID, now: Date, hubBinding: String? = nil, quotedText: String = "") -> CaptureRecord {
        CaptureRecord(
            id: key, idempotencyKey: key, createdAt: now,
            contentKind: draft.contentKind,
            originalURL: draft.originalURL, canonicalURL: draft.canonicalURL,
            sharedText: draft.sharedText, sharedTextTruncated: draft.sharedTextTruncated,
            quotedText: cleanQuoted(quotedText),
            userNote: cleanNote(note), intent: intent,
            hubBinding: hubBinding
        )
    }
}
