import Foundation
import XCTest

final class VoiceProtocolFixtureTests: XCTestCase {
    private struct Fixture: Codable, Equatable {
        let client_messages: [VoiceClientWireMessage]
        let server_messages: [VoiceServerWireMessage]
    }

    func testSharedFixtureDecodesAndEncodesSemantically() throws {
        let decoder = JSONDecoder()
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]

        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "protocol_fixture", withExtension: "json"))
        let data = try Data(contentsOf: url)
        let fixture = try decoder.decode(Fixture.self, from: data)
        let encoded = try encoder.encode(fixture)

        let original = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let result = try XCTUnwrap(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        for key in ["client_messages", "server_messages"] {
            let expected = try XCTUnwrap(original[key] as? [Any])
            let actual = try XCTUnwrap(result[key] as? [Any])
            XCTAssertEqual(expected.map(wireValue) as NSArray, actual.map(wireValue) as NSArray, key)
        }
        XCTAssertTrue(try XCTUnwrap(original["legacy_frames"] as? [Any]).isEmpty)
    }

    // Match the hub's fixture contract: Codable discards unknown extensions,
    // and an omitted optional serializes identically to an explicit null.
    private func wireValue(_ value: Any) -> Any {
        if let fields = value as? [String: Any] {
            return fields.filter { key, value in
                !key.hasPrefix("future_") && !key.hasPrefix("unknown_") && !(value is NSNull)
            }.mapValues(wireValue)
        }
        if let items = value as? [Any] { return items.map(wireValue) }
        return value
    }
}
