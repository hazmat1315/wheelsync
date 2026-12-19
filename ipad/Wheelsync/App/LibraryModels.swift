import Foundation

/// The library list on screen: a search, or one playlist.
struct LibraryState: Equatable {
    static let pageSize: UInt16 = 100

    var query = ""
    var playlist: PlaylistSummary?
    var tracks: [TrackSummary] = []
    var total = 0
    var error: String?
    /// The request we are waiting for; replies to older ones are ignored.
    var requestID: UInt32?
    var playlists: [PlaylistSummary] = []

    var isLoading: Bool {
        return requestID != nil
    }

    var canLoadMore: Bool {
        return !isLoading && tracks.count < total
    }

    /// Applies one page. Returns false for a stale reply.
    mutating func receive(
        requestID id: UInt32, total newTotal: Int, offset: Int, page: [TrackSummary]
    ) -> Bool {
        guard id == requestID else {
            return false
        }
        requestID = nil
        error = nil
        if offset == 0 {
            tracks = page
        } else if offset == tracks.count {
            tracks.append(contentsOf: page)
        }
        // An empty page means the list shrank on the desktop; don't keep asking for more.
        total = page.isEmpty ? tracks.count : newTotal
        return true
    }
}

struct YouTubeState: Equatable {
    var query = ""
    var results: [YouTubeResult] = []
    var error: String?
    var requestID: UInt32?

    var isSearching: Bool {
        return requestID != nil
    }
}

struct DownloadItem: Equatable, Identifiable {
    var id: UInt32
    var url: String
    var title: String
    var stage: DownloadStage = .queued
    var percent: Double = 0
    var trackID: UInt64?
    var message = ""
    /// The link dropped before the result arrived: progress events don't survive a reconnect.
    var isInterrupted = false

    var isActive: Bool {
        return !isInterrupted && stage != .done && stage != .failed
    }

    var statusText: String {
        if isInterrupted {
            return "Connection lost. Retry to check."
        }
        switch stage {
        case .queued: return "Queued"
        case .downloading: return "Downloading \(Int(min(max(percent, 0), 100)))%"
        case .converting: return "Converting"
        case .done: return "In library"
        case .failed: return message.isEmpty ? "Failed" : message
        }
    }
}

/// A first tap on "load" for a playing deck. A second tap for the same track confirms it.
struct ReplaceRequest: Equatable {
    /// How long the question stays open.
    static let window = 4.0

    var deck: DeckID
    var trackID: UInt64
    var expires: Double
}

struct Toast: Equatable, Identifiable {
    var id: Int
    var text: String
    var isWarning: Bool
    var expires: Double
}

enum CueMonitorState: Equatable {
    case off
    case requesting
    case playing
    /// The desktop turned the stream down (v1 desktops always do) or it can't be played here.
    case unavailable(String)
}
