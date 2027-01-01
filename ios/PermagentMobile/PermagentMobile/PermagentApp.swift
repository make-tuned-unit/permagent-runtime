// Permagent for iOS — the pocket client of the hub (MULTI_DEVICE.md).
// v1 = the supervision surfaces: chat with the agent, Decision Inbox, active
// goals, live notifications. One Brain lives on the hub; this device carries
// only its pairing token (Keychain). The embedded Watch app talks through
// this process (HubWatchRelay).

import SwiftUI
import BackgroundTasks

@main
@MainActor
struct PermagentApp: App {
    @UIApplicationDelegateAdaptor(ConversationNotificationDelegate.self) private var notificationDelegate
    @StateObject private var session = HubSession()

    init() {
        #if DEBUG
        // UI-test hook: start from an empty Capture store (the App Group
        // container can outlive an uninstall on the simulator).
        if ProcessInfo.processInfo.arguments.contains("--capture-reset-store") {
            if let store = CaptureStore.appGroup() { _ = store.deleteAll(); try? store.setCurrentHubBinding(nil) }
        }
        if DesignPreview.enabled { return }
        #endif
        // WatchConnectivity may launch the phone app in the background while
        // the screen is locked. Install and activate the delegate before any
        // SwiftUI view task or pairing bootstrap is allowed to run.
        HubWatchRelay.shared.start()
        LibraryAlerts.shared.prepare()
    }

    var body: some Scene {
        // 2026-09-21: Intentionally use the deprecated non-escaping overload:
        // iOS 27 AsyncRenderer can invoke the escaping builder off the main
        // actor and hit an isolation trap; do not modernise this to a trailing
        // closure without re-running the 25-cycle device test.
        WindowGroup(content: {
            RootView(session: session)
        })
        .backgroundTask(.appRefresh(LibraryAlerts.taskID)) {
            await LibraryAlerts.shared.refreshInBackground()
        }
    }
}

private struct RootView: View {
    @ObservedObject var session: HubSession
    @ObservedObject private var route = AppRoute.shared
    @Environment(\.scenePhase) private var scenePhase
    @State private var splashDone = false

    var body: some View {
        ZStack {
            ChatSurface.bg.ignoresSafeArea()
            #if DEBUG
            if ProcessInfo.processInfo.arguments.contains("--motion-probe") {
                MotionProbeView()
            } else if let preview = DesignPreview.screen {
                DesignPreviewRoot(screen: preview)
            } else if session.isPaired {
                MainTabs().environmentObject(session)
                    .transition(.enterScaleFade)
            } else {
                PairingView().environmentObject(session)
                    .safeAreaInset(edge: .bottom, spacing: 0) { UnpairedCapturesEntry() }
                    .transition(.enterScaleFade)
            }
            #else
            if session.isPaired {
                MainTabs().environmentObject(session)
                    .transition(.enterScaleFade)
            } else {
                PairingView().environmentObject(session)
                    .safeAreaInset(edge: .bottom, spacing: 0) { UnpairedCapturesEntry() }
                    .transition(.enterScaleFade)
            }
            #endif
            // Splash sits OVER the real UI rather than gating it, so
            // `bootstrap()` (Keychain read, hub reconnect) runs during the
            // 2.5s instead of after it — the animation costs no launch time.
            if !splashDone && !isDesignPreview {
                SplashView { splashDone = true }
                    .transition(.opacity)
                    .zIndex(1)
            }
        }
        // No `.preferredColorScheme` — the app follows the system
        // appearance, as the desktop app does with its `system` theme
        // preference. Brand tokens are dynamic colors (Theme.swift), so
        // both palettes are already in place. The tab bar (and every
        // stock control) tints to the spark accent.
        .tint(ChatSurface.spark)
        // Pairing <-> the app is a state change, not a hard cut.
        .motion(Motion.enter, value: session.isPaired)
        // A light / dark flip lands on one frame (rule 7).
        .themeInstant()
        .task { if !isDesignPreview { await session.bootstrap() } }
        .task(id: scenePhase == .active && session.isPaired) {
            guard scenePhase == .active, session.isPaired, !isDesignPreview else { return }
            await LibraryAlerts.shared.watchWhileActive()
        }
        // Captures the Share Extension saved while the app was away: send the ones
        // that belong to this Mac. (Held ones wait for the owner.)
        .onChange(of: scenePhase) { _, phase in
            if phase == .active && session.isPaired && !isDesignPreview {
                Task {
                    await ConversationNotifications.shared.activate(await APIClient.shared.currentConfig())
                    await HubSession.reconcileIfHubIdUnknown()
                    await HubWatchRelay.shared.drainPendingFiles()
                }
                CaptureDrain.shared.requestDrain()
                MeetingUploader.shared.requestDrain()
            } else if phase != .active && !isDesignPreview {
                MeetingUploader.shared.hideReview()
            }
        }
        .fullScreenCover(isPresented: $route.showVoice) {
            VoiceView().environmentObject(session)
        }
    }

    private var isDesignPreview: Bool {
        #if DEBUG
        DesignPreview.enabled
        #else
        false
        #endif
    }
}

#if DEBUG
private struct DesignPreviewRoot: View {
    let screen: String
    var body: some View {
        Group {
            switch screen {
            case "voice": VoiceView()
            case "models": NavigationStack { ModelPickerView() }
            case "control": ControlHubView()
            case "home": HomeView(tab: .constant(.home))
            case "repair": PairingView(repairing: true, onCancel: {}, onPaired: {})
            case "captures": NavigationStack { CaptureInboxView() }
            case "captures-unpaired": NavigationStack { CaptureInboxView(localOnly: true) }
            case "capture-states": CaptureStatesDesignPreview()
            case "capture-held": CaptureHeldDesignPreview()
            case "capture-share": CaptureShareDesignPreview(state: DesignPreview.captureState)
            case "approval": ApprovalDesignPreview(status: .ready, actions: 1)
            case "approval-five": ApprovalDesignPreview(status: .ready, actions: 5)
            case "approval-open": ApprovalDesignPreview(status: .ready, actions: 5, open: true)
            case "approval-long": ApprovalDesignPreview(status: .ready, actions: 1, long: true)
            case "approval-long-open": ApprovalDesignPreview(status: .ready, actions: 1, open: true, long: true)
            case "approval-whole": ApprovalDesignPreview(status: .ready, actions: 2, noIds: true)
            case "approval-pair": ApprovalDesignPreview(status: .needsPairing, actions: 1)
            default: ChatView()
            }
        }
        .environmentObject(HubSession())
        .allowsHitTesting(false)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Text("DESIGN PREVIEW · SAMPLE DATA")
                .font(.system(size: 9, weight: .medium))
                .foregroundStyle(Brand.textMuted)
                .padding(4)
                .background(Brand.deepVoid)
                .accessibilityLabel("Design preview, sample data, controls disabled")
        }
    }
}

/// The approval card under a sample reply.
private struct ApprovalDesignPreview: View {
    let status: APIClient.ApprovalStatus
    let actions: Int
    var open = false
    var long = false
    var noIds = false
    private var rows: [BlockedAction] {
        if long {
            let folders = (1...14).map { "reports/2026/month-\($0)" }.joined(separator: " ")
            return [BlockedAction("Run a command: mkdir -p \(folders)\nmv draft\u{200B}.md reports/index.md", id: "a")]
        }
        return sample.prefix(actions).enumerated().map { BlockedAction($1, id: noIds ? nil : "a\($0)") }
    }
    private let sample = [
        "Run a command: git mv notes-old.txt notes.txt",
        "Edit a file: docs/index.md",
        "Run a command: git mv todo-old.txt todo.txt",
        "Schedule a job: tidy the downloads folder every Friday at 5 pm",
        "Delete a file: drafts/unused-outline.md",
    ]
    var body: some View {
        ZStack {
            AppBackdrop()
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    Text("I can rename those two files and update the list that points to them. I haven’t changed anything yet.")
                        .font(.chatProse)
                        .lineSpacing(4)
                        .foregroundStyle(ChatSurface.text)
                    OwnerPresenceCard(agent: "Henry", actions: rows,
                                      status: status, busy: false,
                                      allow: { _, _ in }, pairAgain: {}, startsOpen: open)
                }
                .padding(18)
                .padding(.bottom, 80)
            }
            .defaultScrollAnchor(CommandLine.arguments.contains("--preview-end") ? .bottom : .top)
        }
    }
}

/// The share sheet's SwiftUI view hosted inside the app with fixed state, for
/// screenshots of states that are hard to reach on demand (error, unsupported).
/// This is NOT the extension; it is the same view over a frozen model.
private struct CaptureShareDesignPreview: View {
    let state: String
    var body: some View {
        let draft = CaptureDraft(
            contentKind: .url, originalURL: "https://www.instagram.com/p/C8xAmPlE1d/?igsh=MWx4",
            canonicalURL: "https://www.instagram.com/p/C8xAmPlE1d/", sharedText: nil, sharedTextTruncated: false)
        let model: CaptureShareModel = switch state {
        case "note": .preview(.ready, draft: draft, note: "Research whether we could build this for the Capture project.", intent: .research)
        case "comment": .preview(.ready, draft: draft, note: "Is this worth trying?", intent: .research,
                                 quotedText: "This only works if you set the timer to 40 minutes first.")
        case "error": .preview(.failed(CaptureStoreError.storageFull.message), draft: draft)
        case "unsupported": .preview(.unsupported(CaptureParseFailure.unsupportedLink(scheme: "file").message), draft: nil)
        case "saved": .preview(.saved, draft: draft)
        default: .preview(.ready, draft: draft)
        }
        CaptureShareView(model: model)
    }
}
#endif

@MainActor
final class HubSession: ObservableObject {
    typealias PairingError = HubPairingError

    @Published var isPaired = false
    /// Bumped on every successful pairing, so views showing hub state reload.
    @Published var pairingEpoch = 0
    @Published var unread = 0

    func bootstrap() async {
        // Before anything else: reclaim recordings the last run left behind.
        // An upload that was in flight when the process died goes back in the
        // queue, a recording still marked open is closed, and a clip left in
        // staging is adopted rather than swept. Audio survives an app kill and
        // a device restart because this runs before any code path could look
        // at a half-finished recording and decide it was rubbish.
        RecordingStore.shared.recoverAfterLaunch()

        HubWatchRelay.shared.start()

        await APIClient.shared.loadSavedPairing()
        #if DEBUG
        // Launch-film hook: re-pair an already-paired device to another hub
        // via `devicectl ... --environment-variables`. bootstrap() runs once
        // per launch (.task on the root view), and the hook is DEBUG-only.
        if let pairURL = ProcessInfo.processInfo.environment["PERMAGENT_PAIR_URL"],
           !pairURL.isEmpty {
            // Log host:port only; the URL fragment carries the claim code.
            let comps = URLComponents(string: pairURL)
            let target = (comps?.host ?? "?") + (comps?.port.map { ":\($0)" } ?? "")
            NSLog("permagent-pair: DEBUG re-pair from launch environment → %@", target)
            switch await pair(from: pairURL) {
            case .success:
                // pair(from:) stored the config, resolved the name, set
                // isPaired and started listening: nothing left to resolve.
                MeetingUploader.shared.requestDrain()
                return
            case .failure(let error):
                NSLog("permagent-pair: DEBUG re-pair failed (%@); keeping existing pairing",
                      String(describing: error))
            }
        }
        #endif
        let paired = await APIClient.shared.isPaired
        if paired {
            // Drain on launch, so a meeting recorded with the Mac asleep
            // sends itself the next time the app is opened in range.
            MeetingUploader.shared.requestDrain()
            // Resolve the name BEFORE flipping isPaired. MainTabs' first paint
            // is what the iOS 26 tab bar snapshots; if we show the tabs on the
            // generic fallback and refresh afterwards, the chat tab stays
            // "your agent" even though the chat header updates. With the Mac
            // out of reach it resolves to the name this phone remembers.
            await AgentIdentity.shared.refresh()
        } else {
            RememberedAgent.forgetIfUnpaired(KeychainStore.loadResult())
        }
        await ConversationNotifications.shared.activate(await APIClient.shared.currentConfig())
        isPaired = paired
        // The Keychain pairing is the one source of truth; make the Capture marker
        // agree with it (rewritten only when they differ, never cleared because a
        // Keychain read failed) and learn the hub's install id if this pairing
        // predates it. Off the launch path: it can wait on a short network call.
        Task { await Self.reconcileCaptureMarker() }
        if paired {
            CurrentChatMonitor.shared.start()
            HubWatchRelay.shared.pushStatus()
            await listen()
        } else {
            HubWatchRelay.shared.pushStatus()
        }
    }

    /// Pair from a scanned/pasted URL. Two forms:
    /// - current hub: http://<hub>/ui/#claim=<code>&k=<secret> — a one-time claim code
    ///   (`k` proves the approval key and never leaves the phone)
    ///   exchanged for this device's own bearer token via the public
    ///   `POST /pair/claim` (routes/devices.rs, #628)
    /// - legacy:      http://<hub>:3001/ui/#token=<token> — a raw bearer token
    ///
    /// **Never default the port.** The hub's own pairing URL comes from
    /// `tailscale serve`, which fronts the daemon on the scheme's default port
    /// (80) and carries no explicit port at all — the daemon itself stays bound
    /// to 127.0.0.1:3001 and is NOT reachable on 3001 from the tailnet. Filling
    /// in 3001 when the URL omits a port rewrites a working serve URL into the
    /// one address that is guaranteed to refuse the connection. An absent port
    /// means the scheme default, which is what every other HTTP client does.
    func pair(from url: String, flow: PairingFlow = .live) async -> Result<Void, PairingError> {
        // The flow replaces the stored pairing only after the new one succeeds;
        // on any failure the old pairing (if there is one) is untouched.
        MeetingUploader.shared.pairingWillChange()
        let outcome = await flow.run(url: url)
        MeetingUploader.shared.pairingDidChange()
        switch outcome {
        case .failure(let error): return .failure(error)
        case .success:
            break
        }
        await AgentIdentity.shared.refresh()
        await ConversationNotifications.shared.activate(await APIClient.shared.currentConfig())
        isPaired = true
        pairingEpoch += 1
        CurrentChatMonitor.shared.start()
        HubWatchRelay.shared.pushStatus(durable: true)
        await listen()
        return .success(())
    }

    /// Non-nil when `link` points at a different host than the current pairing:
    /// the UI asks before spending the claim code.
    func switchConfirmation(for link: String) async -> HubSwitch? {
        let current = await APIClient.shared.currentConfig().flatMap { HubAddress.displayHost(for: $0.baseURL) }
        return HubSwitch.confirmation(currentHost: current, link: link)
    }

    /// A legacy `#token=` pairing has no claim to exchange; prove the token by
    /// asking a route that REQUIRES it (`/status` is public and ignores it).
    static func verifyToken(_ config: HubConfig) async -> Result<Void, PairingError> {
        var req = URLRequest(url: config.baseURL.appendingPathComponent(HubRoutes.tokenProbe))
        req.httpMethod = "GET"
        req.timeoutInterval = 15
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        do {
            let (_, response) = try await URLSession.shared.data(for: req)
            guard let http = response as? HTTPURLResponse else { return .failure(.unexpectedResponse(statusCode: nil)) }
            switch HubRoutes.tokenVerdict(statusCode: http.statusCode) {
            case .rejected: return .failure(.claimRejected(statusCode: http.statusCode))
            case .accepted: return .success(())
            case .unreachable: return .failure(.unexpectedResponse(statusCode: http.statusCode))
            }
        } catch {
            return .failure(.hubUnreachable(detail: describeConnectionError(error)))
        }
    }

    /// Tell the Share Extension which Mac this phone is on, from the pairing just
    /// saved to the Keychain: the hub's install id (non-secret; NEVER the token)
    /// plus the hub's host as a display label. Called when the pairing changes
    /// and at launch (reconcile); see `PairingMarker`.
    static func publishCaptureBinding(config: HubConfig,
                                      store: CaptureStore? = CaptureStore.appGroup()) async {
        await PairingMarker.publish(hubId: config.hubId, baseURL: config.baseURL, store: store)
    }

    /// Make `pairing.json` agree with the Keychain (the one source of truth) and
    /// learn the hub's install id for a pairing made before the hub returned one.
    /// Never clears the marker because a Keychain read failed.
    static func reconcileCaptureMarker(store: CaptureStore? = CaptureStore.appGroup()) async {
        // A pairing without an install id asks the hub (one short request). The id
        // arrives later, so the owner may have re-paired in between: it is saved only
        // if the Keychain STILL holds the pairing it was asked for (compare-and-swap
        // inside APIClient), never written over a newer pairing.
        if case .found(let original) = KeychainStore.loadResult(), original.hubId == nil,
           let learned = await fetchHubId(config: original),
           let saved = await APIClient.shared.setHubId(learned, ifPairingIs: original) {
            migrateCaptureTargets(from: original, to: saved, store: store)
        }
        // Idempotent: a crash between saving the hub id and the migration above would
        // strand approvals on the `dev:` key for good, so every reconcile finishes it.
        // Only `dev:` moves here (the hub mints that id fresh per pairing). A `host:` key
        // may belong to an EARLIER pairing with another Mac, so it moves only in the
        // compare-and-swap above, where the token proves it is the same Mac.
        // File reads run off the main thread, before the fresh read below.
        if case .found(let config) = KeychainStore.loadResult(), let store {
            let root = store.root
            await Task.detached(priority: .utility) { config.migrateDeviceKey(in: CaptureSyncStore(root: root)) }.value
        }
        // Decide from a FRESH read, with no suspension point between the read and
        // the write, so a stale snapshot can never rewrite the marker.
        let load = KeychainStore.loadResult()
        if case .found(let config) = load {
            WatchVoiceProvisioner.cachePairedDevice(id: config.deviceId)
        }
        PairingMarker.apply(PairingMarker.reconcile(keychain: load, marker: store?.currentPairing()), store: store)
    }

    /// Learning the hub id changes the pairing KEY (`host:` -> `hub:`) of the same
    /// pairing and token. What was keyed on the old key (the prompt already shown,
    /// the owner's Send approvals) moves to the new key, so an upgrade never asks
    /// twice or loses an approval.
    static func migrateCaptureTargets(from old: HubConfig, to new: HubConfig, store: CaptureStore?) {
        guard let store, old.pairingKey != new.pairingKey else { return }
        CaptureSyncStore(root: store.root).migrateTarget(from: old.pairingKey, to: new.pairingKey)
    }

    /// Foreground: a pairing that still has no hub id (the Mac was not updated yet, or
    /// was unreachable at launch) asks again, so captures saved meanwhile are not left
    /// unbound for days.
    static func reconcileIfHubIdUnknown() async {
        if case .found(let config) = KeychainStore.loadResult(), config.hubId == nil {
            await reconcileCaptureMarker()
        }
    }

    /// `POST /api/devices/{old id}/revoke`, authenticated with the OLD token. Silent: a
    /// 401 means the old token was already invalid, anything else is ignored. It never
    /// throws and never touches the new pairing. The id is always the caller's own, which
    /// is the only thing the hub accepts from a device.
    static func revokeOldDevice(_ request: OldPairingRevocation.Request) async {
        var url = request.baseURL.appendingPathComponent("/api/devices")
        url.appendPathComponent(request.deviceId)
        url.appendPathComponent("revoke")
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.timeoutInterval = 10
        req.setValue("Bearer \(request.oldToken)", forHTTPHeaderField: "Authorization")
        guard let (_, resp) = try? await URLSession.shared.data(for: req),
              let http = resp as? HTTPURLResponse else {
            NSLog("permagent-pair: old device entry: no answer (ignored)")
            return
        }
        NSLog("permagent-pair: old device entry: %@", String(describing: OldPairingRevocation.outcome(statusCode: http.statusCode)))
    }

    /// `GET /api/hub/identity` with the pairing's own bearer: the hub's install id,
    /// or nil if it cannot or will not say (older hub, unreachable, rejected).
    static func fetchHubId(config: HubConfig, timeout: TimeInterval = 8) async -> String? {
        var req = URLRequest(url: config.baseURL.appendingPathComponent("/api/hub/identity"))
        req.httpMethod = "GET"
        req.timeoutInterval = timeout
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        guard let (data, resp) = try? await URLSession.shared.data(for: req),
              let http = resp as? HTTPURLResponse, (200..<300).contains(http.statusCode) else { return nil }
        struct Identity: Decodable { let hub_id: String }
        guard let id = (try? JSONDecoder().decode(Identity.self, from: data))?.hub_id, !id.isEmpty else { return nil }
        return id
    }

    /// Turn a URLSession failure into a short, specific phrase. The URLError
    /// code is what disambiguates the four ways pairing "can't connect": name
    /// resolution, a refused connection, no network at all, or a TLS problem.
    nonisolated static func describeConnectionError(_ error: Error) -> String {
        guard let urlError = error as? URLError else {
            return error.localizedDescription
        }
        switch urlError.code {
        case .cannotFindHost, .dnsLookupFailed:
            return "the hub's name could not be resolved (DNS) — is MagicDNS on for this device?"
        case .cannotConnectToHost:
            return "the connection was refused — the hub is reachable but nothing is answering on that port."
        case .notConnectedToInternet, .networkConnectionLost:
            return "this device has no network connection."
        case .timedOut:
            return "the connection timed out — the hub did not respond."
        case .appTransportSecurityRequiresSecureConnection, .secureConnectionFailed:
            return "the connection was blocked as insecure (TLS)."
        default:
            return "\(urlError.localizedDescription) [URLError \(urlError.errorCode)]"
        }
    }

    /// `POST /pair/claim` `{"code": …}` → `{"token": …, "device": {…}}`.
    /// The code is 128-bit random, single-use, 10-min lived; unknown/expired
    /// codes answer 404. Only `token` is needed here — the device name was
    /// fixed when the hub minted the code.
    
    static func exchangeClaim(code: String, base: URL, secret: Data?) async -> Result<PairingClaim, PairingError> {
        // A fresh key for every pairing. It is kept only if this pairing
        // succeeds and the Mac says it stored the public half; without Face ID
        // or a passcode there is none and pairing goes on as before.
        // Without the link's secret the Mac will not take a key, so none is made.
        let approvalKey = secret == nil ? nil : ApprovalKey.makeNew()
        struct Resp: Decodable {
            struct Device: Decodable { let id: String }
            let token: String
            let device: Device?
            /// The hub's install id (absent from an older hub).
            let hub_id: String?
        }
        var req = URLRequest(url: base.appendingPathComponent("/pair/claim"))
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        guard let body = try? JSONEncoder().encode(
            ApprovalClaimRequest(code: code, publicKey: approvalKey?.publicKey, secret: secret)) else {
            return .failure(.unexpectedResponse(statusCode: nil))
        }
        req.httpBody = body
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await URLSession.shared.data(for: req)
        } catch {
            return .failure(.hubUnreachable(detail: describeConnectionError(error)))
        }
        guard let http = response as? HTTPURLResponse else {
            return .failure(.unexpectedResponse(statusCode: nil))
        }
        if http.statusCode == 404 || http.statusCode == 410 {
            return .failure(.claimRejected(statusCode: http.statusCode))
        }
        guard (200..<300).contains(http.statusCode),
              let decoded = try? JSONDecoder().decode(Resp.self, from: data),
              !decoded.token.isEmpty
        else {
            return .failure(.unexpectedResponse(statusCode: http.statusCode))
        }
        WatchVoiceProvisioner.rememberPairedDevice(claimResponse: data)
        return .success(PairingClaim(token: decoded.token, deviceId: decoded.device?.id,
                                     hubId: decoded.hub_id.flatMap { $0.isEmpty ? nil : $0 },
                                     approvalKey: ApprovalClaimResponse.enrolled(data) ? approvalKey?.stored : nil))
    }

    private var listenTask: Task<Void, Never>?

    private func listen() async {
        // A re-pair starts a fresh stream; the one on the old hub must not keep counting.
        listenTask?.cancel()
        guard let stream = await APIClient.shared.eventStream(types: [
            "decision_created", "decision_resolved", "identity_changed", "session_message_appended",
        ]) else { return }
        listenTask = Task {
            for await update in stream {
                guard !Task.isCancelled else { return }
                switch update {
                case .connected:
                    NotificationCenter.default.post(name: .conversationTranscriptChanged, object: nil)
                    await refreshDecisionCount()
                    await AgentIdentity.shared.refresh()
                case .changed(let frame) where frame.type == "session_message_appended":
                    if let id = frame.payload?.session_id, !id.isEmpty {
                        NotificationCenter.default.post(name: .conversationTranscriptChanged, object: id)
                    }
                case .changed(let frame) where frame.type == "identity_changed":
                    await AgentIdentity.shared.refresh()
                case .changed: await refreshDecisionCount()
                case .disconnected: break
                }
            }
        }
    }

    private func refreshDecisionCount() async {
        struct Summary: Decodable { let total_pending: Int }
        struct Inbox: Decodable { let summary: Summary }
        if let inbox = try? await APIClient.shared.get("/api/decisions", as: Inbox.self), !Task.isCancelled {
            unread = inbox.summary.total_pending
        }
    }
}

extension PairingFlow {
    static var live: PairingFlow { PairingFlow(
        exchangeClaim: { code, base, secret in await HubSession.exchangeClaim(code: code, base: base, secret: secret) },
        verifyToken: { config in await HubSession.verifyToken(config) },
        commit: { config in
            var sameMac = false
            if case .found(let old) = KeychainStore.loadResult() {
                sameMac = old.hubId != nil && old.hubId == config.hubId
            }
            guard await APIClient.shared.pair(config) else { return false }
            if !sameMac { await WatchDraft.leaveMac() }
            return true
        },
        approvals: Approvals.holder,
        publishBinding: { config in await HubSession.publishCaptureBinding(config: config) },
        fetchHubId: { config in await HubSession.fetchHubId(config: config) },
        previousPairing: {
            // Only a pairing that READ cleanly counts; an unreadable Keychain revokes nothing.
            if case .found(let config) = KeychainStore.loadResult() { return config }
            return nil
        },
        // Detached: pairing is already saved and must never wait on (or be held up by) a
        // silent clean-up call that can take 10 s against a stalled hub.
        revokeOldDevice: { request in _ = Task.detached(priority: .utility) { await HubSession.revokeOldDevice(request) } }
    ) }
}

/// The app's top-level surfaces. Hashable tags so any card, row, or agent
/// nudge can LAND somewhere: Home's tiles jump straight to their section
/// instead of being read-only numbers.
enum AppTab: Hashable {
    case home, chat, notes, decisions, goals, control
}

struct MainTabs: View {
    @EnvironmentObject var session: HubSession
    @ObservedObject private var notifications = ConversationNotifications.shared
    // Observe so a later identity_changed (Settings rename) rebuilds the tab
    // bar. Observing alone is not enough on iOS 26: the liquid-glass tab bar
    // snapshots `.tabItem` on first insert, which is why the chat tab used to
    // stay on "your agent" after pairing. We also delay showing MainTabs until
    // refresh() has finished (see HubSession.bootstrap / pair).
    @ObservedObject private var identity = AgentIdentity.shared
    @State private var tab: AppTab = .home
    /// Versioned because v1 used the non-neural spectral print. Every install
    /// gets this setup at most once; an existing learned hub print is detected
    /// and completes without recording again.
    @AppStorage("voiceIdentitySetupCompletedV2") private var voiceSetupCompleted = false
    @State private var showVoiceSetup = false
    /// The one-time "Send N earlier captures to this Mac?" prompt (once per pairing change).
    @ObservedObject private var captureDrain = CaptureDrain.shared
    @State private var showHeldCaptures = false
    var body: some View {
        TabView(selection: $tab) {
            HomeView(tab: $tab).tabItem { Label("Home", systemImage: "circle.hexagongrid.fill") }
                .tag(AppTab.home)
            ChatView().tabItem { Label(identity.displayName, systemImage: "bubble.left.and.bubble.right.fill") }
                .tag(AppTab.chat)
            // "Notes" — the tab owns dictation AND the notes library. The mic
            // icon stays because one tap on this tab still starts a note by
            // voice; browsing is the secondary path inside it.
            DictateView().tabItem { Label("Notes", systemImage: "mic.fill") }
                .tag(AppTab.notes)
            InboxView().tabItem { Label("Decisions", systemImage: "tray.full.fill") }
                .badge(session.unread)
                .tag(AppTab.decisions)
            GoalsView().tabItem { Label("In Flight", systemImage: "bolt.fill") }
                .tag(AppTab.goals)
            ControlHubView().tabItem { Label("Control", systemImage: "slider.horizontal.3") }
                .tag(AppTab.control)
        }
        .id(identity.displayName)
        .liquidGlassTabMinimize()
        .onAppear {
            if !voiceSetupCompleted { showVoiceSetup = true }
            followNotification()
        }
        .onChange(of: notifications.openChat) { _, open in if open { followNotification() } }
        .task(id: session.pairingEpoch) {
            // After a pairing change: learn what is held, ask once, and send what
            // belongs to this Mac.
            await captureDrain.refresh()
            if captureDrain.promptPending { showHeldCaptures = true }
            captureDrain.requestDrain()
        }
        .onChange(of: captureDrain.promptPending) { _, pending in if pending { showHeldCaptures = true } }
        .sheet(isPresented: $showHeldCaptures) { CaptureHeldSheet(drain: captureDrain) }
        .fullScreenCover(isPresented: $showVoiceSetup) {
            VoiceIdentityView(onboarding: true) {
                voiceSetupCompleted = true
                showVoiceSetup = false
            }
        }
    }

    private func followNotification() {
        guard notifications.openChat else { return }
        notifications.openChat = false
        if notifications.enabled { tab = .chat }
    }
}
