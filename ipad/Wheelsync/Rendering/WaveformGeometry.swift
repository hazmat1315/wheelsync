import Foundation
import simd

/// One axis-aligned rectangle. Layout must match `BarInstance` in `ShaderSource`.
struct BarInstance: Equatable {
    /// x, y, width, height in points, origin top left.
    var rect: SIMD4<Float>
    /// RGBA, straight (not premultiplied) alpha.
    var color: SIMD4<Float>
}

/// Builds waveform rectangles on the CPU. Pure maths, so it is testable without a GPU.
struct WaveformGeometry {
    /// Upper bound per frame; the renderer allocates its buffers for this many.
    static let maximumBars = 8192

    static let playheadColor = SIMD4<Float>(1, 1, 1, 1)
    static let cueColor = SIMD4<Float>(1, 0.62, 0.1, 1)
    static let loopColor = SIMD4<Float>(0.25, 0.9, 0.45, 0.22)
    static let inactiveLoopColor = SIMD4<Float>(0.7, 0.7, 0.7, 0.12)

    var width: Float
    var height: Float

    /// Scrolling close-up: the playhead stays in the centre and the track moves under it.
    func zoomed(
        waveform: Waveform?, state: DeckState, playhead: Double, visibleSeconds: Double
    ) -> [BarInstance] {
        guard width > 1, height > 1, visibleSeconds > 0 else {
            return []
        }
        let perSecond = Double(width) / visibleSeconds
        let centre = Double(width) / 2
        let start = playhead - visibleSeconds / 2
        let end = playhead + visibleSeconds / 2
        func x(_ seconds: Double) -> Float {
            return Float((seconds - playhead) * perSecond + centre)
        }

        var bars: [BarInstance] = []
        appendLoop(state, x: x, to: &bars)

        if let waveform = waveform, waveform.binsPerSecond > 0 {
            let binsPerPoint = waveform.binsPerSecond / perSecond
            // Groups are aligned to bin indices, not to the screen, so peaks don't shimmer while
            // scrolling.
            let group = max(1, Int(binsPerPoint.rounded(.up)))
            let firstBin = max(0, Int(start * waveform.binsPerSecond))
            let lastBin = min(waveform.totalBins, Int(max(0, end) * waveform.binsPerSecond) + 1)
            let barWidth = Float(Double(group) / waveform.binsPerSecond * perSecond)
            var bin = firstBin / group * group
            while bin < lastBin && bars.count < WaveformGeometry.maximumBars {
                appendColumn(
                    waveform, bin: bin, count: group,
                    x: x(Double(bin) / waveform.binsPerSecond), barWidth: barWidth, to: &bars)
                bin += group
            }
        }

        appendBeatGrid(
            state, start: start, end: end, perSecond: perSecond, x: x, to: &bars)
        appendMarkers(state, x: x, to: &bars)
        bars.append(line(x: Float(centre), width: 2, color: WaveformGeometry.playheadColor))
        return clipped(bars)
    }

    /// Whole track, with the played part dimmed.
    func overview(waveform: Waveform?, state: DeckState, playhead: Double) -> [BarInstance] {
        guard width > 1, height > 1, state.durationS > 0 else {
            return []
        }
        let duration = state.durationS
        func x(_ seconds: Double) -> Float {
            return Float(seconds / duration * Double(width))
        }

        var bars: [BarInstance] = []
        appendLoop(state, x: x, to: &bars)
        if let waveform = waveform, waveform.binsPerSecond > 0 {
            let points = max(1, Int(width))
            let perPoint = Double(waveform.totalBins) / Double(points)
            for point in 0..<points {
                let first = Int(Double(point) * perPoint)
                let count = max(1, Int(Double(point + 1) * perPoint) - first)
                appendColumn(waveform, bin: first, count: count, x: Float(point), barWidth: 1, to: &bars)
            }
        }
        let shade = SIMD4<Float>(0, 0, 0, 0.5)
        bars.append(BarInstance(rect: SIMD4<Float>(0, 0, x(playhead), height), color: shade))
        appendMarkers(state, x: x, to: &bars)
        bars.append(line(x: x(playhead), width: 2, color: WaveformGeometry.playheadColor))
        return clipped(bars)
    }

    /// Suggested colouring from PROTOCOL.md §9.6: R = low, G = mid, B = high, height = peak.
    static func color(low: UInt8, mid: UInt8, high: UInt8) -> SIMD4<Float> {
        let red = Float(low)
        let green = Float(mid)
        let blue = Float(high)
        // Normalise so that quiet passages keep their hue instead of turning black.
        let strongest = max(red, green, blue, 1)
        let base: Float = 0.18
        let scale = (1 - base) / strongest
        return SIMD4<Float>(base + red * scale, base + green * scale, base + blue * scale, 1)
    }

    // MARK: - Pieces

    private func appendColumn(
        _ waveform: Waveform, bin: Int, count: Int, x: Float, barWidth: Float,
        to bars: inout [BarInstance]
    ) {
        let last = min(bin + count, waveform.totalBins)
        guard bin >= 0, bin < last else {
            return
        }
        var peak: UInt8 = 0
        var low: UInt8 = 0
        var mid: UInt8 = 0
        var high: UInt8 = 0
        for index in bin..<last {
            let offset = index * WaveformData.bytesPerBin
            peak = max(peak, waveform.bins[offset])
            low = max(low, waveform.bins[offset + 1])
            mid = max(mid, waveform.bins[offset + 2])
            high = max(high, waveform.bins[offset + 3])
        }
        guard peak > 0 else {
            return
        }
        let barHeight = max(1, Float(peak) / 255 * height * 0.94)
        let rect = SIMD4<Float>(x, (height - barHeight) / 2, barWidth, barHeight)
        let color = WaveformGeometry.color(low: low, mid: mid, high: high)
        bars.append(BarInstance(rect: rect, color: color))
    }

    private func appendBeatGrid(
        _ state: DeckState, start: Double, end: Double, perSecond: Double,
        x: (Double) -> Float, to bars: inout [BarInstance]
    ) {
        guard let bpm = state.originalBPM, bpm >= 20, bpm <= 400, state.trackID != nil else {
            return
        }
        let interval = 60 / Double(bpm)
        guard interval * perSecond >= 4 else {
            return
        }
        let visibleStart = max(0, start)
        let visibleEnd = min(end, state.durationS)
        guard visibleStart < visibleEnd else {
            return
        }
        var beat = Int(((visibleStart - state.beatOffsetS) / interval).rounded(.up))
        while state.beatOffsetS + Double(beat) * interval <= visibleEnd {
            // The spec only defines beat lines; every fourth one is emphasised as a bar guide.
            let isBar = beat % 4 == 0
            let color = SIMD4<Float>(1, 1, 1, isBar ? 0.75 : 0.28)
            let position = x(state.beatOffsetS + Double(beat) * interval)
            bars.append(line(x: position, width: isBar ? 1.5 : 1, color: color))
            beat += 1
        }
    }

    private func appendLoop(
        _ state: DeckState, x: (Double) -> Float, to bars: inout [BarInstance]
    ) {
        guard let start = state.loopInS, let end = state.loopOutS, start < end else {
            return
        }
        let color =
            state.loopActive ? WaveformGeometry.loopColor : WaveformGeometry.inactiveLoopColor
        let left = x(start)
        bars.append(
            BarInstance(rect: SIMD4<Float>(left, 0, x(end) - left, height), color: color))
    }

    private func appendMarkers(
        _ state: DeckState, x: (Double) -> Float, to bars: inout [BarInstance]
    ) {
        guard state.trackID != nil else {
            return
        }
        let cueX = x(state.cuePointS)
        bars.append(line(x: cueX, width: 2, color: WaveformGeometry.cueColor))
        for (index, time) in state.hotCues.enumerated() {
            guard let seconds = time else {
                continue
            }
            let color = CuePalette.rgba(index)
            let position = x(seconds)
            bars.append(line(x: position, width: 2, color: color))
            bars.append(
                BarInstance(rect: SIMD4<Float>(position - 1, 0, 9, 7), color: color))
        }
    }

    private func line(x: Float, width lineWidth: Float, color: SIMD4<Float>) -> BarInstance {
        return BarInstance(
            rect: SIMD4<Float>(x - lineWidth / 2, 0, lineWidth, height), color: color)
    }

    private func clipped(_ bars: [BarInstance]) -> [BarInstance] {
        let visible = bars.filter { bar in
            return bar.rect.x < width && bar.rect.x + bar.rect.z > 0
        }
        return Array(visible.suffix(WaveformGeometry.maximumBars))
    }
}

/// One colour per hot-cue slot, shared by the pads and the waveform markers.
enum CuePalette {
    private static let colors: [SIMD4<Float>] = [
        SIMD4<Float>(0.96, 0.26, 0.31, 1),
        SIMD4<Float>(1.00, 0.60, 0.16, 1),
        SIMD4<Float>(0.98, 0.86, 0.24, 1),
        SIMD4<Float>(0.36, 0.86, 0.39, 1),
        SIMD4<Float>(0.20, 0.84, 0.82, 1),
        SIMD4<Float>(0.32, 0.58, 1.00, 1),
        SIMD4<Float>(0.64, 0.45, 1.00, 1),
        SIMD4<Float>(0.98, 0.45, 0.80, 1),
    ]

    static func rgba(_ index: Int) -> SIMD4<Float> {
        return colors[((index % colors.count) + colors.count) % colors.count]
    }
}
