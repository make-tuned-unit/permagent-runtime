// Notes + voice dictation (#2) — the killer mobile surface: jot or *speak* a
// note to a project from your pocket. Reads/writes GET/POST
// /api/projects/{id}/notes, and dictation records mic audio natively
// (`DictationRecorder` → 16 kHz mono WAV) and POSTs it to
// /api/dictation/transcribe, appending the returned text to the note body.
//
// The note is saved on the hub and indexed into the Brain server-side (the POST
// handler does that). Until then its recordings stay on this device; after that
// nothing but the pairing token lives here.
//
// REQUIRES on the target (mini, at Xcode project setup): an Info.plist
// `NSMicrophoneUsageDescription` string, or the app crashes on first mic use.

import SwiftUI

// ── Wire models ──────────────────────────────────────────────────────────────

/// A project from GET /api/projects. That response is camelCase-encoded on the
/// server (ProjectResponse uses `rename_all = "camelCase"`), so these property
/// names are already the wire keys — no CodingKeys needed. Only the fields the
/// picker needs are decoded.
struct Project: Decodable, Identifiable {
    let id: String
    let name: String
    let status: String
}

/// A note from GET /api/projects/{id}/notes. ProjectNote is snake_case on the
/// server (plain `Serialize`, no rename), so these snake_case names match the
/// wire exactly. Extra fields (project_id, memory_key, updated_at) are ignored.
struct ProjectNote: Decodable, Identifiable {
    let id: String
    let title: String?
    let body: String
    let created_at: String
}

// ── Notes screen ─────────────────────────────────────────────────────────────

struct NotesView: View {
    @ObservedObject private var identity = AgentIdentity.shared
    @State private var projects: [Project] = []
    @State private var selected: Project?
    @State private var notes: [ProjectNote] = []
    @State private var projectsLoaded = false
    @State private var notesLoaded = false
    @State private var errorText: String?
    @State private var showComposer = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                projectPicker

                if let errorText {
                    HubErrorCard(text: errorText) { await loadProjects() }
                        .transition(.enterScaleFade)
                }

                notesSection
            }
            .padding()
            .motion(Motion.enter, value: errorText)
            .motion(Motion.enter, value: notesLoaded)
            .motion(Motion.enter, value: projectsLoaded)
            .motion(Motion.expand, value: notes.map(\.id))
        }
        .background { AppBackdrop() }
        .navigationTitle("Notes")
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Button {
                    showComposer = true
                } label: {
                    Image(systemName: "square.and.pencil")
                }
                .disabled(selected == nil)
            }
        }
        .refreshable { await loadNotes() }
        .task { await loadProjects() }
        .sheet(isPresented: $showComposer) {
            if let selected {
                NoteComposer(project: selected) { await loadNotes() }
            }
        }
    }

    private var projectPicker: some View {
        Menu {
            ForEach(projects) { p in
                Button {
                    Task { await select(p) }
                } label: {
                    if p.id == selected?.id {
                        Label(p.name, systemImage: "checkmark")
                    } else {
                        Text(p.name)
                    }
                }
            }
        } label: {
            HStack(spacing: 12) {
                Image(systemName: "folder")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(ChatSurface.spark)
                    .frame(width: 34, height: 34)
                    .background(ChatSurface.control, in: Circle())
                Text(selected?.name ?? (projectsLoaded ? "Select a project" : "Loading…"))
                    .font(.brandHeadline)
                    .foregroundStyle(ChatSurface.text)
                Spacer()
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption)
                    .foregroundStyle(ChatSurface.dim)
            }
            .padding(14)
            .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 24, style: .continuous)
                    .strokeBorder(ChatSurface.border, lineWidth: 1)
            )
        }
        .disabled(projects.isEmpty)
    }

    @ViewBuilder
    private var notesSection: some View {
        if selected == nil && projectsLoaded && projects.isEmpty {
            SparkEmptyState(
                line: "No projects yet.",
                caption: "Create one on the desktop (or ask \(identity.name)), then jot or dictate notes to it from here."
            )
            .padding(.top, 60)
            .transition(.enterScaleFade)
        } else if !notesLoaded && selected != nil {
            ProgressView()
                .tint(ChatSurface.spark)
                .frame(maxWidth: .infinity)
                .padding(.top, 30)
                .transition(.enterScaleFade)
        } else if notesLoaded && notes.isEmpty {
            SparkEmptyState(
                line: "No notes yet.",
                caption: "Tap the compose button to write — or dictate — your first note for this project."
            )
            .padding(.top, 60)
            .transition(.enterScaleFade)
        } else {
            ForEach(notes) { note in
                noteCard(note)
                    .transition(.enterScaleFade)
            }
        }
    }

    private func noteCard(_ note: ProjectNote) -> some View {
        RaisedCard {
            VStack(alignment: .leading, spacing: 6) {
                if let title = note.title, !title.isEmpty {
                    Text(title)
                        .font(.brandHeadline)
                        .foregroundStyle(ChatSurface.text)
                }
                // A note's body is reading prose — the serif surface.
                Text(note.body)
                    .font(.chatProse)
                    .lineSpacing(4)
                    .foregroundStyle(ChatSurface.text)
                    .lineLimit(8)
                if let when = RelativeTime.string(from: note.created_at) {
                    Text(when)
                        .font(.caption2)
                        .foregroundStyle(ChatSurface.dim)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func loadProjects() async {
        do {
            let list = try await APIClient.shared.get("/api/projects", as: [Project].self)
            projects = list
            errorText = nil
            projectsLoaded = true
            if selected == nil, let first = list.first {
                await select(first)
            }
        } catch {
            errorText = "Couldn't load your projects — is your Mac awake and on the tailnet?"
            projectsLoaded = true
        }
    }

    private func select(_ project: Project) async {
        selected = project
        notes = []
        notesLoaded = false
        await loadNotes()
    }

    private func loadNotes() async {
        guard let selected else { return }
        do {
            notes = try await APIClient.shared.get("/api/projects/\(selected.id)/notes", as: [ProjectNote].self)
            errorText = nil
        } catch {
            errorText = "Couldn't load notes for \(selected.name)."
        }
        notesLoaded = true
    }
}

// ── Composer (sheet) ─────────────────────────────────────────────────────────
// Presented modally, so it owns its own NavigationStack (unlike the pushed
// control screens). Type OR dictate; Save POSTs the note and refreshes the list.

struct NoteComposer: View {
    let project: Project
    let onSaved: () async -> Void

    @Environment(\.dismiss) private var dismiss
    @StateObject private var recorder = DictationRecorder()
    @State private var title = ""
    @State private var text = ""          // note body — NOT named `body` (that's View.body)
    @State private var saving = false
    @State private var micDenied = false
    /// The clip being transcribed, and the clips whose words are in `text`.
    /// All stay staged until the note is saved or the owner cancels.
    @State private var uploading: URL?
    @State private var clips: [URL] = []
    @State private var dismissed = false
    @State private var errorText: String?
    /// Bumped by a failed save only — shakes the form beside the red error text.
    @State private var shakeCount = 0

    private var canSave: Bool {
        !saving && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var transcribing: Bool { uploading != nil }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    TextField("Title (optional)", text: $title)
                        .font(.brandHeadline)
                        .foregroundStyle(ChatSurface.text)
                        .tint(ChatSurface.spark)
                        .padding(14)
                        .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 24, style: .continuous)
                                .strokeBorder(ChatSurface.border, lineWidth: 1)
                        )

                    ZStack(alignment: .topLeading) {
                        if text.isEmpty {
                            Text("Write your note…")
                                .font(.chatProse)
                                .foregroundStyle(ChatSurface.dim)
                                .padding(.horizontal, 18)
                                .padding(.vertical, 22)
                                .allowsHitTesting(false)
                        }
                        // The note is written the way it will be read — serif.
                        TextEditor(text: $text)
                            .font(.chatProse)
                            .foregroundStyle(ChatSurface.text)
                            .tint(ChatSurface.spark)
                            .scrollContentBackground(.hidden)
                            .frame(minHeight: 160)
                            .padding(8)
                    }
                    .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 24, style: .continuous)
                            .strokeBorder(ChatSurface.border, lineWidth: 1)
                    )

                    dictateBar

                    if let errorText {
                        Text(errorText)
                            .font(.brandCaption)
                            .foregroundStyle(Brand.danger)
                            .transition(.enterScaleFade)
                    }
                }
                .padding()
                .shake(trigger: shakeCount)
                .motion(Motion.enter, value: errorText)
                .motion(Motion.enter, value: recorder.isRecording)
                .motion(Motion.enter, value: transcribing)
            }
            .background(ChatSurface.bg.ignoresSafeArea())
            .navigationTitle("New note")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { cancel() }
                        .foregroundStyle(ChatSurface.muted)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button {
                        save()
                    } label: {
                        Text(saving ? "Saving…" : "Save").font(.body.weight(.semibold))
                    }
                    .disabled(!canSave)
                }
            }
            .sensoryFeedback(.impact(weight: .light), trigger: recorder.isRecording)
        }
        .onAppear { dismissed = false }
        .onDisappear { keepUnsaved() }
    }

    private var dictateBar: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                Task { await toggleDictation() }
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: recorder.isRecording ? "stop.fill" : "mic")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(recorder.isRecording ? Brand.onDanger : ChatSurface.text)
                        .frame(width: 34, height: 34)
                        .background(recorder.isRecording ? AnyShapeStyle(Brand.danger) : AnyShapeStyle(ChatSurface.control), in: Circle())
                    Text(recorder.isRecording
                         ? "Recording… tap to stop"
                         : (transcribing ? "Transcribing…" : "Dictate a note"))
                        .font(.brandCaption)
                        .foregroundStyle(ChatSurface.muted)
                    Spacer()
                    if transcribing {
                        ProgressView().tint(ChatSurface.spark)
                    } else if recorder.isRecording {
                        PulseDot(color: Brand.danger)
                    }
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 24, style: .continuous)
                        .strokeBorder(recorder.isRecording ? Brand.danger.opacity(0.5) : ChatSurface.border, lineWidth: 1)
                )
            }
            .buttonStyle(.pressable)
            .disabled(transcribing)

            if micDenied {
                Text("Microphone access is off — enable it in Settings › Permagent to dictate.")
                    .font(.caption2)
                    .foregroundStyle(Brand.warning)
                    .transition(.enterScaleFade)
            }
        }
    }

    private func toggleDictation() async {
        if recorder.isRecording {
            recorder.stop()
            return
        }
        guard await recorder.requestPermission() == .granted else {
            micDenied = true
            return
        }
        micDenied = false
        guard !dismissed, !recorder.isRecording else { return }
        errorText = nil
        recorder.onFinish = { url in handleClip(url) }
        do {
            try recorder.start()
        } catch {
            recorder.onFinish = nil
            errorText = "Couldn't start the microphone — close other recording apps and try again."
        }
    }

    /// Runs when the owner taps stop and when the ten-minute cap ends the take.
    private func handleClip(_ url: URL?) {
        guard let url else {
            errorText = "Recording failed — nothing was captured."
            return
        }
        uploading = url
        errorText = nil
        Task {
            defer { uploading = nil }
            do {
                let wav = try Data(contentsOf: url)
                let clean = try await APIClient.shared.transcribe(wav: wav)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                guard !clean.isEmpty else {
                    RecordingStore.shared.retire(clipAt: url, after: .nothingHeard)
                    errorText = "Didn't catch anything. \(CaptureText.clipKept)"
                    return
                }
                guard !dismissed else {
                    RecordingStore.shared.retire(clipAt: url, after: .screenClosed)
                    return
                }
                if !text.isEmpty && !text.hasSuffix(" ") && !text.hasSuffix("\n") { text += " " }
                text += clean
                clips.append(url)
            } catch {
                RecordingStore.shared.retire(clipAt: url, after: .notTranscribed)
                errorText = "\(MeetingUploader.describe(error)) \(CaptureText.clipKept)"
            }
        }
    }

    /// The one way out that throws the recordings away.
    private func cancel() {
        dismissed = true
        if recorder.isRecording { recorder.cancel() }
        retireClips(after: .discarded)
        dismiss()
    }

    /// Every way out ends here. Save and Cancel have dealt with their clips by
    /// then. A swipe or a rebuilt tab bar decided nothing, so what is left is kept.
    private func keepUnsaved() {
        dismissed = true
        recorder.stopAndKeep()
        retireClips(after: .screenClosed)
    }

    private func retireClips(after outcome: ClipOutcome) {
        for clip in clips + [uploading].compactMap({ $0 }) {
            RecordingStore.shared.retire(clipAt: clip, after: outcome)
        }
        clips = []
        uploading = nil
    }

    private func save() {
        let t = title.trimmingCharacters(in: .whitespacesAndNewlines)
        let b = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !b.isEmpty, !saving else { return }
        // Words that arrive while the note is on its way are not in it.
        let spoken = clips
        saving = true
        errorText = nil
        Task {
            struct NewNote: Encodable { let title: String?; let body: String }
            do {
                _ = try await APIClient.shared.post(
                    "/api/projects/\(project.id)/notes",
                    body: NewNote(title: t.isEmpty ? nil : t, body: b),
                    as: ProjectNote.self
                )
                for clip in spoken { RecordingStore.shared.retire(clipAt: clip, after: .wordsSaved) }
                clips.removeAll { spoken.contains($0) }
                await onSaved()
                dismiss()
            } catch {
                shakeCount += 1
                errorText = "Couldn't save the note — is your hub reachable?"
                saving = false
            }
        }
    }
}
