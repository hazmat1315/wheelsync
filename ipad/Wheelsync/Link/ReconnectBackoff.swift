import Foundation

/// Exponential reconnect delays from PROTOCOL.md §5.3: 1 s, 2 s, 4 s … capped at 10 s.
struct ReconnectBackoff: Equatable {
    static let maximumDelay: Double = 10

    private(set) var attempt = 0

    /// Delay before the next attempt, in seconds. Advances the attempt counter.
    mutating func nextDelay() -> Double {
        // The exponent is bounded so the shift cannot overflow after hours of retries.
        let exponent = min(attempt, 10)
        attempt += 1
        return min(Double(1 << exponent), ReconnectBackoff.maximumDelay)
    }

    mutating func reset() {
        attempt = 0
    }
}
