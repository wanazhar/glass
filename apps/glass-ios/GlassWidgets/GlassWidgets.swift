import ActivityKit
import AppIntents
import SwiftUI
import WidgetKit

@main
struct GlassWidgets: WidgetBundle {
    var body: some Widget {
        ReplyLiveActivityWidget()
        ConnectionLiveActivity()
    }
}

struct ReplyLiveActivityWidget: Widget {
    typealias Context = ActivityViewContext<ReplyActivityAttributes>

    var body: some WidgetConfiguration {
        ActivityConfiguration(for: ReplyActivityAttributes.self) { context in
            HStack(alignment: .top, spacing: 12) {
                mark(context, size: 34)
                VStack(alignment: .leading, spacing: 4) {
                    Text(context.state.title).font(.headline).privacySensitive()
                    details(context)
                    tail(context)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(16)
            .activityBackgroundTint(nil)
            .widgetURL(context.attributes.url)
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    mark(context, size: 26, onIsland: true)
                        .padding(.leading, 8)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(context.state.title).font(.headline).lineLimit(1).privacySensitive()
                        details(context)
                        tail(context)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 8)
                }
            } compactLeading: {
                mark(context, size: 20, onIsland: true)
            } compactTrailing: {
                if context.isStale {
                    Image(systemName: "pause.fill").font(.caption)
                } else if context.state.phase.isActive {
                    ViewThatFits(in: .horizontal) {
                        Text(context.state.phase.rawValue).fixedSize()
                        Image(systemName: context.state.phase == .writing ? "pencil" : "ellipsis")
                    }
                    .font(.caption2.weight(.semibold))
                } else {
                    Image(systemName: context.state.phase == .finished ? "checkmark" : "exclamationmark")
                }
            } minimal: {
                mark(context, size: 20, onIsland: true)
            }
            .widgetURL(context.attributes.url)
        }
    }

    private func mark(_ context: Context, size: CGFloat, onIsland: Bool = false) -> some View {
        ActivityLensMark(stale: context.isStale, pulse: false, onIsland: onIsland)
            .frame(width: size, height: size)
    }

    private func details(_ context: Context) -> some View {
        HStack(spacing: 4) {
            Text(context.isStale ? "Updates paused" : context.state.phase.rawValue).fixedSize()
            if !context.isStale, context.state.phase.isActive {
                Text("·")
                Text(timerInterval: context.attributes.startedAt ... .distantFuture, countsDown: false)
                    .monospacedDigit()
                    .frame(width: 34, alignment: .leading)
            }
            if let model = context.state.model {
                Text("·")
                Text(model).lineLimit(1)
            }
        }
        .font(.caption.weight(.medium))
        .foregroundStyle(.secondary)
    }

    @ViewBuilder
    private func tail(_ context: Context) -> some View {
        if !context.state.tail.isEmpty {
            Text(context.state.tail)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .lineLimit(2)
                .privacySensitive()
        }
    }
}

struct ConnectionLiveActivity: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: LensConnectionAttributes.self) { context in
            HStack(spacing: 8) {
                mark(context, size: 36)
                connection(context)
            }
            .padding(16)
            .activityBackgroundTint(nil)
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    mark(context, size: 28, onIsland: true)
                        .padding(.leading, 6)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    connection(context)
                        .padding(.horizontal, 6)
                }
            } compactLeading: {
                mark(context, size: 22, onIsland: true)
            } compactTrailing: {
                let count = context.isStale ? nil : context.state.workingAgents
                Text(count.map { "\($0) \($0 == 1 ? "agent" : "agents")" } ?? (context.isStale ? "Closed" : "Live"))
                    .font(.caption.weight(.semibold))
            } minimal: {
                mark(context, size: 22, onIsland: true)
            }
        }
    }

    private func mark(_ context: ActivityViewContext<LensConnectionAttributes>, size: CGFloat,
                      onIsland: Bool = false) -> some View {
        ActivityLensMark(stale: context.isStale, pulse: context.state.pulse, onIsland: onIsland)
            .frame(width: size, height: size)
    }

    private func connection(_ context: ActivityViewContext<LensConnectionAttributes>) -> some View {
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text(context.isStale ? "Closed" : "Connected").font(.headline)
                Text(context.attributes.host).font(.subheadline).foregroundStyle(.secondary)
                if !context.isStale, let count = context.state.workingAgents {
                    HStack(spacing: 4) {
                        Text("\(count) \(count == 1 ? "agent" : "agents") working")
                            .fixedSize()
                        if let oldest = context.state.longestAgentStart {
                            Text("· Longest").fixedSize()
                            Text(timerInterval: oldest ... .distantFuture, countsDown: false)
                                .monospacedDigit()
                                .frame(width: 54, alignment: .leading)
                        }
                    }
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                }
            }
            .lineLimit(1)
            Spacer(minLength: 4)
            if !context.isStale {
                Button(intent: DisconnectIntent()) {
                    HStack(spacing: 5) {
                        Image(systemName: "xmark").accessibilityHidden(true)
                        Text("Disconnect")
                    }
                    .font(.footnote.weight(.semibold))
                    .fixedSize(horizontal: true, vertical: false)
                }
                .buttonStyle(.bordered)
                .buttonBorderShape(.capsule)
                .tint(.red)
                .layoutPriority(1)
            }
        }
    }
}

private struct ActivityLensMark: View {
    var stale: Bool
    var pulse: Bool
    var onIsland: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let teal = Color(lensHex: onIsland || scheme == .dark ? LensPalette.darkTeal : LensPalette.lightTeal)
        LensGlyph(tint: stale ? .secondary : teal)
            .opacity(!stale && !reduceMotion && pulse ? 0.72 : 1)
            .animation(reduceMotion ? nil : .easeInOut(duration: 0.6), value: pulse)
            .accessibilityHidden(true)
    }
}
