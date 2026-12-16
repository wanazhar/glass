import SwiftUI

/// Run-grouped Activity tab (A13):
/// 1) Pending approvals pinned at the top only when non-empty
/// 2) Filter: All / Approvals / Denied
/// 3) Working now (live agent runs with Stop)
/// 4) Agent runs grouped by day — one row per run, folded tool calls expandable with auto-reveal (A11)
struct ActivityView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var filter: MarbleActivityFilter = .all
    @State private var expandedRunIDs: Set<String> = []
    @State private var confirmStop = false
    @State private var desktopSignInApproval: MarbleApproval?
    var isRootTab = false

    private var runningTasks: [MarbleTask] {
        store.state.tasks
            .filter { $0.isRunning }
            .sorted { $0.at > $1.at }
    }

    private var pendingApprovals: [MarbleApproval] {
        store.state.approvals
    }

    private var displayedRuns: [MarbleActivityRun] {
        let activeIDs = Set(runningTasks.map(\.id))
        if !store.activitySnapshot.runs.isEmpty {
            return store.activitySnapshot.runs.filter { !activeIDs.contains($0.id) }
        }
        return fallbackRuns(filter: filter).filter { !activeIDs.contains($0.id) }
    }

    private var dayGroups: [(key: String, title: String, runs: [MarbleActivityRun])] {
        let cal = Calendar.current
        var buckets: [(key: String, title: String, runs: [MarbleActivityRun])] = []
        var indexByKey: [String: Int] = [:]
        let formatter = DateFormatter()
        formatter.dateFormat = "EEEE, MMM d"

        for run in displayedRuns {
            let date = activityDate(run.startedAt)
            let dayStart = cal.startOfDay(for: date)
            let key = String(Int(dayStart.timeIntervalSince1970))
            let title: String
            if cal.isDateInToday(date) {
                title = "Today"
            } else if cal.isDateInYesterday(date) {
                title = "Yesterday"
            } else {
                title = formatter.string(from: date)
            }
            if let idx = indexByKey[key] {
                buckets[idx].runs.append(run)
            } else {
                indexByKey[key] = buckets.count
                buckets.append((key: key, title: title, runs: [run]))
            }
        }
        return buckets
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: MarbleSurfaceMetrics.spacing) {
                    statusStrip

                    MarbleActivityLivePanel()

                    if !pendingApprovals.isEmpty {
                        sectionHeader("Needs you", count: pendingApprovals.count, accent: MarbleTheme.waiting)
                        VStack(spacing: MarbleSurfaceMetrics.spacing) {
                            ForEach(pendingApprovals) { approval in
                                ApprovalCard(approval: approval) { allow, grantMode, credentials in
                                    let succeeded = await store.decide(
                                        approval, allow: allow, grantMode: grantMode, credentials: credentials
                                    )
                                    .succeeded
                                    let needsDesktopSignIn = MarbleApprovalFlow.flow(for: approval).takesDesktopControl
                                    if succeeded, allow, needsDesktopSignIn {
                                        try? await store.setDesktopControl(.take)
                                        desktopSignInApproval = approval
                                    }
                                    await store.refreshActivity(filter: filter)
                                    return succeeded
                                }
                            }
                        }
                    }

                    Picker("Filter activity", selection: $filter) {
                        ForEach(MarbleActivityFilter.allCases) { option in
                            Text(option.title).tag(option)
                        }
                    }
                    .pickerStyle(.segmented)
                    .accessibilityIdentifier("activity.filter")

                    // Active runs when working
                    if !runningTasks.isEmpty {
                        sectionHeader("Working now", count: runningTasks.count, accent: MarbleTheme.tint)
                        VStack(spacing: 0) {
                            ForEach(Array(runningTasks.enumerated()), id: \.element.id) { index, task in
                                runningRow(task)
                                if index < runningTasks.count - 1 {
                                    MarbleCardDivider(leading: MarbleSurfaceMetrics.rowInset + 38)
                                }
                            }
                        }
                        .marbleCard()
                    }

                    if dayGroups.isEmpty {
                        Text(emptyMessage)
                            .font(MarbleFont.body)
                            .foregroundStyle(MarbleTheme.muted)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .marbleCardRow()
                            .marbleCard()
                    } else {
                        ForEach(dayGroups, id: \.key) { group in
                            sectionHeader(LocalizedStringKey(group.title), count: group.runs.count, accent: MarbleTheme.muted)
                            VStack(spacing: 0) {
                                ForEach(Array(group.runs.enumerated()), id: \.element.id) { index, run in
                                    runRow(run, proxy: proxy)
                                        .id("run-\(run.id)")
                                    if index < group.runs.count - 1 {
                                        MarbleCardDivider(leading: MarbleSurfaceMetrics.rowInset + 40)
                                    }
                                }
                            }
                            .marbleCard()
                        }
                    }

                    if !store.memory.suggestions.isEmpty {
                        sectionHeader("Memory suggestions", count: store.memory.suggestions.count, accent: MarbleTheme.muted)
                        ForEach(store.memory.suggestions) { suggestion in
                            SuggestionCard(suggestion: suggestion)
                        }
                    }
                }
                .padding(.horizontal, MarbleSurfaceMetrics.pageMargin)
                .padding(.top, 8)
                .padding(.bottom, 24)
                .frame(maxWidth: 680, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
            .marbleScrollEdges()
        }
        .marbleSurface()
        .marbleNativeScrollEdge()
        .marbleHostNotices()
        .navigationTitle("Activity")
        .navigationBarTitleDisplayMode(isRootTab ? .large : .inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                NavigationLink {
                    TaskBoardView()
                } label: {
                    Image(systemName: "checklist")
                }
                .accessibilityLabel("Task board")
            }
        }
        .fullScreenCover(item: $desktopSignInApproval) { approval in
            MarbleDesktopLiveView(conversationId: approval.conversationId, signInNote: true)
                .environmentObject(store)
        }
        .task(id: filter) {
            await store.refreshActivity(filter: filter)
        }
        .refreshable {
            await store.refresh()
            await store.refreshActivity(filter: filter)
        }
        .alert("Pause the host?", isPresented: $confirmStop) {
            Button("Cancel", role: .cancel) {}
            Button("Stop everything", role: .destructive) {
                Task { await store.stopEverything() }
            }
        } message: {
            Text("This cancels every running turn and pauses the host. New messages wait until you resume.")
        }
    }

    private var emptyMessage: String {
        switch filter {
        case .all: return "No agent runs yet."
        case .approvals: return "No runs with tool approvals yet."
        case .deniedCancelled: return "No denied or cancelled runs."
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
        .marbleCardRow()
        .marbleCard()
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
        return store.endpoint?.shortHost ?? "Connected"
    }

    private func sectionHeader(_ title: LocalizedStringKey, count: Int, accent: Color) -> some View {
        HStack(spacing: 6) {
            MarbleSectionHeader(title)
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
        .padding(.horizontal, MarbleSurfaceMetrics.rowInset)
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
        .marbleCardRow()
        .contentShape(Rectangle())
        .onTapGesture {
            if !task.conversationId.isEmpty {
                navigation.openConversation(task.conversationId)
            }
        }
    }

    private func runRow(_ run: MarbleActivityRun, proxy: ScrollViewProxy) -> some View {
        let isExpanded = expandedRunIDs.contains(run.id)
        let marble = store.prism.marbles.first(where: { $0.id == run.agentId })
        return VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.2)) {
                    if isExpanded {
                        expandedRunIDs.remove(run.id)
                    } else {
                        expandedRunIDs.insert(run.id)
                    }
                } completion: {
                    if !isExpanded && expandedRunIDs.contains(run.id) {
                        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.22)) {
                            proxy.scrollTo("run-\(run.id)", anchor: .bottom)
                        }
                    }
                }
            } label: {
                HStack(alignment: .center, spacing: 10) {
                    MarbleAvatar(
                        agent: marble.map(store.avatarAgent(for:)) ?? .marble,
                        mood: run.isDeniedOrCancelled ? .offline : .idle,
                        size: .list,
                        surface: .card,
                        isActive: false
                    )
                    .scaleEffect(30.0 / 40.0)
                    .frame(width: 30, height: 30)

                    VStack(alignment: .leading, spacing: 2) {
                        Text(run.prompt.isEmpty ? chatTitle(run.conversationId) : run.prompt)
                            .font(MarbleFont.subheadlineMedium)
                            .foregroundStyle(MarbleTheme.ink)
                            .lineLimit(1)
                        HStack(spacing: 5) {
                            Text(run.agentName.isEmpty ? (marble?.name ?? "Marble") : run.agentName)
                            if run.toolCount > 0 {
                                Text("·")
                                Text(run.toolCount == 1 ? "1 tool" : "\(run.toolCount) tools")
                            }
                            if run.isDeniedOrCancelled {
                                Text("·")
                                Text(runStatusLabel(run))
                                    .foregroundStyle(run.deniedCount > 0 ? MarbleTheme.problem : MarbleTheme.waiting)
                            }
                            Text("·")
                            Text(activityDate(run.startedAt).formatted(.relative(presentation: .named)))
                        }
                        .font(MarbleFont.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(1)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)

                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(MarbleTheme.muted.opacity(0.65))
                        .rotationEffect(.degrees(isExpanded ? 90 : 0))
                }
                .marbleCardRow()
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if isExpanded {
                VStack(alignment: .leading, spacing: 8) {
                    if run.tools.isEmpty {
                        Text("No tool calls recorded for this run.")
                            .font(MarbleFont.caption)
                            .foregroundStyle(MarbleTheme.muted)
                    } else {
                        ForEach(run.tools) { call in
                            HStack(spacing: 8) {
                                Image(systemName: toolIcon(call.decision))
                                    .font(.caption)
                                    .foregroundStyle(toolColor(call.decision))
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(MarbleDecisionWords.action(tool: call.tool))
                                        .font(MarbleFont.captionMedium)
                                        .foregroundStyle(MarbleTheme.ink)
                                        .lineLimit(1)
                                    if !call.path.isEmpty {
                                        Text(call.path)
                                            .font(MarbleFont.caption)
                                            .foregroundStyle(MarbleTheme.muted)
                                            .lineLimit(1)
                                    }
                                }
                                Spacer(minLength: 4)
                                Text(call.decision.capitalized)
                                    .font(MarbleFont.caption)
                                    .foregroundStyle(toolColor(call.decision))
                            }
                        }
                    }

                    if !run.conversationId.isEmpty {
                        Button {
                            navigation.openConversation(run.conversationId)
                        } label: {
                            Label("Open chat", systemImage: "arrow.up.right.square")
                                .font(MarbleFont.captionSemibold)
                                .foregroundStyle(MarbleTheme.tint)
                        }
                        .buttonStyle(.plain)
                        .padding(.top, 2)
                    }
                }
                .padding(.leading, MarbleSurfaceMetrics.rowInset + 40)
                .padding(.trailing, MarbleSurfaceMetrics.rowInset)
                .padding(.bottom, 12)
            }
        }
    }

    private func runStatusLabel(_ run: MarbleActivityRun) -> String {
        if run.deniedCount > 0 { return run.deniedCount == 1 ? "1 denied" : "\(run.deniedCount) denied" }
        switch run.status.lowercased() {
        case "cancelled": return "Cancelled"
        case "interrupted": return "Interrupted"
        case "failed", "error": return "Failed"
        default: return run.status.capitalized
        }
    }

    private func toolIcon(_ decision: String) -> String {
        switch decision.lowercased() {
        case "denied", "blocked", "error", "failed": return "xmark.circle.fill"
        default: return "checkmark.circle.fill"
        }
    }

    private func toolColor(_ decision: String) -> Color {
        switch decision.lowercased() {
        case "denied", "blocked", "error", "failed": return MarbleTheme.problem
        default: return MarbleTheme.ready
        }
    }

    private func fallbackRuns(filter: MarbleActivityFilter) -> [MarbleActivityRun] {
        var ledgerByTask: [String: [MarbleControlEntry]] = [:]
        for entry in store.control.ledger {
            ledgerByTask[entry.taskId, default: []].append(entry)
        }
        let runs: [MarbleActivityRun] = store.state.tasks
            .filter { $0.at > 0 }
            .sorted { $0.at > $1.at }
            .map { task in
                let marble = agent(for: task)
                let entries = ledgerByTask[task.id] ?? []
                let tools = entries.map {
                    MarbleActivityToolCall(tool: $0.tool, path: $0.path, decision: $0.decision, reason: $0.reason, at: $0.at)
                }
                let denied = tools.filter { ["denied", "blocked"].contains($0.decision.lowercased()) }.count
                let approved = tools.filter { ["allowed", "approved", "granted"].contains($0.decision.lowercased()) }.count
                return MarbleActivityRun(
                    id: task.id,
                    conversationId: task.conversationId,
                    threadId: nil,
                    agentId: marble?.id ?? "marble",
                    agentName: marble?.name ?? "Marble",
                    prompt: task.prompt,
                    status: task.status,
                    startedAt: task.at,
                    toolCount: tools.count,
                    deniedCount: denied,
                    approvedCount: approved,
                    tools: tools
                )
            }
        switch filter {
        case .all: return runs
        case .approvals: return runs.filter { $0.approvedCount > 0 || $0.deniedCount > 0 }
        case .deniedCancelled: return runs.filter(\.isDeniedOrCancelled)
        }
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

private func activityDate(_ raw: UInt64) -> Date {
    let seconds = raw >= 100_000_000_000 ? Double(raw) / 1_000 : Double(raw)
    return Date(timeIntervalSince1970: seconds)
}
