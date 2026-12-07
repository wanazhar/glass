import XCTest
@testable import MarbleCore

final class MarbleCollaborationTests: XCTestCase {
    func testAskAndReplyMergeAndKeepReadableWorkerStepsForTheSheet() {
        let base: UInt64 = 1_700_000_000_000
        let asked = handoff(id: "ask", task: "lead-turn", at: base, to: "researcher",
                            mode: "handoff", status: "asked")
        var tool = MarbleEntry(conversationId: "chat", kind: "tool", text: "web_search · topic · ok",
                               taskId: "worker-turn", at: base + 10_000)
        tool.toolDetails = MarbleToolDetails(command: "topic", output: "Found three useful sources.", elapsedMs: 2_000)
        let parentTool = MarbleEntry(conversationId: "chat", kind: "tool", text: "subagent · ok",
                                     taskId: "lead-turn", at: base + 5_000)
        let reply = MarbleEntry(conversationId: "chat", kind: "assistant", text: "A concise result.",
                                taskId: "worker-turn", at: base + 72_001,
                                speaker: "researcher", speakerName: "Researcher")
        let finished = handoff(id: "finish", task: "lead-turn", at: base + 72_000, to: "researcher",
                               mode: "handoff", status: "finished", summary: "A concise result.")
        let workerTask = MarbleTask(id: "worker-turn", conversationId: "chat", status: "completed",
                                    owner: "Researcher", prompt: "research", at: base + 1_000,
                                    marbleId: "researcher")

        let items = MarbleCollaboration.items(
            entries: [asked, parentTool, tool, reply, finished],
            liveTools: [],
            tasks: [workerTask]
        )

        XCTAssertEqual(items.count, 1)
        XCTAssertEqual(items[0].statusLine(), "Researcher replied · 1m 12s")
        XCTAssertEqual(items[0].steps.map(\.kind), [.request, .step, .reply])
        XCTAssertEqual(items[0].steps[1].title, "Searched the web")
        XCTAssertEqual(items[0].steps[2].text, "A concise result.")
        XCTAssertEqual(items[0].replacedEntryIDs, Set(["ask", "finish", parentTool.id, tool.id]))
    }

    func testDelegationGroupsWorkersAndReportsCompletedCount() {
        let base: UInt64 = 1_700_000_000_000
        let entries = [
            handoff(id: "r-ask", task: "lead-turn", at: base, to: "researcher",
                    mode: "delegate", status: "asked"),
            handoff(id: "e-ask", task: "lead-turn", at: base + 1_000, to: "engineer",
                    mode: "delegate", status: "asked"),
            handoff(id: "r-finish", task: "lead-turn", at: base + 100_000, to: "researcher",
                    mode: "delegate", status: "finished")
        ]
        let tasks = [
            MarbleTask(id: "research", conversationId: "chat", status: "completed",
                       owner: "Researcher", prompt: "research", at: base + 2_000, marbleId: "researcher"),
            MarbleTask(id: "engineering", conversationId: "chat", status: "running",
                       owner: "Engineer", prompt: "inspect", at: base + 3_000, marbleId: "engineer")
        ]

        let items = MarbleCollaboration.items(entries: entries, liveTools: [], tasks: tasks)

        XCTAssertEqual(items.count, 1)
        XCTAssertEqual(items[0].participants.map(\.name), ["Researcher", "Engineer"])
        XCTAssertEqual(items[0].statusLine(), "Lead is working with Researcher and Engineer · 1 of 2 done")
        XCTAssertEqual(items[0].sheetTitle, "Lead, Researcher, and Engineer")
    }

    func testHandoffDecodesWorkerCorrelationFieldsAndOlderRowsRemainValid() throws {
        let current = try JSONDecoder().decode(
            MarbleHandoff.self,
            from: Data(#"{"from":"lead","to":"researcher","threadId":"thread-1","workerTaskId":"worker-1","batchId":"batch-1"}"#.utf8)
        )
        XCTAssertEqual(current.threadId, "thread-1")
        XCTAssertEqual(current.workerTaskId, "worker-1")
        XCTAssertEqual(current.batchId, "batch-1")

        let older = try JSONDecoder().decode(
            MarbleHandoff.self,
            from: Data(#"{"from":"lead","to":"researcher"}"#.utf8)
        )
        XCTAssertNil(older.threadId)
        XCTAssertNil(older.workerTaskId)
        XCTAssertNil(older.batchId)
    }

    func testWorkerThreadStepsAndReplySettleWithoutAFinishedHandoff() {
        let base: UInt64 = 1_700_000_000_000
        let asked = handoff(
            id: "ask-threaded", task: "lead-turn", at: base, to: "researcher",
            mode: "handoff", status: "asked", threadId: "worker-thread", workerTaskId: "worker-turn"
        )
        var durableTool = MarbleEntry(conversationId: "worker-chat", kind: "tool",
                                      text: "web_search · topic · ok", taskId: "worker-turn",
                                      at: base + 10_000)
        durableTool.threadId = "worker-thread"
        durableTool.toolDetails = MarbleToolDetails(command: "topic", output: "Durable result.", elapsedMs: 1_000)
        var reply = MarbleEntry(conversationId: "worker-chat", kind: "assistant", text: "The answer.",
                                taskId: "worker-turn", at: base + 20_000,
                                speaker: "researcher", speakerName: "Researcher")
        reply.threadId = "worker-thread"
        let liveTool = MarbleToolActivity(
            id: "live-search", name: "web_search", taskID: "worker-turn", query: "more sources",
            status: .running, threadId: "worker-thread",
            details: MarbleToolDetails(command: "more sources", output: "Searching now.", elapsedMs: nil),
            started: Date(timeIntervalSince1970: Double(base + 15_000) / 1_000)
        )

        let item = MarbleCollaboration.items(
            entries: [asked], liveTools: [], workerEntries: [durableTool, reply],
            workerLiveTools: [liveTool]
        ).first

        XCTAssertEqual(item?.participants.first?.status, .replied)
        XCTAssertEqual(item?.participants.first?.threadId, "worker-thread")
        XCTAssertEqual(item?.participants.first?.workerTaskId, "worker-turn")
        XCTAssertFalse(item?.replacedEntryIDs.contains(reply.id) ?? true)
        XCTAssertEqual(item?.steps.filter { $0.kind == .step }.count, 2)
        XCTAssertEqual(item?.steps.last?.text, "The answer.")
    }

    func testDelegationBatchGroupsDifferentBriefsButLegacyRowsKeepExistingGrouping() {
        let base: UInt64 = 1_700_000_000_000
        let batchRows = [
            handoff(id: "batch-r", task: "lead-turn", at: base, to: "researcher", mode: "delegate",
                    status: "asked", instruction: "Find sources.", batchId: "batch-1"),
            handoff(id: "batch-e", task: "lead-turn", at: base + 1_000, to: "engineer", mode: "delegate",
                    status: "asked", instruction: "Benchmark the change.", batchId: "batch-1"),
            handoff(id: "batch-r-done", task: "lead-turn", at: base + 50_000, to: "researcher", mode: "delegate",
                    status: "finished", instruction: "Find sources.", batchId: "batch-1")
        ]
        let batched = MarbleCollaboration.items(entries: batchRows, liveTools: [])
        XCTAssertEqual(batched.count, 1)
        XCTAssertEqual(batched[0].participants.map(\.instruction), ["Find sources.", "Benchmark the change."])
        XCTAssertEqual(batched[0].steps.filter { $0.kind == .request }.map(\.text),
                       ["Find sources.", "Benchmark the change."])

        let legacy = MarbleCollaboration.items(
            entries: [
                handoff(id: "old-r", task: "lead-turn", at: base, to: "researcher", mode: "delegate",
                        status: "asked", instruction: "Find sources."),
                handoff(id: "old-e", task: "lead-turn", at: base + 1_000, to: "engineer", mode: "delegate",
                        status: "asked", instruction: "Benchmark the change.")
            ],
            liveTools: []
        )
        XCTAssertEqual(legacy.count, 2)
    }

    func testRunningWorkerStatusIncludesReadableStepCount() {
        let base: UInt64 = 1_700_000_000_000
        let entries = [
            handoff(id: "ask", task: "lead-turn", at: base, to: "researcher",
                    mode: "handoff", status: "asked"),
            MarbleEntry(conversationId: "chat", kind: "tool", text: "web_search · docs · running",
                        taskId: "worker-turn", at: base + 10_000)
        ]
        let task = MarbleTask(id: "worker-turn", conversationId: "chat", status: "running",
                              owner: "Researcher", prompt: "research", at: base + 5_000,
                              marbleId: "researcher")

        let item = MarbleCollaboration.items(entries: entries, liveTools: [], tasks: [task]).first

        XCTAssertEqual(item?.statusLine(), "Researcher is searching · 1 step")
    }

    func testFailedAndRefusedStatusesHaveQuietLabels() {
        let failed = MarbleCollaboration.items(
            entries: [handoff(id: "failed", task: "t", at: 10, to: "researcher", mode: "ask", status: "failed")],
            liveTools: []
        )
        let refused = MarbleCollaboration.items(
            entries: [handoff(id: "refused", task: "t", at: 10, to: "researcher", mode: "ask", status: "refused")],
            liveTools: []
        )
        XCTAssertEqual(failed.first?.statusLine(), "Researcher couldn’t finish")
        XCTAssertEqual(refused.first?.statusLine(), "Researcher wasn’t asked")
    }

    func testDurationAndNameFormatting() {
        XCTAssertEqual(MarbleCollaboration.duration(startedAt: .init(timeIntervalSince1970: 0),
                                                    endedAt: .init(timeIntervalSince1970: 72)), "1m 12s")
        XCTAssertEqual(MarbleCollaboration.joinedNames(["Lead", "Researcher", "Engineer"]),
                       "Lead, Researcher, and Engineer")
        XCTAssertTrue(MarbleCollaboration.items(entries: [], liveTools: []).isEmpty)
    }

    private func handoff(
        id: String,
        task: String,
        at: UInt64,
        to: String,
        mode: String,
        status: String,
        summary: String = "",
        instruction: String = "Find a concise answer.",
        threadId: String? = nil,
        workerTaskId: String? = nil,
        batchId: String? = nil
    ) -> MarbleEntry {
        let name = to == "researcher" ? "Researcher" : "Engineer"
        let handoff = MarbleHandoff(
            from: "lead", fromName: "Lead", to: to, toName: name,
            instruction: instruction, status: status, summary: summary, mode: mode,
            threadId: threadId, workerTaskId: workerTaskId, batchId: batchId
        )
        var entry = MarbleEntry(conversationId: "chat", kind: "handoff", text: status,
                                taskId: task, at: at, speaker: "lead", speakerName: "Lead",
                                handoff: handoff)
        entry.serverID = id
        return entry
    }
}
