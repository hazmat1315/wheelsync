import Metal
import MetalKit

/// Device, queue and pipelines shared by every Metal view. Nil where Metal is unavailable.
@MainActor
final class MetalContext {
    static let shared: MetalContext? = MetalContext()

    static let pixelFormat = MTLPixelFormat.bgra8Unorm

    let device: any MTLDevice
    let queue: any MTLCommandQueue
    let barPipeline: any MTLRenderPipelineState
    let platterPipeline: any MTLRenderPipelineState

    init?() {
        guard let device = MTLCreateSystemDefaultDevice(),
            let queue = device.makeCommandQueue(),
            let library = try? device.makeLibrary(source: ShaderSource.text, options: nil),
            let bars = MetalContext.pipeline(
                device, library, vertex: "bar_vertex", fragment: "bar_fragment",
                premultiplied: false),
            let platter = MetalContext.pipeline(
                device, library, vertex: "platter_vertex", fragment: "platter_fragment",
                premultiplied: true)
        else {
            return nil
        }
        self.device = device
        self.queue = queue
        barPipeline = bars
        platterPipeline = platter
    }

    private static func pipeline(
        _ device: any MTLDevice, _ library: any MTLLibrary, vertex: String, fragment: String,
        premultiplied: Bool
    ) -> (any MTLRenderPipelineState)? {
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.vertexFunction = library.makeFunction(name: vertex)
        descriptor.fragmentFunction = library.makeFunction(name: fragment)
        guard let attachment = descriptor.colorAttachments[0] else {
            return nil
        }
        attachment.pixelFormat = MetalContext.pixelFormat
        attachment.isBlendingEnabled = true
        attachment.sourceRGBBlendFactor = premultiplied ? .one : .sourceAlpha
        attachment.destinationRGBBlendFactor = .oneMinusSourceAlpha
        attachment.sourceAlphaBlendFactor = .one
        attachment.destinationAlphaBlendFactor = .oneMinusSourceAlpha
        return try? device.makeRenderPipelineState(descriptor: descriptor)
    }

    /// Common set-up for both view types.
    func configure(_ view: MTKView, framesPerSecond: Int) {
        view.device = device
        view.colorPixelFormat = MetalContext.pixelFormat
        view.clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 0)
        view.isOpaque = false
        view.backgroundColor = .clear
        view.framebufferOnly = true
        view.enableSetNeedsDisplay = false
        view.isPaused = false
        view.preferredFramesPerSecond = framesPerSecond
    }
}
