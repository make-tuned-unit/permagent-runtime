// The network half of the drain: POST one capture to the hub the phone is paired
// to. App only (the Share Extension has no network code and no token).

import Foundation

struct LiveCaptureTransport: CaptureTransport {
    func send(_ record: CaptureRecord, to config: HubConfig) async -> CaptureSendResult {
        guard let body = try? CaptureStore.encoder.encode(record) else {
            return .rejected(reason: "This capture could not be read.")
        }
        var req = URLRequest(url: config.baseURL.appendingPathComponent("/api/captures"))
        req.httpMethod = "POST"
        req.timeoutInterval = 20
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        req.httpBody = body
        let data: Data
        let response: URLResponse
        do { (data, response) = try await URLSession.shared.data(for: req) }
        catch { return .retry(reason: HubSession.describeConnectionError(error)) }
        guard let http = response as? HTTPURLResponse else { return .retry(reason: "No answer from your Mac.") }
        return CaptureSendPolicy.result(statusCode: http.statusCode, body: data)
    }
}

extension CaptureDrain {
    /// The app's one drain.
    static let shared = CaptureDrain(transport: LiveCaptureTransport(),
                                     pairing: { KeychainStore.loadResult() })
}
