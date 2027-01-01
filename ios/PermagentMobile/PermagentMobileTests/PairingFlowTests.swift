import XCTest

// Re-pairing a phone whose hub address went stale: show the host without
// scheme/port noise, and replace the stored pairing ONLY after the new one
// succeeds.

final class HubAddressTests: XCTestCase {
    func testStripsSchemeAndPort() {
        XCTAssertEqual(HubAddress.displayHost(for: URL(string: "http://my-mac.tail1234.ts.net")!),
                       "my-mac.tail1234.ts.net")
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
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 403), .rejected)
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 200), .accepted)
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 204), .accepted)
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 503), .unreachable)
    }

    func testOnlyA2xxIsAcceptedAndOnlyA401Or403IsRejected() {
        // A 404 is "no Permagent hub at this address" (the route has existed on every hub
        // since 2026-05-13), not proof that a token is valid.
        for code in [100, 301, 302, 304, 400, 404, 405, 410, 418, 429, 500, 502, 503, 504] {
            XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: code), .unreachable, "\(code)")
        }
        for code in 200...299 { XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: code), .accepted, "\(code)") }
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 401), .rejected)
        XCTAssertEqual(HubRoutes.tokenVerdict(statusCode: 403), .rejected)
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
    final class Revokes: @unchecked Sendable { var requests: [OldPairingRevocation.Request] = []; var order: [String] = [] }

    private func flow(claim: Result<PairingClaim, HubPairingError>,
                      verify: Result<Void, HubPairingError> = .success(()),
                      saves: Bool = true,
                      learnedHubId: String? = nil,
                      previous: HubConfig? = nil,
                      revokes: Revokes = Revokes(),
                      approvals: ApprovalHolder = testApprovals(),
                      stored: Box) -> PairingFlow {
        let marker = StoreBox(store)
        return PairingFlow(
            exchangeClaim: { _, _, _ in claim },
            verifyToken: { _ in verify },
            commit: { if saves { stored.config = $0 }; revokes.order.append("commit"); return saves },
            approvals: approvals,
            publishBinding: { config in await PairingMarker.publish(hubId: config.hubId, baseURL: config.baseURL, store: marker.store) },
            fetchHubId: { _ in learnedHubId },
            previousPairing: { previous },
            revokeOldDevice: { revokes.order.append("revoke"); revokes.requests.append($0) }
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
        let result = await flow(claim: .success(PairingClaim(token: "new-token", deviceId: "new-device", hubId: "new-hub")), stored: stored)
            .run(url: "http://New-Mac.ts.net/ui/#claim=good")
        guard case .success(let hub) = result else { return XCTFail("expected success, got \(result)") }
        XCTAssertEqual(hub.config, HubConfig(baseURL: URL(string: "http://New-Mac.ts.net")!, token: "new-token",
                                             deviceId: "new-device", hubId: "new-hub"),
                       "the device id and the hub install id live INSIDE the Keychain pairing")
        XCTAssertEqual(stored.config, hub.config)
        XCTAssertEqual(store.currentPairing()?.hubBinding, "new-hub", "the marker carries the hub's install id, not the device id")
        XCTAssertEqual(store.currentPairing()?.hubLabel, "new-mac.ts.net")
        let raw = try String(contentsOf: root.appendingPathComponent("pairing.json"), encoding: .utf8)
        XCTAssertFalse(raw.contains("new-token"), "the token never goes in the shared marker")
    }

    func testTheApprovalKeyIsSavedWithItsPairingAndSurvivesAHubIdUpdate() async throws {
        let key = Data("stored-key".utf8)
        var claim = PairingClaim(token: "t", deviceId: "d", hubId: "h")
        claim.approvalKey = key
        let stored = Box(oldConfig)
        _ = await flow(claim: .success(claim), stored: stored).run(url: "http://mac.ts.net/ui/#claim=c")
        let saved = try XCTUnwrap(stored.config)
        XCTAssertEqual(saved.approvalKey, key)
        let decoded = try JSONDecoder().decode(HubConfig.self, from: JSONEncoder().encode(saved))
        XCTAssertEqual(decoded.approvalKey, key)
        XCTAssertEqual(PairingHubIdUpdate.updated(current: .found(saved), expected: saved, hubId: "h2")?.approvalKey, key)
        // Pairing again with a Mac that stores no key leaves none behind.
        _ = await flow(claim: .success(PairingClaim(token: "t2", deviceId: "d2", hubId: "h")), stored: stored)
            .run(url: "http://mac.ts.net/ui/#claim=d")
        XCTAssertNil(stored.config?.approvalKey)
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
        _ = await flow(claim: .success(PairingClaim(token: "t", deviceId: "d", hubId: "h")), stored: stored)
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

    func testAClaimWithoutAHubIdAsksTheHubAndSavesWhatItLearns() async {
        let stored = Box(nil)
        let result = await flow(claim: .success(PairingClaim(token: "t", deviceId: "d")), learnedHubId: "learned-hub", stored: stored)
            .run(url: "http://mac.ts.net/ui/#claim=c")
        guard case .success(let hub) = result else { return XCTFail("\(result)") }
        XCTAssertEqual(hub.config.hubId, "learned-hub")
        XCTAssertEqual(stored.config?.hubId, "learned-hub")
        XCTAssertEqual(store.currentPairing()?.hubBinding, "learned-hub")
    }

    func testAHubThatCannotNameItselfStillPairsButBindsNothing() async throws {
        try store.setCurrentHubBinding("old-hub", label: "old-mac.ts.net")
        let stored = Box(oldConfig)
        let result = await flow(claim: .success(PairingClaim(token: "t", deviceId: "d")), stored: stored)
            .run(url: "http://mac.ts.net/ui/#claim=c")
        guard case .success(let hub) = result else { return XCTFail("\(result)") }
        XCTAssertNil(hub.config.hubId)
        XCTAssertEqual(hub.config.deviceId, "d")
        XCTAssertNil(store.currentPairing(), "no install id, so nothing can be bound to this Mac; the old Mac's marker must not linger")
    }

    func testALegacyLinkLearnsTheHubIdToo() async {
        let stored = Box(nil)
        let result = await flow(claim: .failure(.malformedURL), learnedHubId: "legacy-hub", stored: stored)
            .run(url: "http://mac.ts.net/ui/#token=right")
        guard case .success(let hub) = result else { return XCTFail("\(result)") }
        XCTAssertEqual(hub.config.hubId, "legacy-hub")
        XCTAssertNil(hub.config.deviceId)
    }
}

// The Keychain pairing is the one source of truth (review S4).
final class HubConfigTests: XCTestCase {
    func testPairingsSavedByOlderBuildsStillDecode() throws {
        let legacy = Data(#"{"baseURL":"http://mac.ts.net","token":"t"}"#.utf8)
        let config = try JSONDecoder().decode(HubConfig.self, from: legacy)
        XCTAssertEqual(config, HubConfig(baseURL: URL(string: "http://mac.ts.net")!, token: "t"))
        XCTAssertNil(config.deviceId)
        XCTAssertNil(config.hubId)
    }

    func testAMalformedExtraNeverCostsThePairing() throws {
        let odd = Data(#"{"baseURL":"http://mac.ts.net","token":"t","deviceId":7,"hubId":{"x":1}}"#.utf8)
        let config = try JSONDecoder().decode(HubConfig.self, from: odd)
        XCTAssertEqual(config.token, "t")
        XCTAssertNil(config.deviceId)
        XCTAssertNil(config.hubId)
    }

    func testRoundTripKeepsBothIds() throws {
        let original = HubConfig(baseURL: URL(string: "http://mac.ts.net:3001")!, token: "secret", deviceId: "dev", hubId: "hub")
        let back = try JSONDecoder().decode(HubConfig.self, from: JSONEncoder().encode(original))
        XCTAssertEqual(back, original)
    }

    func testPairingKeyPrefersTheHubThenTheDeviceThenTheHost() {
        let base = URL(string: "http://Mac.TS.net:3001")!
        XCTAssertEqual(HubConfig(baseURL: base, token: "t", deviceId: "d", hubId: "h").pairingKey, "hub:h")
        XCTAssertEqual(HubConfig(baseURL: base, token: "t", deviceId: "d").pairingKey, "dev:d")
        XCTAssertEqual(HubConfig(baseURL: base, token: "t").pairingKey, "host:mac.ts.net")
    }
}

// Launch: make pairing.json agree with the Keychain, and never clear it because a read failed.
final class PairingMarkerReconcileTests: XCTestCase {
    private let base = URL(string: "http://mac.ts.net:3001")!
    private func marker(_ id: String, label: String? = "mac.ts.net:3001") -> CapturePairingMarker {
        CapturePairingMarker(hubBinding: id, hubLabel: label, pairedAt: Date(timeIntervalSince1970: 1))
    }

    func testAnUnreadableKeychainNeverChangesTheMarker() {
        XCTAssertEqual(PairingMarker.reconcile(keychain: .unreadable, marker: marker("hub")), .leave)
        XCTAssertEqual(PairingMarker.reconcile(keychain: .unreadable, marker: nil), .leave)
    }

    func testAKeychainThatDefinitelyHoldsNoPairingClearsAStaleMarker() {
        XCTAssertEqual(PairingMarker.reconcile(keychain: .notFound, marker: marker("hub")), .clear)
        XCTAssertEqual(PairingMarker.reconcile(keychain: .notFound, marker: nil), .leave)
    }

    func testAMarkerThatAlreadyAgreesIsLeftAloneSoPairedAtDoesNotMove() {
        let config = HubConfig(baseURL: base, token: "t", deviceId: "d", hubId: "hub")
        XCTAssertEqual(PairingMarker.reconcile(keychain: .found(config), marker: marker("hub")), .leave)
    }

    func testAMarkerThatDisagreesIsRewrittenFromTheKeychain() {
        let config = HubConfig(baseURL: base, token: "t", deviceId: "d", hubId: "hub")
        XCTAssertEqual(PairingMarker.reconcile(keychain: .found(config), marker: marker("some-old-device-id")),
                       .write(hubId: "hub", label: "mac.ts.net:3001"))
        XCTAssertEqual(PairingMarker.reconcile(keychain: .found(config), marker: nil),
                       .write(hubId: "hub", label: "mac.ts.net:3001"))
        XCTAssertEqual(PairingMarker.reconcile(keychain: .found(config), marker: marker("hub", label: "other-host")),
                       .write(hubId: "hub", label: "mac.ts.net:3001"))
    }

    func testAPairingWithNoKnownHubIdBindsNothing() {
        let config = HubConfig(baseURL: base, token: "t", deviceId: "d")
        XCTAssertEqual(PairingMarker.reconcile(keychain: .found(config), marker: marker("old")), .clear)
        XCTAssertEqual(PairingMarker.reconcile(keychain: .found(config), marker: nil), .leave)
    }

    func testApplyWritesAndClearsTheRealMarker() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("reconcile-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let store = CaptureStore(root: root)
        PairingMarker.apply(.write(hubId: "hub", label: "mac.ts.net"), store: store)
        XCTAssertEqual(store.currentHubBinding(), "hub")
        PairingMarker.apply(.leave, store: store)
        XCTAssertEqual(store.currentHubBinding(), "hub")
        PairingMarker.apply(.clear, store: store)
        XCTAssertNil(store.currentHubBinding())
    }
}

// The hub id arrives over the network; the owner may have re-paired meanwhile (review S2).
final class PairingHubIdUpdateTests: XCTestCase {
    private let a = HubConfig(baseURL: URL(string: "http://mac-a.ts.net")!, token: "tok-A", deviceId: "dev-A")
    private let b = HubConfig(baseURL: URL(string: "http://mac-b.ts.net")!, token: "tok-B", deviceId: "dev-B", hubId: "hub-B")

    func testTheIdIsAddedWhenTheKeychainStillHoldsThePairingItWasAskedFor() {
        let next = PairingHubIdUpdate.updated(current: .found(a), expected: a, hubId: "hub-A")
        XCTAssertEqual(next, HubConfig(baseURL: a.baseURL, token: "tok-A", deviceId: "dev-A", hubId: "hub-A"))
    }

    func testARePairInTheMeantimeWinsAndTheStaleIdIsDropped() {
        // The id was fetched for pairing A, but the Keychain now holds pairing B.
        XCTAssertNil(PairingHubIdUpdate.updated(current: .found(b), expected: a, hubId: "hub-A"),
                     "the old pairing must never be written back over the new one")
    }

    func testAChangedTokenOrDeviceForTheSameHostIsAlsoANewPairing() {
        var rotated = a; rotated.token = "tok-A2"
        XCTAssertNil(PairingHubIdUpdate.updated(current: .found(rotated), expected: a, hubId: "hub-A"))
        var other = a; other.deviceId = "dev-A2"
        XCTAssertNil(PairingHubIdUpdate.updated(current: .found(other), expected: a, hubId: "hub-A"))
    }

    func testAnUnreadableOrMissingKeychainNeverReceivesAWrite() {
        XCTAssertNil(PairingHubIdUpdate.updated(current: .unreadable, expected: a, hubId: "hub-A"))
        XCTAssertNil(PairingHubIdUpdate.updated(current: .notFound, expected: a, hubId: "hub-A"))
    }

    func testAnEmptyIdIsNotAnId() {
        XCTAssertNil(PairingHubIdUpdate.updated(current: .found(a), expected: a, hubId: ""))
    }
}

// Same Mac, new pairing: the old device entry is revoked with the OLD token (owner decision).
final class OldPairingRevocationTests: XCTestCase {
    private let base = URL(string: "http://my-mac.tail1234.ts.net")!
    private func old(hub: String? = "hub-A", device: String? = "dev-OLD", token: String = "tok-OLD") -> HubConfig {
        HubConfig(baseURL: URL(string: "http://old-address.ts.net")!, token: token, deviceId: device, hubId: hub)
    }
    private func new(hub: String? = "hub-A", device: String? = "dev-NEW", token: String = "tok-NEW") -> HubConfig {
        HubConfig(baseURL: base, token: token, deviceId: device, hubId: hub)
    }

    func testADifferentHostGetsTheRevokeAtTheOldAddressNotTheNewOne() {
        // The hub id is only what the new host says about itself: the old token must not go there.
        let r = OldPairingRevocation.request(old: old(), new: new())
        XCTAssertEqual(r, OldPairingRevocation.Request(baseURL: URL(string: "http://old-address.ts.net")!, deviceId: "dev-OLD", oldToken: "tok-OLD"))
    }

    func testTheSameHostOnANewAddressGetsTheRevokeAtTheNewAddress() {
        let moved = HubConfig(baseURL: URL(string: "http://MY-MAC.tail1234.ts.net:3001")!, token: "tok-OLD", deviceId: "dev-OLD", hubId: "hub-A")
        let r = OldPairingRevocation.request(old: moved, new: new())
        XCTAssertEqual(r, OldPairingRevocation.Request(baseURL: base, deviceId: "dev-OLD", oldToken: "tok-OLD"))
    }

    func testADifferentMacIsLeftAlone() {
        XCTAssertNil(OldPairingRevocation.request(old: old(hub: "hub-A"), new: new(hub: "hub-B")))
    }

    func testAnUnknownHubIdOnEitherSideIsLeftAlone() {
        XCTAssertNil(OldPairingRevocation.request(old: old(hub: nil), new: new(hub: "hub-A")), "old pairing predates hub ids")
        XCTAssertNil(OldPairingRevocation.request(old: old(hub: "hub-A"), new: new(hub: nil)), "the new hub cannot name itself")
        XCTAssertNil(OldPairingRevocation.request(old: old(hub: nil), new: new(hub: nil)), "nil never equals nil")
        XCTAssertNil(OldPairingRevocation.request(old: old(hub: ""), new: new(hub: "")), "empty is not an id")
    }

    func testNoOldPairingOrALegacyOneWithoutADeviceIdRevokesNothing() {
        XCTAssertNil(OldPairingRevocation.request(old: nil, new: new()))
        XCTAssertNil(OldPairingRevocation.request(old: old(device: nil), new: new()))
        XCTAssertNil(OldPairingRevocation.request(old: old(), new: new(device: nil)))
    }

    func testTheSameEntryOrTheSameTokenIsNeverRevoked() {
        XCTAssertNil(OldPairingRevocation.request(old: old(device: "dev-X"), new: new(device: "dev-X")),
                     "revoking the entry we just claimed would undo the pairing")
        XCTAssertNil(OldPairingRevocation.request(old: old(token: "same"), new: new(token: "same")))
        XCTAssertNil(OldPairingRevocation.request(old: old(token: ""), new: new()))
    }

    func testTheHubsAnswerNeverBecomesAnAlarm() {
        XCTAssertEqual(OldPairingRevocation.outcome(statusCode: 200), .revoked)
        for code in [401, 403, 404] { XCTAssertEqual(OldPairingRevocation.outcome(statusCode: code), .alreadyGone, "\(code): the old token is already invalid") }
        XCTAssertEqual(OldPairingRevocation.outcome(statusCode: 500), .failed)
    }
}

final class PairingFlowRevokesOldDeviceTests: XCTestCase {
    private var root: URL!
    private var store: CaptureStore!
    override func setUp() {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("pairing-revoke-\(UUID().uuidString)")
        store = CaptureStore(root: root)
    }
    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    private let oldSameMac = HubConfig(baseURL: URL(string: "http://old.ts.net")!, token: "tok-OLD", deviceId: "dev-OLD", hubId: "hub-A")

    private func flow(previous: HubConfig?, claimHub: String?, saves: Bool = true, revokes: PairingFlowTests.Revokes,
                      stored: PairingFlowTests.Box) -> PairingFlow {
        let marker = PairingFlowTests.StoreBox(store)
        return PairingFlow(
            exchangeClaim: { _, _, _ in .success(PairingClaim(token: "tok-NEW", deviceId: "dev-NEW", hubId: claimHub)) },
            verifyToken: { _ in .success(()) },
            commit: { if saves { stored.config = $0 }; revokes.order.append("commit"); return saves },
            approvals: testApprovals(),
            publishBinding: { await PairingMarker.publish(hubId: $0.hubId, baseURL: $0.baseURL, store: marker.store) },
            previousPairing: { previous },
            revokeOldDevice: { revokes.order.append("revoke"); revokes.requests.append($0) }
        )
    }

    // ── Approval key enrolment and the Face ID check ────────────────────────

    private final class Seen: @unchecked Sendable {
        var secrets: [Data?] = []
        var order: [String] = []
    }

    private func recording(_ seen: Seen, approvals: ApprovalHolder? = nil) -> PairingFlow {
        PairingFlow(
            exchangeClaim: { _, _, secret in
                seen.secrets.append(secret)
                return .success(PairingClaim(token: "tok", deviceId: "dev", hubId: "hub"))
            },
            verifyToken: { _ in .success(()) },
            commit: { _ in seen.order.append("commit"); return true },
            approvals: approvals ?? testApprovals(),
            publishBinding: { _ in })
    }

    func testTheLinksSecretReachesTheClaimInEveryForm() async {
        let secret = Data((0..<32).map { UInt8($0 + 200) })
        let k = secret.base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
        for (fragment, expected) in [("claim=c&k=\(k)", secret), ("k=\(k)&claim=c", secret), ("claim=c", nil),
                                     ("claim=c&k=\(k) \n", secret)] as [(String, Data?)] {
            let seen = Seen()
            let result = await recording(seen).run(url: "http://mac.ts.net/ui/#\(fragment)")
            guard case .success = result else { return XCTFail("\(fragment) must still pair") }
            XCTAssertEqual(seen.secrets, [expected], fragment)
        }
        // A secret that cannot be read is said, with the claim still unspent.
        for fragment in ["claim=c&k=", "claim=c&k=short", "claim=c&k=\(k)AA", "claim=c&k=\(k.dropLast())!"] {
            let seen = Seen()
            let result = await recording(seen).run(url: "http://mac.ts.net/ui/#\(fragment)")
            guard case .failure(.damagedLink) = result else { return XCTFail("\(fragment) \(result)") }
            XCTAssertTrue(seen.secrets.isEmpty, fragment)
            XCTAssertTrue(seen.order.isEmpty, fragment)
        }
        // A legacy token link claims nothing.
        let seen = Seen()
        _ = await recording(seen).run(url: "http://mac.ts.net:3001/ui/#token=abc")
        XCTAssertTrue(seen.secrets.isEmpty)
        XCTAssertEqual(seen.order, ["commit"])
    }

    func testPairingAgainEndsTheFaceIDCheckBeforeTheNewPairingIsSaved() async throws {
        let seen = Seen()
        let approvals = testApprovals(ended: { seen.order.append("end check") })
        let ticket = try await approvals.unlock(key: Data("old".utf8))
        _ = await recording(seen, approvals: approvals).run(url: "http://mac.ts.net/ui/#claim=c")
        XCTAssertEqual(seen.order, ["end check", "commit"])
        do { _ = try await approvals.sign(Data(), ticket: ticket); XCTFail("the old check still signs") }
        catch { XCTAssertEqual(error as? ApprovalError, .lapsed) }
    }

    func testTheEnrolmentSecretIsNotShownButStillPairs() {
        let k = String(repeating: "A", count: 43)
        let whole = "http://mac.ts.net/ui/#claim=c&k=\(k)"
        let shown = PairingFlow.shownLink(whole)
        XCTAssertEqual(shown, "http://mac.ts.net/ui/#claim=c")
        XCTAssertEqual(PairingFlow.shownLink("http://mac.ts.net/ui/#k=\(k)&claim=c"), "http://mac.ts.net/ui/#claim=c")
        XCTAssertEqual(PairingFlow.linkToPair(field: shown, whole: whole), whole)
        // An edited field is what gets used.
        XCTAssertEqual(PairingFlow.linkToPair(field: shown + "d", whole: whole), shown + "d")
        XCTAssertEqual(PairingFlow.linkToPair(field: "typed", whole: nil), "typed")
        // A damaged secret is hidden too, and Connect still reads the whole link.
        let damaged = "http://mac.ts.net/ui/#claim=c&k=short"
        XCTAssertEqual(PairingFlow.shownLink(damaged), shown)
        XCTAssertEqual(PairingFlow.linkToPair(field: shown, whole: damaged), damaged)
        // A pasted space changes nothing.
        XCTAssertEqual(PairingFlow.shownLink(whole + " "), shown)
        XCTAssertEqual(PairingFlow.linkToPair(field: shown + " ", whole: whole + " "), whole + " ")
        for plain in ["http://mac.ts.net/ui/#claim=c", "http://mac.ts.net", "not a link"] {
            XCTAssertEqual(PairingFlow.shownLink(plain), plain)
        }
    }

    func testSameMacRePairRevokesTheOldEntryOnlyAfterTheNewPairingIsSaved() async {
        let revokes = PairingFlowTests.Revokes(), stored = PairingFlowTests.Box(oldSameMac)
        let result = await flow(previous: oldSameMac, claimHub: "hub-A", revokes: revokes, stored: stored)
            .run(url: "http://my-mac.tail1234.ts.net/ui/#claim=good")
        guard case .success(let hub) = result else { return XCTFail("\(result)") }
        XCTAssertEqual(revokes.order, ["commit", "revoke"], "the old token is used only after the new pairing is saved")
        XCTAssertEqual(revokes.requests, [OldPairingRevocation.Request(baseURL: URL(string: "http://old.ts.net")!, deviceId: "dev-OLD", oldToken: "tok-OLD")])
        XCTAssertEqual(stored.config, hub.config)
        XCTAssertEqual(hub.config.token, "tok-NEW", "the new token is the one that is kept")
    }

    func testADifferentMacRevokesNothing() async {
        let revokes = PairingFlowTests.Revokes(), stored = PairingFlowTests.Box(oldSameMac)
        _ = await flow(previous: oldSameMac, claimHub: "hub-OTHER", revokes: revokes, stored: stored)
            .run(url: "http://other.ts.net/ui/#claim=good")
        XCTAssertTrue(revokes.requests.isEmpty)
    }

    func testAnOldPairingWithNoHubIdOrANewHubWithNoIdRevokesNothing() async {
        var noId = oldSameMac; noId.hubId = nil
        for (previous, claimHub) in [(noId, "hub-A"), (oldSameMac, nil), (nil, "hub-A")] as [(HubConfig?, String?)] {
            let revokes = PairingFlowTests.Revokes(), stored = PairingFlowTests.Box(previous)
            let result = await flow(previous: previous, claimHub: claimHub, revokes: revokes, stored: stored)
                .run(url: "http://my-mac.tail1234.ts.net/ui/#claim=good")
            guard case .success = result else { return XCTFail("the new pairing must still succeed: \(result)") }
            XCTAssertTrue(revokes.requests.isEmpty)
        }
    }

    func testAFailedSaveRevokesNothingAndKeepsTheOldPairingUsable() async {
        let revokes = PairingFlowTests.Revokes(), stored = PairingFlowTests.Box(oldSameMac)
        let result = await flow(previous: oldSameMac, claimHub: "hub-A", saves: false, revokes: revokes, stored: stored)
            .run(url: "http://my-mac.tail1234.ts.net/ui/#claim=good")
        guard case .failure(.couldNotSave) = result else { return XCTFail("\(result)") }
        XCTAssertTrue(revokes.requests.isEmpty, "the old token is still the only working credential")
        XCTAssertEqual(stored.config, oldSameMac)
    }

    func testTheRevokeCallCannotBreakTheNewPairing() async {
        // The closure cannot throw and returns nothing, so however it fares the pairing stands.
        let revokes = PairingFlowTests.Revokes(), stored = PairingFlowTests.Box(oldSameMac)
        let result = await flow(previous: oldSameMac, claimHub: "hub-A", revokes: revokes, stored: stored)
            .run(url: "http://my-mac.tail1234.ts.net/ui/#claim=good")
        guard case .success(let hub) = result else { return XCTFail("\(result)") }
        XCTAssertEqual(stored.config?.token, "tok-NEW")
        XCTAssertEqual(store.currentPairing()?.hubBinding, hub.config.hubId)
    }
}

/// The name the tab bar starts with when the Mac does not answer.
final class RememberedAgentTests: XCTestCase {
    private func config(token: String = "t", device: String? = "phone-1", hub: String? = nil,
                        host: String = "mac.ts.net") -> HubConfig {
        HubConfig(baseURL: URL(string: "http://\(host)")!, token: token, deviceId: device, hubId: hub)
    }

    private func suite() throws -> UserDefaults {
        let name = "RememberedAgent.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        addTeardownBlock { UserDefaults.standard.removePersistentDomain(forName: name) }
        return defaults
    }

    func testTheNameSurvivesALaunchAndPairingAgainWithTheSameMac() throws {
        let defaults = try suite()
        RememberedAgent.save(name: "Ada", displayName: "Ada L.", from: config(hub: "mac-A"), in: defaults)

        let kept = try XCTUnwrap(RememberedAgent.load(for: config(hub: "mac-A"), in: defaults))
        XCTAssertEqual(kept.name, "Ada")
        XCTAssertEqual(kept.displayName, "Ada L.")
        let again = config(token: "new", device: "phone-2", hub: "mac-A", host: "other-address.ts.net")
        XCTAssertEqual(RememberedAgent.load(for: again, in: defaults), kept)
    }

    /// The phone can learn the Mac's install id after it has learned the name.
    func testLearningTheMacsIdLaterKeepsTheName() throws {
        let defaults = try suite()
        RememberedAgent.save(name: "Ada", displayName: "Ada", from: config(), in: defaults)
        XCTAssertEqual(RememberedAgent.load(for: config(hub: "mac-A"), in: defaults)?.name, "Ada")
    }

    func testAnotherMacNeverShowsItAndItDoesNotComeBack() throws {
        let defaults = try suite()
        let macA = config(hub: "mac-A")
        RememberedAgent.save(name: "Ada", displayName: "Ada", from: macA, in: defaults)

        XCTAssertNil(RememberedAgent.load(for: config(device: "phone-2", hub: "mac-B"), in: defaults),
                     "the same host name does not make it the same Mac")
        XCTAssertNil(RememberedAgent.load(for: macA, in: defaults))
    }

    /// A pairing known only by its host name cannot prove which Mac it is.
    func testAPairingWithoutAnIdRemembersNothing() throws {
        let defaults = try suite()
        let legacy = config(device: nil)
        RememberedAgent.save(name: "Ada", displayName: "Ada", from: legacy, in: defaults)
        XCTAssertNil(RememberedAgent.load(for: legacy, in: defaults))
    }

    func testTheNameGoesWithThePairingButNotWithALockedKeychain() throws {
        let defaults = try suite()
        let mac = config(hub: "mac-A")
        RememberedAgent.save(name: "Ada", displayName: "Ada", from: mac, in: defaults)

        RememberedAgent.forgetIfUnpaired(.unreadable, in: defaults)
        RememberedAgent.forgetIfUnpaired(.found(mac), in: defaults)
        XCTAssertNotNil(RememberedAgent.load(for: mac, in: defaults))

        RememberedAgent.forgetIfUnpaired(.notFound, in: defaults)
        XCTAssertNil(RememberedAgent.load(for: mac, in: defaults))
    }
}

final class LibraryAlertPairingTests: XCTestCase {
    private let pin = String(repeating: "a", count: 64)
    private let token = String(repeating: "b", count: 64)

    private func invite(_ url: String) throws -> String {
        let json = try JSONEncoder().encode(["type": "permagent-library-v1", "url": url,
            "certificateSHA256": pin, "token": token])
        return String(decoding: json, as: UTF8.self)
    }

    func testHomeEndpointAndExistingPairings() throws {
        let url = "https://library.home.example:8443/household/update"
        let home = try LibraryPair(code: invite(url))
        XCTAssertEqual(home.markerURL?.absoluteString, url)
        XCTAssertEqual(try JSONDecoder().decode(LibraryPair.self, from: JSONEncoder().encode(home)), home)
        let legacy = try LibraryPair(code: "henry-alert-v1:100.64.0.9:\(pin):\(token)")
        let old = try JSONEncoder().encode(["host":"100.64.0.9","pin":pin,"key":token,"marker":""])
        XCTAssertEqual(try JSONDecoder().decode(LibraryPair.self, from: old), legacy)
        XCTAssertEqual(legacy.markerURL?.absoluteString, "https://100.64.0.9:8920/henry-media/v1/ready")
        XCTAssertThrowsError(try LibraryPair(code: "henry-alert-v1:192.168.1.8:\(pin):\(token)"))
    }

    func testRejectsInsecureOrCredentialBearingMarkerURLs() throws {
        for url in ["http://home.example/ready", "https://a:b@home.example/ready",
                    "https://home.example/ready?token=other", "https://home.example/ready#fragment"] {
            XCTAssertThrowsError(try LibraryPair(code: invite(url)))
        }
    }
}

/// A real holder, so what pairing does to a live check is what is tested.
private func testApprovals(ended: @escaping @Sendable () -> Void = {}) -> ApprovalHolder {
    ApprovalHolder(isForeground: { true }, center: NotificationCenter()) { _ in
        ApprovalGrant(sign: { _ in Data() }, invalidate: ended, seal: {})
    }
}
