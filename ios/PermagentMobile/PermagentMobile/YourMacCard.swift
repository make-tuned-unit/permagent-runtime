// "Your Mac" — the paired hub's host and whether it answers right now, plus the
// way back in when it doesn't: pair again WITHOUT unpairing first. The token is
// never shown; the address is the host only.

import SwiftUI

@MainActor
final class HubLinkModel: ObservableObject {
    enum State: Equatable { case checking, connected, unreachable, rejected }
    @Published private(set) var host: String?
    @Published private(set) var state: State = .checking

    func refresh() async {
        #if DEBUG
        if let sample = DesignPreview.hubLinkSample {
            host = sample.host
            state = sample.connected ? .connected : .unreachable
            return
        }
        #endif
        let config = await APIClient.shared.currentConfig()
        host = config.flatMap { HubAddress.displayHost(for: $0.baseURL) }
        if state != .connected { state = .checking }
        switch await APIClient.shared.probeHealth() {
        case .online: state = .connected
        case .unreachable: state = .unreachable
        case .rejected: state = .rejected
        }
    }
}

private struct ApprovalRefresh: Equatable {
    let epoch: Int
    let active: Bool
}

struct YourMacCard: View {
    @EnvironmentObject var session: HubSession
    @StateObject private var link = HubLinkModel()
    @State private var showingRepair = false
    @State private var approval: APIClient.ApprovalStatus?
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        RaisedCard {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 14) {
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Brand.cyanInk)
                        .frame(width: 36, height: 36)
                        .background(ChatSurface.control, in: Circle())
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Your Mac")
                            .font(.brandHeadline)
                            .foregroundStyle(ChatSurface.text)
                        statusLine
                        // The full address, quiet, on one line (never wraps mid-word).
                        Text(link.host ?? "Not paired")
                            .font(.brandCaption)
                            .foregroundStyle(ChatSurface.dim)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                    Spacer(minLength: 0)
                }
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Your Mac, \(link.host ?? "not paired"). \(spokenStatus)")

                if let approval {
                    ApprovalStatusRow(status: approval)
                        .transition(.enterScaleFade)
                }

                Button {
                    showingRepair = true
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "qrcode.viewfinder").font(.subheadline.weight(.semibold))
                        Text("Pair with your Mac again").font(.subheadline.weight(.semibold))
                        Spacer(minLength: 0)
                        Image(systemName: "chevron.right").font(.caption).foregroundStyle(ChatSurface.dim)
                    }
                    .foregroundStyle(link.state == .connected || link.state == .checking ? ChatSurface.text : Brand.cyanInk)
                    .padding(.horizontal, 14)
                    .frame(minHeight: DesignPolicy.controlSize)
                    .background(ChatSurface.control, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                }
                .buttonStyle(.pressable)
            }
        }
        .motion(Motion.enter, value: link.state)
        .motion(Motion.enter, value: approval)
        .task(id: session.pairingEpoch) { await link.refresh() }
        // Again on return, in case Face ID was turned on or off in Settings.
        .task(id: ApprovalRefresh(epoch: session.pairingEpoch, active: scenePhase == .active)) {
            #if DEBUG
            if let sample = DesignPreview.approvalSample {
                approval = sample
                return
            }
            #endif
            approval = await APIClient.shared.approvalStatus()
        }
        .sheet(isPresented: $showingRepair) {
            PairingView(repairing: true,
                        onCancel: { showingRepair = false },
                        onPaired: { showingRepair = false })
                .environmentObject(session)
        }
    }

    /// First DNS label ("my-mac"); the full host is on the line below.
    private var shortName: String? {
        link.host.flatMap { $0.split(separator: ".").first.map(String.init) }
    }

    /// Spoken label keeps the full host.
    private var spokenStatus: String {
        switch link.state {
        case .checking, .connected: statusText
        case .unreachable: "Can’t reach \(link.host ?? "your Mac")"
        case .rejected: "\(link.host ?? "Your Mac") no longer accepts this phone"
        }
    }

    private var statusText: String {
        switch link.state {
        case .checking: "Checking"
        case .connected: "Connected"
        case .unreachable: "Can’t reach \(shortName ?? "your Mac")"
        case .rejected: "\(shortName ?? "Your Mac") no longer accepts this phone"
        }
    }

    private var statusLine: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(dot)
                .frame(width: 7, height: 7)
            Text(statusText)
                .font(.brandCaption)
                .foregroundStyle(ChatSurface.muted)
                .lineLimit(1)
                .truncationMode(.middle)
        }
    }

    private var dot: Color {
        switch link.state {
        case .checking: Brand.textMuted
        case .connected: Brand.cyanInk
        case .unreachable, .rejected: Brand.danger
        }
    }
}
