import XCTest

final class VoiceProtocolTypesTests: XCTestCase {
    func testEnrollmentActionsMapToInterruptionEndReason() {
        XCTAssertEqual(voiceEndReasonForEnrollmentAction(.beginEnroll), .interruption)
        XCTAssertEqual(voiceEndReasonForEnrollmentAction(.skipEnroll), .interruption)
        XCTAssertEqual(voiceEndReasonForEnrollmentAction(.clearEnroll), .interruption)
    }

    func testFeedbackFramesDecodeThroughServerWireType() throws {
        let decoder = JSONDecoder()
        let start = try decoder.decode(
            VoiceServerWireMessage.self,
            from: Data(#"{"type":"feedback_start","turn_id":"ios-7"}"#.utf8)
        )
        let end = try decoder.decode(
            VoiceServerWireMessage.self,
            from: Data(#"{"type":"feedback_end","turn_id":"ios-7","sample_rate":24000,"cancelled":true}"#.utf8)
        )
        XCTAssertEqual(start, .feedbackStart(VoiceFeedbackStartMessage(turn_id: "ios-7")))
        XCTAssertEqual(
            end,
            .feedbackEnd(VoiceFeedbackEndMessage(turn_id: "ios-7", sample_rate: 24000, cancelled: true))
        )
    }

    func testFeedbackCancelDecodesThroughClientWireType() throws {
        let decoder = JSONDecoder()
        let cancel = try decoder.decode(
            VoiceClientWireMessage.self,
            from: Data(#"{"type":"feedback_cancel","turn_id":"ios-8"}"#.utf8)
        )
        XCTAssertEqual(cancel, .feedbackCancel(VoiceFeedbackCancelMessage(turn_id: "ios-8")))
    }

    func testCapturePolicyUsesTriggerScopedCaps() {
        XCTAssertEqual(VoiceCapturePolicy.maxTurnMS(trigger: .vad), 45_000)
        XCTAssertEqual(VoiceCapturePolicy.maxTurnMS(trigger: .userTap), 60_000)
        XCTAssertEqual(
            VoiceCapturePolicy.maxTurnMS(trigger: .vad),
            VoiceCapturePolicy.automaticMaxTurnMS
        )
        XCTAssertEqual(
            VoiceCapturePolicy.maxTurnMS(trigger: .barge),
            VoiceCapturePolicy.automaticMaxTurnMS
        )
        XCTAssertEqual(
            VoiceCapturePolicy.maxTurnMS(trigger: .userTap),
            VoiceCapturePolicy.userMaxTurnMS
        )
        XCTAssertEqual(
            VoiceCapturePolicy.maxTurnMS(trigger: nil),
            VoiceCapturePolicy.userMaxTurnMS
        )
    }

    func testOnlyAutomaticCaptureGetsTheLeadIn() {
        let frames = [Data([1]), Data([2])]
        XCTAssertTrue(VoiceCapturePolicy.leadIn(frames, trigger: .userTap).isEmpty)
        XCTAssertTrue(VoiceCapturePolicy.leadIn(frames, trigger: .unknown).isEmpty)
        XCTAssertEqual(VoiceCapturePolicy.leadIn(frames, trigger: .vad), frames)
        XCTAssertEqual(VoiceCapturePolicy.leadIn(frames, trigger: .barge), frames)
    }

    func testQueuedManualAudioNeverIncludesSamplesFromBeforeThePress() {
        let frame = [Float(1), 2, 3, 4].withUnsafeBytes { Data($0) }
        func send(_ timestamp: TimeInterval) -> Data {
            VoiceCapturePolicy.manualFrame(frame, capturedAt: timestamp, pressedAt: 1, sampleRate: 8)
        }
        XCTAssertTrue(send(0.5).isEmpty)
        XCTAssertTrue(send(.nan).isEmpty)
        XCTAssertEqual(send(0.75), Data(frame.suffix(8)))
        XCTAssertEqual(send(0.74), Data(frame.suffix(4)))
        XCTAssertEqual(send(1), frame)
        XCTAssertEqual(send(1.1), frame)
    }

    func testFeedbackStartDispositionRejectsLateOrMismatchedTurns() {
        XCTAssertEqual(
            voiceFeedbackStartDisposition(
                feedbackTurnID: "ios-3",
                expectedTurnID: "ios-3",
                activeListeningTurnID: nil
            ),
            .accept
        )
        XCTAssertEqual(
            voiceFeedbackStartDisposition(
                feedbackTurnID: "ios-3",
                expectedTurnID: "ios-2",
                activeListeningTurnID: nil
            ),
            .cancel
        )
        XCTAssertEqual(
            voiceFeedbackStartDisposition(
                feedbackTurnID: "ios-3",
                expectedTurnID: "ios-3",
                activeListeningTurnID: "ios-4"
            ),
            .cancel
        )
    }

    func testAutomaticQuietRearmerArmsFromMonotonicClockWithoutFrames() {
        XCTAssertFalse(
            VoiceAutomaticQuietRearmer.shouldRearm(
                waiting: true,
                lastVoiceLikeAt: 10.0,
                now: 10.3,
                quietMS: 500
            )
        )
        XCTAssertTrue(
            VoiceAutomaticQuietRearmer.shouldRearm(
                waiting: true,
                lastVoiceLikeAt: 10.0,
                now: 10.6,
                quietMS: 500
            )
        )
    }
}
