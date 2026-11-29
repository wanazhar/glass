import Observation
import SwiftUI

/// Ripples on a water surface, drawn by the `ripples` shader. Times are seconds since `origin`.
struct RippleField {
    struct Ripple { var point: CGPoint; var start: Double; var amplitude: Double }

    let origin = Date.now
    private(set) var ripples: [Ripple] = []
    static let lifetime = 3.2
    static let limit = 16

    func time(_ date: Date) -> Double { date.timeIntervalSince(origin) }

    mutating func add(_ point: CGPoint, at date: Date = .now, delay: Double = 0, amplitude: Double = 1) {
        let start = time(date) + delay
        ripples.removeAll { start - $0.start > Self.lifetime }
        ripples.append(Ripple(point: point, start: start, amplitude: amplitude))
        if ripples.count > Self.limit { ripples.removeFirst(ripples.count - Self.limit) }
    }

    func shader(at time: Double, size: CGSize, speed: Double, strength: Double = 1) -> Shader {
        ShaderLibrary.ripples(.float(time), .float2(size.width, size.height), .float(speed), .float(strength),
                              .floatArray(ripples.flatMap { [Float($0.point.x), Float($0.point.y), Float($0.start), Float($0.amplitude)] }))
    }
}

/// Content seen through rippling water. The content gets the surface time, so anything that moves with
/// the water is driven by the same frame clock.
struct RippleSurface<Content: View>: View {
    var field: RippleField
    var size: CGSize
    var speed = 330.0
    var paused = false
    var lowPower = ProcessInfo.processInfo.isLowPowerModeEnabled
    /// A frozen moment for screenshots.
    var frozenAt: Double?
    var strength: (Double) -> Double = { _ in 1 }
    @ViewBuilder var content: (Double) -> Content

    var body: some View {
        TimelineView(.animation(minimumInterval: lowPower ? 1.0 / 30 : nil, paused: paused)) { context in
            let time = frozenAt ?? field.time(context.date)
            content(time).layerEffect(field.shader(at: time, size: size, speed: speed, strength: strength(time)),
                                      maxSampleOffset: CGSize(width: 32, height: 32))
        }
    }
}

extension View {
    /// Refracts this view through `field`. The layer stays on even when the water is still: switching it
    /// on as a touch lands costs a few blank frames.
    func rippleSurface(_ field: RippleField, size: CGSize, speed: Double = 330, paused: Bool = false) -> some View {
        RippleSurface(field: field, size: size, speed: speed, paused: paused) { _ in self }
    }
}

/// Where the empty-state orb sits, so the launch orb can travel there as one orb.
@MainActor @Observable
final class LaunchHandoff {
    static let shared = LaunchHandoff()
    /// The launch screen is still drawing the orb; the empty state keeps its own hidden.
    var covering = false
    /// The empty-state orb and its horizon, in global coordinates.
    var target: CGRect?
}
