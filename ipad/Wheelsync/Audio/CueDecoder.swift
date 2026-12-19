import Foundation

enum CueDecoderError: Error, Equatable {
    case unsupportedCodec(CueCodec)
    case unsupportedFormat(String)
    case badPacket
}

/// Turns `CueAudio` payloads into samples. A compressed codec (Opus, AAC) slots in by adding a
/// conforming type and one case in `CueDecoderFactory`; nothing downstream changes.
protocol CueDecoder {
    /// Interleaved stereo float samples in −1…1. Mono sources are duplicated to both sides.
    mutating func decode(_ payload: [UInt8]) throws -> [Float]
}

enum CueDecoderFactory {
    static func make(for config: CueStreamConfig) throws -> any CueDecoder {
        guard (8_000...192_000).contains(config.sampleRate) else {
            throw CueDecoderError.unsupportedFormat("\(config.sampleRate) Hz")
        }
        switch config.codec {
        case .pcmS16:
            return try PCM16Decoder(channels: Int(config.channels))
        case .aacLC:
            throw CueDecoderError.unsupportedCodec(config.codec)
        }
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
