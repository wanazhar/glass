import SwiftUI

/// Live operations feed & triage inbox:
/// 1) Compact host status strip with quick Pause/Resume & Stop-all controls
/// 2) Needs you (pending approvals & memory suggestions, actionable inline)
/// 3) Working now (active agent runs with felt avatars, live status, and Stop)
/// 4) Recent timeline (unified chronological feed of decisions and finished runs)
struct ActivityView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var confirmStop = false
    var isRootTab = false

    private var runningTasks: [MarbleTask] {
        store.state.tasks
            .filter { $0.isRunning }
            .sorted { $0.at > $1.at }
    }

    private var needsCount: Int {
        store.state.approvals.count + store.memory.suggestions.count
    }

    private var recentTimeline: [ActivityTimelineItem] {
        let decisions = store.control.ledger.suffix(25).map { entry in
            ActivityTimelineItem.decision(entry)
        }
        let settledTasks = store.state.tasks
            .filter { ["completed", "failed", "error", "interrupted", "cancelled"].contains($0.status) && $0.at > 0 }
            .sorted { $0.at > $1.at }
            .prefix(15)
            .map { ActivityTimelineItem.task($0) }
        return (decisions + settledTasks)
            .sorted { $0.timestamp > $1.timestamp }
            .prefix(30)
            .map { $0 }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                statusStrip

                if needsCount > 0 {
                    sectionHeader("Needs you", count: needsCount, accent: MarbleTheme.waiting)
                    VStack(spacing: 8) {
                        ForEach(store.state.approvals) { approval in
                            ApprovalCard(approval: approval) { allow, remember in
                                Task { await store.decide(approval, allow: allow, remember: remember) }
                            }
                        }
                        ForEach(store.memory.suggestions) { suggestion in
                            SuggestionCard(suggestion: suggestion)
                        }
                    }
                } else {
                    HStack(spacing: 8) {
                        Image(systemName: "checkmark.circle.fill")
                            .font(MarbleFont.subheadline)
                            .foregroundStyle(MarbleTheme.ready)
                        Text("Nothing needs your attention")
                            .font(MarbleFont.footnoteMedium)
                            .foregroundStyle(MarbleTheme.muted)
                        Spacer()
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .background(MarbleTheme.card, in: MarbleTheme.panel)
                }

                sectionHeader("Working now", count: runningTasks.count, accent: MarbleTheme.tint)
                if runningTasks.isEmpty {
                    Text("All agents are idle.")
                        .font(MarbleFont.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(MarbleTheme.card, in: MarbleTheme.panel)
                } else {
                    VStack(spacing: 8) {
                        ForEach(runningTasks) { task in
                            runningRow(task)
                        }
                    }
                }

                sectionHeader("Recent", count: recentTimeline.count, accent: MarbleTheme.muted)
                if recentTimeline.isEmpty {
                    Text("No recent runs or decisions yet.")
                        .font(MarbleFont.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(MarbleTheme.card, in: MarbleTheme.panel)
                } else {
                    VStack(spacing: 0) {
                        ForEach(Array(recentTimeline.enumerated()), id: \.element.id) { index, item in
                            timelineRow(item)
                            if index < recentTimeline.count - 1 {
                                Divider()
                                    .overlay(MarbleTheme.line)
                                    .padding(.leading, 44)
                            }
                        }
                    }
                    .background(MarbleTheme.card, in: MarbleTheme.panel)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 8)
            .padding(.bottom, 24)
            .frame(maxWidth: 680, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .marbleSurface()
        .marbleHostNotices()
        .navigationTitle("Activity")
        .navigationBarTitleDisplayMode(isRootTab ? .large : .inline)
        .refreshable { await store.refresh() }
        .alert("Pause the host?", isPresented: $confirmStop) {
            Button("Cancel", role: .cancel) {}
            Button("Stop everything", role: .destructive) {
                Task { await store.stopEverything() }
            }
        } message: {
            Text("This cancels every running turn and pauses the host. New messages wait until you resume.")
        }
    }

    private var statusStrip: some View {
        HStack(spacing: 10) {
            Circle()
                .fill(statusColor)
                .frame(width: 8, height: 8)
            VStack(alignment: .leading, spacing: 1) {
                Text(statusHeadline)
                    .font(MarbleFont.subheadlineSemibold)
                    .foregroundStyle(MarbleTheme.ink)
                Text(statusDetail)
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
            }
            Spacer(minLength: 4)
            if !runningTasks.isEmpty {
                Button {
                    confirmStop = true
                } label: {
                    Text("Stop all")
                        .font(MarbleFont.captionSemibold)
                        .foregroundStyle(MarbleTheme.problem)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .background(MarbleTheme.wash, in: Capsule())
                }
                .buttonStyle(.plain)
                .disabled(store.changingHostPause)
            }
            Button {
                Task { await store.setPaused(!store.control.paused) }
            } label: {
                Label(store.control.paused ? "Resume" : "Pause",
                      systemImage: store.control.paused ? "play.fill" : "pause.fill")
                    .font(MarbleFont.captionSemibold)
                    .foregroundStyle(store.control.paused ? MarbleTheme.onTint : MarbleTheme.ink)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(store.control.paused ? MarbleTheme.tint : MarbleTheme.wash, in: Capsule())
            }
            .buttonStyle(.plain)
            .disabled(store.changingHostPause)
            .accessibilityIdentifier("activity.pauseToggle")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(MarbleTheme.card, in: MarbleTheme.panel)
    }

    private var statusColor: Color {
        if store.control.paused { return MarbleTheme.waiting }
        switch store.connection {
        case .live: return runningTasks.isEmpty ? MarbleTheme.ready : MarbleTheme.waiting
        case .connecting: return MarbleTheme.waiting
        case .idle, .offline: return MarbleTheme.problem
        }
    }

    private var statusHeadline: String {
        if store.control.paused { return "Host paused" }
        if store.connection == .offline { return "Host offline" }
        if runningTasks.isEmpty { return "Host live · Idle" }
        return runningTasks.count == 1 ? "1 agent working" : "\(runningTasks.count) agents working"
    }

    private var statusDetail: String {
        if store.control.paused { return "New messages wait until you resume." }
        if needsCount > 0 { return "\(needsCount) waiting on you" }
        return store.endpoint?.displayHost ?? "Connected"
    }

    private func sectionHeader(_ title: String, count: Int, accent: Color) -> some View {
        HStack(spacing: 6) {
            Text(title)
                .font(MarbleFont.captionSemibold)
                .foregroundStyle(MarbleTheme.muted)
                .textCase(.uppercase)
            if count > 0 {
                Text("\(count)")
                    .font(MarbleFont.caption2)
                    .foregroundStyle(accent)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .background(MarbleTheme.wash, in: Capsule())
            }
            Spacer()
        }
        .padding(.horizontal, 4)
    }

    private func runningRow(_ task: MarbleTask) -> some View {
        let marble = agent(for: task)
        let workingLine = store.workingLines[task.id]
        return HStack(spacing: 10) {
            MarbleAvatar(
                agent: marble.map(store.avatarAgent(for:)) ?? .marble,
                mood: marble.map { store.avatarMood(for: $0) } ?? .thinking,
                size: .list,
                surface: .card,
                isActive: marble.map(store.isPrimaryActiveAgent) ?? (runningTasks.first?.id == task.id)
            )
            .scaleEffect(34.0 / 40.0)
            .frame(width: 34, height: 34)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 5) {
                    Text(marble?.name ?? "Marble")
                        .font(MarbleFont.footnoteSemibold)
                        .foregroundStyle(MarbleTheme.ink)
                    Text("· " + chatTitle(task.conversationId))
                        .font(MarbleFont.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(1)
                }
                Text(workingLine ?? (task.prompt.isEmpty ? "Working…" : task.prompt))
                    .font(MarbleFont.footnote)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(2)
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            Button {
                Task { await store.cancel(task) }
            } label: {
                Text("Stop")
                    .font(MarbleFont.captionSemibold)
                    .foregroundStyle(MarbleTheme.problem)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(MarbleTheme.wash, in: Capsule())
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(MarbleTheme.card, in: MarbleTheme.panel)
        .contentShape(Rectangle())
        .onTapGesture {
            if !task.conversationId.isEmpty {
                navigation.openConversation(task.conversationId)
            }
        }
    }

    @ViewBuilder
    private func timelineRow(_ item: ActivityTimelineItem) -> some View {
        switch item {
        case .decision(let entry):
            NavigationLink {
                DecisionDetailView(entry: entry, chat: entry.conversationId.isEmpty ? nil : chatTitle(entry.conversationId))
            } label: {
                DecisionRow(entry: entry)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
            }
            .buttonStyle(.plain)
        case .task(let task):
            Button {
                if !task.conversationId.isEmpty {
                    navigation.openConversation(task.conversationId)
                }
            } label: {
                taskTimelineRow(task)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
            }
            .buttonStyle(.plain)
        }
    }

    private func taskTimelineRow(_ task: MarbleTask) -> some View {
        let marble = agent(for: task)
        let failed = ["failed", "error", "interrupted"].contains(task.status)
        let cancelled = task.status == "cancelled"
        return HStack(spacing: 10) {
            MarbleAvatar(
                agent: marble.map(store.avatarAgent(for:)) ?? .marble,
                mood: failed ? .offline : .idle,
                size: .list,
                surface: .card,
                isActive: false
            )
            .scaleEffect(26.0 / 40.0)
            .frame(width: 26, height: 26)

            VStack(alignment: .leading, spacing: 2) {
                Text(task.prompt.isEmpty ? chatTitle(task.conversationId) : task.prompt)
                    .font(MarbleFont.subheadlineMedium)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
                HStack(spacing: 5) {
                    Text(marble?.name ?? "Marble")
                    Text("·")
                    Text(failed ? "Failed" : cancelled ? "Stopped" : "Done")
                        .foregroundStyle(failed ? MarbleTheme.problem : cancelled ? MarbleTheme.waiting : MarbleTheme.ready)
                    Text("·")
                    Text(decisionDate(task.at).formatted(.relative(presentation: .named)))
                }
                .font(MarbleFont.caption)
                .foregroundStyle(MarbleTheme.muted)
                .lineLimit(1)
            }
            Spacer(minLength: 4)
            Image(systemName: "chevron.right")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(MarbleTheme.muted.opacity(0.6))
        }
        .contentShape(Rectangle())
    }

    private func agent(for task: MarbleTask) -> MarblePrismMarble? {
        if let marbleId = task.marbleId, let matched = store.prism.marbles.first(where: { $0.id == marbleId }) {
            return matched
        }
        if let conv = store.state.conversation(task.conversationId), let marbleId = conv.marbleId {
            return store.prism.marbles.first(where: { $0.id == marbleId })
        }
        return store.prism.marbles.first(where: \.isDefault)
    }

    private func chatTitle(_ id: String) -> String {
        if id == everyoneConversationId { return "Everyone" }
        return store.state.conversation(id)?.displayTitle ?? id
    }
}

private enum ActivityTimelineItem: Identifiable {
    case decision(MarbleControlEntry)
    case task(MarbleTask)

    var id: String {
        switch self {
        case .decision(let e): "decision-\(e.id)"
        case .task(let t): "task-\(t.id)"
        }
    }

    var timestamp: UInt64 {
        switch self {
        case .decision(let e): e.at
        case .task(let t): t.at
        }
    }
}

/// One recent decision in plain words: what Marble wanted, how it was settled.
private struct DecisionRow: View {
    var entry: MarbleControlEntry

    private var wentAhead: Bool { MarbleDecisionWords.wentAhead(decision: entry.decision) }

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: wentAhead ? "checkmark.circle.fill" : "xmark.circle.fill")
                .font(.system(size: 18))
                .foregroundStyle(wentAhead ? MarbleTheme.ready : MarbleTheme.muted)
                .frame(width: 26, height: 26)
            VStack(alignment: .leading, spacing: 2) {
                Text(MarbleDecisionWords.action(tool: entry.tool))
                    .font(MarbleFont.subheadlineMedium)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
                Text(MarbleDecisionWords.outcome(decision: entry.decision, reason: entry.reason)
                     + " · " + decisionDate(entry.at).formatted(.relative(presentation: .named)))
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Image(systemName: "chevron.right")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(MarbleTheme.muted.opacity(0.6))
        }
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

/// The full record behind a decision row, with the host's own words.
private struct DecisionDetailView: View {
    var entry: MarbleControlEntry
    var chat: String?

    var body: some View {
        Form {
            Section {
                MarbleValueRow("What", value: MarbleDecisionWords.action(tool: entry.tool))
                MarbleValueRow("Outcome", value: MarbleDecisionWords.outcome(decision: entry.decision, reason: entry.reason))
                MarbleValueRow("When", value: decisionDate(entry.at).formatted(date: .abbreviated, time: .shortened))
                if let chat { MarbleValueRow("Chat", value: chat) }
                if !entry.path.isEmpty { MarbleValueRow("Path", value: entry.path) }
            }
            .marbleRowBackground()
            if !entry.reason.isEmpty {
                Section("Host note") {
                    Text(entry.reason)
                        .font(MarbleFont.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                        .textSelection(.enabled)
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Decision")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private func decisionDate(_ raw: UInt64) -> Date {
    let seconds = raw >= 100_000_000_000 ? Double(raw) / 1_000 : Double(raw)
    return Date(timeIntervalSince1970: seconds)
}
