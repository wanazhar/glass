import Foundation

enum MarbleCollaborationStatus: Equatable {
    case asked
    case replied
    case notAsked
    case couldntFinish

    var isOpen: Bool { self == .asked }
}

struct MarbleCollaborationParticipant: Equatable {
    var id: String
    var name: String
    var status: MarbleCollaborationStatus
    var startedAt: Date?
    var endedAt: Date?
    var summary: String
    var taskIDs: Set<String>
    var threadId: String?
    var workerTaskId: String?
    var batchId: String?
    var instruction: String
}

struct MarbleCollaborationStep: Identifiable, Equatable {
    enum Kind: Equatable {
        case request
        case step
        case reply
    }

    var id: String
    var at: Date?
    var kind: Kind
    var speaker: String
    var title: String
    var text: String
}

struct MarbleCollaborationItem: Identifiable, Equatable {
    var id: String
    var anchorEntryID: String
    var conversationID: String
    var taskID: String
    var fromID: String
    var fromName: String
    var instruction: String
    var participants: [MarbleCollaborationParticipant]
    var startedAt: Date?
    var endedAt: Date?
    var steps: [MarbleCollaborationStep]
    var replacedEntryIDs: Set<String>

    var isRunning: Bool { participants.contains { $0.status.isOpen } }
    var replyCount: Int { participants.filter { $0.status == .replied }.count }

    func statusLine(now: Date = .now) -> String {
        let workers = participants.map(\.name).filter { !$0.isEmpty }
        let names = MarbleCollaboration.joinedNames(workers)
        let lead = fromName.isEmpty ? "Marble" : fromName
        if participants.count > 1 {
            let verb = isRunning ? "is working with" : "worked with"
            return "\(lead) \(verb) \(names) · \(replyCount) of \(participants.count) done"
        }

        guard let worker = participants.first else { return "\(lead) is working" }
        switch worker.status {
        case .replied:
            let elapsed = MarbleCollaboration.duration(startedAt: worker.startedAt, endedAt: worker.endedAt)
            return "\(worker.name) replied" + (elapsed.map { " · \($0)" } ?? "")
        case .notAsked:
            return "\(worker.name) wasn’t asked"
        case .couldntFinish:
            return "\(worker.name) couldn’t finish"
        case .asked:
            if let step = steps.last(where: { $0.kind == .step }) {
                let count = steps.filter { $0.kind == .step }.count
                return "\(worker.name) is \(MarbleCollaboration.activity(for: step.title)) · \(count) \(count == 1 ? "step" : "steps")"
            }
            return "\(lead) asked \(worker.name) · working"
        }
    }

    var sheetTitle: String {
        MarbleCollaboration.joinedNames([fromName] + participants.map(\.name).filter { !$0.isEmpty })
    }
}

enum MarbleCollaboration {
    private struct GroupKey: Hashable {
        var conversationID: String
        var taskID: String
        var fromID: String
        var mode: String
        var instruction: String
        var singleTarget: String?
        var batchId: String?
    }

    private struct HandoffRecord {
        var entry: MarbleEntry
        var handoff: MarbleHandoff
        var date: Date?
    }

    static func items(
        entries: [MarbleEntry],
        liveTools: [MarbleToolActivity],
        tasks: [MarbleTask] = [],
        workerEntries: [MarbleEntry] = [],
        workerLiveTools: [MarbleToolActivity] = []
    ) -> [MarbleCollaborationItem] {
        var groups: [GroupKey: [HandoffRecord]] = [:]
        var order: [GroupKey] = []

        for entry in entries.sorted(by: { $0.at < $1.at }) {
            guard let handoff = entry.handoff else { continue }
            let mode = handoff.mode.isEmpty ? "ask" : handoff.mode
            let key = GroupKey(
                conversationID: entry.conversationId,
                taskID: entry.taskId,
                fromID: handoff.from,
                mode: mode,
                instruction: mode == "delegate" && handoff.batchId != nil ? "" : handoff.instruction,
                singleTarget: mode == "delegate" ? nil : handoff.to,
                batchId: mode == "delegate" ? handoff.batchId : nil
            )
            if groups[key] == nil { order.append(key) }
            groups[key, default: []].append(HandoffRecord(
                entry: entry,
                handoff: handoff,
                date: MarbleMessageTime.date(entry.at)
            ))
        }

        return order.compactMap { key in
            guard let records = groups[key], !records.isEmpty else { return nil }
            return makeItem(
                key: key,
                records: records,
                entries: entries,
                liveTools: liveTools,
                tasks: tasks,
                workerEntries: workerEntries,
                workerLiveTools: workerLiveTools
            )
        }
    }

    static func duration(startedAt: Date?, endedAt: Date?) -> String? {
        guard let startedAt, let endedAt else { return nil }
        let seconds = max(0, Int(endedAt.timeIntervalSince(startedAt)))
        if seconds < 60 { return "\(seconds)s" }
        return "\(seconds / 60)m \(seconds % 60)s"
    }

    static func joinedNames(_ names: [String]) -> String {
        let unique = names.reduce(into: [String]()) { result, name in
            guard !name.isEmpty, !result.contains(name) else { return }
            result.append(name)
        }
        switch unique.count {
        case 0: return "Marble"
        case 1: return unique[0]
        case 2: return unique.joined(separator: " and ")
        default: return unique.dropLast().joined(separator: ", ") + ", and " + (unique.last ?? "")
        }
    }

    static func activity(for title: String) -> String {
        let lower = title.lowercased()
        if lower.contains("search") || lower.contains("web") || lower.contains("browser") { return "searching" }
        if lower.contains("read") || lower.contains("file") { return "reading" }
        if lower.contains("shell") || lower.contains("code") || lower.contains("run") { return "running code" }
        return "working"
    }

    private static func makeItem(
        key: GroupKey,
        records: [HandoffRecord],
        entries: [MarbleEntry],
        liveTools: [MarbleToolActivity],
        tasks: [MarbleTask],
        workerEntries: [MarbleEntry],
        workerLiveTools: [MarbleToolActivity]
    ) -> MarbleCollaborationItem {
        let byTarget = Dictionary(grouping: records, by: { $0.handoff.to })
        let anchor = records.first!
        let participants = byTarget.values.compactMap { targetRecords -> MarbleCollaborationParticipant? in
            guard let first = targetRecords.first else { return nil }
            let startRecord = targetRecords.first { $0.handoff.status == "asked" } ?? first
            let finalRecord = targetRecords.last { $0.handoff.status != "asked" }
            let threadId = targetRecords.compactMap(\.handoff.threadId).first
            let workerTaskId = targetRecords.compactMap(\.handoff.workerTaskId).first
            let hasWorkerCorrelation = threadId != nil || workerTaskId != nil
            let legacyReplies = hasWorkerCorrelation ? [] : entries.filter {
                $0.conversationId == key.conversationID
                    && $0.kind == "assistant"
                    && $0.speaker == first.handoff.to
                    && isWithin($0, start: startRecord.date, end: finalRecord?.date)
            }
            let scopedReplies = (entries + workerEntries).filter { entry in
                entry.kind == "assistant"
                    && ((workerTaskId != nil && entry.taskId == workerTaskId)
                        || (threadId != nil && entry.threadId == threadId))
            }
            var replyIDs: Set<String> = []
            let reply = (legacyReplies + scopedReplies)
                .filter { replyIDs.insert($0.id).inserted }
                .max { $0.at < $1.at }
            let status: MarbleCollaborationStatus
            if let finalRecord {
                switch finalRecord.handoff.status {
                case "finished": status = .replied
                case "refused": status = .notAsked
                case "failed": status = .couldntFinish
                default: status = reply == nil ? .asked : .replied
                }
            } else {
                status = reply == nil ? .asked : .replied
            }
            let start = startRecord.date
            let end = finalRecord?.date ?? reply.flatMap { MarbleMessageTime.date($0.at) }
            var workerTaskIDs = Set([workerTaskId].compactMap { $0 }.filter { !$0.isEmpty })
            workerTaskIDs.formUnion(legacyReplies.map(\.taskId).filter { !$0.isEmpty })
            workerTaskIDs.formUnion(scopedReplies.map(\.taskId).filter { !$0.isEmpty })
            if !hasWorkerCorrelation {
                workerTaskIDs.formUnion(matchingTasks(
                    tasks,
                    conversationID: key.conversationID,
                    marbleID: first.handoff.to,
                    start: start,
                    end: end,
                    isOpen: status == .asked
                ))
            }
            let summary = finalRecord?.handoff.summary.isEmpty == false
                ? finalRecord?.handoff.summary ?? ""
                : reply?.text ?? first.handoff.summary
            return MarbleCollaborationParticipant(
                id: first.handoff.to,
                name: first.handoff.toName,
                status: status,
                startedAt: start,
                endedAt: end,
                summary: summary,
                taskIDs: workerTaskIDs,
                threadId: threadId,
                workerTaskId: workerTaskId,
                batchId: targetRecords.compactMap(\.handoff.batchId).first,
                instruction: startRecord.handoff.instruction
            )
        }.sorted {
            let left = byTarget[$0.id]?.first?.entry.at ?? 0
            let right = byTarget[$1.id]?.first?.entry.at ?? 0
            return left < right
        }

        let taskIDs = Set(participants.flatMap(\.taskIDs))
        let threadIDs = Set(participants.compactMap(\.threadId))
        var stepEntryIDs: Set<String> = []
        let mainStepEntries = entries.filter { entry in
            guard taskIDs.contains(entry.taskId) else { return false }
            let correlatedParticipant = participants.first { $0.taskIDs.contains(entry.taskId) }
            return correlatedParticipant?.threadId == nil && correlatedParticipant?.workerTaskId == nil
                || entry.kind == "assistant"
        }
        let stepEntries = (mainStepEntries + workerEntries).filter { entry in
            let belongs = taskIDs.contains(entry.taskId) || entry.threadId.map(threadIDs.contains) == true
            return belongs && stepEntryIDs.insert(entry.id).inserted
        }
        let toolEntries = stepEntries.filter { $0.kind == "tool" }
        var steps = [MarbleCollaborationStep]()
        if key.batchId != nil {
            for participant in participants {
                let requestRecord = byTarget[participant.id]?.first { $0.handoff.status == "asked" }
                    ?? byTarget[participant.id]?.first
                steps.append(MarbleCollaborationStep(
                    id: "request:\(requestRecord?.entry.id ?? anchor.entry.id)",
                    at: participant.startedAt,
                    kind: .request,
                    speaker: anchor.handoff.fromName,
                    title: "Request for \(participant.name)",
                    text: participant.instruction
                ))
            }
        } else {
            steps.append(MarbleCollaborationStep(
                id: "request:\(anchor.entry.id)",
                at: anchor.date,
                kind: .request,
                speaker: anchor.handoff.fromName,
                title: "Request",
                text: anchor.handoff.instruction
            ))
        }
        for entry in toolEntries {
            guard let tool = MarbleToolActivity.fromTranscript(entry) else { continue }
            let title = tool.title
            let detail = tool.details?.output.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            steps.append(MarbleCollaborationStep(
                id: "step:\(entry.id)",
                at: MarbleMessageTime.date(entry.at),
                kind: .step,
                speaker: tool.sender ?? participants.first(where: {
                    $0.taskIDs.contains(entry.taskId) || $0.threadId == entry.threadId
                })?.name ?? "",
                title: title,
                text: detail
            ))
        }
        let existingStepIDs = Set(steps.map(\.id))
        var liveStepIDs = existingStepIDs
        let correlatedTools = participants.contains { $0.threadId != nil || $0.workerTaskId != nil }
            ? workerLiveTools : liveTools + workerLiveTools
        for tool in correlatedTools where
            taskIDs.contains(tool.taskID ?? "") || tool.threadId.map(threadIDs.contains) == true {
            guard liveStepIDs.insert("step:\(tool.id)").inserted else { continue }
            steps.append(MarbleCollaborationStep(
                id: "step:\(tool.id)",
                at: tool.started,
                kind: .step,
                speaker: tool.sender ?? participants.first(where: {
                    $0.taskIDs.contains(tool.taskID ?? "") || $0.threadId == tool.threadId
                })?.name ?? "",
                title: tool.title,
                text: tool.details?.output ?? ""
            ))
        }
        for participant in participants where participant.status == .replied {
            let replies = stepEntries.filter { entry in
                entry.kind == "assistant"
                    && (participant.taskIDs.contains(entry.taskId)
                        || (participant.threadId != nil && entry.threadId == participant.threadId)
                        || (entry.conversationId == key.conversationID && entry.speaker == participant.id))
            }
            if let reply = replies.max(by: { $0.at < $1.at }) {
                steps.append(MarbleCollaborationStep(
                    id: "reply:\(reply.id)",
                    at: MarbleMessageTime.date(reply.at),
                    kind: .reply,
                    speaker: participant.name,
                    title: "Reply",
                    text: reply.text
                ))
            } else if !participant.summary.isEmpty {
                steps.append(MarbleCollaborationStep(
                    id: "reply:\(participant.id):\(participant.endedAt?.timeIntervalSince1970 ?? 0)",
                    at: participant.endedAt,
                    kind: .reply,
                    speaker: participant.name,
                    title: "Reply",
                    text: participant.summary
                ))
            }
        }
        steps.sort {
            switch ($0.at, $1.at) {
            case let (left?, right?): return left < right
            case (nil, nil): return $0.kind == .request
            case (nil, _): return true
            case (_, nil): return false
            }
        }

        var replacedEntryIDs = Set(records.map { $0.entry.id })
        replacedEntryIDs.formUnion(entries.filter {
            $0.kind == "tool" && taskIDs.contains($0.taskId)
        }.map(\.id))
        replacedEntryIDs.formUnion(entries.filter { entry in
            guard entry.conversationId == key.conversationID, entry.taskId == key.taskID,
                  entry.kind == "tool" else { return false }
            let toolName = MarbleToolActivity.fromTranscript(entry)?.name
            let text = entry.text.lowercased()
            if let toolName, ["subagent", "run_subagent", "run_subagents"].contains(toolName) { return true }
            return text.contains("handoff") || text.contains("delegate")
        }.map(\.id))
        if participants.contains(where: { $0.status.isOpen }) {
            replacedEntryIDs.formUnion(entries.filter {
                $0.conversationId == key.conversationID && $0.taskId == key.taskID && $0.kind == "pending"
            }.map(\.id))
        }
        let started = records.compactMap(\.date).min()
        let ended = records.compactMap { $0.handoff.status == "asked" ? nil : $0.date }.max()
            ?? participants.compactMap(\.endedAt).max()
        return MarbleCollaborationItem(
            id: "collaboration:\(anchor.entry.id)",
            anchorEntryID: anchor.entry.id,
            conversationID: key.conversationID,
            taskID: key.taskID,
            fromID: anchor.handoff.from,
            fromName: anchor.handoff.fromName,
            instruction: anchor.handoff.instruction,
            participants: participants,
            startedAt: started,
            endedAt: ended,
            steps: steps,
            replacedEntryIDs: replacedEntryIDs
        )
    }

    private static func matchingTasks(
        _ tasks: [MarbleTask],
        conversationID: String,
        marbleID: String,
        start: Date?,
        end: Date?,
        isOpen: Bool
    ) -> Set<String> {
        guard let start else { return [] }
        let lowerBound = UInt64(max(0, start.timeIntervalSince1970 - 5) * 1_000)
        let upperBound = end.map { UInt64(max(0, $0.timeIntervalSince1970 + 90) * 1_000) }
        return Set(tasks.compactMap { task in
            guard task.conversationId == conversationID, task.marbleId == marbleID,
                  task.at >= lowerBound, upperBound.map({ task.at <= $0 }) ?? true,
                  !task.id.isEmpty else { return nil }
            if isOpen && !task.isRunning { return nil }
            return task.id
        })
    }

    private static func isWithin(_ entry: MarbleEntry, start: Date?, end: Date?) -> Bool {
        guard let start, let date = MarbleMessageTime.date(entry.at) else { return false }
        return date >= start.addingTimeInterval(-5)
            && (end.map { date <= $0.addingTimeInterval(90) } ?? true)
    }
}
