import XCTest

final class DevicePushTests: XCTestCase {
    let pairing = HubConfig(baseURL: URL(string: "https://hub.invalid")!, token: "test-device-credential", deviceId: "phone")

    func testRegistrationIncludesOnlyTheAPNsTokenAndEnvironment() throws {
        let register = try XCTUnwrap(DevicePush.Registration(deviceToken: Data([0, 0xfe, 0x0a]), entitlement: "development"))
        let request = try DevicePush.request(pairing, registration: register)
        XCTAssertEqual(request.url?.absoluteString, "https://hub.invalid/api/devices/me/push-token")
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer test-device-credential")
        let body = try JSONSerialization.jsonObject(with: XCTUnwrap(request.httpBody)) as? [String: String]
        XCTAssertEqual(body, ["environment": "sandbox", "token": "00fe0a"])
        XCTAssertEqual(DevicePush.Environment(entitlement: "production"), .production)
        XCTAssertNil(DevicePush.Registration(deviceToken: Data(), entitlement: "production"))
        XCTAssertNil(DevicePush.Registration(deviceToken: Data([0]), entitlement: nil))
    }

    func testRemovalUsesTheSamePairedDeviceAndCarriesNoBody() throws {
        let request = try DevicePush.request(pairing, registration: nil)
        XCTAssertEqual(request.httpMethod, "DELETE")
        XCTAssertNil(request.httpBody)
        XCTAssertEqual(request.url?.path, DevicePush.path)
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer test-device-credential")
    }

    func testConsentBelongsOnlyToTheClaimingPhoneOnOneHub() {
        var other = pairing
        other.deviceId = "new-phone"
        XCTAssertNotEqual(DevicePush.preferenceKey(other), DevicePush.preferenceKey(pairing))
        other = pairing
        other.baseURL = URL(string: "https://other.invalid")!
        XCTAssertNotEqual(DevicePush.preferenceKey(other), DevicePush.preferenceKey(pairing))
        other.deviceId = nil
        XCTAssertNil(DevicePush.preferenceKey(other))
        XCTAssertFalse(DevicePush.preferenceKey(pairing)!.contains(pairing.token))
    }
}
