import Foundation

/// Metal shaders, compiled at runtime with `MTLDevice.makeLibrary(source:options:)`.
///
/// Xcode 26 ships the Metal compiler as a separate download, so a `.metal` file would make every
/// build machine fetch it first. These two small pipelines compile in a few milliseconds on device.
enum ShaderSource {
    static let text = """
        #include <metal_stdlib>
        using namespace metal;

        // Instanced rectangles in points (waveforms).

        struct BarInstance {
            float4 rect;
            float4 color;
        };

        struct BarOut {
            float4 position [[position]];
            float4 color;
        };

        vertex BarOut bar_vertex(uint vid [[vertex_id]],
                                 uint iid [[instance_id]],
                                 const device BarInstance *bars [[buffer(0)]],
                                 constant float2 &viewport [[buffer(1)]]) {
            float2 corner = float2(float(vid & 1), float(vid >> 1));
            float4 rect = bars[iid].rect;
            float2 point = rect.xy + corner * rect.zw;
            BarOut out;
            out.position = float4(point.x / viewport.x * 2.0 - 1.0,
                                  1.0 - point.y / viewport.y * 2.0, 0.0, 1.0);
            out.color = bars[iid].color;
            return out;
        }

        fragment float4 bar_fragment(BarOut in [[stage_in]]) {
            return in.color;
        }

        // Jog wheel, drawn as signed distances on one quad.

        struct PlatterUniforms {
            float2 size;
            float angle;
            float progress;
            float4 accent;
            float touched;
            float playing;
            float loaded;
            float platterFraction;
        };

        struct PlatterOut {
            float4 position [[position]];
            float2 point;
        };

        vertex PlatterOut platter_vertex(uint vid [[vertex_id]],
                                         constant PlatterUniforms &u [[buffer(0)]]) {
            float2 corner = float2(float(vid & 1), float(vid >> 1)) * 2.0 - 1.0;
            float shorter = min(u.size.x, u.size.y);
            PlatterOut out;
            out.position = float4(corner.x, -corner.y, 0.0, 1.0);
            out.point = corner * u.size / shorter;
            return out;
        }

        static float band(float value, float inner, float outer, float aa) {
            return smoothstep(inner - aa, inner + aa, value)
                 * (1.0 - smoothstep(outer - aa, outer + aa, value));
        }

        fragment float4 platter_fragment(PlatterOut in [[stage_in]],
                                         constant PlatterUniforms &u [[buffer(0)]]) {
            const float tau = 6.28318530718;
            float2 p = in.point;
            float r = length(p);
            float aa = max(fwidth(r), 0.0005);
            float edge = 1.0 - smoothstep(0.985 - aa, 0.985 + aa, r);

            // Clockwise angle from 12 o'clock, in revolutions.
            float turn = fract(atan2(p.x, -p.y) / tau);
            float spun = fract(turn - u.angle + 1.0);

            float3 color = float3(0.075, 0.08, 0.09);

            // Ring: dimples that rotate with the platter.
            float ring = band(r, u.platterFraction + 0.03, 0.97, aa);
            float dimple = 0.5 + 0.5 * cos(spun * tau * 48.0);
            color = mix(color, float3(0.15, 0.16, 0.18) + 0.07 * dimple, ring);

            // Track progress between ring and platter.
            float track = band(r, u.platterFraction - 0.005, u.platterFraction + 0.02, aa);
            float played = step(turn, u.progress) * u.loaded;
            color = mix(color, mix(float3(0.2), u.accent.rgb, played), track);

            // Record grooves.
            float plate = 1.0 - smoothstep(u.platterFraction - 0.02 - aa,
                                           u.platterFraction - 0.02 + aa, r);
            float groove = 0.5 + 0.5 * cos(r * 190.0);
            float sheen = 0.5 + 0.5 * cos((turn - 0.1) * tau * 2.0);
            float3 vinyl = float3(0.05) + 0.018 * groove + 0.035 * sheen;
            vinyl += u.accent.rgb * 0.10 * u.touched;
            color = mix(color, vinyl, plate);

            // Position marker.
            float offset = min(spun, 1.0 - spun) * tau * r;
            float marker = (1.0 - smoothstep(0.012 - aa, 0.012 + aa, offset))
                         * band(r, 0.42, u.platterFraction - 0.03, aa);
            color = mix(color, float3(1.0), marker * mix(0.35, 1.0, u.loaded));

            // Centre label (text is drawn on top by SwiftUI).
            float label = 1.0 - smoothstep(0.40 - aa, 0.40 + aa, r);
            color = mix(color, float3(0.10, 0.105, 0.12), label);
            float rim = band(r, 0.39, 0.41, aa);
            color = mix(color, u.accent.rgb * mix(0.35, 1.0, u.playing), rim);

            return float4(color * edge, edge);
        }
        """
}

/// Must match `PlatterUniforms` in the shader (48 bytes).
struct PlatterUniforms {
    var size: SIMD2<Float>
    var angle: Float
    var progress: Float
    var accent: SIMD4<Float>
    var touched: Float
    var playing: Float
    var loaded: Float
    var platterFraction: Float
}
