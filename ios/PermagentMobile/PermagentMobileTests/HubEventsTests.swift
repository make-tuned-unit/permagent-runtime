import Foundation
import XCTest

final class HubEventsTests: XCTestCase {
    func testEventHandshakeUsesPairedBearerOnBothTransports() throws {
        for (input, expected) in [
            ("http://hub.local:3001", "ws://hub.local:3001/events"),
            ("https://hub.example.test/ui/#claim=used", "wss://hub.example.test/events"),
        ] {
            let url = try XCTUnwrap(URL(string: input))
            let request = try XCTUnwrap(HubEvents.request(baseURL: url, token: "paired-device"))
            XCTAssertEqual(request.url?.absoluteString, expected)
            XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer paired-device")
        }
    }
    func testReplayedChatSwitchDoesNotReplaceTheCurrentConversation() throws {
        let decoder = JSONDecoder()
        let replay = #"{"type":"current_chat_session_changed","replayed":true,"payload":{"session_id":"older"}}"#
        let live = #"{"type":"current_chat_session_changed","payload":{"session_id":"new","origin_client":"desktop"}}"#
        XCTAssertNil(HubEvents.Frame.live(replay, decoder: decoder))
        let frame = try XCTUnwrap(HubEvents.Frame.live(live, decoder: decoder))
        XCTAssertEqual(frame.payload?.session_id, "new")
        XCTAssertEqual(frame.payload?.origin_client, "desktop")
    }

}
