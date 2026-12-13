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

private struct MarbleInlineTextResponse {
    var allowed: Bool
    var title: String
    var detail: String
    var approval: MarbleApproval? = nil
    var category: MarbleNeedsYouCategory? = nil
    var decidedAt: Date? = nil
    var formattedTime: String? = nil
}

private struct MarbleInlineHumanInputResponse {
    var title: String
    var agentName: String
}

/// Inline human-action footer shared by every chat surface. Rendering all open
/// items in the chat keeps Activity in sync through the same store state while
/// avoiding modal sheets that can cover or swallow the active conversation.
struct MarbleInlineNeedsYou: View {
    @EnvironmentObject private var store: MarbleStore

    let conversationId: String?
    let threadId: String?
    let entries: [MarbleEntry]

    @State private var approvalResponses: [String: MarbleInlineTextResponse] = [:]
    @State private var approvalFailureCounts: [String: Int] = [:]
    @State private var approvalFailureNotes: [String: String] = [:]
    @State private var answeredHumanInput: [String: MarbleInlineHumanInputResponse] = [:]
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
            ) && approvalResponses[$0.id] == nil
        }
    }

    private var humanInputRequests: [MarbleHumanInputRequest] {
        store.humanInputRequests.filter {
            MarbleChatActionMatching.humanInput(
                $0, surfaceConversation: conversationId, surfaceThread: threadId
            ) && answeredHumanInput[$0.ticket] == nil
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

    private var hasActions: Bool {
        !approvals.isEmpty || !humanInputRequests.isEmpty || !memorySuggestions.isEmpty
            || !memoryConsents.isEmpty || !memoryPruning.isEmpty
            || (desktopStatus?.available == true && desktopStatus?.visibleHolder != nil)
            || !approvalResponses.isEmpty || !answeredHumanInput.isEmpty
    }

    var body: some View {
        VStack(spacing: 10) {
            approvalRows
            humanInputRows
            memoryRows
            desktopRow
        }
        .padding(.vertical, hasActions ? 4 : 0)
        .fullScreenCover(isPresented: $showsDesktop, onDismiss: { desktopSignInNote = false }) {
            MarbleDesktopLiveView(conversationId: conversationId, signInNote: desktopSignInNote)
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
            approvalResponses = [:]
            approvalFailureCounts = [:]
            approvalFailureNotes = [:]
            answeredHumanInput = [:]
        }
    }

    @ViewBuilder private var approvalRows: some View {
        ForEach(approvals, id: \.id) { approval in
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
        ForEach(approvalResponses.keys.sorted(), id: \.self) { id in
            if let response = approvalResponses[id] {
                let content = responseContent(response)
                MarbleAdaptiveRow {
                    Circle()
                        .fill(response.allowed && !content.failed ? MarbleTheme.tint : MarbleTheme.muted)
                        .frame(width: 8, height: 8)
                        .padding(8)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(content.title)
                            .font(.subheadline.weight(.semibold))
                        if !content.detail.isEmpty {
                            Text(content.detail)
                                .font(.caption)
                                .foregroundStyle(MarbleTheme.muted)
                        }
                    }
                }
                .accessibilityIdentifier("chat.approval.resolved")
            }
        }
    }

    @ViewBuilder private var humanInputRows: some View {
        ForEach(humanInputRequests, id: \.id) { request in
            Group {
                if request.isQuestion {
                    MarbleHumanQuestionCard(request: request) { response in
                        answeredHumanInput[request.ticket] = MarbleInlineHumanInputResponse(
                            title: "You replied · \(response)",
                            agentName: requestAgentName(request)
                        )
                    }
                } else {
                    MarbleInlineSecretCard(request: request, agentName: requestAgentName(request)) { secret in
                        answerSecret(request, secret: secret)
                    }
                }
            }
            .id("approval-\(request.ticket)")
        }
        ForEach(answeredHumanInput.keys.sorted(), id: \.self) { ticket in
            if let response = answeredHumanInput[ticket] {
                MarbleAdaptiveRow {
                    Circle()
                        .fill(MarbleTheme.tint)
                        .frame(width: 8, height: 8)
                        .padding(8)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(response.title)
                            .font(.subheadline.weight(.semibold))
                        Text("Waiting for \(response.agentName) to continue.")
                            .font(.caption)
                            .foregroundStyle(MarbleTheme.muted)
                    }
                }
            }
        }
    }

    @ViewBuilder private var memoryRows: some View {
        ForEach(memorySuggestions, id: \.id) { suggestion in
            SuggestionCard(suggestion: suggestion)
        }
        ForEach(memoryPruning, id: \.id) { proposal in
            MarblePruningCard(proposal: proposal)
        }
        ForEach(memoryConsents, id: \.id) { consent in
            let hasMemory = store.memory.facts.contains { $0.owner == consent.owner }
            VStack(alignment: .leading, spacing: 8) {
                Text(hasMemory ? "Use a private memory here?" : "No private memories available")
                    .font(.subheadline.weight(.semibold))
                Text(hasMemory
                     ? "Only the memory you choose can be used in this chat."
                     : "\(ownerName(consent.owner, agentId: consent.agentId, agentName: consent.agentName)) has no saved private memory to use here.")
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.muted)
                HStack(spacing: 8) {
                    Button(hasMemory ? "Not now" : "Dismiss") {
                        Task { await store.updateKnowledge(id: consent.id, .resolveConsent) }
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    if hasMemory {
                        Button("Choose memory") { memoryConsent = consent }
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

    private func answerSecret(_ request: MarbleHumanInputRequest, secret: String?) {
        let title = secret == nil ? "Declined" : "Secret sent"
        let agentName = requestAgentName(request)
        answeredHumanInput[request.ticket] = MarbleInlineHumanInputResponse(title: title, agentName: agentName)
        Task {
            let issue = await store.answerHumanInput(request, secret: secret)
            if issue != nil {
                answeredHumanInput.removeValue(forKey: request.ticket)
            }
        }
    }

    private func grantMemoryAccess() {
        guard let grant = pendingMemoryGrant else { return }
        pendingMemoryGrant = nil
        Task {
            await store.updateKnowledge(id: grant.requestId, .resolveConsent, .init(factId: grant.factId))
        }
    }

    private func responseContent(_ response: MarbleInlineTextResponse) -> (title: String, detail: String, failed: Bool) {
        guard let approval = response.approval,
              let category = response.category,
              let decidedAt = response.decidedAt,
              let formattedTime = response.formattedTime
        else {
            return (response.title, response.detail, false)
        }
        let detail = approval.detail ?? MarbleNeedsYouPresentation.liveActivityReason(
            category: category,
            detail: nil,
            origin: approval.signIn?.origin
        )
        let failed = response.allowed && MarbleNeedsYouPresentation.signInFailed(
            approval: approval,
            decidedAt: decidedAt,
            entries: entries
        )
        return (
            MarbleNeedsYouPresentation.resolvedLine(
                category: category,
                detail: detail,
                approved: response.allowed,
                time: formattedTime,
                origin: approval.signIn?.origin,
                failed: failed
            ),
            "",
            failed
        )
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
        approvalResponses[approval.id] = response(
            for: approval,
            allowed: allow,
            grantMode: grantMode,
            grantCreated: outcome.grantCreated
        )
        if !allow && outcome.grantCreated {
            approvalFailureNotes[approval.id] = "Granular grant created for the allowed parts"
        } else {
            approvalFailureNotes.removeValue(forKey: approval.id)
        }
        if allow, MarbleApprovalFlow.flow(for: approval).takesDesktopControl {
            try? await store.setDesktopControl(.take)
            desktopSignInNote = true
            showsDesktop = true
        }
        return true
    }

    private func response(
        for approval: MarbleApproval,
        allowed: Bool,
        grantMode: MarbleApprovalGrantMode,
        grantCreated: Bool
    ) -> MarbleInlineTextResponse {
        let decidedAt = Date.now
        let formattedTime = decidedAt.formatted(date: .omitted, time: .shortened)
        let flow = MarbleApprovalFlow.flow(for: approval)
        let resolvedCategory: MarbleNeedsYouCategory?
        switch flow {
        case .needsYou(let category): resolvedCategory = category
        case .browserSignIn, .desktopSignIn: resolvedCategory = .signIn
        case .browserApproval(_), .ordinary: resolvedCategory = nil
        }
        if let category = resolvedCategory {
            let detail = approval.detail ?? MarbleNeedsYouPresentation.liveActivityReason(
                category: category,
                detail: nil,
                origin: approval.signIn?.origin
            )
            return MarbleInlineTextResponse(
                allowed: allowed,
                title: MarbleNeedsYouPresentation.resolvedLine(
                    category: category,
                    detail: detail,
                    approved: allowed,
                    time: formattedTime,
                    origin: approval.signIn?.origin
                ),
                detail: "",
                approval: approval,
                category: category,
                decidedAt: decidedAt,
                formattedTime: formattedTime
            )
        }
        if !allowed {
            return MarbleInlineTextResponse(
                allowed: false,
                title: "Denied",
                detail: "Marble continued without that permission."
            )
        }
        let title: String
        switch grantMode {
        case .always: title = grantCreated ? "Always allowed" : "Allowed"
        case .session: title = grantCreated ? "Allowed for this session" : "Allowed"
        case .once: title = "Allowed"
        }
        return MarbleInlineTextResponse(
            allowed: true,
            title: title,
            detail: MarbleDecisionWords.approvalSummary(approval).action
        )
    }
}

private struct MarbleInlineSecretCard: View {
    let request: MarbleHumanInputRequest
    let agentName: String
    let onAnswer: (String?) -> Void
    @State private var secret = ""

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
            HStack(spacing: 8) {
                Button("Send") {
                    let value = secret
                    secret = ""
                    onAnswer(value)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(secret.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                Button("Don’t send", role: .cancel) { onAnswer(nil) }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }
}
