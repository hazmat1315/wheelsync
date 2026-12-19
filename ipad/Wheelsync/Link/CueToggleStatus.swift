import Foundation

/// What a channel's headphone button tells the DJ about the cue reaching this iPad's headphones.
///
/// The button sends HeadphoneCue (PROTOCOL.md §7.7), which only routes the channel to the
/// desktop's cue bus. Whether anything reaches the iPad depends on the headphone stream (§10) and
/// on headphones being plugged in, so the button shows all of that, never just "lit".
enum CueToggleStatus: Equatable {
    /// The channel isn't cued.
    case off
    /// Cued; the stream is being set up.
    case requesting
    /// Cued, and its audio is arriving.
    case streaming
    /// Cued and streaming, but the iPad has no headphones, so playback is muted.
    case noHeadphones
    /// Cued and the stream was accepted, but no audio has arrived for a while.
    case stalled
    /// Cued, but the desktop turned the stream down or this iPad can't play it.
    case unavailable(String)
    /// Cued on the desktop (from its own mixer or another iPad) while this iPad isn't listening.
    case notMonitored

    init(isCued: Bool, monitor: CueMonitorState, hasHeadphones: Bool, isStalled: Bool) {
        guard isCued else {
            self = .off
            return
        }
        switch monitor {
        case .off:
            self = .notMonitored
        case .requesting:
            self = .requesting
        case .unavailable(let reason):
            self = .unavailable(reason)
        case .playing:
            if isStalled {
                self = .stalled
            } else if !hasHeadphones {
                self = .noHeadphones
            } else {
                self = .streaming
            }
        }
    }

    var isCued: Bool {
        return self != .off
    }

    /// Fits under the button.
    var label: String {
        switch self {
        case .off: return "Cue"
        case .requesting: return "Starting…"
        case .streaming: return "In phones"
        case .noHeadphones: return "Plug in phones"
        case .stalled: return "No audio"
        case .unavailable: return "Unavailable"
        case .notMonitored: return "Not on iPad"
        }
    }

    /// The whole story, for VoiceOver and the toast.
    var detail: String {
        switch self {
        case .off: return "Not cued"
        case .requesting: return "Starting the headphone stream"
        case .streaming: return "Playing in the iPad headphones"
        case .noHeadphones: return "Cued, but no headphones are plugged into the iPad"
        case .stalled: return "Cued, but no audio is arriving from the desktop"
        case .unavailable(let reason): return "Headphone stream unavailable: \(reason)"
        case .notMonitored: return "Cued on the desktop, but this iPad isn't listening"
        }
    }

    /// Something is in the way of hearing it.
    var isWarning: Bool {
        switch self {
        case .off, .requesting, .streaming:
            return false
        case .noHeadphones, .stalled, .unavailable, .notMonitored:
            return true
        }
    }
}
