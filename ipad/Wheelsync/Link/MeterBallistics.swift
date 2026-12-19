import Foundation

/// Peak meter smoothing suggested by PROTOCOL.md §9.5: hold 300 ms, then fall 20 dB/s.
struct MeterBallistics {
    static let holdTime = 0.3
    static let decayDbPerSecond = 20.0

    private var latest: Double = 0
    private var peak: Double = 0
    private var peakTime: Double = 0

    mutating func update(_ value: Float, now: Double) {
        let level = Double(max(0, value))
        // Compare with what is on screen before `latest` changes.
        let shown = self.level(at: now)
        latest = level
        if level >= shown {
            peak = level
            peakTime = now
        }
    }

    /// Linear level to draw. A steady input (the server only sends changes) never decays.
    func level(at now: Double) -> Double {
        let age = now - peakTime - MeterBallistics.holdTime
        guard age > 0 else {
            return max(peak, latest)
        }
        let decayed = peak * pow(10, -(age * MeterBallistics.decayDbPerSecond) / 20)
        return max(decayed, latest)
    }

    /// Maps a linear level to 0…1 over a −48…0 dB scale.
    static func meterFraction(_ level: Double) -> Double {
        guard level > 0 else {
            return 0
        }
        let decibels = 20 * log10(level)
        return min(max((decibels + 48) / 48, 0), 1)
    }
}
