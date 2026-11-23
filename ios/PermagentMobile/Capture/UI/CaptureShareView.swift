// The share sheet: compact, one primary action.
//
// Source (what was actually shared, no invented title/author) - optional note -
// optional intent - Save. Brand tokens come from Theme.swift, which the
// extension target compiles directly (the Watch target is the precedent).
//
// Motion follows docs/design/MOTION_RULES_2026-11-18.md: press feedback on the
// press (scale 0.97), enter from 0.97 never from 0, one shake on a failed
// submit paired with text and colour, Reduce Motion replaces movement with a
// 150 ms fade. Those tokens live in `CaptureMotion` below because the shared
// Motion kit is not on this branch yet; swap to `Motion.*` after integration.

import SwiftUI

enum CaptureMotion {
    static let press = Animation.snappy(duration: 0.15)
    static let enter = Animation.snappy
    static let reducedFade = Animation.easeOut(duration: 0.15)
    static let pressScale: CGFloat = 0.97
    static let enterScale: CGFloat = 0.97
    /// Enter from 0.97 with opacity (rule 1); under Reduce Motion, opacity only.
    static func enterTransition(reduceMotion: Bool) -> AnyTransition {
        reduceMotion ? .opacity : .scale(scale: enterScale).combined(with: .opacity)
    }
    static func resolved(_ a: Animation, reduceMotion: Bool) -> Animation { reduceMotion ? reducedFade : a }
}

/// Offsets horizontally by sin(x * pi * 4) * 6; x is an integer at rest, so the
/// view always settles at zero.
struct CaptureShake: GeometryEffect {
    var travel: CGFloat = 6
    var animatableData: CGFloat
    func effectValue(size: CGSize) -> ProjectionTransform {
        ProjectionTransform(CGAffineTransform(translationX: travel * sin(animatableData * .pi * 4), y: 0))
    }
}

/// Press feedback on the press (rule 2). Also used by the app's inbox rows, so
/// nothing here depends on `PressableCard`, which the motion line deletes.
struct CapturePressStyle: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduceMotion ? CaptureMotion.pressScale : 1)
            .opacity(configuration.isPressed ? 0.92 : 1)
            .animation(CaptureMotion.resolved(CaptureMotion.press, reduceMotion: reduceMotion), value: configuration.isPressed)
    }
}

struct CaptureShareView: View {
    @ObservedObject var model: CaptureShareModel
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @FocusState private var noteFocused: Bool
    @FocusState private var quotedFocused: Bool
    /// Collapsed by default: the default sheet stays as simple as it was. A
    /// preview model that already carries a comment starts open.
    @State private var quotedOpen = false

    var body: some View {
        ZStack {
            ChatSurface.bg.ignoresSafeArea()
            if model.phase == .saved {
                savedState
                    .transition(CaptureMotion.enterTransition(reduceMotion: reduceMotion))
            } else {
                form.transition(.opacity)
            }
        }
        .animation(CaptureMotion.resolved(CaptureMotion.enter, reduceMotion: reduceMotion), value: model.phase == .saved)
        .tint(ChatSurface.spark)
    }

    // ── Form ─────────────────────────────────────────────────────────────────

    private var form: some View {
        VStack(spacing: 0) {
            header
            ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    switch model.phase {
                    case .loading:
                        ProgressView().frame(maxWidth: .infinity).padding(.top, 60)
                            .accessibilityLabel("Reading what you shared")
                    case .unsupported(let message):
                        unsupported(message)
                    default:
                        if let draft = model.draft {
                            sourceCard(draft)
                            noteField.id(ScrollTarget.note)
                            intentPicker
                            // Below the intent picker: intent is the more important
                            // control, and it must stay in view when the comment
                            // field opens and the keyboard rises.
                            quotedDisclosure
                            Text("Saves to this iPhone. Nothing runs automatically.")
                                .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                        }
                    }
                }
                // The Save bar is pinned BELOW this scroll view, so the content
                // never slides under it; this bottom inset is the breathing room
                // between a field that is scrolled into view and that bar.
                .padding(.horizontal, 20).padding(.top, 8).padding(.bottom, 24)
            }
            .scrollDismissesKeyboard(.interactively)
            // When a text field takes focus the keyboard shrinks this area.
            // Scroll the field (the comment together with its helper line) fully
            // into view above the Save bar once the keyboard has settled. No
            // animation under Reduce Motion.
            .onChange(of: quotedFocused) { _, focused in
                if focused { scheduleScroll(proxy, to: .quoted, anchor: .bottom) }
            }
            .onChange(of: noteFocused) { _, focused in
                if focused { scheduleScroll(proxy, to: .note, anchor: .center) }
            }
            .onChange(of: model.quotedText) { _, _ in
                // A growing comment keeps its bottom edge in view as it wraps.
                if quotedFocused { jump(proxy, to: .quoted, anchor: .bottom, animated: false) }
            }
            }
            if case .unsupported = model.phase {} else if model.phase != .loading { footer }
        }
    }

    private enum ScrollTarget: Hashable { case note, quoted }

    private func scheduleScroll(_ proxy: ScrollViewProxy, to target: ScrollTarget, anchor: UnitPoint) {
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(350))   // let the keyboard finish resizing the sheet
            jump(proxy, to: target, anchor: anchor, animated: true)
        }
    }

    private func jump(_ proxy: ScrollViewProxy, to target: ScrollTarget, anchor: UnitPoint, animated: Bool) {
        if animated && !reduceMotion {
            withAnimation(CaptureMotion.enter) { proxy.scrollTo(target, anchor: anchor) }
        } else {
            proxy.scrollTo(target, anchor: anchor)
        }
    }

    private var header: some View {
        HStack {
            Button("Cancel") { model.cancel() }
                .font(.brandBody).foregroundStyle(ChatSurface.muted)
                .frame(minWidth: DesignPolicy.controlSize, minHeight: DesignPolicy.controlSize, alignment: .leading)
                .buttonStyle(CapturePressStyle())
                .accessibilityHint("Closes without saving")
            Spacer()
            HStack(spacing: 6) {
                Text("✻").font(.system(size: 16)).foregroundStyle(ChatSurface.ribbon).accessibilityHidden(true)
                Text("Permagent").font(.brandHeading).foregroundStyle(ChatSurface.text)
            }
            .accessibilityElement(children: .combine)
            .accessibilityAddTraits(.isHeader)
            Spacer()
            // Balances Cancel so the title stays centred.
            Color.clear.frame(width: 60, height: 1).accessibilityHidden(true)
        }
        .padding(.horizontal, 20).padding(.top, 8)
    }

    private func sourceCard(_ draft: CaptureDraft) -> some View {
        RaisedCard {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: draft.contentKind == .url ? "link" : "text.quote")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(Brand.cyanInk)
                    .frame(width: 36, height: 36)
                    .background(Brand.cyanSoft, in: Circle())
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 4) {
                    Text(title(for: draft)).font(.brandHeadline).foregroundStyle(ChatSurface.text).lineLimit(2)
                    if let url = draft.originalURL {
                        Text(url).font(.brandCaption).foregroundStyle(ChatSurface.muted)
                            .lineLimit(2).truncationMode(.middle)
                    }
                }
                Spacer(minLength: 0)
            }
            if let text = draft.sharedText {
                Text(draft.contentKind == .text ? "SHARED TEXT" : "SHARED WITH THE LINK")
                    .font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
                Text(text).font(.brandBody).foregroundStyle(ChatSurface.text.opacity(0.9)).lineLimit(5)
                if draft.sharedTextTruncated {
                    Text("Long text, the first part is saved.").font(.brandCaption).foregroundStyle(ChatSurface.muted)
                }
            }
        }
        .accessibilityElement(children: .combine)
    }

    private func title(for draft: CaptureDraft) -> String {
        if let host = draft.originalURL.flatMap(CaptureURL.displayHost) { return host }
        return "Text from another app"
    }

    private var noteField: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("YOUR NOTE").font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
            TextField("Add a note for your agent (optional)", text: $model.note, axis: .vertical)
                .font(.brandBody)
                .lineLimit(1...4)
                .focused($noteFocused)
                .submitLabel(.done)
                .padding(14)
                .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .strokeBorder(noteFocused ? Brand.borderHi : ChatSurface.border, lineWidth: noteFocused ? 1 : 0.5))
                .accessibilityLabel("Your note")
                .accessibilityHint("Optional. Tell your agent what you want done with this.")
                .onChange(of: model.note) { _, new in
                    if new.count > CapturePayloadLimits.maxNoteLength {
                        model.note = String(new.prefix(CapturePayloadLimits.maxNoteLength))
                    }
                }
        }
    }

    /// "Add a comment you saw": one optional field, closed by default. Permagent
    /// cannot read comments in other apps, so this never claims to have found
    /// one; it is only what the owner pastes, kept as third-party text.
    private var quotedDisclosure: some View {
        DisclosureGroup(isExpanded: $quotedOpen) {
            VStack(alignment: .leading, spacing: 8) {
                TextField("Paste a comment from the post", text: $model.quotedText, axis: .vertical)
                    .font(.brandBody)
                    .lineLimit(2...6)
                    .focused($quotedFocused)
                    .padding(14)
                    .background(ChatSurface.raised, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous)
                        .strokeBorder(quotedFocused ? Brand.borderHi : ChatSurface.border, lineWidth: quotedFocused ? 1 : 0.5))
                    .accessibilityLabel("Comment you saw")
                    .accessibilityHint("Optional. Paste text from the post or a comment. It is saved as something you copied, not as your instruction.")
                    .onChange(of: model.quotedText) { _, new in
                        if new.count > CapturePayloadLimits.maxQuotedTextLength {
                            model.quotedText = String(new.prefix(CapturePayloadLimits.maxQuotedTextLength))
                        }
                    }
                Text("Permagent can't read comments in other apps. Whatever you paste is saved as text you copied, separate from your note.")
                    .font(.brandCaption).foregroundStyle(ChatSurface.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(.top, 8)
            .id(ScrollTarget.quoted)
        } label: {
            Text("Add a comment you saw").font(.brandBody).foregroundStyle(ChatSurface.text)
                .frame(minHeight: DesignPolicy.controlSize, alignment: .leading)
        }
        .tint(ChatSurface.muted)
        .animation(CaptureMotion.resolved(CaptureMotion.enter, reduceMotion: reduceMotion), value: quotedOpen)
        .onAppear { if !model.quotedText.isEmpty { quotedOpen = true } }
        .accessibilityHint("Shows a field to paste a comment")
    }

    private var intentPicker: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("WHAT SHOULD HAPPEN").font(.brandLabel).tracking(0.88).foregroundStyle(ChatSurface.dim)
            // Four across normally; two columns at accessibility text sizes.
            let columns = dynamicTypeSize.isAccessibilitySize
                ? [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)]
                : [GridItem(.adaptive(minimum: 78), spacing: 8)]
            LazyVGrid(columns: columns, spacing: 8) {
                ForEach(CaptureIntent.allCases, id: \.self) { intent in
                    let selected = model.intent == intent
                    Button { model.intent = intent } label: {
                        // Selection is not colour alone: a filled accent chip
                        // with a checkmark; unselected chips stay quiet.
                        HStack(spacing: 4) {
                            if selected {
                                Image(systemName: "checkmark").font(.system(size: 11, weight: .bold))
                                    .accessibilityHidden(true)
                            }
                            Text(intent.label).font(.inter(13, weight: .semibold))
                                .lineLimit(1).minimumScaleFactor(0.85)
                        }
                        .padding(.horizontal, 6)
                        .frame(maxWidth: .infinity, minHeight: DesignPolicy.controlSize)
                        .foregroundStyle(selected ? ChatSurface.onSpark : ChatSurface.text)
                        .background(selected ? AnyShapeStyle(ChatSurface.spark) : AnyShapeStyle(ChatSurface.control),
                                    in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    }
                    .buttonStyle(CapturePressStyle())
                    .accessibilityLabel(intent.spokenLabel)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            // No layout animation on selection: the chip's content changes
            // width when the checkmark appears, so it switches at once and the
            // press feedback carries the motion.
        }
    }

    private func unsupported(_ message: String) -> some View {
        VStack(spacing: 16) {
            Image(systemName: "exclamationmark.circle").font(.system(size: 30)).foregroundStyle(Brand.warning)
                .accessibilityHidden(true)
            Text(message).font(.brandBody).foregroundStyle(ChatSurface.text).multilineTextAlignment(.center)
            Button("Close") { model.cancel() }
                .font(.body.weight(.semibold)).buttonStyle(CapturePressStyle())
                .frame(minHeight: DesignPolicy.controlSize)
        }
        .frame(maxWidth: .infinity).padding(.top, 48)
        .accessibilityElement(children: .combine)
    }

    // ── Footer: error + the one primary action ───────────────────────────────

    private var footer: some View {
        VStack(spacing: 10) {
            if case .failed(let message) = model.phase {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Brand.danger)
                    Text(message).font(.brandCaption).foregroundStyle(Brand.danger)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                }
                .transition(.opacity)
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Error. \(message)")
            }
            Button { Task { await model.save() } } label: {
                HStack(spacing: 8) {
                    if model.phase == .saving { ProgressView().tint(ChatSurface.onSpark) }
                    Text(model.phase == .saving ? "Saving" : (isFailed ? "Try again" : "Save"))
                        .font(.body.weight(.semibold))
                }
                .frame(maxWidth: .infinity, minHeight: 28)
                .padding(.vertical, 12)
                .foregroundStyle(ChatSurface.onSpark.opacity(model.canSave ? 1 : 0.6))
                .background(ChatSurface.ribbon.opacity(model.canSave ? 1 : 0.35),
                            in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            }
            .buttonStyle(CapturePressStyle())
            .disabled(!model.canSave)
            .accessibilityLabel(model.phase == .saving ? "Saving" : "Save to Permagent")
        }
        // The shake sits on the footer, which lives through
        // failed -> saving -> failed, so every new failure has an old value to
        // animate from. It always comes with the error text and colour above;
        // under Reduce Motion the shake is dropped and only those remain.
        .modifier(CaptureShake(animatableData: reduceMotion ? 0 : CGFloat(model.failureCount)))
        .animation(reduceMotion ? nil : .linear(duration: 0.35), value: model.failureCount)
        .padding(.horizontal, 20).padding(.top, 10).padding(.bottom, 12)
        .background(ChatSurface.bg)
    }

    private var isFailed: Bool { if case .failed = model.phase { true } else { false } }

    // ── Saved ────────────────────────────────────────────────────────────────

    private var savedState: some View {
        VStack(spacing: 14) {
            Image(systemName: "checkmark.circle.fill").font(.system(size: 54)).foregroundStyle(Brand.success)
                .accessibilityHidden(true)
            Text("Saved").font(.brandTitle).foregroundStyle(ChatSurface.text)
            Text("On this iPhone, in Permagent").font(.brandCaption).foregroundStyle(ChatSurface.muted)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("Saved to Permagent on this iPhone")
        .onAppear { AccessibilityNotification.Announcement("Saved to Permagent").post() }
    }
}
