import Foundation

enum PrivateMediaChat {
    static func confirmed(by response: HTTPURLResponse) -> Bool {
        response.value(forHTTPHeaderField: "X-Permagent-Private-Media") == "1"
    }

    static func isCommand(_ text: String) -> Bool {
        text.split(whereSeparator: { $0.isWhitespace }).first?.lowercased() == "/media"
    }

    static func key(hub: URL, session: String) -> String {
        "privateMediaChat.\(hub.absoluteString).\(session)"
    }

    static func replyPath(session: String, isPrivate: Bool) -> String {
        "/sessions/\(session)/" + (isPrivate ? "private-media/reply" : "reply")
    }
}

/// A 30x from a private destination must not forward the message or its body to a new URL.
final class PrivateEndpointRedirects: NSObject, URLSessionTaskDelegate {
    static let refuse = PrivateEndpointRedirects()

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
