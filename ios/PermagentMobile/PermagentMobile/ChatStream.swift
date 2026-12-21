// Chat stream + transcript logic, pure and UI-free.
//
// Everything here is deliberately Foundation-only so the PermagentTests
// target can compile this file directly (it depends on no app target — see
// project.yml). These units carry the chat behaviors that regressed once and
// must not regress again:
//
//   * segment spacing — tool activity between text segments is a PARAGRAPH,
//     never a glue joint ("…works.Let me dig deeper…", reported 2026-08-06);
//   * connection-loss classification — locking the phone mid-reply is
//     "stopped watching", never "reply failed";
//   * transcript restoration — stored multi-segment messages rehydrate with
//     the same paragraph breaks the live stream draws.

import Foundation

// ── Decisions shared by phone Chat, Voice and Inbox ────────────────────────

enum MobileDecisionChoice: String, Encodable, Sendable {
    case reject
    case approveAfterReview = "approve"
}

struct OpenDecision: Decodable, Identifiable, Equatable, Sendable {
    let id: String
    let kind: String
    let status: String
    let headline: String?
    let detail: String?
    let goal_title: String?
    let goal_id: String?
    let project_id: String?
    let tier: Int?
    let approveStartsReview: Bool?
    let payload: Payload?

    struct Payload: Decodable, Equatable, Sendable {
        let request_id: String?
        let action_class: String?
        let description: String?
        let requested_by: String?

        // Other decision kinds may have a different payload shape.
        private enum Keys: String, CodingKey { case request_id, action_class, description, requested_by }
        init(from decoder: Decoder) throws {
            let fields = try? decoder.container(keyedBy: Keys.self)
            request_id = try? fields?.decode(String.self, forKey: .request_id)
            action_class = try? fields?.decode(String.self, forKey: .action_class)
            description = try? fields?.decode(String.self, forKey: .description)
            requested_by = try? fields?.decode(String.self, forKey: .requested_by)
        }
    }

    /// Voice requests can rank below the first ten inbox rows.
    static func listRequest(baseURL: URL) -> URLRequest {
        let url = baseURL.appendingPathComponent("/api/decisions")
            .appending(queryItems: [URLQueryItem(name: "all", value: "true")])
        return URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
    }

    static func chatItems(_ all: [OpenDecision]) -> [OpenDecision] {
        let binary = all.filter(\.isBinary)
        let requests = binary.filter(\.isVoiceRequest)
        return Array((requests + binary.filter { !$0.isVoiceRequest }).prefix(3))
    }

    var isBinary: Bool { kind != "choice" && kind != "input" }

    var isVoiceRequest: Bool {
        kind == "risk_gate" && (payload?.action_class == "voice_project_audit" ||
                                payload?.action_class == "voice_guard_fixes" ||
                                payload?.action_class == "voice_project_work")
    }

    var canApprove: Bool {
        guard isBinary, status == "open", kind != "malformed",
              let detail, !detail.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return false }
        if kind == "risk_gate" && payload?.action_class?.isEmpty != false { return false }
        guard isVoiceRequest else { return true }
        // A project creation has no project ID yet. Every existing target must
        // stay bound to the exact identifier that was shown for review.
        guard tier == 2, let headline, !headline.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              payload?.description?.utf8.elementsEqual(detail.utf8) == true else { return false }
        let existing = project_id?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
        guard payload?.action_class == "voice_project_work" else { return existing }
        guard payload?.requested_by == "paired_phone_request" || payload?.requested_by == "paired_phone_voice"
        else { return false }
        if project_id == nil {
            return headline.hasPrefix("Create ") && detail.hasPrefix("Create project “")
        }
        return existing && headline.hasPrefix("Update ") && detail.hasPrefix("Update project “")
    }

    /// Identifiers alone don't establish that this is still what was shown.
    /// Recheck the complete displayed scope after the tap and before the POST.
    func request(for choice: MobileDecisionChoice, matching fresh: [OpenDecision],
                 baseURL: URL) throws -> URLRequest? {
        guard !id.isEmpty, id.utf8.allSatisfy({ byte in
            (48...57).contains(byte) || (65...90).contains(byte) ||
            (97...122).contains(byte) || byte == 45 || byte == 95
        }), status == "open", isBinary, fresh.filter({ $0.id == id }) == [self],
              choice == .reject || canApprove
        else { return nil }
        var req = URLRequest(url: baseURL.appendingPathComponent("/api/decisions/\(id)/answer"))
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONEncoder().encode(["answer": choice])
        if choice == .approveAfterReview && isVoiceRequest {
            req.setValue(id, forHTTPHeaderField: "X-Permagent-Reviewed-Decision")
        }
        return req
    }
}

// Private to a paired phone. Receipts are snapshots, never chat messages.
// Request completion, goal completion and release evidence are separate.
struct MobileWorkReceipt: Decodable, Identifiable, Equatable, Sendable {
    enum Kind: String, Decodable { case audit, project, guardAll = "guard" }
    enum Status: String, Decodable { case pending, running, completed, failed, stopped }

    struct Traffic: Decodable, Equatable, Sendable {
        let days: Int
        let pageviews: Int
        let unique_visitors: Int
    }

    /// A fixed, bounded snapshot from the project report. Optional readings
    /// can never prevent the phone from displaying a decision or a goal.
    struct Vitals: Decodable, Equatable, Sendable {
        private struct Metric: Decodable, Equatable, Sendable {
            let samples: Int
            let p75: Double?
        }
        private enum Keys: String, CodingKey { case truncated, lcp_ms, inp_ms, cls }
        private let truncated: Bool?
        private let lcp: Metric?
        private let inp: Metric?
        private let cls: Metric?

        init(from decoder: Decoder) throws {
            let fields = try? decoder.container(keyedBy: Keys.self)
            truncated = try? fields?.decode(Bool.self, forKey: .truncated)
            lcp = try? fields?.decode(Metric.self, forKey: .lcp_ms)
            inp = try? fields?.decode(Metric.self, forKey: .inp_ms)
            cls = try? fields?.decode(Metric.self, forKey: .cls)
        }

        struct Row: Identifiable, Equatable, Sendable {
            let name: String
            let reading: String
            var id: String { name }
        }

        var caption: String {
            guard let truncated else { return "Field measurements unavailable." }
            let scope = truncated ? "Latest 50,000 events · " : ""
            if lcp?.samples == 0 && inp?.samples == 0 && cls?.samples == 0 {
                return scope + "No visitor measurements in this period."
            }
            return scope + "75th percentile with at least 30 samples per metric"
        }

        var rows: [Row] {
            guard truncated != nil, lcp?.samples != 0 || inp?.samples != 0 || cls?.samples != 0 else { return [] }
            return [
                Row(name: "Loading (LCP)", reading: reading(lcp)),
                Row(name: "Interaction (INP)", reading: reading(inp)),
                Row(name: "Layout shift (CLS)", reading: reading(cls, isShift: true)),
            ]
        }

        private func reading(_ metric: Metric?, isShift: Bool = false) -> String {
            guard let metric, (0...50_000).contains(metric.samples) else { return "Unavailable" }
            guard metric.samples > 0 else { return "No samples" }
            let count = metric.samples == 1 ? "1 sample" : "\(metric.samples) samples"
            guard metric.samples >= 30 else { return "Too few · \(count)" }
            guard let value = metric.p75, value.isFinite, (0...(isShift ? 10.0 : 60_000.0)).contains(value) else {
                return "Unavailable · \(count)"
            }
            let measurement: String
            if isShift {
                measurement = value > 0 && value < 0.001 ? "<0.001" : String(format: "%.3f", max(0, value))
            } else {
                measurement = value > 0 && value < 1 ? "<1 ms" : "\(Int(value.rounded())) ms"
            }
            return "\(measurement) · \(count)"
        }
    }

    struct Goal: Decodable, Identifiable, Equatable, Sendable {
        enum Stage: String, Decodable { case queued, running, review, complete, stopped, blocked, unknown }
        let id: String
        let stage: Stage
        let verified_commit: String?
        let landed_commit: String?
        let live_commit: String?
        let guard_recheck: String?

        struct Evidence: Equatable {
            let revision: String?
            let lines: [String]
            let summary: String?
        }

        // A short prefix is for display only. Compare full IDs, including the
        // suffix, before drawing any conclusion from independent records.
        func evidence(for kind: Kind) -> Evidence {
            let commits = [verified_commit, landed_commit, live_commit].compactMap { $0 }
            let revision = commits.first
            let verified = verified_commit != nil
            let landed = landed_commit != nil
            let requiresGuard = kind != .project || guard_recheck != nil
            if let revision {
                let bytes = revision.utf8
                guard (bytes.count == 40 || bytes.count == 64), bytes.contains(where: { $0 != 48 }),
                      bytes.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) || (65...70).contains($0) }),
                      commits.allSatisfy({ $0 == revision }),
                      stage == .complete || (stage == .review && !landed && live_commit == nil),
                      live_commit == nil || (verified && landed)
                else {
                    return Evidence(revision: nil, lines: ["Evidence unavailable. Check the goal on your Mac."],
                                    summary: "Evidence unavailable")
                }
            }

            let rechecked = guard_recheck == "passed" && revision != nil
            let live = live_commit != nil && (!requiresGuard || rechecked)
            var lines: [String] = []
            var labels: [String] = []
            if verified { labels.append(requiresGuard && !rechecked ? "Tests passed" : "Verified") }
            if landed { labels.append("Landed") }
            if live { labels.append("Live") }
            if !labels.isEmpty { lines.append(labels.joined(separator: " · ")) }
            if landed && !verified { lines.append("Verification unconfirmed") }
            if requiresGuard {
                if rechecked { lines.append("Guard recheck passed") }
                else if guard_recheck == "pending" { lines.append("Guard recheck pending") }
                else { lines.append("Guard recheck unconfirmed") }
            }
            if landed && !live { lines.append("Deployment unconfirmed") }
            let summary: String? = live ? "Live and verified" : landed ? "Landed · Deployment unconfirmed" : nil
            return Evidence(revision: revision, lines: lines, summary: summary)
        }

        var progress: String {
            switch stage {
            case .complete: "Marked complete on the board"
            case .review: "Goal in review"
            case .unknown: "Goal status unavailable"
            default: "Goal \(stage.rawValue)"
            }
        }
    }

    let id: String
    let kind: Kind
    let project: String?
    let status: Status
    let decision_id: String?
    let steps: [String]
    let traffic: Traffic?
    let vitals: Vitals?
    let goals: [Goal]

    var title: String {
        let action = switch kind {
        case .audit: "Audit"
        case .project: "Project work"
        case .guardAll: "Guard"
        }
        guard let project, !project.isEmpty else { return action }
        return "\(project) · \(action)"
    }

    var stateLabel: String {
        switch status {
        case .pending: kind == .guardAll || decision_id == nil ? "Review on your Mac" : "Review in Decisions"
        case .running: "In progress"
        case .completed: "Request processed"
        case .failed: "Request incomplete"
        case .stopped: "Stopped"
        }
    }

    var summary: String {
        if status == .completed {
            if let goal = goals.first(where: { $0.stage == .blocked }) { return goal.progress }
            if goals.count == 1 { return goals[0].evidence(for: kind).summary ?? goals[0].progress }
            if !goals.isEmpty { return "\(goals.count) goals · See progress" }
        }
        if status == .running || status == .completed, let last = steps.last, !last.isEmpty { return last }
        return stateLabel
    }

    /// Healthy polls follow the foreground cadence. An older hub that lacks
    /// the receipt endpoint gets only an occasional capability probe.
    static func retryDelay(failures: Int, status: Int? = nil) -> Int {
        if status == 404 || status == 405 || status == 401 || status == 403 { return 60 }
        return min(60, 4 << min(4, max(0, failures)))
    }

    static func listRequest(baseURL: URL) -> URLRequest {
        URLRequest(url: baseURL.appendingPathComponent("/api/voice/requests"),
                   cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
    }
}

// Preserve unrelated receipts if an older or malformed response carries the
// wrong proof type. Missing keys and null mean absent. A supplied value of an
// unexpected type is invalid and must prevent a partial claim from passing.
extension MobileWorkReceipt.Goal {
    private enum Keys: String, CodingKey {
        case id, stage, verified_commit, landed_commit, live_commit, guard_recheck
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Keys.self)
        id = try fields.decode(String.self, forKey: .id)
        stage = try fields.decode(Stage.self, forKey: .stage)
        func field(_ key: Keys) -> String? {
            do { return try fields.decodeIfPresent(String.self, forKey: key) }
            catch { return "" }
        }
        verified_commit = field(.verified_commit)
        landed_commit = field(.landed_commit)
        live_commit = field(.live_commit)
        guard_recheck = field(.guard_recheck)
    }
}

/// An explicit composer action. Retry an unconfirmed draft with the same ID,
/// without sending the text into the shared chat, Watch relay or a model.
struct MobileWorkDraft: Encodable, Sendable {
    let text: String
    let client_request_id: String
    private var viaWatch = false

    // The route hint never becomes a field in the strict submission body.
    private enum CodingKeys: String, CodingKey {
        case text, client_request_id
    }

    private init(watchText: String, id: UUID) {
        text = watchText
        client_request_id = id.uuidString.lowercased()
        viaWatch = true
    }

    /// Explicit Watch commands are never ordinary model turns. The hub owns
    /// the work grammar and approval. Keep the same transfer ID on retry.
    static func watchRequest(_ source: String, id: String) throws -> Self? {
        let boundary = CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: ",:;.!?"))
        var phrase = source.trimmingCharacters(in: boundary)
        func take(_ words: String) -> Bool {
            guard phrase.prefix(words.count).lowercased() == words else { return false }
            let tail = phrase.dropFirst(words.count)
            guard tail.unicodeScalars.first.map(boundary.contains) ?? true else { return false }
            phrase = tail.trimmingCharacters(in: boundary)
            return true
        }
        if !take("hey henry") { _ = take("henry") }
        _ = take("please")
        guard take("send to home") else { return nil }
        let text = source.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !phrase.isEmpty, canSubmit(text), let uuid = UUID(uuidString: id),
              uuid.uuidString != "00000000-0000-0000-0000-000000000000" else {
            throw SubmissionError.unsupported
        }
        return Self(watchText: text, id: uuid)
    }

    init(_ text: String, retry: Self? = nil) {
        self.text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if let retry, retry.text.utf8.elementsEqual(self.text.utf8) {
            client_request_id = retry.client_request_id
        } else {
            client_request_id = UUID().uuidString.lowercased()
        }
    }

    static func canSubmit(_ source: String) -> Bool {
        let text = source.trimmingCharacters(in: .whitespacesAndNewlines)
        return !text.isEmpty && text.utf8.count <= 4096 &&
            text.split(whereSeparator: { $0.isWhitespace }).first?.lowercased() != "/media"
    }

    func request(baseURL: URL) throws -> URLRequest {
        guard Self.canSubmit(text) else { throw SubmissionError.unsupported }
        var request = MobileWorkReceipt.listRequest(baseURL: baseURL)
        request.httpMethod = "POST"
        if viaWatch { request.setValue("1", forHTTPHeaderField: "X-Permagent-Watch-Relay") }
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(self)
        return request
    }

    enum SubmissionError: String, Error {
        case unsupported = "Try one project request with its exact name."
        case duplicate = "A matching request already exists. Check Decisions."
        case expired = "That review expired before work started. Request a new review."
        case interrupted = "Check the previous request on your Mac before trying again."
        case unpaired = "Pair this phone with your Mac to request work."
        case outdated = "Update the Mac app to review requests from your phone."
        case unavailable = "No confirmation yet. Check Decisions before retrying."
        case privateChat = "Use a regular chat to request project work."
    }

    /// Retain the same request identity after an uncertain delivery, even
    /// if it was approved on the Mac while the phone was disconnected.
    /// A fresh review always requires another explicit tap.
    func retryAfter(_ failure: SubmissionError) -> Self? {
        switch failure {
        case .expired, .unsupported: return nil
        default: return self
        }
    }

    static func acceptedID(status: Int, data: Data) throws -> String {
        struct Accepted: Decodable { let id: String }
        switch status {
        case 202:
            guard let reply = try? JSONDecoder().decode(Accepted.self, from: data),
                  !reply.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            else { throw SubmissionError.unavailable }
            return reply.id
        case 401, 403: throw SubmissionError.unpaired
        case 404, 405: throw SubmissionError.outdated
        case 409: throw SubmissionError.duplicate
        case 410: throw SubmissionError.expired
        case 412: throw SubmissionError.interrupted
        case 422: throw SubmissionError.unsupported
        default: throw SubmissionError.unavailable
        }
    }
}

enum MobileDecisionResult: Equatable, Sendable {
    case answered(String?)
    case reviewing
    case failed(String)
}

struct MobileDecisionReceipt: Decodable {
    struct Answer: Decodable {
        let id: String
        let status: String
        let answer: String?
    }

    let decision: Answer?
    let effect: String?
    let effectError: String?
    let refused: Bool?
    let reason: String?

    func result(for id: String, choice: MobileDecisionChoice, status: Int?) -> MobileDecisionResult {
        if let effectError {
            let message = effectError.isEmpty ? "The hub reported a problem applying your answer." : effectError
            return .failed([effect, message].compactMap { $0 }.joined(separator: "\n"))
        }
        if refused == true { return .failed(reason ?? "The hub couldn't apply your answer.") }
        guard let decision, decision.id == id else {
            return .failed("No matching receipt. Check Decisions before trying again.")
        }
        if status == 202 && decision.status == "open" && choice == .approveAfterReview {
            return .reviewing
        }
        guard status == 200, decision.status == "answered", decision.answer == choice.rawValue else {
            return .failed("The hub hasn't confirmed this answer. Check Decisions.")
        }
        return .answered(effect)
    }
}

// ── The transcript's atoms ───────────────────────────────────────────────────

struct ChatBubble: Identifiable, Equatable {
    /// `prose` is the model's writing; `notice` is something the owner must
    /// see at once (an approval request, an error, "still working…").
    enum Kind: Equatable { case prose, notice }

    var id = UUID()
    let role: String   // "user" | "assistant"
    var text: String
    var thinking: String = ""
    var kind: Kind = .prose
    /// An unfinished reply: text shown after an outage, while the turn still
    /// runs on the hub. Drawn with a caption saying so.
    var released = false

    static func notice(_ text: String) -> ChatBubble {
        ChatBubble(role: "assistant", text: text, kind: .notice)
    }
}

/// One streamed slice of the reply: answer `text`, reasoning `thinking`,
/// and/or an approval request that has parked the agent. `segmentBreak` is
/// true when tool activity separated this slice from the previous one — the
/// renderer owes the reader a paragraph break there.
struct ReplyDelta: Equatable {
    let text: String
    let thinking: String
    let awaitingApproval: AwaitingApproval?
    var segmentBreak: Bool = false
    /// A tool was requested or answered. Carries no text; it tells the
    /// accumulator that everything written so far was a note, not the answer.
    var toolActivity: Bool = false
    /// The hub accepted the message (the POST answered 2xx). Carries no text.
    var accepted: Bool = false
}

struct AwaitingApproval: Equatable { let toolName: String; let actionId: String? }

// ── Wire shapes (mirror the daemon's serde) ──────────────────────────────────

/// Thinking blocks carry `thinking`; answer blocks carry `text`; approval
/// blocks carry their action details in `data` (and older hubs may put them
/// directly on the block).
struct ReplyContent: Codable {
    let type: String
    let text: String?
    let thinking: String?
    let id: String?
    let toolName: String?
    let data: ReplyAction?

    init(
        type: String,
        text: String? = nil,
        thinking: String? = nil,
        id: String? = nil,
        toolName: String? = nil,
        data: ReplyAction? = nil
    ) {
        self.type = type
        self.text = text
        self.thinking = thinking
        self.id = id
        self.toolName = toolName
        self.data = data
    }
}

struct ReplyAction: Codable {
    let id: String?
    let toolName: String?
}

struct ReplyMeta: Codable { let userVisible: Bool; let agentVisible: Bool }

struct ReplyMessage: Codable {
    let role: String
    let created: Int
    let content: [ReplyContent]
    let metadata: ReplyMeta?
}

/// Body of `POST /sessions/{id}/reply`. 2026-11-06 (QA flow-tests Area 6,
/// Flow 3, F7): the phone used legacy `POST /reply`, which ties the agent to
/// the HTTP stream and cancels the turn when the phone locks or loses signal.
/// The session-reply path returns at once and runs the turn on the hub; its
/// frames arrive on `/sessions/{id}/events` tagged with this `request_id`.
struct SessionReplyRequest: Encodable {
    let request_id: String
    let user_message: ReplyMessage
    /// Who wrote the text. The phone and Watch chat send what the owner typed or
    /// dictated, and say so: the hub treats a missing origin as composed text
    /// (never the owner's own instruction), so this must stay on the wire.
    let origin: String = "typed"
}

/// Session-event frames span every turn of the session (and replay earlier
/// ones on connect), each tagged with the `chat_request_id` of the turn that
/// produced it. `nil` for untagged frames (ActiveRequests, pings, junk).
enum SessionFrame {
    static func chatRequestId(of line: String) -> String? {
        struct Tag: Decodable { let chat_request_id: String? }
        guard line.hasPrefix("data: "),
              let data = line.dropFirst(6).data(using: .utf8),
              let tag = try? JSONDecoder().decode(Tag.self, from: data)
        else { return nil }
        return tag.chat_request_id
    }
}

struct ReplyEvent: Decodable {
    let type: String
    let chat_request_id: String?
    let message: ReplyMessage?
    let error: String?
}

// ── The SSE reply parser ─────────────────────────────────────────────────────

/// Consumes raw SSE lines of one turn (from `/sessions/{id}/events`, already
/// filtered to that turn's `chat_request_id`) and produces deltas, arming a
/// segment break whenever tool activity separates one text segment from the
/// next. Tool REQUESTS ride assistant frames; tool RESULTS come back as
/// user-role frames — both end a segment.
struct ReplyStreamParser {
    enum Outcome: Equatable {
        case none
        case delta(ReplyDelta)
        case finish
        case error(String)
    }

    private let decoder = JSONDecoder()
    private var segmentBreakPending = false
    /// How many frames of tool activity have been seen. The stream reader
    /// compares this before and after `consume` to emit a `toolActivity`
    /// marker, so a note followed by a tool call and then silence is known to
    /// be a note.
    private(set) var toolActivityCount = 0

    mutating func consume(line: String) -> Outcome {
        consume(line: line, matchingRequestId: nil)
    }

    mutating func consume(line: String, matchingRequestId: String?) -> Outcome {
        guard line.hasPrefix("data: ") else { return .none }
        guard let data = line.dropFirst(6).data(using: .utf8),
              let event = try? decoder.decode(ReplyEvent.self, from: data)
        else { return .none }
        if let expected = matchingRequestId, event.chat_request_id != expected {
            return .none
        }

        switch event.type {
        case "Message":
            guard let m = event.message else { return .none }
            if m.role == "assistant" {
                let t = m.content.compactMap(\.text).joined()
                let th = m.content.compactMap(\.thinking).joined()
                let hasToolActivity = m.content.contains {
                    $0.type == "toolRequest" || $0.type == "toolResponse"
                        || $0.type == "toolConfirmationRequest"
                }
                let action = m.content.first { $0.type == "actionRequired" }
                let approval = action.map {
                    AwaitingApproval(
                        toolName: $0.toolName ?? $0.data?.toolName ?? "a tool",
                        actionId: $0.id ?? $0.data?.id
                    )
                }
                var out = Outcome.none
                if !t.isEmpty || !th.isEmpty || approval != nil {
                    out = .delta(ReplyDelta(
                        text: t,
                        thinking: th,
                        awaitingApproval: approval,
                        segmentBreak: segmentBreakPending
                    ))
                    segmentBreakPending = false
                }
                if hasToolActivity { segmentBreakPending = true; toolActivityCount += 1 }
                return out
            }
            if m.role == "user",
               m.content.contains(where: { $0.type == "toolResponse" }) {
                segmentBreakPending = true
                toolActivityCount += 1
            }
            return .none
        case "Finish":
            return .finish
        case "Error":
            return .error(event.error ?? "The hub reported an unknown error.")
        default:
            return .none
        }
    }
}

// ── The streaming accumulator ────────────────────────────────────────────────

/// Applies streamed deltas to one assistant turn, inserting the paragraph
/// break the segment boundary owes the reader.
///
/// The break is tracked PER CHANNEL: a boundary announced by a thinking-only
/// delta must still separate the NEXT text from the previous text. (A single
/// pending flag consumed by whichever delta arrived first was the bug: after
/// text → tool → thinking → text, the second text glued straight onto the
/// first.)
struct AssistantAccumulator {
    private(set) var text = ""
    private(set) var thinking = ""
    /// The text written after the last tool call. Everything before it was a
    /// note introducing a tool; only this part may be the answer.
    private(set) var tail = ""
    private var textBreakPending = false
    private var thinkingBreakPending = false

    mutating func apply(_ delta: ReplyDelta) {
        if delta.toolActivity {
            tail = ""
            textBreakPending = true
            thinkingBreakPending = true
        }
        if delta.segmentBreak {
            textBreakPending = true
            thinkingBreakPending = true
            tail = ""
        }
        if !delta.text.isEmpty {
            if textBreakPending && !text.isEmpty { text += "\n\n" }
            text += delta.text
            tail += delta.text
            textBreakPending = false
        }
        if !delta.thinking.isEmpty {
            if thinkingBreakPending && !thinking.isEmpty { thinking += "\n\n" }
            thinking += delta.thinking
            thinkingBreakPending = false
        }
    }

    /// The approval notice replaces whatever was accumulating; a later real
    /// delta starts the answer fresh.
    mutating func reset() {
        text = ""
        thinking = ""
        tail = ""
        textBreakPending = false
        thinkingBreakPending = false
    }
}

// ── Stored-transcript restoration ────────────────────────────────────────────

struct StoredContent: Decodable {
    let type: String
    let text: String?
    let thinking: String?

    init(type: String, text: String? = nil, thinking: String? = nil) {
        self.type = type
        self.text = text
        self.thinking = thinking
    }
}

struct StoredMeta: Decodable {
    let userVisible: Bool?

    init(userVisible: Bool? = nil) { self.userVisible = userVisible }
}

struct StoredMessage: Decodable {
    let role: String
    let content: [StoredContent]
    /// `userVisible: false` marks the hub's own instructions (the premature-
    /// done guard's nudge): never the owner's words, never drawn.
    let metadata: StoredMeta?

    init(role: String, content: [StoredContent], metadata: StoredMeta? = nil) {
        self.role = role
        self.content = content
        self.metadata = metadata
    }
}

enum ChatTranscript {
    /// Stored conversation → chat bubbles. Tool traffic is dropped — a
    /// resumed thread reads the way it read when it was live. Distinct text
    /// blocks within one stored message are distinct segments (the model
    /// spoke, used a tool, spoke again) — joined with a paragraph break,
    /// never glued.
    static func bubbles(from conversation: [StoredMessage]) -> [ChatBubble] {
        conversation.compactMap { m in
            guard m.role == "user" || m.role == "assistant" else { return nil }
            if m.metadata?.userVisible == false { return nil }
            let text = m.content.compactMap(\.text)
                .filter { !$0.isEmpty }
                .joined(separator: "\n\n")
            let thinking = m.content.compactMap(\.thinking)
                .filter { !$0.isEmpty }
                .joined(separator: "\n\n")
            guard !text.isEmpty || !thinking.isEmpty else { return nil }
            return ChatBubble(role: m.role, text: text, thinking: thinking)
        }
    }

    /// Rows that read the same as what is already on screen keep the identity
    /// they had, so a reload redraws only what changed.
    static func adoptIdentities(_ rows: [ChatBubble], from previous: [ChatBubble]) -> [ChatBubble] {
        struct Key: Hashable {
            let role: String
            let text: String
            let thinking: String
        }
        @inline(__always)
        func eligible(_ b: ChatBubble) -> Bool { b.kind == .prose && !b.released }

        var out = rows
        var used = [Bool](repeating: false, count: previous.count)
        // First pass: exact same-position matches keep their slot directly.
        var matched = [Bool](repeating: false, count: out.count)
        for i in out.indices where i < previous.count {
            let prev = previous[i]
            let curr = out[i]
            if eligible(prev) && prev.role == curr.role && prev.text == curr.text && prev.thinking == curr.thinking {
                out[i].id = prev.id
                used[i] = true
                matched[i] = true
            }
        }
        // Index remaining eligible previous rows by content for O(N) fallback matching.
        var buckets: [Key: [Int]] = [:]
        var cursor: [Key: Int] = [:]
        for j in previous.indices where !used[j] && eligible(previous[j]) {
            let p = previous[j]
            buckets[Key(role: p.role, text: p.text, thinking: p.thinking), default: []].append(j)
        }
        for i in out.indices where !matched[i] {
            let key = Key(role: out[i].role, text: out[i].text, thinking: out[i].thinking)
            guard let indices = buckets[key] else { continue }
            var pos = cursor[key] ?? 0
            while pos < indices.count && used[indices[pos]] { pos += 1 }
            if pos < indices.count {
                let j = indices[pos]
                out[i].id = previous[j].id
                used[j] = true
                cursor[key] = pos + 1
            } else {
                cursor[key] = pos
            }
        }
        return out
    }
}

// ── Frames → steps (pure, so the tool marker is testable without a network) ──

enum ReplyStreamStep: Equatable {
    case delta(ReplyDelta)
    case finish
    case error(String)
}

extension ReplyStreamParser {
    /// One SSE line of this turn → what the stream yields. A frame that asks
    /// for or answers a tool yields its text (if any) and THEN a text-free
    /// `toolActivity` marker, so everything written so far is known to be a
    /// note even when no more text ever follows.
    mutating func steps(for line: String, matchingRequestId: String? = nil) -> [ReplyStreamStep] {
        let before = toolActivityCount
        var out: [ReplyStreamStep] = []
        switch consume(line: line, matchingRequestId: matchingRequestId) {
        case .none: break
        case .delta(let d): out.append(.delta(d))
        case .finish: return [.finish]
        case .error(let m): return [.error(m)]
        }
        if toolActivityCount != before {
            out.append(.delta(ReplyDelta(text: "", thinking: "", awaitingApproval: nil,
                                         segmentBreak: false, toolActivity: true)))
        }
        return out
    }
}

/// Run `op`, giving up after `seconds`: nil on timeout.
enum Deadline {
    static func run<T: Sendable>(_ seconds: Double, _ op: @escaping @Sendable () async -> T) async -> T? {
        await withTaskGroup(of: T?.self) { group in
            group.addTask { await op() }
            group.addTask {
                try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
                return nil
            }
            let first: T?? = await group.next()
            group.cancelAll()
            return first ?? nil
        }
    }
}

// ── Connection-loss classification ───────────────────────────────────────────

enum ChatConnection {
    /// The network failures that mean "this device stopped watching", not
    /// "the hub failed". Locking the phone or switching apps mid-stream
    /// surfaces as any of these depending on how iOS tore the socket down —
    /// all of them get the quiet catch-up path, never a scary error.
    static func isLoss(_ error: Error) -> Bool {
        guard let urlError = error as? URLError else { return false }
        switch urlError.code {
        case .networkConnectionLost, .notConnectedToInternet, .timedOut, .cancelled,
             .backgroundSessionWasDisconnected, .dataNotAllowed, .internationalRoamingOff,
             .callIsActive:
            return true
        default:
            return false
        }
    }

    /// Failures that mean the message never left the phone (no network at
    /// all), as opposed to a connection that dropped while a reply streamed.
    static func neverLeftPhone(_ error: Error) -> Bool {
        guard let urlError = error as? URLError else { return false }
        switch urlError.code {
        case .notConnectedToInternet, .dataNotAllowed, .callIsActive, .internationalRoamingOff:
            return true
        default:
            return false
        }
    }

    /// 2026-11-06 (QA flow-tests Area 6, F7 repair): `POST
    /// /sessions/{id}/reply` allows one turn per session and answers 400
    /// "Session already has an active request" while one runs (legacy
    /// `/reply` never checked). Coming back from the lock screen mid-turn
    /// and typing a follow-up hits exactly that; a bare "HTTP 400" (or the
    /// Watch's "Couldn't reach the hub") names the wrong layer.
    static let busyMessage =
        "Still working on your last message — wait for it to finish, or stop it from the desktop."

    /// The user-facing reason a session-reply POST was refused, read from
    /// the hub's `{"message": …}` error body; nil when it is not a 400 the
    /// hub explained (the caller falls back to the status code).
    static func replyRefusal(status: Int, body: Data) -> String? {
        guard status == 400 else { return nil }
        struct Body: Decodable { let message: String? }
        guard let message = (try? JSONDecoder().decode(Body.self, from: body))?.message,
              !message.isEmpty
        else { return nil }
        if message.localizedCaseInsensitiveContains("already has an active request") {
            return busyMessage
        }
        return "The hub refused the message: \(message)"
    }
}

// ── The empty-state greeting ─────────────────────────────────────────────────

enum ChatGreeting {
    static func forHour(_ hour: Int) -> String {
        switch hour {
        case 5..<12: return "Morning thoughts?"
        case 12..<17: return "What's on deck?"
        case 17..<22: return "Evening plans?"
        default: return "Moonlit chat?"
        }
    }
}

/// The hub's suite-wide CURRENT chat session, resolved without a hub in the
/// loop so every rule is unit-tested. The transport is injected; `MobileSession`
/// supplies the real routes.
///
/// - `resolve`: the hub's answer wins and is cached; the cache is an offline
///   fallback; only a hub that predates the route (`routeMissing`) gets the
///   legacy "create a session" flow. A hub that is merely unreachable, with
///   nothing cached, THROWS - a locally invented id is exactly the bug that
///   once made every chat fail with `Session not found`.
/// - `startNew` / `makeCurrent`: the phone's two ways to change the current
///   chat. Selecting is best-effort (404 unknown, 422 not a plain chat).
struct CurrentChatTransport: Sendable {
    var fetchCurrent: @Sendable () async throws -> String
    var startNew: @Sendable () async throws -> String
    var select: @Sendable (String) async throws -> Void
    var legacyCreate: @Sendable () async throws -> String
    var routeMissing: @Sendable (Error) -> Bool
}

enum CurrentChat {
    static func resolve(_ t: CurrentChatTransport, defaults: UserDefaults, key: String) async throws -> String {
        do {
            let fresh = try await t.fetchCurrent()
            if !fresh.isEmpty {
                defaults.set(fresh, forKey: key)
                return fresh
            }
        } catch {
            if let cached = defaults.string(forKey: key), !cached.isEmpty { return cached }
            if t.routeMissing(error) {
                let created = try await t.legacyCreate()
                defaults.set(created, forKey: key)
                return created
            }
            throw error
        }
        if let cached = defaults.string(forKey: key), !cached.isEmpty { return cached }
        throw URLError(.badServerResponse)
    }

    static func startNew(_ t: CurrentChatTransport, defaults: UserDefaults, key: String) async throws -> String {
        let id = try await t.startNew()
        defaults.set(id, forKey: key)
        return id
    }

    /// True when the hub accepted the selection (and the cache now holds it).
    @discardableResult
    static func makeCurrent(_ id: String, _ t: CurrentChatTransport, defaults: UserDefaults, key: String) async -> Bool {
        do {
            try await t.select(id)
            defaults.set(id, forKey: key)
            return true
        } catch {
            return false
        }
    }
}

/// Decides when a `current_chat_session_changed` frame (or a foreground
/// catch-up) switches the UI. A switch never lands while a text reply, a voice
/// turn or a Watch turn is in flight: the id is parked and released when the
/// last busy source goes quiet.
struct CurrentChatFollow: Equatable, Sendable {
    static let eventType = "current_chat_session_changed"
    /// This client's `origin_client` tag; its own echoes are ignored.
    static let origin = "ios"

    private(set) var pending: String?

    /// A frame from /events. Returns the id to switch to NOW, if any.
    mutating func receive(sessionId: String, origin: String?, applied: String?, busy: Bool) -> String? {
        if origin == Self.origin { return nil }
        return consider(sessionId, applied: applied, busy: busy)
    }

    /// The hub's current id from a foreground / voice-start catch-up.
    mutating func reconcile(hubCurrent: String, applied: String?, busy: Bool) -> String? {
        consider(hubCurrent, applied: applied, busy: busy)
    }

    /// A busy source went quiet.
    mutating func released(applied: String?, busy: Bool) -> String? {
        guard let pending else { return nil }
        return consider(pending, applied: applied, busy: busy)
    }

    private mutating func consider(_ id: String, applied: String?, busy: Bool) -> String? {
        if id.isEmpty { return nil }
        if id == applied { pending = nil; return nil }
        if busy { pending = id; return nil }
        pending = nil
        return id
    }
}

// ── The chat screen's turn, as one pure state machine ────────────────────────

/// What the chat screen does after an event. The screen only performs these.
enum TurnEffect: Equatable {
    /// Load the stored transcript. `running`: the hub is known to be running
    /// the turn, so no probe is needed.
    case fetch(token: Int, running: Bool)
    /// Watch the session's event stream for the end of a running turn.
    case watch
    case stopWatch
    /// Try `watch` again after a pause (the stream failed).
    case retryWatch(after: TimeInterval)
    /// The message never reached the hub: give the text back to the composer.
    case restoreDraft(String)
}

enum TurnEvent {
    /// Another chat was opened or started: forget everything.
    case sessionSwitched(String?)
    /// Read the chat again once (a turn the hub runs whose owner message was
    /// not stored yet when the chat was opened).
    case recheckRequested
    /// The first send of a fresh app: the chat's id is resolved after the
    /// message is on screen. Only fills in a missing id.
    case sessionResolved(String)
    /// A chat opened with its stored rows, and whether the hub is running a
    /// turn in it — applied together, in one step.
    case opened(session: String, rows: [ChatBubble], hubRunning: Bool)
    case sent(String)
    case delta(ReplyDelta)
    /// The owner answered a decision. `decisionId` is the tool request id the
    /// decision carries; only an exact match changes an approval notice.
    case approvalAnswered(decisionId: String?)
    /// An unsent message could not go back to the composer (it holds other
    /// text): quote it in a notice instead.
    case unsentNotice(String)
    case finished
    case failed(String)
    /// The hub refused the message because a turn is already running.
    case refused(String)
    /// The owner sent while the hub runs a turn the phone only watches and
    /// the hub says it is still running: nothing is posted; a notice shows.
    case busyNotice(String)
    /// The message never left the phone (offline): taken back, nothing runs.
    case notSent(String)
    case connectionLost
    case connectionRestored
    /// The session event stream's opening frame.
    case hubStatus(running: Bool)
    case watchFailed
    case transcriptLoaded(token: Int, rows: [ChatBubble], hubRunning: Bool)
    case transcriptFailed(token: Int)
    case refreshRequested
    case foreground
    case background
    case tick
}

/// The one rule for what a chat may show while a reply runs, and everything
/// around it. The phone shows nothing the model writes until the turn is
/// over; it never guesses which text is the answer.
///
///  - While a turn runs: the stored rows up to and including the owner's
///    message, then notices (approvals with the note written just before
///    them, errors, a busy refusal), then one working indicator (`isWorking`).
///    No assistant prose or reasoning.
///  - When the turn ends (Finish, Stop — which arrives as Finish — or Error)
///    the stored transcript is fetched once and the screen shows ONLY that
///    stored copy plus notices, replacing the rows in one step. The phone
///    keeps no copy of text the hub never stored. If the fetch fails, a notice
///    says so (an error's own notice is enough).
///  - After 20 s without a connection (counted only while the app is active,
///    released by the tick) the text received after the last tool call is
///    shown, marked unfinished, text only. It lasts only until the stored
///    copy loads at the end of the turn; anything newer is held.
///  - Voice has its own transport and never reads this.
///  - Turns before the running one are never touched.
/// Time is passed in, so tests need no clock.
struct ChatTurnModel {
    static let outageLimit: TimeInterval = 20
    static let retryDelay: TimeInterval = 4

    enum Phase: Equatable {
        /// This phone's reply stream is live.
        case streaming
        /// The hub runs the turn; this phone watches its event stream.
        case watching
        /// Finish or Error arrived; waiting for the stored transcript.
        case ending(failed: Bool)
    }

    private struct Turn {
        var phase: Phase
        var acc = AssistantAccumulator()
        var approvals: [ChatBubble] = []
        var approvalIds = Set<String>()
        var approvalKeys: [String] = []
        var lost = false
        var outageStart: Date?
        var outageAccrued: TimeInterval = 0
        var incomplete: ChatBubble?
        /// The text written before the latest tool-request marker. The hub
        /// sends the tool request before the approval request, so this is the
        /// note an approval carries.
        var pendingNote = ""
        /// The text of this turn's owner message and how many owner rows the
        /// chat had before it, to tell if it ever reached the hub.
        var ownerText = ""
        var ownerRowsBefore = 0
    }

    private(set) var sessionId: String?
    private var stored: [ChatBubble] = []
    /// Notices that outlive the turn (an error, a busy refusal) until the
    /// next send or session switch.
    private var trailing: [ChatBubble] = []
    private var turn: Turn?
    private var busyNoticeId: UUID?
    private var foreground = true
    /// Bumped whenever a load is requested; only the newest answer applies.
    private(set) var fetchSeq = 0
    /// Bumped when the outage clock starts, stops or pauses.
    private(set) var outageEpoch = 0

    init(sessionId: String? = nil) { self.sessionId = sessionId }

    // What the screen reads

    var isRunning: Bool { turn != nil }
    var isStreamingHere: Bool { turn?.phase == .streaming }
    var isWorking: Bool { turn != nil }
    /// The "still working on the hub" caption is only for a turn this phone is
    /// watching, never for one it is streaming.
    var showsHubCaption: Bool { turn?.phase == .watching }
    var storedEndsWithOwner: Bool { stored.last?.role == "user" }
    var isEnding: Bool { if let t = turn { return isEnding(t) } else { return false } }
    var isEmpty: Bool { stored.isEmpty && trailing.isEmpty }
    var phase: Phase? { turn?.phase }

    func rows() -> [ChatBubble] {
        var out = stored
        if let t = turn {
            out += t.approvals
            if let inc = t.incomplete { out.append(inc) }
        }
        return out + trailing
    }

    /// Seconds until a lost connection releases the tail; nil when no clock runs.
    func secondsUntilRelease(now: Date) -> TimeInterval? {
        guard let t = turn, t.lost, t.incomplete == nil, t.outageStart != nil, !isEnding(t) else { return nil }
        return max(0, Self.outageLimit - elapsed(t, now))
    }

    // The reducer

    @discardableResult
    mutating func apply(_ event: TurnEvent, session: String? = nil, now: Date = Date()) -> [TurnEffect] {
        // Events from another chat's stream or fetch are dropped.
        if let session, session != sessionId {
            if case .sessionSwitched = event {} else if case .opened = event {} else { return [] }
        }
        switch event {
        case .sessionSwitched(let id):
            reset(to: id)
            return [.stopWatch]

        case .sessionResolved(let id):
            if sessionId == nil { sessionId = id }
            return []

        case .opened(let id, let rows, let hubRunning):
            reset(to: id)
            var fx: [TurnEffect] = [.stopWatch]
            stored = rows
            if hubRunning {
                turn = Turn(phase: .watching)
                stored = Self.cut(rows, keeping: [])
                fx.append(.watch)
            }
            return fx

        case .sent(let text):
            fetchSeq += 1
            trailing = []
            busyNoticeId = nil
            var fresh = Turn(phase: .streaming)
            fresh.ownerText = text
            fresh.ownerRowsBefore = stored.filter { $0.role == "user" }.count
            stored.append(ChatBubble(role: "user", text: text))
            turn = fresh
            outageEpoch += 1
            return [.stopWatch]

        case .unsentNotice(let text):
            trailing.append(.notice("Not sent: “\(text)”"))
            return []

        case .delta(let d):
            guard var t = turn, t.phase == .streaming else { return [] }
            if d.toolActivity {
                let before = t.acc.tail.trimmingCharacters(in: .whitespacesAndNewlines)
                if !before.isEmpty { t.pendingNote = before }
            }
            t.acc.apply(d)
            if let approval = d.awaitingApproval {
                let key = approval.actionId ?? ""
                if key.isEmpty || !t.approvalIds.contains(key) {
                    if !key.isEmpty { t.approvalIds.insert(key) }
                    let tailNow = t.acc.tail.trimmingCharacters(in: .whitespacesAndNewlines)
                    let note = tailNow.isEmpty ? t.pendingNote : tailNow
                    t.pendingNote = ""
                    let ask = "I asked to use \(approval.toolName) — approve or deny below."
                    t.approvals.append(.notice(note.isEmpty ? ask : note + "\n\n" + ask))
                    t.approvalKeys.append(key)
                }
            }
            turn = t
            return []

        case .approvalAnswered(let decisionId):
            // The notice stays until the turn ends, but stops asking. Only the
            // approval whose tool request id matches exactly changes; another
            // decision (a goal's, another chat's) changes nothing here.
            guard var t = turn, let id = decisionId, !id.isEmpty,
                  let i = t.approvalKeys.firstIndex(of: id) else { return [] }
            t.approvals[i].text = t.approvals[i].text
                .replacingOccurrences(of: "approve or deny below.", with: "you answered — continuing.")
            turn = t
            return []

        case .finished:
            guard let t = turn, !isEnding(t) else { return [] }
            return end(failed: false)

        case .failed(let message):
            trailing.append(.notice("⚠️ " + message))
            guard let t = turn, !isEnding(t) else { return [] }
            return end(failed: true)

        case .refused(let message):
            // A race: the hub refused the message. A turn is running that this
            // phone has not seen; watch it.
            if turn?.phase == .streaming, stored.last?.role == "user" { stored.removeLast() }
            let busy = ChatBubble.notice("⚠️ " + message)
            trailing = [busy]
            busyNoticeId = busy.id
            turn = Turn(phase: .watching)
            return [.watch]

        case .busyNotice(let message):
            let busy = ChatBubble.notice("⚠️ " + message)
            trailing = [busy]
            busyNoticeId = busy.id
            return []

        case .notSent(let message):
            if turn?.phase == .streaming, stored.last?.role == "user" { stored.removeLast() }
            turn = nil
            trailing = [.notice(message)]
            busyNoticeId = nil
            outageEpoch += 1
            return [.stopWatch]

        case .connectionLost:
            guard var t = turn, !isEnding(t) else { return [] }
            if sessionId == nil {
                // The message never left the phone: nothing to watch or reload.
                // Take it back, with a notice.
                if !t.ownerText.isEmpty, stored.last?.role == "user" { stored.removeLast() }
                turn = nil
                trailing.append(.notice("⚠️ Lost the connection before the chat could be reached."))
                outageEpoch += 1
                return t.ownerText.isEmpty ? [] : [.restoreDraft(t.ownerText)]
            }
            markLost(&t, now)
            if t.phase == .streaming { t.phase = .watching }
            turn = t
            return [.watch]

        case .connectionRestored:
            guard var t = turn else { return [] }
            t.lost = false
            t.outageStart = nil
            t.outageAccrued = 0
            turn = t
            outageEpoch += 1
            return []

        case .hubStatus(let running):
            guard let t = turn else {
                guard running else { return [] }
                turn = Turn(phase: .watching)
                fetchSeq += 1
                return [.fetch(token: fetchSeq, running: true)]
            }
            switch t.phase {
            case .ending:
                return []
            case .streaming:
                // Never trust "not running" while this phone streams: the
                // hub may not have registered the request yet. A dead stream
                // closes without Finish and becomes a connection loss.
                return []
            case .watching:
                apply(.connectionRestored, now: now)
                return running ? [] : end(failed: false)
            }

        case .watchFailed:
            guard var t = turn, t.phase == .watching else { return [] }
            markLost(&t, now)
            turn = t
            return [.retryWatch(after: Self.retryDelay)]

        case .transcriptLoaded(let token, let rows, let hubRunning):
            guard token == fetchSeq else { return [] }
            guard let t = turn else {
                load(rows, hubRunning: hubRunning)
                return hubRunning ? [.watch] : []
            }
            switch t.phase {
            case .streaming: return []
            case .watching:
                load(rows, hubRunning: hubRunning)
                return hubRunning ? [.watch] : [.stopWatch]
            case .ending(let failed):
                let next = ChatTranscript.adoptIdentities(rows, from: stored)
                var fx: [TurnEffect] = [.stopWatch]
                // The hub also stores its own error note; one notice is enough.
                // (Whole rows only: "⚠️ " is two Characters.)
                for notice in trailing where notice.text.hasPrefix("⚠️ ") {
                    let message = Self.squash(String(notice.text.dropFirst(2))).lowercased()
                    let after = next.suffix(from: (next.lastIndex { $0.role == "user" } ?? -1) + 1)
                    let stored = after.filter { $0.role == "assistant" }.map { Self.squash($0.text).lowercased() }
                    if !message.isEmpty, stored.contains(where: { $0 == message || $0 == "error:" + message }) {
                        trailing.removeAll { $0.id == notice.id }
                    }
                }
                var shown = next
                let ownersNow = next.filter { $0.role == "user" }.count
                // The newest owner row being this message means the hub has it.
                let landed = next.last { $0.role == "user" }
                    .map { Self.squash($0.text) == Self.squash(t.ownerText) } ?? false
                if !t.ownerText.isEmpty, !landed, !hubRunning, ownersNow <= t.ownerRowsBefore {
                    // The message never reached the hub: take it back. A refusal
                    // or error already has its own notice.
                    trailing.append(.notice(failed ? "Not sent." : "Not sent: the connection dropped."))
                    fx.append(.restoreDraft(t.ownerText))
                } else if !failed, shown.last?.role == "user" {
                    shown.append(.notice("Done — check your desktop."))
                }
                stored = shown
                turn = nil
                outageEpoch += 1
                return fx
            }

        case .transcriptFailed(let token):
            guard token == fetchSeq, let t = turn, case .ending(let failed) = t.phase else { return [] }
            // The stored copy could not be read. The phone keeps no copy of
            // text the hub never stored, so it only says so (an error already
            // has its own notice).
            if !failed { stored.append(.notice("Couldn't load the reply — pull down to refresh.")) }
            turn = nil
            outageEpoch += 1
            return [.stopWatch]

        case .recheckRequested:
            guard let t = turn, t.phase == .watching else { return [] }
            fetchSeq += 1
            return [.fetch(token: fetchSeq, running: true)]

        case .refreshRequested:
            guard let t = turn else { fetchSeq += 1; return [.fetch(token: fetchSeq, running: false)] }
            switch t.phase {
            case .watching: return [.watch]
            case .streaming, .ending: return []
            }

        case .foreground:
            foreground = true
            guard var t = turn else { return [] }
            if t.lost && !isEnding(t) { t.outageStart = now }
            turn = t
            outageEpoch += 1
            return t.phase == .watching ? [.watch] : []

        case .background:
            foreground = false
            guard var t = turn else { return [] }
            if let start = t.outageStart { t.outageAccrued += now.timeIntervalSince(start) }
            t.outageStart = nil
            turn = t
            outageEpoch += 1
            return []

        case .tick:
            settleOutage(now)
            return []
        }
    }

    // Internals

    private func isEnding(_ t: Turn) -> Bool {
        if case .ending = t.phase { return true }
        return false
    }

    private func elapsed(_ t: Turn, _ now: Date) -> TimeInterval {
        t.outageAccrued + (t.outageStart.map { now.timeIntervalSince($0) } ?? 0)
    }

    private mutating func reset(to id: String?) {
        sessionId = id
        stored = []
        trailing = []
        turn = nil
        fetchSeq += 1
        outageEpoch += 1
    }

    private func markLostState(_ t: inout Turn, _ now: Date) {
        if !t.lost {
            t.lost = true
            t.outageAccrued = 0
            t.outageStart = foreground ? now : nil
        } else if t.outageStart == nil && foreground {
            t.outageStart = now
        }
    }

    private mutating func markLost(_ t: inout Turn, _ now: Date) {
        markLostState(&t, now)
        outageEpoch += 1
    }

    /// Freeze the tail once the outage reaches the limit; it then stays for
    /// the rest of the turn and newer text is held.
    private mutating func settleOutage(_ now: Date) {
        guard var t = turn, t.lost, t.incomplete == nil, !isEnding(t),
              elapsed(t, now) >= Self.outageLimit else { return }
        let text = t.acc.tail.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }   // a note followed by a tool call: nothing to release
        t.incomplete = ChatBubble(role: "assistant", text: text, released: true)
        turn = t
    }

    private mutating func end(failed: Bool) -> [TurnEffect] {
        guard var t = turn else { return [] }
        if let busy = busyNoticeId { trailing.removeAll { $0.id == busy }; busyNoticeId = nil }
        if sessionId == nil {
            // No chat to reload from, so the message never reached the hub:
            // take it back.
            if !t.ownerText.isEmpty, stored.last?.role == "user" { stored.removeLast() }
            turn = nil
            outageEpoch += 1
            return t.ownerText.isEmpty ? [] : [.restoreDraft(t.ownerText)]
        }
        t.phase = .ending(failed: failed)
        turn = t
        fetchSeq += 1
        return [.fetch(token: fetchSeq, running: false), .stopWatch]
    }

    /// Stored rows of a turn that is still running: up to and including the
    /// owner's message. Rows after it that were already on screen stay (the
    /// previous, finished answer when the new message is not stored yet).
    static func cut(_ rows: [ChatBubble], keeping previous: [ChatBubble]) -> [ChatBubble] {
        let start = (rows.lastIndex { $0.role == "user" } ?? -1) + 1
        var out = Array(rows[..<start])
        var i = start
        while i < rows.count, i < previous.count,
              previous[i].kind == .prose, previous[i].role == rows[i].role, previous[i].text == rows[i].text {
            out.append(rows[i]); i += 1
        }
        return out
    }

    /// Text with all whitespace removed, for comparing what was streamed with
    /// what the hub stored (it splits and joins messages differently).
    static func squash(_ text: String) -> String { String(text.filter { !$0.isWhitespace }) }

    /// Whether the last turn's stored assistant rows already hold `text`
    /// (compared with whitespace removed, the rows joined with no separator).
    static func answerContains(_ rows: [ChatBubble], _ text: String, squashed: Bool = false) -> Bool {
        let start = (rows.lastIndex { $0.role == "user" } ?? -1) + 1
        let needle = squashed ? text : squash(text)
        let after = rows[start...].filter { $0.role == "assistant" }.map { squash($0.text) }
        return after.contains { $0.contains(needle) } || after.joined().contains(needle)
    }

    private mutating func load(_ rows: [ChatBubble], hubRunning: Bool) {
        let adopted = ChatTranscript.adoptIdentities(rows, from: stored)
        if hubRunning {
            if turn == nil { turn = Turn(phase: .watching) }
            stored = ChatTurnModel.cut(adopted, keeping: stored)
        } else {
            turn = nil
            if let busy = busyNoticeId { trailing.removeAll { $0.id == busy }; busyNoticeId = nil }
            stored = adopted
            outageEpoch += 1
        }
    }
}

// ── The wiring: effects, watching, loading — behind injected services ───────

/// What the hub's event stream says about a session.
enum HubWatchEvent: Equatable, Sendable {
    /// The opening frame: a turn is (not) running.
    case running(Bool)
    case finished
    case errored(String)
}

struct StoredChat {
    let rows: [ChatBubble]
    let isPrivate: Bool
    /// The hub was running a turn in this chat when asked.
    let running: Bool
}

/// The hub calls the runner makes. The app passes the real `APIClient`; tests
/// pass fakes.
struct ChatTurnServices: Sendable {
    /// `running` is the hub's own answer when the chat snapshot carries it
    /// (`active_request_ids`); nil on older hubs.
    var readChat: @Sendable (String) async throws -> (rows: [ChatBubble], isPrivate: Bool, running: Bool?)
    /// Whether the hub runs a turn in the chat (the caller caps this at 2 s).
    var isRunning: @Sendable (String) async -> Bool
    var events: @Sendable (String) -> AsyncThrowingStream<HubWatchEvent, Error>
    var sleep: @Sendable (TimeInterval) async -> Void
}

/// Owns the model and does what its effects ask. One watch at a time; a
/// failed watch is retried while the same chat is open and the turn is live;
/// loads always ask the hub whether a turn is running (2 s at most; a timeout
/// counts as "not known running"), and rows and hold are applied together.
@MainActor
final class ChatTurnRunner: ObservableObject {
    static let fetchTimeout: TimeInterval = 10
    static let probeTimeout: TimeInterval = 2
    static let recheckDelay: TimeInterval = 1.5

    @Published private(set) var model = ChatTurnModel()
    /// Wraps a state change in the screen's entrance animation.
    var animate: (() -> Void) -> Void = { $0() }
    /// The loaded chat is a private media chat.
    var onPrivacy: (Bool) -> Void = { _ in }
    /// A running turn has just ended and its rows are final.
    var onSettled: () -> Void = {}
    /// The send never reached the hub: put the text back in the composer.
    var onRestoreDraft: (String) -> Void = { _ in }

    private(set) var watchStarts = 0
    private var hubReportsRunning = false
    private var checkingSend = false
    private var restoredDuringCheck = false
    private let services: ChatTurnServices
    private var watchTask: Task<Void, Never>?
    private var retryTask: Task<Void, Never>?
    private var recheckTask: Task<Void, Never>?
    private var fetchTasks: [Task<Void, Never>] = []

    init(services: ChatTurnServices) { self.services = services }

    func dispatch(_ event: TurnEvent, session: String? = nil, animated: Bool = false) {
        // A new chat (possibly another hub): learn again whether this hub
        // reports the running state with its chats.
        if case .sessionSwitched = event { hubReportsRunning = false }
        let wasRunning = model.isRunning
        var effects: [TurnEffect] = []
        let run = { effects = self.model.apply(event, session: session) }
        if animated { animate(run) } else { run() }
        perform(effects)
        if wasRunning && !model.isRunning { onSettled() }
    }

    func refresh() { dispatch(.refreshRequested) }

    func perform(_ effects: [TurnEffect]) {
        for effect in effects {
            // Giving a message back needs no chat.
            if case .restoreDraft(let text) = effect {
                if checkingSend {
                    // The owner has typed another message: do not send it over
                    // this one; quote the unsent text instead.
                    restoredDuringCheck = true
                    dispatch(.unsentNotice(text))
                } else {
                    onRestoreDraft(text)
                }
                continue
            }
            guard let sid = model.sessionId else { continue }
            switch effect {
            case .fetch(let token, let running):
                if fetchTasks.count > 16 { fetchTasks.removeFirst() }
                fetchTasks.append(Task { await self.fetchTranscript(sid, token: token, running: running) })
            case .watch:
                startWatch(sid)
            case .stopWatch:
                watchTask?.cancel(); watchTask = nil
                retryTask?.cancel(); retryTask = nil
                recheckTask?.cancel(); recheckTask = nil
            case .restoreDraft:
                break
            case .retryWatch(let after):
                retryTask?.cancel()
                retryTask = Task {
                    await self.services.sleep(after)
                    guard !Task.isCancelled, self.model.sessionId == sid,
                          self.model.isRunning, !self.model.isStreamingHere else { return }
                    self.startWatch(sid)
                }
            }
        }
    }

    /// A send is allowed. While the phone only watches a hub turn, the hub
    /// would refuse a second message and the screen would hide that turn's
    /// text; so ask first. Over: let it land, then send. Still running (or not
    /// answered in time): nothing is posted and a notice shows.
    func clearToSend() async -> Bool {
        guard model.isRunning, !model.isStreamingHere, let sid = model.sessionId else { return true }
        // One check at a time: a second tap while one is under way is not a send.
        guard !checkingSend else { return false }
        checkingSend = true
        restoredDuringCheck = false
        defer { checkingSend = false }
        let svc = services
        let running = await Deadline.run(Self.probeTimeout) { await svc.isRunning(sid) } ?? true
        guard model.sessionId == sid, !model.isStreamingHere else { return false }
        if running {
            dispatch(.busyNotice(ChatConnection.busyMessage), session: sid)
            return false
        }
        dispatch(.hubStatus(running: false), session: sid)
        await settle()
        return !model.isRunning && !restoredDuringCheck
    }

    /// Stop everything this runner started (tests, teardown).
    func shutdown() {
        perform([.stopWatch])
        for t in fetchTasks { t.cancel() }
        fetchTasks = []
    }

    /// Wait for loads started so far (tests).
    func settle() async {
        while !fetchTasks.isEmpty {
            let t = fetchTasks.removeFirst()
            await t.value
        }
    }

    private func startWatch(_ sid: String) {
        watchTask?.cancel()
        retryTask?.cancel()
        watchStarts += 1
        watchTask = Task { await self.watchHub(sid) }
    }

    private func watchHub(_ sid: String) async {
        do {
            for try await event in services.events(sid) {
                guard !Task.isCancelled else { return }
                switch event {
                case .running(let on):
                    dispatch(.hubStatus(running: on), session: sid)
                case .finished:
                    dispatch(.finished, session: sid)
                    return
                case .errored(let message):
                    // A hub Error is an error with a notice, never a Finish.
                    dispatch(.failed(message), session: sid)
                    return
                }
            }
            guard !Task.isCancelled else { return }
            dispatch(.watchFailed, session: sid)   // ended without a terminal frame
        } catch {
            guard !Task.isCancelled else { return }
            dispatch(.watchFailed, session: sid)
        }
    }

    /// Ask whether a turn runs, THEN read, then return both; no screen state
    /// changes in here. A turn that finishes in between still lands: a
    /// "running" answer starts a watch.
    func readStored(_ sid: String, assumeRunning: Bool, probe: Bool) async throws -> StoredChat {
        let svc = services
        var running = assumeRunning
        // A hub that reports the running state with the chat gives rows and
        // state from one snapshot; older hubs get the event-stream probe.
        if !running && probe && !hubReportsRunning {
            running = await Deadline.run(Self.probeTimeout) { await svc.isRunning(sid) } ?? false
        }
        let outcome: Result<(rows: [ChatBubble], isPrivate: Bool, running: Bool?), Error>? = await Deadline.run(Self.fetchTimeout) {
            do { return .success(try await svc.readChat(sid)) } catch { return .failure(error) }
        }
        guard let outcome else { throw URLError(.timedOut) }
        let loaded = try outcome.get()
        if let snapshot = loaded.running {
            hubReportsRunning = true
            running = snapshot
        }
        return StoredChat(rows: loaded.rows, isPrivate: loaded.isPrivate, running: running)
    }

    private func fetchTranscript(_ sid: String, token: Int, running: Bool) async {
        do {
            // The end-of-turn load needs no running check.
            let stored = try await readStored(sid, assumeRunning: running, probe: !model.isEnding)
            guard model.sessionId == sid else { return }
            onPrivacy(stored.isPrivate)
            dispatch(.transcriptLoaded(token: token, rows: stored.rows, hubRunning: stored.running),
                     session: sid, animated: true)
        } catch {
            dispatch(.transcriptFailed(token: token), session: sid, animated: true)
        }
    }

    /// Apply a chat read by `readStored`: rows and hold in one synchronous step.
    func applyOpened(_ id: String, _ stored: StoredChat, animated: Bool = false) {
        onPrivacy(stored.isPrivate)
        dispatch(.opened(session: id, rows: stored.rows, hubRunning: stored.running), animated: animated)
        scheduleRecheck(id, ownerMessageLast: stored.rows.last?.role == "user")
    }

    /// The hub runs a turn but the owner's message is not stored yet (the
    /// last row is an answer): look once more shortly. Rows already on screen
    /// are never removed by it.
    private func scheduleRecheck(_ sid: String, ownerMessageLast: Bool) {
        recheckTask?.cancel()
        guard model.showsHubCaption, !ownerMessageLast else { return }
        recheckTask = Task {
            await self.services.sleep(Self.recheckDelay)
            guard !Task.isCancelled, self.model.sessionId == sid, self.model.showsHubCaption else { return }
            self.dispatch(.recheckRequested, session: sid, animated: true)
        }
    }

    /// Cold launch: put the persisted chat back, unless the owner got there
    /// first (a send or a chat switch while this was loading).
    @discardableResult
    func restoreOnLaunch(_ id: String) async -> StoredChat? {
        do {
            let stored = try await readStored(id, assumeRunning: false, probe: true)
            guard model.sessionId == nil, model.isEmpty, !model.isRunning else { return nil }
            applyOpened(id, stored)
            return stored
        } catch {
            // Offline: target the chat anyway; a refresh fills it in later.
            if model.sessionId == nil, model.isEmpty { dispatch(.sessionSwitched(id)) }
            return nil
        }
    }
}
