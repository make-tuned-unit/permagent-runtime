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

struct YourMacCard: View {
    @EnvironmentObject var session: HubSession
    @StateObject private var link = HubLinkModel()
    @State private var showingRepair = false

    var body: some View {
        RaisedCard {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 14) {
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(ChatSurface.spark)
                        .frame(width: 36, height: 36)
                        .background(ChatSurface.control, in: Circle())
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Your Mac")
                            .font(.brandHeadline)
                            .foregroundStyle(ChatSurface.text)
                        // When the Mac can't be reached the status line already
                        // names the host; repeating it above would be noise.
                        if link.state == .connected || link.state == .checking || link.host == nil {
                            Text(link.host ?? "Not paired")
                                .font(.jetbrainsMono(12))
                                .foregroundStyle(ChatSurface.muted)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        statusLine
                    }
                    Spacer(minLength: 0)
                }
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Your Mac, \(link.host ?? "not paired"). \(statusText)")

                Button {
                    showingRepair = true
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "qrcode.viewfinder").font(.subheadline.weight(.semibold))
                        Text("Pair with your Mac again").font(.subheadline.weight(.semibold))
                        Spacer(minLength: 0)
                        Image(systemName: "chevron.right").font(.caption).foregroundStyle(ChatSurface.dim)
                    }
                    .foregroundStyle(link.state == .connected || link.state == .checking ? ChatSurface.text : ChatSurface.spark)
                    .padding(.horizontal, 14)
                    .frame(minHeight: DesignPolicy.controlSize)
                    .background(ChatSurface.control, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                }
                .buttonStyle(.pressable)
            }
        }
        .motion(Motion.enter, value: link.state)
        .task(id: session.pairingEpoch) { await link.refresh() }
        .sheet(isPresented: $showingRepair) {
            PairingView(repairing: true,
                        onCancel: { showingRepair = false },
                        onPaired: { showingRepair = false })
                .environmentObject(session)
        }
    }

    private var statusText: String {
        switch link.state {
        case .checking: "Checking"
        case .connected: "Connected"
        case .unreachable: "Can’t reach \(link.host ?? "your Mac")"
        case .rejected: "\(link.host ?? "Your Mac") no longer accepts this phone"
        }
    }

    private var statusLine: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(dot)
                .frame(width: 7, height: 7)
            Text(statusText)
                .font(link.state == .unreachable || link.state == .rejected ? .jetbrainsMono(12) : .brandCaption)
                .foregroundStyle(link.state == .connected || link.state == .checking ? ChatSurface.muted : Brand.danger)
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
