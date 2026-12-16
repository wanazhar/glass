import SwiftUI

/// One marble-to-marble ask as a quiet system row: who asked whom, then the
/// instruction or reply. Tapping a row with more to say opens
/// the whole reply in place.
struct HandoffLine: View {
    var handoff: MarbleHandoff
    @State private var expanded = false

    private var detail: String { MarbleHandoffLine.detail(handoff) }
    private var expandable: Bool { !detail.isEmpty }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                guard expandable else { return }
                withAnimation(.snappy) { expanded.toggle() }
            } label: {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: symbol)
                        .font(.caption)
                        .foregroundStyle(tone)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(MarbleHandoffLine.title(handoff))
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.secondary)
                        if !expanded && !detail.isEmpty {
                            Text(MarbleHandoffLine.preview(detail))
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                                .lineLimit(2)
                        }
                    }
                    Spacer(minLength: 4)
                    if expandable {
                        Image(systemName: "chevron.down")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.tertiary)
                            .rotationEffect(.degrees(expanded ? 180 : 0))
                    }
                }
                .fixedSize(horizontal: false, vertical: true)
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(MarbleHandoffLine.render(handoff))
            .accessibilityHint(expandable ? (expanded ? "Hides the details" : "Shows the details") : "")
            if expanded {
                MarbleMarkdownView(text: detail, font: .footnote, color: .secondary)
                    .textSelection(.enabled)
                    .padding(.leading, 22)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(
            MarbleTheme.card,
            in: MarbleTheme.panel
        )
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var symbol: String {
        switch handoff.status {
        case "asked": "arrow.turn.down.right"
        case "finished": "checkmark.circle"
        default: "exclamationmark.circle"
        }
    }

    private var tone: Color {
        switch handoff.status {
        case "asked", "finished": .secondary
        default: .orange
        }
    }
}

/// The shared chat: one timeline where the person talks to every marble at
/// once. The speaker label identifies whose reply you’re reading.
struct EveryoneHistoryView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var draft = ""
    private let target = MarbleSendTarget.everyone()

    var body: some View {
        let presentation = store.outgoingPresentation(store.everyoneEntries, to: target, conversationId: everyoneConversationId)
        let entries = store.withLiveToolRows(presentation.entries, conversationId: everyoneConversationId)
        let serverWorking = Set(store.everyoneThinking.map(\.id))
        let reservedAgents = Set(entries.lazy.filter { $0.kind == "pending" }.map(\.speaker))
        let responders = (presentation.responders + store.prism.marbles.map(\.id).filter {
            serverWorking.contains($0) && !presentation.responders.contains($0)
        }).filter { !reservedAgents.contains($0) }
        let turns = store.everyoneTurns
        ScrollView {
            // Lay out the loaded page together so the newest edge has
            // its final height before the first frame of the push.
            VStack(alignment: .leading, spacing: MarbleTranscriptSpacing.progress) {
                if entries.isEmpty && store.everyoneHistoryLoading {
                    ProgressView().frame(maxWidth: .infinity).padding(.top, 60)
                        .accessibilityLabel("Loading messages")
                } else if entries.isEmpty && store.historyErrors.contains(everyoneConversationId) {
                    MarbleHistoryUnavailable { await store.openEveryoneHistory() }
                } else if entries.isEmpty {
                    VStack(spacing: 10) {
                        MarbleEveryoneEmptyArt(height: 124)
                        Text("No one has spoken yet")
                            .font(MarbleFont.headline)
                            .foregroundStyle(MarbleTheme.ink)
                        Text("Say something, or use @ to call on an agent.")
                            .font(MarbleFont.footnote)
                            .foregroundStyle(MarbleTheme.muted)
                            .multilineTextAlignment(.center)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 36)
                }
                let transcript = MarbleReasoningAssociation(entries)
                let timelineRows = MarbleChatTimelineRow.rows(
                    entries: transcript.standalone,
                    councils: store.councils(surfaceConversation: everyoneConversationId, surfaceThread: nil)
                )
                ForEach(timelineRows) { row in
                    switch row {
                    case .entry(let entry):
                        MarbleEntryView(
                            entry: entry,
                            speaker: store.speakerStyle(for: entry),
                            reasoning: transcript.attached[entry.id],
                            toolRows: transcript.tools[entry.id] ?? [],
                            timestamp: transcript.timestamps[entry.id],
                            usesThreadActionsDialog: true
                        )
                        .padding(.bottom, MarbleTranscriptSpacing.after(entry))
                    case .council(let council):
                        MarbleCouncilInlineCard(council: council)
                    }
                }
                ForEach(turns.filter { $0.isRunning || $0.id == turns.last?.id }) { task in
                    let reasoning = store.reasoning(for: task.id)
                    if store.isTaskWorking(task) && !reasoning.isEmpty
                        && !entries.contains(where: {
                            $0.taskId == task.id && ["reasoning", "pending", "assistant", "failure"].contains($0.kind)
                        }) {
                        MarbleReasoningRow(text: reasoning, speaker: store.agentName(for: task) ?? "Marble")
                    }
                    MarbleTurnTail(task: task, entries: entries, showsLiveTools: true)
                }
                ForEach(responders, id: \.self) { id in
                    let agent = store.prism.marbles.first { $0.id == id }
                    MarbleThinkingBubble(name: agent?.name ?? "Marble")
                }
                MarbleInlineNeedsYou(conversationId: everyoneConversationId, entries: entries)
                MarbleTranscriptEnd(rowSpacing: MarbleTranscriptSpacing.progress, bottomPadding: 12)
            }
            .marbleHistoryScrollTargets()
            .padding(.horizontal, 16)
            .padding(.top, 12)
            .frame(maxWidth: 820, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .marbleCouncilAutoRefresh()
        .marbleFollowsLatest(
            hasMessages: !entries.isEmpty,
            outgoing: store.lastOutgoing(to: target),
            startsAtLatest: true,
            loadOlder: { beforePrepend in
                await store.loadOlderHistory(everyoneConversationId, beforePrepend: beforePrepend)
            }
        )
        .marbleComposerInset { composer }
        .task { await store.openEveryoneHistory() }
        .navigationTitle("Everyone")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    draft = MarbleMentions.askingEveryone(in: draft)
                } label: {
                    Image(systemName: "person.3").frame(minWidth: 44, minHeight: 44)
                }
                .accessibilityLabel("Ask everyone")
            }
            ToolbarItem(placement: .topBarTrailing) {
                NavigationLink(value: ChatRoute.find(everyoneConversationId)) {
                    Label("Find", systemImage: "magnifyingglass")
                }
            }
        }
    }

    /// The composer with @Name completion from the roster.
    private var composer: some View {
        let members = store.prism.marbles.filter(\.isEveryoneMember)
        return VStack(spacing: 0) {
            if !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                let ids = MarbleMentions.responders(in: draft, roster: members)
                let names = ids.compactMap { id in members.first { $0.id == id }?.name }
                if !names.isEmpty {
                    Text("To: \(names.formatted(.list(type: .and)))")
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 16)
                        .padding(.top, 8)
                }
            }
            let suggestions = MarbleMentions.completions(
                in: draft,
                names: members.map(\.name)
            )
            if !suggestions.isEmpty {
                ScrollView(.horizontal) {
                    HStack(spacing: 8) {
                        ForEach(suggestions, id: \.self) { name in
                            Button {
                                draft = MarbleMentions.applying(name, to: draft)
                            } label: {
                                Text("@\(name)")
                                    .font(.footnote)
                                    .padding(.horizontal, 10)
                                    .frame(minWidth: 44, minHeight: 44)
                                    .background(
                                        MarbleTheme.card,
                                        in: Capsule()
                                    )
                            }
                            .buttonStyle(.plain)
                            .foregroundStyle(MarbleTheme.tint)
                        }
                    }
                    .padding(.horizontal, 16)
                    .padding(.top, 8)
                }
            }
            ComposerBar(
                draft: $draft,
                isWorking: false,
                placeholder: "Message Everyone",
                attachmentScopeId: everyoneConversationId,
                onSend: { store.send($0, to: target, entries: store.everyoneEntries) },
                onSendWithAttachments: { store.send($0, to: target, entries: store.everyoneEntries, attachments: $1) },
                onStop: {}
            )
        }
    }

}

/// The roster: every marble with its look, one line of personality, and what
/// it's doing — plus the built-in Marble whose chat is the chats list.
struct MarblesView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var showsNew = false
    @State private var showsImport = false
    var selection: ChatRoute?
    var onSelect: ((ChatRoute) -> Void)?

    var body: some View {
        List {
            ForEach(store.prism.marbles) { marble in
                let route = ChatRoute.marbleInfo(marble.id)
                Group {
                    if let onSelect {
                        Button { onSelect(route) } label: { person(marble) }
                            .buttonStyle(.plain)
                            .accessibilityAddTraits(selection == route ? .isSelected : [])
                    } else {
                        NavigationLink(value: route) { person(marble) }
                    }
                }
                .marbleRowBackground(selection == route ? MarbleTheme.wash : MarbleTheme.card)
                .contextMenu {
                    Button {
                        navigation.openMarble(marble.id)
                    } label: {
                        Label("Open chat", systemImage: "bubble.left")
                    }
                }
            }
            if !store.loaded && store.prism.marbles.isEmpty {
                MarbleListSkeleton()
            }
            Section {
                Button { showsNew = true } label: {
                    Label("New agent", systemImage: "plus.circle")
                }
                Button { showsImport = true } label: {
                    Label("Import agent", systemImage: "square.and.arrow.down")
                }
            }
            .marbleRowBackground()
        }
        .navigationTitle("Agents")
        .navigationBarTitleDisplayMode(.large)
        .toolbar { ToolbarItem(placement: .topBarTrailing) { MarbleNavConnection() } }
        .animation(reduceMotion ? nil : .default, value: store.prism.marbles)
        .contentMargins(.bottom, sizeClass == .compact ? 32 : 0, for: .scrollContent)
        .marbleFormBackground()
        .marbleNativeScrollEdge()
        .marbleHostNotices(visible: selection == nil)
        .sheet(isPresented: $showsNew) {
            NavigationStack { NewMarbleView() }
                .marbleSheetSurface()
        }
        .sheet(isPresented: $showsImport) {
            NavigationStack { NewMarbleView(importing: true) }
                .marbleSheetSurface()
        }
    }

    private func person(_ marble: MarblePrismMarble) -> some View {
        let working = store.isAgentWorking(marble)
        let modelLabel = store.modelLabel(for: marble)
        let toolCount = marble.card.map { $0.tools.native.count + $0.tools.allowed.count }
        let toolSummary = toolCount.map { $0 == 1 ? "1 tool" : "\($0) tools" } ?? "Host tools"
        return HStack(spacing: 11) {
            MarbleAvatar(
                agent: store.avatarAgent(for: marble),
                mood: store.avatarMood(for: marble),
                size: .roster,
                surface: .card,
                isActive: store.isPrimaryActiveAgent(marble)
            )
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(marble.name)
                        .font(MarbleFont.headline)
                        .foregroundStyle(MarbleTheme.ink)
                    if working {
                        Text("Working")
                            .font(MarbleFont.caption2)
                            .foregroundStyle(MarbleTheme.waiting)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(MarbleTheme.wash, in: Capsule())
                    }
                }
                if !marble.role.isEmpty {
                    Text(marble.displayRole)
                        .font(MarbleFont.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(1)
                }
                Text("\(modelLabel) · \(toolSummary)")
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted.opacity(0.85))
                    .lineLimit(1)
            }
            .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
        }
        .padding(.vertical, 3)
        .contentShape(Rectangle())
    }
}

struct MarbleNavConnection: View {
    @EnvironmentObject private var store: MarbleStore

    var body: some View {
        Image(systemName: store.control.paused ? "pause.circle.fill" :
                store.connection == .live ? "circle.fill" : "circle.dotted")
            .font(.footnote)
            .foregroundStyle(store.control.paused ? MarbleTheme.waiting :
                store.connection == .live ? .green : MarbleTheme.muted)
            .accessibilityLabel(store.control.paused ? "Paused" : store.statusLabel)
    }
}

struct MarbleListSkeleton: View {
    var body: some View {
        ForEach(0..<3) { _ in
            HStack(spacing: 14) {
                Circle().fill(MarbleTheme.wash).frame(width: 44, height: 44)
                VStack(alignment: .leading, spacing: 5) {
                    Text("Conversation").font(.subheadline.weight(.semibold))
                    Text("Your latest messages").font(.footnote)
                }
            }
            .redacted(reason: .placeholder)
            .accessibilityHidden(true)
            .marbleRowBackground()
        }
    }
}

/// The new-marble sheet: name, personality with starters to tap, and a look.
struct NewMarbleView: View {
    var importing = false
    var duplicate: MarblePrismMarble?
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var role = ""
    @State private var persona = ""
    @State private var card = MarbleAgentCard()
    @State private var importText = ""
    @State private var imported = false
    @State private var glyph = MarbleMentions.glyphs[0]
    @State private var hue = 42
    @State private var creating = false
    @State private var creationError: String?
    @State private var choseAvatar = false

    var body: some View {
        ScrollViewReader { proxy in
            form.environment(\.marbleDisclosureScroll, proxy)
        }
        .navigationTitle(duplicate != nil ? "Duplicate agent" : importing ? "Import agent" : "New agent")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") { dismiss() }
            }
            ToolbarItem(placement: .confirmationAction) {
                Button(creating ? "Creating…" : "Create") { create() }
                    .buttonStyle(.glassProminent)
                    .disabled(creating || (importing && !imported) || name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
    }

    private var form: some View {
        Form {
            if importing && !imported {
                Section("Agent card JSON") {
                    TextEditor(text: $importText)
                        .scrollContentBackground(.hidden)
                        .font(.body.monospaced())
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)
                        .accessibilityLabel("Agent card JSON")
                        .frame(minHeight: 160)
                    Button("Load card") { loadCard() }
                }
                .marbleRowBackground()
            } else {
                Section {
                    MarbleAgentPreview(
                        agent: duplicate.map(store.avatarAgent(for:)) ?? MarbleAgent.resolve(glyph: glyph),
                        name: name, role: duplicate?.displayRole ?? role
                    )
                    MarbleAgentTextField("Name", text: $name, placeholder: "Agent name")
                        .textInputAutocapitalization(.words)
                    if duplicate == nil {
                        MarbleAgentTextField("Role", text: $role, placeholder: "Optional")
                    }
                }
                .marbleRowBackground()
                if duplicate == nil {
                    Section {
                        MarbleLookPicker(glyph: $glyph)
                    } header: {
                        MarbleSectionHeader("Avatar")
                    }
                    .marbleRowBackground()
                    MarbleAgentCardFields(card: $card, persona: $persona)
                }
            }
            if let creationError {
                Text(creationError).foregroundStyle(MarbleTheme.problem)
                    .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .onAppear {
            if let duplicate, name.isEmpty {
                name = "\(duplicate.name) copy"
            }
            if !choseAvatar {
                let choices = store.avatarChoices()
                glyph = choices.glyphs.first ?? glyph
                hue = choices.hues.first ?? hue
                choseAvatar = true
            }
        }
    }

    private func loadCard() {
        do {
            let draft = try JSONDecoder().decode(MarbleClient.MarbleDraft.self, from: Data(importText.utf8))
            name = draft.name
            role = draft.role
            persona = draft.persona
            (glyph, hue) = store.avatarChoices().available(glyph: draft.glyph, hue: draft.hue)
            card = draft.card ?? .init()
            creationError = nil
            imported = true
        } catch {
            creationError = "This isn’t an agent card. Check the JSON and try again."
        }
    }

    private func create() {
        let marbleName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        creating = true
        creationError = nil
        Task {
            let id = await store.addMarble(
                name: marbleName,
                role: role,
                glyph: glyph,
                hue: hue,
                persona: persona.trimmingCharacters(in: .whitespacesAndNewlines),
                card: card,
                duplicateId: duplicate?.id
            )
            creating = false
            if let id {
                dismiss()
                navigation.openMarble(id)
            } else {
                creationError = store.errorMessage ?? "Couldn’t create this agent. Try again."
            }
        }
    }
}

private struct MarbleAgentPreview: View {
    var agent: MarbleAgent
    var name: String
    var role: String
    var mood: MarbleMood = .idle
    var active = false

    var body: some View {
        HStack(spacing: 11) {
            MarbleAvatar(agent: agent, mood: mood, size: .roster, surface: .card, isActive: active)
            VStack(alignment: .leading, spacing: 3) {
                Text(name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "New agent" : name)
                    .font(MarbleFont.headline)
                    .foregroundStyle(MarbleTheme.ink)
                if !role.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    Text(role)
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                }
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("agent.preview")
        .alignmentGuide(.listRowSeparatorLeading) { $0[.leading] }
    }
}

private struct MarbleAgentTextField: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .subheadline) private var labelWidth = 60
    var title: LocalizedStringKey
    @Binding var text: String
    var placeholder: LocalizedStringKey

    init(_ title: LocalizedStringKey, text: Binding<String>, placeholder: LocalizedStringKey) {
        self.title = title
        self._text = text
        self.placeholder = placeholder
    }

    var body: some View {
        MarbleAdaptiveRow(spacing: 12) {
            Text(title)
                .foregroundStyle(MarbleTheme.ink)
                .frame(width: typeSize.isAccessibilitySize ? nil : labelWidth, alignment: .leading)
                .accessibilityHidden(true)
            TextField(title, text: $text, prompt: Text(placeholder).foregroundStyle(MarbleTheme.muted))
                .marbleTrailingValue()
                .multilineTextAlignment(typeSize.isAccessibilitySize ? .leading : .trailing)
                .accessibilityLabel(Text(title))
        }
        .alignmentGuide(.listRowSeparatorLeading) { $0[.leading] }
    }
}

private struct MarbleAgentCardFields: View {
    @Binding var card: MarbleAgentCard
    @Binding var persona: String
    var showsModelField = true

    var body: some View {
        Section {
            TextField("System prompt", text: $persona,
                      prompt: Text("Instructions for this agent").foregroundStyle(MarbleTheme.placeholder), axis: .vertical)
                .font(.footnote)
                .lineLimit(3...6)
        } header: {
            MarbleSectionHeader("System prompt")
        }
        .marbleRowBackground()
        Section {
            DisclosureGroup("Turn settings") { turnSettings }
                .disclosureGroupStyle(MarbleDisclosureStyle(revealAnchor: "turn-settings-end"))
            DisclosureGroup("Allowed tools") { tools }
                .disclosureGroupStyle(MarbleDisclosureStyle(revealAnchor: "allowed-tools-end"))
        } header: {
            MarbleSectionHeader("Advanced")
        }
        .marbleRowBackground()
    }

    private var turnSettings: some View {
        Group {
            MarbleAgentTextField("Voice", text: $card.voice, placeholder: "Default")
            if showsModelField {
                MarbleAgentTextField("Model", text: $card.model, placeholder: "Host default")
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
            }
            MarbleAdaptiveRow {
                Text("When to speak")
                    .frame(maxWidth: .infinity, alignment: .leading)
                Menu {
                    Picker("When to speak", selection: $card.whenToSpeak) {
                        ForEach(MarbleAgentCard.Speaking.allCases, id: \.self) { choice in
                            Text(choice.label).tag(choice)
                        }
                    }
                } label: {
                    MarbleTrailingValue(card.whenToSpeak.label, showChevron: true)
                }
                .accessibilityLabel("When to speak")
                .accessibilityValue(card.whenToSpeak.label)
            }
            .id("turn-settings-end")
        }
    }

    private var tools: some View {
        Group {
            ForEach(MarbleAgentTools.nativeChoices, id: \.1) { label, tool in
                Toggle(label, isOn: Binding(
                    get: { card.tools.native.contains(tool) },
                    set: { held in
                        if held {
                            card.tools.native.append(tool)
                        } else {
                            card.tools.native.removeAll { $0 == tool }
                        }
                        card.tools.nativeConfigured = true
                    }
                ))
            }
            if card.tools.native.contains("subagent") {
                Stepper(value: Binding(
                    get: { card.tools.pebbles ?? MarbleAgentCard.Tools.defaultPebbles },
                    set: { card.tools.pebbles = $0 }
                ), in: 1...MarbleAgentCard.Tools.maxPebbles) {
                    Text("Pebbles at once: \(card.tools.pebbles ?? MarbleAgentCard.Tools.defaultPebbles)")
                }
            }
            ForEach(MarbleAgentTools.accessGroups) { group in
                Toggle(group.title, isOn: Binding(
                    get: {
                        MarbleAgentTools.accessGroupEnabled(group, native: card.tools.native)
                    },
                    set: { enabled in
                        card = MarbleAgentTools.applyingAccessGroup(group, enabled: enabled, to: card)
                    }
                ))
                .accessibilityIdentifier("agent.allowed.\(group.id)")
            }
            ForEach(MarbleAgentTools.choices, id: \.1) { label, tool in
                Toggle(label, isOn: Binding(
                    get: { card.tools.allowed.contains(tool) },
                    set: { allowed in
                        if allowed {
                            card.tools.allowed.append(tool)
                        } else {
                            card.tools.allowed.removeAll { $0 == tool }
                        }
                    }
                ))
            }
            Text("Every agent can also list and describe its tools, see the other agents and attach results to its reply.")
                .font(.footnote)
                .foregroundStyle(MarbleTheme.muted)
                .id("allowed-tools-end")
        }
    }
}

private struct MarbleLookPicker: View {
    @Binding var glyph: String

    var body: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 8) {
                ForEach(MarbleAgent.allCases, id: \.self) { character in
                    let selected = MarbleAgent.resolve(glyph: glyph) == character
                    let shape = RoundedRectangle(cornerRadius: 12)
                    Button {
                        glyph = character.rawValue
                    } label: {
                        MarbleAvatar(agent: character, mood: .idle, size: .list, surface: .card, isActive: false)
                            .padding(6)
                            .background(selected ? MarbleTheme.wash : Color.clear, in: shape)
                            .overlay {
                                if selected {
                                    shape.strokeBorder(MarbleTheme.tint, lineWidth: 1.5)
                                }
                            }
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(character.rawValue.capitalized)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            .padding(.vertical, 2)
        }
        .scrollIndicators(.hidden)
        .sensoryFeedback(.selection, trigger: glyph)
    }
}

/// One marble's own chat — its durable conversation, which the first message
/// creates on the host — with its info a tap away.
struct MarbleChatScreen: View {
    var marbleId: String
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var draft = ""
    @State private var creatingChat = false

    private var marble: MarblePrismMarble? {
        store.prism.marbles.first { $0.id == marbleId }
    }

    var body: some View {
        Group {
            if let marble, store.state.conversation(marble.conversationId)?.archived == true {
                MarbleEmptyState(title: Text("Chat archived"), systemImage: "archivebox") {
                    MarbleInlineButton(title: "Restore") {
                        Task { await store.archiveConversation(marble.conversationId, archived: false) }
                    }
                }
            } else if let marble {
                transcript(marble)
            } else {
                MarbleEmptyState(
                    "That agent is gone",
                    description: Text("It was removed from your agents."),
                    systemImage: "person.crop.circle.badge.questionmark"
                )
            }
        }
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .principal) {
                MarbleTitleView(title: marble?.name ?? "Marble",
                                avatar: marble.map(store.rosterStyle(for:)),
                                avatarWorking: marble.map(store.isAgentWorking) ?? false)
            }
            ToolbarItem(placement: .topBarTrailing) {
                Menu {
                    Button("New chat", systemImage: "square.and.pencil") {
                        creatingChat = true
                        Task {
                            defer { creatingChat = false }
                            do {
                                let chat = try await store.createConversation(marbleId: marbleId)
                                navigation.openNewAgentChat(chat, agentId: marbleId)
                            } catch {
                                store.presentError(error)
                            }
                        }
                    }
                    ForEach(agentChats) { chat in
                        NavigationLink(chat.displayTitle, value: ChatRoute.conversation(chat.id))
                    }
                } label: {
                    Label("Chats", systemImage: "bubble.left.and.bubble.right")
                }
                .disabled(creatingChat)
            }
            ToolbarItem(placement: .topBarTrailing) {
                NavigationLink(value: ChatRoute.marbleInfo(marbleId)) {
                    Image(systemName: "person.crop.circle")
                }
                .accessibilityLabel("About this agent")
            }
            if let conversationId = marble?.conversationId, !conversationId.isEmpty {
                ToolbarItem(placement: .topBarTrailing) {
                    MarbleChatTools(conversationId: conversationId)
                }
            }
        }
    }

    private var agentChats: [MarbleConversation] {
        store.state.conversations.filter { $0.marbleId == marbleId && $0.archived != true }
            .sorted { $0.updatedAt > $1.updatedAt }
    }

    @ViewBuilder
    private func transcript(_ marble: MarblePrismMarble) -> some View {
        let style = store.rosterStyle(for: marble)
        let target = MarbleSendTarget.marble(marble.id)
        let durable = store.marbleTranscript(marble)
        let presentation = store.outgoingPresentation(durable, to: target, conversationId: marble.conversationId)
        let entries = store.withLiveToolRows(presentation.entries, conversationId: marble.conversationId)
        let followUps = store.followUpPresentation(entries, conversationId: marble.conversationId, marbleId: marble.id)
        let working = store.isAgentWorking(marble)
        let active = store.latestTurn(in: marble.conversationId)
        let thinking = !store.isHeldByPause(in: marble.conversationId) && (!presentation.responders.isEmpty || working
            || store.isAwaitingReply(in: marble.conversationId, entries: entries))
        ScrollView {
                LazyVStack(alignment: .leading, spacing: MarbleTranscriptSpacing.progress) {
                    if entries.isEmpty && store.marbleHistoryLoading(marble) {
                        ProgressView().frame(maxWidth: .infinity).padding(.top, 60)
                            .accessibilityLabel("Loading messages")
                    } else if entries.isEmpty && store.historyErrors.contains(marble.conversationId) {
                        MarbleHistoryUnavailable { await store.openMarbleHistory(marble) }
                    } else if entries.isEmpty && !thinking {
                        MarbleEmptyState("Nothing yet",
                                         description: Text("Say hello — \(marble.name) answers in its own voice."))
                    }
                    let transcript = MarbleReasoningAssociation(followUps.entries)
                    let timelineRows = MarbleChatTimelineRow.rows(
                        entries: transcript.standalone,
                        councils: store.councils(surfaceConversation: marble.conversationId, surfaceThread: nil)
                    )
                    ForEach(timelineRows) { row in
                        switch row {
                        case .entry(let entry):
                            MarbleEntryView(entry: entry, speaker: entry.kind == "assistant" || entry.kind == "pending" || entry.kind == "reasoning"
                                            ? style : nil, replyHue: style.hue ?? marble.hue, reasoning: transcript.attached[entry.id],
                                            toolRows: transcript.tools[entry.id] ?? [], timestamp: transcript.timestamps[entry.id],
                                            queued: followUps.queuedRowIDs.contains(entry.rowID))
                                .padding(.bottom, MarbleTranscriptSpacing.after(entry))
                        case .council(let council):
                            MarbleCouncilInlineCard(council: council)
                        }
                    }
                    let reasoning = active.map { store.reasoning(for: $0.id) } ?? ""
                    if working && !reasoning.isEmpty
                        && !entries.contains(where: {
                            $0.taskId == active?.id && ["reasoning", "assistant"].contains($0.kind)
                        }) {
                        MarbleReasoningRow(text: reasoning, speaker: marble.name)
                    }
                    MarbleTurnTail(task: active, entries: entries, showsLiveTools: true)
                    if thinking && !entries.contains(where: {
                        ["pending", "assistant"].contains($0.kind) && $0.taskId == active?.id
                    }) {
                        MarbleThinkingBubble(name: marble.name, status: active.flatMap { store.workingLines[$0.id] })
                    }
                    ForEach(followUps.unmatched) { item in
                        MarbleQueuedFollowUpRow(item: item)
                    }
                    MarbleInlineNeedsYou(conversationId: marble.conversationId, entries: entries)
                    MarbleTranscriptEnd(rowSpacing: MarbleTranscriptSpacing.progress, bottomPadding: 12)
                }
                .marbleHistoryScrollTargets()
                .padding(.horizontal, 16)
                .padding(.top, 12)
                .frame(maxWidth: 820, alignment: .leading)
                .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .marbleCouncilAutoRefresh()
        .marbleFollowsLatest(
            hasMessages: !entries.isEmpty,
            outgoing: store.lastOutgoing(to: target),
            loadOlder: { beforePrepend in
                await store.loadOlderHistory(marble.conversationId, beforePrepend: beforePrepend)
            }
        )
        .task(id: marble.conversationId) { await store.openMarbleHistory(marble) }
        .onDisappear { store.closeMarbleHistory(marble.conversationId) }
        .marbleComposerInset {
            ComposerBar(
                draft: $draft,
                isWorking: working,
                placeholder: "Message \(marble.name)",
                steerReady: working,
                attachmentScopeId: marble.conversationId.isEmpty ? marble.id : marble.conversationId,
                onSend: { store.send($0, to: target, entries: durable) },
                onSendWithAttachments: { store.send($0, to: target, entries: durable, attachments: $1) },
                onSteer: {
                    await store.queueFollowUp(
                        $0,
                        conversationId: marble.conversationId.isEmpty ? nil : marble.conversationId,
                        marbleId: marble.id
                    )
                },
                onSteerWithAttachments: { text, attachments in
                    await store.queueFollowUp(
                        text,
                        conversationId: marble.conversationId.isEmpty ? nil : marble.conversationId,
                        marbleId: marble.id,
                        attachments: attachments
                    )
                },
                onStop: {
                    Task {
                        if let active, store.isTaskWorking(active) {
                            await store.cancel(active)
                        } else {
                            await store.stop(marble)
                        }
                    }
                }
            )
        }
    }

}

/// A marble's info: who it is (editable), its look, its memory, its workspace,
/// what it can do, and a way to say goodbye.
struct MarbleInfoView: View {
    var marbleId: String
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var persona = ""
    @State private var personaLoaded = false
    @State private var saving = false
    @State private var name = ""
    @State private var role = ""
    @State private var card = MarbleAgentCard()
    @State private var glyph = "circle"
    @State private var hue = 0
    @State private var confirmRemove = false
    @State private var duplicate: MarblePrismMarble?

    private var marble: MarblePrismMarble? {
        store.prism.marbles.first { $0.id == marbleId }
    }

    var body: some View {
        ScrollViewReader { proxy in
            form.environment(\.marbleDisclosureScroll, proxy)
        }
        .marbleNativeScrollEdge()
        .navigationTitle("Profile")
        .navigationBarTitleDisplayMode(.inline)
    }

    private var form: some View {
        Form {
            if let marble {
                Section {
                    MarbleAgentPreview(
                        agent: !marble.isDefault && MarbleAvatarChoices.builtIns[marble.id] == nil && personaLoaded
                            ? MarbleAgent.resolve(glyph: glyph) : store.avatarAgent(for: marble),
                        name: personaLoaded ? name : marble.name,
                        role: personaLoaded ? role : marble.displayRole,
                        mood: store.avatarMood(for: marble),
                        active: store.isPrimaryActiveAgent(marble)
                    )
                    if let error = store.errorMessage {
                        Text(error).foregroundStyle(MarbleTheme.problem)
                    }
                }
                .marbleRowBackground()

                Section {
                    DisclosureGroup("Workspace and abilities") {
                        MarbleValueRow("Workspace", value: marble.workspace.isEmpty ? "Host workspace" : marble.workspace)
                        NavigationLink {
                            ModelSettingsView()
                        } label: {
                            MarbleAdaptiveRow {
                                Text("Model")
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                MarbleTrailingValue(store.modelLabel(for: marble), showChevron: true)
                            }
                        }
                        NavigationLink("Tools") {
                            ConfiguredAgentToolsView(marble: marble)
                        }
                        NavigationLink("What this Marble can do on its own") {
                            MarbleAutonomySettingsView(marbleId: marble.id)
                        }
                            .id("workspace-abilities-end")
                    }
                    .disclosureGroupStyle(MarbleDisclosureStyle(revealAnchor: "workspace-abilities-end"))
                    NavigationLink("Memory") {
                        MemoryView(marbleId: marble.id)
                    }
                    NavigationLink {
                        MarbleToolTipsView(marbleId: marble.id)
                    } label: {
                        MarbleAdaptiveRow {
                            Text("Tool tips")
                                .frame(maxWidth: .infinity, alignment: .leading)
                            MarbleTrailingValue("\(store.prism.toolTips?[marble.id]?.count ?? 0)", showChevron: false)
                        }
                    }
                }
                .marbleRowBackground()

                if !marble.isDefault {
                    Section {
                        MarbleAgentTextField("Name", text: $name, placeholder: "Agent name")
                            .textInputAutocapitalization(.words)
                        MarbleAgentTextField("Role", text: $role, placeholder: "Optional")
                    } header: {
                        MarbleSectionHeader("Identity")
                    }
                    .marbleRowBackground()
                    if MarbleAvatarChoices.builtIns[marble.id] == nil {
                        Section {
                            MarbleLookPicker(glyph: $glyph)
                        } header: {
                            MarbleSectionHeader("Avatar")
                        }
                        .marbleRowBackground()
                    }
                    Section {
                        Toggle("Member of Everyone", isOn: $card.inEveryone)
                    } header: {
                        MarbleSectionHeader("Everyone")
                    }
                    .marbleRowBackground()
                }
                MarbleAgentCardFields(card: $card, persona: $persona, showsModelField: false)
                Section {
                    Button("Duplicate agent") { duplicate = marble }
                    if !marble.isDefault {
                        Button("Remove \(marble.name)", role: .destructive) {
                            confirmRemove = true
                        }
                    }
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .toolbar {
            if let marble {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Save") { saveCard(marble) }
                        .disabled(!personaLoaded || saving || !hasChanges(from: marble))
                }
            }
        }
        .task { await store.loadModels() }
        .onAppear {
            guard !personaLoaded, let marble else { return }
            personaLoaded = true
            persona = marble.persona
            name = marble.name
            role = marble.role
            card = marble.card ?? .init()
            if !card.tools.nativeConfigured {
                card.tools.native = MarbleAgentTools.nativeWithDefaults(
                    card.tools.native, configured: false, marbleId: marble.id
                )
                card.tools.nativeConfigured = true
            }
            let style = store.rosterStyle(for: marble)
            glyph = style.glyph
            hue = style.hue ?? marble.hue
        }
        .sheet(item: $duplicate) { agent in
            NavigationStack { NewMarbleView(duplicate: agent) }
                .marbleSheetSurface()
        }
        .confirmationDialog(
            "Remove \(marble?.name ?? "this agent") and their chats?",
            isPresented: $confirmRemove,
            titleVisibility: .visible
        ) {
            Button("Remove", role: .destructive) {
                if let marble {
                    Task {
                        await store.removeMarble(marble)
                        dismiss()
                    }
                }
            }
        } message: {
            Text("\(marble?.name ?? "It") and its chat are removed, along with the lines it left in Everyone.")
        }
    }

    private func hasChanges(from marble: MarblePrismMarble) -> Bool {
        let style = store.rosterStyle(for: marble)
        var editedCard = card
        var originalCard = marble.card ?? .init()
        editedCard.model = ""
        originalCard.model = ""
        return persona != marble.persona || editedCard != originalCard
            || (!marble.isDefault && (name != marble.name || role != marble.role))
            || (MarbleAvatarChoices.builtIns[marble.id] == nil
                && (glyph != style.glyph || hue != (style.hue ?? marble.hue)))
    }

    private func saveCard(_ marble: MarblePrismMarble) {
        saving = true
        Task {
            defer { saving = false }
            var updatedCard = card
            // The per-marble model route owns `card.model`; keep this loaded
            // card from overwriting a newer selection made in Model settings.
            updatedCard.model = store.modelSelection(for: marble.id)
            await store.updateMarble(marble.id, update: .init(
                name: marble.isDefault ? nil : name,
                role: marble.isDefault ? nil : role,
                glyph: MarbleAvatarChoices.builtIns[marble.id] == nil ? glyph : nil,
                hue: MarbleAvatarChoices.builtIns[marble.id] == nil ? hue : nil,
                persona: persona,
                card: updatedCard
            ))
        }
    }
}
