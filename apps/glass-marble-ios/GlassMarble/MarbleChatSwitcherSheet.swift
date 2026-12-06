import SwiftUI

struct MarbleChatSwitcherSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @AppStorage("marble.openChatIDs") private var storedOpenChatIDs = ""
    @Binding var isPresented: Bool
    let onNewChat: () -> Void
    @State private var mode: Mode = .carousel
    @State private var selectedFilter = "all"

    private enum Mode { case carousel, grid }

    private var conversations: [MarbleConversation] {
        store.state.conversations
            .filter { $0.archived != true && !$0.isEveryoneSession }
            .sorted { $0.updatedAt > $1.updatedAt }
    }

    private var openConversationIDs: [String] {
        MarbleOpenChats.orderedIDs(
            stored: MarbleOpenChats.decode(storedOpenChatIDs),
            conversations: conversations
        )
    }

    private var openConversations: [MarbleConversation] {
        let conversationsByID = Dictionary(uniqueKeysWithValues: conversations.map { ($0.id, $0) })
        return openConversationIDs.compactMap { conversationsByID[$0] }
    }

    private var ownerNames: [String: String] {
        Dictionary(uniqueKeysWithValues: store.prism.marbles.map { ($0.id, $0.name) })
    }

    private var filters: [MarbleChatSwitcherFilter] {
        MarbleChatSwitcher.filters(for: openConversations, ownerNames: ownerNames)
    }

    private var visible: [MarbleConversation] {
        MarbleChatSwitcher.filtered(openConversations, by: selectedFilter, ownerNames: ownerNames)
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 12) {
                HStack(spacing: 4) {
                    modeButton(.carousel, title: "Cards", symbol: "rectangle")
                    modeButton(.grid, title: "Grid", symbol: "square.grid.2x2")
                    Spacer()
                }
                .padding(.horizontal, 18)
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(filters) { filter in
                            filterButton(filter)
                        }
                    }
                    .padding(.horizontal, 18)
                }
                if mode == .carousel {
                    carousel
                } else {
                    grid
                }
                Button(action: onNewChat) {
                    Label("New chat", systemImage: "plus")
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 12)
                        .background(MarbleTheme.wash, in: MarbleTheme.panel)
                }
                .buttonStyle(.plain)
                .foregroundStyle(MarbleTheme.tint)
                .padding(.horizontal, 18)
                .padding(.bottom, 10)
                .accessibilityIdentifier("chat.switcher.new")
            }
            .background(MarbleTheme.paper)
            .navigationTitle("Chats")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { isPresented = false }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .marbleSheetSurface()
        .onChange(of: filters.map(\.id)) { _, ids in
            if !ids.contains(selectedFilter) { selectedFilter = "all" }
        }
        .task(id: openConversationIDs) {
            await store.loadChatSwitcherPreviews(for: openConversations)
        }
    }

    private var carousel: some View {
        Group {
            if visible.isEmpty {
                ContentUnavailableView("No open chats", systemImage: "bubble.left.and.bubble.right")
            } else {
                TabView {
                    ForEach(visible) { conversation in
                        MarbleSwitcherCard(
                            conversation: conversation,
                            select: { select(conversation) },
                            close: { closeChat(conversation.id) },
                            showsCloseButton: false,
                            closesOnSwipeUp: true
                        )
                            .padding(.horizontal, 22)
                    }
                }
                .tabViewStyle(.page(indexDisplayMode: .automatic))
                .animation(.spring(response: 0.32, dampingFraction: 0.84), value: openConversationIDs)
            }
        }
        .frame(maxHeight: .infinity)
        .accessibilityIdentifier("chat.switcher.carousel")
    }

    private var grid: some View {
        Group {
            if visible.isEmpty {
                ContentUnavailableView("No open chats", systemImage: "bubble.left.and.bubble.right")
            } else {
                ScrollView {
                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 12) {
                        ForEach(visible) { conversation in
                            MarbleSwitcherCard(
                                conversation: conversation,
                                select: { select(conversation) },
                                close: { closeChat(conversation.id) },
                                showsCloseButton: true,
                                closesOnSwipeUp: false
                            )
                            .accessibilityIdentifier("chat.switcher.grid.\(conversation.id)")
                        }
                    }
                    .padding(.horizontal, 18)
                    .padding(.vertical, 4)
                }
            }
        }
        .accessibilityIdentifier("chat.switcher.grid")
    }

    private func modeButton(_ value: Mode, title: String, symbol: String) -> some View {
        Button {
            mode = value
        } label: {
            Label(title, systemImage: symbol)
                .font(.caption.weight(.medium))
                .foregroundStyle(mode == value ? MarbleTheme.tint : MarbleTheme.muted)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(mode == value ? MarbleTheme.wash : .clear, in: Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(mode == value ? .isSelected : [])
    }

    private func filterButton(_ filter: MarbleChatSwitcherFilter) -> some View {
        let isSelected = selectedFilter == filter.id
        return Button {
            selectedFilter = filter.id
        } label: {
            Text(filter.title)
                .font(.caption.weight(.medium))
                .foregroundStyle(isSelected ? MarbleTheme.onTint : MarbleTheme.ink)
                .padding(.horizontal, 12)
                .padding(.vertical, 7)
                .background(isSelected ? MarbleTheme.tint : MarbleTheme.wash, in: Capsule())
        }
        .buttonStyle(.plain)
    }

    private func select(_ conversation: MarbleConversation) {
        recordOpened(conversation.id)
        navigation.openConversation(conversation.id)
        isPresented = false
    }

    private func recordOpened(_ id: String) {
        let current = MarbleOpenChats.orderedIDs(
            stored: MarbleOpenChats.decode(storedOpenChatIDs),
            conversations: conversations
        )
        storedOpenChatIDs = MarbleOpenChats.encode(MarbleOpenChats.opened(id, among: current))
    }

    private func closeChat(_ id: String) {
        let current = MarbleOpenChats.orderedIDs(
            stored: MarbleOpenChats.decode(storedOpenChatIDs),
            conversations: conversations
        )
        withAnimation(.spring(response: 0.32, dampingFraction: 0.84)) {
            storedOpenChatIDs = MarbleOpenChats.encode(MarbleOpenChats.closed(id, from: current))
        }
    }
}

private struct MarbleSwitcherCard: View {
    @EnvironmentObject private var store: MarbleStore
    let conversation: MarbleConversation
    let select: () -> Void
    let close: () -> Void
    let showsCloseButton: Bool
    let closesOnSwipeUp: Bool

    private var preview: String {
        store.transcript(for: conversation.id).last(where: { entry in
            guard !entry.text.isEmpty else { return false }
            if entry.kind == "user" { return true }
            guard entry.kind == "assistant" else { return false }
            return conversation.marbleId.map { entry.speaker.isEmpty || entry.speaker == $0 } ?? true
        })?.text
            ?? "Continue this conversation"
    }

    private var working: Bool {
        store.state.tasks.contains { $0.conversationId == conversation.id && $0.isRunning }
    }

    var body: some View {
        if closesOnSwipeUp {
            card.simultaneousGesture(
                DragGesture(minimumDistance: 24).onEnded { value in
                    guard value.translation.height < -70,
                          abs(value.translation.height) > abs(value.translation.width) else { return }
                    close()
                }
            )
        } else {
            card
        }
    }

    private var card: some View {
        Button(action: select) {
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    MarbleAvatar(
                        agent: MarbleAgent(agentName: store.agentName(forConversation: conversation.id) ?? "Marble") ?? .marble,
                        mood: working ? .thinking : .idle,
                        size: .list,
                        surface: .card,
                        isActive: working
                    )
                    Text(conversation.displayTitle)
                        .font(.headline)
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(2)
                    Spacer(minLength: 0)
                    if working { ProgressView().controlSize(.small) }
                }
                Text(preview)
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(4)
                    .frame(maxWidth: .infinity, minHeight: 64, alignment: .topLeading)
                Spacer(minLength: 0)
                if let time = MarbleMessageTime.relativeLabel(conversation.updatedAt) {
                    Text(time)
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                }
            }
            .padding(16)
            .frame(maxWidth: .infinity, minHeight: 190, alignment: .leading)
            .background(MarbleTheme.card, in: MarbleTheme.panel)
            .overlay(MarbleTheme.panel.strokeBorder(MarbleTheme.line, lineWidth: 0.6))
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Open \(conversation.displayTitle)")
        .overlay(alignment: .topTrailing) {
            if showsCloseButton {
                Button(action: close) {
                    Image(systemName: "xmark")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(MarbleTheme.muted)
                        .frame(width: 30, height: 30)
                        .background(MarbleTheme.card, in: Circle())
                        .overlay(Circle().strokeBorder(MarbleTheme.line, lineWidth: 0.6))
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Close \(conversation.displayTitle)")
                .accessibilityIdentifier("chat.switcher.close.\(conversation.id)")
                .padding(10)
            }
        }
    }
}
