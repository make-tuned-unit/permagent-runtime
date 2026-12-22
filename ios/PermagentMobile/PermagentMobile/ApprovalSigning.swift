// One Face ID check, and the signed send that uses it.
//
// Foundation and the system's key rules only: the prompt and the Secure Enclave key are
// injected, so expiry, invalidation and "one prompt for two requests" are
// tested on the host. The real authenticator is in ApprovalKey.swift.

import Foundation
import LocalAuthentication
import Security

enum ApprovalError: Error, Equatable {
    /// The owner said no. Change nothing, say nothing.
    case cancelled
    /// The Mac holds no usable key for this phone.
    case needsPairing
    /// This phone has no Face ID, Touch ID or passcode set up.
    case noBiometrics
    /// Too many failed tries; only the passcode unlocks biometrics again.
    case locked
    /// The check the owner passed is over. Their next tap asks again.
    case lapsed
    /// The Mac turned the proof down, so nothing ran.
    case refused
    /// The Mac no longer knows this phone. Older Macs say so with a bare 401.
    case revoked

    static let revokedSentence = "Your Mac no longer accepts this iPhone. Pair it again from your Mac."
    static let refusedSentence = "Your Mac didn’t accept that approval. Try again, or pair again from your Mac."

    var offersPairing: Bool { self == .needsPairing || self == .revoked }
}

/// How the approval key is made and held, kept here so it is tested.
enum ApprovalKeyRules {
    /// The enrolled faces only: a new face ends the key, and no passcode stands in.
    static let accessFlags: SecAccessControlCreateFlags = [.privateKeyUsage, .biometryCurrentSet]
    static var accessibility: CFString { kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly }
    /// What the throwaway signature right after Face ID signs. It approves nothing.
    static let unlockBytes = Data("permagent-approval-unlock-v1".utf8)

    /// From here on the context may sign, and may never put up a prompt.
    static func seal(_ context: LAContext) { context.interactionNotAllowed = true }

    static func accessControl() -> SecAccessControl? {
        SecAccessControlCreateWithFlags(nil, accessibility, accessFlags, nil)
    }

    /// A temporary lockout is still a phone with Face ID set up.
    static func isSetUp(canEvaluate: Bool, errorCode: Int?) -> Bool {
        canEvaluate || errorCode == LAError.Code.biometryLockout.rawValue
    }
}

/// A finished Face ID check.
struct ApprovalGrant: Sendable {
    var sign: @Sendable (Data) throws -> Data
    var invalidate: @Sendable () -> Void
    /// Called once the key is known to work: no later signature may prompt.
    var seal: @Sendable () -> Void
}

/// "Can this iPhone approve?"
enum ApprovalKeyStatus: Equatable, Sendable { case ready, needsPairing, unavailable }

/// Which check a tap produced. Signing takes one, so nothing can sign through a
/// later check the owner did not see.
struct ApprovalTicket: Sendable, Equatable {
    fileprivate let key: Data
    fileprivate let number: Int
}

/// Holds the one authenticated grant: at most five minutes, ended by leaving
/// the foreground, unpairing or pairing again.
actor ApprovalHolder {
    static let lifetime: Duration = .seconds(300)
    /// `UIApplication.didEnterBackgroundNotification`, named here so hosts can
    /// post it. `inactive` does not count: the Face ID sheet makes the app inactive.
    static let didEnterBackground = Notification.Name("UIApplicationDidEnterBackgroundNotification")
    typealias Authenticate = @Sendable (_ key: Data) async throws -> ApprovalGrant

    private let authenticate: Authenticate
    private let now: @Sendable () -> ContinuousClock.Instant
    private let isForeground: @Sendable () async -> Bool
    private let sleep: @Sendable (Duration) async throws -> Void
    private var held: (ticket: ApprovalTicket, grant: ApprovalGrant, until: ContinuousClock.Instant)?
    private var pending: (key: Data, task: Task<ApprovalGrant, Error>)?
    private var generation = 0
    private var issued = 0
    /// Keys that failed right after a good Face ID check: only pairing helps.
    private var deadKeys: Set<Data> = []
    private var expiry: Task<Void, Never>?
    private var watchers: [UUID: AsyncStream<Bool>.Continuation] = [:]

    init(now: @escaping @Sendable () -> ContinuousClock.Instant = { ContinuousClock.now },
         isForeground: @escaping @Sendable () async -> Bool,
         sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) },
         center: NotificationCenter = .default,
         authenticate: @escaping Authenticate) {
        self.now = now
        self.isForeground = isForeground
        self.sleep = sleep
        self.authenticate = authenticate
        // Leaving the foreground ends the check at once.
        _ = center.addObserver(forName: Self.didEnterBackground, object: nil, queue: nil) { [weak self] _ in
            Task { await self?.invalidate() }
        }
    }

    /// Ends the current grant, and voids a check that is still on screen.
    func invalidate() {
        generation += 1
        pending = nil
        drop()
    }

    /// Taken at the tap: a check that ends after it voids that tap.
    func moment() -> Int { generation }

    /// May prompt, so only a tap calls it. Callers that arrive while the prompt
    /// is up share it.
    func unlock(key: Data, since tap: Int? = nil) async throws -> ApprovalTicket {
        let asked = tap ?? generation
        // In the background (a Watch relay, a finishing reply) never prompt.
        guard await isForeground(), asked == generation else { throw ApprovalError.cancelled }
        // Only pairing helps a dead key, so say so before Face ID.
        if deadKeys.contains(key) { throw ApprovalError.needsPairing }
        if let ticket = current(key) { return ticket }
        let task: Task<ApprovalGrant, Error>
        if let pending, pending.key == key {
            task = pending.task
        } else {
            let authenticate = self.authenticate
            task = Task {
                let grant = try await authenticate(key)
                do {
                    // Off the main thread and off this actor: it may have to
                    // put up the prompt itself, and leaving must still end it.
                    try await Task.detached { _ = try grant.sign(ApprovalKeyRules.unlockBytes) }.value
                } catch {
                    grant.invalidate()
                    throw (error as? ApprovalError) ?? ApprovalError.needsPairing
                }
                grant.seal()
                return grant
            }
            pending = (key, task)
        }
        do {
            let grant = try await task.value
            guard asked == generation else {
                grant.invalidate()
                throw ApprovalError.cancelled
            }
            if pending?.task == task {
                pending = nil
                hold(key, grant)
            }
            guard let ticket = current(key) else { throw ApprovalError.cancelled }
            return ticket
        } catch {
            if pending?.task == task { pending = nil }
            if error as? ApprovalError == .needsPairing {
                // A signature that failed because the phone was locked or left
                // says nothing about the key.
                guard await isForeground(), asked == generation else { throw ApprovalError.cancelled }
                deadKeys.insert(key)
            }
            throw error
        }
    }

    /// Never prompts: nil unless a check is still live and the app is in front.
    func liveTicket(key: Data) async -> ApprovalTicket? {
        guard await isForeground() else { return nil }
        return current(key)
    }

    func isUnlocked(key: Data) async -> Bool { await liveTicket(key: key) != nil }

    func isDead(key: Data) -> Bool { deadKeys.contains(key) }

    /// The key is of no more use: only pairing again helps.
    func markDead(key: Data) {
        deadKeys.insert(key)
        invalidate()
    }

    /// `key` is nil when this pairing has none.
    func status(key: Data?, available: Bool) -> ApprovalKeyStatus {
        guard available else { return .unavailable }
        guard let key, !deadKeys.contains(key) else { return .needsPairing }
        return .ready
    }

    /// Never prompts. Signs only through the check the ticket came from.
    func sign(_ data: Data, ticket: ApprovalTicket) async throws -> Data {
        guard await isForeground(), current(ticket.key) == ticket, let held else { throw ApprovalError.lapsed }
        do {
            return try held.grant.sign(data)
        } catch {
            invalidate()
            throw ApprovalError.lapsed
        }
    }

    /// Whether a check is live: the current answer, then every change.
    func states() -> AsyncStream<Bool> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<Bool>.makeStream()
        watchers[id] = continuation
        continuation.onTermination = { _ in Task { await self.forget(id) } }
        continuation.yield(held.map { now() < $0.until } ?? false)
        return stream
    }

    private func forget(_ id: UUID) { watchers[id] = nil }

    private func publish(_ open: Bool) {
        for watcher in watchers.values { watcher.yield(open) }
    }

    private func hold(_ key: Data, _ grant: ApprovalGrant) {
        issued += 1
        let ticket = ApprovalTicket(key: key, number: issued)
        held = (ticket, grant, now().advanced(by: Self.lifetime))
        publish(true)
        expiry?.cancel()
        let sleep = self.sleep
        expiry = Task { [weak self] in
            guard (try? await sleep(Self.lifetime)) != nil else { return }
            await self?.expire(ticket)
        }
    }

    private func expire(_ ticket: ApprovalTicket) {
        if held?.ticket == ticket { drop() }
    }

    private func drop() {
        expiry?.cancel()
        expiry = nil
        guard let held else { return }
        held.grant.invalidate()
        self.held = nil
        publish(false)
    }

    private func current(_ key: Data) -> ApprovalTicket? {
        guard let held else { return nil }
        guard held.ticket.key == key, now() < held.until else {
            drop()
            return nil
        }
        return held.ticket
    }
}

/// What the current pairing needs to sign. Nil when the Mac holds no key.
struct ApprovalIdentity: Equatable, Sendable {
    let baseURL: URL
    let hubId: String
    let deviceId: String
    /// The key's opaque stored form.
    let key: Data
}

enum ApprovalSigningMode: Sendable {
    /// Never signs, never prompts. Everything nobody tapped, and the Watch relay.
    case never
    /// The owner tapped something: signs the actions that need it.
    case whenRequired
    /// Signed through the ticket given, or not sent at all.
    case always
}

struct ApprovalSender: Sendable {
    typealias Transport = @Sendable (URLRequest, (any URLSessionTaskDelegate)?) async throws -> (Data, URLResponse)

    let holder: ApprovalHolder
    let identity: ApprovalIdentity?
    /// False once the pairing this request was built for is gone.
    var stillPaired: @Sendable () async -> Bool
    /// For what is not signed. A signed request is never forwarded elsewhere.
    var delegate: (any URLSessionTaskDelegate)?
    let transport: Transport

    /// `pairing` is the one the request was built for; `current` reads the one
    /// held now.
    init<Pairing: Equatable & Sendable>(
        holder: ApprovalHolder, identity: ApprovalIdentity?, pairing: Pairing,
        current: @escaping @Sendable () async -> Pairing?,
        delegate: (any URLSessionTaskDelegate)? = nil, transport: @escaping Transport
    ) {
        self.holder = holder
        self.identity = identity
        stillPaired = { await current() == pairing }
        self.delegate = delegate
        self.transport = transport
    }

    /// `request.httpBody` is already the exact bytes: they are signed as sent.
    func send(_ request: URLRequest, mode: ApprovalSigningMode,
              ticket: ApprovalTicket? = nil) async throws -> (Data, URLResponse) {
        let prepared = try await prepare(request, mode: mode, ticket: ticket)
        let result = try await transport(prepared.request,
                                         prepared.signed ? PrivateEndpointRedirects.refuse : delegate)
        if prepared.signed, (result.1 as? HTTPURLResponse)?.statusCode == 403,
           Self.code(result.0) == "approval_refused" {
            throw ApprovalError.refused
        }
        // A server cannot raise a prompt by asking: what needs Face ID is our
        // own rule, and those were signed before they left.
        if mode != .never, identity == nil, Self.needsPresence(request), Self.asksForPresence(result) {
            throw ApprovalError.needsPairing
        }
        return result
    }

    /// The request as it should leave: signed when the mode and pairing say so.
    func prepare(_ request: URLRequest, mode: ApprovalSigningMode,
                 ticket: ApprovalTicket? = nil) async throws -> (request: URLRequest, signed: Bool) {
        let unsigned = (request: request, signed: false)
        // A body that says the owner saw or approved something is never sent
        // without the proof, whatever the caller asked for.
        switch Self.carriesApproval(request) ? .always : mode {
        case .never:
            return unsigned
        case .whenRequired:
            guard let identity, Self.needsPresence(request) else { return unsigned }
            let ticket = if let ticket { ticket } else { try await holder.unlock(key: identity.key) }
            return try await signed(request, identity: identity, ticket: ticket)
        case .always:
            guard let identity else { throw ApprovalError.needsPairing }
            guard let ticket else { throw ApprovalError.lapsed }
            let result = try await signed(request, identity: identity, ticket: ticket)
            // It says the owner approved, so it never leaves without the proof.
            guard result.signed else { throw ApprovalChallengeFailure(status: 404) }
            return result
        }
    }

    /// Fetch a one-time nonce and sign. An older Mac without the challenge
    /// route (404 / 405) gets the request unsigned, as before.
    private func signed(_ request: URLRequest, identity: ApprovalIdentity,
                        ticket: ApprovalTicket) async throws -> (request: URLRequest, signed: Bool) {
        guard await stillPaired(), let url = request.url else { throw ApprovalError.cancelled }
        var ask = URLRequest(url: identity.baseURL.appendingPathComponent(ApprovalProof.challengePath))
        ask.httpMethod = "POST"
        ask.timeoutInterval = 15
        ask.setValue(request.value(forHTTPHeaderField: "Authorization"), forHTTPHeaderField: "Authorization")
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await transport(ask, PrivateEndpointRedirects.refuse)
        } catch {
            // No nonce, so the request itself was never sent.
            throw ApprovalChallengeFailure(status: 0)
        }
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        if status == 401 { throw ApprovalError.revoked }
        if status == 404 || status == 405 { return (request, false) }
        if status == 403, Self.code(data) == "approval_key_missing" {
            await holder.markDead(key: identity.key)
            throw ApprovalError.needsPairing
        }
        guard (200..<300).contains(status),
              let challenge = try? JSONDecoder().decode(ApprovalChallenge.self, from: data)
        else { throw ApprovalChallengeFailure(status: status) }
        let bytes = ApprovalProof.signedBytes(
            hubId: identity.hubId, deviceId: identity.deviceId, nonce: challenge.nonce,
            method: request.httpMethod ?? "GET", path: ApprovalProof.wirePath(of: url),
            body: request.httpBody ?? Data())
        let signature = try await holder.sign(bytes, ticket: ticket)
        guard await stillPaired() else { throw ApprovalError.cancelled }
        var out = request
        out.setValue(challenge.nonce, forHTTPHeaderField: ApprovalProof.nonceHeader)
        out.setValue(ApprovalProof.base64URL(signature), forHTTPHeaderField: ApprovalProof.signatureHeader)
        return (out, true)
    }

    /// Only our own rule says so; it names no GET.
    static func needsPresence(_ request: URLRequest) -> Bool {
        guard let url = request.url else { return false }
        return ApprovalProof.requiresPresence(method: request.httpMethod ?? "GET",
                                              path: ApprovalProof.wirePath(of: url),
                                              body: request.httpBody)
    }

    static func asksForPresence(_ result: (Data, URLResponse)) -> Bool {
        guard (result.1 as? HTTPURLResponse)?.statusCode == 428 else { return false }
        return code(result.0) == ApprovalProof.requiredCode
    }

    private static func code(_ body: Data) -> String? {
        struct Refusal: Decodable { let code: String }
        return (try? JSONDecoder().decode(Refusal.self, from: body))?.code
    }

    private static func carriesApproval(_ request: URLRequest) -> Bool {
        let body = request.httpBody.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
        return body?["approved_actions"] != nil || body?["chat_state"] != nil
    }
}

/// The Mac would not hand out a nonce (asleep, revoked pairing, an error).
struct ApprovalChallengeFailure: Error, Equatable { let status: Int }
