// Dictate — speak a note on the phone, land it on the hub.
//
// The capture flow, end to end: record (visible pulse + live level meter) →
// the HUB transcribes with its local Whisper (`/api/dictation/transcribe`;
// no cloud STT, ever) → review an editable transcript + proposed to-dos
// (deterministic on-device heuristics, nothing auto-created) → pick a project
// (confirm-first — nothing is written until you choose and tap Save) → the
// note lands via `POST /api/projects/{id}/notes` (the daemon enforces the
// note contract: durable source tag, description-less Brain write) and each
// CONFIRMED to-do becomes a standard card on the project board. If the
// project has no board columns, the to-dos are folded into the note as a
// `## To-dos` checklist instead — honest, never silently dropped.

import SwiftUI
import AVFoundation
import UIKit

// ── Recorder: 16 kHz mono 16-bit WAV, exactly what the hub's Whisper wants ────

@MainActor
final class DictationRecorder: NSObject, ObservableObject, AVAudioRecorderDelegate {
    @Published var isRecording = false
    @Published var elapsed: TimeInterval = 0
    /// Rolling mic-level history (0…1), newest last — drives the live meter.
    @Published var levels: [CGFloat] = Array(repeating: 0, count: 28)

    /// Hard cap: ~10 min of 16 kHz/16-bit mono ≈ 19 MB, safely under the
    /// daemon's 25 MB transcribe ceiling.
    static let maxDuration: TimeInterval = 600

    /// Fires exactly once per clip, when recording ends (user stop OR the
    /// duration cap) with the finished WAV's URL — nil if the clip failed.
    var onFinish: ((URL?) -> Void)?

    private var recorder: AVAudioRecorder?
    private var meterTimer: Timer?
    private var fileURL: URL?

    /// `MainTabs` builds its tabs anew under another agent name. The screen
    /// that started this recording is then gone, and words given to it are lost.
    var screenIsGone: Bool { startedUnder != nil && startedUnder != AgentIdentity.shared.displayName }
    private var startedUnder: String?

    enum MicPermission { case granted, denied }

    func requestPermission() async -> MicPermission {
        await AVAudioApplication.requestRecordPermission() ? .granted : .denied
    }

    func start() throws {
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.record, mode: .spokenAudio)
        try session.setActive(true)

        // Application Support, NOT `FileManager.temporaryDirectory`. iOS is
        // free to empty the temporary directory whenever it likes, so a clip
        // written there was never durable even before the `defer` deleted it.
        // `RecordingStore` sweeps staging at launch and KEEPS whatever it
        // finds, so a crash between recording and transcribing costs nothing.
        let url = RecordingStore.shared.stageURL(fileExtension: "wav")
        // LinearPCM into a .wav container — the one format the hub is measured
        // to decode (see the note at the top of MeetingCapture.swift), and what
        // the desktop composer already sends.
        let settings: [String: Any] = [
            AVFormatIDKey: kAudioFormatLinearPCM,
            AVSampleRateKey: 16_000.0,
            AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 16,
            AVLinearPCMIsFloatKey: false,
            AVLinearPCMIsBigEndianKey: false,
        ]
        let rec = try AVAudioRecorder(url: url, settings: settings)
        rec.delegate = self
        rec.isMeteringEnabled = true
        guard rec.record(forDuration: Self.maxDuration) else {
            rec.deleteRecording()
            teardown()
            throw CocoaError(.fileWriteUnknown)
        }

        recorder = rec
        fileURL = url
        startedUnder = AgentIdentity.shared.displayName
        elapsed = 0
        levels = Array(repeating: 0, count: levels.count)
        isRecording = true
        meterTimer = Timer.scheduledTimer(withTimeInterval: 0.07, repeats: true) { [weak self] timer in
            guard let self else { timer.invalidate(); return }
            Task { @MainActor in self.tick() }
        }
    }

    func stop() { recorder?.stop() }  // completion flows through the delegate

    func cancel() {
        onFinish = nil
        recorder?.delegate = nil
        recorder?.stop()
        recorder?.deleteRecording()
        teardown()
    }

    /// The screen goes away while it records: stop synchronously so the WAV
    /// header is finalised on disk before the view tears down, and queue it.
    func stopAndKeep() {
        guard isRecording else { return }
        let url = fileURL
        onFinish = nil
        recorder?.delegate = nil
        recorder?.stop()
        teardown()
        if let url { RecordingStore.shared.retire(clipAt: url, after: .screenClosed) }
    }

    private func tick() {
        guard let rec = recorder, rec.isRecording else { return }
        if screenIsGone { return stopAndKeep() }
        elapsed = rec.currentTime
        rec.updateMeters()
        // dB (−160…0) → 0…1 with a gentle boost so speech reads visibly.
        let db = rec.averagePower(forChannel: 0)
        let level = min(1, CGFloat(pow(10, db / 20)) * 3.2)
        levels.removeFirst()
        levels.append(level)
    }

    nonisolated func audioRecorderDidFinishRecording(_ recorder: AVAudioRecorder, successfully flag: Bool) {
        Task { @MainActor in
            let url = flag ? self.fileURL : nil
            let finish = self.onFinish
            self.onFinish = nil
            self.teardown()
            finish?(url)
        }
    }

    private func teardown() {
        meterTimer?.invalidate()
        meterTimer = nil
        recorder = nil
        fileURL = nil
        isRecording = false
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}

// ── To-do extraction: deterministic v1, propose-only ─────────────────────────
// Heuristic marker phrases over sentence segments. Every hit is a PROPOSAL the
// user toggles on-device — nothing is created unconfirmed. (LLM extraction is
// a flagged follow-up, deliberately not v1: this path must be predictable.)

enum TodoExtractor {
    /// Markers that introduce an action. Matched case-insensitively; the to-do
    /// text is what FOLLOWS the marker (or the whole sentence for bare labels).
    private static let markers = [
        "i need to", "i have to", "i've got to", "we need to", "we have to",
        "remind me to", "don't forget to", "make sure to", "make sure we",
        "todo", "to do", "to-do", "action item", "next step is to", "next step",
    ]

    static func propose(from transcript: String) -> [String] {
        let sentences = transcript
            .replacingOccurrences(of: "\n", with: ". ")
            .components(separatedBy: CharacterSet(charactersIn: ".!?;"))
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }

        var seen = Set<String>()
        var out: [String] = []
        for sentence in sentences {
            let lower = sentence.lowercased()
            guard let marker = markers.first(where: { lower.contains($0) }) else { continue }
            guard let range = lower.range(of: marker) else { continue }
            var item = String(sentence[range.upperBound...])
                .trimmingCharacters(in: CharacterSet(charactersIn: " ,:–—-"))
            if item.isEmpty { item = sentence }  // bare "action item" style labels
            item = String(item.prefix(120))
            if let first = item.first { item = first.uppercased() + item.dropFirst() }
            let key = item.lowercased()
            if item.count >= 3, !seen.contains(key) {
                seen.insert(key)
                out.append(item)
            }
            if out.count == 10 { break }
        }
        return out
    }
}

// ── The screen ───────────────────────────────────────────────────────────────

struct DictateView: View {
    @ObservedObject private var identity = AgentIdentity.shared
    private enum Phase: Equatable {
        case idle, recording, transcribing, review, saving
        case saved(project: String, cards: Int, todosInNote: Bool)
    }

    private struct ProposedTodo: Identifiable {
        let id = UUID()
        let text: String
        var included = true
    }

    @StateObject private var recorder = DictationRecorder()
    /// Observed so the "waiting to send" count on the meeting row is live
    /// rather than a number somebody remembered to refresh.
    @ObservedObject private var store = RecordingStore.shared
    /// Also observed, so a meeting recording in progress is visible from the
    /// tab the user is most likely to be looking at. The recorder outlives the
    /// meeting screen deliberately; a live recording that is invisible outside
    /// one screen is the same dishonesty as a silent ten-minute stop.
    @ObservedObject private var capture = MeetingCapture.shared
    @ObservedObject private var uploader = MeetingUploader.shared
    @State private var phase: Phase = .idle
    @State private var transcript = ""
    /// The staged recording behind `transcript`, until its note is saved.
    @State private var clip: URL?
    @State private var todos: [ProposedTodo] = []
    @State private var projects: [ProjectSummary] = []
    @State private var chosenProject: ProjectSummary?
    @State private var pickingProject = false
    @State private var errorText: String?
    @State private var micDenied = false
    @State private var recordTaps = 0
    @State private var savedCount = 0
    /// Direction of the next stage change (rule 4): capture -> review -> saved
    /// slide forward; "start over" slides back. Flipped one render BEFORE the
    /// change, because a leaving view keeps the transition it was last drawn with.
    @State private var stageForward = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// Bumped by a failed save only — shakes the review form beside the red text.
    @State private var shakeCount = 0
    @Environment(\.openURL) private var openURL

    var body: some View {
        NavigationStack {
            // One shared frame for the leaving and the entering stage: in a
            // ZStack they overlap on purpose and never stack or jump in height.
            ZStack {
                switch phase {
                case .idle, .recording, .transcribing:
                    captureStage.transition(.directional(forward: stageForward))
                case .review, .saving:
                    reviewStage.transition(.directional(forward: stageForward))
                case .saved(let project, let cards, let inNote):
                    savedStage(project: project, cards: cards, todosInNote: inNote)
                        .transition(.directional(forward: stageForward))
                }
            }
            // Fill BEFORE painting, and let the paint reach the edges.
            // Measured 2026-08-04 from a device screenshot: the outer ~30px
            // each side were pure (0,0,0) — nothing drawn — because the
            // stage's content did not expand, so `.background` only painted
            // as wide as the content and the screen edges stayed bare. Home,
            // whose ScrollView expands naturally, never showed the bars.
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            // The same reading surface the chat page uses (ruled 2026-08-06:
            // this screen follows the chat's design language) — the serif
            // heading below is the page title, so the system bar hides on
            // THIS view only; pushed views (NotesView) keep their own bars.
            .background { AppBackdrop() }
            .toolbar(.hidden, for: .navigationBar)
            .sensoryFeedback(.impact(weight: .medium), trigger: recordTaps)
            .sensoryFeedback(.success, trigger: savedCount)
            // The back slide waits for this: the render that carries
            // `stageForward == false` has happened, so the stage on screen now
            // leaves with the back transition. Acts on the false edge only;
            // restoring `true` must not run the reset again.
            .onChange(of: stageForward) { _, forward in
                if !forward { finishBackReset() }
            }
            // A normal tab switch keeps the recording and the review screen.
            // Only a rebuilt tab bar (agent rename) tears this view down for good.
            .onDisappear {
                guard recorder.screenIsGone else { return }
                recorder.stopAndKeep()
                if let staged = clip {
                    RecordingStore.shared.retire(clipAt: staged, after: .screenClosed)
                    clip = nil
                }
            }
        }
    }

    // ── Stage 1: capture ─────────────────────────────────────────────────────

    private var captureStage: some View {
        VStack(spacing: 26) {
            Spacer()

            // The chat page's quiet opening, in this room: spark, then a
            // display heading — the page speaks softly until you do.
            switch phase {
            case .recording:
                VStack(spacing: 10) {
                    Text(timeString(recorder.elapsed))
                        .font(.manrope(44))
                        .monospacedDigit()
                        .contentTransition(.numericText())
                        .foregroundStyle(ChatSurface.text)
                        .motion(Motion.enter, value: Int(recorder.elapsed))
                    LevelMeter(levels: recorder.levels)
                    Text("Tap stop when you're done. A quick note stops itself at ten minutes — for anything longer, use Record a meeting.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.dim)
                        .multilineTextAlignment(.center).padding(.horizontal, 36)
                }
                .transition(.enterScaleFade)
            case .transcribing:
                VStack(spacing: 14) {
                    ThinkingDots()
                    Text("Listening back…")
                        .font(.chatGreeting)
                        .foregroundStyle(ChatSurface.text.opacity(0.9))
                    Text("Your Mac's local Whisper is transcribing. Audio never leaves your machines.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        .multilineTextAlignment(.center).padding(.horizontal, 40)
                }
                .transition(.enterScaleFade)
            default:
                SparkEmptyState(
                    line: "Something on your mind?",
                    caption: "Speak it; it lands as a note on a project you choose. Say \u{201C}I need to\u{2026}\u{201D} and \(identity.name) proposes it as a to-do."
                )
                .transition(.enterScaleFade)
            }

            ZStack {
                // The visible recording indicator (house rule): breathing rings,
                // not a slapped-on red dot. Honors Reduce Motion via the pulse.
                if phase == .recording {
                    RecordingPulse()
                }
                Button {
                    recordTaps += 1
                    if phase == .recording { recorder.stop() } else { startRecording() }
                } label: {
                    ZStack {
                        Circle()
                            .fill(ChatSurface.spark)
                            .frame(width: 84, height: 84)
                            .shadow(color: Brand.cyanGlow, radius: phase == .recording ? 24 : 10)
                        Image(systemName: phase == .recording ? "stop.fill" : "mic")
                            .font(.system(size: 28, weight: .semibold))
                            .foregroundStyle(ChatSurface.onSpark)
                            .contentTransition(.symbolEffect(.replace))
                    }
                }
                .buttonStyle(.pressable)
                .disabled(phase == .transcribing || capture.isRecording)
                .accessibilityLabel(phase == .recording ? "Stop recording" : "Start recording")
            }
            .frame(height: 140)
            .motion(Motion.expand, value: phase)

            if let errorText {
                VStack(alignment: .leading, spacing: 8) {
                    Text(errorText).font(.brandCaption).foregroundStyle(Brand.danger)
                    if micDenied {
                        Button("Open Settings") {
                            if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
                        }
                        .font(.caption.weight(.semibold)).foregroundStyle(ChatSurface.spark)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(14)
                .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 18, style: .continuous)
                        .strokeBorder(ChatSurface.border, lineWidth: 1)
                )
                .padding(.horizontal, 24)
                .transition(.enterScaleFade)
            }

            Spacer()

            // ── Notes, below the mic ────────────────────────────────────────
            // This tab is now "Notes", and dictation is its FRONT DOOR rather
            // than its whole content: the mic above still starts a note in one
            // tap, and browsing or writing one by hand lives here instead of
            // three levels down under More → Control. Idle only — while
            // recording or transcribing the screen stays single-purpose.
            if phase == .idle {
                VStack(spacing: 10) {
                    NavigationLink { MeetingView() } label: { meetingRow }
                        .buttonStyle(.pressable)
                    NavigationLink { NotesView() } label: { notesRow }
                        .buttonStyle(.pressable)
                }
                .padding(.horizontal, 16)
                .padding(.bottom, 6)
                .transition(.enterScaleFade)
            }

            Spacer()
        }
        .motion(Motion.expand, value: errorText)
        .motion(Motion.expand, value: phase)
    }

    /// The row that opens meeting mode.
    ///
    /// A quick note and an hour-long meeting are different jobs that have been
    /// wearing the same microphone icon. This row is where they part company,
    /// and it carries the count of anything still only on this phone so that
    /// number is never hidden a level down.
    private var meetingRow: some View {
        HStack(spacing: 13) {
            Image(systemName: capture.isRecording ? "record.circle.fill" : "waveform.circle.fill")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(capture.isRecording ? Brand.danger : ChatSurface.spark)
                .frame(width: 34, height: 34)
                .background(ChatSurface.control, in: Circle())
            VStack(alignment: .leading, spacing: 2) {
                Text(capture.isRecording ? "Meeting recording" : (uploader.lastMeeting == nil ? "Record a meeting" : "Meetings"))
                    .font(.brandHeading).foregroundStyle(ChatSurface.text)
                Text(meetingRowCaption)
                    .font(.brandCaption).monospacedDigit()
                    .foregroundStyle(meetingRowTint)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)
            Image(systemName: "chevron.right")
                .font(.caption.weight(.semibold))
                .foregroundStyle(ChatSurface.dim)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 24, style: .continuous)
                .strokeBorder(meetingRowTint == ChatSurface.muted ? ChatSurface.border : meetingRowTint.opacity(0.35), lineWidth: 1)
        )
        .contentShape(RoundedRectangle(cornerRadius: 24, style: .continuous))
    }

    private var waitingCount: Int {
        guard let pairing = uploader.pairing else { return 0 }
        return store.unfinished.filter {
            $0.isClosed && ($0.canSend(to: pairing) || $0.canConfirm(on: pairing))
        }.count
    }

    private var meetingRowCaption: String {
        if capture.isRecording {
            return "\(CaptureText.elapsed(capture.elapsed)) — tap to see it"
        }
        if waitingCount > 0 {
            return "\(waitingCount) recording\(waitingCount == 1 ? "" : "s") to review"
        }
        if uploader.lastMeeting != nil { return "Review the latest meeting and follow-ups" }
        return "Phone on the table. Runs locked, no time limit."
    }

    private var meetingRowTint: Color {
        if capture.isRecording { return Brand.danger }
        if waitingCount > 0 { return Brand.warning }
        return uploader.lastMeeting == nil ? ChatSurface.muted : ChatSurface.spark
    }

    /// The row that opens the notes library — a raised card in the chat
    /// page's language, quiet next to the spark mic.
    private var notesRow: some View {
        HStack(spacing: 13) {
            Image(systemName: "note.text")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(ChatSurface.text)
                .frame(width: 34, height: 34)
                .background(ChatSurface.control, in: Circle())
            VStack(alignment: .leading, spacing: 2) {
                Text("Notes").font(.brandHeading).foregroundStyle(ChatSurface.text)
                Text("Browse your projects, or write one by hand")
                    .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)
            Image(systemName: "chevron.right")
                .font(.caption.weight(.semibold))
                .foregroundStyle(ChatSurface.dim)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 24, style: .continuous)
                .strokeBorder(ChatSurface.border, lineWidth: 1)
        )
        .contentShape(RoundedRectangle(cornerRadius: 24, style: .continuous))
    }

    // ── Stage 2: review + confirm ────────────────────────────────────────────
    // Built from RaisedCard (Theme.swift) — the shared chat-surface card.

    private var reviewStage: some View {
        ScrollView {
            VStack(spacing: 14) {
                // The transcript reads like the page it will become: serif
                // prose, editable in place.
                RaisedCard {
                    Text("YOUR NOTE")
                        .font(.brandLabel).tracking(0.88)
                        .foregroundStyle(ChatSurface.dim)
                    TextEditor(text: $transcript)
                        .font(.chatProse)
                        .foregroundStyle(ChatSurface.text)
                        .tint(ChatSurface.spark)
                        .scrollContentBackground(.hidden)
                        .frame(minHeight: 130, maxHeight: 260)
                    Text("Edit freely — this becomes the note.")
                        .font(.caption2).foregroundStyle(ChatSurface.dim)
                }

                if !todos.isEmpty {
                    RaisedCard {
                        Text("HEARD AS TO-DOS")
                            .font(.brandLabel).tracking(0.88)
                            .foregroundStyle(ChatSurface.spark)
                        Text("Only ticked items are created — as cards on the project board.")
                            .font(.caption2).foregroundStyle(ChatSurface.dim)
                        ForEach($todos) { $todo in
                            Button {
                                Motion.animate(Motion.enter) { todo.included.toggle() }
                            } label: {
                                HStack(spacing: 10) {
                                    Image(systemName: todo.included ? "checkmark.circle.fill" : "circle")
                                        .foregroundStyle(todo.included ? ChatSurface.spark : ChatSurface.dim)
                                    Text(todo.text)
                                        .font(.brandCaption)
                                        .foregroundStyle(todo.included ? ChatSurface.text : ChatSurface.muted)
                                        .strikethrough(!todo.included, color: ChatSurface.dim)
                                        .multilineTextAlignment(.leading)
                                    Spacer()
                                }
                            }
                            .buttonStyle(.pressable)
                        }
                    }
                    .transition(.enterScaleFade)
                }

                // Confirm-first: the note is written nowhere until a project is
                // chosen and Save is tapped.
                RaisedCard {
                    Button { pickingProject = true } label: {
                        HStack(spacing: 12) {
                            Image(systemName: "folder")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(chosenProject == nil ? ChatSurface.dim : ChatSurface.spark)
                                .frame(width: 34, height: 34)
                                .background(ChatSurface.control, in: Circle())
                            VStack(alignment: .leading, spacing: 2) {
                                Text(chosenProject?.name ?? "Choose a project")
                                    .font(.brandHeadline)
                                    .foregroundStyle(chosenProject == nil ? ChatSurface.muted : ChatSurface.text)
                                Text(chosenProject.map { "/\($0.slug)" } ?? "Required — the note lands on its page")
                                    .font(.brandLabel).foregroundStyle(ChatSurface.dim)
                            }
                            Spacer()
                            Image(systemName: "chevron.up.chevron.down")
                                .font(.caption).foregroundStyle(ChatSurface.dim)
                        }
                    }
                    .buttonStyle(.pressable)
                }

                if let errorText {
                    Text(errorText).font(.brandCaption).foregroundStyle(Brand.danger)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .transition(.enterScaleFade)
                }

                SparkCTA(
                    title: phase == .saving ? "Saving…" : saveTitle,
                    systemImage: phase == .saving ? nil : "arrow.up",
                    enabled: canSave
                ) { save() }

                Button("Discard and start over") { reset() }
                    .font(.caption).foregroundStyle(ChatSurface.dim)
                    .padding(.top, 2)
                    // A save that ends after a discard would act on the next take.
                    .disabled(phase == .saving)
            }
            .padding()
            .shake(trigger: shakeCount)
            .motion(Motion.enter, value: errorText)
            .motion(Motion.expand, value: todos.count)
        }
        .scrollDismissesKeyboard(.interactively)
        .sheet(isPresented: $pickingProject) { projectPicker }
    }

    private var saveTitle: String {
        let n = todos.filter(\.included).count
        return n == 0 ? "Save note" : "Save note + \(n) to-do\(n == 1 ? "" : "s")"
    }

    private var canSave: Bool {
        phase == .review && chosenProject != nil &&
        !transcript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var projectPicker: some View {
        NavigationStack {
            List {
                ForEach(projects) { p in
                    Button {
                        chosenProject = p
                        pickingProject = false
                    } label: {
                        HStack(spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(p.name).font(.brandHeadline).foregroundStyle(ChatSurface.text)
                                if !p.description.isEmpty {
                                    Text(p.description).font(.brandCaption)
                                        .foregroundStyle(ChatSurface.muted).lineLimit(1)
                                }
                            }
                            Spacer()
                            if chosenProject == p {
                                Image(systemName: "checkmark").foregroundStyle(ChatSurface.spark)
                            }
                        }
                    }
                    .listRowBackground(Color.clear)
                }
                if projects.isEmpty {
                    Text("No projects yet — create one on your desktop first.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        .listRowBackground(Color.clear)
                }
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            // Fill BEFORE painting, and let the paint reach the edges.
            // Measured 2026-08-04 from a device screenshot: the outer ~30px
            // each side were pure (0,0,0) — nothing drawn — because the
            // stage's content did not expand, so `.background` only painted
            // as wide as the content and the screen edges stayed bare. Home,
            // whose ScrollView expands naturally, never showed the bars.
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(ChatSurface.bg.ignoresSafeArea())
            .navigationTitle("Project")
            .navigationBarTitleDisplayMode(.inline)
        }
        .presentationDetents([.medium, .large])
        .presentationBackground(ChatSurface.bg)
    }

    // ── Stage 3: saved ───────────────────────────────────────────────────────

    private func savedStage(project: String, cards: Int, todosInNote: Bool) -> some View {
        VStack(spacing: 20) {
            Spacer()
            Image(systemName: "checkmark")
                .font(.system(size: 26, weight: .semibold))
                .foregroundStyle(ChatSurface.onSpark)
                .frame(width: 64, height: 64)
                .background(ChatSurface.spark, in: Circle())
            Text("Noted.")
                .font(.chatGreeting)
                .foregroundStyle(ChatSurface.text.opacity(0.9))
            VStack(spacing: 4) {
                Text("Saved to \(project) and indexed into the Brain.")
                if todosInNote {
                    Text("To-dos are in the note as a checklist — that project has no board columns yet.")
                } else if cards > 0 {
                    Text("\(cards) to-do\(cards == 1 ? "" : "s") added to the project board.")
                }
            }
            .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            .multilineTextAlignment(.center).padding(.horizontal, 40)
            SparkCTA(title: "Dictate another", systemImage: "mic") { reset() }
                .padding(.horizontal, 24).padding(.top, 8)
            Spacer()
            Spacer()
        }
    }

    // ── Flow ─────────────────────────────────────────────────────────────────

    private func startRecording() {
        errorText = nil
        micDenied = false
        Task {
            guard await recorder.requestPermission() == .granted else {
                micDenied = true
                errorText = "Microphone access is off for Permagent. Enable it in Settings to dictate."
                return
            }
            guard !capture.isRecording, !recorder.isRecording else { return }
            recorder.onFinish = { url in handleClip(url) }
            do {
                try recorder.start()
                Motion.animate(Motion.expand) { phase = .recording }
            } catch {
                recorder.onFinish = nil
                errorText = "Couldn't start the microphone — close other recording apps and try again."
            }
        }
    }

    private func handleClip(_ url: URL?) {
        guard let url else {
            errorText = "Recording failed — nothing was captured."
            Motion.animate(Motion.enter) { phase = .idle }
            return
        }
        Motion.animate(Motion.enter) { phase = .transcribing }
        Task {
            // THE LOST MEETING (2026-08-18) DIED HERE. This used to be
            // `defer { try? FileManager.default.removeItem(at: url) }`, which
            // ran on the failure path exactly as it ran on the success one:
            // the app reported "couldn't reach your hub" and destroyed the
            // only copy of the audio in the same breath.
            //
            // `RetentionPolicy` decides what deletes a clip, not control flow
            // that cannot tell success from failure. Words that came back are
            // not enough: until `save()` has made the note they exist only on
            // the review screen. So the clip stays staged, and if the app dies
            // there the next launch puts it in the queue. A clip without words
            // goes there at once, where it is visible, retryable, and the
            // user's to delete.
            do {
                let wav = try Data(contentsOf: url)
                let text = try await APIClient.shared.transcribe(wav: wav)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                guard !text.isEmpty else {
                    // The hub took the audio and heard nothing in it. A better
                    // model, or a listen back, may still recover it.
                    RecordingStore.shared.retire(clipAt: url, after: .nothingHeard)
                    errorText = "Didn't catch anything. \(CaptureText.clipKept)"
                    Motion.animate(Motion.enter) { phase = .idle }
                    return
                }
                guard !recorder.screenIsGone else {
                    RecordingStore.shared.retire(clipAt: url, after: .screenClosed)
                    return
                }
                let loadedProjects = (try? await APIClient.shared.projects()) ?? []
                guard !recorder.screenIsGone else {
                    RecordingStore.shared.retire(clipAt: url, after: .screenClosed)
                    return
                }
                clip = url
                transcript = text
                todos = TodoExtractor.propose(from: text).map { ProposedTodo(text: $0) }
                projects = loadedProjects
                stageForward = true
                Motion.animate(Motion.slide) { phase = .review }
            } catch {
                RecordingStore.shared.retire(clipAt: url, after: .notTranscribed)
                errorText = "\(MeetingUploader.describe(error)) \(CaptureText.clipKept)"
                Motion.animate(Motion.enter) { phase = .idle }
            }
        }
    }

    private func save() {
        guard let project = chosenProject, canSave else { return }
        errorText = nil
        Motion.animate(Motion.enter) { phase = .saving }
        Task {
            do {
                let confirmed = todos.filter(\.included).map(\.text)
                var body = transcript.trimmingCharacters(in: .whitespacesAndNewlines)
                var todosInNote = false

                // Card path needs a board; if the project has none, fold the
                // to-dos into the note itself rather than dropping them.
                if !confirmed.isEmpty {
                    let cols = (try? await APIClient.shared.columns(projectId: project.id)) ?? []
                    if cols.isEmpty {
                        todosInNote = true
                        body += "\n\n## To-dos\n" + confirmed.map { "- [ ] \($0)" }.joined(separator: "\n")
                    }
                }

                let title = "Dictated note — " + Date().formatted(date: .abbreviated, time: .shortened)
                let note = try await APIClient.shared.createNote(projectId: project.id, title: title, body: body)
                if let clip { RecordingStore.shared.retire(clipAt: clip, after: .wordsSaved) }
                clip = nil

                var created = 0
                var failedCards = 0
                if !todosInNote {
                    for item in confirmed {
                        do {
                            try await APIClient.shared.createCard(projectId: project.id, title: item, noteId: note.id)
                            created += 1
                        } catch { failedCards += 1 }
                    }
                }

                savedCount += 1
                stageForward = true
                Motion.animate(Motion.slide) {
                    phase = .saved(project: project.name, cards: created, todosInNote: todosInNote)
                }
                if failedCards > 0 {
                    errorText = "\(failedCards) to-do\(failedCards == 1 ? "" : "s") couldn't be added to the board — they're still in the transcript."
                }
            } catch {
                errorText = "Couldn't save the note — check the hub and try again. Nothing was lost."
                shakeCount += 1
                phase = .review
            }
        }
    }

    /// The stage a phase belongs to, for the slide direction (rule 4).
    private static func stageIndex(_ phase: Phase) -> Int {
        switch phase {
        case .idle, .recording, .transcribing: return 0
        case .review, .saving: return 1
        case .saved: return 2
        }
    }

    /// "Discard and start over" goes back; "Dictate another" after a save begins
    /// a new run, so it slides forward instead of reading as an undo.
    private static func resetSlidesForward(from phase: Phase) -> Bool {
        Motion.slidesForward(from: stageIndex(phase), to: 0, startsNewRun: stageIndex(phase) == 2)
    }

    private func reset() {
        recorder.cancel()
        // Still set only while its words are unsaved: "Dictate another" finds none.
        if let clip { RecordingStore.shared.retire(clipAt: clip, after: .discarded) }
        clip = nil
        let forward = Self.resetSlidesForward(from: phase)
        // Under Reduce Motion nothing slides, so there is no direction to set up.
        if forward || reduceMotion {
            clearDraft()
            slideToCapture()
        } else {
            // Back mirrors forward. A leaving view keeps the transition it was
            // last drawn with, so flip the direction now and let `onChange`
            // swap the stage after SwiftUI has rendered that flip.
            stageForward = false
        }
    }

    /// Runs from `onChange` once the back direction has been rendered.
    private func finishBackReset() {
        clearDraft()
        slideToCapture()
    }

    private func clearDraft() {
        transcript = ""
        todos = []
        chosenProject = nil
        errorText = nil
        micDenied = false
    }

    private func slideToCapture() {
        // Restore "forward" when the slide has actually finished, not on a
        // timer: the outgoing stage must keep the direction it was drawn with.
        withAnimation(Motion.resolved(Motion.slide, reduceMotion: reduceMotion),
                      completionCriteria: .removed) {
            phase = .idle
        } completion: {
            stageForward = true
        }
    }

    private func timeString(_ t: TimeInterval) -> String {
        let s = Int(t)
        return String(format: "%d:%02d", s / 60, s % 60)
    }
}

// ── Recording visuals ────────────────────────────────────────────────────────

/// Two breathing rings around the record button — the unmistakable "live mic"
/// cue. Falls back to a steady high-visibility ring under Reduce Motion.
private struct RecordingPulse: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var breathing = false

    var body: some View {
        ZStack {
            ring(delay: 0)
            ring(delay: 0.55)
        }
        .onAppear { breathing = true }
        .accessibilityHidden(true)
    }

    private func ring(delay: Double) -> some View {
        Circle()
            .strokeBorder(Brand.cyan.opacity(reduceMotion ? 0.5 : (breathing ? 0.05 : 0.55)), lineWidth: 2)
            .frame(width: 92, height: 92)
            .scaleEffect(reduceMotion ? 1.28 : (breathing ? 1.55 : 1.05))
            .animation(
                reduceMotion ? nil : Motion.breath.repeatForever(autoreverses: false).delay(delay),
                value: breathing
            )
    }
}

/// Live mic-level meter: a scrolling row of capsules, cyan-bright with voice.
/// Shared with the meeting recorder — one meter, one look.
struct LevelMeter: View {
    let levels: [CGFloat]

    var body: some View {
        HStack(alignment: .center, spacing: 3) {
            ForEach(Array(levels.enumerated()), id: \.offset) { _, level in
                // Transform, not layout (rule 6): a fixed 36 pt capsule scaled
                // from its centre, so no frame animates on every audio tick.
                Capsule()
                    .fill(Brand.cyan.opacity(0.25 + 0.75 * level))
                    .frame(width: 3, height: 36)
                    .scaleEffect(y: (6 + 30 * level) / 36)
            }
        }
        .frame(height: 40)
        .motion(Motion.meter, value: levels)
        .accessibilityLabel("Microphone level")
    }
}
