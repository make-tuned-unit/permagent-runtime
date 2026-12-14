import AVFoundation
import BackgroundTasks
import CryptoKit
import Security
import SwiftUI
import UserNotifications

private extension LibraryPair {
    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "ai.permagent.library-alerts",
         kSecAttrAccount as String: "readiness"]
    }

    static func load() -> Self? {
        var read = query
        read[kSecReturnData as String] = true
        var result: CFTypeRef?
        guard SecItemCopyMatching(read as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data else { return nil }
        return try? JSONDecoder().decode(Self.self, from: data)
    }

    func save() throws {
        let values: [String: Any] = [
            kSecValueData as String: try JSONEncoder().encode(self),
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
        var result = SecItemUpdate(Self.query as CFDictionary, values as CFDictionary)
        if result == errSecItemNotFound {
            result = SecItemAdd(Self.query.merging(values) { _, new in new } as CFDictionary, nil)
        }
        guard result == errSecSuccess else { throw URLError(.cannotCreateFile) }
    }

    static func remove() -> Bool {
        let status = SecItemDelete(query as CFDictionary)
        return status == errSecSuccess || status == errSecItemNotFound
    }

    func currentMarker() async throws -> String {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.timeoutIntervalForResource = 12
        guard let url = markerURL, let host = url.host else { throw URLError(.badURL) }
        let tls = LibraryTLS(host: host, port: url.port ?? 443, pin: pin)
        let session = URLSession(configuration: config)
        defer { session.invalidateAndCancel() }

        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        request.setValue("Bearer " + key, forHTTPHeaderField: "Authorization")
        let (bytes, response) = try await session.bytes(for: request, delegate: tls)
        guard let http = response as? HTTPURLResponse, http.statusCode == 200,
              response.url == url, http.mimeType == "application/json" else { throw URLError(.badServerResponse) }
        var data = Data()
        for try await byte in bytes {
            guard data.count < 100 else { throw URLError(.badServerResponse) }
            data.append(byte)
        }
        guard let values = try? JSONDecoder().decode([String: String].self, from: data),
              values.count == 1, let marker = values["marker"],
              marker.wholeMatch(of: /[0-9a-f]{32}/) != nil else { throw URLError(.badServerResponse) }
        return marker
    }
}

private final class LibraryTLS: NSObject, URLSessionTaskDelegate {
    let host: String
    let port: Int
    let pin: String

    init(host: String, port: Int, pin: String) {
        self.port = port
        self.host = host
        self.pin = pin
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        let space = challenge.protectionSpace
        guard space.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              space.host.caseInsensitiveCompare(host) == .orderedSame, space.port == port, let trust = space.serverTrust,
              let leaf = (SecTrustCopyCertificateChain(trust) as? [SecCertificate])?.first,
              SHA256.hash(data: SecCertificateCopyData(leaf) as Data).map({ String(format: "%02x", $0) }).joined() == pin,
              SecTrustSetNetworkFetchAllowed(trust, false) == errSecSuccess,
              SecTrustSetAnchorCertificates(trust, [leaf] as CFArray) == errSecSuccess,
              SecTrustSetAnchorCertificatesOnly(trust, true) == errSecSuccess,
              SecTrustEvaluateWithError(trust, nil) else {
            completionHandler(.cancelAuthenticationChallenge, nil)
            return
        }
        completionHandler(.useCredential, URLCredential(trust: trust))
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest) async -> URLRequest? { nil }
}

@MainActor
final class LibraryAlerts: ObservableObject {
    static let shared = LibraryAlerts()
    static let taskID = "ai.permagent.ios.library-refresh"
    private let center = UNUserNotificationCenter.current()
    @Published private(set) var paired = LibraryPair.load() != nil
    @Published private(set) var busy = false
    @Published var status = ""

    func prepare() {
        if paired { schedule() }
    }

    private func schedule() {
        let request = BGAppRefreshTaskRequest(identifier: Self.taskID)
        request.earliestBeginDate = Date(timeIntervalSinceNow: 15 * 60)
        do { try BGTaskScheduler.shared.submit(request) }
        catch { status = "Background refresh is unavailable. Open Permagent to check." }
    }

    func refreshInBackground() async {
        guard LibraryPair.load() != nil else { return }
        schedule()
        await check()
    }

    func watchWhileActive() async {
        while !Task.isCancelled {
            if paired { await check() }
            do { try await Task.sleep(for: .seconds(60)) } catch { return }
        }
    }

    func connect(_ code: String) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            var pair = try LibraryPair(code: code)
            // Baseline the current state so enrollment never announces an old movie.
            pair.marker = try await pair.currentMarker()
            guard try await center.requestAuthorization(options: [.alert]) else {
                status = "Allow Permagent notifications in Settings, then scan again."
                return
            }
            try pair.save()
            paired = true
            status = "Connected. The next library update will trigger an alert."
            schedule()
        } catch {
            status = "Couldn’t pair. Check the connection to your server and try its current pairing code."
        }
    }

    func check() async {
        guard !busy, var pair = LibraryPair.load() else { return }
        busy = true
        defer { busy = false }
        do {
            let current = try await pair.currentMarker()
            let settings = await center.notificationSettings()
            guard settings.authorizationStatus == .authorized || settings.authorizationStatus == .provisional else {
                status = "Allow notifications for Permagent in Settings."
                return
            }
            try Task.checkCancellation()
            guard current != pair.marker else {
                status = "Connected. No new updates."
                return
            }
            let content = UNMutableNotificationContent()
            content.body = "Ready to watch."
            let request = UNNotificationRequest(identifier: "library-ready", content: content, trigger: nil)
            try await center.add(request)
            pair.marker = current
            try pair.save()
            status = "Ready to watch."
        } catch {
            status = "Couldn’t check the library. Check the connection to your server or pair again."
        }
    }

    func disconnect() {
        guard !busy, LibraryPair.remove() else {
            status = "Couldn’t remove the pairing. Try again."
            return
        }
        paired = false
        BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: Self.taskID)
        center.removePendingNotificationRequests(withIdentifiers: ["library-ready"])
        center.removeDeliveredNotifications(withIdentifiers: ["library-ready"])
        status = ""
    }
}

struct LibraryAlertsView: View {
    @ObservedObject private var alerts = LibraryAlerts.shared
    @State private var scanning = false
    @State private var code = ""

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                Text("Get a “Ready to watch” alert without titles or links. Your iPhone needs a connection to the home server. iOS chooses when to check in the background.")
                    .font(.brandBody)
                if alerts.paired {
                    Button("Check now") { Task { await alerts.check() } }
                        .buttonStyle(.borderedProminent)
                    Button("Disconnect alerts", role: .destructive) { alerts.disconnect() }
                } else if scanning {
                    QRScannerView(onCode: { code in
                        scanning = false
                        Task { await alerts.connect(code) }
                    }, onUnavailable: {
                        scanning = false
                        alerts.status = "Camera unavailable."
                    })
                    .frame(height: 250)
                    .clipShape(RoundedRectangle(cornerRadius: 16))
                    Button("Cancel") { scanning = false }
                } else {
                    Button("Scan library pairing code") {
                        Task {
                            if await AVCaptureDevice.requestAccess(for: .video) {
                                scanning = true
                            } else {
                                alerts.status = "Allow camera access in Settings to scan the pairing code."
                            }
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    SecureField("Library pairing code", text: $code)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    Button("Connect with code") {
                        let invite = code
                        code = ""
                        Task { await alerts.connect(invite) }
                    }
                    .disabled(code.isEmpty)
                }
                if alerts.busy { ProgressView() }
                if !alerts.status.isEmpty {
                    Text(alerts.status).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
            }
            .disabled(alerts.busy)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
        }
        .background { AppBackdrop() }
        .navigationTitle("Library alerts")
        .navigationBarTitleDisplayMode(.inline)
    }
}
