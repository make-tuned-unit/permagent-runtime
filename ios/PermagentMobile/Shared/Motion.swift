// Motion — the one motion vocabulary for the iPhone and the Watch.
//
// Owner rules, 2026-11-18 (docs/design/MOTION_RULES_2026-11-18.md): ten motion
// principles, one shared token set. No screen invents a duration or a curve;
// it names a token here. Every helper honours Reduce Motion: movement becomes a
// 150 ms opacity fade, the shake is dropped, state changes still land at once.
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
    /// Something leaves (rule 1): 140 ms ease-in, quicker than the way in.
    static let exit = Animation.easeIn(duration: 0.14)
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
    /// The animation to actually use: the 150 ms fade when Reduce Motion is on.
    static func resolved(_ animation: Animation, reduceMotion: Bool) -> Animation {
        reduceMotion ? reducedFade : animation
    }

    /// The system setting, for code that has no `@Environment` (view methods
    /// that run `withAnimation` from async work). Views that can read the
    /// environment should prefer `.motion(_:value:)`.
    @MainActor static var reduceMotionEnabled: Bool {
        #if os(watchOS)
        WKAccessibilityIsReduceMotionEnabled()
        #else
        UIAccessibility.isReduceMotionEnabled
        #endif
    }

    /// `withAnimation` that honours Reduce Motion in one line.
    @MainActor
    static func animate<R>(_ animation: Animation = Motion.expand, _ body: () throws -> R) rethrows -> R {
        try withAnimation(resolved(animation, reduceMotion: reduceMotionEnabled), body)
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

    func body(content: Content) -> some View {
        if reduceMotion {
            content
        } else {
            content
                .modifier(ShakeEffect(animatableData: CGFloat(trigger)))
                .animation(Motion.shake, value: trigger)
        }
    }
}

// ── Press feedback (rule 2) ──────────────────────────────────────────────────

/// Answers the PRESS itself (scale 0.97, 150 ms snappy), not the release.
/// Reduce Motion: opacity only.
struct PressableButtonStyle: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduceMotion ? Motion.pressScale : 1)
            .opacity(configuration.isPressed ? Motion.pressOpacity : 1)
            .animation(Motion.resolved(Motion.press, reduceMotion: reduceMotion), value: configuration.isPressed)
    }
}

extension ButtonStyle where Self == PressableButtonStyle {
    /// `.buttonStyle(.pressable)`
    static var pressable: PressableButtonStyle { PressableButtonStyle() }
}

/// Visual-only press feedback for a view whose tap is handled elsewhere.
/// A zero-distance drag, so the PRESS animates. Do not put it on rows inside a
/// ScrollView (the drag competes with scrolling): wrap those in a Button and
/// use `.buttonStyle(.pressable)` or `.pressable(action:)` instead.
private struct PressFeedbackModifier: ViewModifier {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @GestureState private var pressed = false

    func body(content: Content) -> some View {
        content
            .scaleEffect(pressed && !reduceMotion ? Motion.pressScale : 1)
            .opacity(pressed ? Motion.pressOpacity : 1)
            .animation(Motion.resolved(Motion.press, reduceMotion: reduceMotion), value: pressed)
            .simultaneousGesture(
                DragGesture(minimumDistance: 0).updating($pressed) { _, state, _ in state = true }
            )
    }
}

extension View {
    /// Press feedback for a non-Button tap target whose action lives elsewhere.
    func pressable() -> some View { modifier(PressFeedbackModifier()) }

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
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        content
            .scaleEffect(isActive && !reduceMotion ? scale : 1, anchor: anchor)
            .opacity(isActive ? 0 : 1)
    }
}

/// Slides the full width of the view along x; Reduce Motion swaps the slide for
/// a fade. Transform only (`visualEffect` offset), never layout.
private struct SlideModifier: ViewModifier {
    /// -1 = from / to the leading side, +1 = trailing.
    let side: CGFloat
    let isActive: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        let travel: CGFloat = (isActive && !reduceMotion) ? side : 0
        content
            .visualEffect { view, proxy in view.offset(x: travel * proxy.size.width) }
            .opacity(isActive && reduceMotion ? 0 : 1)
    }
}

extension AnyTransition {
    /// The animation a transition carries. A transition's own animation wins
    /// over the transaction's, so Reduce Motion has to be resolved here, when
    /// the transition is built (inside a view body): the quick opacity fade
    /// instead of a spring.
    @MainActor
    private static func carried(_ animation: Animation) -> Animation {
        Motion.resolved(animation, reduceMotion: Motion.reduceMotionEnabled)
    }

    /// Grows from the trigger (`anchor`) at 0.97, fades in; leaves at 0.98.
    /// Never scales from 0. Insertion animates with `Motion.enter`, removal with
    /// the quicker `Motion.exit`; Reduce Motion keeps only a 150 ms fade.
    @MainActor
    static func enterFrom(_ anchor: UnitPoint) -> AnyTransition {
        .asymmetric(
            insertion: .modifier(
                active: ScaleFadeModifier(scale: Motion.enterScale, anchor: anchor, isActive: true),
                identity: ScaleFadeModifier(scale: Motion.enterScale, anchor: anchor, isActive: false)
            ).animation(carried(Motion.enter)),
            removal: .modifier(
                active: ScaleFadeModifier(scale: Motion.exitScale, anchor: anchor, isActive: true),
                identity: ScaleFadeModifier(scale: Motion.exitScale, anchor: anchor, isActive: false)
            ).animation(carried(Motion.exit))
        )
    }

    /// `enterFrom(.center)` for things with no single trigger (a banner, a card).
    @MainActor
    static var enterFromTrigger: AnyTransition { enterFrom(.center) }

    /// Forward comes in from the trailing side and the old view leaves to the
    /// leading side; back is the mirror. Store `forward` in state and set it
    /// BEFORE the change that swaps the views.
    @MainActor
    static func directional(forward: Bool) -> AnyTransition {
        let incoming: CGFloat = forward ? 1 : -1
        return .asymmetric(
            insertion: .modifier(
                active: SlideModifier(side: incoming, isActive: true),
                identity: SlideModifier(side: incoming, isActive: false)
            ).animation(carried(Motion.slide)),
            removal: .modifier(
                active: SlideModifier(side: -incoming, isActive: true),
                identity: SlideModifier(side: -incoming, isActive: false)
            ).animation(carried(Motion.slide))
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
    /// `.animation(_:value:)` that swaps to the 150 ms fade under Reduce Motion.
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
