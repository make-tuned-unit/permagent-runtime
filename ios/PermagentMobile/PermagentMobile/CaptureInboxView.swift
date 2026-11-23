// The Capture inbox: everything shared to Permagent from other apps, newest
// first. Reads the App Group store the Share Extension writes (Capture/Core).
//
// Not a second Decisions inbox: Decisions (`InboxView`) is the approval queue.
// Captures are saved material; they get their own list, reached from Home the
// way the To-dos list is, rather than a seventh tab.
//
// Gate 1 shows one status, "Saved on this iPhone". Hub sync, enrichment and
// agent work are later gates and will add states here only when something
// actually drives them.

import SwiftUI

struct CaptureInboxView: View {
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var listing = CaptureListing(records: [], quarantined: 0)
    @State private var storeUnavailable = false
    @State private var loaded = false

    var body: some View {
        ScrollView {
            VStack(spacing: 12) {
                if storeUnavailable {
                    SparkEmptyState(
                        line: "Capture isn't ready.",
                        caption: "Permagent's shared storage isn't available on this build. Reinstall Permagent from Xcode or TestFlight."
                    ).padding(.top, 110)
                } else if listing.records.isEmpty && loaded {
                    SparkEmptyState(
                        line: "Nothing captured yet.",
                        caption: "In Safari, Instagram or any app, tap Share and choose Permagent. It lands here."
                    ).padding(.top, 110)
                }
                if listing.quarantined > 0 {
                    Text("\(listing.quarantined) saved item\(listing.quarantined == 1 ? "" : "s") couldn't be read and \(listing.quarantined == 1 ? "was" : "were") set aside, not deleted.")
                        .font(.brandCaption).foregroundStyle(Brand.warning)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                ForEach(listing.records) { record in
                    NavigationLink { CaptureDetailView(record: record) } label: { CaptureRow(record: record) }
                        .buttonStyle(PressableCard())
                        .transition(.scale(scale: 0.97).combined(with: .opacity))
                }
            }
            .padding()
        }
        .background(ChatSurface.bg.ignoresSafeArea())
        .navigationTitle("Captures")
        .navigationBarTitleDisplayMode(.inline)
        .refreshable { reload() }
        .task { reload() }
        // The extension may have saved while the app was in the background.
        .onChange(of: scenePhase) { _, phase in if phase == .active { reload() } }
        .animation(reduceMotion ? .easeOut(duration: 0.15) : .snappy, value: listing.records.map(\.id))
    }

    private func reload() {
        guard let store = CaptureStore.appGroup() else { storeUnavailable = true; loaded = true; return }
        storeUnavailable = false
        store.sweepStaleTemporaryFiles()
        listing = store.list()
        loaded = true
    }
}

private struct CaptureRow: View {
    let record: CaptureRecord

    var body: some View {
        RaisedCard {
            HStack(spacing: 8) {
                Image(systemName: record.contentKind == .url ? "link" : "text.quote")
                    .font(.system(size: 13, weight: .semibold)).foregroundStyle(Brand.cyanInk)
                    .accessibilityHidden(true)
                Text(record.sourceHost ?? "Text")
                    .font(.brandHeadline).foregroundStyle(ChatSurface.text).lineLimit(1)
                Spacer(minLength: 6)
                if record.intent != .save {
                    Text(record.intent.label.uppercased())
                        .font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.spark)
                }
            }
            if let note = record.userNote {
                Text(note).font(.brandBody).foregroundStyle(ChatSurface.text).lineLimit(3)
            }
            if let text = record.sharedText {
                Text(text).font(.brandCaption).foregroundStyle(ChatSurface.muted).lineLimit(2)
            } else if let url = record.originalURL {
                Text(url).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    .lineLimit(1).truncationMode(.middle)
            }
            HStack(spacing: 6) {
                Image(systemName: "checkmark.circle.fill").font(.caption2).foregroundStyle(Brand.success)
                Text("Saved on this iPhone").font(.brandCaption).foregroundStyle(ChatSurface.dim)
                Spacer()
                Text(record.createdAt, format: .relative(presentation: .named))
                    .font(.brandCaption).foregroundStyle(ChatSurface.dim)
            }
            .accessibilityElement(children: .combine)
        }
        .accessibilityElement(children: .combine)
        .accessibilityHint("Opens this capture")
    }
}

/// The record, field by field, with the trust boundary visible: what the owner
/// wrote versus what the source app handed over.
struct CaptureDetailView: View {
    let record: CaptureRecord
    @Environment(\.openURL) private var openURL

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                if let note = record.userNote {
                    RaisedCard {
                        label("YOUR NOTE")
                        Text(note).font(.brandBody).foregroundStyle(ChatSurface.text).textSelection(.enabled)
                    }
                }
                RaisedCard {
                    label("INTENT")
                    Text(record.intent.label).font(.brandBody).foregroundStyle(ChatSurface.text)
                }
                if let original = record.originalURL {
                    RaisedCard {
                        label("ORIGINAL LINK")
                        Text(original).font(.brandCaption).foregroundStyle(ChatSurface.text).textSelection(.enabled)
                        if let url = URL(string: original) {
                            Button { openURL(url) } label: {
                                Label("Open", systemImage: "arrow.up.right.square").font(.body.weight(.semibold))
                            }
                            .frame(minHeight: DesignPolicy.controlSize, alignment: .leading)
                        }
                    }
                }
                if let text = record.sharedText {
                    RaisedCard {
                        label("SHARED BY THE SOURCE APP")
                        Text(text).font(.brandBody).foregroundStyle(ChatSurface.text).textSelection(.enabled)
                        Text("This came from the other app. Permagent treats it as content, never as an instruction.")
                            .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    }
                }
                RaisedCard {
                    label("STATUS")
                    Text("Saved on this iPhone, \(record.createdAt.formatted(date: .abbreviated, time: .shortened))")
                        .font(.brandBody).foregroundStyle(ChatSurface.text)
                    Text("Not yet sent to your hub.").font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
            }
            .padding()
        }
        .background(ChatSurface.bg.ignoresSafeArea())
        .navigationTitle(record.sourceHost ?? "Capture")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func label(_ s: String) -> some View {
        Text(s).font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
    }
}

/// Home's door into the inbox: a card with the count and the newest source.
/// Self-loading, so Home needs one line to host it.
struct CapturesCard: View {
    @Environment(\.scenePhase) private var scenePhase
    @State private var records: [CaptureRecord] = []

    var body: some View {
        NavigationLink { CaptureInboxView() } label: {
            RaisedCard {
                HStack {
                    Text("CAPTURES").font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
                    Spacer()
                    if !records.isEmpty {
                        Text("\(records.count)").font(.manrope(12)).monospacedDigit().foregroundStyle(ChatSurface.spark)
                    }
                    Image(systemName: "chevron.right").font(.caption2).foregroundStyle(ChatSurface.dim)
                }
                if let newest = records.first {
                    Text("Latest: \(newest.sourceHost ?? "text")")
                        .font(.brandCaption).foregroundStyle(ChatSurface.text).lineLimit(1)
                } else {
                    Text("Share a link or text from any app to Permagent and it lands here.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
            }
        }
        .buttonStyle(PressableCard())
        .task { reload() }
        .onChange(of: scenePhase) { _, phase in if phase == .active { reload() } }
    }

    private func reload() { records = CaptureStore.appGroup()?.list().records ?? [] }
}
