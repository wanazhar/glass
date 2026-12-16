import Foundation
import SwiftUI

private enum MarbleTaskBoardFilter: String, CaseIterable, Identifiable {
    case active, finished, all

    var id: String { rawValue }

    var title: String {
        switch self {
        case .active: return "Active"
        case .finished: return "Finished"
        case .all: return "All"
        }
    }

    func includes(_ task: MarbleTask) -> Bool {
        switch self {
        case .active: return task.isActive
        case .finished: return task.isFinished
        case .all: return true
        }
    }
}

struct TaskBoardView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var filter: MarbleTaskBoardFilter = .active
    @State private var steeringTask: MarbleTask?
    @State private var steeringWorker: MarbleWorker?
    @State private var creatingTask = false

    private var visibleTasks: [MarbleTask] {
        store.boardTasks.filter(filter.includes)
    }

    private var visibleWorkers: [MarbleWorker] {
        switch filter {
        case .active: return store.boardWorkers.filter(\.isActive)
        case .finished: return store.boardWorkers.filter { !$0.isActive }
        case .all: return store.boardWorkers
        }
    }

    var body: some View {
        List {
            if let error = store.boardError {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                        Button("Reload tasks") {
                            Task { await store.loadTaskBoard() }
                        }
                    }
                }
                .marbleRowBackground()
            }

            Section {
                Picker("Task filter", selection: $filter) {
                    ForEach(MarbleTaskBoardFilter.allCases) { option in
                        Text(option.title).tag(option)
                    }
                }
                .pickerStyle(.segmented)
            }
            .marbleRowBackground()

            if !visibleWorkers.isEmpty {
                Section {
                    ForEach(visibleWorkers) { worker in
                        workerRow(worker)
                    }
                } header: {
                    MarbleSectionHeader("Workers")
                }
                .marbleRowBackground()
            }

            Section {
                if store.boardLoading && store.boardTasks.isEmpty {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading tasks…")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                } else if visibleTasks.isEmpty {
                    Text(emptyMessage)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(visibleTasks) { task in
                        NavigationLink {
                            TaskDetailView(taskID: task.id, fallback: task)
                        } label: {
                            TaskRow(task: task)
                        }
                    }
                }
            } header: {
                MarbleSectionHeader("Tasks")
            } footer: {
                if !visibleTasks.isEmpty {
                    Text("Open a task to steer, retry, cancel, inspect items, or jump to its chat.")
                }
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Task board")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if store.boardTaskRoutesAvailable {
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        creatingTask = true
                    } label: {
                        Image(systemName: "plus")
                    }
                    .accessibilityLabel("New task")
                }
            }
        }
        .task { await store.loadTaskBoard() }
        .refreshable { await store.loadTaskBoard() }
        .sheet(item: $steeringTask) { task in
            MarbleBoardSteerSheet(
                title: "Steer task",
                subject: task.displayTitle,
                placeholder: "New instruction"
            ) { message in
                await store.steerBoardTask(task, message: message)
            }
        }
        .sheet(item: $steeringWorker) { worker in
            MarbleBoardSteerSheet(
                title: "Steer worker",
                subject: workerTitle(worker),
                placeholder: "New instruction"
            ) { message in
                await store.steerBoardWorker(worker, message: message)
            }
        }
        .sheet(isPresented: $creatingTask) {
            NewTaskSheet()
        }
    }

    private var emptyMessage: String {
        switch filter {
        case .active: return "No active tasks."
        case .finished: return "No finished tasks."
        case .all: return "No tasks reported by this host."
        }
    }

    @ViewBuilder
    private func workerRow(_ worker: MarbleWorker) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Image(systemName: workerIcon(worker))
                    .foregroundStyle(statusColor(worker.status))
                    .frame(width: 20)
                VStack(alignment: .leading, spacing: 3) {
                    Text(workerTitle(worker))
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(MarbleTheme.ink)
                    Text(workerDetail(worker))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
                Spacer()
                Text(worker.status.capitalized)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(statusColor(worker.status))
            }
            if !worker.lastError.isEmpty {
                Text(worker.lastError)
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.problem)
                    .fixedSize(horizontal: false, vertical: true)
            }
            MarbleAdaptiveRow {
                MarbleInlineButton(title: "Steer") { steeringWorker = worker }
                if worker.isActive {
                    MarbleInlineButton(title: "Stop", role: .destructive) {
                        Task { await store.stopBoardWorker(worker) }
                    }
                }
            }
        }
        .padding(.vertical, 3)
    }

    private func workerTitle(_ worker: MarbleWorker) -> String {
        let owner = store.prism.marbles.first { $0.id == worker.marbleId }?.name
            ?? (worker.marbleId.isEmpty ? "Marble" : worker.marbleId)
        let kind = worker.kind.isEmpty ? "Worker" : worker.kind.capitalized
        return "\(owner) · \(kind)"
    }

    private func workerDetail(_ worker: MarbleWorker) -> String {
        var parts: [String] = []
        if !worker.taskIds.isEmpty {
            parts.append(worker.taskIds.count == 1 ? "1 task" : "\(worker.taskIds.count) tasks")
        }
        if worker.updatedAt > 0 {
            parts.append("updated \(marbleBoardDate(worker.updatedAt).formatted(.relative(presentation: .named)))")
        }
        return parts.isEmpty ? "No task assigned" : parts.joined(separator: " · ")
    }

    private func workerIcon(_ worker: MarbleWorker) -> String {
        switch worker.kind {
        case "lead": return "person.crop.circle.badge.checkmark"
        case "pebble": return "circle.hexagongrid"
        case "subagent": return "person.2"
        case "delegate": return "arrow.triangle.branch"
        default: return "person.crop.circle"
        }
    }
}

private struct TaskRow: View {
    @EnvironmentObject private var store: MarbleStore
    let task: MarbleTask

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: statusIcon(task.status))
                .foregroundStyle(statusColor(task.status))
                .frame(width: 20)
            VStack(alignment: .leading, spacing: 3) {
                Text(task.displayTitle)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(2)
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                if let progress = task.progress, progress.total > 0 {
                    ProgressView(value: Double(progress.completed), total: Double(max(progress.total, 1)))
                        .tint(statusColor(task.status))
                    if !progress.message.isEmpty {
                        Text(progress.message)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
            Spacer(minLength: 4)
            Text(task.status.capitalized)
                .font(.caption.weight(.medium))
                .foregroundStyle(statusColor(task.status))
        }
        .padding(.vertical, 3)
    }

    private var detail: String {
        var parts: [String] = []
        let owner = task.ownerId
        if !owner.isEmpty {
            parts.append(store.prism.marbles.first { $0.id == owner }?.name ?? owner)
        }
        if !task.kind.isEmpty { parts.append(task.kind.replacingOccurrences(of: "_", with: " ")) }
        if !task.items.isEmpty { parts.append(task.items.count == 1 ? "1 item" : "\(task.items.count) items") }
        if task.sortDate > 0 {
            parts.append(marbleBoardDate(task.sortDate).formatted(.relative(presentation: .named)))
        }
        return parts.joined(separator: " · ")
    }
}

private struct TaskDetailView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    let taskID: String
    let fallback: MarbleTask
    @State private var steering = false
    @State private var actionRunning = false

    private var task: MarbleTask {
        store.boardTasks.first { $0.id == taskID } ?? fallback
    }

    var body: some View {
        Form {
            Section {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .firstTextBaseline) {
                        Text(task.displayTitle)
                            .font(.headline)
                            .foregroundStyle(MarbleTheme.ink)
                        Spacer()
                        Label(task.status.capitalized, systemImage: statusIcon(task.status))
                            .font(.caption.weight(.medium))
                            .foregroundStyle(statusColor(task.status))
                    }
                    if !task.prompt.isEmpty && task.prompt != task.title {
                        Text(task.prompt)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    if let progress = task.progress {
                        if progress.total > 0 {
                            ProgressView(value: Double(progress.completed), total: Double(max(progress.total, 1)))
                                .tint(statusColor(task.status))
                        }
                        if !progress.message.isEmpty {
                            Text(progress.message)
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                    if !task.error.isEmpty {
                        Text(task.error)
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(.vertical, 2)
            }
            .marbleRowBackground()

            Section {
                LabeledContent("Agent", value: ownerName)
                if !task.kind.isEmpty { LabeledContent("Kind", value: task.kind.replacingOccurrences(of: "_", with: " ").capitalized) }
                if !task.conversationId.isEmpty { LabeledContent("Chat", value: canOpenChat ? conversationTitle : "Internal session") }
                if let workerId = task.workerId, !workerId.isEmpty { LabeledContent("Worker", value: workerId) }
                if task.createdAt > 0 { LabeledContent("Created", value: marbleBoardDate(task.createdAt).formatted(date: .abbreviated, time: .shortened)) }
                if task.startedAt > 0 { LabeledContent("Started", value: marbleBoardDate(task.startedAt).formatted(date: .abbreviated, time: .shortened)) }
                if task.finishedAt > 0 { LabeledContent("Finished", value: marbleBoardDate(task.finishedAt).formatted(date: .abbreviated, time: .shortened)) }
            } header: {
                MarbleSectionHeader("Details")
            }
            .marbleRowBackground()

            if !task.items.isEmpty {
                Section {
                    ForEach(task.items) { item in
                        HStack(alignment: .firstTextBaseline, spacing: 10) {
                            Image(systemName: statusIcon(item.status))
                                .foregroundStyle(statusColor(item.status))
                                .frame(width: 18)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(item.title.isEmpty ? item.id : item.title)
                                    .font(.subheadline)
                                    .foregroundStyle(MarbleTheme.ink)
                                if !item.message.isEmpty {
                                    Text(item.message)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            Spacer()
                            Text(item.status.capitalized)
                                .font(.caption)
                                .foregroundStyle(statusColor(item.status))
                        }
                    }
                } header: {
                    MarbleSectionHeader("Items")
                }
                .marbleRowBackground()
            }

            MarbleTeamBoardSection(task: task)

            if let usage = task.usage {
                Section {
                    LabeledContent("Input tokens", value: marbleTokenCount(usage.inputTokens))
                    LabeledContent("Output tokens", value: marbleTokenCount(usage.outputTokens))
                    if usage.cachedInputTokens > 0 { LabeledContent("Cached input", value: marbleTokenCount(usage.cachedInputTokens)) }
                    if usage.reasoningTokens > 0 { LabeledContent("Reasoning", value: marbleTokenCount(usage.reasoningTokens)) }
                    LabeledContent("Total", value: marbleTokenCount(usage.totalTokens))
                    if usage.costMicros > 0 { LabeledContent("Cost", value: marbleCost(usage.costMicros)) }
                } header: {
                    MarbleSectionHeader("Usage")
                }
                .marbleRowBackground()
            }

            Section {
                if canOpenChat {
                    Button {
                        navigation.openConversation(task.conversationId)
                    } label: {
                        Label("Open chat", systemImage: "arrow.up.right.square")
                    }
                }
                if task.isActive {
                    if store.boardTaskRoutesAvailable {
                        Button {
                            steering = true
                        } label: {
                            Label("Steer task", systemImage: "text.bubble")
                        }
                    }
                    Button(role: .destructive) {
                        run { await store.cancelBoardTask(task) }
                    } label: {
                        Label("Cancel task", systemImage: "xmark.circle")
                    }
                } else if store.boardTaskRoutesAvailable && ["failed", "cancelled", "interrupted", "stopped"].contains(task.status) {
                    Button {
                        run { await store.retryBoardTask(task) }
                    } label: {
                        Label("Retry task", systemImage: "arrow.clockwise")
                    }
                    Button {
                        steering = true
                    } label: {
                        Label("Steer task", systemImage: "text.bubble")
                    }
                }
            } header: {
                MarbleSectionHeader("Actions")
            }
            .marbleRowBackground()
            .disabled(actionRunning)
        }
        .marbleFormBackground()
        .navigationTitle("Task")
        .navigationBarTitleDisplayMode(.inline)
        .task { await store.loadTaskBoard() }
        .sheet(isPresented: $steering) {
            MarbleBoardSteerSheet(
                title: "Steer task",
                subject: task.displayTitle,
                placeholder: "New instruction"
            ) { message in
                await store.steerBoardTask(task, message: message)
            }
        }
    }

    private var ownerName: String {
        let owner = task.ownerId
        return store.prism.marbles.first { $0.id == owner }?.name ?? (owner.isEmpty ? "Marble" : owner)
    }

    private var conversationTitle: String {
        if task.conversationId == everyoneConversationId { return "Everyone" }
        return store.state.conversation(task.conversationId)?.displayTitle ?? task.conversationId
    }

    private var canOpenChat: Bool {
        guard !task.conversationId.isEmpty, !store.isDeletedConversation(task.conversationId) else { return false }
        if task.conversationId == everyoneConversationId { return true }
        guard let conversation = store.state.conversation(task.conversationId) else { return false }
        return !conversation.isInternalSession
    }

    private func run(_ operation: @escaping () async -> Bool) {
        guard !actionRunning else { return }
        actionRunning = true
        Task {
            _ = await operation()
            actionRunning = false
        }
    }
}

private struct MarbleBoardSteerSheet: View {
    @Environment(\.dismiss) private var dismiss
    let title: String
    let subject: String
    let placeholder: String
    let action: (String) async -> Bool
    @State private var message = ""
    @State private var saving = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text(subject)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    TextField(placeholder, text: $message, axis: .vertical)
                        .lineLimit(3...8)
                }
                .marbleRowBackground()
            }
            .marbleFormBackground()
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Send") {
                        let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard !trimmed.isEmpty, !saving else { return }
                        saving = true
                        Task {
                            let succeeded = await action(trimmed)
                            saving = false
                            if succeeded { dismiss() }
                        }
                    }
                    .disabled(message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || saving)
                }
            }
        }
        .marbleSheetSurface()
    }
}

private struct NewTaskSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var marbleId = "marble"
    @State private var conversationId = ""
    @State private var title = ""
    @State private var prompt = ""
    @State private var saving = false

    private var conversations: [MarbleConversation] {
        store.state.conversations.filter { conversation in
            guard !conversation.id.hasPrefix("everyone-session-"),
                  !conversation.id.hasPrefix("ticket-session-"),
                  !store.isDeletedConversation(conversation.id),
                  conversation.archived != true else { return false }
            if conversation.id == everyoneConversationId || conversation.groupId?.isEmpty == false { return true }
            let owner = conversation.marbleId
                ?? store.prism.marbles.first(where: { $0.conversationId == conversation.id })?.id
                ?? "marble"
            return owner == marbleId
        }
    }

    private var canSave: Bool {
        !conversationId.isEmpty
            && !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !saving
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    if store.prism.marbles.isEmpty {
                        Text("Marble")
                    } else {
                        Picker("Agent", selection: $marbleId) {
                            ForEach(store.prism.marbles) { marble in
                                Text(marble.name).tag(marble.id)
                            }
                        }
                    }
                    if conversations.isEmpty {
                        Text("No chat is available for a new task.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    } else {
                        Picker("Chat", selection: $conversationId) {
                            ForEach(conversations) { conversation in
                                Text(conversation.displayTitle).tag(conversation.id)
                            }
                        }
                    }
                }
                .marbleRowBackground()

                Section {
                    TextField("Title", text: $title)
                    TextField("What should Marble do?", text: $prompt, axis: .vertical)
                        .lineLimit(3...8)
                }
                .marbleRowBackground()

                if let error = store.boardError {
                    Section {
                        Text(error)
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                    .marbleRowBackground()
                }
            }
            .marbleFormBackground()
            .navigationTitle("New task")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Create") {
                        guard canSave else { return }
                        saving = true
                        Task {
                            let created = await store.createBoardTask(
                                marbleId: marbleId,
                                conversationId: conversationId,
                                title: title.trimmingCharacters(in: .whitespacesAndNewlines),
                                prompt: prompt.trimmingCharacters(in: .whitespacesAndNewlines),
                                kind: "job"
                            )
                            saving = false
                            if created != nil { dismiss() }
                        }
                    }
                    .disabled(!canSave)
                }
            }
            .onAppear(perform: chooseNewTaskDefaults)
            .onChange(of: marbleId) { chooseNewTaskDefaults() }
            .onChange(of: store.prism.marbles) { chooseNewTaskDefaults() }
            .onChange(of: store.state.conversations) { chooseNewTaskDefaults() }
        }
        .marbleSheetSurface()
    }

    private func chooseNewTaskDefaults() {
        if let first = store.prism.marbles.first, !store.prism.marbles.contains(where: { $0.id == marbleId }) {
            marbleId = first.id
        }
        if conversationId.isEmpty || !conversations.contains(where: { $0.id == conversationId }) {
            let direct = conversations.first {
                $0.id != everyoneConversationId && ($0.groupId ?? "").isEmpty
            }
            conversationId = direct?.id ?? conversations.first?.id ?? ""
        }
    }
}

private func statusIcon(_ status: String) -> String {
    switch status {
    case "queued": return "clock"
    case "running": return "play.circle.fill"
    case "waiting": return "pause.circle"
    case "blocked": return "exclamationmark.octagon"
    case "succeeded", "completed": return "checkmark.circle.fill"
    case "failed": return "xmark.circle.fill"
    case "cancelled": return "slash.circle"
    case "interrupted": return "pause.circle"
    case "stopped": return "stop.circle"
    case "idle": return "moon.circle"
    default: return "circle"
    }
}

private func statusColor(_ status: String) -> Color {
    switch status {
    case "running": return MarbleTheme.tint
    case "waiting", "queued": return MarbleTheme.waiting
    case "blocked", "failed": return MarbleTheme.problem
    case "succeeded", "completed": return MarbleTheme.ready
    case "interrupted": return MarbleTheme.waiting
    case "cancelled", "stopped", "idle": return .secondary
    default: return .secondary
    }
}

private func marbleBoardDate(_ raw: UInt64) -> Date {
    let seconds = raw >= 100_000_000_000 ? Double(raw) / 1_000 : Double(raw)
    return Date(timeIntervalSince1970: seconds)
}

private func marbleTokenCount(_ value: UInt64) -> String {
    if value >= 1_000_000 { return String(format: "%.1fM", Double(value) / 1_000_000) }
    if value >= 1_000 { return String(format: "%.1fk", Double(value) / 1_000) }
    return "\(value)"
}

private func marbleCost(_ micros: UInt64) -> String {
    String(format: "$%.4f", Double(micros) / 1_000_000)
}
