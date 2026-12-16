import SwiftUI

/// Match a human-action item to the chat a person is watching. New hosts send
/// normalized user-facing conversation metadata; the engine-session fallbacks
/// keep older or partially populated events visible instead of swallowing them.
enum MarbleChatActionMatching {
    static func threadHint(in conversationId: String?) -> String? {
        guard let conversationId else { return nil }
        for prefix in ["everyone-session-", "ticket-session-"] {
            guard conversationId.hasPrefix(prefix) else { continue }
            let rest = String(conversationId.dropFirst(prefix.count))
            guard let divider = rest.range(of: "__") else { continue }
            let thread = String(rest[..<divider.lowerBound])
            if !thread.isEmpty, thread != "lobby" { return thread }
        }
        return nil
    }

    static func matches(
        itemConversation: String?,
        itemThread: String?,
        surfaceConversation: String?,
        surfaceThread: String?
    ) -> Bool {
        let rawItemConversation = itemConversation?.trimmingCharacters(in: .whitespacesAndNewlines)
        let itemConversation = rawItemConversation ?? ""
        let surfaceConversation = surfaceConversation?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let explicitThread = itemThread?.isEmpty == false
        let hintedThread = explicitThread ? itemThread : threadHint(in: itemConversation)
        if let hintedThread, !hintedThread.isEmpty, hintedThread != surfaceThread {
            let legacyEveryoneFallback = !explicitThread
                && surfaceConversation == everyoneConversationId
                && itemConversation.hasPrefix("everyone-session-")
            let legacyGroupFallback = !explicitThread
                && surfaceConversation == marbleGroupConversationId
                && (itemConversation.hasPrefix("everyone-session-group-thread-")
                    || itemConversation.hasPrefix("ticket-session-group-thread-"))
            if !legacyEveryoneFallback && !legacyGroupFallback { return false }
        }
        if surfaceThread?.isEmpty == false, hintedThread?.isEmpty != false, !itemConversation.isEmpty {
            return false
        }
        guard rawItemConversation != nil else { return true }
        guard !itemConversation.isEmpty else { return true }
        if let hintedThread, !hintedThread.isEmpty, hintedThread == surfaceThread,
           explicitThread || itemConversation.hasPrefix("everyone-session-") || itemConversation.hasPrefix("ticket-session-") {
            return true
        }
        guard !surfaceConversation.isEmpty else { return false }
        if itemConversation == surfaceConversation { return true }
        if surfaceConversation == everyoneConversationId,
           itemConversation.hasPrefix("everyone-session-") || itemConversation.hasPrefix("ticket-session-") {
            return true
        }
        if surfaceConversation == marbleGroupConversationId,
           itemConversation.hasPrefix("everyone-session-group-thread-")
            || itemConversation.hasPrefix("ticket-session-group-thread-") {
            return true
        }
        return false
    }

    static func approval(
        _ approval: MarbleApproval,
        surfaceConversation: String?,
        surfaceThread: String?
    ) -> Bool {
        matches(
            itemConversation: approval.conversationId ?? approval.engineConversationId,
            itemThread: approval.threadId,
            surfaceConversation: surfaceConversation,
            surfaceThread: surfaceThread
        )
    }

    static func humanInput(
        _ request: MarbleHumanInputRequest,
        surfaceConversation: String?,
        surfaceThread: String?
    ) -> Bool {
        matches(
            itemConversation: request.conversationId ?? request.engineConversationId,
            itemThread: request.threadId,
            surfaceConversation: surfaceConversation,
            surfaceThread: surfaceThread
        )
    }
}

/// Inline human-action footer shared by every chat surface. Rendering all open
/// items in the chat keeps Activity in sync through the same store state while
/// avoiding modal sheets that can cover or swallow the active conversation.
struct MarbleInlineNeedsYou: View {
    @EnvironmentObject private var store: MarbleStore

    let conversationId: String?
    let threadId: String?
    let entries: [MarbleEntry]

    @State private var approvalFailureCounts: [String: Int] = [:]
    @State private var approvalFailureNotes: [String: String] = [:]
    @State private var showsDesktop = false
    @State private var desktopSignInNote = false
    @State private var memoryConsent: MarbleMemoryConsent?
    @State private var pendingMemoryGrant: (requestId: String, factId: String)?

    init(conversationId: String?, threadId: String? = nil, entries: [MarbleEntry] = []) {
        self.conversationId = conversationId
        self.threadId = threadId
        self.entries = entries
    }

    private var approvals: [MarbleApproval] {
        store.state.approvals.filter {
            MarbleChatActionMatching.approval(
                $0, surfaceConversation: conversationId, surfaceThread: threadId
            )
        }
    }

    /// Contract-native sign-in and send-confirmation actions own their own
    /// interactive cards. When a compatibility approval object describes the
    /// same request, hide that duplicate backing row rather than rendering two
    /// pending cards for one action.
    private var customTranscriptApprovalIDs: Set<String> {
        var ids: Set<String> = []
        for action in entries.compactMap(\.humanAction) where action.isPending {
            let custom = (action.kind == "sendConfirmation" && action.channelDraftId != nil)
                || (action.kind == "signInHandoff" && action.signInHandoffId != nil)
            guard custom, let approval = backingApproval(for: action) else { continue }
            ids.insert(approval.id)
        }
        return ids
    }

    private var visibleApprovals: [MarbleApproval] {
        let hidden = customTranscriptApprovalIDs
        return approvals.filter { !hidden.contains($0.id) }
    }

    private var humanInputRequests: [MarbleHumanInputRequest] {
        store.humanInputRequests.filter {
            MarbleChatActionMatching.humanInput(
                $0, surfaceConversation: conversationId, surfaceThread: threadId
            )
        }
    }

    private var memorySuggestions: [MarbleMemorySuggestion] {
        store.memory.suggestions.filter { suggestion in
            MarbleChatActionMatching.matches(
                itemConversation: suggestion.conversationId,
                itemThread: suggestion.threadId,
                surfaceConversation: conversationId,
                surfaceThread: threadId
            )
        }
    }

    private var memoryConsents: [MarbleMemoryConsent] {
        (store.memory.consentRequests ?? []).filter { consent in
            if !consent.threadId.isEmpty {
                return consent.threadId == threadId
            }
            if MarbleChatActionMatching.matches(
                itemConversation: consent.conversationId,
                itemThread: nil,
                surfaceConversation: conversationId,
                surfaceThread: threadId
            ) {
                return true
            }
            guard let task = store.state.tasks.first(where: { $0.id == consent.taskId }) else {
                return false
            }
            return MarbleChatActionMatching.matches(
                itemConversation: task.conversationId,
                itemThread: nil,
                surfaceConversation: conversationId,
                surfaceThread: threadId
            )
        }
    }

    private var memoryPruning: [MarblePruningProposal] {
        (store.memory.pruningProposals ?? []).filter { proposal in
            if MarbleChatActionMatching.matches(
                itemConversation: proposal.conversationId,
                itemThread: proposal.threadId,
                surfaceConversation: conversationId,
                surfaceThread: threadId
            ) {
                return true
            }
            guard let task = store.state.tasks.first(where: { $0.id == proposal.taskId }) else {
                return false
            }
            return MarbleChatActionMatching.matches(
                itemConversation: task.conversationId,
                itemThread: proposal.threadId,
                surfaceConversation: conversationId,
                surfaceThread: threadId
            )
        }
    }

    private var desktopStatus: MarbleDesktopStatus? {
        store.desktopControl(for: conversationId, threadId: threadId)
    }

    private var pendingTranscriptActions: [MarbleHumanAction] {
        var seen: Set<String> = []
        let sendApprovals = visibleApprovals.filter { $0.tool == "glass.channel.send" || $0.tool.hasSuffix(".channel.send") }.count
        let signInApprovals = visibleApprovals.filter { $0.signIn != nil }.count
        let ordinaryApprovals = visibleApprovals.filter {
            $0.signIn == nil && $0.tool != "glass.channel.send" && !$0.tool.hasSuffix(".channel.send")
        }.count
        var representedLiveCounts: [String: Int] = [
            "question": humanInputRequests.filter(\.isQuestion).count,
            "secret": humanInputRequests.filter { !$0.isQuestion }.count,
            "approval": ordinaryApprovals,
            "sendConfirmation": sendApprovals,
            "memoryConsent": unbackedMemoryConsents.count + unbackedMemoryPruning.count,
            "signInHandoff": signInApprovals,
            "desktopControl": desktopStatus?.available == true && desktopStatus?.visibleHolder != nil ? 1 : 0,
        ]
        let candidates = entries.compactMap(\.humanAction).filter { action in
            guard action.isPending, MarbleHumanAction.transcriptKinds.contains(action.kind) else { return false }
            let entity = action.kind == "signInHandoff"
                ? action.signInHandoffId
                : action.connectorOAuthId ?? action.connectorId
            guard seen.insert("\(action.kind)-\(entity ?? action.id)").inserted else { return false }
            if action.kind == "signInHandoff",
               let handoffId = action.signInHandoffId {
                if let handoff = store.signInHandoff(id: handoffId), !handoff.isCurrentlyOpen {
                    return false
                }
                if store.signInHandoffsLoaded && store.signInHandoff(id: handoffId) == nil {
                    return false
                }
            }
            if action.kind == "connectorOAuth",
               let connectorId = action.connectorId ?? action.connectorOAuthFlow?.connectorId,
               let connector = store.connectors.first(where: { $0.id == connectorId }) {
                if connector.auth.status == "connected" { return false }
                if store.connectorsLoaded,
                   action.connectorOAuthId != nil,
                   connector.auth.status != "pending" {
                    return false
                }
            }
            return true
        }

        var unmatched: [MarbleHumanAction] = []
        for action in candidates {
            let exactlyRepresented: Bool
            switch action.kind {
            case "approval":
                exactlyRepresented = backingApproval(for: action) != nil
            case "sendConfirmation":
                exactlyRepresented = action.channelDraftId == nil && backingApproval(for: action) != nil
            case "signInHandoff":
                exactlyRepresented = action.signInHandoffId == nil && backingApproval(for: action) != nil
            case "question", "secret":
                exactlyRepresented = backingHumanInput(for: action) != nil
            case "memoryConsent":
                // Durable memory rows are canonical. A matching backing object
                // specializes the row below instead of suppressing it here.
                exactlyRepresented = false
            case "desktopControl":
                exactlyRepresented = desktopStatus?.available == true && desktopStatus?.visibleHolder != nil
            default:
                exactlyRepresented = false
            }
            if exactlyRepresented {
                if let count = representedLiveCounts[action.kind], count > 0 {
                    representedLiveCounts[action.kind] = count - 1
                }
            } else {
                unmatched.append(action)
            }
        }

        return unmatched.filter { action in
            // Before the parity payload identifiers existed, the only safe
            // fallback was kind-count matching. Keep that compatibility path
            // only for actions with no recoverable identifier; an action whose
            // payload names a different request must remain visible rather than
            // being mistaken for another pending request of the same kind.
            guard !actionHasPayloadIdentifier(action),
                  let represented = representedLiveCounts[action.kind], represented > 0 else { return true }
            representedLiveCounts[action.kind] = represented - 1
            return false
        }
    }

    private var hasActions: Bool {
        !visibleApprovals.isEmpty || !humanInputRequests.isEmpty || !memorySuggestions.isEmpty
            || !unbackedMemoryConsents.isEmpty || !unbackedMemoryPruning.isEmpty
            || (desktopStatus?.available == true && desktopStatus?.visibleHolder != nil)
            || !pendingTranscriptActions.isEmpty
    }

    var body: some View {
        VStack(spacing: 10) {
            approvalRows
            humanInputRows
            transcriptActionRows
            memoryRows
            desktopRow
        }
        .padding(.vertical, hasActions ? 4 : 0)
        .fullScreenCover(isPresented: $showsDesktop, onDismiss: { desktopSignInNote = false }) {
            MarbleDesktopLiveView(conversationId: conversationId, threadId: threadId, signInNote: desktopSignInNote)
                .environmentObject(store)
        }
        .sheet(item: $memoryConsent, onDismiss: grantMemoryAccess) { request in
            MarbleMemoryConsentPicker(request: request) { factId in
                pendingMemoryGrant = (request.id, factId)
                memoryConsent = nil
            }
            .marbleSheetSurface()
        }
        .task(id: [conversationId ?? "", threadId ?? ""]) {
            if conversationId != nil {
                await store.refreshDesktopStatus(for: conversationId)
            }
        }
        .onChange(of: (conversationId ?? "") + "\u{0}" + (threadId ?? "")) {
            approvalFailureCounts = [:]
            approvalFailureNotes = [:]
        }
    }

    @ViewBuilder private var approvalRows: some View {
        ForEach(visibleApprovals, id: \.id) { approval in
            approvalCardRow(approval)
        }
    }

    @ViewBuilder private func approvalCardRow(_ approval: MarbleApproval) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            ApprovalCard(approval: approval) { allow, grantMode, credentials in
                await decide(approval, allow: allow, grantMode: grantMode, credentials: credentials)
            }
            if let note = approvalFailureNotes[approval.id] {
                Text(note)
                    .font(.caption2)
                    .foregroundStyle(.orange)
            }
        }
        .id("approval-\(approval.id)")
    }

    @ViewBuilder private var humanInputRows: some View {
        ForEach(humanInputRequests, id: \.id) { request in
            humanInputCardRow(request)
        }
    }

    @ViewBuilder private func humanInputCardRow(_ request: MarbleHumanInputRequest) -> some View {
        Group {
            if request.isQuestion {
                MarbleHumanQuestionCard(request: request)
            } else {
                MarbleInlineSecretCard(request: request, agentName: requestAgentName(request)) { secret in
                    await answerSecret(request, secret: secret)
                }
            }
        }
        .id("approval-\(request.ticket)")
    }

    @ViewBuilder private var transcriptActionRows: some View {
        ForEach(pendingTranscriptActions, id: \.id) { action in
            if action.kind == "memoryConsent" {
                if let proposal = backingMemoryPruning(for: action) {
                    MarblePruningCard(proposal: proposal)
                } else if let consent = backingMemoryConsent(for: action) {
                    MemoryConsentInlineCard(
                        consent: consent,
                        ownerName: ownerName(consent.owner, agentId: consent.agentId, agentName: consent.agentName),
                        hasMemory: hasMemory(for: consent.owner),
                        chooseMemory: { memoryConsent = consent }
                    )
                } else {
                    PendingHumanActionCard(action: action)
                }
            } else if action.kind == "signInHandoff" {
                SignInHandoffInlineCard(action: action) {
                    desktopSignInNote = true
                    showsDesktop = true
                    Task { try? await store.setDesktopControl(.take, conversationId: conversationId, threadId: threadId) }
                }
            } else if action.kind == "connectorOAuth" {
                ConnectorOAuthInlineCard(action: action) {
                    desktopSignInNote = true
                    showsDesktop = true
                    Task { try? await store.setDesktopControl(.take, conversationId: conversationId, threadId: threadId) }
                }
            } else if action.kind == "desktopControl" {
                DesktopControlInlineCard(action: action) {
                    desktopSignInNote = false
                    showsDesktop = true
                }
            } else if action.kind == "sendConfirmation", let draftId = action.channelDraftId {
                SendConfirmationInlineCard(
                    action: action,
                    draftId: draftId,
                    conversationId: conversationId,
                    threadId: threadId
                )
            } else if let approval = backingApproval(for: action) {
                approvalCardRow(approval)
            } else if let request = backingHumanInput(for: action) {
                humanInputCardRow(request)
            } else {
                PendingHumanActionCard(action: action)
            }
        }
    }

    @ViewBuilder private var memoryRows: some View {
        ForEach(memorySuggestions, id: \.id) { suggestion in
            SuggestionCard(suggestion: suggestion)
        }
        ForEach(unbackedMemoryPruning, id: \.id) { proposal in
            MarblePruningCard(proposal: proposal)
        }
        ForEach(unbackedMemoryConsents, id: \.id) { consent in
            MemoryConsentInlineCard(
                consent: consent,
                ownerName: ownerName(consent.owner, agentId: consent.agentId, agentName: consent.agentName),
                hasMemory: hasMemory(for: consent.owner),
                chooseMemory: { memoryConsent = consent }
            )
        }
    }

    @ViewBuilder private var desktopRow: some View {
        if let desktopStatus, desktopStatus.available, desktopStatus.visibleHolder != nil {
            MarbleDesktopControlRow(status: desktopStatus) {
                desktopSignInNote = false
                showsDesktop = true
            }
        }
    }

    private func requestAgentName(_ request: MarbleHumanInputRequest) -> String {
        request.agentName
            ?? request.agentId.flatMap { id in store.prism.marbles.first { $0.id == id }?.name }
            ?? store.agentName(forConversation: request.conversationId)
            ?? "Marble"
    }

    private func ownerName(_ owner: String, agentId: String?, agentName: String?) -> String {
        agentName
            ?? agentId.flatMap { id in store.prism.marbles.first { $0.id == id }?.name }
            ?? store.prism.marbles.first { $0.id == owner }?.name
            ?? owner
    }

    private func hasMemory(for owner: String) -> Bool {
        store.memory.facts.contains { $0.owner == owner }
    }

    private func actionHasPayloadIdentifier(_ action: MarbleHumanAction) -> Bool {
        let keys: [String]
        switch action.kind {
        case "approval":
            keys = ["requestId", "approvalId", "approval", "request", "callId", "toolCallId", "toolCall", "id"]
        case "sendConfirmation":
            keys = ["draftId", "channelDraftId", "draft", "channelDraft", "draft_id", "requestId", "approvalId", "approval", "request", "callId", "toolCallId", "toolCall", "id"]
        case "signInHandoff":
            keys = ["handoffId", "signInHandoffId", "handoff", "signInHandoff", "handoff_id", "requestId", "approvalId", "approval", "request", "callId", "toolCallId", "toolCall", "id"]
        case "question", "secret":
            keys = ["ticket", "humanInputRequestId", "humanInputId", "humanInput", "requestId", "request", "questionId", "secretId", "id"]
        case "memoryConsent":
            keys = ["consentId", "memoryConsentId", "pruningId", "memoryConsent", "requestId", "request", "id"]
        default:
            keys = ["id", "requestId", "request", "oauthId", "connectorOAuthId", "handoffId", "signInHandoffId", "draftId", "channelDraftId"]
        }
        let hasPayloadKey = keys.contains { action.payload?.string([$0])?.isEmpty == false }
        guard action.kind == "memoryConsent", !hasPayloadKey else { return hasPayloadKey }
        return backingMemoryConsent(for: action) != nil || backingMemoryPruning(for: action) != nil
    }

    private func backingApproval(for action: MarbleHumanAction) -> MarbleApproval? {
        guard ["approval", "sendConfirmation", "signInHandoff"].contains(action.kind) else { return nil }
        let ids = marbleActionIdentifiers(
            action,
            keys: [
                "requestId", "approvalId", "approval", "request", "callId", "toolCallId", "toolCall", "id",
                "handoffId", "signInHandoffId", "handoff", "signInHandoff", "handoff_id",
                "draftId", "channelDraftId", "draft", "channelDraft", "draft_id",
            ]
        )
        let approvalKeys = [
            "requestId", "approvalId", "approval", "request", "callId", "toolCallId", "toolCall", "id",
            "handoffId", "signInHandoffId", "handoff", "signInHandoff", "handoff_id",
            "draftId", "channelDraftId", "draft", "channelDraft", "draft_id",
        ]
        return approvals.first { approval in
            if ids.contains(approval.requestId) || ids.contains(approval.callId) { return true }
            return approvalKeys.contains { key in
                guard let value = approval.arguments.string([key]) else { return false }
                return ids.contains(value)
            }
        }
    }

    private func backingHumanInput(for action: MarbleHumanAction) -> MarbleHumanInputRequest? {
        guard ["question", "secret"].contains(action.kind) else { return nil }
        let ids = marbleActionIdentifiers(
            action,
            keys: ["ticket", "humanInputRequestId", "humanInputId", "humanInput", "requestId", "request", "id"]
        )
        return humanInputRequests.first { ids.contains($0.ticket) }
    }

    private var transcriptMemoryActions: [MarbleHumanAction] {
        entries.compactMap(\.humanAction).filter { $0.kind == "memoryConsent" && $0.isPending }
    }

    private var transcriptBackedMemoryConsentIDs: Set<String> {
        Set(transcriptMemoryActions.compactMap { backingMemoryConsent(for: $0)?.id })
    }

    private var transcriptBackedMemoryPruningIDs: Set<String> {
        Set(transcriptMemoryActions.compactMap { backingMemoryPruning(for: $0)?.id })
    }

    private var unbackedMemoryConsents: [MarbleMemoryConsent] {
        memoryConsents.filter { !transcriptBackedMemoryConsentIDs.contains($0.id) }
    }

    private var unbackedMemoryPruning: [MarblePruningProposal] {
        memoryPruning.filter { !transcriptBackedMemoryPruningIDs.contains($0.id) }
    }

    private func memoryDecision(for action: MarbleHumanAction) -> String? {
        action.payload?.string(["decision"])
    }

    private func backingMemoryConsent(for action: MarbleHumanAction) -> MarbleMemoryConsent? {
        guard action.kind == "memoryConsent", memoryDecision(for: action) != "pruneMemory" else { return nil }
        let ids = marbleActionIdentifiers(
            action,
            keys: ["consentId", "memoryConsentId", "memoryConsent", "requestId", "request", "id"]
        )
        return (store.memory.consentRequests ?? []).first { ids.contains($0.id) }
    }

    private func backingMemoryPruning(for action: MarbleHumanAction) -> MarblePruningProposal? {
        guard action.kind == "memoryConsent", memoryDecision(for: action) != "shareMemory" else { return nil }
        let ids = marbleActionIdentifiers(
            action,
            keys: ["pruningId", "memoryConsentId", "memoryConsent", "requestId", "request", "id"]
        )
        return (store.memory.pruningProposals ?? []).first { ids.contains($0.id) }
    }

    private func answerSecret(_ request: MarbleHumanInputRequest, secret: String?) async -> String? {
        await store.answerHumanInput(request, secret: secret)
    }

    private func grantMemoryAccess() {
        guard let grant = pendingMemoryGrant else { return }
        pendingMemoryGrant = nil
        Task {
            await store.updateKnowledge(id: grant.requestId, .resolveConsent, .init(factId: grant.factId))
        }
    }

    private func decide(
        _ approval: MarbleApproval,
        allow: Bool,
        grantMode: MarbleApprovalGrantMode,
        credentials: [String: String]?
    ) async -> Bool {
        if allow, let flow = approval.signIn, flow.mode == .credentials {
            try? await Task.sleep(for: .seconds(1))
        }
        let failuresBefore = approvalFailureCounts[approval.id] ?? 0
        let outcome = await store.decide(approval, allow: allow, grantMode: grantMode, credentials: credentials)
        if !outcome.succeeded {
            approvalFailureCounts[approval.id] = failuresBefore + 1
            approvalFailureNotes[approval.id] = "The decision didn’t reach the host. Try again."
            return false
        }
        if !allow && outcome.grantCreated {
            approvalFailureNotes[approval.id] = "Granular grant created for the allowed parts"
        } else {
            approvalFailureNotes.removeValue(forKey: approval.id)
        }
        if allow, MarbleApprovalFlow.flow(for: approval).takesDesktopControl {
            try? await store.setDesktopControl(.take, conversationId: conversationId, threadId: threadId)
            desktopSignInNote = true
            showsDesktop = true
        }
        return true
    }
}

private func marbleActionIdentifiers(_ action: MarbleHumanAction, keys: [String]) -> [String] {
    var values: [String] = []
    for key in keys {
        if let value = action.payload?.string([key]), !values.contains(value) {
            values.append(value)
        }
    }
    if !values.contains(action.id) { values.append(action.id) }
    return values
}

private struct MemoryConsentInlineCard: View {
    @EnvironmentObject private var store: MarbleStore
    let consent: MarbleMemoryConsent
    let ownerName: String
    let hasMemory: Bool
    let chooseMemory: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(hasMemory ? "Use a private memory here?" : "No private memories available")
                .font(.subheadline.weight(.semibold))
            Text(hasMemory
                 ? "Only the memory you choose can be used in this chat."
                 : "\(ownerName) has no saved private memory to use here.")
                .font(.caption)
                .foregroundStyle(MarbleTheme.muted)
            HStack(spacing: 8) {
                Button(hasMemory ? "Not now" : "Dismiss") {
                    Task { await store.updateKnowledge(id: consent.id, .resolveConsent) }
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                if hasMemory {
                    Button("Choose memory", action: chooseMemory)
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }
}

private struct DesktopControlInlineCard: View {
    let action: MarbleHumanAction
    let openDesktop: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button(action: openDesktop) {
                MarbleDesktopThumbnail(width: nil, height: 150, cornerRadius: 10)
            }
            .buttonStyle(.plain)
            Text(action.displayTitle)
                .font(.subheadline.weight(.semibold))
            Text(action.body.isEmpty ? "Marble is waiting at the host desktop." : action.body)
                .font(.caption)
                .foregroundStyle(MarbleTheme.muted)
                .fixedSize(horizontal: false, vertical: true)
            Button("Open live desktop", action: openDesktop)
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("chat.desktopControl.card")
    }
}

private struct SendConfirmationInlineCard: View {
    @EnvironmentObject private var store: MarbleStore
    let action: MarbleHumanAction
    let draftId: String
    let conversationId: String?
    let threadId: String?
    @State private var working = false
    @State private var locallyResolved = false

    var body: some View {
        if locallyResolved {
            EmptyView()
        } else {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .top, spacing: 10) {
                    Image(systemName: "paperplane")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(.orange)
                        .frame(width: 22)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(action.displayTitle)
                            .font(.subheadline.weight(.semibold))
                        Text(action.body.isEmpty ? "Marble is waiting for confirmation to send." : action.body)
                            .font(.caption)
                            .foregroundStyle(MarbleTheme.muted)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                MarbleAdaptiveRow {
                    Button("Send") { decide(true) }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(working)
                    Button("Don’t send", role: .cancel) { decide(false) }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .disabled(working)
                }
                if let error = store.errorMessage {
                    Text(error)
                        .font(.caption2)
                        .foregroundStyle(MarbleTheme.problem)
                }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("chat.sendConfirmation.card")
        }
    }

    private func decide(_ approve: Bool) {
        guard !working else { return }
        working = true
        Task {
            let succeeded = await store.decideChannelDraft(
                id: draftId,
                approve: approve,
                conversationId: conversationId,
                threadId: threadId
            )
            working = false
            locallyResolved = succeeded
        }
    }
}

private struct PendingHumanActionCard: View {
    let action: MarbleHumanAction

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: icon)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(tint)
                .frame(width: 22)
            VStack(alignment: .leading, spacing: 4) {
                Text(action.displayTitle)
                    .font(.subheadline.weight(.semibold))
                Text(action.body.isEmpty ? fallbackBody : action.body)
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 8)
            Text("Pending")
                .font(.caption2.weight(.semibold))
                .foregroundStyle(.orange)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("chat.humanAction.pending")
    }

    private var icon: String {
        switch action.kind {
        case "question": return "questionmark.circle"
        case "approval": return "checkmark.shield"
        case "secret": return "key"
        case "memoryConsent": return "brain.head.profile"
        case "desktopControl": return "display"
        case "sendConfirmation": return "paperplane"
        default: return "person.crop.circle.badge.exclamationmark"
        }
    }

    private var tint: Color {
        switch action.kind {
        case "secret": return .purple
        case "approval", "sendConfirmation": return .orange
        default: return .blue
        }
    }

    private var fallbackBody: String {
        switch action.kind {
        case "question": return "Marble is waiting for an answer."
        case "approval": return "Marble is waiting for approval."
        case "secret": return "Marble is waiting for a secret."
        case "memoryConsent": return "Marble is waiting for permission to use memory."
        case "desktopControl": return "Marble is waiting for desktop control."
        case "sendConfirmation": return "Marble is waiting for confirmation to send."
        default: return "Marble is waiting for you."
        }
    }
}

private struct SignInHandoffInlineCard: View {
    @EnvironmentObject private var store: MarbleStore
    let action: MarbleHumanAction
    let openDesktop: () -> Void
    @State private var working = false
    @State private var locallyResolved = false

    private var handoffId: String? { action.signInHandoffId }
    private var handoff: MarbleSignInHandoff? {
        handoffId.flatMap { store.signInHandoff(id: $0) }
    }
    private var originHost: String? {
        guard var value = action.payload?.string(["origin", "site", "url"]) ?? handoff?.origin,
              !value.isEmpty else { return nil }
        if !value.contains("://") { value = "https://" + value }
        return URLComponents(string: value)?.host ?? "Site"
    }

    var body: some View {
        if locallyResolved || handoff?.isCurrentlyOpen == false {
            EmptyView()
        } else {
            VStack(alignment: .leading, spacing: 8) {
                Button(action: openDesktop) {
                    MarbleDesktopThumbnail(width: nil, height: 150, cornerRadius: 10)
                }
                .buttonStyle(.plain)
                Text(action.displayTitle)
                    .font(.subheadline.weight(.semibold))
                if !action.body.isEmpty {
                    Text(action.body)
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                } else {
                    Text("Sign in in the host browser. Marble cannot type passwords or one-time codes.")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                }
                if let originHost, !originHost.isEmpty {
                    Text(originHost)
                        .font(.caption.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(1)
                }
                MarbleAdaptiveRow {
                    Button("Open browser", action: openDesktop)
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    if let handoffId {
                        Button("I finished") {
                            finish(handoffId)
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .disabled(working)
                        Button("Cancel", role: .cancel) {
                            cancel(handoffId)
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .disabled(working)
                    }
                }
                if let error = store.signInHandoffsError {
                    Text(error)
                        .font(.caption2)
                        .foregroundStyle(MarbleTheme.problem)
                }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("chat.signInHandoff.card")
            .task {
                await store.loadSignInHandoffs()
                while !Task.isCancelled && handoff?.isCurrentlyOpen != false {
                    try? await Task.sleep(for: .seconds(10))
                    guard !Task.isCancelled else { return }
                    await store.loadSignInHandoffs()
                }
            }
        }
    }

    private func finish(_ id: String) {
        guard !working else { return }
        working = true
        Task {
            let succeeded = await store.completeSignInHandoff(id: id)
            working = false
            locallyResolved = succeeded
        }
    }

    private func cancel(_ id: String) {
        guard !working else { return }
        working = true
        Task {
            let succeeded = await store.cancelSignInHandoff(id: id)
            working = false
            locallyResolved = succeeded
        }
    }
}

private struct ConnectorOAuthInlineCard: View {
    @EnvironmentObject private var store: MarbleStore
    let action: MarbleHumanAction
    let openDesktop: () -> Void
    @State private var working = false
    @State private var locallyResolved = false
    @State private var oauthFlow: MarbleConnectorOAuth?

    private var connectorId: String? { action.connectorId ?? action.connectorOAuthFlow?.connectorId }
    private var oauthId: String? { action.connectorOAuthId ?? action.connectorOAuthFlow?.oauthId }
    private var connector: MarbleConnector? {
        connectorId.flatMap { id in store.connectors.first { $0.id == id } }
    }

    var body: some View {
        if locallyResolved || connector?.auth.status == "connected" {
            EmptyView()
        } else {
            VStack(alignment: .leading, spacing: 8) {
                Button(action: openDesktop) {
                    MarbleDesktopThumbnail(width: nil, height: 150, cornerRadius: 10)
                }
                .buttonStyle(.plain)
                Text(action.displayTitle)
                    .font(.subheadline.weight(.semibold))
                if !action.body.isEmpty {
                    Text(action.body)
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                } else {
                    Text("Authorize \(connector?.name ?? "the connector") in the host browser. Its token stays in the host vault.")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if let account = connector?.auth.account, !account.isEmpty {
                    Text(account)
                        .font(.caption.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(1)
                }
                MarbleAdaptiveRow {
                    Button("Open browser", action: openDesktop)
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    if connector != nil {
                        Button("Sign-in screen") {
                            startOAuth()
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(working)
                    }
                    Button("Check", systemImage: "arrow.clockwise") {
                        Task { await store.loadConnectors() }
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .labelStyle(.iconOnly)
                    if connectorId != nil, oauthId != nil {
                        Button("Cancel", role: .cancel) {
                            cancelOAuth()
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .disabled(working)
                    }
                }
                if let error = store.connectorsError {
                    Text(error)
                        .font(.caption2)
                        .foregroundStyle(MarbleTheme.problem)
                }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("chat.connectorOAuth.card")
            .task {
                await store.loadConnectors()
                while !Task.isCancelled && connector?.auth.status != "connected" {
                    try? await Task.sleep(for: .seconds(10))
                    guard !Task.isCancelled else { return }
                    await store.loadConnectors()
                }
            }
            .sheet(item: $oauthFlow) { flow in
                ConnectorOAuthView(flow: flow, connector: connector)
            }
        }
    }

    private func startOAuth() {
        guard let connector, !working else { return }
        if let existing = action.connectorOAuthFlow {
            oauthFlow = existing
            return
        }
        working = true
        Task {
            let flow = await store.startConnectorOAuth(connector)
            working = false
            if let flow { oauthFlow = flow }
        }
    }

    private func cancelOAuth() {
        guard let connectorId, let oauthId, !working else { return }
        working = true
        Task {
            let succeeded = await store.cancelConnectorOAuth(connectorId: connectorId, oauthId: oauthId)
            working = false
            locallyResolved = succeeded
        }
    }
}

private struct MarbleInlineSecretCard: View {
    let request: MarbleHumanInputRequest
    let agentName: String
    let onAnswer: (String?) async -> String?
    @State private var secret = ""
    @State private var sending = false
    @State private var problem: String?

    private var title: String {
        let purpose = request.purpose.trimmingCharacters(in: .whitespacesAndNewlines)
        return purpose.isEmpty ? "\(agentName) needs a secret" : purpose
    }

    var body: some View {
        let host = request.host.trimmingCharacters(in: .whitespacesAndNewlines)
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(.subheadline.weight(.semibold))
            if !host.isEmpty {
                Text("Sent only to \(host)")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(MarbleTheme.ink)
            }
            if let operation = request.operation?.trimmingCharacters(in: .whitespacesAndNewlines), !operation.isEmpty {
                Text("For \(operation)")
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.muted)
            }
            Text("The secret is passed straight to this request. It isn't saved or shown in the chat.")
                .font(.caption)
                .foregroundStyle(MarbleTheme.muted)
            SecureField("Secret", text: $secret)
                .textContentType(.password)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
                .padding(10)
                .background(MarbleTheme.wash, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            if let problem {
                Text(problem)
                    .font(.caption2)
                    .foregroundStyle(MarbleTheme.problem)
            }
            HStack(spacing: 8) {
                Button("Send") {
                    answer(secret)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(secret.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || sending)
                Button("Don’t send", role: .cancel) { answer(nil) }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(sending)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private func answer(_ value: String?) {
        guard !sending else { return }
        sending = true
        problem = nil
        secret = ""
        Task {
            let issue = await onAnswer(value)
            problem = issue
            sending = false
        }
    }
}
