// Pairing as a transaction. Re-pairing a phone whose stored hub address is stale
// must never leave it with NO pairing: the new claim is exchanged and checked
// first, and only a success replaces the stored base URL + token and rewrites
// the Capture `pairing.json` marker. A failure changes nothing.

import Foundation

struct HubConfig: Codable, Equatable, Sendable {
    var baseURL: URL       // http://<magicdns> — via tailscale serve, no port
    var token: String      // daemon_token (the pairing secret)
    /// The hub-minted per-pairing device id (non-secret). Nil for a legacy
    /// `#token=` pairing. Kept INSIDE the Keychain item, written in the same
    /// atomic save as the token, so the Keychain is the one source of truth;
    /// `pairing.json` and the UserDefaults copy are caches of it.
    var deviceId: String?
    /// The hub's persisted install id (non-secret): the same on every pairing
    /// with the same Mac, different for every Mac. Nil until the hub returns it
    /// (an older hub never does).
    var hubId: String?
    /// The approval key's opaque Secure Enclave form. Present only when the Mac
    /// confirmed it stored the public half, so nil means "cannot approve".
    var approvalKey: Data?

    init(baseURL: URL, token: String, deviceId: String? = nil, hubId: String? = nil, approvalKey: Data? = nil) {
        self.baseURL = baseURL
        self.token = token
        self.deviceId = deviceId
        self.hubId = hubId
        self.approvalKey = approvalKey
    }

    private enum CodingKeys: String, CodingKey { case baseURL, token, deviceId, hubId, approvalKey }

    /// Pairings saved by older builds hold only `baseURL` and `token`; they must
    /// still decode, and a malformed extra must never cost the owner the pairing.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        baseURL = try c.decode(URL.self, forKey: .baseURL)
        token = try c.decode(String.self, forKey: .token)
        deviceId = (try? c.decodeIfPresent(String.self, forKey: .deviceId)) ?? nil
        hubId = (try? c.decodeIfPresent(String.self, forKey: .hubId)) ?? nil
        approvalKey = (try? c.decodeIfPresent(Data.self, forKey: .approvalKey)) ?? nil
    }

    /// Who this pairing is, for "did the pairing change?": the hub's install id
    /// when known, else the per-pairing device id, else the host. Never a secret.
    var pairingKey: String {
        if let hubId, !hubId.isEmpty { return "hub:\(hubId)" }
        if let deviceId, !deviceId.isEmpty { return "dev:\(deviceId)" }
        return "host:\(HubAddress.displayHost(for: baseURL) ?? baseURL.absoluteString)"
    }

    /// Finish a crashed migration: with a hub id AND a device id, move `dev:<deviceId>`
    /// to `hub:<hubId>` (the hub mints the device id fresh per pairing, so that key is
    /// this pairing's alone). Anything else moves nothing, and a `host:` key never moves
    /// here: it may belong to an earlier pairing with another Mac.
    func migrateDeviceKey(in store: CaptureSyncStore) {
        guard let hubId, !hubId.isEmpty, let deviceId, !deviceId.isEmpty else { return }
        store.migrateTarget(from: "dev:\(deviceId)", to: "hub:\(hubId)")
    }
}

/// Routes used to ask the hub a question about a TOKEN. `/status` is public and
/// ignores the bearer, so it can say whether the hub is up but never whether a
/// token is accepted; this route sits behind the auth middleware.
enum HubRoutes {
    static let reachability = "/status"
    static let tokenProbe = "/api/henry/status"

    /// What a token-probe answer means. Only a 2xx proves the hub took the token;
    /// only 401/403 is the hub refusing it. Anything else (a 404 from some other
    /// web server on that address, a 3xx, a 5xx) proves nothing about the token and
    /// is treated as "not a working hub here": a failure when pairing, and
    /// "unreachable" in the Your Mac row. `/api/henry/status` has existed on every
    /// hub since 2026-05-13, two months before claim pairing, so a 404 can only
    /// mean this address is not a Permagent hub.
    enum TokenVerdict: Equatable { case accepted, rejected, unreachable }
    static func tokenVerdict(statusCode: Int) -> TokenVerdict {
        switch statusCode {
        case 200..<300: return .accepted
        case 401, 403: return .rejected
        default: return .unreachable
        }
    }
}

enum HubPairingError: Error, Sendable {
    case malformedURL
    // Carries the underlying URLSession failure so the UI can name the real
    // cause (DNS vs. connection refused vs. offline vs. TLS) instead of a
    // single catch-all — the difference is exactly what tells us whether a
    // pairing failure is the phone, the tailnet, or the hub.
    case hubUnreachable(detail: String?)
    case claimRejected(statusCode: Int)
    case unexpectedResponse(statusCode: Int?)
    /// The Keychain refused the new pairing. The claim code is already spent.
    case couldNotSave
    /// The link names an approval secret that cannot be read. Nothing was sent.
    case damagedLink
}

/// How a hub address is shown to the owner: the host only, no scheme, port,
/// path, claim code or token.
enum HubAddress {
    /// `http://My-Mac.tail1234.ts.net:3001/ui/#claim=abc` -> `my-mac.tail1234.ts.net`.
    static func displayHost(for url: URL) -> String? {
        guard let host = url.host?.lowercased(), !host.isEmpty else { return nil }
        return host
    }

    /// Same, from free text (a stored string or a pasted link).
    static func displayHost(from text: String) -> String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if let host = URLComponents(string: trimmed)?.host, !host.isEmpty { return host.lowercased() }
        // A bare `host:port` has no scheme, so URLComponents reads the host as the scheme.
        if let host = URLComponents(string: "http://" + trimmed)?.host, !host.isEmpty { return host.lowercased() }
        return nil
    }
}

/// Re-pairing to a DIFFERENT host is a switch, not a repair, so it is confirmed
/// before the single-use claim is spent. Same host (or nothing paired yet, or a
/// link we can't read) needs no prompt.
struct HubSwitch: Equatable {
    let newHost: String
    let currentHost: String

    static func confirmation(currentHost: String?, link: String) -> HubSwitch? {
        guard let current = currentHost.flatMap({ HubAddress.displayHost(from: $0) }),
              let new = HubAddress.displayHost(from: link) else { return nil }
        return new == current ? nil : HubSwitch(newHost: new, currentHost: current)
    }
}

struct PairingClaim: Equatable, Sendable {
    let token: String
    /// The hub-minted per-pairing device id; nil for a legacy `#token=` pairing.
    let deviceId: String?
    /// The hub's install id from the claim response; nil from an older hub.
    var hubId: String? = nil
    /// The new approval key, only when the Mac said it stored it.
    var approvalKey: Data? = nil
}

struct PairedHub: Equatable, Sendable {
    let config: HubConfig
    var deviceId: String? { config.deviceId }
}

struct PairingFlow: Sendable {
    /// `POST /pair/claim`. `secret` is the link's `k`: it proves the approval
    /// key and is never sent, logged or stored.
    var exchangeClaim: @Sendable (_ code: String, _ base: URL, _ secret: Data?) async -> Result<PairingClaim, HubPairingError>
    /// A legacy `#token=` link carries no claim to exchange, so it is proven by
    /// asking the hub about itself with that token before it replaces anything.
    var verifyToken: @Sendable (_ config: HubConfig) async -> Result<Void, HubPairingError>
    /// Replace the stored pairing (Keychain + in-memory client); false if it could not be saved.
    var commit: @Sendable (_ config: HubConfig) async -> Bool
    /// A Face ID check belongs to the pairing it was made for. The holder
    /// itself, so no flow can be built without ending it.
    var approvals: ApprovalHolder
    /// Rewrite the App Group `pairing.json` marker Capture reads, from the
    /// pairing that was just saved to the Keychain.
    var publishBinding: @Sendable (_ config: HubConfig) async -> Void
    /// Ask a hub that accepted this token for its install id
    /// (`GET /api/hub/identity`), when the claim response did not carry one.
    /// Best effort: nil means "could not learn it", never an error.
    var fetchHubId: @Sendable (_ config: HubConfig) async -> String? = { _ in nil }
    /// The pairing the phone holds BEFORE this one (read from the Keychain before the
    /// commit overwrites it), so the old device entry can be revoked afterwards.
    var previousPairing: @Sendable () async -> HubConfig? = { nil }
    /// Ask the hub to revoke the OLD device entry, using the OLD bearer token as
    /// proof of possession. Best effort and silent: it returns nothing and cannot
    /// throw, so it can never break the new pairing.
    var revokeOldDevice: @Sendable (_ request: OldPairingRevocation.Request) async -> Void = { _ in }

    /// The link as the pairing field shows it: without the enrolment secret.
    static func shownLink(_ link: String) -> String {
        guard let hash = link.firstIndex(of: "#") else { return link }
        let kept = link[link.index(after: hash)...].split(separator: "&", omittingEmptySubsequences: false)
            // Damaged or not, it is never left on screen.
            .filter { !$0.hasPrefix("k=") }
        return String(link[...hash]) + kept.joined(separator: "&")
    }

    /// What Connect pairs with: the whole link while the field still shows it.
    static func linkToPair(field: String, whole: String?) -> String {
        func trimmed(_ text: String) -> String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
        guard let whole, trimmed(shownLink(whole)) == trimmed(field) else { return field }
        return whole
    }

    /// 32 bytes, base64url.
    static func enrolmentSecret(_ text: String?) -> Data? {
        guard let text, text.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == "_") })
        else { return nil }
        let standard = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let padded = standard + String(repeating: "=", count: (4 - standard.count % 4) % 4)
        guard let data = Data(base64Encoded: padded), data.count == 32 else { return nil }
        return data
    }

    func run(url: String) async -> Result<PairedHub, HubPairingError> {
        guard let comps = URLComponents(string: url.trimmingCharacters(in: .whitespacesAndNewlines)),
              let scheme = comps.scheme,
              scheme == "http" || scheme == "https",
              let host = comps.host,
              let base = URL(string: comps.port.map { "\(scheme)://\(host):\($0)" } ?? "\(scheme)://\(host)")
        else { return .failure(.malformedURL) }
        func fragmentValue(_ key: String) -> String? {
            comps.fragment?
                .split(separator: "&")
                .first(where: { $0.hasPrefix("\(key)=") })
                .map { String($0.dropFirst(key.count + 1)) }
        }

        // Read before the commit overwrites the Keychain item: the old token is held in
        // memory only until the new pairing is saved, then used once and dropped.
        let previous = await previousPairing()
        var config: HubConfig
        if let code = fragmentValue("claim"), !code.isEmpty {
            let named = fragmentValue("k")
            let secret = Self.enrolmentSecret(named)
            // Said now, while the claim is unspent: never a silent pairing without a key.
            if named != nil, secret == nil { return .failure(.damagedLink) }
            switch await exchangeClaim(code, base, secret) {
            case .success(let claim):
                config = HubConfig(baseURL: base, token: claim.token, deviceId: claim.deviceId, hubId: claim.hubId,
                                   approvalKey: claim.approvalKey)
            case .failure(let error): return .failure(error)
            }
        } else if let legacy = fragmentValue("token"), !legacy.isEmpty {
            config = HubConfig(baseURL: base, token: legacy)
            if case .failure(let error) = await verifyToken(config) { return .failure(error) }
        } else {
            return .failure(.malformedURL)
        }
        // A hub that did not name itself in the claim (or a legacy token link) can
        // still be asked. If it cannot answer the pairing stands without an id.
        if config.hubId == nil { config.hubId = await fetchHubId(config) }
        // Only now, with the new pairing proven, does the old one go.
        // If the save fails the flow stops BEFORE pairing.json is written, so the
        // marker never names a pairing the Keychain does not hold.
        await approvals.invalidate()
        guard await commit(config) else { return .failure(.couldNotSave) }
        await publishBinding(config)
        // Same Mac, new pairing: the phone's OLD device entry is now dead weight on the
        // hub (and a live bearer token). Revoke it with its own token. Only after the new
        // pairing is saved, and a failure changes nothing.
        if let request = OldPairingRevocation.request(old: previous, new: config) {
            await revokeOldDevice(request)
        }
        return .success(PairedHub(config: config))
    }
}

/// Re-pairing with the SAME Mac mints a new device entry and leaves the old one valid.
/// This decides whether the phone should revoke the old one, and how.
///
/// Proof of possession: the request is authenticated with the OLD bearer token, and the
/// hub only lets a device revoke ITSELF (`POST /api/devices/{id}/revoke` answers 403 for
/// any id that is not the caller's own, so nothing here can name another device).
/// Only when both pairings carry the same hub install id (the same Mac), and are
/// genuinely different entries. A different Mac, an unknown id on either side, a legacy
/// pairing with no device id, or the same token all mean: do nothing.
enum OldPairingRevocation {
    struct Request: Equatable, Sendable {
        /// Where to send it: the new address when it is the same host as the old pairing,
        /// otherwise the OLD address (the old token never goes to a host that never issued it).
        let baseURL: URL
        /// The old device entry's id: always the caller's OWN id on the old token.
        let deviceId: String
        /// The old bearer token, used as the credential for this one call.
        let oldToken: String
    }

    static func request(old: HubConfig?, new: HubConfig) -> Request? {
        guard let old,
              let oldHub = old.hubId, !oldHub.isEmpty,
              let newHub = new.hubId, newHub == oldHub,
              let oldDevice = old.deviceId, !oldDevice.isEmpty,
              let newDevice = new.deviceId, newDevice != oldDevice,
              !old.token.isEmpty, old.token != new.token
        else { return nil }
        // The old token is a live credential for the Mac that issued it. Send it to the NEW
        // address only when that is the same host (the address moved, e.g. a port change or
        // the Serve URL). Anywhere else the hub id is just what the new host says about
        // itself, so the token goes only back to the OLD address, which already holds it.
        let sameHost = HubAddress.displayHost(for: old.baseURL) == HubAddress.displayHost(for: new.baseURL)
        return Request(baseURL: sameHost ? new.baseURL : old.baseURL, deviceId: oldDevice, oldToken: old.token)
    }

    /// What the hub's answer means. None of it is shown to the owner.
    enum Outcome: Equatable { case revoked, alreadyGone, failed }
    static func outcome(statusCode: Int) -> Outcome {
        switch statusCode {
        case 200..<300: .revoked
        case 401, 403, 404: .alreadyGone   // the old token is already invalid, or the entry is gone
        default: .failed
        }
    }
}

enum PairingMarker {
    /// Tell the Share Extension which Mac this phone is on, so it can stamp new
    /// captures: the hub's install id (non-secret; NEVER the token) plus the
    /// hub's host as a display label. No known install id means no capture can be
    /// bound to this Mac, so the marker is cleared. Runs off the calling actor:
    /// it is a small file write.
    static func publish(hubId: String?, baseURL: URL, store: CaptureStore?) async {
        await Task.detached(priority: .utility) {
            try? store?.setCurrentHubBinding(hubId, label: CaptureHub.label(for: baseURL))
        }.value
    }

    /// What launch must do to the marker so it agrees with the Keychain (S4: the
    /// Keychain is the one source of truth; the marker is its cache).
    enum Reconcile: Equatable {
        case leave
        case write(hubId: String, label: String?)
        case clear
    }

    /// Pure. A read that FAILED never changes the marker (unreadable is not
    /// "unpaired"); only a definite "no pairing" clears it, and a pairing whose
    /// hub id is not known yet clears it too (nothing can be bound to it).
    static func reconcile(keychain: KeychainLoad, marker: CapturePairingMarker?) -> Reconcile {
        switch keychain {
        case .unreadable:
            return .leave
        case .notFound:
            return marker == nil ? .leave : .clear
        case .found(let config):
            guard let hubId = config.hubId, !hubId.isEmpty else {
                return marker == nil ? .leave : .clear
            }
            let label = CaptureHub.label(for: config.baseURL)
            if let marker, marker.hubBinding == hubId, marker.hubLabel == label { return .leave }
            return .write(hubId: hubId, label: label)
        }
    }

    static func apply(_ action: Reconcile, store: CaptureStore?) {
        switch action {
        case .leave: break
        case .clear: try? store?.setCurrentHubBinding(nil)
        case .write(let hubId, let label): try? store?.setCurrentHubBinding(hubId, label: label)
        }
    }
}

/// Compare-and-swap for "add the hub id to the pairing the phone holds": the id was
/// learned over the network, so by the time it arrives the owner may have re-paired.
/// The update applies only if the Keychain STILL holds exactly the pairing the id
/// was asked for; otherwise it is dropped, never written over the newer pairing.
enum PairingHubIdUpdate {
    /// The pairing to save, or nil when the Keychain no longer holds `expected`.
    static func updated(current: KeychainLoad, expected: HubConfig, hubId: String) -> HubConfig? {
        guard !hubId.isEmpty, case .found(let now) = current, now == expected else { return nil }
        var next = expected
        next.hubId = hubId
        return next
    }
}

/// The outcome of reading the Keychain pairing. `unreadable` (locked, entitlement
/// or I/O trouble) is NOT the same as `notFound`.
enum KeychainLoad: Equatable {
    case found(HubConfig)
    case notFound
    case unreadable
}

/// The agent's names as the paired Mac last gave them, so that a launch shows
/// the right one before the Mac answers. The tab bar is rebuilt when the name
/// changes, and everything unsaved in the tabs goes with it.
///
/// Bound to the pairing it came from: a wrong name is worse than no name, so
/// another Mac never shows it.
struct RememberedAgent: Codable, Equatable, Sendable {
    let name: String
    let displayName: String
    /// What proved the Mac when it gave these names. See `keys(of:)`.
    private let pairingKey: String

    private static let defaultsKey = "agentIdentity.remembered.v1"

    /// The hub's install id, and the device id it minted for this pairing alone.
    /// Either proves the same Mac, and a phone may learn the first one late. A
    /// host name proves nothing: another Mac can take it over.
    private static func keys(of config: HubConfig) -> [String] {
        [("hub:", config.hubId), ("dev:", config.deviceId)].compactMap { prefix, id in
            guard let id, !id.isEmpty else { return nil }
            return prefix + id
        }
    }

    static func save(name: String, displayName: String, from config: HubConfig, in defaults: UserDefaults = .standard) {
        guard let key = keys(of: config).first,
              let data = try? JSONEncoder().encode(
                RememberedAgent(name: name, displayName: displayName, pairingKey: key)) else { return }
        defaults.set(data, forKey: defaultsKey)
    }

    /// Nil, and forgotten, when the names came from another Mac.
    static func load(for config: HubConfig, in defaults: UserDefaults = .standard) -> RememberedAgent? {
        guard let data = defaults.data(forKey: defaultsKey) else { return nil }
        guard let kept = try? JSONDecoder().decode(RememberedAgent.self, from: data),
              keys(of: config).contains(kept.pairingKey) else {
            defaults.removeObject(forKey: defaultsKey)
            return nil
        }
        return kept
    }

    /// A phone without a pairing keeps no name. A Keychain that could not be
    /// read proves nothing and changes nothing.
    static func forgetIfUnpaired(_ keychain: KeychainLoad, in defaults: UserDefaults = .standard) {
        if keychain == .notFound { defaults.removeObject(forKey: defaultsKey) }
    }
}

/// A separate, marker-only library pairing. The optional endpoint keeps Keychain
/// entries written by the original Henry client decodable after an upgrade.
struct LibraryPair: Codable, Equatable {
    let host: String
    let pin: String
    let key: String
    private let endpoint: URL?
    var marker: String = ""

    var markerURL: URL? {
        if let endpoint { return endpoint }
        return URL(string: "https://\(host):8920/henry-media/v1/ready")
    }

    init(code: String) throws {
        guard code.utf8.count <= 4096 else { throw URLError(.badURL) }
        let raw = code.trimmingCharacters(in: .whitespacesAndNewlines)
        if raw.hasPrefix("henry-alert-v1:") {
            let parts = raw.components(separatedBy: ":")
            guard parts.count == 4, parts[2].wholeMatch(of: /[0-9a-f]{64}/) != nil,
                  parts[3].wholeMatch(of: /[0-9a-f]{64}/) != nil else { throw URLError(.badURL) }
            let octets = parts[1].components(separatedBy: ".").compactMap { UInt8($0) }
            guard octets.count == 4, octets.map(String.init).joined(separator: ".") == parts[1],
                  octets[0] == 100, (64...127).contains(octets[1]) else { throw URLError(.badURL) }
            host = parts[1]
            pin = parts[2]
            key = parts[3]
            endpoint = nil
            return
        }
        struct Invite: Decodable {
            let type: String
            let url: String
            let certificateSHA256: String
            let token: String
        }
        let invite = try JSONDecoder().decode(Invite.self, from: Data(raw.utf8))
        guard invite.type == "permagent-library-v1",
              invite.certificateSHA256.wholeMatch(of: /[0-9a-f]{64}/) != nil,
              invite.token.wholeMatch(of: /[a-zA-Z0-9_-]{32,150}/) != nil,
              let parts = URLComponents(string: invite.url), parts.scheme == "https",
              let name = parts.host, !name.isEmpty, parts.user == nil, parts.password == nil,
              parts.query == nil, parts.fragment == nil, (1...65535).contains(parts.port ?? 443),
              let url = parts.url else { throw URLError(.badURL) }
        endpoint = url
        host = name
        pin = invite.certificateSHA256
        key = invite.token
    }
}
