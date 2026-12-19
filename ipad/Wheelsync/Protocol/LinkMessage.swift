import Foundation

/// Every Wheelsync Link v1 message (PROTOCOL.md §4). Pure values: no I/O, no device APIs.
enum LinkMessage: Equatable {
    // Session
    case hello(Hello)
    case helloAck(HelloAck)
    case pairPin(String)
    case pairResult(success: Bool, token: String, attemptsRemaining: UInt8)
    case goodbye(reason: GoodbyeReason, message: String)
    case controlRole(ControlRole, controller: String)
    case takeControl
    case ping(clientTimeUs: UInt64)
    case pong(clientTimeUs: UInt64, serverTimeUs: UInt64)
    // Deck controls
    case transport(DeckID, TransportAction)
    case jogTouch(DeckID, touched: Bool)
    case jog(DeckID, JogMode, deltaRevs: Float)
    case pitch(DeckID, position: Float, rangePct: UInt8)
    case seek(DeckID, positionS: Double)
    // Mixer controls
    case crossfader(Float)
    case crossfaderCurve(CrossfaderCurve)
    case channelFader(DeckID, Float)
    case trim(DeckID, gainDb: Float)
    case eq(DeckID, EQBand, gainDb: Float)
    case filter(DeckID, Float)
    case masterVolume(Float)
    case headphoneCue(DeckID, enabled: Bool)
    case headphoneMix(Float)
    // Performance
    case fx(DeckID, FXKind, FXAction, amount: Float, beats: Float)
    case hotCue(DeckID, index: UInt8, HotCueAction)
    case loop(DeckID, LoopAction, beats: Float)
    case sync(DeckID, SyncAction)
    // Library
    case libraryQuery(requestID: UInt32, query: String, offset: UInt32, limit: UInt16)
    case libraryResults(requestID: UInt32, total: UInt32, offset: UInt32, tracks: [TrackSummary])
    case playlistsRequest(requestID: UInt32)
    case playlists(requestID: UInt32, playlists: [PlaylistSummary])
    case playlistTracksRequest(requestID: UInt32, playlistID: UInt64, offset: UInt32, limit: UInt16)
    case loadTrack(DeckID, trackID: UInt64)
    case youTubeSearch(requestID: UInt32, query: String, limit: UInt8)
    case youTubeResults(requestID: UInt32, results: [YouTubeResult])
    case youTubeDownload(requestID: UInt32, url: String)
    case downloadProgress(
        requestID: UInt32, stage: DownloadStage, percent: Float, trackID: UInt64?, message: String)
    // State
    case deckState(DeckState)
    case deckPosition(DeckPosition)
    case mixerState(MixerState)
    case trackInfo(DeckID, track: TrackSummary?, beatOffsetS: Double)
    case meters(Meters)
    case waveformRequest(WaveformRequest)
    case waveformData(WaveformData)
    // Cue stream
    case cueStreamRequest(CueStreamRequest)
    case cueStreamConfig(CueStreamConfig)
    case cueAudio(CueAudio)
    // Status
    case error(code: UInt16, refSeq: UInt32, message: String)
    case notice(level: NoticeLevel, message: String)
}

/// Message type codes (§4).
enum MessageType: UInt16, CaseIterable {
    case hello = 0x0001
    case helloAck = 0x0002
    case pairPin = 0x0003
    case pairResult = 0x0004
    case goodbye = 0x0005
    case controlRole = 0x0006
    case takeControl = 0x0007
    case ping = 0x0010
    case pong = 0x0011
    case transport = 0x0100
    case jogTouch = 0x0101
    case jog = 0x0102
    case pitch = 0x0103
    case seek = 0x0104
    case crossfader = 0x0110
    case crossfaderCurve = 0x0111
    case channelFader = 0x0112
    case trim = 0x0113
    case eq = 0x0114
    case filter = 0x0115
    case masterVolume = 0x0116
    case headphoneCue = 0x0117
    case headphoneMix = 0x0118
    case fx = 0x0120
    case hotCue = 0x0130
    case loop = 0x0131
    case sync = 0x0132
    case libraryQuery = 0x0200
    case libraryResults = 0x0201
    case playlistsRequest = 0x0202
    case playlists = 0x0203
    case playlistTracksRequest = 0x0204
    case loadTrack = 0x0210
    case youTubeSearch = 0x0220
    case youTubeResults = 0x0221
    case youTubeDownload = 0x0222
    case downloadProgress = 0x0223
    case deckState = 0x0300
    case deckPosition = 0x0301
    case mixerState = 0x0302
    case trackInfo = 0x0303
    case meters = 0x0304
    case waveformRequest = 0x0310
    case waveformData = 0x0311
    case cueStreamRequest = 0x0400
    case cueStreamConfig = 0x0401
    case cueAudio = 0x0402
    case error = 0x0F00
    case notice = 0x0F01
}

/// One decoded frame: header sequence number plus message.
struct LinkFrame: Equatable {
    var seq: UInt32
    var message: LinkMessage
}
