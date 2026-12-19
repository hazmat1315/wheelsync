import Foundation

@testable import Wheelsync

/// Frames encoded by the desktop's reference codec (`wheelsync-core`, its `all_messages()` test list,
/// `seq` counting from 1), next to the values they stand for. If these match, the two ends agree.
enum GoldenFrames {
    struct Frame {
        var message: LinkMessage
        var hex: String
    }

    static let track = TrackSummary(
        id: 42, title: "Strobe (Original Mix) — ünïcode", artist: "Some Artist",
        durationMs: 634_000, bpm: 128, key: MusicalKey(wire: 14), source: .youTube)

    static let video = YouTubeResult(
        videoID: "tKi9Z-f6qX4", url: "https://www.youtube.com/watch?v=tKi9Z-f6qX4",
        title: "Strobe", uploader: "deadmau5", durationS: 634)

    static var busyDeck: DeckState {
        var state = DeckState(deck: .b)
        state.trackID = 7
        state.playing = true
        state.loopActive = true
        state.jogTouched = true
        state.positionS = 12.5
        state.durationS = 300.25
        state.tempoRatio = 1.04
        state.pitchPosition = 0.5
        state.originalBPM = 124
        state.beatOffsetS = 0.123
        state.key = MusicalKey(wire: 21)
        state.cuePointS = 3
        state.hotCues[0] = 1.5
        state.hotCues[7] = 250
        state.loopInS = 10
        state.loopOutS = 11.9
        state.fx[0] = FXSlot(enabled: true, amount: 0.3, beats: 0.75)
        return state
    }

    static var mixer: MixerState {
        var state = MixerState()
        state.crossfader = -0.25
        state.curve = .sharp
        state.channels[1].eqDb = [-26, 1.5, 6]
        state.channels[0].cue = true
        return state
    }

    static let waveform = WaveformData(
        requestID: 10, trackID: 42, kind: .overview, sampleRate: 44_100, samplesPerBin: 512,
        totalBins: 3, startBin: 0, bins: [255, 1, 2, 3, 0, 0, 0, 0, 9, 8, 7, 6])

    static let cueConfig = CueStreamConfig(
        accepted: false, streamID: 0, codec: .opus, sampleRate: 48_000, channels: 2,
        bitrateKbps: 128, framesPerPacket: 480, codecConfig: opusHead, reason: "not yet",
        requestID: 12)

    /// The example in PROTOCOL.md §10.3.
    static let opusHead: [UInt8] = [
        0x4F, 0x70, 0x75, 0x73, 0x48, 0x65, 0x61, 0x64, 0x01, 0x02, 0x38, 0x01, 0x80, 0xBB, 0x00,
        0x00, 0x00, 0x00, 0x00,
    ]

    /// In `seq` order: the first frame has seq 1.
    static var all: [Frame] {
        var frames: [Frame] = []
        func add(_ message: LinkMessage, _ hex: String) {
            frames.append(Frame(message: message, hex: hex))
        }
        add(
            .hello(Hello(clientID: [UInt8](repeating: 9, count: 16), deviceName: "Henry's iPad", appVersion: "0.1.0", pairingToken: "")),
            "010000000100000001000100090909090909090909090909090909090c0048656e7279277320695061640500302e312e300000")
        add(
            .helloAck(HelloAck(protocolVersion: 1, serverID: [UInt8](repeating: 3, count: 16), serverName: "Studio Mac", appVersion: "0.1.0", status: .pinRequired, sessionID: 77)),
            "02000000020000000100030303030303030303030303030303030a0053747564696f204d61630500302e312e30014d000000")
        add(
            .pairPin("012345"),
            "03000000030000000600303132333435")
        add(
            .pairResult(success: true, token: "abc", attemptsRemaining: 5),
            "040000000400000001030061626305")
        add(
            .goodbye(reason: .timeout, message: "bye"),
            "0500000005000000030300627965")
        add(
            .ping(clientTimeUs: 123_456_789),
            "100000000600000015cd5b0700000000")
        add(
            .pong(clientTimeUs: 1, serverTimeUs: UInt64.max),
            "11000000070000000100000000000000ffffffffffffffff")
        add(
            .transport(.a, .cueDown),
            "00010000080000000003")
        add(
            .jogTouch(.a, touched: true),
            "01010000090000000001")
        add(
            .jog(.a, .scratch, deltaRevs: -0.0625),
            "020100000a0000000001000080bd")
        add(
            .pitch(.a, position: -0.3, rangePct: 16),
            "030100000b000000009a9999be10")
        add(
            .seek(.a, positionS: 61.25),
            "040100000c000000000000000000a04e40")
        add(
            .crossfader(0.9),
            "100100000d0000006666663f")
        add(
            .crossfaderCurve(.linear),
            "110100000e00000001")
        add(
            .channelFader(.a, 0.7),
            "120100000f000000003333333f")
        add(
            .trim(.a, gainDb: -3),
            "130100001000000000000040c0")
        add(
            .eq(.a, .high, gainDb: -26),
            "140100001100000000020000d0c1")
        add(
            .filter(.a, -0.5),
            "150100001200000000000000bf")
        add(
            .masterVolume(0.8),
            "1601000013000000cdcc4c3f")
        add(
            .headphoneCue(.a, enabled: true),
            "17010000140000000001")
        add(
            .headphoneMix(0.25),
            "18010000150000000000803e")
        add(
            .fx(.a, .reverb, .toggle, amount: 0.4, beats: 2),
            "2001000016000000000102cdcccc3e00000040")
        add(
            .hotCue(.a, index: 7, .clear),
            "3001000017000000000702")
        add(
            .loop(.a, .autoBeat, beats: 4),
            "3101000018000000000400008040")
        add(
            .sync(.a, .beatMatchOnce),
            "32010000190000000000")
        add(
            .libraryQuery(requestID: 5, query: "daft", offset: 10, limit: 50),
            "000200001a000000050000000400646166740a0000003200")
        add(
            .libraryResults(requestID: 5, total: 1, offset: 0, tracks: [track]),
            "010200001b00000005000000010000000000000001002a0000000000000023005374726f626520284f726967696e616c204d69782920e2809420c3bc6ec3af636f64650b00536f6d652041727469737490ac0900000000430e01")
        add(
            .playlistsRequest(requestID: 6),
            "020200001c00000006000000")
        add(
            .playlists(requestID: 6, playlists: [PlaylistSummary(id: 1, name: "Warmup", trackCount: 12)]),
            "030200001d000000060000000100010000000000000006005761726d75700c000000")
        add(
            .playlistTracksRequest(requestID: 7, playlistID: 1, offset: 0, limit: 100),
            "040200001e000000070000000100000000000000000000006400")
        add(
            .loadTrack(.b, trackID: 42),
            "100200001f000000012a00000000000000")
        add(
            .youTubeSearch(requestID: 8, query: "deadmau5 strobe", limit: 10),
            "2002000020000000080000000f00646561646d617535207374726f62650a")
        add(
            .youTubeResults(requestID: 8, results: [video]),
            "21020000210000000800000001000b00744b69395a2d66367158342b0068747470733a2f2f7777772e796f75747562652e636f6d2f77617463683f763d744b69395a2d663671583406005374726f62650800646561646d6175357a020000")
        add(
            .youTubeDownload(requestID: 9, url: "https://youtu.be/x"),
            "220200002200000009000000120068747470733a2f2f796f7574752e62652f78")
        add(
            .downloadProgress(requestID: 9, stage: .done, percent: 100, trackID: 43, message: "ok"),
            "230200002300000009000000030000c8422b0000000000000002006f6b")
        add(
            .deckState(busyDeck),
            "0003000024000000010b00070000000000000000000000000029400000000000c47240b81e853f0000003f080000f842b0726891ed7cbf3f150000000000000840000000000000f83f000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf0000000000406f400000000000002440cdcccccccccc2740019a99993e0000403f000000003f0000803f000000003f0000803f000000003f0000803f")
        add(
            .deckState(DeckState(deck: .a)),
            "00030000250000000000000000000000000000000000000000000000000000000000000000803f0000000008000000000000000000000000ff0000000000000000000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000000000f0bf000000003f0000803f000000003f0000803f000000003f0000803f000000003f0000803f")
        add(
            .deckPosition(DeckPosition(deck: .a, playing: true, positionS: 33.3, effectiveTempo: 1.02, serverTimeUs: 99)),
            "010300002600000000016666666666a640405c8f823f6300000000000000")
        add(
            .mixerState(mixer),
            "0203000027000000000080be02cdcc4c3f000000000000803f0000000000000000000000000000000000000000010000803f000000000000d0c10000c03f0000c0400000000000")
        add(
            .trackInfo(.a, track: track, beatOffsetS: 0.05),
            "030300002800000000012a0000000000000023005374726f626520284f726967696e616c204d69782920e2809420c3bc6ec3af636f64650b00536f6d652041727469737490ac0900000000430e019a9999999999a93f")
        add(
            .trackInfo(.a, track: nil, beatOffsetS: 0),
            "030300002900000000000000000000000000")
        add(
            .meters(Meters(deckA: 0.5, deckB: 0.25, masterL: 0.9, masterR: 0.8)),
            "040300002a0000000000003f0000803e6666663fcdcc4c3f")
        add(
            .waveformRequest(WaveformRequest(requestID: 10, trackID: 42, kind: .detail, startBin: 1000, binCount: 4096)),
            "100300002b0000000a0000002a0000000000000001e803000000100000")
        add(
            .waveformData(waveform),
            "110300002c0000000a0000002a000000000000000044ac000000020000030000000000000003000000ff0102030000000009080706")
        add(
            .cueStreamRequest(CueStreamRequest(enable: true, codec: .opus, sampleRate: 48_000, channels: 2, bitrateKbps: 128, acceptCodecs: 2, requestID: 12)),
            "000400002d000000010280bb0000028000020c000000")
        add(
            .cueStreamConfig(cueConfig),
            "010400002e00000000000000000280bb0000028000e00113004f707573486561640102380180bb000000000007006e6f74207965740c000000")
        add(
            .cueAudio(CueAudio(streamID: 1, seq: 2, ptsSamples: 3, payload: [1, 2, 3, 4, 5])),
            "020400002f00000001000000020000000300000000000000050000000102030405")
        add(
            .error(code: 3, refSeq: 4, message: "pair first"),
            "000f0000300000000300040000000a0070616972206669727374")
        add(
            .notice(level: .warning, message: "low disk"),
            "010f0000310000000108006c6f77206469736b")
        add(
            .controlRole(.viewer, controller: "Henry's iPad"),
            "0600000032000000000c0048656e727927732069506164")
        add(
            .takeControl,
            "0700000033000000")
        return frames
    }
}
