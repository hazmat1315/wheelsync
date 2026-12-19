import Foundation
import Testing

@testable import Wheelsync

/// Hands out request ids the way the controller does.
private final class IDSource {
    var last: UInt32 = 0

    func next() -> UInt32 {
        last += 1
        return last
    }
}

struct WaveformTests {
    private func data(
        _ request: WaveformRequest, total: Int, samplesPerBin: UInt32, count: Int,
        value: UInt8 = 200
    ) -> WaveformData {
        return WaveformData(
            requestID: request.requestID, trackID: request.trackID, kind: request.kind,
            sampleRate: 44_100, samplesPerBin: samplesPerBin, totalBins: UInt32(total),
            startBin: request.startBin,
            bins: [UInt8](repeating: value, count: count * WaveformData.bytesPerBin))
    }

    /// 300 s at 44.1 kHz: 51 680 detail bins, so chunks 0…6.
    private let detailTotal = 51_680

    private func loadedStore(_ ids: IDSource) -> WaveformStore {
        var store = WaveformStore()
        let overview = store.plan(
            trackID: 1, positionS: 0, lookaheadS: 20, now: 0, nextRequestID: ids.next)
        _ = store.receive(data(overview[0], total: 1615, samplesPerBin: 8192, count: 1615))
        return store
    }

    @Test func overviewComesFirstThenTheChunkUnderThePlayhead() throws {
        let ids = IDSource()
        var store = WaveformStore()
        let first = store.plan(
            trackID: 1, positionS: 100, lookaheadS: 20, now: 0, nextRequestID: ids.next)
        #expect(first.map { $0.kind } == [.overview])
        #expect(first[0].binCount == 0)
        // Mutating calls can't go inside #expect.
        let stored = store.receive(data(first[0], total: 1615, samplesPerBin: 8192, count: 1615))
        #expect(stored)
        #expect(store.overview(1)?.totalBins == 1615)

        let second = store.plan(
            trackID: 1, positionS: 100, lookaheadS: 20, now: 0.1, nextRequestID: ids.next)
        // 100 s × 172.27 bins/s = bin 17 226 → chunk 2.
        #expect(second.map { $0.kind } == [.detail])
        #expect(second[0].startBin == 16_384)
        #expect(second[0].binCount == 8192)
    }

    @Test func pendingRequestsAreNotRepeatedUntilTheyTimeOut() {
        let ids = IDSource()
        var store = WaveformStore()
        func plan(_ now: Double) -> Int {
            return store.plan(
                trackID: 1, positionS: 0, lookaheadS: 20, now: now, nextRequestID: ids.next
            ).count
        }
        #expect(plan(0) == 1)
        #expect(plan(1) == 0)
        #expect(plan(3.1) == 1)
        store.dropPending()
        #expect(plan(3.2) == 1)
    }

    @Test func neighbouringChunksLoadAroundThePlayheadOnce() {
        let ids = IDSource()
        var store = loadedStore(ids)
        // Near the start of chunk 1 (47.55 s): the previous chunk is within 20 s, the next is not.
        let first = store.plan(
            trackID: 1, positionS: 50, lookaheadS: 20, now: 0, nextRequestID: ids.next)
        #expect(first.map { $0.startBin } == [8192])
        _ = store.receive(data(first[0], total: detailTotal, samplesPerBin: 256, count: 8192))
        let second = store.plan(
            trackID: 1, positionS: 50, lookaheadS: 20, now: 0, nextRequestID: ids.next)
        #expect(second.map { $0.startBin } == [0])
        _ = store.receive(data(second[0], total: detailTotal, samplesPerBin: 256, count: 8192))
        #expect(
            store.plan(
                trackID: 1, positionS: 50, lookaheadS: 20, now: 0, nextRequestID: ids.next
            ).isEmpty)
    }

    @Test func chunkListIsClampedToTheTrack() {
        let ids = IDSource()
        var store = loadedStore(ids)
        let request = store.plan(
            trackID: 1, positionS: 299, lookaheadS: 20, now: 0, nextRequestID: ids.next)[0]
        #expect(request.startBin == 49_152)
        _ = store.receive(
            data(request, total: detailTotal, samplesPerBin: 256, count: detailTotal - 49_152))
        guard let detail = store.detail(1) else {
            Issue.record("no detail waveform")
            return
        }
        #expect(WaveformStore.chunks(around: 1e6, lookaheadS: 20, waveform: detail).first == 6)
        #expect(WaveformStore.chunks(around: -5, lookaheadS: 1, waveform: detail) == [0])
    }

    @Test func unrequestedOrInconsistentDataIsDropped() {
        let ids = IDSource()
        var store = WaveformStore()
        let request = store.plan(
            trackID: 1, positionS: 0, lookaheadS: 20, now: 0, nextRequestID: ids.next)[0]
        var stray = data(request, total: 10, samplesPerBin: 256, count: 10)
        stray.requestID = 99
        let storedStray = store.receive(stray)
        #expect(!storedStray)
        let tooLong = data(request, total: 5, samplesPerBin: 256, count: 10)
        let storedTooLong = store.receive(tooLong)
        #expect(!storedTooLong)
        #expect(store.overview(1) == nil)
    }

    @Test func unloadedTracksAreForgotten() {
        let ids = IDSource()
        var store = loadedStore(ids)
        store.retain([2])
        #expect(store.overview(1) == nil)
    }

    // MARK: Geometry

    private func solidWaveform(bins: Int) -> Waveform {
        var waveform = Waveform()
        let message = WaveformData(
            requestID: 1, trackID: 1, kind: .detail, sampleRate: 25_600, samplesPerBin: 256,
            totalBins: UInt32(bins), startBin: 0,
            bins: [UInt8](repeating: 255, count: bins * WaveformData.bytesPerBin))
        _ = waveform.store(message)
        return waveform
    }

    private func loadedDeck(duration: Double) -> DeckState {
        var state = DeckState(deck: .a)
        state.trackID = 1
        state.durationS = duration
        return state
    }

    @Test func playheadStaysCentredInTheZoomedView() {
        let geometry = WaveformGeometry(width: 800, height: 60)
        for playhead in [0.0, 12.34, 100] {
            let bars = geometry.zoomed(
                waveform: solidWaveform(bins: 10_000), state: loadedDeck(duration: 100),
                playhead: playhead, visibleSeconds: 8)
            #expect(bars.last?.rect.x == 399)
            #expect(bars.last?.color == WaveformGeometry.playheadColor)
        }
    }

    @Test func nothingIsDrawnBeforeTheStartOfTheTrack() {
        let geometry = WaveformGeometry(width: 800, height: 60)
        let bars = geometry.zoomed(
            waveform: solidWaveform(bins: 10_000), state: loadedDeck(duration: 100), playhead: 0,
            visibleSeconds: 8)
        let leftmost = bars.map { $0.rect.x }.min() ?? 0
        #expect(leftmost >= 399)
    }

    @Test func beatGridFollowsBPMAndOffset() {
        let geometry = WaveformGeometry(width: 800, height: 60)
        var state = loadedDeck(duration: 100)
        state.originalBPM = 120
        state.beatOffsetS = 0.25
        state.cuePointS = 90
        let bars = geometry.zoomed(
            waveform: nil, state: state, playhead: 50, visibleSeconds: 8)
        // 46…54 s holds beats at 46.25, 46.75 … 53.75: 16 lines, plus the playhead.
        #expect(bars.count == 17)
        let firstCentre = bars[0].rect.x + bars[0].rect.z / 2
        #expect(abs(firstCentre - 25) < 0.01)
    }

    @Test func barCountIsBounded() {
        let geometry = WaveformGeometry(width: 100_000, height: 60)
        let bars = geometry.zoomed(
            waveform: solidWaveform(bins: 200_000), state: loadedDeck(duration: 2000),
            playhead: 1000, visibleSeconds: 1000)
        #expect(bars.count <= WaveformGeometry.maximumBars)
    }

    // MARK: Levels

    /// Packed bins whose low band follows `lows` (peak pinned at full scale, like a limited
    /// master).
    private func packed(_ lows: [UInt8]) -> [UInt8] {
        return lows.flatMap { [255, $0, 0, 0] }
    }

    @Test func referenceFollowsTheBodyNotOutliersOrSilence() {
        #expect(WaveformLevels(bins: []).reference == 1)
        #expect(WaveformLevels(bins: packed([0, 0, 0])) == WaveformLevels())
        let bins = packed([UInt8](repeating: 100, count: 990) + [UInt8](repeating: 255, count: 10))
        let levels = WaveformLevels(bins: bins)
        #expect(abs(levels.reference - 100.0 / 255) < 0.01)
        #expect(levels.height(1) == 1)
        #expect(levels.height(0) == 0)
        // Near-silence is not stretched to a full bar.
        let faint = WaveformLevels(bins: packed([1, 2, 3]))
        #expect(faint.height(3.0 / 255) < 0.5)
    }

    @Test func loudMasterIsNotASolidBar() {
        // Every bin peaks at full scale; the body swings between kick and gap.
        var lows: [UInt8] = []
        for index in 0..<1000 {
            lows.append(UInt8(60 + (index % 8) * 25))
        }
        var waveform = Waveform()
        _ = waveform.store(
            WaveformData(
                requestID: 1, trackID: 1, kind: .detail, sampleRate: 25_600, samplesPerBin: 256,
                totalBins: 1000, startBin: 0, bins: packed(lows)))
        let geometry = WaveformGeometry(width: 1000, height: 100)
        let bars = geometry.zoomed(
            waveform: waveform, state: loadedDeck(duration: 10), playhead: 5, visibleSeconds: 10)
        let heights = Set(bars.dropLast().map { Int($0.rect.w.rounded()) })
        #expect(heights.count >= 6)
        #expect((heights.max() ?? 0) - (heights.min() ?? 0) >= 40)
    }

    @Test func playedColumnsAreDimmed() {
        let geometry = WaveformGeometry(width: 800, height: 60)
        let bars = geometry.zoomed(
            waveform: solidWaveform(bins: 10_000), state: loadedDeck(duration: 100),
            playhead: 50, visibleSeconds: 8)
        let columns = bars.dropLast()
        let played = columns.first { $0.rect.x + $0.rect.z <= 399 }
        let ahead = columns.first { $0.rect.x >= 401 }
        #expect(played != nil && ahead != nil)
        if let played = played, let ahead = ahead {
            #expect(played.color.x < ahead.color.x)
        }
    }

    @Test func overviewMapsTimeToWidth() {
        let geometry = WaveformGeometry(width: 400, height: 30)
        let bars = geometry.overview(
            waveform: solidWaveform(bins: 2048), state: loadedDeck(duration: 100), playhead: 25)
        #expect(bars.last?.rect.x == 99)
    }
}
