import Foundation
import WatchConnectivity

@MainActor
final class WatchRelay: NSObject, ObservableObject, WCSessionDelegate {
    static let shared = WatchRelay()

    @Published var paired = false
    @Published var phoneReachable = false
    @Published var agentName = "your agent"
    @Published var notice: String?

    @Published var chatText = ""
    @Published var chatThinking = false
    @Published var chatBusy = false

    @Published var noteTranscript = ""
    @Published var noteBusy = false
    @Published var noteSaved: String?
    @Published var ambiguousProjects: [WatchProject] = []
    @Published var resolvedProject: WatchProject?
    @Published var projects: [WatchProject] = []
    /// The shown transcript came from a late retry, not the note in hand:
    /// it is never auto-saved, the user picks its project.
    @Published var noteIsRecovered = false

    private var pendingNoteId: String?
    // 2026-11-06 (QA flow-tests Area 6, S2 repair): the iPhone now keeps a
    // failed recording and retries it later (next launch / next delivery).
    // Such a late transcript must not overwrite the draft in hand or be
    // auto-saved into whatever project is selected *now* — and the phone
    // deletes its audio once it has sent the text — so unmatched transcripts
    // are queued here (persisted) and offered one at a time for an explicit
    // project choice.
    private static let recoveredTranscriptsKey = "watchRelay.recoveredTranscripts.v1"
    private var recoveredTranscripts: [String] = []
    private struct QueuedRecording: Codable, Equatable {
        let path: String
        let id: String
        let kind: String
    }

    private static let pendingRecordingsKey = "watchRelay.pendingRecordings.v1"
    private var queuedRecordings: [QueuedRecording] = []
    private var activeTransferIds: Set<String> = []
    private var responseWatchdog: Task<Void, Never>?

    func start() {
        guard WCSession.isSupported() else {
            notice = "WatchConnectivity is unavailable."
            return
        }
        let session = WCSession.default
        session.delegate = self
        session.activate()
        loadPendingRecordings()
        loadRecoveredTranscripts()
        flushQueue()
        offerRecoveredNote()
    }

    func ping() {
        send(WatchRequest(op: .ping, id: UUID().uuidString, text: nil, projectId: nil))
    }

    func chat(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        chatBusy = true
        chatThinking = true
        chatText = ""
        notice = nil
        armResponseWatchdog(kind: "chat")
        send(WatchRequest(op: .chat, id: UUID().uuidString, text: trimmed, projectId: nil))
    }

    func sendRecording(_ url: URL, kind: String) {
        let id = UUID().uuidString
        pendingNoteId = id
        notice = nil
        if kind == "chat" {
            chatBusy = true
            chatThinking = true
            chatText = ""
        } else {
            if noteIsRecovered, noteSaved == nil, !noteTranscript.isEmpty {
                // A recovered note was on screen but not saved yet: keep it.
                recoveredTranscripts.insert(noteTranscript, at: 0)
                persistRecoveredTranscripts()
            }
            noteIsRecovered = false
            noteBusy = true
            noteTranscript = ""
            noteSaved = nil
        }
        queuedRecordings.append(QueuedRecording(path: url.path, id: id, kind: kind))
        persistPendingRecordings()
        armResponseWatchdog(kind: kind)
        flushQueue()
        if WCSession.default.activationState != .activated {
            notice = "Waking your iPhone — the recording is safely queued."
        }
    }

    func saveNote(to project: WatchProject) {
        resolvedProject = project
        saveNote()
    }

    /// After a save, keep the project and clear the clip so the next listen
    /// starts immediately. The user already chose once this visit.
    func prepareNextNote() {
        noteTranscript = ""
        noteSaved = nil
        noteIsRecovered = false
        notice = nil
        offerRecoveredNote()
    }

    func listProjects() {
        send(WatchRequest(op: .listProjects, id: UUID().uuidString, text: nil, projectId: nil))
    }

    func resolveProject(_ spoken: String) {
        send(WatchRequest(op: .resolveProject, id: UUID().uuidString, text: spoken, projectId: nil))
    }

    func saveNote() {
        guard let project = resolvedProject,
              !noteTranscript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        noteBusy = true
        send(WatchRequest(op: .saveNote, id: UUID().uuidString,
                          text: noteTranscript, projectId: project.id))
    }

    // MARK: WCSessionDelegate

    nonisolated func session(_ session: WCSession,
                             activationDidCompleteWith activationState: WCSessionActivationState,
                             error: Error?) {
        // Copy Sendable bits here. WCSession is not Sendable; hopping the
        // object itself to MainActor is a Swift 6 data-race error.
        let reachable = session.isReachable
        Task { @MainActor in
            phoneReachable = reachable
            ping()
            flushQueue()
        }
    }

    nonisolated func sessionReachabilityDidChange(_ session: WCSession) {
        let reachable = session.isReachable
        Task { @MainActor in
            phoneReachable = reachable
            if reachable { flushQueue() }
        }
    }

    nonisolated func session(_ session: WCSession,
                             didFinish fileTransfer: WCSessionFileTransfer,
                             error: Error?) {
        let id = fileTransfer.file.metadata?["id"] as? String
        let kind = fileTransfer.file.metadata?["kind"] as? String
        let path = fileTransfer.file.fileURL.path
        let message = error?.localizedDescription
        Task { @MainActor in
            transferFinished(id: id, kind: kind, path: path, error: message)
        }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveMessageData messageData: Data) {
        Task { @MainActor in apply(messageData) }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveMessageData messageData: Data,
                             replyHandler: @escaping (Data) -> Void) {
        // Reply from this isolation: the handler is not Sendable, so it
        // cannot ride the MainActor hop. The ack payload is empty.
        replyHandler(Data())
        Task { @MainActor in apply(messageData) }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveUserInfo userInfo: [String: Any] = [:]) {
        if let data = userInfo["payload"] as? Data {
            Task { @MainActor in apply(data) }
        }
    }

    // MARK: Private

    private func send(_ request: WatchRequest) {
        guard let data = try? JSONEncoder().encode(request) else { return }
        let session = WCSession.default
        guard session.activationState == .activated else {
            notice = "Open Permagent on iPhone."
            chatBusy = false
            noteBusy = false
            return
        }
        if session.isReachable {
            session.sendMessageData(data, replyHandler: { [weak self] reply in
                Task { @MainActor in self?.apply(reply) }
            }, errorHandler: { [weak self] _ in
                Task { @MainActor in
                    self?.notice = "Hold your iPhone nearby."
                    self?.chatBusy = false
                    self?.chatThinking = false
                    self?.noteBusy = false
                    self?.responseWatchdog?.cancel()
                }
            })
        } else {
            session.transferUserInfo(["request": data])
            notice = "iPhone sleeping — queued."
        }
    }

    private func apply(_ data: Data) {
        guard let reply = try? JSONDecoder().decode(WatchResponse.self, from: data) else { return }
        if let name = reply.agentName, !name.isEmpty { agentName = name }
        if let paired = reply.paired { self.paired = paired }
        if let reachable = reply.reachable { phoneReachable = reachable }

        switch reply.op {
        case WatchOp.ping.rawValue:
            notice = reply.error
        case WatchOp.chat.rawValue:
            if !reply.ok {
                notice = reply.error
                chatBusy = false
                chatThinking = false
            }
        case "chatDelta":
            if let text = reply.text { chatText = text }
            chatThinking = reply.thinking ?? false
            if reply.done == true || reply.ok == false {
                responseWatchdog?.cancel()
                chatBusy = false
                chatThinking = false
                if let err = reply.error { notice = err }
            }
        case "transcript":
            guard reply.id == pendingNoteId else {
                // A late retry of an earlier recording (see recoveredTranscripts).
                let text = reply.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                if reply.error == nil, !text.isEmpty {
                    recoveredTranscripts.append(text)
                    persistRecoveredTranscripts()
                    offerRecoveredNote()
                }
                return
            }
            // Any later reply for this id is a retry, handled as recovered.
            pendingNoteId = nil
            responseWatchdog?.cancel()
            noteBusy = false
            if let err = reply.error {
                notice = err
            } else if let text = reply.text {
                noteTranscript = text
                if resolvedProject != nil {
                    saveNote()
                } else if projects.isEmpty {
                    listProjects()
                }
            }
        case WatchOp.listProjects.rawValue:
            if let list = reply.projects {
                projects = list
                notice = list.isEmpty ? "No projects on the hub." : nil
            } else if let err = reply.error {
                notice = err
            }
        case WatchOp.resolveProject.rawValue:
            if let projects = reply.projects, projects.count == 1 {
                resolvedProject = projects[0]
                ambiguousProjects = []
                notice = nil
            } else if let projects = reply.projects, projects.count > 1 {
                ambiguousProjects = projects
                resolvedProject = nil
                notice = reply.error
            } else {
                resolvedProject = nil
                notice = reply.error ?? "No match."
            }
        case WatchOp.saveNote.rawValue:
            noteBusy = false
            if reply.ok {
                noteSaved = reply.text ?? "Saved."
                noteIsRecovered = false
                notice = nil
            } else {
                notice = reply.error
            }
        default:
            if let err = reply.error { notice = err }
        }
    }

    private func flushQueue() {
        let session = WCSession.default
        guard session.activationState == .activated else { return }
        let priorCount = queuedRecordings.count
        queuedRecordings.removeAll { !FileManager.default.fileExists(atPath: $0.path) }
        if queuedRecordings.count != priorCount { persistPendingRecordings() }
        for item in queuedRecordings {
            guard !activeTransferIds.contains(item.id) else { continue }
            let url = URL(fileURLWithPath: item.path)
            activeTransferIds.insert(item.id)
            session.transferFile(url, metadata: ["id": item.id, "kind": item.kind])
        }
    }

    private func transferFinished(id: String?, kind: String?, path: String, error: String?) {
        let resolvedId = id ?? queuedRecordings.first(where: { $0.path == path })?.id
        guard let resolvedId else { return }
        activeTransferIds.remove(resolvedId)
        if let error {
            notice = "The recording could not reach iPhone: \(error)"
            if kind == "chat" {
                chatBusy = false
                chatThinking = false
            } else {
                noteBusy = false
            }
            return
        }
        if let item = queuedRecordings.first(where: { $0.id == resolvedId }) {
            try? FileManager.default.removeItem(atPath: item.path)
        }
        queuedRecordings.removeAll { $0.id == resolvedId }
        persistPendingRecordings()
    }

    private func loadPendingRecordings() {
        guard queuedRecordings.isEmpty,
              let data = UserDefaults.standard.data(forKey: Self.pendingRecordingsKey),
              let stored = try? JSONDecoder().decode([QueuedRecording].self, from: data) else {
            return
        }
        queuedRecordings = stored.filter { FileManager.default.fileExists(atPath: $0.path) }
        persistPendingRecordings()
    }

    private func persistPendingRecordings() {
        if queuedRecordings.isEmpty {
            UserDefaults.standard.removeObject(forKey: Self.pendingRecordingsKey)
        } else if let data = try? JSONEncoder().encode(queuedRecordings) {
            UserDefaults.standard.set(data, forKey: Self.pendingRecordingsKey)
        }
    }

    /// Put the oldest recovered transcript on screen when no note is in hand.
    private func offerRecoveredNote() {
        guard !noteBusy, noteTranscript.isEmpty, noteSaved == nil,
              !recoveredTranscripts.isEmpty else { return }
        noteTranscript = recoveredTranscripts.removeFirst()
        persistRecoveredTranscripts()
        noteIsRecovered = true
        notice = "Recovered an earlier note — choose a project to save it."
        if projects.isEmpty { listProjects() }
    }

    private func loadRecoveredTranscripts() {
        guard recoveredTranscripts.isEmpty,
              let stored = UserDefaults.standard.stringArray(forKey: Self.recoveredTranscriptsKey) else {
            return
        }
        recoveredTranscripts = stored
    }

    private func persistRecoveredTranscripts() {
        if recoveredTranscripts.isEmpty {
            UserDefaults.standard.removeObject(forKey: Self.recoveredTranscriptsKey)
        } else {
            UserDefaults.standard.set(recoveredTranscripts, forKey: Self.recoveredTranscriptsKey)
        }
    }

    private func armResponseWatchdog(kind: String) {
        responseWatchdog?.cancel()
        responseWatchdog = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(90))
            guard !Task.isCancelled, let self else { return }
            if kind == "chat", self.chatBusy {
                self.chatBusy = false
                self.chatThinking = false
                self.notice = "The iPhone did not finish this turn. Your recording is saved; try again when it reconnects."
            } else if kind != "chat", self.noteBusy {
                self.noteBusy = false
                // Its transcript may still arrive later; treat it as recovered.
                self.pendingNoteId = nil
                self.notice = "The iPhone did not finish transcribing. Your recording is saved for retry."
            }
        }
    }
}
