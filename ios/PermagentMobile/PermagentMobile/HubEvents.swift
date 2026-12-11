import Foundation

/// Native subscriptions to the daemon event bus. Each connection starts with
/// an authoritative refresh, so a lost socket can recover across replay gaps.
enum HubEvents {
    enum Update: Equatable, Sendable {
        case connected
        case disconnected
        case changed(Frame)
    }

    static func request(baseURL: URL, token: String) -> URLRequest? {
        guard var parts = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else { return nil }
        switch parts.scheme {
        case "https": parts.scheme = "wss"
        case "http": parts.scheme = "ws"
        default: return nil
        }
        parts.path = "/events"
        parts.query = nil
        parts.fragment = nil
        guard let url = parts.url else { return nil }
        var request = URLRequest(url: url)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return request
    }

    struct Frame: Decodable, Equatable, Sendable {
        struct Payload: Decodable, Equatable, Sendable {
            let session_id: String?
            let origin_client: String?
        }
        let type: String
        let replayed: Bool?
        let payload: Payload?

        static func live(_ text: String, decoder: JSONDecoder) -> Frame? {
            guard let frame = try? decoder.decode(Frame.self, from: Data(text.utf8)),
                  frame.replayed != true else { return nil }
            return frame
        }
    }

    static func observe(baseURL: URL, token: String,
                        receive: @Sendable (Update) async -> Void) async {
        guard let request = request(baseURL: baseURL, token: token) else { return }
        let decoder = JSONDecoder()
        var retrySeconds = 1
        while !Task.isCancelled {
            let socket = URLSession.shared.webSocketTask(with: request)
            socket.resume()
            do {
                try await withTaskCancellationHandler {
                    // Completing the handshake also releases the daemon's
                    // 500 ms wait for an optional resume cursor.
                    try await socket.send(.string("{}"))
                    await receive(.connected)
                    while !Task.isCancelled {
                        let message = try await socket.receive()
                        retrySeconds = 1
                        guard case .string(let text) = message,
                              let frame = Frame.live(text, decoder: decoder) else { continue }
                        await receive(.changed(frame))
                    }
                } onCancel: {
                    socket.cancel(with: .goingAway, reason: nil)
                }
            } catch {
                // Transport failures are expected when a phone changes networks.
            }
            socket.cancel(with: .goingAway, reason: nil)
            guard !Task.isCancelled else { return }
            await receive(.disconnected)
            do { try await Task.sleep(for: .seconds(retrySeconds)) }
            catch { return }
            retrySeconds = min(retrySeconds * 2, 30)
        }
    }
}
