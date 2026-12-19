import Foundation

/// Whether this iPad may work the decks (PROTOCOL.md §5.4). One iPad is in control at a time; the
/// others watch until they take control.
enum ControlRoleState: Equatable {
    /// The desktop hasn't said. Desktops from before roles never do, and let everyone control.
    case unannounced
    case active
    /// `controller` is the iPad in control, or nil when none is connected.
    case viewer(controller: String?)

    init(role: ControlRole, controller: String) {
        switch role {
        case .active:
            self = .active
        case .viewer:
            self = .viewer(controller: controller.isEmpty ? nil : controller)
        }
    }

    var canControl: Bool {
        switch self {
        case .unannounced, .active:
            return true
        case .viewer:
            return false
        }
    }
}

extension LinkMessage {
    /// Messages the desktop refuses from a viewer.
    var needsControl: Bool {
        switch self {
        case .transport, .jogTouch, .jog, .pitch, .seek, .crossfader, .crossfaderCurve,
            .channelFader, .trim, .eq, .filter, .masterVolume, .headphoneCue, .headphoneMix, .fx,
            .hotCue, .loop, .sync, .loadTrack, .youTubeDownload:
            return true
        default:
            return false
        }
    }
}

/// Matches `CueStreamConfig` answers to requests, so that the answer to "off" isn't taken for the
/// answer to the "on" that followed it (PROTOCOL.md §10.2).
struct CueRequestTracker {
    private var latest: UInt32 = 0
    private var unanswered = 0

    mutating func sent(_ requestID: UInt32) {
        latest = requestID
        unanswered += 1
    }

    /// Whether an answer is about the latest request. Older ones have been overtaken by it.
    mutating func isCurrent(_ requestID: UInt32) -> Bool {
        unanswered = max(0, unanswered - 1)
        if requestID != 0 {
            return requestID == latest
        }
        // Desktops from before `request_id` answer every request in order, so count.
        return unanswered == 0
    }

    mutating func reset() {
        self = CueRequestTracker()
    }
}
