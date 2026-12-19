import Foundation

/// Playhead extrapolation between 30 Hz `DeckPosition` updates (PROTOCOL.md §9.2).
///
/// All times are client-clock seconds. Corrections of more than 50 ms snap; smaller ones blend over
/// 100 ms. The loop wrap is predicted locally so a short loop doesn't overshoot between updates.
struct PlayheadTracker {
    static let snapThreshold = 0.05
    static let blendDuration = 0.1
    /// Stop extrapolating when updates dry up (link lost) rather than run off on our own.
    static let maximumExtrapolation = 1.0

    var durationS: Double = 0
    /// Active loop, or nil.
    var loop: ClosedRange<Double>?
    /// While the record is held the playhead follows the platter, not the tempo.
    var isHeld = false

    private(set) var isPlaying = false
    private(set) var tempo: Double = 1
    private var anchorPosition: Double = 0
    private var anchorTime: Double = 0
    private var correction: Double = 0
    private var correctionStart: Double = 0

    /// - Parameter sampledAt: when the server took the sample, on the client clock.
    mutating func update(
        positionS: Double, playing: Bool, tempo newTempo: Double, sampledAt: Double, now: Double
    ) {
        let shown = position(at: now)
        anchorPosition = positionS
        // Clock jitter must not place the sample in our future.
        anchorTime = min(sampledAt, now)
        isPlaying = playing
        tempo = newTempo
        correction = 0
        let target = position(at: now)
        let difference = shown - target
        if abs(difference) <= PlayheadTracker.snapThreshold {
            correction = difference
            correctionStart = now
        }
    }

    /// Local echo for scratching and searching: move the playhead now and let the server confirm.
    mutating func scrub(bySeconds delta: Double) {
        anchorPosition += delta
    }

    func position(at now: Double) -> Double {
        var result = anchorPosition
        if isPlaying && !isHeld {
            let elapsed = min(max(0, now - anchorTime), PlayheadTracker.maximumExtrapolation)
            result += tempo * elapsed
        }
        if let loop = loop, isPlaying, !isHeld {
            let length = loop.upperBound - loop.lowerBound
            if length > 0.001 && anchorPosition <= loop.upperBound && result > loop.upperBound {
                let overshoot = result - loop.upperBound
                result = loop.lowerBound + overshoot.truncatingRemainder(dividingBy: length)
            }
        }
        let blend = 1 - (now - correctionStart) / PlayheadTracker.blendDuration
        result += correction * min(max(blend, 0), 1)
        result = max(0, result)
        if durationS > 0 {
            result = min(result, durationS)
        }
        return result
    }
}

/// Platter rotation. The finger drives it while touched; otherwise it follows the playhead at
/// 1 rev / 1.8 s. The offset keeps the hand-over continuous, so the platter never jumps.
struct PlatterAngle {
    private var offsetRevs: Double = 0
    private var heldRevs: Double?

    var isHeld: Bool {
        return heldRevs != nil
    }

    func revolutions(playhead: Double) -> Double {
        if let held = heldRevs {
            return held
        }
        return playhead / LinkProtocol.secondsPerRevolution + offsetRevs
    }

    mutating func grab(playhead: Double) {
        if heldRevs == nil {
            heldRevs = revolutions(playhead: playhead)
        }
    }

    mutating func rotate(byRevs delta: Double) {
        if let held = heldRevs {
            heldRevs = held + delta
        }
    }

    mutating func release(playhead: Double) {
        guard let held = heldRevs else {
            return
        }
        offsetRevs = held - playhead / LinkProtocol.secondsPerRevolution
        heldRevs = nil
    }
}
