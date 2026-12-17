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

// ── The hold rule: no prose from a running turn until it is ready ───────────
//
// The owner: "I don't want any streamed writing until he is fully ready to
// respond to me." Mirrors the desktop's chatHold tests.

final class TurnHoldTests: XCTestCase {
    private let t0 = Date(timeIntervalSince1970: 1_000)

    private func d(_ text: String = "", thinking: String = "", brk: Bool = false, tool: Bool = false,
                   approval: AwaitingApproval? = nil) -> ReplyDelta {
        ReplyDelta(text: text, thinking: thinking, awaitingApproval: approval,
                   segmentBreak: brk, toolActivity: tool)
    }

    /// A live turn as the chat screen holds it: the owner's message and the
    /// assistant bubble that mirrors the accumulator.
    private func live(_ acc: AssistantAccumulator, kind: ChatBubble.Kind = .prose) -> [ChatBubble] {
        var b = ChatBubble(role: "assistant", text: acc.text, thinking: acc.thinking)
        b.tail = acc.tail
        b.kind = kind
        return [ChatBubble(role: "user", text: "hi"), b]
    }

    private func shown(_ bubbles: [ChatBubble], _ mode: TurnHold.Mode, working: Bool = true) -> [String] {
        TurnHold.project(bubbles, mode: mode, showWorking: working).map(\.text)
    }

    // note, then tool call, then answer

    func testNoteThenToolThenAnswerShowsNothingWhileRunning() {
        var acc = AssistantAccumulator()
        acc.apply(d("The scanner isn't running, so I'm starting it now."))
        XCTAssertEqual(shown(live(acc), .hold), ["hi", ""], "the note is not drawn; only the working bubble remains")
        acc.apply(d(tool: true))
        acc.apply(d("Done. It found 3 cameras.", brk: true))
        XCTAssertEqual(shown(live(acc), .hold), ["hi", ""], "text after the last tool call may be the answer: still held")
    }

    func testFinishShowsTheWholeAnswerInOnePiece() {
        var acc = AssistantAccumulator()
        acc.apply(d("Starting the scanner."))
        acc.apply(d(tool: true))
        acc.apply(d("It found 3 cameras.", brk: true))
        XCTAssertEqual(shown(live(acc), .whole), ["hi", "Starting the scanner.\n\nIt found 3 cameras."])
    }

    func testAnswerWithNoToolsIsHeldThenShownWhole() {
        var acc = AssistantAccumulator()
        acc.apply(d("Four."))
        acc.apply(d(" Because 2+2."))
        XCTAssertEqual(shown(live(acc), .hold), ["hi", ""])
        XCTAssertEqual(shown(live(acc), .whole), ["hi", "Four. Because 2+2."])
    }

    func testReasoningIsHeldToo() {
        var acc = AssistantAccumulator()
        acc.apply(d(thinking: "Let me think about the scanner."))
        let rows = TurnHold.project(live(acc), mode: .hold, showWorking: true)
        XCTAssertEqual(rows.last?.thinking, "")
        XCTAssertEqual(rows.last?.text, "")
    }

    func testTheHoldKeepsReceivedDataInTheStore() {
        var acc = AssistantAccumulator()
        acc.apply(d("Note."))
        acc.apply(d(tool: true))
        acc.apply(d("Answer.", brk: true))
        let store = live(acc)
        _ = TurnHold.project(store, mode: .hold, showWorking: true)
        XCTAssertEqual(store[1].text, "Note.\n\nAnswer.", "projection never edits the stored bubble")
        XCTAssertEqual(store[1].tail, "Answer.")
    }

    // approval and notices in the middle of a reply

    func testApprovalRequestShowsAtOnceMidReply() {
        var acc = AssistantAccumulator()
        acc.apply(d("I'll delete the old logs."))
        let approval = ChatBubble.notice("I asked to use shell — approve or deny below.")
        let store = [ChatBubble(role: "user", text: "hi"), approval]
        XCTAssertEqual(shown(store, .hold), ["hi", "I asked to use shell — approve or deny below."])
    }

    func testNoticeBesideHeldProseShowsWhileProseStaysHidden() {
        var acc = AssistantAccumulator()
        acc.apply(d("Thinking out loud."))
        var store = live(acc)
        store.append(.notice("Still working on your last message."))
        XCTAssertEqual(shown(store, .hold), ["hi", "", "Still working on your last message."])
    }

    func testAfterApprovalNewTextIsHeldAgain() {
        var acc = AssistantAccumulator()
        acc.apply(d("Deleting."))
        acc.reset()
        acc.apply(d("Deleted 4 files."))
        XCTAssertEqual(shown(live(acc), .hold), ["hi", ""])
    }

    // Stop, error, outage

    func testStopOrErrorReleasesOnlyTheTextAfterTheLastToolCall() {
        var acc = AssistantAccumulator()
        acc.apply(d("Starting the scanner."))
        acc.apply(d(tool: true))
        acc.apply(d("Found 3 cameras, but", brk: true))
        var store = live(acc)
        store[1].released = true
        XCTAssertEqual(shown(store, .whole), ["hi", "Found 3 cameras, but"])
    }

    func testNoteFollowedByToolThenErrorReleasesNothing() {
        var acc = AssistantAccumulator()
        acc.apply(d("Starting the scanner."))
        acc.apply(d(tool: true))
        var store = live(acc)
        store[1].released = true
        XCTAssertEqual(shown(store, .whole), ["hi"], "a note stays a note; no empty bubble is left behind")
    }

    func testErrorNoticeIsAlwaysShown() {
        var acc = AssistantAccumulator()
        acc.apply(d("Working."))
        var store = live(acc)
        store[1].released = true
        store.append(.notice("⚠️ The hub errored"))
        XCTAssertEqual(shown(store, .whole), ["hi", "Working.", "⚠️ The hub errored"])
    }

    func testBriefDropShowsNothing() {
        XCTAssertEqual(TurnHold.mode(turnRunning: true, lostSince: t0, now: t0.addingTimeInterval(1)), .hold)
        XCTAssertEqual(TurnHold.mode(turnRunning: true, lostSince: t0, now: t0.addingTimeInterval(19.9)), .hold)
    }

    func testTwentySecondOutageReleasesTheTail() {
        XCTAssertEqual(TurnHold.mode(turnRunning: true, lostSince: t0, now: t0.addingTimeInterval(20)), .tail)
        var acc = AssistantAccumulator()
        acc.apply(d("Note."))
        acc.apply(d(tool: true))
        acc.apply(d("Partial answer", brk: true))
        XCTAssertEqual(shown(live(acc), .tail), ["hi", "Partial answer"])
    }

    func testReleaseDelayCountsDownFromTheDrop() {
        XCTAssertEqual(TurnHold.releaseDelay(lostSince: t0, now: t0.addingTimeInterval(5)), 15, accuracy: 0.001)
        XCTAssertEqual(TurnHold.releaseDelay(lostSince: t0, now: t0.addingTimeInterval(50)), 0)
    }

    func testNothingRunningMeansNoHold() {
        XCTAssertEqual(TurnHold.mode(turnRunning: false, lostSince: nil, now: t0), .whole)
        XCTAssertEqual(TurnHold.mode(turnRunning: false, lostSince: t0, now: t0.addingTimeInterval(99)), .whole)
    }

    // Earlier turns

    func testEarlierTurnsAreNeverTouched() {
        let store = [
            ChatBubble(role: "user", text: "q1"),
            ChatBubble(role: "assistant", text: "a1 note"),
            ChatBubble(role: "assistant", text: "a1 answer"),
            ChatBubble(role: "user", text: "q2"),
            ChatBubble(role: "assistant", text: "a2 running"),
        ]
        XCTAssertEqual(shown(store, .hold), ["q1", "a1 note", "a1 answer", "q2", ""])
        XCTAssertEqual(shown(store, .tail, working: false), ["q1", "a1 note", "a1 answer", "q2", "a2 running"])
    }

    // Reopening in the middle of a reply

    private func stored(_ role: String, _ blocks: [StoredContent]) -> StoredMessage {
        StoredMessage(role: role, content: blocks)
    }

    private var midReply: [StoredMessage] {
        [
            stored("user", [StoredContent(type: "text", text: "hi")]),
            stored("assistant", [StoredContent(type: "text", text: "Starting the scanner."),
                                 StoredContent(type: "toolRequest")]),
            stored("user", [StoredContent(type: "toolResponse")]),
            stored("assistant", [StoredContent(type: "text", text: "Found 3 cameras")]),
        ]
    }

    func testReopeningMidReplyHoldsTheRunningTurnsText() {
        let bubbles = ChatTranscript.bubbles(from: midReply)
        XCTAssertEqual(TurnHold.project(bubbles, mode: .hold).map(\.text), ["hi"])
    }

    func testReopenedTurnReleasesItsTailAfterAnOutage() {
        let bubbles = ChatTranscript.bubbles(from: midReply)
        XCTAssertEqual(TurnHold.project(bubbles, mode: .tail).map(\.text), ["hi", "Found 3 cameras"])
    }

    func testReopenedTurnShowsEverythingOnceItIsOver() {
        let bubbles = ChatTranscript.bubbles(from: midReply)
        XCTAssertEqual(TurnHold.project(bubbles, mode: .whole).map(\.text),
                       ["hi", "Starting the scanner.", "Found 3 cameras"])
    }

    func testStoredNoteBeforeALaterToolIsNotATail() {
        var conv = midReply
        conv.append(stored("assistant", [StoredContent(type: "toolRequest")]))
        let bubbles = ChatTranscript.bubbles(from: conv)
        XCTAssertEqual(TurnHold.project(bubbles, mode: .tail).map(\.text), ["hi"])
    }

    func testReopenedPreviousTurnsKeepTheirTextEvenWhileALaterTurnRuns() {
        let conv = [stored("user", [StoredContent(type: "text", text: "q1")]),
                    stored("assistant", [StoredContent(type: "text", text: "a1")])] + midReply
        let bubbles = ChatTranscript.bubbles(from: conv)
        XCTAssertEqual(TurnHold.project(bubbles, mode: .hold).map(\.text), ["q1", "a1", "hi"])
    }

    // Stored copy replacing the live one

    func testStoredCopyOfAFinishedTurnDoesNotReplaceTheLiveBubble() {
        var acc = AssistantAccumulator()
        acc.apply(d("Starting the scanner."))
        acc.apply(d(tool: true))
        acc.apply(d("Found 3 cameras", brk: true))
        let shownNow = live(acc)
        let storedNow = ChatTranscript.bubbles(from: [
            stored("user", [StoredContent(type: "text", text: "hi")]),
            stored("assistant", [StoredContent(type: "text", text: "Starting the scanner."), StoredContent(type: "toolRequest")]),
            stored("user", [StoredContent(type: "toolResponse")]),
            stored("assistant", [StoredContent(type: "text", text: "Found 3 cameras")]),
        ])
        XCTAssertNil(ChatTranscript.reconcile(shown: shownNow, stored: storedNow),
                     "same words: keep the live row, no swap, no double display")
    }

    func testReconcileAppliesRealChanges() {
        let shownNow = [ChatBubble(role: "user", text: "hi")]
        let storedNow = [ChatBubble(role: "user", text: "hi"), ChatBubble(role: "assistant", text: "Hello")]
        XCTAssertEqual(ChatTranscript.reconcile(shown: shownNow, stored: storedNow)?.map(\.text), ["hi", "Hello"])
    }

    func testReleasedTailBubbleIsKeptWhenTheStoredCopyEndsWithIt() {
        var b = ChatBubble(role: "assistant", text: "Note.\n\nPartial", tail: "Partial", released: true)
        b.kind = .prose
        let shownNow = [ChatBubble(role: "user", text: "hi"), b]
        let storedNow = [ChatBubble(role: "user", text: "hi"), ChatBubble(role: "assistant", text: "Note.\n\nPartial")]
        XCTAssertNil(ChatTranscript.reconcile(shown: shownNow, stored: storedNow))
    }

    // The accumulator keeps the tail, and the parser reports tool activity

    func testTailIsEmptyRightAfterAToolCallEvenBeforeMoreTextArrives() {
        var acc = AssistantAccumulator()
        acc.apply(d("A note."))
        XCTAssertEqual(acc.tail, "A note.")
        acc.apply(d(tool: true))
        XCTAssertEqual(acc.tail, "")
        XCTAssertEqual(acc.text, "A note.", "received text is never dropped")
    }

    func testParserCountsToolActivityForTheMarkerDelta() {
        var p = ReplyStreamParser()
        let req = #"data: {"type":"Message","message":{"role":"assistant","created":0,"content":[{"type":"text","text":"note"},{"type":"toolRequest","id":"t1"}]}}"#
        let res = #"data: {"type":"Message","message":{"role":"user","created":0,"content":[{"type":"toolResponse","id":"t1"}]}}"#
        XCTAssertEqual(p.toolActivityCount, 0)
        _ = p.consume(line: req)
        XCTAssertEqual(p.toolActivityCount, 1)
        _ = p.consume(line: res)
        XCTAssertEqual(p.toolActivityCount, 2)
    }

    // Voice is unchanged: the voice loop and spoken replies never read the hold

    func testHoldNeverChangesWhatTheAccumulatorHoldsForVoiceAndWatch() {
        var acc = AssistantAccumulator()
        acc.apply(d("Spoken note."))
        acc.apply(d(tool: true))
        acc.apply(d("Spoken answer.", brk: true))
        // The voice path reads acc.text directly; the hold is a projection over
        // displayed bubbles and has no way to alter it.
        XCTAssertEqual(acc.text, "Spoken note.\n\nSpoken answer.")
        XCTAssertEqual(acc.tail, "Spoken answer.")
    }
}
