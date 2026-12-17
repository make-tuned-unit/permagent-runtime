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
    /// What a bubble is, for the hold rule (see `TurnHold`): `prose` is the
    /// model's writing; `notice` is something the owner must see at once (an
    /// approval request, an error, "still working on your last message").
    enum Kind: Equatable { case prose, notice }

    let id = UUID()
    let role: String   // "user" | "assistant"
    var text: String
    var thinking: String = ""
    var kind: Kind = .prose
    /// The text written after the last tool call of this bubble's turn: the
    /// only part that may be the answer while the turn is unfinished. nil =
    /// not tracked (the whole text is the tail).
    var tail: String?
    /// The turn ended without finishing (error, Stop, a lost connection):
    /// only `tail` is shown, as the desktop does.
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
    ///
    /// The last assistant bubble of the final turn also carries `tail`: the
    /// text after the turn's last tool block, which is all a still-running
    /// turn may show once it is released (see `TurnHold`).
    static func bubbles(from conversation: [StoredMessage]) -> [ChatBubble] {
        var out: [ChatBubble] = []
        // The final turn starts at the last user message that carries text
        // (tool results also ride user-role messages).
        let turnStart = conversation.lastIndex { m in
            m.role == "user" && m.content.contains { ($0.text ?? "").isEmpty == false }
        }
        var turnTail: [String] = []
        var lastAssistant: Int?
        for (i, m) in conversation.enumerated() {
            let inTurn = turnStart.map { i > $0 } ?? false
            if inTurn {
                for block in m.content {
                    if block.type == "toolRequest" || block.type == "toolResponse"
                        || block.type == "toolConfirmationRequest" {
                        turnTail = []
                    } else if let t = block.text, !t.isEmpty {
                        turnTail.append(t)
                    }
                }
            }
            guard m.role == "user" || m.role == "assistant" else { continue }
            let text = m.content.compactMap(\.text)
                .filter { !$0.isEmpty }
                .joined(separator: "\n\n")
            let thinking = m.content.compactMap(\.thinking)
                .filter { !$0.isEmpty }
                .joined(separator: "\n\n")
            guard !text.isEmpty || !thinking.isEmpty else { continue }
            out.append(ChatBubble(role: m.role, text: text, thinking: thinking))
            if inTurn && m.role == "assistant" { lastAssistant = out.count - 1 }
        }
        if let k = lastAssistant {
            for j in out.indices where j > (out.lastIndex { $0.role == "user" } ?? -1) && out[j].role == "assistant" {
                out[j].tail = ""
            }
            out[k].tail = turnTail.joined(separator: "\n\n")
        }
        return out
    }

    /// The stored transcript over what the screen already shows, for the
    /// least visible change. Equal leading rows keep their identity; and when
    /// the rows left over say the same thing — the live bubble of a finished
    /// turn against the stored copy of its segments — the screen keeps what
    /// it has, so nothing is swapped, flickers or shows twice. nil = no change.
    static func reconcile(shown: [ChatBubble], stored: [ChatBubble]) -> [ChatBubble]? {
        let prefix = zip(shown, stored).prefix { old, new in
            old.role == new.role && old.text == new.text && old.thinking == new.thinking
                && old.kind == .prose && !old.released
        }.count
        if prefix == shown.count && prefix == stored.count { return nil }
        let oldRest = Array(shown[prefix...])
        let newRest = Array(stored[prefix...])
        if !oldRest.isEmpty, !newRest.isEmpty,
           oldRest.allSatisfy({ $0.role == "assistant" }), newRest.allSatisfy({ $0.role == "assistant" }) {
            func joined(_ rows: [ChatBubble]) -> String {
                rows.map(\.text).joined(separator: "\n\n").trimmingCharacters(in: .whitespacesAndNewlines)
            }
            let live = joined(oldRest), saved = joined(newRest)
            if live == saved { return nil }
            // A released turn shows only its tail; the stored copy still ends with it.
            if oldRest.allSatisfy(\.released), let t = oldRest.last?.tail,
               !t.isEmpty, saved.hasSuffix(t.trimmingCharacters(in: .whitespacesAndNewlines)) {
                return nil
            }
        }
        return Array(shown[..<prefix]) + newRest
    }
}

// ── The one rule for what a running turn may show ────────────────────────────

/// While a reply is running the client cannot know that streamed text is the
/// answer: "The scanner isn't running, so I'm starting it now" followed by a
/// tool call was a note. Showing it, then losing it into the steps, made words
/// appear and vanish. So while a turn runs NO prose and NO reasoning is shown,
/// anywhere (chat, Watch relay). Everything is still received and kept; only
/// what is displayed changes. Same rule as the desktop's `chatHold.ts`.
///
///  - Notices (approval requests, errors, busy messages) pass at once.
///  - Finish: the identity — the whole answer appears in one piece.
///  - Error, Stop, or a connection lost for `outageLimit`: the text written
///    after the last tool call appears (`released`/`tail`); earlier notes stay
///    hidden. A shorter drop shows nothing.
///  - Voice never reads this: it has its own transport and is untouched.
///  - Turns before the last user message are never touched.
enum TurnHold {
    /// How long a lost connection may last before the tail is released.
    static let outageLimit: TimeInterval = 20

    enum Mode: Equatable {
        /// Show no prose from the running turn.
        case hold
        /// The outage outlasted the limit: show the text after the last tool call.
        case tail
        /// Nothing running (or finished): show everything.
        case whole
    }

    static func mode(turnRunning: Bool, lostSince: Date?, now: Date) -> Mode {
        guard turnRunning else { return .whole }
        if let lostSince, now.timeIntervalSince(lostSince) >= outageLimit { return .tail }
        return .hold
    }

    /// Seconds until a connection lost at `lostSince` releases the tail.
    static func releaseDelay(lostSince: Date, now: Date) -> TimeInterval {
        max(0, outageLimit - now.timeIntervalSince(lostSince))
    }

    /// The bubbles a screen may draw. `showWorking` keeps one empty assistant
    /// bubble (drawn as the working dots) in place of withheld prose.
    static func project(_ bubbles: [ChatBubble], mode: Mode, showWorking: Bool = false) -> [ChatBubble] {
        let turnStart = (bubbles.lastIndex { $0.role == "user" } ?? -1) + 1
        var out: [ChatBubble] = []
        var placeholderDone = false
        for (i, b) in bubbles.enumerated() {
            guard i >= turnStart, b.role == "assistant", b.kind == .prose else { out.append(b); continue }
            switch mode {
            case .hold:
                if showWorking && !placeholderDone {
                    placeholderDone = true
                    var w = b
                    w.text = ""
                    w.thinking = ""
                    out.append(w)
                }
            case .tail:
                var t = b
                t.text = b.tail ?? b.text
                if t.text.isEmpty && t.thinking.isEmpty { continue }
                out.append(t)
            case .whole:
                if b.released {
                    var t = b
                    t.text = b.tail ?? b.text
                    if t.text.isEmpty && t.thinking.isEmpty { continue }
                    out.append(t)
                } else {
                    out.append(b)
                }
            }
        }
        return out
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
