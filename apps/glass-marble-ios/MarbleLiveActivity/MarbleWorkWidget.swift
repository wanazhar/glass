import ActivityKit
import SwiftUI
import UIKit
import WidgetKit

struct MarbleWorkWidget: Widget {
    private typealias Context = ActivityViewContext<MarbleWorkActivityAttributes>

    var body: some WidgetConfiguration {
        ActivityConfiguration(for: MarbleWorkActivityAttributes.self) { context in
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .center, spacing: 12) {
                    lockScreenDetails(context)
                    Spacer(minLength: 0)
                    stop(context)
                }
                VStack(alignment: .leading, spacing: 8) {
                    lockScreenDetails(context)
                    stop(context).frame(maxWidth: .infinity, alignment: .trailing)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.vertical, 14)
            .activityBackgroundTint(Color(uiColor: .secondarySystemBackground))
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.bottom) {
                    HStack(spacing: 8) {
                        avatarStack(context, size: 26)
                            .fixedSize()
                            .accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(headline(context))
                                .font(.subheadline.weight(.semibold))
                                .lineLimit(1)
                                .truncationMode(.tail)
                                .minimumScaleFactor(0.9)
                            statusSubtitle(context)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        compactStop(context)
                    }
                    .padding(.horizontal, 8)
                    .padding(.bottom, 4)
                }
            } compactLeading: {
                avatarStack(context, size: 18)
                    .padding(.leading, 2)
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel(headline(context))
            } compactTrailing: {
                if context.isStale {
                    Text("—")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .padding(.trailing, 2)
                        .accessibilityLabel("Status unavailable")
                } else {
                    Text(compactBadge(context))
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .padding(.trailing, 2)
                }
            } minimal: {
                avatarStack(context, size: 18)
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel(headline(context))
            }
            .keylineTint(MarbleAvatarAppearance.fill(for: context.state.hue))
        }
    }

    private func concurrentWork(_ context: Context) -> MarbleWorkActivityAttributes.ConcurrentWork? {
        context.isStale ? nil : context.state.concurrentWork
    }

    private func lockScreenDetails(_ context: Context) -> some View {
        HStack(alignment: .center, spacing: 12) {
            avatarStack(context, size: 34).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(headline(context))
                    .font(.subheadline.weight(.semibold))
                    .lineLimit(2)
                statusSubtitle(context)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func headline(_ context: Context) -> String {
        if context.isStale {
            return "\(context.state.agentName)"
        }
        if context.state.phase == .stopping {
            return "Stopping \(context.state.agentName)…"
        }
        if let work = concurrentWork(context), !work.names.isEmpty {
            let total = work.count + 1
            if total == 2, let peer = work.names.first {
                return "\(context.state.agentName) & \(peer) are working…"
            }
            let others = work.count
            return "\(context.state.agentName) + \(others) others are working…"
        }
        return "\(context.state.agentName) is working…"
    }

    private func compactBadge(_ context: Context) -> String {
        if let work = concurrentWork(context), work.count > 0 {
            return "\(work.count + 1)"
        }
        switch context.state.phase {
        case .thinking: return "Working"
        case .tool: return "Tool"
        case .replying: return "Replying"
        case .stopping: return "Stopping"
        }
    }

    private func statusSubtitle(_ context: Context) -> Text {
        let phase: LocalizedStringKey
        if context.isStale {
            phase = "Status unavailable"
        } else {
            switch context.state.phase {
            case .thinking: phase = "Thinking"
            case .tool:
                if let tool = context.state.toolLabel {
                    phase = "Using \(tool)"
                } else {
                    phase = "Running a tool"
                }
            case .replying: phase = "Replying"
            case .stopping: phase = "Stopping"
            }
        }
        return context.state.isEveryone ? Text("Everyone · \(Text(phase))") : Text(phase)
    }

    @ViewBuilder
    private func avatarStack(_ context: Context, size: CGFloat) -> some View {
        let peers = concurrentWork(context)?.peers ?? []
        if peers.isEmpty {
            MarbleFeltLiveAvatar(
                agentName: context.state.agentName,
                glyph: context.state.glyph,
                hue: context.state.hue,
                phase: context.state.phase,
                stale: context.isStale,
                size: size
            )
        } else {
            HStack(spacing: -size * 0.34) {
                MarbleFeltLiveAvatar(
                    agentName: context.state.agentName,
                    glyph: context.state.glyph,
                    hue: context.state.hue,
                    phase: context.state.phase,
                    stale: context.isStale,
                    size: size
                )
                .zIndex(3)
                ForEach(Array(peers.prefix(2).enumerated()), id: \.offset) { idx, peer in
                    MarbleFeltLiveAvatar(
                        agentName: peer.name,
                        glyph: peer.glyph,
                        hue: peer.hue,
                        phase: context.state.phase,
                        stale: context.isStale,
                        size: size * 0.92
                    )
                    .overlay(Circle().stroke(Color.black.opacity(0.35), lineWidth: 1))
                    .zIndex(Double(2 - idx))
                }
            }
        }
    }

    private func compactStop(_ context: Context) -> some View {
        Button(intent: MarbleStopTurnIntent(taskID: context.state.taskID, hostID: context.attributes.hostID)) {
            Text("Stop")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.white)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Color.red.opacity(0.88), in: Capsule())
        }
        .buttonStyle(.plain)
        .fixedSize()
        .disabled(context.state.phase == .stopping && !context.isStale)
    }

    private func stop(_ context: Context) -> some View {
        Button(intent: MarbleStopTurnIntent(taskID: context.state.taskID, hostID: context.attributes.hostID)) {
            Text("Stop")
                .font(.footnote.weight(.semibold))
                .frame(minWidth: 44, minHeight: 36)
        }
        .buttonStyle(.borderedProminent)
        .controlSize(.small)
        .buttonBorderShape(.capsule)
        .tint(.red.opacity(0.85))
        .disabled(context.state.phase == .stopping && !context.isStale)
    }
}

struct MarbleFeltLiveAvatar: View {
    var agentName: String = "Marble"
    var glyph: String
    var hue: Int
    var phase: MarbleWorkPhase
    var stale: Bool
    var size: CGFloat
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var resolvedAssetKey: String {
        let lower = agentName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let known = ["marble", "engineer", "designer", "researcher", "ada", "dietrich", "lead"]
        if known.contains(lower) { return lower }
        switch glyph.lowercased() {
        case "terminal", "hammer", "wrench": return "engineer"
        case "paintpalette", "paintbrush", "sparkles": return "designer"
        case "magnifyingglass", "book", "eyeglasses": return "researcher"
        case "star", "crown": return "lead"
        default: return "marble"
        }
    }

    private var moodSuffix: String {
        switch phase {
        case .thinking, .tool: return "-thinking"
        case .replying: return "-talking"
        case .stopping: return ""
        }
    }

    private func loadBundledAvatar() -> UIImage? {
        let key = resolvedAssetKey
        let candidates = ["\(key)\(moodSuffix)@3x", "\(key)@3x", "marble\(moodSuffix)@3x", "marble@3x"]
        for name in candidates {
            if let url = Bundle.main.url(forResource: name, withExtension: "png", subdirectory: "Avatars")
                ?? Bundle.main.url(forResource: name, withExtension: "png"),
               let image = UIImage(contentsOfFile: url.path) {
                return image
            }
        }
        return nil
    }

    var body: some View {
        let moving = !reduceMotion && !stale
        Group {
            if let avatarImage = loadBundledAvatar() {
                Image(uiImage: avatarImage)
                    .renderingMode(.original)
                    .resizable()
                    .interpolation(.high)
                    .scaledToFit()
                    .clipShape(Circle())
            } else {
                let base = MarbleAvatarAppearance.fill(for: hue)
                ZStack {
                    Circle()
                        .fill(
                            RadialGradient(
                                colors: [base.opacity(0.95), base, base.opacity(0.78)],
                                center: .topLeading,
                                startRadius: size * 0.08,
                                endRadius: size * 0.95
                            )
                        )
                    MarbleSilhouette(glyph: glyph)
                        .fill(Color.white.opacity(0.92))
                        .padding(size * 0.22)
                    Circle()
                        .strokeBorder(
                            LinearGradient(
                                colors: [Color.white.opacity(0.42), Color.black.opacity(0.18)],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            ),
                            lineWidth: max(0.75, size * 0.05)
                        )
                }
            }
        }
        .frame(width: size, height: size)
        .scaleEffect(moving && phase == .replying ? 1.06 : 1)
        .opacity(stale ? 0.55 : 1)
        .id("\(agentName)-\(glyph)-\(hue)-\(moving ? String(describing: phase) : "still")")
        .transition(moving ? .scale(scale: 0.92).combined(with: .opacity) : .identity)
        .animation(moving ? .easeInOut(duration: 0.3) : nil, value: phase)
    }
}
