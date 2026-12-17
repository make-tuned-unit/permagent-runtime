// v1 surfaces — supervision from anywhere. Each view is a thin renderer over
// the hub's existing API; no device-local state beyond the pairing token.

import SwiftUI
import AVFoundation

// ── Pairing ──────────────────────────────────────────────────────────────────

struct PairingView: View {
    private enum CameraState {
        case idle, checking, ready, denied, unavailable
    }

    @EnvironmentObject var session: HubSession
    /// Opened from Control on an already-paired phone: the current pairing
    /// stays until the new one connects, and the screen can be dismissed.
    private let repairing: Bool
    private let onCancel: (() -> Void)?
    private let onPaired: (() -> Void)?
    @State private var url = ""
    @State private var errorMessage: String?
    @State private var cameraState: CameraState = .idle
    @State private var scanRequested = false
    @State private var scannerID = UUID()
    @State private var isPairing = false
    /// A link to a different host, waiting for the owner's yes.
    @State private var pendingSwitch: (link: String, change: HubSwitch)?
    /// Bumped by a failed pairing attempt only (never a keystroke) — drives the shake.
    @State private var shakeCount = 0

    init(repairing: Bool = false, onCancel: (() -> Void)? = nil, onPaired: (() -> Void)? = nil) {
        self.repairing = repairing
        self.onCancel = onCancel
        self.onPaired = onPaired
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 20) {
            Spacer(minLength: repairing ? 12 : 28)
            // The wordmark: Manrope ExtraBold with wide tracking over the
            // ribbon — the marketing site's mark, not a terminal readout.
            Text("PERMAGENT")
                .font(.manrope(22, weight: .heavy))
                .tracking(3)
                .foregroundStyle(Brand.ribbon)
            Text(repairing ? "Pair with your Mac again" : "Pair with your Mac")
                .font(.chatGreeting)
                .foregroundStyle(ChatSurface.text.opacity(0.9))
                .multilineTextAlignment(.center)
            VStack(spacing: 6) {
                Text("In Permagent on your Mac, open Settings → Devices → Pair a device, then copy the pairing link.")
                    .foregroundStyle(ChatSurface.muted)
                if repairing {
                    Text("Your current pairing stays in place until the new one connects.")
                        .foregroundStyle(ChatSurface.dim)
                }
            }
            .font(.brandCaption)
            .multilineTextAlignment(.center)
            .padding(.horizontal, 32)

            // The field, its error text and the button shake together on a
            // failed attempt (rule 3); the red text is the non-motion signal.
            VStack(spacing: 20) {
                RaisedCard {
                    TextField("Paste pairing link", text: $url)
                        .accessibilityLabel("Pairing link")
                        .keyboardType(.URL)
                        .submitLabel(.go)
                        .onSubmit { if !url.isEmpty { Task { await pair(using: url) } } }
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .font(.jetbrainsMono(13))
                        .foregroundStyle(ChatSurface.text)
                        .tint(ChatSurface.spark)
                }
                .padding(.horizontal, 24)
                if let errorMessage {
                    Text(errorMessage)
                        .font(.caption)
                        .foregroundStyle(Brand.danger)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 32)
                        .transition(.enterScaleFade)
                }
                SparkCTA(
                    title: isPairing ? "Connecting…" : "Connect to Mac",
                    enabled: !(isPairing || url.trimmingCharacters(in: .whitespaces).isEmpty)
                ) {
                    Task { await pair(using: url) }
                }
                .padding(.horizontal, 24)
            }
            .shake(trigger: shakeCount)
            cameraContent
            DisclosureGroup("Network setup") {
                Text("Connect this iPhone to the same tailnet as your Mac. In Settings → Devices on the Mac, enable Tailscale Serve.")
                    .font(.brandCaption)
                    .foregroundStyle(ChatSurface.muted)
                    .padding(.top, 6)
            }
            .padding(.horizontal, 32)
            .font(.brandCaption)
            .tint(ChatSurface.muted)
            Spacer(minLength: 28)
            }
            .frame(maxWidth: .infinity)
            .motion(Motion.enter, value: errorMessage)
            .motion(Motion.enter, value: cameraState)
        }
        .background(ChatSurface.bg.ignoresSafeArea())
        .overlay(alignment: .topTrailing) {
            if let onCancel {
                Button(action: onCancel) {
                    Image(systemName: "xmark")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(ChatSurface.muted)
                        .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                        .background(ChatSurface.control, in: Circle())
                }
                .buttonStyle(.pressable)
                .accessibilityLabel("Cancel")
                .padding(.trailing, 12)
                .padding(.top, 8)
            }
        }
        .task { if AVCaptureDevice.default(for: .video) == nil { cameraState = .unavailable } }
        .alert(
            "Pair with \(pendingSwitch?.change.newHost ?? "this Mac") instead of \(pendingSwitch?.change.currentHost ?? "your current Mac")?",
            isPresented: Binding(get: { pendingSwitch != nil }, set: { if !$0 { pendingSwitch = nil } })
        ) {
            Button("Pair") {
                if let link = pendingSwitch?.link {
                    pendingSwitch = nil
                    Task { await pair(using: link, confirmed: true) }
                }
            }
            Button("Cancel", role: .cancel) { pendingSwitch = nil; scannerID = UUID() }
        } message: {
            Text("This phone will stop talking to \(pendingSwitch?.change.currentHost ?? "your current Mac") once the new pairing connects.")
        }
    }

    @ViewBuilder
    private var cameraContent: some View {
        switch cameraState {
        case .idle:
            Button {
                scanRequested = true
                cameraState = .checking
                Task { await prepareCamera() }
            } label: {
                Label("Scan QR code", systemImage: "qrcode.viewfinder")
            }
            .buttonStyle(.bordered)
        case .checking:
            ProgressView("Checking camera access…")
                .foregroundStyle(ChatSurface.muted)
                .tint(ChatSurface.spark)
                .frame(height: 210)
                .transition(.enterScaleFade)
        case .ready:
            Group {
            ZStack(alignment: .bottom) {
                QRScannerView(
                    onCode: { code in
                        url = code
                        Task { await pair(using: code) }
                    },
                    onUnavailable: { cameraState = .unavailable }
                )
                .id(scannerID)
                .frame(height: 230)
                .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .stroke(ChatSurface.spark, lineWidth: 2)
                    .frame(width: 170, height: 170)
                    .padding(.bottom, 30)
                Text(isPairing ? "Pairing…" : "Point the camera at the QR code")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 7)
                    .background(.black.opacity(0.7))
                    .clipShape(Capsule())
                    .padding(.bottom, 8)
            }
            .padding(.horizontal, 24)
            if errorMessage != nil {
                Button("Scan another code") {
                    errorMessage = nil
                    scannerID = UUID()
                }
                .font(.caption.weight(.semibold))
                .foregroundStyle(ChatSurface.spark)
            }
            }
            .transition(.enterScaleFade)
        case .denied:
            cameraNotice(
                icon: "camera.fill",
                text: "Camera access is off. Open iOS Settings → Permagent → Camera and enable it, or paste the pairing link above."
            )
        case .unavailable:
            if scanRequested {
                cameraNotice(icon: "camera.slash.fill", text: "Camera unavailable. Paste the pairing link above.")
            }
        }
    }

    private func cameraNotice(icon: String, text: String) -> some View {
        RaisedCard {
            VStack(spacing: 10) {
                Image(systemName: icon).font(.title2).foregroundStyle(ChatSurface.muted)
                Text(text)
                    .font(.caption)
                    .foregroundStyle(ChatSurface.muted)
                    .multilineTextAlignment(.center)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
        }
        .padding(.horizontal, 24)
        .transition(.enterScaleFade)
    }

    private func prepareCamera() async {
        guard AVCaptureDevice.default(for: .video) != nil else {
            cameraState = .unavailable
            return
        }
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            cameraState = .ready
        case .notDetermined:
            cameraState = await AVCaptureDevice.requestAccess(for: .video) ? .ready : .denied
        case .denied, .restricted:
            cameraState = .denied
        @unknown default:
            cameraState = .unavailable
        }
    }

    private func pair(using value: String, confirmed: Bool = false) async {
        guard !isPairing, pendingSwitch == nil else { return }
        if !confirmed, let change = await session.switchConfirmation(for: value) {
            pendingSwitch = (value, change)
            return
        }
        isPairing = true
        errorMessage = nil
        let result = await session.pair(from: value)
        isPairing = false
        if case .success = result {
            onPaired?()
            return
        }
        guard case .failure(let error) = result else { return }
        shakeCount += 1
        switch error {
        case .malformedURL:
            errorMessage = "That isn’t a valid pairing URL. On your Mac, open Permagent → Settings → Devices → Pair a device and scan or copy a fresh link containing #claim= or #token=."
        case .hubUnreachable(let detail):
            if let detail {
                errorMessage = "Couldn’t reach the hub — \(detail)"
            } else {
                errorMessage = "Couldn’t reach the hub. Check that Tailscale Serve is enabled in Settings → Devices on your Mac, that this iPhone is connected to the same tailnet, and that the link names the Mac running Permagent."
            }
        case .couldNotSave:
            errorMessage = "This phone couldn’t save the new pairing, so nothing changed. That link is now used up: create a new one on your Mac (Permagent → Settings → Devices → Pair a device) and try again."
        case .claimRejected(let statusCode):
            errorMessage = "The hub rejected this pairing code (HTTP \(statusCode)). It may be expired, already used, or unknown. Create a fresh link in Permagent → Settings → Devices → Pair a device and scan it."
        case .unexpectedResponse(let statusCode):
            if let statusCode {
                errorMessage = "The hub returned an unexpected or unreadable response (HTTP \(statusCode)). Check that the daemon is healthy, then create a fresh pairing link and try again."
            } else {
                errorMessage = "The hub returned an unreadable response. Check that the address points to the Permagent daemon, then try again."
            }
        }
    }
}

final class CameraPreviewView: UIView {
    override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
    var previewLayer: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
}

struct QRScannerView: UIViewRepresentable {
    let onCode: (String) -> Void
    let onUnavailable: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onCode: onCode)
    }

    func makeUIView(context: Context) -> CameraPreviewView {
        let view = CameraPreviewView()
        view.backgroundColor = .black
        guard let camera = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: camera),
              context.coordinator.session.canAddInput(input)
        else {
            onUnavailable()
            return view
        }

        let output = AVCaptureMetadataOutput()
        guard context.coordinator.session.canAddOutput(output) else {
            onUnavailable()
            return view
        }
        context.coordinator.session.addInput(input)
        context.coordinator.session.addOutput(output)
        output.setMetadataObjectsDelegate(context.coordinator, queue: .main)
        output.metadataObjectTypes = [.qr]
        view.previewLayer.session = context.coordinator.session
        view.previewLayer.videoGravity = .resizeAspectFill
        context.coordinator.start()
        return view
    }

    func updateUIView(_ uiView: CameraPreviewView, context: Context) {}

    static func dismantleUIView(_ uiView: CameraPreviewView, coordinator: Coordinator) {
        coordinator.stop()
    }

    final class Coordinator: NSObject, AVCaptureMetadataOutputObjectsDelegate, @unchecked Sendable {
        let session = AVCaptureSession()
        private let queue = DispatchQueue(label: "ai.permagent.qr-scanner")
        private let onCode: (String) -> Void
        private var hasScanned = false

        init(onCode: @escaping (String) -> Void) {
            self.onCode = onCode
        }

        func start() {
            queue.async { [session] in session.startRunning() }
        }

        func stop() {
            queue.async { [session] in
                if session.isRunning { session.stopRunning() }
            }
        }

        func metadataOutput(
            _ output: AVCaptureMetadataOutput,
            didOutput metadataObjects: [AVMetadataObject],
            from connection: AVCaptureConnection
        ) {
            guard !hasScanned,
                  let qr = metadataObjects.first as? AVMetadataMachineReadableCodeObject,
                  qr.type == .qr,
                  let value = qr.stringValue
            else { return }
            hasScanned = true
            stop()
            onCode(value)
        }
    }
}

// ── Decisions (the phone's killer surface — approve/reject from anywhere) ─────

// Mirrors the daemon's OpenDecisionItem (a flattened Decision + goal_title).
// Fields are snake_case (Decision has no camelCase rename); the wrapper is
// { items, summary }. The old scaffold decoded { decisions:[{title}] }, which
// never matched — so this fixes a latent "inbox always empty" bug too.
struct OpenDecision: Decodable, Identifiable {
    let id: String
    let kind: String
    let headline: String?
    let detail: String?
    let goal_title: String?

    /// choice / input decisions need a picker or free text — not a binary
    /// approve/reject. Those are answered on the desktop for now.
    var isBinary: Bool { kind != "choice" && kind != "input" }
}

struct InboxView: View {
    @ObservedObject private var identity = AgentIdentity.shared
    @State private var items: [OpenDecision] = []
    @State private var busy: Set<String> = []
    @State private var errorText: String?
    @State private var resolvedCount = 0
    /// Per-card shake counters, bumped only when that card's answer fails.
    @State private var shakes: [String: Int] = [:]

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 14) {
                    if let errorText {
                        Text(errorText).font(.brandCaption).foregroundStyle(Brand.danger)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .transition(.enterScaleFade)
                    }
                    if items.isEmpty {
                        SparkEmptyState(
                            line: "Nothing needs you right now.",
                            caption: "\(identity.nameCapitalized) surfaces risk gates, reviews, and unblock requests here — approve or send back with a tap."
                        )
                        .padding(.top, 110)
                        .transition(.enterScaleFade)
                    }
                    ForEach(items) { d in
                        RaisedCard {
                            VStack(alignment: .leading, spacing: 8) {
                                Text(d.kind.replacingOccurrences(of: "_", with: " ").uppercased())
                                    .font(.brandLabel).tracking(0.88)
                                    .foregroundStyle(ChatSurface.spark)
                                Text(d.headline ?? "Decision")
                                    .font(.brandHeadline)
                                    .foregroundStyle(ChatSurface.text)
                                if let detail = d.detail, !detail.isEmpty {
                                    Text(detail).font(.brandCaption).foregroundStyle(ChatSurface.muted).lineLimit(4)
                                }
                                if let goal = d.goal_title, !goal.isEmpty {
                                    Text("Goal: \(goal)")
                                        .font(.brandLabel)
                                        .foregroundStyle(ChatSurface.dim)
                                }
                                actions(for: d)
                            }
                        }
                        .shake(trigger: shakes[d.id] ?? 0)
                        .transition(.enterScaleFade)
                    }
                }
                .padding()
                .motion(Motion.enter, value: errorText)
            }
            .background(ChatSurface.bg.ignoresSafeArea())
            .toolbar(.hidden, for: .navigationBar)
            .safeAreaInset(edge: .top, spacing: 0) { pageHeader }
            .refreshable { await load() }
            .task { await load() }
            // Tactile: a success tap when you clear a decision.
            .sensoryFeedback(.success, trigger: resolvedCount)
        }
    }

    /// In-page title — the tab hides the system bar in favor of this.
    private var pageHeader: some View {
        HStack {
            Text("Decisions")
                .font(.brandTitle)
                .foregroundStyle(ChatSurface.text)
            Spacer()
        }
        .padding(.horizontal, DesignPolicy.pageHeaderHorizontalPadding)
        .padding(.top, DesignPolicy.pageHeaderTopPadding)
        .padding(.bottom, DesignPolicy.pageHeaderBottomPadding)
        .background(ChatSurface.bg)
    }

    @ViewBuilder
    private func actions(for d: OpenDecision) -> some View {
        if d.isBinary {
            HStack(spacing: 10) {
                answerButton(d, verb: "reject", label: "Send back", tint: ChatSurface.text, fill: ChatSurface.control)
                answerButton(d, verb: "approve", label: "Approve", tint: ChatSurface.onSpark, fill: ChatSurface.spark)
            }
            .padding(.top, 2)
        } else {
            Text("Open on your desktop to answer this one.")
                .font(.caption2).foregroundStyle(ChatSurface.dim).padding(.top, 2)
        }
    }

    private func answerButton(_ d: OpenDecision, verb: String, label: String, tint: Color, fill: Color) -> some View {
        Button {
            answer(d.id, verb)
        } label: {
            Text(busy.contains(d.id) ? "…" : label)
                .font(.caption.weight(.semibold))
                .frame(maxWidth: .infinity)
                .padding(.vertical, 9)
                .background(fill)
                .foregroundStyle(tint)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .buttonStyle(.pressable)
        .disabled(busy.contains(d.id))
    }

    private func answer(_ id: String, _ verb: String) {
        guard !busy.contains(id) else { return }
        busy.insert(id)
        errorText = nil
        Task {
            struct Body: Encodable { let answer: String }
            struct Resp: Decodable { let effect: String? }
            do {
                _ = try await APIClient.shared.post("/api/decisions/\(id)/answer", body: Body(answer: verb), as: Resp.self)
                resolvedCount += 1
                Motion.animate(Motion.expand) { items.removeAll { $0.id == id } }
            } catch {
                shakes[id, default: 0] += 1
                errorText = "Couldn't submit that — check the hub, or answer on the desktop."
            }
            busy.remove(id)
        }
    }

    func load() async {
        struct Resp: Decodable { let items: [OpenDecision] }
        if let resp = try? await APIClient.shared.get("/api/decisions", as: Resp.self) {
            Motion.animate(Motion.expand) { items = resp.items }
        }
    }
}

/// Compact approve/reject while chatting or talking — same API as the Decisions tab.
struct ChatDecisionStrip: View {
    var tick: Int = 0
    @State private var items: [OpenDecision] = []
    @State private var busy: Set<String> = []

    var body: some View {
        Group {
            if !items.isEmpty {
                VStack(spacing: 8) {
                    ForEach(Array(items.prefix(3))) { d in
                    VStack(alignment: .leading, spacing: 8) {
                        Text(d.headline ?? "Decision")
                            .font(.brandCaption)
                            .foregroundStyle(ChatSurface.text)
                        if d.isBinary {
                            HStack(spacing: 8) {
                                Button {
                                    answer(d.id, "reject")
                                } label: {
                                    Text(busy.contains(d.id) ? "…" : "Reject")
                                        .font(.caption.weight(.semibold))
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 8)
                                        .background(ChatSurface.control)
                                        .foregroundStyle(ChatSurface.text)
                                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                                }
                                .disabled(busy.contains(d.id))
                                Button {
                                    answer(d.id, "approve")
                                } label: {
                                    Text(busy.contains(d.id) ? "…" : "Approve")
                                        .font(.caption.weight(.semibold))
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 8)
                                        .background(ChatSurface.spark)
                                        .foregroundStyle(ChatSurface.onSpark)
                                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                                }
                                .disabled(busy.contains(d.id))
                            }
                        }
                    }
                    .padding(12)
                    .background(ChatSurface.raised)
                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .strokeBorder(ChatSurface.border, lineWidth: 1)
                    )
                    .transition(.enterScaleFade)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 4)
            }
        }
        .motion(Motion.expand, value: items.map(\.id))
        .task {
            await load()
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 4_000_000_000)
                await load()
            }
        }
        .onChange(of: tick) { _, _ in
            Task { await load() }
        }
    }

    private func answer(_ id: String, _ verb: String) {
        guard !busy.contains(id) else { return }
        busy.insert(id)
        Task {
            struct Body: Encodable { let answer: String }
            struct Resp: Decodable { let effect: String? }
            _ = try? await APIClient.shared.post("/api/decisions/\(id)/answer", body: Body(answer: verb), as: Resp.self)
            await load()
            busy.remove(id)
        }
    }

    private func load() async {
        struct Resp: Decodable { let items: [OpenDecision] }
        if let resp = try? await APIClient.shared.get("/api/decisions", as: Resp.self) {
            items = resp.items.filter { $0.isBinary }
        }
    }
}

// ── Goals ────────────────────────────────────────────────────────────────────

struct ActiveGoal: Decodable, Identifiable {
    let id: String
    let title: String
    let state: String
}

struct GoalsView: View {
    @State private var goals: [ActiveGoal] = []
    @State private var loading = true
    @State private var loadFailed = false
    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 14) {
                    if loading && goals.isEmpty {
                        ProgressView("Loading active goals…")
                            .font(.brandCaption)
                            .tint(ChatSurface.spark)
                            .padding(.top, 110)
                            .frame(maxWidth: .infinity)
                    } else if loadFailed && goals.isEmpty {
                        Button {
                            Task { await load() }
                        } label: {
                            SparkEmptyState(
                                line: "Couldn't load active goals.",
                                caption: "Check the connection to your hub, then tap to try again."
                            )
                            .padding(.top, 110)
                        }
                        .buttonStyle(.pressable)
                        .accessibilityLabel("Couldn't load active goals. Try again.")
                    } else if goals.isEmpty {
                        SparkEmptyState(
                            line: "Nothing active.",
                            caption: "Goals marked Ready or In Progress appear here."
                        )
                        .padding(.top, 110)
                        .transition(.enterScaleFade)
                    }
                    ForEach(goals) { g in
                        RaisedCard {
                            HStack(spacing: 10) {
                                Circle()
                                    .fill(g.state == "in_progress" ? ChatSurface.spark : ChatSurface.dim)
                                    .frame(width: 7, height: 7)
                                Text(g.title).font(.brandHeading).foregroundStyle(ChatSurface.text)
                                Spacer()
                                Text(g.state.replacingOccurrences(of: "_", with: " ").uppercased())
                                    .font(.brandLabel).tracking(0.88)
                                    .foregroundStyle(ChatSurface.dim)
                            }
                        }
                        .transition(.enterScaleFade)
                    }
                }
                .padding()
                .motion(Motion.expand, value: goals.map(\.id))
            }
            .background(ChatSurface.bg.ignoresSafeArea())
            .toolbar(.hidden, for: .navigationBar)
            .safeAreaInset(edge: .top, spacing: 0) { pageHeader }
            .refreshable { await load() }
            .task { await load() }
        }
    }

    /// In-page title — the tab hides the system bar in favor of this.
    private var pageHeader: some View {
        HStack {
            Text("In Flight")
                .font(.brandTitle)
                .foregroundStyle(ChatSurface.text)
            Spacer()
        }
        .padding(.horizontal, 18)
        .padding(.top, 6)
        .padding(.bottom, 8)
        .background(ChatSurface.bg)
    }

    func load() async {
        struct Resp: Decodable { let goals: [ActiveGoal] }
        loading = true
        loadFailed = false
        defer { loading = false }
        do {
            let resp = try await APIClient.shared.get("/api/goals/active", as: Resp.self)
            goals = resp.goals
        } catch {
            loadFailed = true
        }
    }
}

// ── Chat (real: send to the hub's /reply, stream Henry's answer) ─────────────

// ChatBubble and the stream/transcript logic live in ChatStream.swift —
// Foundation-only, compiled directly by the regression tests.

/// Reasoning disclosure — mirrors the desktop chat: the model's thinking in a
/// collapsible block that auto-opens while it's still thinking (no answer yet)
/// and collapses to a one-line summary once the answer starts.
struct ReasoningDisclosure: View {
    let thinking: String
    let hasAnswer: Bool
    @State private var expanded: Bool
    @State private var userToggled = false

    init(thinking: String, hasAnswer: Bool) {
        self.thinking = thinking
        self.hasAnswer = hasAnswer
        _expanded = State(initialValue: !hasAnswer)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Button {
                userToggled = true
                Motion.animate(Motion.enter) { expanded.toggle() }
            } label: {
                HStack(spacing: 5) {
                    Text("✦").foregroundStyle(Brand.cyanInk).opacity(hasAnswer ? 0.65 : 1)
                    Text(hasAnswer ? "Reasoning" : "Thinking…")
                        .font(.jetbrainsMono(11))
                        .foregroundStyle(Brand.textDim)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 8, weight: .semibold))
                        .foregroundStyle(Brand.textDim)
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                }
            }
            .buttonStyle(.pressable)
            if expanded {
                Text(thinking)
                    .font(.system(size: 12.5))
                    .foregroundStyle(Brand.textMuted)
                    .textSelection(.enabled)
                    .padding(.leading, 9)
                    .overlay(alignment: .leading) {
                        RoundedRectangle(cornerRadius: 1).fill(Brand.borderHi).frame(width: 2)
                    }
                    // Grows from its own header (rule 1); the height itself is
                    // free layout, clipped while it animates (rule 5).
                    .transition(.enterFrom(.top))
            }
        }
        .clipped()
        .onChange(of: hasAnswer) { _, has in
            if has && !userToggled { Motion.animate(Motion.enter) { expanded = false } }
        }
    }
}

extension Notification.Name {
    /// Posted by HubWatchRelay when a Watch turn is posted (userInfo
    /// "finished" absent) and when its reply has landed ("finished": true).
    static let watchTurnChanged = Notification.Name("permagent.watchTurnChanged")
}

struct ChatView: View {
    @ObservedObject private var identity = AgentIdentity.shared
    @Environment(\.scenePhase) private var scenePhase
    @State private var draft = ""
    @State private var messages: [ChatBubble] = []
    @State private var sending = false
    @State private var sentCount = 0
    // Resolved from the hub on appear — NOT minted locally. See MobileSession.
    @State private var sessionId: String?
    @State private var sessionError: String?
    @State private var showHistory = false
    /// True when the turn may still be running ON THE HUB while this device
    /// stopped watching (locked, backgrounded, or the stream dropped). The hub
    /// keeps working either way; this flag is what makes the phone catch up
    /// instead of showing a torn reply.
    @State private var hubTurnLive = false
    /// Grace window so a short lock doesn't kill the stream immediately.
    @State private var bgTask: UIBackgroundTaskIdentifier = .invalid
    /// Dictation into the composer — records here, transcribes on the hub.
    @StateObject private var dictation = DictationRecorder()
    @State private var transcribing = false
    @State private var showingModelPicker = false
    @ObservedObject private var modelSelection = ModelSelectionStore.shared
    /// Owns the keyboard. Without this there was no way to put it away: it
    /// covered the tab bar, so the user could neither leave chat nor reach the
    /// send button's row — reported 2026-08-05.
    @FocusState private var composerFocused: Bool
    @State private var decisionTick = 0
    @ObservedObject private var currentChat = CurrentChatMonitor.shared
    @ObservedObject private var notifications = ConversationNotifications.shared
    /// True while the open thread was picked from History and is NOT the
    /// suite's current chat. Browsing changes nothing; the first SEND in it
    /// makes it current for every surface.
    @State private var browsingNonCurrent = false
    @State private var isPrivateMedia = false
    @State private var openingChat = false
    @State private var privateEntryPending = false
    @State private var draftsBySession: [String: String] = [:]
    @State private var chatVisible = false
    @State private var transcriptRefreshPending = false
    @State private var transcriptRevision = 0
    /// When the connection to a running turn was lost; nil while it is fine.
    /// A drop shorter than TurnHold.outageLimit shows nothing.
    @State private var lostSince: Date?
    /// Bumped when an outage reaches the limit, so the screen re-reads the hold.
    @State private var outageTick = 0

    /// A turn is running: ours streaming here, or the hub's still going.
    private var turnRunning: Bool { sending || hubTurnLive }

    /// The one place the chat screen reads the running turn's text rule.
    /// `messages` keeps everything received; this is only what is drawn.
    private var displayMessages: [ChatBubble] {
        _ = outageTick
        let mode = TurnHold.mode(turnRunning: turnRunning, lostSince: lostSince, now: Date())
        return TurnHold.project(messages, mode: mode, showWorking: sending)
    }

    private func requestTranscriptRefresh(for changedSession: String? = nil) {
        guard let sessionId, changedSession == nil || changedSession == sessionId else { return }
        transcriptRefreshPending = true
        transcriptRevision += 1
    }

    private func refreshVisibleTranscript() async {
        guard transcriptRefreshPending, chatVisible, scenePhase == .active,
              !sending, !hubTurnLive, let id = sessionId else { return }
        let revision = transcriptRevision
        guard let loaded = try? await APIClient.shared.readChat(id), !Task.isCancelled else { return }
        await armHoldIfRunning(id)
        guard transcriptRevision == revision, chatVisible, scenePhase == .active,
              sessionId == id, !sending, !hubTurnLive else { return }
        isPrivateMedia = loaded.isPrivate
        applyTranscript(loaded.bubbles)
        transcriptRefreshPending = false
    }

    private func applyTranscript(_ loaded: [ChatBubble]) {
        // Reconciling keeps the live bubble when the stored copy says the same
        // thing, so the finished answer is never swapped or drawn twice.
        guard let next = ChatTranscript.reconcile(shown: messages, stored: loaded) else { return }
        messages = next
    }

    /// Before ANY stored text goes on screen, find out whether the hub is still
    /// running a turn here. If it is, the hold must already be on, or the
    /// running turn's words would flash and vanish. Starts the watcher that
    /// releases the hold when the turn lands.
    private func armHoldIfRunning(_ id: String) async {
        guard !sending, !hubTurnLive else { return }
        var running = false
        do {
            for try await event in APIClient.shared.sessionEvents(sessionId: id) {
                if case .activeRequests(let ids) = event { running = !ids.isEmpty; break }
            }
        } catch { return }
        guard running, sessionId == id, !sending, !hubTurnLive else { return }
        hubTurnLive = true
        Task { await catchUpFromHub() }
    }

    private func restoreTranscript(_ id: String) async {
        let revision = transcriptRevision
        guard let loaded = try? await APIClient.shared.readChat(id), sessionId == id,
              !Task.isCancelled, revision == transcriptRevision else { return }
        isPrivateMedia = loaded.isPrivate
        applyTranscript(loaded.bubbles)
    }

    /// Start fresh: the hub creates a new plain chat and makes it current for
    /// every surface. The old thread is NOT deleted - it stays on the hub and
    /// is one tap away in Conversations, which is why this needs no
    /// confirmation.
    private func switchDraft(to id: String) {
        guard id != sessionId else { return }
        if let sessionId, !draft.isEmpty { draftsBySession[sessionId] = draft }
        draft = draftsBySession.removeValue(forKey: id) ?? ""
    }

    private func newConversation(privateMedia: Bool = false) {
        guard !openingChat, !sending, !hubTurnLive else { return }
        openingChat = true
        privateEntryPending = privateMedia
        composerFocused = false
        let tapsAtStart = notifications.alertTaps
        Task {
            do {
                let id: String
                let madeCurrent: Bool
                if privateMedia {
                    // No draft text leaves the phone until the hub acknowledges privacy.
                    id = try await APIClient.shared.createPrivateMediaChat()
                    madeCurrent = await MobileSession.makeCurrent(id)
                } else {
                    id = try await MobileSession.startNewChat()
                    madeCurrent = true
                }
                if madeCurrent { currentChat.noteShown(id) }
                if notifications.alertTaps == tapsAtStart { notifications.forgetSelection() }
                switchDraft(to: id)
                sessionId = id
                isPrivateMedia = privateMedia
                privateEntryPending = false
                browsingNonCurrent = !madeCurrent
                sessionError = nil
                Motion.animate(Motion.enter) { messages = [] }
            } catch {
                sessionError = Self.describeChatFailure(error)
            }
            openingChat = false
            await openAlertIfReady()
        }
    }

    /// Open a past conversation: render its history. The hub stays the source
    /// of truth - nothing is reconstructed on device - and opening does NOT
    /// change the suite's current chat (sending in it does).
    private func openSession(_ id: String, fromAlert: Bool = false) async {
        composerFocused = false
        showHistory = false
        do {
            let loaded = try await APIClient.shared.readChat(id)
            if fromAlert {
                // A tapped alert is an explicit choice: it may leave a chat
                // that is only being caught up, but never a local send.
                guard notifications.requestedSession == id, !sending else { return }
                notifications.opened(id)
                hubTurnLive = false
            } else { notifications.forgetSelection() }
            switchDraft(to: id)
            sessionId = id
            isPrivateMedia = loaded.isPrivate
            privateEntryPending = false
            browsingNonCurrent = id != currentChat.appliedId
            sessionError = nil
            await armHoldIfRunning(id)
            guard sessionId == id else { return }
            Motion.animate(Motion.expand) { messages = loaded.bubbles }
        } catch {
            sessionError = Self.describeChatFailure(error)
        }
    }

    private func openAlertIfReady() async {
        guard chatVisible, scenePhase == .active, !openingChat, !sending,
              let id = notifications.requestedSession else { return }
        await openSession(id, fromAlert: true)
    }

    /// The current hub chat for this screen, resolved once and reused.
    private func resolveSession() async throws -> String {
        if let sessionId { return sessionId }
        let id = try await MobileSession.currentChatSessionId()
        currentChat.noteShown(id)
        sessionId = id
        return id
    }

    /// Another surface (or a foreground catch-up) moved the current chat:
    /// show it. The history load never calls makeCurrent.
    private func followCurrent(_ id: String) async {
        guard id != sessionId || browsingNonCurrent else { return }
        guard !openingChat, !privateEntryPending, notifications.requestedSession == nil else { return }
        notifications.forgetSelection()
        switchDraft(to: id)
        composerFocused = false
        sessionId = id
        isPrivateMedia = false
        browsingNonCurrent = false
        sessionError = nil
        hubTurnLive = false
        messages = []
        requestTranscriptRefresh(for: id)
    }

    /// Name the failure. One catch-all string ("Couldn't reach …") sent Jesse
    /// hunting the tailnet while the hub was answering 200 in 16ms and dying
    /// on `Session not found` — the same lesson `PairingFailure` already
    /// taught: a message that describes the wrong layer is worse than no
    /// message, because it is confidently misleading.
    private static func describeChatFailure(_ error: Error) -> String {
        if let api = error as? APIError {
            switch api {
            case .notPaired:
                return "This device is not paired with a hub any more. Re-pair from Settings."
            case .unauthorized:
                return "The hub rejected this device's credentials (401). The pairing may have been revoked — re-pair from Settings."
            case .badStatus(let code) where code == 424:
                return "The hub has no agent configured yet (424). Set a model on the desktop, then try again."
            case .badStatus(let code) where code == 422:
                return "The hub started answering and then reported an error mid-reply. Check the desktop logs — the request reached it fine."
            case .badStatus(let code) where (500...599).contains(code):
                return "The hub errored while answering (HTTP \(code)). It received the message; the failure is on the hub."
            case .badStatus(let code):
                return "The hub answered unexpectedly (HTTP \(code))."
            case .dictationUnavailable:
                return "The hub has no local dictation model configured."
            case .daemon(let message):
                return message
            }
        }
        if let urlError = error as? URLError {
            switch urlError.code {
            case .cannotFindHost, .dnsLookupFailed:
                return "The hub's name could not be resolved (DNS) — is MagicDNS on for this device?"
            case .cannotConnectToHost:
                return "The connection was refused — the hub is reachable but nothing is answering on that port."
            case .notConnectedToInternet, .networkConnectionLost:
                return "This device lost its network connection mid-reply."
            case .timedOut:
                return "The hub did not respond in time — is your Mac awake and on the tailnet?"
            default:
                return "\(urlError.localizedDescription) [URLError \(urlError.errorCode)]"
            }
        }
        return error.localizedDescription
    }


    var body: some View {
        NavigationStack {
            ZStack {
                AppBackdrop()
                VStack(spacing: 0) {
                    header
                    ScrollViewReader { proxy in
                        ScrollView {
                            VStack(alignment: .leading, spacing: 18) {
                                if messages.isEmpty {
                                    emptyState
                                        .transition(.enterScaleFade)
                                }
                                ForEach(displayMessages) { row($0) }
                                if hubTurnLive {
                                    catchingUpRow
                                        .transition(.enterScaleFade)
                                }
                            }
                            .padding(.horizontal, 18)
                            .padding(.vertical, 12)
                            .motion(Motion.enter, value: hubTurnLive)
                            // The held answer arrives in one piece with the same
                            // short entrance as every row (and none under Reduce
                            // Motion — Motion owns that).
                            .motion(Motion.enter, value: turnRunning)
                            .motion(Motion.enter, value: messages.isEmpty)
                        }
                        // Drag the transcript down to put the keyboard away —
                        // the native idiom, and the one people try first. A
                        // plain tap on the transcript does the same (reported
                        // 2026-08-06): the keyboard covers the tab bar, so
                        // tap-out must bring navigation back. Simultaneous so
                        // taps inside message rows (links, buttons) still land.
                        .scrollDismissesKeyboard(.interactively)
                        .simultaneousGesture(TapGesture().onEnded { composerFocused = false })
                        .refreshable {
                            await notifications.resolveAlert()
                            await openAlertIfReady()
                            requestTranscriptRefresh()
                        }
                        .onChange(of: displayMessages.count) { _, _ in
                            if let last = displayMessages.last {
                                Motion.animate(Motion.expand) { proxy.scrollTo(last.id, anchor: .bottom) }
                            }
                        }
                    }
                    ChatDecisionStrip(tick: decisionTick)
                    if let sessionError {
                        Text(sessionError).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                            .padding(.horizontal)
                    }
                    composer
                }
            }
            .toolbar(.hidden, for: .navigationBar)
            // (No keyboard "Done" accessory: tap-out and drag-down both
            // dismiss now, and the floating button read as clutter — removed
            // on Jesse's report 2026-08-06.)
            .sheet(isPresented: $showHistory) {
                ChatHistorySheet(currentSessionId: sessionId) { id in
                    Task { await openSession(id) }
                }
            }
            .sheet(isPresented: $showingModelPicker) {
                NavigationStack {
                    ModelPickerView(scope: .chat)
                }
                .presentationDetents([.medium, .large])
            }
            // Tactile: a light tap when you send.
            .sensoryFeedback(.impact(weight: .light), trigger: sentCount)
            // The hub finishes the turn whether or not this device is
            // watching. Coming back to the foreground, catch up from the
            // hub's stored transcript rather than trusting whatever half of
            // the stream made it here.
            .task(id: lostSince) {
                // An outage that lasts TurnHold.outageLimit releases the text
                // written after the last tool call.
                guard let since = lostSince else { return }
                let wait = TurnHold.releaseDelay(lostSince: since, now: Date())
                try? await Task.sleep(nanoseconds: UInt64(wait * 1_000_000_000))
                guard !Task.isCancelled else { return }
                Motion.animate(Motion.enter) { outageTick += 1 }
            }
            .onChange(of: scenePhase) { _, phase in
                guard phase == .active else { return }
                // Coming back from the lock screen is not an outage: the
                // catch-up below reconnects, and decides for itself.
                lostSince = nil
                // A tap that resolved while the scene was still inactive
                // waits here; otherwise the previous chat would stay open.
                if notifications.requestedSession != nil {
                    Task { await openAlertIfReady() }
                } else if hubTurnLive { Task { await catchUpFromHub() } }
                requestTranscriptRefresh()
                // Frames are lost while backgrounded: ask the hub which chat
                // is current and follow it if it moved.
                Task { await currentChat.refresh() }
            }
            .onChange(of: currentChat.change) { _, change in
                guard let change else { return }
                Task { await followCurrent(change.sessionId) }
            }
            // A text reply in flight defers any switch to the end of the turn.
            .onChange(of: sending) { _, _ in
                currentChat.setBusy("chat", sending || hubTurnLive)
                if !sending && transcriptRefreshPending { requestTranscriptRefresh() }
                if !sending { Task { await openAlertIfReady() } }
            }
            .onChange(of: hubTurnLive) { _, _ in
                currentChat.setBusy("chat", sending || hubTurnLive)
                if !hubTurnLive && transcriptRefreshPending { requestTranscriptRefresh() }
                if !hubTurnLive { Task { await openAlertIfReady() } }
            }
            .onAppear {
                chatVisible = true
                requestTranscriptRefresh()
                Task { await openAlertIfReady() }
            }
            .onDisappear { chatVisible = false }
            .task(id: notifications.requestedSession) { await openAlertIfReady() }
            .onReceive(NotificationCenter.default.publisher(for: .conversationTranscriptChanged)) { hint in
                requestTranscriptRefresh(for: hint.object as? String)
            }
            .task(id: transcriptRevision) { await refreshVisibleTranscript() }
            // Cold launch: put the ongoing conversation back on screen. A
            // reply that finished while the app was closed is simply THERE —
            // and one still running shows the catching-up row until it lands.
            .task {
                currentChat.start()
                await modelSelection.refresh(scope: .chat)
                await initialRestore()
                await currentChat.refresh()
            }
            // A Watch turn runs through this phone into the same hub session.
            // Refresh the open chat when it starts and again when it lands.
            .onReceive(NotificationCenter.default.publisher(for: .watchTurnChanged)) { note in
                guard !sending else { return }
                if sessionId == nil { sessionId = MobileSession.persistedId }
                guard let sid = sessionId else { return }
                if note.userInfo?["finished"] as? Bool == true {
                    requestTranscriptRefresh(for: sid)
                } else if !hubTurnLive {
                    Task { await catchUpFromHub() }
                }
            }
        }
    }

    // ── Chrome ──────────────────────────────────────────────────────────────

    /// The header people already know how to use: hamburger top-left opens
    /// the conversation list; compose top-right starts a new one.
    private var header: some View {
        HStack {
            Button {
                composerFocused = false
                showHistory = true
            } label: {
                Image(systemName: "line.3.horizontal")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(ChatSurface.text)
                    .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                    .glassChrome(in: Circle(), interactive: true)
            }
            .buttonStyle(.pressable)
            .accessibilityLabel("Past conversations")

            Spacer()

            Button { showingModelPicker = true } label: {
                HStack(spacing: 6) {
                    Text(isPrivateMedia ? "Private media" : identity.nameCapitalized).font(.brandHeadline)
                    Image(systemName: "chevron.down").font(.caption2.weight(.semibold))
                }
                .foregroundStyle(ChatSurface.text)
                .frame(minHeight: DesignPolicy.controlSize)
            }
            .buttonStyle(.pressable)
            .disabled(isPrivateMedia || privateEntryPending)
            .accessibilityLabel(isPrivateMedia ? "Private media" : "\(identity.nameCapitalized), model settings")

            Spacer()

            // No confirmation: starting a new conversation is fully
            // reversible now that past ones are one tap away, and the old
            // thread is never deleted — it stays on the hub.
            Button {
                composerFocused = false
                newConversation()
            } label: {
                Image(systemName: "square.and.pencil")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(ChatSurface.text)
                    .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                    .glassChrome(in: Circle(), interactive: true)
            }
            .disabled(openingChat || sending || hubTurnLive || (messages.isEmpty && sessionId == nil && !privateEntryPending))
            .buttonStyle(.pressable)
            .accessibilityLabel("New conversation")
        }
        .padding(.horizontal, 16)
        .padding(.top, 6)
        .padding(.bottom, 2)
    }

    /// Centered spark + a quiet serif greeting, sized to the hour.
    private var emptyState: some View {
        SparkEmptyState(line: ChatGreeting.forHour(Calendar.current.component(.hour, from: Date())))
            .padding(.top, 100)
            .padding(.bottom, 28)
    }

    /// Shown while a reply is finishing on the hub without a live stream here.
    private var catchingUpRow: some View {
        HStack(spacing: 10) {
            ThinkingDots()
            Text("\(identity.nameCapitalized) is still working on the hub — the reply lands here when it's done.")
                .font(.brandCaption)
                .foregroundStyle(ChatSurface.muted)
        }
        .padding(.top, 2)
    }

    // ── Transcript ──────────────────────────────────────────────────────────

    /// Claude-style rows: the user's words in a soft card on the right; the
    /// assistant's prose set directly on the page in a serif — the reading
    /// surface is the page, not a bubble.
    private func row(_ m: ChatBubble) -> some View {
        Group {
            if m.role == "user" {
                HStack {
                    Spacer(minLength: 56)
                    Text(markdownAttributed(m.text))
                        .font(.chatUser)
                        .foregroundStyle(ChatSurface.text)
                        .textSelection(.enabled)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                        .background(ChatSurface.raised)
                        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                }
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    if !m.thinking.isEmpty {
                        ReasoningDisclosure(thinking: m.thinking, hasAnswer: !m.text.isEmpty)
                    }
                    if m.text.isEmpty && m.thinking.isEmpty {
                        ThinkingDots()
                    } else if !m.text.isEmpty {
                        Text(markdownAttributed(m.text))
                            .font(.chatProse)
                            .lineSpacing(4)
                            .foregroundStyle(ChatSurface.text)
                            .textSelection(.enabled)
                            .transition(.enterScaleFade)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .id(m.id)
        .transition(.enterFrom(.bottom))
    }

    // ── Composer ────────────────────────────────────────────────────────────

    /// One rounded card: the field on top, controls beneath. Send lives on
    /// the LEFT (beside the plus), appearing when there is something to send;
    /// dictate and voice hold the far right, always — the thumb geography the
    /// familiar chat apps trained everyone on.
    private var composer: some View {
        VStack(spacing: 10) {
            TextField(isPrivateMedia ? "Ask about your media" : "Chat with \(identity.nameCapitalized)", text: $draft, axis: .vertical)
                .autocorrectionDisabled(isPrivateMedia || privateEntryPending)
                .disabled(openingChat || privateEntryPending)
                .lineLimit(1...5)
                .font(.system(size: 16))
                .foregroundStyle(ChatSurface.text)
                .tint(ChatSurface.spark)
                .focused($composerFocused)
                .frame(maxWidth: .infinity, alignment: .leading)
            HStack(spacing: 10) {
                Menu {
                    Button {
                        newConversation(privateMedia: true)
                    } label: {
                        Label("New private media chat", systemImage: "lock.rectangle.stack")
                    }
                    .disabled(openingChat || sending || hubTurnLive)
                    Button {
                        newConversation()
                    } label: {
                        Label("New conversation", systemImage: "square.and.pencil")
                    }
                    Button {
                        composerFocused = false
                        showHistory = true
                    } label: {
                        Label("Past conversations", systemImage: "clock.arrow.circlepath")
                    }
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 16, weight: .medium))
                        .foregroundStyle(ChatSurface.text)
                        .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                }
                .buttonStyle(.pressable)
                .accessibilityLabel("Conversation actions")
                if !isPrivateMedia && !privateEntryPending {
                    Button {
                        showingModelPicker = true
                    } label: {
                        HStack(spacing: 5) {
                            Text(modelSelection.chatModel.isEmpty
                                ? "Choose model"
                                : modelSelection.chatModel)
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Image(systemName: "chevron.up.chevron.down")
                                .font(.system(size: 9, weight: .semibold))
                        }
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(ChatSurface.muted)
                        .padding(.horizontal, 12)
                        .frame(minHeight: DesignPolicy.controlSize)
                        .background(ChatSurface.control, in: Capsule())
                    }
                    .buttonStyle(.pressable)
                    .accessibilityLabel(modelSelection.accessibilityLabel(scope: .chat))
                    .accessibilityHint("Applies to the next chat turn.")
                }
                Spacer()
                // The trailing control is one slot with two jobs: talk to
                // Henry when there is nothing to send, send when there is.
                // Typing and then reaching past a mic to a second, smaller
                // send button on the FAR side of the bar was the friction —
                // the primary action was never where the thumb already was.
                if hasDraft {
                    Button { send() } label: {
                        Image(systemName: "arrow.up")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(ChatSurface.onSpark)
                            .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                            .background(ChatSurface.spark, in: Circle())
                    }
                    .buttonStyle(.pressable)
                    .disabled(!canSend)
                    .accessibilityLabel("Send")
                    .transition(.enterScaleFade)
                } else if !isPrivateMedia && !privateEntryPending {
                    dictateButton
                    Button { AppRoute.shared.talk() } label: {
                        Image(systemName: "waveform")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(ChatSurface.onSpark)
                            .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                            .background(ChatSurface.spark, in: Circle())
                    }
                    .buttonStyle(.pressable)
                    .disabled(dictation.isRecording)
                    .accessibilityLabel("Talk with \(identity.name)")
                    .transition(.enterScaleFade)
                }
            }
        }
        .motion(Motion.expand, value: hasDraft)
        .padding(16)
        .glassChrome(in: RoundedRectangle(cornerRadius: DesignPolicy.composerRadius, style: .continuous))
        .padding(.horizontal, 16)
        .padding(.bottom, 8)
    }

    /// Dictation into the draft: tap to record, tap to stop; the hub's local
    /// Whisper transcribes (same path the Notes composer uses — no cloud STT).
    @ViewBuilder
    private var dictateButton: some View {
        Button { toggleDictation() } label: {
            Group {
                if transcribing {
                    ProgressView()
                        .controlSize(.small)
                        .tint(ChatSurface.muted)
                } else {
                    Image(systemName: dictation.isRecording ? "stop.fill" : "mic")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(dictation.isRecording ? Brand.onDanger : ChatSurface.text)
                }
            }
            .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
            .background(dictation.isRecording ? AnyShapeStyle(Brand.danger) : AnyShapeStyle(ChatSurface.control), in: Circle())
            .motion(Motion.enter, value: dictation.isRecording)
            .motion(Motion.enter, value: transcribing)
        }
        .buttonStyle(.pressable)
        .disabled(transcribing)
        .accessibilityLabel(dictation.isRecording ? "Stop dictating" : "Dictate")
    }

    private func toggleDictation() {
        if dictation.isRecording {
            dictation.stop()
            return
        }
        Task {
            guard await dictation.requestPermission() == .granted else { return }
            dictation.onFinish = { url in
                guard let url, let wav = try? Data(contentsOf: url) else { return }
                Task { @MainActor in
                    transcribing = true
                    let text = try? await APIClient.shared.transcribe(wav: wav)
                    transcribing = false
                    if let text, !text.isEmpty {
                        draft = draft.isEmpty ? text : draft + " " + text
                    }
                    try? FileManager.default.removeItem(at: url)
                }
            }
            try? dictation.start()
        }
    }

    private var canSend: Bool {
        !sending && !openingChat && !privateEntryPending && hasDraft
    }

    /// Whether there is anything to send — drives WHICH control occupies the
    /// trailing slot. Deliberately not `canSend`: that is false while a send is
    /// in flight, so keying the swap on it would flip the button back to the
    /// microphone mid-send and then back again, which reads as a glitch and
    /// puts a mic under a thumb heading for send.
    private var hasDraft: Bool {
        !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    // ── Sending + surviving the lock screen ─────────────────────────────────

    private func send() {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canSend else { return }
        draft = ""
        sending = true
        sentCount += 1
        Motion.animate(Motion.expand) {
            messages.append(ChatBubble(role: "user", text: text))
            messages.append(ChatBubble(role: "assistant", text: ""))
        }
        let idx = messages.count - 1
        // Ask iOS for the background grace window, so a lock or app switch
        // mid-reply doesn't sever the stream instantly. When the window runs
        // out the stream may die — that's what catchUpFromHub() is for.
        beginBackgroundGrace()
        Task {
            var showingApprovalNotice = false
            // The paragraph-break bookkeeping (per channel — a break announced
            // by a thinking-only delta must still separate the next text) is
            // AssistantAccumulator's, regression-tested in ChatStreamTests.
            var acc = AssistantAccumulator()
            do {
                let sid = try await resolveSession()
                if browsingNonCurrent {
                    // First send in a thread picked from History: it becomes
                    // the suite's current chat (best-effort; a coding session
                    // is refused with 422 and simply stays local).
                    browsingNonCurrent = false
                    if await MobileSession.makeCurrent(sid) { currentChat.noteShown(sid) }
                }
                for try await delta in APIClient.shared.replyStream(text, sessionId: sid, privateMedia: isPrivateMedia) {
                    if idx < messages.count {
                        if showingApprovalNotice && (!delta.text.isEmpty || !delta.thinking.isEmpty) {
                            acc.reset()
                            showingApprovalNotice = false
                            messages[idx].kind = .prose
                        }
                        // Everything received is kept in the bubble; TurnHold
                        // decides what is drawn while the turn runs.
                        acc.apply(delta)
                        messages[idx].text = acc.text
                        messages[idx].thinking = acc.thinking
                        messages[idx].tail = acc.tail
                        if let approval = delta.awaitingApproval {
                            // 2026-11-06 (QA Area 6, F7 repair): the turn
                            // now runs on the hub's session-reply path, which
                            // takes one turn at a time, so a typed "yes" would
                            // be refused (400) while this turn waits. Point at
                            // the decision strip and keep the composer held
                            // until the turn ends.
                            messages[idx].text = "I asked to use \(approval.toolName) — approve or deny below."
                            messages[idx].kind = .notice   // never held back
                            showingApprovalNotice = true
                            decisionTick += 1
                        }
                    }
                }
                if idx < messages.count && messages[idx].text.isEmpty {
                    messages[idx].text = "Done — check your desktop."
                    messages[idx].kind = .notice
                }
            } catch {
                // A severed connection is NOT a failed reply: the hub keeps
                // running the turn (its agent has no cancellation tied to this
                // socket). Mark the turn live and catch up from the stored
                // transcript instead of painting a scary error over work that
                // is still happening.
                if ChatConnection.isLoss(error) {
                    hubTurnLive = true
                    // The hold carries on through a brief drop; only an outage of
                    // TurnHold.outageLimit releases the text after the last tool.
                    lostSince = lostSince ?? Date()
                    if idx < messages.count && messages[idx].text.isEmpty && messages[idx].thinking.isEmpty {
                        Motion.animate(Motion.enter) { _ = messages.popLast() }
                    }
                    if scenePhase == .active {
                        await catchUpFromHub()
                    }
                } else if case APIError.daemon(let message)? = error as? APIError,
                          message == ChatConnection.busyMessage {
                    // 2026-11-06 (F7 repair): the hub refused this message
                    // because the previous turn is still running, so it was
                    // NOT sent. Give the text back and say why, rather than
                    // leaving a user bubble that looks delivered.
                    if draft.isEmpty { draft = text }
                    if idx < messages.count, idx >= 1 {
                        messages.removeSubrange((idx - 1)...idx)
                    }
                    messages.append(.notice("⚠️ " + message))
                } else if idx < messages.count {
                    // An error releases the text written after the last tool
                    // call (earlier notes stay hidden); the error itself is a
                    // notice and shows at once.
                    messages[idx].released = true
                    messages.append(.notice("⚠️ " + Self.describeChatFailure(error)))
                }
            }
            if !hubTurnLive { lostSince = nil }
            // The whole answer lands in one piece, with the row entrance.
            Motion.animate(Motion.enter) { sending = false }
            endBackgroundGrace()
        }
    }

    /// Cold-launch restore: adopt the persisted conversation (if one exists)
    /// and reconcile against anything that happened while the app was away.
    private func initialRestore() async {
        guard messages.isEmpty, sessionId == nil,
              let id = notifications.savedSelection ?? MobileSession.persistedId else { return }
        sessionId = id
        browsingNonCurrent = id != currentChat.appliedId
        await catchUpFromHub()
    }

    /// Re-sync this screen from the hub's stored transcript, then — if a turn
    /// is still running — watch the session's event stream for the Finish and
    /// re-sync once more. Content always comes from the transcript (the
    /// hub's truth); the event stream is only the "done yet?" signal.
    private func catchUpFromHub() async {
        guard let sid = sessionId else { hubTurnLive = false; return }
        do {
            for try await event in APIClient.shared.sessionEvents(sessionId: sid) {
                guard sessionId == sid, !Task.isCancelled else { return }
                switch event {
                case .activeRequests(let ids):
                    // The hub answered, so any drop is over. Decide whether a
                    // turn runs BEFORE stored text is drawn: a running turn's
                    // words must never flash and vanish.
                    lostSince = nil
                    hubTurnLive = !ids.isEmpty
                    await restoreTranscript(sid)
                    guard sessionId == sid, !Task.isCancelled else { return }
                    // Nothing running — the transcript we just loaded is the
                    // whole story.
                    if ids.isEmpty { return }
                case .finished:
                    // Stored text lands while the hold is still on, then the
                    // hold lifts and the answer appears in one piece.
                    await restoreTranscript(sid)
                    guard sessionId == sid, !Task.isCancelled else { return }
                    lostSince = nil
                    hubTurnLive = false
                    return
                }
            }
        } catch {
            // The watch stream itself failed (network flapped again). Leave
            // hubTurnLive set so the hold continues; the next foreground pass
            // retries, and an outage of TurnHold.outageLimit releases the tail.
            if hubTurnLive {
                lostSince = lostSince ?? Date()
                return
            }
        }
        // Stream ended without a terminal frame — re-sync and settle.
        await restoreTranscript(sid)
        guard sessionId == sid, !Task.isCancelled else { return }
        lostSince = nil
        hubTurnLive = false
    }

    private func beginBackgroundGrace() {
        endBackgroundGrace()
        bgTask = UIApplication.shared.beginBackgroundTask(withName: "chat-reply") {
            endBackgroundGrace()
        }
    }

    private func endBackgroundGrace() {
        if bgTask != .invalid {
            UIApplication.shared.endBackgroundTask(bgTask)
            bgTask = .invalid
        }
    }
}
