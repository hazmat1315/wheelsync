import Foundation

enum CueDecoderError: Error, Equatable {
    case unsupportedCodec(CueCodec)
    case unsupportedFormat(String)
    case badPacket
}

/// Turns `CueAudio` payloads into samples. A codec is a conforming type plus one row in
/// `CueCodecTable`; nothing downstream changes.
protocol CueDecoder {
    /// Interleaved stereo float samples in −1…1. Mono sources are duplicated to both sides.
    mutating func decode(_ payload: [UInt8]) throws -> [Float]
    /// `count` packets are missing before the next one. The caller plays silence for them.
    mutating func packetsLost(_ count: Int)
}

extension CueDecoder {
    mutating func packetsLost(_ count: Int) {}
}

/// Every codec this app can play, best first. Negotiation and decoding both read this table, and
/// nothing else in the app depends on a particular codec.
enum CueCodecTable {
    struct Entry {
        let codec: CueCodec
        /// What to ask the desktop for.
        let request: CueStreamRequest
        let makeDecoder: (CueStreamConfig) throws -> any CueDecoder
    }

    static let entries: [Entry] = [
        Entry(
            codec: .opus, request: .opus,
            makeDecoder: { config in
                return try OpusCueDecoder(config: config)
            }),
        Entry(
            codec: .pcmS16, request: .pcmFallback,
            makeDecoder: { config in
                return try PCM16Decoder(channels: Int(config.channels))
            }),
    ]

    static var request: CueStreamRequest {
        return entries[0].request
    }

    static func entry(for codec: CueCodec) -> Entry? {
        return entries.first { $0.codec == codec }
    }
}

enum CueDecoderFactory {
    static func make(for config: CueStreamConfig) throws -> any CueDecoder {
        guard (8_000...192_000).contains(config.sampleRate) else {
            throw CueDecoderError.unsupportedFormat("\(config.sampleRate) Hz")
        }
        // The desktop may pick another codec than the one requested.
        guard let entry = CueCodecTable.entry(for: config.codec) else {
            throw CueDecoderError.unsupportedCodec(config.codec)
        }
        return try entry.makeDecoder(config)
    }
}

/// PCM fallback: interleaved signed 16-bit little-endian.
struct PCM16Decoder: CueDecoder {
    let channels: Int

    init(channels: Int) throws {
        guard channels == 1 || channels == 2 else {
            throw CueDecoderError.unsupportedFormat("\(channels) channels")
        }
        self.channels = channels
    }

    mutating func decode(_ payload: [UInt8]) throws -> [Float] {
        guard payload.count % (2 * channels) == 0 else {
            throw CueDecoderError.badPacket
        }
        let sampleCount = payload.count / 2
        var output: [Float] = []
        output.reserveCapacity(channels == 1 ? sampleCount * 2 : sampleCount)
        for index in 0..<sampleCount {
            let low = UInt16(payload[index * 2])
            let high = UInt16(payload[index * 2 + 1])
            let sample = Float(Int16(bitPattern: low | (high << 8))) / 32_768
            output.append(sample)
            if channels == 1 {
                output.append(sample)
            }
        }
        return output
    }
}
