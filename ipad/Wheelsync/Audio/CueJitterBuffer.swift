import Foundation
import Synchronization

/// Lock-free stereo ring buffer between the network side (one producer) and the audio render thread
/// (one consumer). `render` never locks or allocates.
///
/// Playback starts once `targetFrames` are queued (the jitter cushion, 40–60 ms per PROTOCOL.md §10).
/// An underrun plays silence and refills the cushion. If the queue grows past `maximumFrames` (Wi-Fi
/// burst, clock drift) the oldest audio is skipped so latency stays bounded.
final class CueJitterBuffer: @unchecked Sendable {
    let targetFrames: Int
    let maximumFrames: Int

    private let capacity: Int
    private let storage: UnsafeMutablePointer<Float>
    /// Total frames ever written/read. Only the producer stores `written`, only the consumer `read`.
    private let written = Atomic<Int>(0)
    private let read = Atomic<Int>(0)
    /// Consumer-only.
    private var isPrimed = false

    init(sampleRate: Double, targetMs: Double = 50, maximumMs: Double = 120) {
        targetFrames = max(1, Int(sampleRate * targetMs / 1000))
        maximumFrames = max(targetFrames + 1, Int(sampleRate * maximumMs / 1000))
        capacity = maximumFrames * 4
        storage = UnsafeMutablePointer<Float>.allocate(capacity: capacity * 2)
        storage.initialize(repeating: 0, count: capacity * 2)
    }

    deinit {
        storage.deinitialize(count: capacity * 2)
        storage.deallocate()
    }

    var queuedFrames: Int {
        return written.load(ordering: .acquiring) - read.load(ordering: .acquiring)
    }

    /// Producer side. Returns the number of frames stored; the rest is dropped if the ring is full.
    @discardableResult
    func push(_ interleaved: [Float]) -> Int {
        let start = written.load(ordering: .relaxed)
        let free = capacity - (start - read.load(ordering: .acquiring))
        let frames = min(interleaved.count / 2, free)
        for frame in 0..<frames {
            let slot = ((start + frame) % capacity) * 2
            storage[slot] = interleaved[frame * 2]
            storage[slot + 1] = interleaved[frame * 2 + 1]
        }
        written.store(start + frames, ordering: .releasing)
        return frames
    }

    /// Consumer side (audio render thread).
    func render(frames: Int, left: UnsafeMutablePointer<Float>, right: UnsafeMutablePointer<Float>) {
        var position = read.load(ordering: .relaxed)
        var available = written.load(ordering: .acquiring) - position

        if available > maximumFrames {
            position += available - targetFrames
            available = targetFrames
        }
        if !isPrimed && available >= targetFrames {
            isPrimed = true
        }

        var produced = 0
        if isPrimed {
            produced = min(frames, available)
            for frame in 0..<produced {
                let slot = ((position + frame) % capacity) * 2
                left[frame] = storage[slot]
                right[frame] = storage[slot + 1]
            }
            if produced < frames {
                isPrimed = false
            }
        }
        for frame in produced..<max(produced, frames) {
            left[frame] = 0
            right[frame] = 0
        }
        read.store(position + produced, ordering: .releasing)
    }
}

/// Orders packets, conceals gaps with silence and feeds the jitter buffer.
struct CueStreamReceiver {
    let streamID: UInt32
    let buffer: CueJitterBuffer
    private var decoder: any CueDecoder
    private var expectedSeq: UInt32?
    private(set) var lostPackets = 0
    private(set) var latePackets = 0
    private var silentInARow = 0

    /// Packets arrive but nothing has come out of the decoder for a while (100 ms of 10 ms packets).
    var isFailing: Bool {
        return silentInARow >= 10
    }

    init(config: CueStreamConfig) throws {
        decoder = try CueDecoderFactory.make(for: config)
        streamID = config.streamID
        buffer = CueJitterBuffer(sampleRate: Double(config.sampleRate))
    }

    mutating func receive(_ packet: CueAudio) {
        guard packet.streamID == streamID else {
            return
        }
        var missing = 0
        if let expected = expectedSeq {
            // Wrapping distance: negative means the packet is old.
            let distance = Int32(bitPattern: packet.seq &- expected)
            if distance < 0 {
                latePackets += 1
                return
            }
            missing = Int(distance)
        }
        if missing > 0 {
            decoder.packetsLost(missing)
        }
        guard let samples = try? decoder.decode(packet.payload) else {
            // `expectedSeq` is unchanged, so the next good packet conceals this one as a gap.
            silentInARow += 1
            return
        }
        silentInARow = samples.isEmpty ? silentInARow + 1 : 0
        expectedSeq = packet.seq &+ 1
        if missing > 0 {
            lostPackets += missing
            let framesPerPacket = samples.count / 2
            // Longer gaps just underrun; there is no point queueing more than the cushion.
            let silentFrames = min(missing, buffer.targetFrames) * framesPerPacket
            let bounded = min(silentFrames, buffer.targetFrames)
            buffer.push([Float](repeating: 0, count: bounded * 2))
        }
        buffer.push(samples)
    }
}
