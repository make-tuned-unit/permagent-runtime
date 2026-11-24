// Pairing as a transaction. Re-pairing a phone whose stored hub address is stale
// must never leave it with NO pairing: the new claim is exchanged and checked
// first, and only a success replaces the stored base URL + token and rewrites
// the Capture `pairing.json` marker. A failure changes nothing.

import Foundation

struct HubConfig: Codable, Equatable, Sendable {
    var baseURL: URL       // http://<magicdns> — via tailscale serve, no port
    var token: String      // daemon_token (the pairing secret)
}

/// Routes used to ask the hub a question about a TOKEN. `/status` is public and
/// ignores the bearer, so it can say whether the hub is up but never whether a
/// token is accepted; this route sits behind the auth middleware.
enum HubRoutes {
    static let reachability = "/status"
    static let tokenProbe = "/api/henry/status"

    /// What a token-probe answer means. 401 is the hub refusing the token; any
    /// other answer below 500 means the hub took it (a hub too old to have the
    /// route still proves it is there and spoke).
    enum TokenVerdict: Equatable { case accepted, rejected, unreachable }
    static func tokenVerdict(statusCode: Int) -> TokenVerdict {
        if statusCode == 401 { return .rejected }
        return statusCode < 500 ? .accepted : .unreachable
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
}

/// How a hub address is shown to the owner: the host only, no scheme, port,
/// path, claim code or token.
enum HubAddress {
    /// `http://Jesses-Mac.tail4429f1.ts.net:3001/ui/#claim=abc` -> `jesses-mac.tail4429f1.ts.net`.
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
}

struct PairedHub: Equatable, Sendable {
    let config: HubConfig
    let deviceId: String?
}

struct PairingFlow: Sendable {
    /// `POST /pair/claim`.
    var exchangeClaim: @Sendable (_ code: String, _ base: URL) async -> Result<PairingClaim, HubPairingError>
    /// A legacy `#token=` link carries no claim to exchange, so it is proven by
    /// asking the hub about itself with that token before it replaces anything.
    var verifyToken: @Sendable (_ config: HubConfig) async -> Result<Void, HubPairingError>
    /// Replace the stored pairing (Keychain + in-memory client); false if it could not be saved.
    var commit: @Sendable (_ config: HubConfig) async -> Bool
    /// Rewrite the App Group `pairing.json` marker Capture reads.
    var publishBinding: @Sendable (_ deviceId: String?, _ base: URL) async -> Void

    func run(url: String) async -> Result<PairedHub, HubPairingError> {
        guard let comps = URLComponents(string: url.trimmingCharacters(in: .whitespaces)),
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

        let config: HubConfig
        var deviceId: String?
        if let code = fragmentValue("claim"), !code.isEmpty {
            switch await exchangeClaim(code, base) {
            case .success(let claim):
                config = HubConfig(baseURL: base, token: claim.token)
                deviceId = claim.deviceId
            case .failure(let error): return .failure(error)
            }
        } else if let legacy = fragmentValue("token"), !legacy.isEmpty {
            config = HubConfig(baseURL: base, token: legacy)
            if case .failure(let error) = await verifyToken(config) { return .failure(error) }
        } else {
            return .failure(.malformedURL)
        }
        // Only now, with the new pairing proven, does the old one go.
        // If the save fails the flow stops BEFORE pairing.json is written, so the
        // marker never names a pairing the Keychain does not hold.
        guard await commit(config) else { return .failure(.couldNotSave) }
        await publishBinding(deviceId, base)
        return .success(PairedHub(config: config, deviceId: deviceId))
    }
}

enum PairingMarker {
    /// Tell the Share Extension which pairing this phone is on, so it can stamp
    /// new captures: the hub-minted per-pairing device id (non-secret; NEVER the
    /// token) plus the hub's host as a display label. A legacy `#token=` pairing
    /// has no such id, so the marker is cleared. Runs off the calling actor: it
    /// is a small file write.
    static func publish(deviceId: String?, baseURL: URL, store: CaptureStore?) async {
        await Task.detached(priority: .utility) {
            try? store?.setCurrentHubBinding(deviceId, label: CaptureHub.label(for: baseURL))
        }.value
    }
}
