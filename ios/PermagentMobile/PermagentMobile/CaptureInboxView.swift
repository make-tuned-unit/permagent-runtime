// The Capture inbox: everything shared to Permagent from other apps, newest
// first. Reads the App Group store the Share Extension writes (Capture/Core).
//
// Not a second Decisions inbox: Decisions (`InboxView`) is the approval queue.
// Captures are saved material; they get their own list, reached from Home the
// way the To-dos list is, rather than a seventh tab.
//
// Each capture reads Saved on this iPhone -> On your Mac. The states in between
// are real: Sending, Couldn't reach your Mac (retrying), Waiting for your choice
// (held after a pairing change), On this iPhone only (kept on the phone), and
// Your Mac couldn't accept this. Nothing is deleted by syncing.

import SwiftUI

struct CaptureInboxView: View {
    /// True when opened from the pairing screen: the phone has no Mac yet, and
    /// the list says so.
    var localOnly = false
    @Environment(\.scenePhase) private var scenePhase
    @State private var listing = CaptureListing(records: [], quarantined: 0)
    @State private var setAside = 0
    @State private var storeUnavailable = false
    @State private var loaded = false
    @State private var confirmDeleteAll = false
    @State private var deleteFailed = 0
    @State private var states: [UUID: CaptureSyncState] = [:]
    @State private var current: CurrentHub?
    @State private var showHeld = false
    @ObservedObject private var drain = CaptureDrain.shared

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
                if !localOnly && drain.heldCount > 0 {
                    Button { showHeld = true } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "tray.full").accessibilityHidden(true)
                            Text("\(drain.heldCount) earlier capture\(drain.heldCount == 1 ? " is" : "s are") held. Review")
                                .font(.brandCaption.weight(.semibold))
                            Spacer(minLength: 0)
                            Image(systemName: "chevron.right").font(.caption2).accessibilityHidden(true)
                        }
                        .foregroundStyle(Brand.cyanInk)
                        .padding(14)
                        .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize, alignment: .leading)
                        .background(ChatSurface.control, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    }
                    .buttonStyle(.pressable)
                    .accessibilityHint("Choose whether to send them to this Mac, keep them on the phone, or delete them")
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
                    NavigationLink { CaptureDetailView(record: record, localOnly: localOnly) } label: {
                        CaptureRow(record: record, status: status(for: record))
                    }
                        .buttonStyle(.pressable)
                        .transition(.enterScaleFade)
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
        .refreshable { await reload(); if !localOnly { drain.requestDrain() } }
        .task { await reload() }
        // A drain finished or the owner chose something: re-read what each capture says.
        .onChange(of: drain.revision) { _, _ in Task { await reload() } }
        .sheet(isPresented: $showHeld) { CaptureHeldSheet(drain: drain) }
        // The extension may have saved while the app was in the background.
        .onChange(of: scenePhase) { _, phase in if phase == .active { Task { await reload() } } }
        .motion(Motion.expand, value: listing.records.map(\.id))
    }

    private func status(for record: CaptureRecord) -> CaptureSyncStatus {
        CaptureSyncStatus.status(record: record, state: states[record.idempotencyKey] ?? CaptureSyncState(),
                                 current: localOnly ? nil : current)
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
        let result: (CaptureListing, Int, [UUID: CaptureSyncState])? = await Task.detached(priority: .userInitiated) {
            guard let store = CaptureStore.appGroup() else { return nil }
            store.recoverTemporaryFiles()
            let listing = store.list()
            return (listing, store.quarantinedCount, CaptureSyncStore(root: store.root).all())
        }.value
        guard let (listing, aside, states) = result else { storeUnavailable = true; loaded = true; return }
        storeUnavailable = false
        self.listing = listing
        self.states = states
        // The pairing comes from the Keychain, never from the App Group marker.
        if case .found(let config) = KeychainStore.loadResult() { current = CurrentHub(config: config) } else { current = nil }
        setAside = aside
        loaded = true
    }
}

private struct CaptureRow: View {
    let record: CaptureRecord
    let status: CaptureSyncStatus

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
                Image(systemName: CaptureStatusStyle.symbol(status)).font(.caption2)
                    .foregroundStyle(CaptureStatusStyle.tint(status)).accessibilityHidden(true)
                Text(status.label).font(.brandCaption).foregroundStyle(ChatSurface.dim)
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

/// The icon and colour for a sync status. Colour is never the only cue: every
/// status also has its own words.
enum CaptureStatusStyle {
    static func symbol(_ s: CaptureSyncStatus) -> String {
        switch s {
        case .onYourMac: "checkmark.circle.fill"
        case .savedOnPhone, .localOnly: "iphone"
        case .sending: "arrow.up.circle"
        case .retrying: "arrow.triangle.2.circlepath"
        case .held: "tray.full"
        case .rejected: "exclamationmark.triangle.fill"
        }
    }
    static func tint(_ s: CaptureSyncStatus) -> Color {
        switch s {
        case .onYourMac: Brand.success
        case .retrying, .held: Brand.warning
        case .rejected: Brand.danger
        default: Brand.textMuted
        }
    }
}

/// The record, field by field, with the trust boundary visible: what the owner
/// wrote versus what the source app handed over.
struct CaptureDetailView: View {
    let record: CaptureRecord
    var localOnly = false
    @Environment(\.openURL) private var openURL
    @ObservedObject private var drain = CaptureDrain.shared
    @State private var state = CaptureSyncState()
    @State private var current: CurrentHub?
    @State private var confirmSend = false

    private var status: CaptureSyncStatus {
        CaptureSyncStatus.status(record: record, state: state, current: localOnly ? nil : current)
    }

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
                    Label(status.label, systemImage: CaptureStatusStyle.symbol(status))
                        .font(.brandBody).foregroundStyle(ChatSurface.text)
                    Text(statusDetail).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    if case .localOnly = status {
                        Button { confirmSend = true } label: {
                            Text("Send to this Mac…").font(.body.weight(.semibold))
                                .frame(minHeight: DesignPolicy.controlSize, alignment: .leading)
                        }
                    }
                    if case .retrying = status {
                        Button { drain.requestDrain() } label: {
                            Text("Try again now").font(.body.weight(.semibold))
                                .frame(minHeight: DesignPolicy.controlSize, alignment: .leading)
                        }
                    }
                    // A rejection is not forever: the Mac may have been fixed (a limit it
                    // miscounted, an older build). Send clears it and asks the Mac again.
                    // Only when paired: with no Mac there is nothing to ask. If the capture is not
                    // eligible for the current pairing it asks first, like a held capture.
                    if case .rejected = status, !localOnly, let current {
                        Button {
                            if CaptureDrainPlanner.retryNeedsConfirmation(record: record, state: state, current: current) {
                                confirmSend = true
                            } else {
                                Task { await drain.send([record.idempotencyKey]); await load() }
                            }
                        } label: {
                            Text("Try again").font(.body.weight(.semibold))
                                .frame(minHeight: DesignPolicy.controlSize, alignment: .leading)
                        }
                    }
                }
            }
            .padding()
        }
        .background(ChatSurface.bg.ignoresSafeArea())
        .navigationTitle(record.sourceHost ?? "Capture")
        .navigationBarTitleDisplayMode(.inline)
        .task { await load() }
        .onChange(of: drain.revision) { _, _ in Task { await load() } }
        .confirmationDialog("Send this capture to this Mac?", isPresented: $confirmSend, titleVisibility: .visible) {
            Button("Send") { Task { await drain.send([record.idempotencyKey]); await load() } }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Sending copies this capture to the Mac this iPhone is paired with now; it stays on this iPhone too.")
        }
    }

    private var statusDetail: String {
        let saved = "Saved \(record.createdAt.formatted(date: .abbreviated, time: .shortened))."
        switch status {
        case .onYourMac(let at): return "\(saved) Reached your Mac \(at.formatted(date: .abbreviated, time: .shortened)). It stays on this iPhone too."
        case .savedOnPhone: return "\(saved) It will go to your Mac once this iPhone is paired and you agree."
        case .sending: return "\(saved) Sending now."
        case .retrying(let error, let next):
            let when = next.map { " Next try \($0.formatted(date: .omitted, time: .shortened))." } ?? ""
            return "\(saved) \(error ?? "Your Mac didn't answer.")\(when)"
        case .held: return "\(saved) Saved for a different Mac, or before this iPhone was paired. Nothing is sent until you choose."
        case .localOnly: return "\(saved) You chose to keep it on this iPhone. Nothing sends it."
        case .rejected: return "\(saved) \(state.lastError ?? "Your Mac refused this capture.")"
        }
    }

    private func load() async {
        let key = record.idempotencyKey
        let loaded: CaptureSyncState = await Task.detached(priority: .userInitiated) {
            guard let store = CaptureStore.appGroup() else { return CaptureSyncState() }
            return CaptureSyncStore(root: store.root).read(key)
        }.value
        state = loaded
        if case .found(let config) = KeychainStore.loadResult() { current = CurrentHub(config: config) } else { current = nil }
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
    @ObservedObject private var drain = CaptureDrain.shared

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
                if drain.heldCount > 0 {
                    Text("\(drain.heldCount) earlier capture\(drain.heldCount == 1 ? " is" : "s are") held, open to review")
                        .font(.brandCaption).foregroundStyle(Brand.warning)
                }
                if setAside > 0 {
                    Text("\(setAside) set aside, open to review")
                        .font(.brandCaption).foregroundStyle(Brand.warning)
                }
            }
        }
        .buttonStyle(.pressable)
        .task { await reload(); await drain.refresh() }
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
        .buttonStyle(.pressable)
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

#if DEBUG
/// Design preview only: one row per sync status, so every state can be seen and
/// screenshotted without a hub. Fabricated sample data, never the real store.
struct CaptureStatesDesignPreview: View {
    private struct Sample: Identifiable { let id = UUID(); let host: String; let note: String?; let status: CaptureSyncStatus }

    private func record(_ host: String, note: String?) -> CaptureRecord {
        let key = UUID()
        return CaptureRecord(id: key, idempotencyKey: key, createdAt: Date().addingTimeInterval(-600),
                             contentKind: .url, originalURL: "https://\(host)/post/123", canonicalURL: nil,
                             userNote: note, intent: note == nil ? .save : .research, hubBinding: nil)
    }

    var body: some View {
        let samples: [Sample] = [
            Sample(host: "instagram.com", note: "Research whether we could build this", status: .onYourMac(Date())),
            Sample(host: "example.com", note: nil, status: .sending),
            Sample(host: "news.ycombinator.com", note: "Read later", status: .retrying(error: "the connection timed out", next: Date().addingTimeInterval(30))),
            Sample(host: "youtube.com", note: nil, status: .held),
            Sample(host: "x.com", note: "Keep this one here", status: .localOnly),
            Sample(host: "example.org", note: nil, status: .rejected),
            Sample(host: "safari.test", note: nil, status: .savedOnPhone),
        ]
        ScrollView {
            VStack(spacing: 12) {
                ForEach(samples) { s in CaptureRow(record: record(s.host, note: s.note), status: s.status) }
            }
            .padding()
        }
        .background(ChatSurface.bg.ignoresSafeArea())
    }
}

/// Design preview only: the one-time re-pair prompt over fabricated captures
/// (two saved for another Mac, one saved before pairing) and a stub network.
struct CaptureHeldDesignPreview: View {
    @StateObject private var drain: CaptureDrain
    private let root: URL

    private struct NoNetwork: CaptureTransport {
        func send(_ record: CaptureRecord, to config: HubConfig) async -> CaptureSendResult { .retry(reason: "preview") }
    }

    init() {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("capture-held-preview-\(UUID().uuidString)")
        let store = CaptureStore(root: root)
        func make(_ note: String, binding: String?) -> CaptureRecord {
            let key = UUID()
            return CaptureRecord(id: key, idempotencyKey: key, createdAt: Date(), contentKind: .url,
                                 originalURL: "https://example.com/\(note)", canonicalURL: nil, userNote: note,
                                 intent: .save, hubBinding: binding)
        }
        for r in [make("a", binding: "hub-OLD"), make("b", binding: "hub-OLD"), make("c", binding: nil)] { try? store.save(r) }
        let config = HubConfig(baseURL: URL(string: "http://my-mac.tail1234.ts.net")!, token: "preview",
                               deviceId: "dev", hubId: "hub-NEW")
        self.root = root
        _drain = StateObject(wrappedValue: CaptureDrain(transport: NoNetwork(), store: { store },
                                                        pairing: { .found(config) }))
    }

    var body: some View {
        CaptureHeldSheet(drain: drain)
            .task { await drain.refresh() }
            .onDisappear { try? FileManager.default.removeItem(at: root) }
    }
}
#endif
