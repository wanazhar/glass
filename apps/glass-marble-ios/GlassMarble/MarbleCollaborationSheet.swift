import SwiftUI
import UIKit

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

struct MarbleSoloActivityInlineRow: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let summary: MarbleDesktopActivitySummary
    let name: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                MarbleAvatar(
                    agent: MarbleAgent(agentName: name) ?? .marble,
                    mood: summary.isRunning ? .thinking : .idle,
                    size: .activity,
                    surface: .page,
                    isActive: summary.isRunning && !reduceMotion
                )
                .accessibilityHidden(true)
                Image(systemName: summary.kind == .browser ? "globe" : "macwindow")
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .accessibilityHidden(true)
                Text(summary.statusLine(name: name))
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
        .accessibilityLabel(summary.statusLine(name: name))
        .accessibilityHint("Shows recent computer and web activity")
    }
}

struct MarbleCollaborationSheet: View {
    @EnvironmentObject private var store: MarbleStore
    let entries: [MarbleEntry]
    let liveTools: [MarbleToolActivity]
    let tasks: [MarbleTask]
    var selectedItemID: String? = nil
    var conversationId: String? = nil
    var desktopActivities: [MarbleDesktopActivity] = []
    var desktopControl: MarbleDesktopStatus? = nil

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

    private var hasDesktopContent: Bool {
        !desktopActivities.isEmpty
            || desktopControl?.visibleHolder != nil
            || desktopControl?.visibleQueue.isEmpty == false
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    if let holder = desktopControl?.visibleHolder {
                        Text(holder.kind == "user" ? "You’re using the computer" : "\(holder.name ?? "Lead") is using the computer")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(MarbleTheme.muted)
                    }
                    if let desktopControl {
                        ForEach(desktopControl.visibleQueue) { queued in
                            HStack(spacing: 8) {
                                Image(systemName: "clock")
                                Text(MarbleNeedsYouPresentation.queueLine(name: queued.name))
                            }
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.muted)
                        }
                    }
                    if items.isEmpty && !hasDesktopContent {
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
                                let taskIDs = Set(item.participants.flatMap(\.taskIDs)).union([item.taskID])
                                let activities = desktopActivities.filter { taskIDs.contains($0.taskID) }
                                if !activities.isEmpty,
                                   item.participants.contains(where: { $0.id == "lead" }) {
                                    Text(MarbleNeedsYouPresentation.handoffLine(
                                        from: item.fromName, instruction: item.instruction
                                    ))
                                    .font(.footnote)
                                    .foregroundStyle(MarbleTheme.muted)
                                }
                                ForEach(timelineLines(steps: item.steps, activities: activities)) { line in
                                    switch line {
                                    case .step(let step):
                                        MarbleCollaborationTranscriptLine(step: step)
                                    case .desktop(let activity):
                                        MarbleDesktopActivityLine(activity: activity)
                                    }
                                }
                            }
                        }
                        let includedActivityIDs = Set(items.flatMap { item in
                            let taskIDs = Set(item.participants.flatMap(\.taskIDs)).union([item.taskID])
                            return desktopActivities.filter { taskIDs.contains($0.taskID) }.map(\.id)
                        })
                        let remainingActivities = desktopActivities.filter { !includedActivityIDs.contains($0.id) }
                        if !remainingActivities.isEmpty {
                            Text("Computer activity")
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(MarbleTheme.tint)
                            ForEach(remainingActivities.sorted { $0.sequence < $1.sequence }) { activity in
                                MarbleDesktopActivityLine(activity: activity)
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
            .navigationTitle(selectedItem?.sheetTitle
                ?? (items.isEmpty && !desktopActivities.isEmpty ? "Computer and web activity" : "Marbles working together"))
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

    private func timelineLines(
        steps: [MarbleCollaborationStep],
        activities: [MarbleDesktopActivity]
    ) -> [MarbleCollaborationTimelineLine] {
        (steps.map(MarbleCollaborationTimelineLine.step)
            + activities.map(MarbleCollaborationTimelineLine.desktop))
            .sorted { $0.at < $1.at }
    }
}

private enum MarbleCollaborationTimelineLine: Identifiable {
    case step(MarbleCollaborationStep)
    case desktop(MarbleDesktopActivity)

    var id: String {
        switch self {
        case .step(let value): "step:\(value.id)"
        case .desktop(let value): "desktop:\(value.id)"
        }
    }

    var at: Date {
        switch self {
        case .step(let value): value.at ?? .distantPast
        case .desktop(let value): value.at
        }
    }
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

private struct MarbleDesktopActivityLine: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var thumbnail: UIImage?

    let activity: MarbleDesktopActivity

    private var speaker: String {
        store.prism.marbles.first { $0.id == activity.marble }?.name
            ?? (activity.marble == "lead" ? "Lead" : activity.marble.capitalized)
    }

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            icon
                .frame(width: 24, height: 24)
            .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                HStack {
                    Text(speaker)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(MarbleTheme.muted)
                    Spacer(minLength: 4)
                    Text(activity.at.formatted(date: .omitted, time: .shortened))
                        .font(.caption2)
                        .foregroundStyle(MarbleTheme.muted)
                }
                Text(activity.summary)
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.ink)
                    .fixedSize(horizontal: false, vertical: true)
                if activity.kind == .browser, let origin = activity.origin, !origin.isEmpty {
                    Text(origin)
                        .font(.caption2)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(1)
                }
                if let thumbnail {
                    Image(uiImage: thumbnail)
                        .resizable()
                        .scaledToFill()
                        .frame(width: 220, height: 110)
                        .clipShape(RoundedRectangle(cornerRadius: 8))
                        .transition(reduceMotion ? .identity : .opacity)
                        .accessibilityLabel("Computer activity thumbnail")
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MarbleTheme.card, in: MarbleTheme.panel)
        }
        .accessibilityElement(children: .combine)
        .task(id: activity.thumbnailAttachmentID) {
            guard let id = activity.thumbnailAttachmentID else { return }
            let attachment = MarbleAttachment(
                id: id, scopeId: activity.conversationID, name: "screen.jpg",
                mediaType: "image/jpeg", sizeBytes: 0, isImage: true
            )
            thumbnail = try? await store.loadAttachmentImage(attachment)
        }
    }

    @ViewBuilder
    private var icon: some View {
        Image(systemName: activity.kind == .desktop ? "macwindow" : "globe")
            .font(.footnote)
            .foregroundStyle(MarbleTheme.muted)
    }
}
