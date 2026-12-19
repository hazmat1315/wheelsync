import Foundation

/// Every continuous (or latching) control that gets local echo (PROTOCOL.md §13.1).
enum ControlID: Hashable {
    case crossfader
    case masterVolume
    case headphoneMix
    case fader(DeckID)
    case trim(DeckID)
    case eq(DeckID, EQBand)
    case filter(DeckID)
    case headphoneCue(DeckID)
    case pitch(DeckID)

    var range: ClosedRange<Float> {
        switch self {
        case .crossfader, .filter, .pitch:
            return -1...1
        case .masterVolume, .headphoneMix, .fader, .headphoneCue:
            return 0...1
        case .trim:
            return -12...12
        case .eq:
            return -26...6
        }
    }

    /// Where a double-tap puts the control.
    var defaultValue: Float {
        switch self {
        case .masterVolume:
            return 0.8
        case .fader:
            return 1
        case .crossfader, .headphoneMix, .trim, .eq, .filter, .headphoneCue, .pitch:
            return 0
        }
    }

    func clamp(_ value: Float) -> Float {
        guard value.isFinite else {
            return defaultValue
        }
        return min(max(value, range.lowerBound), range.upperBound)
    }

    /// The control's value according to the server.
    func value(mixer: MixerState, decks: [DeckState]) -> Float {
        switch self {
        case .crossfader:
            return mixer.crossfader
        case .masterVolume:
            return mixer.masterVolume
        case .headphoneMix:
            return mixer.headphoneMix
        case .fader(let deck):
            return mixer.channels[deck.index].fader
        case .trim(let deck):
            return mixer.channels[deck.index].trimDb
        case .eq(let deck, let band):
            return mixer.channels[deck.index].eqDb[Int(band.rawValue)]
        case .filter(let deck):
            return mixer.channels[deck.index].filter
        case .headphoneCue(let deck):
            return mixer.channels[deck.index].cue ? 1 : 0
        case .pitch(let deck):
            return decks[deck.index].pitchPosition
        }
    }

    /// The wire message that sets this control.
    func message(value: Float, pitchRangePct: UInt8) -> LinkMessage {
        switch self {
        case .crossfader:
            return .crossfader(value)
        case .masterVolume:
            return .masterVolume(value)
        case .headphoneMix:
            return .headphoneMix(value)
        case .fader(let deck):
            return .channelFader(deck, value)
        case .trim(let deck):
            return .trim(deck, gainDb: value)
        case .eq(let deck, let band):
            return .eq(deck, band, gainDb: value)
        case .filter(let deck):
            return .filter(deck, value)
        case .headphoneCue(let deck):
            return .headphoneCue(deck, enabled: value > 0.5)
        case .pitch(let deck):
            return .pitch(deck, position: value, rangePct: pitchRangePct)
        }
    }
}

/// Local echo: while a control is touched, and for 300 ms afterwards, the local value is shown and
/// the server's value for that control is ignored. After that the server wins.
struct ControlEcho {
    static let releaseHold = 0.3

    private struct Entry {
        var value: Float
        /// nil while touched; otherwise the time the hold ends.
        var expires: Double?
    }

    private var entries: [ControlID: Entry] = [:]

    mutating func begin(_ id: ControlID, value: Float) {
        entries[id] = Entry(value: value, expires: nil)
    }

    mutating func change(_ id: ControlID, value: Float, now: Double) {
        if entries[id] != nil && entries[id]?.expires == nil {
            entries[id]?.value = value
        } else {
            // A change without a touch (button, double-tap reset) holds for the release time only.
            entries[id] = Entry(value: value, expires: now + ControlEcho.releaseHold)
        }
    }

    mutating func end(_ id: ControlID, now: Double) {
        entries[id]?.expires = now + ControlEcho.releaseHold
    }

    /// The local value if it currently overrides the server's, else nil.
    func localValue(_ id: ControlID, now: Double) -> Float? {
        guard let entry = entries[id] else {
            return nil
        }
        if let expires = entry.expires, now >= expires {
            return nil
        }
        return entry.value
    }

    /// True when a hold has finished and `expire` should run (and the UI redraw).
    func hasExpired(now: Double) -> Bool {
        return entries.values.contains { entry in
            guard let expires = entry.expires else {
                return false
            }
            return now >= expires
        }
    }

    mutating func expire(now: Double) {
        entries = entries.filter { pair in
            guard let expires = pair.value.expires else {
                return true
            }
            return now < expires
        }
    }

    mutating func reset() {
        entries.removeAll()
    }
}

/// Pitch fader maths (§7.3).
enum PitchMath {
    static let ranges: [UInt8] = [8, 16, 50, 100]

    static func ratio(position: Float, rangePct: UInt8) -> Float {
        return 1 + position * Float(rangePct) / 100
    }

    /// Fader position that keeps the current tempo when the range changes (clamped if it can't).
    static func position(forRatio ratio: Float, rangePct: UInt8) -> Float {
        guard rangePct > 0 else {
            return 0
        }
        let position = (ratio - 1) * 100 / Float(rangePct)
        return min(max(position, -1), 1)
    }
}
