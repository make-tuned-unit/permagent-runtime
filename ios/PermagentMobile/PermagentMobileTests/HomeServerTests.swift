import Foundation
import XCTest

final class HomeServerTests: XCTestCase {
    private let pin = String(repeating: "a", count: 64)
    private let token = String(repeating: "b", count: 64)
    private func code(_ host: String) -> String { "permagent-home-v1:\(host):\(pin):\(token)" }

    func testStrictPrivateAddressAndCredentialSeparation() throws {
        let pair = try HomePair(code: code("100.71.2.9"))
        XCTAssertEqual(pair.host, "100.71.2.9")
        for invalid in ["127.0.0.1", "100.63.1.1", "100.128.2.1", "10.0.0.1", "100.071.2.9", "100.71.2.9@other.test", "100.71.2.9/"] {
            XCTAssertThrowsError(try HomePair(code: code(invalid)))
        }
        for invalid in [code("100.71.2.9") + "1", code("100.71.2.9").replacingOccurrences(of: "permagent-home-v1", with: "henry-alert-v1")] {
            XCTAssertThrowsError(try HomePair(code: invalid))
        }
    }

    func testOnlyHomeRoutesAndNoSessionOrSecretInURL() throws {
        let pair = try HomePair(code: code("100.71.2.9"))
        for route in ["../home", "tools/media.request/../../reply", "tools/chat", "schema?x", "/sessions/abc/reply", "https://example.org/"] {
            XCTAssertThrowsError(try pair.request(route))
        }
        let req = try pair.request("tools/media.library", body: Data("{}".utf8))
        XCTAssertEqual(req.url?.absoluteString, "https://100.71.2.9:8920/henry-media/v1/tools/media.library")
        XCTAssertEqual(req.httpMethod, "POST")
        XCTAssertEqual(req.value(forHTTPHeaderField: "Authorization"), "Bearer " + token)
        XCTAssertNil(req.value(forHTTPHeaderField: "Idempotency-Key"))
        XCTAssertThrowsError(try pair.request("home", body: Data(count: 16385)))
    }

    func testTypedNestedOptionsAndRetryIdentity() throws {
        let data = Data(#"""
        {"ok":true,"result":{"home_control":1,"version":1,"tools":{"media.request":{"idempotency_required":true,
        "input":{"type":"object","properties":{"title":{"type":"string","maxLength":20},
        "quality":{"type":"object","properties":{"resolution":{"type":"integer","enum":[720,1080]},
        "hdr":{"type":"boolean"}}},"year":{"type":"integer","minimum":1880,"maximum":2150}},"required":["title"]}}}}}
        """#.utf8)
        let tool = try XCTUnwrap(HomeCatalog.parse(data).tools["media.request"])
        XCTAssertTrue(tool.input.fields().contains { $0.id == "quality.resolution" })
        for values in [[:], ["title":"   "], ["title":"Test","year":"21000"],["title":"Test","quality.hdr":"maybe"],["title":"Test","quality.resolution":"480"]] {
            XCTAssertThrowsError(try HomeCall(name: "media.request", tool: tool, values: values))
        }
        let args = ["title":"Test","quality.resolution":"1080","quality.hdr":"false"]
        let call = try HomeCall(name: "media.request", tool: tool, values: args)
        let envelope = try XCTUnwrap(JSONSerialization.jsonObject(with: call.body) as? [String:Any])
        let arguments = try XCTUnwrap(envelope["arguments"] as? [String:Any])
        let quality = try XCTUnwrap(arguments["quality"] as? [String:Any])
        XCTAssertEqual(quality["resolution"] as? Int, 1080)
        XCTAssertEqual(quality["hdr"] as? Bool, false)
        XCTAssertNil(arguments["year"])
        XCTAssertNotNil(call.key)
        let pair = try HomePair(code: code("100.71.2.9"))
        for _ in 0...1 {
            let r = try pair.request("tools/" + call.name, body: call.body, key: call.key)
            XCTAssertEqual(r.value(forHTTPHeaderField: "Idempotency-Key"), call.key)
        }
        XCTAssertNotEqual(try HomeCall(name: call.name, tool: tool, values: args).key, call.key)
    }

    func testRejectChatOnlyEnrollmentAndParseDevices() throws {
        let data = Data(#"{"ok":true,"result":{"version":1,"tools":{}}}"#.utf8)
        XCTAssertThrowsError(try HomeCatalog.parse(data))
        let response = Data(#"{"ok":true,"result":{"devices":[{"id":"light.hall","name":"Hall","state":"off","actions":["on","off"]}]}}"#.utf8)
        let devices = try JSONDecoder().decode(HomeReply<HomeDevices>.self, from: response).checked()
        XCTAssertEqual(devices.devices.first?.kind, "light")
        XCTAssertEqual(devices.devices.first?.actions, ["on","off"])
    }

    func testServerResultsPreserveIDsWithoutTreatingTextAsInstructions() throws {
        let input = Data(#"{"ok":true,"result":{"jobs":[{"title":"[test](https://invalid)","state":"queued","id":"job-id"}]}}"#.utf8)
        let result = try HomeResult(data: input)
        XCTAssertEqual(result.fields.first?.title, "[test](https://invalid)")
        XCTAssertEqual(result.fields.first?.detail, "queued")
        XCTAssertTrue(result.raw.contains("job-id"))
        XCTAssertThrowsError(try HomeResult(data: Data(#"{"ok":false,"result":{}}"#.utf8)))
    }
}
