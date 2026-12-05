import Foundation
import XCTest
@testable import MarbleCore

final class MarbleWorkProgressTests: XCTestCase {
    func testAggregateStartsUpdatesAsTurnsJoinAndLeaveAndEndsWhenEmpty() {
        let first = ["marble"]
        let both = ["marble", "engineer"]
        let remaining = ["engineer"]
        XCTAssertEqual(MarbleWorkActivityChange.between(nil, first), .start)
        XCTAssertEqual(MarbleWorkActivityChange.between(first, both), .update)
        XCTAssertEqual(MarbleWorkActivityChange.between(both, both), .unchanged)
        XCTAssertEqual(MarbleWorkActivityChange.between(both, remaining), .update)
        XCTAssertEqual(MarbleWorkActivityChange.between(remaining, nil), .end)
    }

    @MainActor
    func testStopAttemptsEveryListedTurnEvenWhenATurnHasSettledOrFails() async {
        var cancelled: [String] = []
        do {
            try await MarbleWorkActivityChange.stop(taskIDs: ["marble", "engineer", "marble", "designer", "lead"]) { id in
                cancelled.append(id)
                if id == "marble" { throw MarbleClientError.conflict("turn_settled") }
                if id == "engineer" { throw MarbleClientError.conflict("other") }
                if id == "designer" { throw MarbleClientError.notFound }
            }
            XCTFail("Expected the unexpected cancellation error")
        } catch {
            XCTAssertEqual(error as? MarbleClientError, .conflict("other"))
        }
        XCTAssertEqual(cancelled, ["marble", "engineer", "designer", "lead"])
    }

    func testOverlappingToolsAndReplyingAreScopedToOneTurn() throws {
        var work = MarbleWorkProgress()
        XCTAssertTrue(work.apply(try event("tool_start", data: ["callId": "read", "name": "glass.workspace.read"])))
        XCTAssertEqual(work.tool(for: "turn"), "glass.workspace.read")
        XCTAssertFalse(work.apply(try event("tool_start", data: ["callId": "list", "name": "glass.workspace.search"])))
        XCTAssertTrue(work.apply(try event("tool_end", data: ["callId": "read"])))
        XCTAssertEqual(work.tool(for: "turn"), "glass.workspace.search")
        XCTAssertEqual(work.phase(for: "turn"), .tool)
        XCTAssertEqual(work.phase(for: "other"), .thinking)
        XCTAssertNil(work.tool(for: "other"))
        XCTAssertTrue(work.apply(try event("tool_end", data: ["callId": "list"])))
        XCTAssertNil(work.tool(for: "turn"))
        XCTAssertTrue(work.apply(try event("replying")))
        XCTAssertFalse(work.apply(try event("text")))
        XCTAssertEqual(work.phase(for: "turn"), .replying)
    }

    func testCancellationAndSettlementIgnoreLateRuntimeUpdates() throws {
        var work = MarbleWorkProgress()
        XCTAssertTrue(work.apply(try event("cancel_requested", data: ["taskId": "turn"])))
        XCTAssertFalse(work.apply(try event("replying")))
        XCTAssertEqual(work.phase(for: "turn"), .stopping)
        XCTAssertFalse(work.apply(try event("settled", data: ["reason": "completed"])))
        XCTAssertFalse(work.isFinished("turn"))
        XCTAssertTrue(work.apply(try event("settled", data: ["cancelled": true])))
        XCTAssertTrue(work.isFinished("turn"))
        XCTAssertFalse(work.apply(try event("text")))
        XCTAssertTrue(work.apply(try event("task_retry")))
        XCTAssertFalse(work.isFinished("turn"))
        XCTAssertEqual(work.phase(for: "turn"), .thinking)
    }

    private func event(_ kind: String, data: [String: Any] = [:]) throws -> MarbleEvent {
        let payload = try JSONSerialization.data(withJSONObject: [
            "sequence": 1, "taskId": "turn", "conversationId": "chat", "kind": kind, "data": data
        ])
        return try JSONDecoder().decode(MarbleEvent.self, from: payload)
    }
}
