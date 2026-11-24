import XCTest
import SwiftUI

/// Pins the pure parts of the shared motion kit (Shared/Motion.swift): the token
/// values the owner's rules name, the rubber-band curve, the shake offsets and
/// the velocity conversion. The visual behaviour is checked on a device.
final class MotionTests: XCTestCase {
    /// The numbers in docs/design/MOTION_RULES_2026-11-18.md. Where the desktop
    /// already has a token that token is the value: its exit is 150 ms, so the
    /// iOS exit is 0.15 s (it was 0.14 s; aligned to the rules doc).
    func testTokensMatchTheRulesDoc() {
        // Durations and curves
        XCTAssertEqual(Motion.press, Animation.snappy(duration: 0.15), "press: scale 0.97, about 150 ms snappy")
        XCTAssertEqual(Motion.enter, Animation.snappy, "enter: .snappy")
        XCTAssertEqual(Motion.expand, Animation.snappy, "expand: .snappy")
        XCTAssertEqual(Motion.slide, Animation.smooth, "slide: .smooth")
        XCTAssertEqual(Motion.exit, Animation.easeIn(duration: 0.15), "exit: 150 ms ease-in, as the desktop token")
        XCTAssertEqual(Motion.reducedFade, Animation.easeOut(duration: 0.15), "Reduce Motion fade: 150 ms")
        XCTAssertEqual(Motion.shake, Animation.linear(duration: 0.35), "shake: 350 ms")
        XCTAssertEqual(Motion.releaseStiffness, 400)
        XCTAssertEqual(Motion.releaseDamping, 35)
        // Scales and distances
        XCTAssertEqual(Motion.enterScale, 0.97)
        XCTAssertEqual(Motion.exitScale, 0.98)
        XCTAssertEqual(Motion.pressScale, 0.97)
        XCTAssertEqual(Motion.pressOpacity, 0.92)
        XCTAssertEqual(Motion.disabledOpacity, 0.45)
        XCTAssertEqual(Motion.shakeTravel, 6, "shake: 6 pt")
        XCTAssertEqual(Motion.shakeSwings, 4, "shake: 4 cycles")
        XCTAssertEqual(Motion.rubberBandC, 0.55)
        XCTAssertGreaterThan(Motion.enterScale, 0, "entrances never scale from zero")
    }

    func testReduceMotionRemovesTheAnimationInsteadOfShorteningIt() {
        // Containers, withAnimation and scrollTo: no animation at all.
        XCTAssertNil(Motion.resolved(Motion.slide, reduceMotion: true))
        XCTAssertNil(Motion.resolved(Motion.press, reduceMotion: true))
        XCTAssertNil(Motion.resolved(Motion.expand, reduceMotion: true))
        XCTAssertEqual(Motion.resolved(Motion.slide, reduceMotion: false), Motion.slide)
    }

    func testTransitionsKeepTheirOwnFadeUnderReduceMotion() {
        XCTAssertEqual(Motion.carried(Motion.slide, reduceMotion: true), Motion.reducedFade)
        XCTAssertEqual(Motion.carried(Motion.enter, reduceMotion: true), Motion.reducedFade)
        XCTAssertEqual(Motion.carried(Motion.exit, reduceMotion: true), Motion.reducedFade)
        XCTAssertEqual(Motion.carried(Motion.slide, reduceMotion: false), Motion.slide)
        XCTAssertEqual(Motion.carried(Motion.exit, reduceMotion: false), Motion.exit)
    }

    @MainActor
    func testTransitionsAcceptAnExplicitReduceMotion() {
        // The transitions are opaque; building them with the parameter is what
        // lets tests and previews control Reduce Motion without the global flag.
        _ = AnyTransition.enterFrom(.top, reduceMotion: true)
        _ = AnyTransition.enterFrom(.top, reduceMotion: false)
        _ = AnyTransition.directional(forward: true, reduceMotion: true)
        _ = AnyTransition.directional(forward: false, reduceMotion: false)
    }

    func testScaleFadeDropsTheScaleButKeepsTheFadeUnderReduceMotion() {
        let on = Motion.scaleFadeValues(scale: Motion.enterScale, isActive: true, reduceMotion: false)
        XCTAssertEqual(on.scale, 0.97)
        XCTAssertEqual(on.opacity, 0)
        let reduced = Motion.scaleFadeValues(scale: Motion.enterScale, isActive: true, reduceMotion: true)
        XCTAssertEqual(reduced.scale, 1)
        XCTAssertEqual(reduced.opacity, 0, "still a fade")
        let rest = Motion.scaleFadeValues(scale: Motion.enterScale, isActive: false, reduceMotion: false)
        XCTAssertEqual(rest.scale, 1)
        XCTAssertEqual(rest.opacity, 1)
    }

    func testSlideTravelsInTheStoredDirectionAndBecomesAFadeUnderReduceMotion() {
        XCTAssertEqual(Motion.slideValues(side: 1, isActive: true, reduceMotion: false).travel, 1)
        XCTAssertEqual(Motion.slideValues(side: -1, isActive: true, reduceMotion: false).travel, -1)
        XCTAssertEqual(Motion.slideValues(side: 1, isActive: true, reduceMotion: false).opacity, 1)
        XCTAssertEqual(Motion.slideValues(side: 1, isActive: false, reduceMotion: false).travel, 0)
        let reduced = Motion.slideValues(side: 1, isActive: true, reduceMotion: true)
        XCTAssertEqual(reduced.travel, 0, "no movement")
        XCTAssertEqual(reduced.opacity, 0, "a fade instead")
        XCTAssertEqual(Motion.slideValues(side: 1, isActive: false, reduceMotion: true).opacity, 1)
    }

    func testDisabledControlsLookDisabledAndDoNotScale() {
        let rest = Motion.pressValues(isPressed: false, isEnabled: true, reduceMotion: false)
        XCTAssertEqual(rest.scale, 1)
        XCTAssertEqual(rest.opacity, 1)
        let pressed = Motion.pressValues(isPressed: true, isEnabled: true, reduceMotion: false)
        XCTAssertEqual(pressed.scale, 0.97)
        XCTAssertEqual(pressed.opacity, 0.92)
        let disabled = Motion.pressValues(isPressed: false, isEnabled: false, reduceMotion: false)
        XCTAssertEqual(disabled.opacity, Motion.disabledOpacity)
        let disabledPressed = Motion.pressValues(isPressed: true, isEnabled: false, reduceMotion: false)
        XCTAssertEqual(disabledPressed.scale, 1, "a disabled control does not answer a press")
        XCTAssertEqual(disabledPressed.opacity, Motion.disabledOpacity)
        // A style that draws its own disabled look opts out of the dimming.
        let own = Motion.pressValues(isPressed: false, isEnabled: false, reduceMotion: false, dimsWhenDisabled: false)
        XCTAssertEqual(own.opacity, 1)
        // Reduce Motion: opacity only.
        let reduced = Motion.pressValues(isPressed: true, isEnabled: true, reduceMotion: true)
        XCTAssertEqual(reduced.scale, 1)
        XCTAssertEqual(reduced.opacity, 0.92)
    }

    func testStageDirectionForwardBackAndRestart() {
        // capture (0) -> review (1) -> saved (2) slides forward
        XCTAssertTrue(Motion.slidesForward(from: 0, to: 1))
        XCTAssertTrue(Motion.slidesForward(from: 1, to: 2))
        // "Discard and start over": review -> capture slides back
        XCTAssertFalse(Motion.slidesForward(from: 1, to: 0))
        XCTAssertFalse(Motion.slidesForward(from: 2, to: 0))
        // "Dictate another": saved -> capture begins a new run, so forward
        XCTAssertTrue(Motion.slidesForward(from: 2, to: 0, startsNewRun: true))
        // back is the mirror of forward
        XCTAssertNotEqual(Motion.slidesForward(from: 0, to: 1), Motion.slidesForward(from: 1, to: 0))
    }

    func testRubberBandResistsAtZeroMidAndLargeOvershoot() {
        XCTAssertEqual(Motion.rubberBand(0, dim: 400), 0)
        // (1 - 1 / (100 * 0.55 / 400 + 1)) * 400
        XCTAssertEqual(Motion.rubberBand(100, dim: 400), 48.351648, accuracy: 0.001)
        XCTAssertLessThan(Motion.rubberBand(100, dim: 400), 100, "resists: less than 1:1")
        let far = Motion.rubberBand(100_000, dim: 400)
        XCTAssertLessThan(far, 400, "never exceeds the container")
        XCTAssertGreaterThan(far, 390, "approaches the container size asymptotically")
    }

    func testRubberBandIsMonotonicSymmetricAndSafeOnZeroDim() {
        var previous: CGFloat = 0
        for overshoot in stride(from: CGFloat(10), through: 1000, by: 10) {
            let value = Motion.rubberBand(overshoot, dim: 300)
            XCTAssertGreaterThan(value, previous)
            previous = value
        }
        XCTAssertEqual(Motion.rubberBand(-80, dim: 300), -Motion.rubberBand(80, dim: 300), accuracy: 0.0001)
        XCTAssertEqual(Motion.rubberBand(50, dim: 0), 0)
        XCTAssertEqual(Motion.rubberBand(50, dim: 300, c: 1), (1 - 1 / (50.0 / 300 + 1)) * 300, accuracy: 0.0001)
    }

    func testShakeOffsetsAtCycleBoundaries() {
        let travel = Motion.shakeTravel
        let swings = Motion.shakeSwings
        // At rest (integer trigger) the view is not displaced.
        for rest in [0.0, 1.0, 2.0, 7.0] {
            XCTAssertEqual(ShakeEffect.offset(progress: rest, travel: travel, swings: swings), 0, accuracy: 1e-9)
        }
        // Four swings across one bump: +, -, +, -, back to 0.
        XCTAssertEqual(ShakeEffect.offset(progress: 0.125, travel: travel, swings: swings), 6, accuracy: 1e-9)
        XCTAssertEqual(ShakeEffect.offset(progress: 0.25, travel: travel, swings: swings), 0, accuracy: 1e-9)
        XCTAssertEqual(ShakeEffect.offset(progress: 0.375, travel: travel, swings: swings), -6, accuracy: 1e-9)
        XCTAssertEqual(ShakeEffect.offset(progress: 0.625, travel: travel, swings: swings), 6, accuracy: 1e-9)
        XCTAssertEqual(ShakeEffect.offset(progress: 0.875, travel: travel, swings: swings), -6, accuracy: 1e-9)
        XCTAssertEqual(ShakeEffect.offset(progress: 1.125, travel: travel, swings: swings), 6, accuracy: 1e-9)
    }

    func testReleaseVelocityIsAFractionOfTheRemainingDistance() {
        XCTAssertEqual(Motion.normalisedVelocity(pointVelocity: 600, distance: 300), 2, accuracy: 1e-9)
        XCTAssertEqual(Motion.normalisedVelocity(pointVelocity: -150, distance: 300), -0.5, accuracy: 1e-9)
        XCTAssertEqual(Motion.normalisedVelocity(pointVelocity: 900, distance: 0), 0, "no distance, no carried velocity")
        XCTAssertEqual(Motion.releaseSpring(velocity: 1.5),
                       Animation.interpolatingSpring(stiffness: 400, damping: 35, initialVelocity: 1.5))
        XCTAssertEqual(Motion.releaseSpring(pointVelocity: 600, distance: 300),
                       Motion.releaseSpring(velocity: 2))
    }
}
