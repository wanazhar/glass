import AVKit
import PhotosUI
import Charts
import QuickLook
import SwiftUI
import UIKit
import UniformTypeIdentifiers

struct TranscriptView: View {
    private struct SignInApprovalResolution {
        var approval: MarbleApproval
        var approved: Bool
        var decidedAt: Date
        var formattedTime: String
    }

    private struct ApprovalResponse {
        var line: String?
        var signIn: SignInApprovalResolution?
    }

    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    var conversationId: String?
    var threadId: String? = nil
    @State private var showsCollaboration = false
    @State private var showsDesktop = false
    @State private var desktopSignInNote = false
    @State private var selectedCollaborationID: String?
    @State private var answeredQuestion: String?
    @State private var answeredQuestionTicket: String?
    @State private var approvalResponses: [String: ApprovalResponse] = [:]

    private var needsYouScrollTarget: String? {
        guard let target = navigation.state.pendingNeedsYou,
              target.conversationId == conversationId,
              (store.state.approvals.contains(where: { $0.id == target.approvalId })
                || store.humanInput?.ticket == target.approvalId) else { return nil }
        return "approval-\(target.approvalId)"
    }

    var body: some View {
        let target = MarbleSendTarget.conversation(conversationId)
        let durable = store.transcript(for: conversationId)
        let presentation = store.outgoingPresentation(durable, to: target, conversationId: conversationId)
        let allEntries = store.withLiveToolRows(presentation.entries, conversationId: conversationId)
        let liveTools = store.collaborationTools(for: conversationId)
        let collaborationSeeds = MarbleCollaboration.items(
            entries: allEntries, liveTools: liveTools, tasks: store.state.tasks
        )
        let collaborationThreadIDs = Set(collaborationSeeds.flatMap(\.participants).compactMap(\.threadId))
        let collaborationTaskIDs = Set(collaborationSeeds.flatMap(\.participants).flatMap(\.taskIDs))
        let collaborationConversationIDs = Set(store.state.tasks
            .filter { collaborationTaskIDs.contains($0.id) }.map(\.conversationId))
        let collaborationItems = MarbleCollaboration.items(
            entries: allEntries,
            liveTools: liveTools,
            tasks: store.state.tasks,
            workerEntries: store.collaborationEntries(
                threadIDs: collaborationThreadIDs, conversationIDs: collaborationConversationIDs
            ),
            workerLiveTools: store.collaborationWorkerTools(
                taskIDs: collaborationTaskIDs, threadIDs: collaborationThreadIDs
            )
        )
        let desktopActivities = store.desktopActivities(for: conversationId)
        let collaborationActivityTaskIDs = Set(collaborationItems.flatMap {
            $0.participants.flatMap(\.taskIDs) + [$0.taskID]
        })
        let soloDesktopActivities = MarbleDesktopActivitySummary.groups(
            activities: desktopActivities,
            tasks: store.state.tasks,
            excludingTaskIDs: collaborationActivityTaskIDs
        )
        let anchors = Set(collaborationItems.map(\.anchorEntryID))
        let covered = Set(collaborationItems.flatMap(\.replacedEntryIDs)).subtracting(anchors)
        let entries = allEntries.filter { !covered.contains($0.id) }
                    let collaborationStatus: String? = nil
        let followUps = store.followUpPresentation(entries, conversationId: conversationId)
        ScrollView {
                LazyVStack(alignment: .leading, spacing: MarbleTranscriptSpacing.progress) {
                    if entries.isEmpty && (!store.loaded || store.transcriptHistoryLoading(conversationId)) {
                        placeholderRows
                    } else if (store.connection == .offline || store.historyErrors.contains(conversationId ?? ""))
                        && entries.isEmpty
                        && store.liveText.isEmpty
                        && store.liveReasoning.isEmpty
                        && store.liveTools.isEmpty {
                        // Load failed: say so and offer a retry, never a silent
                        // empty conversation that looks settled.
                        MarbleEmptyState(title: Text("Could not reach the host"),
                                         description: store.errorMessage.map { Text($0) },
                                         systemImage: "network.slash") {
                            MarbleInlineButton(title: "Retry", prominent: true) { Task { await store.refresh() } }
                        }
                    } else if entries.isEmpty
                        && store.liveText.isEmpty
                        && store.liveReasoning.isEmpty
                        && store.liveTools.isEmpty {
                        MarbleEmptyState(
                            "No messages yet",
                            description: Text("Say hello, ask a question, or share what’s on your mind."),
                            systemImage: "text.bubble"
                        )
                    }
                    let transcript = MarbleReasoningAssociation(followUps.entries)
                    ForEach(transcript.standalone, id: \.rowID) { entry in
                        let collaborationItem = collaborationItems.first { $0.anchorEntryID == entry.id }
                        MarbleEntryView(entry: entry, reasoning: transcript.attached[entry.id],
                                        reasoningDuration: store.reasoningDuration(for: entry.taskId)
                                            ?? transcript.durations[entry.id],
                                        toolRows: transcript.tools[entry.id] ?? [], timestamp: transcript.timestamps[entry.id],
                                        queued: followUps.queuedRowIDs.contains(entry.rowID),
                                        collaborationStatus: collaborationItem == nil ? collaborationStatus : nil,
                                        collaborationItem: collaborationItem,
                                        onCollaborationStatus: {
                                            selectedCollaborationID = collaborationItem?.id
                                            showsCollaboration = true
                                        })
                            .padding(.bottom, MarbleTranscriptSpacing.after(entry))
                    }
                    let workingAgent = store.activeAgentName(
                        conversationId: conversationId,
                        taskId: store.activeTaskId,
                        responders: presentation.responders
                    )
                    if !store.liveReasoning.isEmpty && !entries.contains(where: {
                        $0.taskId == store.activeTaskId && ["reasoning", "assistant"].contains($0.kind)
                    }) {
                        MarbleEntryView(entry: .preview(
                            kind: "reasoning",
                            text: store.liveReasoning,
                            conversationId: conversationId ?? "live",
                            taskId: store.activeTaskId ?? "",
                            speakerName: workingAgent
                        ), reasoningDuration: store.reasoningDuration(for: store.activeTaskId ?? ""))
                    }
                    let working = store.isWorking && !entries.contains {
                        $0.kind == "assistant" && $0.taskId == store.activeTaskId
                    }
                    let hasReservedReply = entries.contains { $0.kind == "pending" }
                    if !hasReservedReply && !store.isHeldByPause(in: conversationId) && store.liveText.isEmpty
                        && !collaborationItems.contains(where: \.isRunning)
                        && (!presentation.responders.isEmpty || working
                        || store.isAwaitingReply(in: conversationId, entries: entries)) {
                        MarbleThinkingBubble(
                            name: workingAgent,
                            status: collaborationStatus ?? store.activeTaskId.flatMap { store.workingLines[$0] },
                            collaborationStatus: collaborationStatus,
                            onCollaborationStatus: { showsCollaboration = true }
                        )
                    }
                    if !store.liveText.isEmpty && store.activeTaskId == nil {
                        MarbleEntryView(entry: .preview(
                            kind: "assistant",
                            text: store.liveText,
                            conversationId: conversationId ?? "live",
                            taskId: store.activeTaskId ?? "",
                            speakerName: workingAgent
                        ))
                    }
                    MarbleTurnTail(task: store.latestTurn(in: conversationId), entries: entries)
                    ForEach(soloDesktopActivities) { activity in
                        let name = store.prism.marbles.first { $0.id == activity.marbleID }?.name
                            ?? (activity.marbleID == "lead" ? "Lead" : activity.marbleID.capitalized)
                        MarbleSoloActivityInlineRow(summary: activity, name: name) {
                            selectedCollaborationID = nil
                            showsCollaboration = true
                        }
                    }
                    if let desktop = store.desktopControl(for: conversationId),
                       desktop.available, desktop.visibleHolder != nil {
                        MarbleDesktopControlRow(status: desktop) {
                            showsDesktop = true
                        }
                    }
                    ForEach(followUps.unmatched) { item in
                        MarbleQueuedFollowUpRow(item: item)
                    }
                    ForEach(store.memory.suggestions) { SuggestionCard(suggestion: $0) }
                    ForEach(store.state.approvals.filter {
                        ($0.conversationId == nil || $0.conversationId == conversationId)
                            && approvalResponses[$0.id] == nil
                    }) { approval in
                        ApprovalCard(approval: approval) { allow, grantMode, credentials in
                            let decision = await store.decide(
                                approval, allow: allow, grantMode: grantMode, credentials: credentials
                            )
                            let succeeded = decision.succeeded
                            if succeeded {
                                let flow = MarbleApprovalFlow.flow(for: approval)
                                let needsDesktopSignIn = flow.takesDesktopControl
                                if allow, needsDesktopSignIn {
                                    try? await store.setDesktopControl(.take)
                                    desktopSignInNote = true
                                    showsDesktop = true
                                }
                                let decidedAt = Date.now
                                let formattedTime = decidedAt.formatted(date: .omitted, time: .shortened)
                                let response: ApprovalResponse
                                switch flow {
                                case .needsYou(let category):
                                    let line = MarbleNeedsYouPresentation.resolvedLine(
                                        category: category,
                                        detail: approval.detail ?? MarbleNeedsYouPresentation.liveActivityReason(
                                            category: category, detail: nil, origin: approval.signIn?.origin
                                        ),
                                        approved: allow,
                                        time: formattedTime,
                                        origin: approval.signIn?.origin
                                    )
                                    response = ApprovalResponse(line: line, signIn: nil)
                                case .browserSignIn, .desktopSignIn:
                                    response = ApprovalResponse(
                                        line: nil,
                                        signIn: SignInApprovalResolution(
                                            approval: approval,
                                            approved: allow,
                                            decidedAt: decidedAt,
                                            formattedTime: formattedTime
                                        )
                                    )
                                case .browserApproval, .ordinary:
                                    let outcome: String
                                    if !allow {
                                        outcome = "Denied"
                                    } else {
                                        switch grantMode {
                                        case .always: outcome = decision.grantCreated ? "Always allowed" : "Allowed"
                                        case .session: outcome = decision.grantCreated ? "Allowed for this session" : "Allowed"
                                        case .once: outcome = "Allowed"
                                        }
                                    }
                                    let action = MarbleDecisionWords.approvalSummary(approval).action
                                    response = ApprovalResponse(
                                        line: "\(outcome) · \(action)",
                                        signIn: nil
                                    )
                                }
                                withAnimation(reduceMotion ? nil : .spring(response: 0.36, dampingFraction: 0.84)) {
                                    approvalResponses[approval.id] = response
                                }
                            }
                            return succeeded
                        }
                        .id("approval-\(approval.id)")
                    }
                    ForEach(approvalResponses.keys.sorted(), id: \.self) { id in
                        if let response = approvalResponses[id] {
                            let failed = response.signIn.map {
                                $0.approved && MarbleNeedsYouPresentation.signInFailed(
                                    approval: $0.approval,
                                    decidedAt: $0.decidedAt,
                                    entries: allEntries
                                )
                            } ?? false
                            let line = response.signIn.map {
                                MarbleNeedsYouPresentation.resolvedLine(
                                    category: .signIn,
                                    detail: $0.approval.detail ?? MarbleNeedsYouPresentation.liveActivityReason(
                                        category: .signIn, detail: nil, origin: $0.approval.signIn?.origin
                                    ),
                                    approved: $0.approved,
                                    time: $0.formattedTime,
                                    origin: $0.approval.signIn?.origin,
                                    failed: failed
                                )
                            } ?? response.line ?? ""
                            let denied = response.line?.hasPrefix("Denied") ?? false
                            MarbleProgressRow {
                                Image(systemName: failed || denied
                                      ? "xmark.circle.fill" : "checkmark.circle.fill")
                                    .foregroundStyle(failed || denied ? MarbleTheme.muted : MarbleTheme.tint)
                            } content: {
                                Text(line).lineLimit(1)
                            }
                            .accessibilityIdentifier("chat.approval.resolved")
                        }
                    }
                    if let request = store.humanInput, request.isQuestion,
                       request.conversationId == conversationId, request.threadId == threadId {
                        MarbleHumanQuestionCard(request: request) { response in
                            withAnimation(reduceMotion ? nil : .spring(response: 0.36, dampingFraction: 0.84)) {
                                answeredQuestion = response
                                answeredQuestionTicket = request.ticket
                            }
                        }
                        .id("approval-\(request.ticket)")
                    } else if let answeredQuestion {
                        MarbleProgressRow {
                            Image(systemName: "checkmark.circle.fill")
                                .foregroundStyle(MarbleTheme.tint)
                        } content: {
                            Text("You replied · \(answeredQuestion)")
                                .lineLimit(1)
                        }
                        .accessibilityIdentifier("chat.question.answered")
                    }
                    MarbleTranscriptEnd(rowSpacing: MarbleTranscriptSpacing.progress, bottomPadding: 14)
                }
                .marbleHistoryScrollTargets()
                .padding(.horizontal, 16)
                .padding(.top, 14)
                // Cap the measure on iPad and Mac so a reply never becomes a
                // single 1,000-character line.
                .frame(maxWidth: 820, alignment: .leading)
                .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .sheet(isPresented: $showsCollaboration) {
            MarbleCollaborationSheet(entries: allEntries, liveTools: liveTools,
                                     tasks: store.state.tasks, selectedItemID: selectedCollaborationID,
                                     conversationId: conversationId,
                                     desktopActivities: desktopActivities,
                                     desktopControl: store.desktopControl(for: conversationId))
        }
        .fullScreenCover(isPresented: $showsDesktop, onDismiss: { desktopSignInNote = false }) {
            MarbleDesktopLiveView(conversationId: conversationId, signInNote: desktopSignInNote)
                .environmentObject(store)
        }
        .task(id: conversationId) {
            await store.refreshDesktopStatus(for: conversationId)
        }
        .task(id: collaborationThreadIDs.sorted() + collaborationConversationIDs.sorted()) {
            await store.loadCollaborationHistory(
                threadIDs: collaborationThreadIDs, conversationIDs: collaborationConversationIDs
            )
        }
        .marbleInAppBrowser()
        .onChange(of: store.humanInput?.ticket) { _, ticket in
            if let ticket, ticket != answeredQuestionTicket { answeredQuestion = nil }
        }
        .onChange(of: conversationId) { _, _ in approvalResponses.removeAll() }
        .marbleFollowsLatest(
            hasMessages: !entries.isEmpty,
            outgoing: store.lastOutgoing(to: target),
            scrollTargetID: needsYouScrollTarget,
            onScrollTarget: { navigation.clearPendingNeedsYou() }
        ) { beforePrepend in
            if let conversationId { await store.loadOlderHistory(conversationId, beforePrepend: beforePrepend) }
        }
    }

    /// Shaped rows keep the first load from looking like an empty
    /// conversation; system redaction does the shimmer-free placeholder.
    private var placeholderRows: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Placeholder user message")
                .frame(maxWidth: .infinity, alignment: .trailing)
            Text("A placeholder assistant reply that runs a little longer.")
            Text("Another placeholder")
        }
        .font(.body)
        .redacted(reason: .placeholder)
        .accessibilityHidden(true)
    }

}

enum MarbleTranscriptSpacing {
    static let progress: CGFloat = 6

    static func after(_ entry: MarbleEntry) -> CGFloat {
        switch entry.kind {
        case "system", "reasoning", "tool", "pending": 0
        case "user": entry.routing?.names.isEmpty == false ? 0 : 8
        default: 8
        }
    }
}

struct MarbleProgressRow<Icon: View, Content: View>: View {
    @ViewBuilder var icon: Icon
    @ViewBuilder var content: Content

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            icon.frame(width: 18).accessibilityHidden(true)
            content
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct MarbleHistoryUnavailable: View {
    let retry: () async -> Void

    var body: some View {
        MarbleEmptyState(title: Text("Couldn’t load messages"), systemImage: "network.slash") {
            MarbleInlineButton(title: "Retry") { Task { await retry() } }
        }
    }
}

/// Right-aligned follow-up message queued behind an active turn.
struct MarbleQueuedFollowUpRow: View {
    let item: MarbleQueuedFollowUp

    var body: some View {
        VStack(alignment: .trailing, spacing: 4) {
            Text(item.text)
                .font(.body)
                .foregroundStyle(.white)
                .padding(.horizontal, 14)
                .padding(.vertical, 9)
                .background(
                    MarbleTheme.tint.opacity(0.75),
                    in: RoundedRectangle(cornerRadius: 18, style: .continuous)
                )
            HStack(spacing: 4) {
                Image(systemName: "clock")
                Text("Queued")
            }
            .font(.caption)
            .foregroundStyle(MarbleTheme.muted)
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.vertical, 2)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("transcript.queuedFollowUp")
    }
}

/// One transcript entry. The person's own messages sit in a blue bubble on
/// the right; replies read as full-width Markdown under a clear speaker line
/// with the marble's avatar and name in its colour.
struct MarbleEntryView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.marbleMeasuresHistory) private var measuresHistory
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var creatingThread = false
    @State private var threadError = false
    @State private var showsMessageActions = false
    var entry: MarbleEntry
    /// Who said it, when the row is on a shared timeline. Nil on one-to-one
    /// chats, which need no label.
    var speaker: MarbleSpeakerStyle? = nil
    var replyHue: Int = MarbleSpeakerStyle.defaultHue
    var reasoning: String? = nil
    var reasoningDuration: TimeInterval? = nil
    var toolRows: [MarbleEntry] = []
    var timestamp: String? = nil
    var queued = false
    var collaborationStatus: String? = nil
    var collaborationItem: MarbleCollaborationItem? = nil
    var onCollaborationStatus: (() -> Void)? = nil
    var allowsThreads = true
    var usesThreadActionsDialog = false
    var chooseMemory: ((MarbleMemoryConsent) -> Void)? = nil

    /// Rewind and fork from one message; Core keeps the context.
    @ViewBuilder private var historyActions: some View {
        if let id = entry.serverID, entry.kind == "user" || entry.kind == "assistant",
           store.state.conversation(entry.conversationId) != nil {
            Button("Rewind to here", systemImage: "arrow.uturn.backward") {
                Task { await store.rewind(conversationId: entry.conversationId, to: id) }
            }
            Button("Fork from here", systemImage: "arrow.triangle.branch") {
                Task {
                    if let created = await store.fork(conversationId: entry.conversationId, from: id) {
                        navigation.openConversation(created)
                    }
                }
            }
        }
    }

    private var isUser: Bool { entry.kind == "user" }
    private var exactTime: String {
        guard let date = MarbleMessageTime.date(entry.at) else { return "" }
        return date.formatted(date: .abbreviated, time: .standard)
    }
    private var task: MarbleTask? {
        guard !entry.taskId.isEmpty else { return nil }
        return store.state.tasks.first { $0.id == entry.taskId }
    }

    private var resolvedAuthor: String {
        if let name = speaker?.name, !name.isEmpty { return name }
        if !entry.speakerName.isEmpty { return entry.speakerName }
        if !entry.speaker.isEmpty,
           let marble = store.prism.marbles.first(where: { $0.id == entry.speaker }) {
            return marble.name
        }
        if let byTask = store.agentName(for: entry.taskId) { return byTask }
        if let byConversation = store.agentName(forConversation: entry.conversationId) { return byConversation }
        return "Marble"
    }

    var body: some View {
        let failure = MarbleTurnFailure.representsFailure(entry, status: task?.status)
        VStack(alignment: .leading, spacing: MarbleTranscriptSpacing.progress) {
            if let timestamp {
                Text(timestamp)
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.muted)
                    .frame(maxWidth: .infinity)
            }
            if entry.kind == "assistant" || entry.kind == "pending" || failure {
                // Persisted reasoning replaces the live disclosure for this task.
                let thought = reasoning ?? store.reasoning(for: entry.taskId)
                if !thought.isEmpty {
                    MarbleReasoningRow(text: thought, speaker: resolvedAuthor, duration: reasoningDuration)
                }
                if entry.kind != "pending", entry.threadId == nil,
                          !store.hasTranscriptToolRows(in: entry.conversationId, taskId: entry.taskId),
                          !store.tools(for: entry.taskId).isEmpty {
                    MarbleToolTimeline(tools: store.tools(for: entry.taskId))
                }
            }
            let tools = toolRows.compactMap(store.toolActivity(for:))
            if !tools.isEmpty {
                MarbleToolTimeline(tools: tools)
            } else {
                entryContent(isFailure: failure)
            }
            if isUser, let routing = entry.routing, !routing.names.isEmpty {
                let names = routing.names.formatted(.list(type: .and))
                MarbleProgressRow {
                    Image(systemName: "arrow.turn.down.right")
                } content: {
                    if routing.mode == "all" {
                        Text("Asked everyone: \(names)")
                    } else {
                        Text("Routed to \(names)")
                    }
                }
                .accessibilityIdentifier("everyone.routing")
            }
            if entry.kind == "assistant" && !failure {
                MarbleKnowledgeCards(entry: entry, chooseMemory: chooseMemory)
            }
            if !failure && MarbleTurnFailure.isStoppedPartialReply(entry, taskStatus: task?.status) {
                MarbleFailedTurnRow(task: task, entry: entry, sender: speaker?.name)
            }
        }
        .background {
            if measuresHistory {
                GeometryReader { geometry in
                    Color.clear.preference(
                        key: MarbleHistoryRowPositions.self,
                        value: [entry.rowID: geometry.frame(in: .named(MarbleHistoryRowPositions.space)).minY]
                    )
                }
            }
        }
    }

    @ViewBuilder
    private func entryContent(isFailure: Bool) -> some View {
        if let sendId = entry.failedSendID {
            VStack(alignment: .trailing, spacing: 5) {
                message
                HStack(spacing: 8) {
                    Text("Couldn’t send")
                        .foregroundStyle(.secondary)
                    MarbleInlineButton(title: "Retry") { store.retrySend(sendId) }
                        .disabled(store.connectionPaused)
                }
                .font(.footnote)
            }
        } else if isFailure {
            MarbleFailedTurnRow(task: task, entry: entry, sender: speaker?.name)
        } else if allowsThreads, entry.serverID != nil, ["user", "assistant", "handoff"].contains(entry.kind) {
            VStack(alignment: .leading, spacing: 6) {
                if usesThreadActionsDialog {
                    message
                        .highPriorityGesture(LongPressGesture().onEnded { _ in
                            showsMessageActions = true
                        })
                        .confirmationDialog("Message actions", isPresented: $showsMessageActions) {
                            replyInThread
                            if !entry.text.isEmpty {
                                Button("Copy", systemImage: "doc.on.doc") {
                                    UIPasteboard.general.string = entry.text
                                }
                            }
                        } message: { Text(exactTime) }
                        .accessibilityAction(named: Text("Reply in thread")) {
                            Task { await openThread() }
                        }
                } else {
                    message.contextMenu {
                        Text(exactTime)
                        replyInThread
                        historyActions
                    }
                }
                if let thread = store.threadSummary(for: entry) {
                    NavigationLink(value: ChatRoute.thread(thread.id)) {
                        Label(thread.replyLabel, systemImage: "text.bubble")
                            .font(.footnote)
                            .frame(minHeight: 44)
                    }
                    .buttonStyle(.borderless)
                }
            }
            .alert("Couldn’t open thread", isPresented: $threadError) {
                Button("OK", role: .cancel) {}
            } message: {
                Text("Try again in a moment.")
            }
        } else if entry.at > 0 && (isUser || entry.kind == "assistant") {
            message.contextMenu {
                Text(exactTime)
                historyActions
            }
        } else {
            message
        }
    }

    private var replyInThread: some View {
        Button("Reply in thread", systemImage: "arrowshape.turn.up.left") {
            Task { await openThread() }
        }
        .disabled(creatingThread)
    }

    private func openThread() async {
        if let thread = store.threadSummary(for: entry) {
            navigation.openThread(thread.id)
            return
        }
        guard !creatingThread else { return }
        creatingThread = true
        let startingNavigation = navigation.state
        defer { creatingThread = false }
        do {
            let thread = try await store.startThread(from: entry)
            guard navigation.state == startingNavigation else { return }
            navigation.openThread(thread.id)
        } catch is CancellationError {
        } catch {
            threadError = true
        }
    }

    @ViewBuilder
    private var message: some View {
        if isUser {
            VStack(alignment: .trailing, spacing: MarbleTranscriptSpacing.progress) {
                if !entry.attachments.isEmpty {
                    MarbleEntryAttachmentsStrip(attachments: entry.attachments)
                }
                if !entry.text.isEmpty {
                    Text(entry.text)
                        .font(.body)
                        .foregroundStyle(MarbleTheme.ink)
                        .lineSpacing(3)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                        .padding(.horizontal, 13)
                        .padding(.vertical, 8)
                        .background(
                            MarbleTheme.wash,
                            in: MarbleTheme.panel
                        )
                        .padding(.leading, typeSize >= .xxxLarge ? 12 : 32)
                        .frame(maxWidth: .infinity, alignment: .trailing)
                }
                if queued {
                    Label("Queued", systemImage: "clock")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .frame(maxWidth: .infinity, alignment: .trailing)
                        .accessibilityIdentifier("transcript.queuedFollowUp")
                }
            }
        } else if entry.kind == "pending" {
            if !store.isRunSettled(entry.taskId) {
                MarbleThinkingBubble(name: resolvedAuthor,
                                     retrying: store.automaticRetries.contains(entry.taskId),
                                     status: collaborationStatus ?? store.workingLines[entry.taskId],
                                     collaborationStatus: collaborationStatus,
                                     onCollaborationStatus: onCollaborationStatus)
            }
        } else if let collaborationItem {
            MarbleCollaborationInlineRow(item: collaborationItem) {
                onCollaborationStatus?()
            }
        } else if entry.kind == "handoff", let handoff = entry.handoff {
            HandoffLine(handoff: handoff)
        } else if entry.kind == "reasoning" {
            // Thinking stays tucked away — never inline with the reply.
            MarbleReasoningRow(text: entry.text, speaker: resolvedAuthor)
        } else if let tool = store.toolActivity(for: entry) {
            MarbleToolRow(
                tool: tool,
                sender: speaker?.name ?? tool.sender,
                parentHue: store.speakerStyle(for: entry)?.hue
            )
        } else if entry.kind == "system" || entry.kind == "tool" {
            MarbleProgressRow {
                Image(systemName: "info.circle")
            } content: {
                Text(entry.text)
            }
        } else {
            replyBubble(entry.text)
        }
    }

    private func replyBubble(_ text: String) -> some View {
        let hue = speaker?.hue ?? replyHue
        let settledAt = store.replyRevealStart(for: entry)
        return VStack(alignment: .leading, spacing: 6) {
            if let speaker {
                let working = settledAt == nil && task.map(store.isTaskWorking) == true
                let mood = MarbleMood.from(
                    isWorking: working,
                    isTalking: working && !text.isEmpty,
                    isOffline: store.connection == .offline,
                    isPaused: store.state.control?.paused == true,
                    settledAt: settledAt
                )
                HStack(spacing: 6) {
                    MarbleAvatar(
                        agent: MarbleAgent.resolve(name: speaker.name, glyph: speaker.glyph),
                        mood: mood,
                        size: .list,
                        surface: .card,
                        isActive: working
                    )
                    .scaleEffect(28.0 / 40.0)
                    .frame(width: 28, height: 28)
                    Text(speaker.name)
                        .font(MarbleFont.footnoteSemibold)
                        .foregroundStyle(MarbleTheme.marble(hue: hue, brightness: colorScheme == .dark ? 1 : 0.38))
                        .fixedSize(horizontal: false, vertical: true)
                }
                .accessibilityElement(children: .combine)
                .accessibilityLabel("\(speaker.name) said")
            }
            let isStreaming = entry.serverID == nil || (settledAt == nil && task.map(store.isTaskWorking) == true)
            let freshReveal = settledAt.map { Date().timeIntervalSince($0) < 2.0 } ?? false
            if isStreaming || freshReveal {
                MarbleRevealingReply(text: text, streaming: isStreaming, freshReveal: freshReveal)
            } else if MarbleOutputPresentation.isCapped(text) {
                MarbleCappedOutput(text: text)
            } else {
                MarbleMarkdownView(text: text).equatable().textSelection(.enabled)
            }
            if !entry.attachments.isEmpty {
                MarbleEntryAttachmentsStrip(attachments: entry.attachments, leading: true)
                    .accessibilityIdentifier("transcript.reply-attachments")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            MarbleTheme.card,
            in: MarbleTheme.panel
        )
    }
}

private struct MarbleRevealingReply: View {
    let text: String
    let streaming: Bool
    let freshReveal: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pacer = MarbleStreamPacer()
    @State private var started = false
    @MainActor private static var progress: [String: Int] = [:]

    private struct TaskKey: Hashable {
        var anchor: Int
        var anchorTime: TimeInterval
        var total: Int
    }

    var body: some View {
        TimelineView(.animation(paused: pacer.caughtUp || reduceMotion)) { timeline in
            let shown = reduceMotion ? text : pacer.visibleText(in: text, at: timeline.date.timeIntervalSinceReferenceDate)
            MarbleMarkdownView(text: shown).equatable()
                .textSelection(.enabled)
        }
        .onAppear {
            guard !started else { return }
            started = true
            let now = Date.now.timeIntervalSinceReferenceDate
            let key = MarbleStreamPacer.progressKey(for: text)
            let resumed = Self.progress[key]
            pacer.start(
                total: text.utf8.count,
                streaming: streaming,
                resumedFrom: resumed,
                now: now,
                forceFresh: freshReveal && resumed == nil
            )
            updateProgressCache()
        }
        .onChange(of: text.utf8.count) { _, total in
            pacer.arrive(total: total, streaming: streaming, now: Date.now.timeIntervalSinceReferenceDate)
            updateProgressCache()
        }
        .onChange(of: streaming) { _, isStreaming in
            pacer.arrive(total: text.utf8.count, streaming: isStreaming, now: Date.now.timeIntervalSinceReferenceDate)
            updateProgressCache()
        }
        .task(id: TaskKey(anchor: pacer.anchor, anchorTime: pacer.anchorTime, total: text.utf8.count)) {
            let remaining = pacer.remainingDuration(total: text.utf8.count)
            guard remaining > 0 else {
                pacer.markCaughtUp(total: text.utf8.count)
                return
            }
            try? await Task.sleep(for: .seconds(remaining + 0.35))
            if !Task.isCancelled {
                pacer.markCaughtUp(total: text.utf8.count)
            }
        }
    }

    private func updateProgressCache() {
        let key = MarbleStreamPacer.progressKey(for: text)
        if !streaming {
            Self.progress[key] = nil
        } else if key.count == MarbleStreamPacer.keyLength {
            Self.progress[key] = pacer.anchor
        }
    }
}

struct MarbleToolRow: View {
    var tool: MarbleToolActivity
    var sender: String? = nil
    var parentHue: Int? = nil
    @State private var showsDetails = false

    var body: some View {
        if tool.isShell {
            MarbleShellRunCard(tool: tool)
        } else {
            Button {
                showsDetails = true
            } label: {
                MarbleProgressRow {
                    if tool.name == "subagent" {
                        Circle()
                            .fill(MarbleTheme.marble(hue: parentHue ?? MarbleSpeakerStyle.defaultHue))
                            .frame(width: 7, height: 7)
                    } else {
                        Image(systemName: tool.isWebSearch ? "magnifyingglass" : "wrench.and.screwdriver")
                    }
                } content: {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(tool.name == "subagent" ? pebbleTitle : tool.title)
                        if let sender { Text(sender) }
                    }
                    Spacer(minLength: 4)
                    if let elapsed = tool.details?.elapsedMs { Text(MarbleToolTimeline.duration(elapsed)) }
                    if tool.name != "subagent", tool.status == .failed {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.red)
                            .accessibilityHidden(true)
                    } else if tool.name != "subagent" {
                        Text(tool.status.rawValue)
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("transcript.tool")
            .sheet(isPresented: $showsDetails) {
                NavigationStack {
                    ScrollView {
                        VStack(alignment: .leading, spacing: MarbleSurfaceMetrics.spacing) {
                            detail("Command", tool.details?.command ?? tool.query ?? "")
                            detail("Output", tool.details?.output ?? "")
                            if tool.isBrowser, let url = tool.query.flatMap(URL.init(string:)),
                               ["http", "https"].contains(url.scheme?.lowercased() ?? "") {
                                Link(destination: url) {
                                    Label("Open in browser", systemImage: "safari")
                                }
                                .padding(.horizontal, MarbleSurfaceMetrics.pageMargin)
                            }
                        }
                        .padding(.horizontal, MarbleSurfaceMetrics.pageMargin)
                        .padding(.vertical, MarbleSurfaceMetrics.spacing)
                        .frame(maxWidth: 660, alignment: .leading)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .marbleFormBackground()
                    .navigationTitle(tool.title)
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar { Button("Done") { showsDetails = false } }
                }
                .marbleSheetSurface()
            }
        }
    }

    private func detail(_ title: LocalizedStringKey, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            MarbleSectionHeader(title)
            Text(text.isEmpty ? "Not recorded" : text)
                .font(MarbleFont.body)
                .textSelection(.enabled)
        }
        .marbleCardRow()
        .marbleCard()
    }

    private var pebbleTitle: String {
        let count = max(tool.pebbleTasks.count, 1)
        let name = count == 1 ? "pebble" : "pebbles"
        switch tool.status {
        case .running: return "Running \(count) \(name)"
        case .completed, .finished: return "\(count) \(name) finished"
        default: return "Couldn't finish \(count) \(name)"
        }
    }
}

private struct MarbleShellRunCard: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var expanded = false
    @State private var showAllOutput = false
    @State private var copied = false
    let tool: MarbleToolActivity

    private var command: String {
        let value = tool.details?.command ?? tool.query ?? ""
        return value.isEmpty ? "Shell command" : value
    }

    private var output: String { tool.details?.output ?? "" }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 8) {
                Image(systemName: "terminal")
                    .foregroundStyle(MarbleTheme.tint)
                VStack(alignment: .leading, spacing: 3) {
                    Text(command)
                        .font(.footnote.monospaced())
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(2)
                        .textSelection(.enabled)
                    Text(statusText)
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                }
                Spacer(minLength: 4)
                if tool.status == .running {
                    Button("Stop", systemImage: "stop.fill") {
                        Task {
                            let taskID = tool.taskID.flatMap { $0.isEmpty ? nil : $0 }
                                ?? store.activeTaskId ?? ""
                            await store.cancel(taskID: taskID)
                        }
                    }
                    .font(.caption.weight(.semibold))
                    .labelStyle(.iconOnly)
                    .accessibilityLabel("Stop shell command")
                } else if let elapsed = tool.details?.elapsedMs {
                    Text(MarbleToolTimeline.duration(elapsed))
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(MarbleTheme.muted)
                }
            }
            if expanded && !output.isEmpty {
                ScrollView {
                    Text(showAllOutput ? output : MarbleOutputPresentation.preview(output))
                        .font(.system(.caption, design: .monospaced))
                        .foregroundStyle(MarbleTheme.ink)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 180)
                if MarbleOutputPresentation.isCapped(output), !showAllOutput {
                    Button("Show more") { showAllOutput = true }
                        .font(.caption.weight(.medium))
                        .foregroundStyle(MarbleTheme.tint)
                }
            }
            HStack {
                Button {
                    UIPasteboard.general.string = output.isEmpty ? command : output
                    copied = true
                } label: {
                    Label(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc")
                }
                .font(.caption)
                .foregroundStyle(MarbleTheme.tint)
                Spacer()
                if !output.isEmpty {
                    Button(expanded ? "Collapse" : "Show output") { expanded.toggle() }
                        .font(.caption.weight(.medium))
                        .foregroundStyle(MarbleTheme.tint)
                }
            }
        }
        .padding(10)
        .background(MarbleTheme.card, in: MarbleTheme.panel)
        .overlay(MarbleTheme.panel.strokeBorder(MarbleTheme.line, lineWidth: 0.5))
        .font(.footnote)
        .accessibilityIdentifier("transcript.tool.shell")
        .onAppear { expanded = tool.status == .running }
        .onChange(of: tool.status) { _, status in
            if status != .running { expanded = false }
        }
    }

    private var statusText: String {
        if tool.status == .running { return "Running" }
        if let code = tool.details?.exitCode { return "Exited with code \(code)" }
        return tool.status == .failed ? "Failed · exit code unavailable" : "Finished · exit code unavailable"
    }
}

struct MarbleToolTimeline: View {
    let tools: [MarbleToolActivity]
    @State private var expanded = false

    static func duration(_ milliseconds: UInt64) -> String {
        milliseconds < 1000 ? "<1 s" : "\(milliseconds / 1000) s"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: MarbleTranscriptSpacing.progress) {
            Button { expanded.toggle() } label: {
                MarbleProgressRow {
                    Image(systemName: "wrench.and.screwdriver")
                } content: {
                    Text(tools.count == 1 ? tools[0].title : "Used \(tools.count) tools")
                    Spacer()
                    Image(systemName: expanded ? "chevron.down" : "chevron.right")
                        .font(.caption.weight(.semibold))
                        .accessibilityHidden(true)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(expanded ? "Expanded" : "Collapsed")
            if expanded { ForEach(tools) { MarbleToolRow(tool: $0) } }
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
    }
}

struct MarbleReasoningRow: View {
    var text: String
    var speaker: String? = nil
    var duration: TimeInterval? = nil
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: MarbleTranscriptSpacing.progress) {
            Button {
                // Make the disclosure height and the transcript's bottom
                // offset change in the same layout pass.
                expanded.toggle()
            } label: {
                MarbleProgressRow {
                    Image(systemName: "ellipsis.bubble")
                } content: {
                    let title = MarbleReasoningPresentation.title(duration: duration)
                    Text(speaker.map { "\($0) · \(title)" } ?? title)
                        .lineLimit(1)
                    Spacer()
                    Image(systemName: expanded ? "chevron.down" : "chevron.right")
                        .font(.caption.weight(.semibold))
                        .accessibilityHidden(true)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(expanded ? "Expanded" : "Collapsed")
            if expanded {
                Text(text)
                    .font(.footnote)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .foregroundStyle(.secondary)
    }
}

struct MarbleTurnTail: View {
    @EnvironmentObject private var store: MarbleStore
    var task: MarbleTask?
    var entries: [MarbleEntry]
    var showsLiveTools = false

    var body: some View {
        if let task {
            let rows = entries.filter { $0.taskId == task.id }
            let hasFailure = rows.contains { MarbleTurnFailure.representsFailure($0, status: task.status) }
            let hasAnswer = rows.contains { $0.kind == "assistant" }
            let hasPending = rows.contains { $0.kind == "pending" }
            if !hasFailure && !hasAnswer && !rows.contains(where: { $0.kind == "tool" })
                && !hasPending && (showsLiveTools || !task.isRunning) {
                let tools = store.tools(for: task.id)
                if !tools.isEmpty { MarbleToolTimeline(tools: tools) }
            }
            if !hasFailure && !hasAnswer && !hasPending
                && MarbleTurnFailure.message(for: task.status) != nil {
                MarbleFailedTurnRow(task: task)
            }
        }
    }
}

private struct MarbleFailedTurnRow: View {
    @EnvironmentObject private var store: MarbleStore
    var task: MarbleTask?
    var entry: MarbleEntry? = nil
    var sender: String? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Label(message, systemImage: "exclamationmark.circle")
                .foregroundStyle(.secondary)
            if let taskId = MarbleTurnFailure.retryID(entry: entry, task: task) {
                MarbleInlineButton(title: "Retry") { Task { await store.retry(taskId: taskId) } }
                    .disabled(store.retryingTurns.contains(taskId))
                if store.retryFailures.contains(taskId) {
                    Text("Couldn’t retry. Try again in a moment.")
                        .foregroundStyle(.secondary)
                }
            }
            if let diagnostics = entry?.failure?.diagnostics, !diagnostics.isEmpty {
                DisclosureGroup("Details") {
                    Text(diagnostics)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                }
            }
        }
        .font(.footnote)
    }

    private var message: String {
        let name = sender ?? store.agentName(for: entry?.taskId ?? task?.id ?? "") ?? "Marble"
        let status = entry?.cancelled == true ? "cancelled" : task?.status
        return status == "cancelled" ? "\(name) stopped before finishing" : "\(name) couldn’t finish this reply."
    }
}

/// The message box: grows with the text up to six lines, then scrolls
/// inside. Return adds a line; the arrow sends.
struct ComposerBar: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    @ScaledMetric(relativeTo: .body) private var bodySize = 17.0
    @FocusState private var focused: Bool
    @StateObject private var dictation = MarbleDictation()
    @State private var fieldWidth: CGFloat = 0
    @State private var discardingVoice = false
    @State private var pendingVoiceSend: UUID?
    @State private var submitting = false
    @State private var pendingAttachments: [MarbleAttachment] = []
    @State private var pendingImageData: [String: Data] = [:]
    @State private var uploadingAttachment = false
    @State private var attachmentError: String?
    @State private var showingPhotoPicker = false
    @State private var showingCameraPicker = false
    @State private var showingFileImporter = false
    @State private var selectedPhotos: [PhotosPickerItem] = []
    @Binding var draft: String
    var isWorking: Bool
    var notice: String? = nil
    var placeholder: String = "Message"
    /// False where the host cannot take a correction mid-turn.
    var canSteer: Bool = true
    var steerReady: Bool = true
    var attachmentScopeId: String? = nil
    var onSend: (String) -> Bool
    var onSendWithAttachments: ((String, [MarbleAttachment]) -> Bool)? = nil
    /// Correct or queue a follow-up behind the running turn.
    var onSteer: (String) async -> Bool = { _ in false }
    var onSteerWithAttachments: ((String, [MarbleAttachment]) async -> Bool)? = nil
    var onStop: () -> Void

    private var action: MarbleSteer.Action {
        MarbleSteer.action(isWorking: isWorking, canSteer: canSteer)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            MarbleConnectionNotice()
                .padding(.horizontal, 16)
            if let notice {
                Text(notice)
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.problem)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 16)
            }
            if let error = dictation.errorMessage {
                Label(error, systemImage: "mic.slash")
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.muted)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(MarbleTheme.wash, in: RoundedRectangle(cornerRadius: 14))
                    .padding(.horizontal, 16)
            }
            if let attachmentError {
                Label(attachmentError, systemImage: "paperclip.badge.ellipsis")
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.problem)
                    .padding(.horizontal, 16)
            }
            if !pendingAttachments.isEmpty || uploadingAttachment {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(pendingAttachments) { item in
                            HStack(spacing: 6) {
                                Image(systemName: item.isImage ? "photo" : "doc")
                                    .font(.caption)
                                    .foregroundStyle(MarbleTheme.tint)
                                Text(item.name)
                                    .font(MarbleFont.captionMedium)
                                    .foregroundStyle(MarbleTheme.ink)
                                    .lineLimit(1)
                                Button {
                                    removeAttachment(item)
                                } label: {
                                    Image(systemName: "xmark.circle.fill")
                                        .font(.caption)
                                        .foregroundStyle(MarbleTheme.muted)
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel("Remove \(item.name)")
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(MarbleTheme.card, in: Capsule())
                            .overlay(Capsule().strokeBorder(MarbleTheme.line, lineWidth: 0.5))
                        }
                        if uploadingAttachment {
                            ProgressView()
                                .controlSize(.small)
                                .padding(.horizontal, 8)
                        }
                    }
                    .padding(.horizontal, 16)
                }
            }
            if action == .stopOnly {
                Text(MarbleSteer.unsupportedNote)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 16)
                    .padding(.top, 8)
            }
            VStack(alignment: .trailing, spacing: 5) {
                if dictation.isRecording {
                    Label("Swipe up to send", systemImage: "chevron.up")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(1)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(MarbleTheme.card, in: Capsule())
                        .padding(.trailing, 6)
                        .transition(.offset(y: 9).combined(with: .opacity))
                }
                ZStack {
                    field
                        .modifier(MarbleComposerFieldFade(progress: dictation.isRecording ? 1 : 0))
                        .accessibilityHidden(dictation.isRecording)
                        .allowsHitTesting(!dictation.isRecording)
                    if dictation.isRecording {
                        recordingBar
                            .background(MarbleTheme.wash, in: Capsule())
                            .transition(.modifier(
                                active: MarbleVoiceMorph(progress: 0),
                                identity: MarbleVoiceMorph(progress: 1)
                            ))
                    }
                }
                .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: expanded && !dictation.isRecording ? 24 : 28))
                .overlay {
                    RoundedRectangle(cornerRadius: expanded && !dictation.isRecording ? 24 : 28)
                        .strokeBorder(MarbleTheme.line, lineWidth: 0.5)
                        .allowsHitTesting(false)
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            .animation(reduceMotion ? nil : .easeInOut(duration: 0.24), value: dictation.isRecording)
        }
        .photosPicker(isPresented: $showingPhotoPicker, selection: $selectedPhotos, maxSelectionCount: 4, matching: .images)
        .onChange(of: selectedPhotos) { _, items in
            guard !items.isEmpty else { return }
            let picked = items
            selectedPhotos = []
            Task { await handlePickedPhotos(picked) }
        }
        .sheet(isPresented: $showingCameraPicker) {
            MarbleCameraPicker { image in
                if let data = image.jpegData(compressionQuality: 0.88) {
                    Task { await uploadData(data, name: "camera-photo.jpg", mediaType: "image/jpeg") }
                }
            }
        }
        .fileImporter(
            isPresented: $showingFileImporter,
            allowedContentTypes: [.image, .pdf, .plainText, .sourceCode, .json, .data],
            allowsMultipleSelection: true
        ) { result in
            switch result {
            case .success(let urls):
                Task { await handlePickedFiles(urls) }
            case .failure(let error):
                attachmentError = error.localizedDescription
            }
        }
        .onChange(of: dictation.isRecording) { _, recording in
            if recording {
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
            } else if !discardingVoice && !dictation.transcript.isEmpty {
                insert(dictation.transcript)
            }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active { dictation.stop() }
        }
        .onDisappear { dictation.stop() }
    }

    private var expanded: Bool {
        let buttons: CGFloat = action == .steer && !trimmed.isEmpty ? 176 : 132
        let textWidth = (draft as NSString).size(withAttributes: [.font: composerFont]).width
        return draft.contains(where: \.isNewline) || (fieldWidth > 0 && textWidth > fieldWidth - buttons - 32)
    }

    private var composerFont: UIFont { .systemFont(ofSize: bodySize) }

    private var lineCount: Int {
        guard expanded, fieldWidth > 24 else { return 1 }
        let paragraph = NSMutableParagraphStyle()
        paragraph.lineSpacing = 3
        let measured = ((draft + "|") as NSString).boundingRect(
            with: CGSize(width: fieldWidth - 24, height: .greatestFiniteMagnitude),
            options: [.usesLineFragmentOrigin, .usesFontLeading],
            attributes: [.font: composerFont, .paragraphStyle: paragraph],
            context: nil
        ).height
        return max(1, Int(((measured + 3) / (composerFont.lineHeight + 3)).rounded()))
    }

    private var field: some View {
        let expanded = expanded
        let layout = expanded
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
            : AnyLayout(HStackLayout(alignment: .center, spacing: 0))
        return ZStack(alignment: .leading) {
            layout {
                TextField(
                    action == .steer ? "Add a follow-up" : placeholder,
                    text: $draft,
                    axis: .vertical
                )
                .font(.body)
                .tint(MarbleTheme.tint)
                .lineLimit(1...6)
                .lineSpacing(expanded ? 3 : 0)
                .padding(.horizontal, expanded ? 12 : 4)
                .padding(.leading, expanded ? 0 : 44)
                .fixedSize(horizontal: false, vertical: true)
                .mask {
                    if expanded && lineCount > 6 {
                        VStack(spacing: 0) {
                            LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: .bottom)
                                .frame(height: 5)
                            Rectangle()
                            LinearGradient(colors: [.black, .clear], startPoint: .top, endPoint: .bottom)
                                .frame(height: 5)
                        }
                    } else { Rectangle() }
                }
                .padding(.top, expanded ? 12 : 0)
                .padding(.bottom, expanded ? 8 : 0)
                .frame(maxWidth: .infinity, minHeight: expanded ? 0 : 44, alignment: .leading)
                .focused($focused)
                .accessibilityIdentifier("composer.field")
                HStack(spacing: 0) {
                    if expanded {
                        addMenu
                        Spacer(minLength: 0)
                    }
                    dictateButton
                    sendAndStop
                }
            }
            if !expanded { addMenu }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { fieldWidth = $0 }
        .padding(.horizontal, 6)
        .padding(.bottom, expanded ? 4 : 0)
    }

    private var addMenu: some View {
        Menu {
            if attachmentScopeId != nil {
                Button("Photo Library", systemImage: "photo.on.rectangle") {
                    showingPhotoPicker = true
                }
                Button("Camera", systemImage: "camera") {
                    if UIImagePickerController.isSourceTypeAvailable(.camera) {
                        showingCameraPicker = true
                    } else {
                        attachmentError = "Camera is unavailable on this device."
                    }
                }
                Button("Choose File", systemImage: "doc") {
                    showingFileImporter = true
                }
            }
            if UIPasteboard.general.hasImages, attachmentScopeId != nil {
                Button("Paste Image", systemImage: "photo.badge.plus") {
                    if let image = UIPasteboard.general.image, let data = image.pngData() {
                        Task { await uploadData(data, name: "pasted-image.png", mediaType: "image/png") }
                    }
                }
            }
            Button("Paste Text", systemImage: "clipboard") {
                if let text = UIPasteboard.general.string { insert(text) }
            }
        } label: {
            composerIcon("plus")
        }
        .accessibilityLabel("Add to message")
        .accessibilityIdentifier("composer.attach")
    }

    private var hasContent: Bool {
        !trimmed.isEmpty || !pendingAttachments.isEmpty
    }

    private var dictateButton: some View {
        Button {
            discardingVoice = false
            focused = false
            dictation.begin()
        } label: {
            // A3 / R6: one filled primary action at a time (mic is filled only when idle with empty draft).
            composerIcon("mic", filled: !hasContent && !isWorking)
        }
        .accessibilityLabel("Dictate")
    }

    private func composerIcon(
        _ symbol: String,
        size: CGFloat = MarbleComposerMetrics.circleDiameter,
        filled: Bool = false,
        tint: Color = MarbleTheme.tint
    ) -> some View {
        Image(systemName: symbol)
            .font(.system(size: 15, weight: .semibold))
            .foregroundStyle(filled ? MarbleTheme.onTint : MarbleTheme.ink)
            .frame(width: size, height: size)
            .background(filled ? tint : Color.primary.opacity(0.09), in: Circle())
            .frame(width: 44, height: 44)
            .contentShape(Rectangle())
    }

    private var recordingBar: some View {
            HStack(spacing: 6) {
                Button { finishVoice(send: false) } label: {
                    composerIcon("stop.fill", filled: true, tint: MarbleTheme.problem)
                }
                .accessibilityLabel("Stop dictation")
                Button {
                    finishVoice(send: false, discard: true)
                } label: {
                    Label("Swipe left to cancel", systemImage: "chevron.left")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(1)
                        .minimumScaleFactor(0.7)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .background(MarbleTheme.wash, in: Capsule())
                }
                .layoutPriority(1)
                .buttonStyle(.plain)
                .accessibilityLabel("Cancel dictation")
                HStack(spacing: 2) {
                    let levels = Array(dictation.levels.suffix(14))
                    let padded = Array(repeating: CGFloat.zero, count: 14 - levels.count) + levels
                    ForEach(padded.indices, id: \.self) { index in
                        Capsule().fill(MarbleTheme.tint)
                            .frame(height: 3 + (reduceMotion ? (padded.last ?? 0) : padded[index]) * 23)
                            .frame(maxWidth: .infinity)
                    }
                }
                .frame(height: 30)
                .accessibilityHidden(true)
                Button { finishVoice(send: true) } label: {
                    composerIcon("arrow.up", filled: true)
                }
                .accessibilityLabel("Send dictation")
                    .disabled(dictation.isFinishing || store.connectionPaused || store.needsToken)
            }
            .padding(.horizontal, 4)
            .contentShape(Capsule())
            .simultaneousGesture(DragGesture(minimumDistance: 20).onEnded { swipe in
                let offset = swipe.translation
                if offset.width < -44, abs(offset.width) > abs(offset.height) {
                    finishVoice(send: false, discard: true)
                } else if offset.height < -44, abs(offset.height) > abs(offset.width) {
                    finishVoice(send: true)
                }
            })
    }

    private func finishVoice(send: Bool, discard: Bool = false) {
        guard dictation.isRecording, !dictation.isFinishing else { return }
        if send && !store.connectionPaused && !store.needsToken {
            let submission = UUID()
            pendingVoiceSend = submission
            discardingVoice = true
            dictation.finish { transcript in
                guard pendingVoiceSend == submission else { return }
                pendingVoiceSend = nil
                guard !transcript.isEmpty else { return }
                insert(transcript)
                if !store.connectionPaused && !store.needsToken {
                    UINotificationFeedbackGenerator().notificationOccurred(.success)
                    submit()
                }
            }
            return
        }
        discardingVoice = discard
        dictation.stop()
        UINotificationFeedbackGenerator().notificationOccurred(discard ? .warning : .success)
    }

    private func insert(_ text: String) {
        if !draft.isEmpty && draft.last?.isWhitespace == false { draft += " " }
        draft += text
    }

    @ViewBuilder private var sendAndStop: some View {
        if (action == .send || action == .steer) && hasContent {
            Button { submit() } label: {
                composerIcon("arrow.up", filled: true)
            }
            .disabled(!hasContent || submitting || uploadingAttachment || store.connectionPaused || store.needsToken
                      || (action == .steer && !steerReady))
            .accessibilityLabel(action == .steer ? "Steer" : "Send")
            .accessibilityIdentifier("composer.send")
        }
        if isWorking {
            Button(action: onStop) {
                composerIcon("stop.fill", filled: true, tint: MarbleTheme.problem)
            }
            .accessibilityLabel("Stop")
            .accessibilityIdentifier("composer.stop")
        }
    }

    private func submit() {
        guard hasContent, !submitting, !uploadingAttachment, !store.connectionPaused, !store.needsToken else { return }
        let sent = draft
        let attached = pendingAttachments
        submitting = true
        guard action == .steer else {
            defer { submitting = false }
            let accepted: Bool
            if let onSendWithAttachments {
                for (id, data) in pendingImageData {
                    store.cacheAttachmentImage(id: id, data: data)
                }
                accepted = onSendWithAttachments(sent, attached)
            } else {
                accepted = onSend(sent)
            }
            if accepted {
                draft = ""
                pendingAttachments = []
                pendingImageData = [:]
                attachmentError = nil
            }
            return
        }
        Task {
            defer { submitting = false }
            let accepted: Bool
            if let onSteerWithAttachments {
                for (id, data) in pendingImageData {
                    store.cacheAttachmentImage(id: id, data: data)
                }
                accepted = await onSteerWithAttachments(sent, attached)
            } else {
                accepted = await onSteer(sent)
            }
            draft = MarbleDraft.draft(after: sent, current: draft, accepted: accepted)
            if accepted {
                pendingAttachments = []
                pendingImageData = [:]
                attachmentError = nil
            }
        }
    }

    private func removeAttachment(_ item: MarbleAttachment) {
        pendingAttachments.removeAll { $0.id == item.id }
        pendingImageData.removeValue(forKey: item.id)
        Task { await store.deleteAttachment(scopeId: item.scopeId, id: item.id) }
    }

    private func handlePickedPhotos(_ items: [PhotosPickerItem]) async {
        for item in items.prefix(max(0, 4 - pendingAttachments.count)) {
            do {
                if let data = try await item.loadTransferable(type: Data.self) {
                    let isPNG = data.starts(with: [0x89, 0x50, 0x4E, 0x47])
                    let ext = isPNG ? "png" : "jpg"
                    let mime = isPNG ? "image/png" : "image/jpeg"
                    await uploadData(data, name: "photo-\(Int(Date().timeIntervalSince1970)).\(ext)", mediaType: mime)
                }
            } catch {
                attachmentError = error.localizedDescription
            }
        }
    }

    private func handlePickedFiles(_ urls: [URL]) async {
        for url in urls.prefix(max(0, 4 - pendingAttachments.count)) {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            do {
                let data = try Data(contentsOf: url)
                let mime = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? "application/octet-stream"
                await uploadData(data, name: url.lastPathComponent, mediaType: mime)
            } catch {
                attachmentError = error.localizedDescription
            }
        }
    }

    private func uploadData(_ data: Data, name: String, mediaType: String) async {
        guard let scopeId = attachmentScopeId else { return }
        uploadingAttachment = true
        attachmentError = nil
        defer { uploadingAttachment = false }
        do {
            let uploaded = try await store.uploadAttachment(scopeId: scopeId, name: name, mediaType: mediaType, data: data)
            if uploaded.isImage { pendingImageData[uploaded.id] = data }
            pendingAttachments.append(uploaded)
        } catch {
            attachmentError = MarbleErrorPresenter.message(for: error)
        }
    }

    private var trimmed: String {
        draft.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

private struct MarbleComposerFieldFade: ViewModifier, Animatable {
    var progress: CGFloat

    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }

    func body(content: Content) -> some View {
        content.opacity(max(0, 1 - 2 * progress))
    }
}

private struct MarbleVoiceMorph: ViewModifier, Animatable {
    var progress: CGFloat

    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }

    func body(content: Content) -> some View {
        content.mask {
            GeometryReader { geometry in
                let width = geometry.size.width
                let height = geometry.size.height
                Capsule()
                    .frame(width: 34 + (width - 34) * progress, height: 34 + (height - 34) * progress)
                    .position(x: (width - 72) * (1 - progress) + width / 2 * progress, y: height / 2)
            }
        }
        .opacity(max(0, 2 * progress - 1))
    }
}

struct MarbleTranscriptEnd: View {
    static let rowID = "marble-timeline-end"
    var rowSpacing: CGFloat
    var bottomPadding: CGFloat
    @Environment(\.marbleComposerTop) private var composerTop
    @Environment(\.marbleEndVisibility) private var endVisibility

    var body: some View {
        Color.clear
            .frame(height: 1)
            .onGeometryChange(for: Bool.self) { geometry in
                guard let composerTop else { return false }
                return geometry.frame(in: .global).minY - rowSpacing <= composerTop
            } action: { endVisibility?.wrappedValue = $0 }
            .onDisappear { endVisibility?.wrappedValue = false }
            .padding(.bottom, bottomPadding - 1)
            .accessibilityHidden(true)
            .id(Self.rowID)
    }
}

typealias MarbleOlderHistoryLoader = (@escaping () -> Void) async -> Void

private struct MarbleHistoryRowPositions: PreferenceKey {
    static let space = "marble-history-content"
    static let defaultValue: [String: CGFloat] = [:]

    static func reduce(value: inout [String: CGFloat], nextValue: () -> [String: CGFloat]) {
        value.merge(nextValue(), uniquingKeysWith: { _, latest in latest })
    }
}

private extension EnvironmentValues {
    @Entry var marbleMeasuresHistory = true
    @Entry var marbleComposerTop: CGFloat? = nil
    @Entry var marbleEndVisibility: Binding<Bool>? = nil
}

extension View {
    func marbleHistoryScrollTargets() -> some View {
        // No scrollTargetLayout: with it, a deep drag across estimated lazy
        // rows can leave SwiftUI re-measuring estimates on the main thread.
        coordinateSpace(name: MarbleHistoryRowPositions.space)
    }

    func marbleComposerInset(@ViewBuilder content: () -> some View) -> some View {
        modifier(MarbleComposerBar(composer: content()))
    }

    func marbleFollowsLatest(hasMessages: Bool, searchJump: UUID? = nil, outgoing: UUID? = nil,
                             startsAtLatest: Bool = false,
                             scrollTargetID: String? = nil,
                             onScrollTarget: (() -> Void)? = nil,
                             loadOlder: MarbleOlderHistoryLoader? = nil) -> some View {
        modifier(MarbleFollowLatest(
            hasMessages: hasMessages, searchJump: searchJump, outgoing: outgoing,
            startsAtLatest: startsAtLatest, scrollTargetID: scrollTargetID,
            onScrollTarget: onScrollTarget, loadOlder: loadOlder
        ))
    }
}

private struct MarbleComposerBar<Composer: View>: ViewModifier {
    let composer: Composer
    @State private var composerTop: CGFloat?

    func body(content: Content) -> some View {
        content.environment(\.marbleComposerTop, composerTop)
            .marbleChatBar(edge: .bottom) {
                VStack(spacing: 0) {
                    MarbleHostNotices()
                    composer
                }
                .onGeometryChange(for: CGFloat.self) { $0.frame(in: .global).minY } action: {
                    composerTop = $0
                }
            }
            .scrollContentBackground(.hidden)
            .marbleSurface()
    }
}

private struct MarbleFollowLatest: ViewModifier {
    let hasMessages: Bool
    let searchJump: UUID?
    let outgoing: UUID?
    let startsAtLatest: Bool
    let scrollTargetID: String?
    let onScrollTarget: (() -> Void)?
    let loadOlder: MarbleOlderHistoryLoader?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.marbleComposerTop) private var composerTop
    @State private var position: ScrollPosition
    @State private var follow = MarbleScrollFollow()
    @State private var phase: ScrollPhase = .idle
    @State private var canScrollToBottom = false
    @State private var endMarkerIsVisible = false
    @State private var positionedHistory = false
    @State private var pendingOutgoingScroll: UUID?
    @State private var measurement = PrependMeasurement()

    private var transcriptEndIsVisible: Bool {
        composerTop == nil ? !canScrollToBottom : endMarkerIsVisible
    }

    init(hasMessages: Bool, searchJump: UUID?, outgoing: UUID?, startsAtLatest: Bool,
         scrollTargetID: String?, onScrollTarget: (() -> Void)?,
         loadOlder: MarbleOlderHistoryLoader?) {
        self.hasMessages = hasMessages
        self.searchJump = searchJump
        self.outgoing = outgoing
        self.startsAtLatest = startsAtLatest
        self.scrollTargetID = scrollTargetID
        self.onScrollTarget = onScrollTarget
        self.loadOlder = loadOlder
        _position = State(initialValue: hasMessages && startsAtLatest
            ? ScrollPosition(idType: String.self, edge: .bottom) : ScrollPosition(idType: String.self))
    }

    // ScrollPosition retains the top row during a prepend but aligns it flush
    // to the top. Preserve its offset as well, including a partially read or
    // viewport-filling row.
    private final class PrependMeasurement {
        var layout: Layout?
        var rowPositions: [String: CGFloat] = [:]
        var anchor: MarblePrependAnchor?
        var anchorCleanup: Task<Void, Never>?
        var gestureStart: Layout?
        var followCorrection: Task<Void, Never>?
        var settledCorrection: Task<Void, Never>?
        var failedCorrections = 0
        var correctionSuppressedUntil: ContinuousClock.Instant?
    }

    private struct Layout: Equatable {
        let contentHeight: CGFloat
        let viewport: CGFloat
        let offset: CGFloat
        let topInset: CGFloat
        let bottomInset: CGFloat

        init(_ geometry: ScrollGeometry) {
            contentHeight = geometry.contentSize.height
            bottomInset = geometry.contentInsets.bottom
            viewport = geometry.containerSize.height
            offset = geometry.contentOffset.y
            topInset = geometry.contentInsets.top
        }

        // The container already excludes the safe-area insets. ScrollPosition
        // uses coordinates starting at the top of the content, unlike contentOffset.
        var contentY: CGFloat { offset + topInset }
        var bottomY: CGFloat { max(0, contentHeight - viewport) }
        var distanceFromBottom: Double { Double(bottomY - contentY) }
        var canScroll: Bool { bottomY > 1 }

        func sharesViewport(with other: Self) -> Bool {
            abs(viewport - other.viewport) <= 1
                && abs(topInset - other.topInset) <= 1 && abs(bottomInset - other.bottomInset) <= 1
        }
    }

    func body(content: Content) -> some View {
        ScrollViewReader { proxy in
            transcript(content, proxy: proxy)
        }
    }

    private func transcript(_ content: Content, proxy: ScrollViewProxy) -> some View {
        content
            .marbleScrollEdges()
            .environment(\.marbleMeasuresHistory, !startsAtLatest || !follow.following)
            .environment(\.marbleEndVisibility, $endMarkerIsVisible)
            .defaultScrollAnchor(hasMessages && searchJump == nil ? .bottom : .top, for: .initialOffset)
            .defaultScrollAnchor(startsAtLatest ? .bottom : nil, for: .alignment)
            // Pin to the end only while the transcript rests there. A row realized
            // mid-drag or mid-jump grows or shrinks history; bottom-anchoring that
            // shifts the offset onto rows with other estimates, which can loop
            // the lazy layout or settle in blank space past the last message.
            .defaultScrollAnchor(follow.following && phase == .idle ? .bottom : .top, for: .sizeChanges)
            .scrollPosition($position, anchor: .top)
            .onChange(of: scrollTargetID, initial: true) { _, target in
                guard let target else { return }
                Task { @MainActor in
                    await Task.yield()
                    proxy.scrollTo(target, anchor: .center)
                    onScrollTarget?()
                }
            }
            .onScrollPhaseChange { oldPhase, newPhase, context in
                phase = newPhase
                let layout = Layout(context.geometry)
                measurement.layout = layout
                if !oldPhase.isUserScrolling && newPhase.isUserScrolling {
                    measurement.gestureStart = layout
                    measurement.anchor = nil
                    measurement.anchorCleanup?.cancel()
                    measurement.anchorCleanup = nil
                    measurement.followCorrection?.cancel()
                    measurement.followCorrection = nil
                    measurement.settledCorrection?.cancel()
                    measurement.settledCorrection = nil
                    measurement.failedCorrections = 0
                    measurement.correctionSuppressedUntil = nil
                }
                guard oldPhase.isUserScrolling, newPhase == .idle else { return }
                let start = measurement.gestureStart
                measurement.gestureStart = nil
                let distance = layout.distanceFromBottom
                let viewportChanged = start.map { !layout.sharesViewport(with: $0) } ?? false
                let viewportGrowth = start.map { Double(abs(layout.viewport - $0.viewport)) } ?? 0
                // A drag that also dismisses the keyboard resizes the viewport.
                // It reads older history only if the end is farther away than
                // the resize explains.
                let moved = oldPhase != .tracking
                    && abs(layout.offset - (start?.offset ?? layout.offset)) > 1
                    && (!viewportChanged || distance > viewportGrowth + 12)
                updateFollow(distance: distance, userMoved: moved)
                if hasMessages && follow.following && !viewportChanged && abs(distance) > 1 {
                    correctBottomAfterSettling(using: proxy)
                }
                if hasMessages, moved, let loadOlder, layout.contentY < 180 {
                    Task {
                        await loadOlder {
                            guard !follow.following, let layout = measurement.layout else { return }
                            let positions = measurement.rowPositions.mapValues(Double.init)
                            measurement.anchorCleanup?.cancel()
                            measurement.anchorCleanup = nil
                            guard let anchor = MarblePrependAnchor.capture(
                                rowPositions: positions,
                                contentY: Double(layout.contentY)
                            ) else {
                                measurement.anchor = nil
                                return
                            }
                            measurement.anchor = anchor
                            measurement.anchorCleanup = Task { @MainActor in
                                try? await Task.sleep(for: .milliseconds(220))
                                guard !Task.isCancelled else { return }
                                measurement.anchor = nil
                                measurement.anchorCleanup = nil
                            }
                        }
                    }
                }
            }
            .onScrollGeometryChange(for: Layout.self) { geometry in
                Layout(geometry)
            } action: { old, new in
                measurement.layout = new
                let viewportChanged = !old.sharesViewport(with: new)
                let contentResized = old.contentHeight != new.contentHeight
                let distance = new.distanceFromBottom
                canScrollToBottom = new.canScroll && distance > 12
                updateFollow(distance: distance, userMoved: false)
                guard hasMessages, new.viewport > 0, new.contentHeight > 0 else { return }
                let initialLayout = !positionedHistory
                positionedHistory = true
                guard follow.following && !phase.isUserScrolling else { return }
                if viewportChanged {
                    // A2 / R2: re-pin latest message cleanly above composer/keyboard after inset changes.
                    measurement.followCorrection?.cancel()
                    measurement.followCorrection = nil
                    if searchJump == nil {
                        correctBottomAfterSettling(using: proxy)
                    }
                } else if contentResized && (old.canScroll || new.canScroll) {
                    correctBottomAfterSettling(using: proxy)
                } else if abs(distance) > 1 && (contentResized || (initialLayout && searchJump == nil)) {
                    correctBottomAfterLayout(using: proxy)
                } else if new.canScroll && distance < -1 && phase == .idle {
                    // UIKit can move an idle transcript past its end without a
                    // content or viewport change. Return it to the end.
                    correctBottomAfterSettling(using: proxy)
                }
            }
            .onPreferenceChange(MarbleHistoryRowPositions.self) { rows in
                measurement.rowPositions = rows
                guard let anchor = measurement.anchor, let rowY = rows[anchor.id],
                      let restored = anchor.restoredOffset(for: Double(rowY)) else { return }
                measurement.anchor = restored.next
                if let currentY = measurement.layout.map({ Double($0.contentY) }),
                   abs(restored.targetY - currentY) <= 1 {
                    return
                }
                position.scrollTo(y: CGFloat(restored.targetY))
            }
            .task(id: hasMessages) {
                let loaded = hasMessages
                guard loaded, !positionedHistory else { return }
                // An already-sized scroll view may replace its loading rows
                // without changing geometry. Wait for that content transaction.
                await Task.yield()
                guard !Task.isCancelled, !positionedHistory else { return }
                positionedHistory = true
                if searchJump == nil && follow.following { scrollToEnd() }
            }
            .onChange(of: searchJump, initial: true) { _, target in
                if target != nil {
                    follow.pauseForSearchJump()
                }
            }
            .onChange(of: outgoing) { _, send in
                pendingOutgoingScroll = send
            }
            .task(id: pendingOutgoingScroll) {
                guard pendingOutgoingScroll != nil else { return }
                follow.jumpToLatest()
                await Task.yield()
                guard !Task.isCancelled, follow.following, !phase.isUserScrolling else { return }
                scrollToSentMessage(using: proxy)
                try? await Task.sleep(for: .milliseconds(250))
                guard !Task.isCancelled, follow.following, !phase.isUserScrolling,
                      !transcriptEndIsVisible else { return }
                scrollToSentMessage(using: proxy)
            }
            .onDisappear {
                measurement.anchorCleanup?.cancel()
                measurement.anchorCleanup = nil
                measurement.followCorrection?.cancel()
                measurement.followCorrection = nil
                measurement.settledCorrection?.cancel()
                measurement.settledCorrection = nil
            }
            .overlay(alignment: .bottomTrailing) {
                if hasMessages && follow.showJumpButton && canScrollToBottom && !transcriptEndIsVisible {
                    Button {
                        jumpToLatest(using: proxy)
                    } label: {
                        Label("Jump to latest", systemImage: "arrow.down")
                            .labelStyle(.iconOnly)
                            .frame(width: 44, height: 44)
                            .marbleFloating(in: Circle())
                    }
                    .accessibilityLabel("Jump to latest")
                    .padding(.trailing, 16)
                    .padding(.bottom, 8)
                }
            }
    }

    private func scrollToSentMessage(using proxy: ScrollViewProxy) {
        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.22)) {
            proxy.scrollTo(MarbleTranscriptEnd.rowID, anchor: .bottom)
        }
    }

    private func jumpToLatest(using proxy: ScrollViewProxy) {
        follow.jumpToLatest()
        // Animating across estimated lazy rows makes SwiftUI size each row on
        // the way, so only a short jump animates. Target the end edge rather
        // than a y measured against estimates, then check the landing.
        let short = measurement.layout.map { $0.distanceFromBottom < Double($0.viewport) * 2 } ?? false
        withAnimation(reduceMotion || !short ? nil : .easeOut(duration: 0.22)) {
            proxy.scrollTo(MarbleTranscriptEnd.rowID, anchor: .bottom)
        }
        correctBottomAfterSettling(using: proxy, after: .milliseconds(short ? 260 : 60))
    }

    private func updateFollow(distance: Double, userMoved: Bool) {
        var updated = follow
        if userMoved {
            updated.userMoved(distanceFromBottom: distance)
        } else {
            updated.layoutMoved(distanceFromBottom: distance)
        }
        if updated != follow { follow = updated }
    }

    private func scrollToEnd() {
        // The transcript has no scroll target layout, so ID targets don't resolve.
        position.scrollTo(edge: .bottom)
    }

    private func correctBottomAfterSettling(using proxy: ScrollViewProxy, after delay: Duration = .zero) {
        // A growing lazy row (reply, attachment thumbnail, or keyboard resize) can report
        // its new height before SwiftUI's bottom anchor updates. Pin immediately and verify once settled.
        //
        // Never restart a running correction: its verification passes re-read the
        // fresh layout the geometry action publishes, so nothing is lost — while
        // cancelling and respawning on every geometry change the correction's own
        // scroll writes cause means the convergent passes never run. In a long
        // transcript that self-sustains forever: the main thread storms through
        // lazy re-layout and rows never realize at all (the keyboard black-void).
        guard measurement.settledCorrection == nil else { return }
        // Circuit breaker: when corrections repeatedly exhaust their passes
        // without converging, stop pinning for a few seconds so the layout can
        // settle and rows can realize. The .bottom sizeChanges anchor still pins.
        if let until = measurement.correctionSuppressedUntil {
            guard ContinuousClock.now >= until else { return }
            measurement.correctionSuppressedUntil = nil
        }
        measurement.settledCorrection = Task { @MainActor in
            defer {
                if !Task.isCancelled { measurement.settledCorrection = nil }
            }
            if delay > .zero { try? await Task.sleep(for: delay) }
            await Task.yield()
            guard !Task.isCancelled, follow.following, !phase.isUserScrolling else { return }
            if let layout = measurement.layout, layout.viewport > 0, abs(layout.distanceFromBottom) > 1 {
                position.scrollTo(y: layout.bottomY)
                proxy.scrollTo(MarbleTranscriptEnd.rowID, anchor: .bottom)
            }

            try? await Task.sleep(for: .milliseconds(160))
            guard !Task.isCancelled, follow.following, !phase.isUserScrolling else { return }
            if let layout = measurement.layout, layout.viewport > 0, abs(layout.distanceFromBottom) > 1 {
                position.scrollTo(y: layout.bottomY)
                proxy.scrollTo(MarbleTranscriptEnd.rowID, anchor: .bottom)
            }

            // After a long jump the scroll view can sit at its estimated end
            // while the lazy stack still places the realized last rows above
            // the viewport, leaving blank space. Scroll to the end row itself
            // until it is on screen; that lays out from the row, not estimates.
            var converged = false
            for _ in 0..<6 {
                try? await Task.sleep(for: .milliseconds(180))
                guard !Task.isCancelled, follow.following, phase == .idle,
                      let landed = measurement.layout else { return }
                if transcriptEndIsVisible && abs(landed.distanceFromBottom) <= 1 {
                    converged = true
                    break
                }
                if transcriptEndIsVisible {
                    position.scrollTo(y: landed.bottomY)
                } else {
                    proxy.scrollTo(MarbleTranscriptEnd.rowID, anchor: .bottom)
                }
            }
            if converged {
                measurement.failedCorrections = 0
            } else if !Task.isCancelled, follow.following, phase == .idle {
                measurement.failedCorrections += 1
                if measurement.failedCorrections >= 3 {
                    measurement.failedCorrections = 0
                    measurement.correctionSuppressedUntil = ContinuousClock.now + .seconds(6)
                }
            }
        }
    }

    private func correctBottomAfterLayout(using proxy: ScrollViewProxy) {
        guard measurement.followCorrection == nil && measurement.settledCorrection == nil else { return }
        // Writing to ScrollPosition inside the lazy stack's geometry update
        // can trigger another layout before the first transaction completes.
        measurement.followCorrection = Task { @MainActor in
            await Task.yield()
            guard !Task.isCancelled else { return }
            measurement.followCorrection = nil
            guard follow.following && !phase.isUserScrolling else { return }
            scrollToEnd()
            proxy.scrollTo(MarbleTranscriptEnd.rowID, anchor: .bottom)
        }
    }
}

private extension ScrollPhase {
    var isUserScrolling: Bool {
        switch self {
        case .tracking, .interacting, .decelerating: true
        default: false
        }
    }
}

/// A governed call asking for a decision, rendered as a grouped inset block.
struct ApprovalCard: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var sheet: ApprovalCardSheet?
    @State private var sending = false
    var approval: MarbleApproval
    var onDecision: (_ allow: Bool, _ grantMode: MarbleApprovalGrantMode, _ credentials: [String: String]?) async -> Bool

    var body: some View {
        let summary = MarbleDecisionWords.approvalSummary(approval)
        let flow = MarbleApprovalFlow.flow(for: approval)
        VStack(alignment: .leading, spacing: 8) {
            if case .browserApproval(let origin) = flow {
                let host = origin.flatMap { URLComponents(string: $0)?.host }
                let fallback = approval.category.map {
                    MarbleNeedsYouPresentation.sentence(
                        category: $0,
                        detail: approval.detail,
                        origin: approval.signIn?.origin
                    )
                } ?? summary.action
                let prompt = host.map { "Sign in to \($0)?" } ?? fallback
                Label(prompt, systemImage: "globe")
                    .font(MarbleFont.headline)
                    .foregroundStyle(MarbleTheme.ink)
            } else if let category = approval.category {
                HStack(alignment: .top, spacing: 10) {
                    MarbleAvatar(
                        agent: MarbleAgent(agentName: store.agentName(forConversation: approval.conversationId) ?? "Marble")
                            ?? .marble,
                        mood: .thinking,
                        size: .list,
                        surface: .card,
                        isActive: false
                    )
                    VStack(alignment: .leading, spacing: 4) {
                        Text(store.agentName(forConversation: approval.conversationId) ?? "Marble")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(MarbleTheme.tint)
                        Text(MarbleNeedsYouPresentation.sentence(
                            category: category,
                            detail: approval.detail,
                            origin: approval.signIn?.origin
                        ))
                            .font(MarbleFont.body)
                            .foregroundStyle(MarbleTheme.ink)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .accessibilityElement(children: .combine)
            } else {
                VStack(alignment: .leading, spacing: 4) {
                Label(summary.action, systemImage: "checkmark.shield")
                    .font(MarbleFont.headline)
                    .foregroundStyle(MarbleTheme.ink)
                if let path = summary.path {
                    Text(path)
                        .font(MarbleFont.body)
                        .foregroundStyle(MarbleTheme.ink)
                        .textSelection(.enabled)
                }
                if let preview = summary.preview {
                    Text(preview)
                        .font(.footnote.monospaced())
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(3)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(8)
                        .background(MarbleTheme.wash, in: RoundedRectangle(cornerRadius: 8))
                }
                if summary.fullChange != nil {
                    Button("Show full change") {
                        if let content = summary.fullChange { sheet = .fullChange(content) }
                    }
                        .font(.footnote.weight(.semibold))
                }
                }
            }
            if let reason = approval.reason, !reason.isEmpty {
                Text(reason)
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let conflict = approval.conflict, !conflict.isEmpty {
                Label(conflict, systemImage: "exclamationmark.triangle")
                    .font(.footnote)
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if sending {
                ProgressView()
                    .frame(maxWidth: .infinity, minHeight: 44)
            } else {
                MarbleAdaptiveRow { actions }
            }
        }
        .padding(MarbleSurfaceMetrics.rowInset)
        .frame(maxWidth: .infinity, alignment: .leading)
        .marbleCard()
        .sheet(item: $sheet) { destination in
            switch destination {
            case .fullChange(let content):
                NavigationStack {
                    ScrollView {
                        ScrollView(.horizontal) {
                            Text(content)
                                .font(.body.monospaced())
                                .textSelection(.enabled)
                                .accessibilityIdentifier("approval.fullChange")
                                .fixedSize(horizontal: true, vertical: true)
                                .padding(MarbleSurfaceMetrics.rowInset)
                        }
                        .accessibilityIdentifier("approval.codeScroll")
                        .frame(maxWidth: .infinity)
                        .marbleCard()
                        .clipShape(RoundedRectangle(cornerRadius: MarbleSurfaceMetrics.cardRadius))
                        .padding(MarbleSurfaceMetrics.pageMargin)
                    }
                    .defaultScrollAnchor(.topLeading, for: .alignment)
                    .marbleFormBackground()
                    .navigationTitle(summary.path ?? "Full change")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar { Button("Done") { sheet = nil } }
                }
                .marbleSheetSurface()
            case .browserSignIn(let remember):
                if let signIn = approval.signIn {
                    MarbleBrowserSignInSheet(signIn: signIn) { credentials in
                        let succeeded = await onDecision(true, remember ? .always : .once, credentials)
                        if succeeded { sheet = nil }
                        return succeeded
                    }
                }
            }
        }
    }

    @ViewBuilder private var actions: some View {
        switch MarbleApprovalFlow.flow(for: approval) {
        case .browserSignIn:
            needsYouActions(category: approval.category ?? .signIn) {
                sheet = .browserSignIn(remember: false)
            }
        case .browserApproval:
            grantDecisionButtons(allowTitle: "Allow once", prominent: true)
        case .desktopSignIn:
            needsYouActions(category: approval.category ?? .signIn) { decide(true, .once) }
        case .needsYou(let category):
            if category == .desktopControl {
                grantDecisionButtons(allowTitle: "Allow", prominent: true)
            } else {
                needsYouActions(category: category) { decide(true, .once) }
            }
        case .ordinary where approval.category == .signIn:
            MarbleInlineButton(title: "Allow once", prominent: true, expands: true) { decide(true, .once) }
            MarbleInlineButton(title: "Deny", expands: true) { decide(false, .once) }
        case .ordinary:
            grantDecisionButtons(allowTitle: "Allow once", prominent: true)
        }
    }

    @ViewBuilder private func needsYouActions(
        category: MarbleNeedsYouCategory,
        mainAction: @escaping () -> Void
    ) -> some View {
        let presentation = MarbleNeedsYouPresentation.actions(category: category, detail: approval.detail)
        MarbleAdaptiveRow {
            Button(presentation.main, role: presentation.mainIsDestructive ? .destructive : nil) {
                mainAction()
            }
            .buttonStyle(.borderedProminent)
            .frame(minHeight: 44)
            Button(presentation.secondary) { decide(false, .once) }
                .buttonStyle(.plain)
                .frame(minHeight: 44)
        }
    }

    @ViewBuilder private func grantDecisionButtons(allowTitle: LocalizedStringKey, prominent: Bool) -> some View {
        MarbleInlineButton(title: "Deny", role: .destructive, expands: true) { decide(false, .once) }
        if approval.rememberable {
            MarbleInlineButton(title: "This session", expands: true) { decide(true, .session) }
            MarbleInlineButton(title: "Always allow", expands: true) { decide(true, .always) }
        }
        MarbleInlineButton(title: allowTitle, prominent: prominent, expands: true) { decide(true, .once) }
    }

    private func decide(_ allow: Bool, _ grantMode: MarbleApprovalGrantMode) {
        guard !sending else { return }
        if allow, MarbleApprovalFlow.flow(for: approval) == .browserSignIn {
            sheet = .browserSignIn(remember: grantMode == .always)
            return
        }
        sending = true
        Task {
            if !(await onDecision(allow, grantMode, nil)) { sending = false }
        }
    }
}

private enum ApprovalCardSheet: Identifiable {
    case fullChange(String)
    case browserSignIn(remember: Bool)

    var id: String {
        switch self {
        case .fullChange: "full-change"
        case .browserSignIn: "browser-sign-in"
        }
    }
}

private struct MarbleBrowserSignInSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var values: [String: String] = [:]
    @State private var sending = false
    let signIn: MarbleApprovalSignIn
    let onSubmit: ([String: String]) async -> Bool

    var body: some View {
        NavigationStack {
            Form {
                if let origin = signIn.origin, !origin.isEmpty {
                    Text(origin)
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                }
                ForEach(signIn.fields, id: \.id) { field in
                    fieldInput(field)
                }
                if signIn.fields.isEmpty {
                    Text("This sign-in request has no fields.")
                        .foregroundStyle(MarbleTheme.muted)
                }
            }
            .marbleFormBackground()
            .navigationTitle("Sign in")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    if sending {
                        ProgressView()
                    } else {
                        Button("Continue", action: submit)
                            .disabled(signIn.fields.isEmpty)
                    }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .marbleSheetSurface()
        .onDisappear { values.removeAll(keepingCapacity: false) }
    }

    @ViewBuilder
    private func fieldInput(_ field: MarbleApprovalSignIn.Field) -> some View {
        let binding = Binding(
            get: { values[field.id] ?? "" },
            set: { values[field.id] = $0 }
        )
        if field.secret {
            if field.label.localizedCaseInsensitiveContains("code") {
                SecureField(field.label, text: binding).textContentType(.oneTimeCode)
            } else if isUsername(field.label) {
                SecureField(field.label, text: binding).textContentType(.username)
            } else {
                SecureField(field.label, text: binding)
            }
        } else if field.label.localizedCaseInsensitiveContains("code") {
            TextField(field.label, text: binding).textContentType(.oneTimeCode)
        } else if isUsername(field.label) {
            TextField(field.label, text: binding).textContentType(.username)
        } else {
            TextField(field.label, text: binding)
        }
    }

    private func isUsername(_ label: String) -> Bool {
        let value = label.lowercased()
        return value.contains("username") || value.contains("user name")
            || value.contains("login") || value.contains("account")
    }

    private func submit() {
        guard !sending else { return }
        sending = true
        let credentials = values.filter { !$0.value.isEmpty }
        Task {
            if await onSubmit(credentials) {
                values.removeAll(keepingCapacity: false)
                dismiss()
            }
            sending = false
        }
    }
}

/// A14: Renders image thumbnails and file chips attached to a user message.
struct MarbleEntryAttachmentsStrip: View {
    @EnvironmentObject private var store: MarbleStore
    let attachments: [MarbleAttachment]
    /// Marble replies sit on the leading edge; the user's sends trail.
    var leading = false

    var body: some View {
        let count = MarbleAttachmentPresentation.gridColumnCount(attachments.count)
        let columns = Array(repeating: GridItem(.flexible(), spacing: 6), count: count)
        HStack {
            if !leading { Spacer(minLength: 32) }
            LazyVGrid(columns: columns, alignment: leading ? .leading : .trailing, spacing: 6) {
                ForEach(attachments, id: \.id) { item in
                    MarbleAttachmentPreviewItem(attachment: item)
                }
            }
            .frame(maxWidth: 440, alignment: leading ? .leading : .trailing)
            if leading { Spacer(minLength: 32) }
        }
    }
}

private struct MarbleAttachmentPreviewItem: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var image: UIImage?
    @State private var player: AVPlayer?
    @State private var previewURL: URL?
    @State private var showsImage = false
    @State private var loading = false
    @State private var imageLoading = false
    @State private var imageLoadGeneration = 0
    @State private var imageUnavailable = false
    @State private var quickLookTask: Task<Void, Never>?
    let attachment: MarbleAttachment

    var body: some View {
        let displayImage = image ?? (attachment.isImage ? store.cachedAttachmentImage(id: attachment.id) : nil)
        Group {
            if attachment.isChart {
                MarbleChartAttachment(attachment: attachment) { fileChip }
            } else if attachment.isImage {
                // The Retry button must not sit inside the thumbnail button: a
                // disabled outer button swallows every tap in its label.
                Group {
                    if let displayImage {
                        Button { showsImage = true } label: {
                            Image(uiImage: displayImage)
                                .resizable()
                                .scaledToFill()
                                .frame(maxWidth: .infinity)
                                .frame(height: 150)
                                .clipped()
                                .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    } else if imageLoading {
                        ProgressView().frame(maxWidth: .infinity).frame(height: 110)
                    } else {
                        VStack(spacing: 8) {
                            fileChip
                            HStack(spacing: 5) {
                                Text(imageUnavailable ? "Image unavailable" : "Image not loaded")
                                    .font(.caption)
                                    .foregroundStyle(MarbleTheme.muted)
                                Spacer()
                                Button("Retry") { Task { await loadImage() } }
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(MarbleTheme.tint)
                                    .disabled(imageLoading)
                            }
                            .padding(.horizontal, 3)
                        }
                    }
                }
                .accessibilityLabel("Open image \(attachment.name)")
                .fullScreenCover(isPresented: $showsImage) {
                    if let displayImage {
                        NavigationStack {
                            MagnifiableAttachmentImage(image: displayImage)
                                .background(.black)
                                .toolbar {
                                    ToolbarItem(placement: .confirmationAction) {
                                        Button("Done") { showsImage = false }
                                    }
                                }
                        }
                        .preferredColorScheme(.dark)
                    }
                }
            } else if attachment.isVideo {
                Group {
                    if let player {
                        VideoPlayer(player: player)
                            .frame(maxWidth: .infinity)
                            .frame(height: 190)
                            .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    } else {
                        fileChip
                    }
                }
                .task(id: attachment.id) { await loadVideo() }
            } else {
                Button {
                    quickLookTask?.cancel()
                    quickLookTask = Task { await prepareQuickLook() }
                } label: { fileChip }
                    .buttonStyle(.plain)
                    .disabled(loading)
                    .quickLookPreview($previewURL)
            }
        }
        .task(id: attachment.id) {
            guard attachment.isImage else { return }
            await loadImage()
        }
        .onChange(of: previewURL) { oldValue, newValue in
            if oldValue != nil, newValue == nil {
                MarbleAttachmentTemporaryFile.remove(id: attachment.id)
            }
        }
        .onDisappear {
            quickLookTask?.cancel()
            quickLookTask = nil
            tearDownVideo()
        }
    }

    private var fileChip: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: attachment.isImage ? "photo" : attachment.isVideo ? "video" : "doc.fill")
                .font(.caption)
                .foregroundStyle(MarbleTheme.tint)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 2) {
                Text(attachment.name)
                    .font(MarbleFont.captionMedium)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
                Text("\(MarbleAttachmentPresentation.fileType(name: attachment.name, mediaType: attachment.mediaType)) · \(MarbleAttachmentPresentation.fileSize(attachment.sizeBytes))")
                    .font(.caption2)
                    .foregroundStyle(MarbleTheme.muted)
            }
            Spacer(minLength: 0)
            if loading { ProgressView().controlSize(.small) }
        }
        .padding(10)
        .frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
        .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(MarbleTheme.line, lineWidth: 0.5))
        .accessibilityLabel(MarbleAttachmentPresentation.chipText(
            name: attachment.name, mediaType: attachment.mediaType, sizeBytes: attachment.sizeBytes
        ))
    }

    private func prepareQuickLook() async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            let data = try await store.loadAttachmentData(attachment)
            guard !Task.isCancelled else { return }
            let url = try MarbleAttachmentTemporaryFile.write(data, name: attachment.name, id: attachment.id)
            guard !Task.isCancelled else {
                MarbleAttachmentTemporaryFile.remove(id: attachment.id)
                return
            }
            previewURL = url
        } catch is CancellationError {
        } catch {
            store.presentError(error)
        }
    }

    private func loadImage() async {
        if image == nil {
            image = store.cachedAttachmentImage(id: attachment.id)
        }
        guard image == nil else {
            imageLoading = false
            imageUnavailable = false
            return
        }
        imageLoadGeneration += 1
        let generation = imageLoadGeneration
        imageLoading = true
        imageUnavailable = false
        defer {
            if imageLoadGeneration == generation { imageLoading = false }
        }
        do {
            let loaded = try await store.loadAttachmentImage(attachment)
            // A cancelled layout task must not throw away the shared completed
            // fetch: if this cell is still visible, the image applies now; if it
            // is gone, the cache hands the same image to the next appearance.
            image = loaded ?? store.cachedAttachmentImage(id: attachment.id)
            imageUnavailable = image == nil
        } catch is CancellationError {
            // The shared store fetch continues independently. A restarted task
            // joins it; this cancelled waiter simply leaves the current state as-is.
        } catch {
            image = store.cachedAttachmentImage(id: attachment.id)
            imageUnavailable = image == nil
        }
    }

    private func loadVideo() async {
        guard player == nil else { return }
        do {
            let data = try await store.loadAttachmentData(attachment)
            guard !Task.isCancelled else { return }
            let url = try MarbleAttachmentTemporaryFile.write(data, name: attachment.name, id: attachment.id)
            guard !Task.isCancelled else {
                MarbleAttachmentTemporaryFile.remove(id: attachment.id)
                return
            }
            let loadedPlayer = AVPlayer(url: url)
            player = loadedPlayer
            loadedPlayer.play()
        } catch is CancellationError {
        } catch {
            store.presentError(error)
        }
    }

    private func tearDownVideo() {
        player?.pause()
        player?.replaceCurrentItem(with: nil)
        player = nil
        if attachment.isVideo { MarbleAttachmentTemporaryFile.remove(id: attachment.id) }
    }
}

private struct MagnifiableAttachmentImage: View {
    let image: UIImage
    @State private var scale: CGFloat = 1
    @State private var previousScale: CGFloat = 1

    var body: some View {
        Image(uiImage: image)
            .resizable()
            .scaledToFit()
            .scaleEffect(scale)
            .gesture(MagnificationGesture()
                .onChanged { scale = min(max(previousScale * $0, 1), 5) }
                .onEnded { _ in previousScale = scale })
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .accessibilityLabel("Zoomable attachment")
    }
}

private enum MarbleAttachmentTemporaryFile {
    private static var directory: URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("marble-attachments", isDirectory: true)
    }

    static func write(_ data: Data, name: String, id: String) throws -> URL {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let key = Data(id.utf8).base64EncodedString()
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "=", with: "")
        let rawExtension = (name as NSString).pathExtension
        let ext = rawExtension.unicodeScalars.allSatisfy(CharacterSet.alphanumerics.contains)
            ? rawExtension : "dat"
        let url = directory.appendingPathComponent(key).appendingPathExtension(ext.isEmpty ? "dat" : ext)
        if FileManager.default.fileExists(atPath: url.path) { return url }
        try data.write(to: url, options: .atomic)
        return url
    }

    static func remove(id: String) {
        let key = Data(id.utf8).base64EncodedString()
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "=", with: "")
        guard let files = try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
        else { return }
        for file in files where file.deletingPathExtension().lastPathComponent == key {
            try? FileManager.default.removeItem(at: file)
        }
    }
}

private struct MarbleAttachmentThumbnail<Fallback: View>: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var image: UIImage?
    let attachment: MarbleAttachment
    @ViewBuilder let fallback: () -> Fallback

    private func fittedSize(for size: CGSize) -> CGSize {
        let maxWidth: CGFloat = 220
        let maxHeight: CGFloat = 220
        guard size.width > 0, size.height > 0 else {
            return CGSize(width: 160, height: 120)
        }
        let scale = min(maxWidth / size.width, maxHeight / size.height, 1)
        let scaledW = size.width * scale
        let scaledH = size.height * scale
        let minLongEdge: CGFloat = 96
        let longEdge = max(scaledW, scaledH)
        if longEdge < minLongEdge {
            let up = min(minLongEdge / longEdge, maxWidth / size.width, maxHeight / size.height)
            return CGSize(width: round(size.width * up), height: round(size.height * up))
        }
        return CGSize(width: round(scaledW), height: round(scaledH))
    }

    var body: some View {
        Group {
            if let image = image ?? store.cachedAttachmentImage(id: attachment.id) {
                let fitted = fittedSize(for: image.size)
                Image(uiImage: image)
                    .resizable()
                    .scaledToFill()
                    .frame(width: fitted.width, height: fitted.height)
                    .clipped()
                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .strokeBorder(MarbleTheme.line, lineWidth: 0.5)
                    )
                    .accessibilityLabel(attachment.name)
                    .accessibilityIdentifier("transcript.attachment-image")
            } else {
                fallback()
            }
        }
        .task(id: attachment.id) {
            if image == nil {
                image = store.cachedAttachmentImage(id: attachment.id)
            }
            guard image == nil else { return }
            if let loaded = try? await store.loadAttachmentImage(attachment) {
                image = loaded
            }
        }
    }
}

private struct MarbleCameraPicker: UIViewControllerRepresentable {
    var onCapture: (UIImage) -> Void
    @Environment(\.dismiss) private var dismiss

    func makeCoordinator() -> Coordinator {
        Coordinator(onCapture: onCapture, dismiss: dismiss)
    }

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ uiViewController: UIImagePickerController, context: Context) {}

    final class Coordinator: NSObject, UINavigationControllerDelegate, UIImagePickerControllerDelegate {
        let onCapture: (UIImage) -> Void
        let dismiss: DismissAction

        init(onCapture: @escaping (UIImage) -> Void, dismiss: DismissAction) {
            self.onCapture = onCapture
            self.dismiss = dismiss
        }

        func imagePickerController(
            _ picker: UIImagePickerController,
            didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
        ) {
            if let image = info[.originalImage] as? UIImage {
                onCapture(image)
            }
            dismiss()
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
            dismiss()
        }
    }
}

extension MarbleAttachment {
    /// A chart a Marble made with `glass.chart.create`.
    var isChart: Bool { name.hasSuffix(".glass-chart.json") }
}

/// The validated chart spec the host stores for `glass.chart.create`.
struct MarbleChartSpec: Decodable, Equatable {
    struct Point: Decodable, Equatable {
        var x: String
        var y: Double
    }
    struct Series: Decodable, Equatable {
        var name: String
        var points: [Point]
    }
    var kind: String
    var title: String
    var series: [Series]
}

/// Renders a Marble's chart natively with Swift Charts.
private struct MarbleChartAttachment<Fallback: View>: View {
    @EnvironmentObject private var store: MarbleStore
    let attachment: MarbleAttachment
    @ViewBuilder let fallback: () -> Fallback
    @State private var spec: MarbleChartSpec?
    @State private var failed = false

    var body: some View {
        Group {
            if let spec = spec ?? MarbleChartSpecCache.specs[attachment.id] {
                VStack(alignment: .leading, spacing: 8) {
                    if !spec.title.isEmpty {
                        Text(spec.title)
                            .font(MarbleFont.footnoteSemibold)
                            .foregroundStyle(MarbleTheme.ink)
                    }
                    chart(spec)
                        .frame(height: 180)
                }
                .padding(12)
                .frame(maxWidth: 320, alignment: .leading)
                .background(MarbleTheme.wash, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .accessibilityElement(children: .contain)
                .accessibilityLabel(spec.title.isEmpty ? "Chart" : "Chart: \(spec.title)")
                .accessibilityIdentifier("transcript.attachment-chart")
            } else if failed {
                fallback()
            } else {
                ProgressView()
                    .frame(width: 160, height: 120)
            }
        }
        .task(id: attachment.id) {
            guard MarbleChartSpecCache.specs[attachment.id] == nil else { return }
            do {
                let data = try await store.loadAttachmentData(attachment)
                let decoded = try JSONDecoder().decode(MarbleChartSpec.self, from: data)
                MarbleChartSpecCache.specs[attachment.id] = decoded
                spec = decoded
            } catch {
                failed = true
            }
        }
    }

    @ViewBuilder
    private func chart(_ spec: MarbleChartSpec) -> some View {
        let rows = spec.series.flatMap { series in series.points.map { (series.name, $0) } }
        let indexed = Array(rows.enumerated())
        Chart(indexed, id: \.offset) { item in
            let (name, point) = item.element
            switch spec.kind {
            case "line":
                LineMark(x: .value("X", point.x), y: .value("Y", point.y))
                    .foregroundStyle(by: .value("Series", name))
                PointMark(x: .value("X", point.x), y: .value("Y", point.y))
                    .foregroundStyle(by: .value("Series", name))
            case "pie":
                SectorMark(angle: .value("Y", point.y), innerRadius: .ratio(0.5))
                    .foregroundStyle(by: .value("X", point.x))
            default:
                BarMark(x: .value("X", point.x), y: .value("Y", point.y))
                    .foregroundStyle(by: .value("Series", name))
            }
        }
        .chartForegroundStyleScale(range: MarbleChartPalette.colors)
    }
}

/// A lazy transcript row is rebuilt each time it scrolls back into view. Keep
/// decoded charts so the row returns at its settled height, not the loader's.
@MainActor private enum MarbleChartSpecCache {
    static var specs: [String: MarbleChartSpec] = [:]
}

private enum MarbleChartPalette {
    static let colors: [Color] = [0, 1, 2, 3, 4, 5].map { index in
        MarbleTheme.marble(hue: MarbleSpeakerStyle.defaultHue + index * 47, brightness: 0.55)
    }
}
