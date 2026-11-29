import SwiftUI

struct NewChatView: View {
    var workspace: String? = nil
    var choose: (String) -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var surface = RippleField()
    @State private var rippling = false
    @State private var settle: Task<Void, Never>?
    private var handoff: LaunchHandoff { .shared }

    static func directory(_ workspace: String?, hostDefault: String?) -> String? {
        if let workspace, !workspace.isEmpty { return workspace }
        return hostDefault
    }

    var body: some View {
        VStack(spacing: Design.spacious) {
            GeometryReader { proxy in
                ZStack {
                    Horizon(fullWidth: true)
                        .stroke(Design.muted.opacity(0.45), lineWidth: 0.8)
                    LensMark().frame(width: 112, height: 112)
                }
                .frame(width: proxy.size.width, height: proxy.size.height)
                .rippleSurface(surface, size: proxy.size, speed: 220, paused: !rippling)
            }
                .frame(height: 112)
                .opacity(handoff.covering ? 0 : 1)
                .contentShape(.rect)
                .onTapGesture(coordinateSpace: .local, perform: ripple)
                .onGeometryChange(for: CGRect.self, of: { $0.frame(in: .global) }) { handoff.target = $1 }
                .onDisappear { handoff.target = nil }
                .accessibilityHidden(true)
            Text("Start with a change")
                .font(Design.title)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 20)
                .accessibilityAddTraits(.isHeader)
            GlassEffectContainer(spacing: 12) {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 12) { suggestions }
                    VStack(spacing: 10) { suggestions }
                }
            }
            .padding(.horizontal, 18)
        }
        .foregroundStyle(Design.ink)
        .frame(maxWidth: 620)
        .frame(maxWidth: .infinity)
        .padding(.vertical, Design.spacious)
    }

    /// A light touch on the resting orb sends a small ripple along its horizon.
    private func ripple(_ point: CGPoint) {
        guard !reduceMotion else { return }
        UIImpactFeedbackGenerator(style: .soft).impactOccurred(intensity: 0.4)
        surface.add(point, amplitude: 0.35)
        rippling = true
        settle?.cancel()
        settle = Task {
            try? await Task.sleep(for: .seconds(RippleField.lifetime))
            if !Task.isCancelled { rippling = false }
        }
    }

    @ViewBuilder private var suggestions: some View {
        suggestion("Review code", icon: "chevron.left.forwardslash.chevron.right",
                   task: "Review the changes in my current branch.")
        suggestion("Plan a project", icon: "list.bullet.clipboard",
                   task: "Help me plan the next milestone.")
    }

    private func suggestion(_ label: String, icon: String, task: String) -> some View {
        Button {
            UIImpactFeedbackGenerator(style: .soft).impactOccurred(intensity: 0.55)
            choose(task)
        } label: {
            Label(label, systemImage: icon)
                .font(Design.secondary.weight(.medium))
                .padding(.horizontal, 16)
                .frame(minHeight: Design.control)
                .contentShape(.capsule)
        }
        .buttonStyle(.plain)
        .lensGlass(Capsule(), interactive: true)
    }
}
