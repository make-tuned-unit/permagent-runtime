import XCTest

// Re-pairing a phone whose hub address went stale: show the host without
// scheme/port noise, and replace the stored pairing ONLY after the new one
// succeeds.

final class HubAddressTests: XCTestCase {
    func testStripsSchemeAndPort() {
        XCTAssertEqual(HubAddress.displayHost(for: URL(string: "http://jesses-mac-mini-1.tail4429f1.ts.net")!),
                       "jesses-mac-mini-1.tail4429f1.ts.net")
        XCTAssertEqual(HubAddress.displayHost(for: URL(string: "https://Mac.Tail1.ts.net:3001")!), "mac.tail1.ts.net")
        XCTAssertEqual(HubAddress.displayHost(for: URL(string: "http://192.168.1.20:8080")!), "192.168.1.20")
    }

    func testStripsPathFragmentAndNeverShowsTheClaimOrToken() {
        let shown = HubAddress.displayHost(from: "http://mac.ts.net:3001/ui/#claim=SECRET123")
        XCTAssertEqual(shown, "mac.ts.net")
        XCTAssertFalse(shown?.contains("SECRET") ?? false)
        XCTAssertEqual(HubAddress.displayHost(from: " https://mac.ts.net/ui/#token=abc "), "mac.ts.net")
    }

    func testBareHostPortAndGarbage() {
        XCTAssertEqual(HubAddress.displayHost(from: "mac.ts.net:3001"), "mac.ts.net")
        XCTAssertNil(HubAddress.displayHost(from: ""))
    }
}

final class HubSwitchTests: XCTestCase {
    func testSameHostNeverAsks() {
        XCTAssertNil(HubSwitch.confirmation(currentHost: "mac.ts.net", link: "http://mac.ts.net/ui/#claim=a"))
        XCTAssertNil(HubSwitch.confirmation(currentHost: "Mac.TS.net", link: "http://mac.ts.net:3001/ui/#claim=a"), "case and port do not make a different Mac")
    }

    func testDifferentHostAsksAndNamesBoth() {
        let change = HubSwitch.confirmation(currentHost: "old-mac.ts.net", link: "http://new-mac.ts.net/ui/#claim=a")
        XCTAssertEqual(change, HubSwitch(newHost: "new-mac.ts.net", currentHost: "old-mac.ts.net"))
    }

    func testFirstPairingAndUnreadableLinksNeverAsk() {
        XCTAssertNil(HubSwitch.confirmation(currentHost: nil, link: "http://new-mac.ts.net/ui/#claim=a"))
        XCTAssertNil(HubSwitch.confirmation(currentHost: "old-mac.ts.net", link: ""), "a malformed link gets the normal error, not a prompt")
    }
}

final class HubRoutesTests: XCTestCase {
    func testTokenProbeIsNotThePublicStatusRoute() {
        // /status ignores the bearer, so it can never answer 401 and proves nothing about a token.
        XCTAssertNotEqual(HubRoutes.tokenProbe, HubRoutes.reachability)
        XCTAssertEqual(HubRoutes.reachability, "/status")
        XCTAssertEqual(HubRoutes.tokenProbe, "/api/henry/status")
    }

    func testVerdictFromStatusCode() {
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 401), .rejected)
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 200), .accepted)
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 404), .accepted)
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 503), .unreachable)
    }
}

final class PairingFlowTests: XCTestCase {
    private var root: URL!
    private var store: CaptureStore!
    override func setUp() {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("pairing-flow-\(UUID().uuidString)")
        store = CaptureStore(root: root)
    }
    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    private let oldConfig = HubConfig(baseURL: URL(string: "http://old-mac.ts.net")!, token: "old-token")

    /// A flow wired to an in-memory "keychain" (`stored`) and the real marker writer on a temp store.
    private func flow(claim: Result<PairingClaim, HubPairingError>,
                      verify: Result<Void, HubPairingError> = .success(()),
                      saves: Bool = true,
                      stored: Box) -> PairingFlow {
        let marker = StoreBox(store)
        return PairingFlow(
            exchangeClaim: { _, _ in claim },
            verifyToken: { _ in verify },
            commit: { if saves { stored.config = $0 }; return saves },
            publishBinding: { id, base in await PairingMarker.publish(deviceId: id, baseURL: base, store: marker.store) }
        )
    }
    final class StoreBox: @unchecked Sendable { let store: CaptureStore; init(_ s: CaptureStore) { store = s } }
    final class Box: @unchecked Sendable { var config: HubConfig?; init(_ c: HubConfig?) { config = c } }

    func testFailedClaimKeepsTheOldPairingAndMarker() async throws {
        try store.setCurrentHubBinding("old-device", label: "old-mac.ts.net")
        let stored = Box(oldConfig)
        let result = await flow(claim: .failure(.claimRejected(statusCode: 404)), stored: stored)
            .run(url: "http://new-mac.ts.net/ui/#claim=expired")
        guard case .failure(.claimRejected(404)) = result else { return XCTFail("expected claimRejected, got \(result)") }
        XCTAssertEqual(stored.config, oldConfig, "a failed claim must not touch the stored pairing")
        XCTAssertEqual(store.currentPairing()?.hubBinding, "old-device")
        XCTAssertEqual(store.currentPairing()?.hubLabel, "old-mac.ts.net")
    }

    func testUnreachableHubKeepsTheOldPairing() async {
        let stored = Box(oldConfig)
        let result = await flow(claim: .failure(.hubUnreachable(detail: "timed out")), stored: stored)
            .run(url: "http://new-mac.ts.net/ui/#claim=abc")
        guard case .failure(.hubUnreachable) = result else { return XCTFail("expected hubUnreachable") }
        XCTAssertEqual(stored.config, oldConfig)
    }

    func testMalformedLinkKeepsTheOldPairing() async {
        let stored = Box(oldConfig)
        for bad in ["", "not a url", "ftp://mac.ts.net/#claim=x", "http://mac.ts.net/ui/", "http://mac.ts.net/ui/#claim="] {
            let result = await flow(claim: .success(PairingClaim(token: "t", deviceId: "d")), stored: stored).run(url: bad)
            guard case .failure(.malformedURL) = result else { return XCTFail("\(bad) should be malformed, got \(result)") }
        }
        XCTAssertEqual(stored.config, oldConfig)
    }

    func testSuccessfulClaimSwapsPairingAndRewritesMarker() async throws {
        try store.setCurrentHubBinding("old-device", label: "old-mac.ts.net")
        let stored = Box(oldConfig)
        let result = await flow(claim: .success(PairingClaim(token: "new-token", deviceId: "new-device")), stored: stored)
            .run(url: "http://New-Mac.ts.net/ui/#claim=good")
        guard case .success(let hub) = result else { return XCTFail("expected success, got \(result)") }
        XCTAssertEqual(hub.config, HubConfig(baseURL: URL(string: "http://New-Mac.ts.net")!, token: "new-token"))
        XCTAssertEqual(stored.config, hub.config)
        XCTAssertEqual(store.currentPairing()?.hubBinding, "new-device")
        XCTAssertEqual(store.currentPairing()?.hubLabel, "new-mac.ts.net")
        let raw = try String(contentsOf: root.appendingPathComponent("pairing.json"), encoding: .utf8)
        XCTAssertFalse(raw.contains("new-token"), "the token never goes in the shared marker")
    }

    func testKeychainFailureFailsBeforeWritingTheMarkerAndKeepsTheOldPairing() async throws {
        try store.setCurrentHubBinding("old-device", label: "old-mac.ts.net")
        let stored = Box(oldConfig)
        let result = await flow(claim: .success(PairingClaim(token: "new-token", deviceId: "new-device")), saves: false, stored: stored)
            .run(url: "http://new-mac.ts.net/ui/#claim=good")
        guard case .failure(.couldNotSave) = result else { return XCTFail("expected couldNotSave, got \(result)") }
        XCTAssertEqual(stored.config, oldConfig)
        XCTAssertEqual(store.currentPairing()?.hubBinding, "old-device", "the marker must not name a pairing the Keychain lacks")
        XCTAssertEqual(store.currentPairing()?.hubLabel, "old-mac.ts.net")
    }

    func testSuccessKeepsAnExplicitPort() async {
        let stored = Box(nil)
        _ = await flow(claim: .success(PairingClaim(token: "t", deviceId: "d")), stored: stored)
            .run(url: "http://mac.ts.net:3001/ui/#claim=c")
        XCTAssertEqual(stored.config?.baseURL.absoluteString, "http://mac.ts.net:3001")
        XCTAssertEqual(store.currentPairing()?.hubLabel, "mac.ts.net:3001")
    }

    /// `verify` stands in for a probe of `HubRoutes.tokenProbe`, a route behind the
    /// auth middleware, so a 401 there is real (see HubRoutesTests).
    func testLegacyTokenIsVerifiedBeforeItReplacesAnything() async {
        let stored = Box(oldConfig)
        let bad = await flow(claim: .failure(.malformedURL), verify: .failure(.claimRejected(statusCode: 401)), stored: stored)
            .run(url: "http://mac.ts.net/ui/#token=wrong")
        guard case .failure(.claimRejected(401)) = bad else { return XCTFail("expected 401 rejection") }
        XCTAssertEqual(stored.config, oldConfig)

        let good = await flow(claim: .failure(.malformedURL), stored: stored).run(url: "http://mac.ts.net/ui/#token=right")
        guard case .success = good else { return XCTFail("expected success") }
        XCTAssertEqual(stored.config?.token, "right")
        XCTAssertNil(store.currentPairing(), "a legacy pairing has no hub-issued id, so the marker is cleared")
    }
}
