import XCTest

final class WatchBridgeTests: XCTestCase {
    private let projects = [
        WatchProject(id: "1", name: "Evntally", slug: "evntally"),
        WatchProject(id: "2", name: "Permagent", slug: "permagent"),
        WatchProject(id: "3", name: "Personal", slug: "personal"),
    ]

    func testExactName() {
        XCTAssertEqual(ProjectMatcher.match(spoken: "Evntally", among: projects), .one(projects[0]))
    }

    func testStripsFiller() {
        XCTAssertEqual(
            ProjectMatcher.match(spoken: "the permagent project", among: projects),
            .one(projects[1])
        )
    }

    func testAmbiguousContains() {
        // "per" is a prefix of both Permagent and Personal after normalize
        if case .many(let hits) = ProjectMatcher.match(spoken: "per", among: projects) {
            XCTAssertEqual(Set(hits.map(\.id)), Set(["2", "3"]))
        } else {
            XCTFail("expected several matches for a shared prefix")
        }
    }

    func testNoMatch() {
        XCTAssertEqual(ProjectMatcher.match(spoken: "citycircle", among: projects), .none)
    }

    func testEmptyIsNone() {
        XCTAssertEqual(ProjectMatcher.match(spoken: "   ", among: projects), .none)
    }

    func testChatEndpointStopsOnTightSilence() {
        let e = WatchEndpoint.chat
        XCTAssertFalse(e.shouldStop(heardSpeech: false, spokenFor: 0, silentFor: 5, elapsed: 5))
        XCTAssertFalse(e.shouldStop(heardSpeech: true, spokenFor: 0.1, silentFor: 1.99, elapsed: 2.09))
        XCTAssertTrue(e.shouldStop(heardSpeech: true, spokenFor: 0.1, silentFor: 2, elapsed: 2.1))
        XCTAssertFalse(WatchEndpoint.note.shouldStop(heardSpeech: true, spokenFor: 0.1, silentFor: 3, elapsed: 3.1))
        XCTAssertTrue(e.shouldStop(heardSpeech: true, spokenFor: 0.5, silentFor: 1.1, elapsed: 1.6))
        XCTAssertTrue(e.shouldStop(heardSpeech: true, spokenFor: 0.5, silentFor: 0, elapsed: e.maxDuration))
    }

    func testTextOnlyReplySurvivesRearmUntilNextSpeech() {
        var text = WatchTurnText()
        text.receiveTranscript("What time is it?")
        text.receiveReply("It's noon.", final: true)
        text.beginListening()
        text.receiveTranscript("")
        XCTAssertEqual(text.transcript, "What time is it?")
        XCTAssertEqual(text.reply, "It's noon.")
        text.heardSpeech()
        XCTAssertEqual(text, WatchTurnText())
    }

    func testServerTextCanArriveBeforeLocalSpeechDetection() {
        var text = WatchTurnText()
        text.receiveReply("Old answer", final: true)
        text.beginListening()
        text.receiveTranscript("New question")
        text.heardSpeech()
        XCTAssertEqual(text.transcript, "New question")
        XCTAssertTrue(text.reply.isEmpty)
        text.receiveReply("New", final: false)
        text.receiveReply("answer", final: false)
        XCTAssertEqual(text.reply, "New answer")
        text.receiveReply("Full answer.", final: true)
        text.receiveReply("late segment", final: false)
        XCTAssertEqual(text.reply, "Full answer.")
    }

    func testVerificationFailureDoesNotAccuseTheSpeaker() {
        XCTAssertTrue(voiceRejectionNotice(reason: "mismatch").contains("match"))
        XCTAssertTrue(voiceRejectionNotice(reason: "unavailable").contains("unavailable"))
        XCTAssertTrue(voiceRejectionNotice(reason: nil).contains("verify"))
        XCTAssertEqual(voiceRejectionNotice(reason: "future"), voiceRejectionNotice(reason: nil))
    }

    func testNoteEndpointKeepsAThinkingPause() {
        let e = WatchEndpoint.note
        XCTAssertFalse(e.shouldStop(heardSpeech: true, spokenFor: 2, silentFor: 1.1, elapsed: 3.1),
                       "a note must not cut on the chat window")
        XCTAssertTrue(e.shouldStop(heardSpeech: true, spokenFor: 2, silentFor: 1.8, elapsed: 3.8))
    }

    func testWatchInboxRequiresOriginalDeviceAndCannotSwitchRoutes() throws {
        let id = UUID().uuidString
        let device = UUID()
        let clip = WatchClip(id: id, kind: "chat", device: device)
        let wav = FileManager.default.temporaryDirectory.appendingPathComponent(clip.filename)
        defer { try? FileManager.default.removeItem(at: WatchClip.routeMarker(for: wav)) }
        XCTAssertEqual(WatchClip(file: wav), clip)
        XCTAssertTrue(clip.matches(device))
        XCTAssertFalse(clip.matches(UUID()))
        let legacy = try XCTUnwrap(WatchClip(file: URL(fileURLWithPath: "/\(id)~chat.wav")))
        XCTAssertFalse(legacy.matches(nil))
        XCTAssertFalse(legacy.matches(device))
        XCTAssertTrue(try WatchClip.reserveRoute(for: wav, home: true))
        XCTAssertTrue(try WatchClip.reserveRoute(for: wav, home: true))
        XCTAssertFalse(try WatchClip.reserveRoute(for: wav, home: false))
    }

    private func withInbox(_ test: (URL) throws -> Void) throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try test(dir)
    }

    func testInterruptedCaptureClearsPartialWordsButKeepsPreviousAnswerThroughSilence() {
        var text = WatchTurnText()
        text.receiveTranscript("First question")
        text.receiveReply("First answer", final: true)
        text.beginListening()
        text.discardPartial()
        XCTAssertEqual(text.reply, "First answer")
        XCTAssertEqual(text.transcript, "First question")
        text.beginListening()
        text.receiveTranscript("Unfinished")
        text.discardPartial()
        XCTAssertEqual(text, WatchTurnText())
    }

    func testChatCrashBeforeAndAfterAcceptance() throws {
        try withInbox { dir in
            let clip = WatchClip(id: UUID().uuidString, kind: "chat", device: UUID())
            let wav = dir.appendingPathComponent(clip.filename)
            try Data([1, 2, 3]).write(to: wav)
            XCTAssertEqual(WatchChatHandoff.recovery(for: wav), .process)
            XCTAssertTrue(try WatchClip.reserveRoute(for: wav, home: false))
            // The POST may never have left, or its acknowledgement may have been lost.
            XCTAssertEqual(WatchChatHandoff.recovery(for: wav), .review)
            XCTAssertEqual(try Data(contentsOf: wav), Data([1, 2, 3]))
            XCTAssertTrue(WatchChatHandoff.recordCompletion(for: wav))
            XCTAssertEqual(WatchChatHandoff.recovery(for: wav), .complete)
            try FileManager.default.removeItem(at: WatchClip.routeMarker(for: wav))
            // Redelivery after cleanup, and the same ID on a different phone pairing.
            XCTAssertEqual(WatchChatHandoff.recovery(for: wav), .complete)
            let other = WatchClip(id: clip.id, kind: "chat", device: UUID())
            XCTAssertEqual(WatchChatHandoff.recovery(for: dir.appendingPathComponent(other.filename)), .process)
        }
    }

    func testChatRecoveryDoesNotInterfereWithNotesOrHome() throws {
        try withInbox { dir in
            let clip = WatchClip(id: UUID().uuidString, kind: "chat", device: UUID())
            let chat = dir.appendingPathComponent(clip.filename)
            XCTAssertTrue(try WatchClip.reserveRoute(for: chat, home: true))
            XCTAssertEqual(WatchChatHandoff.recovery(for: chat), .process)
            let note = WatchClip(id: clip.id, kind: "note", device: clip.device)
            let file = dir.appendingPathComponent(note.filename)
            XCTAssertFalse(WatchChatHandoff.recordCompletion(for: file))
            XCTAssertEqual(WatchChatHandoff.recovery(for: file), .process)
            try Data("broken".utf8).write(to: WatchClip.routeMarker(for: chat))
            XCTAssertEqual(WatchChatHandoff.recovery(for: chat), .review)
        }
    }

    func testWatchChatReceiptHistoryIsBoundedAndDeduplicated() throws {
        try withInbox { dir in
            let phone = UUID()
            let urls = (0..<129).map { _ in
                dir.appendingPathComponent(WatchClip(id: UUID().uuidString, kind: "chat", device: phone).filename)
            }
            for url in urls {
                XCTAssertTrue(WatchChatHandoff.recordCompletion(for: url))
                XCTAssertTrue(WatchChatHandoff.recordCompletion(for: url))
            }
            let data = try Data(contentsOf: dir.appendingPathComponent("chat-receipts.json"))
            let stored = try JSONDecoder().decode([String].self, from: data)
            XCTAssertEqual(stored, urls.dropFirst().map(\.lastPathComponent))
            XCTAssertEqual(WatchChatHandoff.recovery(for: urls[0]), .process)
            XCTAssertEqual(WatchChatHandoff.recovery(for: urls[1]), .complete)
        }
    }

    func testUnreadableChatReceiptsCannotTriggerAnotherSubmission() throws {
        try withInbox { dir in
            let wav = dir.appendingPathComponent(WatchClip(id: UUID().uuidString, kind: "chat", device: UUID()).filename)
            let receipts = dir.appendingPathComponent("chat-receipts.json")
            try Data("broken".utf8).write(to: receipts)
            XCTAssertEqual(WatchChatHandoff.recovery(for: wav), .review)
            XCTAssertFalse(WatchChatHandoff.recordCompletion(for: wav))
            XCTAssertEqual(try Data(contentsOf: receipts), Data("broken".utf8))
        }
    }

    func testChatTurnOnlyAcceptsTheLatestUnfinishedWatchQuestion() throws {
        let suite = "WatchChatTurn.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        var turn = WatchChatTurn(defaults: defaults)
        XCTAssertFalse(turn.matches(""))
        turn.begin("old")
        XCTAssertTrue(turn.matches("old"))
        turn.begin("new")
        var restored = WatchChatTurn(defaults: defaults)
        XCTAssertFalse(restored.matches("old"))
        XCTAssertTrue(restored.matches("new"))
        restored.clear()
        XCTAssertFalse(WatchChatTurn(defaults: defaults).matches("new"))
    }

    func testRoundTripEnvelope() throws {
        let req = WatchRequest(op: .saveNote, id: "abc", text: "hello", projectId: "1")
        let data = try JSONEncoder().encode(req)
        let decoded = try JSONDecoder().decode(WatchRequest.self, from: data)
        XCTAssertEqual(decoded, req)
    }
}
