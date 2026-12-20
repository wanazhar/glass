import SwiftUI

struct EveryoneView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var naming = false
    @State private var title = ""
    @State private var deleting: MarbleThread?
    @State private var failed = false
    @State private var loadFailed = false
    @State private var archived = false

    private var threads: [MarbleThread] { store.everyoneThreadList ?? [] }

    private struct RefreshKey: Equatable {
        let updates: [String: MarbleThread]
        let revision: UInt64
        let streamRevision: UInt64
    }

    var body: some View {
        List {
            let active = threads.filter { !$0.archived }
            if store.everyoneThreadList == nil {
                if loadFailed {
                    MarbleEmptyState(title: Text("Couldn’t load threads"),
                                     systemImage: "bubble.left.and.bubble.right") {
                        MarbleInlineButton(title: "Retry") { Task { await load(reportFailure: true) } }
                    }
                    .marbleRowBackground()
                } else {
                    MarbleListSkeleton()
                }
            } else if active.isEmpty {
                MarbleEmptyState("No threads yet", description: Text("Start a thread to talk with Everyone."),
                                 systemImage: "bubble.left.and.bubble.right")
                    .marbleRowBackground()
            }
            ForEach(active) { thread in
                NavigationLink(value: ChatRoute.thread(thread.id)) {
                    row(thread)
                }
                .swipeActions {
                    Button("Delete", systemImage: "trash", role: .destructive) { deleting = thread }
                    Button("Archive", systemImage: "archivebox") { update(thread, action: "archive") }
                        .tint(MarbleTheme.tint)
                }
                .marbleRowBackground()
            }
            Section {
                NavigationLink {
                    EveryoneHistoryView()
                } label: {
                    Label("Earlier messages", systemImage: "clock")
                        .frame(minHeight: 44)
                }
                Button {
                    archived = true
                } label: {
                    Label("Archived", systemImage: "archivebox")
                        .frame(minHeight: 44)
                }
                .buttonStyle(.plain)
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .marbleHostNotices()
        .navigationTitle("Everyone")
        .navigationBarTitleDisplayMode(.inline)
        .animation(reduceMotion ? nil : .default, value: threads)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    title = ""
                    naming = true
                } label: {
                    Image(systemName: "bubble.left.and.bubble.right")
                        .frame(minWidth: 44, minHeight: 44)
                }
                .accessibilityLabel("New Everyone thread")
            }
            ToolbarItem(placement: .topBarLeading) { MarbleNavConnection() }
        }
        .alert("New Everyone thread", isPresented: $naming) {
            TextField("Thread title", text: $title)
            Button("Cancel", role: .cancel) {}
            Button("Create") { create() }
                .disabled(title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .confirmationDialog("Delete this thread?", isPresented: Binding(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } }
        ), titleVisibility: .visible, presenting: deleting) { thread in
            Button("Delete thread", role: .destructive) { update(thread, action: "delete") }
        }
        .alert("Couldn’t update threads", isPresented: $failed) {
            Button("OK", role: .cancel) {}
        }
        .navigationDestination(isPresented: $archived) {
            List(threads.filter(\.archived)) { thread in
                HStack {
                    row(thread)
                    MarbleInlineButton(title: "Restore") { update(thread, action: "restore") }
                        .accessibilityLabel("Restore \(thread.displayTitle)")
                }
                .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle("Archived")
            .navigationBarTitleDisplayMode(.inline)
        }
        .task(id: RefreshKey(updates: store.threadUpdates, revision: store.threadHostRevision,
                             streamRevision: store.threadStreamRevision)) { await load() }
        .refreshable { await load(reportFailure: true) }
    }

    private func row(_ thread: MarbleThread) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(thread.displayTitle).font(.subheadline.weight(.semibold))
            if let time = MarbleMessageTime.relativeLabel(thread.summary.lastActivityAt) {
                Text(time)
                    .font(.footnote)
                    .foregroundStyle(MarbleTheme.muted)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
    }

    private func load(reportFailure: Bool = false) async {
        do {
            try await store.refreshEveryoneThreads()
            loadFailed = false
        } catch is CancellationError {
        } catch {
            guard !Task.isCancelled else { return }
            if store.everyoneThreadList == nil { loadFailed = true }
            else if reportFailure { failed = true }
        }
    }

    private func create() {
        Task {
            do {
                let thread = try await store.startEveryoneThread(title: title)
                navigation.setEveryonePath([.thread(thread.id)])
            } catch is CancellationError {
            } catch {
                failed = true
            }
        }
    }

    private func update(_ thread: MarbleThread, action: String) {
        Task {
            do {
                try await store.updateEveryoneThread(thread.id, action: action)
                await load(reportFailure: true)
            } catch is CancellationError {
            } catch {
                failed = true
            }
        }
    }
}

private extension MarbleThread {
    var displayTitle: String {
        if !title.isEmpty { return title }
        return parentPreview.isEmpty ? "Thread" : parentPreview
    }
}

struct MarbleThreadInboxLink: View {
    let conversationId: String

    var body: some View {
        NavigationLink(value: ChatRoute.threadInbox(conversationId)) {
            Label("Threads", systemImage: "bubble.left.and.text.bubble.right")
        }
        .accessibilityLabel("Threads")
    }
}

struct MarbleChatTools: View {
    @EnvironmentObject private var store: MarbleStore
    let conversationId: String
    @State private var confirmDelete = false
    @State private var showsCollaboration = false

    private var collaborationEntries: [MarbleEntry] {
        store.withLiveToolRows(store.transcript(for: conversationId), conversationId: conversationId)
    }

    var body: some View {
        Menu("Chat options", systemImage: "ellipsis") {
            Button("Marbles working together", systemImage: "person.2") {
                showsCollaboration = true
            }
            MarbleThreadInboxLink(conversationId: conversationId)
            NavigationLink(value: ChatRoute.find(conversationId)) {
                Label("Find", systemImage: "magnifyingglass")
            }
            let archived = store.state.conversation(conversationId)?.archived == true
            Button(archived ? "Restore" : "Archive", systemImage: "archivebox") {
                Task { await store.archiveConversation(conversationId, archived: !archived) }
            }
            Button("Delete", systemImage: "trash", role: .destructive) { confirmDelete = true }
        }
        .confirmationDialog("Delete this chat?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button("Delete", role: .destructive) {
                Task { _ = await store.delete(conversationId: conversationId) }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("You can restore it from Recently Deleted for seven days.")
        }
        .sheet(isPresented: $showsCollaboration) {
            MarbleCollaborationSheet(
                entries: collaborationEntries,
                liveTools: store.collaborationTools(for: conversationId),
                tasks: store.state.tasks
            )
        }
    }
}

struct MarbleThreadDestination: View {
    let route: ChatRoute

    var body: some View {
        switch route {
        case .find(let conversationId):
            MarbleFindView(conversationId: conversationId)
        case .threadInbox(let conversationId):
            if conversationId == everyoneConversationId {
                EveryoneView()
            } else {
                MarbleThreadInbox(conversationId: conversationId)
            }
        case .thread(let id):
            MarbleThreadView(id: id)
        case .searchHit(_, let threadId?, let entryId):
            MarbleThreadView(id: threadId, initialEntryId: entryId)
        case .searchHit(let conversationId, nil, let entryId?):
            MarbleHistoryView(conversationId: conversationId, entryId: entryId)
        case .searchHit(let conversationId, nil, nil):
            MarbleLatestChat(conversationId: conversationId)
        default:
            EmptyView()
        }
    }
}

private struct MarbleFindView: View {
    let conversationId: String
    @State private var query = ""

    private var scope: String? {
        conversationId.isEmpty ? nil : conversationId
    }

    var body: some View {
        List {
            if query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                Text(scope == nil ? "Search messages across Everyone and all chats." : "Search messages and threads in this chat.")
                    .foregroundStyle(MarbleTheme.muted)
                    .marbleRowBackground()
            } else {
                MarbleSearchSection(query: query, conversationId: scope) { hit in
                    NavigationLink(value: ChatRoute.searchHit(
                        conversationId: hit.conversationId, threadId: hit.threadId, entryId: hit.entryId
                    )) { MarbleSearchRow(hit: hit) }
                }
            }
        }
        .marbleFormBackground()
        .navigationTitle("Find")
        .navigationBarTitleDisplayMode(.inline)
        .searchable(
            text: $query,
            placement: .navigationBarDrawer(displayMode: .always),
            prompt: scope == nil ? "Search all chats" : "Find in this chat"
        )
    }
}

private struct MarbleThreadInbox: View {
    @EnvironmentObject private var store: MarbleStore
    let conversationId: String
    @State private var threads: [MarbleThread]?
    @State private var failed = false

    var body: some View {
        List {
            if let threads {
                ForEach(threads) { thread in
                    NavigationLink(value: ChatRoute.thread(thread.id)) {
                        VStack(alignment: .leading, spacing: 5) {
                            Text(thread.parentPreview.isEmpty ? "Thread" : thread.parentPreview)
                                .font(.subheadline)
                            MarbleAdaptiveRow(spacing: 4) {
                                if !thread.parentSender.isEmpty { Text(thread.parentSender) }
                                Text(thread.summary.replyLabel)
                                if let time = MarbleMessageTime.relativeLabel(thread.summary.lastActivityAt) {
                                    Text(time)
                                }
                            }
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.muted)
                        }
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.vertical, 2)
                    }
                    .marbleRowBackground()
                }
                if threads.isEmpty && !failed {
                    MarbleEmptyState("No threads yet",
                                     description: Text("Touch and hold a message to reply in a thread."),
                                     systemImage: "text.bubble")
                        .marbleRowBackground(.clear)
                }
            } else if !failed {
                ProgressView().marbleRowBackground(.clear)
            }
            if failed {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Couldn’t load threads.")
                    MarbleInlineButton(title: "Retry") { Task { await load() } }
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Threads")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: store.threadUpdates.filter { $0.value.conversationId == conversationId }) {
            await load()
        }
        .refreshable { await load() }
    }

    private func load() async {
        do {
            threads = try await store.threads(in: conversationId)
                .sorted { $0.summary.lastActivityAt > $1.summary.lastActivityAt }
            failed = false
        } catch is CancellationError {
        } catch {
            failed = true
        }
    }
}

private struct MarbleThreadView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.dismiss) private var dismiss
    let id: String
    var initialEntryId: String?
    private var page: MarbleThreadPage? { store.threadPage(id) }
    @State private var query = ""
    @State private var searching = false
    @State private var draft = ""
    @State private var jump: MarbleMessageJump?
    @State private var appliedInitialJump = false
    @State private var loadFailed = false
    @State private var changeFailed = false
    @State private var confirmDelete = false
    @State private var showingNewChat = false
    @State private var showingGroupInfo = false
    @State private var respondingToSuggestion = false
    @State private var loadGeneration = UUID()

    var body: some View {
        Group {
            if let page {
                timeline(page)
            } else if loadFailed {
                MarbleEmptyState(title: Text("Couldn’t load thread"), systemImage: "text.bubble") {
                    MarbleInlineButton(title: "Retry") { Task { await load() } }
                }
            } else {
                ProgressView()
            }
        }
        .marbleInAppBrowser()
        .navigationBarTitleDisplayMode(.inline)
        .marbleComposerInset {
            if page != nil && page?.thread.archived == false && page?.thread.group?.closed != true {
                ComposerBar(
                    draft: $draft,
                    isWorking: false,
                    placeholder: "Reply in thread",
                    attachmentScopeId: page?.thread.conversationId,
                    onSend: send,
                    onSendWithAttachments: { text, attachments in
                        guard let page else { return false }
                        let target: MarbleSendTarget = page.thread.conversationId == everyoneConversationId
                            ? .everyone(thread: page.thread.id)
                            : .conversation(page.thread.conversationId, thread: page.thread.id)
                        return store.send(text, to: target, entries: page.entries, attachments: attachments)
                    },
                    onStop: {}
                )
            }
        }
        .toolbar {
            ToolbarItem(placement: .principal) {
                MarbleTitleView(title: page?.thread.displayTitle ?? "Thread")
            }
            if page?.thread.group != nil {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Thread info", systemImage: "info.circle") { showingGroupInfo = true }
                        .labelStyle(.iconOnly)
                        .frame(minWidth: 44, minHeight: 44)
                }
            }
            if let page {
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        Button("Search thread", systemImage: "magnifyingglass") { searching = true }
                        if page.thread.conversationId == everyoneConversationId {
                            Button("New chat", systemImage: "square.and.pencil") { showingNewChat = true }
                            if !page.thread.archived {
                                Button("Ask everyone", systemImage: "person.3") {
                                    draft = MarbleMentions.askingEveryone(in: draft)
                                }
                            }
                        }
                        if page.thread.conversationId == everyoneConversationId || page.thread.group != nil {
                            Button("Archive", systemImage: "archivebox") { update("archive") }
                            Button("Delete Chat", systemImage: "trash", role: .destructive) { confirmDelete = true }
                        }
                    } label: {
                        Image(systemName: "ellipsis").frame(minWidth: 44, minHeight: 44)
                    }
                    .accessibilityLabel("Thread options")
                }
            }
        }
        .sheet(isPresented: $showingNewChat) {
            NewChatSheet(
                onOpenThread: { thread in
                    showingNewChat = false
                    navigation.openThread(thread.id)
                },
                onStartAgentChat: nil
            )
        }
        .sheet(isPresented: $searching, onDismiss: { query = "" }) {
            NavigationStack {
                List {
                    if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        MarbleSearchSection(query: query, threadId: id) { hit in
                            Button {
                                if let entryId = hit.entryId { jump = MarbleMessageJump(entryId: entryId) }
                                searching = false
                                if page?.entries.contains(where: { $0.id == hit.entryId }) != true {
                                    Task { await load() }
                                }
                            } label: {
                                MarbleSearchRow(hit: hit)
                            }
                        }
                    }
                }
                .marbleFormBackground()
                .navigationTitle("Search thread")
                .navigationBarTitleDisplayMode(.inline)
                .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always),
                            prompt: "Search this thread")
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Done") { searching = false }
                    }
                }
            }
            .marbleSheetSurface()
        }
        .sheet(isPresented: $showingGroupInfo) {
            if let group = page?.thread.group { groupInfo(group) }
        }
        .confirmationDialog("Delete this thread?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button("Delete thread", role: .destructive) { update("delete") }
        }
        .alert("Couldn’t update this thread", isPresented: $changeFailed) {
            Button("OK", role: .cancel) {}
        }
        .task(id: [store.threadEventSequences[id], store.threadHostRevision, store.foregroundRevision]) {
            if !appliedInitialJump, let initialEntryId { jump = MarbleMessageJump(entryId: initialEntryId) }
            if !appliedInitialJump {
                appliedInitialJump = true
                Task { await store.refresh() }
            }
            await load()
        }
    }

    private func update(_ action: String) {
        Task {
            do {
                try await store.updateEveryoneThread(id, action: action)
                dismiss()
            } catch {
                changeFailed = true
            }
        }
    }

    private func load() async {
        let generation = UUID()
        loadGeneration = generation
        do {
            try await store.loadThreadHistory(id)
            guard generation == loadGeneration else { return }
            if let jump {
                while let page, let cursor = page.nextBefore,
                      !page.entries.contains(where: { $0.id == jump.entryId }) {
                    await store.loadOlderThread(id)
                    guard generation == loadGeneration, !Task.isCancelled,
                          self.page?.nextBefore != cursor else { break }
                }
            }
            loadFailed = false
        } catch is CancellationError {
        } catch {
            if generation == loadGeneration { loadFailed = true }
        }
    }

    private func target(for page: MarbleThreadPage) -> MarbleSendTarget {
        let conversationId = page.thread.conversationId
        return conversationId == everyoneConversationId
            ? .everyone(thread: id) : .conversation(conversationId, thread: id)
    }

    private var needsYouScrollTarget: String? {
        guard let target = navigation.state.pendingNeedsYou,
              target.threadId == id,
              (store.state.approvals.contains(where: { $0.id == target.approvalId })
                || store.humanInputRequests.contains(where: { $0.ticket == target.approvalId })) else { return nil }
        return "approval-\(target.approvalId)"
    }

    private func timeline(_ page: MarbleThreadPage) -> some View {
        let target = target(for: page)
        let conversationId = page.thread.conversationId
        let presentation = store.outgoingPresentation(page.entries, to: target, conversationId: conversationId)
        let reserved = Set(presentation.entries.filter { $0.kind == "pending" }.map(\.speaker))
        let runningResponders = store.state.tasks.filter {
            ($0.conversationId.hasPrefix("everyone-session-\(id)__") || $0.conversationId.hasPrefix("ticket-session-\(id)__"))
                && store.isRunActive($0, entries: presentation.entries)
        }
        let workingGroupNames = page.thread.group == nil ? [] : runningResponders
            .compactMap { store.agentName(for: $0.id) }
        let suggestion = page.thread.group?.suggestions.first
        let entries = store.withLiveToolRows(presentation.entries, conversationId: conversationId, threadId: id)
        let footer: (() -> AnyView)? = {
            AnyView(VStack(spacing: 12) {
                if let suggestion { suggestionCard(suggestion) }
                MarbleInlineNeedsYou(conversationId: conversationId, threadId: id, entries: entries)
            })
        }
        return MarbleJumpTimeline(
            entries: entries,
            jump: jump, thread: page.thread, parentId: page.thread.parentEntryId, outgoing: store.lastOutgoing(to: target),
            workingNames: Array(Set(presentation.responders.filter { !reserved.contains($0) }.map { id in
                store.prism.marbles.first { $0.id == id }?.name ?? page.thread.participants.first ?? "Marble"
            })).sorted().filter { !workingGroupNames.contains($0) },
            runningResponders: runningResponders,
            loadOlder: { await store.loadOlderThread(id, beforePrepend: $0) },
            footer: footer,
            scrollTargetID: needsYouScrollTarget,
            onScrollTarget: { navigation.clearPendingNeedsYou() }
        )
    }

    private func suggestionCard(_ suggestion: MarbleGroupThread.Suggestion) -> some View {
        let agent = store.prism.marbles.first { $0.id == suggestion.agentId }?.name ?? suggestion.agentId
        let author = store.prism.marbles.first { $0.id == suggestion.suggestedBy }?.name ?? suggestion.suggestedBy
        return VStack(alignment: .leading, spacing: 6) {
            Label("\(author) suggests adding \(agent)", systemImage: "person.badge.plus")
                .font(.subheadline)
            MarbleAdaptiveRow {
                MarbleInlineButton(title: "Add", prominent: true) { respond(to: suggestion, add: true) }
                MarbleInlineButton(title: "Not now") { respond(to: suggestion, add: false) }
            }
            .disabled(respondingToSuggestion)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(16)
        .marbleFloating(in: MarbleTheme.panel)
    }

    private func respond(to suggestion: MarbleGroupThread.Suggestion, add: Bool) {
        respondingToSuggestion = true
        Task {
            defer { respondingToSuggestion = false }
            do { try await store.respondToGroupSuggestion(id, agentId: suggestion.agentId, add: add) }
            catch { changeFailed = true }
        }
    }

    private func groupInfo(_ group: MarbleGroupThread) -> some View {
        MarbleGroupInfo(threadId: id, originalMembers: group.members)
    }

    private func send(_ text: String) -> Bool {
        guard let page, store.send(text, to: target(for: page), entries: page.entries) else { return false }
        jump = nil
        return true
    }
}

private struct MarbleGroupInfo: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let threadId: String
    let originalMembers: [String]
    @State private var members: Set<String> = []
    @State private var saving = false
    @State private var failed = false

    var body: some View {
        NavigationStack {
            Form {
                Section { MarbleGroupMemberPicker(members: $members) } header: { MarbleSectionHeader("Members") }
                    .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle("Thread info")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done", action: save)
                        .disabled(saving)
                }
            }
            .alert("Couldn’t update members", isPresented: $failed) { Button("OK", role: .cancel) {} }
            .onAppear { members = Set(originalMembers) }
        }
        .marbleSheetSurface()
    }

    private func save() {
        guard members != Set(originalMembers) else { dismiss(); return }
        saving = true
        Task {
            defer { saving = false }
            do {
                let retained = originalMembers.filter(members.contains)
                let added = store.prism.marbles.map(\.id).filter { members.contains($0) && !retained.contains($0) }
                try await store.updateGroupMembers(threadId, members: retained + added)
                dismiss()
            } catch { failed = true }
        }
    }
}

struct MarbleSearchSection<Row: View>: View {
    @EnvironmentObject private var store: MarbleStore
    let query: String
    var threadId: String?
    var conversationId: String?
    @ViewBuilder var row: (MarbleSearchResult) -> Row
    @State private var hits: [MarbleSearchResult] = []
    @State private var loadedQuery: String?
    @State private var failed = false

    var body: some View {
        let visibleHits = hits.filter {
            !store.isDeletedConversation($0.conversationId) && (conversationId == nil || conversationId == $0.conversationId)
        }
        Section {
            if loadedQuery != query {
                ProgressView()
            } else if failed {
                Text("Couldn’t search messages.")
            } else if visibleHits.isEmpty {
                Text("No messages found.")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(visibleHits) { row($0) }
            }
        } header: {
            MarbleSectionHeader("Message matches")
        }
        .marbleRowBackground()
        .task(id: query) {
            do {
                try await Task.sleep(for: .milliseconds(300))
                hits = try await store.search(query: query.trimmingCharacters(in: .whitespacesAndNewlines), threadId: threadId)
                failed = false
                loadedQuery = query
            } catch is CancellationError {
            } catch {
                guard !Task.isCancelled else { return }
                failed = true
                loadedQuery = query
            }
        }
    }
}

struct MarbleSearchRow: View {
    let hit: MarbleSearchResult

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            MarbleAdaptiveRow(spacing: 4) {
                Text(hit.sender.isEmpty ? "Message" : hit.sender)
                    .fontWeight(.semibold)
                if hit.threadId != nil {
                    Text("Thread").foregroundStyle(.secondary)
                }
                if let date = MarbleMessageTime.date(hit.createdAt) {
                    Text(date, format: .dateTime.month().day().hour().minute())
                        .foregroundStyle(.secondary)
                }
            }
            .font(.footnote)
            Text(highlightedSnippet)
                .font(.footnote)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.vertical, 2)
        .foregroundStyle(.primary)
    }

    private var highlightedSnippet: AttributedString {
        var result = AttributedString()
        var start = hit.snippet.startIndex
        for range in hit.highlights {
            result.append(AttributedString(String(hit.snippet[start..<range.lowerBound])))
            var match = AttributedString(String(hit.snippet[range]))
            match.backgroundColor = Color.accentColor.opacity(0.16)
            result.append(match)
            start = range.upperBound
        }
        result.append(AttributedString(String(hit.snippet[start...])))
        return result
    }
}

private struct MarbleMessageJump: Equatable {
    let entryId: String
    let requestId = UUID()
}

private struct MarbleJumpTimeline: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let entries: [MarbleEntry]
    let jump: MarbleMessageJump?
    var thread: MarbleThread? = nil
    var parentId: String?
    var outgoing: UUID? = nil
    var workingNames: [String] = []
    var runningResponders: [MarbleTask] = []
    var loadOlder: MarbleOlderHistoryLoader? = nil
    var footer: (() -> AnyView)? = nil
    var scrollTargetID: String? = nil
    var onScrollTarget: (() -> Void)? = nil
    @State private var highlight: String?

    var body: some View {
        let transcript = MarbleReasoningAssociation(entries, keepVisible: jump?.entryId)
        let surfaceConversationId = thread?.conversationId ?? entries.first?.conversationId
        let timelineRows = MarbleChatTimelineRow.rows(
            entries: transcript.standalone,
            councils: store.councils(surfaceConversation: surfaceConversationId, surfaceThread: thread?.id)
        )
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: MarbleTranscriptSpacing.progress) {
                    if let group = thread?.group, group.closed || !group.goal.isEmpty || !group.doneWhen.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            if !group.goal.isEmpty { MarbleValueRow("Goal", value: group.goal) }
                            if !group.doneWhen.isEmpty { MarbleValueRow("Done when", value: group.doneWhen) }
                            if group.closed {
                                Label("Task completed", systemImage: "checkmark.circle")
                                    .foregroundStyle(MarbleTheme.ready)
                            }
                        }
                        .font(.subheadline)
                        .foregroundStyle(MarbleTheme.ink)
                        .padding(16)
                        .marbleCard()
                    }
                    ForEach(timelineRows) { row in
                        switch row {
                        case .entry(let entry):
                            VStack(alignment: .leading, spacing: 10) {
                                MarbleEntryView(entry: entry, speaker: store.speakerStyle(for: entry),
                                                reasoning: transcript.attached[entry.id], toolRows: transcript.tools[entry.id] ?? [],
                                                timestamp: transcript.timestamps[entry.id],
                                                allowsThreads: parentId == nil)
                            }
                            .padding(.bottom, MarbleTranscriptSpacing.after(entry))
                            .background(highlight == entry.id ? Color.accentColor.opacity(0.15) : .clear,
                                        in: MarbleTheme.panel)
                        case .council(let council):
                            MarbleCouncilInlineCard(council: council)
                        }
                    }
                    ForEach(workingNames, id: \.self) { name in
                        MarbleThinkingBubble(name: name)
                    }
                    ForEach(runningResponders) { responder in
                        let agent = store.agentName(for: responder) ?? "Marble"
                        MarbleThinkingBubble(name: agent, status: store.workingLines[responder.id],
                                             stopID: "thread.stopResponder.\(responder.id)") {
                            Task { await store.cancel(responder) }
                        }
                    }
                    if let footer { footer() }
                    MarbleTranscriptEnd(rowSpacing: MarbleTranscriptSpacing.progress, bottomPadding: 16)
                }
                .padding(.horizontal, 16)
                .marbleHistoryScrollTargets(topPadding: 16)
                .frame(maxWidth: 820)
                .frame(maxWidth: .infinity)
            }
            .scrollDismissesKeyboard(.interactively)
            .marbleCouncilAutoRefresh()
            .marbleFollowsLatest(
                hasMessages: !entries.isEmpty,
                searchJump: jump?.requestId,
                outgoing: outgoing,
                scrollTargetID: scrollTargetID,
                onScrollTarget: onScrollTarget,
                loadOlder: loadOlder
            )
            .task(id: jump.flatMap { target in entries.contains { $0.id == target.entryId } ? target : nil }) {
                guard let jump, let row = transcript.standalone.first(where: { $0.id == jump.entryId }) else { return }
                highlight = jump.entryId
                await Task.yield()
                guard !Task.isCancelled else { return }
                proxy.scrollTo(row.rowID, anchor: .center)
                try? await Task.sleep(for: .seconds(1.6))
                guard !Task.isCancelled else { return }
                withAnimation(reduceMotion ? nil : .easeOut) { highlight = nil }
            }
        }
    }
}

private struct MarbleHistoryView: View {
    @EnvironmentObject private var store: MarbleStore
    let conversationId: String
    let entryId: String
    @State private var entries: [MarbleEntry]?
    @State private var failed = false
    @State private var jump: MarbleMessageJump?
    @State private var latest = false

    var body: some View {
        if latest {
            MarbleLatestChat(conversationId: conversationId)
        } else {
            Group {
                if let entries {
                    MarbleJumpTimeline(
                        entries: entries,
                        jump: jump,
                        footer: {
                            AnyView(MarbleInlineNeedsYou(conversationId: conversationId, entries: entries))
                        }
                    )
                } else if failed {
                    MarbleEmptyState(title: Text("Couldn’t find that message"), systemImage: "magnifyingglass") {
                        MarbleInlineButton(title: "Retry") { Task { await load() } }
                    }
                } else {
                    ProgressView()
                }
            }
            .marbleSurface()
            .navigationTitle(conversationId == everyoneConversationId ? "Everyone" : store.state.conversation(conversationId)?.title ?? "Chat")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Latest") { latest = true }
                }
            }
            .task { await load() }
        }
    }

    private func load() async {
        do {
            let result = try await store.transcript(conversationId: conversationId, around: entryId)
            guard result.contains(where: { $0.id == entryId }) else { failed = true; return }
            entries = result
            jump = MarbleMessageJump(entryId: entryId)
        } catch is CancellationError {
        } catch {
            failed = true
        }
    }
}

private struct MarbleLatestChat: View {
    @EnvironmentObject private var store: MarbleStore
    let conversationId: String

    var body: some View {
        if conversationId == everyoneConversationId {
            EveryoneView()
        } else if let marble = store.prism.marbles.first(where: { !$0.isDefault && $0.conversationId == conversationId }) {
            MarbleChatScreen(marbleId: marble.id)
        } else {
            MarbleChatView(route: .conversation(conversationId))
        }
    }
}
