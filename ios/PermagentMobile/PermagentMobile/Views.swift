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
    /// The scanned or pasted link, secret and all.
    @State private var wholeLink: String?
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
                    if RecordingStore.shared.unfinished.contains(where: { $0.destination?.pairing != nil && $0.savedNoteId == nil }) {
                        Text("Finish sending recordings first. Pairing again, even with the same Mac, leaves any unfinished recordings on this phone.")
                            .foregroundStyle(Brand.warning)
                    }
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
                        .onSubmit { if !url.isEmpty { Task { await pair(using: linkToPair) } } }
                        // The link's secret is never left on screen.
                        .onChange(of: url) { _, typed in
                            let shown = PairingFlow.shownLink(typed)
                            if shown != typed { wholeLink = typed; url = shown }
                        }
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
                    Task { await pair(using: linkToPair) }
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
                        wholeLink = code
                        url = PairingFlow.shownLink(code)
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

    private var linkToPair: String { PairingFlow.linkToPair(field: url, whole: wholeLink) }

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
        case .damagedLink:
            errorMessage = "This pairing link is damaged. Copy it again from your Mac."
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
            queue.async { [self] in self.session.startRunning() }
        }

        func stop() {
            queue.async { [self] in
                if self.session.isRunning { self.session.stopRunning() }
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

/// The Inbox and both compact decision strips share one review and receipt
/// path. A refreshed item must never replace what's being read in the sheet.
@MainActor
private final class MobileDecisionInbox: ObservableObject {
    @Published var items: [OpenDecision] = []
    @Published var review: OpenDecision?
    /// Asking whether this decision's goal shall be cancelled, or its security
    /// fix declined, for good.
    @Published var cancelling: OpenDecision?
    @Published var busy = Set<String>()
    @Published var notice: Notice?
    @Published var loadFailed = false
    @Published var resolvedCount = 0
    @Published var workRevision = 0
    @Published var approvalProblem: ApprovalError?
    private var generation = 0

    struct Notice: Identifiable {
        let id = UUID()
        let title: String
        let message: String
    }

    func resetPairing() {
        generation += 1
        items = []
        review = nil
        cancelling = nil
        notice = nil
        approvalProblem = nil
        loadFailed = false
    }

    func load() async {
        generation += 1
        let started = generation
        do {
            let latest = try await APIClient.shared.openDecisions()
            guard generation == started, !Task.isCancelled else { return }
            items = latest
            loadFailed = false
        } catch {
            if generation == started && !Task.isCancelled {
                items.removeAll(where: \.isVoiceRequest)
                if review?.isVoiceRequest == true { review = nil }
                loadFailed = true
            }
        }
    }

    func answer(_ decision: OpenDecision, _ choice: MobileDecisionChoice,
                onAnswered: @escaping (String?) -> Void) {
        guard !busy.contains(decision.id) else { return }
        if choice == .approveAfterReview {
            guard review == decision, decision.canApprove else { return }
        }
        review = nil
        busy.insert(decision.id)
        Task {
            defer { busy.remove(decision.id) }
            do {
                let receipt = try await APIClient.shared.answerDecision(decision, choice: choice)
                switch receipt {
                case .failed(let message):
                    notice = Notice(title: "Action incomplete", message: message)
                case .reviewing:
                    notice = Notice(title: "Independent review started",
                                    message: "The decision stays open while the checks run.")
                case .answered(let effect):
                    generation += 1
                    resolvedCount += 1
                    Motion.animate(Motion.expand) { items.removeAll { $0.id == decision.id } }
                    onAnswered(decision.payload?.request_id)
                    if decision.isVoiceRequest, let effect, !effect.isEmpty {
                        notice = Notice(title: "Decision recorded", message: effect)
                    }
                }
            } catch let problem as ApprovalError {
                // Cancelled: nothing was sent and the card stays as it was.
                if problem != .cancelled { approvalProblem = problem }
            } catch is ApprovalChallengeFailure {
                notice = Notice(title: "Nothing was sent", message: "Your Mac didn’t answer. Try again.")
            } catch {
                notice = Notice(title: "No confirmation",
                                message: "Check Decisions on your Mac before trying again.")
            }
            workRevision += 1
            await load()
        }
    }
}

/// One quiet row for the latest request. Opening it shows the complete
/// device-bound history with independent evidence for each goal.
private struct WorkReceiptRow: View {
    let tick: Int
    let revision: Int
    @Environment(\.scenePhase) private var phase
    @EnvironmentObject private var hub: HubSession
    @State private var items: [MobileWorkReceipt] = []
    @State private var loadedEpoch: Int?
    @State private var showingReceipts = false

    private struct Poll: Equatable {
        let phase: ScenePhase
        let epoch: Int
        let tick: Int
        let revision: Int
    }

    private var visible: [MobileWorkReceipt] {
        phase == .active && loadedEpoch == hub.pairingEpoch ? items : []
    }

    var body: some View {
        // Keep the task alive while the row is empty. Nothing is cached on disk.
        VStack(spacing: 0) {
            if let first = visible.first {
                Button { showingReceipts = true } label: {
                    HStack(spacing: 12) {
                        Image(systemName: first.status == .failed ? "exclamationmark.circle" : "list.bullet.rectangle")
                            .foregroundStyle(first.status == .failed ? Brand.danger : ChatSurface.spark)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(verbatim: first.title).font(.brandLabel).foregroundStyle(ChatSurface.text)
                            Text(verbatim: first.summary).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        }
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        if visible.count > 1 {
                            Text("+\(visible.count - 1)").font(.brandCaption)
                        }
                        Image(systemName: "chevron.right").font(.caption)
                    }
                    .foregroundStyle(ChatSurface.dim)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                }
                .buttonStyle(.pressable)
                .accessibilityHint("Show request history and verification details")
            }
        }
        .sheet(isPresented: $showingReceipts) {
            NavigationStack {
                ScrollView {
                    LazyVStack(spacing: 16) {
                        ForEach(visible) { item in WorkReceiptDetail(item: item) }
                    }.padding()
                }
                .background(ChatSurface.bg.ignoresSafeArea())
                .navigationTitle("Your requests")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { showingReceipts = false }
                    }
                }
            }
        }
        .task(id: Poll(phase: phase, epoch: hub.pairingEpoch, tick: tick, revision: revision)) {
            guard phase == .active else { clear(); return }
            let epoch = hub.pairingEpoch
            var failures = 0
            while !Task.isCancelled {
                var failureStatus: Int?
                do {
                    let latest = try await APIClient.shared.workReceipts()
                    guard !Task.isCancelled, epoch == hub.pairingEpoch else { return }
                    if items != latest { items = latest }
                    loadedEpoch = epoch
                    if latest.isEmpty { showingReceipts = false }
                    failures = 0
                } catch {
                    guard !Task.isCancelled, epoch == hub.pairingEpoch else { return }
                    clear()
                    failures += 1
                    switch error {
                    case APIError.badStatus(let status): failureStatus = status
                    case APIError.notPaired, APIError.unauthorized: failureStatus = 401
                    default: break
                    }
                }
                let wait = MobileWorkReceipt.retryDelay(failures: failures, status: failureStatus)
                do { try await Task.sleep(for: .seconds(wait)) } catch { return }
            }
        }
        .onChange(of: hub.pairingEpoch) { _, _ in clear() }
        .onDisappear { clear() }
    }

    private func clear() {
        items = []
        loadedEpoch = nil
        showingReceipts = false
    }
}

private struct WorkReceiptDetail: View {
    let item: MobileWorkReceipt

    var body: some View {
        RaisedCard {
            VStack(alignment: .leading, spacing: 12) {
                Text(verbatim: item.title).font(.brandHeadline).accessibilityAddTraits(.isHeader)
                Text(verbatim: item.stateLabel)
                    .font(.brandLabel)
                    .foregroundStyle(item.status == .failed ? Brand.danger : ChatSurface.spark)
                ForEach(item.steps.indices, id: \.self) { index in
                    Text(verbatim: item.steps[index]).font(.subheadline)
                }
                if let traffic = item.traffic {
                    Divider()
                    Text("\(traffic.days) days · \(traffic.pageviews) pageviews · \(traffic.unique_visitors) unique visitors")
                        .font(.subheadline.monospacedDigit())
                }
                if let vitals = item.vitals {
                    Divider()
                    WorkVitalsSummary(vitals: vitals)
                }
                ForEach(item.goals) { goal in
                    let proof = goal.evidence(for: item.kind)
                    Divider()
                    Text(verbatim: "\(goal.progress) · \(goal.id.prefix(8))").font(.brandLabel)
                    if proof.lines.isEmpty {
                        Text("No verification or release evidence yet.").font(.brandCaption)
                    }
                    ForEach(proof.lines, id: \.self) { line in
                        Text(verbatim: line).font(.subheadline)
                    }
                    if let revision = proof.revision {
                        DisclosureGroup {
                            Text(verbatim: revision).font(.caption.monospaced())
                        } label: {
                            Text(verbatim: "Commit \(revision.prefix(12))").font(.caption.monospaced())
                        }
                        .tint(ChatSurface.muted)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .foregroundStyle(ChatSurface.text)
            .textSelection(.enabled)
        }
    }
}

private struct WorkVitalsSummary: View {
    let vitals: MobileWorkReceipt.Vitals

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Visitor performance · 30 days").font(.brandLabel).accessibilityAddTraits(.isHeader)
            Text(verbatim: vitals.caption).font(.brandCaption).foregroundStyle(ChatSurface.muted)
            ForEach(vitals.rows) { row in
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 8) {
                        Text(verbatim: row.name).fixedSize()
                        Spacer(minLength: 0)
                        Text(verbatim: row.reading).fixedSize()
                    }
                    VStack(alignment: .leading, spacing: 2) {
                        Text(verbatim: row.name)
                        Text(verbatim: row.reading)
                    }
                }
                .font(.subheadline.monospacedDigit())
                .accessibilityElement(children: .combine)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct DecisionControls: View {
    let decision: OpenDecision
    @ObservedObject var inbox: MobileDecisionInbox
    let onAnswered: (String?) -> Void

    var body: some View {
        HStack(spacing: 10) {
            Button {
                if decision.rejectEndsGoal {
                    inbox.cancelling = decision
                } else {
                    inbox.answer(decision, .reject, onAnswered: onAnswered)
                }
            } label: {
                Text(decision.declineLabel)
                    .frame(maxWidth: .infinity, minHeight: 44)
                    .background(ChatSurface.control)
                    .foregroundStyle(ChatSurface.text)
                    .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            Button {
                inbox.review = decision
            } label: {
                Text(inbox.busy.contains(decision.id) ? "Sending…" : "Review")
                    .frame(maxWidth: .infinity, minHeight: 44)
                    .background(ChatSurface.spark)
                    .foregroundStyle(ChatSurface.onSpark)
                    .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
        }
        .font(.caption.weight(.semibold))
        .buttonStyle(.pressable)
        .disabled(inbox.busy.contains(decision.id))
    }
}

private struct DecisionPresentation: ViewModifier {
    @Environment(\.scenePhase) private var phase
    @EnvironmentObject private var hub: HubSession
    @State private var presentingReview = false
    @ObservedObject var inbox: MobileDecisionInbox
    let onAnswered: (String?) -> Void

    /// One thing on screen at a time: alerts wait for the sheet and the question.
    private var alertsWait: Bool { presentingReview || inbox.cancelling != nil }

    func body(content: Content) -> some View {
        content
            .task(id: phase) {
                guard phase == .active else { return }
                while !Task.isCancelled {
                    await inbox.load()
                    try? await Task.sleep(for: .seconds(4))
                }
            }
            .onChange(of: hub.pairingEpoch) { _, _ in
                inbox.resetPairing()
                if phase == .active { Task { await inbox.load() } }
            }
            .sensoryFeedback(.success, trigger: inbox.resolvedCount)
            .approvalPrompt(alertsWait ? .constant(nil) : $inbox.approvalProblem)
            // A local hub may reply before UIKit finishes dismissing the sheet.
            // Hold the receipt until the underlying view can present its alert.
            .alert(item: alertsWait ? .constant(nil) : $inbox.notice) { notice in
                Alert(title: Text(verbatim: notice.title), message: Text(verbatim: notice.message))
            }
            .confirmationDialog(Text(verbatim: inbox.cancelling?.endQuestion ?? "Cancel this goal?"),
                                isPresented: Binding(get: { !presentingReview && inbox.cancelling != nil },
                                                     set: { if !$0 { inbox.cancelling = nil } }),
                                titleVisibility: .visible, presenting: inbox.cancelling) { decision in
                Button(decision.endLabel, role: .destructive) {
                    inbox.answer(decision, .endGoal, onAnswered: onAnswered)
                }
                Button("Keep it", role: .cancel) {}
            } message: { decision in
                Text(verbatim: decision.cancelGoalWarning)
            }
            .sheet(item: $inbox.review, onDismiss: { presentingReview = false }) { decision in
                NavigationStack {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 18) {
                            Text(verbatim: decision.headline ?? "Decision")
                                .font(.brandHeadline)
                                .accessibilityAddTraits(.isHeader)
                            if let goal = decision.goal_title, !goal.isEmpty {
                                Text(verbatim: goal).font(.brandLabel).foregroundStyle(ChatSurface.muted)
                            }
                            // Keep the approval below every finding, never in a
                            // sticky toolbar. Report text is data, not Markdown.
                            Text(verbatim: decision.detail ?? "")
                                .font(.body)
                                .lineLimit(nil)
                                .fixedSize(horizontal: false, vertical: true)
                                .textSelection(.enabled)
                            if decision.canApprove {
                                if let effect = decision.approveEffect {
                                    Text(verbatim: effect)
                                        .font(.brandCaption)
                                        .foregroundStyle(ChatSurface.muted)
                                        .fixedSize(horizontal: false, vertical: true)
                                }
                                Button {
                                    inbox.answer(decision, .approveAfterReview, onAnswered: onAnswered)
                                } label: {
                                    Text(decision.approveStartsReview == true ? "Start independent review" : "Approve")
                                        .font(.headline)
                                        .frame(maxWidth: .infinity, minHeight: 48)
                                        .background(ChatSurface.spark)
                                        .foregroundStyle(ChatSurface.onSpark)
                                        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                                }
                                .buttonStyle(.pressable)
                                .disabled(inbox.loadFailed || !inbox.items.contains(decision))
                                if inbox.loadFailed || !inbox.items.contains(decision) {
                                    Text("This preview is no longer current. Reopen Decisions to check it.")
                                        .font(.brandCaption)
                                }
                            } else {
                                Text("The full request is unavailable. Review it on your Mac.")
                                    .font(.brandCaption)
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .foregroundStyle(ChatSurface.text)
                        .padding(20)
                    }
                    .background(ChatSurface.bg.ignoresSafeArea())
                    .onAppear { presentingReview = true }
                    .navigationTitle("Review request")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("Cancel") { inbox.review = nil }
                        }
                    }
                }
            }
    }
}

struct InboxView: View {
    @ObservedObject private var identity = AgentIdentity.shared
    @StateObject private var inbox = MobileDecisionInbox()

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 14) {
                    WorkReceiptRow(tick: 0, revision: inbox.workRevision)
                    if inbox.loadFailed {
                        Text("Couldn’t refresh decisions. Pull to retry.")
                            .font(.brandCaption).foregroundStyle(Brand.danger)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    } else if inbox.items.isEmpty {
                        SparkEmptyState(
                            line: "Nothing needs you right now.",
                            caption: "\(identity.nameCapitalized) brings you requests to review here."
                        )
                        .padding(.top, 110)
                        .transition(.enterScaleFade)
                    }
                    ForEach(inbox.items) { d in
                        RaisedCard {
                            VStack(alignment: .leading, spacing: 8) {
                                Text(d.kind.replacingOccurrences(of: "_", with: " ").uppercased())
                                    .font(.brandLabel).tracking(0.88)
                                    .foregroundStyle(ChatSurface.spark)
                                Text(verbatim: d.headline ?? "Decision")
                                    .font(.brandHeadline)
                                    .foregroundStyle(ChatSurface.text)
                                if let goal = d.goal_title, !goal.isEmpty {
                                    Text(verbatim: goal)
                                        .font(.brandLabel)
                                        .foregroundStyle(ChatSurface.dim)
                                }
                                if d.isBinary {
                                    DecisionControls(decision: d, inbox: inbox, onAnswered: { _ in })
                                } else {
                                    Text("Open on your desktop to answer this one.")
                                        .font(.caption2).foregroundStyle(ChatSurface.dim)
                                }
                            }
                        }
                        .transition(.enterScaleFade)
                    }
                }
                .padding()
            }
            .background(ChatSurface.bg.ignoresSafeArea())
            .toolbar(.hidden, for: .navigationBar)
            .safeAreaInset(edge: .top, spacing: 0) {
                Text("Decisions")
                    .font(.brandTitle)
                    .foregroundStyle(ChatSurface.text)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, DesignPolicy.pageHeaderHorizontalPadding)
                    .padding(.top, DesignPolicy.pageHeaderTopPadding)
                    .padding(.bottom, DesignPolicy.pageHeaderBottomPadding)
                    .background(ChatSurface.bg)
            }
            .refreshable { await inbox.load() }
        }
        .modifier(DecisionPresentation(inbox: inbox, onAnswered: { _ in }))
    }
}

/// Compact entry point while chatting or talking. Full review is shared with Inbox.
struct ChatDecisionStrip: View {
    var tick: Int = 0
    var allowWorkRequests = true
    var onAnswered: (String?) -> Void = { _ in }
    @StateObject private var inbox = MobileDecisionInbox()

    var body: some View {
        VStack(spacing: 8) {
            if allowWorkRequests {
                WorkReceiptRow(tick: tick, revision: inbox.workRevision)
            }
            ForEach(OpenDecision.chatItems(inbox.items.filter { allowWorkRequests || !$0.isVoiceRequest })) { decision in
                VStack(alignment: .leading, spacing: 8) {
                    Text(verbatim: decision.headline ?? "Decision")
                        .font(.brandCaption)
                        .foregroundStyle(ChatSurface.text)
                    DecisionControls(decision: decision, inbox: inbox, onAnswered: onAnswered)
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
        .padding(.bottom, inbox.items.isEmpty ? 0 : 4)
        .motion(Motion.expand, value: inbox.items.map(\.id))
        .modifier(DecisionPresentation(inbox: inbox, onAnswered: onAnswered))
        .onChange(of: tick) { _, _ in Task { await inbox.load() } }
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

/// Deliberately separate from replyStream, which the Watch relay also uses.
/// Editing here edits the same draft. Only a confirmed 202 clears it.
private struct WorkRequestEditor: View {
    struct Context: Identifiable {
        let id = UUID()
        let sessionID: String?
        let pairingEpoch: Int
    }

    let context: Context
    @Binding var draft: String
    @Binding var retry: MobileWorkDraft?
    let onStaged: () -> Void
    @EnvironmentObject private var hub: HubSession
    @Environment(\.dismiss) private var dismiss
    @State private var sending = false
    @State private var failure: String?
    @State private var transmission: Task<Void, Never>?

    private static let example = "Audit project Aurora for security via the Guard and performance in the built-in browser."

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    Text("Review as request").font(.brandTitle)
                    Text("Use the exact project name. Review the plan in Decisions. “Send to Home” and all-project Guard requests need review on your Mac.")
                        .font(.subheadline).foregroundStyle(ChatSurface.muted)
                    TextField("Describe the work", text: $draft, axis: .vertical)
                        .lineLimit(3...8)
                        .font(.body)
                        .disabled(sending)
                        .padding(14)
                        .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    if let failure {
                        Text(verbatim: failure).font(.subheadline).foregroundStyle(Brand.danger)
                    }
                    Button(action: stage) {
                        Text(sending ? "Requesting review…" : "Request review")
                            .font(.headline)
                            .frame(maxWidth: .infinity, minHeight: 48)
                            .background(ChatSurface.spark)
                            .foregroundStyle(ChatSurface.onSpark)
                            .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    }
                    .buttonStyle(.pressable)
                    .disabled(sending || !MobileWorkDraft.canSubmit(draft) || hub.pairingEpoch != context.pairingEpoch)
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Example").font(.brandLabel)
                        Text(verbatim: Self.example).font(.subheadline).foregroundStyle(ChatSurface.muted)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .foregroundStyle(ChatSurface.text)
                .padding(20)
            }
            .background(ChatSurface.bg.ignoresSafeArea())
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Back to chat") { dismiss() }.disabled(sending)
                }
            }
        }
        .interactiveDismissDisabled(sending)
        .onChange(of: draft) { _, _ in failure = nil }
        .onDisappear { transmission?.cancel() }
    }

    private func stage() {
        guard !sending, hub.pairingEpoch == context.pairingEpoch else { return }
        let request = MobileWorkDraft(draft, retry: retry)
        guard MobileWorkDraft.canSubmit(request.text) else { return }
        retry = request
        sending = true
        failure = nil
        transmission = Task {
            defer { sending = false }
            do {
                _ = try await APIClient.shared.stageWork(request, in: context.sessionID)
                guard !Task.isCancelled, hub.pairingEpoch == context.pairingEpoch else { return }
                if draft.trimmingCharacters(in: .whitespacesAndNewlines).utf8.elementsEqual(request.text.utf8) {
                    WatchDraft.change { $0.sent(draft, chat: context.sessionID) }
                    draft = ""
                }
                retry = nil
                onStaged()
                dismiss()
            } catch {
                guard !Task.isCancelled, hub.pairingEpoch == context.pairingEpoch,
                      retry?.client_request_id == request.client_request_id else { return }
                let reason = (error as? MobileWorkDraft.SubmissionError) ?? .unavailable
                retry = request.retryAfter(reason)
                failure = reason.rawValue
            }
        }
    }
}

/// As tall as its content up to `cap`, then it scrolls in place.
private struct CappedScroll<Content: View>: View {
    let cap: CGFloat
    @ViewBuilder let content: Content
    @State private var height: CGFloat = 0

    var body: some View {
        ScrollView {
            content
                .onGeometryChange(for: CGFloat.self, of: { $0.size.height }) { height = $0 }
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(height: max(min(height, cap), 1))
    }
}

/// What the Watch heard. A long dictation scrolls in place, so it never
/// pushes the composer or its own Discard off the screen.
private struct WatchWords: View {
    let text: String

    var body: some View {
        CappedScroll(cap: 132) {
            Text(verbatim: text)
                .foregroundStyle(ChatSurface.text)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

struct ChatView: View {
    @EnvironmentObject private var hub: HubSession
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @State private var workEditor: WorkRequestEditor.Context?
    @State private var requestRetry: MobileWorkDraft?
    @State private var privacyKnown = false
    @ObservedObject private var identity = AgentIdentity.shared
    @Environment(\.scenePhase) private var scenePhase
    @State private var draft = ""
    /// The whole turn state: stored rows, the running turn and its hold. This
    /// view feeds it events and draws `model.rows()` — nothing else decides
    /// what a running reply shows (see ChatTurnModel in ChatStream.swift).
    @StateObject private var runner = ChatTurnRunner(services: .live)
    @State private var sentCount = 0
    /// A running-check before a send is under way: Send waits for it.
    @State private var checkingSend = false
    /// A send is waiting on Face ID or the Mac: what is being sent cannot be edited.
    @State private var lockField = false
    /// How tall the transcript is; the composer growing makes it shorter.
    @State private var transcriptHeight: CGFloat = 0
    @State private var cardHeight: CGFloat = 0
    @State private var cardPlacement = CardPlacement()
    /// The move still to be repeated once the layout is quiet.
    @State private var cardMove: CardPlacement.Anchor?
    @State private var cardSettle: Task<Void, Never>?
    /// Between header and composer: the notices get at most a share of it.
    @State private var middleHeight: CGFloat = 0
    /// Watch words already put in the composer since launch.
    @State private var broughtFromWatch: Set<String> = []
    /// What is said here about Watch words kept for another chat.
    @State private var watchNotices: [WatchDraft.Notice] = []
    /// Words another chat holds, unseen: discarding them is confirmed.
    @State private var discardingWatch: [String]?
    @State private var sessionError: String?
    /// "Allow with Face ID" under the last reply.
    @State private var approving = false
    /// Nil until asked, so the card never offers what this phone cannot do.
    @State private var approvalStatus: APIClient.ApprovalStatus?
    @State private var approvalProblem: ApprovalError?
    /// A Face ID check is live; the composer says so.
    @State private var changesAllowed = false
    @State private var showApprovalPairing = false
    @State private var showHistory = false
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
    // Resolved from the hub on appear — NOT minted locally. See MobileSession.
    private var model: ChatTurnModel { runner.model }
    private var sessionId: String? { model.sessionId }
    private var messages: [ChatBubble] { model.rows() }
    /// Our own reply stream is live.
    private var sending: Bool { model.isStreamingHere }
    /// The hub runs a turn this phone is not streaming (or has just ended it).
    private var hubTurnLive: Bool { model.isRunning && !model.isStreamingHere }
    private var turnRunning: Bool { model.isRunning }
    private var allowWorkRequests: Bool {
        privacyKnown && !isPrivateMedia && !openingChat && !privateEntryPending
    }

    private func requestTranscriptRefresh(for changedSession: String? = nil) {
        guard let sessionId, changedSession == nil || changedSession == sessionId else { return }
        transcriptRefreshPending = true
        transcriptRevision += 1
    }

    private func refreshVisibleTranscript() async {
        guard transcriptRefreshPending, chatVisible, scenePhase == .active, sessionId != nil else { return }
        transcriptRefreshPending = false
        // While a turn is live this starts a catch-up instead of a load.
        runner.refresh()
    }

    // ── Turn plumbing lives in ChatTurnRunner (ChatStream.swift) ────────────

    private func dispatch(_ event: TurnEvent, session: String? = nil, animated: Bool = false) {
        runner.dispatch(event, session: session, animated: animated)
    }

    /// Hand the runner what only the screen knows. Idempotent.
    private func wireRunner() {
        runner.animate = { change in Motion.animate(Motion.enter) { change() } }
        runner.onPrivacy = { isPrivate in
            isPrivateMedia = isPrivate
            privacyKnown = true
            if isPrivate {
                workEditor = nil
                requestRetry = nil
            }
        }
        // The stored copy has landed: only now is the background grace done.
        runner.onSettled = { endBackgroundGrace() }
        // The message never reached the hub: it goes back in the composer.
        bringWatchWords()
        runner.onRestoreDraft = { text in
            if draft.isEmpty { draft = text } else { runner.dispatch(.unsentNotice(text)) }
        }
    }

    /// What the Watch heard and only this phone can send goes in the composer
    /// of the chat it was meant for. Elsewhere it is only mentioned.
    private func bringWatchWords() {
        #if DEBUG
        if ["approval-chat", "approval-pictures"].contains(DesignPreview.screen) { return }
        #endif
        // A change of Mac first: its words leave before any are put anywhere.
        runner.leaveOldMac()
        WatchDraft.change { $0.clearComposers(showing: sessionId, &draft, &draftsBySession) }
        let kept = WatchDraft.load()
        watchNotices = kept.notices(on: sessionId)
        guard !checkingSend, !privateEntryPending else { return }
        for words in kept.here(sessionId) where !broughtFromWatch.contains(words.id) {
            broughtFromWatch.insert(words.id)
            if !WatchDraft.holds(draft, words.text) { draft = draft.isEmpty ? words.text : draft + "\n" + words.text }
        }
    }

    @ViewBuilder
    private func watchNoticeRow(_ notice: WatchDraft.Notice) -> some View {
        Group {
            switch notice {
            case .waiting(let chat, let ids):
                VStack(alignment: .leading, spacing: 10) {
                    Text("Something you said to your Watch is waiting in another chat.")
                        .foregroundStyle(ChatSurface.muted)
                        .fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: 20) {
                        watchButton("Open") { Task { await openSession(chat) } }
                            .accessibilityLabel("Open that chat")
                        watchButton("Discard") { discardingWatch = ids }
                            .accessibilityLabel("Discard what you said")
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            case .words(let id, let text):
                HStack(alignment: .firstTextBaseline, spacing: 12) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Said to your Watch")
                            .foregroundStyle(ChatSurface.muted)
                        WatchWords(text: OwnerText.display(text).text)
                    }
                    Spacer(minLength: 8)
                    watchButton("Discard") { discardingWatch = [id] }
                        .accessibilityLabel("Discard what you said")
                }
            }
        }
        .font(.brandCaption)
        .padding(12)
        .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(ChatSurface.border, lineWidth: 1)
        )
        .padding(.horizontal, 16)
        .padding(.vertical, 4)
        .transition(.enterScaleFade)
    }

    /// Small words with a full-size place to tap.
    private func watchButton(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .fontWeight(.semibold)
                .foregroundStyle(ChatSurface.text)
                .padding(.horizontal, 10)
                .padding(.vertical, 14)
                .contentShape(Rectangle())
                .padding(.horizontal, -10)
                .padding(.vertical, -14)
        }
        .buttonStyle(.pressable)
    }

    private func discardWatchWords(_ ids: [String]) {
        for words in WatchDraft.load().held where ids.contains(words.id) {
            if let chat = words.chat, let stashed = draftsBySession[chat] {
                let rest = WatchDraft.removing(words.text, from: stashed)
                draftsBySession[chat] = rest.isEmpty ? nil : rest
            }
        }
        WatchDraft.change { draft in ids.forEach { draft.discard($0) } }
        Motion.animate(Motion.expand) { bringWatchWords() }
    }

    /// Typing only: what the app puts in or takes out does not count.
    private var typedDraft: Binding<String> {
        Binding(get: { draft }, set: { new in
            let old = draft
            if old != new, !WatchDraft.load().held.isEmpty {
                WatchDraft.change { $0.edited(from: old, to: new, chat: sessionId) }
            }
            draft = new
        })
    }

    /// Start fresh: the hub creates a new plain chat and makes it current for
    /// every surface. The old thread is NOT deleted - it stays on the hub and
    /// is one tap away in Conversations, which is why this needs no
    /// confirmation.
    private func switchDraft(to id: String) {
        guard id != sessionId else { return }
        workEditor = nil
        requestRetry = nil
        privacyKnown = false
        if let sessionId, !draft.isEmpty { draftsBySession[sessionId] = draft }
        draft = draftsBySession.removeValue(forKey: id) ?? ""
    }

    private func newConversation(privateMedia: Bool = false) {
        guard !openingChat, !turnRunning else { return }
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
                isPrivateMedia = privateMedia
                privacyKnown = true
                privateEntryPending = false
                browsingNonCurrent = !madeCurrent
                sessionError = nil
                dispatch(.sessionSwitched(id), animated: true)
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
        // The chat that is already open, mid-send, is not reopened over itself.
        guard id != sessionId || !turnRunning else { return }
        let sentBefore = sentCount
        do {
            // Read and probe BEFORE anything on screen changes: a chat that is
            // mid-reply must never flash its running text, and a tapped alert
            // must never leave the current chat for nothing.
            let loaded = try await runner.readStored(id, assumeRunning: false, probe: true)
            // A message sent while this was loading must not be wiped by it.
            guard sentCount == sentBefore, id != sessionId || !turnRunning else { return }
            if fromAlert {
                // A tapped alert is an explicit choice: it may leave a chat
                // that is only being caught up, but never a local send.
                guard notifications.requestedSession == id, !turnRunning else { return }
                notifications.opened(id)
            } else { notifications.forgetSelection() }
            switchDraft(to: id)
            privateEntryPending = false
            browsingNonCurrent = id != currentChat.appliedId
            sessionError = nil
            // Rows and hold are applied together, in one synchronous step.
            Motion.animate(Motion.expand) { runner.applyOpened(id, loaded) }
        } catch {
            sessionError = Self.describeChatFailure(error)
            var status: Int?
            if case APIError.badStatus(let code) = error { status = code }
            WatchDraft.change { $0.openFailed(id, status: status) }
            bringWatchWords()
        }
    }

    private func openAlertIfReady() async {
        guard chatVisible, scenePhase == .active, !openingChat, !turnRunning,
              let id = notifications.requestedSession else { return }
        await openSession(id, fromAlert: true)
    }

    /// The current hub chat for this screen, resolved once and reused.
    private func resolveSession() async throws -> String {
        if let sessionId { return sessionId }
        let id = try await MobileSession.currentChatSessionId()
        currentChat.noteShown(id)
        dispatch(.sessionResolved(id))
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
        isPrivateMedia = false
        browsingNonCurrent = false
        sessionError = nil
        // Everything about the previous chat — running turn, outage, watch —
        // is dropped in this one event.
        dispatch(.sessionSwitched(id))
        requestTranscriptRefresh(for: id)
    }

    /// Name the failure. One catch-all string ("Couldn't reach …") sent Jesse
    /// hunting the tailnet while the hub was answering 200 in 16ms and dying
    /// on `Session not found` — the same lesson `PairingFailure` already
    /// taught: a message that describes the wrong layer is worse than no
    /// message, because it is confidently misleading.
    private static let cardID = "approval-card"

    /// A card that fits is shown whole. A taller one opens at its first line,
    /// so what is being allowed is read before the button is reached.
    private func placeCard(_ proxy: ScrollViewProxy, card: CGFloat? = nil, room: CGFloat? = nil,
                           contentMoved: Bool = false) {
        let actions = model.blockedActions, card = card ?? cardHeight, room = room ?? transcriptHeight
        let move = contentMoved
            ? cardPlacement.contentMoved(actions: actions, card: card, room: room)
            : cardPlacement.next(actions: actions, card: card, room: room)
        if let move {
            cardMove = move
            scrollToCard(proxy, move)
        }
        // A scroll made while the layout is still settling can be undone by a
        // later pass, so it is made once more when the sizes stop changing.
        guard cardMove != nil else { return }
        cardSettle?.cancel()
        cardSettle = Task {
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled, let anchor = cardMove else { return }
            cardMove = nil
            scrollToCard(proxy, anchor)
        }
    }

    private func scrollToCard(_ proxy: ScrollViewProxy, _ anchor: CardPlacement.Anchor) {
        Motion.animate(Motion.expand) {
            proxy.scrollTo(Self.cardID, anchor: anchor == .whole ? .bottom : .top)
        }
    }

    private static func describeChatFailure(_ error: Error) -> String {
        if let api = error as? APIError {
            switch api {
            case .notPaired:
                return "This device is not paired with a hub any more. Re-pair from Settings."
            case .unauthorized:
                return ApprovalError.revokedSentence
            case .badStatus(404):
                return "This chat is no longer on your Mac."
            case .badStatus(let code) where code == 424:
                return "The hub has no agent configured yet (424). Set a model on the desktop, then try again."
            case .badStatus(let code) where code == 422:
                return "The hub started answering and then reported an error mid-reply. Check the desktop logs — the request reached it fine."
            case .badStatus(let code) where (500...599).contains(code):
                return "The hub errored while answering (HTTP \(code))."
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
                    VStack(spacing: 0) {
                    ScrollViewReader { proxy in
                        ScrollView {
                            VStack(alignment: .leading, spacing: 18) {
                                if messages.isEmpty {
                                    emptyState
                                        .transition(.enterScaleFade)
                                }
                                ForEach(messages) { row($0) }
                                if !model.blockedActions.isEmpty {
                                    OwnerPresenceCard(
                                        agent: identity.nameCapitalized,
                                        actions: model.blockedActions,
                                        status: approvalStatus,
                                        busy: approving,
                                        replyRunning: turnRunning || sending,
                                        wholeOffered: BlockedActions.offersWhole(
                                            chatState: model.chatState,
                                            unshown: BlockedActions.hasUnshown(messages)),
                                        unshown: BlockedActions.hasUnshown(messages),
                                        allow: allowWithFaceID,
                                        pairAgain: { showApprovalPairing = true })
                                        .id(Self.cardID)
                                        .onGeometryChange(for: CGFloat.self, of: { $0.size.height }) {
                                            cardHeight = $0
                                            placeCard(proxy, card: $0)
                                        }
                                        // Not when only the tab is left: the card keeps its size.
                                        .onDisappear { if model.blockedActions.isEmpty { cardHeight = 0 } }
                                        .transition(.enterScaleFade)
                                        .task(id: hub.pairingEpoch) {
                                            #if DEBUG
                                            if let sample = DesignPreview.approvalSample {
                                                approvalStatus = sample
                                                return
                                            }
                                            #endif
                                            approvalStatus = await APIClient.shared.approvalStatus()
                                        }
                                }
                                // One working indicator for the whole turn.
                                if model.isWorking {
                                    workingRow
                                        .transition(.enterScaleFade)
                                }
                            }
                            .padding(.horizontal, 18)
                            .padding(.vertical, 12)
                            .motion(Motion.enter, value: model.isWorking)
                            // The held answer arrives in one piece with the same
                            // short entrance as every row (under Reduce Motion
                            // Motion makes it a fade).
                            .motion(Motion.enter, value: turnRunning)
                            .motion(Motion.enter, value: messages.isEmpty)
                            .motion(Motion.enter, value: model.blockedActions.isEmpty)
                        }
                        // Drag the transcript down to put the keyboard away —
                        // the native idiom, and the one people try first. A
                        // plain tap on the transcript does the same (reported
                        // 2026-08-06): the keyboard covers the tab bar, so
                        // tap-out must bring navigation back. Simultaneous so
                        // taps inside message rows (links, buttons) still land.
                        .scrollDismissesKeyboard(.interactively)
                        // The card sits under the last message, so it is brought
                        // into view when it, or the room for it, changes.
                        .onGeometryChange(for: CGFloat.self, of: { $0.size.height }) {
                            transcriptHeight = $0
                            placeCard(proxy, room: $0)
                        }
                        // Turning the phone or another text size changes the
                        // height of everything above the card.
                        .onGeometryChange(for: CGFloat.self, of: { $0.size.width }) { _ in
                            placeCard(proxy, contentMoved: true)
                        }
                        .onChange(of: dynamicTypeSize) { _, _ in placeCard(proxy, contentMoved: true) }
                        .onChange(of: model.blockedActions) { _, _ in placeCard(proxy) }
                        .onChange(of: turnRunning || sending) { _, _ in placeCard(proxy, contentMoved: true) }
                        .simultaneousGesture(TapGesture().onEnded { composerFocused = false })
                        .refreshable {
                            await notifications.resolveAlert()
                            await openAlertIfReady()
                            requestTranscriptRefresh()
                        }
                        .onChange(of: messages.count) { _, _ in
                            if !model.blockedActions.isEmpty {
                                placeCard(proxy, contentMoved: true)
                            } else if let last = messages.last {
                                // A long answer that has just arrived opens at its
                                // first line, not its last.
                                let anchor: UnitPoint = last.role == "assistant" && !model.isWorking ? .top : .bottom
                                Motion.animate(Motion.expand) { proxy.scrollTo(last.id, anchor: anchor) }
                            }
                        }
                    }
                    ChatDecisionStrip(tick: decisionTick, allowWorkRequests: allowWorkRequests,
                                      onAnswered: { requestId in dispatch(.approvalAnswered(decisionId: requestId)) })
                        .id(allowWorkRequests)
                    // Capped, so large text leaves the card and the chat their room.
                    CappedScroll(cap: middleHeight * 0.4) {
                        VStack(spacing: 0) {
                            ForEach(watchNotices) { watchNoticeRow($0) }
                        }
                        .motion(Motion.enter, value: watchNotices)
                    }
                    if let sessionError {
                        Text(sessionError).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                            .padding(.horizontal)
                    }
                    }
                    // The cap depends on this height, so a last-digit difference
                    // must not start another pass.
                    .onGeometryChange(for: CGFloat.self, of: { $0.size.height }) {
                        if abs($0 - middleHeight) > CardPlacement.same { middleHeight = $0 }
                    }
                    composer
                }
            }
            .toolbar(.hidden, for: .navigationBar)
            .approvalPrompt($approvalProblem)
            .sheet(isPresented: $showApprovalPairing) {
                PairingView(repairing: true,
                            onCancel: { showApprovalPairing = false },
                            onPaired: { showApprovalPairing = false })
                    .environmentObject(hub)
            }
            // (No keyboard "Done" accessory: tap-out and drag-down both
            // dismiss now, and the floating button read as clutter — removed
            // on Jesse's report 2026-08-06.)
            .sheet(item: $workEditor) { context in
                WorkRequestEditor(context: context, draft: typedDraft, retry: $requestRetry) {
                    decisionTick += 1
                }
            }
            .onChange(of: hub.pairingEpoch) { _, _ in
                workEditor = nil
                requestRetry = nil
                privacyKnown = false
                if runner.pairedAgain() { sessionError = ChatConnection.pairedAgain }
                bringWatchWords()
                requestTranscriptRefresh()
            }
            .onReceive(NotificationCenter.default.publisher(for: .watchWordsKept)) { _ in bringWatchWords() }
            .onChange(of: sessionId) { _, _ in bringWatchWords() }
            .confirmationDialog("Discard what you said?",
                                isPresented: Binding(get: { discardingWatch != nil },
                                                     set: { if !$0 { discardingWatch = nil } }),
                                titleVisibility: .visible, presenting: discardingWatch) { ids in
                Button("Discard", role: .destructive) { discardWatchWords(ids) }
                Button("Cancel", role: .cancel) {}
            }
            .onChange(of: scenePhase) { _, phase in if phase == .active { bringWatchWords() } }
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
            .task(id: model.outageEpoch) {
                // After 20 s of lost connection (counted only while
                // the app is active) the text after the last tool call shows.
                guard let wait = model.secondsUntilRelease(now: Date()) else { return }
                try? await Task.sleep(nanoseconds: UInt64(wait * 1_000_000_000))
                guard !Task.isCancelled else { return }
                dispatch(.tick, animated: true)
            }
            .onChange(of: scenePhase) { _, phase in
                guard phase == .active else {
                    // Time in the background is not an outage.
                    dispatch(.background)
                    return
                }
                dispatch(.foreground)
                // A tap that resolved while the scene was still inactive
                // waits here; otherwise the previous chat would stay open.
                if notifications.requestedSession != nil {
                    Task { await openAlertIfReady() }
                }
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
                wireRunner()
                chatVisible = true
                requestTranscriptRefresh()
                Task { await openAlertIfReady() }
            }
            .onDisappear {
                chatVisible = false
                if dictation.screenIsGone { dictation.stopAndKeep() }
            }
            .task(id: notifications.requestedSession) { await openAlertIfReady() }
            .onReceive(NotificationCenter.default.publisher(for: .conversationTranscriptChanged)) { hint in
                requestTranscriptRefresh(for: hint.object as? String)
            }
            .task(id: transcriptRevision) { await refreshVisibleTranscript() }
            // Cold launch: put the ongoing conversation back on screen. A
            // reply that finished while the app was closed is simply THERE —
            // and one still running shows the catching-up row until it lands.
            .task {
                wireRunner()
                currentChat.start()
                await modelSelection.refresh(scope: .chat)
                await initialRestore()
                if sessionId == nil { privacyKnown = true }
                await currentChat.refresh()
            }
            // A Watch turn runs through this phone into the same hub session.
            // Refresh the open chat when it starts and again when it lands.
            .onReceive(NotificationCenter.default.publisher(for: .watchTurnChanged)) { note in
                guard !sending else { return }
                if sessionId == nil, let persisted = MobileSession.persistedId {
                    dispatch(.sessionSwitched(persisted))
                }
                guard let sid = sessionId else { return }
                if note.userInfo?["finished"] as? Bool == true {
                    requestTranscriptRefresh(for: sid)
                } else if !hubTurnLive {
                    // A Watch turn began: look (the probe window is open).
                    runner.refresh()
                }
            }
        }
    }

    // ── Chrome ──────────────────────────────────────────────────────────────

    private var header: some View {
        HStack {
            Button {
                composerFocused = false
                showHistory = true
            } label: {
                Image(systemName: "clock.arrow.circlepath")
                    .font(.body.weight(.semibold))
                    .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
                    .foregroundStyle(ChatSurface.text)
                    .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                    .glassChrome(in: Circle(), interactive: true)
            }
            .buttonStyle(.pressable)
            .accessibilityLabel("Past conversations")

            Spacer()

            Button { showingModelPicker = true } label: {
                HStack(spacing: 6) {
                    Text(isPrivateMedia ? "Private media" : identity.nameCapitalized)
                        .font(.brandHeadline)
                        .lineLimit(2)
                        .multilineTextAlignment(.center)
                    if !isPrivateMedia && !privateEntryPending {
                        Image(systemName: "chevron.down").font(.caption2.weight(.semibold))
                    }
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
                    .font(.body.weight(.semibold))
                    .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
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

    // Use a single local frame. No animation or frame sequence on chat startup.
    private static let conversationMark: UIImage? = {
        guard let url = Bundle.main.url(forResource: "mobius_00", withExtension: "webp") else { return nil }
        return UIImage(contentsOfFile: url.path)
    }()

    @ViewBuilder private var emptyState: some View {
        if sessionError == nil, let start = ChatStart.resolve(
            privacyKnown: privacyKnown, isPrivate: isPrivateMedia,
            opening: openingChat || privateEntryPending, busy: turnRunning || model.isWorking,
            hasActions: !model.blockedActions.isEmpty
        ) {
            VStack(spacing: 12) {
                if start == .privateMedia {
                    Image(systemName: "lock.rectangle.stack")
                        .font(.title)
                        .foregroundStyle(ChatSurface.muted)
                        .accessibilityHidden(true)
                } else if transcriptHeight >= 220, let mark = Self.conversationMark {
                    Image(uiImage: mark)
                        .resizable().scaledToFit()
                        .frame(width: 88, height: 42)
                        .accessibilityHidden(true)
                }
                Text(start == .privateMedia ? "Private media" : "New conversation")
                    .font(.brandTitle)
                    .foregroundStyle(ChatSurface.text)
                    .accessibilityAddTraits(.isHeader)
                if start == .conversation && !composerFocused && !hasDraft {
                    Button {
                        showHistory = true
                    } label: {
                        Label("Past conversations", systemImage: "clock.arrow.circlepath")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(ChatSurface.muted)
                            .frame(minHeight: DesignPolicy.controlSize)
                    }
                    .buttonStyle(.pressable)
                }
            }
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity, minHeight: max(0, transcriptHeight - 24))
        }
    }

    /// The one working indicator. While this phone streams the reply it is
    /// the dots alone; when the hub carries the turn it also says so.
    private var workingRow: some View {
        HStack(spacing: 10) {
            ThinkingDots()
            if model.showsHubCaption {
                Text("\(identity.nameCapitalized) is still working on the hub — the reply lands here when it's done.")
                    .font(.brandCaption)
                    .foregroundStyle(ChatSurface.muted)
            }
        }
        .padding(.top, 2)
    }

    // ── Transcript ──────────────────────────────────────────────────────────

    /// Claude-style rows: the user's words in a soft card on the right; the
    /// assistant's prose set directly on the page in a serif — the reading
    /// surface is the page, not a bubble.
    private func row(_ m: ChatBubble) -> some View {
        Group {
            if m.kind == .undrawable {
                UndrawableMessageRow(label: m.label ?? .cannotShow, unshown: m.unshown, mine: m.role == "user")
            } else if m.role == "user" {
                let shown = OwnerText.display(m.text)
                VStack(alignment: .trailing, spacing: 6) {
                    HStack {
                        Spacer(minLength: 56)
                        Text(verbatim: shown.text)
                            .font(.chatUser)
                            .foregroundStyle(ChatSurface.text)
                            .textSelection(.enabled)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 10)
                            .background(ChatSurface.raised)
                            .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                    }
                    if shown.stripped {
                        Text(BlockedActions.strippedNote)
                            .font(.brandCaption)
                            .foregroundStyle(ChatSurface.muted)
                    }
                    if let label = m.label { MessageLabel(label: label) }
                }
                .frame(maxWidth: .infinity, alignment: .trailing)
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    if !m.thinking.isEmpty {
                        ReasoningDisclosure(thinking: m.thinking, hasAnswer: !m.text.isEmpty)
                    }
                    if !m.text.isEmpty {
                        Text(markdownAttributed(m.text))
                            .font(.chatProse)
                            .lineSpacing(4)
                            .foregroundStyle(ChatSurface.text)
                            .textSelection(.enabled)
                            .transition(.enterScaleFade)
                        if m.released {
                            Text("Unfinished — \(identity.nameCapitalized) is still working on the hub.")
                                .font(.brandCaption)
                                .foregroundStyle(ChatSurface.muted)
                        }
                    }
                    if let label = m.label { MessageLabel(label: label) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .id(m.id)
        .transition(.enterFrom(.bottom))
    }

    // ── Composer ────────────────────────────────────────────────────────────

    /// At accessibility sizes the model name gets its own line above the actions.
    @ViewBuilder private var modelControl: some View {
        if !isPrivateMedia && !privateEntryPending {
            Button {
                showingModelPicker = true
            } label: {
                HStack(spacing: 5) {
                    Text(modelSelection.chatModel.isEmpty
                        ? "Choose model"
                        : modelSelection.chatModel)
                        .lineLimit(dynamicTypeSize.isAccessibilitySize ? 2 : 1)
                        .truncationMode(.middle)
                    Image(systemName: "chevron.up.chevron.down")
                        .font(.caption2.weight(.semibold))
                }
                .font(.subheadline.weight(.medium))
                .foregroundStyle(ChatSurface.muted)
                .padding(.horizontal, 12)
                .frame(minHeight: DesignPolicy.controlSize)
                .background(ChatSurface.control, in: Capsule())
            }
            .buttonStyle(.pressable)
            .accessibilityLabel(modelSelection.accessibilityLabel(scope: .chat))
            .accessibilityHint("Applies to the next chat turn.")
        }
    }

    private var composer: some View {
        VStack(spacing: 10) {
            if changesAllowed {
                ChangesAllowedChip { Task { await Approvals.holder.invalidate() } }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .transition(.enterScaleFade)
            }
            TextField(isPrivateMedia ? "Ask about your media" : "Chat with \(identity.nameCapitalized)", text: typedDraft, axis: .vertical)
                .autocorrectionDisabled(isPrivateMedia || privateEntryPending)
                .disabled(openingChat || privateEntryPending || lockField)
                .lineLimit(1...(dynamicTypeSize.isAccessibilitySize ? 2 : 5))
                .font(.body)
                .foregroundStyle(ChatSurface.text)
                .tint(ChatSurface.spark)
                .focused($composerFocused)
                .frame(maxWidth: .infinity, alignment: .leading)
            if dynamicTypeSize.isAccessibilitySize {
                modelControl.frame(maxWidth: .infinity, alignment: .leading)
            }
            HStack(spacing: 8) {
                Menu {
                    if allowWorkRequests && !PrivateMediaChat.isCommand(draft) {
                        Button {
                            composerFocused = false
                            workEditor = .init(sessionID: sessionId, pairingEpoch: hub.pairingEpoch)
                        } label: {
                            Label("Review as request", systemImage: "checklist")
                        }
                        .disabled(sending || checkingSend || transcribing || dictation.isRecording)
                    }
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
                        .font(.body.weight(.medium))
                        .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
                        .foregroundStyle(ChatSurface.text)
                        .frame(width: DesignPolicy.controlSize, height: DesignPolicy.controlSize)
                }
                .buttonStyle(.pressable)
                .accessibilityLabel("Conversation actions")
                if !dynamicTypeSize.isAccessibilitySize { modelControl }
                Spacer()
                // The trailing control is one slot with two jobs: talk to
                // Henry when there is nothing to send, send when there is.
                // Typing and then reaching past a mic to a second, smaller
                // send button on the FAR side of the bar was the friction —
                // the primary action was never where the thumb already was.
                if hasDraft {
                    Button { send() } label: {
                        Image(systemName: "arrow.up")
                            .font(.body.weight(.semibold))
                            .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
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
                            .font(.body.weight(.semibold))
                            .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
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
        .motion(Motion.expand, value: changesAllowed)
        .task {
            #if DEBUG
            if DesignPreview.screen == "approval-chat" { return showApprovalSample() }
            if DesignPreview.screen == "approval-pictures" { return showPictureSample() }
            #endif
            for await open in await Approvals.holder.states() { changesAllowed = open }
        }
        .padding(16)
        .glassChrome(in: RoundedRectangle(cornerRadius: DesignPolicy.composerRadius, style: .continuous))
        .padding(.horizontal, 16)
        .padding(.bottom, 8)
    }

    #if DEBUG
    /// `--design-preview=approval-chat`: this screen's own rows, card and chip
    /// over sample data.
    private func showPictureSample() {
        var reply = ChatBubble(role: "assistant", text: "I haven’t changed anything yet.")
        reply.blockedActions = BlockedActions.merged((0..<3).map { _ in BlockedAction(nil) })
        var rows = [
            ChatBubble(role: "user", text: "אפשר לסדר את הקבצים מחר בבוקר?"),
            ChatBubble(role: "user", text: "Tidy the notes like the last time.", label: .pictureNotShown, unshown: true),
            ChatBubble(role: "user", text: "", kind: .undrawable, label: .picture),
            ChatBubble(role: "user", text: "This one too: [the list](https://example.com/list)\u{200B}",
                       label: .picture),
        ]
        // `--preview-messages` leaves the card off, so large text shows the rows.
        if !CommandLine.arguments.contains("--preview-messages") { rows.append(reply) }
        dispatch(.opened(session: "preview", rows: rows, hubRunning: false, chatState: "preview"))
        var kept = WatchDraft()
        kept.keep("Yes, request option 2.", id: "w", chat: "other")
        kept.keep(CommandLine.arguments.contains("--preview-long")
            ? String(repeating: "Move the meeting to Friday and tell everyone why. ", count: 14)
            : "Move the meeting to Friday.", id: "x", chat: nil)
        watchNotices = kept.notices(on: "preview")
    }

    private func showApprovalSample() {
        changesAllowed = true
        let long = CommandLine.arguments.contains("--preview-long")
        // `--preview-notices`: they are there from the first layout.
        let early = CommandLine.arguments.contains("--preview-notices")
        var kept = WatchDraft()
        kept.keep("Yes, request option 2.", id: "w", chat: "other")
        kept.keep("Move the meeting to Friday.", id: "x", chat: nil)
        let notices = kept.notices(on: "preview")
        if early { watchNotices = notices }
        let pay = "Run a command: ./pay-invoice 42"
        var reply = ChatBubble(role: "assistant", text: "I haven’t changed anything yet.")
        reply.blockedActions = BlockedActions.merged(
            ["a", "b", "c"].map { BlockedAction(pay, id: $0) }
                + [BlockedAction("Run a command: mv שלום עולם", id: "d")]
                + (long || early ? [BlockedAction("Run a command: rsync -a --delete ~/Documents/Invoices/2026 ~/Documents/Taxes "
                    + "~/Documents/Receipts ~/Desktop/Scans /Volumes/Backup/Accounts/2026/December", id: "e")] : []))
        // `--preview-long`: the notices arrive after a card that only just fits.
        if long {
            Task {
                try? await Task.sleep(for: .seconds(2))
                Motion.animate(Motion.enter) { watchNotices = notices }
            }
        }
        dispatch(.opened(session: "preview", rows: [
            ChatBubble(role: "user", text: "Pay invoice 42 and tidy the names."),
            .undrawable,
            reply,
        ], hubRunning: false, chatState: "preview"))
    }
    #endif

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
        .disabled(transcribing || lockField)
        .accessibilityLabel(dictation.isRecording ? "Stop dictating" : "Dictate")
    }

    private func toggleDictation() {
        if dictation.isRecording {
            dictation.stop()
            return
        }
        Task {
            guard await dictation.requestPermission() == .granted else { return }
            guard !dictation.isRecording else { return }
            sessionError = nil
            dictation.onFinish = { url in
                guard let url else {
                    sessionError = "Recording failed — nothing was captured."
                    return
                }
                Task { await transcribeIntoDraft(url) }
            }
            do {
                try dictation.start()
            } catch {
                dictation.onFinish = nil
                sessionError = "Couldn't start the microphone — close other recording apps and try again."
            }
        }
    }

    /// The words go into the draft. Whatever prevents that keeps the clip.
    private func transcribeIntoDraft(_ url: URL) async {
        transcribing = true
        defer { transcribing = false }
        do {
            let wav = try Data(contentsOf: url)
            let text = try await APIClient.shared.transcribe(wav: wav)
                .trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else {
                RecordingStore.shared.retire(clipAt: url, after: .nothingHeard)
                sessionError = "Didn't catch anything. \(CaptureText.clipKept)"
                return
            }
            guard !dictation.screenIsGone else {
                RecordingStore.shared.retire(clipAt: url, after: .screenClosed)
                return
            }
            typedDraft.wrappedValue = draft.isEmpty ? text : draft + " " + text
            RecordingStore.shared.retire(clipAt: url, after: .wordsInChatField)
        } catch {
            RecordingStore.shared.retire(clipAt: url, after: .notTranscribed)
            sessionError = "\(MeetingUploader.describe(error)) \(CaptureText.clipKept)"
        }
    }

    private var canSend: Bool {
        !sending && !checkingSend && !model.isEnding && !openingChat && !privateEntryPending && hasDraft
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

    /// `tap` is the moment of the tap, so a check that ends while the Mac is
    /// being asked cannot raise a late prompt.
    private func send(since tap: Int? = nil, on tappedMac: Int? = nil) {
        let mac = tappedMac ?? WatchDraft.macChanges
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canSend else { return }
        sessionError = nil
        if hubTurnLive {
            // The phone only watches a turn the hub is running, and the hub
            // refuses a second message. Ask first; the draft stays put.
            checkingSend = true
            lockField = true
            Task {
                let moment = await Approvals.holder.moment()
                let clear = await runner.clearToSend()
                checkingSend = false
                lockField = false
                if clear { send(since: tap ?? moment, on: mac) }
            }
            return
        }
        // Signed only if Face ID is already live: typing never prompts, except
        // to clear the chat. The draft stays until the message really leaves.
        let tapped = sessionId
        checkingSend = true
        Task {
            defer {
                checkingSend = false
                lockField = false
                // Words held back during the check, say for a chat it just found.
                bringWatchWords()
            }
            var moment = tap
            if moment == nil { moment = await Approvals.holder.moment() }
            let clearing = ApprovalProof.isClear(text)
            let needsProof = runner.needsProof(chat: tapped, isClear: clearing)
            do {
                let live = await APIClient.shared.liveApproval()
                var chat = tapped
                lockField = live != nil || needsProof
                if chat == nil, live != nil || needsProof { chat = try await resolveSession() }
                var outcome = ChatTurnRunner.TypedOutcome<ApprovalTicket>.unsigned
                if let chat, live != nil || needsProof {
                    outcome = try await runner.checkTypedSend(
                        chat: chat, text: text, needsProof: needsProof, live: { live },
                        unlock: { [moment] in try await APIClient.shared.unlockIfEnrolled(since: moment) })
                }
                let signing: ApprovalSigningMode
                var ticket: ApprovalTicket?
                var state: String?
                switch outcome {
                case .unsigned: signing = .never
                case .unshown:
                    // The draft stays.
                    sessionError = live == nil ? ChatConnection.unshownRefused : ChatConnection.unshownLive
                    return
                case .needsKey:
                    // Unsigned it would only be refused again.
                    guard clearing else { throw ApprovalError.needsPairing }
                    signing = .whenRequired
                case .signed(let live, let chatState):
                    signing = .always
                    ticket = live
                    state = chatState
                case .moved:
                    sessionError = ChatConnection.chatMoved
                    return
                case .abandoned: return
                }
                // The owner moved to another chat meanwhile: keep the draft.
                guard tapped == nil || sessionId == tapped else { return }
                // Tapped for the previous Mac: nothing goes to this one.
                guard mac == WatchDraft.macChanges else { sessionError = ChatConnection.pairedAgain; return }
                if draft.trimmingCharacters(in: .whitespacesAndNewlines) == text { draft = "" }
                deliver(text, on: mac, chat: chat, signing: signing, ticket: ticket, chatState: state)
            } catch let problem as ApprovalError {
                await show(problem)
            } catch APIError.unauthorized {
                sessionError = ApprovalError.revokedSentence
            } catch {
                sessionError = "Not sent: your Mac didn’t answer."
            }
        }
    }

    private func show(_ problem: ApprovalError) async {
        if problem.offersPairing { runner.forgetRefusal() }
        if problem != .cancelled { approvalProblem = problem }
        // A key that failed just now is off.
        approvalStatus = await APIClient.shared.approvalStatus()
    }

    /// The card's button. What may be sent is decided by the runner.
    private func allowWithFaceID(_ consent: CardConsent, whole: Bool) {
        guard !approving, !turnRunning, !sending, !openingChat, let chat = sessionId else { return }
        approving = true
        sessionError = nil
        let mac = WatchDraft.macChanges
        Task {
            defer { approving = false }
            do {
                let outcome = try await runner.approveFromCard(
                    consent, whole: whole, chat: chat, method: ApprovalCapability.method,
                    unlock: { try await APIClient.shared.unlockForApproval() })
                switch outcome {
                case .send(let approval, let ticket):
                    guard mac == WatchDraft.macChanges else { return }
                    deliver(approval.text, on: mac, chat: chat, signing: .always, ticket: ticket,
                            approval: approval, cardIds: BlockedActions.ids(consent.shown))
                case .moved:
                    sessionError = ChatConnection.chatMoved
                case .abandoned:
                    break
                }
            } catch let problem as ApprovalError {
                await show(problem)
            } catch APIError.unauthorized {
                sessionError = ApprovalError.revokedSentence
            } catch {
                sessionError = "Not sent: your Mac didn’t answer."
            }
        }
    }

    /// A message that never left goes back into the composer, ahead of
    /// anything typed since. The card's own words never do.
    private func giveBack(_ text: String, _ approval: ReplyApproval?, chat: String?) {
        guard approval == nil else { return }
        ComposerDraft.giveBack(text, to: chat, showing: sessionId, draft: &draft, others: &draftsBySession)
    }

    /// `chat` is the one that was checked: the message goes there and nowhere
    /// else, whatever becomes current a moment later.
    private func deliver(_ text: String, on mac: Int, chat: String?, signing: ApprovalSigningMode,
                         ticket: ApprovalTicket? = nil, approval: ReplyApproval? = nil,
                         chatState: String? = nil, cardIds: [String] = []) {
        sentCount += 1
        // A send starts a fresh turn: nothing running, lost or released before
        // it carries over.
        let privateMedia = isPrivateMedia
        Motion.animate(Motion.expand) {
            dispatch(.sent(text, approval: approval != nil, privateMedia: privateMedia))
        }
        let number = runner.lastSend
        // Ask iOS for the background grace window, so a lock or app switch
        // mid-reply doesn't sever the stream instantly. When the window runs
        // out the stream may die — the hub watch picks the turn up again.
        beginBackgroundGrace()
        Task {
            var sid: String?
            var received = false
            var accepted = false
            // The Mac changed under this send: it is over, and `giveBack` below
            // is never reached, so its words cannot land in a composer.
            @MainActor func movedOn() -> Bool {
                runner.macLeft(since: mac, send: number, unsent: approval == nil && !accepted ? text : nil,
                               privateMedia: privateMedia)
            }
            do {
                let resolved = if let chat { chat } else { try await resolveSession() }
                sid = resolved
                if browsingNonCurrent && resolved == sessionId {
                    // First send in a thread picked from History: it becomes
                    // the suite's current chat (best-effort; a coding session
                    // is refused with 422 and simply stays local).
                    browsingNonCurrent = false
                    if await MobileSession.makeCurrent(resolved) { currentChat.noteShown(resolved) }
                }
                if movedOn() { return }
                for try await delta in APIClient.shared.replyStream(text, sessionId: resolved, privateMedia: isPrivateMedia, signing: signing, ticket: ticket, approval: approval, chatState: chatState) {
                    if delta.accepted { accepted = true }
                    if movedOn() { return }
                    received = true
                    if delta.accepted {
                        runner.noteAccepted(chat: resolved, signed: signing == .always)
                        if approval == nil { WatchDraft.change { $0.sent(text, chat: resolved) } }
                    }
                    dispatch(.delta(delta), session: resolved)
                    if delta.awaitingApproval != nil { decisionTick += 1 }
                }
                // Finish (a Stop from the desktop arrives the same way): the
                // stored copy is fetched once and shown in one step.
                if movedOn() { return }
                dispatch(.finished, session: resolved)
                // (the background grace ends when the stored copy lands)
            } catch {
                if movedOn() { return }
                var refusal: String?
                if case APIError.daemon(let message)? = error as? APIError { refusal = message }
                if !received && ChatConnection.neverLeftPhone(error) {
                    // Offline before anything was sent: take the message back.
                    giveBack(text, approval, chat: sid)
                    dispatch(.notSent("Not sent: you're offline."), session: sid)
                } else if let problem = error as? ApprovalError {
                    // It had to be signed and could not be: nothing was sent.
                    giveBack(text, approval, chat: sid)
                    dispatch(.notSent("Not sent."), session: sid)
                    await show(problem)
                } else if error is ApprovalChallengeFailure {
                    giveBack(text, approval, chat: sid)
                    dispatch(.notSent("Not sent: your Mac didn’t answer."), session: sid)
                } else if ChatConnection.isLoss(error) {
                    // A severed connection is NOT a failed reply: the hub keeps
                    // running the turn. The model keeps holding, watches the hub
                    // and releases the tail only after 20 s without a connection.
                    dispatch(.connectionLost, session: sid)
                } else if !received, let refusal, let sid,
                          let handled = runner.refused(refusal, chat: sid, approval: approval != nil,
                                                       cardIds: cardIds, method: ApprovalCapability.method) {
                    // Nothing ran: the words stay the owner's.
                    giveBack(text, approval, chat: sid)
                    if handled == .moved {
                        await runner.reload(sid)
                        if sid == sessionId { sessionError = ChatConnection.chatMoved }
                    }
                } else if !received, let api = error as? APIError, sid == nil || !api.mayHaveArrived {
                    // Refused before it started.
                    giveBack(text, approval, chat: sid)
                    dispatch(.notSent(Self.describeChatFailure(error)), session: sid)
                } else {
                    // A 5xx may have come after the message was stored: the
                    // stored chat decides. Another chat on screen cannot be
                    // checked, so its words go back to it.
                    if !received, sid != sessionId { giveBack(text, approval, chat: sid) }
                    dispatch(.failed(Self.describeChatFailure(error)), session: sid)
                    return
                }
                endBackgroundGrace()
            }
        }
    }

    /// Cold-launch restore: adopt the persisted conversation (if one exists)
    /// and reconcile against anything that happened while the app was away.
    private func initialRestore() async {
        guard model.isEmpty, sessionId == nil,
              let id = notifications.savedSelection ?? MobileSession.persistedId else { return }
        browsingNonCurrent = id != currentChat.appliedId
        // Read and probe, then apply only if nothing happened meanwhile: a
        // quick first send must not be wiped by this late restore.
        await runner.restoreOnLaunch(id)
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

// The real hub calls behind the chat's turn runner.
extension ChatTurnServices {
    static let live = ChatTurnServices(
        readChat: { sid in
            let chat = try await APIClient.shared.readChat(sid)
            return (rows: chat.bubbles, isPrivate: chat.isPrivate, running: chat.running,
                    chatState: chat.chatState)
        },
        isRunning: { sid in
            do {
                for try await event in APIClient.shared.sessionEvents(sessionId: sid) {
                    if case .activeRequests(let ids) = event { return !ids.isEmpty }
                }
            } catch {}
            return false
        },
        events: { sid in
            AsyncThrowingStream { continuation in
                let work = Task {
                    do {
                        for try await event in APIClient.shared.sessionEvents(sessionId: sid) {
                            switch event {
                            case .activeRequests(let ids): continuation.yield(.running(!ids.isEmpty))
                            case .finished: continuation.yield(.finished)
                            case .errored(let message): continuation.yield(.errored(message))
                            }
                        }
                        continuation.finish()
                    } catch {
                        continuation.finish(throwing: error)
                    }
                }
                continuation.onTermination = { _ in work.cancel() }
            }
        },
        sleep: { seconds in try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000)) }
    )
}
