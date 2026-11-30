import SwiftUI

/// The Chats tab: Everyone threads on top (5 most recent + View all),
/// followed by each agent's DMs grouped per agent (5 most recent + View all).
struct ChatsHubView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var creatingForAgent: String?

    private var everyoneThreads: [MarbleThread] {
        let threads = (store.everyoneThreadList ?? []).filter { !$0.archived }
        return threads.sorted { $0.summary.lastActivityAt > $1.summary.lastActivityAt }
    }

    private var recentEveryoneThreads: [MarbleThread] {
        Array(everyoneThreads.prefix(5))
    }

    private func conversations(for marble: MarblePrismMarble) -> [MarbleConversation] {
        store.state.conversations
            .filter { chat in
                guard chat.archived != true, !chat.isEveryoneSession else { return false }
                if marble.isDefault {
                    return chat.marbleId == nil || chat.marbleId == marble.id
                }
                return chat.marbleId == marble.id || chat.id == marble.conversationId
            }
            .sorted { $0.updatedAt > $1.updatedAt }
    }

    private var hasAnyActivity: Bool {
        !everyoneThreads.isEmpty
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
                        HStack(spacing: 10) {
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
                    }
                    .accessibilityIdentifier("chats.everyone.live")

                    ForEach(recentEveryoneThreads) { thread in
                        NavigationLink(value: ChatRoute.thread(thread.id)) {
                            ChatsThreadRow(thread: thread)
                        }
                    }

                    if everyoneThreads.count > 5 {
                        NavigationLink(value: ChatRoute.threadInbox(everyoneConversationId)) {
                            HStack {
                                Text("View all (\(everyoneThreads.count))")
                                    .font(MarbleFont.footnoteMedium)
                                    .foregroundStyle(MarbleTheme.tint)
                                Spacer()
                            }
                        }
                        .accessibilityIdentifier("chats.everyone.viewAll")
                    }
                } header: {
                    HStack {
                        MarbleSectionHeader("Everyone")
                        Spacer()
                        if !everyoneThreads.isEmpty && everyoneThreads.count <= 5 {
                            NavigationLink(value: ChatRoute.threadInbox(everyoneConversationId)) {
                                Text("View all")
                                    .font(MarbleFont.captionMedium)
                                    .foregroundStyle(MarbleTheme.tint)
                                    .textCase(nil)
                            }
                            .navigationLinkIndicatorVisibility(.hidden)
                        }
                    }
                }
                .marbleRowBackground()

                let agentsWithoutChats = store.prism.marbles.filter { conversations(for: $0).isEmpty }
                if !agentsWithoutChats.isEmpty {
                    Section {
                        ForEach(agentsWithoutChats) { marble in
                            Button {
                                openFirstChat(with: marble)
                            } label: {
                                HStack(spacing: 10) {
                                    MarbleAvatar(agent: store.avatarAgent(for: marble), mood: store.avatarMood(for: marble),
                                                 size: .list, surface: .page, isActive: store.isPrimaryActiveAgent(marble))
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(marble.name).font(MarbleFont.headline)
                                            .foregroundStyle(MarbleTheme.ink)
                                        Text(marble.displayRole).font(MarbleFont.footnote)
                                            .foregroundStyle(MarbleTheme.muted)
                                    }
                                    Spacer(minLength: 8)
                                    Image(systemName: "chevron.forward")
                                        .font(.footnote.weight(.semibold))
                                        .foregroundStyle(.tertiary)
                                        .accessibilityHidden(true)
                                }
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .disabled(creatingForAgent != nil)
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
                        }
                        if chats.count > 5 {
                            NavigationLink(value: ChatRoute.agentChats(marble.id)) {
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
        .marbleHostNotices()
        .navigationTitle("Chats")
        .navigationBarTitleDisplayMode(.large)
        .toolbar {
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
        .task {
            try? await store.refreshEveryoneThreads()
        }
        .refreshable {
            await store.refresh()
            try? await store.refreshEveryoneThreads()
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
                NavigationLink(value: ChatRoute.agentChats(marble.id)) {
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

    private func openFirstChat(with marble: MarblePrismMarble) {
        if !marble.isDefault, store.state.conversation(marble.conversationId)?.archived != true {
            navigation.openMarble(marble.id)
        } else {
            startNewChat(with: marble, fallBackToExistingChat: true)
        }
    }

    private func startNewChat(with marble: MarblePrismMarble, fallBackToExistingChat: Bool = false) {
        guard creatingForAgent == nil else { return }
        if marble.isDefault {
            navigation.openNewChat(nil)
            return
        }
        creatingForAgent = marble.id
        Task {
            defer { creatingForAgent = nil }
            do {
                let chat = try await store.createConversation(marbleId: marble.id)
                if fallBackToExistingChat && chat.marbleId == nil {
                    navigation.openMarble(marble.id)
                } else {
                    navigation.openNewAgentChat(chat, agentId: marble.id)
                }
            } catch MarbleClientError.notFound where fallBackToExistingChat {
                navigation.openMarble(marble.id)
            } catch MarbleClientError.http(405, _) where fallBackToExistingChat {
                navigation.openMarble(marble.id)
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
                .frame(width: 34, height: 34)
            Image(systemName: "bubble.left.and.bubble.right.fill")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(MarbleTheme.tint)
        }
        .accessibilityHidden(true)
    }
}

private struct ChatsThreadRow: View {
    let thread: MarbleThread

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "text.bubble")
                .font(MarbleFont.caption)
                .foregroundStyle(MarbleTheme.muted)
            VStack(alignment: .leading, spacing: 2) {
                let rawTitle = thread.title.trimmingCharacters(in: .whitespacesAndNewlines)
                let fallback = thread.parentPreview.trimmingCharacters(in: .whitespacesAndNewlines)
                Text(rawTitle.isEmpty ? (fallback.isEmpty ? "Thread" : fallback) : rawTitle)
                    .font(MarbleFont.bodyMedium)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
                Text(thread.summary.replyCount == 1 ? "1 reply" : "\(thread.summary.replyCount) replies")
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
            }
            Spacer(minLength: 4)
            if thread.summary.lastActivityAt > 0 {
                Text(marbleTimestampDate(thread.summary.lastActivityAt)
                    .formatted(.relative(presentation: .named)))
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 1)
    }
}

private struct ChatsConversationRow: View {
    let chat: MarbleConversation

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text(chat.displayTitle)
                    .font(MarbleFont.bodyMedium)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            if chat.updatedAt > 0 {
                Text(marbleTimestampDate(chat.updatedAt)
                    .formatted(.relative(presentation: .named)))
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 1)
    }
}

private func marbleTimestampDate(_ raw: UInt64) -> Date {
    let seconds = raw >= 100_000_000_000 ? Double(raw) / 1_000 : Double(raw)
    return Date(timeIntervalSince1970: seconds)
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
                    if marble.isDefault {
                        navigation.openNewChat(nil)
                        return
                    }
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
