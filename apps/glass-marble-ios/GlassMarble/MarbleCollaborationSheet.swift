import SwiftUI

struct MarbleCollaborationSheet: View {
    @EnvironmentObject private var store: MarbleStore
    let entries: [MarbleEntry]
    let liveTools: [MarbleToolActivity]
    let chatMarbleId: String

    private var items: [MarbleCollaborationItem] {
        MarbleCollaboration.items(entries: entries, liveTools: liveTools)
    }

    var body: some View {
        NavigationStack {
            Group {
                let grouped = MarbleCollaboration.sections(items, chatMarbleId: chatMarbleId)
                if grouped.isEmpty {
                    Text("No Marbles are working together in this chat.")
                        .font(.subheadline)
                        .foregroundStyle(MarbleTheme.muted)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .padding(.horizontal, MarbleSurfaceMetrics.pageMargin)
                } else {
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: MarbleSurfaceMetrics.spacing) {
                            ForEach(grouped, id: \.title) { section in
                                VStack(alignment: .leading, spacing: 8) {
                                    MarbleSectionHeader(LocalizedStringKey(section.title))
                                    ForEach(section.items) { item in
                                        MarbleCollaborationRow(item: item)
                                    }
                                }
                            }
                        }
                        .padding(.horizontal, MarbleSurfaceMetrics.pageMargin)
                        .padding(.vertical, MarbleSurfaceMetrics.spacing)
                        .frame(maxWidth: 680)
                        .frame(maxWidth: .infinity, alignment: .top)
                    }
                }
            }
            .background(MarbleTheme.paper)
            .navigationTitle("Marbles working together")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .marbleSheetSurface()
    }

    @Environment(\.dismiss) private var dismiss
}

private struct MarbleCollaborationRow: View {
    @Environment(\.colorScheme) private var colorScheme
    @EnvironmentObject private var store: MarbleStore
    @State private var expanded = false
    let item: MarbleCollaborationItem

    private var parentMarble: MarblePrismMarble? {
        store.prism.marbles.first {
            $0.id == item.fromId || $0.name.caseInsensitiveCompare(item.fromName) == .orderedSame
        }
    }

    private var parentHue: Int {
        parentMarble?.hue ?? MarbleSpeakerStyle.defaultHue
    }

    var body: some View {
        Group {
            if item.summary.isEmpty {
                rowContent
            } else {
                Button {
                    withAnimation(.snappy) { expanded.toggle() }
                } label: {
                    rowContent
                }
                .buttonStyle(.plain)
                .accessibilityHint(expanded ? "Hides the summary" : "Shows the summary")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(MarbleTheme.card, in: MarbleTheme.panel)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var rowContent: some View {
        VStack(alignment: .leading, spacing: 8) {
            if item.kind == .pebbles {
                pebbleTasks
            } else {
                participants
                if !item.instruction.isEmpty {
                    Text(MarbleHandoffLine.preview(item.instruction))
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            HStack(spacing: 8) {
                Text(item.status.rawValue)
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.muted)
                Spacer(minLength: 4)
                if let elapsed = elapsed {
                    Text(elapsed)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(MarbleTheme.muted)
                }
                if !item.summary.isEmpty {
                    Image(systemName: expanded ? "chevron.up" : "chevron.down")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(MarbleTheme.muted)
                        .accessibilityHidden(true)
                }
            }

            if expanded, !item.summary.isEmpty {
                MarbleMarkdownView(text: item.summary, font: .footnote, color: .secondary)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .contentShape(Rectangle())
    }

    private var participants: some View {
        HStack(spacing: 5) {
            avatar(id: item.fromId, name: item.fromName)
            Text(item.fromName)
                .font(.caption.weight(.medium))
                .foregroundStyle(MarbleTheme.ink)
                .lineLimit(1)
            Image(systemName: "arrow.right")
                .font(.caption2.weight(.semibold))
                .foregroundStyle(MarbleTheme.muted)
                .accessibilityHidden(true)
            avatar(id: item.toId, name: item.toName)
            Text(item.toName)
                .font(.caption.weight(.medium))
                .foregroundStyle(MarbleTheme.ink)
                .lineLimit(1)
            Spacer(minLength: 0)
        }
        .accessibilityElement(children: .combine)
    }

    private var pebbleTasks: some View {
        VStack(alignment: .leading, spacing: 6) {
            if item.pebbleTasks.isEmpty {
                pebbleTask("Task details aren't available in this transcript.")
            } else {
                ForEach(Array(item.pebbleTasks.enumerated()), id: \.offset) { _, task in
                    pebbleTask(task)
                }
            }
        }
    }

    private func pebbleTask(_ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Circle()
                .fill(MarbleTheme.marble(
                    hue: parentHue,
                    brightness: colorScheme == .dark ? 0.82 : 0.48
                ))
                .frame(width: 6, height: 6)
                .accessibilityHidden(true)
            Text(text)
                .font(.footnote)
                .foregroundStyle(MarbleTheme.ink)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func avatar(id: String, name: String) -> some View {
        MarbleAvatar(
            agent: MarbleAgent.resolve(id: id, name: name, glyph: parentMarble?.glyph),
            size: .activity,
            surface: .card
        )
        .accessibilityHidden(true)
    }

    private var elapsed: String? {
        guard let started = item.started else { return nil }
        let seconds = max(0, Int((item.ended ?? Date()).timeIntervalSince(started)))
        return seconds < 60 ? "\(seconds)s" : "\(seconds / 60)m"
    }
}
