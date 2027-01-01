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

final class ChatStartTests: XCTestCase {
    func testResolvedChatHonorsPrivacy() {
        XCTAssertEqual(ChatStart.resolve(privacyKnown: true, isPrivate: true, opening: false,
                                         busy: false, hasActions: false), .privateMedia)
        XCTAssertEqual(ChatStart.resolve(privacyKnown: true, isPrivate: false, opening: false,
                                         busy: false, hasActions: false), .conversation)
    }

    func testNoWelcomeWhileRestoringSwitchingWorkingOrWaitingForApproval() {
        XCTAssertNil(ChatStart.resolve(privacyKnown: false, isPrivate: false, opening: false,
                                       busy: false, hasActions: false))
        XCTAssertNil(ChatStart.resolve(privacyKnown: true, isPrivate: false, opening: true,
                                       busy: false, hasActions: false))
        XCTAssertNil(ChatStart.resolve(privacyKnown: true, isPrivate: false, opening: false,
                                       busy: true, hasActions: false))
        XCTAssertNil(ChatStart.resolve(privacyKnown: true, isPrivate: true, opening: false,
                                       busy: false, hasActions: true))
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
                    return (rows: rows, isPrivate: false, running: _snapshotRunning, chatState: nil)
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

    private func changeMac() {
        let defaults = UserDefaults(suiteName: "mac-change-test")!
        WatchDraft.leaveMac(defaults)
        defaults.removePersistentDomain(forName: "mac-change-test")
    }

    private func notSent(_ runner: ChatTurnRunner) -> [String] {
        runner.model.rows().map(\.text).filter { $0.hasPrefix("Your other Mac may not have received this: “") }
    }

    func testAnUnfinishedSendIsNeverGivenBackAfterTheMacChanged() async {
        let runner = make(FakeHub())
        var given: [String] = []
        runner.onRestoreDraft = { given.append($0) }
        runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
        runner.dispatch(.sent("pay it"))
        runner.dispatch(.connectionLost, session: "s1")
        changeMac()
        // The new Mac's chat of that number does not hold the message.
        runner.dispatch(.refreshRequested)
        await runner.settle()
        XCTAssertEqual(given, [])
        XCTAssertFalse(runner.model.isRunning)
        XCTAssertEqual(notSent(runner), ["Your other Mac may not have received this: “pay it”"])
        // It outlasts following the new Mac's chat, until the next send.
        runner.dispatch(.sessionSwitched("s2"))
        XCTAssertEqual(notSent(runner), ["Your other Mac may not have received this: “pay it”"])
        runner.dispatch(.sent("next"))
        XCTAssertEqual(notSent(runner), [])
    }

    func testALateEndOfAnOldSendTouchesNothingButIsQuotedOnce() {
        let runner = make(FakeHub())
        runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
        let mac = WatchDraft.macChanges
        runner.dispatch(.sent("pay it"))
        let first = runner.lastSend
        func ends() -> Bool { runner.macLeft(since: mac, send: first, unsent: "pay it", privateMedia: false) }
        XCTAssertFalse(ends())
        XCTAssertTrue(runner.model.isRunning)
        changeMac()
        XCTAssertTrue(ends())
        XCTAssertTrue(ends())
        XCTAssertEqual(notSent(runner), ["Your other Mac may not have received this: “pay it”"])
        // The owner says it again and the new Mac takes it. When the first
        // request times out, that says nothing about the message on screen.
        runner.dispatch(.sent("pay it"))
        XCTAssertNotEqual(runner.lastSend, first)
        XCTAssertTrue(ends())
        XCTAssertTrue(runner.model.isRunning, "a send to the new Mac is not ended by the old one")
        XCTAssertEqual(notSent(runner), [])
    }

    /// As it goes on screen: the words are quoted the moment the Mac changes,
    /// long before the old request gives up.
    func testWordsQuotedAtTheChangeAreNotQuotedAgainUnderANewerMessage() {
        let runner = make(FakeHub())
        runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
        let mac = WatchDraft.macChanges
        runner.dispatch(.sent("pay it"))
        let first = runner.lastSend
        changeMac()
        runner.leaveOldMac()
        XCTAssertEqual(notSent(runner), ["Your other Mac may not have received this: “pay it”"])
        runner.dispatch(.sent("pay it"))
        XCTAssertTrue(runner.macLeft(since: mac, send: first, unsent: "pay it", privateMedia: false))
        XCTAssertTrue(runner.model.isRunning)
        XCTAssertEqual(notSent(runner), [])
    }

    func testASendLeftInAnotherChatIsQuotedUnlessItWasPrivate() {
        for isPrivate in [false, true] {
            let runner = make(FakeHub())
            runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
            let mac = WatchDraft.macChanges
            runner.dispatch(.sent("pay it", privateMedia: isPrivate))
            let first = runner.lastSend
            runner.dispatch(.opened(session: "s2", rows: [], hubRunning: false))
            changeMac()
            for _ in 0..<2 {
                XCTAssertTrue(runner.macLeft(since: mac, send: first, unsent: "pay it", privateMedia: isPrivate))
            }
            XCTAssertEqual(notSent(runner),
                           isPrivate ? [] : ["Your other Mac may not have received this: “pay it”"])
        }
    }

    func testAMessageTheOldMacTookOrTheCardsOwnIsNotCalledUnsent() {
        for (approval, accepted) in [(false, true), (true, false)] {
            let runner = make(FakeHub())
            runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
            runner.dispatch(.sent("pay it", approval: approval))
            if accepted {
                runner.dispatch(.delta(ReplyDelta(text: "", thinking: "", awaitingApproval: nil, accepted: true)),
                                session: "s1")
            }
            changeMac()
            runner.leaveOldMac()
            XCTAssertFalse(runner.model.isRunning)
            XCTAssertEqual(notSent(runner), [])
        }
    }

    func testAPrivateChatsUnsentWordsStayWithIt() {
        let runner = make(FakeHub())
        runner.dispatch(.opened(session: "s1", rows: [], hubRunning: false))
        runner.dispatch(.sent("secret", privateMedia: true))
        changeMac()
        runner.leaveOldMac()
        XCTAssertEqual(notSent(runner), ["Your other Mac may not have received this: “secret”"])
        runner.dispatch(.sessionSwitched("s2"))
        XCTAssertEqual(notSent(runner), [])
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
            readChat: { _ in (rows: [ChatBubble(role: "user", text: "q"), ChatBubble(role: "assistant", text: "a")], isPrivate: false, running: nil, chatState: nil) },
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

    func testARefusedApprovalShowsTheMacsReason() throws {
        func refusal(_ status: Int, _ body: String) -> MobileDecisionResult? {
            MobileDecisionReceipt.refusal(status: status, body: Data(body.utf8))
        }
        let refused = #"{"decision":{"id":"d","status":"open"},"refused":true,"reason":"The checks failed.\u202E"}"#
        XCTAssertEqual(refusal(422, refused), .failed("The checks failed."))
        // Everything else stays the error it was.
        XCTAssertNil(refusal(422, #"{"message":"unreadable"}"#))
        XCTAssertNil(refusal(422, #"{"refused":true}"#))
        XCTAssertNil(refusal(422, #"{"reason":"no"}"#))
        XCTAssertNil(refusal(409, "This decision is already resolved."))
        XCTAssertNil(refusal(409, refused))
        XCTAssertNil(refusal(428, #"{"code":"review_required","message":"Review it first."}"#))

        let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("PermagentMobile/APIClient.swift")
        let lines = try String(contentsOf: app, encoding: .utf8).components(separatedBy: "\n")
            .map { $0.trimmingCharacters(in: .whitespaces) }
        let asked = try XCTUnwrap(lines.firstIndex(
            of: "if let refused = MobileDecisionReceipt.refusal(status: (response as? HTTPURLResponse)?.statusCode,"))
        XCTAssertEqual(lines[asked + 1], "body: data) { return refused }")
        XCTAssertEqual(lines[asked + 2], "try Self.check(response)", "before a non-2xx is thrown")
    }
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

    /// An open unblock of goal "g" unless `fields` says otherwise.
    private func unblock(_ fields: [String: Any] = [:]) throws -> OpenDecision {
        var value: [String: Any] = ["id": "d1", "status": "open", "kind": "unblock", "goal_id": "g",
                                    "detail": "It ran out of attempts."]
        value.merge(fields) { $1 }
        return try JSONDecoder().decode(OpenDecision.self, from: JSONSerialization.data(withJSONObject: value))
    }

    func testWhetherANoEndsTheGoalIsReadInAnyShape() throws {
        XCTAssertTrue(try unblock(["reject_ends_goal": true]).rejectEndsGoal)
        XCTAssertFalse(try unblock(["reject_ends_goal": false]).rejectEndsGoal)
        // An older Mac says nothing, another one something unreadable.
        XCTAssertTrue(try unblock().rejectEndsGoal)
        let odd: [Any] = [NSNull(), "no", [true], ["value": false]]
        for shape in odd {
            XCTAssertTrue(try unblock(["reject_ends_goal": shape]).rejectEndsGoal, "\(shape)")
            XCTAssertFalse(try unblock(["reject_ends_goal": shape, "goal_id": NSNull()]).rejectEndsGoal, "\(shape)")
            XCTAssertFalse(try unblock(["reject_ends_goal": shape, "kind": "approve_review"]).rejectEndsGoal, "\(shape)")
        }
    }

    func testTheMacsSentenceForApproveIsShownOnlyWhenItCanBeRead() throws {
        let wakes = ["approve": "Wakes the goal.", "reject": "Cancels it."]
        XCTAssertEqual(try unblock(["effects": wakes]).approveEffect, "Wakes the goal.")
        XCTAssertNil(try unblock().approveEffect)
        let odd: [Any] = [NSNull(), "Wakes the goal.", ["Wakes the goal."], ["approve": 3],
                          ["approve": " "], ["reject": "Cancels it."]]
        for shape in odd {
            XCTAssertNil(try unblock(["effects": shape]).approveEffect, "\(shape)")
        }
        // The tap starts a review there, which is not what the sentence says.
        XCTAssertNil(try unblock(["kind": "approve_review", "approveStartsReview": true, "effects": wakes]).approveEffect)
        // The Mac only says "Records your permission." of the phone's own requests, and starts them.
        for action in ["voice_project_work", "voice_project_audit", "voice_guard_fixes"] {
            let request = try unblock(["kind": "risk_gate", "payload": ["action_class": action], "effects": wakes])
            XCTAssertNil(request.approveEffect, action)
        }
    }

    func testEveryKindHasItsOwnNo() throws {
        func sent(_ item: OpenDecision, _ choice: MobileDecisionChoice) throws -> NSDictionary? {
            guard let body = try item.request(for: choice, matching: [item], baseURL: hub)?.httpBody else { return nil }
            return try JSONSerialization.jsonObject(with: body) as? NSDictionary
        }
        let plain = ["answer": "reject"] as NSDictionary
        let kinds: [(OpenDecision, String)] = [
            (try unblock(["kind": "approve_review"]), "Send back"),
            (try unblock(["reject_ends_goal": false]), "Decline"),
            (try unblock(["goal_id": NSNull()]), "Decline"),
            (try decision("other"), "Decline"),
        ]
        for (item, label) in kinds {
            XCTAssertEqual(item.declineLabel, label)
            XCTAssertEqual(try sent(item, .reject), plain, label)
            XCTAssertNil(try sent(item, .endGoal), label)
        }

        let stuck = try unblock(["reject_ends_goal": true])
        XCTAssertEqual(stuck.declineLabel, "Cancel goal…")
        XCTAssertNil(try sent(stuck, .reject), "never without the question")
        XCTAssertEqual(try sent(stuck, .endGoal), ["answer": "reject", "endGoal": true] as NSDictionary)
        XCTAssertEqual(try sent(stuck, .approveAfterReview), ["answer": "approve"] as NSDictionary)
        // The goal went on while the question was up.
        let moved = try unblock(["reject_ends_goal": false])
        XCTAssertNil(try stuck.request(for: .endGoal, matching: [moved], baseURL: hub))

        // A security fix in review is declined for good, never sent back.
        let fix = try unblock(["kind": "approve_review", "reject_ends_goal": true])
        XCTAssertEqual(fix.declineLabel, "Decline fix…")
        XCTAssertNil(try sent(fix, .reject), "never without the question")
        XCTAssertEqual(try sent(fix, .endGoal), ["answer": "reject", "endGoal": true] as NSDictionary)
    }

    func testTheQuestionSaysWhatTheNoDoes() throws {
        let fix = try unblock(["kind": "approve_review", "reject_ends_goal": true])
        XCTAssertTrue(fix.declinesFix)
        XCTAssertEqual(fix.endQuestion, "Decline this security fix?")
        XCTAssertEqual(fix.endLabel, "Decline fix")
        XCTAssertEqual(fix.cancelGoalWarning, "It won't be offered again. The branch stays on your Mac.")
        let stuck = try unblock(["reject_ends_goal": true])
        XCTAssertFalse(stuck.declinesFix)
        XCTAssertEqual(stuck.endQuestion, "Cancel this goal?")
        XCTAssertEqual(stuck.endLabel, "Cancel goal")
        XCTAssertFalse(try unblock(["kind": "approve_review", "reject_ends_goal": false]).declinesFix)
        XCTAssertFalse(try unblock(["kind": "approve_review"]).declinesFix)
    }

    func testTheQuestionNamesTheGoalWhenItHasATitle() throws {
        let warning = "It stops for good and can't be resumed. Its branch and history stay on your Mac."
        XCTAssertEqual(try unblock().cancelGoalWarning, warning)
        XCTAssertEqual(try unblock(["goal_title": "  "]).cancelGoalWarning, warning)
        XCTAssertEqual(try unblock(["goal_title": "Add CSV export"]).cancelGoalWarning, "“Add CSV export”\n\(warning)")
    }

    func testOnlyACancelledGoalCountsAsCancelled() throws {
        func result(_ choice: MobileDecisionChoice, effect: String?,
                    declinesFix: Bool = false) throws -> MobileDecisionResult {
            let answer = ["id": "d", "status": "answered", "answer": "reject"]
            let wire = try JSONSerialization.data(withJSONObject: ["decision": answer, "effect": effect as Any? ?? NSNull()])
            return try JSONDecoder().decode(MobileDecisionReceipt.self, from: wire)
                .result(for: "d", choice: choice, status: 200, declinesFix: declinesFix)
        }
        for cancelled in ["goal cancelled at your request", "goal was already cancelled"] {
            XCTAssertEqual(try result(.endGoal, effect: cancelled), .answered(cancelled))
            guard case .failed = try result(.approveAfterReview, effect: cancelled) else {
                return XCTFail("A no cannot confirm an approval")
            }
        }
        // Another answer sent the goal back to work first, or nothing ran yet.
        XCTAssertEqual(try result(.endGoal, effect: "answer recorded"),
                       .failed("The goal was not cancelled: answer recorded."))
        XCTAssertEqual(try result(.endGoal, effect: nil),
                       .failed("Your Mac hasn’t confirmed that the goal is cancelled. Check Decisions."))
        // A plain no promises nothing about the goal.
        XCTAssertEqual(try result(.reject, effect: "answer recorded"), .answered("answer recorded"))

        // A security fix counts as declined only by the Mac's sentence for it.
        let declined = "security fix declined: archived, and it will not be offered again"
        XCTAssertEqual(try result(.endGoal, effect: declined, declinesFix: true), .answered(declined))
        XCTAssertEqual(try result(.endGoal, effect: "goal already advanced out of Review", declinesFix: true),
                       .failed("The fix was not declined: goal already advanced out of Review."))
        XCTAssertEqual(try result(.endGoal, effect: nil, declinesFix: true),
                       .failed("Your Mac hasn’t confirmed that the fix is declined. Check Decisions."))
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

/// "Allow with Face ID": when a tool did not run for want of the owner.
final class OwnerPresenceTests: XCTestCase {
    private func item(_ action: String?, _ actionId: String? = nil, id: String = "t1") -> String {
        let field = (action.map { #","action":"# + $0 } ?? "") + (actionId.map { #","action_id":"# + $0 } ?? "")
        return #"{"type":"toolResponse","id":"\#(id)","toolResult":{"status":"success","value":{"content":[{"type":"text","text":"NOT RUN"}],"structuredContent":{"needs_owner_presence":true\#(field)},"isError":true}}}"#
    }

    /// Action and id as JSON, so escapes stay escapes.
    private func result(_ calls: [(String?, String?)], role: String = "user") -> String {
        let items = calls.enumerated().map { item($1.0, $1.1, id: "t\($0)") }.joined(separator: ",")
        return #"{"type":"Message","message":{"role":"\#(role)","created":0,"content":[\#(items)]}}"#
    }

    private func heard(_ json: String) -> [BlockedAction] {
        var parser = ReplyStreamParser()
        return parser.steps(for: "data: " + json).flatMap { step -> [BlockedAction] in
            if case .delta(let d) = step { d.blockedActions } else { [] }
        }
    }

    private func row(_ text: String?, _ ids: String...) -> BlockedAction {
        var out = BlockedAction(text)
        out.ids = ids
        return out
    }

    func testTheStreamCarriesLinesAndIdsInOrder() {
        let frame = result([(#""Run b""#, #""1""#), (#""Run a""#, #""2""#), (#""Run b""#, #""3""#), (#""Run b""#, #""1""#)])
        XCTAssertEqual(heard(frame), [row("Run b", "1", "3"), row("Run a", "2")], "same text, one row, both ids")
        XCTAssertEqual(heard(result([(#""Run a""#, #""9""#)], role: "assistant")), [row("Run a", "9")])
        XCTAssertEqual(heard(#"{"type":"Message","message":{"role":"user","created":0,"content":[{"type":"toolResponse","id":"t","toolResult":{"status":"success","value":{"content":[],"structuredContent":{"needs_owner_presence":false,"action":"x","action_id":"1"}}}}]}}"#), [])
    }

    func testAMissingOrUnreadableFieldStillAsks() {
        for bad in [nil, "7", "null", #""""#] {
            XCTAssertEqual(heard(result([(#""Run a""#, bad)])), [row("Run a")], "\(bad ?? "absent")")
            // Without a line there is nothing seen, so no id is offered.
            XCTAssertEqual(heard(result([(bad, #""1""#)])), [row(nil)], "\(bad ?? "absent")")
        }
        XCTAssertEqual(row(nil).line, "A change it didn’t describe")
    }

    func testEveryNewLineStaysVisible() {
        XCTAssertEqual(row("git status\nrm -rf x").text, "git status ⏎ rm -rf x")
        XCTAssertEqual(row("a\r\nb\rc\u{2028}d\u{2029}e\u{85}f\tg").text, "a ⏎ b ⏎ c ⏎ d ⏎ e ⏎ f g")
        XCTAssertFalse(row("a\nb\tc").stripped)
    }

    func testStrippedCharactersAreSaidSo() {
        let got = heard(result([(#""Delete \u202Egnp.exe\u202C \u2066a\u2069\u200Bb\u0007c""#, #""1""#)]))
        XCTAssertEqual(got.map(\.text), ["Delete gnp.exe abc"])
        XCTAssertEqual(got.map(\.stripped), [true])
        XCTAssertFalse(row("plain").stripped)
        // A clean line and a doctored one that looks like it are two rows.
        XCTAssertEqual(BlockedActions.merged([row("ab"), row("a\u{200B}b")]).count, 2)
        // A markdown link stays exactly as written; the card draws it verbatim.
        XCTAssertEqual(row("[safe](http://evil.example)").text, "[safe](http://evil.example)")
    }

    func testAnOddToolResultNeverCostsTheFrameItsText() {
        for odd in [#""x""#, #"{"status":"error","error":"no"}"#, #"{"status":"success","value":[]}"#,
                    #"{"status":"success","value":{"structuredContent":[1]}}"#, "null"] {
            var parser = ReplyStreamParser()
            let got = parser.steps(for: #"data: {"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"Hi"},{"type":"toolResponse","id":"t","toolResult":\#(odd)}]}}"#)
            guard case .delta(let d) = got.first else { return XCTFail("lost the text for \(odd)") }
            XCTAssertEqual(d.text, "Hi")
            XCTAssertEqual(d.blockedActions, [])
        }
    }

    private func blocked(_ actions: [BlockedAction]) -> TurnEvent {
        .delta(ReplyDelta(text: "", thinking: "", awaitingApproval: nil, blockedActions: actions))
    }

    private let answer = [ChatBubble(role: "user", text: "rename it"), ChatBubble(role: "assistant", text: "I need your OK.")]

    private func finished(_ batches: [[BlockedAction]]) -> ChatTurnModel {
        var model = ChatTurnModel()
        model.apply(.sessionSwitched("s"))
        model.apply(.sent("rename it"))
        for batch in batches { model.apply(blocked(batch)) }
        model.apply(.finished)
        model.apply(.transcriptLoaded(token: model.fetchSeq, rows: answer, hubRunning: false))
        return model
    }

    private func approve(_ rows: [BlockedAction], whole: Bool = false, current: [BlockedAction]? = nil,
                         running: Bool = false, method: String = "Face ID", opened: Bool = true,
                         shownState: String? = "v1", latestState: String? = "v1",
                         unshown: Bool = false) -> ReplyApproval? {
        BlockedActions.approval(
            whole: whole,
            consent: CardConsent(shown: rows, openedList: opened ? rows : nil, openedRows: opened ? rows : []),
            current: current ?? rows, running: running, method: method,
            shownState: shownState, latestState: latestState, unshown: unshown)
    }

    func testSeveralResultsInOneTurnAccumulate() {
        var model = ChatTurnModel()
        model.apply(.sessionSwitched("s"))
        model.apply(.sent("rename it"))
        model.apply(blocked([row("a", "1"), row("b", "2")]))
        XCTAssertEqual(model.blockedActions, [row("a", "1"), row("b", "2")])
        XCTAssertTrue(model.isRunning, "the card's buttons stay off until this ends")
        XCTAssertNil(approve(model.blockedActions, running: model.isRunning))
        XCTAssertNil(approve(model.blockedActions, whole: true, running: model.isRunning))
        model = finished([[row("a", "1")], [row("a", "2"), row("b", "3")]])
        XCTAssertEqual(model.blockedActions, [row("a", "1", "2"), row("b", "3")])
    }

    func testUpToThreeRowsShowAndTheRestOpenInPlace() {
        let five = ["a", "b", "c", "d", "e"].map { row($0, $0) }
        for (count, folded) in [(1, 0), (3, 0), (4, 1), (5, 2)] {
            XCTAssertEqual(BlockedActions.hidden(Array(five.prefix(count)), opened: nil), folded, "\(count)")
        }
        XCTAssertEqual(BlockedActions.hidden(five, opened: five), 0)
        XCTAssertEqual(BlockedActions.hidden(five + [row("f")], opened: five), 3, "a changed list folds again")
    }

    func testALongActionIsKeptWholeAndMustBeOpened() {
        let long = "Run a command: " + String(repeating: "x", count: 1985)
        let got = heard(result([(#""\#(long)""#, #""1""#)]))
        XCTAssertEqual(got.map(\.text), [long], "2,000 characters, none cut")
        XCTAssertTrue(BlockedActions.folds(got[0]))
        XCTAssertFalse(BlockedActions.folds(row(String(repeating: "x", count: 240))))
        XCTAssertTrue(BlockedActions.unseen(got, openedList: nil, openedRows: []))
        XCTAssertFalse(BlockedActions.unseen(got, openedList: nil, openedRows: got))
        XCTAssertTrue(BlockedActions.unseen([row(long, "2")], openedList: nil, openedRows: got), "a changed row folds again")
        // A long row among those behind "and N more" counts too.
        let four = [row("a"), row("b"), row("c"), row(long)]
        XCTAssertTrue(BlockedActions.unseen(four, openedList: four, openedRows: []))
        let sent = approve(got)!.text.split(separator: "\n")[1]
        XCTAssertEqual(sent.count, 200)
        XCTAssertTrue(sent.hasSuffix("…"))
        XCTAssertEqual(approve(got)!.actionIds, ["1"])
        // Not opened, not allowed: by the follow-up itself, not only the button.
        for whole in [false, true] {
            XCTAssertNil(approve(got, whole: whole, opened: false))
            XCTAssertNil(approve(four, whole: whole, opened: false))
        }
    }

    private func approved(_ row: BlockedAction) -> [ApprovedAction] {
        row.ids.map { ApprovedAction(id: $0, sha256: row.sha256) }
    }

    func testTheFollowUpNamesAndCarriesWhatWasShown() {
        let rows = [row("Run a", "1", "2"), row("too long to show"), row("Run b", "3")]
        XCTAssertEqual(approve(rows), ReplyApproval(
            text: "Go ahead, I approved this with Face ID:\nRun a (2 times)\nRun b",
            actions: approved(rows[0]) + approved(rows[2])))
        XCTAssertEqual(approve(rows, whole: true, method: "Touch ID"), ReplyApproval(
            text: "Go ahead with the whole request, I approved it with Touch ID.", actions: nil, chatState: "v1"))
        // No id at all: only the whole request.
        XCTAssertNil(approve([row("a")]))
        XCTAssertNotNil(approve([row("a")], whole: true))
    }

    func testTheHashIsOfTheStringAsItArrived() {
        // Cleaned for the screen, hashed as received.
        let raw = "Run a command: a\u{200B}b\n  c  "
        let got = BlockedAction(raw, id: "1")
        XCTAssertNotEqual(got.text, raw)
        XCTAssertEqual(got.raw, raw)
        XCTAssertEqual(BlockedAction("abc", id: "1").sha256,
                       "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        XCTAssertNotEqual(got.sha256, BlockedAction(got.text, id: "1").sha256)
        // The Mac's tests read the same file.
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("Fixtures/approval_proof_vector.json")
        let v = try? JSONDecoder().decode([String: String].self, from: Data(contentsOf: url))
        XCTAssertEqual(BlockedAction(v?["approved_action"], id: "1").sha256, v?["approved_action_sha256"])
    }

    func testOnlyTheVerySameStringIsOneRowAndItSaysHowManyTimes() {
        let pay = BlockedActions.merged(["1", "2", "3"].map { BlockedAction("./pay-invoice 42", id: $0) })
        XCTAssertEqual(pay.map(\.countLabel), ["3 times"])
        XCTAssertNil(BlockedAction("./pay-invoice 42", id: "1").countLabel)
        // Lines that read alike after cleaning, and two spellings of one
        // letter, stay apart, each with its own hash.
        for (a, b) in [("Edit a\tb", "Edit a b"), ("Edit x", "Edit x "), ("a\u{200B}", "a\u{200C}"),
                       ("caf\u{E9}", "cafe\u{301}")] {
            let rows = BlockedActions.merged([BlockedAction(a, id: "1"), BlockedAction(b, id: "2")])
            XCTAssertEqual(rows.count, 2, "\(a.debugDescription) \(b.debugDescription)")
            XCTAssertNotEqual(rows[0].sha256, rows[1].sha256)
        }
        // A call without an id never hides inside one that has one.
        let mixed = BlockedActions.merged([BlockedAction("a", id: "1"), BlockedAction("a")])
        XCTAssertEqual(mixed.map(\.ids), [["1"], []])
    }

    func testRightToLeftNamesKeepTheirOrderAndMarksCannotPileUp() {
        let command = "Run a command: mv \u{5E9}\u{5DC} \u{5E2}\u{5D5}"
        XCTAssertEqual(BlockedAction(command).display,
                       "\u{200E}Run a command: mv \u{2068}\u{5E9}\u{5DC}\u{2069} \u{2068}\u{5E2}\u{5D5}\u{2069}")
        XCTAssertEqual(BlockedAction("mv a b").display, "mv a b")
        let pile = BlockedAction("a" + String(repeating: "\u{301}", count: 30) + "b", id: "1")
        XCTAssertEqual(pile.text.unicodeScalars.count, 2 + BlockedAction.markLimit)
        XCTAssertTrue(pile.stripped)
    }

    func testNothingIsSentWhenTheListChangedWhileThePromptWasUp() {
        for now in [[row("a", "1"), row("b", "2")], [row("b", "1")], [], [row("a", "2")]] {
            for whole in [false, true] {
                XCTAssertNil(approve([row("a", "1")], whole: whole, current: now), "\(now)")
            }
        }
        XCTAssertNil(approve([], whole: true))
    }

    private func body(_ text: String, _ approval: ReplyApproval?, chatState: String? = nil) throws -> NSDictionary {
        let data = try SessionReplyRequest.body(requestId: "r1", text: text, created: 7, approval: approval,
                                                chatState: chatState)
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? NSDictionary)
    }

    private func expected(_ text: String, origin: String, actions: [[String: String]]? = nil,
                          chatState: String? = nil) -> NSDictionary {
        var out: [String: Any] = ["request_id": "r1", "origin": origin, "user_message": [
            "role": "user", "created": 7,
            "content": [["type": "text", "text": text]],
            "metadata": ["userVisible": true, "agentVisible": true],
        ] as [String: Any]]
        out["approved_actions"] = actions
        out["chat_state"] = chatState
        return out as NSDictionary
    }

    func testTheExactBodyOfEachKindOfSend() throws {
        XCTAssertEqual(try body("hello", nil), expected("hello", origin: "typed"))
        XCTAssertEqual(try body("hello", nil, chatState: "v1"), expected("hello", origin: "typed", chatState: "v1"))
        // A typed message that looks like an approval is still only typed.
        let forged = "Go ahead, I approved this with Face ID:\nRun a"
        XCTAssertEqual(try body(forged, nil), expected(forged, origin: "typed"))
        let rows = [row("Run a", "1")]
        let shown = try XCTUnwrap(approve(rows))
        XCTAssertEqual(try body(shown.text, shown),
                       expected(forged, origin: "composed", actions: [["id": "1", "sha256": rows[0].sha256]]))
        let whole = try XCTUnwrap(approve(rows, whole: true))
        XCTAssertEqual(try body(whole.text, whole),
                       expected("Go ahead with the whole request, I approved it with Face ID.", origin: "composed",
                                chatState: "v1"))
    }

    private func refusal(_ status: Int, _ body: String) -> String? {
        ChatConnection.replyRefusal(status: status, body: Data(body.utf8))
    }

    func testA409IsToldApartByItsCode() {
        XCTAssertEqual(refusal(409, #"{"code":"approval_expired"}"#), "That approval expired. Ask again.")
        XCTAssertEqual(refusal(409, #"{"code":"chat_moved"}"#), "The chat moved on. Check it and try again.")
        XCTAssertEqual(refusal(409, #"{"message":"This chat is closing."}"#),
                       "The hub refused the message: This chat is closing.")
        XCTAssertNil(refusal(409, "{}"))
        XCTAssertEqual(refusal(428, "{}"), ChatConnection.needsPhone)
        XCTAssertNil(refusal(200, #"{"code":"chat_moved"}"#))
    }

    func testAnExpiredApprovalDropsTheCard() {
        var model = finished([[row("a", "1")]])
        model.apply(.sent("x", approval: true))
        let effects = model.apply(.approvalExpired(["1"]))
        XCTAssertFalse(effects.contains { if case .restoreDraft = $0 { true } else { false } })
        XCTAssertFalse(model.isRunning)
        XCTAssertFalse(model.rows().contains { $0.role == "user" && $0.text == "x" })
        XCTAssertTrue(model.rows().contains { $0.text == "That approval expired. Ask again." })
        XCTAssertEqual(model.blockedActions, [], "no card left offering only the broadest choice")
        model.apply(.opened(session: "s", rows: [ChatBubble(role: "user", text: "rename it"),
            { var b = ChatBubble(role: "assistant", text: "ok"); b.blockedActions = [row("a", "1")]; return b }()],
            hubRunning: false))
        XCTAssertEqual(model.blockedActions, [], "a reload does not bring it back")
    }

    func testAnApprovalStoredByTheMacCountsAsSent() throws {
        let rows = [row("a  b", "1"), row("c", "2")]
        let text = try XCTUnwrap(approve(rows)).text
        var model = finished([rows])
        model.apply(.sent(text, approval: true))
        model.apply(.connectionLost)
        model.apply(.transcriptLoaded(token: model.fetchSeq, rows: answer + [ChatBubble(role: "user", text: text)],
                                      hubRunning: false))
        XCTAssertFalse(model.rows().contains { $0.text.hasPrefix("Not sent") })
        XCTAssertEqual(model.blockedActions, [])
    }

    func testAChatOpenedWhileTheMacRunsATurnCannotBeAllowed() {
        var model = ChatTurnModel()
        model.apply(.opened(session: "s", rows: answer, hubRunning: true))
        XCTAssertTrue(model.isRunning)
        XCTAssertEqual(model.blockedActions, [])
    }

    func testAnApprovalThatNeverLeftKeepsTheCardAndNeverBecomesADraft() {
        var model = finished([[row("a", "1")]])
        model.apply(.sent("y", approval: true))
        XCTAssertEqual(model.blockedActions, [])
        model.apply(.notSent("Not sent."))
        XCTAssertEqual(model.blockedActions, [row("a", "1")])

        for approval in [true, false] {
            var lost = ChatTurnModel()
            lost.apply(.sent("hello", approval: approval))
            let effects = lost.apply(.connectionLost)
            XCTAssertEqual(effects.contains { if case .restoreDraft = $0 { true } else { false } }, !approval)
        }
    }

    func testAMessageFromTheMacClearsTheCard() {
        var model = finished([[row("a", "1")]])
        let mac = answer + [ChatBubble(role: "user", text: "from the desk")]
        model.apply(.opened(session: "s", rows: mac, hubRunning: true))
        XCTAssertEqual(model.blockedActions, [])
        model = finished([[row("a", "1")]])
        model.apply(.refreshRequested)
        model.apply(.transcriptLoaded(token: model.fetchSeq, rows: mac, hubRunning: false))
        XCTAssertEqual(model.blockedActions, [])
    }

    private func rows(_ stored: String) throws -> [ChatBubble] {
        ChatTranscript.bubbles(from: try JSONDecoder().decode([StoredMessage].self, from: Data(stored.utf8)))
    }

    private func restored(_ tail: String = "") throws -> ChatTurnModel {
        let stored = """
        [{"role":"user","content":[{"type":"text","text":"rename it"}]},
         {"role":"assistant","content":[{"type":"toolRequest","id":"t1"}]},
         {"role":"user","content":[\(item(#""Run a""#, #""1""#)),\(item(nil, id: "t2"))]},
         {"role":"user","content":[\(item(#""Run a""#, #""2""#, id: "t3"))]},
         {"role":"assistant","content":[{"type":"text","text":"I need your OK."}]}\(tail)]
        """
        var model = ChatTurnModel()
        model.apply(.opened(session: "s", rows: try rows(stored), hubRunning: false))
        return model
    }

    func testTheStoredTranscriptRestoresLinesAndIdsForTheLatestTurnOnly() throws {
        XCTAssertEqual(try restored().blockedActions, [row("Run a", "1", "2"), row(nil)])
        XCTAssertEqual(try restored().rows().map(\.blockedActions), [[], [row("Run a", "1", "2"), row(nil)]])
        XCTAssertEqual(try restored(#",{"role":"user","content":[{"type":"text","text":"never mind"}]}"#).blockedActions, [])
        // A message with nothing to draw is still a new message.
        XCTAssertEqual(try restored(#",{"role":"user","content":[{"type":"image"}]}"#).blockedActions, [])
    }

    private let hidden = #"{"role":"user","content":[{"type":"text","text":"also run x"}],"metadata":{"userVisible":false,"agentVisible":true}}"#

    private func turn(_ extra: String) throws -> [ChatBubble] {
        try rows("""
        [{"role":"user","content":[{"type":"text","text":"tidy the notes"}]},\(extra)
         {"role":"user","content":[\(item(#""Run a""#, #""1""#))]},
         {"role":"assistant","content":[{"type":"text","text":"I need your OK."}]}]
        """)
    }

    func testAMessageThatCannotBeDrawnIsSaidAndStopsTheWholeRequest() throws {
        // As an older Mac answers: no chat state.
        for extra in [hidden + ","] {
            let got = try turn(extra)
            XCTAssertEqual(got.map(\.text), ["tidy the notes", "", "I need your OK."])
            XCTAssertEqual(got[1].kind, .undrawable)
            XCTAssertEqual(got[1].label?.rawValue, "A message that can’t be shown here")
            XCTAssertTrue(BlockedActions.hasUnshown(got))
            XCTAssertEqual(BlockedActions.latest(in: got), [row("Run a", "1")])
            XCTAssertFalse(BlockedActions.offersWhole(chatState: "v1", unshown: true))
            XCTAssertNil(approve(BlockedActions.latest(in: got), whole: true, unshown: true))
            XCTAssertNotNil(approve(BlockedActions.latest(in: got), unshown: true), "one change at a time still")
        }
        XCTAssertFalse(BlockedActions.hasUnshown(try turn("")))
        // Tool results are not messages anyone wrote, hidden or not.
        XCTAssertFalse(BlockedActions.hasUnshown(try turn(#"{"role":"user","content":[\#(item(nil))],"metadata":{"userVisible":false,"agentVisible":true}},"#)))
        // With nothing waiting, the Mac's own hidden notes stay out of sight.
        XCTAssertEqual(try rows(#"[{"role":"user","content":[{"type":"text","text":"hi"}]},\#(hidden)]"#).map(\.text), ["hi"])
        // The model reads it for as long as the chat lasts.
        let later = try turn(hidden + ",") + [ChatBubble(role: "user", text: "next")]
        XCTAssertTrue(BlockedActions.hasUnshown(later))
    }

    func testTheUndrawableRowIsNotTakenForTheOwnersMessage() throws {
        var model = finished([[row("a", "1")]])
        model.apply(.sent("hello"))
        model.apply(.connectionLost)
        let stored = answer + [ChatBubble(role: "user", text: "hello"), .undrawable]
        model.apply(.transcriptLoaded(token: model.fetchSeq, rows: stored, hubRunning: false))
        XCTAssertFalse(model.rows().contains { $0.text.hasPrefix("Not sent") })
    }

    /// A runner whose Mac answers with `mac`, showing `shown` at state v1.
    @MainActor
    private func runner(shown: [ChatBubble], mac: MacChat) -> ChatTurnRunner {
        let runner = ChatTurnRunner(services: ChatTurnServices(
            readChat: { _ in
                await mac.duringRead?()
                return mac.read()
            },
            isRunning: { _ in false },
            events: { _ in AsyncThrowingStream { $0.finish() } },
            sleep: { _ in }))
        runner.dispatch(.opened(session: "s", rows: shown, hubRunning: false, chatState: "v1"))
        return runner
    }

    private var waitingRows: [ChatBubble] {
        var reply = ChatBubble(role: "assistant", text: "I need your OK.")
        reply.blockedActions = [row("Run a", "1")]
        return [ChatBubble(role: "user", text: "rename it"), reply]
    }

    @MainActor
    private func tap(_ runner: ChatTurnRunner, whole: Bool = false,
                     unlock: () async throws -> Int = { 7 }) async throws -> String {
        let shown = runner.model.blockedActions
        switch try await runner.approveFromCard(CardConsent(shown: shown), whole: whole, chat: "s",
                                                method: "Face ID", unlock: unlock) {
        case .send(let approval, let ticket): return "send \(ticket) \(approval.chatState ?? "ids")"
        case .moved: return "moved"
        case .abandoned: return "abandoned"
        }
    }

    @MainActor
    func testTheCardSendsOnlyWhatIsStillThere() async throws {
        let same = MacChat(waitingRows)
        var got = try await tap(runner(shown: waitingRows, mac: same))
        XCTAssertEqual(got, "send 7 ids")
        XCTAssertEqual(same.reads, 1, "read again after Face ID")
        got = try await tap(runner(shown: waitingRows, mac: MacChat(waitingRows)), whole: true)
        XCTAssertEqual(got, "send 7 v1")

        // The chat changed: whole and one by one both wait.
        let moved = waitingRows + [ChatBubble(role: "user", text: "from the desk")]
        let after = runner(shown: waitingRows, mac: MacChat(moved, state: "v2"))
        got = try await tap(after)
        XCTAssertEqual(got, "moved")
        XCTAssertEqual(after.model.rows().last?.text, "from the desk", "the new state is shown")
        // Same card, new state: only a whole request cares.
        got = try await tap(runner(shown: waitingRows, mac: MacChat(waitingRows, state: "v2")), whole: true)
        XCTAssertEqual(got, "moved")
        got = try await tap(runner(shown: waitingRows, mac: MacChat(waitingRows, running: true)))
        XCTAssertEqual(got, "moved")
        got = try await tap(runner(shown: waitingRows, mac: MacChat(waitingRows, state: nil)), whole: true)
        XCTAssertEqual(got, "moved")
    }

    @MainActor
    func testTheCardDoesNothingOnceTheOwnerIsElsewhere() async throws {
        let mac = MacChat(waitingRows)
        let runner = runner(shown: waitingRows, mac: mac)
        var got = try await tap(runner) {
            runner.dispatch(.opened(session: "other", rows: waitingRows, hubRunning: false, chatState: "v1"))
            return 7
        }
        XCTAssertEqual(got, "abandoned")
        XCTAssertEqual(mac.reads, 0)
        // And while the chat is being read again.
        let slow = MacChat(waitingRows)
        let second = self.runner(shown: waitingRows, mac: slow)
        slow.duringRead = { await MainActor.run { second.dispatch(.sessionSwitched("other")) } }
        got = try await tap(second)
        XCTAssertEqual(got, "abandoned")
    }

    @MainActor
    private func typed(_ runner: ChatTurnRunner, live: Int?, clear: Bool = false, key: Int? = 9,
                       text: String = "hi") async throws -> String {
        switch try await runner.checkTypedSend(chat: "s", text: text, needsProof: clear, live: { live }, unlock: { key }) {
        case .unsigned: "unsigned"
        case .needsKey: "needs key"
        case .unshown: "unshown"
        case .signed(let ticket, let state): "signed \(ticket) \(state)"
        case .moved: "moved"
        case .abandoned: "abandoned"
        }
    }

    /// A model that runs its own tools: the Mac refuses the unsigned message,
    /// and Send asks for Face ID until a signed one gets through.
    @MainActor
    func testARefusedUnsignedMessageAsksUntilASignedOneIsAccepted() {
        let runner = runner(shown: waitingRows, mac: MacChat(waitingRows))
        XCTAssertFalse(runner.needsProof(chat: "s", isClear: false))
        XCTAssertTrue(runner.needsProof(chat: "s", isClear: true))
        refuse(runner)
        XCTAssertTrue(runner.needsProof(chat: "s", isClear: false))
        XCTAssertTrue(runner.needsProof(chat: "s", isClear: false), "a cancelled check asks again")
        XCTAssertFalse(runner.needsProof(chat: "other", isClear: false), "never in another chat")
        runner.noteAccepted(chat: "s", signed: false)
        runner.noteAccepted(chat: "other", signed: true)
        XCTAssertTrue(runner.needsProof(chat: "s", isClear: false))
        runner.noteAccepted(chat: "s", signed: true)
        XCTAssertFalse(runner.needsProof(chat: "s", isClear: false))
    }

    @MainActor
    private func refuse(_ runner: ChatTurnRunner, chat: String = "s") {
        runner.dispatch(.sent("hello"))
        XCTAssertEqual(runner.refused(ChatConnection.needsPhone, chat: chat, approval: false, cardIds: [],
                                      method: "Face ID"), .said)
    }

    /// Refusal, second tap, Face ID, signed send: the whole way.
    @MainActor
    func testTheSecondTapAfterARefusalSendsSignedWithTheRightState() async throws {
        let existing: [ChatBubble] = waitingRows
        for (shown, state) in [(existing, "v1"), ([ChatBubble](), nil as String?)] {
            let runner = ChatTurnRunner(services: ChatTurnServices(
                readChat: { _ in (shown, false, false, "v1") },
                isRunning: { _ in false },
                events: { _ in AsyncThrowingStream { $0.finish() } },
                sleep: { _ in }))
            if let state {
                runner.dispatch(.opened(session: "s", rows: shown, hubRunning: false, chatState: state))
            } else {
                // A brand-new chat: nothing read yet, and no id until the send.
                runner.dispatch(.sent("hello"))
                runner.dispatch(.sessionResolved("s"))
                XCTAssertNil(runner.model.chatState)
            }
            if state != nil { runner.dispatch(.sent("hello")) }
            XCTAssertNil(runner.model.chatState, "not known while it is on its way")
            XCTAssertEqual(runner.refused(ChatConnection.needsPhone, chat: "s", approval: false, cardIds: [],
                                          method: "Face ID"), .said)
            XCTAssertEqual(runner.model.chatState, state)
            XCTAssertEqual(runner.model.rows().last?.text, "Not sent: this needs Face ID. Tap Send again to allow it.")

            var prompted = 0
            let outcome = try await runner.checkTypedSend(
                chat: "s", text: "hi", needsProof: runner.needsProof(chat: "s", isClear: false),
                live: { nil as Int? }, unlock: { prompted += 1; return 9 })
            guard case .signed(let ticket, let chatState) = outcome else { return XCTFail("\(outcome)") }
            XCTAssertEqual([ticket, prompted], [9, 1])
            XCTAssertEqual(chatState, "v1")
            let sent = try body("hello", nil, chatState: chatState)
            XCTAssertEqual(sent["chat_state"] as? String, "v1")
        }
    }

    @MainActor
    func testARefusedWholeRequestKeepsItsButton() {
        let runner = runner(shown: waitingRows, mac: MacChat(waitingRows))
        for message in ["send failed", ChatConnection.needsPhone] {
            runner.dispatch(.sent("Go ahead", approval: true))
            runner.dispatch(.notSent(message))
            XCTAssertEqual(runner.model.chatState, "v1")
        }
        // A card's refusal is not a typed message's: typing does not prompt.
        runner.dispatch(.sent("Go ahead", approval: true))
        XCTAssertNil(runner.refused(ChatConnection.needsPhone, chat: "s", approval: true, cardIds: ["1"],
                                    method: "Face ID"))
        XCTAssertFalse(runner.needsProof(chat: "s", isClear: false))
    }

    @MainActor
    func testATypedMessageIsSignedOnlyForTheChatOnScreen() async throws {
        let mac = MacChat(waitingRows)
        var got = try await typed(runner(shown: waitingRows, mac: mac), live: nil)
        XCTAssertEqual(got, "unsigned")
        XCTAssertEqual(mac.reads, 0)
        got = try await typed(runner(shown: waitingRows, mac: mac), live: 3)
        XCTAssertEqual(got, "signed 3 v1")
        let after = runner(shown: waitingRows, mac: MacChat(waitingRows + [ChatBubble(role: "user", text: "desk")], state: "v2"))
        got = try await typed(after, live: 3)
        XCTAssertEqual(got, "moved")
        XCTAssertEqual(after.model.chatState, "v2")
        // An older Mac says nothing about the chat: unsigned.
        got = try await typed(runner(shown: waitingRows, mac: MacChat(waitingRows, state: nil)), live: 3)
        XCTAssertEqual(got, "unsigned")
        // Clearing asks for Face ID, or says the phone cannot.
        got = try await typed(runner(shown: waitingRows, mac: mac), live: nil, clear: true)
        XCTAssertEqual(got, "signed 9 v1")
        got = try await typed(runner(shown: waitingRows, mac: mac), live: nil, clear: true, key: nil)
        XCTAssertEqual(got, "needs key")
    }

    /// The Watch cannot be asked for Face ID, so its replies are never signed.
    /// The relay is not in this target; its source is read instead.
    func testTheWatchRelaySendsUnsigned() throws {
        let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("PermagentMobile")
        let relay = try String(contentsOf: app.appendingPathComponent("HubWatchRelay.swift"), encoding: .utf8)
        let calls = relay.components(separatedBy: "replyStream(").dropFirst()
        XCTAssertEqual(calls.count, 1)
        // The whole argument list, however many lines it takes.
        var depth = 1
        let arguments = String(try XCTUnwrap(calls.first).prefix {
            depth += $0 == "(" ? 1 : $0 == ")" ? -1 : 0
            return depth > 0
        })
        for word in ["signing:", "ticket:", "approval:", "chatState:"] { XCTAssertFalse(arguments.contains(word), word) }
        let client = try String(contentsOf: app.appendingPathComponent("APIClient.swift"), encoding: .utf8)
        XCTAssertTrue(client.contains("signing: ApprovalSigningMode = .never"))
        XCTAssertTrue(client.contains("mode: ApprovalSigningMode = .never,\n                         ticket"))
    }

    // ── What the second review found ────────────────────────────────────────

    private func read(_ conversation: String, state: String?) throws -> [ChatBubble] {
        try ChatTranscript.read(Data(#"{"conversation":[\#(conversation)]}"#.utf8), chatState: state).rows
    }

    private func message(_ content: String, meta: String = #""userVisible":true,"agentVisible":true"#) -> String {
        #"{"role":"user","content":[\#(content)],"metadata":{\#(meta)}}"#
    }

    private let words = #"{"type":"text","text":"tidy"}"#
    private let picture = #"{"type":"image","data":"x","mimeType":"image/png"}"#
    private let device = #""userVisible":true,"agentVisible":true,"fromDevice":true"#

    func testWhatADeviceSentAndIsNotDrawnIsSaid() throws {
        let cases: [(String, String, ChatBubble.Label?, Bool)] = [
            (words, device, nil, false),
            ("\(words),\(picture)", device, .pictureNotShown, true),
            (picture, device, .pictureNotShown, true),
            ("\(words),\(picture),{\"type\":\"resource\"}", device, .cannotShow, true),
            // Out of the model's reach: still said, but nothing is held back.
            ("\(words),\(picture)", #""userVisible":true,"agentVisible":false,"fromDevice":true"#, .pictureNotShown, false),
            ("\(words),\(picture)", #""userVisible":true,"agentVisible":true"#, .picture, false),
            (picture, #""userVisible":true,"agentVisible":true,"fromDevice":false"#, .picture, false),
            (words, #""userVisible":false,"agentVisible":true,"fromDevice":true"#, .cannotShow, true),
        ]
        for (content, meta, label, unshown) in cases {
            for state in ["v1", nil] {
                let got = try read(message(content, meta: meta), state: state)
                XCTAssertEqual(got.map(\.label), [label], "\(content) \(meta)")
                XCTAssertEqual(BlockedActions.hasUnshown(got), unshown, "\(content) \(meta)")
            }
        }
        XCTAssertEqual(try read(message("\(words),\(picture)", meta: device), state: "v1").map(\.text), ["tidy"],
                       "the words stay")
        XCTAssertEqual(ChatBubble.Label.pictureNotShown.rawValue, "Picture not shown here")
        XCTAssertEqual(ChatBubble.Label.picture.rawValue, "Picture")
    }

    func testTheMacsOwnNotesAreIgnoredOnlyWhenItMarksWhatDevicesSend() throws {
        let chat = [message(words),
                    message(#"{"type":"text","text":"tool summary"}"#, meta: #""userVisible":false,"agentVisible":true"#),
                    message(#"\#(item(#""Run a""#, #""1""#))"#),
                    #"{"role":"assistant","content":[{"type":"text","text":"I need your OK."}]}"#].joined(separator: ",")
        let marked = try read(chat, state: "v1")
        XCTAssertEqual(marked.map(\.text), ["tidy", "I need your OK."])
        XCTAssertFalse(BlockedActions.hasUnshown(marked))
        // An older Mac: as before.
        let older = try read(chat, state: nil)
        XCTAssertEqual(older.map(\.kind), [.prose, .undrawable, .prose])
        XCTAssertTrue(BlockedActions.hasUnshown(older))
    }

    /// An old picture from a device, then ordinary turns: still off.
    private var chatWithUnshown: [ChatBubble] {
        [ChatBubble(role: "user", text: "look", label: .pictureNotShown, unshown: true)] + waitingRows
    }

    @MainActor
    func testTheCardNeverAllowsTheWholeRequestOverAnUnshownMessage() async throws {
        var got = try await tap(runner(shown: chatWithUnshown, mac: MacChat(chatWithUnshown)), whole: true)
        XCTAssertEqual(got, "moved")
        // Even when only the Mac's copy holds it.
        got = try await tap(runner(shown: waitingRows, mac: MacChat(chatWithUnshown)), whole: true)
        XCTAssertEqual(got, "moved")
        got = try await tap(runner(shown: chatWithUnshown, mac: MacChat(chatWithUnshown)))
        XCTAssertEqual(got, "send 7 ids", "one change at a time still")
    }

    @MainActor
    func testATypedMessageIsNotSignedOverAnUnshownMessage() async throws {
        var mac = MacChat(chatWithUnshown)
        var got = try await typed(runner(shown: chatWithUnshown, mac: mac), live: 3)
        XCTAssertEqual(got, "unshown")
        // No Face ID for a message that could not be signed.
        var prompted = false
        let outcome = try await runner(shown: chatWithUnshown, mac: mac).checkTypedSend(
            chat: "s", text: "hi", needsProof: true, live: { nil as Int? }, unlock: { prompted = true; return 9 })
        guard case .unshown = outcome else { return XCTFail("\(outcome)") }
        XCTAssertFalse(prompted)
        // Only the Mac's copy holds it: it is shown.
        mac = MacChat(chatWithUnshown, state: "v2")
        let after = runner(shown: waitingRows, mac: mac)
        got = try await typed(after, live: 3)
        XCTAssertEqual(got, "unshown")
        XCTAssertTrue(BlockedActions.hasUnshown(after.model.rows()))
        // Without a check nothing is signed, so the message goes as it would.
        got = try await typed(runner(shown: chatWithUnshown, mac: mac), live: nil)
        XCTAssertEqual(got, "unsigned")
    }

    @MainActor
    func testClearIsTheWayOutOfAChatWithAnUnshownMessage() async throws {
        // Seen on screen, and only in the Mac's copy: both checks let it by.
        let seen = runner(shown: chatWithUnshown, mac: MacChat(chatWithUnshown))
        var got = try await typed(seen, live: nil, clear: true, text: "/clear")
        XCTAssertEqual(got, "signed 9 v1")
        got = try await typed(runner(shown: waitingRows, mac: MacChat(chatWithUnshown)), live: 3, text: " /clear\n")
        XCTAssertEqual(got, "signed 3 v1")
        for text in ["/clear and then do X", "/clearer"] {
            got = try await typed(runner(shown: chatWithUnshown, mac: MacChat(chatWithUnshown)), live: 3, text: text)
            XCTAssertEqual(got, "unshown", text)
            got = try await typed(runner(shown: waitingRows, mac: MacChat(chatWithUnshown)), live: 3, text: text)
            XCTAssertEqual(got, "unshown", text)
        }
        XCTAssertEqual(ChatConnection.unshownRefused,
                       "Not sent: a message here can’t be shown. Clear this chat or start a new one.")
    }

    @MainActor
    func testATypedMessageIsNotSignedOnceTheChatOrTheTurnChanged() async throws {
        let elsewhere = MacChat(waitingRows)
        let first = runner(shown: waitingRows, mac: elsewhere)
        elsewhere.duringRead = { await MainActor.run {
            first.dispatch(.opened(session: "other", rows: [], hubRunning: false, chatState: "v1"))
        } }
        var got = try await typed(first, live: 3)
        XCTAssertEqual(got, "abandoned")
        let sending = MacChat(waitingRows)
        let second = runner(shown: waitingRows, mac: sending)
        sending.duringRead = { await MainActor.run { second.dispatch(.sent("another")) } }
        got = try await typed(second, live: 3)
        XCTAssertEqual(got, "abandoned")
        got = try await typed(runner(shown: waitingRows, mac: MacChat(waitingRows, running: true)), live: 3)
        XCTAssertEqual(got, "moved")
    }

    @MainActor
    func testTheReloadAfterAMovedChatNeverWipesANewerSend() async throws {
        let mac = MacChat(waitingRows + [ChatBubble(role: "user", text: "desk")], state: "v2")
        let first = runner(shown: waitingRows, mac: mac)
        await first.reload("s")
        XCTAssertEqual(first.model.chatState, "v2")
        let second = runner(shown: waitingRows, mac: mac)
        mac.duringRead = { await MainActor.run {
            second.dispatch(.sent("newer"))
            second.dispatch(.finished)
        } }
        await second.reload("s")
        XCTAssertEqual(second.model.rows().last?.text, "newer")
    }

    func testCallsAreCountedNotIds() throws {
        let three = BlockedActions.merged([row(nil), row(nil), row(nil)])
        XCTAssertEqual(three.map(\.countLabel), ["3 times"])
        let long = "Run a command that is too long to show here"
        XCTAssertEqual(BlockedActions.merged([row(long), row(long)]).map(\.countLabel), ["2 times"])
        // A third one arriving under the owner's finger changes what they see.
        XCTAssertNil(approve(Array(BlockedActions.merged([row(nil), row(nil)])), whole: true, current: three))
        // The stored and the heard copy of one turn are not added up.
        XCTAssertEqual(BlockedActions.union(three, three), three)
        XCTAssertEqual(BlockedActions.union([row("a", "1")], [row("a", "1")]), [row("a", "1")])
        var model = finished([[row(nil)], [row(nil)]])
        XCTAssertEqual(model.blockedActions.map(\.countLabel), ["2 times"])
        model = ChatTurnModel()
        model.apply(.sessionSwitched("s"))
        model.apply(.sent("rename it"))
        model.apply(blocked([row(nil)]))
        model.apply(blocked([row(nil)]))
        model.apply(.finished)
        var stored = answer
        stored[1].blockedActions = BlockedActions.merged([row(nil), row(nil)])
        model.apply(.transcriptLoaded(token: model.fetchSeq, rows: stored, hubRunning: false))
        XCTAssertEqual(model.blockedActions.map(\.countLabel), ["2 times"])
    }

    func testPairingAgainClearsTheCardEvenAfterAReload() {
        for card in [[row("a", "1")], [row(nil)]] {
            var model = finished([card])
            let shown = model.rows() // the reload brings the same calls back
            var stored = shown
            stored[stored.count - 1].blockedActions = card
            XCTAssertTrue(model.pairedAgain())
            XCTAssertEqual(model.blockedActions, [])
            model.apply(.opened(session: "s", rows: stored, hubRunning: false))
            XCTAssertEqual(model.blockedActions, [])
            XCTAssertFalse(model.pairedAgain(), "nothing left to say")
        }
        // A later turn gets its own card, even with the same words.
        var model = finished([[row(nil)]])
        XCTAssertTrue(model.pairedAgain())
        var reply = ChatBubble(role: "assistant", text: "ok")
        reply.blockedActions = [row(nil)]
        model.apply(.opened(session: "s", rows: answer + [ChatBubble(role: "user", text: "again"), reply],
                            hubRunning: false))
        XCTAssertEqual(model.blockedActions, [row(nil)])
    }

    func testTheOwnersWordsAreDrawnPlainWithHiddenCharactersSaid() {
        // Right-to-left sentences are left to the system: isolating word by
        // word would draw them backwards.
        for sentence in ["שלום עולם, מה שלומך?", "مرحبا بالعالم كيف حالك", "open שלום עולם now"] {
            XCTAssertEqual(OwnerText.display(sentence).text, sentence)
            XCTAssertFalse(OwnerText.display(sentence).stripped)
        }
        // A command on the card still reads in the order it runs.
        XCTAssertTrue(BlockedActions.ordered("mv שלום עולם").unicodeScalars.contains("\u{2068}"))
        let link = "see [safe](http://evil.example)\nsecond  line"
        XCTAssertEqual(OwnerText.display(link).text, link)
        XCTAssertFalse(OwnerText.display(link).stripped)
        let hidden = OwnerText.display("a\u{200B}b\u{202E}c\u{E0041}")
        XCTAssertEqual(hidden.text, "abc")
        XCTAssertTrue(hidden.stripped)
        // Ordinary emoji are not hidden characters.
        for emoji in ["\u{2764}\u{FE0F}", "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}", "1\u{FE0F}\u{20E3}",
                      "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}", "\u{1F469}\u{1F3FD}\u{200D}\u{1F4BB}"] {
            XCTAssertEqual(Array(OwnerText.display(emoji).text.unicodeScalars), Array(emoji.unicodeScalars))
            XCTAssertFalse(OwnerText.display(emoji).stripped, emoji)
        }
        // A joiner between letters still is one.
        XCTAssertTrue(OwnerText.display("a\u{200D}b").stripped)
        XCTAssertTrue(OwnerText.display("a\u{FE0F}").stripped)
    }

    func testAMessageGoesBackToTheChatItWasWrittenIn() {
        var draft = "b", others = ["a": "typed"]
        ComposerDraft.giveBack("words", to: "a", showing: "b", draft: &draft, others: &others)
        XCTAssertEqual(draft, "b")
        XCTAssertEqual(others, ["a": "words\ntyped"])
        ComposerDraft.giveBack("words", to: "b", showing: "b", draft: &draft, others: &others)
        XCTAssertEqual(draft, "words\nb")
        draft = ""
        ComposerDraft.giveBack("words", to: nil, showing: "b", draft: &draft, others: &others)
        XCTAssertEqual(draft, "words")
    }

    func testAHubErrorMayFollowAStoredMessage() {
        for code in [500, 502, 599] { XCTAssertTrue(ChatConnection.mayHaveArrived(status: code), "\(code)") }
        for code in [401, 403, 404, 409, 428] { XCTAssertFalse(ChatConnection.mayHaveArrived(status: code), "\(code)") }
    }

    func testABlockedWatchRequestSaysWhatToDoNext() {
        XCTAssertEqual(ChatConnection.watchNeedsOK, "Needs your OK. Open Permagent on your iPhone.")
        XCTAssertEqual(ChatConnection.watchDone("", blocked: true), ChatConnection.watchNeedsOK)
        XCTAssertEqual(ChatConnection.watchDone("I can’t yet.", blocked: true),
                       "I can’t yet.\n\n" + ChatConnection.watchNeedsOK)
        XCTAssertEqual(ChatConnection.watchDone("", blocked: false), "Done — check your desktop.")
        XCTAssertEqual(ChatConnection.watchDone("Done.", blocked: false), "Done.")
    }

    func testWatchWordsAreKeptUntilSentOrDeletedAndNeverSentAgain() throws {
        let name = "watch-draft-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        WatchDraft.change(defaults) { $0.keep("run the tests", id: "r1", chat: "s") }
        // A second delivery of the same request adds nothing.
        WatchDraft.change(defaults) { $0.keep("run the tests", id: "r1", chat: "s") }
        XCTAssertEqual(WatchDraft.load(defaults).held.map(\.text), ["run the tests"])
        XCTAssertEqual(WatchDraft.load(defaults).refused, ["r1"])
        var draft = WatchDraft.load(defaults)
        draft.sent("something else", chat: "s")
        XCTAssertEqual(draft.held.count, 1)
        draft.sent("run the tests", chat: "s")
        XCTAssertTrue(draft.held.isEmpty)
        draft.keep("run the tests", id: "r1", chat: "s")
        XCTAssertTrue(draft.held.isEmpty, "a request already refused is not brought back")

        draft = WatchDraft.load(defaults)
        draft.edited(from: "run the tests", to: "run the test", chat: "s")
        XCTAssertEqual(draft.held.map(\.text), ["run the test"], "a fix is kept")
        draft.edited(from: "run the test", to: "", chat: "s")
        XCTAssertTrue(draft.held.isEmpty, "deleted by hand")
        // Typing elsewhere leaves them alone.
        draft = WatchDraft.load(defaults)
        draft.edited(from: "hello", to: "hello there", chat: "s")
        draft.edited(from: "x", to: "", chat: "s")
        XCTAssertEqual(draft.held.count, 1)
        draft.edited(from: "note\nrun the tests", to: "", chat: "s")
        XCTAssertTrue(draft.held.isEmpty)
    }

    func testWatchWordsFollowTheOwnersEditsAmongOtherText() {
        func held(_ text: String = "run the tests") -> WatchDraft {
            var draft = WatchDraft()
            draft.keep(text, id: "r1", chat: "s")
            return draft
        }
        func after(_ old: String, _ new: String, words: String = "run the tests") -> [String] {
            var draft = held(words)
            draft.edited(from: old, to: new, chat: "s")
            return draft.held.map(\.text)
        }
        XCTAssertEqual(after("note\nrun the tests", "note\nrun the test"), ["run the test"], "fixed beside other text")
        XCTAssertEqual(after("run the tests\nnote", "run the tests\nnotes"), ["run the tests"])
        XCTAssertEqual(after("note\nrun the tests", "note"), [], "dismissed")
        XCTAssertEqual(after("note\nrun the tests", "note\n"), [])
        XCTAssertEqual(after("run the tests", "run the\ntests"), ["run the\ntests"])
        XCTAssertEqual(after("run the tests", "run the tests\n"), ["run the tests"])
        XCTAssertEqual(after("yes\nyellow", "yellow", words: "yes"), [])
        XCTAssertEqual(after("yesterday", "today", words: "yes"), ["yes"], "not these words")

        for (message, kept) in [("yesterday", 1), ("yes please", 1), ("yes", 0), ("note\nyes", 0)] {
            var draft = held("yes")
            draft.sent(message, chat: "s")
            XCTAssertEqual(draft.held.count, kept, message)
        }
        XCTAssertFalse(WatchDraft.holds("yesterday", "yes"))
    }

    func testWatchWordsStayWithTheChatTheyWereMeantFor() throws {
        var draft = WatchDraft()
        draft.keep("yes", id: "r1", chat: "private")
        XCTAssertEqual(draft.here("private").map(\.text), ["yes"])
        XCTAssertEqual(draft.here("ordinary"), [], "never typed into another chat")
        XCTAssertEqual(draft.here(nil), [])
        XCTAssertEqual(draft.elsewhere(than: "ordinary").map(\.text), ["yes"], "still there to read")
        XCTAssertEqual(draft.elsewhere(than: "private"), [])
        XCTAssertEqual(draft.elsewhere(than: nil), [], "not before the chat is known")
        // The same words typed or sent elsewhere are not these.
        draft.sent("yes", chat: "ordinary")
        draft.edited(from: "yes", to: "", chat: "ordinary")
        XCTAssertEqual(draft.held.count, 1)

        draft.orphan()
        XCTAssertEqual(draft.here("private"), [], "another Mac has its own chats")
        XCTAssertEqual(draft.elsewhere(than: "private").map(\.text), ["yes"])
        XCTAssertEqual(draft.elsewhere(than: nil).map(\.text), ["yes"])
        draft.discard("r1")
        XCTAssertTrue(draft.held.isEmpty)

        // What the build before this stored still reads, and belongs to no chat.
        let old = Data(#"{"held":[{"id":"r0","text":"go"}],"refused":["r0"]}"#.utf8)
        let read = try JSONDecoder().decode(WatchDraft.self, from: old)
        XCTAssertEqual(read.elsewhere(than: "s").map(\.text), ["go"])
        XCTAssertEqual(read.answer(for: "r0"), ChatConnection.watchNeedsOK)
    }

    func testAnotherChatNeverShowsTheWaitingWords() {
        var draft = WatchDraft()
        draft.keep("my account number", id: "r1", chat: "private")
        draft.keep("and the code", id: "r2", chat: "private")
        draft.keep("water the plants", id: "r3", chat: nil)
        for current in ["ordinary", nil] {
            let shown = String(describing: draft.notices(on: current))
            XCTAssertFalse(shown.contains("account") || shown.contains("code\""), shown)
        }
        XCTAssertEqual(draft.notices(on: "ordinary"),
                       [.waiting(chat: "private", ids: ["r1", "r2"]), .words(id: "r3", text: "water the plants")])
        XCTAssertEqual(draft.notices(on: "private"), [.words(id: "r3", text: "water the plants")])
    }

    func testOnlyAChatTheMacNoLongerHasFreesItsWords() {
        var draft = WatchDraft()
        draft.keep("yes", id: "r1", chat: "gone")
        draft.keep("no", id: "r2", chat: "other")
        // A timeout or an offline Mac has no status.
        for status in [nil, 0, 401, 403, 500, 503] as [Int?] {
            draft.openFailed("gone", status: status)
            XCTAssertEqual(draft.here("gone").map(\.text), ["yes"], "\(String(describing: status))")
        }
        draft.openFailed("gone", status: 404)
        XCTAssertEqual(draft.notices(on: "s"),
                       [.words(id: "r1", text: "yes"), .waiting(chat: "other", ids: ["r2"])])
        // Discarding leaves no copy in the composer it was put in.
        XCTAssertEqual(WatchDraft.removing("yes", from: "yesterday\nyes\nnote"), "yesterday\nnote")
        XCTAssertEqual(WatchDraft.removing("yes", from: "yes"), "")
        XCTAssertEqual(WatchDraft.removing("yes", from: "yesterday"), "yesterday")
    }

    func testWordsLeaveOnlyTheComposerOfTheirOwnChatWhenTheMacChanges() {
        var kept = WatchDraft()
        kept.keep("yes", id: "r1", chat: "7")
        kept.keep("option 2", id: "r2", chat: "8")
        var draft = "my note\nyes", others = ["8": "option 2\nyes", "9": "yes"]
        // No change of Mac: they stay where they belong.
        kept.clearComposers(showing: "7", &draft, &others)
        XCTAssertEqual(draft, "my note\nyes")
        XCTAssertEqual(others, ["8": "option 2\nyes", "9": "yes"])
        kept.orphan()
        kept.clearComposers(showing: "7", &draft, &others)
        XCTAssertEqual(draft, "my note")
        // The same line somewhere else is the owner's own.
        XCTAssertEqual(others, ["8": "yes", "9": "yes"])
        XCTAssertEqual(kept.held.map(\.text), ["yes", "option 2"])
        // Done once: what the owner copies back afterwards stays.
        draft = "yes"
        kept.clearComposers(showing: "7", &draft, &others)
        XCTAssertEqual(draft, "yes")
        // Words that had no chat were never put in a composer.
        kept.orphan()
        kept.clearComposers(showing: "7", &draft, &others)
        XCTAssertEqual(draft, "yes")
    }

    func testTheLongestWordsLeaveTheComposerFirst() {
        var kept = WatchDraft()
        kept.keep("yes", id: "r1", chat: "7")
        kept.keep("yes\nsend the contract", id: "r2", chat: "7")
        var draft = "yes\nsend the contract\nyes", others: [String: String] = [:]
        kept.orphan()
        kept.clearComposers(showing: "7", &draft, &others)
        XCTAssertEqual(draft, "")
    }

    func testWordsOfAChatTheMacLostLeaveItsStashedComposerToo() {
        var kept = WatchDraft()
        kept.keep("yes", id: "r1", chat: "7")
        kept.openFailed("7", status: 404)
        var draft = "", others = ["7": "yes"]
        kept.orphan()
        kept.clearComposers(showing: "8", &draft, &others)
        XCTAssertEqual(others, [:])
    }

    private func appLines(_ file: String) throws -> [String] {
        let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("PermagentMobile")
        // Whole lines, so a call that is commented out is not found.
        return try String(contentsOf: app.appendingPathComponent(file), encoding: .utf8)
            .components(separatedBy: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
    }

    /// The lines from the one that is `first` to the next that is `last`.
    private func block(_ lines: [String], from first: String, to last: String) throws -> [String] {
        let start = try XCTUnwrap(lines.firstIndex(of: first), first)
        let end = try XCTUnwrap(lines[start...].firstIndex(of: last), last)
        return Array(lines[start..<end])
    }

    /// The chat screen is not in this target; its source is read instead.
    func testPairingAgainClearsTheComposersBeforeTheWordsAreShown() throws {
        let views = try appLines("Views.swift")
        let bring = try block(views, from: "private func bringWatchWords() {", to: "@ViewBuilder")
        let ends = try XCTUnwrap(bring.firstIndex(of: "runner.leaveOldMac()"))
        let clear = try XCTUnwrap(bring.firstIndex(
            of: "WatchDraft.change { $0.clearComposers(showing: sessionId, &draft, &draftsBySession) }"))
        let read = try XCTUnwrap(bring.firstIndex(of: "let kept = WatchDraft.load()"))
        XCTAssertLessThan(ends, clear)
        XCTAssertEqual(read, clear + 1, "cleared before the words are read and brought back")
        // Before the check that waits for a send to finish.
        XCTAssertLessThan(clear, try XCTUnwrap(bring.firstIndex { $0.hasPrefix("guard !checkingSend") }))
        XCTAssertTrue(views.contains(".onReceive(NotificationCenter.default.publisher(for: .watchWordsKept)) { _ in bringWatchWords() }"))
        // The chat screen's own handler, the one that closes the work request.
        let pairs = views.indices.dropLast().filter {
            views[$0] == ".onChange(of: hub.pairingEpoch) { _, _ in" && views[$0 + 1] == "workEditor = nil"
        }
        let start = try XCTUnwrap(pairs.first)
        XCTAssertTrue(views[start...].prefix { $0 != "}" }.contains("bringWatchWords()"))

        // Pairing with another Mac takes the words from their chats at once.
        let pairing = try appLines("PermagentApp.swift")
        let commit = try block(pairing, from: "commit: { config in", to: "approvals: Approvals.holder,")
        let saved = try XCTUnwrap(commit.firstIndex(of: "guard await APIClient.shared.pair(config) else { return false }"))
        XCTAssertEqual(commit[saved + 1], "if !sameMac { await WatchDraft.leaveMac() }")
    }

    func testNothingOfASendReachesTheChatAfterTheMacChanged() throws {
        let views = try appLines("Views.swift")
        let send = try block(views, from: "private func send(since tap: Int? = nil, on tappedMac: Int? = nil) {",
                             to: "private func show(_ problem: ApprovalError) async {")
        XCTAssertTrue(send.contains("if clear { send(since: tap ?? moment, on: mac) }"))
        let gate = try XCTUnwrap(send.firstIndex(
            of: "guard mac == WatchDraft.macChanges else { sessionError = ChatConnection.pairedAgain; return }"))
        XCTAssertTrue(send[gate...].contains { $0.hasPrefix("deliver(text, on: mac,") })
        let card = try block(views, from: "case .send(let approval, let ticket):", to: "case .moved:")
        XCTAssertEqual(card[1], "guard mac == WatchDraft.macChanges else { return }")
        let deliver = try block(views, from: "private func deliver(_ text: String, on mac: Int, chat: String?, signing: ApprovalSigningMode,",
                                to: "private func initialRestore() async {")
        XCTAssertEqual(deliver.filter { $0 == "if movedOn() { return }" }.count, 4)
        XCTAssertEqual(deliver[try XCTUnwrap(deliver.firstIndex(of: "} catch {")) + 1], "if movedOn() { return }",
                       "ahead of everything that gives words back")
        XCTAssertEqual(deliver[try XCTUnwrap(deliver.firstIndex(of: "received = true")) - 1], "if movedOn() { return }")
        XCTAssertEqual(deliver[try XCTUnwrap(deliver.firstIndex(of: "dispatch(.finished, session: resolved)")) - 1],
                       "if movedOn() { return }")
        XCTAssertEqual(deliver[try XCTUnwrap(deliver.firstIndex(of: "received = true")) - 2],
                       "if delta.accepted { accepted = true }", "known before its words are quoted")
        XCTAssertTrue(deliver.contains("runner.macLeft(since: mac, send: number, unsent: approval == nil && !accepted ? text : nil,"))
        XCTAssertTrue(deliver.contains("let number = runner.lastSend"))
    }

    func testDiscardOnWatchWordsAsksFirst() throws {
        let row = try block(try appLines("Views.swift"), from: "case .words(let id, let text):",
                            to: ".font(.brandCaption)")
        XCTAssertTrue(row.contains(#"watchButton("Discard") { discardingWatch = [id] }"#))
        XCTAssertFalse(row.contains { $0.contains("discardWatchWords(") })
    }

    func testCancellingAGoalAsksFirst() throws {
        let views = try appLines("Views.swift")
        let tap = try block(views, from: "if decision.rejectEndsGoal {", to: "} label: {")
        XCTAssertEqual(Array(tap.prefix(3)), ["if decision.rejectEndsGoal {", "inbox.cancelling = decision", "} else {"])
        // Sent from one place: the question's destructive button.
        let sent = views.indices.filter { views[$0].contains(".endGoal") }
        XCTAssertEqual(sent.map { views[$0 - 1] }, ["Button(decision.endLabel, role: .destructive) {"])
        XCTAssertTrue(views.contains { $0.contains("inbox.cancelling?.endQuestion") })
        // And the Face ID prompt says so, for a goal and for a security fix.
        let api = try appLines("APIClient.swift")
        let ask = try block(api, from: "case .endGoal:", to: "let fresh = try await openDecisions()")
        XCTAssertEqual(Array(ask.dropFirst().prefix(2)), [
            "try await ApprovalKey.$reason.withValue(",
            #"preview.declinesFix ? "Decline this security fix." : "Cancel this goal.""#,
        ])
        XCTAssertTrue(api.contains("declinesFix: preview.declinesFix)"))
    }

    func testTheCardIsPlacedFromCallbacksThatAlwaysArrive() throws {
        let views = try appLines("Views.swift")
        func after(_ line: String, _ count: Int = 1) throws -> [String] {
            let at = try XCTUnwrap(views.firstIndex(of: line), line)
            return Array(views[(at + 1)...(at + count)])
        }
        XCTAssertEqual(try after("cardHeight = $0"), ["placeCard(proxy, card: $0)"])
        XCTAssertEqual(try after("transcriptHeight = $0"), ["placeCard(proxy, room: $0)"])
        XCTAssertTrue(views.contains(".onChange(of: model.blockedActions) { _, _ in placeCard(proxy) }"))
        XCTAssertTrue(views.contains(".onChange(of: turnRunning || sending) { _, _ in placeCard(proxy, contentMoved: true) }"))
        let rows = try block(views, from: ".onChange(of: messages.count) { _, _ in", to: "} else if let last = messages.last {")
        XCTAssertEqual(rows.last, "placeCard(proxy, contentMoved: true)")
        XCTAssertEqual(try after(".onGeometryChange(for: CGFloat.self, of: { $0.size.width }) { _ in"),
                       ["placeCard(proxy, contentMoved: true)"], "the phone was turned")
        XCTAssertTrue(views.contains(".onChange(of: dynamicTypeSize) { _, _ in placeCard(proxy, contentMoved: true) }"))
        XCTAssertTrue(views.contains("proxy.scrollTo(Self.cardID, anchor: anchor == .whole ? .bottom : .top)"))
        XCTAssertTrue(views.contains(".onDisappear { if model.blockedActions.isEmpty { cardHeight = 0 } }"))
        let settle = try block(views, from: "cardSettle = Task {", to: "private func scrollToCard(_ proxy: ScrollViewProxy, _ anchor: CardPlacement.Anchor) {")
        XCTAssertTrue(settle.contains("scrollToCard(proxy, anchor)"), "made again once the layout is quiet")
    }

    func testTheNoticesNeverTakeMoreThanAShareOfTheChat() throws {
        let views = try appLines("Views.swift")
        let area = try block(views, from: "CappedScroll(cap: middleHeight * 0.4) {", to: "if let sessionError {")
        XCTAssertTrue(area.contains("ForEach(watchNotices) { watchNoticeRow($0) }"))
        // The cap depends on this height, so it only follows a real change.
        XCTAssertEqual(views.filter { $0.contains("middleHeight = $0") },
                       ["if abs($0 - middleHeight) > CardPlacement.same { middleHeight = $0 }"])
        XCTAssertTrue(views.contains(".frame(height: max(min(height, cap), 1))"))
    }

    /// The Mac's own test runs the same file through its gate.
    func testTheMacsActionStringsHashTheSameOnThePhone() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("Fixtures/approved_actions_vector.json")
        let entries = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [[String: Any]])
        XCTAssertFalse(entries.isEmpty)
        var accents: [String] = []
        for entry in entries {
            let note = try XCTUnwrap(entry["note"] as? String)
            let action = try XCTUnwrap(entry["action"] as? String, note)
            let offerable = try XCTUnwrap(entry["offerable"] as? Bool, note)
            var structured: [String: Any] = ["needs_owner_presence": true, "action": action]
            if offerable { structured["action_id"] = "call-1" }
            let result: [String: Any] = ["type": "toolResponse", "id": "t",
                                         "toolResult": ["value": ["structuredContent": structured]]]
            // Both ways a result reaches the phone: the stored chat and the live reply.
            let stored = try JSONSerialization.data(withJSONObject: ["conversation": [
                ["role": "user", "content": [result]],
                ["role": "assistant", "content": [["type": "text", "text": "Not yet."]]],
            ]])
            let frame = try JSONSerialization.data(withJSONObject:
                ["type": "Message", "message": ["role": "user", "created": 0, "content": [result]]])
            var parser = ReplyStreamParser()
            guard case .delta(let live) = parser.consume(line: "data: " + String(decoding: frame, as: UTF8.self))
            else { XCTFail(note); continue }
            let read = try ChatTranscript.read(stored, chatState: nil).rows.last?.blockedActions
            for blocked in [try XCTUnwrap(read?.first, note), try XCTUnwrap(live.blockedActions.first, note)] {
                XCTAssertEqual(blocked.sha256, entry["sha256"] as? String, note)
                XCTAssertEqual(Array(blocked.raw.unicodeScalars), Array(action.unicodeScalars), note)
                XCTAssertEqual(blocked.ids, offerable ? ["call-1"] : [], note)
                if note == "hidden characters are spelled out" {
                    XCTAssertTrue(blocked.line.contains(#"a\u{200B}b"#), blocked.line)
                    XCTAssertFalse(blocked.stripped)
                }
                if note.hasPrefix("accents") { accents.append(blocked.sha256) }
            }
        }
        XCTAssertEqual(accents.count, 4)
        XCTAssertEqual(Set(accents).count, 2, "two spellings, two hashes")
        XCTAssertTrue(entries.contains { $0["note"] as? String == "hidden characters are spelled out" })
    }

    @MainActor
    func testLeavingAMacDetachesTheWordsAndSaysSoAtOnce() throws {
        let name = "leave-mac-test"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        WatchDraft.change(defaults) { $0.keep("yes", id: "r1", chat: "7") }
        let told = expectation(forNotification: .watchWordsKept, object: nil)
        let before = WatchDraft.macChanges
        WatchDraft.leaveMac(defaults)
        wait(for: [told], timeout: 1)
        XCTAssertEqual(WatchDraft.macChanges, before + 1)
        var kept = WatchDraft.load(defaults)
        XCTAssertEqual(kept.here("7"), [])
        var draft = "yes", others: [String: String] = [:]
        kept.clearComposers(showing: "7", &draft, &others)
        XCTAssertEqual(draft, "")
    }

    private let oneAction = [BlockedAction("Run a command: a", id: "a")]

    /// The sizes SwiftUI reported at the largest accessibility text but two.
    func testTheTracedLayoutEndsWithTheCardAtItsFirstLine() {
        var place = CardPlacement()
        var steps: [CardPlacement.Anchor?] = []
        for (card, room) in [(0.0, 1105.09), (363.67, 1105.09), (363.67, 1086.76), (541.67, 1086.76),
                             (541.67, 192.0), (415.33, 192.0), (415.33, 218.67), (415.33, 334.33)] {
            steps.append(place.next(actions: oneAction, card: card, room: room))
        }
        XCTAssertEqual(steps, [nil, .whole, .whole, .whole, .firstLine, nil, nil, nil])
    }

    func testTheCardFollowsTheKeyboardWithoutFightingTheOwner() {
        var place = CardPlacement()
        XCTAssertEqual(place.next(actions: oneAction, card: 300, room: 600), .whole)
        XCTAssertNil(place.next(actions: oneAction, card: 300, room: 600), "nothing changed")
        XCTAssertEqual(place.next(actions: oneAction, card: 300, room: 350), .whole, "less room, still fits")
        XCTAssertEqual(place.next(actions: oneAction, card: 300, room: 200), .firstLine)
        XCTAssertNil(place.next(actions: oneAction, card: 300, room: 180), "the owner is reading it")
        XCTAssertNil(place.next(actions: oneAction, card: 300, room: 600), "more room hides nothing")
        XCTAssertEqual(place.next(actions: oneAction, card: 300, room: 200), .firstLine)
        XCTAssertNil(place.next(actions: oneAction, card: 300, room: 600))
        XCTAssertEqual(place.next(actions: oneAction, card: 320, room: 600), .whole, "taller: part would hide")
        XCTAssertNil(place.next(actions: oneAction, card: 310, room: 600))
    }

    /// The heights traced on screen went round these three without a real change.
    func testTheLastDigitsOfAHeightMoveNothing() {
        let rooms = [256.20000000000016, 256.19999999999993, 256.20000000000005]
        for card in [200.0, 256.2, 400.0] {
            var place = CardPlacement()
            XCTAssertEqual(place.next(actions: oneAction, card: card, room: rooms[0]), card > 300 ? .firstLine : .whole)
            for i in 1..<30 {
                XCTAssertNil(place.next(actions: oneAction, card: card + Double(i % 2) * 1e-13, room: rooms[i % 3]))
            }
        }
        // Around the point where it stops fitting it is placed once, then left.
        var place = CardPlacement()
        XCTAssertEqual(place.next(actions: oneAction, card: 300, room: 300), .whole)
        XCTAssertEqual(place.next(actions: oneAction, card: 300.6, room: 300), .firstLine)
        for i in 0..<10 { XCTAssertNil(place.next(actions: oneAction, card: 300.4 + Double(i % 2) * 0.2, room: 300)) }
    }

    func testManySmallStepsAddUp() {
        var place = CardPlacement()
        XCTAssertEqual(place.next(actions: oneAction, card: 300, room: 600), .whole)
        let rooms = (1...5).map { place.next(actions: oneAction, card: 300, room: 600 - Double($0) * 0.2) }
        XCTAssertEqual(rooms, [nil, nil, .whole, nil, nil])
        let cards = (1...3).map { place.next(actions: oneAction, card: 300 + Double($0) * 0.2, room: 700) }
        XCTAssertEqual(cards, [nil, nil, .whole])
    }

    func testAChangeAboveTheCardPlacesItByFitAgain() {
        var place = CardPlacement()
        XCTAssertNil(place.contentMoved(actions: oneAction, card: 0, room: 600))
        XCTAssertEqual(place.next(actions: oneAction, card: 700, room: 600), .firstLine)
        XCTAssertNil(place.next(actions: oneAction, card: 700, room: 600))
        XCTAssertEqual(place.contentMoved(actions: oneAction, card: 700, room: 600), .firstLine)
        XCTAssertNil(place.next(actions: oneAction, card: 300, room: 600), "it shrank: nothing hides")
        XCTAssertEqual(place.contentMoved(actions: oneAction, card: 300, room: 600), .whole)
        XCTAssertEqual(place.contentMoved(actions: oneAction, card: 300, room: 600), .whole, "again after whole")
        XCTAssertNil(place.contentMoved(actions: [], card: 300, room: 600))
        XCTAssertEqual(place, CardPlacement())
    }

    func testNewActionsAreAlwaysPlacedAndNoneForgetsEverything() {
        var place = CardPlacement()
        let two = oneAction + [BlockedAction("Run a command: b", id: "b")]
        XCTAssertNil(place.next(actions: oneAction, card: 0, room: 600))
        XCTAssertNil(place.next(actions: oneAction, card: 300, room: 0))
        XCTAssertEqual(place.next(actions: oneAction, card: 700, room: 600), .firstLine)
        XCTAssertNil(place.next(actions: oneAction, card: 700, room: 500))
        XCTAssertEqual(place.next(actions: two, card: 700, room: 500), .firstLine)
        XCTAssertNil(place.next(actions: [], card: 700, room: 500))
        XCTAssertEqual(place, CardPlacement())
        XCTAssertEqual(place.next(actions: two, card: 700, room: 500), .firstLine)
    }

    func testJoiningTheWatchWordsToAnotherLineKeepsThem() {
        for (old, new) in [("note\nrun the tests", "noterun the tests"),
                           ("run the tests\nnote", "run the testsnote"),
                           ("a\nrun the tests\nb", "a run the tests\nb")] {
            var draft = WatchDraft()
            draft.keep("run the tests", id: "r1", chat: "s")
            draft.edited(from: old, to: new, chat: "s")
            XCTAssertEqual(draft.held.map(\.text), [String(new.split(separator: "\n")[0])], new)
            draft.sent(new, chat: "s")
            XCTAssertTrue(draft.held.isEmpty, new)
        }
    }

    func testARepeatedRefusedRequestGetsTheSameAnswer() {
        var draft = WatchDraft()
        draft.keep("a", id: "face", chat: "s")
        draft.keep("b", id: "mac", chat: "s", macOnly: true)
        XCTAssertEqual(draft.answer(for: "face"), ChatConnection.watchNeedsOK)
        XCTAssertEqual(draft.answer(for: "mac"), "Continue this chat on your Mac.")
        XCTAssertNil(draft.answer(for: "new"))
        // Still so once the words are gone.
        draft.discard("mac")
        XCTAssertEqual(draft.answer(for: "mac"), ChatConnection.chatOnMacOnly)
    }

    func testAChatOnlyTheMacMayContinueSaysSo() {
        let body = Data(#"{"code":"chat_on_mac_only","message":"m"}"#.utf8)
        XCTAssertEqual(ChatConnection.replyRefusal(status: 403, body: body), "Continue this chat on your Mac.")
        XCTAssertNil(ChatConnection.replyRefusal(status: 403, body: Data("{}".utf8)))
    }

}

/// The Mac's copy of one chat.
private final class MacChat: @unchecked Sendable {
    private let lock = NSLock()
    private let rows: [ChatBubble]
    private let state: String?
    private let running: Bool
    private var count = 0
    var duringRead: (@Sendable () async -> Void)?
    var reads: Int { lock.withLock { count } }

    init(_ rows: [ChatBubble], state: String? = "v1", running: Bool = false) {
        self.rows = rows
        self.state = state
        self.running = running
    }

    func read() -> (rows: [ChatBubble], isPrivate: Bool, running: Bool?, chatState: String?) {
        lock.withLock { count += 1 }
        return (rows, false, running, state)
    }
}
