// The drain — moving recorded audio off the phone, in order, without ever
// deleting anything the hub has not taken.
//
// Recording and uploading are deliberately separate concerns. The recorder's
// job ends when a finished file is in the store; this file's job is to keep
// trying until the hub has the words, however many hours or reconnections
// that takes. Nothing here can lose audio: every failure path leaves the
// segment `pending` with its file untouched, and the ONLY call that removes a
// file is `RecordingStore.confirmSent`, reached only when the hub answered
// 2xx with a transcript for that exact segment.
//
// Process pieces by index. A silent response holds just that piece for review.
// Assemble the transcript in speech order even when a piece is retried later.

import Foundation
import Combine

#if canImport(UIKit)
import UIKit
#endif

/// Briefly protect a real drain when the owner locks the phone after Stop.
/// The OS can expire this at any time. Retry still starts from the disk queue.
@MainActor
private final class MeetingDrainLease {
    #if canImport(UIKit)
    private var token: UIBackgroundTaskIdentifier = .invalid
    #endif
    init() {
        #if canImport(UIKit)
        token = UIApplication.shared.beginBackgroundTask(withName: "meeting-upload") { [weak self] in
            self?.end()
        }
        #endif
    }

    func end() {
        #if canImport(UIKit)
        guard token != .invalid else { return }
        UIApplication.shared.endBackgroundTask(token)
        token = .invalid
        #endif
    }
}

struct FiledMeeting: Identifiable {
    let bookmark: MeetingBookmark
    var id: UUID { bookmark.id }
    var receipt: MeetingReceipt?
    var review: MeetingReview?
    var problem: String?
    var retryable = false
    var savedLocally = true
    var refreshing = false
    var pending: Bool { receipt?.status == "pending" || receipt?.status == "running" }
}

@MainActor
final class MeetingUploader: ObservableObject {
    static let shared = MeetingUploader()

    /// A pass is running. Not "something is wrong" — just "hands off".
    @Published private(set) var isDraining = false
    /// The last thing that went wrong, in the user's words. Cleared by a
    /// successful segment.
    @Published private(set) var lastError: String?
    /// Segments uploaded in the current app run — proof of life for the UI.
    @Published private(set) var uploadedThisRun = 0

    @Published private(set) var pairing: MeetingPairing?
    @Published private(set) var lastMeeting: FiledMeeting?
    private var pairingRevision = 0
    private var pairingChanges = 0
    private var readRevision = 0

    /// Remove every in-memory detail before a different credential can commit.
    func pairingWillChange() {
        pairingChanges += 1
        pairingRevision += 1
        readRevision += 1
        pairing = nil
        lastMeeting = nil
        lastError = nil
    }

    func pairingDidChange() {
        pairingChanges -= 1
        guard pairingChanges == 0 else { return }
        // An old upload may still be timing out. Refresh presentation now,
        // independently of the serialized audio drain.
        Task { [weak self] in
            await self?.synchronizePairing()
            self?.requestDrain()
        }
    }

    func synchronizePairing() async {
        let revision = pairingRevision
        let current = await APIClient.shared.meetingPairing()
        guard pairingChanges == 0, revision == pairingRevision, !Task.isCancelled, current != pairing else { return }
        readRevision += 1
        lastMeeting = nil
        lastError = nil
        pairing = current
        if let current, let bookmark = store.latestMeeting(for: current) {
            lastMeeting = FiledMeeting(bookmark: bookmark)
        }
    }

    func hideReview() {
        readRevision += 1
        lastMeeting?.review = nil
        lastMeeting?.refreshing = false
    }

    private var drainAgain = false
    private var filing = Set<UUID>()
    private let store: RecordingStore
    private var pass: Task<Void, Never>?

    /// `nil` rather than `.shared` as the default: a default-argument
    /// expression is written outside the initialiser it belongs to, so whether
    /// it may read main-actor state is a question the two compilers this ships
    /// under answer differently. Resolving it in the body — which is
    /// unambiguously main-actor isolated — asks no such question, and the
    /// injection point tests need is unchanged.
    init(store: RecordingStore? = nil) {
        self.store = store ?? RecordingStore.shared
    }

    /// Ask for a drain. Cheap and idempotent — safe to call after every
    /// segment, on foreground, on a retry timer, and at launch.
    func requestDrain() {
        // A stop may add a tail (or a new recording) after the running
        // pass took its snapshot. Coalesce wakeups rather than losing them.
        guard pass == nil else { drainAgain = true; return }
        pass = Task { [weak self] in
            guard let self else { return }
            repeat {
                drainAgain = false
                await drain()
            } while drainAgain && !Task.isCancelled
            pass = nil
        }
    }

    /// One pass over everything unfinished, oldest recording first.
    func drain() async {
        await synchronizePairing()
        guard !isDraining, let pairing else { return }
        let queue = store.recordings
            .filter { $0.canSend(to: pairing) && ($0.nextToSend != nil || $0.isReadyToFile) }
            .sorted { $0.startedAt < $1.startedAt }
        guard !queue.isEmpty else { return }
        let lease = MeetingDrainLease()
        isDraining = true
        defer { lease.end(); isDraining = false }

        for recording in queue {
            if Task.isCancelled || self.pairing != pairing { return }
            switch await send(recordingId: recording.id) {
            case .hubUnreachable:
                // Nothing else will get through either. Stop the pass and
                // leave every byte where it is.
                return
            case .rejected, .done:
                break
            }
            await fileIfReady(recordingId: recording.id)
        }
    }

    private enum PassOutcome { case done, rejected, hubUnreachable }

    /// Upload this recording's outstanding segments, lowest index first.
    private func send(recordingId: UUID) async -> PassOutcome {
        while let current = store.recording(recordingId), let segment = current.nextToSend {
            guard !Task.isCancelled, let pairing, current.canSend(to: pairing),
                  let destination = current.destination else { return .done }
            guard let audio = store.beginUpload(recordingId, segment: segment, pairing: pairing) else {
                return .rejected
            }
            do {
                let text = try await APIClient.shared.transcribeSegment(
                    audio, filename: segment.filename, mimeType: segment.filename.hasSuffix(".m4a") ? "audio/mp4" : "audio/wav",
                    destination: destination
                )
                guard self.pairing == pairing,
                      store.recording(recordingId)?.destination == destination else {
                    store.markFailed(recordingId, segment: segment.id, error: Self.describe(MeetingUploadError.wrongHub))
                    return .rejected
                }
                // Persisted here — and only here is the audio deleted. A
                // silent response waits for review without blocking the tail.
                guard store.confirmSent(recordingId, segment: segment.id, transcript: text) else {
                    if store.recording(recordingId)?.segments.contains(where: {
                        $0.id == segment.id && $0.needsRetry == true
                    }) == true { continue }
                    return .rejected
                }
                uploadedThisRun += 1
                lastError = nil
            } catch {
                let message = Self.describe(error)
                store.markFailed(recordingId, segment: segment.id, error: message)
                if self.pairing == pairing { lastError = message }
                return Self.isTransportFailure(error) ? .hubUnreachable : .rejected
            }
        }
        return .done
    }

    /// Every segment is in. Save the pointer before retiring the recording:
    /// a crash between these writes reuses the same idempotent meeting ID.
    private func fileIfReady(recordingId: UUID) async {
        guard let pairing, let recording = store.prepareToFile(recordingId),
              recording.canSend(to: pairing), filing.insert(recordingId).inserted else { return }
        defer { filing.remove(recordingId) }

        do {
            let note = try await APIClient.shared.fileRecording(recording)
            guard self.pairing == pairing, let current = store.recording(recordingId),
                  current.canSend(to: pairing), current.destination == recording.destination else { return }
            if recording.kind == .meeting {
                guard let receipt = note.triage,
                      let bookmark = MeetingBookmark(recording: recording, noteId: note.id,
                        receipt: receipt, pairing: pairing) else { throw MeetingUploadError.unconfirmed }
                if lastMeeting.map({ $0.bookmark.startedAt <= bookmark.startedAt }) ?? true {
                    var latest = FiledMeeting(bookmark: bookmark, receipt: receipt)
                    do { try store.remember(bookmark) }
                    catch { latest.savedLocally = false }
                    readRevision += 1
                    lastMeeting = latest
                }
            }
            store.markNoteSaved(recordingId, noteId: note.id)
        } catch APIError.badStatus(409) {
            store.noteError(recordingId, "Check the original recording and project on the Mac. The transcript stays on this phone.")
        } catch APIError.badStatus(410) {
            store.noteError(recordingId, "Deleted on the Mac. The transcript stays on this phone.")
        } catch APIError.badStatus(404) where recording.kind == .note {
            store.noteError(recordingId, "Check the Mac app version and project. The transcript stays on this phone.")
        } catch {
            store.noteError(recordingId, "Couldn't file the note yet — \(Self.describe(error)) The transcript is safe on this phone.")
        }
    }

    /// Always begin with a fresh receipt. A regenerate on the Mac may have
    /// changed the cards while the phone was away. Never POST on this path.
    func trackMeeting(_ id: UUID) async {
        guard var meeting = lastMeeting, meeting.id == id, let pairing,
              meeting.bookmark.pairing.matches(pairing) else { return }
        readRevision += 1
        let revision = readRevision
        func current() -> Bool {
            !Task.isCancelled && revision == readRevision && lastMeeting?.id == id && self.pairing == pairing
        }
        meeting.review = nil
        meeting.receipt = nil
        meeting.problem = nil
        meeting.retryable = false
        meeting.refreshing = true
        lastMeeting = meeting
        do {
            for delay in [0, 1, 2, 4, 8, 15, 30, 60] {
                if delay > 0 { try await Task.sleep(nanoseconds: UInt64(delay) * NSEC_PER_SEC) }
                guard current() else { return }
                let receipt = try await APIClient.shared.meetingReceipt(meeting.bookmark)
                guard current() else { return }
                meeting.receipt = receipt
                if !meeting.pending { break }
                lastMeeting = meeting
            }
            if let receipt = meeting.receipt, receipt.status == "completed" {
                meeting.review = try await APIClient.shared.meetingReview(meeting.bookmark, receipt: receipt)
            } else if meeting.pending {
                meeting.problem = "Still preparing follow-ups. Check again in a moment."
            }
        } catch {
            switch error {
            case APIError.badStatus(404), APIError.badStatus(410):
                meeting.problem = "This meeting is no longer available on your Mac."
            case is URLError:
                meeting.retryable = true
                meeting.problem = "Saved on your Mac. Reconnect to review the latest follow-ups."
            default:
                meeting.problem = "Couldn't verify the latest follow-ups. Check your Mac and try again."
            }
        }
        guard current() else { return }
        meeting.refreshing = false
        lastMeeting = meeting
    }

    func retryUnheard(recordingId: UUID) {
        guard !isDraining, let pairing else { return }
        store.retryUnheard(recordingId, pairing: pairing)
        requestDrain()
    }

    /// File only the part the user explicitly chose. Skipped audio stays.
    func fileWhatTranscribed(recordingId: UUID) async {
        guard !isDraining, let pairing, let recording = store.recording(recordingId),
              recording.canSend(to: pairing), recording.isClosed, recording.hasWords else { return }
        store.skipRemaining(recordingId)
        requestDrain()
    }

    func setTargetAndDrain(recordingId: UUID, projectId: String, projectName: String, pairing: MeetingPairing) {
        guard self.pairing == pairing else { return }
        store.confirmTarget(recordingId, projectId: projectId, projectName: projectName, pairing: pairing)
        requestDrain()
    }

    // ── Error vocabulary ─────────────────────────────────────────────────────

    /// A failure to REACH the hub, as opposed to the hub answering with a
    /// complaint. The difference decides whether the rest of the queue is
    /// worth attempting in this pass.
    static func isTransportFailure(_ error: Error) -> Bool {
        if error is URLError { return true }
        switch error {
        case APIError.badStatus(0), APIError.badStatus(503),
             APIError.notPaired, APIError.unauthorized, APIError.dictationUnavailable:
            return true
        default:
            return false
        }
    }

    static func describe(_ error: Error) -> String {
        switch error {
        case MeetingUploadError.wrongHub:
            return "Reconnect to the Mac you chose for this recording."
        case MeetingUploadError.wrongTarget:
            return "Check the project for this recording."
        case MeetingUploadError.unconfirmed:
            return "The Mac didn’t confirm this recording."
        case APIError.notPaired:
            return "This phone isn't paired with a hub yet."
        case APIError.unauthorized:
            return "The hub rejected this phone's pairing — pair again."
        case APIError.dictationUnavailable:
            return "Your hub has no local transcription model set up yet — open the desktop app once."
        case APIError.daemon(let detail):
            return "Your hub couldn't transcribe this segment: \(detail)"
        case APIError.badStatus(let code):
            return "The hub answered \(code)."
        case let urlError as URLError:
            switch urlError.code {
            case .notConnectedToInternet, .networkConnectionLost:
                return "No connection to the hub right now."
            case .cannotFindHost, .dnsLookupFailed:
                return "Couldn't find your hub on the tailnet."
            case .cannotConnectToHost:
                return "Your hub isn't answering — is your Mac awake?"
            case .timedOut:
                return "Your hub took too long to answer."
            default:
                return urlError.localizedDescription
            }
        default:
            return error.localizedDescription
        }
    }
}
