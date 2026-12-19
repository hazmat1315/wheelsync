import Foundation
import Testing

@testable import Wheelsync

struct FrameCodecTests {
    @Test func encodesExactlyLikeTheDesktopReferenceCodec() throws {
        for (index, frame) in GoldenFrames.all.enumerated() {
            let encoded = try FrameCodec.encode(frame.message, seq: UInt32(index + 1))
            #expect(Hex.string([UInt8](encoded)) == frame.hex, "frame \(index + 1)")
        }
    }

    @Test func decodesFramesFromTheDesktopReferenceCodec() throws {
        for (index, frame) in GoldenFrames.all.enumerated() {
            let bytes = try #require(Hex.bytes(frame.hex))
            let decoded = try FrameCodec.decode(Data(bytes))
            #expect(decoded.seq == UInt32(index + 1))
            #expect(decoded.message == frame.message, "frame \(index + 1)")
        }
    }

    @Test func goldenFramesCoverEveryMessageType() throws {
        var seen: Set<UInt16> = []
        for frame in GoldenFrames.all {
            let bytes = try #require(Hex.bytes(frame.hex))
            seen.insert(UInt16(bytes[0]) | UInt16(bytes[1]) << 8)
        }
        #expect(seen == Set(MessageType.allCases.map { $0.rawValue }))
    }

    @Test func roundTripsEveryEnumValue() throws {
        var messages: [LinkMessage] = []
        messages += TransportAction.allCases.map { LinkMessage.transport(.b, $0) }
        messages += JogMode.allCases.map { LinkMessage.jog(.b, $0, deltaRevs: 0.01) }
        messages += EQBand.allCases.map { LinkMessage.eq(.b, $0, gainDb: 3) }
        messages += CrossfaderCurve.allCases.map { LinkMessage.crossfaderCurve($0) }
        messages += HotCueAction.allCases.map { LinkMessage.hotCue(.b, index: 3, $0) }
        messages += LoopAction.allCases.map { LinkMessage.loop(.b, $0, beats: 8) }
        messages += SyncAction.allCases.map { LinkMessage.sync(.b, $0) }
        messages += ControlRole.allCases.map { LinkMessage.controlRole($0, controller: "") }
        messages += GoodbyeReason.allCases.map { LinkMessage.goodbye(reason: $0, message: "x") }
        for kind in FXKind.allCases {
            for action in FXAction.allCases {
                messages.append(.fx(.b, kind, action, amount: 0.5, beats: 0.25))
            }
        }
        for stage in DownloadStage.allCases {
            messages.append(
                .downloadProgress(
                    requestID: 1, stage: stage, percent: 5, trackID: nil, message: ""))
        }
        var newCodec = GoldenFrames.cueConfig
        newCodec.codec = CueCodec(rawValue: 200)
        messages.append(.cueStreamConfig(newCodec))
        for message in messages {
            let decoded = try FrameCodec.decode(FrameCodec.encode(message, seq: 9))
            #expect(decoded == LinkFrame(seq: 9, message: message))
        }
    }

    /// The worked examples printed in PROTOCOL.md §14.
    @Test func matchesTheSpecExamples() throws {
        let crossfader = try FrameCodec.encode(.crossfader(1), seq: 0x0102_0304)
        #expect(Hex.string([UInt8](crossfader)) == "10010000040302010000803f")
        let play = try FrameCodec.encode(.transport(.b, .play), seq: 1)
        #expect(Hex.string([UInt8](play)) == "00010000010000000100")
        let jog = try FrameCodec.encode(.jog(.a, .scratch, deltaRevs: -0.5), seq: 2)
        #expect(Hex.string([UInt8](jog)) == "02010000020000000001000000bf")
        let pin = try FrameCodec.encode(.pairPin("123456"), seq: 3)
        #expect(Hex.string([UInt8](pin)) == "03000000030000000600313233343536")
    }

    @Test func fixedPayloadSizesMatchTheSpec() throws {
        func payloadSize(_ message: LinkMessage) throws -> Int {
            return try FrameCodec.encode(message, seq: 1).count - LinkProtocol.headerSize
        }
        let position = DeckPosition(
            deck: .a, playing: false, positionS: 0, effectiveTempo: 1, serverTimeUs: 0)
        #expect(try payloadSize(.deckState(DeckState(deck: .a))) == 173)
        #expect(try payloadSize(.mixerState(MixerState())) == 63)
        #expect(try payloadSize(.deckPosition(position)) == 22)
        #expect(try payloadSize(.meters(Meters())) == 16)
    }

    @Test func everyTruncationThrowsInsteadOfCrashing() throws {
        for frame in GoldenFrames.all {
            let bytes = try #require(Hex.bytes(frame.hex))
            var required = bytes.count
            // Fields that were appended later may be missing: `request_id`, and `accept_codecs`.
            if case .cueStreamRequest = frame.message {
                required -= 5
            } else if case .cueStreamConfig = frame.message {
                required -= 4
            }
            for length in 0..<required {
                #expect(throws: CodecError.truncated) {
                    _ = try FrameCodec.decode(Data(bytes[0..<length]))
                }
            }
        }
    }

    @Test func cueMessagesWithoutTheAppendedFieldsStillDecode() throws {
        var expected = CueStreamRequest.opus
        expected.requestID = 7
        let bytes = try FrameCodec.encode(.cueStreamRequest(expected), seq: 4)
        // The example in PROTOCOL.md §14.
        #expect(Hex.string([UInt8](bytes)) == "0004000004000000010280bb00000280000207000000")
        expected.requestID = 0
        #expect(try FrameCodec.decode(bytes.dropLast(4)).message == .cueStreamRequest(expected))
        expected.acceptCodecs = 0
        #expect(try FrameCodec.decode(bytes.dropLast(5)).message == .cueStreamRequest(expected))

        var config = GoldenFrames.cueConfig
        let answer = try FrameCodec.encode(.cueStreamConfig(config), seq: 5)
        config.requestID = 0
        #expect(try FrameCodec.decode(answer.dropLast(4)).message == .cueStreamConfig(config))
    }

    @Test func ignoresTrailingBytesAndHeaderFlags() throws {
        for frame in GoldenFrames.all {
            var bytes = try #require(Hex.bytes(frame.hex))
            bytes[2] = 0xFF
            bytes += [0xAA, 0xBB, 0xCC]
            #expect(try FrameCodec.decode(Data(bytes)).message == frame.message)
        }
    }

    @Test func rejectsUnknownTypesAndBadValues() throws {
        func decode(_ hex: String) throws -> LinkFrame {
            return try FrameCodec.decode(Data(Hex.bytes(hex) ?? []))
        }
        #expect(throws: CodecError.unknownType(0x7777)) {
            _ = try decode("7777000001000000")
        }
        #expect(throws: CodecError.invalidValue("deck")) {
            _ = try decode("00010000010000000200")
        }
        #expect(throws: CodecError.invalidValue("bool")) {
            _ = try decode("01010000010000000002")
        }
        #expect(throws: CodecError.invalidValue("hot cue index")) {
            _ = try decode("3001000001000000000800")
        }
        #expect(throws: CodecError.invalidUTF8) {
            _ = try decode("03000000010000000200fffe")
        }
    }

    @Test func hugeDeclaredLengthsAreTruncationErrors() throws {
        // CueAudio claiming 4 GB, and WaveformData claiming 2^32 − 1 bins.
        let audio = "0204000001000000" + "01000000" + "01000000" + "0000000000000000" + "ffffffff"
        let waveform =
            "1103000001000000" + "01000000" + "0100000000000000" + "00" + "44ac0000" + "00010000"
            + "01000000" + "00000000" + "ffffffff"
        for hex in [audio, waveform] {
            let bytes = try #require(Hex.bytes(hex))
            #expect(throws: CodecError.truncated) {
                _ = try FrameCodec.decode(Data(bytes))
            }
        }
    }

    @Test func nonFiniteAndAbsurdNumbersBecomeZero() throws {
        var state = DeckState(deck: .a)
        state.positionS = .nan
        state.durationS = .infinity
        state.beatOffsetS = 1e300
        state.tempoRatio = .nan
        state.loopInS = .nan
        let frame = try FrameCodec.decode(FrameCodec.encode(.deckState(state), seq: 1))
        guard case .deckState(let decoded) = frame.message else {
            Issue.record("wrong message")
            return
        }
        #expect(decoded.positionS == 0)
        #expect(decoded.durationS == 0)
        #expect(decoded.beatOffsetS == 0)
        #expect(decoded.tempoRatio == 0)
        #expect(decoded.loopInS == nil)
    }

    @Test func overlongStringsAreCutAtACharacterBoundary() throws {
        // 3-byte characters: 65 535 is divisible by 3, so shift by one byte to force a partial one.
        let text = "a" + String(repeating: "€", count: 30_000)
        let frame = try FrameCodec.decode(FrameCodec.encode(.pairPin(text), seq: 1))
        guard case .pairPin(let decoded) = frame.message else {
            Issue.record("wrong message")
            return
        }
        #expect(decoded.utf8.count == 65_533)
        #expect(text.hasPrefix(decoded))
    }

    @Test func sequenceStartsAtOne() {
        var sequencer = FrameSequencer()
        #expect(sequencer.next() == 1)
        #expect(sequencer.next() == 2)
    }

    @Test func camelotKeys() {
        #expect(MusicalKey(wire: 0)?.camelot == "1A")
        #expect(MusicalKey(wire: 1)?.camelot == "1B")
        #expect(MusicalKey(wire: 14)?.camelot == "8A")
        #expect(MusicalKey(wire: 23)?.camelot == "12B")
        #expect(MusicalKey(wire: 24) == nil)
        #expect(MusicalKey(wire: 0xFF) == nil)
    }
}
