import MetalKit
import SwiftUI

/// Converts touches on one wheel into controller calls. No UIKit types, so tests can drive it.
@MainActor
final class JogInput {
    private let link: LinkController
    private let deck: DeckID
    private var tracker = JogTracker()

    init(link: LinkController, deck: DeckID) {
        self.link = link
        self.deck = deck
    }

    func began(id: Int, x: Double, y: Double, radius: Double) {
        tracker.radius = radius
        let wasHeld = tracker.isPlatterTouched
        guard tracker.began(id: id, x: x, y: y) else {
            return
        }
        if !wasHeld && tracker.isPlatterTouched {
            link.platterGrabbed(deck)
        }
    }

    func moved(id: Int, x: Double, y: Double) {
        tracker.moved(id: id, x: x, y: y)
    }

    func ended(id: Int) {
        // The last movement must reach the server before the platter is let go.
        flush()
        let wasHeld = tracker.isPlatterTouched
        tracker.ended(id: id)
        if wasHeld && !tracker.isPlatterTouched {
            link.platterReleased(deck)
        }
    }

    /// The view went away with fingers still on it.
    func cancelAll() {
        let wasHeld = tracker.isPlatterTouched
        tracker.cancelAll()
        if wasHeld {
            link.platterReleased(deck)
        }
    }

    /// Call once per display frame.
    func flush() {
        if let delta = tracker.takeDelta() {
            link.jogMoved(deck, delta)
        }
    }
}

/// The jog wheel: Metal drawing plus raw multi-touch.
struct JogWheelSurface: UIViewRepresentable {
    let link: LinkController
    let deck: DeckID

    func makeCoordinator() -> JogRenderer {
        return JogRenderer(link: link, deck: deck)
    }

    func makeUIView(context: Context) -> JogTouchView {
        let view = JogTouchView(frame: .zero, device: nil)
        if let metal = MetalContext.shared {
            metal.configure(view, framesPerSecond: 120)
        }
        view.isMultipleTouchEnabled = true
        view.input = context.coordinator.input
        view.delegate = context.coordinator
        return view
    }

    func updateUIView(_ view: JogTouchView, context: Context) {}

    static func dismantleUIView(_ view: JogTouchView, coordinator: JogRenderer) {
        coordinator.input.cancelAll()
    }
}

final class JogTouchView: MTKView {
    var input: JogInput?

    private func point(_ touch: UITouch) -> (x: Double, y: Double) {
        let location = touch.location(in: self)
        return (x: Double(location.x - bounds.midX), y: Double(location.y - bounds.midY))
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        let radius = Double(min(bounds.width, bounds.height)) / 2
        for touch in touches {
            let position = point(touch)
            input?.began(id: touch.hash, x: position.x, y: position.y, radius: radius)
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            // Coalesced samples keep fast spins from looking like a short turn the other way.
            let samples = event?.coalescedTouches(for: touch) ?? [touch]
            for sample in samples {
                let position = point(sample)
                input?.moved(id: touch.hash, x: position.x, y: position.y)
            }
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            input?.ended(id: touch.hash)
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            input?.ended(id: touch.hash)
        }
    }
}

@MainActor
final class JogRenderer: NSObject, MTKViewDelegate {
    let input: JogInput
    private let link: LinkController
    private let deck: DeckID

    init(link: LinkController, deck: DeckID) {
        self.link = link
        self.deck = deck
        input = JogInput(link: link, deck: deck)
        super.init()
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        // Runs once per display frame: this is where jog movement is coalesced and sent.
        input.flush()

        guard let metal = MetalContext.shared,
            view.bounds.width > 1, view.bounds.height > 1,
            let drawable = view.currentDrawable,
            let pass = view.currentRenderPassDescriptor,
            let commands = metal.queue.makeCommandBuffer(),
            let encoder = commands.makeRenderCommandEncoder(descriptor: pass)
        else {
            return
        }
        var uniforms = makeUniforms(view.bounds.size)
        let length = MemoryLayout<PlatterUniforms>.stride
        encoder.setRenderPipelineState(metal.platterPipeline)
        encoder.setVertexBytes(&uniforms, length: length, index: 0)
        encoder.setFragmentBytes(&uniforms, length: length, index: 0)
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        encoder.endEncoding()
        commands.present(drawable)
        commands.commit()
    }

    private func makeUniforms(_ size: CGSize) -> PlatterUniforms {
        let state = link.decks[deck.index]
        let revolutions = link.platterRevolutions(deck)
        // Only the fraction matters, and a Float would lose precision late in a long track.
        let angle = revolutions - revolutions.rounded(.down)
        var progress = 0.0
        if state.durationS > 0 {
            progress = link.playheadPosition(deck) / state.durationS
        }
        return PlatterUniforms(
            size: SIMD2<Float>(Float(size.width), Float(size.height)),
            angle: Float(angle),
            progress: Float(progress),
            accent: Theme.accentRGBA(deck),
            touched: link.platters[deck.index].isHeld ? 1 : 0,
            playing: state.playing ? 1 : 0,
            loaded: state.trackID == nil ? 0 : 1,
            platterFraction: Float(JogTracker.platterFraction))
    }
}
