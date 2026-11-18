import XCTest
import SwiftUI

/// Pins the pure parts of the shared motion kit (Shared/Motion.swift): the token
/// values the owner's rules name, the rubber-band curve, the shake offsets and
/// the velocity conversion. The visual behaviour is checked on a device.
final class MotionTests: XCTestCase {
    func testTokensMatchTheOwnersRules() {
        XCTAssertEqual(Motion.press, Animation.snappy(duration: 0.15))
        XCTAssertEqual(Motion.enter, Animation.snappy)
        XCTAssertEqual(Motion.expand, Animation.snappy)
        XCTAssertEqual(Motion.slide, Animation.smooth)
        XCTAssertEqual(Motion.exit, Animation.easeIn(duration: 0.14))
        XCTAssertEqual(Motion.reducedFade, Animation.easeOut(duration: 0.15))
        XCTAssertEqual(Motion.shake, Animation.linear(duration: 0.35))
        XCTAssertEqual(Motion.enterScale, 0.97)
        XCTAssertEqual(Motion.exitScale, 0.98)
        XCTAssertEqual(Motion.pressScale, 0.97)
        XCTAssertEqual(Motion.shakeTravel, 6)
        XCTAssertEqual(Motion.shakeSwings, 4)
        XCTAssertEqual(Motion.rubberBandC, 0.55)
        XCTAssertGreaterThan(Motion.enterScale, 0, "entrances never scale from zero")
    }

    func testReduceMotionSwapsEveryAnimationForTheShortFade() {
        XCTAssertEqual(Motion.resolved(Motion.slide, reduceMotion: true), Motion.reducedFade)
        XCTAssertEqual(Motion.resolved(Motion.press, reduceMotion: true), Motion.reducedFade)
        XCTAssertEqual(Motion.resolved(Motion.slide, reduceMotion: false), Motion.slide)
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
