// The Secure Enclave key and the Face ID check behind approvals. App only:
// the Watch app and the Share Extension never compile this file.
//
// The key is made new for each pairing. Only its opaque `dataRepresentation`
// is kept, inside the pairing's own Keychain item (this device only), so a
// failed re-pair keeps the old key and a new pairing replaces both at once.

import CryptoKit
import Foundation
import LocalAuthentication
import Security
import UIKit

extension SecureEnclave.P256.Signing.PrivateKey: ApprovalSigningKey {
    var publicKeyX963: Data { publicKey.x963Representation }
    func rawSignature(for data: Data) throws -> Data {
        try signature(for: data).rawRepresentation
    }
}

/// What this iPhone itself can do, whatever the Mac holds.
struct ApprovalCapability: Equatable {
    let available: Bool
    /// "Face ID" or "Touch ID": the one place every sentence gets it from.
    static let method: String = {
        let context = LAContext()
        _ = context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil)
        return context.biometryType == .touchID ? "Touch ID" : "Face ID"
    }()

    static func current() -> ApprovalCapability {
        let context = LAContext()
        var error: NSError?
        let ok = context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &error)
        return ApprovalCapability(available: SecureEnclave.isAvailable
            && ApprovalKeyRules.isSetUp(canEvaluate: ok, errorCode: error?.code))
    }
}

enum ApprovalKey {
    /// What the prompt says it is for. Set around the tap that is no approval;
    /// it reaches `authenticate` because the holder asks in a `Task` of that tap.
    @TaskLocal static var reason = "Approve work on your Mac."

    /// A fresh key, or nil when this phone cannot approve. Never prompts.
    static func makeNew() -> (stored: Data, publicKey: Data)? {
        guard ApprovalCapability.current().available, let access = ApprovalKeyRules.accessControl(),
              let key = try? SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
        else { return nil }
        return (key.dataRepresentation, key.publicKeyX963)
    }

    /// The one prompt. No passcode fallback: the key does not allow it.
    /// The context is sealed by the holder after its first signature, so if this
    /// access control did not unlock the key, that signature asks instead.
    static func authenticate(_ stored: Data) async throws -> ApprovalGrant {
        guard let access = ApprovalKeyRules.accessControl() else { throw ApprovalError.noBiometrics }
        let session = Session()
        session.context.localizedFallbackTitle = ""
        session.context.localizedReason = reason
        do {
            try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, Error>) in
                session.context.evaluateAccessControl(
                    access, operation: .useKeySign, localizedReason: reason
                ) { ok, error in
                    if ok { done.resume() } else { done.resume(throwing: error ?? LAError(.userCancel)) }
                }
            }
        } catch {
            throw failure(error, otherwise: .cancelled)
        }
        return ApprovalGrant(
            sign: { data in
                do {
                    return try SecureEnclave.P256.Signing.PrivateKey(
                        dataRepresentation: stored, authenticationContext: session.context
                    ).rawSignature(for: data)
                } catch {
                    throw failure(error, otherwise: .needsPairing)
                }
            },
            invalidate: { session.context.invalidate() },
            seal: { ApprovalKeyRules.seal(session.context) })
    }

    private static func failure(_ error: Error, otherwise: ApprovalError) -> ApprovalError {
        let system = error as NSError
        // "Interaction not allowed" is a locked phone, not a broken key.
        if system.domain == NSOSStatusErrorDomain,
           system.code == Int(errSecUserCanceled) || system.code == Int(errSecInteractionNotAllowed) {
            return .cancelled
        }
        return switch (error as? LAError)?.code {
        case .userCancel, .appCancel, .systemCancel: .cancelled
        case .biometryLockout: .locked
        case .biometryNotAvailable, .biometryNotEnrolled, .passcodeNotSet: .noBiometrics
        default: otherwise
        }
    }

    /// `LAContext` is documented as usable across threads; it is not marked so.
    private final class Session: @unchecked Sendable {
        let context = LAContext()
    }
}

enum Approvals {
    static let holder = ApprovalHolder(
        isForeground: { await MainActor.run { UIApplication.shared.applicationState != .background } },
        authenticate: { try await ApprovalKey.authenticate($0) })
}
