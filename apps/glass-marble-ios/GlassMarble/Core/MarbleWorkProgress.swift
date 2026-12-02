import Foundation

enum MarbleWorkActivityChange: Equatable {
    case start, update, end, unchanged

    static func between<State: Equatable>(_ current: State?, _ next: State?) -> Self {
        switch (current, next) {
        case (nil, nil): return .unchanged
        case (nil, .some): return .start
        case (.some, nil): return .end
        case let (.some(old), .some(new)): return old == new ? .unchanged : .update
        }
    }

    @MainActor
    static func stop(taskIDs: [String], cancel: (String) async throws -> Void) async throws {
        var attempted: Set<String> = []
        var firstError: Error?
        for id in taskIDs where attempted.insert(id).inserted {
            do {
                try await cancel(id)
            } catch MarbleClientError.conflict("turn_settled") {
            } catch MarbleClientError.notFound {
            } catch {
                if firstError == nil { firstError = error }
            }
        }
        if let firstError { throw firstError }
    }
}

struct MarbleWorkProgress {
    private struct Turn {
        var phase: MarbleWorkPhase = .thinking
        var tools: [String: String] = [:]
        var finished = false
    }

    private var turns: [String: Turn] = [:]
    private var recent: [String] = []

    func isFinished(_ id: String) -> Bool { turns[id]?.finished == true }
    func phase(for id: String) -> MarbleWorkPhase { turns[id]?.phase ?? .thinking }
    func tool(for id: String) -> String? { turns[id]?.tools.values.sorted().first(where: { !$0.isEmpty }) }

    /// Return true only when the presentation might need an update.
    mutating func apply(_ event: MarbleEvent) -> Bool {
        let id = event.data.taskId ?? event.taskId
        guard !id.isEmpty else { return false }
        let previous = turns[id] ?? Turn()
        var turn = previous
        switch event.kind {
        case "task_retry":
            turn = Turn()
        case "settled" where event.data.cancelled != nil || event.data.taskId != nil,
             "reply", "error",
             "state" where ["completed", "cancelled", "failed", "interrupted"].contains(event.data.status ?? ""):
            turn.finished = true
        case "cancel_requested" where !turn.finished:
            turn.phase = .stopping
        case "tool_start", "tool_end", "replying", "text":
            guard !turn.finished, turn.phase != .stopping else { return false }
            switch event.kind {
            case "tool_start":
                turn.tools[event.data.callId ?? ""] = event.data.name ?? event.data.tool ?? ""
                turn.phase = .tool
            case "tool_end":
                guard turn.tools.removeValue(forKey: event.data.callId ?? "") != nil else { return false }
                turn.phase = turn.tools.isEmpty ? .thinking : .tool
            default:
                if turn.tools.isEmpty { turn.phase = .replying }
            }
        default:
            return false
        }
        if turns[id] == nil {
            if recent.count == 128 { turns.removeValue(forKey: recent.removeFirst()) }
            recent.append(id)
        }
        turns[id] = turn
        return turn.finished != previous.finished || turn.phase != previous.phase
            || tool(for: id) != previous.tools.values.sorted().first(where: { !$0.isEmpty })
    }
}
