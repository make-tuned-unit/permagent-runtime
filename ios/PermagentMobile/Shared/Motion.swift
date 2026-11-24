// Motion — the one motion vocabulary for the iPhone and the Watch.
//
// Owner rules, 2026-11-18 (docs/design/MOTION_RULES_2026-11-18.md): ten motion
// principles, one shared token set. No screen invents a duration or a curve;
// it names a token here. Every helper honours Reduce Motion: movement is REMOVED
// (layout reflow, scaling, sliding, the shake), state changes still land at
// once, and views that enter or leave keep only their own 150 ms opacity fade.
//
// This file is compiled into the iPhone app, the Watch app AND the logic-test
// bundle (project.yml), so it imports only SwiftUI (+ WatchKit for the one
// Reduce Motion read) and references nothing from Theme.swift.

import SwiftUI
#if os(watchOS)
import WatchKit
#endif

enum Motion {
    // ── Springs and eases ────────────────────────────────────────────────────
    /// Press in. Rule 2: about 150 ms, snappy.
    static let press = Animation.snappy(duration: 0.15)
    /// Something appears (rule 1) and the generic "content changed" animation.
    static let enter = Animation.snappy
    /// Expanding / collapsing content (rule 5). Always paired with `.clipped()`.
    static let expand = Animation.snappy
    /// Moving between ordered views (rule 4).
    static let slide = Animation.smooth
    /// Something leaves (rule 1): 150 ms ease-in, quicker than the way in. The
    /// rules doc names the desktop `exit` token as the value, and that is 150 ms
    /// (`ui/command-center/src/styles/tokens.ts`); iOS used 0.14 s before.
    static let exit = Animation.easeIn(duration: 0.15)
    /// The Reduce Motion replacement for every movement: a short opacity fade.
    static let reducedFade = Animation.easeOut(duration: 0.15)
    /// The failed-submit shake (rule 3): 350 ms linear, so the sine reads evenly.
    static let shake = Animation.linear(duration: 0.35)
    /// Live level meters (mic bars). FUNCTIONALLY timed: it smooths a 10-20 Hz
    /// audio feed, so it is not a design duration and must not follow `enter`.
    static let meter = Animation.easeOut(duration: 0.12)
    /// Slow inhale / exhale for live-state pulses (the recording ring). FUNCTIONAL:
    /// a looping cue, paired with `.repeatForever` at the call site.
    static let breath = Animation.easeInOut(duration: 1.1)

    // ── Scales (rule 1 and rule 2) ───────────────────────────────────────────
    /// Entering elements start here (never 0).
    static let enterScale: CGFloat = 0.97
    /// Leaving elements end here.
    static let exitScale: CGFloat = 0.98
    /// A pressed control.
    static let pressScale: CGFloat = 0.97
    /// A pressed control's opacity nudge.
    static let pressOpacity: Double = 0.92
    /// A control that is disabled (busy, or an empty field) is drawn at this
    /// opacity, so it no longer looks tappable.
    static let disabledOpacity: Double = 0.45

    // ── Shake (rule 3) ───────────────────────────────────────────────────────
    static let shakeTravel: CGFloat = 6
    /// Half-waves per shake. `sin(x * pi * 4)`: four swings, 350 ms.
    static let shakeSwings: Double = 4

    // ── Velocity release (rule 9) and rubber band (rule 10) ──────────────────
    static let releaseStiffness: Double = 400
    static let releaseDamping: Double = 35
    static let rubberBandC: CGFloat = 0.55

    /// The spring a drag releases into. `velocity` is SwiftUI's own unit for
    /// `initialVelocity`: the gesture velocity as a FRACTION of the remaining
    /// distance per second (see `releaseSpring(pointVelocity:distance:)` for
    /// the conversion from points per second).
    static func releaseSpring(velocity: Double) -> Animation {
        .interpolatingSpring(stiffness: releaseStiffness, damping: releaseDamping, initialVelocity: velocity)
    }

    /// `DragGesture.Value.velocity` is in points per second; the spring wants a
    /// fraction of the distance it still has to travel. Zero distance means
    /// there is nothing to animate, so no velocity is carried.
    static func normalisedVelocity(pointVelocity: CGFloat, distance: CGFloat) -> Double {
        guard abs(distance) > 0.0001 else { return 0 }
        return Double(pointVelocity / distance)
    }

    static func releaseSpring(pointVelocity: CGFloat, distance: CGFloat) -> Animation {
        releaseSpring(velocity: normalisedVelocity(pointVelocity: pointVelocity, distance: distance))
    }

    /// How far a view follows a drag that has gone `overshoot` points past the
    /// end of its range, inside a container `dim` points across. The curve iOS
    /// uses: `(1 - 1 / (overshoot * c / dim + 1)) * dim`. Sign-preserving; zero
    /// overshoot or a zero-sized container moves nothing; the result never
    /// exceeds `dim`.
    static func rubberBand(_ overshoot: CGFloat, dim: CGFloat, c: CGFloat = rubberBandC) -> CGFloat {
        guard dim > 0, overshoot != 0 else { return 0 }
        let magnitude = abs(overshoot)
        let resisted = (1 - 1 / (magnitude * c / dim + 1)) * dim
        return overshoot < 0 ? -resisted : resisted
    }

    // ── Reduce Motion ────────────────────────────────────────────────────────
    /// The animation a container or `withAnimation` should use. Under Reduce
    /// Motion it is `nil`: layout reflow, expansion and scrolling land at once.
    /// (A view that enters or leaves still fades, because its transition
    /// carries its own animation; see `carried`. Verified empirically: an
    /// attached transition animation plays with no animation in the transaction,
    /// in a VStack, a ZStack and under `.animation(nil, value:)`.)
    static func resolved(_ animation: Animation, reduceMotion: Bool) -> Animation? {
        reduceMotion ? nil : animation
    }

    /// The animation a TRANSITION carries. It wins over the transaction's, so a
    /// view that enters or leaves under Reduce Motion fades in 150 ms instead of
    /// being cut, while its slide or scale is dropped by the transition itself.
    static func carried(_ animation: Animation, reduceMotion: Bool) -> Animation {
        reduceMotion ? reducedFade : animation
    }

    /// Press feedback values, pure so they are tested. A disabled control keeps
    /// its disabled look and does not scale; a pressed one nudges its opacity.
    static func pressValues(isPressed: Bool, isEnabled: Bool, reduceMotion: Bool,
                            dimsWhenDisabled: Bool = true) -> (scale: CGFloat, opacity: Double) {
        let scale: CGFloat = (isPressed && isEnabled && !reduceMotion) ? pressScale : 1
        var opacity: Double = (isPressed && isEnabled) ? pressOpacity : 1
        if !isEnabled && dimsWhenDisabled { opacity = disabledOpacity }
        return (scale, opacity)
    }

    /// Scale and opacity of a scale-fade transition at one end. Reduce Motion
    /// keeps the fade and drops the scale.
    static func scaleFadeValues(scale: CGFloat, isActive: Bool, reduceMotion: Bool) -> (scale: CGFloat, opacity: Double) {
        (isActive && !reduceMotion ? scale : 1, isActive ? 0 : 1)
    }

    /// Horizontal travel (in widths of the view) and opacity of a slide at one
    /// end. `side` is -1 for the leading edge, +1 for the trailing one. Reduce
    /// Motion swaps the slide for a fade.
    static func slideValues(side: CGFloat, isActive: Bool, reduceMotion: Bool) -> (travel: CGFloat, opacity: Double) {
        ((isActive && !reduceMotion) ? side : 0, (isActive && reduceMotion) ? 0 : 1)
    }

    /// Direction of a move between ordered stages (rule 4). A move to a later
    /// stage slides forward, to an earlier one back. `startsNewRun` marks a
    /// restart after the flow finished ("Dictate another"): it begins something
    /// new, so it slides forward rather than reading as an undo.
    static func slidesForward(from: Int, to: Int, startsNewRun: Bool = false) -> Bool {
        startsNewRun || to >= from
    }

    /// The system setting, for code that has no `@Environment` (view methods
    /// that run `withAnimation` from async work, and the default of the
    /// transitions' `reduceMotion:` parameter). Views that can read the
    /// environment prefer `.motion(_:value:)`.
    @MainActor static var reduceMotionEnabled: Bool {
        #if os(watchOS)
        WKAccessibilityIsReduceMotionEnabled()
        #else
        UIAccessibility.isReduceMotionEnabled
        #endif
    }

    /// `withAnimation` that honours Reduce Motion in one line: no animation at
    /// all when it is on.
    @MainActor
    static func animate<R>(_ animation: Animation = Motion.expand, reduceMotion: Bool = Motion.reduceMotionEnabled,
                           _ body: () throws -> R) rethrows -> R {
        try withAnimation(resolved(animation, reduceMotion: reduceMotion), body)
    }
}

// ── Shake (rule 3) ───────────────────────────────────────────────────────────

/// Offsets a view horizontally by `sin(x * pi * swings) * travel`, where x is the
/// animated trigger. x is an integer at rest, so the view always settles at 0.
struct ShakeEffect: GeometryEffect {
    var travel: CGFloat = Motion.shakeTravel
    var swings: Double = Motion.shakeSwings
    var animatableData: CGFloat

    /// Pure, so it is unit-tested: 0 at every integer, +travel at x = 1/8
    /// (for four swings), -travel at 3/8.
    static func offset(progress: Double, travel: CGFloat, swings: Double) -> CGFloat {
        CGFloat(sin(progress * .pi * swings)) * travel
    }

    func effectValue(size: CGSize) -> ProjectionTransform {
        ProjectionTransform(CGAffineTransform(
            translationX: Self.offset(progress: Double(animatableData), travel: travel, swings: swings),
            y: 0))
    }
}

private struct ShakeModifier: ViewModifier {
    let trigger: Int
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// The same modifier in both cases, so toggling Reduce Motion never changes
    /// the identity of the shaken subtree (and so keeps its focus and state).
    /// Under Reduce Motion the travel is 0 and nothing animates. The animation
    /// is scoped to the shake itself, so it never leaks onto the subtree.
    func body(content: Content) -> some View {
        content.animation(reduceMotion ? nil : Motion.shake) {
            $0.modifier(ShakeEffect(travel: reduceMotion ? 0 : Motion.shakeTravel,
                                    animatableData: CGFloat(trigger)))
        }
    }
}

// ── Press feedback (rule 2) ──────────────────────────────────────────────────

/// Answers the PRESS itself (scale 0.97, 150 ms snappy), not the release.
/// Reduce Motion: opacity only, and it lands at once. A disabled control is
/// drawn at `Motion.disabledOpacity`; a style that already draws its own
/// disabled look passes `dimsWhenDisabled: false`.
struct PressableButtonStyle: ButtonStyle {
    var dimsWhenDisabled = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        let values = Motion.pressValues(isPressed: configuration.isPressed, isEnabled: isEnabled,
                                        reduceMotion: reduceMotion, dimsWhenDisabled: dimsWhenDisabled)
        return configuration.label
            .scaleEffect(values.scale)
            .opacity(values.opacity)
            .animation(Motion.resolved(Motion.press, reduceMotion: reduceMotion), value: configuration.isPressed)
    }
}

extension ButtonStyle where Self == PressableButtonStyle {
    /// `.buttonStyle(.pressable)`
    static var pressable: PressableButtonStyle { PressableButtonStyle() }
    /// For a button whose label already draws its own disabled look.
    static var pressableUndimmed: PressableButtonStyle { PressableButtonStyle(dimsWhenDisabled: false) }
}

extension View {
    /// Makes any view a tappable with press feedback (a Button underneath, so
    /// the press is tracked and accessibility gets the button trait).
    func pressable(action: @escaping () -> Void) -> some View {
        Button(action: action) { self }.buttonStyle(.pressable)
    }
}

// ── Transitions (rules 1 and 4) ──────────────────────────────────────────────

/// Scale 0.97 + opacity on the way in, 0.98 + opacity on the way out. Reduce
/// Motion keeps the opacity and drops the scale.
private struct ScaleFadeModifier: ViewModifier {
    let scale: CGFloat
    let anchor: UnitPoint
    let isActive: Bool
    let reduceMotion: Bool

    func body(content: Content) -> some View {
        let values = Motion.scaleFadeValues(scale: scale, isActive: isActive, reduceMotion: reduceMotion)
        content
            .scaleEffect(values.scale, anchor: anchor)
            .opacity(values.opacity)
    }
}

/// Slides the full width of the view along x; Reduce Motion swaps the slide for
/// a fade. Transform only (`visualEffect` offset), never layout.
private struct SlideModifier: ViewModifier {
    /// -1 = from / to the leading side, +1 = trailing.
    let side: CGFloat
    let isActive: Bool
    let reduceMotion: Bool

    func body(content: Content) -> some View {
        let values = Motion.slideValues(side: side, isActive: isActive, reduceMotion: reduceMotion)
        content
            .visualEffect { view, proxy in view.offset(x: values.travel * proxy.size.width) }
            .opacity(values.opacity)
    }
}

extension AnyTransition {
    /// Grows from the trigger (`anchor`) at 0.97, fades in; leaves at 0.98.
    /// Never scales from 0. Insertion animates with `Motion.enter`, removal with
    /// the quicker `Motion.exit`; Reduce Motion keeps only a 150 ms fade.
    /// `reduceMotion` defaults to the system setting; tests and previews pass it.
    @MainActor
    static func enterFrom(_ anchor: UnitPoint, reduceMotion: Bool = Motion.reduceMotionEnabled) -> AnyTransition {
        .asymmetric(
            insertion: .modifier(
                active: ScaleFadeModifier(scale: Motion.enterScale, anchor: anchor, isActive: true, reduceMotion: reduceMotion),
                identity: ScaleFadeModifier(scale: Motion.enterScale, anchor: anchor, isActive: false, reduceMotion: reduceMotion)
            ).animation(Motion.carried(Motion.enter, reduceMotion: reduceMotion)),
            removal: .modifier(
                active: ScaleFadeModifier(scale: Motion.exitScale, anchor: anchor, isActive: true, reduceMotion: reduceMotion),
                identity: ScaleFadeModifier(scale: Motion.exitScale, anchor: anchor, isActive: false, reduceMotion: reduceMotion)
            ).animation(Motion.carried(Motion.exit, reduceMotion: reduceMotion))
        )
    }

    /// `enterFrom(.center)` for things with no single trigger (a banner, a card).
    @MainActor
    static var enterScaleFade: AnyTransition { enterFrom(.center) }

    /// Forward comes in from the trailing side and the old view leaves to the
    /// leading side; back is the mirror. Store `forward` in state and set it
    /// BEFORE the change that swaps the views. Put the stages in a ZStack so
    /// the leaving and entering view share one frame.
    @MainActor
    static func directional(forward: Bool, reduceMotion: Bool = Motion.reduceMotionEnabled) -> AnyTransition {
        let incoming: CGFloat = forward ? 1 : -1
        return .asymmetric(
            insertion: .modifier(
                active: SlideModifier(side: incoming, isActive: true, reduceMotion: reduceMotion),
                identity: SlideModifier(side: incoming, isActive: false, reduceMotion: reduceMotion)
            ).animation(Motion.carried(Motion.slide, reduceMotion: reduceMotion)),
            removal: .modifier(
                active: SlideModifier(side: -incoming, isActive: true, reduceMotion: reduceMotion),
                identity: SlideModifier(side: -incoming, isActive: false, reduceMotion: reduceMotion)
            ).animation(Motion.carried(Motion.slide, reduceMotion: reduceMotion))
        )
    }
}

// ── View helpers ─────────────────────────────────────────────────────────────

private struct MotionAnimationModifier<V: Equatable>: ViewModifier {
    let animation: Animation
    let value: V
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        content.animation(Motion.resolved(animation, reduceMotion: reduceMotion), value: value)
    }
}

private struct ThemeInstantModifier: ViewModifier {
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        // Only when the scheme itself flips: ordinary animations stay intact.
        content.transaction(value: colorScheme) { $0.animation = nil }
    }
}

extension View {
    /// `.animation(_:value:)` that is nil under Reduce Motion (layout lands at once).
    /// Views that enter or leave still fade 150 ms: their transition carries its
    /// own animation (verified on the simulator with Reduce Motion on, 2026-11-23).
    func motion<V: Equatable>(_ animation: Animation = Motion.enter, value: V) -> some View {
        modifier(MotionAnimationModifier(animation: animation, value: value))
    }

    /// Shakes once, horizontally, each time `trigger` changes. Pair it at the
    /// call site with error TEXT and a colour change, and bump `trigger` only
    /// from a failed submit (never on a keystroke). No-op under Reduce Motion.
    func shake(trigger: Int) -> some View { modifier(ShakeModifier(trigger: trigger)) }

    /// Put on the root of a screen that holds custom-coloured state: a light /
    /// dark flip then lands on one frame instead of fading element by element.
    func themeInstant() -> some View { modifier(ThemeInstantModifier()) }
}
