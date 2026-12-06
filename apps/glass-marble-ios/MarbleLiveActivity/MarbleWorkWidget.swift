import ActivityKit
import SwiftUI
import UIKit
import WidgetKit

struct MarbleWorkWidget: Widget {
    private typealias Context = ActivityViewContext<MarbleWorkActivityAttributes>

    var body: some WidgetConfiguration {
        ActivityConfiguration(for: MarbleWorkActivityAttributes.self) { context in
            HStack(alignment: .center, spacing: 10) {
                avatarStack(context, size: 30)
                    .fixedSize()
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(headline(context))
                        .font(.subheadline.weight(.semibold))
                        .lineLimit(context.state.needsYouReason == nil ? 1 : 2)
                        .truncationMode(.tail)
                        .minimumScaleFactor(0.9)
                    statusSubtitle(context)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(context.state.needsYouReason == nil ? 1 : 2)
                        .truncationMode(.tail)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                compactStop(context)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .activityBackgroundTint(Color(uiColor: .secondarySystemBackground))
            .widgetURL(activityURL(context))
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
                if context.state.needsYouReason != nil {
                    Circle()
                        .fill(MarbleAvatarAppearance.fill(for: context.state.hue))
                        .frame(width: 8, height: 8)
                        .accessibilityLabel("Marble needs you")
                } else if context.isStale {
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
            .widgetURL(activityURL(context))
        }
    }

    private func concurrentWork(_ context: Context) -> MarbleWorkActivityAttributes.ConcurrentWork? {
        context.isStale ? nil : context.state.concurrentWork
    }

    private func headline(_ context: Context) -> String {
        if context.isStale {
            return "\(context.state.agentName)"
        }
        if let reason = context.state.needsYouReason {
            return "Marble needs you: \(reason)"
        }
        if let work = concurrentWork(context), !work.names.isEmpty {
            let total = work.count + 1
            if total == 2, let peer = work.names.first {
                return "\(context.state.agentName) & \(peer) are working…"
            }
            let others = work.count
            return "\(context.state.agentName) + \(others) others are working…"
        }
        if context.state.phase == .stopping {
            return "Stopping \(context.state.agentName)…"
        }
        return "\(context.state.agentName) is working…"
    }

    private func compactBadge(_ context: Context) -> String {
        if context.state.needsYouReason != nil { return "Needs you" }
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
        if context.state.needsYouReason != nil {
            return Text("Tap to open this chat")
        }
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
        Group {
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
                HStack(spacing: -size * 0.24) {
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
                        .zIndex(Double(2 - idx))
                    }
                }
            }
        }
        .overlay(alignment: .bottomTrailing) {
            if context.state.needsYouReason != nil {
                Circle()
                    .fill(MarbleAvatarAppearance.fill(for: context.state.hue))
                    .frame(width: max(6, size * 0.25), height: max(6, size * 0.25))
                    .overlay(Circle().stroke(Color(uiColor: .secondarySystemBackground), lineWidth: 1))
            }
        }
    }

    private func compactStop(_ context: Context) -> some View {
        if context.state.needsYouReason != nil { return AnyView(EmptyView()) }
        return AnyView(Button(intent: MarbleStopTurnIntent(taskIDs: context.state.listedTaskIDs, hostID: context.attributes.hostID)) {
            Text("Stop")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.white)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Color.red.opacity(0.88), in: Capsule())
        }
        .buttonStyle(.plain)
        .fixedSize()
        .disabled(context.state.phase == .stopping && context.state.listedTaskIDs.count == 1 && !context.isStale)
        )
    }

    private func activityURL(_ context: Context) -> URL? {
        guard let conversationId = context.state.conversationId,
              let approvalId = context.state.approvalId else { return nil }
        var components = URLComponents()
        components.scheme = "glassmarble"
        components.host = "needs-you"
        components.queryItems = [
            URLQueryItem(name: "conversationId", value: conversationId),
            URLQueryItem(name: "approvalId", value: approvalId),
        ]
        return components.url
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
