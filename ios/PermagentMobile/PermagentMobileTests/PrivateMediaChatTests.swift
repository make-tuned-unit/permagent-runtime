import XCTest

final class PrivateMediaChatTests: XCTestCase {
    func testOnlyExplicitHubAcknowledgmentConfirmsPrivateRouting() throws {
        let hub = try XCTUnwrap(URL(string: "https://test.invalid/api/sessions"))
        for (header, expected) in [(nil, false), ("0", false), ("true", false), ("1", true)] as [(String?, Bool)] {
            let headers = header.map { ["x-permagent-private-media": $0] }
            let reply = try XCTUnwrap(HTTPURLResponse(url: hub, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: headers))
            XCTAssertEqual(PrivateMediaChat.confirmed(by: reply), expected)
        }
    }

    func testPrivateRoutingIsScopedByHubAndSessionAndUsesItsOwnEndpoint() throws {
        XCTAssertEqual(PrivateMediaChat.replyPath(session: "thread", isPrivate: true), "/sessions/thread/private-media/reply")
        XCTAssertEqual(PrivateMediaChat.replyPath(session: "thread", isPrivate: false), "/sessions/thread/reply")
        XCTAssertTrue(PrivateMediaChat.isCommand("  /media Bare title"))
        XCTAssertFalse(PrivateMediaChat.isCommand("/mediaeval"))
        let first = try XCTUnwrap(URL(string: "https://one.invalid"))
        let second = try XCTUnwrap(URL(string: "https://two.invalid"))
        XCTAssertNotEqual(PrivateMediaChat.key(hub: first, session: "a"), PrivateMediaChat.key(hub: second, session: "a"))
        XCTAssertNotEqual(PrivateMediaChat.key(hub: first, session: "a"), PrivateMediaChat.key(hub: first, session: "b"))
    }
}
