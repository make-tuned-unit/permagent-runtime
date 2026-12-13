import Foundation

enum DevicePush {
    static let path = "/api/devices/me/push-token"

    enum Environment: String, Codable {
        case sandbox, production

        init?(entitlement: String?) {
            switch entitlement {
            case "development": self = .sandbox
            case "production": self = .production
            default: return nil
            }
        }
    }

    struct Registration: Encodable, Equatable {
        let token: String
        let environment: Environment

        init?(deviceToken: Data, entitlement: String?) {
            guard !deviceToken.isEmpty, let environment = Environment(entitlement: entitlement) else { return nil }
            self.token = deviceToken.map { String(format: "%02x", $0) }.joined()
            self.environment = environment
        }
    }

    /// Consent is attached to the claiming device on this hub. A legacy household
    /// bearer cannot register push, and a new pairing needs its own consent.
    static func preferenceKey(_ config: HubConfig) -> String? {
        guard let id = config.deviceId, !id.isEmpty else { return nil }
        return "conversationNotifications.\(config.baseURL.absoluteString).\(id)"
    }

    static func request(_ config: HubConfig, registration: Registration?) throws -> URLRequest {
        var request = URLRequest(url: config.baseURL.appendingPathComponent(path))
        request.timeoutInterval = 10
        request.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        if let registration {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONEncoder().encode(registration)
        } else {
            request.httpMethod = "DELETE"
        }
        return request
    }
}
