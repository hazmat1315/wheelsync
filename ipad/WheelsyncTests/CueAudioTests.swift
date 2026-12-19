import Foundation
import Testing

@testable import Wheelsync

struct CueAudioTests {
    private func config(
        codec: CueCodec = .pcmS16, sampleRate: UInt32 = 48_000, channels: UInt8 = 2
    ) -> CueStreamConfig {
        return CueStreamConfig(
            accepted: true, streamID: 7, codec: codec, sampleRate: sampleRate, channels: channels,
            bitrateKbps: 1536, framesPerPacket: 480, codecConfig: [], reason: "")
    }

    private func packet(_ seq: UInt32, frames: Int, value: Int16, stream: UInt32 = 7) -> CueAudio {
        let bits = UInt16(bitPattern: value)
        var payload: [UInt8] = []
        for _ in 0..<(frames * 2) {
            payload.append(UInt8(bits & 0xFF))
            payload.append(UInt8(bits >> 8))
        }
        return CueAudio(streamID: stream, seq: seq, ptsSamples: 0, payload: payload)
    }

    private func render(_ buffer: CueJitterBuffer, _ frames: Int) -> [Float] {
        var left = [Float](repeating: 9, count: frames)
        var right = [Float](repeating: 9, count: frames)
        left.withUnsafeMutableBufferPointer { leftPointer in
            right.withUnsafeMutableBufferPointer { rightPointer in
                buffer.render(
                    frames: frames, left: leftPointer.baseAddress!,
                    right: rightPointer.baseAddress!)
            }
        }
        #expect(left == right)
        return left
    }

    @Test func pcmDecodesLittleEndianStereo() throws {
        var decoder = try PCM16Decoder(channels: 2)
        let samples = try decoder.decode([0x00, 0x80, 0xFF, 0x7F, 0x00, 0x40, 0x00, 0x00])
        #expect(samples == [-1, 32_767.0 / 32_768, 0.5, 0])
    }

    @Test func monoIsDuplicatedToBothEars() throws {
        var decoder = try PCM16Decoder(channels: 1)
        #expect(try decoder.decode([0x00, 0x40]) == [0.5, 0.5])
    }

    @Test func partialFramesAreRejected() throws {
        var decoder = try PCM16Decoder(channels: 2)
        #expect(throws: CueDecoderError.badPacket) {
            _ = try decoder.decode([1, 2, 3])
        }
    }

    @Test func factoryRefusesWhatItCannotPlay() {
        #expect(throws: CueDecoderError.unsupportedCodec(.aacLC)) {
            _ = try CueDecoderFactory.make(for: self.config(codec: .aacLC))
        }
        #expect(throws: CueDecoderError.self) {
            _ = try CueDecoderFactory.make(for: self.config(channels: 6))
        }
        #expect(throws: CueDecoderError.self) {
            _ = try CueDecoderFactory.make(for: self.config(sampleRate: 0))
        }
    }

    @Test func everyCodecInTheTableCanBeRequestedAndDecoded() throws {
        #expect(CueCodecTable.request == .pcmFallback)
        #expect(Set(CueCodecTable.entries.map { $0.codec }).count == CueCodecTable.entries.count)
        for entry in CueCodecTable.entries {
            #expect(entry.request.codec == entry.codec)
            #expect(entry.request.enable)
            _ = try CueDecoderFactory.make(for: config(codec: entry.codec))
        }
    }

    @Test func playbackWaitsForTheJitterCushion() {
        let buffer = CueJitterBuffer(sampleRate: 1000, targetMs: 50, maximumMs: 120)
        buffer.push([Float](repeating: 0.5, count: 2 * 49))
        #expect(render(buffer, 10) == [Float](repeating: 0, count: 10))
        buffer.push([0.5, 0.5])
        #expect(render(buffer, 10) == [Float](repeating: 0.5, count: 10))
    }

    @Test func underrunsPlaySilenceAndRefillTheCushion() {
        let buffer = CueJitterBuffer(sampleRate: 1000, targetMs: 50, maximumMs: 120)
        buffer.push([Float](repeating: 0.5, count: 2 * 50))
        let output = render(buffer, 60)
        #expect(output == [Float](repeating: 0.5, count: 50) + [Float](repeating: 0, count: 10))
        buffer.push([Float](repeating: 0.5, count: 2 * 20))
        #expect(render(buffer, 10) == [Float](repeating: 0, count: 10))
    }

    @Test func latencyIsBoundedAfterABurst() {
        let buffer = CueJitterBuffer(sampleRate: 1000, targetMs: 50, maximumMs: 120)
        buffer.push([Float](repeating: 0.1, count: 2 * 250))
        buffer.push([Float](repeating: 0.9, count: 2 * 50))
        // 300 queued > 120 allowed: skip to the newest 50.
        #expect(render(buffer, 10) == [Float](repeating: 0.9, count: 10))
        #expect(buffer.queuedFrames == 40)
    }

    @Test func ringWrapsWithoutCorruption() {
        let buffer = CueJitterBuffer(sampleRate: 1000, targetMs: 50, maximumMs: 120)
        var nextIn: Float = 0
        var nextOut: Float = 0
        func push(_ frames: Int) {
            var samples: [Float] = []
            for _ in 0..<frames {
                samples.append(nextIn)
                samples.append(nextIn)
                nextIn += 1
            }
            buffer.push(samples)
        }
        push(60)
        for _ in 0..<200 {
            push(17)
            for value in render(buffer, 17) {
                #expect(value == nextOut)
                nextOut += 1
            }
        }
    }

    @Test func lostPacketsBecomeSilence() throws {
        var receiver = try CueStreamReceiver(config: config(sampleRate: 8000))
        // 8 kHz: the cushion is 400 frames.
        receiver.receive(packet(10, frames: 200, value: 16_384))
        receiver.receive(packet(12, frames: 200, value: 16_384))
        #expect(receiver.lostPackets == 1)
        let output = render(receiver.buffer, 600)
        #expect(output[199] == 0.5)
        #expect(output[200] == 0)
        #expect(output[399] == 0)
        #expect(output[400] == 0.5)
    }

    @Test func lateAndForeignPacketsAreIgnored() throws {
        var receiver = try CueStreamReceiver(config: config())
        receiver.receive(packet(5, frames: 10, value: 1))
        receiver.receive(packet(4, frames: 10, value: 1))
        receiver.receive(packet(6, frames: 10, value: 1, stream: 8))
        #expect(receiver.latePackets == 1)
        #expect(receiver.buffer.queuedFrames == 10)
    }

    @Test func packetCounterMayWrap() throws {
        var receiver = try CueStreamReceiver(config: config())
        receiver.receive(packet(UInt32.max, frames: 10, value: 1))
        receiver.receive(packet(0, frames: 10, value: 1))
        #expect(receiver.lostPackets == 0)
        #expect(receiver.buffer.queuedFrames == 20)
    }
}
