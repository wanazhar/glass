import ActivityKit
import SwiftUI
import WidgetKit

@main
struct MarbleLiveActivities: WidgetBundle {
    var body: some Widget {
        MarbleWorkWidget()
        MarbleConnectionWidget()
    }
}

struct MarbleConnectionWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: MarbleConnectionActivityAttributes.self) { context in
            atExpiry(context) { date in
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 12) {
                        connectionDetails(context, at: date)
                        Spacer(minLength: 0)
                        disconnectButton(context, at: date)
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        connectionDetails(context, at: date)
                        disconnectButton(context, at: date)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
                .activityBackgroundTint(Color(uiColor: .secondarySystemBackground))
            }
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    MarbleFeltLiveAvatar(
                        glyph: "circle",
                        hue: 210,
                        phase: .thinking,
                        stale: context.isStale,
                        size: 26
                    )
                    .accessibilityHidden(true)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    atExpiry(context) { disconnectButton(context, at: $0) }
                }
                DynamicIslandExpandedRegion(.bottom) {
                    atExpiry(context) { date in
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Marble")
                                .font(.subheadline.weight(.semibold))
                            status(context, at: date)
                                .foregroundStyle(.secondary)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            } compactLeading: {
                MarbleFeltLiveAvatar(
                    glyph: "circle",
                    hue: 210,
                    phase: .thinking,
                    stale: context.isStale,
                    size: 18
                )
                .accessibilityLabel("Marble")
            } compactTrailing: {
                atExpiry(context) { connectionDot(context, at: $0) }
            } minimal: {
                MarbleFeltLiveAvatar(
                    glyph: "circle",
                    hue: 210,
                    phase: .thinking,
                    stale: context.isStale,
                    size: 18
                )
                .accessibilityLabel("Marble")
            }
            .keylineTint(MarbleAvatarAppearance.fill(for: 210))
        }
    }

    private func connectionDetails(
        _ context: ActivityViewContext<MarbleConnectionActivityAttributes>, at date: Date
    ) -> some View {
        HStack(spacing: 12) {
            MarbleFeltLiveAvatar(
                glyph: "circle",
                hue: 210,
                phase: .thinking,
                stale: isExpired(context, at: date),
                size: 32
            )
            .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text("Marble")
                    .font(.subheadline.weight(.semibold))
                status(context, at: date)
                    .foregroundStyle(.secondary)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
    }

    private func atExpiry<Content: View>(
        _ context: ActivityViewContext<MarbleConnectionActivityAttributes>,
        @ViewBuilder content: @escaping (Date) -> Content
    ) -> some View {
        let now = Date.now
        let next = max(now, context.state.expiresAt ?? now)
        return TimelineView(.explicit([now, next])) { entry in
            content(entry.date)
        }
    }

    private func isExpired(_ context: ActivityViewContext<MarbleConnectionActivityAttributes>, at date: Date) -> Bool {
        context.isStale || context.state.expiresAt.map { $0 <= date } == true
    }

    private func connectionDot(_ context: ActivityViewContext<MarbleConnectionActivityAttributes>, at date: Date) -> some View {
        let connected = context.state.connectedAt != nil
        let expired = isExpired(context, at: date)
        let color: Color = expired ? .red : connected ? .green : .orange
        return Circle()
            .fill(color)
            .frame(width: 8, height: 8)
            .accessibilityLabel(expired ? "Marble disconnected" : connected ? "Marble connected" : "Marble reconnecting")
    }

    @ViewBuilder
    private func disconnectButton(_ context: ActivityViewContext<MarbleConnectionActivityAttributes>, at date: Date) -> some View {
        if !isExpired(context, at: date) {
            Button(intent: MarbleDisconnectIntent()) {
                Text("Disconnect")
                    .font(.footnote.weight(.medium))
                    .frame(minHeight: 34)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .buttonBorderShape(.capsule)
        }
    }

    private func status(_ context: ActivityViewContext<MarbleConnectionActivityAttributes>, at date: Date) -> some View {
        Group {
            if isExpired(context, at: date) {
                Text("Disconnected")
            } else if context.state.connectedAt != nil {
                Text("Connected")
            } else {
                Text("Reconnecting…")
            }
        }
        .font(.footnote)
    }
}
