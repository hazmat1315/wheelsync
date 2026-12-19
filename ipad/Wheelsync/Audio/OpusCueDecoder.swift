import AVFoundation
import AudioToolbox
import Foundation

/// `OpusHead`, the `codec_config` of an Opus stream (PROTOCOL.md §10.3).
struct OpusHead: Equatable {
    let channels: Int
    /// Decoded frames to throw away at the start of the stream.
    let preSkip: Int

    /// Nil unless this is a mono or stereo header of a version we understand.
    init?(_ bytes: [UInt8]) {
        guard bytes.count >= 19, Array(bytes[0..<8]) == Array("OpusHead".utf8), bytes[8] == 1,
            bytes[9] == 1 || bytes[9] == 2, bytes[18] == 0
        else {
            return nil
        }
        channels = Int(bytes[9])
        preSkip = Int(bytes[10]) | Int(bytes[11]) << 8
    }
}

/// Opus through the decoder that ships with iOS (AudioToolbox), so the app carries no libopus.
struct OpusCueDecoder: CueDecoder {
    /// For longer gaps the decoder starts over instead of guessing (§10.3).
    static let maximumConcealedPackets = 5
    /// The longest packet Opus allows: 120 ms at 48 kHz.
    private static let maximumFrames: AVAudioFrameCount = 5760

    private let inputFormat: AVAudioFormat
    private let converter: AVAudioConverter
    private let output: AVAudioPCMBuffer
    private let framesPerPacket: Int
    private var framesToSkip: Int
    private var isFirstPacket = true

    init(config: CueStreamConfig) throws {
        guard let head = OpusHead(config.codecConfig), head.channels == Int(config.channels),
            config.sampleRate == 48_000, [240, 480, 960].contains(config.framesPerPacket)
        else {
            throw CueDecoderError.unsupportedFormat("Opus stream parameters")
        }
        var description = AudioStreamBasicDescription(
            mSampleRate: 48_000, mFormatID: kAudioFormatOpus, mFormatFlags: 0, mBytesPerPacket: 0,
            mFramesPerPacket: UInt32(config.framesPerPacket), mBytesPerFrame: 0,
            mChannelsPerFrame: UInt32(head.channels), mBitsPerChannel: 0, mReserved: 0)
        guard let source = AVAudioFormat(streamDescription: &description),
            let pcm = AVAudioFormat(
                standardFormatWithSampleRate: 48_000, channels: AVAudioChannelCount(head.channels)),
            let newConverter = AVAudioConverter(from: source, to: pcm),
            let buffer = AVAudioPCMBuffer(
                pcmFormat: pcm, frameCapacity: OpusCueDecoder.maximumFrames)
        else {
            throw CueDecoderError.unsupportedFormat("Opus is not available")
        }
        newConverter.primeMethod = .none
        inputFormat = source
        converter = newConverter
        output = buffer
        framesPerPacket = Int(config.framesPerPacket)
        framesToSkip = head.preSkip
    }

    mutating func decode(_ payload: [UInt8]) throws -> [Float] {
        guard !payload.isEmpty else {
            throw CueDecoderError.badPacket
        }
        let packet = AVAudioCompressedBuffer(
            format: inputFormat, packetCapacity: 1, maximumPacketSize: payload.count)
        payload.withUnsafeBytes { bytes in
            if let source = bytes.baseAddress {
                packet.data.copyMemory(from: source, byteCount: bytes.count)
            }
        }
        packet.byteLength = UInt32(payload.count)
        packet.packetCount = 1
        packet.packetDescriptions?.pointee = AudioStreamPacketDescription(
            mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: UInt32(payload.count))

        let feed = OnePacket(packet)
        output.frameLength = 0
        var failure: NSError?
        let status = converter.convert(to: output, error: &failure) { _, inputStatus in
            guard let next = feed.take() else {
                // Not the end of the stream: the next call brings the next packet.
                inputStatus.pointee = .noDataNow
                return nil
            }
            inputStatus.pointee = .haveData
            return next
        }
        guard status != .error, failure == nil, let channels = output.floatChannelData else {
            converter.reset()
            throw CueDecoderError.badPacket
        }

        let frames = Int(output.frameLength)
        if isFirstPacket {
            // Apple's decoder drops the first 120 frames itself. They are part of the encoder delay.
            isFirstPacket = false
            framesToSkip = max(0, framesToSkip - max(0, framesPerPacket - frames))
        }
        let skipped = min(framesToSkip, frames)
        framesToSkip -= skipped
        let left = channels[0]
        let right = output.format.channelCount == 2 ? channels[1] : left
        var samples: [Float] = []
        samples.reserveCapacity((frames - skipped) * 2)
        for frame in skipped..<frames {
            samples.append(left[frame])
            samples.append(right[frame])
        }
        return samples
    }

    mutating func packetsLost(_ count: Int) {
        if count > OpusCueDecoder.maximumConcealedPackets {
            converter.reset()
        }
    }
}

/// Hands one packet to the converter's input block, which runs inside `convert` on the same thread.
private final class OnePacket: @unchecked Sendable {
    private var packet: AVAudioCompressedBuffer?

    init(_ packet: AVAudioCompressedBuffer) {
        self.packet = packet
    }

    func take() -> AVAudioCompressedBuffer? {
        defer {
            packet = nil
        }
        return packet
    }
}
