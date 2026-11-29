#include <metal_stdlib>
#include <SwiftUI/SwiftUI_Metal.h>
using namespace metal;

// A water surface: every ripple is a short train of crests leaving its origin, losing energy as it
// spreads and ages. The surface slope bends what lies under it and catches a little light.
// `ripples` holds x, y, start time and amplitude for each ripple.
[[ stitchable ]] half4 ripples(float2 position, SwiftUI::Layer layer, float time, float2 size,
                               float speed, float strength, device const float *ripples, int count) {
    float2 offset = float2(0.0);
    float light = 0.0;
    for (int i = 0; i + 3 < count; i += 4) {
        float age = time - ripples[i + 2];
        if (age < 0.0 || age > 3.2) continue;
        float2 delta = position - float2(ripples[i], ripples[i + 1]);
        float radius = length(delta);
        float behind = age * speed - radius;
        if (behind < -24.0) continue;
        float envelope = smoothstep(-24.0, 6.0, behind) * exp(-max(behind, 0.0) / 85.0)
            * exp(-age * 1.45) * (1.0 / (1.0 + radius / 420.0));
        float slope = cos(behind * 0.19) * envelope * ripples[i + 3] * strength;
        offset += (delta / max(radius, 1.0)) * slope * 11.0;
        light += slope;
    }
    // Unclamped: past the layer edge there is nothing to bend, and clamping would smear the edge.
    half4 color = layer.sample(position + offset);
    color.rgb += half(clamp(light * 0.055, -0.06, 0.08)) * color.a;
    return color;
}
