import GlassModels
import SwiftUI

struct ThreadsView: View {
    @Environment(AppModel.self) private var app
    @State private var threads: ThreadsModel?

    var body: some View {
        Group {
            if let threads {
                ConversationShell(threads: threads)
            } else {
                ProgressView()
            }
        }
        .task { if threads == nil { threads = ThreadsModel(app: app) } }
    }
}

private struct ConversationShell: View {
    @Environment(AppModel.self) private var app
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var scheme
    @Bindable var threads: ThreadsModel
    @State private var sidebar = true
    @State private var drawer = false
    /// The finger's travel while it drags the drawer open or shut.
    @State private var drawerDrag: CGFloat = 0
    @State private var child: ConversationModel?
    @State private var openingChild: Task<Void, Never>?

    var body: some View {
        Group {
            if sizeClass == .compact {
                compact
            } else {
                regular
            }
        }
        .onChange(of: threads.selection, initial: true) { _, id in
            Attention.visibleThread = id
            if child?.parent?.thread.id != id { child = nil }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active: Task { await threads.resumeConversations() }
            case .background: threads.suspendConversations()
            default: threads.flushDrafts()
            }
        }
        .task(id: app.pendingThreadLink) {
            guard let id = app.pendingThreadLink else { return }
            if threads.thread(id) == nil { await threads.reload() }
            guard !Task.isCancelled, app.pendingThreadLink == id else { return }
            app.pendingThreadLink = nil
            guard threads.thread(id) != nil else { return }
            app.selectedTab = .threads
            child = nil
            open(id)
        }
        .task(id: selectedThread?.id) {
            guard let selectedThread else { return }
            await threads.conversation(for: selectedThread).watchAgents()
        }
        #if DEBUG
        .task {
            guard let preview = LensPreview.current else { return }
            if preview == .drawer, sizeClass == .compact { drawer = true }
            if preview == .settings { app.show(nil) }
            if let selection = preview.threadID {
                await threads.reload()
                if threads.thread(selection) != nil { threads.selection = selection }
            }
        }
        .onChange(of: threads.loaded) { _, loaded in
            guard loaded, let selection = LensPreview.current?.threadID, threads.selection == nil,
                  threads.thread(selection) != nil else { return }
            threads.selection = selection
        }
        #endif
        .onChange(of: app.selectedTab) { _, tab in
            Attention.visibleThread = tab == .threads ? threads.selection : nil
        }
        .sheet(item: Binding(get: {
            app.selectedTab == .threads ? nil : app.selectedTab
        }, set: { tab in app.selectedTab = tab ?? .threads })) { tab in
            NavigationStack(path: Bindable(app).settingsPath) {
                Group {
                    switch tab {
                    case .desktop: DesktopView()
                    case .settings: SettingsView().navigationDestination(for: SettingsRoute.self) { $0.destination }
                    case .threads: EmptyView()
                    }
                }
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Done") { app.selectedTab = .threads }
                    }
                }
            }
        }
    }

    private var regular: some View {
        GeometryReader { geometry in
            HStack(spacing: 0) {
                if sidebar {
                    sidebarPanel(ThreadListView(threads: threads, choose: open, new: newChat, close: nil,
                                                openAgent: openAgent))
                        .frame(width: min(355, geometry.size.width * (child == nil ? 0.32 : 0.29)))
                        .padding(.leading, Design.gap)
                        .padding(.vertical, Design.gap)
                        .transition(.move(edge: .leading))
                }
                detail
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                if let child {
                    Divider()
                    childView(child)
                        .frame(width: min(420, geometry.size.width * 0.32))
                }
            }
        }
        .background(Design.background.ignoresSafeArea())
    }

    private func sidebarPanel(_ list: ThreadListView) -> some View {
        let shape = RoundedRectangle(cornerRadius: Design.drawerCorner, style: .continuous)
        return list
            .clipShape(shape)
            .background(Design.surface.opacity(reduceTransparency ? 1 : 0), in: shape)
            .glassEffect(reduceTransparency ? .identity : .regular.tint(.white.opacity(scheme == .dark ? 0 : 0.4)), in: shape)
    }

    private var compact: some View {
        GeometryReader { geometry in
            let width = min(360, geometry.size.width * 0.88)
            let progress = min(1, max(0, ((drawer ? width : 0) + drawerDrag) / width))
            ZStack(alignment: .leading) {
                NavigationStack {
                    detail
                        .navigationDestination(isPresented: Binding(get: { child != nil }, set: { if !$0 { child = nil } })) {
                            if let child {
                                childView(child)
                            }
                        }
                }
                    .environment(\.sidebarOpen, drawer)
                    // The chat makes room for the drawer: it moves aside and dims, it never shrinks.
                    .offset(x: progress * 56)
                    .accessibilityHidden(drawer)
                if drawer || drawerDrag != 0 {
                    Color.black.opacity((scheme == .dark ? 0.42 : 0.16) * progress)
                        .ignoresSafeArea()
                        .contentShape(.rect)
                        .onTapGesture { setDrawer(false) }
                        .gesture(drawerGesture(width))
                        .accessibilityHidden(true)
                }
                // Mounted only while showing, so the closed drawer is gone for VoiceOver and hit testing.
                if drawer || drawerDrag != 0 {
                sidebarPanel(ThreadListView(threads: threads, choose: open, new: newChat, close: { setDrawer(false) }))
                    .frame(width: width)
                    .padding(.leading, Design.gap)
                    .padding(.vertical, Design.gap)
                    .overlay(alignment: .trailing) {
                        Color.clear.frame(width: 18)
                            .contentShape(Rectangle())
                            .gesture(drawerGesture(width))
                            .accessibilityHidden(true)
                    }
                    .offset(x: (progress - 1) * (width + Design.gap + 24))
                    .allowsHitTesting(drawer)
                    .transition(.move(edge: .leading))
                }
                if !drawer, child == nil {
                    Color.clear
                        .frame(width: 20)
                        .contentShape(Rectangle())
                        .gesture(drawerGesture(width))
                        .accessibilityHidden(true)
                }
            }
        }
    }

    /// Follows the finger from the leading edge (or back toward it) and settles open or shut on release.
    private func drawerGesture(_ width: CGFloat) -> some Gesture {
        DragGesture(minimumDistance: 10, coordinateSpace: .global)
            .onChanged { value in
                if !drawer, drawerDrag == 0 {
                    UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
                }
                drawerDrag = drawer ? min(0, value.translation.width) : max(0, value.translation.width)
            }
            .onEnded { value in
                let moved = value.translation.width, flung = value.predictedEndTranslation.width
                setDrawer(drawer ? moved > -width * 0.35 && flung > -width * 0.5 : moved > width * 0.35 || flung > width * 0.5)
            }
    }

    private var selectedThread: ThreadSummary? {
        threads.selection.flatMap { threads.thread($0) }
    }

    @ViewBuilder
    private var detail: some View {
        if let thread = selectedThread {
            let conversation = threads.conversation(for: thread)
            ConversationView(conversation: conversation, threads: threads, goBack: toggleSidebar) { agent in
                openAgent(conversation, agent)
            }
                .id(thread.id)
        } else {
            StartConversationView(threads: threads, menu: toggleSidebar, newChat: newChat)
        }
    }

    private func childView(_ child: ConversationModel) -> some View {
        ConversationView(conversation: child, threads: threads, goBack: { self.child = nil })
            .id(child.thread.id)
    }

    private func openAgent(_ parent: ConversationModel, _ agent: Teammate) {
        openingChild?.cancel()
        let selected = threads.selection
        openingChild = Task {
            await parent.prefetchAgent(agent)
            guard !Task.isCancelled, threads.selection == selected else { return }
            threads.selection = parent.thread.id
            child = parent.child(agent)
        }
    }

    private func newChat() {
        setDrawer(false)
        Task { await threads.newThread() }
    }

    private func open(_ id: String) {
        setDrawer(false)
        if threads.selection != id { threads.selection = id }
    }

    private func toggleSidebar() {
        if sizeClass == .compact { setDrawer(!drawer) }
        else { withAnimation(reduceMotion ? nil : .spring(duration: 0.4, bounce: 0)) { sidebar.toggle() } }
    }

    private func setDrawer(_ open: Bool) {
        // The composer hides under the panel, so it must not keep the keyboard (or a hardware Return) either.
        if open { UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil) }
        if open, !drawer { Task { await threads.reload() } }
        withAnimation(reduceMotion ? nil : .spring(duration: 0.4, bounce: 0)) {
            drawer = open
            drawerDrag = 0
        }
    }
}

struct ThreadListView: View {
    @Environment(AppModel.self) private var app
    @Bindable var threads: ThreadsModel
    var choose: (String) -> Void
    var new: () -> Void
    var close: (() -> Void)?
    var openAgent: ((ConversationModel, Teammate) -> Void)? = nil
    @State private var expandedParents: Set<String> = []
    @State private var rename: ThreadSummary?
    @State private var name = ""
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let groups = sections
        let titles = threads.titles()
        ScrollViewReader { proxy in
            // Header, list and footer each get their own zone, so nothing floats over the rows.
            VStack(spacing: 0) {
                header(groups, proxy: proxy)
                    .padding(.top, Design.padding)
                    .padding(.bottom, Design.small)
                list(groups, titles: titles)
                    .contentMargins(.top, Design.padding, for: .scrollContent)
                    .contentMargins(.bottom, Self.footerFade, for: .scrollContent)
                    .mask { edgeFade }
                accountBar
                    .padding(.top, Design.gap)
            }
            .environment(\.onGlassPanel, true)
        }
        .scrollDismissesKeyboard(.interactively)
        .task(id: Filter(query: threads.query, project: threads.project, archived: threads.archived)) {
            if !threads.query.isEmpty {
                do { try await Task.sleep(for: .milliseconds(200)) } catch { return }
            }
            await threads.reload()
        }
        .refreshable { await threads.reload() }
        .overlay {
            if threads.isLoading && !threads.loaded { ProgressView().allowsHitTesting(false) }
        }
        .toolbarVisibility(.hidden, for: .navigationBar)
        .alert("Rename Conversation", isPresented: Binding(get: { rename != nil }, set: { if !$0 { rename = nil } })) {
            TextField("Title", text: $name)
            Button("Save") {
                if let rename { Task { await threads.update(rename, .rename(name)) } }
            }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func list(_ groups: [(label: String, threads: [ThreadSummary])], titles: [String: String]) -> some View {
        List {
            if threads.loaded, threads.threads.isEmpty, threads.error == nil {
                ContentUnavailableView(threads.query.isEmpty ? "No conversations yet" : "No matching conversations",
                                       systemImage: threads.query.isEmpty ? "bubble.left.and.bubble.right" : "magnifyingglass")
                    .accessibilityIdentifier("threads.empty")
            }
            if let error = threads.error {
                Text(error)
                    .font(Design.caption)
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("threads.error")
            }
            ForEach(groups, id: \.label) { section in
                Section {
                    ForEach(section.threads) { thread in
                        row(thread, title: titles[thread.id] ?? thread.lensTitle, section: section.label)
                        if let openAgent, expandedParents.contains(thread.id) {
                            let conversation = threads.conversation(for: thread)
                            ForEach(conversation.agents.filter(\.isWorking)) { agent in
                                Button {
                                    openAgent(conversation, agent)
                                } label: {
                                    Label(agent.title, systemImage: "arrow.turn.down.right")
                                        .font(Design.secondary)
                                        .foregroundStyle(Design.accent)
                                        .lineLimit(1)
                                        .frame(maxWidth: .infinity, minHeight: Design.control, alignment: .leading)
                                        .padding(.horizontal, Design.padding * 2)
                                        .contentShape(.capsule)
                                }
                                .buttonStyle(.plain)
                                .listRowInsets(EdgeInsets())
                                .listRowBackground(Color.clear)
                                .listRowSeparator(.hidden)
                                .accessibilityIdentifier("threads.agent.\(agent.id)")
                                .task { await conversation.prefetchAgent(agent) }
                            }
                        }
                    }
                } header: {
                    Text(section.label).font(Design.header)
                        .textCase(nil)
                        .foregroundStyle(Design.ink)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.leading, Design.padding)
                        .listRowInsets(EdgeInsets(top: Design.gap, leading: 0, bottom: Design.small, trailing: 0))
                        .id(section.label)
                        .accessibilityIdentifier(section.label == groups.first?.label ? "threads.ready" : "threads.section")
                }
                .listSectionMargins(.horizontal, Design.gap)
                .listSectionSeparator(.hidden)
            }
            if threads.nextOffset != nil {
                Button("Load more") { Task { await threads.loadMore() } }
                    .task(id: threads.nextOffset) { await threads.loadMore() }
                    .disabled(threads.isLoading)
                    .accessibilityIdentifier("threads.more")
            }
        }
        .listStyle(.insetGrouped)
        .listSectionSpacing(Design.padding)
        .scrollContentBackground(.hidden)
        .scrollEdgeEffectStyle(.soft, for: [.top, .bottom])
    }

    private func header(_ groups: [(label: String, threads: [ThreadSummary])], proxy: ScrollViewProxy) -> some View {
        VStack(spacing: Design.gap) {
            LensTitleBar(sideWidth: 2 * Design.control + 2 * Design.small) {
                if let close {
                    LensBarGroup {
                        Button(action: close) { LensBarIcon(symbol: "xmark") }
                            .buttonStyle(.plain)
                            .accessibilityLabel("Close threads")
                    }
                }
            } title: {
                Text("Threads").font(Design.headline).accessibilityAddTraits(.isHeader)
            } trailing: {
                LensBarGroup {
                    filters(groups, proxy: proxy)
                    Button(action: new) { LensBarIcon(symbol: "square.and.pencil") }
                        .buttonStyle(.plain)
                        .accessibilityLabel("New Chat")
                        .accessibilityIdentifier("threads.new")
                }
            }
            LensSearch(prompt: "Find a thread", query: $threads.query)
                .accessibilityIdentifier("threads.search")
                .frame(height: Design.control)
                .lensGlass(Capsule())
                .padding(.horizontal, Design.padding)
          }
    }

    /// The list fades out where it meets the header and footer instead of ending on a hard line.
    private static let footerFade = Design.control

    private var edgeFade: some View {
        VStack(spacing: 0) {
            LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: .bottom).frame(height: Design.padding)
            Color.black
            // Long and eased, so the last row dissolves instead of being cut through.
            LinearGradient(stops: [.init(color: .black, location: 0), .init(color: .black.opacity(0.55), location: 0.45),
                                   .init(color: .black.opacity(0.15), location: 0.75), .init(color: .clear, location: 1)],
                           startPoint: .top, endPoint: .bottom).frame(height: Self.footerFade)
        }
    }

    private var accountBar: some View {
        HStack(spacing: Design.gap) {
            LensBarGroup {
                Button { app.show(nil) } label: {
                    Label("Settings", systemImage: "gearshape")
                        .padding(.horizontal, Design.gap)
                        .frame(height: Design.control)
                        .contentShape(.capsule)
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("tab.settings")
            }
            Spacer(minLength: 0)
            LensBarGroup {
                Button { app.selectedTab = .desktop } label: {
                    Label("Desktop", systemImage: "display")
                        .padding(.horizontal, Design.gap)
                        .frame(height: Design.control)
                        .contentShape(.capsule)
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("tab.desktop")
            }
        }
        .font(Design.header)
        .lineLimit(1)
        .padding(.horizontal, Design.padding)
        .padding(.bottom, Design.padding)
    }

    private func filters(_ groups: [(label: String, threads: [ThreadSummary])], proxy: ScrollViewProxy) -> some View {
        Menu {
            if groups.count > 1 {
                Section("Jump to") {
                    ForEach(groups, id: \.label) { group in
                        Button(group.label) {
                            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                                proxy.scrollTo(group.label, anchor: .top)
                            }
                        }
                    }
                }
            }
            Picker("Conversations", selection: $threads.archived) {
                Text("Active").tag(false)
                Text("Archived").tag(true)
            }
            Picker("Working directory", selection: $threads.project) {
                Text("All directories").tag("")
                ForEach(threads.projects) { project in
                    Text(project.workspace.isEmpty ? "Unassigned" : project.name)
                        .tag(project.workspace.isEmpty ? "@unassigned" : project.workspace)
                }
            }
            if let host = app.endpoint?.url.host {
                Section("Machine") { Label(host, systemImage: "checkmark") }
            }
        } label: { LensBarIcon(symbol: "line.3.horizontal.decrease") }
        .buttonStyle(.plain)
        .accessibilityLabel("Filters")
        .accessibilityIdentifier("threads.filters")
    }

    private func row(_ thread: ThreadSummary, title: String, section: String) -> some View {
        let conversation = openAgent == nil ? threads.openConversation(thread.id) : threads.conversation(for: thread)
        let working = conversation?.agents.count(where: \.isWorking) ?? 0
        let selected = threads.selection == thread.id
        return HStack(spacing: 0) {
            Button { choose(thread.id) } label: {
                ThreadRow(thread: thread, title: title, section: section, selected: selected, conversation: conversation)
                    .contentShape(.capsule)
                    .contentShape(.contextMenuPreview, .capsule)
            }
            .accessibilityAddTraits(threads.selection == thread.id ? .isSelected : [])
            .accessibilityIdentifier("thread.\(thread.id)")
            if working > 0 {
                Button {
                    if !expandedParents.insert(thread.id).inserted { expandedParents.remove(thread.id) }
                } label: {
                    Label("\(working) working", systemImage: expandedParents.contains(thread.id) ? "chevron.up" : "chevron.down")
                        .font(Design.caption.weight(.semibold))
                        .foregroundStyle(Design.accent)
                        .padding(.trailing, Design.padding)
                        .frame(minHeight: Design.control)
                        .contentShape(.capsule)
                }
                .accessibilityIdentifier("threads.agents.\(thread.id)")
            }
        }
        .background {
            if selected {
                Capsule()
                    .fill(scheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.06))
                    .glassEffect(reduceTransparency ? .identity : .regular, in: .capsule)
                    .shadow(color: .black.opacity(scheme == .dark ? 0.24 : 0.1), radius: 6, y: 2)
            }
        }
        .buttonStyle(.plain)
        .listRowInsets(EdgeInsets(top: 1, leading: 0, bottom: 1, trailing: 0))
        .listRowBackground(Color.clear)
        .listRowSeparator(.hidden)
        .task(id: thread.running) {
            guard openAgent != nil, thread.running == true, thread.id != threads.selection else { return }
            await conversation?.watchAgents()
        }
        .swipeActions(edge: .leading, allowsFullSwipe: false) { pin(thread) }
        .swipeActions(allowsFullSwipe: false) { remove(thread); archive(thread) }
        .contextMenu {
            Button("Rename", systemImage: "pencil") {
                name = title
                rename = thread
            }
            pin(thread)
            archive(thread)
            remove(thread)
        }
    }

    private func pin(_ thread: ThreadSummary) -> some View {
        Button(thread.pinned == true ? "Unpin" : "Pin", systemImage: thread.pinned == true ? "pin.slash" : "pin") {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            Task { await threads.update(thread, .pin(thread.pinned != true)) }
        }
        .tint(.secondary)
    }

    private func archive(_ thread: ThreadSummary) -> some View {
        Button(thread.archived == true ? "Unarchive" : "Archive", systemImage: thread.archived == true ? "tray.and.arrow.up" : "archivebox") {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            Task { await threads.update(thread, .archive(thread.archived != true)) }
        }
        .tint(.secondary)
    }

    private func remove(_ thread: ThreadSummary) -> some View {
        Button("Delete", systemImage: "trash", role: .destructive) {
            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
            withAnimation(reduceMotion ? nil : .default) { threads.delete(thread) }
        }
    }

    private var sections: [(label: String, threads: [ThreadSummary])] {
        Self.sections(for: threads.threads)
    }

    static func sections(for threads: [ThreadSummary], now: Date = .now,
                         calendar: Calendar = .current) -> [(label: String, threads: [ThreadSummary])] {
        let today = calendar.startOfDay(for: now)
        func label(_ thread: ThreadSummary) -> String {
            if thread.pinned == true { return "Pinned" }
            guard let date = thread.modifiedDate else { return "Date Unknown" }
            let days = calendar.dateComponents([.day], from: calendar.startOfDay(for: date), to: today).day ?? 0
            switch days {
            case ...0: return "Today"
            case 1: return "Yesterday"
            case 2...7: return "Previous 7 Days"
            default: return date.formatted(.dateTime.month(.wide).year())
            }
        }
        let ordered = threads.sorted { left, right in
            if (left.pinned == true) != (right.pinned == true) { return left.pinned == true }
            return (left.modifiedDate ?? .distantPast) > (right.modifiedDate ?? .distantPast)
        }
        var sections: [(label: String, threads: [ThreadSummary])] = []
        for thread in ordered {
            let name = label(thread)
            if sections.last?.label == name {
                sections[sections.count - 1].threads.append(thread)
            } else {
                sections.append((name, [thread]))
            }
        }
        return sections
    }

    private struct Filter: Hashable {
        let query: String
        let project: String
        let archived: Bool
    }
}

private struct ThreadRow: View {
    var thread: ThreadSummary
    var title: String
    var section: String
    var selected: Bool
    var conversation: ConversationModel?

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).font(Design.secondary.weight(selected ? .semibold : .medium))
                .foregroundStyle(Design.ink)
            HStack(spacing: Design.small) {
                if let start = conversation?.replyStartedAt, let conversation {
                    ActivityIndicator().tint(Design.accent).accessibilityHidden(true)
                    ReplyElapsed(start: start, phase: conversation.replyPhase.rawValue)
                        .fixedSize(horizontal: true, vertical: false)
                    if let detail = ThreadListView.modelOrOrigin(for: thread) { Text("· \(detail)") }
                } else if thread.running == true, conversation?.replyStatusKnown != true {
                    ActivityIndicator().tint(Design.accent).accessibilityHidden(true)
                    Text("Working")
                    if let detail = ThreadListView.modelOrOrigin(for: thread) { Text("· \(detail)") }
                } else {
                    Text(ThreadListView.metadata(for: thread, section: section))
                }
            }
            .font(Design.caption).foregroundStyle(Design.muted)
        }
        .lineLimit(1)
        .accessibilityElement(children: .combine)
        .padding(.horizontal, Design.padding)
        .padding(.vertical, Design.gap)
        .frame(maxWidth: .infinity, minHeight: Design.control, alignment: .leading)
    }
}

extension ThreadListView {
    fileprivate static func modelOrOrigin(for thread: ThreadSummary) -> String? {
        thread.model.flatMap(ModelName.friendly) ?? thread.originNote
    }

    /// "3:13 PM · DeepSeek V4.1 Flash": a time that adds to the section header, then the model or origin.
    static func metadata(for thread: ThreadSummary, section: String, now: Date = .now) -> String {
        var time: String?
        if let date = thread.modifiedDate {
            switch section {
            case "Today", "Yesterday": time = date.formatted(date: .omitted, time: .shortened)
            case "Previous 7 Days": time = date.formatted(.dateTime.weekday(.wide))
            case "Pinned": time = date.formatted(.relative(presentation: .named, unitsStyle: .abbreviated))
            default: time = date.formatted(.dateTime.month(.abbreviated).day())
            }
        }
        let detail = modelOrOrigin(for: thread)
        return [time, detail].compactMap { $0?.isEmpty == false ? $0 : nil }.joined(separator: " · ")
    }
}
