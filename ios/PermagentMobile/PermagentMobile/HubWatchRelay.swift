// WatchConnectivity relay — the iPhone is the watch's hop to the hub.
//
// Direct Watch voice uses its own narrow credential. The fallback relay
// keeps each queued recording bound to the iPhone's original pairing.

import Foundation
import UIKit
import WatchConnectivity
import Combine

@MainActor
final class HubWatchRelay: NSObject, WCSessionDelegate {
    static let shared = HubWatchRelay()
    private var processingFiles: Set<URL> = []
    private var draining = false
    private var started = false

    private var followCurrentChat: AnyCancellable?

    func start() {
        guard !started else {
            Task { await drainPendingFiles() }
            return
        }
        guard WCSession.isSupported() else { return }
        started = true
        let session = WCSession.default
        session.delegate = self
        session.activate()
        // The suite's current chat moved: clear the watch transcript and mint
        // the standalone voice credential against the new conversation.
        CurrentChatMonitor.shared.start()
        followCurrentChat = CurrentChatMonitor.shared.$change.compactMap { $0 }.sink { [weak self] _ in
            self?.send(WatchResponse.ack(UUID().uuidString, op: "chatReset"))
            WatchVoiceProvisioner.shared.currentChatChanged()
        }
        Task { await drainPendingFiles() }
    }

    func pushStatus(durable: Bool = false) {
        WatchVoiceProvisioner.shared.refreshIfNeeded()
        Task {
            let name = AgentIdentity.shared.displayName
            let pairing = await APIClient.shared.meetingPairing()
            let paired = pairing != nil
            let payload = WatchResponse(
                id: UUID().uuidString,
                ok: true,
                op: WatchOp.ping.rawValue,
                text: nil,
                agentName: name,
                paired: paired,
                reachable: true,
                thinking: nil,
                done: true,
                projects: nil,
                error: paired ? nil : "Open Permagent on iPhone and pair with your hub.",
                device: pairing?.deviceId
            )
            send(payload, durable: durable)
        }
    }

    // MARK: WCSessionDelegate

    nonisolated func session(_ session: WCSession,
                             activationDidCompleteWith activationState: WCSessionActivationState,
                             error: Error?) {
        Task { @MainActor in pushStatus() }
    }

    nonisolated func sessionDidBecomeInactive(_ session: WCSession) {}

    nonisolated func sessionDidDeactivate(_ session: WCSession) {
        session.activate()
    }

    nonisolated func sessionWatchStateDidChange(_ session: WCSession) {
        Task { @MainActor in pushStatus() }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveMessageData messageData: Data,
                             replyHandler: @escaping (Data) -> Void) {
        let reply = UncheckedReply(replyHandler)
        Task { @MainActor in
            reply(Self.encode(await handle(messageData)))
        }
    }

    nonisolated func session(_ session: WCSession, didReceiveMessageData messageData: Data) {
        #if DEBUG
        if Self.acceptInjected(messageData) { return }
        #endif
        Task { @MainActor in
            _ = await handle(messageData)
        }
    }

    nonisolated func session(_ session: WCSession, didReceive file: WCSessionFile) {
        // The incoming file is deleted when this method returns — copy it
        // first, then hop to the actor to transcribe.
        let requestId = (file.metadata?["id"] as? String) ?? UUID().uuidString
        let kind = (file.metadata?["kind"] as? String) ?? "note"
        #if DEBUG
        if file.metadata?["injected"] as? Bool == true {
            NSLog("permagent-inject: received INJECTED (not real) watch audio id=%@ kind=%@; hub request unchanged",
                  requestId, kind)
        }
        #endif
        do {
            let dest = try Self.stage(file: file.fileURL, requestId: requestId, kind: kind,
                                      device: file.metadata?["device"] as? String)
            Task { @MainActor in
                await processStagedFile(at: dest, requestId: requestId, kind: kind)
            }
        } catch {
            Task { @MainActor in
                send(WatchResponse.fail(
                    requestId,
                    op: kind == "chat" ? "chatDelta" : "transcript",
                    "The iPhone could not save the incoming recording."
                ))
            }
        }
    }

    nonisolated func session(_ session: WCSession,
                             didReceiveUserInfo userInfo: [String: Any] = [:]) {
        if let data = userInfo["request"] as? Data {
            Task { @MainActor in
                let reply = await handle(data)
                send(reply)
            }
        }
    }

    // MARK: Handle

    private func handle(_ data: Data) async -> WatchResponse {
        guard let req = try? JSONDecoder().decode(WatchRequest.self, from: data) else {
            return WatchResponse.fail("", op: "error", "Malformed watch request.")
        }
        let current = await APIClient.shared.meetingPairing()
        if req.op == .ping {
            let paired = current != nil
            return WatchResponse(
                id: req.id, ok: true, op: req.op.rawValue,
                text: nil, agentName: AgentIdentity.shared.displayName,
                paired: paired, reachable: true, thinking: nil, done: true,
                projects: nil,
                error: paired ? nil : "Open Permagent on iPhone and pair with your hub.", device: current?.deviceId
            )
        }
        guard let pairing = current, req.device == pairing.deviceId else {
            pushStatus(durable: true)
            return WatchResponse.fail(req.id, op: req.op.rawValue, "Pairing changed. Check your iPhone.")
        }
        switch req.op {
        case .ping: return .ack(req.id, op: req.op.rawValue)
        case .chat:
            guard let text = req.text?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !text.isEmpty else {
                return WatchResponse.fail(req.id, op: req.op.rawValue, "Nothing to send.")
            }
            Task { await streamChat(id: req.id, text: text, pairing: pairing) }
            return WatchResponse.ack(req.id, op: req.op.rawValue)
        case .listProjects:
            do {
                let projects = try await APIClient.shared.meetingProjects(pairing).map {
                    WatchProject(id: $0.id, name: $0.name, slug: $0.slug)
                }
                return WatchResponse(
                    id: req.id, ok: true, op: req.op.rawValue,
                    text: nil, agentName: nil, paired: true, reachable: true,
                    thinking: nil, done: true, projects: projects, error: nil
                )
            } catch {
                return WatchResponse.fail(req.id, op: req.op.rawValue, "Couldn't list projects.")
            }
        case .resolveProject:
            guard let spoken = req.text else {
                return WatchResponse.fail(req.id, op: req.op.rawValue, "Say a project name.")
            }
            do {
                let projects = try await APIClient.shared.meetingProjects(pairing).map {
                    WatchProject(id: $0.id, name: $0.name, slug: $0.slug)
                }
                switch ProjectMatcher.match(spoken: spoken, among: projects) {
                case .none:
                    return WatchResponse.fail(req.id, op: req.op.rawValue,
                                              "No project matched “\(spoken)”.")
                case .one(let project):
                    return WatchResponse(
                        id: req.id, ok: true, op: req.op.rawValue,
                        text: project.name, agentName: nil, paired: true, reachable: true,
                        thinking: nil, done: true, projects: [project], error: nil
                    )
                case .many(let matches):
                    return WatchResponse(
                        id: req.id, ok: false, op: req.op.rawValue,
                        text: nil, agentName: nil, paired: true, reachable: true,
                        thinking: nil, done: true, projects: matches,
                        error: "Several projects match. Say the full name."
                    )
                }
            } catch {
                return WatchResponse.fail(req.id, op: req.op.rawValue, "Couldn't reach the hub.")
            }
        case .saveNote:
            guard let projectId = req.projectId,
                  let body = req.text?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !body.isEmpty else {
                return WatchResponse.fail(req.id, op: req.op.rawValue, "Missing note or project.")
            }
            do {
                try await APIClient.shared.saveWatchNote(body, project: projectId, request: req.id, pairing: pairing)
                let name = (try? await APIClient.shared.meetingProjects(pairing))?
                    .first(where: { $0.id == projectId })?.name ?? "the project"
                return WatchResponse(
                    id: req.id, ok: true, op: req.op.rawValue,
                    text: "Saved to \(name).", agentName: nil, paired: true, reachable: true,
                    thinking: nil, done: true, projects: nil, error: nil
                )
            } catch {
                return WatchResponse.fail(req.id, op: req.op.rawValue, "Couldn't save the note.")
            }
        }
    }

    /// A recording which the hub may not have received stays available
    /// locally. It must never become an automatic turn in a different chat.
    private func keepQuestion(_ recording: URL?, id: String, reason: String) -> Bool {
        guard let recording else {
            send(.fail(id, op: "chatDelta", reason))
            return false
        }
        let kept = RecordingStore.shared.keepStranded(clipAt: recording) != nil
        let detail = kept ? "Recording saved on iPhone." : "Check the iPhone recording inbox."
        send(.fail(id, op: "chatDelta", "\(reason) \(detail)"))
        return kept
    }

    /// True means the staged input can be retired. A socket error alone
    /// never establishes that the Mac accepted the turn.
    @discardableResult
    private func streamChat(id: String, text: String, pairing: MeetingPairing, recording: URL? = nil) async -> Bool {
        if recording != nil {
            // The user's own line, as soon as it exists (live + durable).
            var line = WatchResponse.ack(id, op: "chatTranscript")
            line.text = text
            send(line)
        }
        NotificationCenter.default.post(name: .watchTurnChanged, object: nil)
        defer {
            NotificationCenter.default.post(name: .watchTurnChanged, object: nil,
                                            userInfo: ["finished": true])
        }
        CurrentChatMonitor.shared.setBusy("watch", true)
        defer { CurrentChatMonitor.shared.setBusy("watch", false) }
        do {
            let draft = try MobileWorkDraft.watchRequest(text, id: id)
            if let recording, try !WatchClip.reserveRoute(for: recording, home: draft != nil) {
                throw MobileWorkDraft.SubmissionError.interrupted
            }
            if let draft {
                _ = try await APIClient.shared.stageWork(draft, in: nil, expected: pairing)
                var done = WatchResponse.ack(id, op: "chatDelta")
                done.text = "Request received. Check Home on your Mac for the review."
                done.done = true
                send(done)
                return true
            }
        } catch {
            let reason = (error as? MobileWorkDraft.SubmissionError) ?? .unavailable
            send(.fail(id, op: "chatDelta", reason.rawValue))
            if reason != .unavailable, let recording {
                return RecordingStore.shared.keepStranded(clipAt: recording) != nil
            }
            return false
        }
        // Refused before: it is a draft now, never sent again.
        if let answer = WatchDraft.load().answer(for: id) {
            send(.fail(id, op: "chatDelta", answer))
            return true
        }
        // A previous transcription attempt failed before it could pin a
        // conversation. Never replay it into the chat that happens to be open.
        if let recording, FileManager.default.fileExists(atPath: Self.retryMarker(for: recording).path) {
            return keepQuestion(recording, id: id, reason: "This older question wasn't sent.")
        }
        var acc = AssistantAccumulator()
        var blocked = false
        var chat: String?
        var accepted = false
        do {
            // Watch chat joins the suite-wide current chat (shared with the
            // phone chat and voice views, the desktop and the Orb).
            let sid = try await MobileSession.currentChatSessionId()
            chat = sid
            var lastSent = Date.distantPast
            for try await delta in APIClient.shared.replyStream(text, sessionId: sid, expected: pairing) {
                if delta.accepted {
                    accepted = true
                    // Save the receipt before suspending for the next frame.
                    // A crash during the reply must not resubmit the question.
                    if let recording { WatchChatHandoff.recordCompletion(for: recording) }
                }
                acc.apply(delta)
                if !delta.blockedActions.isEmpty { blocked = true }
                if let approval = delta.awaitingApproval {
                    // Something the owner must answer is never held back.
                    var ask = WatchResponse.ack(id, op: "chatDelta")
                    ask.text = "I asked to use \(approval.toolName) — approve or deny on your iPhone."
                    send(ask, durable: true)
                    lastSent = Date()
                    continue
                }
                // One message per token floods WCSession (sends fail and the
                // fallbacks pile up behind the final reply). Progress at ~1 Hz.
                guard Date().timeIntervalSince(lastSent) >= 1 else { continue }
                lastSent = Date()
                // The wrist shows the reply, so it follows the same hold as the
                // phone's chat (ChatTurnModel): no text or reasoning until the turn is
                // done. This keep-alive carries no words and keeps the watch's
                // thinking state and watchdog going. `acc` still gets everything.
                var payload = WatchResponse.ack(id, op: "chatDelta")
                payload.thinking = true
                send(payload, durable: false)
            }
            try Task.checkCancellation()
            guard accepted else { throw URLError(.networkConnectionLost) }
            var done = WatchResponse.ack(id, op: "chatDelta")
            done.done = true
            done.text = ChatConnection.watchDone(acc.text, blocked: blocked)
            send(done)
            return true
        } catch APIError.daemon(let message)
            where !accepted && (message == ChatConnection.needsPhone || message == ChatConnection.chatOnMacOnly) {
            // The relay never signs and cannot move chats, so sending again
            // cannot help. The words wait with the chat they were meant for.
            let macOnly = message == ChatConnection.chatOnMacOnly
            WatchDraft.change { $0.keep(text, id: id, chat: chat, macOnly: macOnly) }
            NotificationCenter.default.post(name: .watchWordsKept, object: nil)
            send(.fail(id, op: "chatDelta", WatchDraft.load().answer(for: id) ?? message))
            return true
        } catch APIError.daemon(let message) {
            guard accepted else { return keepQuestion(recording, id: id, reason: message) }
            var failure = WatchResponse.fail(id, op: "chatDelta", message)
            if !acc.tail.isEmpty { failure.text = acc.tail }
            send(failure)
            return true
        } catch {
            guard accepted else {
                return keepQuestion(recording, id: id, reason: "Couldn't confirm delivery.")
            }
            // Acceptance proves delivery, not that the answer finished.
            send(.fail(id, op: "chatDelta", "Your Mac received the question. Check Chat for the reply."))
            return true
        }
    }

    /// Returns true when the recording no longer needs to be kept: the hub
    /// transcribed it (and, for chat, took the turn), or the file is gone.
    private func transcribeFile(at url: URL, requestId: String, kind: String) async -> Bool {
        switch WatchChatHandoff.recovery(for: url) {
        case .complete:
            return true
        case .review:
            return keepQuestion(url, id: requestId, reason: "Check Chat before sending again.")
        case .process:
            break
        }
        guard let pairing = await APIClient.shared.meetingPairing(),
              WatchClip(file: url)?.matches(pairing.deviceId) == true else {
            let kept = RecordingStore.shared.keepStranded(clipAt: url) != nil
            send(.fail(requestId, op: kind == "chat" ? "chatDelta" : "transcript",
                       "Pairing unconfirmed. Recording held on iPhone."))
            return kept
        }
        // Kept as words already: the recording does not go to the Mac again.
        if WatchDraft.load().refused.contains(requestId) { return true }
        let data = await Task.detached(priority: .userInitiated) {
            try? Data(contentsOf: url)
        }.value
        guard let data else {
            send(WatchResponse.fail(requestId, op: kind == "chat" ? "chatDelta" : "transcript",
                                    "Couldn't read the recording. Unlock your iPhone."))
            return false
        }
        do {
            let text = try await APIClient.shared.transcribe(wav: data, expected: pairing)
            if kind == "chat" {
                let clipped = text.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !clipped.isEmpty else {
                    send(WatchResponse.fail(requestId, op: "chatDelta", "I didn't catch that."))
                    return true
                }
                return await streamChat(id: requestId, text: clipped, pairing: pairing, recording: url)
            }
            // 2026-11-06 (QA Area 6 S2 repair): the WAV is deleted once this
            // returns true, so only claim delivery when the transcript is
            // durably on its way (`send` falls back to transferUserInfo); with
            // no active session it would be dropped silently. The Watch queues
            // a late (retried) transcript for an explicit project choice
            // instead of auto-saving it — see WatchRelay.recoveredTranscripts.
            guard WCSession.default.activationState == .activated else { return false }
            var payload = WatchResponse.ack(requestId, op: "transcript")
            payload.text = text
            payload.done = true
            send(payload)
            return true
        } catch APIError.dictationUnavailable {
            send(WatchResponse.fail(requestId, op: kind == "chat" ? "chatDelta" : "transcript",
                                    "No local dictation model on the hub. The iPhone kept the recording."))
            return false
        } catch {
            if kind == "chat" {
                return keepQuestion(url, id: requestId, reason: "Couldn't transcribe the question.")
            }
            send(WatchResponse.fail(requestId, op: "transcript",
                                    "Transcription failed. The iPhone kept the recording and will retry."))
            return false
        }
    }

    /// `durable` payloads (the final reply, transcripts, failures, pairing
    /// updates) are ALWAYS queued with transferUserInfo before this returns
    /// (callers delete the audio and end their background lease right after),
    /// plus a live message when the watch is reachable; the watch drops the
    /// duplicate. Progress deltas are live-only: a queued stale delta arriving
    /// after the reply is worse than a missed one.
    private func send(_ payload: WatchResponse, durable: Bool = true) {
        let data = Self.encode(payload)
        let session = WCSession.default
        guard session.activationState == .activated else { return }
        if session.isReachable { Self.sendMessageData(session, data) }
        if durable { session.transferUserInfo(["payload": data]) }
    }

    /// The error handler runs on WCSession's queue; build it nonisolated so
    /// it does not inherit main-actor isolation (Swift 6 libdispatch trap).
    private nonisolated static func sendMessageData(_ session: WCSession, _ data: Data) {
        session.sendMessageData(data, replyHandler: nil, errorHandler: { @Sendable _ in })
    }

    private static func encode(_ payload: WatchResponse) -> Data {
        (try? JSONEncoder().encode(payload)) ?? Data()
    }

    // 2026-11-06 (QA flow-tests Area 6, S2): this used to delete the staged
    // WAV in a `defer` whether or not the hub ever got it. The Watch deletes
    // its own copy once the transfer to the phone succeeds, so a sleeping or
    // off-tailnet hub lost the recording on both devices while the Watch said
    // "saved for retry". Now the WAV is deleted only after durable success;
    // otherwise it stays in the inbox with a `.retry` marker and is picked up
    // again by `drainPendingFiles` (on launch, and after the next delivery).
    private func processStagedFile(at url: URL, requestId: String, kind: String) async {
        guard processingFiles.insert(url).inserted else { return }
        let lease = PhoneBackgroundLease(name: "Permagent watch voice \(requestId)")
        var delivered = false
        defer {
            processingFiles.remove(url)
            if delivered {
                let recorded = kind != "chat" || WatchChatHandoff.recordCompletion(for: url)
                try? FileManager.default.removeItem(at: url)
                try? FileManager.default.removeItem(at: Self.retryMarker(for: url))
                if recorded && !FileManager.default.fileExists(atPath: url.path) {
                    try? FileManager.default.removeItem(at: WatchClip.routeMarker(for: url))
                }
            } else {
                Self.markForRetry(url)
            }
            lease.end()
        }
        delivered = await transcribeFile(at: url, requestId: requestId, kind: kind)
        if delivered && !draining {
            // The hub is reachable again: retry anything an earlier failure kept.
            Task { await drainPendingFiles() }
        }
    }

    nonisolated private static func retryMarker(for wav: URL) -> URL {
        wav.deletingPathExtension().appendingPathExtension("retry")
    }

    /// Record a failed attempt next to the kept WAV (attempt count + time),
    /// so a kept recording is visibly pending rather than silently orphaned.
    nonisolated private static func markForRetry(_ wav: URL) {
        let marker = retryMarker(for: wav)
        let previous = (try? String(contentsOf: marker, encoding: .utf8))?
            .split(separator: " ").first.flatMap { Int($0) } ?? 0
        let line = "\(previous + 1) \(ISO8601DateFormatter().string(from: Date()))\n"
        try? line.write(to: marker, atomically: true, encoding: .utf8)
    }

    func drainPendingFiles() async {
        guard !draining else { return }
        draining = true
        defer { draining = false }
        let inbox = Self.inboxDirectory()
        guard let files = try? FileManager.default.contentsOfDirectory(
            at: inbox,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        ) else { return }
        for file in files where file.pathExtension == "wav" {
            guard let clip = WatchClip(file: file) else { continue }
            await processStagedFile(at: file, requestId: clip.id, kind: clip.kind)
        }
    }

    #if DEBUG
    private nonisolated static let injectLock = NSLock()
    private nonisolated(unsafe) static var injectChunks: [String: [Int: Data]] = [:]

    /// DEBUG-only: the watch hook sends injected audio as chunked messages
    /// (see WatchRelay.sendInjected). Reassemble, stage like a file transfer.
    nonisolated private static func acceptInjected(_ message: Data) -> Bool {
        let magic = Data("PGINJ1".utf8)
        guard message.count > 10, message.prefix(6) == magic else { return false }
        let lenBytes = [UInt8](message[6..<10])
        let hlen = lenBytes.reduce(0) { ($0 << 8) | Int($1) }
        guard message.count >= 10 + hlen,
              let header = try? JSONSerialization.jsonObject(with: message[10..<(10 + hlen)]) as? [String: Any],
              header["injected"] as? Bool == true,
              let index = header["index"] as? Int, let total = header["total"] as? Int
        else { return true }
        let requestId = (header["id"] as? String) ?? UUID().uuidString
        let kind = (header["kind"] as? String) ?? "note"
        injectLock.lock()
        var parts = injectChunks[requestId] ?? [:]
        parts[index] = message.subdata(in: (10 + hlen)..<message.count)
        injectChunks[requestId] = parts
        let complete = parts.count == total
        if complete { injectChunks[requestId] = nil }
        injectLock.unlock()
        guard complete else { return true }
        var audio = Data()
        for i in 0..<total { audio.append(parts[i] ?? Data()) }
        NSLog("permagent-inject: received INJECTED (not real) watch audio id=%@ kind=%@ bytes=%d via sendMessageData",
              requestId, kind, audio.count)
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("inject-\(UUID().uuidString).wav")
        do {
            try audio.write(to: tmp)
            let dest = try stage(file: tmp, requestId: requestId, kind: kind, device: header["device"] as? String)
            try? FileManager.default.removeItem(at: tmp)
            Task { @MainActor in
                await shared.processStagedFile(at: dest, requestId: requestId, kind: kind)
            }
        } catch {
            NSLog("permagent-inject: staging failed %@", error.localizedDescription)
        }
        return true
    }
    #endif

    nonisolated private static func stage(file source: URL,
                                          requestId: String,
                                          kind: String, device: String?) throws -> URL {
        let clip = WatchClip(id: requestId, kind: kind, device: device.flatMap(UUID.init(uuidString:)))
        var inbox = inboxDirectory()
        let files = FileManager.default
        try files.createDirectory(at: inbox, withIntermediateDirectories: true,
                                  attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? inbox.setResourceValues(values)
        let dest = inbox.appendingPathComponent(clip.filename)
        if !files.fileExists(atPath: dest.path) {
            try files.copyItem(at: source, to: dest)
        }
        return dest
    }

    nonisolated private static func inboxDirectory() -> URL {
        let base = FileManager.default.urls(
            for: .applicationSupportDirectory,
            in: .userDomainMask
        ).first ?? FileManager.default.temporaryDirectory
        return base.appendingPathComponent("WatchRelayInbox", isDirectory: true)
    }
}

@MainActor
private final class PhoneBackgroundLease {
    nonisolated(unsafe) private var identifier: UIBackgroundTaskIdentifier = .invalid

    init(name: String) {
        identifier = UIApplication.shared.beginBackgroundTask(withName: name) { [weak self] in
            self?.end()
        }
    }

    func end() {
        guard identifier != .invalid else { return }
        UIApplication.shared.endBackgroundTask(identifier)
        identifier = .invalid
    }

    deinit {
        let id = identifier
        if id != .invalid {
            Task { @MainActor in UIApplication.shared.endBackgroundTask(id) }
        }
    }
}

/// WatchConnectivity reply handlers are not Sendable. The session already
/// invokes them across queues; this only makes the hop the compiler can see.
private struct UncheckedReply: @unchecked Sendable {
    let handler: (Data) -> Void
    init(_ handler: @escaping (Data) -> Void) { self.handler = handler }
    func callAsFunction(_ data: Data) { handler(data) }
}
