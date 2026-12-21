// Meeting mode — "sit my phone on the table at a meeting and have it record
// it, so I come home to organised notes with to-dos as follow-ups."
//
// Deliberately a different room from quick-note dictation, because they are
// different jobs that have been wearing the same microphone icon: a quick note
// is seconds long and reviewed before it is filed; a meeting runs for an hour
// with the screen dark and files itself when it is done.
//
// What this screen owes the user, all of it learned from losing a real
// meeting on 2026-08-18:
//   • the elapsed time, always visible, and no silent ceiling;
//   • the truth about what is still only on this phone ("N waiting to send");
//   • an honest account of what leaves the device and what does not.

import SwiftUI
import UIKit

struct MeetingView: View {
    @ObservedObject private var capture = MeetingCapture.shared
    @ObservedObject private var store = RecordingStore.shared
    @ObservedObject private var uploader = MeetingUploader.shared
    @ObservedObject private var identity = AgentIdentity.shared
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.openURL) private var openURL

    @State private var projects: [ProjectSummary] = []
    @State private var chosenProject: ProjectSummary?
    @State private var projectPairing: MeetingPairing?
    @State private var projectError = false
    @State private var refreshAttempt = 0

    private struct ReturnKey: Equatable {
        let pairing: MeetingPairing?
        let id: UUID?
        let attempt: Int
    }

    private var activePairing: MeetingPairing? { scenePhase == .active ? uploader.pairing : nil }
    private var returnKey: ReturnKey {
        ReturnKey(pairing: activePairing, id: uploader.lastMeeting?.id, attempt: refreshAttempt)
    }
    @State private var contacts: [MeetingContact] = []
    @State private var selectedContact: String?
    @State private var contactsUnavailable = false
    @State private var requestingMic = false
    @State private var pickingProjectFor: PickerTarget?
    @State private var errorText: String?
    @State private var micDenied = false
    @State private var confirmingDelete: UUID?
    @State private var showingLocal = false
    @State private var recordTaps = 0
    /// Bumped when starting a recording fails — shakes the arm card beside the red text.
    @State private var shakeCount = 0

    /// The project sheet serves two callers: arming a new recording, and
    /// giving a home to a recording that was stranded without one.
    private enum PickerTarget: Identifiable {
        case newRecording
        case existing(UUID)
        var id: String {
            switch self {
            case .newRecording: return "new"
            case .existing(let id): return id.uuidString
            }
        }
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 16) {
                if capture.isRecording {
                    liveCard
                        .transition(.enterScaleFade)
                } else {
                    if let meeting = uploader.lastMeeting, let activePairing,
                       meeting.bookmark.pairing.matches(activePairing) {
                        receiptCard(meeting).id(meeting.id)
                    }
                    armCard
                        .shake(trigger: shakeCount)
                        .transition(.enterScaleFade)
                }
                if let errorText {
                    errorCard(errorText)
                        .transition(.enterScaleFade)
                }
                if !currentQueue.isEmpty {
                    queueSection
                        .transition(.enterScaleFade)
                }
                if !heldQueue.isEmpty { heldSection }
                truthCard
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 18)
            .motion(Motion.enter, value: capture.isRecording)
            .motion(Motion.enter, value: errorText)
            .motion(Motion.expand, value: store.unfinished.filter(\.isClosed).isEmpty)
            .motion(Motion.enter, value: uploader.isDraining)
            .motion(Motion.enter, value: chosenProject?.id)
            .motion(Motion.enter, value: capture.lastProblem)
            .motion(Motion.enter, value: uploader.lastError)
            .motion(Motion.expand, value: store.unfinished.map(\.id))
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background { AppBackdrop() }
        .navigationTitle("Meeting")
        .navigationBarTitleDisplayMode(.inline)
        .sheet(item: $pickingProjectFor) { target in projectPicker(for: target) }
        .sensoryFeedback(.impact(weight: .medium), trigger: recordTaps)
        .task {
            capture.onSegmentReady = { MeetingUploader.shared.requestDrain() }
            await uploader.synchronizePairing()
        }
        .task(id: activePairing) {
            guard activePairing != nil else { return }
            await load()
        }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active {
                showingLocal = false
                confirmingDelete = nil
            }
        }
        .onChange(of: uploader.pairing) { _, pairing in
            confirmingDelete = nil
            showingLocal = false
            if projectPairing != pairing {
                projects = []
                chosenProject = nil
                projectPairing = nil
                pickingProjectFor = nil
                clearContacts()
            }
        }
        .task(id: contactTarget) { await loadContacts() }
        .task(id: returnKey) {
            guard activePairing != nil, let id = uploader.lastMeeting?.id else { return }
            // Recover from a brief outage without keeping a retry loop alive
            // after the owner leaves. The refresh button remains available.
            for wait in [0, 8, 25] {
                if wait > 0 { try? await Task.sleep(nanoseconds: UInt64(wait) * NSEC_PER_SEC) }
                guard !Task.isCancelled, activePairing != nil, uploader.lastMeeting?.id == id else { return }
                await uploader.trackMeeting(id)
                guard uploader.lastMeeting?.retryable == true else { return }
            }
        }
        .refreshable {
            refreshAttempt += 1
            uploader.requestDrain()
            await load()
        }
        .onDisappear { uploader.hideReview() }
        // Keep trying while this screen is open. The queue also drains at
        // launch and whenever a segment lands, so a meeting recorded with the
        // hub asleep sends itself the moment the Mac wakes up.
        .task(id: scenePhase) {
            guard scenePhase == .active else { return }
            while !Task.isCancelled {
                uploader.requestDrain()
                try? await Task.sleep(nanoseconds: 20 * NSEC_PER_SEC)
            }
        }
        .confirmationDialog(
            deletingRecording?.hasUnreadableManifest == true
                ? "Delete recovery data from this phone?"
                : "Delete this recording from this phone?",
            isPresented: Binding(get: { confirmingDelete != nil }, set: { if !$0 { confirmingDelete = nil } }),
            titleVisibility: .visible,
            presenting: deletingRecording
        ) { recording in
            Button("Delete permanently", role: .destructive) {
                guard scenePhase == .active, canDelete(recording), store.recording(recording.id) == recording else { return }
                if !store.remove(recording.id) { errorText = "Couldn’t remove the recording. Check your phone’s storage." }
                confirmingDelete = nil
            }
            Button("Keep it", role: .cancel) { confirmingDelete = nil }
        } message: { recording in
            if recording.hasUnreadableManifest {
                Text("This data may contain the only copy of audio or words from several recordings. Deleting it is permanent. Saved notes on your Mac are unchanged.")
            } else {
                Text("\(localLabel(recording))\nThis permanently removes the local audio and transcript, including anything unsent. Saved notes on your Mac are unchanged.")
            }
        }
    }

    // ── Arm ──────────────────────────────────────────────────────────────────

    private var armCard: some View {
        RaisedCard {
            Text("RECORD A MEETING")
                .font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.spark)
            Text("Set your phone on the table. Recording continues when you lock it.")
                .font(.brandCaption).foregroundStyle(ChatSurface.muted)

            if uploader.pairing == nil {
                Text("Pair with your Mac using its current QR code to record meetings.")
                    .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            } else if projectError {
                Button("Retry loading projects") { Task { await load() } }
                    .font(.brandCaption).foregroundStyle(ChatSurface.spark)
            }

            Button { pickingProjectFor = .newRecording } label: {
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
                        // Picked BEFORE recording on purpose: a meeting that
                        // survives an app kill already knows where it belongs.
                        Text(chosenProject.map { "The notes land on /\($0.slug)" }
                             ?? "Chosen up front, so a recovered recording still knows where to go")
                            .font(.brandLabel).foregroundStyle(ChatSurface.dim)
                    }
                    Spacer(minLength: 6)
                    Image(systemName: "chevron.up.chevron.down")
                        .font(.caption).foregroundStyle(ChatSurface.dim)
                }
            }
            .buttonStyle(.pressable)
            .disabled(projectPairing == nil || projectPairing != uploader.pairing)

            if !contacts.isEmpty {
                HStack {
                    Label("In CRM", systemImage: "person.crop.circle")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    Spacer(minLength: 6)
                    Picker("Log meeting with", selection: $selectedContact) {
                        Text("No contact").tag(nil as String?)
                        ForEach(contacts) { contact in
                            Text("\(contact.display_name) · \(contact.canonical_id)").tag(Optional(contact.id))
                        }
                    }
                    .tint(ChatSurface.spark)
                    .labelsHidden()
                }
            } else if contactsUnavailable {
                Text("Contacts unavailable. You can link this meeting on your Mac.")
                    .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            }

            if let free = MeetingCapture.freeMegabytes(), free < 600 {
                Text("Only \(Int(free)) MB free on this phone. Audio waiting to send takes about \(Int(MeetingCapture.megabytesPerHour)) MB an hour.")
                    .font(.brandCaption).foregroundStyle(Brand.warning)
            }

            Text("Get everyone’s consent before recording. Your Mac transcribes the audio and may use a cloud model for the write-up.")
                .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            SparkCTA(title: "Start recording", systemImage: "record.circle", enabled: contactTarget != nil && !requestingMic) {
                recordTaps += 1
                startRecording()
            }
            if chosenProject == nil {
                Text("Pick a project first — that is where the notes and follow-ups go.")
                    .font(.caption2).foregroundStyle(ChatSurface.dim)
                    .transition(.enterScaleFade)
            }
        }
    }

    private func receiptCard(_ meeting: FiledMeeting) -> some View {
        RaisedCard {
            HStack(alignment: .center, spacing: 10) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("LATEST MEETING")
                        .font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.spark)
                    if let project = meeting.review?.projectName, !project.isEmpty {
                        Text(verbatim: project).font(.brandHeadline).foregroundStyle(ChatSurface.text)
                    }
                    Text(meeting.bookmark.startedAt.formatted(date: .abbreviated, time: .shortened))
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
                Spacer(minLength: 8)
                if meeting.refreshing {
                    ProgressView().tint(ChatSurface.spark).accessibilityLabel("Refreshing meeting")
                } else {
                    Button { refreshAttempt += 1 } label: {
                        Image(systemName: "arrow.clockwise")
                            .frame(width: 44, height: 44)
                            .background(ChatSurface.control, in: Circle())
                    }
                    .foregroundStyle(ChatSurface.spark)
                    .accessibilityLabel("Refresh meeting and follow-ups")
                }
            }
            if let review = meeting.review {
                if review.cards.isEmpty {
                    Text("No current board follow-ups.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                } else {
                    DisclosureGroup {
                        ForEach(review.cards) { card in
                            followUpRow(card)
                        }
                    } label: {
                        Label("Board follow-ups · \(review.cards.count)", systemImage: "list.bullet")
                            .font(.brandCaption).foregroundStyle(ChatSurface.text)
                    }
                    .tint(ChatSurface.spark)
                }
                if meeting.receipt?.truncated == true {
                    Text("Check the shortened write-up on your Mac.")
                        .font(.brandCaption).foregroundStyle(Brand.warning)
                }
            } else {
                Text(meeting.problem ?? meeting.receipt?.statusLine ?? "Checking the latest follow-ups…")
                    .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            }
            if meeting.bookmark.contactId != nil, let review = meeting.review {
                let name = review.contactName.flatMap { $0.isEmpty ? nil : $0 }
                Text(review.contactConfirmed
                     ? (name.map { "Logged in CRM with \($0)." } ?? "CRM link confirmed.")
                     : "Check the CRM link on your Mac.")
                    .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            }
            if !meeting.savedLocally {
                Text("Saved on your Mac. This phone couldn’t keep the shortcut.")
                    .font(.brandCaption).foregroundStyle(Brand.warning)
            }
        }
    }

    /// Render model-authored text literally, without Markdown links or actions.
    private func followUpRow(_ card: MeetingReview.FollowUp) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider().overlay(ChatSurface.border)
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: card.closed ? "checkmark.circle" : "circle")
                    .foregroundStyle(card.closed ? ChatSurface.dim : ChatSurface.spark)
                    .accessibilityLabel(card.closed ? "Closed" : "Open")
                Text(verbatim: card.title)
                    .font(.brandCaption.weight(.semibold))
                    .foregroundStyle(card.closed ? ChatSurface.muted : ChatSurface.text)
                    .textSelection(.enabled)
            }
            if let preparation = card.preparation {
                VStack(alignment: .leading, spacing: 7) {
                    Text("Suggested next steps")
                        .font(.brandLabel).foregroundStyle(ChatSurface.spark)
                    ForEach(preparation.steps, id: \.self) { step in
                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            Text("•").foregroundStyle(ChatSurface.spark).accessibilityHidden(true)
                            Text(verbatim: step).foregroundStyle(ChatSurface.text)
                        }
                    }
                    Text(verbatim: "“\(preparation.evidence)”")
                        .italic().foregroundStyle(ChatSurface.muted)
                }
                .font(.brandCaption)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(12)
                .background(ChatSurface.control, in: RoundedRectangle(cornerRadius: 12))
            }
            if let draft = card.draft {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Unsent draft · For your review")
                        .font(.brandLabel).foregroundStyle(ChatSurface.spark)
                    Text(verbatim: draft)
                        .font(.brandBody).foregroundStyle(ChatSurface.text)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(12)
                .background(ChatSurface.control, in: RoundedRectangle(cornerRadius: 12))
            }
        }
    }

    // ── Live ─────────────────────────────────────────────────────────────────

    private var liveCard: some View {
        RaisedCard {
            HStack(spacing: 8) {
                Circle()
                    .fill(capture.interrupted ? Brand.warning : Brand.danger)
                    .frame(width: 9, height: 9)
                Text(capture.interrupted ? "PAUSED" : "RECORDING")
                    .font(.brandLabel).tracking(0.88)
                    .foregroundStyle(capture.interrupted ? Brand.warning : ChatSurface.text)
                Spacer()
                Text(liveProjectName ?? "")
                    .font(.brandLabel).foregroundStyle(ChatSurface.dim)
            }

            // Elapsed time, always on screen. The lost meeting stopped at ten
            // minutes without saying so; this screen can never be silent about
            // how long it has been recording.
            Text(CaptureText.elapsed(capture.elapsed))
                .font(.manrope(44)).monospacedDigit()
                .contentTransition(.numericText())
                .foregroundStyle(ChatSurface.text)
                .frame(maxWidth: .infinity, alignment: .leading)
                .motion(Motion.enter, value: Int(capture.elapsed))

            LevelMeter(levels: capture.levels)

            Text(progressLine)
                .font(.brandCaption).foregroundStyle(ChatSurface.muted)

            Text("You can lock the phone and put it down. There is no time limit — the recording is cut into \(Int(MeetingCapture.segmentSeconds / 60))-minute pieces and each one is sent as it finishes.")
                .font(.caption2).foregroundStyle(ChatSurface.dim)

            if let problem = capture.lastProblem {
                Text(problem).font(.brandCaption).foregroundStyle(Brand.warning)
                    .transition(.enterScaleFade)
            }

            SparkCTA(title: "Stop and write it up", systemImage: "stop.fill") {
                recordTaps += 1
                capture.stop()
                uploader.requestDrain()
            }
        }
    }

    /// Where the recording in progress is headed, read from the store rather
    /// than from view state — the recorder outlives this screen, so the label
    /// has to come from the same place the recording does.
    private var liveProjectName: String? {
        guard let pairing = uploader.pairing, let id = capture.recordingId,
              let recording = store.recording(id), recording.canSend(to: pairing) else { return nil }
        return recording.projectName
    }

    private var progressLine: String {
        let captured = capture.segmentsCaptured
        guard let id = capture.recordingId, let pairing = uploader.pairing,
              let recording = store.recording(id), recording.canSend(to: pairing) else {
            return "Recording stays on this phone for its original pairing."
        }
        let waiting = recording.waitingCount
        if captured == 0 { return "First piece is still recording." }
        let words = recording.sentCount
        if waiting == 0 && words == captured {
            return "\(words) piece\(words == 1 ? "" : "s") transcribed. Words saved on this phone."
        }
        return "\(words) of \(captured) transcribed. Audio stays here until the words are saved."
    }

    // ── The queue ────────────────────────────────────────────────────────────

    private var currentQueue: [CapturedRecording] {
        guard let pairing = activePairing else { return [] }
        return store.unfinished.filter {
            $0.isClosed && ($0.canSend(to: pairing) || $0.canConfirm(on: pairing))
        }
    }

    private var heldQueue: [CapturedRecording] {
        guard scenePhase == .active else { return [] }
        return store.unfinished.filter { $0.heldLocally(for: uploader.pairing) }
    }

    private var deletingRecording: CapturedRecording? {
        guard let confirmingDelete, let item = store.recording(confirmingDelete),
              item.isClosed, !item.isFinished else { return nil }
        return item
    }

    private func localLabel(_ item: CapturedRecording) -> String {
        if item.hasUnreadableManifest { return "Unreadable recording data" }
        let when = item.startedAt.formatted(date: .abbreviated, time: .standard)
        return "\(when) · \(CaptureText.elapsed(item.duration))"
    }

    private func canDelete(_ item: CapturedRecording) -> Bool {
        item.isClosed && !item.segments.contains(where: { $0.state == .uploading })
            && !(uploader.isDraining && item.isReadyToFile)
    }

    private func deleteButton(_ item: CapturedRecording) -> some View {
        Button("Delete") { confirmingDelete = item.id }
            .font(.caption.weight(.semibold)).foregroundStyle(Brand.danger)
            .disabled(!canDelete(item))
            .accessibilityLabel(item.hasUnreadableManifest ? "Delete recovery data" : "Delete recording from \(localLabel(item))")
    }

    /// This section has no path to a project picker or an upload. Suppress
    /// titles, contact names, transcripts and errors from previous pairings.
    private var heldSection: some View {
        RaisedCard {
            DisclosureGroup(isExpanded: $showingLocal) {
                ForEach(heldQueue) { item in
                    HStack {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(localLabel(item)).font(.brandCaption).foregroundStyle(ChatSurface.text)
                            Text(item.hasUnreadableManifest
                                 ? "Kept on this phone. This may include unsent transcripts."
                                 : item.recoveryBlocked == true
                                    ? "Couldn’t verify every piece. Kept locally."
                                    : "Held for the original pairing.")
                                .font(.caption2).foregroundStyle(ChatSurface.muted)
                        }
                        Spacer()
                        deleteButton(item)
                    }
                    .padding(.vertical, 6)
                }
            } label: {
                Label("Held on this phone · \(heldQueue.count)", systemImage: "lock")
                    .font(.brandHeadline).foregroundStyle(ChatSurface.text)
            }
            .tint(ChatSurface.spark)
        }
        .privacySensitive()
    }

    private var queueSection: some View {
        VStack(spacing: 12) {
            HStack {
                Text(waitingHeadline)
                    .font(.brandHeading).foregroundStyle(ChatSurface.text)
                Spacer()
                if uploader.isDraining {
                    ThinkingDots()
                } else if let pairing = activePairing, currentQueue.contains(where: {
                    $0.canSend(to: pairing) && ($0.nextToSend != nil || $0.isReadyToFile)
                }) {
                    Button("Send now") { uploader.requestDrain() }
                        .font(.caption.weight(.semibold)).foregroundStyle(ChatSurface.spark)
                }
            }
            .padding(.horizontal, 4)

            if let error = uploader.lastError {
                Text(error).font(.brandCaption).foregroundStyle(Brand.warning)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 4)
                    .transition(.enterScaleFade)
            }

            ForEach(currentQueue) { recording in
                if let pairing = uploader.pairing, recording.canConfirm(on: pairing) {
                    RaisedCard {
                        Text(localLabel(recording))
                            .font(.brandHeadline).foregroundStyle(ChatSurface.text)
                        Text(recording.kind == .note
                             ? "Choose a project to send this recording as a note to your paired Mac."
                             : "Choose a project to send this meeting to your paired Mac. No contact will be linked.")
                            .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        HStack {
                            Button("Confirm project") { pickingProjectFor = .existing(recording.id) }
                                .disabled(projectPairing != pairing)
                                .font(.brandCaption).foregroundStyle(ChatSurface.spark)
                            Spacer()
                            deleteButton(recording)
                        }
                    }
                } else {
                    queueRow(recording)
                        .transition(.enterScaleFade)
                }
            }
        }
    }

    private var waitingHeadline: String {
        let n = currentQueue.count
        return "\(n) recording\(n == 1 ? "" : "s") on this phone"
    }

    private func queueRow(_ recording: CapturedRecording) -> some View {
        RaisedCard {
            HStack(spacing: 8) {
                Text(recording.kind == .meeting ? "Meeting" : "Note")
                    .font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.spark)
                Text(recording.startedAt.formatted(date: .abbreviated, time: .shortened))
                    .font(.brandLabel).foregroundStyle(ChatSurface.dim)
                Spacer()
                Text(CaptureText.elapsed(recording.duration))
                    .font(.brandLabel).monospacedDigit().foregroundStyle(ChatSurface.muted)
            }

            Text(statusLine(for: recording))
                .font(.brandCaption).foregroundStyle(ChatSurface.muted)

            if recording.segments.count > 0 {
                ProgressView(value: Double(recording.sentCount), total: Double(recording.segments.count))
                    .tint(ChatSurface.spark)
            }

            if let problem = recording.lastError {
                Text(problem).font(.caption2).foregroundStyle(Brand.warning)
            }

            HStack(spacing: 14) {
                if recording.unheardCount > 0 && !uploader.isDraining {
                    Button("Retry audio") { uploader.retryUnheard(recordingId: recording.id) }
                        .font(.caption.weight(.semibold)).foregroundStyle(ChatSurface.spark)
                }
                if recording.waitingCount > 0 && recording.hasWords && !uploader.isDraining {
                    // The desktop recorder's honesty, as a button: the part
                    // that transcribed survived — file it as the note.
                    Button("File what transcribed") {
                        Task { await uploader.fileWhatTranscribed(recordingId: recording.id) }
                    }
                    .font(.caption.weight(.semibold)).foregroundStyle(ChatSurface.spark)
                }
                Spacer()
                deleteButton(recording)
            }
        }
    }

    private func statusLine(for recording: CapturedRecording) -> String {
        if recording.savedNoteId != nil {
            let held = recording.segments.filter(\.holdsAudio).count
            return held == 0
                ? "Filed."
                : "Filed without \(held) piece\(held == 1 ? "" : "s") that never transcribed — their audio is still here."
        }
        if recording.projectId == nil {
            return "Choose a project to file this recording."
        }
        if recording.unheardCount > 0 {
            let n = recording.unheardCount
            return "No words came back for \(n) piece\(n == 1 ? "" : "s"). Retry the audio or keep it here. The note is on hold."
        }
        if recording.waitingCount > 0 {
            let waiting = recording.waitingCount
            return "\(recording.sentCount) of \(recording.segments.count) pieces transcribed. \(waiting) still waiting on this phone."
        }
        return "Transcript saved on this phone. Waiting for the Mac to confirm the note."
    }

    // ── The truth card ───────────────────────────────────────────────────────

    private var truthCard: some View {
        RaisedCard {
            Text("WHAT ACTUALLY HAPPENS")
                .font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
            Text("The microphone records this phone's surroundings — your side of the room, not a phone call. Nothing on this screen captures a call.")
                .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            Text("Your Mac uses Whisper to transcribe each piece. This phone keeps the audio until it saves the words, then holds the transcript until the Mac confirms the note.")
                .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            // PR #1027 exists because a blanket "nothing goes to a cloud
            // service" claim was false for this pass. Say exactly what is true.
            Text("Turning the transcript into organised notes and follow-ups is done by \(identity.name) on your hub, using whichever model the hub is set to use for meeting write-ups. That is a cloud model unless you have set write-ups to local only on the desktop.")
                .font(.brandCaption).foregroundStyle(ChatSurface.muted)
            // The honest version of the storage number: what it costs depends
            // entirely on whether the Mac is there to take it.
            Text("Each piece stays here until its words are saved. If your Mac returns no words, you can retry that piece. A typical meeting keeps about two minutes of audio on this phone at a time. If your Mac is unreachable the whole way through, the audio stays here — about \(Int(MeetingCapture.megabytesPerHour)) MB an hour — until it can send.")
                .font(.caption2).foregroundStyle(ChatSurface.dim)
        }
    }

    private func errorCard(_ text: String) -> some View {
        RaisedCard {
            Text(text).font(.brandCaption).foregroundStyle(Brand.danger)
            if micDenied {
                Button("Open Settings") {
                    if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
                }
                .font(.caption.weight(.semibold)).foregroundStyle(ChatSurface.spark)
            }
        }
    }

    // ── Project picker ───────────────────────────────────────────────────────

    private func projectPicker(for target: PickerTarget) -> some View {
        let available = projects.filter { project in
            guard projectPairing == uploader.pairing else { return false }
            if case .existing(let id) = target, let original = store.recording(id)?.projectId {
                return project.id == original
            }
            return true
        }
        return NavigationStack {
            List {
                ForEach(available) { p in
                    Button {
                        switch target {
                        case .newRecording:
                            if chosenProject?.id != p.id { clearContacts() }
                            chosenProject = p
                        case .existing(let id):
                            guard let projectPairing else { return }
                            uploader.setTargetAndDrain(recordingId: id, projectId: p.id,
                                projectName: p.name, pairing: projectPairing)
                        }
                        pickingProjectFor = nil
                    } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(p.name).font(.brandHeadline).foregroundStyle(ChatSurface.text)
                                Text("/\(p.slug)").font(.brandCaption).foregroundStyle(ChatSurface.muted)
                            }
                            Spacer()
                            if case .newRecording = target, chosenProject == p {
                                Image(systemName: "checkmark").foregroundStyle(ChatSurface.spark)
                            }
                        }
                    }
                    .listRowBackground(Color.clear)
                }
                if available.isEmpty {
                    Text("No matching project is available on this Mac.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        .listRowBackground(Color.clear)
                }
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(ChatSurface.bg.ignoresSafeArea())
            .navigationTitle("Project")
            .navigationBarTitleDisplayMode(.inline)
        }
        .presentationDetents([.medium, .large])
        .presentationBackground(ChatSurface.bg)
    }

    // ── Flow ─────────────────────────────────────────────────────────────────

    private var contactTarget: MeetingDestination? {
        guard let project = chosenProject, let projectPairing, uploader.pairing == projectPairing else { return nil }
        return projectPairing.destination(project: project.id)
    }

    private func clearContacts() {
        selectedContact = nil
        contacts = []
        contactsUnavailable = false
    }

    private func loadContacts() async {
        clearContacts()
        guard let target = contactTarget else { return }
        let rows = try? await APIClient.shared.meetingContacts(target)
        guard !Task.isCancelled, target == contactTarget else { return }
        contacts = rows ?? []
        contactsUnavailable = rows == nil
    }

    private func load() async {
        guard let pairing = activePairing else { return }
        let result = try? await APIClient.shared.meetingProjects(pairing)
        guard !Task.isCancelled, pairing == activePairing else { return }
        projectError = result == nil
        guard let result else { return }
        projects = result
        if projectPairing != pairing || !projects.contains(where: { $0.id == chosenProject?.id }) {
            chosenProject = nil
            clearContacts()
        }
        projectPairing = pairing
    }

    private func startRecording() {
        errorText = nil
        micDenied = false
        guard let project = chosenProject, let target = contactTarget, !requestingMic else { return }
        let contact = contacts.first(where: { $0.id == selectedContact })
        guard contact?.id == selectedContact else { return }
        requestingMic = true
        Task {
            defer { requestingMic = false }
            guard await capture.requestPermission() == .granted else {
                micDenied = true
                shakeCount += 1
                errorText = "Microphone access is off for Permagent. Turn it on in Settings to record a meeting."
                return
            }
            let current = await APIClient.shared.meetingPairing()
            guard let current, current == target.pairing,
                  contactTarget == target, selectedContact == contact?.id else {
                errorText = "Your selection changed. Check the project and contact, then tap Record again."
                await load()
                return
            }
            let destination = current.destination(project: project.id, attendee: contact?.attendee)
            do {
                try capture.start(projectId: project.id, projectName: project.name, destination: destination)
                selectedContact = nil
            } catch {
                shakeCount += 1
                errorText = "Couldn't start the microphone — close other recording apps and try again."
            }
        }
    }
}
