// What the owner sees of Face ID approvals: the card under a reply, the one
// sentence when this phone cannot approve, and the status row in "Your Mac".

import SwiftUI

extension ApprovalError {
    /// What the screen says. Nil for a cancel.
    var sentence: String? {
        let method = ApprovalCapability.method
        return switch self {
        case .cancelled: nil
        case .needsPairing: "Pair this iPhone again from your Mac to approve with \(method)."
        case .noBiometrics: "Turn on \(method) for Permagent in Settings, then pair this iPhone again from your Mac."
        case .locked: "\(method) is locked. Unlock your iPhone with your passcode, then try again."
        case .lapsed: "Your \(method) check ended. Tap again to approve."
        case .refused: Self.refusedSentence
        case .revoked: Self.revokedSentence
        }
    }
}

enum ApprovalCopy {
    static func symbol(_ method: String) -> String { method == "Touch ID" ? "touchid" : "faceid" }

    static func cardTitle(agent: String) -> String { "\(agent) needs your OK to make changes" }
}

/// Shown under a reply when a tool waited for the owner.
struct OwnerPresenceCard: View {
    let agent: String
    /// What would be allowed, already cleaned.
    let actions: [BlockedAction]
    let status: APIClient.ApprovalStatus?
    var method = ApprovalCapability.method
    let busy: Bool
    /// The reply is still running: more may arrive, so nothing can be allowed.
    var replyRunning = false
    /// False when the Mac cannot check which chat, or part of it is not shown.
    var wholeOffered = true
    /// This turn holds a message the owner cannot see.
    var unshown = false
    /// Gets what is on screen and what was opened; true for the whole request.
    let allow: (CardConsent, Bool) -> Void
    let pairAgain: () -> Void
    /// Design preview only: draws the list already opened.
    var startsOpen = false
    /// What the owner opened. A different list or row starts closed again.
    @State private var opened: [BlockedAction]?
    @State private var openedRows: [BlockedAction] = []

    private var hidden: Int { BlockedActions.hidden(actions, opened: opened) }
    private var unseen: Bool {
        BlockedActions.unseen(actions, openedList: opened, openedRows: openedRows)
    }
    private var anyIds: Bool { !BlockedActions.ids(actions).isEmpty }
    private var consent: CardConsent {
        CardConsent(shown: actions, openedList: opened, openedRows: openedRows)
    }

    var body: some View {
        RaisedCard {
            VStack(alignment: .leading, spacing: 14) {
                Label {
                    Text(ApprovalCopy.cardTitle(agent: agent))
                        .font(.brandHeadline)
                        .foregroundStyle(ChatSurface.text)
                        .fixedSize(horizontal: false, vertical: true)
                } icon: {
                    Image(systemName: "lock.shield")
                        .foregroundStyle(ChatSurface.spark)
                        .accessibilityHidden(true)
                }
                .accessibilityAddTraits(.isHeader)

                list

                switch status {
                case .ready:
                    // Nothing is allowed that has not been on screen.
                    if unseen {
                        Text("Show everything to allow.")
                            .font(.brandCaption)
                            .foregroundStyle(ChatSurface.muted)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    let off = busy || replyRunning || unseen
                    VStack(spacing: 4) {
                        if anyIds {
                            button(busy ? "Waiting…" : "Allow with \(method)",
                                   symbol: ApprovalCopy.symbol(method), off: off) { allow(consent, false) }
                                .disabled(off)
                        }
                        if wholeOffered {
                        Button { allow(consent, true) } label: {
                            Text("Allow the whole request")
                                .font(.subheadline.weight(.semibold))
                                .multilineTextAlignment(.center)
                                .foregroundStyle(off ? ChatSurface.muted : ChatSurface.text)
                                .padding(.vertical, 8)
                                .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.pressable)
                        .disabled(off)
                        .accessibilityHint("\(agent) can make any change this request needs.")
                        } else {
                            if unshown {
                                note("A message here can’t be shown, so the whole request can’t be allowed.")
                            }
                            if !anyIds { note("Review this on your Mac.") }
                        }
                    }
                case .needsPairing:
                    explanation(.needsPairing)
                    button("Pair again", symbol: "qrcode.viewfinder", action: pairAgain)
                case .unavailable:
                    explanation(.noBiometrics)
                case nil:
                    EmptyView()
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .motion(Motion.enter, value: busy)
        .motion(Motion.expand, value: status)
        .motion(Motion.expand, value: opened)
        .motion(Motion.expand, value: actions)
        .motion(Motion.expand, value: openedRows)
        .onAppear { if startsOpen { opened = actions; openedRows = actions } }
    }

    private func row(_ action: BlockedAction) -> some View {
        let folded = BlockedActions.folds(action) && !openedRows.contains(action)
        return VStack(alignment: .leading, spacing: 6) {
            // `verbatim`: no markdown, no links. Only a long row folds, and
            // then nothing can be allowed until it is opened.
            Text(verbatim: action.display)
                .font(.subheadline)
                .foregroundStyle(ChatSurface.text)
                .lineLimit(folded ? 6 : nil)
                .fixedSize(horizontal: false, vertical: true)
                .environment(\.layoutDirection, .leftToRight)
                .accessibilityLabel(action.countLabel.map { "\(action.line), \($0)" } ?? action.line)
            if let count = action.countLabel {
                Label(count, systemImage: "repeat")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(ChatSurface.text)
                    // Already read with the line above.
                    .accessibilityHidden(true)
            }
            if action.stripped { note(BlockedActions.strippedNote) }
            if anyIds && action.ids.isEmpty { note("Only with the whole request") }
            if folded {
                Button { openedRows.append(action) } label: {
                    Label("Show all", systemImage: "chevron.down")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(ChatSurface.text)
                        .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.pressable)
                .accessibilityHint("Shows the whole change")
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(ChatSurface.control, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .transition(.enterScaleFade)
    }

    private func note(_ text: String) -> some View {
        Text(text)
            .font(.brandCaption)
            .foregroundStyle(ChatSurface.muted)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var list: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(actions.dropLast(hidden), id: \.self) { row($0) }
            if hidden > 0 {
                Button { opened = actions } label: {
                    Label("and \(hidden) more", systemImage: "chevron.down")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(ChatSurface.text)
                        .padding(.horizontal, 12)
                        .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.pressable)
                .accessibilityHint("Shows the full list")
            }
        }
        .clipped()
    }

    private func explanation(_ problem: ApprovalError) -> some View {
        Text(problem.sentence ?? "")
            .font(.brandCaption)
            .foregroundStyle(ChatSurface.muted)
            .fixedSize(horizontal: false, vertical: true)
    }

    /// Off is drawn in quiet colours, not faded, so it stays readable in dark.
    private func button(_ title: String, symbol: String, off: Bool = false,
                        action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(title, systemImage: symbol)
                .font(.headline)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize)
                .foregroundStyle(off ? ChatSurface.muted : ChatSurface.onSpark)
                .background(off ? ChatSurface.control : ChatSurface.spark, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        .buttonStyle(.pressable)
    }
}

/// "Can this iPhone approve?", in the Your Mac section.
struct ApprovalStatusRow: View {
    let status: APIClient.ApprovalStatus
    var method = ApprovalCapability.method

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: ApprovalCopy.symbol(method))
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(status == .ready ? Brand.cyanInk : ChatSurface.dim)
                .frame(width: 36, height: 36)
                .background(ChatSurface.control, in: Circle())
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                Text("Approve with \(method)")
                    .font(.brandHeadline)
                    .foregroundStyle(ChatSurface.text)
                Text(detail)
                    .font(.brandCaption)
                    .foregroundStyle(ChatSurface.muted)
            }
            .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
        }
        .frame(minHeight: DesignPolicy.controlSize)
        .accessibilityElement(children: .combine)
    }

    private var detail: String {
        switch status {
        case .ready: "On for this iPhone"
        case .needsPairing: "Off. Pair again from your Mac to turn it on."
        case .unavailable: "Off. Set up \(method) for Permagent in Settings."
        }
    }
}

/// One sentence, and the way to fix it, when an approval cannot be given.
private struct ApprovalPrompt: ViewModifier {
    @Binding var problem: ApprovalError?
    @EnvironmentObject private var hub: HubSession
    @State private var pairing = false

    func body(content: Content) -> some View {
        // Its own anchor, so it never competes with the screen's other alerts
        // and sheets.
        content.background {
            Color.clear
                .alert(
                    problem?.sentence ?? "",
                    isPresented: Binding(get: { problem != nil }, set: { if !$0 { problem = nil } }),
                    presenting: problem
                ) { shown in
                    if shown.offersPairing {
                        Button("Pair again") { pairing = true }
                        Button("Not now", role: .cancel) {}
                    } else {
                        Button("OK", role: .cancel) {}
                    }
                }
                .sheet(isPresented: $pairing) {
                    PairingView(repairing: true,
                                onCancel: { pairing = false },
                                onPaired: { pairing = false })
                        .environmentObject(hub)
                }
        }
    }
}

/// In the composer while a Face ID check is live. A tap ends it.
struct ChangesAllowedChip: View {
    let end: () -> Void

    var body: some View {
        Button(action: end) {
            HStack(spacing: 6) {
                Image(systemName: "lock.open.fill")
                Text("Changes allowed")
                Image(systemName: "xmark")
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(ChatSurface.muted)
            }
            .font(.footnote.weight(.semibold))
            .foregroundStyle(ChatSurface.text)
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .frame(minHeight: DesignPolicy.controlSize)
            .background(ChatSurface.control, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.pressable)
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel("Changes allowed")
        .accessibilityHint("Ends it now.")
        .accessibilityAction(.default, end)
    }
}

/// Stands where a message is that this screen cannot show.
struct UndrawableMessageRow: View {
    let label: ChatBubble.Label
    /// Dashed only for what the owner was not shown from another device.
    let unshown: Bool
    let mine: Bool

    var body: some View {
        MessageLabel(label: label)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous)
                .strokeBorder(ChatSurface.muted.opacity(0.45),
                              style: StrokeStyle(lineWidth: 1, dash: unshown ? [4, 3] : [])))
            .frame(maxWidth: .infinity, alignment: mine ? .trailing : .leading)
            .accessibilityElement(children: .combine)
    }
}

/// What of a message is not drawn.
struct MessageLabel: View {
    let label: ChatBubble.Label

    var body: some View {
        Label(label.rawValue, systemImage: label == .picture ? "photo" : "eye.slash")
            .font(.brandCaption)
            .foregroundStyle(ChatSurface.muted)
            .fixedSize(horizontal: false, vertical: true)
    }
}

extension View {
    func approvalPrompt(_ problem: Binding<ApprovalError?>) -> some View {
        modifier(ApprovalPrompt(problem: problem))
    }
}

#if DEBUG
extension DesignPreview {
    /// `--approval-state=ready|pair|unavailable` picks the settings row in the
    /// Control preview (no Keychain, no Face ID).
    static var approvalSample: APIClient.ApprovalStatus? {
        guard enabled else { return nil }
        let value = ProcessInfo.processInfo.arguments.first { $0.hasPrefix("--approval-state=") }
            .map { String($0.dropFirst("--approval-state=".count)) }
        return switch value {
        case "pair": .needsPairing
        case "unavailable": .unavailable
        default: .ready
        }
    }
}
#endif
