// MeetingQueueTests — the rules that were not in place when a real meeting was
// lost on 2026-08-18.
//
// The headline is `audioSurvivesAFailedUpload`. On that day the app reported
// "Couldn't reach your hub — is your Mac awake and on the tailnet?" and, six
// lines earlier in the same function, deleted the recording it had just failed
// to send: `defer { try? FileManager.default.removeItem(at: url) }` ran on the
// failure path exactly as it ran on the success path. These tests pin the
// opposite behaviour at both levels — the policy that decides, and the store
// that carries it out — and they fail against that code by construction: it
// had no seam at which "did the hub actually take this?" could be asked.
//
// Everything here is Foundation and a temporary directory. No microphone, no
// hub, no app target.

import XCTest

@MainActor
final class MeetingQueueTests: XCTestCase {

    private var createdRoot: URL?

    /// A scratch directory belonging to this test, made on first use and
    /// removed when the test ends.
    ///
    /// Deliberately NOT set up in `setUp()`/`tearDown()`. This test case is
    /// `@MainActor` because the queue it exercises is — `RecordingStore` is
    /// main-actor isolated so that "persist the transcript, THEN delete the
    /// audio" is an ordering rather than a race, and the tests have to run
    /// where that ordering is real. But `XCTestCase.setUp()` and `tearDown()`
    /// are nonisolated in the superclass, and an override cannot add
    /// isolation the overridden declaration does not have. Reaching a
    /// main-actor property from them therefore only compiles where the
    /// compiler infers the isolation away: accepted by Swift 6.3 (Xcode 26.6,
    /// where this was written), a hard error under Swift 6.0 (Xcode 16.4, the
    /// default on CI's macos-15 runner). It failed there and nowhere else.
    ///
    /// Every access below happens inside a test body, which IS main-actor
    /// isolated, so the requirement is stated by where the code lives rather
    /// than inferred from the compiler's mood. Cleanup is registered as a
    /// teardown block capturing nothing but the URL — a value — so it needs no
    /// isolation of its own.
    private var root: URL {
        if let createdRoot { return createdRoot }
        let made = FileManager.default.temporaryDirectory
            .appendingPathComponent("meeting-queue-tests-\(UUID().uuidString)", isDirectory: true)
        createdRoot = made
        addTeardownBlock { try? FileManager.default.removeItem(at: made) }
        return made
    }

    private func makeStore() -> RecordingStore { RecordingStore(root: root) }

    /// A stand-in for a finished segment of audio. Contents are irrelevant;
    /// what matters is whether the file is still there afterwards.
    @discardableResult
    private func writeClip(at url: URL, bytes: Int = 4_096) -> URL {
        try? FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true
        )
        FileManager.default.createFile(atPath: url.path, contents: Data(repeating: 0x41, count: bytes))
        return url
    }

    private func stagedClip(_ store: RecordingStore, bytes: Int = 4_096) -> URL {
        writeClip(at: store.stageURL(fileExtension: "wav"), bytes: bytes)
    }

    private func exists(_ url: URL) -> Bool { FileManager.default.fileExists(atPath: url.path) }

    func testQuickNoteUsesOneBoundReceiptAcrossLostReplyAndRestart() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = store.begin(kind: .note).id
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 8)
        XCTAssertNil(QuickNoteFiling(try XCTUnwrap(store.recording(id))))
        store.close(id)
        store.confirmTarget(id, projectId: "p1", projectName: "Aurora", pairing: pairing)
        XCTAssertTrue(store.confirmSent(id, segment: clip.id, transcript: "Save my idea"))
        let first = try XCTUnwrap(QuickNoteFiling(try XCTUnwrap(store.recording(id))))
        let restarted = makeStore()
        restarted.recoverAfterLaunch()
        var recording = try XCTUnwrap(restarted.recording(id))
        let retried = try XCTUnwrap(QuickNoteFiling(recording))
        XCTAssertEqual(retried.path, "/api/projects/p1/recordings/\(id.uuidString.lowercased())/note")
        XCTAssertEqual(first.path, retried.path)
        XCTAssertEqual(retried.body, "Save my idea")
        let json = try JSONSerialization.jsonObject(with: JSONEncoder().encode(retried)) as? [String:String]
        XCTAssertEqual(json, ["title": first.title, "body": first.body])
        recording.projectId = "other"
        XCTAssertNil(QuickNoteFiling(recording))
        recording.destination = nil
        XCTAssertNil(QuickNoteFiling(recording))
    }

    func testMeetingRequestSurvivesOfflineRetryWithOneExplicitCRMContact() throws {
        let store = makeStore()
        let destination = MeetingDestination(projectId: "p1", pairingKey: "hub:private-id",
            attendee: .init(entityUuid: "018be090-01de-72c9-a289-f58306203c2e", displayName: "Jo"))
        let id = store.begin(kind: .meeting, startedAt: Date(timeIntervalSince1970: 1_700_000_000),
            projectId: "p1", projectName: "Roadmap", destination: destination).id
        let first = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 120)
        store.confirmSent(id, segment: first.id, transcript: "Discussed")
        XCTAssertNil(MeetingFiling(try XCTUnwrap(store.recording(id))), "still recording")
        let tail = try store.adopt(fileAt: stagedClip(store), into: id, index: 1, duration: 7)
        store.close(id)
        XCTAssertNil(MeetingFiling(try XCTUnwrap(store.recording(id))), "tail still pending")
        store.confirmSent(id, segment: tail.id, transcript: "pricing.")
        let request = try XCTUnwrap(MeetingFiling(try XCTUnwrap(store.recording(id))))
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let payload = try encoder.encode(request)
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: payload) as? [String: Any])
        XCTAssertEqual(json["recordingId"] as? String, id.uuidString.lowercased())
        XCTAssertEqual(json["expectedProjectId"] as? String, "p1")
        XCTAssertEqual(json["kind"] as? String, "meeting")
        XCTAssertEqual(json["body"] as? String, "Discussed pricing.")
        XCTAssertFalse(String(decoding: payload, as: UTF8.self).contains("private-id"))
        let meta = try XCTUnwrap(json["meeting"] as? [String: Any])
        XCTAssertEqual(meta["sides"] as? String, "mic")
        XCTAssertEqual(meta["startedAt"] as? String, "2023-11-14T22:13:20Z")
        XCTAssertNotNil(meta["endedAt"] as? String)
        XCTAssertEqual(meta["attendees"] as? [[String: String]],
                       [["source": "manual", "entityUuid": "018be090-01de-72c9-a289-f58306203c2e", "displayName": "Jo"]])

        let relaunched = makeStore()
        relaunched.recoverAfterLaunch()
        let retry = try XCTUnwrap(relaunched.recording(id))
        XCTAssertEqual(retry.destination, destination)
        XCTAssertEqual(try encoder.encode(XCTUnwrap(MeetingFiling(retry))), payload)
    }

    func testDestinationCannotCarryAContactAcrossProjectsOrHubChanges() throws {
        let destination = MeetingDestination(projectId: "p1", pairingKey: "dev:phone",
            attendee: .init(entityUuid: "018be090-01de-72c9-a289-f58306203c2e", displayName: "Jo"))
        XCTAssertTrue(destination.matches(key: "dev:phone", deviceId: nil))
        XCTAssertTrue(destination.matches(key: "hub:original", deviceId: "phone"))
        XCTAssertFalse(destination.matches(key: "hub:different", deviceId: "other"))
        XCTAssertFalse(destination.matches(key: "host:other", deviceId: "phone"))
        let store = makeStore()
        let id = store.begin(kind: .meeting, projectId: "p1", destination: destination).id
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 7)
        store.confirmSent(id, segment: clip.id, transcript: "Jo will call Sam.")
        store.close(id)
        var stale = try XCTUnwrap(store.recording(id))
        stale.projectId = "p2"
        XCTAssertNil(MeetingFiling(stale))
        store.setTarget(id, projectId: "p2", projectName: "Other")
        let moved = try XCTUnwrap(store.recording(id))
        XCTAssertNil(moved.destination?.attendee)
        XCTAssertEqual(moved.destination?.pairingKey, destination.pairingKey)
        XCTAssertNil(try XCTUnwrap(MeetingFiling(moved)).meeting.attendees)
    }

    func testLegacyRecordingOmitsUnknownMetadataAndDoesNotInferAttendees() throws {
        let clip = CapturedSegment(index: 0, filename: "a.wav", duration: 12, state: .sent,
                                   transcript: "## Your notes\nJo said to add Sam.")
        let source = CapturedRecording(kind: .meeting, startedAt: Date(), projectId: "p1",
                                       isClosed: true, segments: [clip])
        let prior = try JSONEncoder().encode(source)
        var legacy = try JSONDecoder().decode(CapturedRecording.self, from: prior)
        let request = try XCTUnwrap(MeetingFiling(legacy))
        XCTAssertNil(request.meeting.attendees)
        XCTAssertNil(request.meeting.endedAt)
        XCTAssertEqual(request.body, "## Your notes\n\n## Transcript\n\n" + legacy.transcript)
        legacy.destination = .init(projectId: "p1", pairingKey: "hub:id",
                                   attendee: .init(entityUuid: "not-a-uuid", displayName: "Jo"))
        XCTAssertNil(MeetingFiling(legacy))
        legacy.destination = nil
        for path in ["", "../p", "a/b", "p#section", "p?route", "a%2Fb"] {
            legacy.projectId = path
            XCTAssertNil(MeetingFiling(legacy))
        }
        let quickNote = CapturedRecording(kind: .note, startedAt: Date(), projectId: "p1",
                                          isClosed: true, segments: [clip])
        XCTAssertNil(MeetingFiling(quickNote))
    }

    func testOnlyMatchingIdempotentReceiptReportsBoardProposals() throws {
        let id = UUID()
        let payload = """
        {"recordingId":"\(id.uuidString.lowercased())","projectId":"p","noteId":"n",
         "idempotentRecording":true,"truncated":false,"status":"completed","cardIds":["a","b","a",""]}
        """
        let receipt = try JSONDecoder().decode(MeetingReceipt.self, from: Data(payload.utf8))
        XCTAssertTrue(receipt.matches(recording: id, project: "p", note: "n"))
        XCTAssertFalse(receipt.matches(recording: UUID(), project: "p", note: "n"))
        XCTAssertFalse(receipt.matches(recording: id, project: "q", note: "n"))
        XCTAssertFalse(receipt.matches(recording: id, project: "p", note: "m"))
        XCTAssertEqual(receipt.statusLine, "2 proposed follow-ups on the board.")
        let unstable = payload.replacingOccurrences(of: "true", with: "false")
        XCTAssertFalse(try JSONDecoder().decode(MeetingReceipt.self, from: Data(unstable.utf8))
            .matches(recording: id, project: "p", note: "n"))
    }

    func testReviewUsesLatestVisibleCardsAndNeverOffersAClosedCardDraft() throws {
        let id = UUID().uuidString.lowercased()
        let contact = MeetingDestination.Attendee(entityUuid: UUID().uuidString.lowercased(), displayName: "Jo")
        let payload = """
        {"recordingId":"\(id)","projectId":"p","noteId":"n","status":"completed",
         "idempotentRecording":true,"truncated":false,
         "cardIds":["open","closed","archived","dropped","changed","ambiguous","noDraft"]}
        """
        let receipt = try JSONDecoder().decode(MeetingReceipt.self, from: Data(payload.utf8))
        let detail = """
        {"id":"\(id)","projectId":"p","noteId":"n","receipt":\(payload),
         "people":[{"personMeetingId":"m","entityUuid":"\(contact.entityUuid)"}],
         "cards":[
           {"id":"old","title":"Past","status":"open","archived":false,"superseded":false,"draft":"stale"},
           {"id":"closed","title":"Closed","status":"done","archived":false,"superseded":false,"draft":"never show"},
           {"id":"archived","title":"Archived","status":"open","archived":true,"superseded":false},
           {"id":"dropped","title":"Dropped","status":"open","archived":false,"superseded":true},
           {"id":"changed","title":"Unknown","status":"other","archived":false,"superseded":false},
           {"id":"ambiguous","title":"A","status":"open","archived":false,"superseded":false},
           {"id":"ambiguous","title":"B","status":"open","archived":false,"superseded":false},
           {"id":"open","title":"Send quote","status":"open","archived":false,"superseded":false,
            "draft":"[plain](https://example.invalid)"},
           {"id":"noDraft","title":"Call Jo","status":"open","archived":false,"superseded":false}
         ]}
        """
        let review = try XCTUnwrap(MeetingReview(data: Data(detail.utf8), receipt: receipt, attendee: contact))
        XCTAssertEqual(review.cards.map(\.id), ["open", "closed", "noDraft"])
        XCTAssertEqual(review.cards.map(\.title), ["Send quote", "Closed", "Call Jo"])
        XCTAssertEqual(review.cards.map(\.closed), [false, true, false])
        XCTAssertEqual(review.cards.map(\.draft), ["[plain](https://example.invalid)", nil, nil])
        XCTAssertTrue(review.contactConfirmed)
        let noContact = try XCTUnwrap(MeetingReview(data: Data(detail.utf8), receipt: receipt, attendee: nil))
        XCTAssertFalse(noContact.contactConfirmed)
        XCTAssertEqual(noContact.cards.count, 3)
        let other = MeetingDestination.Attendee(entityUuid: UUID().uuidString.lowercased(), displayName: "Jo")
        XCTAssertFalse(try XCTUnwrap(MeetingReview(data: Data(detail.utf8), receipt: receipt, attendee: other)).contactConfirmed)
    }

    func testOwnerPreparationIsOptionalBoundedAndOnlyDisplayedOnOpenCards() throws {
        let id = UUID().uuidString.lowercased()
        let payload = """
        {"recordingId":"\(id)","projectId":"p","noteId":"n","status":"completed",
         "idempotentRecording":true,"truncated":false,"cardIds":["open","closed","bad","long","link","old"]}
        """
        let receipt = try JSONDecoder().decode(MeetingReceipt.self, from: Data(payload.utf8))
        let prep = #"{"evidence":"I will compare plans","steps":["Compare fees","Check the renewal date"]}"#
        let detail = """
        {"id":"\(id)","projectId":"p","noteId":"n","receipt":\(payload),"people":[],"cards":[
          {"id":"open","title":"Compare","status":"open","archived":false,"superseded":false,"preparation":\(prep)},
          {"id":"closed","title":"Done","status":"done","archived":false,"superseded":false,"preparation":\(prep)},
          {"id":"bad","title":"Missing","status":"open","archived":false,"superseded":false,"preparation":"invalid"},
          {"id":"long","title":"Too long","status":"open","archived":false,"superseded":false,
           "preparation":{"evidence":"I will compare plans","steps":["\(String(repeating: "x", count: 161))"]}},
          {"id":"link","title":"Link","status":"open","archived":false,"superseded":false,
           "preparation":{"evidence":"I will compare plans","steps":["https://example.invalid"]}},
          {"id":"old","title":"Legacy","status":"open","archived":false,"superseded":false}
        ]}
        """
        let review = try XCTUnwrap(MeetingReview(data: Data(detail.utf8), receipt: receipt, attendee: nil))
        XCTAssertEqual(review.cards.count, 6)
        let material = review.cards.compactMap(\.preparation)
        XCTAssertEqual(material.count, 1)
        XCTAssertEqual(material.first?.evidence, "I will compare plans")
        XCTAssertEqual(material.first?.steps, ["Compare fees", "Check the renewal date"])
    }

    func testReviewRejectsStaleOrUnverifiedDetail() throws {
        let id = UUID().uuidString.lowercased()
        let payload = """
        {"recordingId":"\(id)","projectId":"p","noteId":"n","status":"completed",
         "idempotentRecording":true,"truncated":false,"cardIds":["a"]}
        """
        let receipt = try JSONDecoder().decode(MeetingReceipt.self, from: Data(payload.utf8))
        let detail = """
        {"id":"\(id)","projectId":"p","noteId":"n","receipt":\(payload),"people":[],"cards":[]}
        """
        for bad in [
            detail.replacingOccurrences(of: "\"id\":\"\(id)\"", with: "\"id\":\"other\""),
            detail.replacingOccurrences(of: "\"p\"", with: "\"other\""),
            detail.replacingOccurrences(of: "\"n\"", with: "\"other\""),
            detail.replacingOccurrences(of: "\"a\"", with: "\"newer-card\""),
            detail.replacingOccurrences(of: "completed", with: "running"),
            detail.replacingOccurrences(of: "true", with: "false"),
            detail.replacingOccurrences(of: payload, with: "null"),
        ] {
            XCTAssertNil(try MeetingReview(data: Data(bad.utf8), receipt: receipt, attendee: nil))
        }
    }

    func testSavedShortcutSurvivesRelaunchWithoutMeetingContentOrOtherPairings() throws {
        let store = makeStore()
        let hub = "hub:" + UUID().uuidString.lowercased()
        let phone = UUID().uuidString.lowercased()
        let person = UUID().uuidString.lowercased()
        let pairing = try XCTUnwrap(MeetingPairing(key: hub, deviceId: phone))
        let destination = pairing.destination(project: "p1",
            attendee: .init(entityUuid: person, displayName: "Private name"))
        let id = store.begin(kind: .meeting, projectId: "p1", projectName: "Private project",
                             destination: destination).id
        let segment = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 7)
        store.close(id)
        store.confirmSent(id, segment: segment.id, transcript: "Private transcript")
        let note = "mn-" + String(repeating: "e", count: 32)
        let receipt = MeetingReceipt(recordingId: id.uuidString.lowercased(), projectId: "p1", noteId: note,
            status: "completed", cardIds: ["private-card"], idempotentRecording: true, truncated: false)
        let original = try XCTUnwrap(store.recording(id))
        XCTAssertNil(MeetingBookmark(recording: original, noteId: "wrong", receipt: receipt, pairing: pairing))
        let pointer = try XCTUnwrap(MeetingBookmark(recording: original, noteId: note, receipt: receipt, pairing: pairing))
        try store.remember(pointer)
        store.markNoteSaved(id, noteId: note)
        let file = root.appendingPathComponent("last-meeting.json")
        let data = try Data(contentsOf: file)
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(json.keys), ["id", "projectId", "noteId", "pairing", "contactId", "startedAt"])
        XCTAssertFalse(String(decoding: data, as: UTF8.self).lowercased().contains("private"))
        XCTAssertTrue(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)

        let relaunched = makeStore()
        relaunched.recoverAfterLaunch()
        XCTAssertTrue(relaunched.recordings.isEmpty)
        XCTAssertEqual(relaunched.latestMeeting(for: pairing), pointer)
        XCTAssertEqual(pointer.contactId?.uuidString.lowercased(), person)
        let anotherMac = try XCTUnwrap(MeetingPairing(key: "hub:" + UUID().uuidString, deviceId: phone))
        let freshPairing = try XCTUnwrap(MeetingPairing(key: hub, deviceId: UUID().uuidString))
        XCTAssertNil(relaunched.latestMeeting(for: anotherMac))
        XCTAssertNil(relaunched.latestMeeting(for: freshPairing))
        XCTAssertFalse(original.canSend(to: anotherMac))
        XCTAssertFalse(original.canSend(to: freshPairing))
        XCTAssertFalse(original.canConfirm(on: freshPairing))
    }

    func testBrokenShortcutCannotInvalidatePendingAudioOrPartialRecording() throws {
        let store = makeStore()
        let pairing = try XCTUnwrap(MeetingPairing(key: "hub:" + UUID().uuidString, deviceId: UUID().uuidString))
        let id = store.begin(kind: .meeting, projectId: "p1", destination: pairing.destination(project: "p1")).id
        let sent = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 120)
        let held = try store.adopt(fileAt: stagedClip(store), into: id, index: 1, duration: 7)
        store.close(id)
        store.confirmSent(id, segment: sent.id, transcript: "Partial meeting")
        store.skipRemaining(id)
        store.markNoteSaved(id, noteId: "note")
        let url = root.appendingPathComponent("last-meeting.json")
        try Data("invalid".utf8).write(to: url)
        let relaunched = makeStore()
        relaunched.recoverAfterLaunch()
        XCTAssertNil(relaunched.latestMeeting(for: pairing))
        XCTAssertTrue(exists(relaunched.audioURL(recordingId: id, segment: held)))
        let partial = try XCTUnwrap(relaunched.recording(id))
        XCTAssertTrue(partial.transcript.contains("Partial meeting"))
        XCTAssertFalse(partial.isReadyToFile)
        XCTAssertFalse(partial.canConfirm(on: pairing))
    }

    func testDelayedUploadRequiresExactProjectAndClaimOrExplicitLegacyConfirmation() throws {
        let hub = "hub:" + UUID().uuidString.lowercased()
        let device = UUID().uuidString.lowercased()
        let pairing = try XCTUnwrap(MeetingPairing(key: hub, deviceId: device))
        let beforeMigration = try XCTUnwrap(MeetingPairing(key: "dev:" + device, deviceId: device))
        XCTAssertTrue(beforeMigration.matches(pairing))
        XCTAssertFalse(pairing.matches(beforeMigration))
        XCTAssertNil(MeetingPairing(key: hub, deviceId: nil))
        XCTAssertNil(MeetingPairing(key: "host:demo", deviceId: device))
        XCTAssertNil(MeetingPairing(key: "dev:" + device, deviceId: UUID().uuidString))
        let store = makeStore()
        let id = store.begin(kind: .meeting, projectId: "p1",
            destination: .init(projectId: "p1", pairingKey: hub,
                attendee: .init(entityUuid: UUID().uuidString.lowercased(), displayName: "Jo"))).id
        store.close(id)
        let prior = try XCTUnwrap(store.recording(id))
        XCTAssertFalse(prior.canSend(to: pairing))
        XCTAssertTrue(prior.canConfirm(on: pairing))
        store.confirmTarget(id, projectId: "wrong", projectName: "Other", pairing: pairing)
        XCTAssertEqual(store.recording(id), prior)
        store.confirmTarget(id, projectId: "p1", projectName: "Project", pairing: pairing)
        let confirmed = try XCTUnwrap(store.recording(id))
        XCTAssertTrue(confirmed.canSend(to: pairing))
        XCTAssertNil(confirmed.destination?.attendee)
        XCTAssertFalse(confirmed.canConfirm(on: pairing))
        var mismatch = confirmed
        mismatch.projectId = "different"
        XCTAssertFalse(mismatch.canSend(to: pairing))

        let clip = try XCTUnwrap(store.keepStranded(clipAt: stagedClip(store)))
        XCTAssertFalse(try XCTUnwrap(store.recording(clip)).canSend(to: pairing))
        store.confirmTarget(clip, projectId: "p1", projectName: "Project", pairing: pairing)
        XCTAssertTrue(try XCTUnwrap(store.recording(clip)).canSend(to: pairing))
    }

    func testTranscriptMustReachDiskBeforeTheSegmentCanBeDeleted() throws {
        let store = makeStore()
        let id = store.begin(kind: .meeting, projectId: "p1").id
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 7)
        store.close(id)
        store.markUploading(id, segment: clip.id)
        let audio = store.audioURL(recordingId: id, segment: clip)
        // Make the atomic write impossible, without depending on filesystem permissions.
        let manifest = root.appendingPathComponent("manifest.json")
        try FileManager.default.removeItem(at: manifest)
        try FileManager.default.createDirectory(at: manifest, withIntermediateDirectories: false)
        XCTAssertFalse(store.confirmSent(id, segment: clip.id, transcript: "words"))
        XCTAssertTrue(exists(audio))
        XCTAssertEqual(store.recording(id)?.nextToSend?.id, clip.id)
        XCTAssertEqual(store.recording(id)?.isReadyToFile, false)
        try FileManager.default.removeItem(at: manifest)
        XCTAssertTrue(store.confirmSent(id, segment: clip.id, transcript: "words"))
        XCTAssertFalse(exists(audio))
        XCTAssertEqual(makeStore().recording(id)?.transcript, "words")
    }

    // ── THE REGRESSION ───────────────────────────────────────────────────────

    /// The lost meeting, as a test. A segment is recorded, the upload fails,
    /// and the audio must still be on the phone afterwards — available to
    /// retry, and gone only if the user says so.
    func testAudioSurvivesAFailedUpload() throws {
        let store = makeStore()
        let recording = store.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        let segment = try store.adopt(
            fileAt: stagedClip(store), into: recording.id, index: 0, duration: 120
        )
        let audio = store.audioURL(recordingId: recording.id, segment: segment)
        XCTAssertTrue(exists(audio), "precondition: the recorded segment is on disk")

        store.markUploading(recording.id, segment: segment.id)
        store.markFailed(recording.id, segment: segment.id, error: "Couldn't reach your hub")

        XCTAssertTrue(
            exists(audio),
            "a failed upload must NEVER delete the recording — this is the 2026-08-18 data loss"
        )
        let after = try XCTUnwrap(store.recording(recording.id))
        XCTAssertEqual(after.segments.first?.state, .pending, "a failure returns the segment to the queue")
        XCTAssertEqual(after.waitingCount, 1)
        XCTAssertEqual(after.nextToSend?.id, segment.id, "and it is the next thing that will be retried")
        XCTAssertTrue(after.deletableFilenames.isEmpty, "nothing about this recording is deletable yet")
    }

    /// The rule for a composer's clip, stated where the decision is made. The
    /// lost meeting's code was, in effect, `.deleteNow` regardless.
    func testAClipGoesOnlyWhenItsWordsAreSafeOrTheOwnerSaysSo() {
        let expected: [ClipOutcome: ClipDisposition] = [
            .wordsSaved: .deleteNow,
            .wordsInChatField: .deleteNow,
            .discarded: .deleteNow,
            .notTranscribed: .retainForRetry,
            .nothingHeard: .retainForRetry,
            .screenClosed: .retainForRetry,
        ]
        XCTAssertEqual(expected.count, ClipOutcome.allCases.count, "every outcome is decided here")
        for (outcome, disposition) in expected {
            XCTAssertEqual(RetentionPolicy.disposition(after: outcome), disposition, "\(outcome)")
        }
    }

    /// The other half of the contract: once the hub HAS the words, the audio
    /// goes — otherwise the phone fills up with meetings that already landed.
    func testAudioIsDeletedOnlyAfterTheHubConfirms() throws {
        let store = makeStore()
        let recording = store.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        let segment = try store.adopt(
            fileAt: stagedClip(store), into: recording.id, index: 0, duration: 120
        )
        let audio = store.audioURL(recordingId: recording.id, segment: segment)

        store.markUploading(recording.id, segment: segment.id)
        XCTAssertTrue(exists(audio), "an upload in flight is not a confirmation")

        store.confirmSent(recording.id, segment: segment.id, transcript: "we agreed to ship on Friday")

        XCTAssertFalse(exists(audio), "confirmed receipt is the one thing that releases the audio")
        let after = try XCTUnwrap(store.recording(recording.id))
        XCTAssertEqual(after.segments.first?.state, .sent)
        XCTAssertEqual(
            after.segments.first?.transcript, "we agreed to ship on Friday",
            "the words are persisted before the audio is released, never after"
        )
    }

    /// A quick note whose transcription failed lands in the queue.
    func testAFailedQuickNoteKeepsItsClipInTheQueue() throws {
        let store = makeStore()
        let clip = stagedClip(store)

        store.retire(clipAt: clip, after: .notTranscribed)

        XCTAssertFalse(exists(clip), "the clip moved out of staging…")
        let kept = try XCTUnwrap(store.recordings.first)
        XCTAssertEqual(kept.kind, .note)
        XCTAssertTrue(kept.isClosed)
        XCTAssertEqual(kept.waitingCount, 1)
        let segment = try XCTUnwrap(kept.segments.first)
        XCTAssertTrue(
            exists(store.audioURL(recordingId: kept.id, segment: segment)),
            "…and into the queue, still on disk"
        )
    }

    func testASavedQuickNoteReleasesItsClip() {
        let store = makeStore()
        let clip = stagedClip(store)

        store.retire(clipAt: clip, after: .wordsSaved)

        XCTAssertFalse(exists(clip))
        XCTAssertTrue(store.recordings.isEmpty, "nothing to queue — the note holds the words")
    }

    /// Cancel in the note composer does not stop an upload that is under way.
    /// Its late failure must not bring back what the owner threw away.
    func testALateFailureDoesNotBringBackADiscardedClip() {
        let store = makeStore()
        let clip = stagedClip(store)

        store.retire(clipAt: clip, after: .discarded)
        store.retire(clipAt: clip, after: .notTranscribed)

        XCTAssertFalse(exists(clip))
        XCTAssertTrue(store.recordings.isEmpty)
    }

    // ── Sequencing and reassembly ────────────────────────────────────────────

    /// Upload order is index order. A segment is never overtaken by the one
    /// behind it, whatever order the network completes in.
    func testSegmentsAreSentInIndexOrder() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date())
        recording.segments = [
            CapturedSegment(index: 2, filename: "c", duration: 120),
            CapturedSegment(index: 0, filename: "a", duration: 120),
            CapturedSegment(index: 1, filename: "b", duration: 120),
        ]

        XCTAssertEqual(recording.nextToSend?.filename, "a")
        recording.markSent(recording.nextToSend!.id, transcript: "first")
        XCTAssertEqual(recording.nextToSend?.filename, "b")
        recording.markSent(recording.nextToSend!.id, transcript: "second")
        XCTAssertEqual(recording.nextToSend?.filename, "c")
        recording.markSent(recording.nextToSend!.id, transcript: "third")
        XCTAssertNil(recording.nextToSend)
    }

    /// Reassembly is by index, not by the order transcripts came back. This is
    /// what makes a meeting note read in speech order.
    func testTranscriptIsAssembledInIndexOrderNotArrivalOrder() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date())
        let third = CapturedSegment(index: 2, filename: "c", duration: 120)
        let first = CapturedSegment(index: 0, filename: "a", duration: 120)
        let second = CapturedSegment(index: 1, filename: "b", duration: 120)
        recording.segments = [third, first, second]

        // Deliberately out of order — the middle one lands last.
        recording.markSent(third.id, transcript: "and ship on Friday")
        recording.markSent(first.id, transcript: "we will cut the scope")
        recording.markSent(second.id, transcript: "review it on Thursday")

        XCTAssertEqual(recording.transcript, "we will cut the scope review it on Thursday and ship on Friday")
    }

    /// A segment still in flight contributes nothing yet — a partial
    /// transcript must not silently splice around a hole.
    func testUnsentSegmentsContributeNothingToTheTranscript() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date())
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        let b = CapturedSegment(index: 1, filename: "b", duration: 120)
        recording.segments = [a, b]
        recording.markSent(a.id, transcript: "opening remarks")

        XCTAssertEqual(recording.transcript, "opening remarks")
        XCTAssertFalse(recording.isReadyToFile, "a recording with words still in flight is not finished")
    }

    /// Giving up on a segment marks the hole honestly and KEEPS the audio.
    func testSkippingLeavesAGapMarkerAndKeepsTheAudio() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date())
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        let b = CapturedSegment(index: 1, filename: "b", duration: 120)
        let c = CapturedSegment(index: 2, filename: "c", duration: 120)
        recording.segments = [a, b, c]
        recording.markSent(a.id, transcript: "opening remarks")
        recording.markSent(c.id, transcript: "closing actions")

        recording.skipRemaining()

        XCTAssertEqual(
            recording.transcript,
            "opening remarks \(CaptureText.gapMarker) closing actions"
        )
        XCTAssertEqual(recording.deletableFilenames, ["a", "c"], "the skipped segment's audio is kept")
        XCTAssertTrue(recording.segments.first { $0.filename == "b" }!.holdsAudio)
    }

    // ── Queue state machine ──────────────────────────────────────────────────

    func testAnInFlightUploadIsRequeuedAfterACrash() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date())
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        recording.segments = [a]
        recording.markUploading(a.id)
        XCTAssertNil(recording.nextToSend, "while genuinely in flight it is not re-picked")

        recording.recoverInterruptedUploads()

        XCTAssertEqual(recording.segments.first?.state, .pending)
        XCTAssertEqual(recording.nextToSend?.id, a.id, "a process that died mid-upload leaves work to retry")
    }

    func testRetryingCountsAttemptsWithoutLosingTheSegment() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date())
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        recording.segments = [a]

        for attempt in 1...3 {
            recording.markUploading(a.id)
            recording.markFailed(a.id, error: "hub asleep")
            XCTAssertEqual(recording.segments.first?.attempts, attempt)
            XCTAssertEqual(recording.segments.first?.state, .pending, "a retry never becomes a dead end")
        }
        XCTAssertTrue(recording.segments.first!.holdsAudio, "and never releases the audio")
    }

    func testReadyToFileNeedsEverySegmentInWordsAndAHome() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date())
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        recording.segments = [a]

        XCTAssertFalse(recording.isReadyToFile, "still recording")
        recording.isClosed = true
        XCTAssertFalse(recording.isReadyToFile, "segment not sent")
        recording.markSent(a.id, transcript: "the whole meeting")
        XCTAssertFalse(recording.isReadyToFile, "no project chosen")
        recording.projectId = "p1"
        XCTAssertTrue(recording.isReadyToFile)
    }

    func testARecordingOfSilenceIsNotFiledAsANote() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date(), projectId: "p1", isClosed: true)
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        recording.segments = [a]
        recording.markSent(a.id, transcript: "   ")

        XCTAssertFalse(recording.hasWords)
        XCTAssertFalse(recording.isReadyToFile, "an empty transcript is not a note")
    }

    func testAFiledRecordingHoldingNoAudioIsFinished() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date(), projectId: "p1", isClosed: true)
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        recording.segments = [a]
        recording.markSent(a.id, transcript: "words")
        recording.savedNoteId = "note-1"

        XCTAssertTrue(recording.isFinished)
    }

    func testAFiledRecordingStillHoldingAudioIsNotFinished() {
        var recording = CapturedRecording(kind: .meeting, startedAt: Date(), projectId: "p1", isClosed: true)
        let a = CapturedSegment(index: 0, filename: "a", duration: 120)
        let b = CapturedSegment(index: 1, filename: "b", duration: 120)
        recording.segments = [a, b]
        recording.markSent(a.id, transcript: "words")
        recording.skipRemaining()
        recording.savedNoteId = "note-1"

        XCTAssertFalse(
            recording.isFinished,
            "filing the part that transcribed must not quietly discard the part that did not"
        )
    }

    // ── Durability across relaunch ───────────────────────────────────────────

    /// Kill the app; come back. The recording, its audio, and its transcripts
    /// are all still there, and anything that was mid-flight is queued again.
    func testTheQueueAndItsAudioSurviveRelaunch() throws {
        let first = makeStore()
        let recording = first.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        let a = try first.adopt(fileAt: stagedClip(first), into: recording.id, index: 0, duration: 120)
        let b = try first.adopt(fileAt: stagedClip(first), into: recording.id, index: 1, duration: 120)
        first.confirmSent(recording.id, segment: a.id, transcript: "the first two minutes")
        first.markUploading(recording.id, segment: b.id)   // …and the process dies here

        let relaunched = RecordingStore(root: root)
        relaunched.recoverAfterLaunch()

        let after = try XCTUnwrap(relaunched.recording(recording.id))
        XCTAssertEqual(after.projectName, "Roadmap", "it still knows where it was going")
        XCTAssertEqual(after.transcript, "the first two minutes", "words already won are not re-won")
        XCTAssertTrue(after.isClosed, "a recording whose process is gone is closed, not left open forever")
        XCTAssertEqual(after.nextToSend?.id, b.id, "the interrupted upload is queued again")
        XCTAssertTrue(
            exists(relaunched.audioURL(recordingId: recording.id, segment: b)),
            "and its audio is exactly where it was left"
        )
    }

    /// A clip recorded but never resolved — the app was killed between
    /// recording and transcribing. It is adopted, not swept.
    func testLaunchRecoveryAdoptsAStagedClip() throws {
        let first = makeStore()
        let clip = stagedClip(first)
        XCTAssertTrue(first.recordings.isEmpty)

        let relaunched = RecordingStore(root: root)
        relaunched.recoverAfterLaunch()

        XCTAssertFalse(exists(clip), "it moved out of staging")
        let kept = try XCTUnwrap(relaunched.recordings.first)
        XCTAssertEqual(kept.waitingCount, 1)
        XCTAssertTrue(exists(relaunched.audioURL(recordingId: kept.id, segment: kept.segments[0])))
    }

    /// The words came back, and the app died on the review screen before the
    /// note was saved. The next launch offers the recording, whole.
    func testAClipWhoseWordsWereNeverSavedIsOfferedAtTheNextLaunch() throws {
        let audio = wavBytes(seconds: 3, finalized: true)
        try audio.write(to: makeStore().stageURL(fileExtension: "wav"))

        let relaunched = makeStore()
        relaunched.recoverAfterLaunch()

        let kept = try XCTUnwrap(relaunched.recordings.first)
        XCTAssertEqual(relaunched.recordings.count, 1)
        let pairing = try newPairing()
        XCTAssertTrue(kept.canConfirm(on: pairing), "the owner can send it to a project")
        XCTAssertEqual(kept.duration, 3, accuracy: 0.01, "listed with its real length")
        let segment = try XCTUnwrap(kept.segments.first)
        XCTAssertEqual(try Data(contentsOf: relaunched.audioURL(recordingId: kept.id, segment: segment)), audio)
    }

    /// The app died while a composer recorded. Every sample is on disk, but the
    /// header still says "empty", and the Mac refuses such a file.
    func testAStagedClipIsReadableAfterTheAppDiedWhileRecording() throws {
        let audio = wavBytes(seconds: 5, finalized: false)
        try audio.write(to: makeStore().stageURL(fileExtension: "wav"))

        let relaunched = makeStore()
        relaunched.recoverAfterLaunch()

        let kept = try XCTUnwrap(relaunched.recordings.first)
        let segment = try XCTUnwrap(kept.segments.first)
        let file = relaunched.audioURL(recordingId: kept.id, segment: segment)
        XCTAssertEqual(try XCTUnwrap(WavInspector.duration(at: file)), 5, accuracy: 0.01)
        let repaired = try Data(contentsOf: file)
        XCTAssertEqual(repaired.dropFirst(44), audio.dropFirst(44), "only the two lengths changed")
    }

    /// The orphan sweep exists to clear audio nothing references. It must
    /// never run against a manifest it could not read: an unreadable manifest
    /// and an empty queue look identical, and confusing them would delete
    /// every recording on the phone.
    func testAnUnreadableManifestNeverSweepsAudio() throws {
        let first = makeStore()
        let recording = first.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        let a = try first.adopt(fileAt: stagedClip(first), into: recording.id, index: 0, duration: 120)
        let audio = first.audioURL(recordingId: recording.id, segment: a)

        try Data("{ not json".utf8).write(to: root.appendingPathComponent("manifest.json"))

        let relaunched = RecordingStore(root: root)
        relaunched.recoverAfterLaunch()

        XCTAssertTrue(exists(audio), "a manifest we cannot read is not permission to delete audio")
    }

    /// Deleting is the user's decision and nobody else's — but when they make
    /// it, it is real.
    func testUserDeletionRemovesTheRecordingAndItsAudio() throws {
        let store = makeStore()
        let recording = store.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        let a = try store.adopt(fileAt: stagedClip(store), into: recording.id, index: 0, duration: 120)
        let audio = store.audioURL(recordingId: recording.id, segment: a)

        store.remove(recording.id)

        XCTAssertFalse(exists(audio))
        XCTAssertTrue(store.recordings.isEmpty)
    }

    /// The number the meeting screen shows. It counts audio that exists only
    /// on this phone, which is the only number that matters after a failure.
    func testWaitingCountsAreAboutAudioThatIsStillOnlyHere() throws {
        let store = makeStore()
        let one = store.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        let a = try store.adopt(fileAt: stagedClip(store), into: one.id, index: 0, duration: 120)
        let b = try store.adopt(fileAt: stagedClip(store), into: one.id, index: 1, duration: 120)
        let two = store.begin(kind: .note)
        _ = try store.adopt(fileAt: stagedClip(store), into: two.id, index: 0, duration: 8)

        XCTAssertEqual(store.segmentsWaiting, 3)
        XCTAssertEqual(store.recordingsWaiting, 2)

        store.confirmSent(one.id, segment: a.id, transcript: "one")
        store.confirmSent(one.id, segment: b.id, transcript: "two")

        XCTAssertEqual(store.segmentsWaiting, 1)
        XCTAssertEqual(store.recordingsWaiting, 1)
    }

    // ── A 90-minute meeting with the hub unreachable throughout ──────────────

    /// The scenario the feature is judged on: 45 two-minute segments recorded
    /// while the Mac is asleep, every upload failing, then the hub comes back.
    func testNinetyMinutesWithNoHubLosesNothingAndDrainsInOrder() throws {
        let store = makeStore()
        let recording = store.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        var segments: [CapturedSegment] = []
        for index in 0..<45 {
            segments.append(try store.adopt(
                fileAt: stagedClip(store), into: recording.id, index: index, duration: 120
            ))
        }
        store.close(recording.id)

        // Every attempt fails, repeatedly, for the whole meeting.
        for _ in 0..<3 {
            for segment in segments {
                store.markUploading(recording.id, segment: segment.id)
                store.markFailed(recording.id, segment: segment.id, error: "Your hub isn't answering")
            }
        }

        let stranded = try XCTUnwrap(store.recording(recording.id))
        XCTAssertEqual(stranded.waitingCount, 45, "nothing was dropped")
        XCTAssertEqual(stranded.duration, 5_400, "ninety minutes of it")
        for segment in segments {
            XCTAssertTrue(exists(store.audioURL(recordingId: recording.id, segment: segment)))
        }

        // The Mac wakes up. Everything drains, in order.
        var order: [Int] = []
        while let next = store.recording(recording.id)?.nextToSend {
            order.append(next.index)
            store.confirmSent(recording.id, segment: next.id, transcript: "part \(next.index)")
        }
        XCTAssertEqual(order, Array(0..<45), "drained in speech order, not arrival order")

        let drained = try XCTUnwrap(store.recording(recording.id))
        XCTAssertTrue(drained.isReadyToFile)
        XCTAssertTrue(drained.transcript.hasPrefix("part 0 part 1 "))
        for segment in segments {
            XCTAssertFalse(
                exists(store.audioURL(recordingId: recording.id, segment: segment)),
                "and only now is the audio released"
            )
        }
    }


    private func newPairing() throws -> MeetingPairing {
        try XCTUnwrap(MeetingPairing(key: "hub:" + UUID().uuidString.lowercased(), deviceId: UUID().uuidString))
    }

    private func beginMeeting(_ store: RecordingStore, _ pairing: MeetingPairing) -> UUID {
        store.begin(kind: .meeting, projectId: "p1", destination: pairing.destination(project: "p1")).id
    }

    func testInterruptedAdoptionRecoversTheMovedTailBeforeFiling() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let first = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 30)
        XCTAssertTrue(store.confirmSent(id, segment: first.id, transcript: "Before"))
        let manifest = root.appendingPathComponent("manifest.json")
        let previous = try Data(contentsOf: manifest)
        let tail = try store.adopt(fileAt: stagedClip(store), into: id, index: 1, duration: 9)
        // Kill between the file move and the atomic manifest replacement.
        try previous.write(to: manifest, options: .atomic)
        let recovered = makeStore()
        recovered.recoverAfterLaunch()
        let after = try XCTUnwrap(recovered.recording(id))
        XCTAssertTrue(after.canSend(to: pairing))
        XCTAssertEqual(after.transcript, "Before")
        XCTAssertEqual(after.ordered.map(\.index), [0, 1])
        XCTAssertEqual(after.nextToSend?.filename, tail.filename)
        XCTAssertNil(recovered.prepareToFile(id))

        let again = makeStore()
        again.recoverAfterLaunch()
        let next = try XCTUnwrap(again.recording(id)?.nextToSend)
        XCTAssertEqual(next.id, after.nextToSend?.id)
        XCTAssertTrue(again.confirmSent(id, segment: next.id, transcript: "After"))
        XCTAssertEqual(again.prepareToFile(id)?.transcript, "Before After")
        again.markNoteSaved(id, noteId: "note")
        XCTAssertNil(again.recording(id))
        XCTAssertNil(makeStore().recording(id))
    }

    func testMalformedSiblingCannotEraseTheOnlyTranscriptBeforeFiling() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 23)
        store.close(id)
        XCTAssertTrue(store.confirmSent(id, segment: clip.id, transcript: "Keep these words."))
        XCTAssertFalse(exists(store.audioURL(recordingId: id, segment: clip)))
        let badId = beginMeeting(store, pairing)
        let other = try store.adopt(fileAt: stagedClip(store), into: badId, index: 0, duration: 12)
        store.close(badId)
        let manifest = root.appendingPathComponent("manifest.json")
        var rows = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: manifest)) as? [[String: Any]])
        rows[1]["kind"] = "future-format"
        rows[1]["futureTranscript"] = "Also keep this."
        try JSONSerialization.data(withJSONObject: rows).write(to: manifest, options: .atomic)

        for _ in 0..<2 {
            let restored = makeStore()
            restored.recoverAfterLaunch()
            let intact = try XCTUnwrap(restored.prepareToFile(id))
            XCTAssertEqual(intact.transcript, "Keep these words.")
            XCTAssertTrue(intact.canSend(to: pairing))
            let held = try XCTUnwrap(restored.recording(badId))
            XCTAssertTrue(held.hasUnreadableManifest)
            XCTAssertFalse(held.canSend(to: pairing))
            XCTAssertFalse(held.canConfirm(on: pairing))
            XCTAssertNil(held.destination)
            let retained = try XCTUnwrap(JSONSerialization.jsonObject(with: heldBytes(badId)) as? [[String: Any]])
            XCTAssertEqual(retained.count, 1, "No second copy of the healthy recording")
            XCTAssertEqual(retained.first?["futureTranscript"] as? String, "Also keep this.")
            XCTAssertTrue(exists(restored.audioURL(recordingId: badId, segment: other)))
        }
        let removing = makeStore()
        XCTAssertTrue(removing.remove(badId))
        XCTAssertNil(makeStore().recording(badId))
        XCTAssertEqual(makeStore().recording(id)?.transcript, "Keep these words.")
        XCTAssertFalse(exists(removing.audioURL(recordingId: badId, segment: other)))
    }

    private func heldBytes(_ id: UUID) throws -> Data {
        let data = try Data(contentsOf: root.appendingPathComponent("manifest.json"))
        let rows = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        let row = try XCTUnwrap(rows.first { $0["id"] as? String == id.uuidString })
        return try XCTUnwrap(Data(base64Encoded: try XCTUnwrap(row["unreadableManifest"] as? String)))
    }

    func testDuplicateManifestIDsCannotChooseARecipientOrRetireAudio() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 12)
        store.close(id)
        let first = try XCTUnwrap(store.recording(id))
        var second = first
        second.destination = try newPairing().destination(project: "p1")
        second.markSent(clip.id, transcript: "Different account.")
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        try encoder.encode([second, first]).write(to: root.appendingPathComponent("manifest.json"))
        for _ in 0..<2 {
            let restored = makeStore()
            restored.recoverAfterLaunch()
            XCTAssertEqual(restored.recordings.count, 1)
            let held = try XCTUnwrap(restored.recording(id))
            XCTAssertTrue(held.hasUnreadableManifest)
            XCTAssertTrue(held.heldLocally(for: pairing))
            XCTAssertFalse(held.canConfirm(on: pairing))
            XCTAssertNil(held.destination)
            XCTAssertNil(restored.prepareToFile(id))
            XCTAssertNil(restored.beginUpload(id, segment: clip, pairing: pairing))
            XCTAssertTrue(exists(restored.audioURL(recordingId: id, segment: clip)))
            let originals = try XCTUnwrap(JSONSerialization.jsonObject(with: heldBytes(id)) as? [Any])
            XCTAssertEqual(originals.count, 2)
        }
    }

    func testMixedHeldAndSendableDataIsPreservedWithoutChoosingEither() throws {
        let pairing = try newPairing()
        let store = makeStore()
        let id = beginMeeting(store, pairing)
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 2)
        store.close(id)
        XCTAssertTrue(store.confirmSent(id, segment: clip.id, transcript: "Pending text."))
        let manifest = root.appendingPathComponent("manifest.json")
        var rows = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: manifest)) as? [[String: Any]])
        let opaque = Data("Held words.".utf8).base64EncodedString()
        rows[0]["unreadableManifest"] = opaque
        try JSONSerialization.data(withJSONObject: rows).write(to: manifest, options: .atomic)
        for _ in 0..<2 {
            let restored = makeStore()
            restored.recoverAfterLaunch()
            let held = try XCTUnwrap(restored.recording(id))
            XCTAssertTrue(held.heldLocally(for: pairing))
            XCTAssertNil(held.destination)
            XCTAssertNil(restored.prepareToFile(id))
            let originals = try XCTUnwrap(JSONSerialization.jsonObject(with: heldBytes(id)) as? [[String: Any]])
            XCTAssertEqual(originals.first?["unreadableManifest"] as? String, opaque)
            let pieces = try XCTUnwrap(originals.first?["segments"] as? [[String: Any]])
            XCTAssertEqual(pieces.first?["transcript"] as? String, "Pending text.")
        }
    }

    func testTruncatedManifestBytesSurviveUntilExplicitLocalDeletion() throws {
        let pairing = try newPairing()
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let manifest = root.appendingPathComponent("manifest.json")
        let original = Data(#"[{"transcript":"Only copy.","segments":["#.utf8)
        try original.write(to: manifest)
        let restore = makeStore()
        restore.recoverAfterLaunch()
        let held = try XCTUnwrap(restore.recordings.first)
        XCTAssertTrue(held.hasUnreadableManifest)
        XCTAssertTrue(held.heldLocally(for: pairing))
        XCTAssertNil(held.nextToSend)
        XCTAssertEqual(try heldBytes(held.id), original)
        let next = makeStore()
        next.recoverAfterLaunch()
        next.confirmTarget(held.id, projectId: "p1", projectName: "Project", pairing: pairing)
        XCTAssertNil(next.recording(held.id)?.destination)
        XCTAssertEqual(try heldBytes(held.id), original)
        XCTAssertTrue(next.remove(held.id))
        XCTAssertTrue(makeStore().recordings.isEmpty)
    }

    func testAFileLinkIsNotAuthorityToReadOrOverwriteAQueue() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 1)
        let manifest = root.appendingPathComponent("manifest.json")
        let elsewhere = root.appendingPathComponent("different.json")
        let original = try Data(contentsOf: manifest)
        try FileManager.default.moveItem(at: manifest, to: elsewhere)
        try FileManager.default.createSymbolicLink(at: manifest, withDestinationURL: elsewhere)
        let restored = makeStore()
        restored.recoverAfterLaunch()
        XCTAssertTrue(restored.recordings.isEmpty)
        XCTAssertNil(restored.beginUpload(id, segment: clip, pairing: pairing))
        XCTAssertTrue(exists(restored.audioURL(recordingId: id, segment: clip)))
        XCTAssertEqual(try Data(contentsOf: elsewhere), original)
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: manifest.path), elsewhere.path)
    }

    func testMissingManifestRecoversOnlyRecognizedAudioAndRequiresAProject() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 3, duration: 7)
        try FileManager.default.removeItem(at: root.appendingPathComponent("manifest.json"))
        let other = writeClip(at: root.appendingPathComponent("legacy/other.wav"))
        let unknown = writeClip(at: store.directory(for: UUID()).appendingPathComponent("unknown.wav"))

        let recovered = makeStore()
        recovered.recoverAfterLaunch()
        let item = try XCTUnwrap(recovered.recording(id))
        XCTAssertEqual(recovered.recordings.count, 1)
        XCTAssertEqual(item.nextToSend?.filename, clip.filename)
        XCTAssertEqual(item.kind, .note)
        XCTAssertNil(item.destination)
        XCTAssertNil(item.projectId)
        XCTAssertFalse(item.canSend(to: pairing))
        XCTAssertTrue(item.canConfirm(on: pairing))
        XCTAssertTrue(exists(other))
        XCTAssertTrue(exists(unknown))
        recovered.confirmTarget(id, projectId: "p2", projectName: "Confirmed", pairing: pairing)
        XCTAssertTrue(try XCTUnwrap(recovered.recording(id)).canSend(to: pairing))
    }

    func testCorruptManifestAdoptsInProgressAndFinalizedFilesExactlyOnce() throws {
        let store = makeStore()
        let id = beginMeeting(store, try newPairing())
        _ = try store.adopt(fileAt: stagedClip(store), into: id, index: 2, duration: 10)
        let pending = store.directory(for: id).appendingPathComponent("recording-0001.wav")
        try wavBytes(seconds: 3, finalized: false).write(to: pending)
        try Data("{broken".utf8).write(to: root.appendingPathComponent("manifest.json"))
        let recovered = makeStore()
        recovered.recoverAfterLaunch()
        let item = try XCTUnwrap(recovered.recording(id))
        XCTAssertEqual(item.ordered.map(\.filename), ["segment-0001.wav", "segment-0002.wav"])
        XCTAssertEqual(item.ordered.first?.duration, 3)
        XCTAssertNil(item.destination)
        XCTAssertFalse(exists(pending))
        let again = makeStore()
        again.recoverAfterLaunch()
        let repeated = try XCTUnwrap(again.recording(id))
        XCTAssertEqual(repeated.ordered, item.ordered)
        for segment in repeated.ordered {
            XCTAssertTrue(exists(again.audioURL(recordingId: id, segment: segment)))
        }
    }

    func testReadyPrefixChecksLiveStopAndTheInstantBeforeFiling() throws {
        let store = makeStore()
        let id = beginMeeting(store, try newPairing())
        let first = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 9)
        XCTAssertTrue(store.confirmSent(id, segment: first.id, transcript: "A"))
        let liveTail = store.directory(for: id).appendingPathComponent("recording-0001.wav")
        try wavBytes(seconds: 0.01, finalized: false).write(to: liveTail)
        store.close(id)
        let second = try XCTUnwrap(store.recording(id)?.nextToSend)
        XCTAssertEqual(second.index, 1)
        XCTAssertEqual(second.duration, 0.01, accuracy: 0.001)
        XCTAssertTrue(store.confirmSent(id, segment: second.id, transcript: "B"))
        XCTAssertTrue(try XCTUnwrap(store.recording(id)).isReadyToFile)
        let late = store.directory(for: id).appendingPathComponent("segment-0002.wav")
        try wavBytes(seconds: 1, finalized: true).write(to: late)
        XCTAssertNil(store.prepareToFile(id))
        XCTAssertEqual(store.recording(id)?.nextToSend?.index, 2)
        XCTAssertTrue(exists(late))
    }

    func testUnexpectedAudioDuringFilingKeepsReceiptAndBytesWithoutReposting() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let first = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 9)
        XCTAssertTrue(store.confirmSent(id, segment: first.id, transcript: "A"))
        store.close(id)
        XCTAssertNotNil(store.prepareToFile(id))
        let late = writeClip(at: store.directory(for: id).appendingPathComponent("segment-0001.wav"))
        store.markNoteSaved(id, noteId: "saved")
        let again = makeStore()
        again.recoverAfterLaunch()
        let after = try XCTUnwrap(again.recording(id))
        XCTAssertEqual(after.savedNoteId, "saved")
        XCTAssertNil(after.nextToSend)
        XCTAssertFalse(after.isReadyToFile)
        XCTAssertTrue(after.heldLocally(for: pairing))
        XCTAssertTrue(exists(late))
    }

    func testConflictingFilesNeverOverwriteOrDispatchEitherCandidate() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let first = writeClip(at: store.directory(for: id).appendingPathComponent("segment-0000.wav"), bytes: 3_000)
        let second = writeClip(at: store.directory(for: id).appendingPathComponent("recording-0000.wav"), bytes: 6_000)
        XCTAssertThrowsError(try store.adopt(fileAt: second, into: id, index: 0, duration: 10))
        store.close(id)
        let row = try XCTUnwrap(store.recording(id))
        XCTAssertTrue(row.heldLocally(for: pairing))
        XCTAssertFalse(row.canConfirm(on: pairing))
        XCTAssertNil(row.nextToSend)
        XCTAssertEqual(try Data(contentsOf: first).count, 3_000)
        XCTAssertEqual(try Data(contentsOf: second).count, 6_000)
    }

    func testOnlyProvenEmptyStubsAreDisposable() throws {
        let store = makeStore()
        let missing = store.stageURL(fileExtension: "wav")
        XCTAssertFalse(WavInspector.isEmptyStub(at: missing))
        try wavBytes(seconds: 0, finalized: false).write(to: missing)
        XCTAssertTrue(WavInspector.isEmptyStub(at: missing))
        try wavBytes(seconds: 0.01, finalized: false).write(to: missing)
        XCTAssertFalse(WavInspector.isEmptyStub(at: missing))
        try Data("unknown".utf8).write(to: missing)
        XCTAssertFalse(WavInspector.isEmptyStub(at: missing))
    }

    func testSilentSegmentSurvivesRestartAndAllowsLaterWordsWithoutAutoFiling() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let a = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 10)
        let b = try store.adopt(fileAt: stagedClip(store), into: id, index: 1, duration: 7)
        store.close(id)
        store.markUploading(id, segment: a.id)
        XCTAssertFalse(store.confirmSent(id, segment: a.id, transcript: " \t\n"))
        XCTAssertEqual(store.recording(id)?.nextToSend?.id, b.id)
        store.markUploading(id, segment: b.id)
        let recovered = makeStore()
        recovered.recoverAfterLaunch()
        let row = try XCTUnwrap(recovered.recording(id))
        XCTAssertEqual(row.unheardCount, 1)
        XCTAssertEqual(row.nextToSend?.id, b.id, "only the interrupted upload is retried")
        XCTAssertTrue(recovered.confirmSent(id, segment: b.id, transcript: "End"))
        XCTAssertNil(recovered.prepareToFile(id))
        XCTAssertNil(recovered.recording(id)?.nextToSend)
        XCTAssertTrue(exists(recovered.audioURL(recordingId: id, segment: a)))

        let replacement = try XCTUnwrap(MeetingPairing(key: pairing.key, deviceId: UUID().uuidString))
        recovered.retryUnheard(id, pairing: replacement)
        XCTAssertNil(recovered.recording(id)?.nextToSend)
        recovered.retryUnheard(id, pairing: pairing)
        XCTAssertEqual(recovered.recording(id)?.nextToSend?.id, a.id)
        XCTAssertTrue(recovered.confirmSent(id, segment: a.id, transcript: "Beginning"))
        XCTAssertEqual(recovered.prepareToFile(id)?.transcript, "Beginning End")
        XCTAssertFalse(exists(recovered.audioURL(recordingId: id, segment: a)))
    }

    func testManualPartialFilingKeepsSilentAudioAndRejectsALateResponse() throws {
        let store = makeStore()
        let id = beginMeeting(store, try newPairing())
        let a = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 9)
        let b = try store.adopt(fileAt: stagedClip(store), into: id, index: 1, duration: 9)
        store.close(id)
        XCTAssertTrue(store.confirmSent(id, segment: a.id, transcript: "Start"))
        XCTAssertFalse(store.confirmSent(id, segment: b.id, transcript: ""))
        XCTAssertNil(store.prepareToFile(id))
        store.skipRemaining(id)
        XCTAssertEqual(store.prepareToFile(id)?.transcript, "Start " + CaptureText.gapMarker)
        store.markNoteSaved(id, noteId: "saved")
        XCTAssertFalse(store.confirmSent(id, segment: b.id, transcript: "too late"))
        XCTAssertTrue(exists(store.audioURL(recordingId: id, segment: b)))
    }

    func testNewDeviceOnTheSameHubCannotRetargetButLocalDeletionWorks() throws {
        let store = makeStore()
        let original = try newPairing()
        let replacement = try XCTUnwrap(MeetingPairing(key: original.key, deviceId: UUID().uuidString))
        let id = beginMeeting(store, original)
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 4)
        store.close(id)
        let before = try XCTUnwrap(store.recording(id))
        XCTAssertFalse(before.heldLocally(for: original))
        XCTAssertTrue(before.heldLocally(for: replacement))
        XCTAssertTrue(before.heldLocally(for: nil))
        store.confirmTarget(id, projectId: "p1", projectName: "Other", pairing: replacement)
        XCTAssertEqual(store.recording(id), before)
        XCTAssertTrue(store.remove(id))
        XCTAssertFalse(exists(store.audioURL(recordingId: id, segment: clip)))
    }

    func testTrustedButStaleManifestCannotAdoptAnUnlistedRecordingIntoAnExistingProject() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let bound = beginMeeting(store, pairing)
        _ = try store.adopt(fileAt: stagedClip(store), into: bound, index: 0, duration: 4)
        let url = root.appendingPathComponent("manifest.json")
        let old = try Data(contentsOf: url)
        let lost = beginMeeting(store, pairing)
        let audio = try store.adopt(fileAt: stagedClip(store), into: lost, index: 0, duration: 9)
        try old.write(to: url, options: .atomic)
        let restored = makeStore()
        restored.recoverAfterLaunch()
        XCTAssertTrue(try XCTUnwrap(restored.recording(bound)).canSend(to: pairing))
        let unbound = try XCTUnwrap(restored.recording(lost))
        XCTAssertFalse(unbound.canSend(to: pairing))
        XCTAssertTrue(unbound.canConfirm(on: pairing))
        XCTAssertNil(restored.beginUpload(lost, segment: try XCTUnwrap(unbound.nextToSend), pairing: pairing))
        XCTAssertTrue(exists(restored.audioURL(recordingId: lost, segment: audio)))
    }

    func testUploadChecksCurrentPairingExactIndexAndDurableManifestBeforeTransfer() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let a = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 9)
        let b = try store.adopt(fileAt: stagedClip(store), into: id, index: 1, duration: 5)
        store.close(id)
        XCTAssertNil(store.beginUpload(id, segment: a, pairing: try newPairing()))
        XCTAssertNil(store.beginUpload(id, segment: b, pairing: pairing))
        let manifest = root.appendingPathComponent("manifest.json")
        try FileManager.default.removeItem(at: manifest)
        try FileManager.default.createDirectory(at: manifest, withIntermediateDirectories: false)
        XCTAssertNil(store.beginUpload(id, segment: a, pairing: pairing))
        XCTAssertEqual(store.recording(id)?.nextToSend?.id, a.id)
        XCTAssertTrue(exists(store.audioURL(recordingId: id, segment: a)))
        try FileManager.default.removeItem(at: manifest)
        let latest = try XCTUnwrap(store.recording(id)?.nextToSend)
        XCTAssertEqual(store.beginUpload(id, segment: latest, pairing: pairing)?.count, 4_096)
        XCTAssertNil(store.beginUpload(id, segment: latest, pairing: pairing))
        let again = makeStore()
        again.recoverAfterLaunch()
        XCTAssertEqual(again.recording(id)?.nextToSend?.id, a.id)
    }

    func testLegacyBlankSuccessIsHeldEvenWhenThereAreOtherWords() throws {
        let store = makeStore()
        let id = beginMeeting(store, try newPairing())
        let good = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 9)
        let silent = try store.adopt(fileAt: stagedClip(store), into: id, index: 1, duration: 6)
        store.close(id)
        XCTAssertTrue(store.confirmSent(id, segment: good.id, transcript: "Only the start"))
        var legacy = try XCTUnwrap(store.recording(id))
        legacy.apply({ $0.state = .sent; $0.transcript = "  " }, to: silent.id)
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        try encoder.encode([legacy]).write(to: root.appendingPathComponent("manifest.json"))
        let again = makeStore()
        again.recoverAfterLaunch()
        let after = try XCTUnwrap(again.recording(id))
        XCTAssertEqual(after.unheardCount, 1)
        XCTAssertNil(again.prepareToFile(id))
        XCTAssertEqual(after.deletableFilenames, [good.filename])
        XCTAssertTrue(exists(again.audioURL(recordingId: id, segment: silent)))
    }

    func testUnexpectedFileBlocksAutomaticRetirementEvenAfterANoteReceipt() throws {
        let store = makeStore()
        let pairing = try newPairing()
        let id = beginMeeting(store, pairing)
        let clip = try store.adopt(fileAt: stagedClip(store), into: id, index: 0, duration: 9)
        store.close(id)
        XCTAssertTrue(store.confirmSent(id, segment: clip.id, transcript: "Done"))
        XCTAssertNotNil(store.prepareToFile(id))
        let unknown = writeClip(at: store.directory(for: id).appendingPathComponent("other-audio.wav"))
        store.markNoteSaved(id, noteId: "note")
        XCTAssertTrue(exists(unknown))
        let held = try XCTUnwrap(store.recording(id))
        XCTAssertTrue(held.heldLocally(for: pairing))
        XCTAssertNil(held.nextToSend)
        XCTAssertFalse(held.isReadyToFile)
    }

    // ── WAV fixtures ─────────────────────────────────────────────────────────

    /// A real 16 kHz mono 16-bit RIFF/WAVE file — the exact shape the meeting
    /// recorder writes. `finalized: false` reproduces what a recorder KILLED
    /// mid-segment leaves behind: every sample on disk, and the two length
    /// fields still saying nothing was written.
    private func wavBytes(seconds: Double, finalized: Bool) -> Data {
        let rate = 16_000, bytesPerFrame = 2
        let payload = Int(Double(rate * bytesPerFrame) * seconds)
        func le32(_ v: Int) -> Data {
            let u = UInt32(v)
            return Data([UInt8(u & 0xFF), UInt8((u >> 8) & 0xFF), UInt8((u >> 16) & 0xFF), UInt8((u >> 24) & 0xFF)])
        }
        func le16(_ v: Int) -> Data {
            let u = UInt16(v)
            return Data([UInt8(u & 0xFF), UInt8((u >> 8) & 0xFF)])
        }
        var d = Data("RIFF".utf8)
        d.append(le32(finalized ? 36 + payload : 36))
        d.append(Data("WAVE".utf8))
        d.append(Data("fmt ".utf8))
        d.append(le32(16))
        d.append(le16(1))                        // PCM
        d.append(le16(1))                        // mono
        d.append(le32(rate))
        d.append(le32(rate * bytesPerFrame))     // byte rate
        d.append(le16(bytesPerFrame))            // block align
        d.append(le16(16))                       // bits per sample
        d.append(Data("data".utf8))
        d.append(le32(finalized ? payload : 0))
        d.append(Data(repeating: 0x01, count: payload))
        return d
    }

    // ── The unfinished segment a kill leaves behind ──────────────────────────

    /// Measured against the hub's own decoder on 2026-08-19: a WAV whose
    /// lengths were never finalised is rejected outright — "wav: missing data
    /// chunk" — and the whole two minutes is lost even though every sample is
    /// on disk. Rewriting the two fields from the real file length is the
    /// difference between losing that piece and keeping it.
    func testAnUnfinalisedSegmentIsRepairedRatherThanLost() throws {
        let url = root.appendingPathComponent("killed.wav")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        try wavBytes(seconds: 30, finalized: false).write(to: url)

        XCTAssertNil(WavInspector.duration(at: url), "as written, the header claims no audio at all")

        XCTAssertTrue(WavInspector.repairHeaderIfNeeded(at: url))

        XCTAssertEqual(try XCTUnwrap(WavInspector.duration(at: url)), 30, accuracy: 0.01)
        let repaired = try Data(contentsOf: url)
        let layout = try XCTUnwrap(WavInspector.layout(of: repaired))
        XCTAssertEqual(layout.declaredDataSize, repaired.count - layout.payloadOffset)
    }

    func testAFinalisedSegmentIsLeftAlone() throws {
        let url = root.appendingPathComponent("clean.wav")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        try wavBytes(seconds: 12, finalized: true).write(to: url)

        XCTAssertFalse(WavInspector.repairHeaderIfNeeded(at: url), "nothing to fix, nothing touched")
        XCTAssertEqual(try XCTUnwrap(WavInspector.duration(at: url)), 12, accuracy: 0.01)
    }

    /// The whole "app killed mid-meeting" story, end to end: the segments that
    /// completed are queued, and so is the one that was being written.
    func testLaunchRecoveryRescuesTheSegmentBeingWrittenWhenTheAppDied() throws {
        let first = makeStore()
        let recording = first.begin(kind: .meeting, projectId: "p1", projectName: "Roadmap")
        _ = try first.adopt(fileAt: stagedClip(first), into: recording.id, index: 0, duration: 120)
        // …and the recorder was part-way through the next piece when the phone
        // died, so it never reached the manifest.
        let inProgress = first.directory(for: recording.id)
            .appendingPathComponent("\(RecordingStore.inProgressPrefix)0001.wav")
        try wavBytes(seconds: 47, finalized: false).write(to: inProgress)

        let relaunched = RecordingStore(root: root)
        relaunched.recoverAfterLaunch()

        let after = try XCTUnwrap(relaunched.recording(recording.id))
        XCTAssertEqual(after.segments.count, 2, "the unfinished piece was rescued, not swept")
        let rescued = try XCTUnwrap(after.ordered.last)
        XCTAssertEqual(rescued.index, 1, "and it sits after the piece before it")
        XCTAssertEqual(rescued.duration, 47, accuracy: 0.1, "its real length, read back from the repaired header")
        XCTAssertTrue(exists(relaunched.audioURL(recordingId: recording.id, segment: rescued)))
        XCTAssertFalse(exists(inProgress))
    }

    // ── Small honest details ─────────────────────────────────────────────────

    func testElapsedReadsAsAMeetingLength() {
        XCTAssertEqual(CaptureText.elapsed(0), "0:00")
        XCTAssertEqual(CaptureText.elapsed(65), "1:05")
        XCTAssertEqual(CaptureText.elapsed(600), "10:00")
        XCTAssertEqual(CaptureText.elapsed(5_400), "1:30:00", "the length that used to be impossible")
        XCTAssertEqual(CaptureText.elapsed(-5), "0:00")
    }
}
