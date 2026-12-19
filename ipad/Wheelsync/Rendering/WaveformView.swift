import MetalKit
import SwiftUI

enum WaveformStyle: Equatable {
    case overview
    case zoomed(visibleSeconds: Double)
}

/// Metal waveform for one deck. Draws from the controller's extrapolated playhead every frame.
struct WaveformView: UIViewRepresentable {
    let link: LinkController
    let deck: DeckID
    let style: WaveformStyle

    func makeCoordinator() -> WaveformRenderer {
        return WaveformRenderer(link: link, deck: deck, style: style)
    }

    func makeUIView(context: Context) -> MTKView {
        let view = MTKView(frame: .zero, device: nil)
        if let metal = MetalContext.shared {
            metal.configure(view, framesPerSecond: style == .overview ? 30 : 120)
        }
        view.isUserInteractionEnabled = false
        view.delegate = context.coordinator
        return view
    }

    func updateUIView(_ view: MTKView, context: Context) {
        context.coordinator.style = style
    }
}

@MainActor
final class WaveformRenderer: NSObject, MTKViewDelegate {
    /// CAMetalLayer hands out at most three drawables, so a fourth buffer is never still in use by
    /// the GPU when its turn comes round again.
    private static let bufferCount = 4

    private let link: LinkController
    private let deck: DeckID
    var style: WaveformStyle

    private var buffers: [any MTLBuffer] = []
    private var frame = 0

    init(link: LinkController, deck: DeckID, style: WaveformStyle) {
        self.link = link
        self.deck = deck
        self.style = style
        super.init()
        guard let metal = MetalContext.shared else {
            return
        }
        let length = MemoryLayout<BarInstance>.stride * WaveformGeometry.maximumBars
        for _ in 0..<WaveformRenderer.bufferCount {
            if let buffer = metal.device.makeBuffer(length: length, options: .storageModeShared) {
                buffers.append(buffer)
            }
        }
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        guard let metal = MetalContext.shared,
            buffers.count == WaveformRenderer.bufferCount,
            view.bounds.width > 1, view.bounds.height > 1,
            let drawable = view.currentDrawable,
            let pass = view.currentRenderPassDescriptor,
            let commands = metal.queue.makeCommandBuffer(),
            let encoder = commands.makeRenderCommandEncoder(descriptor: pass)
        else {
            return
        }
        let bars = makeBars(view.bounds.size)
        if !bars.isEmpty {
            frame = (frame + 1) % WaveformRenderer.bufferCount
            let buffer = buffers[frame]
            bars.withUnsafeBytes { source in
                if let base = source.baseAddress {
                    buffer.contents().copyMemory(from: base, byteCount: source.count)
                }
            }
            var viewport = SIMD2<Float>(
                Float(view.bounds.width), Float(view.bounds.height))
            encoder.setRenderPipelineState(metal.barPipeline)
            encoder.setVertexBuffer(buffer, offset: 0, index: 0)
            encoder.setVertexBytes(
                &viewport, length: MemoryLayout<SIMD2<Float>>.stride, index: 1)
            encoder.drawPrimitives(
                type: .triangleStrip, vertexStart: 0, vertexCount: 4, instanceCount: bars.count)
        }
        encoder.endEncoding()
        commands.present(drawable)
        commands.commit()
    }

    private func makeBars(_ size: CGSize) -> [BarInstance] {
        let geometry = WaveformGeometry(width: Float(size.width), height: Float(size.height))
        let state = link.decks[deck.index]
        guard let trackID = state.trackID else {
            return []
        }
        let playhead = link.playheadPosition(deck)
        switch style {
        case .overview:
            return geometry.overview(
                waveform: link.waveforms.overview(trackID), state: state, playhead: playhead)
        case .zoomed(let visibleSeconds):
            // Scale by the deck's tempo so both lanes share one real-time scale and the beat
            // grids of synced decks line up across the stacked waveforms.
            let tempo = Double(min(max(state.tempoRatio, 0.25), 4))
            return geometry.zoomed(
                waveform: link.waveforms.detail(trackID), state: state, playhead: playhead,
                visibleSeconds: visibleSeconds * tempo)
        }
    }
}
