import SwiftUI

/// The app's navigation, owned here and nowhere else: a store refresh can
/// update data but can never push a chat back on screen.
final class MarbleNavigationModel: ObservableObject {
    @Published var state = MarbleNavigation()

    func setChatPath(_ path: [ChatRoute]) {
        // The NavigationStack writes its path back on user pops; that is the
        // one legitimate external writer.
        state.chatPath = path
    }

    func selectTab(_ tab: MarbleTab) { state.selectTab(tab) }
    func openConversation(_ id: String) { state.openConversation(id) }
    func openMarble(_ id: String) { state.openMarble(id) }
    func openThread(_ id: String) { state.openThread(id) }
    func openMarbleInfo(_ id: String, fromEveryone: Bool = false) {
        state.openMarbleInfo(id, fromEveryone: fromEveryone)
    }
    func setEveryonePath(_ path: [ChatRoute]) { state.everyonePath = path }
    func openNewChat(_ id: String?) { state.openNewChat(id) }
    func openNewAgentChat(_ chat: MarbleConversation, agentId: String) {
        state.openNewAgentChat(chat, agentId: agentId)
    }
    func draftResolved(_ id: String) { state.draftResolved(id) }
    func deleted(_ id: String) { state.deleted(id) }
    func notificationTapped(_ id: String) { state.notificationTapped(id) }
    func openNeedsYou(_ target: MarbleNeedsYouTarget) { state.openNeedsYou(target) }
    func clearPendingNeedsYou() { state.clearPendingNeedsYou() }
    func queuePendingOpen(_ id: String) { state.queuePendingOpen(id) }
    func drainPendingOpen() -> String? { state.drainPendingOpen() }
    func signOut() { state.signOut() }
}

struct MarbleRootView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var showingNewChat = false

    @State private var modalHumanInput: MarbleHumanInputRequest?
    @State private var presentedModalTicket: String?
    @State private var dismissedModalTickets: Set<String> = []

    private var visibleActionSurface: (conversationId: String?, threadId: String?) {
        (
            navigation.state.visibleTranscriptConversation(
                namedConversation: { id in
                    store.prism.marbles.first { $0.id == id }?.conversationId
                },
                threadConversation: { id in
                    store.threadPage(id)?.thread.conversationId ?? store.threadUpdates[id]?.conversationId
                }
            ),
            navigation.state.visibleThreadId
        )
    }

    private func rendersInline(_ request: MarbleHumanInputRequest) -> Bool {
        let surface = visibleActionSurface
        guard surface.conversationId != nil || surface.threadId?.isEmpty == false else { return false }
        return MarbleChatActionMatching.humanInput(
            request,
            surfaceConversation: surface.conversationId,
            surfaceThread: surface.threadId
        )
    }

    private var modalHumanInputCandidate: MarbleHumanInputRequest? {
        return store.humanInputRequests.first { request in
            if dismissedModalTickets.contains(request.ticket) { return false }
            return !rendersInline(request)
        }
    }

    var body: some View {
        Group {
            if store.onboarded {
                if sizeClass == .regular || navigation.state.tab == .activity || navigation.state.tab == .settings {
                    tabs
                } else {
                    NavigationStack(path: compactPath) {
                        tabs
                            .navigationTitle(navigation.state.tab == .everyone ? "Chats" : "Agents")
                            .navigationBarTitleDisplayMode(.large)
                            .toolbar {
                                if navigation.state.tab == .everyone {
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
                                }
                                if navigation.state.tab == .everyone || navigation.state.tab == .marbles {
                                    ToolbarItem(placement: .topBarTrailing) { MarbleNavConnection() }
                                }
                            }
                            .navigationDestination(for: ChatRoute.self) { route in
                                MarbleChatDestination(route: route)
                                    .toolbarVisibility(.visible, for: .navigationBar)
                            }
                    }
                }
            } else {
                MarbleOnboardingView(expiredToken: store.needsToken)
            }
        }
        .marbleSurface()
        .tint(MarbleTheme.tint)
        .sheet(item: $modalHumanInput) { request in
            if request.isQuestion {
                MarbleHumanQuestionSheet(request: request)
            } else {
                MarbleHumanInputSheet(request: request)
            }
        }
        .alert("Couldn’t change host pause", isPresented: Binding(
            get: { store.hostPauseError != nil },
            set: { if !$0 { store.hostPauseError = nil } }
        )) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(store.hostPauseError ?? "")
        }
        .onChange(of: modalHumanInputCandidate, initial: true) { _, candidate in
            if candidate?.ticket != modalHumanInput?.ticket {
                modalHumanInput = candidate
            }
        }
        .onChange(of: modalHumanInput?.ticket) { _, ticket in
            if let ticket {
                presentedModalTicket = ticket
            } else if let ticket = presentedModalTicket {
                presentedModalTicket = nil
                if let request = store.humanInputRequests.first(where: { $0.ticket == ticket }),
                   !rendersInline(request) {
                    dismissedModalTickets.insert(ticket)
                }
            }
        }
        .task { store.start() }
        .onAppear {
            if let id = navigation.drainPendingOpen(), !store.isDeletedConversation(id) {
                navigation.notificationTapped(id)
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .marbleOpenConversation)) { note in
            guard let id = note.object as? String, !store.isDeletedConversation(id) else { return }
            navigation.notificationTapped(id)
        }
        .onReceive(NotificationCenter.default.publisher(for: .marbleOpenNeedsYou)) { note in
            guard let target = note.object as? MarbleNeedsYouTarget,
                  !store.isDeletedConversation(target.conversationId) else { return }
            navigation.openNeedsYou(target)
        }
        .onChange(of: store.onboarded) { _, onboarded in
            if !onboarded { navigation.signOut() }
        }
    }

    private var compactPath: Binding<[ChatRoute]> {
        Binding {
            switch navigation.state.tab {
            case .everyone: navigation.state.everyonePath
            case .marbles: navigation.state.chatPath
            case .activity, .settings: []
            }
        } set: { path in
            switch navigation.state.tab {
            case .everyone: navigation.setEveryonePath(path)
            case .marbles: navigation.setChatPath(path)
            case .activity, .settings: break
            }
        }
    }

    private var tabs: some View {
        TabView(selection: Binding(
            get: { navigation.state.tab }, set: { navigation.selectTab($0) }
        )) {
            Tab("Chats", systemImage: "bubble.left.and.bubble.right", value: MarbleTab.everyone) {
                if sizeClass == .regular {
                    EveryoneTabView()
                } else {
                    ChatsHubView(showingNewChat: $showingNewChat)
                }
            }
            .accessibilityIdentifier("tab.chats")
            Tab("Agents", systemImage: "person.2", value: MarbleTab.marbles) {
                if sizeClass == .regular {
                    MarblesTabView()
                } else {
                    MarblesView()
                }
            }
            .accessibilityIdentifier("tab.marbles")
            Tab("Activity", systemImage: "waveform.path", value: MarbleTab.activity) {
                NavigationStack { ActivityView(isRootTab: true) }
            }
            .accessibilityIdentifier("tab.activity")
            .badge(store.state.approvals.count + store.memory.suggestions.count)
            Tab("Settings", systemImage: "gearshape", value: MarbleTab.settings) {
                NavigationStack { SettingsView() }
            }
            .accessibilityIdentifier("tab.settings")
        }
    }
}

extension View {
    func marbleHostNotices(visible: Bool = true) -> some View {
        marbleChatBar(edge: .bottom) {
            if visible { MarbleHostNotices() }
        }
    }
}

struct MarbleHostNotices: View {
    @EnvironmentObject private var store: MarbleStore
    @AppStorage("marble.dismissedHostBuild") private var dismissedHostBuild = ""

    private var hostBuildKey: String? {
        guard let endpoint = store.endpoint,
              let identity = store.hostBuild?.sourceTreeID ?? store.hostBuild?.commitID else { return nil }
        return "\(endpoint.displayHost)@\(identity)"
    }

    private var showBuildNotice: Bool {
        store.hostVersionMismatch && hostBuildKey != dismissedHostBuild
    }

    var body: some View {
        notices
            .onChange(of: hostBuildKey, initial: true) { _, current in
                if let current, current != dismissedHostBuild { dismissedHostBuild = "" }
            }
    }

    @ViewBuilder private var notices: some View {
        if store.control.paused || showBuildNotice {
            VStack(alignment: .leading, spacing: 4) {
                if store.control.paused {
                    MarbleAdaptiveRow(spacing: 8) {
                        VStack(alignment: .leading, spacing: 2) {
                            Label("Paused", systemImage: "pause.circle")
                                .font(.subheadline.weight(.semibold))
                            Text("New messages wait until you resume the host.")
                                .font(.footnote)
                                .foregroundStyle(MarbleTheme.muted)
                        }
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        MarbleInlineButton(title: "Resume") { Task { await store.setPaused(false) } }
                            .disabled(store.changingHostPause)
                            .accessibilityIdentifier("host.resume")
                    }
                    .foregroundStyle(MarbleTheme.ink)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 4)
                    .background(MarbleTheme.card, in: MarbleTheme.panel)
                    .accessibilityElement(children: .contain)
                    .accessibilityIdentifier("host.paused")
                }
                if showBuildNotice {
                    HStack(spacing: 8) {
                        Label("Marble and your host are on different builds.", systemImage: "info.circle")
                            .fixedSize(horizontal: false, vertical: true)
                            .accessibilityIdentifier("host.versionMismatch")
                        Spacer(minLength: 0)
                        Button {
                            dismissedHostBuild = hostBuildKey ?? ""
                        } label: {
                            Image(systemName: "xmark")
                                .frame(width: 44, height: 44)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Dismiss build notice")
                    }
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.muted)
                }
            }
            .frame(maxWidth: 660, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.vertical, 4)
            .frame(maxWidth: .infinity)
        }
    }
}

struct EveryoneTabView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var showingNewChat = false

    var body: some View {
        NavigationStack(path: Binding(
            get: { navigation.state.everyonePath }, set: { navigation.setEveryonePath($0) }
        )) {
            ChatsHubView(showingNewChat: $showingNewChat)
                .navigationDestination(for: ChatRoute.self) { route in
                    MarbleChatDestination(route: route)
                }
        }
        .onAppear {
            if let id = navigation.drainPendingOpen(), !store.isDeletedConversation(id) {
                navigation.notificationTapped(id)
            }
        }
    }
}

struct MarblesTabView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.horizontalSizeClass) private var sizeClass

    var body: some View {
        Group {
            if sizeClass == .regular {
                NavigationSplitView {
                    MarblesView(
                        selection: navigation.state.chatPath.first,
                        onSelect: { navigation.setChatPath([$0]) }
                    )
                    .navigationSplitViewColumnWidth(min: 260, ideal: 320, max: 380)
                    .containerBackground(MarbleTheme.paper, for: .navigationSplitView)
                } detail: {
                    stack(root: {
                        VStack(spacing: 12) {
                            PocketPair().frame(width: 80, height: 80)
                            Text("Start a chat").font(.subheadline.weight(.semibold))
                            Text("Choose an agent to start a conversation.")
                                .font(.subheadline)
                                .foregroundStyle(MarbleTheme.muted)
                        }
                        .multilineTextAlignment(.center)
                        .padding(16)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .marbleSurface()
                    })
                }
                .navigationSplitViewStyle(.balanced)
            } else {
                stack(root: { MarblesView() })
            }
        }
        .onAppear {
            if let id = navigation.drainPendingOpen(), !store.isDeletedConversation(id) {
                navigation.notificationTapped(id)
            }
        }
    }

    private func stack<Root: View>(@ViewBuilder root: () -> Root) -> some View {
        NavigationStack(path: Binding(
            get: { navigation.state.chatPath }, set: { navigation.setChatPath($0) }
        )) {
            root()
                .navigationDestination(for: ChatRoute.self) { route in
                    MarbleChatDestination(route: route)
                }
        }
    }
}

private struct MarbleChatDestination: View {
    let route: ChatRoute

    var body: some View {
        switch route {
        case .everyoneLive: EveryoneHistoryView()
        case .agentChats(let id): AgentChatsListView(marbleId: id)
        case .marbleChats: ConversationListView()
        case .archivedChats: ArchivedChatsView()
        case .marbleChat(let id): MarbleChatScreen(marbleId: id)
        case .marbleInfo(let id): MarbleInfoView(marbleId: id)
        case .conversation, .draft: MarbleChatView(route: route)
        default: MarbleThreadDestination(route: route)
        }
    }
}

struct MarbleChatView: View {
    /// `.draft` for a not-yet-created chat, `.conversation(id)` otherwise.
    var route: ChatRoute

    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @AppStorage("marble.openChatIDs") private var storedOpenChatIDs = ""
    @State private var draft = ""

    private var conversationId: String? {
        if case let .conversation(id) = route { return id }
        return nil
    }
    @State private var renaming = false
    @State private var renameDraft = ""
    @State private var confirmDelete = false
    @State private var exportURL: ExportFile?
    @State private var showsInfo = false
    @State private var showsCollaboration = false
    @State private var showsChatSwitcher = false
    @State private var showsCommands = false
    @State private var offeredCommands: [MarbleCommand] = []
    @State private var commandResult: MarbleCommandResult?

    private var currentTitle: String {
        conversationId.flatMap { store.state.conversation($0) }?.title ?? ""
    }

    private var agent: MarblePrismMarble? {
        let id = conversationId.flatMap { store.state.conversation($0)?.marbleId }
            ?? conversationId.flatMap { chat in
                store.prism.marbles.first { !$0.isDefault && $0.conversationId == chat }?.id
            }
        return store.prism.marbles.first { id == nil ? $0.isDefault : $0.id == id }
    }

    private func recordOpenedConversation(_ id: String) {
        let current = MarbleOpenChats.orderedIDs(
            stored: MarbleOpenChats.decode(storedOpenChatIDs),
            conversations: store.state.conversations
        )
        storedOpenChatIDs = MarbleOpenChats.encode(MarbleOpenChats.opened(id, among: current))
    }

    var body: some View {
        TranscriptView(conversationId: conversationId)
        .marbleComposerInset {
            ComposerBar(
                draft: $draft,
                isWorking: store.isWorking,
                notice: store.errorMessage,
                attachmentScopeId: conversationId ?? "default",
                onSend: send,
                onSendWithAttachments: sendWithAttachments,
                onSteer: steer,
                onSteerWithAttachments: steerWithAttachments,
                onStop: { Task { await store.cancelActiveTask() } }
            )
        }
        .onAppear {
            store.selectedConversationId = conversationId
            if let conversationId { recordOpenedConversation(conversationId) }
        }
        .onDisappear {
            if store.selectedConversationId == conversationId {
                store.selectedConversationId = nil
            }
        }
        .navigationBarTitleDisplayMode(.inline)
        .marbleNativeScrollEdge(navigationBarVisibility: .visible)
        .toolbar {
            ToolbarItem(placement: .principal) {
                let chatTitle = conversationId.flatMap { store.state.conversation($0) }?.displayTitle ?? "New chat"
                let primaryTitle = agent?.name ?? chatTitle
                let secondaryTitle = agent != nil && chatTitle != agent?.name ? chatTitle : nil
                MarbleTitleView(title: primaryTitle,
                                subtitle: secondaryTitle,
                                avatar: agent.map(store.rosterStyle(for:))
                                    ?? .init(name: "Marble", hue: MarbleSpeakerStyle.defaultHue),
                                avatarWorking: store.isWorking)
            }
            if conversationId != nil {
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        showsChatSwitcher = true
                    } label: {
                        Image(systemName: "square.stack.3d.up")
                    }
                    .accessibilityLabel("Switch chats")
                    .accessibilityIdentifier("chat.switcher.open")
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        if let conversationId {
                            NavigationLink(value: ChatRoute.find(conversationId)) {
                                Label("Find in chat", systemImage: "magnifyingglass")
                            }
                        }
                        if let conversationId {
                            Button("Chat info", systemImage: "info.circle") { showsInfo = true }
                            Button("Marbles working together", systemImage: "person.2") { showsCollaboration = true }
                            Button("Commands", systemImage: "command") { showsCommands = true }
                            Button("Compact chat", systemImage: "arrow.down.right.and.arrow.up") {
                                executeCommand("compact", conversationId: conversationId)
                            }
                            Button("Fork chat", systemImage: "arrow.triangle.branch") {
                                Task {
                                    if let id = await store.fork(conversationId: conversationId, from: nil) {
                                        navigation.openConversation(id)
                                    }
                                }
                            }
                        }
                        Button("Rename", systemImage: "pencil") { renameDraft = currentTitle; renaming = true }
                        if let conversationId {
                            let archived = store.state.conversation(conversationId)?.archived == true
                            Button(archived ? "Restore" : "Archive", systemImage: "archivebox") {
                                Task { await store.archiveConversation(conversationId, archived: !archived) }
                            }
                        }
                        Button("Export chat", systemImage: "square.and.arrow.up") {
                            Task { if let url = await store.exportFile(conversationId: conversationId) { exportURL = ExportFile(url: url) } }
                        }
                        Button("Delete", systemImage: "trash", role: .destructive) { confirmDelete = true }
                    } label: {
                        Image(systemName: "ellipsis")
                    }
                    .accessibilityLabel("Chat actions")
                }
            }
            if let conversationId {
                ToolbarItem(placement: .topBarTrailing) {
                    MarbleThreadInboxLink(conversationId: conversationId)
                }
            }
        }
        .alert("Rename chat", isPresented: $renaming) {
            TextField("Title", text: $renameDraft)
            Button("Cancel", role: .cancel) {}
            Button("Save") {
                if let conversation = store.state.conversation(conversationId ?? "") {
                    Task { await store.rename(conversation, title: renameDraft) }
                }
            }
        }
        .confirmationDialog("Delete this chat?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button("Delete", role: .destructive) {
                if let conversationId {
                    Task {
                        if await store.delete(conversationId: conversationId) {
                            navigation.deleted(conversationId)
                        }
                    }
                }
            }
        }
        .sheet(isPresented: $showsInfo) {
            if let conversationId { MarbleChatInfoView(conversationId: conversationId) }
        }
        .sheet(isPresented: $showsCollaboration) {
            if let conversationId {
                MarbleCollaborationSheet(
                    entries: store.withLiveToolRows(store.transcript(for: conversationId), conversationId: conversationId),
                    liveTools: store.collaborationTools(for: conversationId),
                    tasks: store.state.tasks
                )
            } else {
                MarbleCollaborationSheet(entries: [], liveTools: [], tasks: [])
            }
        }
        .sheet(isPresented: $showsChatSwitcher) {
            MarbleChatSwitcherSheet(isPresented: $showsChatSwitcher) {
                showsChatSwitcher = false
                navigation.openNewChat(nil)
            }
        }
        .sheet(isPresented: $showsCommands) {
            if let conversationId { MarbleCommandsView(conversationId: conversationId) }
        }
        .sheet(item: $commandResult) { result in
            MarbleCommandResultView(result: result)
        }
        .task {
            offeredCommands = await store.commands()
        }
        .sheet(item: $exportURL) { file in
            ShareLink(item: file.url) { Label("Share \(file.url.lastPathComponent)", systemImage: "square.and.arrow.up") }
                .padding()
                .marbleSheetSurface()
        }
    }

    private func send(_ text: String) -> Bool {
        sendWithAttachments(text, [])
    }

    private func sendWithAttachments(_ text: String, _ attachments: [MarbleAttachment]) -> Bool {
        if attachments.isEmpty, let conversationId,
           case .action(let name) = MarbleComposerDispatch.resolve(text, offered: offeredCommands) {
            executeCommand(name, conversationId: conversationId)
            return true
        }
        return store.send(
            text,
            to: .conversation(conversationId),
            entries: store.transcript(for: conversationId),
            attachments: attachments
        ) { [weak navigation] id in
            if case .draft = route { navigation?.draftResolved(id) }
        }
    }

    private func executeCommand(_ name: String, conversationId: String) {
        Task {
            let outcome = await store.runCommand(name, conversationId: conversationId)
            commandResult = MarbleCommandResult(name: name, outcome: outcome)
        }
    }

    /// Queue a follow-up to run right after the active turn finishes.
    private func steer(_ text: String) async -> Bool {
        await steerWithAttachments(text, [])
    }

    private func steerWithAttachments(_ text: String, _ attachments: [MarbleAttachment]) async -> Bool {
        return await store.queueFollowUp(
            text,
            conversationId: store.selectedConversationId ?? conversationId,
            marbleId: conversationId.flatMap { store.state.conversation($0)?.marbleId },
            attachments: attachments
        )
    }
}

/// A command typed in the composer, answered like the Commands sheet.
struct MarbleCommandResult: Identifiable {
    let id = UUID()
    var name: String
    var outcome: String
}

struct MarbleCommandResultView: View {
    let result: MarbleCommandResult
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section("Result") { Text(result.outcome).textSelection(.enabled) }
            }
            .navigationTitle("/\(result.name)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .accessibilityIdentifier("command.result")
        }
        .presentationDetents([.medium, .large])
    }
}

/// The share sheet needs an Identifiable payload.
private struct ExportFile: Identifiable {
    var url: URL
    var id: String { url.absoluteString }
}

/// Chat info: model and usage for one chat, read from the host.
struct MarbleChatInfoView: View {
    let conversationId: String
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var stats: MarbleConversationStats?

    var body: some View {
        NavigationStack {
            Form {
                Section(header: MarbleSectionHeader("Chat")) {
                    MarbleValueRow("Model", value: stats?.model.flatMap { $0.isEmpty ? nil : $0 } ?? "Host default")
                    MarbleValueRow("Turns", value: count(stats?.turns))
                    MarbleValueRow("Messages", value: count(stats?.messages))
                    MarbleValueRow("Tool calls", value: count(stats?.toolCalls))
                    MarbleValueRow("Attachments", value: count(stats?.attachments))
                }
                .marbleRowBackground()
                Section(header: MarbleSectionHeader("Tokens")) {
                    MarbleValueRow("Input", value: count(stats?.inputTokens))
                    MarbleValueRow("Output", value: count(stats?.outputTokens))
                    MarbleValueRow("Cached", value: count(stats?.cacheReadTokens))
                }
                .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle("Chat info")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .accessibilityIdentifier("chat.info")
        }
        .task { stats = await store.conversationStats(conversationId) }
        .presentationDetents([.medium, .large])
    }

    private func count(_ value: Int?) -> String {
        value.map { $0.formatted() } ?? "–"
    }
}

/// The host's chat commands, from Core's catalogue and Marble's own, run on
/// this chat with the outcome shown in plain words.
struct MarbleCommandsView: View {
    let conversationId: String
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var commands: [MarbleCommand] = []
    @State private var loading = true
    @State private var running: String?
    @State private var outcome: String?

    var body: some View {
        NavigationStack {
            List {
                if let outcome {
                    Section("Result") { Text(outcome).textSelection(.enabled) }
                }
                Section {
                    ForEach(commands) { command in
                        Button {
                            Task {
                                running = command.name
                                outcome = await store.runCommand(command.name, conversationId: conversationId)
                                running = nil
                            }
                        } label: {
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text("/\(command.name)").font(.body.monospaced())
                                    if let description = command.description, !description.isEmpty {
                                        Text(description).font(.footnote).foregroundStyle(.secondary)
                                    }
                                }
                                Spacer()
                                if running == command.name { ProgressView() }
                            }
                        }
                        .disabled(running != nil)
                    }
                } footer: {
                    if !loading && commands.isEmpty { Text("Your host has no commands for this chat.") }
                }
            }
            .overlay { if loading { ProgressView() } }
            .navigationTitle("Commands")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .task {
                commands = await store.commands()
                loading = false
            }
        }
    }
}

/// Core asked for a secret mid-task. It goes only to the named destination
/// and is never saved or shown in the chat.
struct MarbleHumanQuestionCard: View {
    @EnvironmentObject private var store: MarbleStore
    let request: MarbleHumanInputRequest
    let onAnswered: (String) -> Void
    @State private var chosen: [Int: Set<String>] = [:]
    @State private var typed: [Int: String] = [:]
    @State private var sending = false
    @State private var problem: String?

    private var questions: [MarbleHumanQuestion] { request.questions ?? [] }
    private var answers: [[String]] {
        questions.enumerated().map { index, question in
            question.answers(chosen: chosen[index] ?? [], typed: typed[index] ?? "")
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 9) {
                MarbleAvatar(
                    agent: MarbleAgent(agentName: request.agentName
                        ?? store.agentName(forConversation: request.conversationId) ?? "Marble")
                        ?? .marble,
                    mood: .thinking,
                    size: .activity,
                    surface: .card,
                    isActive: false
                )
                Text("\(request.agentName ?? store.agentName(forConversation: request.conversationId) ?? "Marble") asks")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(MarbleTheme.tint)
            }
            ForEach(Array(questions.enumerated()), id: \.offset) { index, question in
                VStack(alignment: .leading, spacing: 8) {
                    Text(question.question)
                        .font(.body.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                    ForEach(question.options ?? [], id: \.label) { option in
                        Button {
                            toggle(option.label, in: index, multiple: question.multiSelect == true)
                        } label: {
                            HStack(alignment: .top, spacing: 8) {
                                Image(systemName: chosen[index]?.contains(option.label) == true
                                      ? "checkmark.circle.fill" : "circle")
                                    .foregroundStyle(chosen[index]?.contains(option.label) == true
                                                     ? MarbleTheme.tint : MarbleTheme.muted)
                                VStack(alignment: .leading, spacing: 2) {
                                    HStack(spacing: 6) {
                                        Text(option.label).foregroundStyle(MarbleTheme.ink)
                                        if option.recommended == true {
                                            Text("Recommended")
                                                .font(.caption2.weight(.semibold))
                                                .foregroundStyle(MarbleTheme.tint)
                                        }
                                    }
                                    if let detail = option.description, !detail.isEmpty {
                                        Text(detail).font(.caption).foregroundStyle(MarbleTheme.muted)
                                    }
                                }
                                Spacer(minLength: 0)
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                    Group {
                        if question.isSecret {
                            SecureField(
                                (question.options ?? []).isEmpty ? "Your answer" : "Something else",
                                text: answerBinding(for: index, question: question)
                            )
                        } else {
                            TextField(
                                (question.options ?? []).isEmpty ? "Your answer" : "Something else",
                                text: answerBinding(for: index, question: question),
                                axis: .vertical
                            )
                        }
                    }
                    .font(.footnote)
                    .padding(8)
                    .background(MarbleTheme.wash, in: RoundedRectangle(cornerRadius: 9))
                }
            }
            if let problem { Text(problem).font(.caption).foregroundStyle(MarbleTheme.problem) }
            HStack {
                Button("Skip") { answer(nil) }
                    .foregroundStyle(MarbleTheme.muted)
                Spacer()
                Button("Send") { answer(answers) }
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(MarbleTheme.onTint)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 8)
                    .background(MarbleTheme.tint, in: Capsule())
                    .disabled(answers.isEmpty || answers.contains { $0.isEmpty } || sending)
            }
        }
        .padding(14)
        .background(MarbleTheme.card, in: MarbleTheme.panel)
        .overlay(MarbleTheme.panel.strokeBorder(MarbleTheme.line, lineWidth: 0.6))
        .accessibilityIdentifier("chat.question.card")
    }

    private func answerBinding(for index: Int, question: MarbleHumanQuestion) -> Binding<String> {
        Binding(
            get: { typed[index] ?? "" },
            set: { value in
                typed[index] = value
                if question.multiSelect != true, !value.isEmpty { chosen[index] = [] }
            }
        )
    }

    private func toggle(_ label: String, in index: Int, multiple: Bool) {
        var selected = chosen[index] ?? []
        if selected.contains(label) {
            selected.remove(label)
        } else {
            if !multiple { selected.removeAll(); typed[index] = "" }
            selected.insert(label)
        }
        chosen[index] = selected
    }

    private func maskedResponse(_ value: [[String]]?) -> String {
        guard let value else { return "Skipped" }
        let response = value.enumerated().flatMap { index, answers in
            guard index < questions.count, questions[index].isSecret else { return answers }
            return answers.map { _ in "••••••••" }
        }.joined(separator: ", ")
        return response.isEmpty ? "Skipped" : response
    }

    private func clearSecretAnswers() {
        for index in questions.indices where questions[index].isSecret {
            typed[index] = ""
        }
    }

    private func answer(_ value: [[String]]?) {
        guard !sending else { return }
        sending = true
        Task {
            let issue = await store.answerHumanInput(request, secret: nil, answers: value)
            problem = issue
            sending = false
            if issue == nil {
                clearSecretAnswers()
                onAnswered(maskedResponse(value))
            }
        }
    }
}

struct MarbleHumanQuestionSheet: View {
    let request: MarbleHumanInputRequest
    @EnvironmentObject private var store: MarbleStore
    @State private var chosen: [Int: Set<String>] = [:]
    @State private var typed: [Int: String] = [:]
    @State private var sending = false
    @State private var problem: String?

    private var questions: [MarbleHumanQuestion] { request.questions ?? [] }

    private var answers: [[String]] {
        questions.enumerated().map { index, question in
            question.answers(chosen: chosen[index] ?? [], typed: typed[index] ?? "")
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                ForEach(Array(questions.enumerated()), id: \.offset) { index, question in
                    Section {
                        Text(question.question)
                            .foregroundStyle(MarbleTheme.ink)
                        ForEach(question.options ?? [], id: \.label) { option in
                            Button {
                                toggle(option.label, in: index, multiple: question.multiSelect == true)
                            } label: {
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        HStack(spacing: 6) {
                                            Text(option.label).foregroundStyle(MarbleTheme.ink)
                                            if option.recommended == true {
                                                Text("Recommended")
                                                    .font(.caption2.weight(.semibold))
                                                    .foregroundStyle(MarbleTheme.tint)
                                            }
                                        }
                                        if let detail = option.description, !detail.isEmpty {
                                            Text(detail)
                                                .font(.footnote)
                                                .foregroundStyle(MarbleTheme.muted)
                                        }
                                    }
                                    Spacer()
                                    if chosen[index]?.contains(option.label) == true {
                                        Image(systemName: "checkmark")
                                            .foregroundStyle(MarbleTheme.tint)
                                    }
                                }
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityAddTraits(
                                chosen[index]?.contains(option.label) == true ? .isSelected : []
                            )
                        }
                        Group {
                            if question.isSecret {
                                SecureField(
                                    (question.options ?? []).isEmpty ? "Your answer" : "Something else",
                                    text: answerBinding(for: index, question: question)
                                )
                            } else {
                                TextField(
                                    (question.options ?? []).isEmpty ? "Your answer" : "Something else",
                                    text: answerBinding(for: index, question: question),
                                    axis: .vertical
                                )
                            }
                        }
                    } header: {
                        if let header = question.header, !header.isEmpty { Text(header) }
                    } footer: {
                        if index == questions.count - 1, let problem {
                            Text(problem).foregroundStyle(MarbleTheme.problem)
                        }
                    }
                }
            }
            .navigationTitle(
                (request.agentName ?? store.agentName(forConversation: request.conversationId)).map { "\($0) asks" } ?? "Question"
            )
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Skip") { answer(nil) }.disabled(sending)
                }
                ToolbarItem(placement: .confirmationAction) {
                    if sending {
                        ProgressView()
                    } else {
                        Button("Send") { answer(answers) }
                            .disabled(answers.isEmpty || answers.contains { $0.isEmpty })
                    }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .interactiveDismissDisabled()
    }

    private func answerBinding(for index: Int, question: MarbleHumanQuestion) -> Binding<String> {
        Binding(
            get: { typed[index] ?? "" },
            set: { value in
                typed[index] = value
                if question.multiSelect != true, !value.isEmpty { chosen[index] = [] }
            }
        )
    }

    private func toggle(_ label: String, in index: Int, multiple: Bool) {
        var set = chosen[index] ?? []
        if set.contains(label) {
            set.remove(label)
        } else {
            if !multiple { set = []; typed[index] = "" }
            set.insert(label)
        }
        chosen[index] = set
    }

    private func answer(_ value: [[String]]?) {
        sending = true
        Task {
            let issue = await store.answerHumanInput(request, secret: nil, answers: value)
            problem = issue
            sending = false
            if issue == nil {
                for index in questions.indices where questions[index].isSecret {
                    typed[index] = ""
                }
            }
        }
    }
}

struct MarbleHumanInputSheet: View {
    let request: MarbleHumanInputRequest
    @EnvironmentObject private var store: MarbleStore
    @State private var secret = ""
    @State private var sending = false
    @State private var problem: String?
    @FocusState private var focused: Bool

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text(request.purpose)
                        .foregroundStyle(MarbleTheme.ink)
                    LabeledContent("Sent only to", value: request.host)
                    if let operation = request.operation, !operation.isEmpty {
                        LabeledContent("For", value: operation)
                    }
                }
                Section {
                    SecureField("Secret", text: $secret)
                        .textContentType(.password)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .focused($focused)
                        .submitLabel(.send)
                        .onSubmit(send)
                } footer: {
                    Text(problem ?? "\(request.agentName ?? store.agentName(forConversation: request.conversationId) ?? "Marble") passes it straight to this request. It isn't saved or shown in the chat.")
                        .foregroundStyle(problem == nil ? MarbleTheme.muted : MarbleTheme.problem)
                }
            }
            .navigationTitle(
                (request.agentName ?? store.agentName(forConversation: request.conversationId)).map { "\($0) needs a secret" }
                    ?? "Secret needed"
            )
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Decline") { answer(nil) }.disabled(sending)
                }
                ToolbarItem(placement: .confirmationAction) {
                    if sending {
                        ProgressView()
                    } else {
                        Button("Send", action: send)
                            .disabled(secret.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
            .onAppear { focused = true }
        }
        .presentationDetents([.medium, .large])
        .interactiveDismissDisabled()
    }

    private func send() {
        guard !secret.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        answer(secret)
    }

    private func answer(_ value: String?) {
        sending = true
        Task {
            problem = await store.answerHumanInput(request, secret: value)
            sending = false
            if problem == nil { secret = "" }
        }
    }
}
