import Foundation

/// One waveform at one resolution, filled in chunk by chunk (PROTOCOL.md §9.6).
struct Waveform {
    private(set) var sampleRate: UInt32 = 0
    private(set) var samplesPerBin: UInt32 = 0
    private(set) var totalBins = 0
    /// 4 bytes per bin: peak, low, mid, high. Unloaded bins are zero.
    private(set) var bins: [UInt8] = []
    /// Changes whenever data arrives, so renderers know when to rebuild.
    private(set) var revision = 0
    /// Display scaling measured over the loaded bins (`WaveformLevels`); re-measured as chunks
    /// arrive.
    private(set) var levels = WaveformLevels()

    /// Sanity limit: about 12 h of detail data. A corrupt header must not allocate gigabytes.
    static let maximumBins = 8_000_000

    var isEmpty: Bool {
        return totalBins == 0
    }

    var binsPerSecond: Double {
        guard samplesPerBin > 0 else {
            return 0
        }
        return Double(sampleRate) / Double(samplesPerBin)
    }

    /// Returns false when the message is inconsistent and was dropped.
    mutating func store(_ data: WaveformData) -> Bool {
        let total = Int(data.totalBins)
        let start = Int(data.startBin)
        let count = data.bins.count / WaveformData.bytesPerBin
        guard data.sampleRate > 0, data.samplesPerBin > 0, total > 0,
            total <= Waveform.maximumBins, start + count <= total
        else {
            return false
        }
        if total != totalBins || data.samplesPerBin != samplesPerBin
            || data.sampleRate != sampleRate
        {
            sampleRate = data.sampleRate
            samplesPerBin = data.samplesPerBin
            totalBins = total
            bins = [UInt8](repeating: 0, count: total * WaveformData.bytesPerBin)
        }
        let first = start * WaveformData.bytesPerBin
        bins.replaceSubrange(first..<(first + data.bins.count), with: data.bins)
        levels = WaveformLevels(bins: bins)
        revision += 1
        return true
    }
}

/// Waveforms for the loaded tracks, plus the planner that decides which chunks to request.
struct WaveformStore {
    /// Give up on a request after this long and ask again.
    static let requestTimeout = 3.0
    static let chunkBins = Int(LinkProtocol.maxWaveformBinsPerMessage)

    private struct Entry {
        var overview = Waveform()
        var detail = Waveform()
        var loadedChunks: Set<Int> = []
    }

    private struct Pending {
        var trackID: UInt64
        var kind: WaveformKind
        var chunk: Int
        var sentAt: Double
    }

    private var entries: [UInt64: Entry] = [:]
    private var pending: [UInt32: Pending] = [:]

    func overview(_ trackID: UInt64) -> Waveform? {
        guard let waveform = entries[trackID]?.overview, !waveform.isEmpty else {
            return nil
        }
        return waveform
    }

    func detail(_ trackID: UInt64) -> Waveform? {
        guard let waveform = entries[trackID]?.detail, !waveform.isEmpty else {
            return nil
        }
        return waveform
    }

    /// Forgets tracks that are no longer on a deck.
    mutating func retain(_ trackIDs: Set<UInt64>) {
        entries = entries.filter { trackIDs.contains($0.key) }
        pending = pending.filter { trackIDs.contains($0.value.trackID) }
    }

    /// Outstanding requests died with the connection.
    mutating func dropPending() {
        pending.removeAll()
    }

    mutating func removeAll() {
        entries.removeAll()
        pending.removeAll()
    }

    /// Requests needed for `trackID` with the playhead at `positionS`: the overview first, then the
    /// detail chunk under the playhead, then its neighbours within `lookaheadS`.
    mutating func plan(
        trackID: UInt64, positionS: Double, lookaheadS: Double, now: Double,
        nextRequestID: () -> UInt32
    ) -> [WaveformRequest] {
        pending = pending.filter { now - $0.value.sentAt < WaveformStore.requestTimeout }
        let entry = entries[trackID] ?? Entry()

        guard !entry.overview.isEmpty else {
            return request(
                trackID: trackID, kind: .overview, chunk: 0, now: now, nextRequestID: nextRequestID)
        }
        guard !entry.detail.isEmpty else {
            // Detail geometry is unknown until the first reply. The spec fixes 256 frames per bin,
            // so the chunk under the playhead can already be computed from the sample rate.
            let binsPerSecond = Double(entry.overview.sampleRate) / 256
            let overviewSeconds = Double(entry.overview.totalBins) / entry.overview.binsPerSecond
            let clamped = min(max(0, positionS), max(0, overviewSeconds - 1))
            let chunk = Int(clamped * binsPerSecond) / WaveformStore.chunkBins
            return request(
                trackID: trackID, kind: .detail, chunk: chunk, now: now,
                nextRequestID: nextRequestID)
        }

        var requests: [WaveformRequest] = []
        for chunk in WaveformStore.chunks(
            around: positionS, lookaheadS: lookaheadS, waveform: entry.detail)
        where !entry.loadedChunks.contains(chunk) {
            requests.append(
                contentsOf: request(
                    trackID: trackID, kind: .detail, chunk: chunk, now: now,
                    nextRequestID: nextRequestID))
        }
        return requests
    }

    /// Chunk indices covering `position ± lookahead`, the one under the playhead first.
    static func chunks(around positionS: Double, lookaheadS: Double, waveform: Waveform) -> [Int] {
        guard !waveform.isEmpty, waveform.binsPerSecond > 0 else {
            return []
        }
        let lastChunk = (waveform.totalBins - 1) / chunkBins
        let perSecond = waveform.binsPerSecond
        let duration = Double(waveform.totalBins) / perSecond
        func chunk(at seconds: Double) -> Int {
            let clamped = min(max(0, seconds), duration)
            return min(Int(clamped * perSecond) / chunkBins, lastChunk)
        }
        let current = chunk(at: positionS)
        let first = chunk(at: positionS - lookaheadS)
        let last = chunk(at: positionS + lookaheadS)
        return [current] + (first...last).filter { $0 != current }
    }

    /// Returns true when the data was stored.
    mutating func receive(_ data: WaveformData) -> Bool {
        guard let request = pending.removeValue(forKey: data.requestID),
            request.trackID == data.trackID, request.kind == data.kind
        else {
            return false
        }
        var entry = entries[data.trackID] ?? Entry()
        let stored: Bool
        switch data.kind {
        case .overview:
            stored = entry.overview.store(data)
        case .detail:
            stored = entry.detail.store(data)
            if stored {
                entry.loadedChunks.insert(request.chunk)
            }
        }
        if stored {
            entries[data.trackID] = entry
        }
        return stored
    }

    private mutating func request(
        trackID: UInt64, kind: WaveformKind, chunk: Int, now: Double, nextRequestID: () -> UInt32
    ) -> [WaveformRequest] {
        let alreadyAsked = pending.values.contains {
            $0.trackID == trackID && $0.kind == kind && $0.chunk == chunk
        }
        guard !alreadyAsked else {
            return []
        }
        let id = nextRequestID()
        pending[id] = Pending(trackID: trackID, kind: kind, chunk: chunk, sentAt: now)
        let isDetail = kind == .detail
        return [
            WaveformRequest(
                requestID: id, trackID: trackID, kind: kind,
                startBin: isDetail ? UInt32(chunk * WaveformStore.chunkBins) : 0,
                binCount: isDetail ? UInt32(WaveformStore.chunkBins) : 0)
        ]
    }
}
