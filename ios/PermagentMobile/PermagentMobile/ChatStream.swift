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

import CryptoKit
import Foundation

// ── Decisions shared by phone Chat, Voice and Inbox ────────────────────────

enum MobileDecisionChoice: Sendable {
    case reject
    case approveAfterReview
    /// A "no" that cancels a stuck goal, or declines a security fix, for good.
    /// Only after the owner agreed.
    case endGoal

    /// The answer as the Mac takes it, stores it and gives it back.
    var answer: String { self == .approveAfterReview ? "approve" : "reject" }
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
    let reject_ends_goal: Lenient<Bool>?
    /// What each answer does, in the Mac's words.
    let effects: Lenient<[String: String]>?
    let payload: Payload?

    /// A field that another Mac may send in another shape: what can't be read
    /// is nil, and never stops the list from decoding.
    struct Lenient<Value: Decodable & Equatable & Sendable>: Decodable, Equatable, Sendable {
        let value: Value?
        init(from decoder: Decoder) throws {
            value = try? decoder.singleValueContainer().decode(Value.self)
        }
    }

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

    /// Whether a "no" cancels a stuck goal, or declines a security fix, for
    /// good. An older Mac doesn't say, and cancels on a plain "no": there, any
    /// goal's unblock counts.
    var rejectEndsGoal: Bool { reject_ends_goal?.value ?? (kind == "unblock" && goal_id != nil) }

    /// A security fix in review: it is never sent back, only declined.
    var declinesFix: Bool { rejectEndsGoal && kind == "approve_review" }

    var declineLabel: String {
        if rejectEndsGoal { return "\(endLabel)…" }
        return kind == "approve_review" ? "Send back" : "Decline"
    }

    /// What is asked before a "no" that `rejectEndsGoal`, and its button.
    var endQuestion: String { declinesFix ? "Decline this security fix?" : "Cancel this goal?" }
    var endLabel: String { declinesFix ? "Decline fix" : "Cancel goal" }

    /// Shown under `endQuestion`.
    var cancelGoalWarning: String {
        let warning = declinesFix
            ? "It won't be offered again. The branch stays on your Mac."
            : "It stops for good and can't be resumed. Its branch and history stay on your Mac."
        guard let title = goal_title?.trimmingCharacters(in: .whitespacesAndNewlines), !title.isEmpty
        else { return warning }
        return "“\(title)”\n\(warning)"
    }

    /// The Mac's sentence for Approve. Left out where the tap does something
    /// else: it starts the independent review, or the phone's own request.
    var approveEffect: String? {
        guard approveStartsReview != true, !isVoiceRequest, let sentence = effects?.value?["approve"],
              !sentence.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        return sentence
    }

    private func allows(_ choice: MobileDecisionChoice) -> Bool {
        switch choice {
        case .reject: return !rejectEndsGoal
        case .approveAfterReview: return canApprove
        case .endGoal: return rejectEndsGoal
        }
    }

    /// Identifiers alone don't establish that this is still what was shown.
    /// Recheck the complete displayed scope after the tap and before the POST.
    func request(for choice: MobileDecisionChoice, matching fresh: [OpenDecision],
                 baseURL: URL) throws -> URLRequest? {
        guard !id.isEmpty, id.utf8.allSatisfy({ byte in
            (48...57).contains(byte) || (65...90).contains(byte) ||
            (97...122).contains(byte) || byte == 45 || byte == 95
        }), status == "open", isBinary, fresh.filter({ $0.id == id }) == [self],
              allows(choice)
        else { return nil }
        struct Body: Encodable {
            let answer: String
            /// Left out of the JSON when nil.
            let endGoal: Bool?
        }
        var req = URLRequest(url: baseURL.appendingPathComponent("/api/decisions/\(id)/answer"))
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONEncoder().encode(
            Body(answer: choice.answer, endGoal: choice == .endGoal ? true : nil))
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

    /// An answer the Mac refused: a 422 whose body says why. Nil for anything
    /// else, which stays the error it was.
    static func refusal(status: Int?, body: Data) -> MobileDecisionResult? {
        guard status == 422, let receipt = try? JSONDecoder().decode(Self.self, from: body),
              receipt.refused == true, let reason = receipt.reason else { return nil }
        let shown = OwnerText.display(reason).text.trimmingCharacters(in: .whitespacesAndNewlines)
        return shown.isEmpty ? nil : .failed(shown)
    }

    /// `declinesFix`: the answered decision's `OpenDecision.declinesFix`.
    func result(for id: String, choice: MobileDecisionChoice, status: Int?,
                declinesFix: Bool = false) -> MobileDecisionResult {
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
        guard status == 200, decision.status == "answered", decision.answer == choice.answer else {
            return .failed("The hub hasn't confirmed this answer. Check Decisions.")
        }
        // The answer counts, but another one may have sent the goal back to work.
        let ended = declinesFix ? Self.declined : Self.cancelled
        if choice == .endGoal, !ended.contains(effect ?? "") {
            let (what, done) = declinesFix ? ("fix", "declined") : ("goal", "cancelled")
            return .failed(effect.map { "The \(what) was not \(done): \($0)." }
                ?? "Your Mac hasn’t confirmed that the \(what) is \(done). Check Decisions.")
        }
        return .answered(effect)
    }

    /// What the Mac says of a goal that is cancelled, and of a security fix
    /// that is declined (`decisions_effects.rs`).
    private static let cancelled: Set = ["goal cancelled at your request", "goal was already cancelled"]
    private static let declined: Set = ["security fix declined: archived, and it will not be offered again"]
}

// ── The transcript's atoms ───────────────────────────────────────────────────

struct ChatBubble: Identifiable, Equatable {
    /// `prose` is the model's writing; `notice` is something the owner must
    /// see at once (an approval request, an error, "still working…").
    /// `undrawable` is a message with no words to draw, only its label.
    enum Kind: Equatable { case prose, notice, undrawable }

    /// Says what of a message is not drawn.
    enum Label: String, Equatable {
        case picture = "Picture"
        case pictureNotShown = "Picture not shown here"
        case cannotShow = "A message that can’t be shown here"
    }

    var id = UUID()
    let role: String   // "user" | "assistant"
    var text: String
    var thinking: String = ""
    var kind: Kind = .prose
    var label: Label?
    /// A paired device sent something here that the model can still read and
    /// the owner was not shown.
    var unshown = false
    /// An unfinished reply: text shown after an outage, while the turn still
    /// runs on the hub. Drawn with a caption saying so.
    var released = false
    /// What this turn's tools did not run, waiting for the owner. Cleaned for
    /// display; an empty string is a change the Mac did not describe.
    var blockedActions: [BlockedAction] = []

    /// A message the owner wrote and can read: what a turn starts at.
    var isOwnerMessage: Bool { role == "user" && kind != .undrawable }

    static var undrawable: ChatBubble {
        ChatBubble(role: "user", text: "", kind: .undrawable, label: .cannotShow, unshown: true)
    }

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
    /// Tools that did not run because the message carried no proof. No text.
    var blockedActions: [BlockedAction] = []
}

/// One row of the approval card: a line, and the calls behind it.
struct BlockedAction: Hashable, Sendable {
    /// The Mac's string exactly as received: its hash goes back with each id.
    let raw: String
    /// Cleaned for display; empty is a change the Mac did not describe.
    let text: String
    /// Something invisible, reordering or piled up was taken out of the line.
    var stripped = false
    /// What can be approved by itself. Empty: only with the whole request.
    var ids: [String] = []
    /// How many calls a row without an id stands for.
    var calls = 1

    /// Marks drawn on one character. More would paint over the lines around it.
    static let markLimit = 4

    /// Cleans an untrusted line once, so what is drawn is what is sent back.
    /// Nothing is shortened here.
    init(_ raw: String?, id: String? = nil) {
        self.raw = raw ?? ""
        // A new line stays visible: a second command must not read as part
        // of the first.
        let cleaned = Self.clean(self.raw, newline: " ⏎ ")
        text = cleaned.text.trimmingCharacters(in: .whitespaces)
        stripped = cleaned.removed
        // What was never shown cannot be approved by itself.
        if let id, !id.isEmpty, !text.isEmpty { ids = [id] }
    }

    /// Takes out what is invisible, reorders or piles up. `keepEmoji` leaves
    /// the two joiners ordinary emoji are spelled with.
    static func clean(_ raw: String, newline: String, keepEmoji: Bool = false) -> (text: String, removed: Bool) {
        func pictograph(_ s: Unicode.Scalar?) -> Bool {
            guard let s else { return false }
            return s.value > 0x7F && s.properties.isEmoji
        }
        let scalars = Array(raw.unicodeScalars)
        var out = String.UnicodeScalarView()
        var removed = false
        var marks = 0
        for (i, scalar) in scalars.enumerated() {
            let next = i + 1 < scalars.count ? scalars[i + 1] : nil
            switch scalar {
            case "\n" where i > 0 && scalars[i - 1] == "\r": continue
            case "\n", "\r", "\u{0B}", "\u{0C}", "\u{85}", "\u{2028}", "\u{2029}":
                out.append(contentsOf: newline.unicodeScalars)
                marks = 0
            case "\t":
                out.append(" ")
                marks = 0
            case "\u{FE0F}" where keepEmoji && (pictograph(out.last) || next == "\u{20E3}"):
                out.append(scalar)
            case "\u{200D}" where keepEmoji && pictograph(next)
                    && (pictograph(out.last) || out.last == "\u{FE0F}"):
                out.append(scalar)
            default:
                switch scalar.properties.generalCategory {
                // Format characters include the bidirectional overrides and
                // zero-width marks.
                case .control, .format, .privateUse, .unassigned: removed = true
                case let category:
                    if scalar.properties.isDefaultIgnorableCodePoint { removed = true; continue }
                    let isMark = category == .nonspacingMark || category == .spacingMark
                        || category == .enclosingMark
                    marks = isMark ? marks + 1 : 0
                    if marks > Self.markLimit { removed = true } else { out.append(scalar) }
                }
            }
        }
        return (String(out), removed)
    }

    // By bytes: `String ==` calls two spellings of one character equal, and
    // then one call's hash would go out with the other's id.
    static func == (a: BlockedAction, b: BlockedAction) -> Bool {
        a.raw.utf8.elementsEqual(b.raw.utf8) && a.ids == b.ids && a.calls == b.calls
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(Array(raw.utf8))
        hasher.combine(ids)
        hasher.combine(calls)
    }

    /// Lowercase hex, over the string as received.
    var sha256: String { SHA256.hash(data: Data(raw.utf8)).map { String(format: "%02x", $0) }.joined() }

    var line: String { text.isEmpty ? BlockedActions.undescribed : text }

    /// How the line is drawn: in the order it would run.
    var display: String { BlockedActions.ordered(line) }

    /// Shown, and read out, when one row stands for several calls.
    var countLabel: String? {
        let count = ids.isEmpty ? calls : ids.count
        return count > 1 ? "\(count) times" : nil
    }
}

/// One entry of `approved_actions`.
struct ApprovedAction: Encodable, Hashable, Sendable {
    let id: String
    let sha256: String
}

/// The signed follow-up the card sends. Typed messages never have one.
struct ReplyApproval: Equatable, Sendable {
    let text: String
    /// Nil is the owner's separate choice to allow the whole request.
    let actions: [ApprovedAction]?
    /// The chat the owner was looking at; only without `actions`.
    var chatState: String? = nil

    var actionIds: [String]? { actions?.map(\.id) }
}

/// What was on the card when the owner tapped, and how much of it was opened.
struct CardConsent: Equatable, Sendable {
    let shown: [BlockedAction]
    var openedList: [BlockedAction]? = nil
    var openedRows: [BlockedAction] = []
}

/// What the approval card is about to allow.
enum BlockedActions {
    static let undescribed = "A change it didn’t describe"
    static let strippedNote = "(hidden characters removed)"
    static let visibleLimit = 3
    /// About six lines. A shorter row is always drawn in full.
    static let foldLength = 240
    static let sentLineLength = 200
    private static let followUpLead = "Go ahead, I approved this with "

    /// In order. Only the very same string is one row, holding every id behind
    /// it; a call without an id never hides inside one that has one.
    static func merged(_ actions: [BlockedAction]) -> [BlockedAction] {
        var rows: [BlockedAction] = []
        for action in actions {
            if let i = rows.firstIndex(where: {
                $0.raw.utf8.elementsEqual(action.raw.utf8) && $0.ids.isEmpty == action.ids.isEmpty
            }) {
                if rows[i].ids.isEmpty { rows[i].calls += action.calls }
                for id in action.ids where !rows[i].ids.contains(id) { rows[i].ids.append(id) }
            } else {
                rows.append(action)
            }
        }
        return rows
    }

    /// The stored and the heard copy of one turn: the same calls twice, so
    /// nothing is added up.
    static func union(_ stored: [BlockedAction], _ heard: [BlockedAction]) -> [BlockedAction] {
        var rows = stored
        for action in heard {
            if let i = rows.firstIndex(where: {
                $0.raw.utf8.elementsEqual(action.raw.utf8) && $0.ids.isEmpty == action.ids.isEmpty
            }) {
                rows[i].calls = max(rows[i].calls, action.calls)
                for id in action.ids where !rows[i].ids.contains(id) { rows[i].ids.append(id) }
            } else {
                rows.append(action)
            }
        }
        return rows
    }

    /// Where the latest turn starts: the last message the owner can read.
    private static func turnStart(_ rows: [ChatBubble]) -> Int {
        rows.lastIndex(where: \.isOwnerMessage) ?? 0
    }

    /// The latest turn only: everything from the last message anyone wrote.
    static func latest(in rows: [ChatBubble]) -> [BlockedAction] {
        merged(rows.dropFirst(turnStart(rows)).flatMap(\.blockedActions))
    }

    /// Anywhere in the chat: the model reads it all.
    static func hasUnshown(_ rows: [ChatBubble]) -> Bool { rows.contains(where: \.unshown) }

    /// A whole request covers everything in the chat, so the owner must have
    /// been shown all of it, and the Mac must be able to check which chat.
    static func offersWhole(chatState: String?, unshown: Bool) -> Bool {
        chatState != nil && !unshown
    }

    /// A list the Mac has refused is stale as a whole: no card, rather than
    /// one left offering only the broadest choice. A reloaded transcript still
    /// names those ids.
    static func unlessSpent(_ spent: Set<String>, _ actions: [BlockedAction]) -> [BlockedAction] {
        actions.contains { $0.ids.contains(where: spent.contains) } ? [] : actions
    }

    static func ids(_ actions: [BlockedAction]) -> [String] {
        var seen = Set<String>()
        return actions.flatMap(\.ids).filter { seen.insert($0).inserted }
    }

    static func approvedActions(_ actions: [BlockedAction]) -> [ApprovedAction] {
        var seen = Set<ApprovedAction>()
        return actions.flatMap { row in row.ids.map { ApprovedAction(id: $0, sha256: row.sha256) } }
            .filter { seen.insert($0).inserted }
    }

    /// Right-to-left names are isolated one run at a time, so two of them in a
    /// command keep the order they run in.
    static func ordered(_ line: String) -> String {
        func rightToLeft(_ s: Unicode.Scalar) -> Bool {
            switch s.value {
            case 0x0590...0x08FF, 0xFB1D...0xFDFF, 0xFE70...0xFEFF, 0x10800...0x10FFF, 0x1E800...0x1EFFF: true
            default: false
            }
        }
        guard line.unicodeScalars.contains(where: rightToLeft) else { return line }
        var out = String.UnicodeScalarView()
        out.append("\u{200E}") // the line itself reads left to right
        var inRun = false
        for scalar in line.unicodeScalars {
            if rightToLeft(scalar) != inRun {
                inRun.toggle()
                out.append(inRun ? "\u{2068}" : "\u{2069}")
            }
            out.append(scalar)
        }
        if inRun { out.append("\u{2069}") }
        return String(out)
    }

    /// How many rows stay folded behind "and N more". Opening one list does
    /// not open a different one.
    static func hidden(_ actions: [BlockedAction], opened: [BlockedAction]?) -> Int {
        opened == actions ? 0 : max(0, actions.count - visibleLimit)
    }

    static func folds(_ action: BlockedAction) -> Bool { action.text.count > foldLength }

    /// Something the owner has not seen yet, so nothing can be allowed.
    static func unseen(_ actions: [BlockedAction], openedList: [BlockedAction]?,
                       openedRows: [BlockedAction]) -> Bool {
        hidden(actions, opened: openedList) > 0
            || actions.contains { folds($0) && !openedRows.contains($0) }
    }

    /// The follow-up for what was on screen. Nil, so nothing is sent, when some
    /// of it was never opened, it is no longer what is waiting, or there is
    /// nothing that may be approved. `shownState` is the chat on screen,
    /// `latestState` the Mac's just now.
    static func approval(whole: Bool, consent: CardConsent, current: [BlockedAction],
                         running: Bool, method: String, shownState: String?, latestState: String?,
                         unshown: Bool) -> ReplyApproval? {
        let shown = consent.shown
        guard !shown.isEmpty, shown == current, !running,
              !unseen(shown, openedList: consent.openedList, openedRows: consent.openedRows)
        else { return nil }
        if whole {
            guard offersWhole(chatState: latestState, unshown: unshown), shownState == latestState
            else { return nil }
            return ReplyApproval(text: "Go ahead with the whole request, I approved it with \(method).",
                                 actions: nil, chatState: latestState)
        }
        let approved = approvedActions(shown)
        guard !approved.isEmpty else { return nil }
        // The ids approve; the lines only say what they were, so they may be cut.
        let lines = shown.filter { !$0.ids.isEmpty }.map { row in
            let line = row.line.count > sentLineLength
                ? String(row.line.prefix(sentLineLength - 1)) + "…" : row.line
            return row.countLabel.map { "\(line) (\($0))" } ?? line
        }
        return ReplyApproval(text: (["\(followUpLead)\(method):"] + lines).joined(separator: "\n"),
                             actions: approved)
    }
}

/// How the owner's own message is drawn: as plain text, so a link cannot hide
/// its address, and saying when something invisible was taken out.
enum OwnerText {
    static func display(_ raw: String) -> (text: String, stripped: Bool) {
        // A sentence, not a command: the system orders right-to-left words.
        let cleaned = BlockedAction.clean(raw, newline: "\n", keepEmoji: true)
        return (cleaned.text, cleaned.removed)
    }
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
    let toolResult: ReplyToolResult?

    init(
        type: String,
        text: String? = nil,
        thinking: String? = nil,
        id: String? = nil,
        toolName: String? = nil,
        data: ReplyAction? = nil,
        toolResult: ReplyToolResult? = nil
    ) {
        self.type = type
        self.text = text
        self.thinking = thinking
        self.id = id
        self.toolName = toolName
        self.data = data
        self.toolResult = toolResult
    }
}

/// The one thing the phone reads from a tool result:
/// `toolResult.value.structuredContent.needs_owner_presence`. Lenient on
/// purpose: an unexpected shape must never cost the frame its text.
struct ReplyToolResult: Codable, Equatable {
    let needsOwnerPresence: Bool
    let action: String?
    let actionId: String?

    /// Nil unless the tool waits for the owner.
    var blockedAction: BlockedAction? {
        needsOwnerPresence ? BlockedAction(action, id: actionId) : nil
    }

    private struct Wire: Codable {
        struct Value: Codable {
            struct Structured: Codable {
                let needs_owner_presence: Bool?
                let action: String?
                let action_id: String?

                init(needs_owner_presence: Bool?, action: String?, action_id: String?) {
                    self.needs_owner_presence = needs_owner_presence
                    self.action = action
                    self.action_id = action_id
                }

                private enum Keys: String, CodingKey { case needs_owner_presence, action, action_id }

                init(from decoder: Decoder) throws {
                    let c = try decoder.container(keyedBy: Keys.self)
                    needs_owner_presence = try? c.decodeIfPresent(Bool.self, forKey: .needs_owner_presence)
                    // A bad field must not lose the fact that it waits.
                    action = try? c.decodeIfPresent(String.self, forKey: .action)
                    action_id = try? c.decodeIfPresent(String.self, forKey: .action_id)
                }
            }
            let structuredContent: Structured?
        }
        let value: Value?
    }

    init(from decoder: Decoder) throws {
        let structured = (try? Wire(from: decoder))?.value?.structuredContent
        needsOwnerPresence = structured?.needs_owner_presence == true
        action = structured?.action
        actionId = structured?.action_id
    }

    func encode(to encoder: Encoder) throws {
        try Wire(value: .init(structuredContent: .init(
            needs_owner_presence: needsOwnerPresence, action: action, action_id: actionId))).encode(to: encoder)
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
    let origin: String
    /// Absent, never null or empty, unless the owner approved these calls.
    let approved_actions: [ApprovedAction]?
    /// The chat this signed message saw; absent with `approved_actions`, and
    /// on anything unsigned.
    let chat_state: String?

    init(request_id: String, user_message: ReplyMessage, approval: ReplyApproval? = nil,
         chatState: String? = nil) {
        self.request_id = request_id
        self.user_message = user_message
        // The app wrote a card's words; only typed text is the owner's own.
        origin = approval == nil ? "typed" : "composed"
        approved_actions = approval?.actions
        chat_state = approval.map { $0.actions == nil ? $0.chatState : nil } ?? chatState
    }

    /// The body as sent: these bytes are what gets signed.
    static func body(requestId: String, text: String, created: Int,
                     approval: ReplyApproval?, chatState: String? = nil) throws -> Data {
        let message = ReplyMessage(
            role: "user", created: created,
            content: [ReplyContent(type: "text", text: approval?.text ?? text, thinking: nil)],
            metadata: ReplyMeta(userVisible: true, agentVisible: true))
        return try JSONEncoder().encode(
            SessionReplyRequest(request_id: requestId, user_message: message, approval: approval,
                                chatState: chatState))
    }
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
            let blocked = BlockedActions.merged(m.content.compactMap { $0.toolResult?.blockedAction })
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
                if !t.isEmpty || !th.isEmpty || approval != nil || !blocked.isEmpty {
                    out = .delta(ReplyDelta(
                        text: t,
                        thinking: th,
                        awaitingApproval: approval,
                        segmentBreak: segmentBreakPending,
                        blockedActions: blocked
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
                if !blocked.isEmpty {
                    return .delta(ReplyDelta(text: "", thinking: "", awaitingApproval: nil,
                                             blockedActions: blocked))
                }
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
    let toolResult: ReplyToolResult?

    init(type: String, text: String? = nil, thinking: String? = nil, toolResult: ReplyToolResult? = nil) {
        self.type = type
        self.text = text
        self.thinking = thinking
        self.toolResult = toolResult
    }
}

struct StoredMeta: Decodable {
    let userVisible: Bool?
    let agentVisible: Bool?
    /// Only the Mac sets it: a paired device sent this message.
    let fromDevice: Bool?

    init(userVisible: Bool? = nil, agentVisible: Bool? = nil, fromDevice: Bool? = nil) {
        self.userVisible = userVisible
        self.agentVisible = agentVisible
        self.fromDevice = fromDevice
    }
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
    /// One answer of `GET /api/sessions/{id}`: the rows, and whether a turn
    /// runs (nil from a hub that does not say).
    static func read(_ data: Data, chatState: String?) throws -> (rows: [ChatBubble], running: Bool?) {
        struct Session: Decodable {
            let conversation: [StoredMessage]?
            let active_request_ids: [String]?
        }
        let session = try JSONDecoder().decode(Session.self, from: data)
        return (bubbles(from: session.conversation ?? [], marked: chatState != nil),
                session.active_request_ids.map { !$0.isEmpty })
    }

    /// Stored conversation → chat bubbles. Tool traffic is dropped — a
    /// resumed thread reads the way it read when it was live. Distinct text
    /// blocks within one stored message are distinct segments (the model
    /// spoke, used a tool, spoke again) — joined with a paragraph break,
    /// never glued.
    ///
    /// `marked`: the Mac sent a chat state, so it marks what a device sent and
    /// a hidden message without the mark is its own note.
    static func bubbles(from conversation: [StoredMessage], marked: Bool = false) -> [ChatBubble] {
        var out: [ChatBubble] = []
        // Gathered from the turn's tool results; lands on its last row.
        var waiting: [BlockedAction] = []
        // Where this turn holds a hidden message; marked if anything waits.
        var hiddenAt: Int?
        func closeTurn() {
            if !waiting.isEmpty, !out.isEmpty {
                if let hiddenAt { out.insert(.undrawable, at: hiddenAt) }
                out[out.count - 1].blockedActions = BlockedActions.merged(waiting)
            }
            waiting = []
            hiddenAt = nil
        }
        for m in conversation {
            guard m.role == "user" || m.role == "assistant" else { continue }
            waiting += m.content.compactMap { $0.toolResult?.blockedAction }
            let plainUser = m.role == "user" && !m.content.contains { $0.type == "toolResponse" }
            let fromDevice = m.metadata?.fromDevice == true
            let readByModel = m.metadata?.agentVisible != false
            if m.metadata?.userVisible == false {
                if fromDevice {
                    var row = ChatBubble.undrawable
                    row.unshown = readByModel
                    out.append(row)
                } else if !marked, plainUser, hiddenAt == nil {
                    // An older Mac: the model reads it even so.
                    hiddenAt = out.count
                }
                continue
            }
            let text = m.content.compactMap(\.text)
                .filter { !$0.isEmpty }
                .joined(separator: "\n\n")
            let thinking = m.content.compactMap(\.thinking)
                .filter { !$0.isEmpty }
                .joined(separator: "\n\n")
            let others = m.content.filter { $0.type != "text" }
            var label: ChatBubble.Label?
            var unshown = false
            if fromDevice, !others.isEmpty {
                label = others.allSatisfy { $0.type == "image" } ? .pictureNotShown : .cannotShow
                unshown = readByModel
            } else if others.contains(where: { $0.type == "image" }) {
                label = .picture
            }
            guard !text.isEmpty || !thinking.isEmpty else {
                // A message with nothing to draw (a picture, say) is still a new
                // message: what waited before it no longer does.
                if plainUser {
                    waiting = []
                    hiddenAt = nil
                    let start = out.lastIndex(where: \.isOwnerMessage) ?? 0
                    for i in out.indices.dropFirst(start) { out[i].blockedActions = [] }
                }
                if plainUser || label != nil {
                    out.append(ChatBubble(role: m.role, text: "", kind: .undrawable,
                                          label: label ?? .cannotShow, unshown: unshown))
                }
                continue
            }
            if m.role == "user" { closeTurn() }
            out.append(ChatBubble(role: m.role, text: text, thinking: thinking, label: label, unshown: unshown))
        }
        closeTurn()
        return out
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
        func eligible(_ b: ChatBubble) -> Bool { b.kind != .notice && !b.released }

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

    static let approvalExpired = "That approval expired. Ask again."
    static let chatMoved = "The chat moved on. Check it and try again."
    static let needsPhone = "That needs Face ID. Open Permagent on your iPhone."
    /// What the Watch says when only the phone can go on.
    static let watchNeedsOK = "Needs your OK. Open Permagent on your iPhone."

    /// A hub error can come after the message was stored; a refusal cannot.
    static func mayHaveArrived(status: Int) -> Bool { (500...599).contains(status) }

    static func watchDone(_ text: String, blocked: Bool) -> String {
        if blocked { return text.isEmpty ? watchNeedsOK : text + "\n\n" + watchNeedsOK }
        return text.isEmpty ? "Done — check your desktop." : text
    }

    static let unshownLive = "Not sent: a message here can’t be shown. End “Changes allowed”, or clear this chat."
    static let unshownRefused = "Not sent: a message here can’t be shown. Clear this chat or start a new one."
    static let chatOnMacOnly = "Continue this chat on your Mac."
    static let pairedAgain = "This iPhone was paired again. Ask again."
    static func needsProof(_ method: String) -> String { "Not sent: this needs \(method). Tap Send again to allow it." }

    /// The user-facing reason a session-reply POST was refused: nothing ran.
    /// A 409 is told apart by its `code`, never by the status alone. Nil when
    /// the hub did not explain it (the caller falls back to the status code).
    static func replyRefusal(status: Int, body: Data) -> String? {
        struct Body: Decodable {
            var code: String?
            var message: String?
        }
        let refusal = try? JSONDecoder().decode(Body.self, from: body)
        switch status {
        case 409 where refusal?.code == "approval_expired": return approvalExpired
        case 409 where refusal?.code == "chat_moved": return chatMoved
        case 403 where refusal?.code == "chat_on_mac_only": return chatOnMacOnly
        case 428: return needsPhone
        case 400, 409: break
        default: return nil
        }
        guard let message = refusal?.message, !message.isEmpty else { return nil }
        if message.localizedCaseInsensitiveContains("already has an active request") {
            return busyMessage
        }
        return "The hub refused the message: \(message)"
    }
}

/// Only show a conversation start after the hub has resolved its privacy.
/// A live turn or approval already has its own place in the transcript.
enum ChatStart: Equatable {
    case conversation, privateMedia

    static func resolve(privacyKnown: Bool, isPrivate: Bool, opening: Bool,
                        busy: Bool, hasActions: Bool) -> ChatStart? {
        guard privacyKnown, !opening, !busy, !hasActions else { return nil }
        return isPrivate ? .privateMedia : .conversation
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
    case opened(session: String, rows: [ChatBubble], hubRunning: Bool, chatState: String? = nil)
    /// `approval`: the card's own message, never handed back to the composer.
    case sent(String, approval: Bool = false, privateMedia: Bool = false)
    /// The phone now talks to another Mac: the unfinished turn is over.
    case leftOldMac
    /// Words whose send was still unfinished when the Mac changed.
    case unsentOnOldMac(String)
    /// The Mac refused these ids: nothing ran.
    case approvalExpired([String])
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
    case transcriptLoaded(token: Int, rows: [ChatBubble], hubRunning: Bool, chatState: String? = nil)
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
        /// What this turn's tools did not run.
        var blocked: [BlockedAction] = []
        /// This turn's owner message is the card's approval.
        var isApproval = false
        var isPrivate = false
        /// The Mac took this message.
        var accepted = false
        /// The chat's mark before the send: still true if it never left.
        var stateBefore: String?

        /// What goes back to the composer if the message never left.
        var draftToRestore: [TurnEffect] {
            ownerText.isEmpty || isApproval ? [] : [.restoreDraft(ownerText)]
        }
    }

    private(set) var sessionId: String?
    private var stored: [ChatBubble] = []
    /// Notices that outlive the turn (an error, a busy refusal) until the
    /// next send or session switch.
    private var trailing: [ChatBubble] = []
    /// What never reached the previous Mac. It outlasts following the new
    /// Mac's chat, until the next send or a chat is opened.
    private var leftBehind: [ChatBubble] = []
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
    /// No message at all; notices do not count.
    var holdsNoMessage: Bool { stored.isEmpty && turn == nil }
    var phase: Phase? { turn?.phase }

    /// What the latest turn left waiting for the owner; any new message
    /// clears it. The card shows it while the reply runs, but cannot be used.
    var blockedActions: [BlockedAction] {
        let waiting = BlockedActions.unlessSpent(spentActionIds, turn?.blocked ?? BlockedActions.latest(in: stored))
        if let cleared, cleared.actions == waiting, cleared.ownerRows == ownerRows { return [] }
        return waiting
    }

    private var ownerRows: Int { stored.filter(\.isOwnerMessage).count }

    /// The card a new pairing made useless: its calls belong to the old device.
    private var cleared: (actions: [BlockedAction], ownerRows: Int)?

    /// True when there was a card to clear.
    mutating func pairedAgain() -> Bool {
        let waiting = blockedActions
        guard !waiting.isEmpty else { return false }
        spentActionIds.formUnion(BlockedActions.ids(waiting))
        cleared = (waiting, ownerRows)
        return true
    }

    /// The Mac's mark of the stored chat these rows came from; nil from an
    /// older Mac, and from a send until the chat is read again.
    private(set) var chatState: String?

    /// Ids the Mac has refused.
    private(set) var spentActionIds: Set<String> = []

    func rows() -> [ChatBubble] {
        var out = stored
        if let t = turn {
            out += t.approvals
            if let inc = t.incomplete { out.append(inc) }
        }
        return out + trailing + leftBehind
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

        case .opened(let id, let rows, let hubRunning, let state):
            reset(to: id)
            leftBehind = []
            chatState = state
            var fx: [TurnEffect] = [.stopWatch]
            stored = rows
            if hubRunning {
                turn = Turn(phase: .watching)
                stored = Self.cut(rows, keeping: [])
                fx.append(.watch)
            }
            return fx

        case .sent(let text, let approval, let privateMedia):
            fetchSeq += 1
            trailing = []
            leftBehind = []
            busyNoticeId = nil
            var fresh = Turn(phase: .streaming)
            fresh.ownerText = text
            fresh.isApproval = approval
            fresh.isPrivate = privateMedia
            fresh.ownerRowsBefore = ownerRows
            fresh.stateBefore = chatState
            chatState = nil
            stored.append(ChatBubble(role: "user", text: text))
            turn = fresh
            outageEpoch += 1
            return [.stopWatch]

        case .unsentNotice(let text):
            trailing.append(.notice("Not sent: “\(text)”"))
            return []

        case .unsentOnOldMac(let text):
            noteUnsentOnOldMac(text, privateMedia: false)
            return []

        case .leftOldMac:
            guard let t = turn else { return [] }
            if !t.accepted, !t.ownerText.isEmpty, stored.last?.role == "user" { stored.removeLast() }
            if let busy = busyNoticeId { trailing.removeAll { $0.id == busy }; busyNoticeId = nil }
            turn = nil
            chatState = nil
            fetchSeq += 1
            outageEpoch += 1
            // Never into a composer: it would be sent to the other Mac's chat.
            if !t.accepted, !t.isApproval, !t.ownerText.isEmpty {
                noteUnsentOnOldMac(t.ownerText, privateMedia: t.isPrivate)
            }
            return [.stopWatch]

        case .delta(let d):
            guard var t = turn, t.phase == .streaming else { return [] }
            if d.toolActivity {
                let before = t.acc.tail.trimmingCharacters(in: .whitespacesAndNewlines)
                if !before.isEmpty { t.pendingNote = before }
            }
            t.acc.apply(d)
            if d.accepted { t.accepted = true }
            if !d.blockedActions.isEmpty { t.blocked = BlockedActions.merged(t.blocked + d.blockedActions) }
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

        case .approvalExpired(let ids):
            spentActionIds.formUnion(ids)
            return apply(.notSent(ChatConnection.approvalExpired))

        case .notSent(let message):
            if let t = turn, t.phase == .streaming {
                chatState = t.stateBefore
                if stored.last?.role == "user" { stored.removeLast() }
            }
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
                return t.draftToRestore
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

        case .transcriptLoaded(let token, let rows, let hubRunning, let state):
            guard token == fetchSeq else { return [] }
            if turn?.phase != .streaming { chatState = state }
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
                    let after = next.suffix(from: (next.lastIndex(where: \.isOwnerMessage) ?? -1) + 1)
                    let stored = after.filter { $0.role == "assistant" }.map { Self.squash($0.text).lowercased() }
                    if !message.isEmpty, stored.contains(where: { $0 == message || $0 == "error:" + message }) {
                        trailing.removeAll { $0.id == notice.id }
                    }
                }
                var shown = next
                let ownersNow = next.filter(\.isOwnerMessage).count
                // The newest owner row being this message means the hub has it.
                let landed = next.last(where: \.isOwnerMessage)
                    .map { Self.squash($0.text) == Self.squash(t.ownerText) } ?? false
                if !t.ownerText.isEmpty, !landed, !hubRunning, ownersNow <= t.ownerRowsBefore {
                    // The message never reached the hub: take it back. A refusal
                    // or error already has its own notice.
                    trailing.append(.notice(failed ? "Not sent." : "Not sent: the connection dropped."))
                    fx += t.draftToRestore
                } else if !failed, shown.last?.role == "user" {
                    shown.append(.notice("Done — check your desktop."))
                }
                // Heard live but not in the stored copy: keep the card.
                if !t.blocked.isEmpty, landed, !shown.isEmpty {
                    shown[shown.count - 1].blockedActions =
                        BlockedActions.union(shown[shown.count - 1].blockedActions, t.blocked)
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

    private mutating func noteUnsentOnOldMac(_ text: String, privateMedia: Bool) {
        // It may have arrived with its answer lost, so this does not say "not sent".
        let notice = ChatBubble.notice("Your other Mac may not have received this: “\(text)”")
        guard !(trailing + leftBehind).contains(where: { $0.text == notice.text }) else { return }
        // A private chat's words stay with it: they go when the chat does.
        if privateMedia { trailing.append(notice) } else { leftBehind.append(notice) }
    }

    private func isEnding(_ t: Turn) -> Bool {
        if case .ending = t.phase { return true }
        return false
    }

    private func elapsed(_ t: Turn, _ now: Date) -> TimeInterval {
        t.outageAccrued + (t.outageStart.map { now.timeIntervalSince($0) } ?? 0)
    }

    private mutating func reset(to id: String?) {
        if id != sessionId { cleared = nil }
        sessionId = id
        chatState = nil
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
            return t.draftToRestore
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
        let start = (rows.lastIndex(where: \.isOwnerMessage) ?? -1) + 1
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
        let start = (rows.lastIndex(where: \.isOwnerMessage) ?? -1) + 1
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
    /// `X-Permagent-Chat-State` of the same read; nil from an older Mac.
    var chatState: String? = nil
}

/// The hub calls the runner makes. The app passes the real `APIClient`; tests
/// pass fakes.
struct ChatTurnServices: Sendable {
    /// `running` is the hub's own answer when the chat snapshot carries it
    /// (`active_request_ids`); nil on older hubs.
    var readChat: @Sendable (String) async throws -> (rows: [ChatBubble], isPrivate: Bool, running: Bool?, chatState: String?)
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
    /// The chat whose last typed message the Mac refused without Face ID.
    private var refusedUnsigned: String?
    private var restoredDuringCheck = false
    /// `WatchDraft.macChanges` when the running message was sent.
    private var sentOn: Int?
    /// The number of the last send, and the sends whose words were quoted: one
    /// that ends late must not be quoted again under a newer message.
    private(set) var lastSend = 0
    private var quoted: Set<Int> = []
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
        // Before anything else: nothing may give the old Mac's words back.
        leaveOldMac()
        switch event {
        case .sent: sentOn = WatchDraft.macChanges; lastSend += 1
        case .sessionSwitched, .opened: sentOn = nil
        default: break
        }
        let wasRunning = model.isRunning
        var effects: [TurnEffect] = []
        let run = { effects = self.model.apply(event, session: session) }
        if animated { animate(run) } else { run() }
        perform(effects)
        if wasRunning && !model.isRunning { onSettled() }
    }

    func refresh() { dispatch(.refreshRequested) }

    /// Ends a turn whose message was sent to a Mac this phone has left.
    func leaveOldMac() {
        guard let sent = sentOn, sent != WatchDraft.macChanges else { return }
        sentOn = nil
        quoted.insert(lastSend)
        dispatch(.leftOldMac, animated: true)
    }

    /// True when the Mac changed since `mac`, when Send was tapped: nothing more
    /// of that send may reach the chat or a composer. `unsent` is quoted once.
    func macLeft(since mac: Int, send: Int, unsent: String?, privateMedia: Bool) -> Bool {
        guard mac != WatchDraft.macChanges else { return false }
        leaveOldMac()
        // A private chat's words go with it: unquoted by now, it is not open any more.
        if quoted.insert(send).inserted, let unsent, !privateMedia {
            dispatch(.unsentOnOldMac(unsent), animated: true)
        }
        return true
    }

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
        let outcome: Result<(rows: [ChatBubble], isPrivate: Bool, running: Bool?, chatState: String?), Error>? = await Deadline.run(Self.fetchTimeout) {
            do { return .success(try await svc.readChat(sid)) } catch { return .failure(error) }
        }
        guard let outcome else { throw URLError(.timedOut) }
        let loaded = try outcome.get()
        if let snapshot = loaded.running {
            hubReportsRunning = true
            running = snapshot
        }
        return StoredChat(rows: loaded.rows, isPrivate: loaded.isPrivate, running: running,
                          chatState: loaded.chatState)
    }

    private func fetchTranscript(_ sid: String, token: Int, running: Bool) async {
        do {
            // The end-of-turn load needs no running check.
            let stored = try await readStored(sid, assumeRunning: running, probe: !model.isEnding)
            guard model.sessionId == sid else { return }
            onPrivacy(stored.isPrivate)
            dispatch(.transcriptLoaded(token: token, rows: stored.rows, hubRunning: stored.running,
                                       chatState: stored.chatState),
                     session: sid, animated: true)
        } catch {
            dispatch(.transcriptFailed(token: token), session: sid, animated: true)
        }
    }

    /// Apply a chat read by `readStored`: rows and hold in one synchronous step.
    func applyOpened(_ id: String, _ stored: StoredChat, animated: Bool = false) {
        onPrivacy(stored.isPrivate)
        dispatch(.opened(session: id, rows: stored.rows, hubRunning: stored.running,
                         chatState: stored.chatState), animated: animated)
        scheduleRecheck(id, ownerMessageLast: stored.rows.last?.role == "user")
    }

    // ── Signed sends ─────────────────────────────────────────────────────

    enum CardOutcome<Ticket: Sendable>: Sendable {
        /// Send this, signed through the check the tap produced.
        case send(ReplyApproval, Ticket)
        /// What was on screen is no longer what waits. It is shown now.
        case moved
        /// The owner is elsewhere, or a reply is running: nothing to say.
        case abandoned
    }

    /// The owner tapped Allow. Face ID first, then the chat is read again, so
    /// nothing can change while the prompt is up without it being noticed.
    func approveFromCard<Ticket: Sendable>(
        _ consent: CardConsent, whole: Bool, chat: String, method: String,
        unlock: () async throws -> Ticket
    ) async throws -> CardOutcome<Ticket> {
        guard model.sessionId == chat, !model.isRunning else { return .abandoned }
        let ticket = try await unlock()
        guard model.sessionId == chat, model.blockedActions == consent.shown else { return .abandoned }
        let latest = try await readStored(chat, assumeRunning: false, probe: true)
        guard model.sessionId == chat, !model.isStreamingHere else { return .abandoned }
        guard let approval = BlockedActions.approval(
            whole: whole, consent: consent,
            current: BlockedActions.unlessSpent(model.spentActionIds, BlockedActions.latest(in: latest.rows)),
            running: latest.running || model.isRunning, method: method,
            shownState: model.chatState, latestState: latest.chatState,
            unshown: BlockedActions.hasUnshown(latest.rows))
        else {
            applyOpened(chat, latest, animated: true)
            return .moved
        }
        return .send(approval, ticket)
    }

    enum TypedOutcome<Ticket: Sendable>: Sendable {
        /// No check is live, or the Mac is too old to say what it holds.
        case unsigned
        /// It needs Face ID and this phone has no key: the Mac will say so.
        case needsKey
        /// A message here was not shown, so nothing is signed.
        case unshown
        case signed(Ticket, chatState: String)
        /// Not sent; the chat is shown as it is now.
        case moved
        case abandoned
    }

    /// Typing prompts for Face ID in two cases only: `/clear`, and trying again
    /// after the Mac refused this chat's message without it (a model that runs
    /// its own tools). The refusal stands until a signed message gets through.
    func needsProof(chat: String?, isClear: Bool) -> Bool {
        (chat != nil && refusedUnsigned == chat) || isClear
    }

    /// The Mac took a message.
    func noteAccepted(chat: String, signed: Bool) {
        if signed, refusedUnsigned == chat { refusedUnsigned = nil }
    }

    /// True when a card was cleared, so the screen can say to ask again.
    func pairedAgain() -> Bool { model.pairedAgain() }

    /// This phone cannot sign, so asking again would only hold every message.
    func forgetRefusal() { refusedUnsigned = nil }

    enum Refusal: Equatable {
        /// Nothing ran; read the chat again, then say it moved.
        case moved
        /// Nothing ran, and the screen already says so.
        case said
    }

    /// The Mac turned a send down before anything ran. Nil for a refusal that
    /// has no special handling.
    func refused(_ message: String, chat: String, approval: Bool, cardIds: [String],
                 method: String) -> Refusal? {
        switch message {
        case ChatConnection.approvalExpired:
            dispatch(.approvalExpired(cardIds), session: chat)
        case ChatConnection.chatMoved:
            dispatch(.notSent("Not sent."), session: chat)
            return .moved
        case ChatConnection.needsPhone where !approval:
            refusedUnsigned = chat
            dispatch(.notSent(ChatConnection.needsProof(method)), session: chat)
        case ChatConnection.busyMessage:
            dispatch(.refused(ChatConnection.busyMessage), session: chat)
        default:
            return nil
        }
        return .said
    }

    /// Show the chat as it is after "it moved". A newer send or load wins.
    func reload(_ chat: String) async {
        let asked = model.fetchSeq
        guard let latest = try? await readStored(chat, assumeRunning: false, probe: true),
              model.sessionId == chat, model.fetchSeq == asked, !model.isStreamingHere else { return }
        applyOpened(chat, latest, animated: true)
    }

    /// Before a typed message goes out signed: it carries the mark of the chat
    /// the owner is looking at, read again now. `needsProof` may prompt.
    func checkTypedSend<Ticket: Sendable>(
        chat: String, text: String, needsProof: Bool,
        live: () async -> Ticket?, unlock: () async throws -> Ticket?
    ) async throws -> TypedOutcome<Ticket> {
        var ticket = await live()
        // `/clear` removes what cannot be shown, so it alone may go over it.
        let wayOut = text.trimmingCharacters(in: .whitespacesAndNewlines) == "/clear"
        // Said before Face ID is asked for: it could not be used.
        if !wayOut, ticket != nil || needsProof, model.sessionId == chat, model.chatState != nil,
           BlockedActions.hasUnshown(model.rows()) { return .unshown }
        if ticket == nil, needsProof {
            ticket = try await unlock()
            if ticket == nil {
                forgetRefusal()
                return .needsKey
            }
        }
        guard let ticket else { return .unsigned }
        let latest = try await readStored(chat, assumeRunning: false, probe: true)
        guard model.sessionId == chat, !model.isStreamingHere else { return .abandoned }
        guard let state = latest.chatState else { return .unsigned }
        if !wayOut, BlockedActions.hasUnshown(latest.rows) {
            applyOpened(chat, latest, animated: true)
            return .unshown
        }
        // A new chat has nothing on screen to compare.
        let unchanged = state == model.chatState
            || (model.chatState == nil && model.holdsNoMessage && latest.rows.isEmpty)
        guard unchanged, !latest.running else {
            applyOpened(chat, latest, animated: true)
            return .moved
        }
        return .signed(ticket, chatState: state)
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

// ── Words from the Watch ─────────────────────────────────────────────────────

extension Notification.Name {
    static let watchWordsKept = Notification.Name("permagent.watchWordsKept")
}

/// What was said to the Watch and only the phone can send. Kept until it is
/// sent or the owner deletes it from the composer.
struct WatchDraft: Codable, Equatable {
    struct Words: Codable, Equatable {
        let id: String
        var text: String
        /// The only composer they go into. Nil: that chat is not known here.
        var chat: String?
        /// The chat they were in before the Mac said it was gone.
        var was: String? = nil
    }

    /// Times this phone has moved to another Mac since launch.
    @MainActor private(set) static var macChanges = 0

    private static let key = "chat.watch-draft"

    private(set) var held: [Words] = []
    /// Requests the Mac wants Face ID for: never sent again.
    private(set) var refused: [String] = []

    /// Of those, the ones in a chat only the Mac may continue. Optional, so
    /// what an earlier build stored still reads.
    private var macOnly: [String]?

    /// Words still to be taken out of the composers, with the chats they had.
    private var left: [Words]?

    mutating func keep(_ text: String, id: String, chat: String?, macOnly only: Bool = false) {
        guard !refused.contains(id) else { return }
        refused = Array((refused + [id]).suffix(100))
        if only { macOnly = Array(((macOnly ?? []) + [id]).suffix(100)) }
        held.append(Words(id: id, text: text, chat: chat))
    }

    /// What a repeat of a refused request is told: the same as the first time.
    func answer(for id: String) -> String? {
        guard refused.contains(id) else { return nil }
        return macOnly?.contains(id) == true ? ChatConnection.chatOnMacOnly : ChatConnection.watchNeedsOK
    }

    /// The words that belong in this chat's composer.
    func here(_ chat: String?) -> [Words] {
        held.filter { chat != nil && $0.chat == chat }
    }

    /// The words to show beside another chat, to read or discard.
    func elsewhere(than chat: String?) -> [Words] {
        held.filter { $0.chat == nil || (chat != nil && $0.chat != chat) }
    }

    /// What a chat that is not theirs may show. Words that still have a chat
    /// stay unread: that chat may be a private one.
    enum Notice: Equatable, Identifiable {
        case waiting(chat: String, ids: [String])
        case words(id: String, text: String)

        var id: String {
            switch self {
            case .waiting(let chat, _): "chat:" + chat
            case .words(let id, _): id
            }
        }
    }

    func notices(on current: String?) -> [Notice] {
        var out: [Notice] = []
        for words in elsewhere(than: current) {
            if let chat = words.chat {
                if let at = out.firstIndex(where: { $0.id == "chat:" + chat }), case .waiting(_, let ids) = out[at] {
                    out[at] = .waiting(chat: chat, ids: ids + [words.id])
                } else {
                    out.append(.waiting(chat: chat, ids: [words.id]))
                }
            } else {
                out.append(.words(id: words.id, text: words.text))
            }
        }
        return out
    }

    /// Only the Mac saying there is no such chat frees its words to be read.
    /// A timeout or a Mac that is away says nothing about the chat.
    mutating func openFailed(_ chat: String, status: Int?) {
        guard status == 404 else { return }
        for i in held.indices where held[i].chat == chat {
            held[i].was = chat
            held[i].chat = nil
        }
    }

    /// A composer without these words, so discarding them leaves no copy.
    static func removing(_ words: String, from composer: String) -> String {
        let part = lines(words)
        guard let at = start(of: part, in: lines(composer)) else { return composer }
        var all = composer.split(separator: "\n", omittingEmptySubsequences: false)
        all.removeSubrange(at..<(at + part.count))
        return all.joined(separator: "\n")
    }

    mutating func discard(_ id: String) {
        held.removeAll { $0.id == id }
    }

    /// After a change of Mac a copy left in a composer would be sent to the new
    /// Mac's chat of that number. Each leaves only the composer of its own chat,
    /// the longest first, so a shorter one cannot break a longer match.
    mutating func clearComposers(showing current: String?, _ draft: inout String, _ others: inout [String: String]) {
        for words in (left ?? []).sorted(by: { $0.text.count > $1.text.count }) {
            guard let chat = words.chat else { continue }
            if chat == current {
                draft = Self.removing(words.text, from: draft)
            } else if let other = others[chat] {
                let rest = Self.removing(words.text, from: other)
                others[chat] = rest.isEmpty ? nil : rest
            }
        }
        left = nil
    }

    /// Another Mac numbers its chats the same way, so none of these are its.
    mutating func orphan() {
        for i in held.indices {
            if let chat = held[i].chat ?? held[i].was {
                left = (left ?? []) + [Words(id: held[i].id, text: held[i].text, chat: chat)]
            }
            held[i].chat = nil
            held[i].was = nil
        }
    }

    /// The phone moved to another Mac. The chat screen is told at once: the new
    /// pairing is already in use, and the rest of pairing can take a while.
    @MainActor static func leaveMac(_ defaults: UserDefaults = .standard) {
        macChanges += 1
        change(defaults) { $0.orphan() }
        NotificationCenter.default.post(name: .watchWordsKept, object: nil)
    }

    // Words are matched as whole lines, so "yes" is not found in "yesterday".
    private static func lines(_ text: String) -> [String] {
        text.split(separator: "\n", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespaces) }
    }

    private static func start(of part: [String], in whole: [String]) -> Int? {
        guard part.count <= whole.count else { return nil }
        return (0...(whole.count - part.count)).first { Array(whole[$0..<($0 + part.count)]) == part }
    }

    static func holds(_ composer: String, _ words: String) -> Bool {
        start(of: lines(words), in: lines(composer)) != nil
    }

    /// The owner changed the composer. Fixed words are kept as fixed; words
    /// deleted or written over do not come back.
    mutating func edited(from old: String, to new: String, chat: String?) {
        let before = Self.lines(old), after = Self.lines(new)
        let shorter = min(before.count, after.count)
        var head = 0
        while head < shorter, before[head] == after[head] { head += 1 }
        var tail = 0
        while tail < shorter - head, before[before.count - 1 - tail] == after[after.count - 1 - tail] { tail += 1 }
        held = held.compactMap { words in
            let part = Self.lines(words.text)
            guard chat != nil, words.chat == chat, let at = Self.start(of: part, in: before) else { return words }
            let end = at + part.count
            if end <= head || at >= before.count - tail { return words }
            let now: ArraySlice<String>
            if before.count == after.count {
                now = after[at..<end]
            } else if head >= at, before.count - tail <= end, end - (before.count - after.count) >= at {
                now = after[at..<(end - (before.count - after.count))]
            } else {
                // Joined to a neighbour: kept while the changed lines hold them.
                let joined = after[head..<(after.count - tail)]
                guard joined.joined(separator: "\n").contains(part.joined(separator: "\n")) else { return nil }
                now = joined
            }
            let text = now.joined(separator: "\n")
            return text.isEmpty ? nil : Words(id: words.id, text: text, chat: words.chat)
        }
    }

    mutating func sent(_ message: String, chat: String?) {
        held.removeAll { chat != nil && $0.chat == chat && Self.holds(message, $0.text) }
    }

    static func load(_ defaults: UserDefaults = .standard) -> WatchDraft {
        defaults.data(forKey: key).flatMap { try? JSONDecoder().decode(WatchDraft.self, from: $0) } ?? WatchDraft()
    }

    static func change(_ defaults: UserDefaults = .standard, _ apply: (inout WatchDraft) -> Void) {
        var draft = load(defaults)
        apply(&draft)
        defaults.set(try? JSONEncoder().encode(draft), forKey: key)
    }
}

/// Where the approval card rests in the chat. It goes by where things are now
/// and what was last done, never by catching one step of a settling layout:
/// SwiftUI reports sizes several times and may skip some.
struct CardPlacement: Equatable {
    enum Anchor: Equatable { case whole, firstLine }

    /// Heights this close are the same one: two passes of a layout differ in
    /// their last digits, and following that would never come to rest.
    static let same = 0.5

    private var actions: [BlockedAction] = []
    private var anchor: Anchor?
    private var card = 0.0
    private var room = 0.0

    /// What is above the card may have moved it with neither height changing (a
    /// new row, a turn starting or ending), so it is placed by fit again.
    mutating func contentMoved(actions: [BlockedAction], card: Double, room: Double) -> Anchor? {
        anchor = nil
        return next(actions: actions, card: card, room: room)
    }

    /// The move to make when only sizes may have changed, or nil to leave the chat where it is.
    mutating func next(actions: [BlockedAction], card: Double, room: Double) -> Anchor? {
        guard !actions.isEmpty else { self = CardPlacement(); return nil }
        guard card > 0, room > 0 else { return nil }
        let new = anchor == nil || actions != self.actions
        let lessRoom = room < self.room - Self.same, taller = card > self.card + Self.same
        let hides = lessRoom || taller
        self.actions = actions
        // A step too small to count is not remembered, so many of them add up.
        if new || lessRoom || room > self.room { self.room = room }
        if new || taller || card < self.card { self.card = card }
        // Once it is too tall it stays so until it really fits.
        let tooTall = card > (!new && anchor == .firstLine ? room : room + Self.same)
        if tooTall {
            // Once, at its first line; after that the owner is reading it.
            guard new || anchor == .whole else { return nil }
            anchor = .firstLine
            return anchor
        }
        anchor = .whole
        // More room hides nothing: a drag that puts the keyboard away is not fought.
        return new || hides ? .whole : nil
    }
}

/// Where words go when a message never left.
enum ComposerDraft {
    static func merged(_ text: String, into draft: String) -> String {
        draft.isEmpty || draft == text ? text : text + "\n" + draft
    }

    /// Into the composer of the chat they were written in, never another's.
    static func giveBack(_ text: String, to chat: String?, showing current: String?,
                         draft: inout String, others: inout [String: String]) {
        if let chat, chat != current {
            others[chat] = merged(text, into: others[chat] ?? "")
        } else {
            draft = merged(text, into: draft)
        }
    }
}
