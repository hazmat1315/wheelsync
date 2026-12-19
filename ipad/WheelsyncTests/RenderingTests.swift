import Metal
import Testing

@testable import Wheelsync

@MainActor
struct RenderingTests {
    @Test func shaderStructLayoutsMatchSwift() {
        #expect(MemoryLayout<BarInstance>.stride == 32)
        #expect(MemoryLayout<PlatterUniforms>.stride == 48)
        #expect(MemoryLayout<PlatterUniforms>.offset(of: \.accent) == 16)
    }

    /// Shaders compile at runtime, so a typo would only show up on a device without this.
    @Test(.enabled(if: MTLCreateSystemDefaultDevice() != nil, "this simulator has no Metal"))
    func shadersCompileAndPipelinesBuild() throws {
        let device = try #require(MTLCreateSystemDefaultDevice())
        let library = try device.makeLibrary(source: ShaderSource.text, options: nil)
        #expect(
            Set(library.functionNames) == [
                "bar_vertex", "bar_fragment", "platter_vertex", "platter_fragment",
            ])
        #expect(MetalContext.shared != nil)
    }
}
