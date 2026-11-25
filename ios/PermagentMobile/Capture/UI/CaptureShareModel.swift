// State behind the share sheet. Compiled into the Share Extension (the real
// thing) and into the app (the DEBUG design preview and nothing else).
//
// It never touches `NSExtensionContext`; the extension's view controller loads
// the attachments, hands the results in, and supplies `onFinish` / `onCancel`.
// That keeps this testable and keeps every extension-only API in one file.
//
// Honesty rules: the sheet says "Saved" only after `CaptureStore.save`
// returned. It never shows a Processing state, because in Gate 1 nothing
// processes the capture.

import Foundation
import SwiftUI

@MainActor
final class CaptureShareModel: ObservableObject {
    enum Phase: Equatable {
        case loading
        case ready
        case unsupported(String)
        case saving
        case saved
        case failed(String)
    }

    @Published private(set) var phase: Phase = .loading
    @Published private(set) var draft: CaptureDraft?
    @Published var note = ""
    /// Third-party text the owner pasted ("a comment you saw"). Separate from
    /// `note` end to end.
    @Published var quotedText = ""
    @Published var intent: CaptureIntent = .save
    /// Incremented on each failed save; drives the one-shot shake.
    @Published private(set) var failureCount = 0

    /// One per submission: a double tap on Save is the SAME submission and the
    /// store refuses the second. It changes only when the owner edits the note,
    /// intent or comment after a FAILED attempt (see `save`), so a retry can
    /// never report Saved over a file that holds the older text.
    private(set) var idempotencyKey: UUID
    /// What the last attempt tried to save (owner-authored fields only).
    private struct Attempt: Equatable { var note: String?; var intent: CaptureIntent; var quoted: String? }
    private var lastAttempt: Attempt?
    private let store: @Sendable () -> CaptureStore?
    private let now: @Sendable () -> Date
    private let finishDelay: Duration
    var onFinish: () -> Void = {}
    var onCancel: () -> Void = {}

    init(idempotencyKey: UUID = UUID(),
         store: @escaping @Sendable () -> CaptureStore? = { CaptureStore.appGroup() },
         now: @escaping @Sendable () -> Date = { Date() },
         finishDelay: Duration = .milliseconds(900)) {
        self.idempotencyKey = idempotencyKey
        self.store = store
        self.now = now
        self.finishDelay = finishDelay
    }

    func begin(items: [LoadedRepresentation], contextText: String?) {
        switch CapturePayloadParser.parse(items, contextText: contextText) {
        case .success(let d):
            draft = d
            phase = .ready
        case .failure(let f):
            phase = .unsupported(f.message)
        }
    }

    var canSave: Bool {
        switch phase {
        case .ready, .failed: draft != nil
        default: false
        }
    }

    func save() async {
        guard canSave, let draft else { return }
        phase = .saving
        // If the note, intent or comment changed since a failed attempt, that
        // attempt may already have left a file under the old key (a failed
        // directory sync happens AFTER the rename). Reusing the key would make
        // the retry a "duplicate", report Saved, and silently drop the edit. A
        // new key keeps both: two records beat a lost edit (spec 6.3). Unchanged
        // fields keep the key, so a plain retry stays idempotent.
        let attempt = Attempt(note: CapturePayloadParser.cleanNote(note), intent: intent,
                              quoted: CapturePayloadParser.cleanQuoted(quotedText))
        if let last = lastAttempt, last != attempt { idempotencyKey = UUID() }
        lastAttempt = attempt
        let store = self.store
        let (note, intent, key, at, quoted) = (self.note, self.intent, self.idempotencyKey, now(), self.quotedText)
        let result: Result<CaptureSaveOutcome, CaptureStoreError> = await Task.detached(priority: .userInitiated) {
            guard let store = store() else { return .failure(.containerUnavailable) }
            // Stamped here, in the extension, from the app's non-secret marker:
            // nil when the phone is not paired. Never a token.
            let record = CapturePayloadParser.record(from: draft, note: note, intent: intent, key: key, now: at,
                                                     hubBinding: store.currentHubBinding(), quotedText: quoted)
            do { return .success(try store.save(record)) }
            catch { return .failure(CaptureStore.map(error)) }
        }.value
        switch result {
        case .success:   // created or duplicate: either way the record is on disk
            phase = .saved
            try? await Task.sleep(for: finishDelay)
            onFinish()
        case .failure(let error):
            failureCount += 1
            phase = .failed(error.message)
        }
    }

    func cancel() { onCancel() }

    #if DEBUG
    /// Design-preview only: a model frozen in a given state.
    static func preview(_ phase: Phase, draft: CaptureDraft?, note: String = "", intent: CaptureIntent = .save, quotedText: String = "") -> CaptureShareModel {
        let m = CaptureShareModel()
        m.phase = phase
        m.draft = draft
        m.note = note
        m.intent = intent
        m.quotedText = quotedText
        if case .failed = phase { m.failureCount = 1 }
        return m
    }
    #endif
}
