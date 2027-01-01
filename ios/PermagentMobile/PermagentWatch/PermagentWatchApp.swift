// Permagent for Apple Watch — two buttons, nothing else.
// Tap Chat or Note and the orb is already listening. The iPhone relays to
// the hub (WatchConnectivity); this process stores no pairing token and
// never talks to the daemon itself.

import SwiftUI
import WatchKit

@MainActor
final class WatchApplicationDelegate: NSObject, WKApplicationDelegate {
    func handle(_ backgroundTasks: Set<WKRefreshBackgroundTask>) {
        // WatchConnectivity wakes the app without presenting a window.
        // Activate the relay and hold connectivity refresh tasks until
        // WCSession finishes draining pending deliveries (bounded by a safety cap).
        WatchRelay.shared.start()
        for task in backgroundTasks {
            if let wcTask = task as? WKWatchConnectivityRefreshBackgroundTask {
                WatchRelay.shared.registerBackgroundTask(wcTask)
            } else {
                task.setTaskCompletedWithSnapshot(false)
            }
        }
    }
}

@main
struct PermagentWatchApp: App {
    @WKApplicationDelegateAdaptor(WatchApplicationDelegate.self) private var appDelegate
    @StateObject private var relay = WatchRelay.shared

    var body: some Scene {
        WindowGroup {
            WatchHomeView()
                .environmentObject(relay)
                .themeInstant()
                .task { relay.start() }
        }
    }
}
