import Foundation

/// Server clock offset from Ping/Pong samples (PROTOCOL.md §6.2), smoothed with a short median.
struct ClockSync {
    static let windowSize = 9

    private var offsets: [Int64] = []
    private(set) var lastRoundTripUs: UInt64?

    /// `server_time − client_time` in µs, or nil before the first Pong.
    var offsetUs: Int64? {
        guard !offsets.isEmpty else {
            return nil
        }
        let sorted = offsets.sorted()
        return sorted[sorted.count / 2]
    }

    mutating func addSample(clientSentUs: UInt64, serverUs: UInt64, nowUs: UInt64) {
        // A Pong from the future, or with absurd clocks, can't be used.
        let limit = UInt64(Int64.max / 4)
        guard nowUs >= clientSentUs, nowUs < limit, serverUs < limit else {
            return
        }
        let roundTrip = nowUs - clientSentUs
        lastRoundTripUs = roundTrip
        offsets.append(Int64(serverUs) - Int64(clientSentUs + roundTrip / 2))
        if offsets.count > ClockSync.windowSize {
            offsets.removeFirst()
        }
    }

    /// Converts a server timestamp to seconds on the client's clock.
    func clientSeconds(serverUs: UInt64) -> Double? {
        guard let offset = offsetUs, serverUs < UInt64(Int64.max / 4) else {
            return nil
        }
        return Double(Int64(serverUs) - offset) / 1_000_000
    }

    mutating func reset() {
        offsets.removeAll()
        lastRoundTripUs = nil
    }
}
