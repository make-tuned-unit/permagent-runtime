import CryptoKit
import LocalAuthentication
import Security
import XCTest
#if canImport(UIKit)
import UIKit
#endif

/// A software P-256 key in the Secure Enclave key's place.
private struct SoftwareKey: ApprovalSigningKey {
    let key = P256.Signing.PrivateKey()
    var publicKeyX963: Data { key.publicKey.x963Representation }
    func rawSignature(for data: Data) throws -> Data { try key.signature(for: data).rawRepresentation }
}

final class ApprovalProofTests: XCTestCase {
    private func text(_ method: String, _ path: String, _ body: Data) -> String {
        String(decoding: ApprovalProof.signedBytes(hubId: "h", deviceId: "d", nonce: "n",
                                                   method: method, path: path, body: body), as: UTF8.self)
    }

    func testCanonicalBytesForAnEmptyBody() {
        XCTAssertEqual(text("delete", "/api/sessions/s1", Data()),
                       "permagent-approval-v1\nh\nd\nn\nDELETE\n/api/sessions/s1\n"
                       + "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
    }

    func testCanonicalBytesForABodyHaveNoTrailingNewline() {
        let got = text("POST", "/config/upsert", Data("abc".utf8))
        XCTAssertTrue(got.hasSuffix("\nba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
        XCTAssertEqual(got.split(separator: "\n", omittingEmptySubsequences: false).count, 7)
    }

    func testWirePathKeepsPercentEncodingAndDropsTheQuery() {
        let base = URL(string: "http://my-mac.tail1234.ts.net")!
        let url = base.appendingPathComponent("/schedule/morning brief/run_now")
        XCTAssertEqual(ApprovalProof.wirePath(of: url), "/schedule/morning%20brief/run_now")
        XCTAssertEqual(ApprovalProof.wirePath(of: url.appending(queryItems: [URLQueryItem(name: "a", value: "1")])),
                       "/schedule/morning%20brief/run_now")
        // A prefix is signed only because it is really sent.
        XCTAssertEqual(ApprovalProof.wirePath(of: URL(string: "http://mac/hub")!.appendingPathComponent("/config/upsert")),
                       "/hub/config/upsert")
    }

    func testBase64URLHasNoPaddingOrStandardAlphabet() {
        XCTAssertEqual(ApprovalProof.base64URL(Data([0xfb, 0xff])), "-_8")
        XCTAssertEqual(ApprovalProof.base64URL(Data([0x01])), "AQ")
    }

    func testActionsThatNeedFaceID() {
        let needs: [(String, String, String?)] = [
            ("POST", "/api/decisions/d1/answer", #"{"answer":"approve"}"#),
            ("POST", "/api/decisions/d1/answer", #"{"answer":"anything_else"}"#),
            ("POST", "/api/decisions/d1/answer", #"{"answer":"reject","endGoal":true}"#),
            ("POST", "/api/decisions/d1/answer", nil),
            ("POST", "/schedule/j1/run_now", nil),
            ("POST", "/schedule/j1/unpause", nil),
            ("POST", "/config/upsert", #"{"key":"strix_enabled","value":true,"is_secret":false}"#),
            ("POST", "/config/model-route", #"{"role":"chat"}"#),
            ("DELETE", "/api/sessions/s1", nil),
            ("delete", "/hub/api/sessions/s1", nil),
        ]
        for (method, path, body) in needs {
            XCTAssertTrue(ApprovalProof.requiresPresence(method: method, path: path, body: body.map { Data($0.utf8) }),
                          "\(method) \(path) \(body ?? "")")
        }
    }

    func testStoppingAndReadingNeverNeedFaceID() {
        let free: [(String, String, String?)] = [
            ("POST", "/api/decisions/d1/answer", #"{"answer":"reject"}"#),
            ("POST", "/api/decisions/d1/answer", #"{"answer":"reject","endGoal":false}"#),
            ("POST", "/schedule/j1/pause", nil),
            ("POST", "/schedule/j1/kill", nil),
            ("POST", "/config/upsert", #"{"key":"strix_enabled","value":false}"#),
            ("POST", "/config/upsert", #"{"key":"n","value":1}"#),
            ("POST", "/config/read", #"{"key":"strix_enabled"}"#),
            ("POST", "/sessions/s1/reply", "{}"),
            ("POST", "/sessions/s1/cancel", "{}"),
            ("POST", "/api/sessions", "{}"),
            ("GET", "/api/sessions/s1", nil),
            ("GET", "/api/decisions", nil),
        ]
        for (method, path, body) in free {
            XCTAssertFalse(ApprovalProof.requiresPresence(method: method, path: path, body: body.map { Data($0.utf8) }),
                           "\(method) \(path) \(body ?? "")")
        }
    }

    func testSignAndVerifyWithASoftwareKey() throws {
        let key = SoftwareKey()
        let bytes = Data("signed".utf8)
        let raw = try key.rawSignature(for: bytes)
        XCTAssertEqual(raw.count, 64)
        XCTAssertEqual(key.publicKeyX963.count, 65)
        let publicKey = try P256.Signing.PublicKey(x963Representation: key.publicKeyX963)
        XCTAssertTrue(publicKey.isValidSignature(try .init(rawRepresentation: raw), for: bytes))
        XCTAssertFalse(publicKey.isValidSignature(try .init(rawRepresentation: raw), for: Data("other".utf8)))
    }

    /// The Mac's tests read the same file.
    func testSharedVector() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("Fixtures/approval_proof_vector.json")
        let v = try JSONDecoder().decode([String: String].self, from: Data(contentsOf: url))
        let body = try XCTUnwrap(Data(base64Encoded: v["body_base64"] ?? ""))
        let bytes = ApprovalProof.signedBytes(hubId: v["hub_id"]!, deviceId: v["device_id"]!, nonce: v["nonce"]!,
                                              method: v["method"]!, path: v["path"]!, body: body)
        XCTAssertEqual(String(decoding: bytes, as: UTF8.self), v["signed_string"])
        let publicKey = try P256.Signing.PublicKey(x963Representation: decode(v["public_key"]!))
        XCTAssertTrue(publicKey.isValidSignature(try .init(rawRepresentation: decode(v["signature"]!)), for: bytes))
    }

    private func decode(_ text: String) -> Data {
        var s = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        while s.count % 4 != 0 { s += "=" }
        return Data(base64Encoded: s)!
    }

    private func claim(_ key: Data?, _ secret: Data?, code: String = "c") throws -> [String: String] {
        let data = try JSONEncoder().encode(ApprovalClaimRequest(code: code, publicKey: key, secret: secret))
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: String])
    }

    func testClaimSendsTheKeyOnlyWithAProofAndNeverTheSecret() throws {
        let secret = Data(repeating: 7, count: 32)
        XCTAssertEqual(try claim(nil, secret), ["code": "c"])
        XCTAssertEqual(try claim(Data([0x04, 0xff]), nil), ["code": "c"], "no secret, no key")
        let both = try claim(Data([0x04, 0xff]), secret)
        XCTAssertEqual(Set(both.keys), ["code", "approval_key", "approval_key_proof"])
        XCTAssertFalse(both.values.contains(ApprovalProof.base64URL(secret)))
    }

    func testSharedEnrolmentVector() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("Fixtures/approval_proof_vector.json")
        let v = try JSONDecoder().decode([String: String].self, from: Data(contentsOf: url))
        let sent = try claim(decode(v["enrol_approval_key"]!), decode(v["enrol_secret"]!), code: v["enrol_code"]!)
        XCTAssertEqual(sent["approval_key"], v["enrol_approval_key"])
        XCTAssertEqual(sent["approval_key_proof"], v["enrol_proof"])
    }

    func testClearIsReadAsTheMacReadsIt() {
        for text in ["/clear", "  /clear \n", "/clear now"] { XCTAssertTrue(ApprovalProof.isClear(text), text) }
        for text in ["/cleared", "clear", "please /clear", ""] { XCTAssertFalse(ApprovalProof.isClear(text), text) }
        let body = { (text: String) in
            Data(#"{"user_message":{"content":[{"type":"text","text":"\#(text)"}]}}"#.utf8)
        }
        for path in ["/sessions/s/reply", "/sessions/s/private-media/reply"] {
            XCTAssertTrue(ApprovalProof.requiresPresence(method: "POST", path: path, body: body("/clear")))
            XCTAssertFalse(ApprovalProof.requiresPresence(method: "POST", path: path, body: body("hello")))
        }
    }

    func testTheKeyIsForTheEnrolledFacesOnlyAndItsContextNeverPromptsAgain() {
        XCTAssertEqual(ApprovalKeyRules.accessFlags, [.privateKeyUsage, .biometryCurrentSet])
        XCTAssertEqual(ApprovalKeyRules.accessibility as String, kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly as String)
        let context = LAContext()
        ApprovalKeyRules.seal(context)
        XCTAssertTrue(context.interactionNotAllowed)
    }

    func testALockoutIsStillSetUp() {
        XCTAssertTrue(ApprovalKeyRules.isSetUp(canEvaluate: true, errorCode: nil))
        XCTAssertTrue(ApprovalKeyRules.isSetUp(canEvaluate: false, errorCode: LAError.Code.biometryLockout.rawValue))
        XCTAssertFalse(ApprovalKeyRules.isSetUp(canEvaluate: false, errorCode: LAError.Code.biometryNotEnrolled.rawValue))
        XCTAssertFalse(ApprovalKeyRules.isSetUp(canEvaluate: false, errorCode: nil))
    }

    func testOnlyAnExplicitYesEnrols() {
        XCTAssertTrue(ApprovalClaimResponse.enrolled(Data(#"{"token":"t","approval_key_enrolled":true}"#.utf8)))
        XCTAssertFalse(ApprovalClaimResponse.enrolled(Data(#"{"token":"t"}"#.utf8)))
        XCTAssertFalse(ApprovalClaimResponse.enrolled(Data(#"{"approval_key_enrolled":false}"#.utf8)))
    }
}

/// Counts prompts and holds them open, standing in for Face ID.
private actor Prompts {
    private(set) var shown = 0
    private(set) var invalidated = 0
    private var waiting: [CheckedContinuation<Void, Error>] = []
    private var answer: Result<Void, ApprovalError>?

    init(answer: Result<Void, ApprovalError>? = .success(())) { self.answer = answer }

    func prompt() async throws {
        shown += 1
        if let answer { return try answer.get() }
        try await withCheckedThrowingContinuation { waiting.append($0) }
    }

    func release() {
        for waiter in waiting { waiter.resume() }
        waiting = []
        answer = .success(())
    }

    func noteInvalidated() { invalidated += 1 }
}

private final class Clock: @unchecked Sendable {
    private let lock = NSLock()
    private var instant = ContinuousClock.now
    var now: ContinuousClock.Instant { lock.withLock { instant } }
    func advance(_ seconds: Int) { lock.withLock { instant = instant.advanced(by: .seconds(seconds)) } }
}

private final class Flag: @unchecked Sendable {
    private let lock = NSLock()
    private var value: Bool
    init(_ value: Bool) { self.value = value }
    var on: Bool {
        get { lock.withLock { value } }
        set { lock.withLock { value = newValue } }
    }
}

private actor Wire {
    private(set) var requests: [URLRequest] = []
    private(set) var refusing: [Bool] = []
    private var statuses: [Int]
    let challengeStatus: Int
    let challengeBody: String
    init(statuses: [Int] = [], challengeStatus: Int = 200, challengeBody: String = "{}") {
        self.statuses = statuses
        self.challengeStatus = challengeStatus
        self.challengeBody = challengeBody
    }

    func answer(_ request: URLRequest, _ delegate: (any URLSessionTaskDelegate)?) -> (Data, URLResponse) {
        requests.append(request)
        refusing.append(delegate === PrivateEndpointRedirects.refuse)
        let url = request.url!
        let challenge = url.path == ApprovalProof.challengePath
        let status = challenge ? challengeStatus : (statuses.isEmpty ? 200 : statuses.removeFirst())
        let body = challenge && status >= 300 ? challengeBody
            : challenge ? #"{"nonce":"N\#(requests.count)","expires_at":"2026-12-22T00:00:00Z"}"#
            : status == 428 ? #"{"code":"face_id_required","message":"m"}"#
            : status == 403 ? #"{"code":"approval_refused","message":"m"}"# : "{}"
        return (Data(body.utf8), HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil)!)
    }
}

final class ApprovalSigningTests: XCTestCase {
    fileprivate let key = Data("stored-key".utf8)
    private let base = URL(string: "http://my-mac.tail1234.ts.net")!

    fileprivate func holder(_ prompts: Prompts, clock: Clock = Clock(), front: Flag = Flag(true),
                        signer: SoftwareKey = SoftwareKey(), center: NotificationCenter = NotificationCenter(),
                        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) })
        -> ApprovalHolder {
        ApprovalHolder(now: { clock.now }, isForeground: { front.on }, sleep: sleep, center: center) { _ in
            try await prompts.prompt()
            let software = signer.key.rawRepresentation
            return ApprovalGrant(
                sign: { try P256.Signing.PrivateKey(rawRepresentation: software).signature(for: $0).rawRepresentation },
                invalidate: { Task { await prompts.noteInvalidated() } },
                seal: {})
        }
    }

    /// The check that is live now, without ever prompting.
    private func signLive(_ holder: ApprovalHolder, _ key: Data) async -> Data? {
        guard let ticket = await holder.liveTicket(key: key) else { return nil }
        return try? await holder.sign(Data(), ticket: ticket)
    }

    fileprivate func refused(_ holder: ApprovalHolder, _ ticket: ApprovalTicket) async -> ApprovalError? {
        do { _ = try await holder.sign(Data(), ticket: ticket); return nil }
        catch { return error as? ApprovalError }
    }

    fileprivate var identity: ApprovalIdentity {
        ApprovalIdentity(baseURL: base, hubId: "h", deviceId: "d", key: key)
    }

    fileprivate func sender(_ holder: ApprovalHolder, _ wire: Wire, enrolled: Bool = true,
                        current: @escaping @Sendable () async -> String? = { "paired" }) -> ApprovalSender {
        ApprovalSender(holder: holder, identity: enrolled ? identity : nil, pairing: "paired",
                       current: current, transport: { await wire.answer($0, $1) })
    }

    fileprivate func request(_ path: String, _ body: String? = nil, method: String = "POST") -> URLRequest {
        var request = URLRequest(url: base.appendingPathComponent(path))
        request.httpMethod = method
        request.httpBody = body.map { Data($0.utf8) }
        request.setValue("Bearer t", forHTTPHeaderField: "Authorization")
        return request
    }

    func testOneCheckLastsFiveMinutes() async throws {
        let prompts = Prompts(), clock = Clock()
        let holder = holder(prompts, clock: clock)
        _ = try await holder.unlock(key: key)
        clock.advance(299)
        let live = await signLive(holder, key)
        XCTAssertNotNil(live)
        clock.advance(1)
        let expired = await signLive(holder, key)
        XCTAssertNil(expired)
        var shown = await prompts.shown
        XCTAssertEqual(shown, 1, "the silent path never prompts")
        _ = try await holder.unlock(key: key)
        shown = await prompts.shown
        XCTAssertEqual(shown, 2)
    }

    func testLeavingTheForegroundEndsTheCheckAndNeverPrompts() async throws {
        let prompts = Prompts(), front = Flag(true)
        let holder = holder(prompts, front: front)
        _ = try await holder.unlock(key: key)
        await holder.invalidate()           // what didEnterBackground does
        front.on = false
        let silent = await signLive(holder, key)
        XCTAssertNil(silent)
        do { _ = try await holder.unlock(key: key); XCTFail("must not prompt") }
        catch { XCTAssertEqual(error as? ApprovalError, .cancelled) }
        let shown = await prompts.shown
        XCTAssertEqual(shown, 1)
    }

    func testAnotherKeyIsNotCoveredByTheCheck() async throws {
        let prompts = Prompts()
        let holder = holder(prompts)
        _ = try await holder.unlock(key: key)
        let other = await signLive(holder, Data("new pairing".utf8))
        XCTAssertNil(other)
    }

    func testTwoConcurrentRequestsShareOnePrompt() async throws {
        let prompts = Prompts(answer: nil), wire = Wire()
        let sender = sender(holder(prompts), wire)
        let first = request("/schedule/a/run_now"), second = request("/schedule/b/run_now")
        async let one = sender.send(first, mode: .whenRequired)
        async let two = sender.send(second, mode: .whenRequired)
        try await Task.sleep(for: .milliseconds(100))
        await prompts.release()
        _ = try await (one, two)
        let shown = await prompts.shown, sent = await wire.requests
        XCTAssertEqual(shown, 1)
        XCTAssertEqual(sent.filter { $0.value(forHTTPHeaderField: ApprovalProof.signatureHeader) != nil }.count, 2)
    }

    func testAnInvalidationDuringThePromptSendsNothing() async throws {
        let prompts = Prompts(answer: nil), wire = Wire()
        let holder = holder(prompts)
        let sender = sender(holder, wire)
        let outgoing = request("/schedule/a/run_now")
        let send = Task { _ = try await sender.send(outgoing, mode: .whenRequired) }
        try await Task.sleep(for: .milliseconds(100))
        await holder.invalidate()
        await prompts.release()
        do { try await send.value; XCTFail("expected a cancel") }
        catch { XCTAssertEqual(error as? ApprovalError, .cancelled) }
        let sent = await wire.requests
        XCTAssertTrue(sent.isEmpty)
    }

    func testCancelSendsNothing() async {
        let wire = Wire()
        let sender = sender(holder(Prompts(answer: .failure(.cancelled))), wire)
        do {
            _ = try await sender.send(request("/api/sessions/s", method: "DELETE"), mode: .whenRequired)
            XCTFail("expected a cancel")
        } catch { XCTAssertEqual(error as? ApprovalError, .cancelled) }
        let sent = await wire.requests
        XCTAssertTrue(sent.isEmpty)
    }

    func testASignedRequestCarriesAProofOfExactlyWhatIsSent() async throws {
        let signer = SoftwareKey(), wire = Wire()
        let sender = sender(holder(Prompts(), signer: signer), wire)
        _ = try await sender.send(request("/api/decisions/d 1/answer", #"{"answer":"approve"}"#), mode: .whenRequired)
        let sent = await wire.requests
        XCTAssertEqual(sent.map(\.url!.path), [ApprovalProof.challengePath, "/api/decisions/d 1/answer"])
        XCTAssertEqual(sent[0].value(forHTTPHeaderField: "Authorization"), "Bearer t")
        let nonce = try XCTUnwrap(sent[1].value(forHTTPHeaderField: ApprovalProof.nonceHeader))
        var encoded = try XCTUnwrap(sent[1].value(forHTTPHeaderField: ApprovalProof.signatureHeader))
        XCTAssertFalse(encoded.contains("=") || encoded.contains("+") || encoded.contains("/"))
        encoded = encoded.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/") + "=="
        let raw = try XCTUnwrap(Data(base64Encoded: encoded))
        let bytes = ApprovalProof.signedBytes(hubId: "h", deviceId: "d", nonce: nonce, method: "POST",
                                              path: "/api/decisions/d%201/answer", body: sent[1].httpBody!)
        XCTAssertTrue(signer.key.publicKey.isValidSignature(try .init(rawRepresentation: raw), for: bytes))
    }

    func testRejectGoesUnsignedWithoutAPrompt() async throws {
        let prompts = Prompts(), wire = Wire()
        _ = try await sender(holder(prompts), wire)
            .send(request("/api/decisions/d/answer", #"{"answer":"reject"}"#), mode: .whenRequired)
        let shown = await prompts.shown, sent = await wire.requests
        XCTAssertEqual(shown, 0)
        XCTAssertEqual(sent.count, 1)
    }

    func testAnOlderMacGetsTheRequestUnsigned() async throws {
        for status in [404, 405] {
            let wire = Wire(challengeStatus: status)
            _ = try await sender(holder(Prompts()), wire).send(request("/schedule/a/run_now"), mode: .whenRequired)
            let sent = await wire.requests
            XCTAssertEqual(sent.count, 2)
            XCTAssertNil(sent[1].value(forHTTPHeaderField: ApprovalProof.signatureHeader))
        }
    }

    func testTheApprovedFollowUpIsNeverSentUnsigned() async throws {
        let wire = Wire(challengeStatus: 404), holder = holder(Prompts())
        let ticket = try await holder.unlock(key: key)
        do {
            _ = try await sender(holder, wire).send(request("/sessions/s/reply", "{}"), mode: .always, ticket: ticket)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? ApprovalChallengeFailure, .init(status: 404)) }
        let sent = await wire.requests
        XCTAssertEqual(sent.map(\.url!.path), [ApprovalProof.challengePath])
    }

    func testAChallengeFailureSendsNoAction() async {
        let wire = Wire(challengeStatus: 500)
        do {
            _ = try await sender(holder(Prompts()), wire).send(request("/schedule/a/run_now"), mode: .whenRequired)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? ApprovalChallengeFailure, .init(status: 500)) }
        let sent = await wire.requests
        XCTAssertEqual(sent.count, 1)
    }

    func testAServerCannotRaiseAPromptOrGetASignature() async throws {
        // Not on the phone's own list, so asking for Face ID does nothing.
        for (path, method) in [("/api/future-action", "POST"), ("/status", "GET"),
                               ("/api/sessions/s", "GET"), ("/voice/speaker/models/download", "POST")] {
            let prompts = Prompts(), wire = Wire(statuses: [428])
            let (_, response) = try await sender(holder(prompts), wire)
                .send(request(path, method: method), mode: .whenRequired)
            XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 428, path)
            let shown = await prompts.shown, sent = await wire.requests
            XCTAssertEqual(shown, 0, path)
            XCTAssertEqual(sent.count, 1, path)
        }
        // A request nobody tapped is never signed, even one that needs it.
        for enrolled in [true, false] {
            let prompts = Prompts(), wire = Wire(statuses: [428])
            let holder = holder(prompts)
            let (_, response) = try await sender(holder, wire, enrolled: enrolled)
                .send(request("/schedule/a/run_now"), mode: .never)
            XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 428)
            let shown = await prompts.shown, sent = await wire.requests
            XCTAssertEqual(shown, 0)
            XCTAssertNil(sent[0].value(forHTTPHeaderField: ApprovalProof.signatureHeader))
        }
        XCTAssertFalse(ApprovalSender.needsPresence(request("/api/sessions/s", method: "GET")))
    }

    func testA428WithoutAKeyAsksForPairing() async {
        let prompts = Prompts()
        do {
            _ = try await sender(holder(prompts), Wire(statuses: [428]), enrolled: false)
                .send(request("/schedule/a/run_now"), mode: .whenRequired)
            XCTFail("expected needsPairing")
        } catch { XCTAssertEqual(error as? ApprovalError, .needsPairing) }
        let shown = await prompts.shown
        XCTAssertEqual(shown, 0)
    }

    func testASignedRequestAndItsChallengeRefuseRedirects() async throws {
        let wire = Wire()
        let sender = sender(holder(Prompts()), wire)
        _ = try await sender.send(request("/schedule/a/run_now"), mode: .whenRequired)
        _ = try await sender.send(request("/schedule/a/pause"), mode: .never)
        let refusing = await wire.refusing
        XCTAssertEqual(refusing, [true, true, false])
    }

    func testAPairingThatIsGoneGetsNoSignature() async throws {
        // Gone before the challenge, then gone while it was being answered.
        for gone in [0, 1] {
            let wire = Wire(), asked = Counter()
            // The pairing read back is another one, or none.
            let sender = sender(holder(Prompts()), wire,
                                current: { asked.next() < gone ? "paired" : gone == 0 ? nil : "another" })
            do {
                _ = try await sender.send(request("/schedule/a/run_now"), mode: .whenRequired)
                XCTFail("expected a cancel")
            } catch { XCTAssertEqual(error as? ApprovalError, .cancelled) }
            let sent = await wire.requests
            XCTAssertEqual(sent.map(\.url!.path), gone == 0 ? [] : [ApprovalProof.challengePath])
        }
    }

    func testSigningTakesOnlyTheCheckTheTapProduced() async throws {
        let prompts = Prompts()
        let holder = holder(prompts)
        let ticket = try await holder.unlock(key: key)
        // The app stays in front, so only the invalidation can stop it.
        await holder.invalidate()
        var error = await refused(holder, ticket)
        XCTAssertEqual(error, .lapsed)
        let live = await holder.liveTicket(key: key)
        XCTAssertNil(live)
        var shown = await prompts.shown
        XCTAssertEqual(shown, 1, "signing never prompts")
        // A later check does not revive the earlier tap.
        _ = try await holder.unlock(key: key)
        error = await refused(holder, ticket)
        XCTAssertEqual(error, .lapsed)
        shown = await prompts.shown
        XCTAssertEqual(shown, 2)
    }

    func testAnEndedCheckSendsNothingThroughItsOldTicket() async throws {
        let holder = holder(Prompts()), wire = Wire()
        let ticket = try await holder.unlock(key: key)
        await holder.invalidate()
        for mode in [ApprovalSigningMode.always, .whenRequired] {
            do {
                _ = try await sender(holder, wire).send(request("/schedule/a/run_now"), mode: mode, ticket: ticket)
                XCTFail("expected lapsed")
            } catch { XCTAssertEqual(error as? ApprovalError, .lapsed) }
        }
        let sent = await wire.requests
        XCTAssertTrue(sent.allSatisfy { $0.url!.path == ApprovalProof.challengePath })
    }

    func testEnteringTheBackgroundEndsTheCheck() async throws {
        let center = NotificationCenter(), prompts = Prompts()
        let holder = holder(prompts, center: center)
        _ = try await holder.unlock(key: key)
        center.post(name: ApprovalHolder.didEnterBackground, object: nil)
        for _ in 0..<200 {
            if await holder.liveTicket(key: key) == nil { break }
            try await Task.sleep(for: .milliseconds(5))
        }
        let live = await holder.liveTicket(key: key)
        XCTAssertNil(live)
        #if canImport(UIKit)
        XCTAssertEqual(ApprovalHolder.didEnterBackground, UIApplication.didEnterBackgroundNotification)
        #endif
    }

    func testTheStateFollowsTheCheckIncludingExpiry() async throws {
        let expiry = Prompts(answer: nil)
        let holder = holder(Prompts(), sleep: { _ in try await expiry.prompt() })
        var states = await holder.states().makeAsyncIterator()
        var open = await states.next()
        XCTAssertEqual(open, false)
        _ = try await holder.unlock(key: key)
        open = await states.next()
        XCTAssertEqual(open, true)
        await holder.invalidate()
        open = await states.next()
        XCTAssertEqual(open, false)
        _ = try await holder.unlock(key: key)
        open = await states.next()
        XCTAssertEqual(open, true)
        try await Task.sleep(for: .milliseconds(100))
        await expiry.release()               // five minutes are up
        open = await states.next()
        XCTAssertEqual(open, false)
    }

    /// A grant that signs, or fails, as told, and records what happened.
    private func scripted(_ log: Log, failAfter good: Int,
                          with failure: any Error = CocoaError(.coderInvalidValue)) -> ApprovalHolder {
        ApprovalHolder(isForeground: { true }, center: NotificationCenter()) { _ in
            ApprovalGrant(
                sign: { data in
                    let n = log.add("sign \(String(decoding: data, as: UTF8.self)) main=\(Thread.isMainThread)")
                    if n > good { throw failure }
                    return Data()
                },
                invalidate: { _ = log.add("invalidate") },
                seal: { _ = log.add("seal") })
        }
    }

    func testAThrowawaySignatureProvesTheKeyBeforeThePromptIsSealedOff() async throws {
        let log = Log()
        _ = try await scripted(log, failAfter: 9).unlock(key: key)
        XCTAssertEqual(log.entries, ["sign permagent-approval-unlock-v1 main=false", "seal"])
    }

    func testAKeyThatFailsRightAfterFaceIDIsDead() async {
        let holder = scripted(Log(), failAfter: 0)
        do { _ = try await holder.unlock(key: key); XCTFail("expected needsPairing") }
        catch { XCTAssertEqual(error as? ApprovalError, .needsPairing) }
        var dead = await holder.isDead(key: key)
        XCTAssertTrue(dead, "so the card stops saying it is on")
        // Saying no to the prompt is not a dead key.
        for failure in [ApprovalError.cancelled, .locked] {
            let other = scripted(Log(), failAfter: 0, with: failure)
            do { _ = try await other.unlock(key: key); XCTFail("expected \(failure)") }
            catch { XCTAssertEqual(error as? ApprovalError, failure) }
            dead = await other.isDead(key: key)
            XCTAssertFalse(dead)
        }
    }

    func testALaterFailureOnlyEndsTheCheck() async throws {
        let holder = scripted(Log(), failAfter: 1)
        let ticket = try await holder.unlock(key: key)
        let error = await refused(holder, ticket)
        XCTAssertEqual(error, .lapsed)
        let dead = await holder.isDead(key: key), live = await holder.liveTicket(key: key)
        XCTAssertFalse(dead)
        XCTAssertNil(live, "the next tap asks for Face ID again")
    }
}

// ── What the second review found ────────────────────────────────────────────

extension ApprovalSigningTests {
    func testNothingIsSignedInTheBackgroundEvenBeforeTheCheckIsEnded() async throws {
        let front = Flag(true), holder = holder(Prompts(), front: front)
        let ticket = try await holder.unlock(key: key)
        // No notification yet: only the foreground test can stop it.
        front.on = false
        let error = await refused(holder, ticket)
        XCTAssertEqual(error, .lapsed)
        let live = await holder.liveTicket(key: key)
        XCTAssertNil(live)
    }

    func testTheKeyIsMadeWithThePinnedAccess() throws {
        let made = try XCTUnwrap(ApprovalKeyRules.accessControl())
        func access(_ flags: SecAccessControlCreateFlags) throws -> SecAccessControl {
            try XCTUnwrap(SecAccessControlCreateWithFlags(
                nil, kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly, flags, nil))
        }
        XCTAssertTrue(CFEqual(made, try access([.privateKeyUsage, .biometryCurrentSet])))
        XCTAssertFalse(CFEqual(made, try access([.privateKeyUsage, .userPresence])))
    }

    func testABodyThatSaysTheOwnerSawOrApprovedNeverLeavesUnsigned() async throws {
        for body in [#"{"approved_actions":[{"id":"1","sha256":"a"}]}"#, #"{"chat_state":"v1"}"#] {
            for mode in [ApprovalSigningMode.never, .whenRequired] {
                let wire = Wire()
                do {
                    _ = try await sender(holder(Prompts()), wire).send(request("/sessions/s/reply", body), mode: mode)
                    XCTFail("expected lapsed")
                } catch { XCTAssertEqual(error as? ApprovalError, .lapsed, body) }
                let sent = await wire.requests
                XCTAssertTrue(sent.isEmpty, body)
            }
            let holder = holder(Prompts()), wire = Wire()
            let ticket = try await holder.unlock(key: key)
            _ = try await sender(holder, wire).send(request("/sessions/s/reply", body), mode: .never, ticket: ticket)
            let sent = await wire.requests
            XCTAssertNotNil(sent.last?.value(forHTTPHeaderField: ApprovalProof.signatureHeader))
        }
    }

    func testAMacThatLostTheKeyTurnsItOffAndAsksForPairing() async throws {
        let prompts = Prompts()
        let holder = holder(prompts)
        let wire = Wire(challengeStatus: 403, challengeBody: #"{"code":"approval_key_missing"}"#)
        do {
            _ = try await sender(holder, wire).send(request("/schedule/a/run_now"), mode: .whenRequired)
            XCTFail("expected needsPairing")
        } catch { XCTAssertEqual(error as? ApprovalError, .needsPairing) }
        let sent = await wire.requests
        XCTAssertEqual(sent.count, 1, "the action is not sent")
        let status = await holder.status(key: key, available: true)
        XCTAssertEqual(status, .needsPairing)
        // And the next tap costs no Face ID.
        do { _ = try await holder.unlock(key: key); XCTFail("expected needsPairing") }
        catch { XCTAssertEqual(error as? ApprovalError, .needsPairing) }
        let shown = await prompts.shown
        XCTAssertEqual(shown, 1)
        // Another refusal is only a failed challenge.
        let other = self.holder(Prompts())
        do {
            _ = try await sender(other, Wire(challengeStatus: 403, challengeBody: #"{"code":"approval_refused"}"#))
                .send(request("/schedule/a/run_now"), mode: .whenRequired)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? ApprovalChallengeFailure, .init(status: 403)) }
        let dead = await other.isDead(key: key)
        XCTAssertFalse(dead)
    }

    func testARefusedProofHasItsOwnSentence() async throws {
        let refused = Wire(statuses: [403])
        do {
            _ = try await sender(holder(Prompts()), refused).send(request("/schedule/a/run_now"), mode: .whenRequired)
            XCTFail("expected a refusal")
        } catch { XCTAssertEqual(error as? ApprovalError, .refused) }
        XCTAssertEqual(ApprovalError.refusedSentence,
                       "Your Mac didn’t accept that approval. Try again, or pair again from your Mac.")
        // An unsigned request's 403 is not about an approval.
        let (_, response) = try await sender(holder(Prompts()), Wire(statuses: [403]))
            .send(request("/schedule/a/pause"), mode: .never)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 403)
    }

    func testARevokedPhoneIsToldToPairAgain() async throws {
        // With the code, and from an older Mac without one.
        for body in [#"{"code":"device_revoked"}"#, "{}"] {
            let wire = Wire(challengeStatus: 401, challengeBody: body)
            do {
                _ = try await sender(holder(Prompts()), wire).send(request("/schedule/a/run_now"), mode: .whenRequired)
                XCTFail("expected revoked")
            } catch { XCTAssertEqual(error as? ApprovalError, .revoked, body) }
            let sent = await wire.requests
            XCTAssertEqual(sent.count, 1, "the action is not sent")
        }
        XCTAssertTrue(ApprovalError.revoked.offersPairing)
        XCTAssertEqual(ApprovalError.revokedSentence,
                       "Your Mac no longer accepts this iPhone. Pair it again from your Mac.")
    }

    func testAChallengeThatNeverAnswersMeansNothingWasSent() async throws {
        let holder = holder(Prompts())
        let sender = ApprovalSender(holder: holder, identity: identity, pairing: 1, current: { 1 },
                                    transport: { _, _ in throw URLError(.timedOut) })
        do {
            _ = try await sender.send(request("/schedule/a/run_now"), mode: .whenRequired)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? ApprovalChallengeFailure, .init(status: 0)) }
    }

    func testTheStatusSaysWhatWorks() async {
        let holder = holder(Prompts())
        var got = await holder.status(key: key, available: true)
        XCTAssertEqual(got, .ready)
        got = await holder.status(key: nil, available: true)
        XCTAssertEqual(got, .needsPairing)
        got = await holder.status(key: key, available: false)
        XCTAssertEqual(got, .unavailable)
        await holder.markDead(key: key)
        got = await holder.status(key: key, available: true)
        XCTAssertEqual(got, .needsPairing)
    }

    func testACheckEndedAfterTheTapRaisesNoLatePrompt() async {
        let prompts = Prompts()
        let holder = holder(prompts)
        let tap = await holder.moment()
        await holder.invalidate()          // left and came back
        do { _ = try await holder.unlock(key: key, since: tap); XCTFail("expected a cancel") }
        catch { XCTAssertEqual(error as? ApprovalError, .cancelled) }
        let shown = await prompts.shown
        XCTAssertEqual(shown, 0)
    }

    func testAFailureWhileThePhoneWasLeftDoesNotKillAHealthyKey() async {
        for leftByNotice in [true, false] {
            let front = Flag(true)
            let box = Box()
            let holder = ApprovalHolder(isForeground: { front.on }, center: NotificationCenter()) { _ in
                ApprovalGrant(
                    sign: { _ in
                        // The phone is left or locked while the key signs.
                        if leftByNotice { box.end() } else { front.on = false }
                        throw CocoaError(.coderInvalidValue)
                    },
                    invalidate: {}, seal: {})
            }
            box.holder = holder
            do { _ = try await holder.unlock(key: key); XCTFail("expected a cancel") }
            catch { XCTAssertEqual(error as? ApprovalError, .cancelled, "\(leftByNotice)") }
            let dead = await holder.isDead(key: key)
            XCTAssertFalse(dead, "\(leftByNotice)")
        }
    }
}

/// Lets a signature, off the actor, end the check before it fails.
private final class Box: @unchecked Sendable {
    var holder: ApprovalHolder?
    func end() {
        let done = DispatchSemaphore(value: 0)
        let holder = holder
        Task.detached { await holder?.invalidate(); done.signal() }
        done.wait()
    }
}

private final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var value = 0
    /// 0 on the first call.
    func next() -> Int { lock.withLock { defer { value += 1 }; return value } }
}

private final class Log: @unchecked Sendable {
    private let lock = NSLock()
    private var lines: [String] = []
    var entries: [String] { lock.withLock { lines } }
    /// The number of signatures so far, counting this one.
    func add(_ line: String) -> Int {
        lock.withLock {
            lines.append(line)
            return lines.count(where: { $0.hasPrefix("sign") })
        }
    }
}
