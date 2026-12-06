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
    }

    private struct HandoffRecord {
        var entry: MarbleEntry
        var handoff: MarbleHandoff
        var date: Date?
    }

    static func items(
        entries: [MarbleEntry],
        liveTools: [MarbleToolActivity],
        tasks: [MarbleTask] = []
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
                instruction: handoff.instruction,
                singleTarget: mode == "delegate" ? nil : handoff.to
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
                tasks: tasks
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
        tasks: [MarbleTask]
    ) -> MarbleCollaborationItem {
        let byTarget = Dictionary(grouping: records, by: { $0.handoff.to })
        let anchor = records.first!
        let participants = byTarget.values.compactMap { targetRecords -> MarbleCollaborationParticipant? in
            guard let first = targetRecords.first else { return nil }
            let startRecord = targetRecords.first { $0.handoff.status == "asked" } ?? first
            let finalRecord = targetRecords.last { $0.handoff.status != "asked" }
            let status: MarbleCollaborationStatus
            switch finalRecord?.handoff.status ?? first.handoff.status {
            case "finished": status = .replied
            case "refused": status = .notAsked
            case "failed": status = .couldntFinish
            default: status = .asked
            }
            let start = startRecord.date
            let end = finalRecord?.date
            let workerEntries = entries.filter {
                $0.conversationId == key.conversationID
                    && $0.kind == "assistant"
                    && $0.speaker == first.handoff.to
                    && isWithin($0, start: start, end: end)
            }
            let workerTaskIDs = Set(workerEntries.map(\.taskId).filter { !$0.isEmpty })
                .union(matchingTasks(
                    tasks,
                    conversationID: key.conversationID,
                    marbleID: first.handoff.to,
                    start: start,
                    end: end,
                    isOpen: status == .asked
                ))
            return MarbleCollaborationParticipant(
                id: first.handoff.to,
                name: first.handoff.toName,
                status: status,
                startedAt: start,
                endedAt: end,
                summary: finalRecord?.handoff.summary ?? first.handoff.summary,
                taskIDs: workerTaskIDs
            )
        }.sorted {
            let left = byTarget[$0.id]?.first?.entry.at ?? 0
            let right = byTarget[$1.id]?.first?.entry.at ?? 0
            return left < right
        }

        let taskIDs = Set(participants.flatMap(\.taskIDs))
        let workerEntries = entries.filter {
            $0.conversationId == key.conversationID && taskIDs.contains($0.taskId)
        }
        let toolEntries = workerEntries.filter { $0.kind == "tool" }
        var steps = [MarbleCollaborationStep(
            id: "request:\(anchor.entry.id)",
            at: anchor.date,
            kind: .request,
            speaker: anchor.handoff.fromName,
            title: "Request",
            text: key.instruction
        )]
        for entry in toolEntries {
            guard let tool = MarbleToolActivity.fromTranscript(entry) else { continue }
            let title = tool.title
            let detail = tool.details?.output.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            steps.append(MarbleCollaborationStep(
                id: "step:\(entry.id)",
                at: MarbleMessageTime.date(entry.at),
                kind: .step,
                speaker: tool.sender ?? participants.first(where: { $0.taskIDs.contains(entry.taskId) })?.name ?? "",
                title: title,
                text: detail
            ))
        }
        let existingStepIDs = Set(steps.map(\.id))
        for tool in liveTools where taskIDs.contains(tool.taskID ?? "") {
            guard !existingStepIDs.contains("step:\(tool.id)") else { continue }
            steps.append(MarbleCollaborationStep(
                id: "step:\(tool.id)",
                at: tool.started,
                kind: .step,
                speaker: tool.sender ?? participants.first(where: { $0.taskIDs.contains(tool.taskID ?? "") })?.name ?? "",
                title: tool.title,
                text: tool.details?.output ?? ""
            ))
        }
        for participant in participants where participant.status == .replied {
            let replies = workerEntries.filter { $0.kind == "assistant" && $0.speaker == participant.id }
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
        replacedEntryIDs.formUnion(toolEntries.map(\.id))
        replacedEntryIDs.formUnion(workerEntries.filter { $0.kind == "assistant" }.map(\.id))
        replacedEntryIDs.formUnion(entries.filter { entry in
            guard entry.conversationId == key.conversationID, entry.taskId == key.taskID,
                  entry.kind == "tool" else { return false }
            let toolName = MarbleToolActivity.fromTranscript(entry)?.name
            let text = entry.text.lowercased()
            return toolName == "subagent" || text.contains("handoff") || text.contains("delegate")
        }.map(\.id))
        if participants.contains(where: { $0.status.isOpen }) {
            replacedEntryIDs.formUnion(entries.filter {
                $0.conversationId == key.conversationID && $0.taskId == key.taskID && $0.kind == "pending"
            }.map(\.id))
        }
        let started = records.compactMap(\.date).min()
        let ended = records.compactMap { $0.handoff.status == "asked" ? nil : $0.date }.max()
        return MarbleCollaborationItem(
            id: "collaboration:\(anchor.entry.id)",
            anchorEntryID: anchor.entry.id,
            conversationID: key.conversationID,
            taskID: key.taskID,
            fromID: anchor.handoff.from,
            fromName: anchor.handoff.fromName,
            instruction: key.instruction,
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
