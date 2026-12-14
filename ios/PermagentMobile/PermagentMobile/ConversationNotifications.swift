import Foundation
import SwiftUI
import UserNotifications
import UIKit

extension Notification.Name {
    /// A hint to read the authenticated transcript. An absent session ID refreshes the visible thread.
    static let conversationTranscriptChanged = Notification.Name("permagent.conversationTranscriptChanged")
}

@MainActor
final class ConversationNotifications: ObservableObject {
    static let shared = ConversationNotifications()
    @Published private(set) var enabled = false
    @Published private(set) var asking = false
    @Published private(set) var status: String?
    @Published var openChat = false
    @Published private(set) var requestedSession: String?
    private var alertPending = false
    private var resolvingAlert = false
    private(set) var alertTaps = 0

    private enum Preference: String { case enabled, removing }
    private var config: HubConfig?
    private var network: Task<Void, Never>?
    private var registered: DevicePush.Registration?
    private var revision = 0
    var canEnable: Bool { config.flatMap(DevicePush.preferenceKey) != nil }

    func activate(_ next: HubConfig?) async {
        let old = config
        let changed = old?.deviceId != next?.deviceId || old?.baseURL != next?.baseURL || old?.token != next?.token
        if changed {
            revision += 1
            asking = false
            status = nil
            registered = nil
            requestedSession = nil
            if old != nil { alertPending = false }
            if let old, let key = DevicePush.preferenceKey(old), preference(key) != nil {
                disable(old, key: key)
            }
        }
        config = next
        guard let next, let key = DevicePush.preferenceKey(next) else {
            enabled = false
            status = "Pair with a device claim from your Mac to enable alerts."
            return
        }
        let current = revision
        enabled = preference(key) == .enabled
        if preference(key) == .removing {
            enqueue(next, key: key, registration: nil)
        } else if enabled {
            let settings = await UNUserNotificationCenter.current().notificationSettings()
            guard current == revision, enabled else { return }
            if settings.authorizationStatus == .authorized || settings.authorizationStatus == .provisional {
                UIApplication.shared.registerForRemoteNotifications()
                Task { await resolveAlert(checkDelivered: true) }
            } else {
                disable(next, key: key)
            }
        }
    }

    func setEnabled(_ wantsAlerts: Bool) async {
        guard !asking, let config, let key = DevicePush.preferenceKey(config) else { return }
        revision += 1
        guard wantsAlerts else { disable(config, key: key); return }
        let current = revision
        asking = true
        defer { if current == revision { asking = false } }
        do {
            let granted = try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert])
            guard current == revision else { return }
            guard granted else {
                status = "Allow notifications in iPhone Settings to receive alerts."
                return
            }
            UserDefaults.standard.set(Preference.enabled.rawValue, forKey: key)
            enabled = true
            status = "Connecting alerts to your Mac…"
            UIApplication.shared.registerForRemoteNotifications()
        } catch {
            if current == revision { status = "The iPhone could not enable notifications. Try again." }
        }
    }

    func receivedToken(_ data: Data) {
        guard enabled, let config, let key = DevicePush.preferenceKey(config),
              let registration = DevicePush.Registration(deviceToken: data, entitlement: Bundle.main.object(forInfoDictionaryKey: "PermagentAPNsEnvironment") as? String) else { return }
        if registration != registered { enqueue(config, key: key, registration: registration) }
    }

    func registrationFailed() {
        if enabled { status = "This iPhone could not connect to push notifications. Reopen the app to retry." }
    }

    private func preference(_ key: String) -> Preference? {
        UserDefaults.standard.string(forKey: key).flatMap(Preference.init(rawValue:))
    }

    private func disable(_ config: HubConfig, key: String) {
        enabled = false
        registered = nil
        status = nil
        UserDefaults.standard.set(Preference.removing.rawValue, forKey: key)
        UIApplication.shared.unregisterForRemoteNotifications()
        alertPending = false
        requestedSession = nil
        let center = UNUserNotificationCenter.current()
        Task {
            let delivered = await center.deliveredNotifications()
            center.removeDeliveredNotifications(withIdentifiers: delivered.compactMap {
                $0.request.trigger is UNPushNotificationTrigger ? $0.request.identifier : nil
            })
        }
        enqueue(config, key: key, registration: nil)
    }

    /// Serialize registration, token rotation and removal. Each request keeps the
    /// credential that opted in, even if the app pairs to another hub mid-flight.
    private func enqueue(_ config: HubConfig, key: String, registration: DevicePush.Registration?) {
        let previous = network
        network = Task {
            await previous?.value
            let expected: Preference = registration == nil ? .removing : .enabled
            guard preference(key) == expected else { return }
            do {
                let request = try DevicePush.request(config, registration: registration)
                let (_, response) = try await URLSession.shared.data(for: request, delegate: PrivateEndpointRedirects.refuse)
                guard let http = response as? HTTPURLResponse,
                      (200..<300).contains(http.statusCode) || (registration == nil && http.statusCode == 401)
                else { throw URLError(.badServerResponse) }
                guard preference(key) == expected else { return }
                if registration == nil { UserDefaults.standard.removeObject(forKey: key) }
                if let active = self.config, DevicePush.preferenceKey(active) == key {
                    registered = registration
                    status = nil
                }
            } catch {
                guard let active = self.config, DevicePush.preferenceKey(active) == key, preference(key) == expected else { return }
                status = registration == nil ? "Alerts are off. Removal from your Mac will retry when you reopen the app." : "Your Mac could not register alerts. Reopen the app to retry."
            }
        }
    }

    func receivedHint(open: Bool) {
        if open && (enabled || config == nil) {
            alertPending = true
            alertTaps += 1
            openChat = true
            Task { await resolveAlert() }
        }
        guard enabled else { return }
        NotificationCenter.default.post(name: .conversationTranscriptChanged, object: nil)
    }

    /// A tap that lands while an earlier lookup is in flight must not be
    /// settled by that older answer: the hub may since have alerted a
    /// different conversation. Resolve again until no tap arrived mid-lookup.
    func resolveAlert(checkDelivered: Bool = false) async {
        guard enabled, !resolvingAlert, config != nil else { return }
        resolvingAlert = true
        defer { resolvingAlert = false }
        var check = checkDelivered
        while true {
            let taps = alertTaps
            await resolveAlertOnce(checkDelivered: check, taps: taps)
            check = false
            guard enabled, alertPending, alertTaps != taps else { return }
        }
    }

    private func resolveAlertOnce(checkDelivered: Bool, taps: Int) async {
        guard enabled, let config else { return }
        let current = revision
        let center = UNUserNotificationCenter.current()
        let delivered = checkDelivered ? await center.deliveredNotifications().filter { $0.request.trigger is UNPushNotificationTrigger } : []
        guard current == revision, alertPending || !delivered.isEmpty else { return }
        alertPending = true
        openChat = true
        do {
            struct Alert: Decodable { let session_id: String }
            var request = URLRequest(url: config.baseURL.appendingPathComponent("/api/devices/me/latest-conversation-alert"))
            request.timeoutInterval = 8
            request.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
            let (data, response) = try await URLSession.shared.data(for: request, delegate: PrivateEndpointRedirects.refuse)
            guard current == revision, enabled, alertTaps == taps,
                  let http = response as? HTTPURLResponse else { return }
            if http.statusCode == 200 {
                let id = try JSONDecoder().decode(Alert.self, from: data).session_id
                guard !id.isEmpty, !id.contains("/") else { return }
                requestedSession = id
            } else if http.statusCode != 204 { return }
            alertPending = false
            center.removeDeliveredNotifications(withIdentifiers: delivered.map { $0.request.identifier })
        } catch { /* The visible chat stays in place. Pull to refresh or reopen to retry. */ }
    }

    var savedSelection: String? {
        guard let key = config.flatMap(DevicePush.preferenceKey) else { return nil }
        return UserDefaults.standard.string(forKey: key + ".selectedChat")
    }

    func opened(_ id: String) {
        guard requestedSession == id, let key = config.flatMap(DevicePush.preferenceKey) else { return }
        UserDefaults.standard.set(id, forKey: key + ".selectedChat")
        requestedSession = nil
    }

    func forgetSelection() {
        if let key = config.flatMap(DevicePush.preferenceKey) {
            UserDefaults.standard.removeObject(forKey: key + ".selectedChat")
        }
        requestedSession = nil
    }
}

@MainActor
final class ConversationNotificationDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        ConversationNotifications.shared.receivedToken(deviceToken)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        ConversationNotifications.shared.registrationFailed()
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        if notification.request.identifier == "library-ready" && notification.request.trigger == nil {
            return [.banner, .list]
        }
        guard notification.request.trigger is UNPushNotificationTrigger else { return [] }
        await ConversationNotifications.shared.receivedHint(open: false)
        return []
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
              response.notification.request.trigger is UNPushNotificationTrigger else { return }
        await ConversationNotifications.shared.receivedHint(open: true)
    }
}
