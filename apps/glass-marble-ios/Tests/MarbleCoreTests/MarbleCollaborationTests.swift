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
        XCTAssertEqual(items[0].replacedEntryIDs, Set(["ask", "finish", parentTool.id, tool.id, reply.id]))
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
        summary: String = ""
    ) -> MarbleEntry {
        let name = to == "researcher" ? "Researcher" : "Engineer"
        let handoff = MarbleHandoff(
            from: "lead", fromName: "Lead", to: to, toName: name,
            instruction: "Find a concise answer.", status: status, summary: summary, mode: mode
        )
        var entry = MarbleEntry(conversationId: "chat", kind: "handoff", text: status,
                                taskId: task, at: at, speaker: "lead", speakerName: "Lead",
                                handoff: handoff)
        entry.serverID = id
        return entry
    }
}
