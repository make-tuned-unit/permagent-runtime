// Regression tests for the chat stream + transcript logic (ChatStream.swift).
//
// These pin the behaviors that shipped broken once and must stay fixed:
//   1. Segment spacing — tool activity between text segments produces a
//      paragraph break, never "…harness works.Let me dig deeper…".
//   2. The per-channel break — a boundary announced by a thinking-only delta
//      still separates the NEXT text from the previous text.
//   3. Restored history joins stored segments with the same paragraph break.
//   4. Locking the phone mid-stream classifies as "stopped watching", never
//      as a failed reply.
//
// The target compiles ChatStream.swift directly (no app dependency) — keep
// everything under test Foundation-only.

import XCTest

final class ReplyStreamParserTests: XCTestCase {
    private func frame(_ json: String) -> String { "data: \(json)" }

    private func assistantText(_ text: String) -> String {
        frame(#"{"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"\#(text)"}]}}"#)
    }

    private func assistantThinking(_ thinking: String) -> String {
        frame(#"{"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"thinking","thinking":"\#(thinking)"}]}}"#)
    }

    private func assistantToolRequest() -> String {
        frame(#"{"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"toolRequest","id":"t1"}]}}"#)
    }

    private func userToolResponse() -> String {
        frame(#"{"type":"Message","message":{"role":"user","created":0,"content":[{"type":"toolResponse","id":"t1"}]}}"#)
    }

    private func delta(_ outcome: ReplyStreamParser.Outcome) -> ReplyDelta? {
        if case .delta(let d) = outcome { return d }
        return nil
    }

    func testDeltasWithinOneSegmentCarryNoBreak() {
        var p = ReplyStreamParser()
        XCTAssertEqual(delta(p.consume(line: assistantText("I need")))?.segmentBreak, false)
        XCTAssertEqual(delta(p.consume(line: assistantText(" to see")))?.segmentBreak, false)
    }

    func testToolRequestArmsABreakForTheNextText() {
        var p = ReplyStreamParser()
        _ = p.consume(line: assistantText("compare it to how the harness works."))
        XCTAssertEqual(p.consume(line: assistantToolRequest()), .none)
        let next = delta(p.consume(line: assistantText("Let me dig deeper")))
        XCTAssertEqual(next?.segmentBreak, true, "the first text after tool activity owes the reader a paragraph")
        // …and the break is consumed, not sticky.
        XCTAssertEqual(delta(p.consume(line: assistantText(" into Prime")))?.segmentBreak, false)
    }

    func testUserRoleToolResponseAlsoArmsABreak() {
        var p = ReplyStreamParser()
        _ = p.consume(line: assistantText("first segment"))
        XCTAssertEqual(p.consume(line: userToolResponse()), .none)
        XCTAssertEqual(delta(p.consume(line: assistantText("second segment")))?.segmentBreak, true)
    }

    func testMixedFrameYieldsTextThenArmsBreak() {
        // One frame carrying trailing text AND a tool request: the text belongs
        // to the CURRENT segment; the break applies only after.
        var p = ReplyStreamParser()
        let mixed = frame(#"{"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"done."},{"type":"toolRequest","id":"t1"}]}}"#)
        XCTAssertEqual(delta(p.consume(line: mixed))?.segmentBreak, false)
        XCTAssertEqual(delta(p.consume(line: assistantText("Next.")))?.segmentBreak, true)
    }

    func testActionRequiredMapsToAwaitingApproval() {
        var p = ReplyStreamParser()
        let action = frame(#"{"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"actionRequired","id":"a1","toolName":"shell"}]}}"#)
        let d = delta(p.consume(line: action))
        XCTAssertEqual(d?.awaitingApproval?.toolName, "shell")
        XCTAssertEqual(d?.awaitingApproval?.actionId, "a1")
    }

    func testTerminalFrames() {
        var p = ReplyStreamParser()
        XCTAssertEqual(p.consume(line: frame(#"{"type":"Finish","reason":"stop"}"#)), .finish)
        XCTAssertEqual(
            p.consume(line: frame(#"{"type":"Error","error":"boom"}"#)),
            .error("boom")
        )
    }

    func testJunkAndNonDataLinesAreIgnored() {
        var p = ReplyStreamParser()
        XCTAssertEqual(p.consume(line: ""), .none)
        XCTAssertEqual(p.consume(line: "event: message"), .none)
        XCTAssertEqual(p.consume(line: "data: not json"), .none)
        XCTAssertEqual(p.consume(line: frame(#"{"type":"Ping"}"#)), .none)
    }
}

/// 2026-11-06 (F7): replies now stream from the session bus, which carries
/// every turn's frames (and replays earlier ones). Only this turn's tagged
/// frames may reach the parser.
final class SessionFrameTests: XCTestCase {
    func testOnlyTaggedFramesCarryARequestId() {
        XCTAssertEqual(
            SessionFrame.chatRequestId(of: #"data: {"type":"Finish","reason":"stop","chat_request_id":"r1"}"#),
            "r1"
        )
        XCTAssertNil(SessionFrame.chatRequestId(of: #"data: {"type":"ActiveRequests","request_ids":["r1"]}"#))
        XCTAssertNil(SessionFrame.chatRequestId(of: ": ping 3"))
        XCTAssertNil(SessionFrame.chatRequestId(of: "id: 7"))
        XCTAssertNil(SessionFrame.chatRequestId(of: "data: not json"))
    }

    func testRequestBodyMatchesTheDaemonsSessionReplyShape() throws {
        let msg = ReplyMessage(
            role: "user", created: 0,
            content: [ReplyContent(type: "text", text: "hi")],
            metadata: ReplyMeta(userVisible: true, agentVisible: true)
        )
        let data = try JSONEncoder().encode(SessionReplyRequest(request_id: "r1", user_message: msg))
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(json["request_id"] as? String, "r1")
        XCTAssertNotNil(json["user_message"])
        XCTAssertNil(json["session_id"], "the session is in the path, not the body")
        XCTAssertEqual(json["origin"] as? String, "typed", "the hub counts a missing origin as composed")
    }
}

final class AssistantAccumulatorTests: XCTestCase {
    private func d(text: String = "", thinking: String = "", brk: Bool = false) -> ReplyDelta {
        ReplyDelta(text: text, thinking: thinking, awaitingApproval: nil, segmentBreak: brk)
    }

    func testSegmentsJoinWithAParagraphNeverGlued() {
        var acc = AssistantAccumulator()
        acc.apply(d(text: "compare it to how the harness works."))
        acc.apply(d(text: "Let me dig deeper", brk: true))
        XCTAssertEqual(acc.text, "compare it to how the harness works.\n\nLet me dig deeper")
    }

    func testNoLeadingBreakOnTheFirstText() {
        var acc = AssistantAccumulator()
        acc.apply(d(text: "hello", brk: true))
        XCTAssertEqual(acc.text, "hello")
    }

    func testBreakSurvivesAThinkingOnlyDelta() {
        // The regression this type exists for: text → tool → thinking → text
        // must still break the two texts apart, even though the thinking delta
        // consumed the flag first.
        var acc = AssistantAccumulator()
        acc.apply(d(text: "first segment."))
        acc.apply(d(thinking: "let me check something", brk: true))
        acc.apply(d(text: "Second segment."))
        XCTAssertEqual(acc.text, "first segment.\n\nSecond segment.")
        XCTAssertEqual(acc.thinking, "let me check something")
    }

    func testThinkingChannelBreaksIndependently() {
        var acc = AssistantAccumulator()
        acc.apply(d(thinking: "step one"))
        acc.apply(d(thinking: "step two", brk: true))
        XCTAssertEqual(acc.thinking, "step one\n\nstep two")
    }

    func testPlainDeltasStillConcatenateExactly() {
        // Token-level deltas within a segment must never gain separators.
        var acc = AssistantAccumulator()
        acc.apply(d(text: "I need"))
        acc.apply(d(text: " to see"))
        acc.apply(d(text: " what you're looking at."))
        XCTAssertEqual(acc.text, "I need to see what you're looking at.")
    }

    func testResetClearsEverything() {
        var acc = AssistantAccumulator()
        acc.apply(d(text: "notice", brk: true))
        acc.reset()
        acc.apply(d(text: "fresh"))
        XCTAssertEqual(acc.text, "fresh")
        XCTAssertEqual(acc.thinking, "")
    }
}

final class ChatTranscriptTests: XCTestCase {
    func testStoredSegmentsJoinWithParagraphBreaks() {
        let bubbles = ChatTranscript.bubbles(from: [
            StoredMessage(role: "assistant", content: [
                StoredContent(type: "text", text: "harness works."),
                StoredContent(type: "toolRequest"),
                StoredContent(type: "text", text: "Let me dig deeper"),
            ]),
        ])
        XCTAssertEqual(bubbles.count, 1)
        XCTAssertEqual(bubbles[0].text, "harness works.\n\nLet me dig deeper")
    }

    func testToolAndSystemRolesAreDropped() {
        let bubbles = ChatTranscript.bubbles(from: [
            StoredMessage(role: "user", content: [StoredContent(type: "text", text: "hi")]),
            StoredMessage(role: "tool", content: [StoredContent(type: "text", text: "raw tool output")]),
            StoredMessage(role: "assistant", content: [StoredContent(type: "text", text: "hello")]),
        ])
        XCTAssertEqual(bubbles.map(\.role), ["user", "assistant"])
    }

    func testContentlessMessagesAreDropped() {
        let bubbles = ChatTranscript.bubbles(from: [
            StoredMessage(role: "assistant", content: [StoredContent(type: "toolRequest")]),
            StoredMessage(role: "assistant", content: [StoredContent(type: "text", text: "")]),
        ])
        XCTAssertTrue(bubbles.isEmpty)
    }

    func testThinkingBlocksJoinLikeTextBlocks() {
        let bubbles = ChatTranscript.bubbles(from: [
            StoredMessage(role: "assistant", content: [
                StoredContent(type: "thinking", thinking: "first"),
                StoredContent(type: "thinking", thinking: "second"),
            ]),
        ])
        XCTAssertEqual(bubbles.count, 1)
        XCTAssertEqual(bubbles[0].thinking, "first\n\nsecond")
    }
}

final class ChatConnectionTests: XCTestCase {
    func testLockScreenTeardownErrorsAreStoppedWatchingNotFailure() {
        // Every way iOS actually severs the socket when the phone locks or the
        // app backgrounds. A new teardown mode regressing to a scary error is
        // exactly what this list guards against.
        let losses: [URLError.Code] = [
            .networkConnectionLost, .notConnectedToInternet, .timedOut, .cancelled,
            .backgroundSessionWasDisconnected, .dataNotAllowed, .internationalRoamingOff,
            .callIsActive,
        ]
        for code in losses {
            XCTAssertTrue(ChatConnection.isLoss(URLError(code)), "\(code) must route to catch-up")
        }
    }

    func testHubSideFailuresAreRealErrors() {
        // These mean the hub was never reached or answered wrongly — the user
        // must see them, not a silent catch-up that swallows their message.
        let failures: [URLError.Code] = [
            .cannotFindHost, .dnsLookupFailed, .cannotConnectToHost, .badServerResponse,
        ]
        for code in failures {
            XCTAssertFalse(ChatConnection.isLoss(URLError(code)), "\(code) must surface")
        }
        struct Other: Error {}
        XCTAssertFalse(ChatConnection.isLoss(Other()))
    }

    // 2026-11-06 (F7 repair): a follow-up sent while the hub still runs the
    // last turn is refused with 400; say so instead of "HTTP 400".
    func testBusySessionReplyReadsAsStillWorking() {
        let body = Data(#"{"message":"Session already has an active request. Cancel it first."}"#.utf8)
        XCTAssertEqual(ChatConnection.replyRefusal(status: 400, body: body), ChatConnection.busyMessage)
    }

    func testOtherRefusalsKeepTheHubsReason() {
        let body = Data(#"{"message":"One or more attachments do not belong to session s1"}"#.utf8)
        XCTAssertEqual(
            ChatConnection.replyRefusal(status: 400, body: body),
            "The hub refused the message: One or more attachments do not belong to session s1"
        )
        XCTAssertNil(ChatConnection.replyRefusal(status: 400, body: Data("nope".utf8)))
        XCTAssertNil(ChatConnection.replyRefusal(status: 500, body: body))
        XCTAssertNil(ChatConnection.replyRefusal(status: 200, body: Data()))
    }
}

final class ChatGreetingTests: XCTestCase {
    func testGreetingBuckets() {
        XCTAssertEqual(ChatGreeting.forHour(5), "Morning thoughts?")
        XCTAssertEqual(ChatGreeting.forHour(11), "Morning thoughts?")
        XCTAssertEqual(ChatGreeting.forHour(12), "What's on deck?")
        XCTAssertEqual(ChatGreeting.forHour(16), "What's on deck?")
        XCTAssertEqual(ChatGreeting.forHour(17), "Evening plans?")
        XCTAssertEqual(ChatGreeting.forHour(21), "Evening plans?")
        XCTAssertEqual(ChatGreeting.forHour(22), "Moonlit chat?")
        XCTAssertEqual(ChatGreeting.forHour(0), "Moonlit chat?")
        XCTAssertEqual(ChatGreeting.forHour(4), "Moonlit chat?")
    }
}

private struct Down: Error {}
private struct RouteGone: Error {}

/// Records the calls a stubbed hub receives.
private final class StubHub: @unchecked Sendable {
    private(set) var selected: [String] = []
    private(set) var created = 0
    var current: String? = "c1"
    var selectFails = false
    var routeMissing = false

    func transport() -> CurrentChatTransport {
        CurrentChatTransport(
            fetchCurrent: { [self] in
                if routeMissing { throw RouteGone() }
                guard let current else { throw Down() }
                return current
            },
            startNew: { [self] in
                                created += 1; current = "new\(created)"
                return current!
            },
            select: { [self] id in
                                if selectFails { throw Down() }
                selected.append(id); current = id
            },
            legacyCreate: { "legacy" },
            routeMissing: { $0 is RouteGone })
    }
}

final class CurrentChatTests: XCTestCase {
    private func defaults() -> UserDefaults { UserDefaults(suiteName: "current-chat-\(UUID().uuidString)")! }

    // (a) text, voice and the watch relay all resolve through one function.
    func testResolveReturnsTheHubsCurrentAndCachesIt() async throws {
        let d = defaults(); let hub = StubHub()
        let a = try await CurrentChat.resolve(hub.transport(), defaults: d, key: "k")
        let b = try await CurrentChat.resolve(hub.transport(), defaults: d, key: "k")
        XCTAssertEqual([a, b], ["c1", "c1"])
        XCTAssertEqual(d.string(forKey: "k"), "c1")
        hub.current = "c2" // another surface moved it: the very next call follows
        let c = try await CurrentChat.resolve(hub.transport(), defaults: d, key: "k")
        XCTAssertEqual(c, "c2")
    }

    // (g) failure with cache returns the cache; without cache it throws.
    func testHubDownReturnsCacheOtherwiseThrowsAndNeverMints() async throws {
        let hub = StubHub(); hub.current = nil
        let cached = defaults(); cached.set("c9", forKey: "k")
        let id = try await CurrentChat.resolve(hub.transport(), defaults: cached, key: "k")
        XCTAssertEqual(id, "c9")
        do {
            _ = try await CurrentChat.resolve(hub.transport(), defaults: defaults(), key: "k")
            XCTFail("should throw")
        } catch is Down {}
        XCTAssertEqual(hub.created, 0)
    }

    func testHubWithoutTheRouteFallsBackToTheLegacySession() async throws {
        let hub = StubHub(); hub.routeMissing = true
        let d = defaults()
        let id = try await CurrentChat.resolve(hub.transport(), defaults: d, key: "k")
        XCTAssertEqual(id, "legacy")
        XCTAssertEqual(d.string(forKey: "k"), "legacy")
    }

    // (e) startNew caches and returns the new id.
    func testStartNewCachesAndReturnsTheNewId() async throws {
        let hub = StubHub(); let d = defaults()
        let id = try await CurrentChat.startNew(hub.transport(), defaults: d, key: "k")
        XCTAssertEqual(id, "new1")
        XCTAssertEqual(d.string(forKey: "k"), "new1")
        XCTAssertEqual(hub.current, "new1")
    }

    // (f) browsing never POSTs (nothing here calls select); sending does, and a refusal is ignored.
    func testMakeCurrentPostsOnceAndIgnoresRefusal() async {
        let hub = StubHub(); let d = defaults()
        let ok = await CurrentChat.makeCurrent("c5", hub.transport(), defaults: d, key: "k")
        XCTAssertTrue(ok)
        XCTAssertEqual(hub.selected, ["c5"])
        XCTAssertEqual(d.string(forKey: "k"), "c5")
        hub.selectFails = true
        let refused = await CurrentChat.makeCurrent("coding", hub.transport(), defaults: d, key: "k")
        XCTAssertFalse(refused)
        XCTAssertEqual(d.string(forKey: "k"), "c5", "a refused selection leaves the cache alone")
    }

    // (b) a desktop frame switches; no makeCurrent is involved in following.
    func testFrameFromAnotherSurfaceSwitches() {
        var f = CurrentChatFollow()
        XCTAssertEqual(f.receive(sessionId: "c2", origin: "desktop", applied: "c1", busy: false), "c2")
        XCTAssertNil(f.pending)
    }

    // (c) our own echo is ignored, and so is the id already applied.
    func testOwnOriginAndAlreadyAppliedAreIgnored() {
        var f = CurrentChatFollow()
        XCTAssertNil(f.receive(sessionId: "c2", origin: "ios", applied: "c1", busy: false))
        XCTAssertNil(f.receive(sessionId: "c1", origin: "desktop", applied: "c1", busy: false))
        XCTAssertNil(f.pending)
    }

    // (d) mid-reply: parked, released when the turn ends; the latest frame wins.
    func testBusyDefersUntilReleased() {
        var f = CurrentChatFollow()
        XCTAssertNil(f.receive(sessionId: "c2", origin: "desktop", applied: "c1", busy: true))
        XCTAssertNil(f.receive(sessionId: "c3", origin: "world", applied: "c1", busy: true))
        XCTAssertEqual(f.pending, "c3")
        XCTAssertNil(f.released(applied: "c1", busy: true), "another source still busy")
        XCTAssertEqual(f.released(applied: "c1", busy: false), "c3")
        XCTAssertNil(f.pending)
        XCTAssertNil(f.released(applied: "c3", busy: false))
    }

    // Foreground catch-up applies the same rules.
    func testReconcileSwitchesOrDefersLikeAFrame() {
        var f = CurrentChatFollow()
        XCTAssertEqual(f.reconcile(hubCurrent: "c2", applied: "c1", busy: false), "c2")
        XCTAssertNil(f.reconcile(hubCurrent: "c4", applied: "c2", busy: true))
        XCTAssertEqual(f.pending, "c4")
        XCTAssertNil(f.reconcile(hubCurrent: "c2", applied: "c2", busy: true), "hub back on applied clears the park")
        XCTAssertNil(f.pending)
    }
}

// ── The chat screen's turn: no prose from a running turn until it is ready ──
//
// The owner: "I don't want any streamed writing until he is fully ready to
// respond to me." These drive ChatTurnModel with real event sequences.

final class ChatTurnModelTests: XCTestCase {
    private let t0 = Date(timeIntervalSince1970: 1_000)
    private func at(_ s: TimeInterval) -> Date { t0.addingTimeInterval(s) }

    private func text(_ t: String, brk: Bool = false) -> TurnEvent {
        .delta(ReplyDelta(text: t, thinking: "", awaitingApproval: nil, segmentBreak: brk))
    }
    private func thinking(_ t: String) -> TurnEvent {
        .delta(ReplyDelta(text: "", thinking: t, awaitingApproval: nil))
    }
    private var tool: TurnEvent {
        .delta(ReplyDelta(text: "", thinking: "", awaitingApproval: nil, segmentBreak: false, toolActivity: true))
    }
    private func approval(_ name: String = "shell", id: String = "a1") -> TurnEvent {
        .delta(ReplyDelta(text: "", thinking: "", awaitingApproval: AwaitingApproval(toolName: name, actionId: id)))
    }
    private func row(_ role: String, _ t: String, thinking: String = "") -> ChatBubble {
        ChatBubble(role: role, text: t, thinking: thinking)
    }

    /// An open chat "s1" with stored rows, nothing running.
    private func opened(_ rows: [ChatBubble] = [], running: Bool = false) -> ChatTurnModel {
        var m = ChatTurnModel()
        m.apply(.opened(session: "s1", rows: rows, hubRunning: running), now: t0)
        return m
    }

    /// A send in flight on chat "s1".
    private func sent(_ prior: [ChatBubble] = []) -> ChatTurnModel {
        var m = opened(prior)
        m.apply(.sent("hi"), session: "s1", now: t0)
        return m
    }

    private func texts(_ m: ChatTurnModel) -> [String] { m.rows().map(\.text) }

    /// The token of the fetch an event asked for; a test failure (never a
    /// crash) when there is none.
    private func token(_ fx: [TurnEffect], file: StaticString = #filePath, line: UInt = #line) -> Int {
        for e in fx { if case .fetch(let t, _) = e { return t } }
        XCTFail("no fetch effect", file: file, line: line)
        return -1
    }

    // The rule

    func testNoteThenToolThenAnswerShowsNoProseWhileRunning() {
        var m = sent()
        m.apply(text("The scanner isn't running, so I'm starting it now."), now: t0)
        XCTAssertEqual(texts(m), ["hi"])
        m.apply(tool, now: t0)
        m.apply(text("It found 3 cameras.", brk: true), now: t0)
        XCTAssertEqual(texts(m), ["hi"], "text after the last tool call may be the answer: still held")
        XCTAssertTrue(m.isWorking)
    }

    func testAnswerWithNoToolsIsHeldUntilTheTurnEnds() {
        var m = sent()
        m.apply(text("Four."), now: t0)
        m.apply(text(" Because 2+2."), now: t0)
        XCTAssertEqual(texts(m), ["hi"])
        let fx = m.apply(.finished, now: t0)
        XCTAssertEqual(texts(m), ["hi"], "still held until the stored copy has arrived")
        XCTAssertTrue(fx.contains { if case .fetch = $0 { return true } else { return false } })
    }

    func testReasoningIsNeverShownWhileRunning() {
        var m = sent()
        m.apply(thinking("Let me think about the scanner."), now: t0)
        XCTAssertEqual(m.rows().map(\.thinking), [""])
    }

    func testFinishFetchesOnceAndShowsTheStoredCopyInOneStep() {
        var m = sent()
        m.apply(text("Starting."), now: t0)
        m.apply(tool, now: t0)
        m.apply(text("Done.", brk: true), now: t0)
        let fx = m.apply(.finished, now: t0)
        XCTAssertEqual(fx.filter { if case .fetch = $0 { return true } else { return false } }.count, 1)
        let tok = token(fx)
        m.apply(.transcriptLoaded(token: tok, rows: [row("user", "hi"), row("assistant", "Starting."), row("assistant", "Done.")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Starting.", "Done."])
        XCTAssertFalse(m.isWorking)
    }

    func testErrorShowsOnlyTheStoredCopyAndTheErrorNotice() {
        var m = sent()
        m.apply(text("Half", brk: true), now: t0)
        let fx = m.apply(.failed("boom"), now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "⚠️ boom"], "the phone keeps no copy of text the hub never stored")
    }

    func testAReleasedTailLastsOnlyUntilTheStoredCopyLoads() {
        var m = sent()
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(25))
        XCTAssertEqual(texts(m), ["hi", "Partial"])
        m.apply(.connectionRestored, now: at(26))
        let fx = m.apply(.failed("boom"), now: at(27))
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi")], hubRunning: false), now: at(27))
        XCTAssertEqual(texts(m), ["hi", "⚠️ boom"], "a released tail lasts only until the stored copy loads")
    }

    func testAFinishedAnswerAlreadyStoredIsNotShownTwice() {
        var m = sent()
        m.apply(text("Note."), now: t0)
        m.apply(tool, now: t0)
        m.apply(text("The answer.", brk: true), now: t0)
        let fx = m.apply(.finished, now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Note."), row("assistant", "The answer.")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Note.", "The answer."])
    }

    func testFinishWithNothingStoredSaysDone() {
        var m = sent()
        let fx = m.apply(.finished, now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Done — check your desktop."])
    }

    func testFailedFetchAfterFinishSaysSoAndShowsNoTurnText() {
        var m = sent()
        m.apply(text("Note."), now: t0)
        m.apply(tool, now: t0)
        m.apply(text("Answer.", brk: true), now: t0)
        let fx = m.apply(.finished, now: t0)
        m.apply(.transcriptFailed(token: token(fx)), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Couldn't load the reply — pull down to refresh."])
        XCTAssertFalse(m.isRunning)
    }

    func testFailedFetchAfterErrorShowsJustTheErrorNotice() {
        var m = sent()
        m.apply(text("Note."), now: t0)
        m.apply(tool, now: t0)
        m.apply(text("Half an answer", brk: true), now: t0)
        let fx = m.apply(.failed("boom"), now: t0)
        m.apply(.transcriptFailed(token: token(fx)), now: t0)
        XCTAssertEqual(texts(m), ["hi", "⚠️ boom"])
    }

    // Approvals and notices

    func testApprovalNoticeCarriesTheNoteWrittenJustBefore() {  // B1
        var m = sent()
        m.apply(text("I'll clear the old logs."), now: t0)
        m.apply(approval(), now: t0)
        XCTAssertEqual(texts(m), ["hi", "I'll clear the old logs.\n\nI asked to use shell — approve or deny below."])
    }

    func testApprovalNoticeIsNotOverwrittenByTheToolMarkerOrLaterText() {  // B1
        var m = sent()
        m.apply(text("I'll clear the old logs."), now: t0)
        m.apply(approval(), now: t0)
        let notice = texts(m)[1]
        m.apply(tool, now: t0)
        XCTAssertEqual(texts(m)[1], notice, "the marker must not write over the notice")
        m.apply(.approvalAnswered(decisionId: "a1"), now: t0)
        m.apply(text("Cleared 4 files.", brk: true), now: t0)
        XCTAssertEqual(texts(m).count, 2, "the notice stays, the new text is held")
        XCTAssertFalse(texts(m)[1].contains("approve or deny"), "it stops asking once answered")
        XCTAssertTrue(texts(m)[1].hasPrefix("I'll clear the old logs."))
        _ = notice
        let ids = m.rows().map(\.id)
        m.apply(tool, now: t0)
        XCTAssertEqual(m.rows().map(\.id), ids, "same row, no redraw")
    }

    func testApprovalGoesWhenTheTurnEndsAndStoredRowsTakeOver() {
        var m = sent()
        // The hub's real order: the note, the tool request, then the approval.
        m.apply(text("Note."), now: t0)
        m.apply(tool, now: t0)
        m.apply(approval(), now: t0)
        let fx = m.apply(.finished, now: t0)
        XCTAssertEqual(m.rows().count, 2, "still on screen until the stored copy lands")
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Note."), row("assistant", "All done")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Note.", "All done"])
    }

    func testBusyRefusalIsANoticeAndTheTurnKeepsRunning() {
        var m = sent()
        let fx = m.apply(.refused("Still working on your last message."), now: t0)
        XCTAssertEqual(texts(m), ["⚠️ Still working on your last message."], "the unsent message is taken back")
        XCTAssertTrue(m.isRunning)
        XCTAssertTrue(fx.contains(.watch))
    }

    func testErrorNoticeSurvivesTheTranscriptLoadAndLaterRefreshes() {  // B2
        var m = sent()
        m.apply(text("Working."), now: t0)
        let fx = m.apply(.failed("The hub errored"), now: t0)
        XCTAssertEqual(texts(m), ["hi", "⚠️ The hub errored"], "shown at once")
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Working.")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Working.", "⚠️ The hub errored"])
        let fx2 = m.apply(.refreshRequested, now: t0)
        m.apply(.transcriptLoaded(token: token(fx2), rows: [row("user", "hi"), row("assistant", "Working.")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m).last, "⚠️ The hub errored")
    }

    func testNextSendClearsOldNotices() {
        var m = sent()
        m.apply(.failed("boom"), now: t0)
        m.apply(.sent("again"), now: t0)
        XCTAssertFalse(texts(m).contains("⚠️ boom"))
    }

    // Outage

    func testBriefDropShowsNothing() {
        var m = sent()
        m.apply(text("Note."), now: t0)
        m.apply(tool, now: t0)
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: at(1))
        m.apply(.tick, now: at(15))
        m.apply(.connectionRestored, now: at(16))
        m.apply(.tick, now: at(60))
        XCTAssertEqual(texts(m), ["hi"])
    }

    func testTwentySecondOutageShowsTheTextAfterTheLastToolMarkedIncomplete() {
        var m = sent()
        m.apply(text("Note."), now: t0)
        m.apply(tool, now: t0)
        m.apply(text("Partial answer", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        XCTAssertEqual(m.secondsUntilRelease(now: at(5))!, 15, accuracy: 0.001)
        m.apply(.tick, now: at(20))
        XCTAssertEqual(texts(m), ["hi", "Partial answer"])
        XCTAssertTrue(m.rows().last!.released)
    }

    func testOutageNeverShowsReasoning() {  // S2
        var m = sent()
        m.apply(thinking("Long private reasoning about the scanner."), now: t0)
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(25))
        XCTAssertEqual(m.rows().map(\.thinking).filter { !$0.isEmpty }, [])
    }

    func testReleasedTailStaysAfterReconnectAndNewerTextIsHeld() {  // S1
        var m = opened([row("user", "hi")], running: false)
        m.apply(.sent("go"), now: t0)
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(21))
        m.apply(.connectionRestored, now: at(22))
        m.apply(.hubStatus(running: true), now: at(22))
        m.apply(.foreground, now: at(23))
        XCTAssertEqual(texts(m).last, "Partial")
        m.apply(text(" and more"), now: at(24))   // (stream is not live, but even if it were)
        XCTAssertEqual(texts(m).last, "Partial")
    }

    func testOutageClockPausesWhileTheAppIsInTheBackground() {
        var m = sent()
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.background, now: at(15))
        m.apply(.foreground, now: at(100))
        m.apply(.tick, now: at(104))
        XCTAssertEqual(texts(m), ["hi"], "15 s + 4 s counted: not yet")
        m.apply(.tick, now: at(106))
        XCTAssertEqual(texts(m), ["hi", "Partial"])
    }

    func testNoteThenToolThenOutageReleasesNothing() {
        var m = sent()
        m.apply(text("Starting the scanner."), now: t0)
        m.apply(tool, now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(30))
        XCTAssertEqual(texts(m), ["hi"])
    }

    // Catch-up

    func testStreamFailureRetriesAndRefreshesWatchAgain() {  // B3
        var m = opened([row("user", "hi")], running: true)
        XCTAssertTrue(m.isRunning)
        XCTAssertEqual(m.apply(.watchFailed, now: t0), [.retryWatch(after: ChatTurnModel.retryDelay)])
        XCTAssertEqual(m.apply(.refreshRequested, now: at(1)), [.watch], "a refresh while live starts a catch-up")
        XCTAssertEqual(m.apply(.foreground, now: at(2)), [.watch])
    }

    func testCatchUpEndingResolvesWorkingAfterTheHubFinishes() {  // B3
        var m = opened([row("user", "hi")], running: true)
        m.apply(.watchFailed, now: t0)
        let fx = m.apply(.hubStatus(running: false), now: at(4))
        XCTAssertTrue(fx.contains { if case .fetch = $0 { return true } else { return false } })
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Done")], hubRunning: false), now: at(4))
        XCTAssertFalse(m.isWorking)
        XCTAssertEqual(texts(m), ["hi", "Done"])
    }

    func testALaterSendNeverInheritsAStaleRunningState() {  // B3
        var m = opened([row("user", "hi")], running: true)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(30))
        m.apply(.sent("next"), now: at(31))
        XCTAssertEqual(m.phase, .streaming)
        XCTAssertEqual(texts(m), ["hi", "next"])
        m.apply(.tick, now: at(60))
        XCTAssertEqual(texts(m), ["hi", "next"], "no outage carried over")
    }

    func testPreviousFinishedAnswerStaysWhenAnotherDeviceStartsATurn() {  // B4
        var m = opened([row("user", "q1"), row("assistant", "a1")])
        m.apply(.hubStatus(running: true), now: t0)
        let tok = m.fetchSeq
        m.apply(.transcriptLoaded(token: tok, rows: [row("user", "q1"), row("assistant", "a1")], hubRunning: true), now: t0)
        XCTAssertEqual(texts(m), ["q1", "a1"])
    }

    func testRunningTurnsStoredProseIsHiddenButEarlierTurnsStay() {  // B4
        var m = opened([row("user", "q1"), row("assistant", "a1")])
        m.apply(.hubStatus(running: true), now: t0)
        m.apply(.transcriptLoaded(token: m.fetchSeq, rows: [row("user", "q1"), row("assistant", "a1"), row("user", "q2"), row("assistant", "partial note")], hubRunning: true), now: t0)
        XCTAssertEqual(texts(m), ["q1", "a1", "q2"])
    }

    func testReopeningMidReplyHoldsTheRunningTurnsText() {
        let m = opened([row("user", "q1"), row("assistant", "a1"), row("user", "q2"), row("assistant", "running note")], running: true)
        XCTAssertEqual(texts(m), ["q1", "a1", "q2"])
        XCTAssertTrue(m.isWorking)
    }

    func testReopeningAFinishedChatShowsEverything() {
        let m = opened([row("user", "q1"), row("assistant", "a1")], running: false)
        XCTAssertEqual(texts(m), ["q1", "a1"])
        XCTAssertFalse(m.isWorking)
    }

    // Switching chats

    func testSessionSwitchResetsEverything() {  // S4
        var m = opened([row("user", "hi")], running: true)
        m.apply(.connectionLost, now: t0)
        m.apply(.sessionSwitched("s2"), now: at(5))
        XCTAssertFalse(m.isRunning)
        XCTAssertTrue(m.isEmpty)
        XCTAssertEqual(m.sessionId, "s2")
        m.apply(.opened(session: "s2", rows: [row("user", "x"), row("assistant", "y")], hubRunning: false), now: at(6))
        m.apply(.tick, now: at(60))
        XCTAssertEqual(texts(m), ["x", "y"])
    }

    func testEventsFromThePreviousChatAreIgnored() {  // S5
        var m = opened([row("user", "hi")], running: true)
        m.apply(.sessionSwitched("s2"), now: t0)
        m.apply(.opened(session: "s2", rows: [row("user", "x")], hubRunning: false), now: t0)
        XCTAssertEqual(m.apply(.hubStatus(running: true), session: "s1", now: t0), [])
        XCTAssertEqual(m.apply(.connectionLost, session: "s1", now: t0), [])
        m.apply(.tick, session: "s1", now: at(60))
        XCTAssertEqual(texts(m), ["x"])
        XCTAssertFalse(m.isRunning)
    }

    func testOpeningAChatAppliesRowsAndHoldTogether() {  // S3
        var m = ChatTurnModel()
        m.apply(.opened(session: "s1", rows: [row("user", "q"), row("assistant", "running")], hubRunning: true), now: t0)
        XCTAssertEqual(texts(m), ["q"], "one step: never the running text, even for a moment")
        XCTAssertTrue(m.isRunning)
    }

    // One source of truth

    func testStaleTranscriptDoesNotLiftTheHold() {  // S7
        var m = sent()
        m.apply(text("Answer."), now: t0)
        let fx = m.apply(.finished, now: t0)
        let current = token(fx)
        m.apply(.transcriptLoaded(token: current - 1, rows: [row("user", "hi")], hubRunning: false), now: t0)
        XCTAssertTrue(m.isWorking, "an older snapshot is ignored; the hold stays")
        m.apply(.transcriptLoaded(token: current, rows: [row("user", "hi"), row("assistant", "Answer.")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Answer."])
    }

    func testReasoningOnlyStoredRowsAreShownExactlyAsStored() {  // S6
        let rows = [row("user", "hi"), row("assistant", "", thinking: "only reasoning"), row("assistant", "Answer")]
        var m = sent()
        let fx = m.apply(.finished, now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: rows, hubRunning: false), now: t0)
        XCTAssertEqual(m.rows().map(\.text), ["hi", "", "Answer"])
        XCTAssertEqual(m.rows().map(\.thinking), ["", "only reasoning", ""])
    }

    func testReloadKeepsRowIdentitiesSoNothingFlickers() {
        var m = opened([row("user", "q"), row("assistant", "a")])
        let ids = m.rows().map(\.id)
        let fx = m.apply(.refreshRequested, now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "q"), row("assistant", "a")], hubRunning: false), now: t0)
        XCTAssertEqual(m.rows().map(\.id), ids)
    }

    func testEarlierTurnsAreNeverTouchedWhileATurnRuns() {
        var m = sent([row("user", "q1"), row("assistant", "a1 note"), row("assistant", "a1 answer")])
        m.apply(text("running"), now: t0)
        XCTAssertEqual(texts(m), ["q1", "a1 note", "a1 answer", "hi"])
    }

    // Frames → steps (APIClient's marker, no network)

    func testMixedFrameYieldsTheTextThenAMarker() {
        var p = ReplyStreamParser()
        let line = #"data: {"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"note"},{"type":"toolRequest","id":"t1"}]}}"#
        let steps = p.steps(for: line)
        XCTAssertEqual(steps.count, 2)
        if case .delta(let d) = steps[0] { XCTAssertEqual(d.text, "note"); XCTAssertFalse(d.toolActivity) } else { XCTFail() }
        if case .delta(let d) = steps[1] { XCTAssertTrue(d.toolActivity); XCTAssertEqual(d.text, "") } else { XCTFail() }
    }

    func testToolResultFrameYieldsOnlyAMarker() {
        var p = ReplyStreamParser()
        let line = #"data: {"type":"Message","message":{"role":"user","created":0,"content":[{"type":"toolResponse","id":"t1"}]}}"#
        let steps = p.steps(for: line)
        XCTAssertEqual(steps.count, 1)
        if case .delta(let d) = steps[0] { XCTAssertTrue(d.toolActivity) } else { XCTFail() }
    }

    func testPlainTextAndTerminalFramesYieldNoMarker() {
        var p = ReplyStreamParser()
        XCTAssertEqual(p.steps(for: #"data: {"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"hi"}]}}"#).count, 1)
        XCTAssertEqual(p.steps(for: #"data: {"type":"Finish","reason":"stop"}"#), [.finish])
        XCTAssertEqual(p.steps(for: #"data: {"type":"Error","error":"boom"}"#), [.error("boom")])
    }

    // Voice and the Watch read the accumulator, which keeps everything

    func testStreamedFramesGiveVoiceAndWatchTheFullTextAndTail() {
        var p = ReplyStreamParser()
        var acc = AssistantAccumulator()
        let lines = [
            #"data: {"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"Spoken note."},{"type":"toolRequest","id":"t1"}]}}"#,
            #"data: {"type":"Message","message":{"role":"user","created":0,"content":[{"type":"toolResponse","id":"t1"}]}}"#,
            #"data: {"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"Spoken answer."}]}}"#,
        ]
        for l in lines { for case .delta(let d) in p.steps(for: l) { acc.apply(d) } }
        XCTAssertEqual(acc.text, "Spoken note.\n\nSpoken answer.")
        XCTAssertEqual(acc.tail, "Spoken answer.")
    }

    func testTailIsEmptyRightAfterAToolCallEvenBeforeMoreTextArrives() {
        var acc = AssistantAccumulator()
        acc.apply(ReplyDelta(text: "A note.", thinking: "", awaitingApproval: nil))
        acc.apply(ReplyDelta(text: "", thinking: "", awaitingApproval: nil, segmentBreak: false, toolActivity: true))
        XCTAssertEqual(acc.tail, "")
        XCTAssertEqual(acc.text, "A note.")
    }

    // Review round 2

    func testApprovalCarriesTheNoteWrittenBeforeTheToolRequestMarker() {
        // The hub sends the tool request, then the approval request.
        var m = sent()
        m.apply(text("I'll clear the old logs."), now: t0)
        m.apply(tool, now: t0)
        m.apply(approval(), now: t0)
        XCTAssertEqual(texts(m), ["hi", "I'll clear the old logs.\n\nI asked to use shell — approve or deny below."])
    }

    func testBusyNoticeLeavesTheWatchedTurnsNoticesAndReleasedTailAlone() {
        var m = sent()
        m.apply(text("Clearing logs.", brk: true), now: t0)
        m.apply(approval(), now: t0)
        m.apply(tool, now: t0)
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(25))
        let before = texts(m)
        m.apply(.busyNotice("Still working on your last message."), now: at(26))
        XCTAssertEqual(Array(texts(m).dropLast()), before, "nothing of the running turn changes")
        XCTAssertEqual(texts(m).last, "⚠️ Still working on your last message.")
        XCTAssertTrue(m.isRunning)
    }

    func testNotSentTakesTheMessageBackAndStartsNothing() {
        var m = sent()
        let fx = m.apply(.notSent("Not sent: you're offline."), now: t0)
        XCTAssertFalse(m.isRunning)
        XCTAssertEqual(texts(m), ["Not sent: you're offline."])
        XCTAssertEqual(fx, [.stopWatch], "no watch is started")
    }

    func testOnlyAMessageThatNeverLeftThePhoneCountsAsNotSent() {
        XCTAssertTrue(ChatConnection.neverLeftPhone(URLError(.notConnectedToInternet)))
        XCTAssertTrue(ChatConnection.neverLeftPhone(URLError(.dataNotAllowed)))
        XCTAssertTrue(ChatConnection.neverLeftPhone(URLError(.callIsActive)))
        XCTAssertFalse(ChatConnection.neverLeftPhone(URLError(.networkConnectionLost)))
        XCTAssertFalse(ChatConnection.neverLeftPhone(URLError(.timedOut)))
    }

    func testNotRunningNeverEndsATurnThisPhoneIsStreaming() {
        var m = sent()
        let fx = m.apply(.hubStatus(running: false), now: t0)
        XCTAssertEqual(fx, [], "the hub may not have registered the request yet")
        XCTAssertTrue(m.isStreamingHere)
    }

    func testBusyNoticeGoesWhenTheRunningTurnEnds() {
        var m = opened([row("user", "hi")], running: true)
        m.apply(.busyNotice("Still working on your last message."), now: t0)
        let fx = m.apply(.hubStatus(running: false), now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "ok")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "ok"])
    }

    func testSessionlessFailureEndsTheTurnAtOnce() {
        var m = ChatTurnModel()
        m.apply(.sent("hi"), now: t0)
        let fx = m.apply(.failed("No hub paired."), now: t0)
        XCTAssertFalse(m.isRunning)
        XCTAssertEqual(fx, [.restoreDraft("hi")], "the message never left the phone")
        XCTAssertEqual(texts(m), ["⚠️ No hub paired."])
    }

    func testSessionlessConnectionLossEndsTheTurnWithANotice() {
        var m = ChatTurnModel()
        m.apply(.sent("hi"), now: t0)
        let fx = m.apply(.connectionLost, now: t0)
        XCTAssertFalse(m.isRunning)
        XCTAssertEqual(fx, [.restoreDraft("hi")])
        XCTAssertEqual(texts(m).count, 1)
        XCTAssertTrue(texts(m)[0].hasPrefix("⚠️"))
    }

    func testHubCaptionOnlyWhileWatching() {
        var m = sent()
        XCTAssertFalse(m.showsHubCaption)
        m.apply(.connectionLost, now: t0)
        XCTAssertTrue(m.showsHubCaption)
    }

    func testHiddenInstructionRowsAreNeverDrawnAndNeverStartATurn() {
        let rows = ChatTranscript.bubbles(from: [
            StoredMessage(role: "user", content: [StoredContent(type: "text", text: "q")]),
            StoredMessage(role: "assistant", content: [StoredContent(type: "text", text: "partial")]),
            StoredMessage(role: "user", content: [StoredContent(type: "text", text: "You have not finished — continue.")],
                          metadata: StoredMeta(userVisible: false)),
            StoredMessage(role: "assistant", content: [StoredContent(type: "text", text: "more")]),
        ])
        XCTAssertEqual(rows.map(\.text), ["q", "partial", "more"])
        let json = #"{"role":"user","content":[{"type":"text","text":"x"}],"metadata":{"userVisible":false}}"#.data(using: .utf8)!
        let decoded = try? JSONDecoder().decode(StoredMessage.self, from: json)
        XCTAssertEqual(decoded?.metadata?.userVisible, false)
    }

    func testHubErrorWhileWatchingIsAnErrorWithANotice() {
        var m = opened([row("user", "hi")], running: true)
        let fx = m.apply(.failed("The model errored."), now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "⚠️ The model errored."])
    }

    func testAdoptIdentitiesSurvivesOneMismatchedRow() {
        let old = [row("user", "a"), row("assistant", "b"), row("assistant", "c")]
        let new = [row("user", "a"), row("assistant", "B changed"), row("assistant", "c")]
        let adopted = ChatTranscript.adoptIdentities(new, from: old)
        XCTAssertEqual(adopted[0].id, old[0].id)
        XCTAssertNotEqual(adopted[1].id, old[1].id)
        XCTAssertEqual(adopted[2].id, old[2].id, "rows after the mismatch keep their identity")
    }

    func testRecheckReadsAgainOnlyWhileWatching() {
        var m = opened([row("user", "q1"), row("assistant", "a1")], running: true)
        XCTAssertTrue(m.apply(.recheckRequested, now: t0).contains { if case .fetch(_, true) = $0 { return true } else { return false } })
        var idle = opened([row("user", "q")])
        XCTAssertEqual(idle.apply(.recheckRequested, now: t0), [])
    }

    // Review round 3

    func testAnAnswerStoredAsSeparateMessagesIsNotShownTwice() {
        var m = sent()
        m.apply(text("Parking this because"), now: t0)
        m.apply(text(" it is blocked."), now: t0)
        let fx = m.apply(.finished, now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Parking this"), row("assistant", "because it is blocked.")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Parking this", "because it is blocked."])
    }

    func testAnsweringAnUnrelatedDecisionChangesNothing() {
        var m = sent()
        m.apply(text("First."), now: t0)
        m.apply(approval("shell", id: "req-1"), now: t0)
        let before = texts(m)
        m.apply(.approvalAnswered(decisionId: "some-goal-decision"), now: t0)
        m.apply(.approvalAnswered(decisionId: nil), now: t0)
        XCTAssertEqual(texts(m), before, "no fallback: another chat's or a goal's decision is not this approval")
    }

    func testAnsweringOneApprovalRewritesOnlyThatOne() {
        var m = sent()
        m.apply(text("First."), now: t0)
        m.apply(approval("shell", id: "a1"), now: t0)
        m.apply(text("Second.", brk: true), now: t0)
        m.apply(approval("write", id: "a2"), now: t0)
        m.apply(.approvalAnswered(decisionId: "a1"), now: t0)
        let t = texts(m)
        XCTAssertTrue(t[1].contains("you answered"))
        XCTAssertTrue(t[2].contains("approve or deny below"), "the other approval still asks")
    }

    func testTheHubsStoredErrorNoteReplacesThePhonesDuplicate() {
        var m = sent()
        m.apply(text("Working."), now: t0)
        let fx = m.apply(.failed("Rate limit reached"), now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Working."), row("assistant", "Error: Rate limit reached")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m), ["hi", "Working.", "Error: Rate limit reached"], "one error notice, not two")
    }

    func testAdoptIdentitiesNeverHandsOutTheSameIdTwice() {
        let old = [row("user", "a"), row("assistant", "b")]
        let new = [row("assistant", "b"), row("user", "a"), row("assistant", "b")]
        let ids = ChatTranscript.adoptIdentities(new, from: old).map(\.id)
        XCTAssertEqual(Set(ids).count, ids.count)
    }

    // Review round 5

    func testAReleasedTailThenFinishShowsOnlyTheStoredCopy() {  // (a)
        var m = sent()
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(25))
        XCTAssertEqual(texts(m), ["hi", "Partial"])
        let fx = m.apply(.finished, now: at(26))
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Stored answer")], hubRunning: false), now: at(26))
        XCTAssertEqual(texts(m), ["hi", "Stored answer"])
    }

    func testFinishDuringAnOutageBeforeTheTickReleasesNothing() {  // (b)
        var m = sent()
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        let fx = m.apply(.finished, now: at(25))
        XCTAssertEqual(texts(m), ["hi"], "the rows do not change until the load")
        m.apply(.tick, now: at(25))
        XCTAssertEqual(texts(m), ["hi"], "a tick after the end releases nothing")
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Answer")], hubRunning: false), now: at(25))
        XCTAssertEqual(texts(m), ["hi", "Answer"])
    }

    func testAHubStatusDuringAnOutageBeforeTheTickReleasesNothing() {  // (b)
        var m = opened([row("user", "hi")], running: true)
        m.apply(.watchFailed, now: t0)
        let fx = m.apply(.hubStatus(running: false), now: at(25))
        XCTAssertEqual(texts(m), ["hi"])
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "Answer")], hubRunning: false), now: at(25))
        XCTAssertEqual(texts(m), ["hi", "Answer"])
    }

    func testAFailedReadAfterAReleaseShowsNoneOfTheTurnsText() {  // (c)
        var m = sent()
        m.apply(text("Partial", brk: true), now: t0)
        m.apply(.connectionLost, now: t0)
        m.apply(.tick, now: at(25))
        let fx = m.apply(.finished, now: at(26))
        m.apply(.transcriptFailed(token: token(fx)), now: at(26))
        XCTAssertEqual(texts(m), ["hi", "Couldn't load the reply — pull down to refresh."])
    }

    func testAMessageTheHubNeverStoredIsGivenBackToTheComposer() {
        var m = sent()
        m.apply(.connectionLost, now: t0)
        let fx = m.apply(.hubStatus(running: false), now: at(2))
        let end = m.apply(.transcriptLoaded(token: token(fx), rows: [], hubRunning: false), now: at(2))
        XCTAssertTrue(end.contains(.restoreDraft("hi")))
        XCTAssertEqual(texts(m), ["Not sent: the connection dropped."])
    }

    func testAMessageTheHubStoredIsNotGivenBack() {
        var m = sent()
        let fx = m.apply(.finished, now: t0)
        let end = m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "ok")], hubRunning: false), now: t0)
        XCTAssertFalse(end.contains(.restoreDraft("hi")))
    }

    func testAnErrorNoticeIsDroppedOnlyWhenAWholeStoredRowIsThatError() {
        var m = sent()
        let fx = m.apply(.failed("boom"), now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "hi"), row("assistant", "The boom happened to the sandbox, and I fixed it.")], hubRunning: false), now: t0)
        XCTAssertEqual(texts(m).last, "⚠️ boom", "an answer that merely mentions the word keeps the notice")
    }

    func testAcceptedMarkerDeltaChangesNothing() {
        var m = sent()
        m.apply(.delta(ReplyDelta(text: "", thinking: "", awaitingApproval: nil, accepted: true)), now: t0)
        XCTAssertEqual(texts(m), ["hi"])
        XCTAssertTrue(m.isStreamingHere)
    }

    // Review round 6

    func testAFailedFirstSendThenAStoredSendDoesNotGiveTheSecondBack() {
        var m = ChatTurnModel()
        m.apply(.sent("a"), now: t0)
        m.apply(.failed("No hub paired."), now: t0)
        m.apply(.sessionResolved("s1"), now: t0)
        m.apply(.sent("b"), now: t0)
        let fx = m.apply(.finished, now: t0)
        let end = m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "b"), row("assistant", "ok")], hubRunning: false), now: t0)
        XCTAssertFalse(end.contains { if case .restoreDraft = $0 { return true } else { return false } })
        XCTAssertEqual(texts(m), ["b", "ok"])
    }

    func testAFailedReadThenAStoredSendDoesNotGiveTheSecondBack() {
        var m = sent()
        let first = m.apply(.finished, now: t0)
        m.apply(.transcriptFailed(token: token(first)), now: t0)   // "hi" row stays; the hub may not have it
        m.apply(.sent("b"), now: t0)
        let fx = m.apply(.finished, now: t0)
        let end = m.apply(.transcriptLoaded(token: token(fx), rows: [row("user", "b"), row("assistant", "ok")], hubRunning: false), now: t0)
        XCTAssertFalse(end.contains { if case .restoreDraft = $0 { return true } else { return false } })
    }

    func testAFailedTurnsUnsentMessageSaysJustNotSent() {
        var m = sent()
        let fx = m.apply(.failed("Rate limited"), now: t0)
        m.apply(.transcriptLoaded(token: token(fx), rows: [], hubRunning: false), now: t0)
        XCTAssertTrue(texts(m).contains("Not sent."))
        XCTAssertFalse(texts(m).contains("Not sent: the connection dropped."))
    }

    func testAnUnsentNoticeQuotesTheText() {
        var m = opened([row("user", "q")])
        m.apply(.unsentNotice("my long message"), now: t0)
        XCTAssertEqual(texts(m).last, "Not sent: “my long message”")
    }

    // Deadline

    func testDeadlineGivesUpOnASlowOperation() async {
        let slow: Int? = await Deadline.run(0.05) { try? await Task.sleep(nanoseconds: 5_000_000_000); return 1 }
        XCTAssertNil(slow)
        let fast: Int? = await Deadline.run(2) { 7 }
        XCTAssertEqual(fast, 7)
    }
}

// ── The wiring, with fake hub calls ──────────────────────────────────────────

/// Holds async callers until opened.
final class Gate: @unchecked Sendable {
    private let lock = NSLock()
    private var waiters: [CheckedContinuation<Void, Never>] = []
    private var isOpen = false
    func wait() async {
        await withCheckedContinuation { c in
            let resume = lock.withLock { () -> Bool in
                if isOpen { return true }
                waiters.append(c)
                return false
            }
            if resume { c.resume() }
        }
    }
    func open() {
        let pending = lock.withLock { () -> [CheckedContinuation<Void, Never>] in
            isOpen = true
            let w = waiters
            waiters = []
            return w
        }
        pending.forEach { $0.resume() }
    }
}

/// Counts calls and scripts answers for ChatTurnServices.
final class FakeHub: @unchecked Sendable {
    private let lock = NSLock()
    private var _probes = 0, _reads = 0, _streams = 0, _active = 0
    private var _readScript: [[ChatBubble]] = []
    private var _running = false
    private var _snapshotRunning: Bool?
    private var _eventScripts: [[Result<HubWatchEvent, Error>]] = []
    var readGate: Gate?
    var holdOpen = true

    var readScript: [[ChatBubble]] {
        get { lock.withLock { _readScript } }
        set { lock.withLock { _readScript = newValue } }
    }
    var running: Bool {
        get { lock.withLock { _running } }
        set { lock.withLock { _running = newValue } }
    }
    /// What the chat snapshot reports as `active_request_ids` (nil = old hub).
    var snapshotRunning: Bool? {
        get { lock.withLock { _snapshotRunning } }
        set { lock.withLock { _snapshotRunning = newValue } }
    }
    /// Each entry is the script of one `events` call.
    var eventScripts: [[Result<HubWatchEvent, Error>]] {
        get { lock.withLock { _eventScripts } }
        set { lock.withLock { _eventScripts = newValue } }
    }

    var probes: Int { lock.withLock { _probes } }
    var reads: Int { lock.withLock { _reads } }
    var streams: Int { lock.withLock { _streams } }
    var active: Int { lock.withLock { _active } }

    func services() -> ChatTurnServices {
        ChatTurnServices(
            readChat: { [self] _ in
                if let gate = readGate { await gate.wait() }
                return lock.withLock {
                    _reads += 1
                    let rows = _readScript.isEmpty ? [] : (_readScript.count > 1 ? _readScript.removeFirst() : _readScript[0])
                    return (rows: rows, isPrivate: false, running: _snapshotRunning)
                }
            },
            isRunning: { [self] _ in
                lock.withLock { _probes += 1; return _running }
            },
            events: { [self] _ in
                let (script, keepOpen) = lock.withLock { () -> ([Result<HubWatchEvent, Error>], Bool) in
                    _streams += 1
                    _active += 1
                    let script = _eventScripts.isEmpty ? [] : _eventScripts.removeFirst()
                    return (script, holdOpen)
                }
                return AsyncThrowingStream { continuation in
                    for item in script {
                        switch item {
                        case .success(let e): continuation.yield(e)
                        case .failure(let err): continuation.finish(throwing: err)
                        }
                    }
                    if !keepOpen { continuation.finish() }
                    continuation.onTermination = { [self] _ in lock.withLock { _active -= 1 } }
                }
            },
            sleep: { _ in await Task.yield() }
        )
    }
}

@MainActor
final class ChatTurnRunnerTests: XCTestCase {
    private func row(_ role: String, _ t: String) -> ChatBubble { ChatBubble(role: role, text: t) }

    private var runners: [ChatTurnRunner] = []
    private func make(_ hub: FakeHub) -> ChatTurnRunner {
        let r = ChatTurnRunner(services: hub.services())
        runners.append(r)
        return r
    }
    override func tearDown() async throws {
        for r in runners { r.shutdown() }
        runners = []
    }

    private func eventually(_ what: String = "", _ cond: @MainActor () -> Bool) async {
        for _ in 0..<200 {
            if cond() { return }
            try? await Task.sleep(nanoseconds: 5_000_000)
        }
        XCTFail("timed out: \(what)")
    }

    func testARefreshAlwaysAsksWhetherATurnIsRunning() async {
        let hub = FakeHub()
        hub.readScript = [[row("user", "q"), row("assistant", "a")]]
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q"), row("assistant", "a")], hubRunning: false))
        runner.refresh()
        await runner.settle()
        XCTAssertEqual(hub.probes, 1, "a loads' last row is an answer, and the probe still runs")
        XCTAssertEqual(hub.reads, 1)
    }

    func testRefreshFindsARunningTurnAndHoldsItsText() async {
        let hub = FakeHub()
        hub.running = true
        hub.readScript = [[row("user", "q"), row("assistant", "running note")]]
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
        runner.refresh()
        await runner.settle()
        XCTAssertEqual(runner.model.rows().map(\.text), ["q"])
        XCTAssertTrue(runner.model.showsHubCaption)
    }

    func testColdLaunchRestoreNeverWipesAQuickFirstSend() async {
        let hub = FakeHub()
        let gate = Gate()
        hub.readGate = gate
        hub.readScript = [[row("user", "old"), row("assistant", "older")]]
        let runner = make(hub)
        let restore = Task { await runner.restoreOnLaunch("s1") }
        await Task.yield()
        runner.dispatch(.sent("fast message"))
        runner.dispatch(.sessionResolved("s1"))
        gate.open()
        let applied = await restore.value
        XCTAssertNil(applied)
        XCTAssertEqual(runner.model.rows().map(\.text), ["fast message"])
        XCTAssertTrue(runner.model.isStreamingHere)
    }

    func testColdLaunchRestoreAppliesWhenNothingHappenedMeanwhile() async {
        let hub = FakeHub()
        hub.readScript = [[row("user", "q"), row("assistant", "a")]]
        let runner = make(hub)
        await runner.restoreOnLaunch("s1")
        XCTAssertEqual(runner.model.rows().map(\.text), ["q", "a"])
        XCTAssertEqual(hub.probes, 1)
    }

    func testAFirstSendThatFailsBeforeAnyChatIsKnownDoesNotJamTheScreen() {
        let runner = ChatTurnRunner(services: FakeHub().services())
        runner.dispatch(.sent("hi"))
        runner.dispatch(.failed("The hub is not reachable."))
        XCTAssertFalse(runner.model.isRunning)
        XCTAssertFalse(runner.model.isEnding)
        XCTAssertEqual(runner.model.rows().map(\.text), ["⚠️ The hub is not reachable."])
    }

    func testOnlyOneWatchRunsAtATime() async {
        let hub = FakeHub()
        hub.eventScripts = [[.success(.running(true))], [.success(.running(true))], [.success(.running(true))]]
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q")], hubRunning: true))
        runner.dispatch(.foreground)
        runner.dispatch(.refreshRequested)
        await eventually("three watches started, two ended") { hub.streams == 3 && hub.active == 1 }
        XCTAssertEqual(hub.active, 1)
    }

    func testAFailedWatchIsRetriedWhileTheTurnIsLive() async {
        let hub = FakeHub()
        hub.eventScripts = [
            [.failure(URLError(.networkConnectionLost))],
            [.success(.running(true))],
        ]
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q")], hubRunning: true))
        await eventually("retry") { hub.streams >= 2 }
        XCTAssertGreaterThanOrEqual(hub.streams, 2)
        XCTAssertTrue(runner.model.isRunning)
    }

    func testAWatchThatSeesTheFinishFetchesTheStoredAnswer() async {
        let hub = FakeHub()
        hub.eventScripts = [[.success(.running(true)), .success(.finished)]]
        hub.readScript = [[row("user", "q"), row("assistant", "The answer")]]
        let runner = make(hub)
        var settled = 0
        runner.onSettled = { settled += 1 }
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q")], hubRunning: true))
        await eventually("answer shown") { runner.model.rows().map(\.text) == ["q", "The answer"] }
        XCTAssertEqual(settled, 1, "the grace ends once, when the stored copy lands")
    }

    func testAHubErrorWhileWatchingShowsANoticeNotAFinish() async {
        let hub = FakeHub()
        hub.eventScripts = [[.success(.running(true)), .success(.errored("The model failed."))]]
        hub.readScript = [[row("user", "q")]]
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q")], hubRunning: true))
        await eventually("error shown") { runner.model.rows().map(\.text) == ["q", "⚠️ The model failed."] }
    }

    func testOpeningBeforeTheOwnersMessageIsStoredReadsOnceMoreAndThenShowsThePreviousAnswer() async {
        let hub = FakeHub()
        hub.running = true
        hub.readScript = [
            [row("user", "q1"), row("assistant", "a1")],
            [row("user", "q1"), row("assistant", "a1"), row("user", "q2"), row("assistant", "running note")],
        ]
        let runner = make(hub)
        let stored = try? await runner.readStored("s1", assumeRunning: false, probe: true)
        runner.applyOpened("s1", stored!)
        XCTAssertEqual(runner.model.rows().map(\.text), ["q1"], "the running turn's possible note is not drawn")
        await eventually("recheck applied") { runner.model.rows().map(\.text) == ["q1", "a1", "q2"] }
    }

    func testAProbeThatTimesOutCountsAsNotRunning() async {
        let slow = ChatTurnServices(
            readChat: { _ in (rows: [ChatBubble(role: "user", text: "q"), ChatBubble(role: "assistant", text: "a")], isPrivate: false, running: nil) },
            isRunning: { _ in try? await Task.sleep(nanoseconds: 10_000_000_000); return true },
            events: { _ in AsyncThrowingStream { $0.finish() } },
            sleep: { _ in }
        )
        let runner = ChatTurnRunner(services: slow)
        let started = Date()
        let stored = try? await runner.readStored("s1", assumeRunning: false, probe: true)
        XCTAssertEqual(stored?.running, false)
        XCTAssertLessThan(Date().timeIntervalSince(started), 4)
    }

    func testSendingWhileTheHubStillRunsTheTurnPostsNothingAndShowsTheBusyNotice() async {
        let hub = FakeHub()
        hub.running = true
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q")], hubRunning: true))
        let ok = await runner.clearToSend()
        XCTAssertFalse(ok)
        XCTAssertTrue(runner.model.isRunning, "the watched turn is untouched")
        XCTAssertEqual(runner.model.rows().map(\.text).last, "⚠️ " + ChatConnection.busyMessage)
    }

    func testSendingAfterTheHubTurnEndedLandsItsAnswerThenSends() async {
        let hub = FakeHub()
        hub.running = false
        hub.readScript = [[row("user", "q"), row("assistant", "The answer")]]
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q")], hubRunning: true))
        let ok = await runner.clearToSend()
        XCTAssertTrue(ok)
        XCTAssertFalse(runner.model.isRunning)
        XCTAssertEqual(runner.model.rows().map(\.text), ["q", "The answer"])
    }

    func testAHubThatReportsRunningWithTheChatNeedsNoProbe() async {
        let hub = FakeHub()
        hub.snapshotRunning = false
        hub.readScript = [[row("user", "q"), row("assistant", "a")]]
        let runner = make(hub)
        let first = try? await runner.readStored("s1", assumeRunning: false, probe: true)
        XCTAssertEqual(first?.running, false)
        XCTAssertEqual(hub.probes, 1, "the first read has to learn that the hub reports it")
        let second = try? await runner.readStored("s1", assumeRunning: false, probe: true)
        XCTAssertEqual(second?.running, false)
        XCTAssertEqual(hub.probes, 1, "from then on rows and running state come from one snapshot")
    }

    func testAnOlderHubKeepsTheProbe() async {
        let hub = FakeHub()
        hub.readScript = [[row("user", "q")]]
        let runner = make(hub)
        _ = try? await runner.readStored("s1", assumeRunning: false, probe: true)
        _ = try? await runner.readStored("s1", assumeRunning: false, probe: true)
        XCTAssertEqual(hub.probes, 2)
    }

    func testTwoQuickSendTapsAgainstAnEndedTurnSendExactlyOnce() async {
        let hub = FakeHub()
        hub.running = false
        hub.readScript = [[row("user", "q"), row("assistant", "The answer")]]
        let runner = make(hub)
        runner.dispatch(.opened(session: "s1", rows: [row("user", "q")], hubRunning: true))
        async let first = runner.clearToSend()
        async let second = runner.clearToSend()
        let results = await [first, second]
        XCTAssertEqual(results.filter { $0 }.count, 1, "exactly one send")
        runner.dispatch(.sent("new message"))
        runner.dispatch(.hubStatus(running: false), session: "s1")
        XCTAssertTrue(runner.model.isStreamingHere, "no stale status reaches the fresh turn")
        XCTAssertEqual(runner.model.rows().map(\.text).last, "new message")
    }

    func testAnUnsentMessageIsQuotedNotOverwrittenWhenTheOwnerAlreadyTypedAnother() async {
        let hub = FakeHub()
        hub.running = false
        hub.readScript = [[]]   // the hub never stored "old"
        let runner = make(hub)
        var restored: [String] = []
        runner.onRestoreDraft = { restored.append($0) }
        runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
        runner.dispatch(.sent("old"))
        runner.dispatch(.connectionLost)
        let ok = await runner.clearToSend()
        XCTAssertFalse(ok, "the new message is not sent over the unsent one")
        XCTAssertEqual(restored, [], "the composer is not overwritten")
        XCTAssertTrue(runner.model.rows().map(\.text).contains("Not sent: “old”"))
    }
}

final class MobileDecisionPreviewTests: XCTestCase {
    private let hub = URL(string: "https://hub.invalid")!
    private let header = "X-Permagent-Reviewed-Decision"
    private let report = "Read the full report.\n\nProject limits apply.\n\nFinding one\nFinding two\nFinding three\nLast finding"

    private func decision(_ action: String, id: String = "decision-1", detail: String? = nil,
                          description: String? = nil, project: String = "project-1") throws -> OpenDecision {
        let value: [String: Any] = [
            "id": id, "status": "open", "kind": "risk_gate", "headline": "Review changes",
            "detail": detail ?? report, "tier": 2, "project_id": project,
            "payload": ["action_class": action, "description": description ?? detail ?? report],
        ]
        return try JSONDecoder().decode(OpenDecision.self, from: JSONSerialization.data(withJSONObject: value))
    }

    func testVoiceDecisionsBeyondTheFirstPageAreFetchedAndReachChat() throws {
        let list = OpenDecision.listRequest(baseURL: hub)
        XCTAssertEqual(list.url?.absoluteString, "https://hub.invalid/api/decisions?all=true")
        XCTAssertEqual(list.cachePolicy, .reloadIgnoringLocalCacheData)
        XCTAssertNil(list.value(forHTTPHeaderField: header))
        let others = try (1...12).map { try decision("other", id: "other-\($0)") }
        let audit = try decision("voice_project_audit")
        let compact = OpenDecision.chatItems(others + [audit])
        XCTAssertEqual(compact.first, audit)
        XCTAssertEqual(compact.count, 3)
        XCTAssertEqual(compact.first?.detail, report)
    }

    func testOnlyReviewedMatchingVoiceApprovalsCarryTheDecisionHeader() throws {
        for action in ["voice_guard_fixes", "voice_project_audit", "other"] {
            let item = try decision(action)
            let request = try XCTUnwrap(item.request(for: .approveAfterReview, matching: [item], baseURL: hub))
            XCTAssertEqual(request.value(forHTTPHeaderField: header), action == "other" ? nil : item.id)
            XCTAssertEqual(request.url?.path, "/api/decisions/decision-1/answer")
            XCTAssertEqual(request.httpMethod, "POST")
            XCTAssertEqual(try JSONDecoder().decode([String:String].self, from: XCTUnwrap(request.httpBody)),
                           ["answer": "approve"])
            let rejected = try XCTUnwrap(item.request(for: .reject, matching: [item], baseURL: hub))
            XCTAssertNil(rejected.value(forHTTPHeaderField: header))
        }
    }

    func testApprovalCannotUseAStaleMissingOrAmbiguousPreview() throws {
        let action = "voice_guard_fixes"
        let item = try decision(action)
        let moved = try decision(action, project: "other")
        let edited = try decision(action, detail: report + "\nExtra finding")
        let different = try decision("voice_project_audit")
        for fresh in [[], [moved], [edited], [different], [item, item]] {
            XCTAssertNil(try item.request(for: .approveAfterReview, matching: fresh, baseURL: hub))
        }
        for bad in [try decision(action, description: "Different action"),
                    try decision(action, detail: ""), try decision(action, id: "../other")] {
            XCTAssertNil(try bad.request(for: .approveAfterReview, matching: [bad], baseURL: hub))
        }
    }

    func testReceiptDistinguishesEffectFailureReviewAndConfirmation() throws {
        func result(_ wire: String, status: Int = 200) throws -> MobileDecisionResult {
            let receipt = try JSONDecoder().decode(MobileDecisionReceipt.self, from: Data(wire.utf8))
            return receipt.result(for: "d", choice: .approveAfterReview, status: status)
        }
        let failed = try result(#"{"decision":{"id":"d","status":"answered","answer":"approve"},"effect":"Saved","effectError":"Follow-up failed"}"#)
        XCTAssertEqual(failed, .failed("Saved\nFollow-up failed"))
        XCTAssertEqual(try result(#"{"decision":{"id":"d","status":"open"}}"#, status: 202), .reviewing)
        let answer = try result(#"{"decision":{"id":"d","status":"answered","answer":"approve"},"effect":"Queued"}"#)
        XCTAssertEqual(answer, .answered("Queued"))
        let mismatch = try result(#"{"decision":{"id":"x","status":"answered","answer":"approve"}}"#)
        guard case .failed = mismatch else { return XCTFail("A different receipt cannot confirm the tap") }
    }
}

final class MobileWorkRequestTests: XCTestCase {
    private let hub = URL(string: "https://hub.invalid")!
    private let heading = "X-Permagent-Reviewed-Decision"
    private let audit = "Audit project Aurora for security via the Guard and performance in the built-in browser."

    func testWatchRelayIsExplicitMacReviewWithStableTransferID() throws {
        let id = UUID()
        for intro in ["Send to Home", "Henry, please send to home", "  Hey Henry! SEND TO HOME", "Please send to home"] {
            let spoken = "\(intro), \(audit)"
            let draft = try XCTUnwrap(MobileWorkDraft.watchRequest(spoken, id: id.uuidString))
            let repeated = try XCTUnwrap(MobileWorkDraft.watchRequest(spoken, id: id.uuidString.lowercased()))
            XCTAssertEqual(draft.client_request_id, id.uuidString.lowercased())
            XCTAssertEqual(repeated.client_request_id, draft.client_request_id)
            let req = try draft.request(baseURL: hub)
            XCTAssertEqual(req.value(forHTTPHeaderField: "X-Permagent-Watch-Relay"), "1")
            let body = try JSONDecoder().decode([String: String].self, from: XCTUnwrap(req.httpBody))
            XCTAssertEqual(body, ["text": spoken.trimmingCharacters(in: .whitespacesAndNewlines),
                                 "client_request_id": id.uuidString.lowercased()])
        }
        let phone = try MobileWorkDraft(audit).request(baseURL: hub)
        XCTAssertNil(phone.value(forHTTPHeaderField: "X-Permagent-Watch-Relay"))
    }

    func testIncompleteWatchWorkNeverFallsThroughToChatButOrdinarySpeechStillCan() throws {
        for ordinary in [audit, "Hey Henry what can I send to Home?", "send to Homebase", "Send to homeowner", "/media hey"] {
            XCTAssertNil(try MobileWorkDraft.watchRequest(ordinary, id: UUID().uuidString))
        }
        for invalid in ["Henry, send to Home.", "send to home " + String(repeating: "ø", count: 2200)] {
            XCTAssertThrowsError(try MobileWorkDraft.watchRequest(invalid, id: UUID().uuidString))
        }
        for invalid in ["bad", "00000000-0000-0000-0000-000000000000"] {
            XCTAssertThrowsError(try MobileWorkDraft.watchRequest("Send to Home. \(audit)", id: invalid))
        }
    }

    func testRequestTransportIsExplicitAndRetryUsesOneNoncePerDraft() throws {
        let listing = MobileWorkReceipt.listRequest(baseURL: hub)
        XCTAssertEqual(listing.url?.absoluteString, "https://hub.invalid/api/voice/requests")
        XCTAssertEqual(listing.cachePolicy, .reloadIgnoringLocalCacheData)
        XCTAssertNil(listing.httpBody)
        XCTAssertNil(listing.value(forHTTPHeaderField: heading))

        let draft = MobileWorkDraft(audit)
        let retry = MobileWorkDraft("  \(audit)\n", retry: draft)
        let edited = MobileWorkDraft(audit + " today", retry: draft)
        XCTAssertNotNil(UUID(uuidString: draft.client_request_id))
        XCTAssertEqual(retry.client_request_id, draft.client_request_id)
        XCTAssertNotEqual(edited.client_request_id, draft.client_request_id)
        let post = try draft.request(baseURL: hub)
        XCTAssertEqual(post.url, listing.url)
        XCTAssertEqual(post.httpMethod, "POST")
        XCTAssertNil(post.value(forHTTPHeaderField: heading))
        XCTAssertEqual(try JSONDecoder().decode([String: String].self, from: XCTUnwrap(post.httpBody)),
                       ["text": audit, "client_request_id": draft.client_request_id])
        for refused in ["", "\t\n", "/MEDIA my photos", "  /media\nprivate", String(repeating: "é", count: 2049)] {
            XCTAssertThrowsError(try MobileWorkDraft(refused).request(baseURL: hub))
        }
    }

    func testOnlyANeverStartedReviewCanRotateItsNonceOnTheNextTap() {
        let request = MobileWorkDraft(audit)
        for failure: MobileWorkDraft.SubmissionError in [.expired, .unsupported] {
            let next = MobileWorkDraft(audit, retry: request.retryAfter(failure))
            XCTAssertEqual(next.text, request.text)
            XCTAssertNotEqual(next.client_request_id, request.client_request_id)
        }
        for failure: MobileWorkDraft.SubmissionError in [.interrupted, .unavailable, .duplicate, .unpaired, .outdated, .privateChat] {
            let next = MobileWorkDraft(audit, retry: request.retryAfter(failure))
            XCTAssertEqual(next.text, request.text)
            XCTAssertEqual(next.client_request_id, request.client_request_id)
        }
    }

    func testOnly202WithReceiptIDConfirmsSubmission() throws {
        let data = Data(#"{"id":"request-1"}"#.utf8)
        XCTAssertEqual(try MobileWorkDraft.acceptedID(status: 202, data: data), "request-1")
        for wire in [#"{}"#, #"{"id":" "}"#, #"{"id":34}"#] {
            XCTAssertThrowsError(try MobileWorkDraft.acceptedID(status: 202, data: Data(wire.utf8)))
        }
        let rejected: [Int: MobileWorkDraft.SubmissionError] = [
            200: .unavailable, 204: .unavailable, 302: .unavailable, 401: .unpaired, 403: .unpaired,
            404: .outdated, 405: .outdated, 409: .duplicate, 410: .expired, 412: .interrupted,
            422: .unsupported, 500: .unavailable,
        ]
        for (status, failure) in rejected {
            XCTAssertThrowsError(try MobileWorkDraft.acceptedID(status: status, data: data)) { error in
                XCTAssertEqual(error as? MobileWorkDraft.SubmissionError, failure)
            }
        }
    }

    func testOnlyReviewedTierTwoWorkCanCreateAProjectWithoutAnID() throws {
        func preview(action: String = "voice_project_work", project: String? = nil, tier: Int = 2,
                     title: String? = nil, description: String? = nil, issuer: String = "paired_phone_request",
                     update: Bool = false) throws -> OpenDecision {
            let actionName = update ? "Update" : "Create"
            let detail = "\(actionName) project “Aurora”.\n\nReview within 15 minutes."
            var values: [String: Any] = [
                "id": "request-1", "status": "open", "kind": "risk_gate", "tier": tier,
                "headline": title ?? "\(actionName) Aurora?", "detail": detail,
                "payload": ["action_class": action, "description": description ?? detail, "requested_by": issuer],
            ]
            values["project_id"] = project
            return try JSONDecoder().decode(OpenDecision.self, from: JSONSerialization.data(withJSONObject: values))
        }
        let create = try preview()
        let update = try preview(project: "project-1", issuer: "paired_phone_voice", update: true)
        for d in [create, update] {
            let post = try XCTUnwrap(d.request(for: .approveAfterReview, matching: [d], baseURL: hub))
            XCTAssertEqual(post.value(forHTTPHeaderField: heading), d.id)
            let reject = try XCTUnwrap(d.request(for: .reject, matching: [d], baseURL: hub))
            XCTAssertNil(reject.value(forHTTPHeaderField: heading))
        }
        XCTAssertNil(try create.request(for: .approveAfterReview, matching: [update], baseURL: hub))
        for invalid in [try preview(action: "voice_project_audit"), try preview(action: "voice_guard_fixes"),
                        try preview(tier: 1), try preview(project: ""), try preview(title: " "),
                        try preview(description: "Perform another action."), try preview(update: true),
                        try preview(project: "existing"), try preview(issuer: "other"),
                        try preview(title: "Update Aurora?"), try preview(project: "   ", update: true)] {
            XCTAssertFalse(invalid.canApprove)
            XCTAssertNil(try invalid.request(for: .approveAfterReview, matching: [invalid], baseURL: hub))
        }
    }

    func testRequestAndGoalCompletionAreIndependentOfVerificationAndRelease() throws {
        let wire = #"""
        [
          {"id":"1","kind":"project","project":"Aurora","status":"completed","steps":["Created a goal."],
           "goals":[{"id":"goal-1","stage":"complete","verified_commit":null,"landed_commit":null,"live_commit":null,"guard_recheck":null}]},
          {"id":"2","kind":"audit","project":"Aurora","status":"running","steps":["Checked Guard."],
           "traffic":{"days":30,"pageviews":10,"unique_visitors":4},
           "goals":[{"id":"goal-2","stage":"review","verified_commit":"abc","guard_recheck":"pending"}]},
          {"id":"3","kind":"guard","project":null,"status":"pending","steps":[],"goals":[]},
          {"id":"4","kind":"project","status":"completed","steps":[],"goals":[
           {"id":"goal-3","stage":"complete","verified_commit":"abc","landed_commit":"def","live_commit":"ghi","guard_recheck":"passed"}]},
          {"id":"5","kind":"audit","status":"pending","decision_id":"d","steps":[],"goals":[]}
        ]
        """#
        let items = try JSONDecoder().decode([MobileWorkReceipt].self, from: Data(wire.utf8))
        XCTAssertEqual(items[0].stateLabel, "Request processed")
        XCTAssertEqual(items[0].summary, "Marked complete on the board")
        XCTAssertEqual(items[0].goals[0].evidence(for: items[0].kind).lines, [])
        XCTAssertNil(items[0].vitals)
        XCTAssertEqual(items[1].traffic?.unique_visitors, 4)
        XCTAssertEqual(items[1].summary, "Checked Guard.")
        XCTAssertNil(items[1].goals[0].evidence(for: items[1].kind).revision)
        XCTAssertEqual(items[2].summary, "Review on your Mac")
        XCTAssertEqual(items[3].summary, "Evidence unavailable")
        XCTAssertNil(items[3].goals[0].evidence(for: items[3].kind).revision)
        XCTAssertEqual(items[4].summary, "Review in Decisions")
    }

    private func projection(_ verified: String?, _ landed: String?, _ live: String?,
                            stage: MobileWorkReceipt.Goal.Stage = .complete,
                            kind: MobileWorkReceipt.Kind = .project,
                            guardCheck: String? = nil) -> MobileWorkReceipt.Goal.Evidence {
        MobileWorkReceipt.Goal(id: "goal", stage: stage, verified_commit: verified,
                               landed_commit: landed, live_commit: live,
                               guard_recheck: guardCheck).evidence(for: kind)
    }

    func testOnlyCompleteMatchingFullCommitsCanShowLive() {
        for count in [40, 64] {
            let revision = String(repeating: "aB91", count: count / 4)
            let proof = projection(revision, revision, revision)
            XCTAssertEqual(proof.revision, revision)
            XCTAssertEqual(proof.lines, ["Verified · Landed · Live"])
            XCTAssertEqual(proof.summary, "Live and verified")
            let changed = String(revision.dropLast()) + "3"
            for mismatch in [projection(changed, revision, revision),
                             projection(revision, changed, revision),
                             projection(revision, revision, changed),
                             projection(nil, revision, revision),
                             projection(revision, nil, revision),
                             projection(nil, nil, revision),
                             projection(revision, revision, revision, stage: .review)] {
                XCTAssertNil(mismatch.revision)
                XCTAssertEqual(mismatch.summary, "Evidence unavailable")
            }
        }
    }

    func testWrongProofTypeDoesNotHideAnotherRequestOrPromotePartialProof() throws {
        let head = String(repeating: "a", count: 40)
        let wire = #"""
        [{"id":"a","kind":"audit","status":"completed","steps":[],
          "goals":[{"id":"maintenance","stage":"complete","verified_commit":"\#(head)",
                    "landed_commit":"\#(head)","live_commit":true,"guard_recheck":"passed"}]},
         {"id":"b","kind":"project","status":"pending","steps":[],"decision_id":"d","goals":[]}]
        """#
        let items = try JSONDecoder().decode([MobileWorkReceipt].self, from: Data(wire.utf8))
        XCTAssertEqual(items.map(\.summary), ["Evidence unavailable", "Review in Decisions"])
        XCTAssertNil(items[0].goals[0].evidence(for: .audit).revision)
    }

    func testMalformedOrUnrelatedProofNeverSuppliesACommitLabel() {
        let valid = String(repeating: "e", count: 40)
        for short in ["", " ", "abcde", String(valid.dropLast()), valid + " ", " " + valid,
                      String(repeating: "0", count: 40), String(repeating: "0", count: 64),
                      String(repeating: "z", count: 40), String(repeating: "é", count: 20),
                      String(valid.dropLast()) + "\n"] {
            let invalid = projection(short, short, short, kind: .audit, guardCheck: "passed")
            XCTAssertNil(invalid.revision)
            XCTAssertEqual(invalid.lines, ["Evidence unavailable. Check the goal on your Mac."])
        }
        for stage in [MobileWorkReceipt.Goal.Stage.blocked, .stopped, .queued, .running, .unknown] {
            XCTAssertNil(projection(valid, nil, nil, stage: stage).revision)
        }
    }

    func testHistoricalLandingAndVerificationRemainDistinctFromDeployment() {
        let id = String(repeating: "f", count: 40)
        XCTAssertEqual(projection(id, nil, nil, stage: .review).lines, ["Verified"])
        XCTAssertEqual(projection(nil, id, nil).lines,
                       ["Landed", "Verification unconfirmed", "Deployment unconfirmed"])
        XCTAssertEqual(projection(id, id, nil).lines, ["Verified · Landed", "Deployment unconfirmed"])
        XCTAssertNil(projection(nil, id, nil, stage: .review).revision)
        XCTAssertEqual(projection(id, id, nil).summary, "Landed · Deployment unconfirmed")
    }

    func testGuardRecheckCannotBeInferredFromBoardOrDeployment() {
        let head = String(repeating: "2", count: 40)
        for kind in [MobileWorkReceipt.Kind.audit, .guardAll] {
            for check in [nil, "pending", "failed", "PASSED", ""] {
                let held = projection(head, head, head, kind: kind, guardCheck: check)
                XCTAssertEqual(held.summary, "Landed · Deployment unconfirmed")
                XCTAssertEqual(held.lines.last, "Deployment unconfirmed")
                XCTAssertFalse(held.lines.joined().contains("Verified"))
                XCTAssertFalse(held.lines.joined().contains("Live"))
            }
            XCTAssertEqual(projection(head, head, head, kind: kind, guardCheck: "passed").lines,
                           ["Verified · Landed · Live", "Guard recheck passed"])
        }
        XCTAssertEqual(projection(head, head, head, guardCheck: "pending").lines,
                       ["Tests passed · Landed", "Guard recheck pending", "Deployment unconfirmed"])
        XCTAssertEqual(projection(nil, nil, nil, kind: .audit, guardCheck: "passed").lines,
                       ["Guard recheck unconfirmed"])
    }

    private func reading(_ field: String) throws -> MobileWorkReceipt {
        let wire = #"{"id":"r","kind":"audit","status":"completed","steps":[],"goals":[],"vitals":\#(field)}"#
        return try JSONDecoder().decode(MobileWorkReceipt.self, from: Data(wire.utf8))
    }

    func testFieldVitalsCountEachMetricAndDistinguishZeroFromMissing() throws {
        let valid = try XCTUnwrap(reading(#"""
        {"truncated":true,"lcp_ms":{"samples":50000,"p75":926.6},
         "inp_ms":{"samples":30,"p75":0},"cls":{"samples":34,"p75":0.032}}
        """#).vitals)
        XCTAssertTrue(valid.caption.contains("Latest 50,000 events"))
        XCTAssertEqual(valid.rows.map(\.reading), ["927 ms · 50000 samples", "0 ms · 30 samples", "0.032 · 34 samples"])
        let sparse = try XCTUnwrap(reading(#"""
        {"truncated":false,"lcp_ms":{"samples":29,"p75":25},"inp_ms":{"samples":0},"cls":{"samples":1}}
        """#).vitals)
        XCTAssertFalse(sparse.caption.contains("Latest"))
        XCTAssertEqual(sparse.rows.map(\.reading), ["Too few · 29 samples", "No samples", "Too few · 1 sample"])
        let empty = try XCTUnwrap(reading(#"""
        {"truncated":false,"lcp_ms":{"samples":0},"inp_ms":{"samples":0},"cls":{"samples":0}}
        """#).vitals)
        XCTAssertTrue(empty.rows.isEmpty)
        XCTAssertTrue(empty.caption.contains("No visitor measurements"))
        XCTAssertNil(try reading("null").vitals)
    }

    func testMalformedFieldVitalsCannotInvalidateOtherReceiptData() throws {
        for invalid in [#"[]"#, #""unknown""#, #"{"truncated":"yes"}"#] {
            let receipt = try reading(invalid)
            XCTAssertEqual(receipt.id, "r")
            XCTAssertEqual(receipt.vitals?.caption, "Field measurements unavailable.")
            XCTAssertEqual(receipt.vitals?.rows.count, 0)
        }
        for invalid in [#"""
        {"truncated":false,"lcp_ms":{"samples":50001,"p75":1},"inp_ms":{"samples":-1},"cls":[]}
        """#, #"""
        {"truncated":false,"lcp_ms":{},"inp_ms":{"samples":30,"p75":"text"},"cls":null}
        """#] {
            XCTAssertEqual(try reading(invalid).vitals?.rows.map(\.reading), Array(repeating: "Unavailable", count: 3))
        }
        let invalid = try XCTUnwrap(reading(#"""
        {"truncated":false,"lcp_ms":{"samples":31,"p75":60001},
         "inp_ms":{"samples":31,"p75":-1},"cls":{"samples":31,"p75":11}}
        """#).vitals)
        XCTAssertEqual(invalid.rows.map(\.reading), Array(repeating: "Unavailable · 31 samples", count: 3))
    }

    func testIncompleteOrMacOnlyRequestsDoNotNeedADecisionID() throws {
        let wire = #"""
        [
          {"id":"1","kind":"project","project":"Aurora","status":"failed","steps":["Project not found."],"goals":[]},
          {"id":"2","kind":"audit","status":"stopped","steps":[],"goals":[]},
          {"id":"3","kind":"project","status":"pending","decision_id":null,"steps":[],"goals":[]}
        ]
        """#
        let items = try JSONDecoder().decode([MobileWorkReceipt].self, from: Data(wire.utf8))
        XCTAssertEqual(items.map(\.summary), ["Request incomplete", "Stopped", "Review on your Mac"])
        XCTAssertEqual(items.first?.steps, ["Project not found."])
    }

    func testReceiptPollBacksOffOnOldHubsAndRecovers() {
        XCTAssertEqual(MobileWorkReceipt.retryDelay(failures: 0), 4)
        XCTAssertEqual(MobileWorkReceipt.retryDelay(failures: 1), 8)
        XCTAssertEqual(MobileWorkReceipt.retryDelay(failures: 9999), 60)
        XCTAssertEqual(MobileWorkReceipt.retryDelay(failures: 1, status: 404), 60)
        XCTAssertEqual(MobileWorkReceipt.retryDelay(failures: 1, status: 405), 60)
    }

    func testSinglePassStepsFiltersByRequestIdAndPreservesBreaks() {
        var p = ReplyStreamParser()
        let other = #"data: {"type":"Message","chat_request_id":"r2","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"wrong turn"}]}}"#
        let mine1 = #"data: {"type":"Message","chat_request_id":"r1","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"first."}]}}"#
        let toolOther = #"data: {"type":"Message","chat_request_id":"r2","message":{"role":"assistant","created":0,"content":[{"type":"toolRequest","id":"t0"}]}}"#
        let toolMine = #"data: {"type":"Message","chat_request_id":"r1","message":{"role":"assistant","created":0,"content":[{"type":"toolRequest","id":"t1"}]}}"#
        let mine2 = #"data: {"type":"Message","chat_request_id":"r1","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"second."}]}}"#
        let done = #"data: {"type":"Finish","chat_request_id":"r1","reason":"stop"}"#

        XCTAssertEqual(p.steps(for: other, matchingRequestId: "r1"), [])
        XCTAssertEqual(p.steps(for: toolOther, matchingRequestId: "r1"), [])
        let s1 = p.steps(for: mine1, matchingRequestId: "r1")
        XCTAssertEqual(s1.count, 1)
        if case .delta(let d) = s1[0] {
            XCTAssertEqual(d.text, "first.")
            XCTAssertFalse(d.segmentBreak)
        } else { XCTFail("expected delta") }
        let sTool = p.steps(for: toolMine, matchingRequestId: "r1")
        XCTAssertEqual(sTool.count, 1)
        let s2 = p.steps(for: mine2, matchingRequestId: "r1")
        XCTAssertEqual(s2.count, 1)
        if case .delta(let d) = s2[0] {
            XCTAssertEqual(d.text, "second.")
            XCTAssertTrue(d.segmentBreak)
        } else { XCTFail("expected delta with segment break") }
        XCTAssertEqual(p.steps(for: done, matchingRequestId: "r1"), [.finish])
    }

    func testAdoptIdentitiesPrefersSameSlotAndMatchesDuplicatesInOrder() {
        let a = ChatBubble(role: "user", text: "ok")
        let b = ChatBubble(role: "assistant", text: "done")
        let c = ChatBubble(role: "user", text: "ok")
        var released = ChatBubble(role: "assistant", text: "done")
        released.released = true
        let prev = [a, b, c, released]

        // Shift a new row in front and repeat "ok" at index 2 (same slot as c) + index 1 (matches a).
        let incoming = [
            ChatBubble(role: "assistant", text: "new"),
            ChatBubble(role: "user", text: "ok"),
            ChatBubble(role: "user", text: "ok"),
            ChatBubble(role: "assistant", text: "done"),
            ChatBubble(role: "assistant", text: "done"),
        ]
        let adopted = ChatTranscript.adoptIdentities(incoming, from: prev)
        XCTAssertEqual(adopted[2].id, c.id, "exact same-position match must keep its slot identity")
        XCTAssertEqual(adopted[1].id, a.id, "shifted duplicate must reuse earliest unused eligible bubble")
        XCTAssertEqual(adopted[3].id, b.id, "eligible assistant row reused once")
        XCTAssertNotEqual(adopted[4].id, b.id, "cannot reuse the same previous row twice")
        XCTAssertNotEqual(adopted[4].id, released.id, "released rows must not donate identity")
    }
}
