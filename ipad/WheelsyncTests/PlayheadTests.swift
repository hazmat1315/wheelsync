import Foundation
import Testing

@testable import Wheelsync

struct PlayheadTests {
    private func close(_ a: Double, _ b: Double, _ tolerance: Double = 1e-9) -> Bool {
        return abs(a - b) < tolerance
    }

    private func playing(at position: Double, tempo: Double = 1) -> PlayheadTracker {
        var tracker = PlayheadTracker()
        tracker.durationS = 300
        tracker.update(positionS: position, playing: true, tempo: tempo, sampledAt: 100, now: 100)
        return tracker
    }

    @Test func extrapolatesAtTheEffectiveTempo() {
        let tracker = playing(at: 10, tempo: 1.04)
        #expect(close(tracker.position(at: 100.5), 10.52))
    }

    @Test func pausedDecksStandStill() {
        var tracker = PlayheadTracker()
        tracker.durationS = 300
        tracker.update(positionS: 42, playing: false, tempo: 1, sampledAt: 100, now: 100)
        #expect(tracker.position(at: 100.9) == 42)
    }

    @Test func compensatesForNetworkDelay() {
        var tracker = PlayheadTracker()
        tracker.durationS = 300
        tracker.update(positionS: 10, playing: true, tempo: 1, sampledAt: 99.98, now: 100)
        #expect(close(tracker.position(at: 100), 10.02))
    }

    @Test func smallErrorsBlendOverAHundredMilliseconds() {
        var tracker = playing(at: 10)
        // We show 11.0 at t = 101; the server says 10.97.
        tracker.update(positionS: 10.97, playing: true, tempo: 1, sampledAt: 101, now: 101)
        #expect(close(tracker.position(at: 101), 11.0))
        #expect(close(tracker.position(at: 101.05), 10.97 + 0.05 + 0.015))
        #expect(close(tracker.position(at: 101.1), 11.07))
        #expect(close(tracker.position(at: 101.2), 11.17))
    }

    @Test func bigJumpsSnap() {
        var tracker = playing(at: 10)
        tracker.update(positionS: 60, playing: true, tempo: 1, sampledAt: 100.5, now: 100.5)
        #expect(tracker.position(at: 100.5) == 60)
    }

    @Test func stopsExtrapolatingWhenUpdatesDryUp() {
        let tracker = playing(at: 10)
        #expect(close(tracker.position(at: 150), 11))
    }

    @Test func staysInsideTheTrack() {
        let tracker = playing(at: 299.9)
        #expect(tracker.position(at: 100.9) == 300)
    }

    @Test func activeLoopsWrapLocally() {
        var tracker = playing(at: 11.9)
        tracker.loop = 10...12
        #expect(close(tracker.position(at: 100.05), 11.95))
        #expect(close(tracker.position(at: 100.3), 10.2))
    }

    @Test func aHeldRecordFollowsTheFingerOnly() {
        var tracker = playing(at: 10)
        tracker.isHeld = true
        #expect(tracker.position(at: 100.5) == 10)
        tracker.scrub(bySeconds: -0.4)
        #expect(close(tracker.position(at: 100.5), 9.6))
    }

    @Test func platterRotatesOncePerOnePointEightSeconds() {
        let platter = PlatterAngle()
        #expect(close(platter.revolutions(playhead: 3.6), 2))
    }

    @Test func platterIsContinuousThroughGrabAndRelease() {
        var platter = PlatterAngle()
        let before = platter.revolutions(playhead: 18)
        platter.grab(playhead: 18)
        #expect(platter.isHeld)
        #expect(platter.revolutions(playhead: 99) == before)
        platter.rotate(byRevs: -0.3)
        platter.release(playhead: 17)
        #expect(!platter.isHeld)
        #expect(close(platter.revolutions(playhead: 17), before - 0.3))
        #expect(close(platter.revolutions(playhead: 18.8), before + 0.7))
    }

    // MARK: Clock

    @Test func clockOffsetUsesHalfTheRoundTrip() {
        var clock = ClockSync()
        #expect(clock.offsetUs == nil)
        clock.addSample(clientSentUs: 1_000_000, serverUs: 5_005_000, nowUs: 1_010_000)
        #expect(clock.offsetUs == 4_000_000)
        #expect(clock.lastRoundTripUs == 10_000)
        #expect(clock.clientSeconds(serverUs: 5_005_000) == 1.005)
    }

    @Test func clockMedianIgnoresASpike() {
        var clock = ClockSync()
        for index in 0..<8 {
            let sent = UInt64(1_000_000 * (index + 1))
            let delay: UInt64 = index == 4 ? 400_000 : 4_000
            // The whole spike is on the way back, which skews that one sample by 198 ms.
            clock.addSample(
                clientSentUs: sent, serverUs: sent + 7_000_000 + 2_000, nowUs: sent + delay)
        }
        #expect(clock.offsetUs == 7_000_000)
    }

    @Test func clockSurvivesNonsenseSamples() {
        var clock = ClockSync()
        clock.addSample(clientSentUs: 10, serverUs: 5, nowUs: 1)
        clock.addSample(clientSentUs: 1, serverUs: UInt64.max, nowUs: 2)
        #expect(clock.offsetUs == nil)
        #expect(clock.clientSeconds(serverUs: 1) == nil)
    }

    // MARK: Meters

    @Test func metersHoldThenFallTwentyDecibelsPerSecond() {
        var meter = MeterBallistics()
        meter.update(1, now: 10)
        meter.update(0, now: 10.01)
        #expect(close(meter.level(at: 10.29), 1))
        #expect(close(meter.level(at: 11.3), 0.1, 1e-6))
    }

    @Test func steadyMetersDoNotDecay() {
        var meter = MeterBallistics()
        meter.update(0.5, now: 10)
        #expect(meter.level(at: 60) == 0.5)
    }

    @Test func meterScaleCoversFortyEightDecibels() {
        #expect(MeterBallistics.meterFraction(0) == 0)
        #expect(MeterBallistics.meterFraction(1) == 1)
        #expect(close(MeterBallistics.meterFraction(pow(10, -24.0 / 20)), 0.5, 1e-6))
    }
}
