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
                VStack(alignment: .leading, spacing: 6) {
                    lockScreenDetails(context)
                    stop(context).frame(maxWidth: .infinity, alignment: .trailing)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            .activityBackgroundTint(Color(uiColor: .secondarySystemBackground))
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    avatar(context, size: 24).accessibilityHidden(true)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    elapsed(context)
                        .font(.footnote)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    VStack(alignment: .leading, spacing: 4) {
                        ViewThatFits(in: .horizontal) {
                            HStack(spacing: 12) {
                                details(context)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                stop(context)
                            }
                            VStack(alignment: .leading, spacing: 4) {
                                details(context)
                                stop(context).frame(maxWidth: .infinity, alignment: .trailing)
                            }
                        }
                        if let work = concurrentWork(context) {
                            let names = work.names.formatted(.list(type: .and))
                            let remaining = work.count - work.names.count
                            ViewThatFits(in: .horizontal) {
                                Group {
                                    if remaining > 0 {
                                        Text("Also working: \(names) and \(remaining) more")
                                    } else {
                                        Text("Also working: \(names)")
                                    }
                                }
                                .fixedSize()
                                Text("\(work.count) other active turns")
                            }
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                        }
                    }
                }
            } compactLeading: {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 4) {
                        avatar(context, size: 14)
                        Group {
                            if let work = concurrentWork(context) {
                                Text("\(work.count + 1) active")
                            } else {
                                Text(context.state.agentName)
                            }
                        }
                        .font(.caption2)
                        .fixedSize()
                    }
                    avatar(context, size: 17)
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(context.state.agentName)
                .accessibilityValue(concurrentWork(context).map {
                    Text("\(status(context)). \($0.count + 1) active turns")
                } ?? status(context))
            } compactTrailing: {
                if context.isStale {
                    Text("—").accessibilityLabel("Status unavailable")
                } else {
                    elapsed(context)
                        .font(.caption2)
                        .minimumScaleFactor(0.8)
                }
            } minimal: {
                avatar(context, size: 17)
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel(context.state.agentName)
                    .accessibilityValue(status(context))
            }
            .keylineTint(MarbleAvatarAppearance.fill(for: context.state.hue))
        }
    }

    private func concurrentWork(_ context: Context) -> MarbleWorkActivityAttributes.ConcurrentWork? {
        context.isStale ? nil : context.state.concurrentWork
    }

    private func lockScreenDetails(_ context: Context) -> some View {
        HStack(alignment: .top, spacing: 12) {
            avatar(context, size: 32).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                details(context)
                elapsed(context)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func details(_ context: Context) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(context.state.agentName)
                .font(.subheadline.weight(.semibold))
            status(context)
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
        .fixedSize(horizontal: false, vertical: true)
    }

    private func avatar(_ context: Context, size: CGFloat) -> some View {
        MarbleWorkAvatar(glyph: context.state.glyph, hue: context.state.hue,
                         phase: context.state.phase, stale: context.isStale)
            .frame(width: size, height: size)
    }

    private func status(_ context: Context) -> Text {
        let phase: LocalizedStringKey
        if context.isStale {
            phase = "Status unavailable"
        } else {
            switch context.state.phase {
            case .thinking: phase = "Thinking"
            case .tool:
                if let tool = context.state.toolLabel {
                    phase = "Using a tool · \(tool)"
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
    private func elapsed(_ context: Context) -> some View {
        if !context.isStale {
            Text(context.state.startedAt, style: .timer)
                .monospacedDigit()
                .multilineTextAlignment(.trailing)
                .lineLimit(1)
                .accessibilityLabel("Elapsed time")
        }
    }

    private func stop(_ context: Context) -> some View {
        Button(intent: MarbleStopTurnIntent(taskID: context.state.taskID, hostID: context.attributes.hostID)) {
            Text("Stop")
                .font(.footnote)
                .frame(minWidth: 44, minHeight: 44)
        }
        .buttonStyle(.borderedProminent)
        .controlSize(.small)
        .buttonBorderShape(.capsule)
        .tint(.red.opacity(0.85))
        .disabled(context.state.phase == .stopping && !context.isStale)
    }
}

private struct MarbleWorkAvatar: View {
    var glyph: String
    var hue: Int
    var phase: MarbleWorkPhase
    var stale: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let moving = !reduceMotion && !stale
        MarbleSilhouette(glyph: glyph)
            .fill(MarbleAvatarAppearance.fill(for: hue))
            .padding(2)
            .scaleEffect(moving && phase == .replying ? 1.1 : 1)
            .rotationEffect(.degrees(moving ? rotation : 0))
            .opacity(stale ? 0.55 : 1)
            .id(moving ? phase : .thinking)
            .transition(moving ? .scale(scale: 0.94).combined(with: .opacity) : .identity)
            .animation(moving ? .easeInOut(duration: 0.35) : nil, value: phase)
    }

    private var rotation: Double {
        switch phase {
        case .thinking: 0
        case .tool: -9
        case .replying: 9
        case .stopping: 0
        }
    }
}
