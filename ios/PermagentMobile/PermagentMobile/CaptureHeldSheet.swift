// The one prompt after a pairing change: "Send N earlier captures to this Mac?"
//
// Captures saved under a different Mac, or before the phone was paired, are HELD,
// never sent silently. This sheet shows each group with its own three choices.
// It is presented once per pairing change; if the owner closes it without
// choosing, the inbox keeps a banner that reopens it (never a modal at launch).

import SwiftUI

struct CaptureHeldSheet: View {
    @ObservedObject var drain: CaptureDrain
    @Environment(\.dismiss) private var dismiss
    @State private var confirmDelete: HeldGroup?

    private var total: Int { drain.heldCount }
    private var headline: String {
        "Send \(total) earlier capture\(total == 1 ? "" : "s") to this Mac?"
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text(headline).font(.brandTitle).foregroundStyle(ChatSurface.text)
                        .accessibilityAddTraits(.isHeader)
                    if let host = drain.hostName {
                        Text("Your Mac: \(host)").font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    }
                    ForEach(drain.held) { group in groupCard(group) }
                    Text("Nothing is sent until you choose Send. Keep on phone leaves a capture here for good; you can still send it later from its page.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
                .padding()
            }
            .background(ChatSurface.bg.ignoresSafeArea())
            .navigationTitle("Earlier captures")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) { Button("Not now") { dismiss() } }
            }
            .confirmationDialog(
                "Delete \(confirmDelete?.keys.count ?? 0) capture\(confirmDelete?.keys.count == 1 ? "" : "s")?",
                isPresented: Binding(get: { confirmDelete != nil }, set: { if !$0 { confirmDelete = nil } }),
                titleVisibility: .visible
            ) {
                Button("Delete", role: .destructive) {
                    if let group = confirmDelete { Task { await drain.delete(group.keys) } }
                    confirmDelete = nil
                }
                Button("Cancel", role: .cancel) { confirmDelete = nil }
            } message: {
                Text("They are removed from this iPhone and can't be recovered.")
            }
        }
        // Shown once per pairing change: from now on the inbox banner is the way back.
        .task { await drain.markPrompted() }
        .onChange(of: drain.held) { _, held in if held.isEmpty { dismiss() } }
        .tint(ChatSurface.spark)
    }

    private func groupCard(_ group: HeldGroup) -> some View {
        let n = group.keys.count
        return RaisedCard {
            // "Under an earlier pairing", not "for a different Mac": after an upgrade every
            // existing capture carries the stop-gap id of the SAME Mac's earlier pairing.
            Text(group.isUnbound ? "SAVED BEFORE THIS IPHONE WAS PAIRED" : "SAVED UNDER AN EARLIER PAIRING")
                .font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
            Text("\(n) capture\(n == 1 ? "" : "s")")
                .font(.brandHeadline).foregroundStyle(ChatSurface.text)
            HStack(spacing: 8) {
                choice("Send", fill: ChatSurface.spark, ink: ChatSurface.onSpark) { Task { await drain.send(group.keys) } }
                choice("Keep on phone", fill: ChatSurface.control, ink: ChatSurface.text) { Task { await drain.keepOnPhone(group.keys) } }
                choice("Delete", fill: ChatSurface.control, ink: Brand.danger) { confirmDelete = group }
            }
        }
        .accessibilityElement(children: .contain)
    }

    private func choice(_ title: String, fill: Color, ink: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title).font(.inter(13, weight: .semibold))
                .lineLimit(2).minimumScaleFactor(0.8).multilineTextAlignment(.center)
                .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize)
                .foregroundStyle(ink)
                .background(fill, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        .buttonStyle(.pressable)
    }
}
