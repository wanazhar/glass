import SwiftUI

struct MemoryView: View {
    @EnvironmentObject private var store: MarbleStore
    var marbleId: String?
    @State private var draft = ""
    @State private var editing: MarbleMemoryFact?
    @State private var forgetting: MarbleMemoryFact?
    @State private var skill: MarbleSkill?
    @State private var searchText = ""
    @State private var searchKind = MarbleMemoryKindFilter.all
    @State private var newKind = "fact"
    @State private var savingMemory = false
    @State private var saveError: String?

    var body: some View {
        List {
            Section {
                TextField("Search memory", text: $searchText)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Picker("Kind", selection: $searchKind) {
                    ForEach(MarbleMemoryKindFilter.allCases) { kind in
                        Text(kind.title).tag(kind)
                    }
                }
            } footer: {
                Text("Search respects the same sharing and thread permissions.")
            }
            .marbleRowBackground()

            if searching {
                Section {
                    if store.memorySearchLoading {
                        HStack(spacing: 10) {
                            ProgressView()
                            Text("Searching memory…")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    } else if let error = store.memorySearchError {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                    } else if store.memorySearchHits.isEmpty {
                        Text("No memories match.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(store.memorySearchHits) { hit in
                            MemoryFactRow(
                                fact: hit.memory,
                                snippet: hit.snippet,
                                showsOwner: marbleId == nil || hit.memory.owner.isEmpty,
                                edit: { editing = hit.memory },
                                forget: { forgetting = hit.memory }
                            )
                        }
                    }
                } header: {
                    MarbleSectionHeader("Search")
                }
                .marbleRowBackground()
            } else {
                ForEach(factGroups) { group in
                    factSection(group: group)
                }
            }
            Section {
                let skills = (store.memory.skills ?? []).filter { marbleId == nil || $0.owner == marbleId || $0.sharedWith.contains(marbleId ?? "") }
                if skills.isEmpty {
                    Text("No skills saved yet.").foregroundStyle(MarbleTheme.muted)
                }
                ForEach(skills) { item in
                    Button { skill = item } label: {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(item.name).foregroundStyle(MarbleTheme.ink)
                            Text(MarbleMarkdownView.inline(item.whenToUse))
                                .font(.subheadline)
                                .foregroundStyle(MarbleTheme.muted)
                            if let teacher = item.learnedFrom {
                                Text("Learned from \(store.knowledgeAgentName(teacher)), \(knowledgeDate(item.createdAt))")
                                    .font(.caption).foregroundStyle(MarbleTheme.muted)
                            }
                        }
                        .frame(minHeight: 44, alignment: .leading)
                    }
                }
            } header: {
                MarbleSectionHeader("Skills")
            }
            .marbleRowBackground()
            Section {
                NavigationLink("Learning") { MarbleLearningView(marbleId: marbleId) }
                NavigationLink("Recently Deleted") { RecentlyDeletedView(owner: marbleId) }
            }
            .marbleRowBackground()
            Section {
                let suggestions = store.memory.suggestions.filter {
                    marbleId == nil || store.owner(of: $0) == marbleId
                }
                if suggestions.isEmpty {
                    Text("No suggestions waiting.").foregroundStyle(MarbleTheme.muted)
                }
                ForEach(suggestions) { suggestion in
                    SuggestionCard(suggestion: suggestion)
                }
            } header: {
                MarbleSectionHeader("Suggestions · Not saved")
            }
            .marbleRowBackground()
            Section(marbleId.map { store.memoryScope($0) } ?? "Add a shared memory") {
                Picker("Kind", selection: $newKind) {
                    ForEach(saveKinds, id: \.self) { kind in
                        Text(MarbleMemoryKindFilter.title(for: kind)).tag(kind)
                    }
                }
                if saveKinds.count < MarbleMemoryCapabilities.saveKindOrder.count {
                    Text("This host supports only the memory kinds shown.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                TextField("What should \(marbleId.map(store.knowledgeAgentName) ?? "Marble") remember?",
                          text: $draft, prompt: Text("Memory"), axis: .vertical)
                if MarbleMemoryCapabilities.normalizedCharacterCount(draft) > memoryCharacterLimit {
                    Text("Memories can be up to \(memoryCharacterLimit) characters.")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.problem)
                }
                if let error = saveError {
                    Text(error)
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.problem)
                }
                Button("Save memory") {
                    let text = draft
                    let kind = newKind
                    savingMemory = true
                    Task {
                        let failure = await store.remember(text, owner: marbleId ?? "", kind: kind)
                        savingMemory = false
                        if draft == text && newKind == kind {
                            saveError = failure
                            if failure == nil { draft = "" }
                        }
                    }
                }
                .disabled(
                    draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        || MarbleMemoryCapabilities.normalizedCharacterCount(draft) > memoryCharacterLimit
                        || savingMemory
                )
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Memory & Skills")
        .navigationBarTitleDisplayMode(.inline)
        .task { await store.refresh() }
        .refreshable { await store.refresh() }
        .onChange(of: searchText) { updateMemorySearch() }
        .onChange(of: searchKind) { updateMemorySearch() }
        .onChange(of: draft) { saveError = nil }
        .onChange(of: newKind) { saveError = nil }
        .onChange(of: saveKinds) {
            if !saveKinds.contains(newKind) { newKind = saveKinds.first ?? "fact" }
        }
        .onChange(of: store.memory.facts) {
            if searching { updateMemorySearch() }
        }
        .onDisappear { store.clearMemorySearch() }
        .sheet(item: $editing) { fact in
            SavedKnowledgeView(item: .memory(fact), titleOverride: "Edit memory")
        }
        .sheet(item: $skill) { item in SavedKnowledgeView(item: .skill(item), readOnly: marbleId != nil && item.owner != marbleId) }
        .confirmationDialog("Forget this memory?", isPresented: Binding(
            get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }
        ), titleVisibility: .visible, presenting: forgetting) { fact in
            Button("Forget", role: .destructive) { Task { await store.forget(fact) } }
        } message: { fact in
            Text(store.memoryScope(fact.owner) + " · " + fact.text)
        }
    }

    private var searching: Bool {
        !searchText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var saveKinds: [String] {
        MarbleMemoryCapabilities.saveKinds(advertised: store.memory.kinds)
    }

    private var memoryCharacterLimit: Int {
        MarbleMemoryCapabilities.factCharacterLimit(
            limits: store.memory.limits,
            advertisedKinds: store.memory.kinds
        )
    }

    private var scopedFacts: [MarbleMemoryFact] {
        let facts = marbleId.map { store.memories(for: $0) } ?? store.memory.facts
        return facts.sorted {
            ($0.updatedAt > 0 ? $0.updatedAt : $0.createdAt)
                > ($1.updatedAt > 0 ? $1.updatedAt : $1.createdAt)
        }
    }

    private var factGroups: [MemoryFactGroup] {
        let order: [(kind: String, title: String)] = [
            ("behaviorRule", "Rules"),
            ("workstream", "Workstreams"),
            ("person", "People"),
            ("preference", "Preferences"),
            ("role", "Roles"),
            ("fact", "Facts"),
        ]
        var groups = order.compactMap { kind, title -> MemoryFactGroup? in
            let facts = scopedFacts.filter { $0.kind == kind }
            return facts.isEmpty ? nil : MemoryFactGroup(kind: kind, title: title, facts: facts)
        }
        let known = Set(order.map(\.kind))
        let other = scopedFacts.filter { !known.contains($0.kind) }
        if !other.isEmpty {
            groups.append(MemoryFactGroup(kind: "other", title: "Other", facts: other))
        }
        if groups.isEmpty {
            groups.append(MemoryFactGroup(kind: "empty", title: "Memory", facts: []))
        }
        return groups
    }

    private func updateMemorySearch() {
        store.searchMemory(
            query: searchText,
            kind: searchKind.apiValue,
            owner: marbleId
        )
    }

    private func factSection(group: MemoryFactGroup) -> some View {
        Section(group.title) {
            if group.facts.isEmpty {
                Text("Nothing remembered yet.").foregroundStyle(MarbleTheme.muted)
            }
            ForEach(group.facts) { fact in
                MemoryFactRow(
                    fact: fact,
                    showsOwner: marbleId == nil || fact.owner.isEmpty,
                    edit: { editing = fact },
                    forget: { forgetting = fact }
                )
            }
        }
        .marbleRowBackground()
    }
}

private enum MarbleMemoryKindFilter: String, CaseIterable, Identifiable {
    case all
    case behaviorRule
    case workstream
    case person
    case preference
    case role
    case fact

    var id: String { rawValue }
    var apiValue: String? { self == .all ? nil : rawValue }

    var title: String {
        Self.title(for: rawValue)
    }

    static let saveKinds = ["fact", "preference", "role", "behaviorRule", "workstream", "person"]

    static func title(for kind: String) -> String {
        switch kind {
        case "all": return "All kinds"
        case "behaviorRule": return "Rules"
        case "workstream": return "Workstreams"
        case "person": return "People"
        case "preference": return "Preferences"
        case "role": return "Roles"
        case "fact": return "Facts"
        default: return kind.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }
}

private struct MemoryFactGroup: Identifiable {
    var kind: String
    var title: String
    var facts: [MarbleMemoryFact]
    var id: String { kind }
}

private struct MemoryFactRow: View {
    @EnvironmentObject private var store: MarbleStore
    let fact: MarbleMemoryFact
    var snippet: String? = nil
    var showsOwner = true
    let edit: () -> Void
    let forget: () -> Void

    var body: some View {
        Button(action: edit) {
            HStack(alignment: .firstTextBaseline) {
                VStack(alignment: .leading, spacing: 5) {
                    Text(displayText)
                        .foregroundStyle(MarbleTheme.ink)
                        .fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: 6) {
                        Text(fact.kindLabel)
                            .font(.caption.weight(.medium))
                            .foregroundStyle(MarbleTheme.tint)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(MarbleTheme.wash, in: Capsule())
                        if !fact.confidence.isEmpty {
                            Text("\(fact.confidence.capitalized) confidence")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        if !fact.explicit {
                            Text("Learned")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        if fact.shared {
                            Text("Shared")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    Text(detail)
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(2)
                    if let metadataSummary {
                        Text(metadataSummary)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                    }
                }
                Spacer(minLength: 8)
                Image(systemName: "pencil")
                    .foregroundStyle(MarbleTheme.tint)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityHint("Edit memory")
        .swipeActions {
            Button("Forget", role: .destructive, action: forget)
        }
    }

    private var displayText: String {
        if let snippet, !snippet.isEmpty { return snippet }
        return fact.text
    }

    private var detail: String {
        let source = store.knowledgeSource(
            conversationId: fact.conversationId,
            threadId: fact.threadId,
            date: fact.updatedAt > 0 ? fact.updatedAt : fact.createdAt
        )
        guard showsOwner else { return source }
        return "\(store.memoryScope(fact.owner)) · \(source)"
    }

    private var metadataSummary: String? {
        guard let metadata = fact.metadata, case .object(let object) = metadata, !object.isEmpty else { return nil }
        return metadata.summary
    }
}

func knowledgeDate(_ milliseconds: UInt64) -> String {
    Date(timeIntervalSince1970: Double(milliseconds) / 1_000)
        .formatted(.dateTime.day().month(.abbreviated).year())
}

struct RecentlyDeletedView: View {
    @EnvironmentObject private var store: MarbleStore
    var owner: String?

    var body: some View {
        List {
            Section {
                let deleted = (store.memory.recentlyDeleted ?? []).filter { owner == nil || $0.saved.owner == owner }
                let chats = owner == nil ? store.state.deletedChats ?? [] : []
                if deleted.isEmpty && chats.isEmpty { Text("Nothing recently deleted.").foregroundStyle(MarbleTheme.muted) }
                ForEach(chats) { chat in
                    VStack(alignment: .leading, spacing: 4) {
                        Text(chat.title)
                        Text("Deleted \(knowledgeDate(chat.deletedAt))").font(.caption).foregroundStyle(MarbleTheme.muted)
                        MarbleInlineButton(title: "Restore") { Task { await store.restoreDeletedChat(chat.id) } }
                            .accessibilityLabel("Restore \(chat.title)")
                    }
                }
                ForEach(deleted) { entry in
                    VStack(alignment: .leading, spacing: 4) {
                        Text(entry.saved.title)
                        Text("Deleted \(knowledgeDate(entry.deletedAt))").font(.caption).foregroundStyle(MarbleTheme.muted)
                        MarbleInlineButton(title: "Restore") { Task { await store.updateKnowledge(id: entry.id, .restore) } }
                    }
                }
            } footer: {
                Text("Items can be restored for seven days.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Recently Deleted")
        .navigationBarTitleDisplayMode(.inline)
    }
}

struct SavedKnowledgeView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    var item: MarbleSavedItem
    var readOnly = false
    var titleOverride: String? = nil
    @State private var text = ""
    @State private var kind = "fact"
    @State private var name = ""
    @State private var use = ""
    @State private var steps = ""
    @State private var shared = false
    @State private var recipients: Set<String> = []
    @State private var showsSharing = false

    init(item: MarbleSavedItem, readOnly: Bool = false, titleOverride: String? = nil) {
        self.item = item
        self.readOnly = readOnly
        self.titleOverride = titleOverride
        switch item {
        case let .memory(fact):
            _text = State(initialValue: fact.text)
            _kind = State(initialValue: fact.kind)
            _shared = State(initialValue: fact.shared)
        case let .skill(skill):
            _name = State(initialValue: skill.name)
            _use = State(initialValue: skill.whenToUse)
            _steps = State(initialValue: skill.steps.joined(separator: "\n"))
            _recipients = State(initialValue: Set(skill.sharedWith))
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                switch item {
                case let .memory(fact):
                    Section {
                        TextField("Memory", text: $text, axis: .vertical)
                            .accessibilityIdentifier("knowledge.memory.text")
                        if MarbleMemoryCapabilities.normalizedCharacterCount(text) > memoryCharacterLimit {
                            Text("Memories can be up to \(memoryCharacterLimit) characters.")
                                .font(.caption)
                                .foregroundStyle(MarbleTheme.problem)
                        }
                        Text(store.knowledgeSource(conversationId: fact.conversationId, threadId: fact.threadId, date: fact.createdAt))
                            .font(.caption).foregroundStyle(MarbleTheme.muted)
                        Picker("Kind", selection: $kind) {
                            ForEach(kindOptions, id: \.self) { option in
                                Text(MarbleMemoryKindFilter.title(for: option)).tag(option)
                            }
                        }
                        if !fact.confidence.isEmpty {
                            LabeledContent("Confidence", value: fact.confidence.capitalized)
                        }
                        if !fact.permittedThreads.isEmpty {
                            LabeledContent("Allowed threads", value: "\(fact.permittedThreads.count)")
                        }
                        if let metadata = fact.metadata, case .object(let object) = metadata, !object.isEmpty {
                            VStack(alignment: .leading, spacing: 3) {
                                Text("Details")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                Text(metadata.summary)
                                    .font(.footnote)
                                    .foregroundStyle(MarbleTheme.ink)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                    } header: {
                        MarbleSectionHeader("Memory")
                    }
                    .marbleRowBackground()
                    Section {
                        if fact.owner.isEmpty {
                            Text("Shared with all agents")
                        } else {
                            Toggle("Share with all agents", isOn: $shared)
                            Text("Private memories still need permission before use in a group.")
                                .font(.caption).foregroundStyle(MarbleTheme.muted)
                        }
                    } header: {
                        MarbleSectionHeader("Who can use this")
                    }
                    .marbleRowBackground()
                case let .skill(skill):
                    Section {
                        TextField("Name", text: $name)
                        if readOnly {
                            Text(MarbleMarkdownView.inline(use))
                                .fixedSize(horizontal: false, vertical: true)
                        } else {
                            TextField("When to use it", text: $use, axis: .vertical)
                        }
                        TextField("Steps, one per line", text: $steps, axis: .vertical)
                            .lineLimit(3...10)
                        if let teacher = skill.learnedFrom {
                            Text("Learned from \(store.knowledgeAgentName(teacher)), \(knowledgeDate(skill.createdAt))")
                                .font(.caption).foregroundStyle(MarbleTheme.muted)
                        }
                    } header: {
                        MarbleSectionHeader("Skill")
                    }
                    .marbleRowBackground()
                    if !readOnly {
                        Section {
                            Button(recipients.isEmpty ? "Share with agents" : "Share with \(recipients.count) \(recipients.count == 1 ? "agent" : "agents")") {
                                showsSharing = true
                            }
                        } header: {
                            MarbleSectionHeader("Sharing")
                        }
                        .marbleRowBackground()
                    }
                }
                if !readOnly {
                    Section {
                        Button("Move to Recently Deleted", role: .destructive) {
                            Task {
                                await store.updateKnowledge(id: item.id, .delete)
                                if store.errorMessage == nil { dismiss() }
                            }
                        }
                    }
                    .marbleRowBackground()
                }
                if let error = store.errorMessage {
                    Text(error).foregroundStyle(MarbleTheme.problem)
                        .marbleRowBackground()
                }
            }
            .disabled(readOnly)
            .marbleFormBackground()
            .navigationTitle(titleOverride ?? title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(readOnly ? "Done" : "Cancel") { dismiss() } }
                if !readOnly {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Save") {
                            Task {
                                await save()
                                if store.errorMessage == nil { dismiss() }
                            }
                        }
                        .disabled(!canSave)
                    }
                }
            }
            .navigationDestination(isPresented: $showsSharing) {
                List(store.prism.marbles.filter { $0.id != item.owner }) { agent in
                    Toggle(agent.name, isOn: Binding(
                        get: { recipients.contains(agent.id) },
                        set: { selected in
                            if selected { recipients.insert(agent.id) } else { recipients.remove(agent.id) }
                        }
                    ))
                    .marbleRowBackground()
                }
                .marbleFormBackground()
                .navigationTitle("Share skill")
                .navigationBarTitleDisplayMode(.inline)
            }
        }
        .marbleSheetSurface()
    }

    private var title: String {
        switch item { case .memory: "Remembered"; case .skill: "Skill saved" }
    }

    private var memoryCharacterLimit: Int {
        MarbleMemoryCapabilities.factCharacterLimit(
            limits: store.memory.limits,
            advertisedKinds: store.memory.kinds
        )
    }

    private var kindOptions: [String] {
        var options = MarbleMemoryCapabilities.saveKinds(advertised: store.memory.kinds)
        if !options.contains(kind) { options.append(kind) }
        return options
    }

    private var canSave: Bool {
        if case .memory = item {
            return !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                && MarbleMemoryCapabilities.normalizedCharacterCount(text) <= memoryCharacterLimit
        }
        return true
    }

    private func save() async {
        switch item {
        case let .memory(fact):
            if text != fact.text || kind != fact.kind {
                await store.update(fact, text: text, kind: kind)
            }
            if store.errorMessage == nil && shared != fact.shared {
                await store.updateKnowledge(id: fact.id, .shareMemory, .init(shared: shared))
            }
        case let .skill(skill):
            let lines = steps.split(whereSeparator: \.isNewline).map(String.init)
            if name != skill.name || use != skill.whenToUse || lines != skill.steps {
                await store.updateKnowledge(id: skill.id, .editSkill, .init(name: name, whenToUse: use, steps: lines))
            }
            if store.errorMessage == nil && recipients != Set(skill.sharedWith) {
                await store.updateKnowledge(id: skill.id, .shareSkill, .init(agents: recipients.sorted()))
            }
        }
    }
}

struct MarbleKnowledgeCards: View {
    @EnvironmentObject private var store: MarbleStore
    var entry: MarbleEntry
    @State private var item: MarbleSavedItem?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            cards
        }
        .sheet(item: $item) { saved in SavedKnowledgeView(item: saved) }
    }

    @ViewBuilder private var cards: some View {
        ForEach(store.savedKnowledge(for: entry)) { saved in
            Button { item = saved } label: {
                Label(chipTitle(saved), systemImage: "bookmark")
                    .font(.footnote)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(MarbleTheme.wash, in: Capsule())
                    .padding(.vertical, 6)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .frame(minHeight: 44, alignment: .leading)
        }
    }

    private func chipTitle(_ item: MarbleSavedItem) -> String {
        switch item { case .memory: "Remembered"; case .skill: "Skill saved" }
    }
}

struct MarbleMemoryConsentPicker: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let request: MarbleMemoryConsent
    let onSelect: (String) -> Void

    var body: some View {
        NavigationStack {
            List(store.memory.facts.filter { $0.owner == request.owner }) { fact in
                Button {
                    onSelect(fact.id)
                } label: {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(fact.text)
                        Text(store.knowledgeSource(conversationId: fact.conversationId, threadId: fact.threadId, date: fact.createdAt))
                            .font(.caption).foregroundStyle(MarbleTheme.muted)
                    }
                }
                .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle("Allow in this chat")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } } }
        }
    }
}

struct MarblePruningCard: View {
    @EnvironmentObject private var store: MarbleStore
    var proposal: MarblePruningProposal
    @State private var unchecked: Set<String> = []
    private var items: [MarbleSavedItem] {
        store.memory.savedItems.filter { proposal.itemIds.contains($0.id) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Label("Suggested cleanup", systemImage: "trash")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.red)
            ForEach(items) { item in
                let selected = !unchecked.contains(item.id)
                Button {
                    if selected { unchecked.insert(item.id) } else { unchecked.remove(item.id) }
                } label: {
                    HStack {
                        Group {
                            switch item {
                            case let .memory(fact):
                                Text(fact.text)
                            case let .skill(skill):
                                Text("\(skill.name) — \(Text(MarbleMarkdownView.inline(skill.whenToUse)))")
                            }
                        }
                        .font(.subheadline)
                        .fixedSize(horizontal: false, vertical: true)
                        Spacer()
                        if selected {
                            Image(systemName: "checkmark").font(.body.weight(.semibold))
                                .foregroundStyle(.red)
                                .accessibilityHidden(true)
                        }
                    }
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
            MarbleAdaptiveRow { actions }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .marbleFloating(in: MarbleTheme.panel)
    }

    @ViewBuilder private var actions: some View {
        let selected = items.map(\.id).filter { !unchecked.contains($0) }
        MarbleInlineButton(title: "Delete selected", role: .destructive, expands: true) { resolve(selected) }
            .disabled(selected.isEmpty)
        MarbleInlineButton(title: "Keep all", expands: true) { resolve([]) }
    }

    private func resolve(_ selected: [String]) {
        Task { await store.updateKnowledge(id: proposal.id, .confirmPruning, .init(selected: selected)) }
    }
}

private struct MemoryDecisionView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let title: String
    let scope: String
    @State var text: String
    var editable = false
    var save: (String) async -> Void
    @State private var saving = false

    var body: some View {
        NavigationStack {
            Form {
                Section { Text(scope) } header: { MarbleSectionHeader("Who can use this") }
                    .marbleRowBackground()
                Section {
                    if editable {
                        TextField("Memory", text: $text, axis: .vertical).lineLimit(3...9)
                    } else {
                        Text(text)
                    }
                } header: {
                    MarbleSectionHeader("Memory")
                }
                .marbleRowBackground()
                if let error = store.errorMessage {
                    Text(error).foregroundStyle(MarbleTheme.problem)
                        .marbleRowBackground()
                }
            }
            .marbleFormBackground()
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        saving = true
                        Task {
                            await save(text)
                            saving = false
                            if store.errorMessage == nil { dismiss() }
                        }
                    }
                    .disabled(saving || text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
        .marbleSheetSurface()
    }
}

struct SuggestionCard: View {
    @EnvironmentObject private var store: MarbleStore
    var suggestion: MarbleMemorySuggestion
    @State private var review = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(store.memoryScope(store.owner(of: suggestion)))
                .font(.footnote)
                .foregroundStyle(MarbleTheme.muted)
            Text(suggestion.text)
                .fixedSize(horizontal: false, vertical: true)
            MarbleAdaptiveRow { actions }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .marbleCard()
        .sheet(isPresented: $review) {
            MemoryDecisionView(title: "Review suggestion", scope: store.memoryScope(store.owner(of: suggestion)),
                               text: suggestion.text) { _ in await store.accept(suggestion) }
        }
    }

    @ViewBuilder private var actions: some View {
        MarbleInlineButton(title: "Not now", expands: true) { Task { await store.dismiss(suggestion) } }
        MarbleInlineButton(title: "Review", prominent: true, expands: true) { review = true }
    }
}

extension MarbleStore {
    func owner(of suggestion: MarbleMemorySuggestion) -> String {
        if let agentId = suggestion.agentId, !agentId.isEmpty { return agentId }
        guard let id = suggestion.conversationId, !id.isEmpty else { return "marble" }
        return prism.marbles.first { $0.conversationId == id }?.id ?? "marble"
    }

    func memoryScope(_ owner: String) -> String {
        if owner.isEmpty { return "Shared with everyone" }
        return "Only " + (prism.marbles.first { $0.id == owner }?.name ?? owner)
    }
}
