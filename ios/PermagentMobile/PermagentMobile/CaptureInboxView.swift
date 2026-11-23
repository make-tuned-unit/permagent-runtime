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
    /// True when opened from the pairing screen: the phone has no Mac yet, and
    /// the list says so.
    var localOnly = false
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var listing = CaptureListing(records: [], quarantined: 0)
    @State private var setAside = 0
    @State private var storeUnavailable = false
    @State private var loaded = false
    @State private var confirmDeleteAll = false
    @State private var deleteFailed = 0

    var body: some View {
        ScrollView {
            VStack(spacing: 12) {
                if localOnly {
                    HStack(spacing: 8) {
                        Image(systemName: "iphone").foregroundStyle(Brand.cyanInk).accessibilityHidden(true)
                        Text(CaptureInboxContext.unpairedBanner)
                            .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        Spacer(minLength: 0)
                    }
                    .accessibilityElement(children: .combine)
                }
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
                if deleteFailed > 0 {
                    notice("\(deleteFailed) item\(deleteFailed == 1 ? "" : "s") couldn't be deleted. Try again.")
                }
                if listing.unreadable > 0 {
                    notice("\(listing.unreadable) saved item\(listing.unreadable == 1 ? "" : "s") can't be read right now, possibly because the phone was only just unlocked. Pull down to try again.")
                }
                if setAside > 0 {
                    notice("\(setAside) saved item\(setAside == 1 ? "" : "s") couldn't be understood and \(setAside == 1 ? "was" : "were") set aside, not deleted.")
                }
                ForEach(listing.records) { record in
                    NavigationLink { CaptureDetailView(record: record) } label: { CaptureRow(record: record) }
                        .buttonStyle(CapturePressStyle())
                        .transition(CaptureMotion.enterTransition(reduceMotion: reduceMotion))
                }
            }
            .padding()
        }
        .background(ChatSurface.bg.ignoresSafeArea())
        .navigationTitle("Captures")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if !listing.records.isEmpty || setAside > 0 {
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        Button("Delete all captures…", systemImage: "trash", role: .destructive) { confirmDeleteAll = true }
                    } label: {
                        Image(systemName: "ellipsis.circle")
                            .frame(minWidth: DesignPolicy.controlSize, minHeight: DesignPolicy.controlSize)
                    }
                    .accessibilityLabel("More")
                }
            }
        }
        .confirmationDialog(
            "Delete all captures?",
            isPresented: $confirmDeleteAll, titleVisibility: .visible
        ) {
            Button("Delete all", role: .destructive) { Task { await deleteAll() } }
            Button("Cancel", role: .cancel) {}
        } message: {
            // Counts everything that will go, including items set aside.
            let total = listing.records.count + setAside
            Text("This removes \(total) item\(total == 1 ? "" : "s") from this iPhone\(setAside > 0 ? ", including \(setAside) set aside" : "") and can't be undone.")
        }
        .refreshable { await reload() }
        .task { await reload() }
        // The extension may have saved while the app was in the background.
        .onChange(of: scenePhase) { _, phase in if phase == .active { Task { await reload() } } }
        .animation(reduceMotion ? .easeOut(duration: 0.15) : .snappy, value: listing.records.map(\.id))
    }

    private func notice(_ text: String) -> some View {
        Text(text).font(.brandCaption).foregroundStyle(Brand.warning)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityElement(children: .combine)
    }

    private func deleteAll() async {
        let failed = await Task.detached(priority: .userInitiated) {
            CaptureStore.appGroup()?.deleteAll().failed ?? 0
        }.value
        deleteFailed = failed
        await reload()
    }

    /// Reading and decoding happen off the main actor; only the result is published here.
    private func reload() async {
        let result: (CaptureListing, Int)? = await Task.detached(priority: .userInitiated) {
            guard let store = CaptureStore.appGroup() else { return nil }
            store.recoverTemporaryFiles()
            let listing = store.list()
            return (listing, store.quarantinedCount)
        }.value
        guard let (listing, aside) = result else { storeUnavailable = true; loaded = true; return }
        storeUnavailable = false
        self.listing = listing
        setAside = aside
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
                if let quoted = record.quotedText {
                    RaisedCard {
                        label("COMMENT YOU PASTED")
                        Text(quoted).font(.brandBody).foregroundStyle(ChatSurface.text).textSelection(.enabled)
                        Text("You pasted this from another app. It is someone else's text, kept apart from your note, and never treated as an instruction.")
                            .font(.brandCaption).foregroundStyle(ChatSurface.muted)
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
/// Self-loading and strictly read-only (it never quarantines or recovers
/// anything), so Home needs one line to host it. It does not read every
/// capture: a count of files and one decode.
struct CapturesCard: View {
    @Environment(\.scenePhase) private var scenePhase
    @State private var count = 0
    @State private var newestHost: String?
    @State private var setAside = 0

    var body: some View {
        NavigationLink { CaptureInboxView() } label: {
            RaisedCard {
                HStack {
                    Text("CAPTURES").font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
                    Spacer()
                    if count > 0 {
                        Text("\(count)").font(.manrope(12)).monospacedDigit().foregroundStyle(ChatSurface.spark)
                    }
                    Image(systemName: "chevron.right").font(.caption2).foregroundStyle(ChatSurface.dim)
                }
                if count > 0 {
                    Text("Latest: \(newestHost ?? "text")")
                        .font(.brandCaption).foregroundStyle(ChatSurface.text).lineLimit(1)
                } else {
                    Text("Share a link or text from any app to Permagent and it lands here.")
                        .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
                if setAside > 0 {
                    Text("\(setAside) set aside, open to review")
                        .font(.brandCaption).foregroundStyle(Brand.warning)
                }
            }
        }
        .buttonStyle(CapturePressStyle())
        .task { await reload() }
        .onChange(of: scenePhase) { _, phase in if phase == .active { Task { await reload() } } }
    }

    private func reload() async {
        let result = await Task.detached(priority: .utility) { () -> (Int, String?, Int)? in
            guard let store = CaptureStore.appGroup() else { return nil }
            let s = store.summary()
            return (s.count, s.newest?.sourceHost, store.quarantinedCount)
        }.value
        guard let (c, host, aside) = result else { return }
        count = c; newestHost = host; setAside = aside
    }
}

/// The way into the Capture inbox before the phone is paired. It sits at the
/// bottom edge of the pairing screen (`RootView` adds it with
/// `safeAreaInset`); the pairing flow itself is untouched.
struct UnpairedCapturesEntry: View {
    @Environment(\.scenePhase) private var scenePhase
    @State private var count = 0
    @State private var open = false

    var body: some View {
        Button { open = true } label: {
            HStack(spacing: 8) {
                Image(systemName: "tray.and.arrow.down").accessibilityHidden(true)
                Text(CaptureInboxContext.unpairedEntryTitle(count: count)).font(.brandBody)
                Image(systemName: "chevron.right").font(.caption2).accessibilityHidden(true)
            }
            .foregroundStyle(ChatSurface.muted)
            .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize)
        }
        .buttonStyle(CapturePressStyle())
        .accessibilityHint("Opens what you saved from other apps. It is on this iPhone only.")
        .padding(.bottom, 4)
        .sheet(isPresented: $open) {
            NavigationStack {
                CaptureInboxView(localOnly: true)
                    .toolbar { ToolbarItem(placement: .topBarLeading) { Button("Done") { open = false } } }
            }
            .tint(ChatSurface.spark)
        }
        .task { await reload() }
        .onChange(of: scenePhase) { _, phase in if phase == .active { Task { await reload() } } }
        .onChange(of: open) { _, isOpen in if !isOpen { Task { await reload() } } }
    }

    private func reload() async {
        count = await Task.detached(priority: .utility) { CaptureStore.appGroup()?.summary().count ?? 0 }.value
    }
}
