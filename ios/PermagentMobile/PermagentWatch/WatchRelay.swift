import Foundation
import WatchConnectivity
import WatchKit

@MainActor
final class WatchRelay: NSObject, ObservableObject, WCSessionDelegate {
    static let shared = WatchRelay()
    private static let agentNameKey = "watchRelay.agentName.v1"

    @Published var paired = false
    @Published var phoneReachable = false
    @Published var agentName = UserDefaults.standard.string(forKey: WatchRelay.agentNameKey) ?? "your agent"
    @Published var notice: String?

    @Published var chatText = ""
    @Published var chatError: String?
    /// What the user said this turn (typed, or transcribed by the phone).
    @Published var chatUserText = ""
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

    private static let deviceKey = "watchRelay.device.v1"
    private var device = UserDefaults.standard.string(forKey: WatchRelay.deviceKey).flatMap(UUID.init(uuidString:))
    private var pendingNoteId: String?
    private var pendingSaveId: String?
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
        var device: UUID? = nil
    }

    private static let pendingRecordingsKey = "watchRelay.pendingRecordings.v1"
    private static let dedupHistoryLimit = 128
    private var started = false
    private var queuedRecordings: [QueuedRecording] = []
    private var activeTransferIds: Set<String> = []
    private var chatWatchdog: Task<Void, Never>?
    private var noteWatchdog: Task<Void, Never>?
    private var pendingBackgroundTasks: [WKWatchConnectivityRefreshBackgroundTask] = []
    private var backgroundTaskDeadline: Task<Void, Never>?
    private var chatTurn = WatchChatTurn()
    /// Note transcript ids already accepted or queued as recovered, so a
    /// duplicate transferUserInfo delivery never spawns a bogus recovery prompt.
    private var handledTranscriptIds: Set<String> = []
    private var handledTranscriptOrder: [String] = []

    func start() {
        guard WCSession.isSupported() else {
            notice = "WatchConnectivity is unavailable."
            return
        }
        if started {
            flushQueue()
            return
        }
        started = true
        let session = WCSession.default
        session.delegate = self
        session.activate()
        loadPendingRecordings()
        loadRecoveredTranscripts()
        flushQueue()
        offerRecoveredNote()
    }

    func registerBackgroundTask(_ task: WKWatchConnectivityRefreshBackgroundTask) {
        pendingBackgroundTasks.append(task)
        if backgroundTaskDeadline == nil {
            backgroundTaskDeadline = Task { @MainActor [weak self] in
                try? await Task.sleep(for: .seconds(10))
                guard !Task.isCancelled, let self else { return }
                let tasks = self.pendingBackgroundTasks
                self.pendingBackgroundTasks.removeAll()
                self.backgroundTaskDeadline = nil
                for task in tasks {
                    task.setTaskCompletedWithSnapshot(false)
                }
            }
        }
        completePendingBackgroundTasksIfIdle()
    }

    private func completePendingBackgroundTasksIfIdle() {
        guard !pendingBackgroundTasks.isEmpty else { return }
        let session = WCSession.default
        guard session.activationState == .activated, !session.hasContentPending else { return }
        let tasks = pendingBackgroundTasks
        pendingBackgroundTasks.removeAll()
        backgroundTaskDeadline?.cancel()
        backgroundTaskDeadline = nil
        for task in tasks {
            task.setTaskCompletedWithSnapshot(false)
        }
    }

    private func recordHandledTranscriptId(_ id: String) {
        guard handledTranscriptIds.insert(id).inserted else { return }
        handledTranscriptOrder.append(id)
        if handledTranscriptOrder.count > Self.dedupHistoryLimit {
            handledTranscriptIds.remove(handledTranscriptOrder.removeFirst())
        }
    }

    func ping() {
        send(WatchRequest(op: .ping, id: UUID().uuidString, text: nil, projectId: nil))
    }

    func chat(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let id = UUID().uuidString
        chatTurn.begin(id)
        chatBusy = true
        chatThinking = true
        chatText = ""
        chatError = nil
        chatUserText = trimmed
        notice = nil
        armResponseWatchdog(kind: "chat")
        send(WatchRequest(op: .chat, id: id, text: trimmed, projectId: nil))
    }

    func sendRecording(_ url: URL, kind: String) {
        let id = UUID().uuidString
        notice = nil
        if kind == "chat" {
            chatTurn.begin(id)
            chatBusy = true
            chatThinking = true
            chatText = ""
            chatError = nil
            chatUserText = ""
        } else {
            pendingNoteId = id
            // A new recording supersedes any save still awaiting its reply.
            pendingSaveId = nil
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
        queuedRecordings.append(QueuedRecording(path: url.path, id: id, kind: kind, device: device))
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
        let id = UUID().uuidString
        pendingSaveId = id
        send(WatchRequest(op: .saveNote, id: id,
                          text: noteTranscript, projectId: project.id))
    }

    // MARK: WCSessionDelegate

    nonisolated func session(_ session: WCSession,
                             activationDidCompleteWith activationState: WCSessionActivationState,
                             error: Error?) {
        // Copy Sendable bits here. WCSession is not Sendable; hopping the
        // object itself to MainActor is a Swift 6 data-race error.
        let reachable = session.isReachable
        let voice = WatchVoiceProvisioning.extract(session.receivedApplicationContext)
        Task { @MainActor in
            phoneReachable = reachable
            WatchVoiceProvisioning.shared.apply(credentialData: voice.data, clear: voice.clear)
            ping()
            flushQueue()
            completePendingBackgroundTasksIfIdle()
        }
    }

    /// The phone's standalone-voice credential (WatchVoiceProvisioning).
    nonisolated func session(_ session: WCSession,
                             didReceiveApplicationContext applicationContext: [String: Any]) {
        let voice = WatchVoiceProvisioning.extract(applicationContext)
        Task { @MainActor in
            WatchVoiceProvisioning.shared.apply(credentialData: voice.data, clear: voice.clear)
            completePendingBackgroundTasksIfIdle()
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
            completePendingBackgroundTasksIfIdle()
        }
    }

    nonisolated func session(_ session: WCSession,
                             didFinish userInfoTransfer: WCSessionUserInfoTransfer,
                             error: Error?) {
        Task { @MainActor in completePendingBackgroundTasksIfIdle() }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveMessageData messageData: Data) {
        Task { @MainActor in
            apply(messageData)
            completePendingBackgroundTasksIfIdle()
        }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveMessageData messageData: Data,
                             replyHandler: @escaping (Data) -> Void) {
        // Reply from this isolation: the handler is not Sendable, so it
        // cannot ride the MainActor hop. The ack payload is empty.
        replyHandler(Data())
        Task { @MainActor in
            apply(messageData)
            completePendingBackgroundTasksIfIdle()
        }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveUserInfo userInfo: [String: Any] = [:]) {
        if let data = userInfo["payload"] as? Data {
            Task { @MainActor in
                apply(data)
                completePendingBackgroundTasksIfIdle()
            }
        } else {
            Task { @MainActor in completePendingBackgroundTasksIfIdle() }
        }
    }

    // MARK: Private

    private func send(_ request: WatchRequest) {
        var request = request
        if request.op != .ping { request.device = device }
        guard let data = try? JSONEncoder().encode(request) else { return }
        let session = WCSession.default
        guard session.activationState == .activated else {
            sendFailed(request, message: "Open Permagent on iPhone.")
            return
        }
        if session.isReachable {
            Self.sendMessageData(session, data, request: request, relay: self)
        } else {
            session.transferUserInfo(["request": data])
            notice = "iPhone sleeping — queued."
        }
    }

    /// WCSession invokes these handlers on its own background queue. Closures
    /// formed inside a @MainActor method inherit main-actor isolation under
    /// Swift 6 and trip a libdispatch assertion, so build them here in a
    /// nonisolated context and hop to the main actor explicitly.
    private nonisolated static func sendMessageData(_ session: WCSession, _ data: Data,
                                                    request: WatchRequest, relay: WatchRelay) {
        session.sendMessageData(data, replyHandler: { @Sendable [weak relay] reply in
            Task { @MainActor in relay?.apply(reply) }
        }, errorHandler: { @Sendable [weak relay] _ in
            Task { @MainActor in relay?.sendFailed(request) }
        })
    }

    private func sendFailed(_ request: WatchRequest, message: String = "Hold your iPhone nearby.") {
        switch request.op {
        case .chat:
            guard chatTurn.matches(request.id) else { return }
            chatBusy = false
            chatThinking = false
            chatWatchdog?.cancel()
        case .saveNote:
            guard pendingSaveId == request.id else { return }
            noteBusy = false
        case .ping, .listProjects, .resolveProject:
            break
        }
        notice = message
    }

    private func apply(_ data: Data) {
        guard let reply = try? JSONDecoder().decode(WatchResponse.self, from: data) else { return }
        // Live and durable copies can arrive out of order. Check identity
        // before changing any part of the visible conversation.
        if reply.op == WatchOp.chat.rawValue || reply.op == "chatTranscript" || reply.op == "chatDelta" {
            guard chatTurn.matches(reply.id) else { return }
        }
        if let name = reply.agentName, !name.isEmpty {
            agentName = name
            UserDefaults.standard.set(name, forKey: Self.agentNameKey)
        }
        if let paired = reply.paired {
            self.paired = paired
            if reply.op == WatchOp.ping.rawValue {
                device = paired ? reply.device : nil
                UserDefaults.standard.set(device?.uuidString, forKey: Self.deviceKey)
            }
        }
        if let reachable = reply.reachable { phoneReachable = reachable }

        switch reply.op {
        case WatchOp.ping.rawValue:
            notice = reply.error
        case WatchOp.chat.rawValue:
            if !reply.ok {
                chatTurn.clear()
                chatWatchdog?.cancel()
                chatText = ""
                chatError = reply.error
                chatBusy = false
                chatThinking = false
            }
        case "chatReset":
            // The suite's current chat changed on the phone: the old
            // exchange no longer belongs to the live thread.
            guard !chatBusy else { return }
            chatTurn.clear()
            chatText = ""
            chatError = nil
            chatUserText = ""
            chatThinking = false
        case "chatTranscript":
            if let text = reply.text { chatUserText = text }
        case "chatDelta":
            let final = reply.done == true || reply.ok == false
            if !final && !chatBusy { return }
            if let text = reply.text { chatText = text }
            chatThinking = reply.thinking ?? false
            if !final { armResponseWatchdog(kind: "chat") }
            if final {
                chatTurn.clear()
                chatWatchdog?.cancel()
                chatBusy = false
                chatThinking = false
                // A late failure must replace a timeout or an earlier approval prompt.
                chatText = reply.text ?? ""
                chatError = reply.error
                notice = nil
            }
        case "transcript":
            if !reply.id.isEmpty, handledTranscriptIds.contains(reply.id) {
                return
            }
            guard reply.id == pendingNoteId else {
                // A late retry of an earlier recording (see recoveredTranscripts).
                let text = reply.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                if reply.error == nil, !text.isEmpty {
                    if !reply.id.isEmpty { recordHandledTranscriptId(reply.id) }
                    recoveredTranscripts.append(text)
                    persistRecoveredTranscripts()
                    offerRecoveredNote()
                }
                return
            }
            // Only an accepted transcript is recorded as handled. A failure
            // for this id must leave it open: the phone keeps the WAV and its
            // later successful retry reuses the id.
            if reply.error == nil, !reply.id.isEmpty { recordHandledTranscriptId(reply.id) }
            pendingNoteId = nil
            noteWatchdog?.cancel()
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
            // The phone answers live AND by userInfo; only the reply to the
            // save in flight counts, so a late copy cannot re-run "saved".
            guard !reply.id.isEmpty, reply.id == pendingSaveId else { return }
            pendingSaveId = nil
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
            var metadata: [String: Any] = ["id": item.id, "kind": item.kind]
            if let id = item.device { metadata["device"] = id.uuidString }
            #if DEBUG
            // Audio from the PERMAGENT_INJECT_WAV test hook is never passed off as a real recording.
            if url.lastPathComponent.hasPrefix("watch-injected-") {
                metadata["injected"] = true
                metadata["source"] = "injected"
                // transferFile never arrives between paired simulators, so the
                // injected clip goes as chunked sendMessageData (65 KB cap).
                if let data = try? Data(contentsOf: url) {
                    Self.sendInjected(session, data, metadata: metadata)
                    transferFinished(id: item.id, kind: item.kind, path: item.path, error: nil)
                    continue
                }
            }
            #endif
            session.transferFile(url, metadata: metadata)
        }
    }

    #if DEBUG
    /// Frame: "PGINJ1" + UInt32 BE header length + JSON header + audio chunk.
    private nonisolated static func sendInjected(_ session: WCSession, _ data: Data,
                                                 metadata: [String: Any]) {
        let chunkSize = 40_000
        let total = max(1, (data.count + chunkSize - 1) / chunkSize)
        for index in 0..<total {
            var header = metadata
            header["index"] = index
            header["total"] = total
            guard let json = try? JSONSerialization.data(withJSONObject: header) else { return }
            var frame = Data("PGINJ1".utf8)
            var len = UInt32(json.count).bigEndian
            frame.append(Data(bytes: &len, count: 4))
            frame.append(json)
            frame.append(data.subdata(in: (index * chunkSize)..<min(data.count, (index + 1) * chunkSize)))
            session.sendMessageData(frame, replyHandler: nil, errorHandler: { @Sendable error in
                NSLog("permagent-inject: chunk send failed %@", error.localizedDescription)
            })
        }
        NSLog("permagent-inject: sent INJECTED audio as %d message chunk(s), %d bytes", total, data.count)
    }
    #endif

    private func transferFinished(id: String?, kind: String?, path: String, error: String?) {
        let resolvedId = id ?? queuedRecordings.first(where: { $0.path == path })?.id
        guard let resolvedId else { return }
        activeTransferIds.remove(resolvedId)
        if let error {
            let item = queuedRecordings.first(where: { $0.id == resolvedId })
            if (kind ?? item?.kind) == "chat" {
                guard chatTurn.matches(resolvedId) else { return }
                chatWatchdog?.cancel()
                chatBusy = false
                chatThinking = false
            } else {
                guard pendingNoteId == resolvedId else { return }
                noteWatchdog?.cancel()
                noteBusy = false
            }
            notice = "The recording could not reach iPhone: \(error)"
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
        let task = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(kind == "chat" ? 40 : 90))
            guard !Task.isCancelled, let self else { return }
            if kind == "chat", self.chatBusy {
                self.chatBusy = false
                self.chatThinking = false
                // Shown in the reply slot so the orb never sits on "Thinking…".
                // A reply that lands later still replaces this (see apply).
                self.chatText = "Still waiting for a reply. Check Chat on iPhone."
            } else if kind != "chat", self.noteBusy {
                self.noteBusy = false
                // Its transcript may still arrive later; treat it as recovered.
                self.pendingNoteId = nil
                self.notice = "The iPhone did not finish transcribing. Your recording is saved for retry."
            }
        }
        if kind == "chat" {
            chatWatchdog?.cancel()
            chatWatchdog = task
        } else {
            noteWatchdog?.cancel()
            noteWatchdog = task
        }
    }
}
