// Pairing as a transaction. Re-pairing a phone whose stored hub address is stale
// must never leave it with NO pairing: the new claim is exchanged and checked
// first, and only a success replaces the stored base URL + token and rewrites
// the Capture `pairing.json` marker. A failure changes nothing.

import Foundation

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

struct PairingClaim: Equatable {
    let token: String
    /// The hub-minted per-pairing device id; nil for a legacy `#token=` pairing.
    let deviceId: String?
}

struct PairedHub: Equatable {
    let config: HubConfig
    let deviceId: String?
}

struct PairingFlow {
    /// `POST /pair/claim`.
    var exchangeClaim: (_ code: String, _ base: URL) async -> Result<PairingClaim, HubSession.PairingError>
    /// A legacy `#token=` link carries no claim to exchange, so it is proven by
    /// asking the hub about itself with that token before it replaces anything.
    var verifyToken: (_ config: HubConfig) async -> Result<Void, HubSession.PairingError>
    /// Replace the stored pairing (Keychain + in-memory client).
    var commit: (_ config: HubConfig) async -> Void
    /// Rewrite the App Group `pairing.json` marker Capture reads.
    var publishBinding: (_ deviceId: String?, _ base: URL) async -> Void

    func run(url: String) async -> Result<PairedHub, HubSession.PairingError> {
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
        await commit(config)
        await publishBinding(deviceId, base)
        return .success(PairedHub(config: config, deviceId: deviceId))
    }
}

extension PairingFlow {
    static let live = PairingFlow(
        exchangeClaim: { code, base in await HubSession.exchangeClaim(code: code, base: base) },
        verifyToken: { config in await HubSession.verifyToken(config) },
        commit: { config in await APIClient.shared.pair(config) },
        publishBinding: { deviceId, base in await HubSession.publishCaptureBinding(deviceId: deviceId, baseURL: base) }
    )
}
