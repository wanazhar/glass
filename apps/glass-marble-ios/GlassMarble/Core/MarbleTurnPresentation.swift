import Foundation

enum MarbleRunReconciliation {
    static func hasFinalEntry(for taskID: String, in entries: [MarbleEntry]) -> Bool {
        !taskID.isEmpty && entries.contains {
            $0.taskId == taskID && $0.serverID != nil && ["assistant", "failure", "error"].contains($0.kind)
        }
    }

    static func isActive(_ task: MarbleTask, settled: Set<String>, entries: [MarbleEntry] = []) -> Bool {
        task.isRunning && !settled.contains(task.id) && !hasFinalEntry(for: task.id, in: entries)
    }
}

enum MarbleHumanActionReceipts {
    static let localPrefix = "local-human-action-receipt-"

    static func receiptId(kind: String, id: String) -> String {
        "\(localPrefix)\(kind)-\(id)"
    }

    /// Local compatibility receipts stand in only until a host persists the
    /// contract row. Once that durable row is visible, hide the local stand-in
    /// for the same request so the finished step appears exactly once.
    static func deduplicating(_ entries: [MarbleEntry]) -> [MarbleEntry] {
        let durable = entries.filter { entry in
            guard let action = entry.humanAction, action.isResolved else { return false }
            return !isLocalReceipt(entry)
        }
        guard !durable.isEmpty else { return entries }
        var turnCounts: [String: Int] = [:]
        for entry in durable {
            guard let key = turnKey(entry) else { continue }
            turnCounts[key, default: 0] += 1
        }
        return entries.filter { entry in
            guard isLocalReceipt(entry), let action = entry.humanAction, action.isResolved else { return true }
            let receiptIdentifiers = identifiers(action)
            return !durable.contains { candidate in
                guard let candidateAction = candidate.humanAction,
                      candidateAction.kind == action.kind,
                      candidate.threadId == entry.threadId else { return false }
                if !receiptIdentifiers.isDisjoint(with: identifiers(candidateAction)) { return true }
                guard let key = turnKey(entry), turnCounts[key] == 1 else { return false }
                return turnKey(candidate) == key
            }
        }
    }

    private static func isLocalReceipt(_ entry: MarbleEntry) -> Bool {
        entry.serverID?.hasPrefix(localPrefix) == true
            || entry.humanAction?.id.hasPrefix(localPrefix) == true
    }

    private static func identifiers(_ action: MarbleHumanAction) -> Set<String> {
        var values: Set<String> = [action.id]
        for key in [
            "id", "requestId", "approvalId", "callId", "toolCallId", "ticket",
            "humanInputRequestId", "humanInputId", "consentId", "memoryConsentId", "pruningId",
            "handoffId", "signInHandoffId", "oauthId", "draftId", "channelDraftId",
        ] {
            if let value = action.payload?.string([key]), !value.isEmpty {
                values.insert(value)
            }
        }
        return values
    }

    private static func turnKey(_ entry: MarbleEntry) -> String? {
        guard let action = entry.humanAction else { return nil }
        let explicitTurn = action.turnId ?? ""
        let turn = explicitTurn.isEmpty ? entry.taskId : explicitTurn
        guard !turn.isEmpty else { return nil }
        return "\(action.kind)\u{0}\(turn)"
    }
}

enum MarbleReplyReveal {
    static let interval: TimeInterval = 0.13
    static let maximumFrames = 10
    static let duration = interval * Double(maximumFrames)

    static func frames(for text: String) -> [String] {
        let words = text.indices.filter { index in
            !text[index].isWhitespace && (index == text.startIndex || text[text.index(before: index)].isWhitespace)
        }
        guard words.count > 1 else { return [text] }
        let stride = (words.count + maximumFrames - 1) / maximumFrames
        return Swift.stride(from: stride, to: words.count, by: stride).map { word in
            String(text[..<words[word]])
        } + [text]
    }
}

enum MarbleStreamingText {
    static func updating(_ current: String, for taskId: String, from event: MarbleEvent) -> String? {
        guard event.taskId == taskId else { return nil }
        switch event.kind {
        case "text":
            guard let delta = event.data.text, !delta.isEmpty else { return nil }
            return current + delta
        case "text_reset":
            return taskId.isEmpty || current.isEmpty ? nil : ""
        default:
            return nil
        }
    }
}

struct MarbleReplyNarration {
    struct Utterance {
        let taskId: String
        let text: String
        fileprivate let id: UUID
    }

    private enum State {
        case awaitingFinal(conversationId: String)
        case queued(UUID)
    }

    private var tasks: [String: State] = [:]

    static func isVisible(_ conversationId: String, selected: String?, rosterChat: String?) -> Bool {
        !conversationId.isEmpty && conversationId == (selected ?? rosterChat)
    }

    mutating func awaitFinal(taskId: String, conversationId: String) {
        guard !taskId.isEmpty, tasks[taskId] == nil else { return }
        tasks[taskId] = .awaitingFinal(conversationId: conversationId)
    }

    mutating func finalReply(_ entry: MarbleEntry) -> Utterance? {
        guard entry.kind == "assistant", entry.threadId == nil, !entry.text.isEmpty,
              case let .awaitingFinal(conversationId) = tasks[entry.taskId],
              entry.conversationId == conversationId else { return nil }
        let utterance = Utterance(taskId: entry.taskId, text: entry.text, id: UUID())
        tasks[entry.taskId] = .queued(utterance.id)
        return utterance
    }

    func isQueued(_ utterance: Utterance) -> Bool {
        guard case let .queued(id) = tasks[utterance.taskId] else { return false }
        return id == utterance.id
    }

    mutating func take(_ utterance: Utterance) -> Bool {
        guard isQueued(utterance) else { return false }
        cancel(taskId: utterance.taskId)
        return true
    }

    mutating func cancel(taskId: String) {
        tasks.removeValue(forKey: taskId)
    }
}

struct MarbleToolActivity: Identifiable, Equatable {
    enum Status: String {
        case running = "Running"
        case completed = "Done"
        case finished = "Finished"
        case failed = "Failed"
        case denied = "Denied"
        case stopped = "Stopped"
        case refused = "Not asked"
    }

    let id: String
    let name: String
    var taskID: String? = nil
    var query: String?
    var status: Status
    var callId: String? = nil
    var requestId: String? = nil
    var sender: String? = nil
    var entryIDs: [String: String] = [:]
    var threadId: String? = nil
    var sequence: UInt64 = 0
    var details: MarbleToolDetails? = nil
    var started: Date? = nil
    var ended: Date? = nil
    var pebbleTasks: [String] = []

    var isWebSearch: Bool { ["web_search", "web.search", "glass.web.search", "glass.browser.search"].contains(name) }
    var isBrowser: Bool { ["browser", "web_fetch", "web.fetch", "glass.web.fetch"].contains(name) }
    var isShell: Bool { ["bash", "shell", "exec", "terminal", "process"].contains(name) }
    var isSubagent: Bool { ["subagent", "run_subagent", "run_subagents"].contains(name) }

    var title: String {
        if status == .failed { return failureTitle }
        if status == .refused { return "Didn’t \(MarbleDecisionWords.action(tool: name).lowercased())" }
        if isWebSearch { return "Searched the web" }
        if isShell {
            let command = details?.command.isEmpty == false ? details?.command : query
            let words = command?.split(whereSeparator: \.isWhitespace) ?? []
            guard let executable = words.first else { return "Ran a shell command" }
            let verb = (String(executable) as NSString).lastPathComponent
            if verb == "ls",
               let path = words.dropFirst().first(where: { !$0.hasPrefix("-") }) {
                return "Listed \((String(path).trimmingCharacters(in: CharacterSet(charactersIn: "\"'")) as NSString).lastPathComponent)"
            }
            if verb == "ls" { return "Listed files" }
            return "Ran \(verb)"
        }
        if ["read", "glass.workspace.read"].contains(name), let query {
            return "Read \((query as NSString).lastPathComponent)"
        }
        if ["web_fetch", "web.fetch", "glass.web.fetch"].contains(name),
           let query, let host = URL(string: query)?.host {
            return "Opened \(host)"
        }
        return MarbleDecisionWords.action(tool: name)
    }

    private var failureTitle: String {
        if isWebSearch { return "Couldn’t search the web" }
        if isShell {
            let command = details?.command.isEmpty == false ? details?.command : query
            let executable = command?.split(whereSeparator: \.isWhitespace).first
                .map { (String($0) as NSString).lastPathComponent }
            return executable.map { "Couldn’t run \($0)" } ?? "Couldn’t run a shell command"
        }
        if ["read", "glass.workspace.read"].contains(name), let query {
            return "Couldn’t read \((query as NSString).lastPathComponent)"
        }
        if ["web_fetch", "web.fetch", "glass.web.fetch"].contains(name),
           let query, let host = URL(string: query)?.host {
            return "Couldn’t open \(host)"
        }
        let action = MarbleDecisionWords.action(tool: name)
        return "Couldn’t \(action.prefix(1).lowercased())\(action.dropFirst())"
    }

    /// The host stores transcript tool rows as "name · summary · status".
    /// Split on the outside separators so a query may itself contain one.
    static func fromTranscript(_ entry: MarbleEntry) -> Self? {
        guard entry.kind == "tool", let statusSeparator = entry.text.range(of: " · ", options: .backwards) else {
            return nil
        }
        let status: Status
        switch entry.text[statusSeparator.upperBound...] {
        case "ok": status = .completed
        case "running": status = .running
        case "failed": status = .failed
        case "denied": status = .denied
        case "stopped": status = .stopped
        case "refused": status = .refused
        case "finished": status = .finished
        default: return nil
        }
        let label = entry.text[..<statusSeparator.lowerBound]
        guard let summarySeparator = label.range(of: " · ") else {
            var tool = Self(id: entry.id, name: String(label), query: nil, status: status, details: entry.toolDetails)
            tool.taskID = entry.taskId
            tool.pebbleTasks = entry.toolDetails?.pebbleTasks ?? Self.pebbleTasks(from: entry.toolDetails?.command)
            tool.ended = MarbleMessageTime.date(entry.at)
            if let elapsed = entry.toolDetails?.elapsedMs, let ended = tool.ended {
                tool.started = ended.addingTimeInterval(-Double(elapsed) / 1_000)
            }
            return tool
        }
        var tool = Self(
            id: entry.id, name: String(label[..<summarySeparator.lowerBound]),
            query: String(label[summarySeparator.upperBound...]), status: status, details: entry.toolDetails
        )
        tool.taskID = entry.taskId
        tool.pebbleTasks = entry.toolDetails?.pebbleTasks ?? Self.pebbleTasks(from: entry.toolDetails?.command)
        tool.ended = MarbleMessageTime.date(entry.at)
        if let elapsed = entry.toolDetails?.elapsedMs, let ended = tool.ended {
            tool.started = ended.addingTimeInterval(-Double(elapsed) / 1_000)
        }
        return tool
    }

    static func pebbleTasks(from arguments: MarbleJSON?) -> [String] {
        guard case let .object(values)? = arguments else { return [] }
        for key in ["tasks", "items", "subtasks", "runs"] {
            guard case let .array(tasks)? = values[key] else { continue }
            let titles = tasks.compactMap { item -> String? in
                if case let .string(task) = item {
                    let trimmed = task.trimmingCharacters(in: .whitespacesAndNewlines)
                    return trimmed.isEmpty ? nil : trimmed
                }
                guard case let .object(fields) = item else { return nil }
                for field in ["task", "title", "prompt", "instruction"] {
                    guard case let .string(task)? = fields[field] else { continue }
                    let trimmed = task.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !trimmed.isEmpty { return trimmed }
                }
                return nil
            }
            if !titles.isEmpty { return titles }
        }
        for key in ["input", "arguments", "request", "params"] {
            if case let .object(nested)? = values[key] {
                let titles = pebbleTasks(from: .object(nested))
                if !titles.isEmpty { return titles }
            } else if case let .string(text)? = values[key],
                      let data = text.data(using: .utf8),
                      let json = try? JSONDecoder().decode(MarbleJSON.self, from: data) {
                let titles = pebbleTasks(from: json)
                if !titles.isEmpty { return titles }
            }
        }
        return []
    }

    private static func pebbleTasks(from command: String?) -> [String] {
        guard let command, let data = command.data(using: .utf8),
              let json = try? JSONDecoder().decode(MarbleJSON.self, from: data) else { return [] }
        return pebbleTasks(from: json)
    }

    static func apply(_ event: MarbleEvent, to calls: inout [Self]) {
        let name = event.data.tool ?? event.data.name
        let callId = event.data.callId
        let requestId = event.data.requestId
        let id = callId ?? requestId
        let index = calls.lastIndex {
            if let callId, let previous = $0.callId { return callId == previous }
            if let requestId, let previous = $0.requestId { return requestId == previous }
            return id == nil && event.kind == "tool_end" && $0.name == name && $0.status == .running
        }
        let row: Int
        if let index {
            row = index
        } else {
            guard let name else { return }
            row = calls.count
            calls.append(Self(id: id ?? String(event.sequence), name: name, query: nil,
                              status: .running, sequence: event.sequence))
        }
        calls[row].callId = callId ?? calls[row].callId
        calls[row].requestId = requestId ?? calls[row].requestId
        if !event.taskId.isEmpty { calls[row].taskID = event.taskId }
        if let sender = event.data.sender, !sender.isEmpty { calls[row].sender = sender }
        if let entryId = event.data.toolEntryId { calls[row].entryIDs[event.conversationId] = entryId }
        if let threadId = event.data.threadId { calls[row].threadId = threadId }
        switch event.kind {
        case "tool_start":
            if calls[row].started == nil { calls[row].started = Date() }
            if calls[row].isSubagent {
                calls[row].pebbleTasks = pebbleTasks(from: event.data.arguments)
            }
            if case let .object(arguments) = event.data.arguments,
               let value = ["query", "q", "url", "path", "command"].compactMap({ key -> String? in
                   if case let .string(value) = arguments[key] { return value }
                   return nil
               }).first {
                calls[row].query = String(value.prefix(160))
                calls[row].details = MarbleToolDetails(command: value, output: "", elapsedMs: nil)
            }
            if let title = event.data.title {
                calls[row].details = MarbleToolDetails(
                    command: title, output: "", elapsedMs: nil,
                    pebbleTasks: calls[row].pebbleTasks.isEmpty ? nil : calls[row].pebbleTasks
                )
            }
        case "tool_end":
            calls[row].status = event.data.stopped == true ? .stopped
                : event.data.refused == true ? .refused
                : event.data.approved == false ? .denied
                : event.data.isError == true ? .failed : .completed
            let elapsed = calls[row].started.map { UInt64(max(0, Date().timeIntervalSince($0) * 1000)) }
            calls[row].ended = Date()
            calls[row].details = MarbleToolDetails(
                command: calls[row].details?.command ?? "",
                output: event.data.output ?? event.data.text ?? "",
                elapsedMs: event.data.elapsedMs ?? elapsed,
                pebbleTasks: calls[row].pebbleTasks.isEmpty ? nil : calls[row].pebbleTasks,
                exitCode: event.data.exitCode
            )
        case "tool_progress":
            var details = calls[row].details ?? MarbleToolDetails(command: "", output: "", elapsedMs: nil)
            if let output = event.data.output {
                details.output = output
            } else if let delta = event.data.delta ?? event.data.text, !delta.isEmpty {
                details.output += delta
            }
            if details.output.count > 100_000 {
                details.output = String(details.output.suffix(100_000))
            }
            calls[row].details = details
        default:
            break
        }
    }

    static func finishRunning(_ calls: inout [Self]) {
        for index in calls.indices where calls[index].status == .running {
            calls[index].status = .finished
            calls[index].ended = Date()
        }
    }

    var transcriptText: String {
        let end: String
        switch status {
        case .running: end = "running"
        case .completed: end = "ok"
        case .finished: end = "finished"
        case .failed: end = "failed"
        case .denied: end = "denied"
        case .stopped: end = "stopped"
        case .refused: end = "refused"
        }
        return [name, query, end].compactMap { $0 }.joined(separator: " · ")
    }

    static func insertingLiveRows(
        _ callsByTask: [String: [Self]], into entries: [MarbleEntry],
        activeTasks: Set<String>, conversationId: String, threadId: String?
    ) -> [MarbleEntry] {
        guard !callsByTask.isEmpty else { return entries }
        let durableIDs = Set(entries.map(\.id))
        let visibleTasks = activeTasks.union(entries.map(\.taskId))
        let live = callsByTask.flatMap { taskId, calls -> [(UInt64, MarbleEntry)] in
            guard visibleTasks.contains(taskId) else { return [] }
            return calls.compactMap { call in
                guard call.threadId == threadId, let id = call.entryIDs[conversationId], !durableIDs.contains(id)
                else { return nil }
                var entry = MarbleEntry(conversationId: conversationId, kind: "tool", text: call.transcriptText,
                                        taskId: taskId, at: 0, speakerName: call.sender ?? "")
                entry.serverID = id
                entry.threadId = threadId
                entry.toolDetails = call.details
                return (call.sequence, entry)
            }
        }.sorted { $0.0 < $1.0 }
        var rows = entries
        for (_, entry) in live {
            if conversationId == everyoneConversationId {
                rows.append(entry)
            } else {
                let index = rows.firstIndex {
                    $0.taskId == entry.taskId && ["pending", "assistant", "failure"].contains($0.kind)
                }
                rows.insert(entry, at: index ?? rows.endIndex)
            }
        }
        return rows
    }
}

enum MarblePebblePresentation {
    static func items(for tool: MarbleToolActivity, tasks: [MarbleTask]) -> [MarbleTaskItem] {
        func ordered(_ rows: [MarbleTask]) -> [MarbleTask] {
            rows.sorted {
                let left = $0.createdAt > 0 ? $0.createdAt : $0.at
                let right = $1.createdAt > 0 ? $1.createdAt : $1.at
                return left == right ? $0.id < $1.id : left < right
            }
        }
        func normalized(_ text: String) -> String {
            text.lowercased()
                .components(separatedBy: CharacterSet.alphanumerics.inverted)
                .filter { !$0.isEmpty }
                .joined(separator: " ")
        }
        func titlesMatch(_ left: String, _ right: String) -> Bool {
            let left = normalized(left)
            let right = normalized(right)
            guard !left.isEmpty, !right.isEmpty else { return false }
            return left == right
                || (left.count >= 12 && right.hasPrefix(left))
                || (right.count >= 12 && left.hasPrefix(right))
        }
        func matchingToolItems(_ items: [MarbleTaskItem]) -> [MarbleTaskItem] {
            guard !tool.pebbleTasks.isEmpty, !items.isEmpty else { return items }
            var remaining = items
            var matched: [MarbleTaskItem] = []
            for title in tool.pebbleTasks {
                guard let index = remaining.firstIndex(where: { titlesMatch($0.title, title) }) else { continue }
                matched.append(remaining.remove(at: index))
            }
            return matched.count == tool.pebbleTasks.count ? matched : items
        }
        guard tool.isSubagent else { return [] }
        if let taskID = tool.taskID, !taskID.isEmpty {
            if let items = tasks.first(where: { $0.id == taskID })?.items, !items.isEmpty {
                return matchingToolItems(items)
            }
            let childTasks = ordered(tasks.filter { $0.parentId == taskID })
            if !childTasks.isEmpty {
                func leafTasks(for task: MarbleTask, visiting: Set<String> = []) -> [MarbleTask] {
                    guard !visiting.contains(task.id) else { return [] }
                    let children = ordered(tasks.filter { $0.parentId == task.id })
                    guard !children.isEmpty else { return [task] }
                    var visiting = visiting
                    visiting.insert(task.id)
                    return children.flatMap { leafTasks(for: $0, visiting: visiting) }
                }
                let leaves = childTasks.flatMap { leafTasks(for: $0) }
                var itemIDs: Set<String> = []
                let nestedItems = (childTasks + leaves).flatMap(\.items).filter {
                    itemIDs.insert($0.id).inserted
                }
                if !nestedItems.isEmpty { return matchingToolItems(nestedItems) }
                let itemTasks = leaves.isEmpty ? childTasks : leaves
                return matchingToolItems(itemTasks.map {
                    MarbleTaskItem(id: $0.id, title: $0.displayTitle, status: $0.status, message: $0.error)
                })
            }
        }
        return tool.pebbleTasks.enumerated().map { index, title in
            MarbleTaskItem(id: "pebble-\(index)", title: title, status: fallbackStatus(for: tool.status), message: "")
        }
    }

    static func fallbackStatus(for status: MarbleToolActivity.Status) -> String {
        switch status {
        case .running: return "running"
        case .completed, .finished: return "completed"
        case .failed: return "failed"
        case .denied, .stopped: return "cancelled"
        case .refused: return "blocked"
        }
    }
}

struct MarbleFailureInfo: Codable, Equatable {
    let category: String
    let retryable: Bool
    let diagnostics: String
}

enum MarbleTurnFailure {
    static func message(for status: String) -> String? {
        switch status {
        case "failed": "Marble couldn’t finish this reply."
        case "cancelled": "Marble stopped before finishing."
        case "interrupted": "Marble was interrupted before finishing."
        default: nil
        }
    }

    static func isLegacyProviderError(_ entry: MarbleEntry) -> Bool {
        ["assistant", "system", "error"].contains(entry.kind)
            && entry.text.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("[Generation failed]")
    }

    static func representsFailure(_ entry: MarbleEntry, status: String?) -> Bool {
        if ["failure", "error"].contains(entry.kind) || isLegacyProviderError(entry) { return true }
        return entry.kind == "system" && status.flatMap(message(for:)) != nil
    }

    static func isStoppedPartialReply(_ entry: MarbleEntry, taskStatus: String?) -> Bool {
        entry.kind == "assistant" && (entry.cancelled == true || taskStatus == "cancelled")
    }

    static func retryID(entry: MarbleEntry?, task: MarbleTask?) -> String? {
        if let entry, let failure = entry.failure {
            return failure.retryable && !entry.taskId.isEmpty ? entry.taskId : nil
        }
        if let entry, entry.cancelled == true, !entry.taskId.isEmpty { return entry.taskId }
        guard let task, !task.id.isEmpty, message(for: task.status) != nil,
              !task.prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        return task.id
    }
}

/// Attach separate reasoning records to the terminal row for the same task.
/// Each view supplies only its own chat or thread's entries.
struct MarbleReasoningAssociation {
    let attached: [String: String]
    let durations: [String: TimeInterval]
    let tools: [String: [MarbleEntry]]
    let standalone: [MarbleEntry]
    let timestamps: [String: String]

    init(_ entries: [MarbleEntry], keepVisible entryId: String? = nil) {
        let visibleEntries = MarbleEveryoneTimeline.floatingPendingToTail(entries).filter {
            $0.humanAction?.isPending != true
        }
        let ordered = Self.normalizeToolOrdering(visibleEntries)
        let outcomes = Dictionary((ordered.filter { ["assistant", "failure", "error"].contains($0.kind) }
            + ordered.filter { $0.kind == "pending" }).compactMap { entry -> (String, String)? in
                guard !entry.taskId.isEmpty else { return nil }
                return (entry.taskId, entry.id)
            }, uniquingKeysWith: { first, _ in first })
        var attached: [String: String] = [:]
        var reasoningStarts: [String: Date] = [:]
        var tools: [String: [MarbleEntry]] = [:]
        var toolAnchors: [String: String] = [:]
        standalone = ordered.filter { entry in
            if entry.kind == "tool", entry.id != entryId, !entry.taskId.isEmpty {
                let anchor = toolAnchors[entry.taskId, default: entry.id]
                toolAnchors[entry.taskId] = anchor
                tools[anchor, default: []].append(entry)
                return entry.id == anchor
            }
            guard entry.kind == "reasoning", entry.id != entryId,
                  let outcome = outcomes[entry.taskId] else { return true }
            if !entry.text.isEmpty {
                attached[outcome] = MarbleReasoningPresentation.combine(
                    [attached[outcome], entry.text].compactMap { $0 }
                )
                if let date = MarbleMessageTime.date(entry.at) {
                    reasoningStarts[outcome] = min(reasoningStarts[outcome] ?? date, date)
                }
            }
            return false
        }
        self.attached = attached
        self.tools = tools
        let outcomeDates = Dictionary(ordered.compactMap { entry -> (String, Date)? in
            guard ["pending", "assistant", "failure", "error"].contains(entry.kind),
                  let date = MarbleMessageTime.date(entry.at) else { return nil }
            return (entry.id, date)
        }, uniquingKeysWith: { first, _ in first })
        var measured: [String: TimeInterval] = [:]
        for (id, start) in reasoningStarts {
            if let end = outcomeDates[id], end >= start {
                measured[id] = end.timeIntervalSince(start)
            }
        }
        self.durations = measured
        var timestamps: [String: String] = [:]
        var previous: Date?
        for entry in standalone where ["user", "assistant", "failure"].contains(entry.kind) {
            guard let date = MarbleMessageTime.date(entry.at) else { continue }
            if previous.map({ !Calendar.current.isDate($0, inSameDayAs: date) }) ?? true {
                timestamps[entry.id] = date.formatted(date: .abbreviated, time: .omitted)
            } else if let previous, date.timeIntervalSince(previous) > 300 {
                timestamps[entry.id] = date.formatted(date: .omitted, time: .shortened)
            }
            previous = date
        }
        self.timestamps = timestamps
    }

    /// Place tool rows before the final answer bubble for single-answer turns
    /// (for example when a reserved pending slot preceded tool persistence),
    /// while preserving true chronological order when an agent sent text
    /// mid-turn before running further tools.
    private static func normalizeToolOrdering(_ entries: [MarbleEntry]) -> [MarbleEntry] {
        var assistantCounts: [String: Int] = [:]
        for entry in entries where !entry.taskId.isEmpty {
            if ["assistant", "failure", "error"].contains(entry.kind) {
                assistantCounts[entry.taskId, default: 0] += 1
            }
        }
        var rows = entries
        var movedTasks: Set<String> = []
        for entry in entries where !entry.taskId.isEmpty && assistantCounts[entry.taskId] == 1 {
            guard movedTasks.insert(entry.taskId).inserted else { continue }
            guard let answerIndex = rows.firstIndex(where: {
                $0.taskId == entry.taskId && ["assistant", "failure", "error"].contains($0.kind)
            }) else { continue }
            let answerID = rows[answerIndex].id
            let trailingTools = rows[(answerIndex + 1)...].filter {
                $0.taskId == entry.taskId && $0.kind == "tool"
            }
            guard !trailingTools.isEmpty else { continue }
            let trailingIDs = Set(trailingTools.map(\.id))
            rows.removeAll { trailingIDs.contains($0.id) }
            if let insertAt = rows.firstIndex(where: { $0.id == answerID }) {
                rows.insert(contentsOf: trailingTools, at: insertAt)
            }
        }
        return rows
    }
}

/// Adaptive stream pacing state machine matching Glass iOS's RevealingReply:
/// smooths bursty network chunks into a steady, readable reveal rate that
/// adapts to buffered backlog and recent network gaps, without abrupt bursts.
public struct MarbleStreamPacer: Sendable, Equatable {
    public static let freshStart = 600
    public static let pace = 70.0
    public static let catchUp = 900.0
    public static let cap = 420.0
    public static let keyLength = 80

    public private(set) var anchor = 0
    public private(set) var anchorTime: TimeInterval = 0
    public private(set) var rate = 400.0
    public private(set) var lastArrival: TimeInterval?
    public private(set) var gap = 0.9
    public private(set) var caughtUp = true

    public init() {}

    public static func progressKey(for text: String) -> String {
        String(text.prefix(keyLength))
    }

    public mutating func start(total: Int, streaming: Bool, resumedFrom: Int?, now: TimeInterval, forceFresh: Bool = false) {
        if streaming, let resumedFrom {
            anchor = min(resumedFrom, total)
            anchorTime = now
            arrive(total: total, streaming: streaming, now: now)
        } else if (streaming && total < Self.freshStart) || (forceFresh && total > 0) {
            anchor = 0
            anchorTime = now
            arrive(total: total, streaming: streaming, now: now)
        } else {
            anchor = total
            anchorTime = now
            caughtUp = true
        }
    }

    public mutating func arrive(total: Int, streaming: Bool, now: TimeInterval) {
        let shown = min(revealedCount(total: total, at: now), total)
        if let lastArrival {
            let latest = min(max(now - lastArrival, 0.016), 2.0)
            gap = max(latest, gap * 0.97)
        }
        lastArrival = now
        let backlog = Double(max(0, total - shown))
        let horizon = streaming ? min(max(gap * 1.2, 0.6), 2.5) + backlog / Self.catchUp : 1.2
        let target = min(max(Self.pace, backlog / horizon), streaming ? Self.cap : Self.cap * 2.5)
        rate = caughtUp ? target : rate + (target - rate) * 0.4
        anchor = shown
        anchorTime = now
        caughtUp = shown >= total
    }

    public func revealedCount(total: Int, at now: TimeInterval) -> Int {
        min(total, anchor + Int(max(0, now - anchorTime) * rate))
    }

    public func remainingDuration(total: Int) -> TimeInterval {
        guard total > anchor, rate > 0 else { return 0 }
        return Double(total - anchor) / rate
    }

    public mutating func markCaughtUp(total: Int) {
        anchor = total
        caughtUp = true
    }

    /// Returns the revealed prefix snapped to a UTF-8 safe word boundary.
    public func visibleText(in text: String, at now: TimeInterval) -> String {
        let utf8 = text.utf8
        var count = revealedCount(total: utf8.count, at: now)
        guard count < utf8.count else { return text }
        var index = utf8.index(utf8.startIndex, offsetBy: count)
        var scanned = 0
        while index < utf8.endIndex, scanned < 24, utf8[index] != 0x20, utf8[index] != 0x0A {
            index = utf8.index(after: index)
            scanned += 1
            count += 1
        }
        guard index < utf8.endIndex else { return text }
        while index > utf8.startIndex, utf8[index] & 0xC0 == 0x80 {
            index = utf8.index(before: index)
        }
        return String(text[..<index])
    }
}
