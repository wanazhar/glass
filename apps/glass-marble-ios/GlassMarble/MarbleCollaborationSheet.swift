import SwiftUI

struct MarbleCollaborationInlineRow: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let item: MarbleCollaborationItem
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                HStack(spacing: -8) {
                    avatar(name: item.fromName, lead: true)
                    avatar(name: item.participants.first?.name ?? item.fromName, lead: false)
                }
                .accessibilityHidden(true)
                Text(item.statusLine())
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Image(systemName: "chevron.right")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(MarbleTheme.muted)
                    .accessibilityHidden(true)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(item.statusLine())
        .accessibilityHint("Shows the collaboration transcript")
        .accessibilityIdentifier("transcript.collaborationStatus")
    }

    private func avatar(name: String, lead: Bool) -> some View {
        MarbleAvatar(
            agent: MarbleAgent(agentName: name) ?? .marble,
            mood: item.isRunning ? (lead ? .thinking : .talking) : .idle,
            size: .activity,
            surface: .page,
            isActive: item.isRunning && !reduceMotion
        )
        .overlay(Circle().stroke(MarbleTheme.paper, lineWidth: 1.5))
    }
}

struct MarbleCollaborationSheet: View {
    @EnvironmentObject private var store: MarbleStore
    let entries: [MarbleEntry]
    let liveTools: [MarbleToolActivity]
    let tasks: [MarbleTask]
    var selectedItemID: String? = nil

    private var seeds: [MarbleCollaborationItem] {
        MarbleCollaboration.items(entries: entries, liveTools: liveTools, tasks: tasks)
    }

    private var threadIDs: Set<String> {
        Set(seeds.flatMap(\.participants).compactMap(\.threadId))
    }

    private var taskIDs: Set<String> {
        Set(seeds.flatMap(\.participants).flatMap(\.taskIDs))
    }

    private var conversationIDs: Set<String> {
        Set(tasks.filter { taskIDs.contains($0.id) }.map(\.conversationId))
    }

    private var items: [MarbleCollaborationItem] {
        MarbleCollaboration.items(
            entries: entries,
            liveTools: liveTools,
            tasks: tasks,
            workerEntries: store.collaborationEntries(threadIDs: threadIDs, conversationIDs: conversationIDs),
            workerLiveTools: store.collaborationWorkerTools(taskIDs: taskIDs, threadIDs: threadIDs)
        )
    }

    private var selectedItem: MarbleCollaborationItem? {
        items.first { $0.id == selectedItemID } ?? (items.count == 1 ? items.first : nil)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    if items.isEmpty {
                        ContentUnavailableView(
                            "No Marbles are working together in this chat.",
                            systemImage: "person.2"
                        )
                        .padding(.top, 28)
                    } else {
                        ForEach(items) { item in
                            VStack(alignment: .leading, spacing: 10) {
                                if selectedItem == nil {
                                    Text(item.sheetTitle)
                                        .font(.subheadline.weight(.semibold))
                                        .foregroundStyle(MarbleTheme.tint)
                                        .padding(.top, 2)
                                }
                                ForEach(item.steps) { step in
                                    MarbleCollaborationTranscriptLine(step: step)
                                }
                            }
                        }
                    }
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 14)
                .frame(maxWidth: 760, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
            .background(MarbleTheme.paper)
            .navigationTitle(selectedItem?.sheetTitle ?? "Marbles working together")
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
        .task(id: threadIDs.sorted() + conversationIDs.sorted()) {
            await store.loadCollaborationHistory(threadIDs: threadIDs, conversationIDs: conversationIDs)
        }
    }

    @Environment(\.dismiss) private var dismiss
}

private struct MarbleCollaborationTranscriptLine: View {
    let step: MarbleCollaborationStep

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            MarbleAvatar(
                agent: MarbleAgent(agentName: step.speaker) ?? .marble,
                mood: .idle,
                size: .activity,
                surface: .page,
                isActive: false
            )
            .frame(width: 22, height: 22)
            VStack(alignment: .leading, spacing: 4) {
                Text(step.title)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(MarbleTheme.muted)
                if !step.text.isEmpty {
                    Text(step.text)
                        .font(step.kind == .step ? .footnote : .subheadline)
                        .foregroundStyle(MarbleTheme.ink)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MarbleTheme.card, in: MarbleTheme.panel)
        }
        .accessibilityElement(children: .combine)
    }
}
