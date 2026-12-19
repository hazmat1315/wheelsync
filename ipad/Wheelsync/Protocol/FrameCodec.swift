import Foundation

/// Binary codec for Wheelsync Link frames: 8-byte header (§3.2) + payload (§5–§10).
enum FrameCodec {
    static func encode(_ message: LinkMessage, seq: UInt32) throws -> Data {
        var payload = ByteWriter()
        let type = try encodePayload(message, &payload)
        var frame = ByteWriter()
        frame.u16(type.rawValue)
        frame.u16(0)
        frame.u32(seq)
        frame.raw(payload.bytes)
        return Data(frame.bytes)
    }

    /// Decodes one frame. Trailing bytes are ignored (§3.3 rule 2); unknown types throw
    /// `CodecError.unknownType`, which receivers must ignore (§3.3 rule 1).
    static func decode(_ data: Data) throws -> LinkFrame {
        var reader = ByteReader([UInt8](data))
        let rawType = try reader.u16()
        _ = try reader.u16()
        let seq = try reader.u32()
        guard let type = MessageType(rawValue: rawType) else {
            throw CodecError.unknownType(rawType)
        }
        let message = try decodePayload(type, &reader)
        return LinkFrame(seq: seq, message: message)
    }

    // MARK: - Encoding

    private static func encodePayload(
        _ message: LinkMessage, _ w: inout ByteWriter
    ) throws -> MessageType {
        switch message {
        case .hello(let hello):
            w.u16(hello.protocolVersion)
            w.u16(hello.minProtocolVersion)
            w.bytes16(hello.clientID)
            w.str(hello.deviceName)
            w.str(hello.appVersion)
            w.str(hello.pairingToken)
            return .hello
        case .helloAck(let ack):
            w.u16(ack.protocolVersion)
            w.bytes16(ack.serverID)
            w.str(ack.serverName)
            w.str(ack.appVersion)
            w.u8(ack.status.rawValue)
            w.u32(ack.sessionID)
            return .helloAck
        case .pairPin(let pin):
            w.str(pin)
            return .pairPin
        case .pairResult(let success, let token, let attemptsRemaining):
            w.bool(success)
            w.str(token)
            w.u8(attemptsRemaining)
            return .pairResult
        case .goodbye(let reason, let text):
            w.u8(reason.rawValue)
            w.str(text)
            return .goodbye
        case .controlRole(let role, let controller):
            w.u8(role.rawValue)
            w.str(controller)
            return .controlRole
        case .takeControl:
            return .takeControl
        case .ping(let clientTimeUs):
            w.u64(clientTimeUs)
            return .ping
        case .pong(let clientTimeUs, let serverTimeUs):
            w.u64(clientTimeUs)
            w.u64(serverTimeUs)
            return .pong
        case .error(let code, let refSeq, let text):
            w.u16(code)
            w.u32(refSeq)
            w.str(text)
            return .error
        case .notice(let level, let text):
            w.u8(level.rawValue)
            w.str(text)
            return .notice
        case .transport, .jogTouch, .jog, .pitch, .seek, .fx, .hotCue, .loop, .sync:
            return encodeDeckControl(message, &w)
        case .crossfader, .crossfaderCurve, .channelFader, .trim, .eq, .filter, .masterVolume,
            .headphoneCue, .headphoneMix:
            return encodeMixerControl(message, &w)
        case .libraryQuery, .libraryResults, .playlistsRequest, .playlists,
            .playlistTracksRequest, .loadTrack, .youTubeSearch, .youTubeResults,
            .youTubeDownload, .downloadProgress:
            return try encodeLibrary(message, &w)
        case .deckState, .deckPosition, .mixerState, .trackInfo, .meters, .waveformRequest,
            .waveformData, .cueStreamRequest, .cueStreamConfig, .cueAudio:
            return try encodeState(message, &w)
        }
    }

    private static func encodeDeckControl(
        _ message: LinkMessage, _ w: inout ByteWriter
    ) -> MessageType {
        switch message {
        case .transport(let deck, let action):
            w.deck(deck)
            w.u8(action.rawValue)
            return .transport
        case .jogTouch(let deck, let touched):
            w.deck(deck)
            w.bool(touched)
            return .jogTouch
        case .jog(let deck, let mode, let deltaRevs):
            w.deck(deck)
            w.u8(mode.rawValue)
            w.f32(deltaRevs)
            return .jog
        case .pitch(let deck, let position, let rangePct):
            w.deck(deck)
            w.f32(position)
            w.u8(rangePct)
            return .pitch
        case .seek(let deck, let positionS):
            w.deck(deck)
            w.f64(positionS)
            return .seek
        case .fx(let deck, let kind, let action, let amount, let beats):
            w.deck(deck)
            w.u8(kind.rawValue)
            w.u8(action.rawValue)
            w.f32(amount)
            w.f32(beats)
            return .fx
        case .hotCue(let deck, let index, let action):
            w.deck(deck)
            w.u8(index)
            w.u8(action.rawValue)
            return .hotCue
        case .loop(let deck, let action, let beats):
            w.deck(deck)
            w.u8(action.rawValue)
            w.f32(beats)
            return .loop
        case .sync(let deck, let action):
            w.deck(deck)
            w.u8(action.rawValue)
            return .sync
        default:
            preconditionFailure("not a deck control")
        }
    }

    private static func encodeMixerControl(
        _ message: LinkMessage, _ w: inout ByteWriter
    ) -> MessageType {
        switch message {
        case .crossfader(let position):
            w.f32(position)
            return .crossfader
        case .crossfaderCurve(let curve):
            w.u8(curve.rawValue)
            return .crossfaderCurve
        case .channelFader(let deck, let value):
            w.deck(deck)
            w.f32(value)
            return .channelFader
        case .trim(let deck, let gainDb):
            w.deck(deck)
            w.f32(gainDb)
            return .trim
        case .eq(let deck, let band, let gainDb):
            w.deck(deck)
            w.u8(band.rawValue)
            w.f32(gainDb)
            return .eq
        case .filter(let deck, let value):
            w.deck(deck)
            w.f32(value)
            return .filter
        case .masterVolume(let value):
            w.f32(value)
            return .masterVolume
        case .headphoneCue(let deck, let enabled):
            w.deck(deck)
            w.bool(enabled)
            return .headphoneCue
        case .headphoneMix(let value):
            w.f32(value)
            return .headphoneMix
        default:
            preconditionFailure("not a mixer control")
        }
    }

    private static func encodeLibrary(
        _ message: LinkMessage, _ w: inout ByteWriter
    ) throws -> MessageType {
        switch message {
        case .libraryQuery(let requestID, let query, let offset, let limit):
            w.u32(requestID)
            w.str(query)
            w.u32(offset)
            w.u16(limit)
            return .libraryQuery
        case .libraryResults(let requestID, let total, let offset, let tracks):
            w.u32(requestID)
            w.u32(total)
            w.u32(offset)
            try w.count16(tracks.count, "tracks")
            for track in tracks {
                writeTrack(track, &w)
            }
            return .libraryResults
        case .playlistsRequest(let requestID):
            w.u32(requestID)
            return .playlistsRequest
        case .playlists(let requestID, let playlists):
            w.u32(requestID)
            try w.count16(playlists.count, "playlists")
            for playlist in playlists {
                w.u64(playlist.id)
                w.str(playlist.name)
                w.u32(playlist.trackCount)
            }
            return .playlists
        case .playlistTracksRequest(let requestID, let playlistID, let offset, let limit):
            w.u32(requestID)
            w.u64(playlistID)
            w.u32(offset)
            w.u16(limit)
            return .playlistTracksRequest
        case .loadTrack(let deck, let trackID):
            w.deck(deck)
            w.u64(trackID)
            return .loadTrack
        case .youTubeSearch(let requestID, let query, let limit):
            w.u32(requestID)
            w.str(query)
            w.u8(limit)
            return .youTubeSearch
        case .youTubeResults(let requestID, let results):
            w.u32(requestID)
            try w.count16(results.count, "results")
            for result in results {
                w.str(result.videoID)
                w.str(result.url)
                w.str(result.title)
                w.str(result.uploader)
                w.u32(result.durationS)
            }
            return .youTubeResults
        case .youTubeDownload(let requestID, let url):
            w.u32(requestID)
            w.str(url)
            return .youTubeDownload
        case .downloadProgress(let requestID, let stage, let percent, let trackID, let text):
            w.u32(requestID)
            w.u8(stage.rawValue)
            w.f32(percent)
            w.u64(trackID ?? 0)
            w.str(text)
            return .downloadProgress
        default:
            preconditionFailure("not a library message")
        }
    }

    private static func encodeState(
        _ message: LinkMessage, _ w: inout ByteWriter
    ) throws -> MessageType {
        switch message {
        case .deckState(let state):
            writeDeckState(state, &w)
            return .deckState
        case .deckPosition(let position):
            w.deck(position.deck)
            w.bool(position.playing)
            w.f64(position.positionS)
            w.f32(position.effectiveTempo)
            w.u64(position.serverTimeUs)
            return .deckPosition
        case .mixerState(let mixer):
            writeMixer(mixer, &w)
            return .mixerState
        case .trackInfo(let deck, let track, let beatOffsetS):
            w.deck(deck)
            w.bool(track != nil)
            if let track = track {
                writeTrack(track, &w)
            }
            w.f64(beatOffsetS)
            return .trackInfo
        case .meters(let meters):
            w.f32(meters.deckA)
            w.f32(meters.deckB)
            w.f32(meters.masterL)
            w.f32(meters.masterR)
            return .meters
        case .waveformRequest(let request):
            w.u32(request.requestID)
            w.u64(request.trackID)
            w.u8(request.kind.rawValue)
            w.u32(request.startBin)
            w.u32(request.binCount)
            return .waveformRequest
        case .waveformData(let data):
            guard data.bins.count % WaveformData.bytesPerBin == 0 else {
                throw CodecError.invalidValue("bins")
            }
            w.u32(data.requestID)
            w.u64(data.trackID)
            w.u8(data.kind.rawValue)
            w.u32(data.sampleRate)
            w.u32(data.samplesPerBin)
            w.u32(data.totalBins)
            w.u32(data.startBin)
            w.u32(UInt32(data.bins.count / WaveformData.bytesPerBin))
            w.raw(data.bins)
            return .waveformData
        case .cueStreamRequest(let request):
            w.bool(request.enable)
            w.u8(request.codec.rawValue)
            w.u32(request.sampleRate)
            w.u8(request.channels)
            w.u16(request.bitrateKbps)
            w.u8(request.acceptCodecs)
            w.u32(request.requestID)
            return .cueStreamRequest
        case .cueStreamConfig(let config):
            w.bool(config.accepted)
            w.u32(config.streamID)
            w.u8(config.codec.rawValue)
            w.u32(config.sampleRate)
            w.u8(config.channels)
            w.u16(config.bitrateKbps)
            w.u16(config.framesPerPacket)
            try w.count16(config.codecConfig.count, "codec_config")
            w.raw(config.codecConfig)
            w.str(config.reason)
            w.u32(config.requestID)
            return .cueStreamConfig
        case .cueAudio(let audio):
            w.u32(audio.streamID)
            w.u32(audio.seq)
            w.u64(audio.ptsSamples)
            w.u32(UInt32(audio.payload.count))
            w.raw(audio.payload)
            return .cueAudio
        default:
            preconditionFailure("not a state message")
        }
    }

    // MARK: - Decoding

    private static func decodePayload(
        _ type: MessageType, _ r: inout ByteReader
    ) throws -> LinkMessage {
        switch type {
        case .hello:
            let version = try r.u16()
            let minVersion = try r.u16()
            let clientID = try r.bytes16()
            let deviceName = try r.str()
            let appVersion = try r.str()
            let token = try r.str()
            return .hello(
                Hello(
                    protocolVersion: version, minProtocolVersion: minVersion, clientID: clientID,
                    deviceName: deviceName, appVersion: appVersion, pairingToken: token))
        case .helloAck:
            let version = try r.u16()
            let serverID = try r.bytes16()
            let serverName = try r.str()
            let appVersion = try r.str()
            let status = try r.wireEnum(HelloStatus.self, "status")
            let sessionID = try r.u32()
            return .helloAck(
                HelloAck(
                    protocolVersion: version, serverID: serverID, serverName: serverName,
                    appVersion: appVersion, status: status, sessionID: sessionID))
        case .pairPin:
            return .pairPin(try r.str())
        case .pairResult:
            let success = try r.bool()
            let token = try r.str()
            let attempts = try r.u8()
            return .pairResult(success: success, token: token, attemptsRemaining: attempts)
        case .goodbye:
            let reason = try r.wireEnum(GoodbyeReason.self, "reason")
            return .goodbye(reason: reason, message: try r.str())
        case .controlRole:
            let role = try r.wireEnum(ControlRole.self, "role")
            return .controlRole(role, controller: try r.str())
        case .takeControl:
            return .takeControl
        case .ping:
            return .ping(clientTimeUs: try r.u64())
        case .pong:
            let client = try r.u64()
            let server = try r.u64()
            return .pong(clientTimeUs: client, serverTimeUs: server)
        case .error:
            let code = try r.u16()
            let refSeq = try r.u32()
            return .error(code: code, refSeq: refSeq, message: try r.str())
        case .notice:
            let level = try r.wireEnum(NoticeLevel.self, "level")
            return .notice(level: level, message: try r.str())
        case .transport, .jogTouch, .jog, .pitch, .seek, .fx, .hotCue, .loop, .sync:
            return try decodeDeckControl(type, &r)
        case .crossfader, .crossfaderCurve, .channelFader, .trim, .eq, .filter, .masterVolume,
            .headphoneCue, .headphoneMix:
            return try decodeMixerControl(type, &r)
        case .libraryQuery, .libraryResults, .playlistsRequest, .playlists,
            .playlistTracksRequest, .loadTrack, .youTubeSearch, .youTubeResults,
            .youTubeDownload, .downloadProgress:
            return try decodeLibrary(type, &r)
        case .deckState, .deckPosition, .mixerState, .trackInfo, .meters, .waveformRequest,
            .waveformData, .cueStreamRequest, .cueStreamConfig, .cueAudio:
            return try decodeState(type, &r)
        }
    }

    private static func decodeDeckControl(
        _ type: MessageType, _ r: inout ByteReader
    ) throws -> LinkMessage {
        let deck = try r.deck()
        switch type {
        case .transport:
            return .transport(deck, try r.wireEnum(TransportAction.self, "action"))
        case .jogTouch:
            return .jogTouch(deck, touched: try r.bool())
        case .jog:
            let mode = try r.wireEnum(JogMode.self, "mode")
            return .jog(deck, mode, deltaRevs: try r.f32())
        case .pitch:
            let position = try r.f32()
            return .pitch(deck, position: position, rangePct: try r.u8())
        case .seek:
            return .seek(deck, positionS: try r.f64())
        case .fx:
            let kind = try r.wireEnum(FXKind.self, "kind")
            let action = try r.wireEnum(FXAction.self, "action")
            let amount = try r.f32()
            let beats = try r.f32()
            return .fx(deck, kind, action, amount: amount, beats: beats)
        case .hotCue:
            let index = try r.u8()
            guard Int(index) < LinkProtocol.hotCueCount else {
                throw CodecError.invalidValue("hot cue index")
            }
            return .hotCue(deck, index: index, try r.wireEnum(HotCueAction.self, "action"))
        case .loop:
            let action = try r.wireEnum(LoopAction.self, "action")
            return .loop(deck, action, beats: try r.f32())
        case .sync:
            return .sync(deck, try r.wireEnum(SyncAction.self, "action"))
        default:
            preconditionFailure("not a deck control")
        }
    }

    private static func decodeMixerControl(
        _ type: MessageType, _ r: inout ByteReader
    ) throws -> LinkMessage {
        switch type {
        case .crossfader:
            return .crossfader(try r.f32())
        case .crossfaderCurve:
            return .crossfaderCurve(try r.wireEnum(CrossfaderCurve.self, "curve"))
        case .channelFader:
            let deck = try r.deck()
            return .channelFader(deck, try r.f32())
        case .trim:
            let deck = try r.deck()
            return .trim(deck, gainDb: try r.f32())
        case .eq:
            let deck = try r.deck()
            let band = try r.wireEnum(EQBand.self, "band")
            return .eq(deck, band, gainDb: try r.f32())
        case .filter:
            let deck = try r.deck()
            return .filter(deck, try r.f32())
        case .masterVolume:
            return .masterVolume(try r.f32())
        case .headphoneCue:
            let deck = try r.deck()
            return .headphoneCue(deck, enabled: try r.bool())
        case .headphoneMix:
            return .headphoneMix(try r.f32())
        default:
            preconditionFailure("not a mixer control")
        }
    }

    private static func decodeLibrary(
        _ type: MessageType, _ r: inout ByteReader
    ) throws -> LinkMessage {
        switch type {
        case .libraryQuery:
            let requestID = try r.u32()
            let query = try r.str()
            let offset = try r.u32()
            let limit = try r.u16()
            return .libraryQuery(requestID: requestID, query: query, offset: offset, limit: limit)
        case .libraryResults:
            let requestID = try r.u32()
            let total = try r.u32()
            let offset = try r.u32()
            let count = Int(try r.u16())
            var tracks: [TrackSummary] = []
            for _ in 0..<count {
                tracks.append(try readTrack(&r))
            }
            return .libraryResults(
                requestID: requestID, total: total, offset: offset, tracks: tracks)
        case .playlistsRequest:
            return .playlistsRequest(requestID: try r.u32())
        case .playlists:
            let requestID = try r.u32()
            let count = Int(try r.u16())
            var playlists: [PlaylistSummary] = []
            for _ in 0..<count {
                let id = try r.u64()
                let name = try r.str()
                let trackCount = try r.u32()
                playlists.append(PlaylistSummary(id: id, name: name, trackCount: trackCount))
            }
            return .playlists(requestID: requestID, playlists: playlists)
        case .playlistTracksRequest:
            let requestID = try r.u32()
            let playlistID = try r.u64()
            let offset = try r.u32()
            let limit = try r.u16()
            return .playlistTracksRequest(
                requestID: requestID, playlistID: playlistID, offset: offset, limit: limit)
        case .loadTrack:
            let deck = try r.deck()
            return .loadTrack(deck, trackID: try r.u64())
        case .youTubeSearch:
            let requestID = try r.u32()
            let query = try r.str()
            return .youTubeSearch(requestID: requestID, query: query, limit: try r.u8())
        case .youTubeResults:
            let requestID = try r.u32()
            let count = Int(try r.u16())
            var results: [YouTubeResult] = []
            for _ in 0..<count {
                let videoID = try r.str()
                let url = try r.str()
                let title = try r.str()
                let uploader = try r.str()
                let duration = try r.u32()
                results.append(
                    YouTubeResult(
                        videoID: videoID, url: url, title: title, uploader: uploader,
                        durationS: duration))
            }
            return .youTubeResults(requestID: requestID, results: results)
        case .youTubeDownload:
            let requestID = try r.u32()
            return .youTubeDownload(requestID: requestID, url: try r.str())
        case .downloadProgress:
            let requestID = try r.u32()
            let stage = try r.wireEnum(DownloadStage.self, "state")
            let percent = try r.f32()
            let trackID = try r.u64()
            let text = try r.str()
            return .downloadProgress(
                requestID: requestID, stage: stage, percent: percent,
                trackID: trackID == 0 ? nil : trackID, message: text)
        default:
            preconditionFailure("not a library message")
        }
    }

    private static func decodeState(
        _ type: MessageType, _ r: inout ByteReader
    ) throws -> LinkMessage {
        switch type {
        case .deckState:
            return .deckState(try readDeckState(&r))
        case .deckPosition:
            let deck = try r.deck()
            let playing = try r.bool()
            let position = try r.f64()
            let tempo = try r.f32()
            let serverTime = try r.u64()
            return .deckPosition(
                DeckPosition(
                    deck: deck, playing: playing, positionS: position, effectiveTempo: tempo,
                    serverTimeUs: serverTime))
        case .mixerState:
            return .mixerState(try readMixer(&r))
        case .trackInfo:
            let deck = try r.deck()
            let hasTrack = try r.bool()
            var track: TrackSummary?
            if hasTrack {
                track = try readTrack(&r)
            }
            return .trackInfo(deck, track: track, beatOffsetS: try r.f64())
        case .meters:
            let deckA = try r.f32()
            let deckB = try r.f32()
            let left = try r.f32()
            let right = try r.f32()
            return .meters(Meters(deckA: deckA, deckB: deckB, masterL: left, masterR: right))
        case .waveformRequest:
            let requestID = try r.u32()
            let trackID = try r.u64()
            let kind = try r.wireEnum(WaveformKind.self, "kind")
            let startBin = try r.u32()
            let binCount = try r.u32()
            return .waveformRequest(
                WaveformRequest(
                    requestID: requestID, trackID: trackID, kind: kind, startBin: startBin,
                    binCount: binCount))
        case .waveformData:
            let requestID = try r.u32()
            let trackID = try r.u64()
            let kind = try r.wireEnum(WaveformKind.self, "kind")
            let sampleRate = try r.u32()
            let samplesPerBin = try r.u32()
            let totalBins = try r.u32()
            let startBin = try r.u32()
            let count = Int(try r.u32())
            let bins = Array(try r.take(count * WaveformData.bytesPerBin))
            return .waveformData(
                WaveformData(
                    requestID: requestID, trackID: trackID, kind: kind, sampleRate: sampleRate,
                    samplesPerBin: samplesPerBin, totalBins: totalBins, startBin: startBin,
                    bins: bins))
        case .cueStreamRequest:
            let enable = try r.bool()
            let codec = CueCodec(rawValue: try r.u8())
            let sampleRate = try r.u32()
            let channels = try r.u8()
            let bitrate = try r.u16()
            let acceptCodecs = try r.remaining > 0 ? r.u8() : 0
            let requestID = try r.remaining > 0 ? r.u32() : 0
            return .cueStreamRequest(
                CueStreamRequest(
                    enable: enable, codec: codec, sampleRate: sampleRate, channels: channels,
                    bitrateKbps: bitrate, acceptCodecs: acceptCodecs, requestID: requestID))
        case .cueStreamConfig:
            let accepted = try r.bool()
            let streamID = try r.u32()
            let codec = CueCodec(rawValue: try r.u8())
            let sampleRate = try r.u32()
            let channels = try r.u8()
            let bitrate = try r.u16()
            let framesPerPacket = try r.u16()
            let configCount = Int(try r.u16())
            let codecConfig = Array(try r.take(configCount))
            let reason = try r.str()
            let requestID = try r.remaining > 0 ? r.u32() : 0
            return .cueStreamConfig(
                CueStreamConfig(
                    accepted: accepted, streamID: streamID, codec: codec, sampleRate: sampleRate,
                    channels: channels, bitrateKbps: bitrate, framesPerPacket: framesPerPacket,
                    codecConfig: codecConfig, reason: reason, requestID: requestID))
        case .cueAudio:
            let streamID = try r.u32()
            let seq = try r.u32()
            let pts = try r.u64()
            let count = Int(try r.u32())
            let payload = Array(try r.take(count))
            return .cueAudio(
                CueAudio(streamID: streamID, seq: seq, ptsSamples: pts, payload: payload))
        default:
            preconditionFailure("not a state message")
        }
    }

    // MARK: - Composite fields

    private static func writeTrack(_ track: TrackSummary, _ w: inout ByteWriter) {
        w.u64(track.id)
        w.str(track.title)
        w.str(track.artist)
        w.u32(track.durationMs)
        w.f32(track.bpm ?? 0)
        w.u8(track.key?.wireValue ?? MusicalKey.unknownWire)
        w.u8(track.source.rawValue)
    }

    private static func readTrack(_ r: inout ByteReader) throws -> TrackSummary {
        let id = try r.u64()
        let title = try r.str()
        let artist = try r.str()
        let durationMs = try r.u32()
        let bpm = try r.f32()
        let key = MusicalKey(wire: try r.u8())
        let source = try r.wireEnum(TrackSource.self, "source")
        return TrackSummary(
            id: id, title: title, artist: artist, durationMs: durationMs,
            bpm: bpm > 0 ? bpm : nil, key: key, source: source)
    }

    private static func writeDeckState(_ state: DeckState, _ w: inout ByteWriter) {
        var flags: UInt16 = 0
        if state.playing { flags |= 1 }
        if state.loopActive { flags |= 2 }
        if state.syncEnabled { flags |= 4 }
        if state.jogTouched { flags |= 8 }
        w.deck(state.deck)
        w.u16(flags)
        w.u64(state.trackID ?? 0)
        w.f64(state.positionS)
        w.f64(state.durationS)
        w.f32(state.tempoRatio)
        w.f32(state.pitchPosition)
        w.u8(state.pitchRangePct)
        w.f32(state.originalBPM ?? 0)
        w.f64(state.beatOffsetS)
        w.u8(state.key?.wireValue ?? MusicalKey.unknownWire)
        w.f64(state.cuePointS)
        for index in 0..<LinkProtocol.hotCueCount {
            w.optTime(state.hotCues[index])
        }
        w.optTime(state.loopInS)
        w.optTime(state.loopOutS)
        for index in 0..<FXKind.allCases.count {
            let slot = state.fx[index]
            w.bool(slot.enabled)
            w.f32(slot.amount)
            w.f32(slot.beats)
        }
    }

    private static func readDeckState(_ r: inout ByteReader) throws -> DeckState {
        var state = DeckState(deck: try r.deck())
        let flags = try r.u16()
        state.playing = flags & 1 != 0
        state.loopActive = flags & 2 != 0
        state.syncEnabled = flags & 4 != 0
        state.jogTouched = flags & 8 != 0
        let trackID = try r.u64()
        state.trackID = trackID == 0 ? nil : trackID
        state.positionS = try r.f64()
        state.durationS = try r.f64()
        state.tempoRatio = try r.f32()
        state.pitchPosition = try r.f32()
        state.pitchRangePct = try r.u8()
        let bpm = try r.f32()
        state.originalBPM = bpm > 0 ? bpm : nil
        state.beatOffsetS = try r.f64()
        state.key = MusicalKey(wire: try r.u8())
        state.cuePointS = try r.f64()
        for index in 0..<LinkProtocol.hotCueCount {
            state.hotCues[index] = try r.optTime()
        }
        state.loopInS = try r.optTime()
        state.loopOutS = try r.optTime()
        for index in 0..<FXKind.allCases.count {
            let enabled = try r.bool()
            let amount = try r.f32()
            let beats = try r.f32()
            state.fx[index] = FXSlot(enabled: enabled, amount: amount, beats: beats)
        }
        return state
    }

    private static func writeMixer(_ mixer: MixerState, _ w: inout ByteWriter) {
        w.f32(mixer.crossfader)
        w.u8(mixer.curve.rawValue)
        w.f32(mixer.masterVolume)
        w.f32(mixer.headphoneMix)
        for index in 0..<2 {
            let channel = mixer.channels[index]
            w.f32(channel.fader)
            w.f32(channel.trimDb)
            w.f32(channel.eqDb[0])
            w.f32(channel.eqDb[1])
            w.f32(channel.eqDb[2])
            w.f32(channel.filter)
            w.bool(channel.cue)
        }
    }

    private static func readMixer(_ r: inout ByteReader) throws -> MixerState {
        var mixer = MixerState()
        mixer.crossfader = try r.f32()
        mixer.curve = try r.wireEnum(CrossfaderCurve.self, "curve")
        mixer.masterVolume = try r.f32()
        mixer.headphoneMix = try r.f32()
        for index in 0..<2 {
            var channel = ChannelState()
            channel.fader = try r.f32()
            channel.trimDb = try r.f32()
            let low = try r.f32()
            let mid = try r.f32()
            let high = try r.f32()
            channel.eqDb = [low, mid, high]
            channel.filter = try r.f32()
            channel.cue = try r.bool()
            mixer.channels[index] = channel
        }
        return mixer
    }
}

/// Per-connection sequence counter (§3.2: starts at 1, +1 per frame, wraps).
struct FrameSequencer {
    private var last: UInt32 = 0

    mutating func next() -> UInt32 {
        last = last &+ 1
        return last
    }
}
