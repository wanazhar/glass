import Foundation
import SwiftUI

/// Matches the contract's council thread ids to the surface that should carry
/// the inline card. Older hosts may identify the Everyone surface as empty,
/// `everyone`, or `lobby`; task-backed councils can also be matched through the
/// task's conversation or thread when the host omits a thread id.
enum MarbleCouncilSurface {
    static func normalized(_ value: String?) -> String? {
        guard let value else { return nil }
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    static func matches(
        _ council: MarbleCouncil,
        conversationId: String?,
        threadId: String?,
        tasks: [MarbleTask],
        taskThreads: [String: String]
    ) -> Bool {
        let councilThread = normalized(council.threadId)
        if let surfaceThread = normalized(threadId) {
            if councilThread == surfaceThread { return true }
            if let taskId = council.taskId, taskThreads[taskId] == surfaceThread { return true }
            return false
        }
        guard let surfaceConversation = normalized(conversationId) else { return false }
        if let taskId = council.taskId,
           tasks.contains(where: { $0.id == taskId && $0.conversationId == surfaceConversation }) {
            return true
        }
        if surfaceConversation == everyoneConversationId {
            return councilThread == nil
                || councilThread == everyoneConversationId
                || councilThread == "everyone"
                || councilThread == "lobby"
        }
        return councilThread == surfaceConversation
    }
}

/// A transcript row can be a host entry or a contract council. The council's
/// created timestamp keeps the card folded into the conversation at the point
/// where the round began; updates mutate that same card in place.
enum MarbleChatTimelineRow: Identifiable {
    case entry(MarbleEntry)
    case council(MarbleCouncil)

    var id: String {
        switch self {
        case .entry(let entry): return Self.entryID(for: entry.rowID)
        case .council(let council): return "council-\(council.id)"
        }
    }

    static func entryID(for rowID: String) -> String { "entry-\(rowID)" }

    static func rows(entries: [MarbleEntry], councils: [MarbleCouncil]) -> [MarbleChatTimelineRow] {
        // Transcript pages usually begin after the conversation's first row.
        // A finished council older than that boundary belongs to an unloaded
        // page; pinning it to the top of the latest page would put it in the
        // wrong place. Open councils remain visible at the live end even when
        // their first rows are still in unloaded history.
        let firstPageTimestamp = entries
            .map { normalizedTimestamp($0.at) }
            .filter { $0 > 0 }
            .min()
        let pageStart = firstPageTimestamp ?? 0
        let visibleCouncils = pageStart > 0
            ? councils.filter { timestamp(for: $0) >= pageStart || $0.isOpen }
            : councils
        let orderedCouncils = visibleCouncils
            .map { council -> (council: MarbleCouncil, timestamp: UInt64) in
                let created = timestamp(for: council)
                return (council, council.isOpen && created < pageStart ? UInt64.max - 1 : created)
            }
            .sorted { left, right in
                if left.timestamp != right.timestamp { return left.timestamp < right.timestamp }
                return left.council.id < right.council.id
            }
        var rows: [MarbleChatTimelineRow] = []
        rows.reserveCapacity(entries.count + orderedCouncils.count)
        var councilIndex = orderedCouncils.startIndex
        for entry in entries {
            let entryTimestamp = entry.at == 0 ? UInt64.max - 1 : normalizedTimestamp(entry.at)
            while councilIndex < orderedCouncils.endIndex,
                  orderedCouncils[councilIndex].timestamp <= entryTimestamp {
                rows.append(.council(orderedCouncils[councilIndex].council))
                councilIndex += 1
            }
            rows.append(.entry(entry))
        }
        while councilIndex < orderedCouncils.endIndex {
            rows.append(.council(orderedCouncils[councilIndex].council))
            councilIndex += 1
        }
        return rows
    }

    private static func normalizedTimestamp(_ raw: UInt64) -> UInt64 {
        raw >= 100_000_000_000 ? raw : raw * 1_000
    }

    private static func timestamp(for council: MarbleCouncil) -> UInt64 {
        if council.createdAt > 0 { return normalizedTimestamp(council.createdAt) }
        if council.updatedAt > 0 { return normalizedTimestamp(council.updatedAt) }
        return UInt64.max
    }
}

private struct MarbleCouncilAutoRefresh: ViewModifier {
    @EnvironmentObject private var store: MarbleStore

    func body(content: Content) -> some View {
        content.task {
            await store.loadCouncils()
            while !Task.isCancelled {
                let delay: UInt64 = store.councils.contains(where: \.isOpen) ? 4 : 15
                try? await Task.sleep(for: .seconds(delay))
                guard !Task.isCancelled else { return }
                await store.loadCouncils()
            }
        }
    }
}

extension View {
    func marbleCouncilAutoRefresh() -> some View {
        modifier(MarbleCouncilAutoRefresh())
    }
}

/// One council, rendered as one inline transcript card. Proposals, critiques,
/// and vote rationales stay collapsed inside the card; the tally, decision,
/// dissent, and owner controls remain visible at the card level.
struct MarbleCouncilInlineCard: View {
    @EnvironmentObject private var store: MarbleStore
    let council: MarbleCouncil
    @State private var proposalsExpanded = false
    @State private var critiquesExpanded = false
    @State private var votesExpanded = false
    @State private var showingOverrule = false
    @State private var confirmingCancel = false
    @State private var actionInFlight = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "person.3")
                    .font(.subheadline)
                    .foregroundStyle(MarbleTheme.tint)
                    .frame(width: 22)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Text("Council")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                        Spacer(minLength: 6)
                        Text(council.phase.capitalized)
                            .font(.caption.weight(.medium))
                            .foregroundStyle(phaseColor)
                    }
                    Text(council.question.isEmpty ? "Council decision" : council.question)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(MarbleTheme.ink)
                        .fixedSize(horizontal: false, vertical: true)
                    Text(metadata)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if !council.proposals.isEmpty {
                DisclosureGroup(isExpanded: $proposalsExpanded) {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(council.proposals.indices, id: \.self) { index in
                            let proposal = council.proposals[index]
                            VStack(alignment: .leading, spacing: 3) {
                                Text("Option \(index + 1) · \(name(proposal.marble))")
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(.secondary)
                                Text(proposal.text)
                                    .font(.footnote)
                                    .foregroundStyle(MarbleTheme.ink)
                                    .fixedSize(horizontal: false, vertical: true)
                                if !proposal.evidenceRefs.isEmpty {
                                    Text(proposal.evidenceRefs.count == 1 ? "1 evidence reference" : "\(proposal.evidenceRefs.count) evidence references")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    .padding(.top, 6)
                } label: {
                    Text("Proposals (\(council.proposals.count))")
                        .font(.footnote.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                }
            }

            if !council.critiques.isEmpty {
                DisclosureGroup(isExpanded: $critiquesExpanded) {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(council.critiques) { critique in
                            VStack(alignment: .leading, spacing: 3) {
                                Text("\(name(critique.marble)) on option \(critique.targetProposal + 1) · \(critique.severity.capitalized)")
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(critique.severity == "high" || critique.severity == "blocking" ? MarbleTheme.problem : .secondary)
                                Text(critique.text)
                                    .font(.footnote)
                                    .foregroundStyle(MarbleTheme.ink)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    .padding(.top, 6)
                } label: {
                    Text("Critiques (\(council.critiques.count))")
                        .font(.footnote.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                }
            }

            if !council.votes.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    Text(voteTally)
                        .font(.footnote.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                        .fixedSize(horizontal: false, vertical: true)
                    DisclosureGroup(isExpanded: $votesExpanded) {
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(council.votes) { vote in
                                VStack(alignment: .leading, spacing: 3) {
                                    Text("\(name(vote.marble)) chose \(proposalLabel(vote.option)) · \(Int((vote.confidence * 100).rounded()))%")
                                        .font(.caption.weight(.medium))
                                        .foregroundStyle(.secondary)
                                    if !vote.rationale.isEmpty {
                                        Text(vote.rationale)
                                            .font(.footnote)
                                            .foregroundStyle(MarbleTheme.ink)
                                            .fixedSize(horizontal: false, vertical: true)
                                    }
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                            }
                        }
                        .padding(.top, 6)
                    } label: {
                        Text("Vote rationales")
                            .font(.footnote.weight(.medium))
                            .foregroundStyle(MarbleTheme.ink)
                    }
                }
            } else if council.isOpen {
                Text(openProgress)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if let decision = council.decision, !decision.text.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text(council.phase == "cancelled" ? "Recorded decision" : "Decision")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Text(decision.text)
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.ink)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if let dissent = council.decision?.dissent, !dissent.isEmpty {
                VStack(alignment: .leading, spacing: 5) {
                    Text("Dissent")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    ForEach(dissent) { item in
                        Text("\(name(item.marble)): \(item.text)")
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.ink)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }

            if let budgetLine {
                Text(budgetLine)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if council.phase != "cancelled" {
                MarbleAdaptiveRow {
                    MarbleInlineButton(title: council.decision == nil ? "Overrule" : "Change decision", prominent: true) {
                        showingOverrule = true
                    }
                    if council.isOpen {
                        MarbleInlineButton(title: "Cancel council", role: .destructive) {
                            confirmingCancel = true
                        }
                    }
                }
                .disabled(actionInFlight)
            }
            if let error = store.councilsError {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.problem)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .marbleCard()
        .accessibilityElement(children: .contain)
        .sheet(isPresented: $showingOverrule) {
            MarbleCouncilOverruleSheet(council: council)
        }
        .confirmationDialog(
            "Cancel this council?",
            isPresented: $confirmingCancel,
            titleVisibility: .visible
        ) {
            Button("Cancel council", role: .destructive) {
                actionInFlight = true
                Task {
                    _ = await store.cancelCouncil(council)
                    actionInFlight = false
                }
            }
            Button("Keep council", role: .cancel) {}
        }
    }

    private var metadata: String {
        var parts: [String] = []
        if !council.members.isEmpty {
            parts.append(council.members.map(name).joined(separator: ", "))
        }
        if !council.chair.isEmpty {
            parts.append("chair \(name(council.chair))")
        }
        if council.createdAt > 0 {
            parts.append(Date(timeIntervalSince1970: TimeInterval(council.createdAt) / 1000)
                .formatted(.relative(presentation: .named)))
        }
        return parts.joined(separator: " · ")
    }

    private var openProgress: String {
        var parts: [String] = []
        if !council.proposals.isEmpty {
            parts.append(council.proposals.count == 1 ? "1 proposal" : "\(council.proposals.count) proposals")
        }
        if !council.critiques.isEmpty {
            parts.append(council.critiques.count == 1 ? "1 critique" : "\(council.critiques.count) critiques")
        }
        if !council.votes.isEmpty {
            parts.append(council.votes.count == 1 ? "1 vote" : "\(council.votes.count) votes")
        }
        return parts.isEmpty ? "Council is gathering proposals." : parts.joined(separator: " · ") + "; no votes yet."
    }

    private var voteTally: String {
        var counts: [Int: Int] = [:]
        for vote in council.votes { counts[vote.option, default: 0] += 1 }
        return counts.keys.sorted().map { option in
            let count = counts[option] ?? 0
            return "\(proposalLabel(option)): \(count)"
        }.joined(separator: " · ")
    }

    private var budgetLine: String? {
        let usedTokens = council.spent?.totalTokens ?? 0
        let maxTokens = council.budget?.maxTokens ?? 0
        let maxTurns = council.budget?.maxTurns ?? 0
        guard usedTokens > 0 || maxTokens > 0 || maxTurns > 0 else { return nil }
        var parts: [String] = []
        if maxTokens > 0 {
            parts.append("\(wave4TokenCount(usedTokens)) of \(wave4TokenCount(maxTokens)) tokens spent")
        } else if usedTokens > 0 {
            parts.append("\(wave4TokenCount(usedTokens)) tokens spent")
        }
        if maxTurns > 0 {
            parts.append("turn cap \(maxTurns)")
        }
        return parts.joined(separator: " · ")
    }

    private var phaseColor: Color {
        switch council.phase {
        case "done": return MarbleTheme.ready
        case "cancelled": return .secondary
        case "decide": return MarbleTheme.tint
        default: return MarbleTheme.waiting
        }
    }

    private func proposalLabel(_ option: Int) -> String {
        guard council.proposals.indices.contains(option) else { return "Option \(option + 1)" }
        return "Option \(option + 1) · \(name(council.proposals[option].marble))"
    }

    private func name(_ id: String) -> String {
        guard !id.isEmpty else { return "Marble" }
        return store.prism.marbles.first { $0.id == id }?.name ?? (id == "marble" ? "Marble" : id.capitalized)
    }
}

private struct MarbleCouncilOverruleSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let council: MarbleCouncil
    @State private var decision: String
    @State private var saving = false

    init(council: MarbleCouncil) {
        self.council = council
        _decision = State(initialValue: council.decision?.text ?? "")
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text(council.question.isEmpty ? "Council decision" : council.question)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    TextField("Owner decision", text: $decision, axis: .vertical)
                        .lineLimit(3...8)
                    if let error = store.councilsError {
                        Text(error)
                            .font(.caption)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                } footer: {
                    Text("Your decision replaces the council decision on the inline card and in the shared record.")
                }
                .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle("Overrule council")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        saving = true
                        Task {
                            let success = await store.overruleCouncil(council, decision: decision)
                            saving = false
                            if success { dismiss() }
                        }
                    }
                    .disabled(decision.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || saving)
                }
            }
        }
    }
}

/// Team board rows for a task detail. The board is intentionally editable on
/// iOS because the owner can redirect work from away from the machine.
struct MarbleTeamBoardSection: View {
    @EnvironmentObject private var store: MarbleStore
    let task: MarbleTask
    @State private var addingItem = false
    @State private var editingItem: MarbleTeamBoardItem?

    private var board: MarbleTeamBoard? { store.teamBoard(for: task.id) }

    var body: some View {
        Section {
            if store.teamBoardIsLoading(task.id) && board == nil {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Loading team board…")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            } else if let error = store.teamBoardError(for: task.id) {
                VStack(alignment: .leading, spacing: 8) {
                    Label(error, systemImage: "exclamationmark.triangle")
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.problem)
                    Button("Retry") { Task { await store.loadTeamBoard(taskId: task.id) } }
                }
            } else if let board, !board.items.isEmpty {
                ForEach(board.items) { item in
                    Button {
                        editingItem = item
                    } label: {
                        MarbleTeamBoardItemRow(item: item)
                    }
                    .buttonStyle(.plain)
                }
            } else {
                Text("No team board items yet.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Button {
                addingItem = true
            } label: {
                Label("Add board item", systemImage: "plus")
            }
        } header: {
            MarbleSectionHeader("Team board")
        } footer: {
            Text("Each item has one owner. Handoff notes tell the next owner what is done, what is next, and which files matter.")
        }
        .marbleRowBackground()
        .task(id: task.id) {
            await store.loadTeamBoard(taskId: task.id)
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(6))
                guard !Task.isCancelled else { return }
                await store.loadTeamBoard(taskId: task.id)
            }
        }
        .sheet(isPresented: $addingItem) {
            MarbleTeamBoardAddItemSheet(taskId: task.id)
        }
        .sheet(item: $editingItem) { item in
            MarbleTeamBoardItemSheet(taskId: task.id, item: item)
        }
    }
}

private struct MarbleTeamBoardItemRow: View {
    @EnvironmentObject private var store: MarbleStore
    let item: MarbleTeamBoardItem

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: teamBoardStatusIcon(item.status))
                .foregroundStyle(teamBoardStatusColor(item.status))
                .frame(width: 20)
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline) {
                    Text(item.title.isEmpty ? item.id : item.title)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 8)
                    Text(item.status.replacingOccurrences(of: "_", with: " ").capitalized)
                        .font(.caption)
                        .foregroundStyle(teamBoardStatusColor(item.status))
                }
                Text("Owner: \(ownerName)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if !item.blockedOn.isEmpty {
                    Text("Blocked on \(item.blockedOn)")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.problem)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if let note = item.handoffNote, !note.done.isEmpty || !note.next.isEmpty || !note.files.isEmpty {
                    VStack(alignment: .leading, spacing: 2) {
                        if !note.done.isEmpty { Text("Done: \(note.done)") }
                        if !note.next.isEmpty { Text("Next: \(note.next)") }
                        if !note.files.isEmpty { Text("Files: \(note.files.joined(separator: ", "))") }
                    }
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .padding(.vertical, 2)
    }

    private var ownerName: String {
        store.prism.marbles.first { $0.id == item.ownerMarbleId }?.name
            ?? (item.ownerMarbleId.isEmpty || item.ownerMarbleId == "marble" ? "Marble" : item.ownerMarbleId.capitalized)
    }
}

private struct MarbleTeamBoardAddItemSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let taskId: String
    @State private var ownerMarbleId = "marble"
    @State private var title = ""
    @State private var saving = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("Owner", selection: $ownerMarbleId) {
                        ForEach(ownerOptions, id: \.self) { owner in
                            Text(ownerName(owner)).tag(owner)
                        }
                    }
                    TextField("Item title", text: $title, axis: .vertical)
                        .lineLimit(2...5)
                    if let error = store.teamBoardError(for: taskId) {
                        Text(error)
                            .font(.caption)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                } footer: {
                    Text("The assigned marble can update the item and leave a handoff note for the next owner.")
                }
                .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle("Add board item")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Add") {
                        saving = true
                        Task {
                            let success = await store.createTeamBoardItem(
                                taskId: taskId,
                                ownerMarbleId: ownerMarbleId,
                                title: title
                            )
                            saving = false
                            if success { dismiss() }
                        }
                    }
                    .disabled(title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || saving)
                }
            }
        }
    }

    private var ownerOptions: [String] {
        var ids = ["marble"]
        for id in store.prism.marbles.map(\.id) where !ids.contains(id) {
            ids.append(id)
        }
        return ids
    }

    private func ownerName(_ id: String) -> String {
        store.prism.marbles.first { $0.id == id }?.name ?? (id == "marble" ? "Marble" : id.capitalized)
    }
}

private struct MarbleTeamBoardItemSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let taskId: String
    let item: MarbleTeamBoardItem
    @State private var status: String
    @State private var done: String
    @State private var next: String
    @State private var filesText: String
    @State private var saving = false

    private static let statuses = ["queued", "running", "blocked", "succeeded", "failed", "cancelled"]

    init(taskId: String, item: MarbleTeamBoardItem) {
        self.taskId = taskId
        self.item = item
        _status = State(initialValue: item.status)
        _done = State(initialValue: item.handoffNote?.done ?? "")
        _next = State(initialValue: item.handoffNote?.next ?? "")
        _filesText = State(initialValue: item.handoffNote?.files.joined(separator: "\n") ?? "")
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text(item.title)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    Picker("Status", selection: $status) {
                        ForEach(Self.statuses, id: \.self) { option in
                            Text(option.capitalized).tag(option)
                        }
                    }
                    if !item.blockedOn.isEmpty {
                        LabeledContent("Blocked on", value: item.blockedOn)
                    }
                    if let error = store.teamBoardError(for: taskId) {
                        Text(error)
                            .font(.caption)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                } header: {
                    MarbleSectionHeader("Item")
                }
                .marbleRowBackground()

                Section {
                    TextField("What is done?", text: $done, axis: .vertical)
                        .lineLimit(2...6)
                    TextField("What is next?", text: $next, axis: .vertical)
                        .lineLimit(2...6)
                    TextField("Files, one per line", text: $filesText, axis: .vertical)
                        .lineLimit(2...8)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                } header: {
                    MarbleSectionHeader("Handoff note")
                } footer: {
                    Text("Leave the note empty to clear it when the item no longer needs a handoff.")
                }
                .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle("Board item")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { save() }
                        .disabled(saving)
                }
            }
        }
    }

    private func save() {
        saving = true
        let files = filesText
            .split(separator: "\n")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let hasHandoff = !done.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !next.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !files.isEmpty
        let note: MarbleTeamHandoffNote?
        if hasHandoff {
            note = MarbleTeamHandoffNote(
                done: done.trimmingCharacters(in: .whitespacesAndNewlines),
                next: next.trimmingCharacters(in: .whitespacesAndNewlines),
                files: files
            )
        } else {
            note = item.handoffNote == nil ? nil : MarbleTeamHandoffNote()
        }
        Task {
            let success = await store.updateTeamBoardItem(
                taskId: taskId,
                itemId: item.id,
                status: status,
                handoffNote: note
            )
            saving = false
            if success { dismiss() }
        }
    }
}

/// Learning surface linked from Memory. It exposes the digest, proposed and
/// active rules, provenance, undo, drafts, outcomes, and the manual
/// consolidation trigger required by the contract.
struct MarbleLearningView: View {
    var marbleId: String? = nil
    @EnvironmentObject private var store: MarbleStore
    @State private var statusFilter = "all"
    @State private var runningDream = false
    @State private var dreamStarted = false

    private let statusOptions = ["all", "proposed", "active", "retired", "rejected"]

    private var scopedRules: [MarbleLearnedRule] {
        guard let marbleId, !marbleId.isEmpty else { return store.learnedRules }
        return store.learnedRules.filter { rule in
            rule.scope == "marble:\(marbleId)" || !rule.scope.hasPrefix("marble:")
        }
    }

    private var filteredRules: [MarbleLearnedRule] {
        guard statusFilter != "all" else { return scopedRules }
        return scopedRules.filter { $0.status == statusFilter }
    }

    private var digestRules: [MarbleLearnedRule] {
        guard let digest = store.learningDigest else { return [] }
        guard let marbleId, !marbleId.isEmpty else { return digest.proposedRules }
        return digest.proposedRules.filter { rule in
            rule.scope == "marble:\(marbleId)" || !rule.scope.hasPrefix("marble:")
        }
    }

    private var visibleSkillDrafts: [MarbleSkill] {
        guard let drafts = store.learningDigest?.skillDrafts else { return [] }
        guard let marbleId, !marbleId.isEmpty else { return drafts }
        return drafts.filter {
            $0.owner.isEmpty || $0.owner == marbleId || $0.sharedWith.contains(marbleId)
        }
    }

    private var visibleOutcomes: [MarbleTaskOutcome] {
        guard let marbleId, !marbleId.isEmpty else { return store.learningOutcomes }
        return store.learningOutcomes.filter { $0.marble == marbleId }
    }

    var body: some View {
        List {
            if let error = store.learningError {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                        Button("Retry") { Task { await store.loadLearning() } }
                    }
                }
                .marbleRowBackground()
            }

            Section {
                if store.learningLoading && store.learningDigest == nil {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading learning…")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                } else if let digest = store.learningDigest {
                    if digest.generatedAt > 0 {
                        Text(Date(timeIntervalSince1970: TimeInterval(digest.generatedAt) / 1000).formatted(date: .abbreviated, time: .shortened))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Text(digest.text.isEmpty ? "No digest text yet." : digest.text)
                        .font(.subheadline)
                        .foregroundStyle(MarbleTheme.ink)
                        .fixedSize(horizontal: false, vertical: true)
                    if !digestRules.isEmpty {
                        Text("\(digestRules.count) proposed rule\(digestRules.count == 1 ? "" : "s") from the latest consolidation.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        ForEach(digestRules) { rule in
                            MarbleLearnedRuleRow(rule: rule)
                        }
                    }
                } else if store.learningLoaded {
                    Text("No learning digest yet.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                Button {
                    runningDream = true
                    dreamStarted = false
                    Task {
                        let taskId = await store.runLearningDream()
                        runningDream = false
                        dreamStarted = taskId != nil
                    }
                } label: {
                    HStack(spacing: 8) {
                        if runningDream { ProgressView().controlSize(.small) }
                        Text(runningDream ? "Starting consolidation…" : "Run consolidation now")
                    }
                }
                .disabled(runningDream)
                if dreamStarted {
                    Text("Consolidation is running on the host. New rules appear here when it finishes.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            } header: {
                MarbleSectionHeader("Digest")
            } footer: {
                Text("Rules never grant permissions. Inferred rules stay proposed until policy or the owner activates them.")
            }
            .marbleRowBackground()

            Section {
                Picker("Status", selection: $statusFilter) {
                    ForEach(statusOptions, id: \.self) { option in
                        Text(option.capitalized).tag(option)
                    }
                }
                .pickerStyle(.menu)
                if store.learningLoading && store.learnedRules.isEmpty {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading rules…")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                } else if filteredRules.isEmpty {
                    Text(statusFilter == "all" ? "No learned rules yet." : "No \(statusFilter) rules.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(filteredRules) { rule in
                        MarbleLearnedRuleRow(rule: rule)
                    }
                }
            } header: {
                MarbleSectionHeader("Learned rules")
            }
            .marbleRowBackground()

            if !visibleSkillDrafts.isEmpty {
                Section {
                    ForEach(visibleSkillDrafts) { skill in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(skill.name)
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(MarbleTheme.ink)
                            Text(MarbleMarkdownView.inline(skill.whenToUse))
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true)
                            if !skill.steps.isEmpty {
                                Text("\(skill.steps.count) step\(skill.steps.count == 1 ? "" : "s")")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .padding(.vertical, 2)
                    }
                } header: {
                    MarbleSectionHeader("Skill drafts")
                } footer: {
                    Text("Drafts are proposed procedures; they are not active skills until saved through Memory.")
                }
                .marbleRowBackground()
            }

            Section {
                if visibleOutcomes.isEmpty {
                    Text("No task outcomes yet.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(visibleOutcomes) { outcome in
                        MarbleTaskOutcomeRow(outcome: outcome)
                    }
                }
            } header: {
                MarbleSectionHeader("Recent outcomes")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Learning")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            await store.loadLearning()
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(15))
                guard !Task.isCancelled else { return }
                await store.loadLearning()
            }
        }
        .refreshable { await store.loadLearning() }
    }
}

private struct MarbleLearnedRuleRow: View {
    @EnvironmentObject private var store: MarbleStore
    let rule: MarbleLearnedRule
    @State private var provenanceExpanded = false
    @State private var actionInFlight = false

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(rule.kind.replacingOccurrences(of: "_", with: " ").capitalized)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Spacer(minLength: 8)
                Text(rule.status.capitalized)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(rule.status == "active" ? MarbleTheme.ready : rule.status == "proposed" ? MarbleTheme.waiting : .secondary)
            }
            Text(rule.text)
                .font(.subheadline)
                .foregroundStyle(MarbleTheme.ink)
                .fixedSize(horizontal: false, vertical: true)
            Text(metadata)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if !rule.contradictedBy.isEmpty {
                Text("Contradicted by \(rule.contradictedBy.count) rule\(rule.contradictedBy.count == 1 ? "" : "s")")
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.problem)
            }
            if !rule.provenance.isEmpty {
                DisclosureGroup(isExpanded: $provenanceExpanded) {
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(rule.provenance) { item in
                            VStack(alignment: .leading, spacing: 2) {
                                if item.at > 0 {
                                    Text(Date(timeIntervalSince1970: TimeInterval(item.at) / 1000).formatted(date: .abbreviated, time: .shortened))
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Text(item.quote)
                                    .font(.caption)
                                    .foregroundStyle(MarbleTheme.ink)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    .padding(.top, 5)
                } label: {
                    Text("Why Marble learned this")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(MarbleTheme.ink)
                }
            }
            MarbleAdaptiveRow {
                if rule.status == "proposed" {
                    MarbleInlineButton(title: "Activate", prominent: true) {
                        perform { await store.setLearnedRuleStatus(id: rule.id, status: "active") }
                    }
                    MarbleInlineButton(title: "Reject", role: .destructive) {
                        perform { await store.setLearnedRuleStatus(id: rule.id, status: "rejected") }
                    }
                } else if rule.status == "active" {
                    MarbleInlineButton(title: "Undo", role: .destructive) {
                        perform { await store.undoLearnedRule(id: rule.id) }
                    }
                    MarbleInlineButton(title: "Retire") {
                        perform { await store.setLearnedRuleStatus(id: rule.id, status: "retired") }
                    }
                } else {
                    MarbleInlineButton(title: "Activate") {
                        perform { await store.setLearnedRuleStatus(id: rule.id, status: "active") }
                    }
                }
            }
            .disabled(actionInFlight)
        }
        .padding(.vertical, 3)
    }

    private var metadata: String {
        var parts = [
            "scope \(rule.scope)",
            rule.source.replacingOccurrences(of: "_", with: " "),
            "\(Int((rule.confidence * 100).rounded()))% confidence",
        ]
        if rule.uses > 0 { parts.append("\(rule.uses) use\(rule.uses == 1 ? "" : "s")") }
        if rule.lastAppliedAt > 0 {
            parts.append("applied \(Date(timeIntervalSince1970: TimeInterval(rule.lastAppliedAt) / 1000).formatted(.relative(presentation: .named)))")
        }
        return parts.joined(separator: " · ")
    }

    private func perform(_ operation: @escaping () async -> Bool) {
        actionInFlight = true
        Task {
            _ = await operation()
            actionInFlight = false
        }
    }
}

private struct MarbleTaskOutcomeRow: View {
    @EnvironmentObject private var store: MarbleStore
    let outcome: MarbleTaskOutcome

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline) {
                Text(outcome.result.capitalized)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(resultColor)
                Spacer()
                if outcome.createdAt > 0 {
                    Text(Date(timeIntervalSince1970: TimeInterval(outcome.createdAt) / 1000).formatted(.relative(presentation: .named)))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            Text(taskTitle.isEmpty ? name(outcome.marble) : "\(name(outcome.marble)) · \(taskTitle)")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if let signals = outcome.signals {
                Text(signalSummary(signals))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(.vertical, 2)
    }

    private var taskTitle: String {
        (store.boardTasks + store.state.tasks).first { $0.id == outcome.taskId }?.displayTitle ?? ""
    }

    private var resultColor: Color {
        switch outcome.result {
        case "success": return MarbleTheme.ready
        case "failed", "abandoned": return MarbleTheme.problem
        default: return MarbleTheme.waiting
        }
    }

    private func signalSummary(_ signals: MarbleTaskOutcomeSignals) -> String {
        var parts: [String] = []
        if signals.durationMs >= 1000 {
            parts.append("\(signals.durationMs / 1000)s")
        } else if signals.durationMs > 0 {
            parts.append("\(signals.durationMs)ms")
        }
        if signals.tokens > 0 { parts.append("\(wave4TokenCount(signals.tokens)) tokens") }
        if signals.retries > 0 { parts.append("\(signals.retries) retr\(signals.retries == 1 ? "y" : "ies")") }
        if signals.approvalsDenied > 0 { parts.append("\(signals.approvalsDenied) denied") }
        if signals.redoRequested { parts.append("redo requested") }
        if signals.ownerFrustration > 0 { parts.append("\(Int((signals.ownerFrustration * 100).rounded()))% frustration") }
        return parts.isEmpty ? "No negative signals" : parts.joined(separator: " · ")
    }

    private func name(_ id: String) -> String {
        store.prism.marbles.first { $0.id == id }?.name ?? (id == "marble" || id.isEmpty ? "Marble" : id.capitalized)
    }
}

private func teamBoardStatusIcon(_ status: String) -> String {
    switch status {
    case "queued": return "clock"
    case "running": return "play.circle.fill"
    case "blocked": return "exclamationmark.octagon"
    case "succeeded", "completed": return "checkmark.circle.fill"
    case "failed": return "xmark.circle.fill"
    case "cancelled": return "slash.circle"
    default: return "circle"
    }
}

private func teamBoardStatusColor(_ status: String) -> Color {
    switch status {
    case "running": return MarbleTheme.tint
    case "queued": return MarbleTheme.waiting
    case "blocked", "failed": return MarbleTheme.problem
    case "succeeded", "completed": return MarbleTheme.ready
    default: return .secondary
    }
}

private func wave4TokenCount(_ value: UInt64) -> String {
    if value >= 1_000_000 { return String(format: "%.1fM", Double(value) / 1_000_000) }
    if value >= 1_000 { return String(format: "%.1fk", Double(value) / 1_000) }
    return "\(value)"
}
