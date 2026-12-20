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
// Ordering is by segment index, always. Upload order is transcript order, so
// a slow segment is never overtaken by the one behind it and the note reads in
// speech order rather than arrival order.

import Foundation
import Combine

/// The latest save, without the transcript or a second durable queue. Receipt
/// refreshes are read-only and run only while the meeting screen is visible.
struct FiledMeeting: Identifiable {
    let id: UUID
    let projectId: String
    let projectName: String
    let noteId: String
    let destination: MeetingDestination?
    var receipt: MeetingReceipt?
    var review: MeetingReview?
    var refreshStopped = false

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

    @Published private(set) var lastMeeting: FiledMeeting?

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
        guard !isDraining else { return }
        isDraining = true
        defer { isDraining = false }

        let queue = store.recordings
            .filter { !$0.isFinished }
            .sorted { $0.startedAt < $1.startedAt }

        for recording in queue {
            if Task.isCancelled { return }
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
            if Task.isCancelled { return .done }
            let url = store.audioURL(recordingId: recordingId, segment: segment)

            guard let audio = try? Data(contentsOf: url, options: [.mappedIfSafe]) else {
                // The manifest says there is audio and there is not. Say so
                // rather than retrying forever against a file that is gone.
                store.markFailed(
                    recordingId, segment: segment.id,
                    error: "This segment's audio file is missing from this phone."
                )
                return .rejected
            }

            store.markUploading(recordingId, segment: segment.id)
            do {
                let text = try await APIClient.shared.transcribeSegment(
                    audio, filename: segment.filename, mimeType: "audio/wav", destination: current.destination
                )
                // Persisted here — and only here is the audio deleted.
                store.confirmSent(recordingId, segment: segment.id, transcript: text)
                uploadedThisRun += 1
                lastError = nil
            } catch {
                let message = Self.describe(error)
                store.markFailed(recordingId, segment: segment.id, error: message)
                lastError = message
                return Self.isTransportFailure(error) ? .hubUnreachable : .rejected
            }
        }
        return .done
    }

    /// Every segment is in; write the note.
    private func fileIfReady(recordingId: UUID) async {
        guard let recording = store.recording(recordingId), recording.isReadyToFile,
              let projectId = recording.projectId, filing.insert(recordingId).inserted
        else { return }
        defer { filing.remove(recordingId) }

        do {
            let note: CreatedNote
            if recording.kind == .meeting {
                note = try await APIClient.shared.fileMeeting(recording)
                lastMeeting = FiledMeeting(
                    id: recordingId, projectId: projectId, projectName: recording.projectName ?? projectId,
                    noteId: note.id, destination: recording.destination, receipt: note.triage
                )
            } else {
                note = try await APIClient.shared.createNote(
                    projectId: projectId, title: CaptureText.noteTitle(startedAt: recording.startedAt),
                    body: recording.transcript
                )
            }
            store.markNoteSaved(recordingId, noteId: note.id)
        } catch {
            // The transcript is already durable in the manifest; a failed note
            // save costs a retry, never words.
            store.noteError(recordingId, "Couldn't file the note yet — \(Self.describe(error)) The transcript is safe on this phone.")
        }
    }

    /// Never re-submit a saved transcript while waiting for the board or CRM.
    func trackMeeting(_ id: UUID) async {
        guard var meeting = lastMeeting, meeting.id == id else { return }
        for delay in [1, 2, 4, 8, 15, 30, 60] where meeting.pending {
            do {
                try await Task.sleep(nanoseconds: UInt64(delay) * NSEC_PER_SEC)
                meeting.receipt = try await APIClient.shared.meetingReceipt(meeting)
                meeting.refreshStopped = false
                guard !Task.isCancelled, lastMeeting?.id == id else { return }
                lastMeeting = meeting
            } catch {
                guard !Task.isCancelled, lastMeeting?.id == id else { return }
                if !Self.isTransportFailure(error) { break }
            }
        }
        guard !Task.isCancelled, lastMeeting?.id == id else { return }
        if meeting.receipt?.status == "completed" {
            // A card can be closed or superseded while this screen is away.
            // Never leave an older draft visible during a refresh or on failure.
            meeting.review = nil
            meeting.refreshStopped = false
            lastMeeting = meeting
            meeting.review = try? await APIClient.shared.meetingReview(meeting)
            guard !Task.isCancelled, lastMeeting?.id == id else { return }
            meeting.refreshStopped = meeting.review == nil
        } else {
            meeting.refreshStopped = meeting.pending
        }
        lastMeeting = meeting
    }

    /// File the part that transcribed and stop retrying the rest.
    ///
    /// The desktop recorder's honesty on a partial meeting ("the transcribed
    /// part survived — save it as the meeting note"), made an action. The
    /// skipped segments' AUDIO is kept: giving up on a transcript is not
    /// giving up on the recording, and the user can retry or delete it later.
    func fileWhatTranscribed(recordingId: UUID) async {
        store.skipRemaining(recordingId)
        await fileIfReady(recordingId: recordingId)
    }

    /// Assign a project to a recording that has none — the path a quick note
    /// stranded by a failed upload takes to become a note.
    func setTargetAndDrain(recordingId: UUID, projectId: String, projectName: String) {
        store.setTarget(recordingId, projectId: projectId, projectName: projectName)
        requestDrain()
    }

    // ── Error vocabulary ─────────────────────────────────────────────────────

    /// A failure to REACH the hub, as opposed to the hub answering with a
    /// complaint. The difference decides whether the rest of the queue is
    /// worth attempting in this pass.
    static func isTransportFailure(_ error: Error) -> Bool {
        if error is URLError { return true }
        if case APIError.badStatus(0) = error { return true }
        if case APIError.notPaired = error { return true }
        return false
    }

    static func describe(_ error: Error) -> String {
        switch error {
        case MeetingUploadError.wrongHub:
            return "Reconnect to the Mac you chose for this recording."
        case MeetingUploadError.wrongTarget:
            return "Check the project for this recording."
        case MeetingUploadError.unconfirmed:
            return "The Mac didn't confirm the expected meeting."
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
