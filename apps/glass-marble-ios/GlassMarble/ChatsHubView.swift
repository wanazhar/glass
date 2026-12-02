import SwiftUI

/// The Chats tab: Everyone threads on top (5 most recent + View all),
/// followed by each agent's DMs grouped per agent (5 most recent + View all).
struct ChatsHubView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var creatingForAgent: String?
    @Binding var showingNewChat: Bool
    @State private var pendingDeleteChat: MarbleConversation?
    @State private var pendingDeleteThread: MarbleThread?
    @State private var confirmClearEveryone = false
    @State private var deletingID: String?
    @State private var deleteErrorMessage: String?

    private var everyoneThreads: [MarbleThread] {
        let threads = (store.everyoneThreadList ?? []).filter { !$0.archived }
        return threads.sorted { $0.summary.lastActivityAt > $1.summary.lastActivityAt }
    }

    private var recentEveryoneThreads: [MarbleThread] {
        Array(everyoneThreads.prefix(5))
    }

    private var groupThreads: [MarbleThread] {
        store.groupThreadList.filter { !$0.archived }
    }

    /// A5: Every conversation has exactly one owning agent — never duplicated under Marble.
    private func ownerId(for chat: MarbleConversation) -> String {
        if let id = chat.marbleId, !id.isEmpty { return id }
        if let named = store.prism.marbles.first(where: { !$0.isDefault && $0.conversationId == chat.id }) {
            return named.id
        }
        return store.prism.marbles.first(where: \.isDefault)?.id ?? "marble"
    }

    private func conversations(for marble: MarblePrismMarble) -> [MarbleConversation] {
        store.state.conversations
            .filter { chat in
                guard chat.archived != true, !chat.isEveryoneSession else { return false }
                return ownerId(for: chat) == marble.id
            }
            .sorted { $0.updatedAt > $1.updatedAt }
    }

    private var hasAnyActivity: Bool {
        !everyoneThreads.isEmpty
            || !groupThreads.isEmpty
            || !store.everyoneEntries.isEmpty
            || store.prism.marbles.contains { !conversations(for: $0).isEmpty }
    }

    var body: some View {
        List {
            if !store.loaded && store.prism.marbles.isEmpty {
                MarbleListSkeleton()
            } else {
                if !hasAnyActivity {
                    Section {
                        VStack(spacing: 10) {
                            MarbleEveryoneEmptyArt(height: 112)
                            Text("Start a conversation")
                                .font(MarbleFont.headline)
                                .foregroundStyle(MarbleTheme.ink)
                            Text("Ask everyone in the shared room or message an agent directly.")
                                .font(MarbleFont.footnote)
                                .foregroundStyle(MarbleTheme.muted)
                                .multilineTextAlignment(.center)
                            NavigationLink(value: ChatRoute.everyoneLive) {
                                Text("Open Everyone")
                                    .font(MarbleFont.footnoteMedium)
                                    .foregroundStyle(MarbleTheme.onTint)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 8)
                                    .background(MarbleTheme.tint, in: Capsule())
                            }
                            .buttonStyle(.plain)
                            .navigationLinkIndicatorVisibility(.hidden)
                            .padding(.top, 2)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 12)
                    }
                    .marbleRowBackground(.clear)
                }

                Section {
                    NavigationLink(value: ChatRoute.everyoneLive) {
                        HStack(spacing: ChatsRowMetrics.spacing) {
                            MarbleEveryoneBadge()
                            VStack(alignment: .leading, spacing: 2) {
                                Text("Everyone")
                                    .font(MarbleFont.headline)
                                    .foregroundStyle(MarbleTheme.ink)
                                Text(everyoneSubtitle)
                                    .font(MarbleFont.footnote)
                                    .foregroundStyle(MarbleTheme.muted)
                                    .lineLimit(1)
                            }
                            Spacer(minLength: 4)
                        }
                        .padding(.vertical, 2)
                        .alignmentGuide(.listRowSeparatorLeading) { $0[.leading] + ChatsRowMetrics.textInset }
                    }
                    .accessibilityIdentifier("chats.everyone.live")
                    .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                        Button {
                            confirmClearEveryone = true
                        } label: {
                            Label("Clear", systemImage: "eraser")
                        }
                        .tint(MarbleTheme.waiting)
                    }

                    ForEach(recentEveryoneThreads) { thread in
                        threadRow(thread)
                    }

                    if !everyoneThreads.isEmpty {
                        NavigationLink(value: ChatRoute.threadInbox(everyoneConversationId)) {
                            HStack {
                                Text(everyoneThreads.count > 5 ? "View all (\(everyoneThreads.count))" : "View all")
                                    .font(MarbleFont.footnoteMedium)
                                    .foregroundStyle(MarbleTheme.tint)
                                Spacer()
                            }
                        }
                        .accessibilityIdentifier("chats.everyone.viewAll")
                    }
                }
                .marbleRowBackground()

                if !groupThreads.isEmpty {
                    Section {
                        ForEach(groupThreads) { thread in
                            threadRow(thread)
                        }
                    } header: {
                        MarbleSectionHeader("Group chats")
                    }
                    .marbleRowBackground()
                }

                let agentsWithoutChats = store.prism.marbles.filter { conversations(for: $0).isEmpty }
                if !agentsWithoutChats.isEmpty {
                    Section {
                        ForEach(agentsWithoutChats) { marble in
                            Button {
                                startNewChat(with: marble)
                            } label: {
                                HStack(spacing: ChatsRowMetrics.spacing) {
                                    MarbleAvatar(agent: store.avatarAgent(for: marble), mood: store.avatarMood(for: marble),
                                                 size: .list, surface: .page, isActive: store.isPrimaryActiveAgent(marble))
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(marble.name).font(MarbleFont.headline)
                                        Text(marble.displayRole).font(MarbleFont.footnote)
                                            .foregroundStyle(MarbleTheme.muted)
                                    }
                                }
                                .alignmentGuide(.listRowSeparatorLeading) { $0[.leading] + ChatsRowMetrics.textInset }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .disabled(creatingForAgent != nil)
                            .accessibilityIdentifier("chats.start.\(marble.id)")
                        }
                    } header: {
                        MarbleSectionHeader("Start a chat")
                    }
                    .marbleRowBackground()
                }

                ForEach(store.prism.marbles.filter { !conversations(for: $0).isEmpty }) { marble in
                    let chats = conversations(for: marble)
                    let recent = Array(chats.prefix(5))
                    Section {
                        ForEach(recent) { chat in
                            NavigationLink(value: ChatRoute.conversation(chat.id)) {
                                ChatsConversationRow(chat: chat)
                            }
                            .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                                Button(role: .destructive) {
                                    pendingDeleteChat = chat
                                } label: {
                                    Label("Delete", systemImage: "trash")
                                }
                                .disabled(deletingID == chat.id)
                            }
                        }
                        if chats.count > 5 {
                            NavigationLink(value: marble.id == "marble" ? ChatRoute.marbleChats : .agentChats(marble.id)) {
                                Text("View all (\(chats.count))")
                                    .font(MarbleFont.footnoteMedium)
                                    .foregroundStyle(MarbleTheme.tint)
                            }
                            .accessibilityIdentifier("chats.agent.\(marble.id).viewAll")
                        }
                    } header: {
                        agentSectionHeader(marble, count: chats.count)
                    }
                    .marbleRowBackground()
                }
            }
        }
        .marbleFormBackground()
        .marbleNativeScrollEdge()
        .marbleHostNotices()
        .navigationTitle("Chats")
        .navigationBarTitleDisplayMode(.large)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                ChatsHubComposeButton(isPresented: $showingNewChat)
            }
            ToolbarSpacer(.fixed, placement: .topBarTrailing)
            ToolbarItem(placement: .topBarTrailing) {
                NavigationLink(value: ChatRoute.find("")) {
                    Image(systemName: "magnifyingglass")
                }
                .accessibilityLabel("Search chats")
            }
            ToolbarSpacer(.fixed, placement: .topBarTrailing)
            ToolbarItem(placement: .topBarTrailing) {
                MarbleNavConnection()
            }
        }
        .sheet(isPresented: $showingNewChat) {
            NewChatSheet(
                onOpenThread: { thread in
                    showingNewChat = false
                    navigation.openThread(thread.id)
                },
                onStartAgentChat: { marble in
                    showingNewChat = false
                    startNewChat(with: marble)
                }
            )
        }
        .alert("Delete chat?", isPresented: Binding(
            get: { pendingDeleteChat != nil },
            set: { if !$0 { pendingDeleteChat = nil } }
        )) {
            Button("Cancel", role: .cancel) { pendingDeleteChat = nil }
            Button("Delete", role: .destructive) {
                guard let chat = pendingDeleteChat else { return }
                pendingDeleteChat = nil
                deletingID = chat.id
                Task {
                    defer { deletingID = nil }
                    let ok = await store.delete(conversationId: chat.id)
                    if ok {
                        navigation.deleted(chat.id)
                    } else {
                        deleteErrorMessage = store.errorMessage ?? "Could not delete chat. Check your connection to the host."
                    }
                }
            }
        } message: {
            Text("Permanently deletes this chat, its messages, attachments, and thread memory from the host.")
        }
        .alert("Delete thread?", isPresented: Binding(
            get: { pendingDeleteThread != nil },
            set: { if !$0 { pendingDeleteThread = nil } }
        )) {
            Button("Cancel", role: .cancel) { pendingDeleteThread = nil }
            Button("Delete", role: .destructive) {
                guard let thread = pendingDeleteThread else { return }
                pendingDeleteThread = nil
                deletingID = thread.id
                Task {
                    defer { deletingID = nil }
                    do {
                        try await store.updateEveryoneThread(thread.id, action: "delete")
                        if thread.group != nil {
                            try? await store.refreshGroupThreads()
                        } else {
                            try? await store.refreshEveryoneThreads()
                        }
                    } catch {
                        deleteErrorMessage = MarbleErrorPresenter.message(for: error)
                    }
                }
            }
        } message: {
            Text("Permanently deletes this thread and its replies from the host.")
        }
        .alert("Clear Everyone timeline?", isPresented: $confirmClearEveryone) {
            Button("Cancel", role: .cancel) {}
            Button("Clear", role: .destructive) {
                Task { await store.clearEveryone() }
            }
        } message: {
            Text("The default Everyone room stays available, but its timeline and Everyone threads will be cleared.")
        }
        .alert("Could not delete", isPresented: Binding(
            get: { deleteErrorMessage != nil },
            set: { if !$0 { deleteErrorMessage = nil } }
        )) {
            Button("OK", role: .cancel) { deleteErrorMessage = nil }
        } message: {
            Text(deleteErrorMessage ?? "")
        }
        .task {
            try? await store.refreshEveryoneThreads()
            try? await store.refreshGroupThreads()
        }
        .refreshable {
            await store.refresh()
            try? await store.refreshEveryoneThreads()
            try? await store.refreshGroupThreads()
        }
    }

    private func threadRow(_ thread: MarbleThread) -> some View {
        NavigationLink(value: ChatRoute.thread(thread.id)) {
            ChatsThreadRow(thread: thread)
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            Button(role: .destructive) {
                pendingDeleteThread = thread
            } label: {
                Label("Delete", systemImage: "trash")
            }
            .disabled(deletingID == thread.id)
        }
    }

    private var everyoneSubtitle: String {
        if let latest = store.everyoneEntries.last(where: { !$0.text.isEmpty && $0.kind != "reasoning" }) {
            return latest.text
        }
        let count = store.prism.marbles.count
        return count == 0 ? "Shared room" : "\(count) agents in room"
    }

    private func agentSectionHeader(_ marble: MarblePrismMarble, count: Int) -> some View {
        let working = store.isAgentWorking(marble)
        return HStack(spacing: 7) {
            MarbleAvatar(
                agent: store.avatarAgent(for: marble),
                mood: store.avatarMood(for: marble),
                size: .list,
                surface: .page,
                isActive: store.isPrimaryActiveAgent(marble)
            )
            .scaleEffect(24.0 / 40.0)
            .frame(width: 24, height: 24)

            MarbleSectionHeader(LocalizedStringKey(marble.name))

            if working {
                Text("Working")
                    .font(MarbleFont.caption2)
                    .foregroundStyle(MarbleTheme.waiting)
                    .textCase(nil)
            }

            Spacer(minLength: 4)

            if count > 0 && count <= 5 {
                NavigationLink(value: marble.id == "marble" ? ChatRoute.marbleChats : .agentChats(marble.id)) {
                    Text("View all")
                        .font(MarbleFont.captionMedium)
                        .foregroundStyle(MarbleTheme.tint)
                        .textCase(nil)
                }
                .navigationLinkIndicatorVisibility(.hidden)
            }

            Button {
                startNewChat(with: marble)
            } label: {
                Image(systemName: "square.and.pencil")
                    .font(MarbleFont.captionMedium)
                    .foregroundStyle(MarbleTheme.tint)
                    .frame(width: 28, height: 28)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(creatingForAgent == marble.id)
            .accessibilityLabel("New chat with \(marble.name)")
        }
    }

    private func startNewChat(with marble: MarblePrismMarble) {
        guard creatingForAgent == nil else { return }
        creatingForAgent = marble.id
        Task {
            defer { creatingForAgent = nil }
            do {
                let chat = try await store.createConversation(marbleId: marble.id)
                navigation.openNewAgentChat(chat, agentId: marble.id)
            } catch {
                store.presentError(error)
            }
        }
    }
}

private struct MarbleEveryoneBadge: View {
    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(MarbleTheme.wash)
                .frame(width: MarbleAvatarSize.list.points, height: MarbleAvatarSize.list.points)
            Image(systemName: "bubble.left.and.bubble.right.fill")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(MarbleTheme.tint)
        }
        .accessibilityHidden(true)
    }
}

private struct ChatsThreadBadge: View {
    var body: some View {
        Image(systemName: "text.bubble")
            .font(MarbleFont.footnoteMedium)
            .foregroundStyle(MarbleTheme.tint)
            .frame(width: MarbleAvatarSize.list.points, height: MarbleAvatarSize.list.points)
            .background(MarbleTheme.wash, in: Circle())
            .accessibilityHidden(true)
    }
}

private struct ChatsThreadRow: View {
    @EnvironmentObject private var store: MarbleStore
    let thread: MarbleThread

    var body: some View {
        HStack(spacing: ChatsRowMetrics.spacing) {
            if let members = thread.group?.members, !members.isEmpty {
                ChatsGroupAvatarStack(memberIds: members)
            } else {
                ChatsThreadBadge()
            }
            VStack(alignment: .leading, spacing: 2) {
                let rawTitle = thread.title.trimmingCharacters(in: .whitespacesAndNewlines)
                let fallback = thread.parentPreview.trimmingCharacters(in: .whitespacesAndNewlines)
                Text(rawTitle.isEmpty ? (fallback.isEmpty ? "Thread" : fallback) : rawTitle)
                    .font(MarbleFont.bodyMedium)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
                if let members = thread.group?.members, !members.isEmpty {
                    let names = members.compactMap { id in
                        store.prism.marbles.first(where: { $0.id == id })?.name
                    }
                    Text(names.isEmpty ? "\(members.count) agents" : names.joined(separator: ", "))
                        .font(MarbleFont.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(1)
                } else {
                    Text(thread.summary.replyCount == 1 ? "1 reply" : "\(thread.summary.replyCount) replies")
                        .font(MarbleFont.caption)
                        .foregroundStyle(MarbleTheme.muted)
                }
            }
            Spacer(minLength: 4)
            if let time = MarbleMessageTime.relativeLabel(thread.summary.lastActivityAt) {
                Text(time)
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 1)
        .alignmentGuide(.listRowSeparatorLeading) { $0[.leading] + ChatsRowMetrics.textInset }
    }
}

/// A9: Stacked felt marble avatars for multi-agent group threads.
private struct ChatsGroupAvatarStack: View {
    @EnvironmentObject private var store: MarbleStore
    let memberIds: [String]

    var body: some View {
        let matched = memberIds.compactMap { id in
            store.prism.marbles.first(where: { $0.id == id })
        }
        let shown = Array(matched.prefix(3))
        ZStack(alignment: .leading) {
            if shown.isEmpty {
                ChatsThreadBadge()
            } else {
                HStack(spacing: -10) {
                    ForEach(Array(shown.enumerated()), id: \.element.id) { idx, marble in
                        MarbleAvatar(
                            agent: store.avatarAgent(for: marble),
                            mood: store.avatarMood(for: marble),
                            size: .list,
                            surface: .page,
                            isActive: false
                        )
                        .scaleEffect(24.0 / 40.0)
                        .frame(width: 24, height: 24)
                        .zIndex(Double(shown.count - idx))
                    }
                }
            }
        }
        .frame(width: MarbleAvatarSize.list.points, height: MarbleAvatarSize.list.points)
        .accessibilityHidden(true)
    }
}

/// A9: Native New Chat sheet for Everyone threads, Group chats, or Direct messages.
struct NewChatSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var mode: Mode = .everyone
    @State private var titleDraft = ""
    @State private var selectedMembers: Set<String> = []
    @State private var creating = false
    @State private var errorText: String?

    let onOpenThread: (MarbleThread) -> Void
    let onStartAgentChat: ((MarblePrismMarble) -> Void)?

    enum Mode: String, CaseIterable, Identifiable {
        case everyone = "Everyone"
        case group = "Group"
        var id: String { rawValue }
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("Chat type", selection: $mode) {
                        ForEach(Mode.allCases) { option in
                            Text(option.rawValue).tag(option)
                        }
                    }
                    .pickerStyle(.segmented)
                }
                .marbleRowBackground(.clear)

                Section {
                    TextField(mode == .everyone ? "Topic (optional)" : "Group name (optional)", text: $titleDraft)
                } header: {
                    MarbleSectionHeader("Title")
                }
                .marbleRowBackground()

                if mode == .group {
                    Section {
                        ForEach(store.prism.marbles) { marble in
                            let selected = selectedMembers.contains(marble.id)
                            Button {
                                if selected {
                                    selectedMembers.remove(marble.id)
                                } else {
                                    selectedMembers.insert(marble.id)
                                }
                            } label: {
                                HStack(spacing: 10) {
                                    MarbleAvatar(
                                        agent: store.avatarAgent(for: marble),
                                        mood: store.avatarMood(for: marble),
                                        size: .list,
                                        surface: .card,
                                        isActive: false
                                    )
                                    .scaleEffect(28.0 / 40.0)
                                    .frame(width: 28, height: 28)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(marble.name)
                                            .font(MarbleFont.bodyMedium)
                                            .foregroundStyle(MarbleTheme.ink)
                                        Text(marble.displayRole)
                                            .font(MarbleFont.caption)
                                            .foregroundStyle(MarbleTheme.muted)
                                    }
                                    Spacer()
                                    Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                                        .foregroundStyle(selected ? MarbleTheme.tint : MarbleTheme.muted.opacity(0.6))
                                }
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                        }
                    } header: {
                        MarbleSectionHeader("Members")
                    } footer: {
                        Text("Only selected agents can participate and route in this group.")
                    }
                    .marbleRowBackground()
                } else if let onStartAgentChat {
                    Section {
                        ForEach(store.prism.marbles) { marble in
                            Button {
                                onStartAgentChat(marble)
                            } label: {
                                HStack(spacing: 10) {
                                    MarbleAvatar(
                                        agent: store.avatarAgent(for: marble),
                                        mood: store.avatarMood(for: marble),
                                        size: .list,
                                        surface: .card,
                                        isActive: false
                                    )
                                    .scaleEffect(28.0 / 40.0)
                                    .frame(width: 28, height: 28)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(marble.name)
                                            .font(MarbleFont.bodyMedium)
                                            .foregroundStyle(MarbleTheme.ink)
                                        Text(marble.displayRole)
                                            .font(MarbleFont.caption)
                                            .foregroundStyle(MarbleTheme.muted)
                                    }
                                    Spacer()
                                }
                            }
                            .buttonStyle(.plain)
                        }
                    } header: {
                        MarbleSectionHeader("Or message one agent")
                    }
                    .marbleRowBackground()
                }

                if let errorText {
                    Section {
                        Text(errorText)
                            .font(MarbleFont.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                    .marbleRowBackground()
                }
            }
            .marbleFormBackground()
            .navigationTitle("New Chat")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(creating ? "Creating…" : "Create") {
                        createThread()
                    }
                    .disabled(creating || (mode == .group && selectedMembers.isEmpty))
                    .accessibilityIdentifier("newChat.create")
                }
            }
        }
    }

    private func createThread() {
        creating = true
        errorText = nil
        let cleanTitle = titleDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        Task {
            defer { creating = false }
            do {
                let thread: MarbleThread
                if mode == .everyone {
                    thread = try await store.startEveryoneThread(title: cleanTitle.isEmpty ? "Everyone" : cleanTitle)
                    try? await store.refreshEveryoneThreads()
                } else {
                    let orderedMembers = store.prism.marbles
                        .map(\.id)
                        .filter { selectedMembers.contains($0) }
                    let defaultTitle = store.prism.marbles
                        .filter { selectedMembers.contains($0.id) }
                        .map(\.name)
                        .joined(separator: ", ")
                    thread = try await store.startGroupThread(
                        title: cleanTitle.isEmpty ? defaultTitle : cleanTitle,
                        group: MarbleGroupThread(members: orderedMembers)
                    )
                    try? await store.refreshGroupThreads()
                }
                onOpenThread(thread)
            } catch {
                errorText = MarbleErrorPresenter.message(for: error)
            }
        }
    }
}

struct ChatsHubComposeButton: View {
    @Binding var isPresented: Bool

    var body: some View {
        Button("New chat", systemImage: "square.and.pencil") {
            isPresented = true
        }
        .labelStyle(.iconOnly)
        .accessibilityIdentifier("chats.newChat")
    }
}

private struct ChatsConversationRow: View {
    let chat: MarbleConversation

    var body: some View {
        HStack(spacing: ChatsRowMetrics.spacing) {
            ChatsThreadBadge()
            VStack(alignment: .leading, spacing: 2) {
                Text(chat.displayTitle)
                    .font(MarbleFont.bodyMedium)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            if let time = MarbleMessageTime.relativeLabel(chat.updatedAt) {
                Text(time)
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 1)
        .alignmentGuide(.listRowSeparatorLeading) { $0[.leading] + ChatsRowMetrics.textInset }
    }
}

private enum ChatsRowMetrics {
    static let spacing: CGFloat = 10
    static let textInset = MarbleAvatarSize.list.points + spacing
}

/// Full list of DMs for a single agent, opened via "View all" in Chats.
struct AgentChatsListView: View {
    let marbleId: String
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var creating = false

    private var marble: MarblePrismMarble? {
        store.prism.marbles.first { $0.id == marbleId }
    }

    private var chats: [MarbleConversation] {
        guard let marble else { return [] }
        return store.state.conversations
            .filter { chat in
                guard chat.archived != true, !chat.isEveryoneSession else { return false }
                if marble.isDefault {
                    return chat.marbleId == nil || chat.marbleId == marble.id
                }
                return chat.marbleId == marble.id || chat.id == marble.conversationId
            }
            .sorted { $0.updatedAt > $1.updatedAt }
    }

    var body: some View {
        List {
            if chats.isEmpty {
                Section {
                    MarbleEmptyState(
                        "No chats yet",
                        description: Text("Start a direct conversation with \(marble?.name ?? "this agent")."),
                        systemImage: "bubble.left"
                    )
                }
                .marbleRowBackground(.clear)
            } else {
                Section {
                    ForEach(chats) { chat in
                        NavigationLink(value: ChatRoute.conversation(chat.id)) {
                            ChatsConversationRow(chat: chat)
                        }
                    }
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle(marble?.name ?? "Chats")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    guard let marble else { return }
                    creating = true
                    Task {
                        defer { creating = false }
                        do {
                            let chat = try await store.createConversation(marbleId: marble.id)
                            navigation.openNewAgentChat(chat, agentId: marble.id)
                        } catch {
                            store.presentError(error)
                        }
                    }
                } label: {
                    Image(systemName: "square.and.pencil")
                }
                .disabled(creating)
                .accessibilityLabel("New chat")
            }
        }
    }
}
