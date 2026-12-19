import Foundation

/// Constants from PROTOCOL.md §1–§3.
enum LinkProtocol {
    static let version: UInt16 = 1
    static let minVersion: UInt16 = 1
    static let defaultPort: UInt16 = 47290
    static let serviceType = "_wheelsync._tcp"
    static let hotCueCount = 8
    /// One platter revolution at 33⅓ RPM, in seconds of audio.
    static let secondsPerRevolution = 1.8
    static let maxWaveformBinsPerMessage: UInt32 = 8192
    static let headerSize = 8
}

enum DeckID: UInt8, CaseIterable, Hashable {
    case a = 0
    case b = 1

    var index: Int {
        return Int(rawValue)
    }

    var label: String {
        return self == .a ? "A" : "B"
    }

    var other: DeckID {
        return self == .a ? .b : .a
    }
}

enum TransportAction: UInt8, CaseIterable {
    case play = 0
    case pause = 1
    case togglePlay = 2
    case cueDown = 3
    case cueUp = 4
    case jumpToStart = 5
}

enum JogMode: UInt8, CaseIterable {
    case bend = 0
    case scratch = 1
}

enum EQBand: UInt8, CaseIterable, Hashable {
    case low = 0
    case mid = 1
    case high = 2
}

enum CrossfaderCurve: UInt8, CaseIterable {
    case smooth = 0
    case linear = 1
    case sharp = 2
}

enum FXKind: UInt8, CaseIterable, Hashable {
    case echo = 0
    case reverb = 1
    case filterSweep = 2
    case beatLoop = 3
}

enum FXAction: UInt8, CaseIterable {
    case off = 0
    case on = 1
    case toggle = 2
    case setParams = 3
}

enum HotCueAction: UInt8, CaseIterable {
    case set = 0
    case jump = 1
    case clear = 2
}

enum LoopAction: UInt8, CaseIterable {
    case loopIn = 0
    case loopOut = 1
    case exit = 2
    case reloop = 3
    case autoBeat = 4
    case halve = 5
    case double = 6
}

enum SyncAction: UInt8, CaseIterable {
    case beatMatchOnce = 0
    case enable = 1
    case disable = 2
}

enum TrackSource: UInt8, CaseIterable {
    case local = 0
    case youTube = 1
}

enum HelloStatus: UInt8, CaseIterable {
    case accepted = 0
    case pinRequired = 1
}

enum GoodbyeReason: UInt8, CaseIterable {
    case normal = 0
    case serverShutdown = 1
    case replaced = 2
    case timeout = 3
    case protocolError = 4
}

enum WaveformKind: UInt8, CaseIterable {
    case overview = 0
    case detail = 1
}

enum DownloadStage: UInt8, CaseIterable {
    case queued = 0
    case downloading = 1
    case converting = 2
    case done = 3
    case failed = 4
}

/// Codec number of the headphone stream (§10). Open-ended, unlike the enums above: a number this
/// version doesn't know still decodes, so the desktop's answer is read and can be turned down instead
/// of being dropped as malformed. `CueCodecTable` says what can be played.
struct CueCodec: RawRepresentable, Hashable {
    let rawValue: UInt8

    static let pcmS16 = CueCodec(rawValue: 1)
    static let opus = CueCodec(rawValue: 2)

    /// This codec's bit in `CueStreamRequest.acceptCodecs`.
    var acceptBit: UInt8 {
        return rawValue < 8 ? 1 << rawValue : 0
    }
}

/// What this client may do (§5.4).
enum ControlRole: UInt8, CaseIterable {
    case viewer = 0
    case active = 1
}

enum NoticeLevel: UInt8, CaseIterable {
    case info = 0
    case warning = 1
}

/// Known `Error` codes (§6.3). Unknown codes stay available as raw values in `LinkMessage.error`.
enum LinkErrorCode: UInt16, CaseIterable {
    case malformed = 1
    case unknownMessage = 2
    case notPaired = 3
    case badPin = 4
    case pairingLocked = 5
    case incompatibleVersion = 6
    case invalidDeck = 7
    case trackNotFound = 8
    case loadFailed = 9
    case outOfRange = 10
    case busy = 11
    case downloadFailed = 12
    case unsupported = 13
    case internalError = 14
    case notActive = 15
}

/// Camelot key. Wire index = `(number − 1) × 2 + (B ? 1 : 0)`; anything ≥ 24 is unknown.
struct MusicalKey: Equatable, Hashable {
    static let unknownWire: UInt8 = 0xFF

    let wireValue: UInt8

    init?(wire: UInt8) {
        guard wire < 24 else {
            return nil
        }
        wireValue = wire
    }

    var camelot: String {
        let number = Int(wireValue) / 2 + 1
        let letter = wireValue % 2 == 1 ? "B" : "A"
        return "\(number)\(letter)"
    }
}

struct TrackSummary: Equatable, Identifiable, Hashable {
    var id: UInt64
    var title: String
    var artist: String
    var durationMs: UInt32
    var bpm: Float?
    var key: MusicalKey?
    var source: TrackSource
}

struct PlaylistSummary: Equatable, Identifiable, Hashable {
    var id: UInt64
    var name: String
    var trackCount: UInt32
}

struct YouTubeResult: Equatable, Hashable {
    var videoID: String
    var url: String
    var title: String
    var uploader: String
    var durationS: UInt32
}

struct FXSlot: Equatable {
    var enabled = false
    var amount: Float = 0.5
    var beats: Float = 1.0
}

struct DeckState: Equatable {
    var deck: DeckID
    var playing = false
    var loopActive = false
    var syncEnabled = false
    var jogTouched = false
    var trackID: UInt64?
    var positionS: Double = 0
    var durationS: Double = 0
    var tempoRatio: Float = 1
    var pitchPosition: Float = 0
    var pitchRangePct: UInt8 = 8
    var originalBPM: Float?
    var beatOffsetS: Double = 0
    var key: MusicalKey?
    var cuePointS: Double = 0
    /// Always `LinkProtocol.hotCueCount` entries.
    var hotCues: [Double?] = Array(repeating: nil, count: LinkProtocol.hotCueCount)
    var loopInS: Double?
    var loopOutS: Double?
    /// Indexed by `FXKind.rawValue`; always 4 entries.
    var fx: [FXSlot] = Array(repeating: FXSlot(), count: FXKind.allCases.count)

    init(deck: DeckID) {
        self.deck = deck
    }

    var effectiveBPM: Float? {
        guard let bpm = originalBPM else {
            return nil
        }
        return bpm * tempoRatio
    }

    func slot(_ kind: FXKind) -> FXSlot {
        return fx[Int(kind.rawValue)]
    }
}

struct ChannelState: Equatable {
    var fader: Float = 1
    var trimDb: Float = 0
    /// Indexed by `EQBand.rawValue`; always 3 entries.
    var eqDb: [Float] = [0, 0, 0]
    var filter: Float = 0
    var cue = false
}

struct MixerState: Equatable {
    var crossfader: Float = 0
    var curve: CrossfaderCurve = .smooth
    var masterVolume: Float = 0.8
    var headphoneMix: Float = 0
    /// Indexed by `DeckID.index`; always 2 entries.
    var channels: [ChannelState] = [ChannelState(), ChannelState()]
}

struct DeckPosition: Equatable {
    var deck: DeckID
    var playing: Bool
    var positionS: Double
    var effectiveTempo: Float
    var serverTimeUs: UInt64
}

struct Meters: Equatable {
    var deckA: Float = 0
    var deckB: Float = 0
    var masterL: Float = 0
    var masterR: Float = 0
}

struct Hello: Equatable {
    var protocolVersion: UInt16 = LinkProtocol.version
    var minProtocolVersion: UInt16 = LinkProtocol.minVersion
    var clientID: [UInt8]
    var deviceName: String
    var appVersion: String
    var pairingToken: String
}

struct HelloAck: Equatable {
    var protocolVersion: UInt16
    var serverID: [UInt8]
    var serverName: String
    var appVersion: String
    var status: HelloStatus
    var sessionID: UInt32
}

struct WaveformRequest: Equatable {
    var requestID: UInt32
    var trackID: UInt64
    var kind: WaveformKind
    var startBin: UInt32
    var binCount: UInt32
}

struct WaveformData: Equatable {
    static let bytesPerBin = 4

    var requestID: UInt32
    var trackID: UInt64
    var kind: WaveformKind
    var sampleRate: UInt32
    var samplesPerBin: UInt32
    var totalBins: UInt32
    var startBin: UInt32
    /// 4 bytes per bin: peak, low, mid, high.
    var bins: [UInt8]
}

struct CueStreamRequest: Equatable {
    var enable: Bool
    var codec: CueCodec
    var sampleRate: UInt32
    var channels: UInt8
    var bitrateKbps: UInt16
    /// Other codecs this app can play: bit n = codec n. 0 when the sender predates the field.
    var acceptCodecs: UInt8 = 0
    /// Comes back in the answer. 0 when the sender predates the field.
    var requestID: UInt32 = 0

    /// Opus, or PCM if the desktop can't encode it.
    static let opus = CueStreamRequest(
        enable: true, codec: .opus, sampleRate: 48_000, channels: 2, bitrateKbps: 128,
        acceptCodecs: CueCodec.pcmS16.acceptBit)

    /// PCM only. The bitrate is informational: 48 kHz × 16 bit × 2 ch.
    static let pcmFallback = CueStreamRequest(
        enable: true, codec: .pcmS16, sampleRate: 48_000, channels: 2, bitrateKbps: 1536)

    static let stop = CueStreamRequest(
        enable: false, codec: .pcmS16, sampleRate: 48_000, channels: 2, bitrateKbps: 1536)
}

struct CueStreamConfig: Equatable {
    var accepted: Bool
    var streamID: UInt32
    var codec: CueCodec
    var sampleRate: UInt32
    var channels: UInt8
    var bitrateKbps: UInt16
    var framesPerPacket: UInt16
    var codecConfig: [UInt8]
    var reason: String
    /// The request this answers, or whose stream has ended. 0 when the desktop predates the field.
    var requestID: UInt32 = 0
}

struct CueAudio: Equatable {
    var streamID: UInt32
    var seq: UInt32
    var ptsSamples: UInt64
    var payload: [UInt8]
}

/// Lower-case hex helpers for server ids (mDNS TXT `id` is 32 hex chars, HelloAck carries raw bytes).
enum Hex {
    static func string(_ bytes: [UInt8]) -> String {
        let digits = Array("0123456789abcdef")
        var result = ""
        for byte in bytes {
            result.append(digits[Int(byte >> 4)])
            result.append(digits[Int(byte & 0x0F)])
        }
        return result
    }

    static func bytes(_ string: String) -> [UInt8]? {
        let characters = Array(string)
        guard characters.count % 2 == 0 else {
            return nil
        }
        var result: [UInt8] = []
        var index = 0
        while index < characters.count {
            guard let high = characters[index].hexDigitValue,
                let low = characters[index + 1].hexDigitValue
            else {
                return nil
            }
            result.append(UInt8(high * 16 + low))
            index += 2
        }
        return result
    }
}
