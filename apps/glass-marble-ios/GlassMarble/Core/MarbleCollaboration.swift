import Foundation

enum MarbleCollaborationStatus: String {
    case asked = "Asked"
    case replied = "Replied"
    case notAsked = "Not asked"
    case couldntFinish = "Couldn't finish"
    case running = "Running"
    case done = "Done"
    case failed = "Failed"
}

struct MarbleCollaborationItem: Identifiable, Equatable {
    enum Kind: String {
        case ask
        case handoff
        case delegate
        case followUp
        case pebbles
    }

    var id: String
    var kind: Kind
    var fromId: String
    var fromName: String
    var toId: String
    var toName: String
    var instruction: String
    var status: MarbleCollaborationStatus
    var summary: String
    var started: Date?
    var ended: Date?
    var pebbleCount: Int
    var pebbleTasks: [String]

    var isOpen: Bool { status == .asked || status == .running }
}

enum MarbleCollaboration {
    private struct HandoffKey: Hashable {
        var taskId: String
        var kind: MarbleCollaborationItem.Kind
        var from: String
        var to: String
        var instruction: String
    }

    static func status(forHandoff value: String) -> MarbleCollaborationStatus {
        switch value {
        case "asked": .asked
        case "finished": .replied
        case "refused": .notAsked
        default: .couldntFinish
        }
    }

    static func status(forPebble value: MarbleToolActivity.Status) -> MarbleCollaborationStatus {
        switch value {
        case .running: .running
        case .completed, .finished: .done
        case .failed, .denied, .stopped, .refused: .failed
        }
    }

    static func items(entries: [MarbleEntry], liveTools: [MarbleToolActivity]) -> [MarbleCollaborationItem] {
        var result: [MarbleCollaborationItem] = []
        var handoffIndices: [HandoffKey: Int] = [:]

        for entry in entries.sorted(by: { $0.at < $1.at }) {
            guard let handoff = entry.handoff else { continue }
            let kind = kind(for: handoff.mode)
            let key = HandoffKey(taskId: entry.taskId, kind: kind, from: handoff.from,
                                 to: handoff.to, instruction: handoff.instruction)
            let date = MarbleMessageTime.date(entry.at)
            let status = status(forHandoff: handoff.status)
            if let index = handoffIndices[key] {
                var item = result[index]
                if item.started == nil || (date != nil && date! < item.started!) {
                    item.started = date
                }
                if status != .asked {
                    item.status = status
                    item.ended = date
                    if !handoff.summary.isEmpty { item.summary = handoff.summary }
                }
                result[index] = item
            } else {
                let item = MarbleCollaborationItem(
                    id: "handoff:\(entry.taskId):\(entry.id)",
                    kind: kind,
                    fromId: handoff.from,
                    fromName: handoff.fromName,
                    toId: handoff.to,
                    toName: handoff.toName,
                    instruction: handoff.instruction,
                    status: status,
                    summary: handoff.summary,
                    started: date,
                    ended: status == .asked ? nil : date,
                    pebbleCount: 0,
                    pebbleTasks: []
                )
                handoffIndices[key] = result.count
                result.append(item)
            }
        }

        var consumedLiveTools: Set<String> = []
        for entry in entries {
            guard let transcriptTool = MarbleToolActivity.fromTranscript(entry), transcriptTool.name == "subagent" else {
                continue
            }
            let live = liveTools.first {
                $0.name == "subagent"
                    && ($0.entryIDs[entry.conversationId] == entry.id || $0.id == entry.id)
            }
            if let live { consumedLiveTools.insert(live.id) }
            result.append(pebbleItem(
                id: entry.id,
                tool: live ?? transcriptTool,
                fromId: entry.speaker,
                fromName: entry.speakerName,
                ended: MarbleMessageTime.date(entry.at)
            ))
        }
        for tool in liveTools where tool.name == "subagent" && !consumedLiveTools.contains(tool.id) {
            result.append(pebbleItem(
                id: tool.id,
                tool: tool,
                fromId: tool.sender ?? "",
                fromName: tool.sender ?? "",
                ended: tool.ended
            ))
        }

        return result.sorted {
            ($0.started ?? $0.ended ?? .distantFuture) < ($1.started ?? $1.ended ?? .distantFuture)
        }
    }

    static func sections(
        _ items: [MarbleCollaborationItem],
        chatMarbleId: String
    ) -> [(title: String, items: [MarbleCollaborationItem])] {
        let asks = items.filter {
            $0.kind == .ask || $0.kind == .followUp
                || (chatMarbleId != "lead" && ($0.kind == .handoff || $0.kind == .delegate))
        }
        let routes = chatMarbleId == "lead"
            ? items.filter { $0.kind == .handoff || $0.kind == .delegate }
            : []
        let pebbles = items.filter { $0.kind == .pebbles }
        return [
            ("Asks", asks),
            ("Hand-offs and delegations", routes),
            ("Pebbles", pebbles),
        ].compactMap { title, rows in rows.isEmpty ? nil : (title, rows) }
    }

    static func statusLine(_ items: [MarbleCollaborationItem], workingName: String) -> String? {
        let runningPebbles = items.filter { $0.kind == .pebbles && $0.status == .running }
        if let first = runningPebbles.first {
            let count = runningPebbles.reduce(0) { $0 + max($1.pebbleCount, 1) }
            let name = first.fromName.isEmpty ? workingName : first.fromName
            return "\(name) is running \(count) \(count == 1 ? "pebble" : "pebbles")"
        }

        let delegates = items.filter { $0.kind == .delegate && $0.status == .asked }
        if let first = delegates.first {
            let targets = uniqueNames(delegates.map(\.toName))
            let targetNames = targets.isEmpty ? first.toName : targets.joined(separator: " and ")
            let lead = first.fromName.isEmpty ? workingName : first.fromName
            return "\(lead) will combine the replies when \(targetNames) finish\(targets.count == 1 ? "s" : "")"
        }

        if let ask = items.first(where: { $0.kind == .ask && $0.status == .asked }) {
            return "\(ask.fromName.isEmpty ? workingName : ask.fromName) asked \(ask.toName)"
        }
        if let handoff = items.first(where: { $0.kind == .handoff && $0.status == .asked }) {
            return "\(handoff.fromName.isEmpty ? workingName : handoff.fromName) handed this to \(handoff.toName)"
        }

        let settledPebbles = items.filter { $0.kind == .pebbles && $0.status != .running }
        if !settledPebbles.isEmpty {
            let count = settledPebbles.reduce(0) { $0 + max($1.pebbleCount, 1) }
            if settledPebbles.allSatisfy({ $0.status == .done }) {
                return "\(count) \(count == 1 ? "pebble" : "pebbles") finished"
            }
            return "Couldn't finish \(count) \(count == 1 ? "pebble" : "pebbles")"
        }
        return nil
    }

    private static func kind(for mode: String) -> MarbleCollaborationItem.Kind {
        switch mode {
        case "handoff": .handoff
        case "delegate": .delegate
        case "followUp": .followUp
        default: .ask
        }
    }

    private static func pebbleItem(
        id: String,
        tool: MarbleToolActivity,
        fromId: String,
        fromName: String,
        ended: Date?
    ) -> MarbleCollaborationItem {
        let tasks = tool.pebbleTasks
        let end = tool.ended ?? ended
        let start = tool.started ?? tool.details?.elapsedMs.map {
            (end ?? Date()).addingTimeInterval(-Double($0) / 1_000)
        }
        return MarbleCollaborationItem(
            id: "pebbles:\(id)",
            kind: .pebbles,
            fromId: fromId,
            fromName: fromName,
            toId: "",
            toName: "",
            instruction: tasks.joined(separator: "\n"),
            status: status(forPebble: tool.status),
            summary: tool.details?.output ?? "",
            started: start,
            ended: end,
            pebbleCount: tasks.isEmpty ? 0 : tasks.count,
            pebbleTasks: tasks
        )
    }

    private static func uniqueNames(_ names: [String]) -> [String] {
        names.reduce(into: []) { result, name in
            guard !name.isEmpty, !result.contains(name) else { return }
            result.append(name)
        }
    }
}
