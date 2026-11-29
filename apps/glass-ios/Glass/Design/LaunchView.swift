import SwiftUI

/// The launch moment: the orb rests on water. Ripples leave it, touches and drags make more, and the orb
/// then travels into its place in the empty chat as one orb while the water settles.
struct LaunchView: View {
    /// How long an untouched launch lasts before the hand-off.
    static let duration = 1.3
    static let handoff = 0.62

    /// A frozen moment for screenshots.
    var sample: Double?
    /// Reduce Motion: a still orb and a plain fade.
    var reduced = false
    var finish: () -> Void
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @State private var field = RippleField()
    @State private var started = Date.now
    /// Surface time when the hand-off began.
    @State private var leftAt: Double?
    @State private var touching = false
    @State private var lastTouch: Date?
    @State private var trail: CGPoint?
    @State private var lastHaptic = Date.distantPast
    @State private var haptics = UIImpactFeedbackGenerator(style: .light)
    private var handoff: LaunchHandoff { .shared }
    /// UI tests leave only on a tap or Skip, instead of racing the automatic hand-off.
    private static let holds: Bool = {
        #if DEBUG
        ProcessInfo.processInfo.arguments.contains("-GlassHoldSplash")
        #else
        false
        #endif
    }()
    private var lowPower: Bool { ProcessInfo.processInfo.isLowPowerModeEnabled }

    var body: some View {
        GeometryReader { proxy in
            let size = proxy.size
            let global = proxy.frame(in: .global)
            let diameter = min(size.width * 0.36, size.height * 0.5, 150)
            let center = CGPoint(x: size.width / 2, y: size.height * 0.46)
            let start = CGRect(x: 0, y: center.y - diameter / 2, width: size.width, height: diameter)
            let target = handoff.target.map { $0.offsetBy(dx: -global.minX, dy: -global.minY) }
            RippleSurface(field: field, size: size, paused: sample != nil || (reduced && leftAt == nil),
                          lowPower: lowPower, frozenAt: sample, strength: { 1 - fade($0) }) { time in
                let travel = travel(time)
                let from = reduced ? target ?? start : start
                let to = target ?? start
                ZStack {
                    backdrop(center: center, size: size)
                        .opacity(1 - fade(time))
                    orb(in: CGRect(x: from.minX + (to.minX - from.minX) * travel,
                                   y: from.minY + (to.minY - from.minY) * travel,
                                   width: from.width + (to.width - from.width) * travel,
                                   height: from.height + (to.height - from.height) * travel))
                        .opacity(target == nil ? 1 - fade(time) : 1)
                }
                .frame(width: size.width, height: size.height)
            }
            .contentShape(.rect)
            .gesture(DragGesture(minimumDistance: 0)
                .onChanged { touch($0.location) }
                .onEnded { release($0) })
            .onAppear {
                handoff.covering = true
                guard !reduced else { return }
                haptics.prepare()
                for (delay, amplitude) in lowPower ? [(0.0, 1.0), (0.3, 0.6)] : [(0.0, 1.0), (0.22, 0.75), (0.44, 0.5)] {
                    field.add(center, at: field.origin, delay: delay, amplitude: amplitude)
                }
            }
        }
        .ignoresSafeArea()
        .overlay(alignment: .topTrailing) {
            Button("Skip", action: leave)
                .font(Design.secondary.weight(.semibold))
                .foregroundStyle(Design.ink)
                .padding(.horizontal, 18)
                .frame(height: Design.control)
                .background(reduceTransparency ? Design.surface : .clear, in: .capsule)
                .glassEffect(reduceTransparency ? .identity : .regular.interactive(), in: .capsule)
                .padding(.trailing, Design.spacious)
                .opacity(leaving ? 0 : 1)
        }
        .overlay(alignment: .bottom) {
            if lastTouch != nil, !touching, !leaving {
                Text("Tap to continue")
                    .font(Design.caption)
                    .foregroundStyle(Design.muted)
                    .padding(.bottom, Design.spacious * 2)
                    .allowsHitTesting(false)
                    .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.2), value: touching)
        .task {
            guard sample == nil else { return }
            while !Task.isCancelled, !leaving {
                try? await Task.sleep(for: .milliseconds(100))
                guard !touching, !Self.holds else { continue }
                // Untouched it hands off at once; while someone plays it waits for a tap or a quiet moment.
                if let lastTouch {
                    if Date.now.timeIntervalSince(lastTouch) > 2.4 { leave() }
                } else if Date.now.timeIntervalSince(started) > (reduced ? 0.7 : Self.duration) {
                    leave()
                }
            }
        }
        .accessibilityIdentifier("launch.splash")
    }

    private var leaving: Bool { leftAt != nil }

    /// How far the orb has travelled to its empty-state place, on the system spring.
    private func travel(_ time: Double) -> Double {
        guard let leftAt else { return 0 }
        if reduced { return 1 }
        return Spring(duration: Self.handoff, bounce: 0.12).value(target: 1.0, time: max(0, time - leftAt))
    }

    /// The water and its light fade, and the ripples calm, as the empty state appears.
    private func fade(_ time: Double) -> Double {
        guard let leftAt else { return 0 }
        let progress = min(1, max(0, time - leftAt) / (reduced ? 0.25 : 0.45))
        return 1 - (1 - progress) * (1 - progress)
    }

    private func orb(in rect: CGRect) -> some View {
        ZStack {
            Horizon(fullWidth: true)
                .stroke(Design.muted.opacity(0.45), lineWidth: 0.8)
                .frame(width: rect.width, height: rect.height)
            LensMark()
                .frame(width: rect.height, height: rect.height)
        }
        .position(x: rect.midX, y: rect.midY)
        .allowsHitTesting(false)
    }

    /// Soft light under the water, so the ripples have something to bend.
    private func backdrop(center: CGPoint, size: CGSize) -> some View {
        let dark = scheme == .dark
        let line = Color(lensHex: dark ? 0x8EBDD0 : 0x4C6977)
        return ZStack {
            Design.background
            RadialGradient(colors: [Color(lensHex: dark ? 0x1C3A44 : 0xD5ECEF), Design.background.opacity(0)],
                           center: UnitPoint(x: center.x / max(size.width, 1), y: center.y / max(size.height, 1)),
                           startRadius: 0, endRadius: max(size.width, size.height) * 0.62)
            Canvas { context, _ in
                for step in 1...5 {
                    let gap = CGFloat(step) * 30
                    for y in [center.y - gap, center.y + gap] {
                        let path = Horizon(bend: 0.05 / CGFloat(step), fullWidth: true)
                            .path(in: CGRect(x: 0, y: y - 60, width: size.width, height: 120))
                        context.stroke(path, with: .color(line.opacity(0.2 / Double(step))), lineWidth: 0.7)
                    }
                }
            }
        }
        .accessibilityHidden(true)
    }

    private func touch(_ point: CGPoint) {
        guard !leaving, !reduced else { return }
        let now = Date.now
        if !touching {
            touching = true
            field.add(point, at: now, amplitude: 0.8)
            tick(now, force: true)
        } else if let trail, hypot(point.x - trail.x, point.y - trail.y) < 28 {
            return
        } else {
            field.add(point, at: now, amplitude: 0.5)
            tick(now)
        }
        trail = point
        lastTouch = now
    }

    private func release(_ value: DragGesture.Value) {
        touching = false
        trail = nil
        let tap = hypot(value.translation.width, value.translation.height) < 10
        if tap, Date.now.timeIntervalSince(started) > 0.5 { leave() }
    }

    private func tick(_ now: Date, force: Bool = false) {
        guard force || now.timeIntervalSince(lastHaptic) > 0.09 else { return }
        lastHaptic = now
        haptics.impactOccurred(intensity: force ? 0.7 : 0.4)
    }

    private func leave() {
        guard !leaving else { return }
        withAnimation(.easeOut(duration: 0.2)) { leftAt = field.time(.now) }
        Task {
            try? await Task.sleep(for: .seconds(reduced ? 0.3 : Self.handoff + 0.08))
            handoff.covering = false
            finish()
        }
    }
}
