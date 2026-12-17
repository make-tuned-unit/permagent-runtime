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
              let data = String(line.dropFirst(6)).data(using: .utf8),
              let tag = try? JSONDecoder().decode(Tag.self, from: data)
        else { return nil }
        return tag.chat_request_id
    }
}

struct ReplyEvent: Decodable {
    let type: String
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

    private var segmentBreakPending = false
    /// How many frames of tool activity have been seen. The stream reader
    /// compares this before and after `consume` to emit a `toolActivity`
    /// marker, so a note followed by a tool call and then silence is known to
    /// be a note.
    private(set) var toolActivityCount = 0

    mutating func consume(line: String) -> Outcome {
        guard line.hasPrefix("data: ") else { return .none }
        guard let data = String(line.dropFirst(6)).data(using: .utf8),
              let event = try? JSONDecoder().decode(ReplyEvent.self, from: data)
        else { return .none }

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

struct StoredMessage: Decodable {
    let role: String
    let content: [StoredContent]

    init(role: String, content: [StoredContent]) {
        self.role = role
        self.content = content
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
        var out = rows
        for i in out.indices where i < previous.count {
            let old = previous[i]
            guard old.kind == .prose, !old.released, old.role == out[i].role,
                  old.text == out[i].text, old.thinking == out[i].thinking else { break }
            out[i].id = old.id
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
    mutating func steps(for line: String) -> [ReplyStreamStep] {
        let before = toolActivityCount
        var out: [ReplyStreamStep] = []
        switch consume(line: line) {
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
}

enum TurnEvent {
    /// Another chat was opened or started: forget everything.
    case sessionSwitched(String?)
    /// The first send of a fresh app: the chat's id is resolved after the
    /// message is on screen. Only fills in a missing id.
    case sessionResolved(String)
    /// A chat opened with its stored rows, and whether the hub is running a
    /// turn in it — applied together, in one step.
    case opened(session: String, rows: [ChatBubble], hubRunning: Bool)
    case sent(String)
    case delta(ReplyDelta)
    case approvalAnswered
    case finished
    case failed(String)
    /// The hub refused the message because a turn is already running.
    case refused(String)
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
///    the stored transcript is fetched once and replaces the rows in one step.
///    One source of truth: nothing is reconciled, swapped or shown twice. If
///    the fetch fails, what was received is shown. An error notice stays
///    under the rows.
///  - After 20 s without a connection (counted only while the app is active)
///    the text received after the last tool call is shown, marked
///    incomplete, text only. It stays for the rest of that turn and anything
///    newer is held.
///  - Voice has its own transport and never reads this.
///  - Turns before the running one are never touched.
/// Time is passed in, so tests need no clock.
struct ChatTurnModel {
    static let outageLimit: TimeInterval = 20
    static let retryDelay: TimeInterval = 4
    static let probeInterval: TimeInterval = 15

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
        var lost = false
        var outageStart: Date?
        var outageAccrued: TimeInterval = 0
        var incomplete: ChatBubble?
    }

    private(set) var sessionId: String?
    private var stored: [ChatBubble] = []
    /// Notices that outlive the turn (an error, a busy refusal) until the
    /// next send or session switch.
    private var trailing: [ChatBubble] = []
    private var turn: Turn?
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

    /// Whether a (re)load should also ask the hub if a turn is running: only
    /// when the chat's last row is the owner's, or it changed a moment ago.
    static func shouldProbe(rows: [ChatBubble], lastChange: Date?, now: Date) -> Bool {
        if rows.last?.role == "user" { return true }
        if let lastChange, now.timeIntervalSince(lastChange) <= probeInterval { return true }
        return false
    }

    // The reducer

    @discardableResult
    mutating func apply(_ event: TurnEvent, session: String? = nil, now: Date = Date()) -> [TurnEffect] {
        // Events from another chat's stream or fetch are dropped.
        if let session, session != sessionId {
            if case .sessionSwitched = event {} else if case .opened = event {} else { return [] }
        }
        settleOutage(now)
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
            stored.append(ChatBubble(role: "user", text: text))
            turn = Turn(phase: .streaming)
            outageEpoch += 1
            return [.stopWatch]

        case .delta(let d):
            guard var t = turn, t.phase == .streaming else { return [] }
            t.acc.apply(d)
            if let approval = d.awaitingApproval {
                let key = approval.actionId ?? ""
                if key.isEmpty || !t.approvalIds.contains(key) {
                    if !key.isEmpty { t.approvalIds.insert(key) }
                    let note = t.acc.tail.trimmingCharacters(in: .whitespacesAndNewlines)
                    let ask = "I asked to use \(approval.toolName) — approve or deny below."
                    t.approvals.append(.notice(note.isEmpty ? ask : note + "\n\n" + ask))
                }
            }
            turn = t
            return []

        case .approvalAnswered:
            return []   // the notice stays until the turn ends

        case .finished:
            guard let t = turn, !isEnding(t) else { return [] }
            return end(failed: false)

        case .failed(let message):
            trailing.append(.notice("⚠️ " + message))
            guard let t = turn, !isEnding(t) else { return [] }
            return end(failed: true)

        case .refused(let message):
            if turn?.phase == .streaming, stored.last?.role == "user" { stored.removeLast() }
            trailing = [.notice("⚠️ " + message)]
            turn = Turn(phase: .watching)
            return [.watch]

        case .connectionLost:
            guard var t = turn, !isEnding(t) else { return [] }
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
            guard t.phase == .watching else { return [] }
            apply(.connectionRestored, now: now)
            return running ? [] : end(failed: false)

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
                var next = ChatTranscript.adoptIdentities(rows, from: stored)
                if !failed, next.last?.role == "user" { next.append(.notice("Done — check your desktop.")) }
                stored = next
                turn = nil
                outageEpoch += 1
                return [.stopWatch]
            }

        case .transcriptFailed(let token):
            guard token == fetchSeq, let t = turn, case .ending(let failed) = t.phase else { return [] }
            // The stored copy could not be read: show what was received.
            let received = failed ? t.acc.tail : t.acc.text
            let text = received.trimmingCharacters(in: .whitespacesAndNewlines)
            if !text.isEmpty {
                stored.append(ChatBubble(role: "assistant", text: text, thinking: t.acc.thinking))
            } else if !failed {
                stored.append(.notice("Done — check your desktop."))
            }
            turn = nil
            outageEpoch += 1
            return [.stopWatch]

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

    private mutating func load(_ rows: [ChatBubble], hubRunning: Bool) {
        let adopted = ChatTranscript.adoptIdentities(rows, from: stored)
        if hubRunning {
            if turn == nil { turn = Turn(phase: .watching) }
            stored = ChatTurnModel.cut(adopted, keeping: stored)
        } else {
            turn = nil
            stored = adopted
            outageEpoch += 1
        }
    }
}
