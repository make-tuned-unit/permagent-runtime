// Daemon API client — the phone is a thin client of the hub (MULTI_DEVICE.md).
// Same bearer pairing model as the web: one token, stored in the Keychain.

import Foundation

enum APIError: Error {
    case unauthorized, badStatus(Int), notPaired, dictationUnavailable, daemon(String)

    /// A 5xx may follow a message the hub already stored.
    var mayHaveArrived: Bool {
        if case .badStatus(let code) = self { return ChatConnection.mayHaveArrived(status: code) }
        return false
    }
}

actor APIClient {
    static let shared = APIClient()
    private var config: HubConfig?
    private var inspectedChatModes: [String: Bool] = [:]

    /// Stores the pairing. The in-memory client only switches once the Keychain
    /// write succeeded, so the two never disagree; false means nothing changed.
    @discardableResult
    func pair(_ config: HubConfig) -> Bool {
        guard KeychainStore.save(config) else { return false }
        self.config = config
        if !eventSubscribers.isEmpty { connectEvents(config) }
        return true
    }

    /// Add a learned hub id to the pairing the phone holds, ONLY if the Keychain still
    /// holds exactly `expected` (compare-and-swap). The whole check-and-save runs
    /// inside the actor with no suspension point, so a re-pair (`pair`) cannot land
    /// between the check and the write. Returns the saved pairing, or nil when the
    /// owner re-paired meanwhile (the stale id is dropped) or the Keychain refused.
    func setHubId(_ hubId: String, ifPairingIs expected: HubConfig) -> HubConfig? {
        guard let next = PairingHubIdUpdate.updated(current: KeychainStore.loadResult(), expected: expected, hubId: hubId),
              KeychainStore.save(next) else { return nil }
        config = next
        return next
    }

    func loadSavedPairing() {
        #if DEBUG
        if DesignPreview.enabled { return }
        #endif
        if config == nil { config = KeychainStore.load() }
    }

    var isPaired: Bool { currentConfig() != nil }

    enum HubHealth: Equatable { case online, unreachable, rejected }

    /// Short-timeout probe for the "Your Mac" row. Uses a route that REQUIRES the
    /// bearer (`/status` is public), so a 401 really means "the hub no longer
    /// accepts this phone"; no answer at all means unreachable.
    func probeHealth(timeout: TimeInterval = 8) async -> HubHealth {
        guard let config = currentConfig() else { return .unreachable }
        var req = URLRequest(url: config.baseURL.appendingPathComponent(HubRoutes.tokenProbe))
        req.httpMethod = "GET"
        req.timeoutInterval = timeout
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        guard let (_, resp) = try? await URLSession.shared.data(for: req),
              let http = resp as? HTTPURLResponse else { return .unreachable }
        switch HubRoutes.tokenVerdict(statusCode: http.statusCode) {
        case .rejected: return .rejected
        case .accepted: return .online
        case .unreachable: return .unreachable
        }
    }

    /// The stored pairing (base URL + bearer token) — for consumers that open
    /// their own connections (the /voice WebSocket does query-param auth).
    func currentConfig() -> HubConfig? {
        loadSavedPairing()
        return config
    }

    func get<T: Decodable>(_ path: String, as type: T.Type) async throws -> T {
        try await request(path, method: "GET", body: Optional<Int>.none)
    }

    func post<T: Decodable, B: Encodable>(_ path: String, body: B, as type: T.Type) async throws -> T {
        try await request(path, method: "POST", body: body)
    }

    /// Only the device-bound request endpoint can supply these receipts. Never
    /// ask the shared transcript or the master's Home queue for a fallback.
    func workReceipts() async throws -> [MobileWorkReceipt] {
        struct List: Decodable { let items: [MobileWorkReceipt] }
        guard let config = currentConfig(), config.deviceId?.isEmpty == false else {
            throw APIError.notPaired
        }
        var req = MobileWorkReceipt.listRequest(baseURL: config.baseURL)
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        let (data, response) = try await URLSession.shared.data(for: req, delegate: PrivateEndpointRedirects.refuse)
        try Task.checkCancellation()
        try Self.check(response)
        guard currentConfig() == config else { throw APIError.notPaired }
        return try JSONDecoder().decode(List.self, from: data).items
    }

    /// Used by the iPhone composer and explicit Watch requests. No implicit ordinary chat send on
    /// unsupported commands, timeouts or an older hub. Confirm chat privacy
    /// independently even if the UI just switched conversations.
    func stageWork(_ draft: MobileWorkDraft, in session: String?, expected: MeetingPairing? = nil) async throws -> String {
        guard let config = currentConfig(), config.deviceId?.isEmpty == false else {
            throw MobileWorkDraft.SubmissionError.unpaired
        }
        if let expected { _ = try meetingConfig(expected) }
        guard !PrivateMediaChat.isCommand(draft.text) else { throw MobileWorkDraft.SubmissionError.privateChat }
        var req = try draft.request(baseURL: config.baseURL)
        let id: String
        if let session { id = session } else { id = try await MobileSession.fetchCurrentChatId() }
        guard !id.isEmpty, currentConfig() == config else { throw MobileWorkDraft.SubmissionError.unavailable }
        let (_, isPrivate, _) = try await inspectChat(id, config: config)
        guard !isPrivate else { throw MobileWorkDraft.SubmissionError.privateChat }
        guard currentConfig() == config else { throw MobileWorkDraft.SubmissionError.unpaired }
        // The hub independently checks this is still the current ordinary
        // conversation. This hint never authorizes starting a worker.
        req.setValue(id, forHTTPHeaderField: "X-Permagent-Chat-Session")
        try Task.checkCancellation()
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        let (data, response) = try await URLSession.shared.data(for: req, delegate: PrivateEndpointRedirects.refuse)
        guard currentConfig() == config, let http = response as? HTTPURLResponse else {
            throw MobileWorkDraft.SubmissionError.unavailable
        }
        return try MobileWorkDraft.acceptedID(status: http.statusCode, data: data)
    }

    /// Approval always uses the pairing and the exact fields shown in the
    /// review sheet. Don't follow redirects or re-use a cached preview.
    func openDecisions() async throws -> [OpenDecision] {
        struct List: Decodable { let items: [OpenDecision] }
        guard let config = currentConfig() else { throw APIError.notPaired }
        var req = OpenDecision.listRequest(baseURL: config.baseURL)
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        let (data, response) = try await URLSession.shared.data(for: req, delegate: PrivateEndpointRedirects.refuse)
        try Self.check(response)
        guard currentConfig() == config else { throw APIError.notPaired }
        return try JSONDecoder().decode(List.self, from: data).items
    }

    func answerDecision(_ preview: OpenDecision, choice: MobileDecisionChoice) async throws -> MobileDecisionResult {
        guard let config = currentConfig() else { throw APIError.notPaired }
        // Ask for Face ID before the freshness read, so nothing can change
        // while the prompt is up.
        let ticket: ApprovalTicket? = switch choice {
        case .reject: nil
        case .approveAfterReview: try await unlockIfEnrolled()
        case .endGoal:
            try await ApprovalKey.$reason.withValue(
                preview.declinesFix ? "Decline this security fix." : "Cancel this goal."
            ) { try await unlockIfEnrolled() }
        }
        let fresh = try await openDecisions()
        guard currentConfig() == config,
              var req = try preview.request(for: choice, matching: fresh, baseURL: config.baseURL)
        else { return .failed("The decision changed or expired. Review the latest request.") }
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        try Task.checkCancellation()
        // Signed only through the check this tap produced.
        let (data, response) = try await perform(req, config: config, delegate: PrivateEndpointRedirects.refuse,
                                                 mode: .whenRequired, ticket: ticket)
        if let refused = MobileDecisionReceipt.refusal(status: (response as? HTTPURLResponse)?.statusCode,
                                                       body: data) { return refused }
        try Self.check(response)
        guard currentConfig() == config else { throw APIError.notPaired }
        return try JSONDecoder().decode(MobileDecisionReceipt.self, from: data)
            .result(for: preview.id, choice: choice, status: (response as? HTTPURLResponse)?.statusCode,
                    declinesFix: preview.declinesFix)
    }

    // ── Face ID approvals ──────────────────────────────────────────────────

    private func approvalIdentity(_ config: HubConfig) -> ApprovalIdentity? {
        guard let key = config.approvalKey, let hubId = config.hubId, !hubId.isEmpty,
              let deviceId = config.deviceId, !deviceId.isEmpty else { return nil }
        return ApprovalIdentity(baseURL: config.baseURL, hubId: hubId, deviceId: deviceId, key: key)
    }

    private func approvalSender(_ config: HubConfig,
                                delegate: (any URLSessionTaskDelegate)? = nil) -> ApprovalSender {
        ApprovalSender(
            holder: Approvals.holder,
            identity: approvalIdentity(config),
            pairing: config,
            current: { await self.currentConfig() },
            delegate: delegate,
            transport: { try await URLSession.shared.data(for: $0, delegate: $1) })
    }

    /// The one signed path: decisions, `send` and chat replies. Nothing is
    /// signed and nothing prompts unless the caller says the owner tapped it.
    /// (`post`, `postData` and `response` bypass it; no route there needs Face ID.)
    private func perform(_ request: URLRequest, config: HubConfig,
                         delegate: (any URLSessionTaskDelegate)? = nil,
                         mode: ApprovalSigningMode = .never,
                         ticket: ApprovalTicket? = nil) async throws -> (Data, URLResponse) {
        do {
            return try await approvalSender(config, delegate: delegate).send(request, mode: mode, ticket: ticket)
        } catch ApprovalError.needsPairing where !ApprovalCapability.current().available {
            throw ApprovalError.noBiometrics
        }
    }

    /// May prompt. Nil when this pairing has no key.
    func unlockIfEnrolled(since tap: Int? = nil) async throws -> ApprovalTicket? {
        guard let config = currentConfig(), let identity = approvalIdentity(config) else { return nil }
        return try await Approvals.holder.unlock(key: identity.key, since: tap)
    }

    /// Never prompts: the check that is live now, if one is.
    func liveApproval() async -> ApprovalTicket? {
        guard let config = currentConfig(), let identity = approvalIdentity(config) else { return nil }
        return await Approvals.holder.liveTicket(key: identity.key)
    }

    /// The owner tapped "Allow with Face ID". Throws why it could not be done.
    func unlockForApproval() async throws -> ApprovalTicket {
        guard let ticket = try await unlockIfEnrolled() else {
            throw ApprovalCapability.current().available ? ApprovalError.needsPairing : ApprovalError.noBiometrics
        }
        return ticket
    }

    typealias ApprovalStatus = ApprovalKeyStatus

    func approvalStatus() async -> ApprovalStatus {
        await Approvals.holder.status(key: currentConfig().flatMap(approvalIdentity)?.key,
                                      available: ApprovalCapability.current().available)
    }

    /// Fire-and-refresh command POST for endpoints that answer 204/No Content or
    /// a body we don't need (schedule run_now / pause / unpause / kill). Sends no
    /// request body and discards the response; the caller reloads to reflect the
    /// new state. Using `post(...)` here would throw — it tries to JSON-decode an
    /// empty 204 body.
    func send(_ path: String, method: String = "POST", mode: ApprovalSigningMode = .never) async throws {
        guard let config = currentConfig() else { throw APIError.notPaired }
        var req = URLRequest(url: config.baseURL.appendingPathComponent(path))
        req.httpMethod = method
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        let (_, resp) = try await perform(req, config: config, mode: mode)
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }
    }

    /// `send` with a JSON body, for endpoints whose response body we don't
    /// need (set_provider answers a shape that varies by daemon version —
    /// only the status matters here).
    func send<B: Encodable>(_ path: String, method: String = "POST", body: B,
                            mode: ApprovalSigningMode = .never) async throws {
        guard let config = currentConfig() else { throw APIError.notPaired }
        var req = URLRequest(url: config.baseURL.appendingPathComponent(path))
        req.httpMethod = method
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONEncoder().encode(body)
        let (_, resp) = try await perform(req, config: config, mode: mode)
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }
    }

    /// POST that returns the raw body. `/config/read` answers a bare JSON
    /// value (`true` / `null` / a string), not an object `get` can decode —
    /// same contract the desktop `readConfig` uses.
    func postData<B: Encodable>(_ path: String, body: B) async throws -> Data {
        guard let config = currentConfig() else { throw APIError.notPaired }
        var req = URLRequest(url: config.baseURL.appendingPathComponent(path))
        req.httpMethod = "POST"
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONEncoder().encode(body)
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }
        return data
    }

    /// Multipart upload of a recorded clip to the local dictation model
    /// (POST /api/dictation/transcribe → `{ text }`). The daemon reads the first
    /// multipart field regardless of name; we send it as `audio`. A 503 surfaces
    /// as `APIError.badStatus(503)` — "no local dictation model configured" — so
    /// the Notes composer can explain the setup gap rather than read as a crash.
    func transcribe(_ audio: Data, filename: String = "dictation.wav", mimeType: String = "audio/wav") async throws -> String {
        guard let config = currentConfig() else { throw APIError.notPaired }
        let boundary = "PermagentBoundary-\(UUID().uuidString)"
        var req = URLRequest(url: config.baseURL.appendingPathComponent("/api/dictation/transcribe"))
        req.httpMethod = "POST"
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        req.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        var body = Data()
        body.appendString("--\(boundary)\r\n")
        body.appendString("Content-Disposition: form-data; name=\"audio\"; filename=\"\(filename)\"\r\n")
        body.appendString("Content-Type: \(mimeType)\r\n\r\n")
        body.append(audio)
        body.appendString("\r\n--\(boundary)--\r\n")
        req.httpBody = body
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }
        struct TranscribeResponse: Decodable { let text: String }
        return try JSONDecoder().decode(TranscribeResponse.self, from: data).text
    }

    private func request<T: Decodable, B: Encodable>(
        _ path: String, method: String, body: B?
    ) async throws -> T {
        guard let config = currentConfig() else { throw APIError.notPaired }
        let (data, _) = try await response(path, method: method, body: body, config: config)
        return try JSONDecoder().decode(T.self, from: data)
    }

    private func response<B: Encodable>(_ path: String, method: String, body: B?, config: HubConfig, inspectPrivacy: Bool = false) async throws -> (Data, HTTPURLResponse) {
        var req = URLRequest(url: config.baseURL.appendingPathComponent(path))
        req.httpMethod = method
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        if let body {
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try JSONEncoder().encode(body)
        }
        let (data, resp) = try await URLSession.shared.data(for: req, delegate: inspectPrivacy ? PrivateEndpointRedirects.refuse : nil)
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }
        return (data, http)
    }

    func createPrivateMediaChat() async throws -> String {
        struct Create: Encodable { let workingDir = "/tmp"; let privateMedia = true }
        struct Session: Decodable { let id: String }
        guard let config = currentConfig() else { throw APIError.notPaired }
        let (data, http) = try await response("/api/sessions", method: "POST", body: Create(), config: config, inspectPrivacy: true)
        guard PrivateMediaChat.confirmed(by: http) else {
            throw APIError.daemon("Update your Mac to use private media chat. Your request stays on this iPhone.")
        }
        let id = try JSONDecoder().decode(Session.self, from: data).id
        guard !id.isEmpty, currentConfig()?.token == config.token else { throw APIError.notPaired }
        let key = PrivateMediaChat.key(hub: config.baseURL, session: id)
        UserDefaults.standard.set(true, forKey: key)
        inspectedChatModes[key] = true
        return id
    }

    private func inspectChat(_ id: String, config: HubConfig) async throws -> (Data, Bool, chatState: String?) {
        let (data, http) = try await response("/api/sessions/\(id)", method: "GET", body: Optional<Int>.none, config: config, inspectPrivacy: true)
        guard let current = currentConfig(), current.baseURL == config.baseURL,
              current.token == config.token else { throw APIError.notPaired }
        let key = PrivateMediaChat.key(hub: config.baseURL, session: id)
        if PrivateMediaChat.confirmed(by: http) { UserDefaults.standard.set(true, forKey: key) }
        let isPrivate = UserDefaults.standard.bool(forKey: key)
        inspectedChatModes[key] = isPrivate
        return (data, isPrivate, http.value(forHTTPHeaderField: "X-Permagent-Chat-State"))
    }

    /// `running` comes from the hub's `active_request_ids` when the snapshot
    /// carries it (newer hubs); nil otherwise.
    func readChat(_ id: String) async throws -> (bubbles: [ChatBubble], isPrivate: Bool, running: Bool?, chatState: String?) {
        guard let config = currentConfig() else { throw APIError.notPaired }
        let (data, isPrivate, chatState) = try await inspectChat(id, config: config)
        let chat = try ChatTranscript.read(data, chatState: chatState)
        return (chat.rows, isPrivate, chat.running, chatState)
    }

    private func privateReply(_ id: String, config: HubConfig, explicit: Bool) async throws -> Bool {
        let key = PrivateMediaChat.key(hub: config.baseURL, session: id)
        if explicit || UserDefaults.standard.bool(forKey: key) { return true }
        if let known = inspectedChatModes[key] { return known }
        return try await inspectChat(id, config: config).1
    }

    private struct EventSubscriber {
        let types: Set<String>
        let continuation: AsyncStream<HubEvents.Update>.Continuation
    }
    private var eventSubscribers: [UUID: EventSubscriber] = [:]
    private var eventConnection: Task<Void, Never>?
    private var eventsConnected = false

    /// The chat monitor, decisions badge and visible roster share one socket.
    func eventStream(types: Set<String>) -> AsyncStream<HubEvents.Update>? {
        guard let config = currentConfig() else { return nil }
        let id = UUID()
        let (stream, continuation) = AsyncStream<HubEvents.Update>.makeStream()
        eventSubscribers[id] = EventSubscriber(types: types, continuation: continuation)
        continuation.onTermination = { _ in Task { await self.removeEventSubscriber(id) } }
        if eventsConnected { continuation.yield(.connected) }
        if eventConnection == nil { connectEvents(config) }
        return stream
    }

    private func connectEvents(_ config: HubConfig) {
        eventConnection?.cancel()
        eventsConnected = false
        eventConnection = Task {
            await HubEvents.observe(baseURL: config.baseURL, token: config.token) { update in
                await self.publishEvent(update)
            }
        }
    }

    private func publishEvent(_ update: HubEvents.Update) {
        guard !Task.isCancelled else { return }
        switch update {
        case .connected: eventsConnected = true
        case .disconnected:
            eventsConnected = false
            return
        case .changed: break
        }
        for subscriber in eventSubscribers.values {
            if case .changed(let frame) = update, !subscriber.types.contains(frame.type) { continue }
            subscriber.continuation.yield(update)
        }
    }

    private func removeEventSubscriber(_ id: UUID) {
        eventSubscribers.removeValue(forKey: id)
        if eventSubscribers.isEmpty {
            eventConnection?.cancel()
            eventConnection = nil
            eventsConnected = false
        }
    }

    /// Ask Henry on the hub and stream the reply. Yields the assistant's reply
    /// as it arrives — `text` (the answer) and `thinking` (the reasoning, if an
    /// extended-thinking model). The hub does the work; this device only
    /// relays the ask and renders the reply.
    ///
    /// 2026-11-06 (QA flow-tests Area 6, Flow 3, F7): this used legacy
    /// `POST /reply`, whose agent is cancelled the moment the HTTP stream
    /// breaks (`reply.rs`), so a phone that locked or lost signal killed the
    /// task on the Mac, and `/sessions/{id}/events` never saw the turn, so
    /// catch-up concluded "nothing running". Now it takes the desktop's path:
    /// subscribe to `GET /sessions/{id}/events`, then `POST
    /// /sessions/{id}/reply` (returns at once; the hub owns the turn), and
    /// render only frames tagged with this turn's request id. Dropping this
    /// stream cancels nothing on the hub; callers treat a loss as "stopped
    /// watching" and catch up from the transcript.
    nonisolated func replyStream(_ text: String, sessionId: String, privateMedia: Bool = false, expected: MeetingPairing? = nil, signing: ApprovalSigningMode = .never, ticket: ApprovalTicket? = nil, approval: ReplyApproval? = nil, chatState: String? = nil) -> AsyncThrowingStream<ReplyDelta, Error> {
        AsyncThrowingStream { continuation in
            let work = Task {
                do {
                    await loadSavedPairing()
                    guard let config = await self.config else {
                        continuation.finish(throwing: APIError.notPaired); return
                    }
                    if let expected, try await self.meetingConfig(expected) != config { throw APIError.notPaired }
                    let requestId = UUID().uuidString.lowercased()
                    let isPrivate = try await self.privateReply(sessionId, config: config, explicit: privateMedia || PrivateMediaChat.isCommand(text))

                    // 1. Watch first, so no frame of this turn can slip past
                    //    between starting it and listening (the hub's replay
                    //    buffer would cover that too; this is cheaper).
                    var comps = URLComponents(
                        url: config.baseURL.appendingPathComponent("/sessions/\(sessionId)/events"),
                        resolvingAgainstBaseURL: false
                    )!
                    comps.queryItems = [URLQueryItem(name: "token", value: config.token)]
                    var watch = URLRequest(url: comps.url!)
                    watch.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                    watch.timeoutInterval = 600
                    let (bytes, watchResp) = try await URLSession.shared.bytes(for: watch)
                    try Self.check(watchResp)

                    // 2. Start the turn on the hub.
                    guard await self.currentConfig()?.token == config.token else { throw APIError.notPaired }
                    var req = URLRequest(url: config.baseURL.appendingPathComponent(PrivateMediaChat.replyPath(session: sessionId, isPrivate: isPrivate)))
                    req.httpMethod = "POST"
                    req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
                    req.setValue("application/json", forHTTPHeaderField: "Content-Type")
                    req.httpBody = try SessionReplyRequest.body(
                        requestId: requestId, text: text,
                        created: Int(Date().timeIntervalSince1970), approval: approval,
                        chatState: chatState)
                    let (body, resp) = try await self.perform(req, config: config, delegate: isPrivate ? PrivateEndpointRedirects.refuse : nil, mode: approval == nil ? signing : .always, ticket: ticket)
                    if let http = resp as? HTTPURLResponse,
                       let refusal = ChatConnection.replyRefusal(status: http.statusCode, body: body) {
                        throw APIError.daemon(refusal)
                    }
                    try Self.check(resp)
                    // The hub has the message: anything that fails from here on is
                    // a lost connection, not an unsent message.
                    continuation.yield(ReplyDelta(text: "", thinking: "", awaitingApproval: nil, accepted: true))

                    // 3. Render this turn's frames. The parsing — including the
                    //    segment-break bookkeeping that fixes "…works.Let me dig
                    //    deeper…" — lives in ReplyStreamParser (ChatStream.swift)
                    //    so the regression tests can drive it with raw SSE lines.
                    var parser = ReplyStreamParser()
                    for try await line in bytes.lines {
                        // Single-pass JSON decode (filters by chat_request_id and
                        // parses the frame once per SSE line instead of twice).
                        for step in parser.steps(for: line, matchingRequestId: requestId) {
                            switch step {
                            case .delta(let delta):
                                continuation.yield(delta)
                            case .finish:
                                continuation.finish(); return
                            case .error(let message):
                                continuation.finish(throwing: APIError.daemon(message)); return
                            }
                        }
                    }
                    // The watch ended without a terminal frame (hub restart, or
                    // the hub closing a lagging subscriber). The turn's fate is
                    // unknown here: report a loss so the caller catches up from
                    // the transcript instead of showing a silently cut answer.
                    continuation.finish(throwing: URLError(.networkConnectionLost))
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in work.cancel() }
        }
    }

    private static func check(_ resp: URLResponse) throws {
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }
    }

    /// One frame from the session's reattachable event stream.
    enum SessionEvent: Sendable {
        /// The daemon's first frame: the session's in-flight request ids. Empty
        /// means nothing is running — the stored transcript is the whole truth.
        case activeRequests([String])
        /// The turn finished (a terminal Finish frame arrived).
        case finished
        /// The turn ended in an error the hub reported for it.
        case errored(String)
    }

    /// Reattach to a session's live event stream (GET /sessions/{id}/events).
    ///
    /// This is how a phone that was locked or closed mid-reply catches up: the
    /// hub keeps running the turn regardless of who is watching, and this
    /// stream's opening ActiveRequests frame says whether one is still live.
    /// Deliberately NOT used for token-level rendering — replayed frames can
    /// span earlier turns, so the caller re-fetches the stored transcript for
    /// content and uses this stream only for "is it done yet".
    nonisolated func sessionEvents(sessionId: String) -> AsyncThrowingStream<SessionEvent, Error> {
        AsyncThrowingStream { continuation in
            let work = Task {
                do {
                    await loadSavedPairing()
                    guard let config = await self.config else {
                        continuation.finish(throwing: APIError.notPaired); return
                    }
                    var comps = URLComponents(
                        url: config.baseURL.appendingPathComponent("/sessions/\(sessionId)/events"),
                        resolvingAgainstBaseURL: false
                    )!
                    comps.queryItems = [URLQueryItem(name: "token", value: config.token)]
                    var req = URLRequest(url: comps.url!)
                    req.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                    req.timeoutInterval = 600

                    let (bytes, resp) = try await URLSession.shared.bytes(for: req)
                    guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
                    if http.statusCode == 401 { throw APIError.unauthorized }
                    guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }

                    struct Frame: Decodable {
                        let type: String
                        let request_ids: [String]?
                        let chat_request_id: String?
                        let error: String?
                    }
                    // 2026-11-06 (F7): phone turns now run on this bus too, and
                    // a plain connect replays earlier turns' frames — an old
                    // turn's Finish must not end the wait for the live one.
                    var live = Set<String>()
                    for try await line in bytes.lines {
                        guard line.hasPrefix("data: ") else { continue }
                        guard let data = String(line.dropFirst(6)).data(using: .utf8),
                              let frame = try? JSONDecoder().decode(Frame.self, from: data)
                        else { continue }
                        switch frame.type {
                        case "ActiveRequests":
                            live = Set(frame.request_ids ?? [])
                            continuation.yield(.activeRequests(frame.request_ids ?? []))
                        case "Finish", "Error":
                            // An untagged Error is the hub's "reload" signal.
                            if let rid = frame.chat_request_id, !live.contains(rid) { break }
                            // Either way the turn is over; the transcript holds
                            // whatever truth there is.
                            // A tagged Error is that turn's error, not a Finish.
                            if frame.type == "Error", frame.chat_request_id != nil {
                                continuation.yield(.errored(frame.error ?? "The hub reported an error."))
                            } else {
                                continuation.yield(.finished)
                            }
                        default:
                            break
                        }
                    }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            // A caller that stops reading (the first ActiveRequests frame is all a
            // probe needs) must not leave the socket open for ten minutes.
            continuation.onTermination = { _ in work.cancel() }
        }
    }
}

// ── Dictation → note → to-dos (the phone's capture path) ─────────────────────
//
// Three existing hub surfaces, stitched together for capture-on-the-go:
//   POST /api/dictation/transcribe        — the hub's LOCAL Whisper (multipart WAV)
//   POST /api/projects/{id}/notes         — the note row + Brain index (the note
//                                           contract — source/description — is
//                                           enforced daemon-side)
//   POST /api/projects/{id}/cards         — confirmed to-dos as board cards
//
// The phone records; the hub transcribes. No cloud STT, ever.

/// A project row for the picker (camelCase like every projects/cards route).
struct ProjectSummary: Decodable, Identifiable, Equatable {
    let id: String
    let slug: String
    let name: String
    let description: String
    let status: String
}

/// A board column (used only to check "does this project have a board at all").
struct BoardColumn: Decodable, Identifiable {
    let id: String
    let name: String
    let position: Int
}

/// The created note row (snake_case — ProjectNote has no serde rename).
struct CreatedNote: Decodable {
    let id: String
    let project_id: String
    let capture_id: UUID?
    let triage: MeetingReceipt?
}

/// Only the fields needed to disambiguate a manual project contact pick.
struct MeetingContact: Decodable, Identifiable {
    let entity_uuid: String
    let display_name: String
    let canonical_id: String
    let is_self: Bool
    let kind: String
    var id: String { entity_uuid }
    var attendee: MeetingDestination.Attendee { .init(entityUuid: entity_uuid, displayName: display_name) }
}

enum MeetingUploadError: Error {
    case wrongHub, wrongTarget, unconfirmed
}

extension APIClient {
    func projects() async throws -> [ProjectSummary] {
        try await get("/api/projects", as: [ProjectSummary].self)
    }

    func columns(projectId: String) async throws -> [BoardColumn] {
        try await get("/api/projects/\(projectId)/columns", as: [BoardColumn].self)
    }

    func createNote(projectId: String, title: String?, body: String) async throws -> CreatedNote {
        struct Req: Encodable { let title: String?; let body: String }
        return try await post("/api/projects/\(projectId)/notes",
                              body: Req(title: title, body: body), as: CreatedNote.self)
    }

    // One private, memory-only transport for capture. Never cache authenticated
    // transcripts, contact lists or unsent drafts, including on a pairing switch.
    private static let meetingSession: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.urlCache = nil
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        return URLSession(configuration: configuration)
    }()

    func meetingPairing() -> MeetingPairing? {
        guard let config = currentConfig() else { return nil }
        return MeetingPairing(key: config.pairingKey, deviceId: config.deviceId)
    }

    private func meetingConfig(_ expected: MeetingPairing?) throws -> HubConfig {
        guard let config = currentConfig() else { throw APIError.notPaired }
        guard let expected, let current = meetingPairing(), expected.matches(current) else {
            throw MeetingUploadError.wrongHub
        }
        return config
    }

    private func meetingData(
        _ path: String, config: HubConfig, body: Data? = nil, projectHint: String? = nil
    ) async throws -> Data {
        guard currentConfig() == config else { throw MeetingUploadError.wrongHub }
        var url = config.baseURL.appendingPathComponent(path)
        if let projectHint {
            guard MeetingDestination.validProject(projectHint) else { throw MeetingUploadError.wrongTarget }
            url = url.appending(queryItems: [URLQueryItem(name: "projectId", value: projectHint)])
        }
        var request = URLRequest(url: url)
        request.timeoutInterval = body == nil ? 15 : 60
        request.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        if let body {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
        }
        try Task.checkCancellation()
        let (data, response) = try await Self.meetingSession.data(for: request, delegate: PrivateEndpointRedirects.refuse)
        guard config == currentConfig() else { throw MeetingUploadError.wrongHub }
        try Self.check(response)
        return data
    }

    func saveWatchNote(_ body: String, project: String, request: String, pairing: MeetingPairing) async throws {
        guard MeetingDestination.validProject(project), let id = UUID(uuidString: request) else {
            throw MeetingUploadError.wrongTarget
        }
        let config = try meetingConfig(pairing)
        let path = "/api/projects/\(project)/recordings/\(id.uuidString.lowercased())/note"
        let data = try await meetingData(path, config: config,
            body: JSONEncoder().encode(["title": "Watch note", "body": body]))
        let note = try JSONDecoder().decode(CreatedNote.self, from: data)
        guard note.project_id == project, note.capture_id == id, !note.id.isEmpty,
              note.triage == nil else { throw MeetingUploadError.unconfirmed }
    }

    func meetingProjects(_ pairing: MeetingPairing) async throws -> [ProjectSummary] {
        let config = try meetingConfig(pairing)
        let data = try await meetingData("/api/projects", config: config)
        return try JSONDecoder().decode([ProjectSummary].self, from: data)
            .filter { MeetingDestination.validProject($0.id) }
    }

    func meetingContacts(_ destination: MeetingDestination) async throws -> [MeetingContact] {
        guard MeetingDestination.validProject(destination.projectId) else { throw MeetingUploadError.wrongTarget }
        let config = try meetingConfig(destination.pairing)
        let data = try await meetingData("/api/projects/\(destination.projectId)/people", config: config)
        let rows = try JSONDecoder().decode([MeetingContact].self, from: data)
        let keyed = Dictionary(grouping: rows, by: \.entity_uuid)
        let labels = Dictionary(grouping: rows, by: \.canonical_id)
        return rows.filter {
            !$0.is_self && $0.kind == "person" && $0.attendee.isValid && keyed[$0.id]?.count == 1
                && !$0.canonical_id.isEmpty && labels[$0.canonical_id]?.count == 1
        }
    }

    /// Both project endpoints also resolve slugs. If the original project was
    /// deleted while we were offline, don't file into a slug lookalike.
    func fileRecording(_ recording: CapturedRecording) async throws -> CreatedNote {
        struct Project: Decodable { let id: String }
        guard let project = recording.projectId, recording.isReadyToFile,
              let pairing = recording.destination?.pairing, recording.canSend(to: pairing) else {
            throw MeetingUploadError.wrongTarget
        }
        let config = try meetingConfig(pairing)
        let path = "/api/projects/\(project)"
        let current = try await meetingData(path, config: config)
        guard try JSONDecoder().decode(Project.self, from: current).id == project else {
            throw MeetingUploadError.wrongTarget
        }

        let payload: Data
        let target: String
        if recording.kind == .meeting {
            target = path + "/notes"
            guard let request = MeetingFiling(recording) else { throw MeetingUploadError.wrongTarget }
            payload = try JSONEncoder().encode(request)
        } else {
            guard let request = QuickNoteFiling(recording) else { throw MeetingUploadError.wrongTarget }
            target = request.path
            payload = try JSONEncoder().encode(request)
        }
        let data = try await meetingData(target, config: config, body: payload)
        let note = try JSONDecoder().decode(CreatedNote.self, from: data)
        guard note.project_id == project, !note.id.isEmpty,
              recording.kind != .note || (note.capture_id == recording.id && note.triage == nil),
              recording.kind != .meeting || note.triage?.matches(
                recording: recording.id, project: project, note: note.id
              ) == true else { throw MeetingUploadError.unconfirmed }
        return note
    }

    func meetingReceipt(_ bookmark: MeetingBookmark) async throws -> MeetingReceipt {
        guard bookmark.isValid else { throw MeetingUploadError.wrongTarget }
        let config = try meetingConfig(bookmark.pairing)
        let path = "/api/projects/\(bookmark.projectId)/recordings/\(bookmark.id.uuidString.lowercased())/triage"
        let data = try await meetingData(path, config: config)
        let receipt = try JSONDecoder().decode(MeetingReceipt.self, from: data)
        guard receipt.matches(recording: bookmark.id, project: bookmark.projectId, note: bookmark.noteId) else {
            throw MeetingUploadError.unconfirmed
        }
        return receipt
    }

    /// A single read supplies the current proposals and any confirmed CRM row.
    func meetingReview(_ bookmark: MeetingBookmark, receipt: MeetingReceipt) async throws -> MeetingReview {
        guard bookmark.isValid, receipt.status == "completed",
              receipt.matches(recording: bookmark.id, project: bookmark.projectId, note: bookmark.noteId) else {
            throw MeetingUploadError.unconfirmed
        }
        let config = try meetingConfig(bookmark.pairing)
        // Recording IDs can also label a note in another project. Ask the
        // hub to check ownership before sending any transcript or CRM data.
        let data = try await meetingData(
            "/api/meetings/\(bookmark.id.uuidString.lowercased())", config: config, projectHint: bookmark.projectId
        )
        guard let review = try MeetingReview(data: data, receipt: receipt,
                contactId: bookmark.contactId?.uuidString.lowercased()) else { throw MeetingUploadError.unconfirmed }
        return review
    }

    /// One confirmed to-do → a standard card. `columnId` nil lets the daemon
    /// place it in the project's first column; tagged so its origin is queryable.
    func createCard(projectId: String, title: String, noteId: String) async throws {
        struct Meta: Encodable { let source: String; let note_id: String }
        struct Req: Encodable {
            let title: String
            let cardType: String
            let createdBy: String
            let metadataJson: Meta
        }
        struct Resp: Decodable { let id: String }
        _ = try await post(
            "/api/projects/\(projectId)/cards",
            body: Req(title: title, cardType: "standard", createdBy: "user",
                      metadataJson: Meta(source: "permagent.note.dictation", note_id: noteId)),
            as: Resp.self
        )
    }

    /// Upload a WAV clip to the hub's local-Whisper transcriber. 503 means the
    /// hub has no dictation model configured — surfaced as `.dictationUnavailable`
    /// so the UI can show a setup hint instead of a generic failure.
    func transcribe(wav: Data, expected: MeetingPairing? = nil) async throws -> String {
        guard let config = currentConfig() else { throw APIError.notPaired }
        if let expected { _ = try meetingConfig(expected) }
        let boundary = "permagent-\(UUID().uuidString)"
        var req = URLRequest(url: config.baseURL.appendingPathComponent("/api/dictation/transcribe"))
        req.httpMethod = "POST"
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        req.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        var body = Data()
        body.append("--\(boundary)\r\n".data(using: .utf8)!)
        body.append("Content-Disposition: form-data; name=\"audio\"; filename=\"dictation.wav\"\r\n".data(using: .utf8)!)
        body.append("Content-Type: audio/wav\r\n\r\n".data(using: .utf8)!)
        body.append(wav)
        body.append("\r\n--\(boundary)--\r\n".data(using: .utf8)!)
        req.httpBody = body

        let (data, resp) = try await Self.meetingSession.data(for: req, delegate: PrivateEndpointRedirects.refuse)
        guard config == currentConfig() else { throw APIError.notPaired }
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        if http.statusCode == 503 { throw APIError.dictationUnavailable }
        guard (200..<300).contains(http.statusCode) else { throw APIError.badStatus(http.statusCode) }
        struct Resp: Decodable { let text: String }
        return try JSONDecoder().decode(Resp.self, from: data).text
    }

    /// Upload one meeting SEGMENT for transcription.
    ///
    /// Distinct from `transcribe(wav:)` in the two ways the meeting queue
    /// needs. It gives the segment a long enough timeout to be transcribed —
    /// minutes of audio on a CPU Whisper, where the default 60 seconds would
    /// abandon a request the hub was still working on and make a working setup
    /// look broken. And it preserves the daemon's own error text as
    /// `APIError.daemon`, because "the hub could not decode this segment" and
    /// "the hub is asleep" call for completely different words on screen, and
    /// a bare status code cannot tell them apart.
    ///
    /// Returning normally is the ONLY signal that authorises deleting the
    /// audio this data came from. Every throw retains it.
    func transcribeSegment(_ audio: Data, filename: String, mimeType: String, destination: MeetingDestination) async throws -> String {
        guard MeetingDestination.validProject(destination.projectId) else { throw MeetingUploadError.wrongTarget }
        let config = try meetingConfig(destination.pairing)
        let boundary = "permagent-\(UUID().uuidString)"
        var req = URLRequest(url: config.baseURL.appendingPathComponent("/api/dictation/transcribe"))
        req.httpMethod = "POST"
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        req.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        // A meeting segment is minutes of audio and the hub transcribes it on
        // CPU; the default 60 s resource timeout would abandon a request the
        // hub was still working on and make a working setup look broken.
        req.timeoutInterval = 300
        var body = Data()
        body.append("--\(boundary)\r\n".data(using: .utf8)!)
        body.append("Content-Disposition: form-data; name=\"audio\"; filename=\"\(filename)\"\r\n".data(using: .utf8)!)
        body.append("Content-Type: \(mimeType)\r\n\r\n".data(using: .utf8)!)
        body.append(audio)
        body.append("\r\n--\(boundary)--\r\n".data(using: .utf8)!)
        req.httpBody = body

        let (data, resp) = try await Self.meetingSession.data(for: req, delegate: PrivateEndpointRedirects.refuse)
        guard config == currentConfig() else { throw MeetingUploadError.wrongHub }
        guard let http = resp as? HTTPURLResponse else { throw APIError.badStatus(0) }
        if http.statusCode == 401 { throw APIError.unauthorized }
        if http.statusCode == 503 { throw APIError.dictationUnavailable }
        guard (200..<300).contains(http.statusCode) else {
            let detail = String(data: data, encoding: .utf8)?
                .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            throw APIError.daemon(detail.isEmpty ? "HTTP \(http.statusCode)" : detail)
        }
        struct Resp: Decodable { let text: String }
        return try JSONDecoder().decode(Resp.self, from: data).text
    }

    /// Bare JSON value from `/config/read`. Only a literal `true` is on —
    /// matching the desktop `readFlag` (a missing key, `"true"`, or `1` is off).
    func readConfigFlag(_ key: String) async -> Bool {
        struct Req: Encodable { let key: String; let is_secret: Bool }
        guard let data = try? await postData("/config/read", body: Req(key: key, is_secret: false)) else {
            return false
        }
        return (try? JSONDecoder().decode(Bool.self, from: data)) == true
    }

    func upsertConfig(_ key: String, value: Bool) async throws {
        struct Req: Encodable { let key: String; let value: Bool; let is_secret: Bool }
        // Only the switches call this: a tap.
        try await send("/config/upsert", body: Req(key: key, value: value, is_secret: false), mode: .whenRequired)
    }

    func integrations() async throws -> [IntegrationStatus] {
        try await get("/integrations", as: [IntegrationStatus].self)
    }

    func agentRoster() async throws -> AgentRoster {
        try await get("/api/agents/roster", as: AgentRoster.self)
    }

    func pronunciations() async throws -> [String: PronunciationEntry] {
        try await get("/voice/pronunciations", as: [String: PronunciationEntry].self)
    }

    func unresolvedPronunciations() async throws -> [UnresolvedPronunciation] {
        struct Resp: Decodable { let unresolved: [UnresolvedPronunciation] }
        return try await get("/voice/pronunciations/unresolved", as: Resp.self).unresolved
    }

    func savePronunciation(word: String, soundsLike: String) async throws {
        struct Req: Encodable { let word: String; let sounds_like: String }
        try await send("/voice/pronunciations", method: "PUT",
                       body: Req(word: word, sounds_like: soundsLike))
    }

    func deletePronunciation(_ word: String) async throws {
        try await send("/voice/pronunciations/\(word)", method: "DELETE")
    }
}

struct IntegrationStatus: Decodable {
    let provider: String
    let connected: Bool
    let token_present: Bool
}

struct PronunciationEntry: Decodable {
    let ipa: String
    let sounds_like: String
}

struct UnresolvedPronunciation: Decodable, Identifiable {
    let word: String
    let spelled_out_times: Int
    var id: String { word }
}

/// Merged `/api/agents/roster` — the same surface Settings → Agents on the
/// desktop reads. `gate` is validated rather than trusted: a daemon older
/// than this app may omit it, and a missing switch must render as "no
/// switch", never as a toggle claiming off.
struct AgentRoster: Decodable {
    let workers: [RosterWorker]
    let dispatch_roster: [DispatchPersona]
}

struct AgentGate: Decodable {
    let config_key: String
    let enabled: Bool
}

struct RosterWorker: Decodable, Identifiable {
    let id: String
    let display_name: String
    let what_it_does: String
    let why_it_matters: String?
    let gate: AgentGate?
    let live_state: LiveState?

    enum CodingKeys: String, CodingKey {
        case id, display_name, what_it_does, why_it_matters, gate, live_state
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        display_name = try c.decode(String.self, forKey: .display_name)
        what_it_does = try c.decode(String.self, forKey: .what_it_does)
        why_it_matters = try c.decodeIfPresent(String.self, forKey: .why_it_matters)
        if let g = try? c.decode(AgentGate.self, forKey: .gate), !g.config_key.isEmpty {
            gate = g
        } else {
            gate = nil
        }
        live_state = try? c.decode(LiveState.self, forKey: .live_state)
    }
}

struct DispatchPersona: Decodable, Identifiable {
    let key: String
    var id: String { key }
    let display_name: String
    let role: String
    let engine: String
    let gate: AgentGate?
    let availability: Availability?

    enum CodingKeys: String, CodingKey {
        case key, display_name, role, engine, gate, availability
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decode(String.self, forKey: .key)
        display_name = try c.decode(String.self, forKey: .display_name)
        role = try c.decode(String.self, forKey: .role)
        engine = try c.decodeIfPresent(String.self, forKey: .engine) ?? ""
        if let g = try? c.decode(AgentGate.self, forKey: .gate), !g.config_key.isEmpty {
            gate = g
        } else {
            gate = nil
        }
        availability = try? c.decode(Availability.self, forKey: .availability)
    }

    var engineLabel: String { engine.replacingOccurrences(of: "_", with: " ") }
}

struct LiveState: Decodable {
    enum Kind { case ok(String), notQueryable, unavailable(String) }
    let kind: Kind
    enum CodingKeys: String, CodingKey { case status, value, reason }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .status) {
        case "ok":
            kind = .ok(try c.decodeIfPresent(String.self, forKey: .value) ?? "")
        case "unavailable":
            kind = .unavailable(try c.decodeIfPresent(String.self, forKey: .reason) ?? "")
        default:
            kind = .notQueryable
        }
    }
}

struct Availability: Decodable {
    enum Kind { case available, unavailable(String), probeFailed(String) }
    let kind: Kind
    enum CodingKeys: String, CodingKey { case status, reason }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .status) {
        case "available":
            kind = .available
        case "probe_failed":
            kind = .probeFailed(try c.decodeIfPresent(String.self, forKey: .reason) ?? "")
        default:
            kind = .unavailable(try c.decodeIfPresent(String.self, forKey: .reason) ?? "")
        }
    }
}

// The /reply request + event shapes, the stream parser, and the transcript
// mapping all live in ChatStream.swift — Foundation-only so the regression
// tests compile them without the app target.

/// The suite-wide CURRENT chat session (the hub owns the id; this install
/// caches it for offline use) - shared by phone chat, phone voice, the Watch
/// relay and the Watch voice credential.
///
/// The hub does NOT create sessions lazily — that assumption (in the comment
/// this replaces) is why chat never worked from the phone. Minting a UUID
/// locally and posting it as `session_id` made `/reply` answer 200 and then
/// immediately fail its stream with
/// `Failed to read session for <uuid>: Session not found`, which the UI
/// reported as "Couldn't reach Henry" — pointing at the network while the
/// network was fine (diagnosed from the hub log, 2026-08-04).
///
/// The phone must ask the hub for the id and use what it is given.
enum MobileSession {
    static let key = "ai.permagent.ios-chat-session"

    private struct SessionResponse: Decodable { let id: String }
    private struct CreateBody: Encodable { let workingDir: String }

    /// Load an existing hub session's history as chat bubbles.
    ///
    /// This is READ-ONLY with respect to the suite-wide current chat: browsing
    /// an older conversation must not yank the desktop, the Orb and the Watch
    /// off the live one. A session becomes current only when the user SENDS in
    /// it (`makeCurrent`) or starts a new chat (`startNewChat`).
    ///
    /// Tool traffic is dropped: a resumed thread should read the way it read
    /// when it was live - the user's words and the agent's answers - not a
    /// transcript of every tool call underneath them.
    static func adopt(_ id: String) async throws -> [ChatBubble] {
        try await APIClient.shared.readChat(id).bubbles
    }

    /// The last current-chat id the hub gave us - the offline fallback and the
    /// id cold launch puts back on screen. Read-only, never creates.
    static var persistedId: String? {
        UserDefaults.standard.string(forKey: key)
    }

    private struct CurrentResponse: Decodable {
        let sessionId: String
        enum CodingKeys: String, CodingKey { case sessionId = "session_id" }
    }
    private struct SelectBody: Encodable {
        let session_id: String?
        let origin_client: String
    }

    private static let transport = CurrentChatTransport(
        fetchCurrent: { try await fetchCurrentChatId() },
        startNew: {
            try await APIClient.shared.post(
                "/api/chat/current-session/new",
                body: SelectBody(session_id: nil, origin_client: CurrentChatFollow.origin),
                as: CurrentResponse.self).sessionId
        },
        select: { id in
            try await APIClient.shared.send(
                "/api/chat/current-session", method: "POST",
                body: SelectBody(session_id: id, origin_client: CurrentChatFollow.origin))
        },
        legacyCreate: {
            try await APIClient.shared.post(
                "/api/sessions", body: CreateBody(workingDir: "/tmp"), as: SessionResponse.self).id
        },
        routeMissing: { error in
            if case APIError.badStatus(let code) = error { return code == 404 || code == 405 }
            return false
        })

    /// The hub's current id, straight from the hub (no cache write).
    static func fetchCurrentChatId() async throws -> String {
        try await APIClient.shared.get("/api/chat/current-session", as: CurrentResponse.self).sessionId
    }

    /// The suite-wide CURRENT chat session: what phone text chat, phone voice,
    /// the Watch relay and the Watch voice credential all use.
    ///
    /// Asked of the hub on every call (a cheap GET). The cached id answers only
    /// when the hub is unreachable; a hub that predates the route falls back to
    /// the old per-install session flow. Never mints a local id.
    static func currentChatSessionId() async throws -> String {
        try await CurrentChat.resolve(transport, defaults: .standard, key: key)
    }

    /// Thin alias kept for existing call sites.
    static func chatSessionId() async throws -> String {
        try await currentChatSessionId()
    }

    /// "New chat": the hub creates a fresh plain chat and makes it current for
    /// every surface. Nothing is deleted - the old thread stays in History.
    static func startNewChat() async throws -> String {
        try await CurrentChat.startNew(transport, defaults: .standard, key: key)
    }

    /// Make an existing chat current (the user sent in it). 404 / 422 (not a
    /// plain chat) and an old hub are ignored; returns whether it took.
    @discardableResult
    static func makeCurrent(_ id: String) async -> Bool {
        await CurrentChat.makeCurrent(id, transport, defaults: .standard, key: key)
    }
}

/// Follows the hub's current chat for the whole app: `current_chat_session_changed`
/// frames on /events, plus a catch-up on foreground and on voice start (frames
/// are lost while backgrounded). Views react to `change`; busy sources (a text
/// reply, a voice turn, a Watch turn) defer the switch until they go quiet.
@MainActor
final class CurrentChatMonitor: ObservableObject {
    static let shared = CurrentChatMonitor()

    struct Change: Equatable {
        let sessionId: String
        let revision: Int
    }

    @Published private(set) var change: Change?
    /// The id the UI currently treats as the live chat.
    private(set) var appliedId: String? = MobileSession.persistedId

    private var follow = CurrentChatFollow()
    private var busySources: Set<String> = []
    private var loop: Task<Void, Never>?
    private var revision = 0

    func start() {
        guard loop == nil else { return }
        loop = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                if let stream = await APIClient.shared.eventStream(types: [CurrentChatFollow.eventType]) {
                    for await update in stream {
                        switch update {
                        case .connected: await self.refresh()
                        case .changed(let event): self.handle(event)
                        case .disconnected: break
                        }
                    }
                }
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }

    /// The UI now shows `id` as the live chat (own new chat, own send in a
    /// browsed chat, first resolve). Does not publish a change.
    func noteShown(_ id: String) {
        appliedId = id
        follow = CurrentChatFollow()
    }

    func setBusy(_ source: String, _ isBusy: Bool) {
        if isBusy {
            busySources.insert(source)
        } else if busySources.remove(source) != nil,
                  let id = follow.released(applied: appliedId, busy: !busySources.isEmpty) {
            apply(id)
        }
    }

    /// Foreground catch-up: ask the hub and switch if it differs.
    func refresh() async {
        guard let hub = try? await MobileSession.fetchCurrentChatId() else { return }
        reconcile(hub: hub)
    }

    func reconcile(hub: String) {
        if let id = follow.reconcile(hubCurrent: hub, applied: appliedId, busy: !busySources.isEmpty) {
            apply(id)
        }
    }

    private func handle(_ event: HubEvents.Frame) {
        guard event.type == CurrentChatFollow.eventType,
              let id = event.payload?.session_id, !id.isEmpty else { return }
        let origin = event.payload?.origin_client
        if let apply = follow.receive(sessionId: id, origin: origin, applied: appliedId,
                                      busy: !busySources.isEmpty) {
            self.apply(apply)
        }
    }

    private func apply(_ id: String) {
        UserDefaults.standard.set(id, forKey: MobileSession.key)
        appliedId = id
        revision += 1
        change = Change(sessionId: id, revision: revision)
    }
}

/// Scalar model configuration values displayed by the model picker.
struct AnyCodable: Decodable, Sendable {
    enum Value: Sendable, Equatable {
        case string(String)
        case int(Int)
        case double(Double)
        case bool(Bool)
        /// The decoder's existing fallback for an unrecognized scalar.
        case empty
    }

    let value: Value

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let s = try? c.decode(String.self) { value = .string(s) }
        else if let i = try? c.decode(Int.self) { value = .int(i) }
        else if let d = try? c.decode(Double.self) { value = .double(d) }
        else if let b = try? c.decode(Bool.self) { value = .bool(b) }
        else { value = .empty }
    }

    var string: String? {
        switch value {
        case .string(let string): return string
        case .empty: return ""
        default: return nil
        }
    }
}

enum KeychainStore {
    private static let key = "ai.permagent.hub-pairing"
    @discardableResult
    static func save(_ config: HubConfig) -> Bool {
        guard let data = try? JSONEncoder().encode(config) else { return false }
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrAccount as String: key,
        ]
        // Update in place when an item exists, so a failed write can never
        // leave the phone with no pairing (delete-then-add would).
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let updated = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if updated == errSecSuccess { return true }
        // Add only when there is genuinely no item. Any other update failure
        // must not fall through to an add that would report "duplicate" and
        // leave the old pairing in place unnoticed.
        guard updated == errSecItemNotFound else { return false }
        var add = query
        // The locked phone is the watch's network relay. Make the pairing
        // credential available after the first device unlock so a
        // WatchConnectivity background launch can authenticate while locked.
        add.merge(attributes) { _, new in new }
        return SecItemAdd(add as CFDictionary, nil) == errSecSuccess
    }
    static func load() -> HubConfig? {
        if case .found(let config) = loadResult() { return config }
        return nil
    }

    /// Like `load`, but says WHY there is no pairing: nothing stored
    /// (`notFound`), or the Keychain could not be read / the item would not decode
    /// (`unreadable`). Callers that would act on "no pairing" (clear a marker,
    /// show the pairing screen) must not treat `unreadable` as `notFound`.
    static func loadResult() -> KeychainLoad {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrAccount as String: key,
            kSecReturnData as String: true,
            kSecReturnAttributes as String: true,
        ]
        var out: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &out)
        if status == errSecItemNotFound { return .notFound }
        guard status == errSecSuccess,
              let dict = out as? [String: Any],
              let data = dict[kSecValueData as String] as? Data else { return .unreadable }
        guard let config = try? JSONDecoder().decode(HubConfig.self, from: data) else { return .unreadable }
        // Only migrate legacy items whose accessibility attribute differs,
        // avoiding an unconditional Keychain write on every hot read.
        let desired = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly as String
        if (dict[kSecAttrAccessible as String] as? String) != desired {
            let updateQuery: [String: Any] = [
                kSecClass as String: kSecClassGenericPassword,
                kSecAttrAccount as String: key,
            ]
            let accessibility: [String: Any] = [
                kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
            ]
            SecItemUpdate(updateQuery as CFDictionary, accessibility as CFDictionary)
        }
        return .found(config)
    }
}

// Multipart body assembly helper (for the dictation upload).
private extension Data {
    mutating func appendString(_ string: String) {
        if let data = string.data(using: .utf8) { append(data) }
    }
}
