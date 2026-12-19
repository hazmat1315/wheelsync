import Foundation
import Testing

@testable import Wheelsync

struct JogTrackerTests {
    private let radius = 100.0

    private func makeTracker() -> JogTracker {
        var tracker = JogTracker()
        tracker.radius = radius
        return tracker
    }

    /// Point at `turns` clockwise from 3 o'clock (y points down).
    private func point(_ turns: Double, _ distance: Double) -> (x: Double, y: Double) {
        let angle = turns * 2 * Double.pi
        return (x: cos(angle) * distance, y: sin(angle) * distance)
    }

    private func close(_ a: Double?, _ b: Double, tolerance: Double = 1e-9) -> Bool {
        guard let value = a else {
            return false
        }
        return abs(value - b) < tolerance
    }

    @Test func zonesSplitPlatterRingAndOutside() {
        #expect(JogTracker.zone(distanceFraction: 0) == .platter)
        #expect(JogTracker.zone(distanceFraction: 0.79) == .platter)
        #expect(JogTracker.zone(distanceFraction: 0.9) == .ring)
        #expect(JogTracker.zone(distanceFraction: 1.05) == .ring)
        #expect(JogTracker.zone(distanceFraction: 1.2) == nil)
    }

    @Test func movementAccumulatesUntilTaken() {
        var tracker = makeTracker()
        let accepted = tracker.began(id: 1, x: 50, y: 0)
        #expect(accepted)
        for step in 1...10 {
            let position = point(Double(step) * 0.01, 50)
            tracker.moved(id: 1, x: position.x, y: position.y)
        }
        let delta = tracker.takeDelta()
        #expect(delta?.mode == .scratch)
        #expect(close(delta?.revs, 0.1))
        #expect(tracker.takeDelta() == nil)
    }

    @Test func clockwiseIsPositiveAndBackwardsIsNegative() {
        var tracker = makeTracker()
        _ = tracker.began(id: 1, x: 50, y: 0)
        tracker.moved(id: 1, x: 0, y: 50)
        #expect(close(tracker.takeDelta()?.revs, 0.25))
        tracker.moved(id: 1, x: 50, y: 0)
        #expect(close(tracker.takeDelta()?.revs, -0.25))
    }

    @Test func fullTurnsCrossTheWrapWithoutJumping() {
        var tracker = makeTracker()
        _ = tracker.began(id: 1, x: 50, y: 0)
        var total = 0.0
        for step in 1...300 {
            let position = point(Double(step) / 100, 50)
            tracker.moved(id: 1, x: position.x, y: position.y)
            if step % 7 == 0, let delta = tracker.takeDelta() {
                total += delta.revs
            }
        }
        total += tracker.takeDelta()?.revs ?? 0
        #expect(abs(total - 3) < 1e-6)
    }

    @Test func ringTouchesBendWithoutHoldingThePlatter() {
        var tracker = makeTracker()
        _ = tracker.began(id: 1, x: 90, y: 0)
        #expect(!tracker.isPlatterTouched)
        #expect(tracker.isTouched)
        let position = point(0.05, 90)
        tracker.moved(id: 1, x: position.x, y: position.y)
        let delta = tracker.takeDelta()
        #expect(delta?.mode == .bend)
        #expect(close(delta?.revs, 0.05))
    }

    @Test func aTouchKeepsTheZoneItStartedIn() {
        var tracker = makeTracker()
        _ = tracker.began(id: 1, x: 70, y: 0)
        let position = point(0.1, 95)
        tracker.moved(id: 1, x: position.x, y: position.y)
        #expect(tracker.takeDelta()?.mode == .scratch)
    }

    @Test func secondFingerDoesNotDoubleTheSpeed() {
        var tracker = makeTracker()
        _ = tracker.began(id: 1, x: 50, y: 0)
        _ = tracker.began(id: 2, x: -50, y: 0)
        let first = point(0.1, 50)
        let second = point(0.6, 50)
        tracker.moved(id: 1, x: first.x, y: first.y)
        tracker.moved(id: 2, x: second.x, y: second.y)
        #expect(close(tracker.takeDelta()?.revs, 0.1))

        // When the driving finger lifts, the other one takes over from where it is.
        tracker.ended(id: 1)
        #expect(tracker.isPlatterTouched)
        let next = point(0.65, 50)
        tracker.moved(id: 2, x: next.x, y: next.y)
        #expect(close(tracker.takeDelta()?.revs, 0.05))
    }

    @Test func crossingTheSpindleDoesNotSpinTheRecord() {
        var tracker = makeTracker()
        _ = tracker.began(id: 1, x: 20, y: 0)
        tracker.moved(id: 1, x: 2, y: 1)
        tracker.moved(id: 1, x: -20, y: 0)
        #expect(tracker.takeDelta() == nil)
    }

    @Test func touchesOutsideTheWheelAreRefused() {
        var tracker = makeTracker()
        let accepted = tracker.began(id: 1, x: 130, y: 0)
        #expect(!accepted)
        tracker.moved(id: 1, x: 0, y: 130)
        #expect(tracker.takeDelta() == nil)
        #expect(!tracker.isTouched)
    }
}
