// Proof that the owner approved a request, as the Mac checks it.
//
// Pure: Foundation + CryptoKit's hash only (no UIKit, no LocalAuthentication),
// so the host test suites compile it. The contract is Part 2 of
// docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md; the Rust side
// checks the same bytes and the same fixture
// (PermagentMobileTests/Fixtures/approval_proof_vector.json).

import CryptoKit
import Foundation

enum ApprovalProof {
    static let domain = "permagent-approval-v1"
    static let challengePath = "/api/devices/me/approval-challenge"
    static let nonceHeader = "X-Permagent-Approval-Nonce"
    static let signatureHeader = "X-Permagent-Approval-Signature"
    static let requiredCode = "face_id_required"

    /// base64url, no padding.
    static func base64URL(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    /// Lowercase hex SHA-256; an empty body hashes as zero bytes.
    static func bodyHash(_ body: Data) -> String {
        SHA256.hash(data: body).map { String(format: "%02x", $0) }.joined()
    }

    static func signedBytes(hubId: String, deviceId: String, nonce: String,
                            method: String, path: String, body: Data) -> Data {
        Data([domain, hubId, deviceId, nonce, method.uppercased(), path, bodyHash(body)]
            .joined(separator: "\n").utf8)
    }

    /// The path exactly as it goes on the wire: percent-encoded, no query.
    static func wirePath(of url: URL) -> String {
        let path = URLComponents(url: url, resolvingAgainstBaseURL: true)?.percentEncodedPath ?? ""
        return path.isEmpty ? "/" : path
    }

    /// As the Mac reads a slash command: trimmed, the name ending at a space.
    static func isClear(_ text: String) -> Bool {
        text.trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: " ", maxSplits: 1).first == "/clear"
    }

    /// Mirrors "Actions that need it from a device". `path` is the wire path.
    /// Stopping things (a plain reject, pause, kill, turning a worker off)
    /// never does; cancelling a goal for good (`endGoal`) does.
    static func requiresPresence(method: String, path: String, body: Data?) -> Bool {
        let parts = path.split(separator: "/", omittingEmptySubsequences: true).map(String.init)
        // The last segments, so a base URL with a path prefix still matches.
        func ends(_ pattern: [String]) -> Bool {
            guard parts.count >= pattern.count else { return false }
            return zip(parts.suffix(pattern.count), pattern).allSatisfy { $1 == "*" || $0 == $1 }
        }
        func field(_ key: String) -> Any? {
            body.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }?[key]
        }
        switch method.uppercased() {
        case "POST":
            if ends(["api", "decisions", "*", "answer"]) {
                return field("answer") as? String != "reject" || field("endGoal") as? Bool == true
            }
            if ends(["schedule", "*", "run_now"]) || ends(["schedule", "*", "unpause"]) { return true }
            // A device may only write worker switches, so `true` is "turn one on".
            if ends(["config", "upsert"]) {
                guard let value = field("value") as? NSNumber else { return false }
                return CFGetTypeID(value) == CFBooleanGetTypeID() && value.boolValue
            }
            if ends(["sessions", "*", "reply"]) || ends(["sessions", "*", "private-media", "reply"]) {
                // Clearing a chat destroys it, like deleting it.
                let content = (field("user_message") as? [String: Any])?["content"] as? [[String: Any]]
                return content?.contains { isClear($0["text"] as? String ?? "") } == true
            }
            return ends(["config", "model-route"])
        case "DELETE":
            return ends(["api", "sessions", "*"])
        default:
            return false
        }
    }
}

/// `POST /api/devices/me/approval-challenge`.
struct ApprovalChallenge: Decodable, Equatable, Sendable {
    let nonce: String
    let expires_at: String
}

/// Signs with a P-256 key: the Secure Enclave on the phone, software in tests.
protocol ApprovalSigningKey {
    /// 65 bytes, uncompressed x963.
    var publicKeyX963: Data { get }
    /// ECDSA P-256 / SHA-256, 64 bytes `r || s`.
    func rawSignature(for data: Data) throws -> Data
}

/// The `/pair/claim` additions.
struct ApprovalClaimRequest: Encodable {
    static let enrolDomain = "permagent-enrol-v1"

    let code: String
    /// Both left out unless this phone can approve and the link carried a secret.
    let approval_key: String?
    let approval_key_proof: String?

    /// `secret` is the link's `k`. It proves the key and is never sent.
    init(code: String, publicKey: Data?, secret: Data?) {
        self.code = code
        guard let publicKey, let secret else {
            approval_key = nil
            approval_key_proof = nil
            return
        }
        let key = ApprovalProof.base64URL(publicKey)
        approval_key = key
        let mac = HMAC<SHA256>.authenticationCode(
            for: Data("\(Self.enrolDomain)\n\(code)\n\(key)".utf8), using: SymmetricKey(data: secret))
        approval_key_proof = ApprovalProof.base64URL(Data(mac))
    }
}

struct ApprovalClaimResponse: Decodable {
    let approval_key_enrolled: Bool?

    /// Only an explicit yes counts: an older Mac says nothing.
    static func enrolled(_ data: Data) -> Bool {
        (try? JSONDecoder().decode(Self.self, from: data))?.approval_key_enrolled == true
    }
}
