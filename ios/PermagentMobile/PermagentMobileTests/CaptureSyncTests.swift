import XCTest

// The drain: what may leave the phone, what is held for the owner, and what the
// inbox says. No network: the transport is a fake that records every call.

private func makeCapture(_ note: String = "n", binding: String? = nil, at seconds: TimeInterval = 0) -> CaptureRecord {
    let key = UUID()
    return CaptureRecord(id: key, idempotencyKey: key, createdAt: Date(timeIntervalSince1970: 1_700_000_000 + seconds),
                         contentKind: .url, originalURL: "https://example.com/\(note)", canonicalURL: nil,
                         userNote: note, intent: .research, hubBinding: binding)
}

private let macA = CurrentHub(hubId: "hub-A", target: "hub:hub-A")
private let macB = CurrentHub(hubId: "hub-B", target: "hub:hub-B")
private let now = Date(timeIntervalSince1970: 1_800_000_000)

// ── Planner ──────────────────────────────────────────────────────────────────

final class CaptureDrainPlannerTests: XCTestCase {
    func testACaptureSavedUnderThisMacDrainsWithoutAsking() {
        let r = makeCapture(binding: "hub-A")
        let plan = CaptureDrainPlanner.plan(records: [r], states: [:], current: macA, now: now)
        XCTAssertEqual(plan.eligible, [r.idempotencyKey])
        XCTAssertTrue(plan.held.isEmpty)
    }

    func testACaptureSavedUnderAnotherMacIsHeldNotSent() {
        let r = makeCapture(binding: "hub-A")
        let plan = CaptureDrainPlanner.plan(records: [r], states: [:], current: macB, now: now)
        XCTAssertTrue(plan.eligible.isEmpty)
        XCTAssertEqual(plan.held, [HeldGroup(binding: "hub-A", keys: [r.idempotencyKey])])
    }

    func testAnUnboundCaptureIsHeldUntilTheOwnerChoosesEvenForTheFirstMac() {
        let r = makeCapture(binding: nil)
        let plan = CaptureDrainPlanner.plan(records: [r], states: [:], current: macA, now: now)
        XCTAssertTrue(plan.eligible.isEmpty)
        XCTAssertEqual(plan.held.first?.isUnbound, true)
    }

    func testNilNeverMatchesNilSoAnUnknownHubBindsNothing() {
        // The hub never told us its id, and the capture was saved unbound: not a match.
        let unknown = CurrentHub(hubId: nil, target: "dev:d")
        let unbound = makeCapture(binding: nil)
        let bound = makeCapture(binding: "hub-A")
        let plan = CaptureDrainPlanner.plan(records: [unbound, bound], states: [:], current: unknown, now: now)
        XCTAssertTrue(plan.eligible.isEmpty, "nothing drains without a real hub id")
        XCTAssertEqual(plan.heldCount, 2)
    }

    func testAMatchingHostIsNotAMatchOnlyTheInstallIdIs() {
        // Old stop-gap stamps (device id, host:port) must never auto-match a hub id.
        for stamp in ["5d7f7c0e-1c1d-4a52-9f2b-0f6b8d9a1e11", "mac.tail1234.ts.net:3001", "mac.tail1234.ts.net"] {
            let r = makeCapture(binding: stamp)
            let plan = CaptureDrainPlanner.plan(records: [r], states: [:], current: macA, now: now)
            XCTAssertTrue(plan.eligible.isEmpty, stamp)
            XCTAssertEqual(plan.heldCount, 1, stamp)
        }
    }

    func testTheOwnersSendApprovesOnlyTheCurrentPairing() {
        let r = makeCapture(binding: nil)
        var s = CaptureSyncState(); s.approvedTarget = macA.target
        XCTAssertEqual(CaptureDrainPlanner.plan(records: [r], states: [r.idempotencyKey: s], current: macA, now: now).eligible, [r.idempotencyKey])
        // Re-paired to another Mac later: the approval was for Mac A only.
        let other = CaptureDrainPlanner.plan(records: [r], states: [r.idempotencyKey: s], current: macB, now: now)
        XCTAssertTrue(other.eligible.isEmpty)
        XCTAssertEqual(other.heldCount, 1)
    }

    func testKeepOnPhoneIsStickyEvenAfterARePairAndIsNeverHeld() {
        let r = makeCapture(binding: "hub-A")
        var s = CaptureSyncState(); s.localOnly = true
        for current in [macA, macB] {
            let plan = CaptureDrainPlanner.plan(records: [r], states: [r.idempotencyKey: s], current: current, now: now)
            XCTAssertTrue(plan.eligible.isEmpty)
            XCTAssertTrue(plan.held.isEmpty, "a kept capture never re-asks")
        }
    }

    func testSyncedAndRejectedCapturesAreNeverSentAgain() {
        let synced = makeCapture(binding: "hub-A"), rejected = makeCapture(binding: "hub-A")
        var a = CaptureSyncState(); a.syncedAt = now
        var b = CaptureSyncState(); b.rejected = true
        let plan = CaptureDrainPlanner.plan(records: [synced, rejected],
                                            states: [synced.idempotencyKey: a, rejected.idempotencyKey: b], current: macA, now: now)
        XCTAssertTrue(plan.eligible.isEmpty)
        XCTAssertTrue(plan.waiting.isEmpty)
    }

    func testTryAgainOnARejectedCaptureAsksUnlessItIsEligibleForThisPairing() {
        // Rejected by Mac A, then the phone was re-paired to Mac B: Try again must ask first.
        let fromA = makeCapture(binding: "hub-A")
        var rejected = CaptureSyncState(); rejected.rejected = true
        XCTAssertTrue(CaptureDrainPlanner.retryNeedsConfirmation(record: fromA, state: rejected, current: macB))
        // Saved before pairing (no binding) and never approved: asks too.
        XCTAssertTrue(CaptureDrainPlanner.retryNeedsConfirmation(record: makeCapture(binding: nil), state: rejected, current: macA))
        // Saved under this Mac: goes without asking.
        XCTAssertFalse(CaptureDrainPlanner.retryNeedsConfirmation(record: fromA, state: rejected, current: macA))
        // Approved for this very pairing earlier: goes without asking.
        var approved = rejected; approved.approvedTarget = macB.target
        XCTAssertFalse(CaptureDrainPlanner.retryNeedsConfirmation(record: fromA, state: approved, current: macB))
        // Approved for a DIFFERENT pairing: still asks.
        var other = rejected; other.approvedTarget = macA.target
        XCTAssertTrue(CaptureDrainPlanner.retryNeedsConfirmation(record: makeCapture(binding: nil), state: other, current: macB))
    }

    func testBackoffHoldsACaptureUntilItsTimeAndSendsOldestFirst() {
        let old = makeCapture("old", binding: "hub-A", at: 0), young = makeCapture("young", binding: "hub-A", at: 100)
        var backingOff = CaptureSyncState(); backingOff.attempts = 2; backingOff.nextAttemptAt = now.addingTimeInterval(60)
        let plan = CaptureDrainPlanner.plan(records: [young, old], states: [old.idempotencyKey: backingOff], current: macA, now: now)
        XCTAssertEqual(plan.waiting, [old.idempotencyKey])
        XCTAssertEqual(plan.eligible, [young.idempotencyKey])
        let later = CaptureDrainPlanner.plan(records: [young, old], states: [old.idempotencyKey: backingOff], current: macA, now: now.addingTimeInterval(61))
        XCTAssertEqual(later.eligible, [old.idempotencyKey, young.idempotencyKey], "oldest first")
    }

    func testUnpairedPlansNothing() {
        let r = makeCapture(binding: "hub-A")
        let plan = CaptureDrainPlanner.plan(records: [r], states: [:], current: nil, now: now)
        XCTAssertEqual(plan, CaptureDrainPlan())
    }

    func testGroupsAreSeparateAndTheUnboundGroupComesLast() {
        let a1 = makeCapture(binding: "hub-X"), a2 = makeCapture(binding: "hub-X"), b = makeCapture(binding: "hub-Y"), u = makeCapture(binding: nil)
        let plan = CaptureDrainPlanner.plan(records: [u, a1, b, a2], states: [:], current: macA, now: now)
        XCTAssertEqual(plan.held.map(\.binding), ["hub-X", "hub-Y", nil])
        XCTAssertEqual(plan.held[0].keys.count, 2)
    }

    func testThePromptIsShownOncePerPairingChange() {
        let held = [HeldGroup(binding: "hub-A", keys: [UUID()])]
        XCTAssertTrue(CaptureDrainPlanner.shouldPrompt(held: held, promptedFor: nil, current: macB))
        XCTAssertFalse(CaptureDrainPlanner.shouldPrompt(held: held, promptedFor: macB.target, current: macB), "asked already: the banner takes over")
        XCTAssertTrue(CaptureDrainPlanner.shouldPrompt(held: held, promptedFor: macA.target, current: macB), "a new pairing asks again")
        XCTAssertFalse(CaptureDrainPlanner.shouldPrompt(held: [], promptedFor: nil, current: macB), "nothing held, nothing to ask")
        XCTAssertFalse(CaptureDrainPlanner.shouldPrompt(held: held, promptedFor: nil, current: nil), "unpaired never prompts")
    }

    func testBackoffDoublesFromFifteenSecondsAndCapsAtAnHour() {
        XCTAssertEqual(CaptureDrainPlanner.backoff(afterAttempts: 0), 0)
        XCTAssertEqual(CaptureDrainPlanner.backoff(afterAttempts: 1), 15)
        XCTAssertEqual(CaptureDrainPlanner.backoff(afterAttempts: 2), 30)
        XCTAssertEqual(CaptureDrainPlanner.backoff(afterAttempts: 4), 120)
        XCTAssertEqual(CaptureDrainPlanner.backoff(afterAttempts: 50), 3_600)
    }
}

final class CaptureSyncStatusTests: XCTestCase {
    func testSavedThenOnYourMac() {
        let r = makeCapture(binding: "hub-A")
        XCTAssertEqual(CaptureSyncStatus.status(record: r, state: CaptureSyncState(), current: nil), .savedOnPhone)
        XCTAssertEqual(CaptureSyncStatus.status(record: r, state: CaptureSyncState(), current: macA), .sending)
        var synced = CaptureSyncState(); synced.syncedAt = now
        let s = CaptureSyncStatus.status(record: r, state: synced, current: macA)
        XCTAssertEqual(s, .onYourMac(now))
        XCTAssertEqual(s.label, "On your Mac")
        XCTAssertTrue(s.isOnMac)
    }

    func testTheStatesBetweenAreHonest() {
        let r = makeCapture(binding: "hub-A")
        var retry = CaptureSyncState(); retry.attempts = 2; retry.lastError = "timed out"
        XCTAssertEqual(CaptureSyncStatus.status(record: r, state: retry, current: macA), .retrying(error: "timed out", next: nil))
        XCTAssertEqual(CaptureSyncStatus.status(record: r, state: CaptureSyncState(), current: macB), .held)
        var local = CaptureSyncState(); local.localOnly = true
        XCTAssertEqual(CaptureSyncStatus.status(record: r, state: local, current: macA).label, "On this iPhone only")
        var rej = CaptureSyncState(); rej.rejected = true
        XCTAssertEqual(CaptureSyncStatus.status(record: r, state: rej, current: macA), .rejected)
    }
}

final class CaptureSendPolicyTests: XCTestCase {
    private func body(_ s: String) -> Data { Data(s.utf8) }

    func testCreatedAndDuplicateBothMeanTheMacHasIt() {
        let ok = #"{"status":"created","capture":{"id":"srv-1"}}"#
        XCTAssertEqual(CaptureSendPolicy.result(statusCode: 201, body: body(ok)), .accepted(serverId: "srv-1"))
        XCTAssertEqual(CaptureSendPolicy.result(statusCode: 200, body: body(#"{"status":"duplicate","capture":{"id":"srv-1"}}"#)), .accepted(serverId: "srv-1"))
    }

    func testAnUnreadableSuccessIsRetriedNotTrusted() {
        if case .retry = CaptureSendPolicy.result(statusCode: 201, body: body("not json")) {} else { XCTFail() }
    }

    func testRefusedCapturesAreNotRetriedAndCarryTheHubsReason() {
        XCTAssertEqual(CaptureSendPolicy.result(statusCode: 400, body: body(#"{"message":"user_note is longer than 2000 characters"}"#)),
                       .rejected(reason: "user_note is longer than 2000 characters"))
        for code in [409, 413, 422] {
            if case .rejected = CaptureSendPolicy.result(statusCode: code, body: Data()) {} else { XCTFail("\(code)") }
        }
    }

    func testTheHubRefusingThePhoneStopsTheDrain() {
        XCTAssertEqual(CaptureSendPolicy.result(statusCode: 401, body: Data()), .authRefused)
        XCTAssertEqual(CaptureSendPolicy.result(statusCode: 403, body: Data()), .authRefused)
    }

    func testAnOlderHubAnd5xxAreRetriedNeverTreatedAsAccepted() {
        for code in [404, 500, 502, 503, 301, 204] {
            if case .retry = CaptureSendPolicy.result(statusCode: code, body: Data()) {} else { XCTFail("\(code) must retry") }
        }
    }
}

final class CaptureSyncStoreTests: XCTestCase {
    var root: URL!
    override func setUp() { root = FileManager.default.temporaryDirectory.appendingPathComponent("sync-\(UUID().uuidString)") }
    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    func testStateRoundTripsAndAMissingFileIsFresh() throws {
        let sync = CaptureSyncStore(root: root)
        let key = UUID()
        XCTAssertEqual(sync.read(key), CaptureSyncState())
        var s = CaptureSyncState(); s.localOnly = true; s.attempts = 3; s.lastError = "x"; s.syncedAt = now
        try sync.write(s, for: key)
        XCTAssertEqual(sync.read(key).localOnly, true)
        XCTAssertEqual(sync.read(key).attempts, 3)
        XCTAssertEqual(sync.all()[key]?.syncedAt?.timeIntervalSince1970 ?? 0, now.timeIntervalSince1970, accuracy: 0.01)
    }

    func testACorruptOrOddStateFileNeverCrashesOrLosesTheCapture() throws {
        let sync = CaptureSyncStore(root: root)
        let key = UUID()
        try FileManager.default.createDirectory(at: root.appendingPathComponent("state"), withIntermediateDirectories: true)
        try Data(#"{"local_only":"yes","attempts":"many","synced_at":7}"#.utf8).write(to: root.appendingPathComponent("state/\(key.uuidString).json"))
        XCTAssertEqual(sync.read(key), CaptureSyncState(), "wrong types decode to the defaults")
        try Data("garbage".utf8).write(to: root.appendingPathComponent("state/\(key.uuidString).json"))
        XCTAssertEqual(sync.read(key), CaptureSyncState())
    }

    func testThePromptRecordRemembersWhichPairingWasAsked() throws {
        let sync = CaptureSyncStore(root: root)
        XCTAssertNil(sync.promptedFor())
        try sync.setPromptedFor("hub:abc")
        XCTAssertEqual(sync.promptedFor(), "hub:abc")
        XCTAssertTrue(sync.all().isEmpty, "the prompt record is not a capture's state")
    }

    func testDeleteAllAndGroupDeleteRemoveStateToo() throws {
        let store = CaptureStore(root: root)
        let sync = CaptureSyncStore(root: root)
        let a = makeCapture("a"), b = makeCapture("b"), c = makeCapture("c")
        for r in [a, b, c] { try store.save(r); var s = CaptureSyncState(); s.localOnly = true; try sync.write(s, for: r.idempotencyKey) }
        XCTAssertEqual(store.delete(keys: [a.idempotencyKey, b.idempotencyKey]), 2)
        sync.remove([a.idempotencyKey, b.idempotencyKey])
        XCTAssertEqual(store.list().records.map(\.userNote), ["c"])
        XCTAssertEqual(Set(sync.all().keys), [c.idempotencyKey])
        _ = store.deleteAll()
        XCTAssertTrue(sync.all().isEmpty, "Delete all removes the bookkeeping with the captures")
    }
}

final class GateBox: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Void, Never>?
    private var released = false
    func wait() async {
        await withCheckedContinuation { c in
            let go = lock.withLock { () -> Bool in
                if released { return true }
                continuation = c
                return false
            }
            if go { c.resume() }
        }
    }
    func release() {
        let c = lock.withLock { () -> CheckedContinuation<Void, Never>? in
            released = true
            let c = continuation; continuation = nil; return c
        }
        c?.resume()
    }
}

// ── The engine, with a fake network ──────────────────────────────────────────

final class FakeTransport: CaptureTransport, @unchecked Sendable {
    private let lock = NSLock()
    private var _sent: [CaptureRecord] = []
    /// When set, the FIRST send waits here until released (a slow pass).
    var firstSendGate: GateBox?
    private var gated = false
    var results: [CaptureSendResult] = []      // consumed in order; default accepted
    var sent: [CaptureRecord] { lock.withLock { _sent } }
    func send(_ record: CaptureRecord, to config: HubConfig) async -> CaptureSendResult {
        let wait: GateBox? = lock.withLock {
            if let gate = firstSendGate, !gated { gated = true; return gate }
            return nil
        }
        if let wait { _ = lock.withLock { _sent.append(record) }; await wait.wait()
            return lock.withLock { results.isEmpty ? .accepted(serverId: "srv-gated") : results.removeFirst() } }
        return lock.withLock {
            _sent.append(record)
            return results.isEmpty ? .accepted(serverId: "srv-\(_sent.count)") : results.removeFirst()
        }
    }
}

final class SyncTestClock: @unchecked Sendable {
    var now = Date(timeIntervalSince1970: 1_800_000_000)
}

@MainActor
final class CaptureDrainEngineTests: XCTestCase {
    var root: URL!
    var store: CaptureStore!
    let transport = FakeTransport()
    let clock = SyncTestClock()
    var load: KeychainLoad = .found(HubConfig(baseURL: URL(string: "http://mac-a.ts.net")!, token: "tok", deviceId: "dev-A", hubId: "hub-A"))

    override func setUp() async throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("engine-\(UUID().uuidString)")
        store = CaptureStore(root: root)
    }
    override func tearDown() async throws { try? FileManager.default.removeItem(at: root) }

    private func engine() -> CaptureDrain {
        let box = LoadBox(load)
        return CaptureDrain(transport: transport, store: { [store] in store }, pairing: { box.value }, clock: { [clock] in clock.now })
    }
    private final class LoadBox: @unchecked Sendable { let value: KeychainLoad; init(_ v: KeychainLoad) { value = v } }
    private var sync: CaptureSyncStore { CaptureSyncStore(root: root) }

    private func save(_ note: String, binding: String?) throws -> CaptureRecord {
        let r = makeCapture(note, binding: binding); try store.save(r); return r
    }

    func testACaptureBoundToThisMacIsSentMarkedSyncedAndKept() async throws {
        let r = try save("mine", binding: "hub-A")
        let report = await engine().drain()
        XCTAssertEqual(report.sent, 1)
        XCTAssertEqual(transport.sent.map(\.idempotencyKey), [r.idempotencyKey])
        let state = sync.read(r.idempotencyKey)
        XCTAssertTrue(state.isSynced)
        XCTAssertEqual(state.serverId, "srv-1")
        XCTAssertEqual(state.syncedToHub, "hub-A")
        XCTAssertEqual(store.list().records.count, 1, "syncing never deletes the capture")
    }

    func testASyncedCaptureIsNotSentTwice() async throws {
        _ = try save("mine", binding: "hub-A")
        let e = engine()
        _ = await e.drain(); _ = await e.drain()
        XCTAssertEqual(transport.sent.count, 1)
    }

    func testCapturesFromAnotherMacAreHeldAndNothingIsSent() async throws {
        let r = try save("other", binding: "hub-OTHER")
        let u = try save("unbound", binding: nil)
        let e = engine()
        let report = await e.drain()
        XCTAssertEqual(report.sent, 0)
        XCTAssertTrue(transport.sent.isEmpty, "nothing goes to a Mac silently")
        XCTAssertEqual(e.heldCount, 2)
        XCTAssertEqual(Set(e.held.flatMap(\.keys)), [r.idempotencyKey, u.idempotencyKey])
        XCTAssertTrue(e.promptPending, "the owner is asked once")
    }

    func testSendApprovesAGroupAndTheDrainThenDeliversIt() async throws {
        let u = try save("unbound", binding: nil)
        let e = engine()
        await e.refresh()
        await e.send([u.idempotencyKey])
        XCTAssertEqual(sync.read(u.idempotencyKey).approvedTarget, "hub:hub-A")
        _ = await e.drain()
        XCTAssertEqual(transport.sent.map(\.idempotencyKey), [u.idempotencyKey])
        XCTAssertTrue(sync.read(u.idempotencyKey).isSynced)
    }

    func testKeepOnPhoneIsStickyAndOnlyAManualSendBringsItBack() async throws {
        let r = try save("keep", binding: "hub-OTHER")
        let e = engine()
        await e.keepOnPhone([r.idempotencyKey])
        _ = await e.drain()
        XCTAssertTrue(transport.sent.isEmpty)
        XCTAssertEqual(e.heldCount, 0, "a kept capture is not held and never re-asked")
        XCTAssertTrue(sync.read(r.idempotencyKey).localOnly)
        await e.send([r.idempotencyKey])     // the owner's manual "Send to this Mac…"
        _ = await e.drain()
        XCTAssertEqual(transport.sent.count, 1)
        XCTAssertFalse(sync.read(r.idempotencyKey).localOnly)
    }

    func testDeleteRemovesOnlyThatGroup() async throws {
        let a = try save("a", binding: "hub-X"), b = try save("b", binding: "hub-X"), c = try save("c", binding: "hub-Y")
        let e = engine()
        await e.refresh()
        let removed = await e.delete(e.held.first { $0.binding == "hub-X" }!.keys)
        XCTAssertEqual(removed, 2)
        XCTAssertEqual(store.list().records.map(\.idempotencyKey), [c.idempotencyKey])
        XCTAssertEqual(Set(e.held.flatMap(\.keys)), [c.idempotencyKey])
        XCTAssertNotNil(a); XCTAssertNotNil(b)
    }

    func testAFailedSendBacksOffAndAnEarlyDrainDoesNotHammerTheMac() async throws {
        let r = try save("retry", binding: "hub-A")
        transport.results = [.retry(reason: "timed out")]
        let e = engine()
        var report = await e.drain()
        XCTAssertEqual(report.retrying, 1)
        var state = sync.read(r.idempotencyKey)
        XCTAssertEqual(state.attempts, 1)
        XCTAssertEqual(state.lastError, "timed out")
        XCTAssertEqual(state.nextAttemptAt, clock.now.addingTimeInterval(15))
        XCTAssertFalse(state.isSynced)
        // Too early: no second call.
        report = await e.drain()
        XCTAssertEqual(transport.sent.count, 1)
        XCTAssertEqual(report.sent, 0)
        // After the backoff it tries again and succeeds.
        clock.now = clock.now.addingTimeInterval(16)
        report = await e.drain()
        XCTAssertEqual(report.sent, 1)
        XCTAssertEqual(transport.sent.count, 2)
        state = sync.read(r.idempotencyKey)
        XCTAssertTrue(state.isSynced)
        XCTAssertEqual(state.attempts, 0)
    }

    func testAnUnreachableMacStopsThePassInsteadOfTryingEveryCapture() async throws {
        _ = try save("a", binding: "hub-A"); _ = try save("b", binding: "hub-A"); _ = try save("c", binding: "hub-A")
        transport.results = [.retry(reason: "no route")]
        _ = await engine().drain()
        XCTAssertEqual(transport.sent.count, 1)
    }

    func testAPermanentRefusalIsRecordedAndNeverRetried() async throws {
        let r = try save("bad", binding: "hub-A")
        transport.results = [.rejected(reason: "user_note is too long")]
        let e = engine()
        let report = await e.drain()
        XCTAssertEqual(report.rejected, 1)
        let state = sync.read(r.idempotencyKey)
        XCTAssertTrue(state.rejected)
        XCTAssertEqual(state.lastError, "user_note is too long")
        _ = await e.drain()
        XCTAssertEqual(transport.sent.count, 1, "a refused capture is not retried")
        XCTAssertEqual(store.list().records.count, 1, "and it is not deleted")
    }

    func testTheHubRefusingThePhoneStopsEverythingAndKeepsTheCapturesPending() async throws {
        let a = try save("a", binding: "hub-A"); _ = try save("b", binding: "hub-A")
        transport.results = [.authRefused]
        let report = await engine().drain()
        XCTAssertTrue(report.authRefused)
        XCTAssertEqual(transport.sent.count, 1)
        XCTAssertFalse(sync.read(a.idempotencyKey).isSynced)
        XCTAssertFalse(sync.read(a.idempotencyKey).rejected)
    }

    func testNoReadablePairingSendsNothing() async throws {
        _ = try save("a", binding: "hub-A")
        for state in [KeychainLoad.notFound, .unreadable] {
            load = state
            let e = engine()
            let report = await e.drain()
            XCTAssertTrue(report.noPairing)
            XCTAssertEqual(e.heldCount, 0)
        }
        XCTAssertTrue(transport.sent.isEmpty)
    }

    func testTheDrainReadsTheKeychainNeverTheMarker() async throws {
        // The marker (the extension's cache) names Mac B; the Keychain says Mac A.
        try store.setCurrentHubBinding("hub-B", label: "mac-b.ts.net")
        let forA = try save("for A", binding: "hub-A")
        let forB = try save("for B", binding: "hub-B")
        _ = await engine().drain()
        XCTAssertEqual(transport.sent.map(\.idempotencyKey), [forA.idempotencyKey], "only what is bound to the KEYCHAIN's Mac goes")
        XCTAssertNotNil(forB)
    }

    func testTheHubWithNoInstallIdSendsNothingWithoutTheOwnersApproval() async throws {
        load = .found(HubConfig(baseURL: URL(string: "http://old-mac.ts.net")!, token: "t", deviceId: "dev-1"))
        let r = try save("a", binding: "hub-A")
        let u = try save("u", binding: nil)
        let e = engine()
        _ = await e.drain()
        XCTAssertTrue(transport.sent.isEmpty)
        XCTAssertEqual(e.heldCount, 2)
        await e.send([u.idempotencyKey])
        _ = await e.drain()
        XCTAssertEqual(transport.sent.map(\.idempotencyKey), [u.idempotencyKey], "approval alone lets it go, and only that one")
        XCTAssertNotNil(r)
    }

    func testThePromptIsMarkedAndDoesNotReturnForThisPairingButDoesForANewOne() async throws {
        _ = try save("other", binding: "hub-OTHER")
        let e = engine()
        await e.refresh()
        XCTAssertTrue(e.promptPending)
        await e.markPrompted()
        await e.refresh()
        XCTAssertFalse(e.promptPending, "the banner takes over")
        XCTAssertEqual(e.heldCount, 1, "still held")
        // The owner re-pairs to a different Mac: a new pairing, a new prompt.
        load = .found(HubConfig(baseURL: URL(string: "http://mac-b.ts.net")!, token: "t", deviceId: "dev-B", hubId: "hub-B"))
        let e2 = engine()
        await e2.refresh()
        XCTAssertTrue(e2.promptPending)
    }

    func testReSendingToTheSameMacAfterARePairNeedsNoPrompt() async throws {
        // Saved under Mac A, re-paired to Mac A again (same install id, new device id).
        let r = try save("mine", binding: "hub-A")
        load = .found(HubConfig(baseURL: URL(string: "http://mac-a-new-name.ts.net")!, token: "t2", deviceId: "dev-A2", hubId: "hub-A"))
        let e = engine()
        _ = await e.drain()
        XCTAssertEqual(transport.sent.map(\.idempotencyKey), [r.idempotencyKey])
        XCTAssertEqual(e.heldCount, 0)
        XCTAssertFalse(e.promptPending)
    }

    // ── Upgrading: the pairing key changes when the hub id is learned (review S3) ──

    private func migrate(_ old: HubConfig, _ new: HubConfig) {
        CaptureSyncStore(root: root).migrateTarget(from: old.pairingKey, to: new.pairingKey)
    }

    func testPhoneUpdatedBeforeTheMacApprovalAndPromptSurviveTheHubIdArriving() async throws {
        // TestFlight first: the pairing predates the hub id, so its key is host:...
        let before = HubConfig(baseURL: URL(string: "http://mac-a.ts.net")!, token: "t", deviceId: "dev-1")
        load = .found(before)
        let held = try save("earlier", binding: "old-stop-gap-stamp")
        let e = engine()
        await e.refresh()
        XCTAssertTrue(e.promptPending)
        await e.markPrompted()
        await e.send([held.idempotencyKey])               // Send tapped; the old hub answers 404s
        XCTAssertEqual(sync.read(held.idempotencyKey).approvedTarget, before.pairingKey)
        XCTAssertTrue(before.pairingKey.hasPrefix("dev:") || before.pairingKey.hasPrefix("host:"))

        // Later the Mac is updated; a launch learns its install id and migrates the keys.
        var after = before; after.hubId = "hub-A"
        migrate(before, after)
        load = .found(after)
        let e2 = engine()
        await e2.refresh()
        XCTAssertFalse(e2.promptPending, "the owner is not asked a second time")
        XCTAssertEqual(sync.read(held.idempotencyKey).approvedTarget, after.pairingKey, "the approval followed the pairing")
        XCTAssertEqual(e2.heldCount, 0, "approved captures do not fall back to held")
        _ = await e2.drain()
        XCTAssertEqual(transport.sent.map(\.idempotencyKey), [held.idempotencyKey])
    }

    func testMacUpdatedFirstTheKeyNeverChangesSoNothingNeedsMigrating() async throws {
        let paired = HubConfig(baseURL: URL(string: "http://mac-a.ts.net")!, token: "t", deviceId: "dev-1", hubId: "hub-A")
        load = .found(paired)
        let held = try save("earlier", binding: "old-stop-gap-stamp")
        let e = engine()
        await e.refresh()
        XCTAssertTrue(e.promptPending)
        await e.markPrompted()
        await e.send([held.idempotencyKey])
        migrate(paired, paired)                           // same key: a no-op
        let e2 = engine()
        await e2.refresh()
        XCTAssertFalse(e2.promptPending)
        XCTAssertEqual(sync.read(held.idempotencyKey).approvedTarget, paired.pairingKey)
        // `send` already asked the first engine for a pass; let it deliver.
        for _ in 0..<300 where !sync.read(held.idempotencyKey).isSynced { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(sync.read(held.idempotencyKey).isSynced)
        XCTAssertEqual(transport.sent.count, 1)
        _ = e2
    }

    func testLaunchMigrationMovesOnlyTheDeviceKeyAndNeverAHostKey() throws {
        let url = URL(string: "http://Mac-A.ts.net:3001")!
        func seed() throws -> (UUID, UUID) {
            let d = UUID(), h = UUID()
            var sd = CaptureSyncState(); sd.approvedTarget = "dev:dev-1"
            var sh = CaptureSyncState(); sh.approvedTarget = "host:mac-a.ts.net"
            try CaptureSyncStore(root: root).write(sd, for: d); try CaptureSyncStore(root: root).write(sh, for: h)
            return (d, h)
        }
        // A device pairing with a hub id: dev: moves to hub:, host: stays.
        var (d, h) = try seed()
        try CaptureSyncStore(root: root).setPromptedFor("dev:dev-1")
        HubConfig(baseURL: url, token: "t", deviceId: "dev-1", hubId: "hub-A").migrateDeviceKey(in: CaptureSyncStore(root: root))
        XCTAssertEqual(CaptureSyncStore(root: root).read(d).approvedTarget, "hub:hub-A")
        XCTAssertEqual(CaptureSyncStore(root: root).read(h).approvedTarget, "host:mac-a.ts.net", "another pairing's host: approval is never moved")
        XCTAssertEqual(CaptureSyncStore(root: root).promptedFor(), "hub:hub-A")
        // A hub id but no device id: nothing moves.
        (d, h) = try seed()
        try CaptureSyncStore(root: root).setPromptedFor("host:mac-a.ts.net")
        HubConfig(baseURL: url, token: "t", hubId: "hub-A").migrateDeviceKey(in: CaptureSyncStore(root: root))
        XCTAssertEqual(CaptureSyncStore(root: root).read(d).approvedTarget, "dev:dev-1")
        XCTAssertEqual(CaptureSyncStore(root: root).read(h).approvedTarget, "host:mac-a.ts.net")
        XCTAssertEqual(CaptureSyncStore(root: root).promptedFor(), "host:mac-a.ts.net")
        // A device id but no hub id yet: nothing moves either.
        HubConfig(baseURL: url, token: "t", deviceId: "dev-1").migrateDeviceKey(in: CaptureSyncStore(root: root))
        XCTAssertEqual(CaptureSyncStore(root: root).read(d).approvedTarget, "dev:dev-1")
    }

    func testMigrationMovesOnlyWhatWasKeyedOnTheOldTarget() throws {
        let a = UUID(), b = UUID(), c = UUID()
        var forOld = CaptureSyncState(); forOld.approvedTarget = "host:mac-a.ts.net"
        var forOther = CaptureSyncState(); forOther.approvedTarget = "hub:someone-else"
        var kept = CaptureSyncState(); kept.localOnly = true
        for (k, s) in [(a, forOld), (b, forOther), (c, kept)] { try sync.write(s, for: k) }
        try sync.setPromptedFor("hub:someone-else")
        sync.migrateTarget(from: "host:mac-a.ts.net", to: "hub:hub-A")
        XCTAssertEqual(sync.read(a).approvedTarget, "hub:hub-A")
        XCTAssertEqual(sync.read(b).approvedTarget, "hub:someone-else")
        XCTAssertTrue(sync.read(c).localOnly)
        XCTAssertEqual(sync.promptedFor(), "hub:someone-else", "a prompt record for another pairing is untouched")
        try sync.setPromptedFor("host:mac-a.ts.net")
        sync.migrateTarget(from: "host:mac-a.ts.net", to: "hub:hub-A")
        XCTAssertEqual(sync.promptedFor(), "hub:hub-A")
    }

    // ── A Send tapped while a pass is running is not left waiting (review S4) ──

    func testASendTappedMidPassIsDeliveredByTheQueuedSecondPass() async throws {
        let mine = try save("mine", binding: "hub-A")       // eligible: the first pass sends it
        let held = try save("held", binding: nil)           // waits for the owner's Send
        let gate = GateBox()
        transport.firstSendGate = gate
        let e = engine()
        let firstPass = Task { await e.drain() }
        for _ in 0..<200 where transport.sent.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(transport.sent.map(\.idempotencyKey), [mine.idempotencyKey], "the first pass is mid-send")

        await e.send([held.idempotencyKey])                 // the owner taps Send while it runs
        gate.release()
        _ = await firstPass.value
        for _ in 0..<300 where !sync.read(held.idempotencyKey).isSynced { try await Task.sleep(for: .milliseconds(10)) }

        XCTAssertTrue(sync.read(mine.idempotencyKey).isSynced)
        XCTAssertTrue(sync.read(held.idempotencyKey).isSynced, "the approval was not left for the next foreground")
        XCTAssertEqual(Set(transport.sent.map(\.idempotencyKey)), [mine.idempotencyKey, held.idempotencyKey])
    }

    func testARequestWhileIdleStillJustRunsOnceAndDoesNotLoop() async throws {
        _ = try save("mine", binding: "hub-A")
        let e = engine()
        _ = await e.drain()
        _ = await e.drain()
        XCTAssertEqual(transport.sent.count, 1)
    }

    // ── An unreadable state file means "skip", never "never tried" (review S6) ──

    func testAKeptCaptureWhoseStateFileCannotBeReadIsNotSent() async throws {
        let kept = try save("kept", binding: "hub-A")        // bound to THIS Mac, so otherwise eligible
        var s = CaptureSyncState(); s.localOnly = true
        try sync.write(s, for: kept.idempotencyKey)
        let file = root.appendingPathComponent("state/\(kept.idempotencyKey.uuidString).json")
        try Data("not json at all".utf8).write(to: file)     // exists, but cannot be decoded

        let e = engine()
        let report = await e.drain()
        XCTAssertEqual(report.sent, 0)
        XCTAssertTrue(transport.sent.isEmpty, "Keep on phone must not fail open")
        XCTAssertEqual(e.heldCount, 0, "and it is not held or re-asked either")
        XCTAssertEqual(sync.allWithUnreadable().unreadable, [kept.idempotencyKey])

        // The file is repaired: the owner's Keep is back in force.
        try sync.write(s, for: kept.idempotencyKey)
        _ = await e.drain()
        XCTAssertTrue(transport.sent.isEmpty)
        XCTAssertTrue(sync.read(kept.idempotencyKey).localOnly)
    }

    func testAStateDirectoryThatCannotBeListedSkipsThePassInsteadOfReadingAsNeverTried() async throws {
        let kept = try save("kept-dir", binding: "hub-A")
        var s = CaptureSyncState(); s.localOnly = true
        try sync.write(s, for: kept.idempotencyKey)
        let dir = root.appendingPathComponent("state")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: dir.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: dir.path) }
        XCTAssertFalse(sync.allWithUnreadable().listable)

        let report = await engine().drain()
        XCTAssertTrue(report.stateUnreadable)
        XCTAssertEqual(report.sent, 0)
        XCTAssertTrue(transport.sent.isEmpty, "an unlistable state directory must not read as nothing-tried-yet")

        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: dir.path)
        XCTAssertTrue(sync.allWithUnreadable().listable)
        XCTAssertTrue(CaptureSyncStore(root: root.appendingPathComponent("never-made")).allWithUnreadable().listable,
                      "a directory that is simply missing is a normal first run")
    }

    func testAMissingStateFileIsStillJustNeverTried() async throws {
        let r = try save("fresh", binding: "hub-A")
        XCTAssertEqual(sync.readStrict(r.idempotencyKey), .state(CaptureSyncState()))
        _ = await engine().drain()
        XCTAssertEqual(transport.sent.count, 1)
    }
}
