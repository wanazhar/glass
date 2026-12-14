import Foundation
import XCTest
@testable import MarbleCore

final class MarbleTurnPresentationTests: XCTestCase {
    func testQueuedFollowUpKeepsOneRowAndItsIdentityWhenDrained() throws {
        let payload = #"{"id":"queue-1","text":"Again","conversationId":"chat","at":2,"clientMessage":{"id":"client-1","entry_id":"entry-1"}}"#
        let queue = [try JSONDecoder().decode(MarbleQueuedTurn.self, from: Data(payload.utf8))]
        let original = MarbleEntry(conversationId: "chat", kind: "user", text: "Again", taskId: "first", at: 1)
        var receipt = MarbleEntry(conversationId: "chat", kind: "user", text: "Again", taskId: "", at: 2)
        receipt.serverID = "entry-1"
        receipt.clientMessageID = "client-1"
        let queueFirst = MarbleFollowUpPresentation(entries: [original], queue: queue, conversationId: "chat")
        let queued = MarbleFollowUpPresentation(entries: [original, receipt], queue: queue, conversationId: "chat")
        receipt.taskId = "follow-up"
        let drained = MarbleFollowUpPresentation(entries: [original, receipt], queue: [], conversationId: "chat")
        XCTAssertEqual(queued.entries.count, 2)
        XCTAssertEqual(queueFirst.entries.map(\.rowID), queued.entries.map(\.rowID))
        XCTAssertEqual(queued.entries.map(\.rowID), drained.entries.map(\.rowID))
        XCTAssertEqual(queued.queuedRowIDs, [receipt.rowID])
        XCTAssertTrue(queued.unmatched.isEmpty)
        XCTAssertTrue(drained.queuedRowIDs.isEmpty)
        XCTAssertEqual(drained.entries.last?.taskId, "follow-up")
    }

    func testQueuedDefaultMarbleTaskLabelsTheRowThePersonSent() {
        let answered = MarbleEntry(conversationId: "chat", kind: "user", text: "Again", taskId: "first", at: 1)
        let sent = MarbleEntry(conversationId: "chat", kind: "user", text: "Again", taskId: "queued-2", at: 2)
        let typed = MarbleEntry(conversationId: "chat", kind: "user", text: "Also fish", taskId: "", at: 3)
        let tasks = [
            MarbleTask(id: "queued-2", conversationId: "chat", status: "queued", owner: "agent", prompt: "Again", at: 2),
            MarbleTask(id: "queued-3", conversationId: "chat", status: "queued", owner: "agent", prompt: "Also fish", at: 3),
            MarbleTask(id: "queued-4", conversationId: "chat", status: "queued", owner: "agent", prompt: "Not shown yet", at: 4),
            MarbleTask(id: "done", conversationId: "chat", status: "completed", owner: "agent", prompt: "Again", at: 5),
        ]
        var presentation = MarbleFollowUpPresentation(entries: [answered, sent, typed], queue: [], conversationId: "chat")
        presentation.markQueued(tasks)
        XCTAssertEqual(presentation.queuedRowIDs, [sent.rowID, typed.rowID])
        XCTAssertEqual(presentation.unmatched.map(\.id), ["queued-4"])
        var drained = MarbleFollowUpPresentation(entries: [answered, sent, typed], queue: [], conversationId: "chat")
        drained.markQueued([])
        XCTAssertTrue(drained.queuedRowIDs.isEmpty)
    }

    func testAttachmentOnlyFollowUpPreservesItsAttachmentThroughDrain() throws {
        let payload = #"{"id":"queue-1","text":"See attached.","conversationId":"chat","at":2,"clientMessage":{"id":"client-1","entry_id":"entry-1"},"attachments":[{"id":"photo","scopeId":"chat","name":"Photo.jpg","mediaType":"image/jpeg","sizeBytes":10,"isImage":true,"createdAt":1}]}"#
        let item = try JSONDecoder().decode(MarbleQueuedTurn.self, from: Data(payload.utf8))
        var entry = MarbleEntry(conversationId: "chat", kind: "user", text: "", taskId: "", at: 2)
        entry.serverID = "entry-1"
        entry.clientMessageID = "client-1"
        let queued = MarbleFollowUpPresentation(entries: [entry], queue: [item], conversationId: "chat")
        entry.attachments = try XCTUnwrap(item.attachments)
        entry.taskId = "follow-up"
        let drained = MarbleFollowUpPresentation(entries: [entry], queue: [], conversationId: "chat")
        XCTAssertEqual(queued.entries.count, 1)
        XCTAssertEqual(queued.entries.first?.attachments.map(\.id), ["photo"])
        XCTAssertEqual(queued.entries.first?.attachments, drained.entries.first?.attachments)
        XCTAssertEqual(queued.queuedRowIDs, [entry.rowID])
        XCTAssertTrue(drained.queuedRowIDs.isEmpty)
    }

    func testDurableReplyReconcilesItsStaleRunWithoutStoppingAnother() {
        let ben = MarbleTask(id: "ben", conversationId: "one", status: "running", owner: "prism", prompt: "", at: 1)
        let ada = MarbleTask(id: "ada", conversationId: "two", status: "running", owner: "prism", prompt: "", at: 2)
        var reply = MarbleEntry(conversationId: "one", kind: "assistant", text: "Done", taskId: "ben", at: 3)

        XCTAssertTrue(MarbleRunReconciliation.isActive(ben, settled: [], entries: [reply]))
        reply.serverID = "final"
        XCTAssertFalse(MarbleRunReconciliation.isActive(ben, settled: [], entries: [reply]))
        XCTAssertTrue(MarbleRunReconciliation.isActive(ada, settled: ["ben"], entries: [reply]))
        XCTAssertFalse(MarbleRunReconciliation.isActive(ada, settled: ["ada"], entries: []))
    }
    func testPebblesExpandDelegationLeavesRatherThanCountingTheOuterCall() {
        var tool = MarbleToolActivity(id: "call-1", name: "run_subagents", status: .running)
        tool.taskID = "turn-1"
        let delegation = MarbleTask(
            id: "delegation-1", conversationId: "chat", status: "running", owner: "agent",
            prompt: "Delegate", at: 1, parentId: "turn-1", kind: "delegation", title: "Delegate"
        )
        let first = MarbleTask(
            id: "item-1", conversationId: "chat", status: "succeeded", owner: "agent",
            prompt: "Inspect the API", at: 2, parentId: "delegation-1", kind: "subagent", title: "Inspect the API"
        )
        let second = MarbleTask(
            id: "item-2", conversationId: "chat", status: "running", owner: "agent",
            prompt: "Update the client", at: 3, parentId: "delegation-1", kind: "subagent", title: "Update the client"
        )
        let items = MarblePebblePresentation.items(for: tool, tasks: [delegation, first, second])
        XCTAssertEqual(items.map(\.id), ["item-1", "item-2"])
        XCTAssertEqual(items.map(\.status), ["succeeded", "running"])
    }

    func testPebblesMatchOnlyTheTasksBelongingToOneSubagentCall() {
        var tool = MarbleToolActivity(id: "call-1", name: "run_subagents", status: .running)
        tool.taskID = "turn-1"
        tool.pebbleTasks = ["Inspect the API"]
        let first = MarbleTask(
            id: "item-1", conversationId: "chat", status: "succeeded", owner: "agent",
            prompt: "Inspect the API", at: 2, parentId: "turn-1", kind: "subagent", title: "Inspect the API"
        )
        let second = MarbleTask(
            id: "item-2", conversationId: "chat", status: "running", owner: "agent",
            prompt: "Update the client", at: 3, parentId: "turn-1", kind: "subagent", title: "Update the client"
        )
        let items = MarblePebblePresentation.items(for: tool, tasks: [first, second])
        XCTAssertEqual(items.map(\.id), ["item-1"])
        XCTAssertEqual(items.map(\.status), ["succeeded"])
    }

    func testPebblesUseTaskItemsBeforeFallingBackToParsedArguments() {
        var tool = MarbleToolActivity(id: "call-1", name: "subagent", status: .completed)
        tool.taskID = "delegation-1"
        tool.pebbleTasks = ["Fallback"]
        let items = [MarbleTaskItem(id: "real-1", title: "Real item", status: "failed", message: "No CI")]
        let task = MarbleTask(
            id: "delegation-1", conversationId: "chat", status: "succeeded", owner: "agent",
            prompt: "Delegate", at: 1, kind: "delegation", title: "Delegate", items: items
        )
        XCTAssertEqual(MarblePebblePresentation.items(for: tool, tasks: [task]), items)

        tool.taskID = "missing"
        let fallback = MarblePebblePresentation.items(for: tool, tasks: [task])
        XCTAssertEqual(fallback.map(\.title), ["Fallback"])
        XCTAssertEqual(fallback.map(\.status), ["completed"])
    }

    func testPebblesKeepAllRealItemsWhenArgumentMatchingIsPartial() {
        var tool = MarbleToolActivity(id: "call-1", name: "run_subagents", status: .running)
        tool.taskID = "turn-1"
        tool.pebbleTasks = ["Inspect the API", "Missing from host items"]
        let items = [
            MarbleTaskItem(id: "real-1", title: "Inspect the API", status: "succeeded"),
            MarbleTaskItem(id: "real-2", title: "Update the client", status: "running"),
        ]
        let turn = MarbleTask(
            id: "turn-1", conversationId: "chat", status: "running", owner: "agent",
            prompt: "Turn", at: 1, items: items
        )
        XCTAssertEqual(MarblePebblePresentation.items(for: tool, tasks: [turn]), items)
    }

    func testPendingHumanActionsStayOutOfTranscriptUntilResolved() {
        var pendingRow = MarbleEntry(conversationId: "chat", kind: "human_action", text: "", taskId: "turn", at: 2)
        pendingRow.humanAction = MarbleHumanAction(
            id: "human-pending", kind: "question", status: "pending", title: "Question", createdAt: 2
        )
        var resolvedRow = MarbleEntry(conversationId: "chat", kind: "human_action", text: "", taskId: "turn", at: 3)
        resolvedRow.humanAction = MarbleHumanAction(
            id: "human-resolved", kind: "question", status: "answered", title: "Question", createdAt: 2, resolvedAt: 3
        )
        let association = MarbleReasoningAssociation([pendingRow, resolvedRow])
        XCTAssertFalse(association.standalone.contains { $0.id == pendingRow.id })
        XCTAssertTrue(association.standalone.contains { $0.id == resolvedRow.id })
    }

    func testPauseHoldsOnlyChatsWithNothingRunning() {
        let tasks = [MarbleTask(id: "long", conversationId: "researcher", status: "running", owner: "prism", prompt: "", at: 1)]
        XCTAssertTrue(tasks.heldByPause(true, in: "engineer"))
        XCTAssertFalse(tasks.heldByPause(true, in: "researcher"))
        XCTAssertFalse(tasks.heldByPause(false, in: "engineer"))
    }

    func testRevealPreservesOriginalValidatedTextAndBoundsFrameCount() {
        let text = "  A 👩🏽‍💻 reply.\n\n- Next item"
        XCTAssertEqual(MarbleReplyReveal.frames(for: text), [
            "  A ", "  A 👩🏽‍💻 ", "  A 👩🏽‍💻 reply.\n\n",
            "  A 👩🏽‍💻 reply.\n\n- ", "  A 👩🏽‍💻 reply.\n\n- Next ", text,
        ])
        let long = String(repeating: "word ", count: 131)
        let frames = MarbleReplyReveal.frames(for: long)
        XCTAssertLessThanOrEqual(frames.count, MarbleReplyReveal.maximumFrames)
        XCTAssertEqual(frames.last, long)
        XCTAssertEqual(MarbleReplyReveal.frames(for: "Okay."), ["Okay."])
    }

    func testStoppedPartialReplyKeepsItsTextAndOffersRetry() throws {
        let task = MarbleTask(id: "turn", conversationId: "chat", status: "cancelled",
                              owner: "user", prompt: "Do the work", at: 1)
        let entry = MarbleEntry(conversationId: "chat", kind: "assistant", text: "Partial",
                                taskId: task.id, at: 2)
        XCTAssertTrue(MarbleTurnFailure.isStoppedPartialReply(entry, taskStatus: task.status))
        XCTAssertEqual(MarbleTurnFailure.retryID(entry: entry, task: task), task.id)
        XCTAssertFalse(MarbleTurnFailure.isStoppedPartialReply(entry, taskStatus: "completed"))

        let payload = #"{"sequence":2,"conversationId":"chat","taskId":"turn","kind":"reply","data":{"id":"partial","kind":"assistant","text":"Partial","cancelled":true}}"#
        let event = try JSONDecoder().decode(MarbleEvent.self, from: Data(payload.utf8))
        let saved = try XCTUnwrap(MarbleEveryoneTimeline.settling(event, reserved: nil, at: 2))
        let restored = try JSONDecoder().decode(MarbleEntry.self, from: JSONEncoder().encode(saved))
        XCTAssertEqual(restored.text, "Partial")
        XCTAssertTrue(MarbleTurnFailure.isStoppedPartialReply(restored, taskStatus: nil))
        XCTAssertEqual(MarbleTurnFailure.retryID(entry: restored, task: nil), task.id)
    }

    func testCompletedToolFromBeforePageIsNotAppendedBelowNewestReply() {
        func tool(_ id: String, sequence: UInt64) -> MarbleToolActivity {
            var step = MarbleToolActivity(id: id, name: "bash", status: .completed)
            step.entryIDs["chat"] = id
            step.sequence = sequence
            return step
        }
        let reply = MarbleEntry(conversationId: "chat", kind: "assistant", text: "Latest answer",
                               taskId: "visible-turn", at: 200)
        let updated = MarbleToolActivity.insertingLiveRows(
            ["old-turn": [tool("old-tool", sequence: 1)],
             "visible-turn": [tool("visible-tool", sequence: 2)],
             "active-turn": [tool("active-tool", sequence: 3)]],
            into: [reply], activeTasks: ["active-turn"], conversationId: "chat", threadId: nil
        )
        XCTAssertEqual(updated.map(\.id), ["visible-tool", reply.id, "active-tool"])
    }

    func testNarrationRecognizesTheVisibleRosterChatWithoutSpeakingOtherChats() {
        XCTAssertTrue(MarbleReplyNarration.isVisible("dietrich", selected: nil, rosterChat: "dietrich"))
        XCTAssertFalse(MarbleReplyNarration.isVisible("ada", selected: nil, rosterChat: "dietrich"))
        XCTAssertTrue(MarbleReplyNarration.isVisible("private", selected: "private", rosterChat: "dietrich"))
        XCTAssertFalse(MarbleReplyNarration.isVisible("dietrich", selected: "private", rosterChat: "dietrich"))
        XCTAssertFalse(MarbleReplyNarration.isVisible("dietrich", selected: nil, rosterChat: nil))
    }

    func testNarrationUsesFinalReplyAndResetInvalidatesQueuedSpeechByTask() throws {
        var narration = MarbleReplyNarration()
        var entry = MarbleEntry(conversationId: "chat", kind: "assistant", text: "Final answer.",
                                taskId: "one", at: 2)
        XCTAssertNil(narration.finalReply(entry))
        narration.awaitFinal(taskId: "one", conversationId: "chat")
        narration.awaitFinal(taskId: "two", conversationId: "other")
        entry.kind = "reasoning"
        entry.text = "Planning."
        XCTAssertNil(narration.finalReply(entry))
        entry.kind = "assistant"
        entry.text = "Final answer."
        let first = try XCTUnwrap(narration.finalReply(entry))
        XCTAssertNil(narration.finalReply(entry), "SSE and the transcript can report the same reply")

        narration.cancel(taskId: "one")
        XCTAssertFalse(narration.isQueued(first))
        XCTAssertFalse(narration.take(first))
        narration.awaitFinal(taskId: "one", conversationId: "chat")
        entry.text = "Replacement answer."
        let replacement = try XCTUnwrap(narration.finalReply(entry))
        XCTAssertFalse(narration.take(first), "A delayed speech request cannot consume its replacement")
        XCTAssertEqual(replacement.text, "Replacement answer.")
        XCTAssertTrue(narration.take(replacement))

        entry.taskId = "two"
        entry.conversationId = "other"
        let other = try XCTUnwrap(narration.finalReply(entry))
        XCTAssertTrue(narration.take(other))
    }

    func testTextResetClearsOnlyMatchingTaskAndKeepsItsRow() throws {
        func event(_ kind: String, task: String, text: String) throws -> MarbleEvent {
            let json = """
            {"sequence":1,"conversationId":"private-chat","taskId":"\(task)","kind":"\(kind)","data":{"text":"\(text)"}}
            """
            return try JSONDecoder().decode(MarbleEvent.self, from: Data(json.utf8))
        }
        var row = MarbleEntry(conversationId: "everyone", kind: "pending", text: "Planning.",
                              taskId: "ada-turn", at: 42, speaker: "ada", speakerName: "Ada")
        row.serverID = "reserved-row"
        let original = row
        let otherReset = try event("text_reset", task: "marble-turn", text: "")
        XCTAssertNil(MarbleStreamingText.updating(row.text, for: row.taskId, from: otherReset))
        let reset = try event("text_reset", task: row.taskId, text: "")
        row.text = try XCTUnwrap(MarbleStreamingText.updating(row.text, for: row.taskId, from: reset))
        XCTAssertEqual(row.text, "")
        let reasoning = try event("reasoning", task: row.taskId, text: "Planning.")
        XCTAssertNil(MarbleStreamingText.updating(row.text, for: row.taskId, from: reasoning))
        for delta in ["Public ", "answer."] {
            let update = try event("text", task: row.taskId, text: delta)
            row.text = try XCTUnwrap(MarbleStreamingText.updating(row.text, for: row.taskId, from: update))
        }
        XCTAssertEqual(row.text, "Public answer.")
        XCTAssertEqual(row.rowID, original.rowID)
        row.text = original.text
        XCTAssertEqual(row, original)
    }

    func testGroupReservationRekeysAndSettlesInItsOriginalSlot() throws {
        func event(_ kind: String, task: String, data: String) throws -> MarbleEvent {
            let json = """
            {"sequence":1,"conversationId":"everyone","taskId":"\(task)","kind":"\(kind)","data":\(data)}
            """
            return try JSONDecoder().decode(MarbleEvent.self, from: Data(json.utf8))
        }
        let initiallyReserved = try event("entry", task: "queued-ada", data: """
            {"id":"ada-row","kind":"pending","conversationId":"everyone","text":"","at":32,
             "taskId":"queued-ada","speaker":"ada","speakerName":"Ada","thread_id":"thread"}
            """)
        let rekeyed = try event("entry", task: "turn-ada", data: """
            {"id":"ada-row","kind":"pending","conversationId":"everyone","text":"","at":32,
             "taskId":"turn-ada","speaker":"ada","speakerName":"Ada","thread_id":"thread"}
            """)
        let reservation = try XCTUnwrap(initiallyReserved.entryUpdate)
        let update = try XCTUnwrap(rekeyed.entryUpdate)
        var other = reservation
        other.serverID = "ben-row"
        let rows = MarbleEveryoneTimeline.applying([update], to: [reservation, other])
        XCTAssertEqual(rows.map(\.rowID), ["ada-row", "ben-row"])
        XCTAssertEqual(rows.first?.taskId, "turn-ada")
        let failure = try event("reply", task: "turn-ada", data: """
            {"id":"ada-row","kind":"failure","text":"Couldn’t finish the reply.","sender":"Ada",
             "failure":{"category":"transient","retryable":true,"diagnostics":"Timed out"}}
            """)
        let settled = try XCTUnwrap(MarbleEveryoneTimeline.settling(failure, reserved: rows.first, at: 999))
        let finished = MarbleEveryoneTimeline.applying([settled], to: rows)
        XCTAssertEqual(finished.map(\.rowID), rows.map(\.rowID))
        XCTAssertEqual(finished.first?.at, 32)
        XCTAssertEqual(finished.first?.threadId, "thread")
        XCTAssertEqual(finished.first?.speaker, "ada")
        XCTAssertEqual(MarbleTurnFailure.retryID(entry: settled, task: nil), "turn-ada")
        XCTAssertEqual(MarbleEveryoneTimeline.applying([update], to: finished), finished)
    }

    func testResolvedHumanActionLiveRowInsertsChronologically() {
        let first = MarbleEntry(conversationId: "chat", kind: "user", text: "Question", taskId: "first", at: 1)
        let next = MarbleEntry(conversationId: "chat", kind: "user", text: "Next", taskId: "next", at: 3)
        var receipt = MarbleEntry(conversationId: "chat", kind: "human_action", text: "", taskId: "first", at: 2)
        receipt.serverID = "local-receipt"
        receipt.humanAction = MarbleHumanAction(
            id: "local-receipt",
            kind: "question",
            status: "answered",
            title: "Question",
            createdAt: 2,
            resolvedAt: 2,
            turnId: "first",
            taskId: "first"
        )
        let rows = MarbleEveryoneTimeline.applying([receipt], to: [first, next])
        XCTAssertEqual(rows.map(\.id), [first.id, receipt.id, next.id])
    }

    func testLocalHumanActionReceiptIsHiddenWhenDurableRowArrives() {
        let receiptId = MarbleHumanActionReceipts.receiptId(kind: "question", id: "ticket-1")
        var local = MarbleEntry(conversationId: "chat", kind: "human_action", text: "", taskId: "turn", at: 2)
        local.serverID = receiptId
        local.humanAction = MarbleHumanAction(
            id: receiptId,
            kind: "question",
            status: "answered",
            title: "Question",
            createdAt: 2,
            resolvedAt: 2,
            turnId: "turn",
            taskId: "turn",
            payload: .object(["requestId": .string("ticket-1")])
        )
        var durable = MarbleEntry(conversationId: "chat", kind: "human_action", text: "", taskId: "turn", at: 1)
        durable.serverID = "entry-human-1"
        durable.humanAction = MarbleHumanAction(
            id: "human-1",
            kind: "question",
            status: "answered",
            title: "Question",
            createdAt: 1,
            resolvedAt: 2,
            turnId: "turn",
            taskId: "turn",
            payload: .object(["ticket": .string("ticket-1")])
        )
        XCTAssertEqual(MarbleHumanActionReceipts.deduplicating([local]).map(\.id), [local.id])
        XCTAssertEqual(MarbleHumanActionReceipts.deduplicating([local, durable]).map(\.id), [durable.id])
    }

    private func toolEvent(_ kind: String, data: String) throws -> MarbleEvent {
        let json = """
        {"sequence":1,"conversationId":"chat","taskId":"turn","kind":"\(kind)","data":\(data)}
        """
        return try JSONDecoder().decode(MarbleEvent.self, from: Data(json.utf8))
    }

    func testTwoIdenticalToolsFinishByRequestIDAndKeepTheirQuery() throws {
        var calls: [MarbleToolActivity] = []
        for (id, query) in [("one", "other"), ("two", "riemann hypothesis")] {
            let start = try toolEvent("tool_start", data: """
                {"requestId":"\(id)","tool":"web_search","arguments":{"query":"\(query)"}}
                """)
            MarbleToolActivity.apply(start, to: &calls)
            MarbleToolActivity.apply(start, to: &calls)
        }
        let end = try toolEvent("tool_end", data: #"{"requestId":"two","tool":"web_search","isError":false}"#)
        MarbleToolActivity.apply(end, to: &calls)
        XCTAssertEqual(calls.map(\.status), [.running, .completed])
        XCTAssertEqual(calls.last?.title, "Searched the web")
        XCTAssertEqual(calls.last?.query, "riemann hypothesis")
    }

    func testFailedToolDoesNotUseRawProviderErrorAsSummary() throws {
        let end = try toolEvent("tool_end", data: #"{"tool":"web_search","isError":true,"text":"raw provider error"}"#)
        var calls: [MarbleToolActivity] = []
        MarbleToolActivity.apply(end, to: &calls)
        XCTAssertEqual(calls.first?.status, .failed)
        XCTAssertNil(calls.first?.query)
        XCTAssertEqual(calls.first?.title, "Couldn’t search the web")
    }

    func testFailedToolDetailsStayWithTheReplyAndNameTheAction() throws {
        var calls: [MarbleToolActivity] = []
        let start = try toolEvent("tool_start", data: #"{"callId":"shell","name":"bash","title":"printf hello"}"#)
        MarbleToolActivity.apply(start, to: &calls)
        let label = calls.first?.title
        let end = try toolEvent("tool_end", data: #"{"callId":"shell","text":"hello","isError":true}"#)
        MarbleToolActivity.apply(end, to: &calls)
        let tool = try XCTUnwrap(calls.first)
        XCTAssertEqual(label, "Ran printf")
        XCTAssertEqual(tool.title, "Couldn’t run printf")
        XCTAssertEqual(tool.details?.command, "printf hello")
        XCTAssertEqual(tool.details?.output, "hello")
        XCTAssertEqual(tool.status, .failed)
        var row = MarbleEntry(conversationId: "chat", kind: "tool", text: tool.transcriptText, taskId: "turn", at: 1)
        row.toolDetails = tool.details
        let reply = MarbleEntry(conversationId: "chat", kind: "assistant", text: "Reply", taskId: "turn", at: 2)
        let later = MarbleEntry(conversationId: "chat", kind: "user", text: "Next", taskId: "next", at: 3)
        let running = MarbleReasoningAssociation([row])
        let timeline = MarbleReasoningAssociation([row, reply, later])
        XCTAssertEqual(timeline.standalone, [row, reply, later])
        XCTAssertEqual(timeline.tools, running.tools)
        XCTAssertEqual(timeline.tools[row.id], [row])
        XCTAssertEqual(MarbleToolActivity(id: "list", name: "bash", query: "ls -l appendix.pdf",
                                          status: .running).title, "Listed appendix.pdf")
    }

    func testPebbleTasksParseNestedAndAlternateBatchShapes() throws {
        let direct = try JSONDecoder().decode(
            MarbleJSON.self,
            from: Data(#"{"tasks":[{"task":"One"},{"task":"Two"},{"task":"Three"}]}"#.utf8)
        )
        XCTAssertEqual(MarbleToolActivity.pebbleTasks(from: direct), ["One", "Two", "Three"])

        let nested = try JSONDecoder().decode(
            MarbleJSON.self,
            from: Data(#"{"input":"{\"items\":[{\"title\":\"One\"},{\"prompt\":\"Two\"},\"Three\"]}"}"#.utf8)
        )
        XCTAssertEqual(MarbleToolActivity.pebbleTasks(from: nested), ["One", "Two", "Three"])
    }

    func testRunSubagentsToolStartParsesEveryPebble() throws {
        var calls: [MarbleToolActivity] = []
        MarbleToolActivity.apply(
            try toolEvent(
                "tool_start",
                data: #"{"callId":"batch","tool":"run_subagents","arguments":{"tasks":[{"task":"One"},{"task":"Two"},{"task":"Three"}]}}"#
            ),
            to: &calls
        )
        XCTAssertEqual(calls.first?.isSubagent, true)
        XCTAssertEqual(calls.first?.pebbleTasks, ["One", "Two", "Three"])
    }

    func testShellProgressAccumulatesDeltasAndEndKeepsExitCodeAndDuration() throws {
        var calls: [MarbleToolActivity] = []
        MarbleToolActivity.apply(
            try toolEvent("tool_start", data: #"{"callId":"shell-1","tool":"bash","arguments":{"command":"printf hello"}}"#),
            to: &calls
        )
        MarbleToolActivity.apply(
            try toolEvent("tool_progress", data: #"{"callId":"shell-1","delta":"Hello "}"#),
            to: &calls
        )
        MarbleToolActivity.apply(
            try toolEvent("tool_progress", data: #"{"callId":"shell-1","delta":"world."}"#),
            to: &calls
        )
        XCTAssertEqual(calls.first?.details?.output, "Hello world.")

        MarbleToolActivity.apply(
            try toolEvent("tool_end", data: #"{"callId":"shell-1","text":"Hello world.","elapsedMs":420,"exitCode":0,"isError":false}"#),
            to: &calls
        )
        XCTAssertEqual(calls.first?.status, .completed)
        XCTAssertEqual(calls.first?.details?.elapsedMs, 420)
        XCTAssertEqual(calls.first?.details?.exitCode, 0)

        let reasoningEnd = try toolEvent("reasoning_end", data: #"{"durationMs":12000}"#)
        XCTAssertEqual(reasoningEnd.data.durationMs, 12_000)
    }

    func testTimeLabelsSeparateDaysAndGapsOverFiveMinutes() {
        let base = UInt64(Calendar.current.startOfDay(for: Date()).timeIntervalSince1970 * 1000)
        let rows = [1_000, 301_000, 602_000, 172_800_000].map { offset in
            MarbleEntry(conversationId: "chat", kind: "user", text: String(offset),
                        taskId: String(offset), at: base + UInt64(offset))
        }
        let labels = MarbleReasoningAssociation(rows).timestamps
        XCTAssertNotNil(labels[rows[0].id])
        XCTAssertNil(labels[rows[1].id])
        XCTAssertNotNil(labels[rows[2].id])
        XCTAssertNotNil(labels[rows[3].id])
    }

    func testTimestampNormalizationSuppressesEpochAndClampsFutureRelativeTimes() {
        let seconds: UInt64 = 1_769_904_000
        let now = Date(timeIntervalSince1970: Double(seconds))
        let locale = Locale(identifier: "en_US")
        XCTAssertEqual(MarbleMessageTime.date(seconds), MarbleMessageTime.date(seconds * 1_000))
        XCTAssertEqual(MarbleMessageTime.relativeLabel(seconds + 59, now: now, locale: locale), "now")
        XCTAssertEqual(MarbleMessageTime.relativeLabel((seconds + 1) * 1_000, now: now, locale: locale), "now")
        XCTAssertNil(MarbleMessageTime.relativeLabel(1, now: now, locale: locale))
        let epoch = MarbleEntry(conversationId: "chat", kind: "user", text: "Hello", taskId: "", at: 1)
        XCTAssertNil(MarbleReasoningAssociation([epoch]).timestamps[epoch.id])
    }

    func testNamelessEndUpdatesMatchingCallAndKeepsEveryoneAttribution() throws {
        var calls: [MarbleToolActivity] = []
        let start = try toolEvent("tool_start", data: #"{"callId":"call-7","tool":"bash","sender":"Ada","entry_id":"tool-7"}"#)
        let end = try toolEvent("tool_end", data: #"{"callId":"call-7","requestId":"approval","approved":false,"isError":true}"#)
        MarbleToolActivity.apply(start, to: &calls)
        MarbleToolActivity.apply(end, to: &calls)
        XCTAssertEqual(calls.count, 1)
        XCTAssertEqual(calls.first?.name, "bash")
        XCTAssertEqual(calls.first?.sender, "Ada")
        XCTAssertEqual(calls.first?.entryIDs["chat"], "tool-7")
        XCTAssertEqual(calls.first?.status, .denied)
    }

    func testSettledFinalizesOnlyRunningCalls() throws {
        var calls: [MarbleToolActivity] = []
        for id in ["one", "two"] {
            let start = try toolEvent("tool_start", data: #"{"callId":"\#(id)","tool":"bash"}"#)
            MarbleToolActivity.apply(start, to: &calls)
        }
        MarbleToolActivity.apply(try toolEvent("tool_end", data: #"{"callId":"two","isError":true}"#), to: &calls)
        MarbleToolActivity.finishRunning(&calls)
        XCTAssertEqual(calls.map(\.status), [.finished, .failed])
        MarbleToolActivity.apply(try toolEvent("tool_end", data: #"{"callId":"one","isError":false}"#), to: &calls)
        XCTAssertEqual(calls.map(\.status), [.completed, .failed])
    }

    func testFailurePresentationLeavesNormalAnswersAlone() {
        let failure = MarbleEntry.preview(kind: "assistant", text: "[Generation failed]\nReason: provider error")
        XCTAssertTrue(MarbleTurnFailure.representsFailure(failure, status: nil))
        let quoted = MarbleEntry.preview(kind: "user", text: "[Generation failed] I saw this yesterday")
        XCTAssertFalse(MarbleTurnFailure.representsFailure(quoted, status: nil))
        let structured = MarbleEntry.preview(kind: "system", text: "raw provider error")
        XCTAssertTrue(MarbleTurnFailure.representsFailure(structured, status: "failed"))
        XCTAssertNil(MarbleTurnFailure.message(for: "completed"))
    }

    func testDurableToolRowUsesSamePlainTitleAndStatusAsLiveTool() {
        let entry = MarbleEntry.preview(kind: "tool", text: "web_search · riemann · hypothesis · ok")
        let tool = MarbleToolActivity.fromTranscript(entry)
        XCTAssertEqual(tool?.title, "Searched the web")
        XCTAssertEqual(tool?.status, .completed)
        XCTAssertEqual(tool?.query, "riemann · hypothesis")
    }

    func testStructuredFailureUsesTheHostRetryFlagWithoutATaskSnapshot() throws {
        let json = """
        {"id":"entry","kind":"failure","conversationId":"everyone","at":32,
         "taskId":"failed-agent-turn","text":"Couldn't get a reply from the model. Try again.",
         "failure":{"category":"provider_rejected","retryable":true,"diagnostics":"Sanitized details"}}
        """
        var failure = try JSONDecoder().decode(MarbleEntry.self, from: Data(json.utf8))
        XCTAssertTrue(MarbleTurnFailure.representsFailure(failure, status: nil))
        XCTAssertEqual(failure.failure?.diagnostics, "Sanitized details")
        XCTAssertEqual(MarbleTurnFailure.retryID(entry: failure, task: nil), "failed-agent-turn")
        failure.failure = MarbleFailureInfo(category: "unknown", retryable: false, diagnostics: "")
        let task = MarbleTask(id: "failed-agent-turn", conversationId: "everyone", status: "failed",
                              owner: "agent", prompt: "retryable on old hosts", at: 31)
        XCTAssertNil(MarbleTurnFailure.retryID(entry: failure, task: task))
    }

    func testReasoningAttachesToItsOwnReplyWhenTurnsInterleave() {
        let a = MarbleEntry(conversationId: "everyone", kind: "reasoning", text: "Ada thought", taskId: "a", at: 1)
        let b = MarbleEntry(conversationId: "everyone", kind: "reasoning", text: "Ben thought", taskId: "b", at: 2)
        let reply = MarbleEntry(conversationId: "everyone", kind: "assistant", text: "Ben replied", taskId: "b", at: 3)
        let failure = MarbleEntry(conversationId: "everyone", kind: "failure", text: "Ada failed", taskId: "a", at: 4)
        let rows = MarbleReasoningAssociation([a, b, reply, failure])
        XCTAssertEqual(rows.standalone, [reply, failure])
        XCTAssertEqual(rows.attached, [reply.id: "Ben thought", failure.id: "Ada thought"])
    }

    func testPersistedEveryoneReasoningSharesTheLiveReplySlotAcrossRefreshAndRelaunch() throws {
        func row(_ id: String, kind: String, text: String, agent: String) -> MarbleEntry {
            var entry = MarbleEntry(conversationId: "everyone", kind: kind, text: text,
                                    taskId: "\(agent)-turn", at: 1, speakerName: agent)
            entry.serverID = id
            return entry
        }
        let user = row("group-message", kind: "user", text: "@everyone", agent: "Member")
        let marble = row("marble-reply", kind: "pending", text: "", agent: "Marble")
        let dietrich = row("dietrich-reply", kind: "pending", text: "", agent: "Dietrich")
        let older = row("older-reply", kind: "assistant", text: "Earlier", agent: "Ada")
        let marbleReasoning = row("private-marble-reasoning-everyone", kind: "reasoning",
                                  text: "Marble's plan", agent: "Marble")
        let dietrichReasoning = row("private-dietrich-reasoning-everyone", kind: "reasoning",
                                    text: "Dietrich's plan", agent: "Dietrich")
        var marbleReply = marble
        marbleReply.kind = "assistant"
        marbleReply.text = "Marble's answer"
        var dietrichReply = dietrich
        dietrichReply.kind = "assistant"
        dietrichReply.text = "Dietrich's answer"
        let current = [older, user, marble, dietrich]
        let live = [marbleReply, dietrichReply]
        let page = [user, marbleReasoning, marbleReply, dietrichReasoning, dietrichReply]
        let (refreshed, _) = MarbleHistoryWindow.refreshing(
            current, before: older.id, with: page, nextBefore: user.id
        )
        let withLiveUpdates = MarbleEveryoneTimeline.applying(live, to: refreshed)
        XCTAssertEqual(withLiveUpdates.map(\.id), ([older] + page).map(\.id))
        let relaunched = try JSONDecoder().decode([MarbleEntry].self, from: JSONEncoder().encode(withLiveUpdates))
        let transcript = MarbleReasoningAssociation(relaunched)
        XCTAssertEqual(transcript.standalone, [older, user, marbleReply, dietrichReply])
        XCTAssertEqual(transcript.attached, [
            marble.id: marbleReasoning.text,
            dietrich.id: dietrichReasoning.text,
        ])
    }

    func testCompletedToolRowsSitBeforeSingleFinalAnswerButKeepMidTurnChronology() {
        var answer = MarbleEntry(conversationId: everyoneConversationId, kind: "assistant",
                                 text: "Done checking.", taskId: "turn-1", at: 100)
        answer.serverID = "ans-1"
        var tool1 = MarbleEntry(conversationId: everyoneConversationId, kind: "tool",
                                text: "bash · ls · ok", taskId: "turn-1", at: 105)
        tool1.serverID = "tool-1"
        var tool2 = MarbleEntry(conversationId: everyoneConversationId, kind: "tool",
                                text: "read · README.md · ok", taskId: "turn-1", at: 110)
        tool2.serverID = "tool-2"

        let single = MarbleReasoningAssociation([answer, tool1, tool2])
        XCTAssertEqual(single.standalone.map(\.id), ["tool-1", "ans-1"])
        XCTAssertEqual(single.tools["tool-1"]?.map(\.id), ["tool-1", "tool-2"])

        // Genuine mid-turn text followed by a tool call and final answer keeps chronological order.
        var midText = MarbleEntry(conversationId: "chat", kind: "assistant",
                                  text: "Let me check that.", taskId: "turn-2", at: 200)
        midText.serverID = "mid-2"
        var midTool = MarbleEntry(conversationId: "chat", kind: "tool",
                                  text: "bash · pwd · ok", taskId: "turn-2", at: 210)
        midTool.serverID = "tool-2b"
        var finalText = MarbleEntry(conversationId: "chat", kind: "assistant",
                                    text: "Here is the result.", taskId: "turn-2", at: 220)
        finalText.serverID = "final-2"
        let multi = MarbleReasoningAssociation([midText, midTool, finalText])
        XCTAssertEqual(multi.standalone.map(\.id), ["mid-2", "tool-2b", "final-2"])
    }

    func testPrependAnchorPreservesReadingPositionInsideViewportFillingReply() throws {
        // One tall reply starts at y=14 and fills the viewport; reader is at y=120.
        let anchor = try XCTUnwrap(MarblePrependAnchor.capture(
            rowPositions: ["long-reply": 14],
            contentY: 120
        ))
        XCTAssertEqual(anchor.id, "long-reply")
        XCTAssertEqual(anchor.rowY, 14)
        XCTAssertEqual(anchor.offset, 120)

        // Prepending 900pt of older messages moves long-reply to y=914.
        let restored = try XCTUnwrap(anchor.restoredOffset(for: 914))
        XCTAssertEqual(restored.targetY, 1020)
        // A second lazy-layout refinement of +40pt shifts target by +40pt.
        let refined = try XCTUnwrap(restored.next.restoredOffset(for: 954))
        XCTAssertEqual(refined.targetY, 1060)

        // When scrolled to y=0 above top padding, fall back to the first row.
        let topAnchor = try XCTUnwrap(MarblePrependAnchor.capture(
            rowPositions: ["first": 14, "second": 96],
            contentY: 0
        ))
        XCTAssertEqual(topAnchor.id, "first")
    }

    func testPrependAnchorStopsAfterThreeIncreasingRowMeasurements() throws {
        var anchor = try XCTUnwrap(MarblePrependAnchor.capture(
            rowPositions: ["long-reply": 10],
            contentY: 100
        ))

        for rowY in [20.0, 30.0, 40.0] {
            anchor = try XCTUnwrap(anchor.restoredOffset(for: rowY)).next
        }

        XCTAssertEqual(anchor.passes, 3)
        XCTAssertNil(anchor.restoredOffset(for: 50))
    }

    func testStreamPacerAdaptsToBacklogWithoutBurstsAndSnapsToWords() {
        var pacer = MarbleStreamPacer()
        let burst = String(repeating: "steady streaming output ", count: 40) // 960 bytes
        pacer.start(total: 40, streaming: true, resumedFrom: nil, now: 10.0)
        XCTAssertFalse(pacer.caughtUp)
        XCTAssertGreaterThanOrEqual(pacer.rate, MarbleStreamPacer.pace)
        XCTAssertLessThanOrEqual(pacer.rate, MarbleStreamPacer.cap)

        // A large burst arrives 0.2s later: rate speeds up smoothly and stays capped.
        let initialRate = pacer.rate
        pacer.arrive(total: burst.utf8.count, streaming: true, now: 10.2)
        XCTAssertGreaterThan(pacer.rate, initialRate)
        XCTAssertLessThanOrEqual(pacer.rate, MarbleStreamPacer.cap)

        // Mid-reveal snaps cleanly to a word boundary and never dumps the entire burst immediately.
        let mid = pacer.visibleText(in: burst, at: 10.5)
        XCTAssertGreaterThan(mid.utf8.count, 0)
        XCTAssertLessThan(mid.utf8.count, burst.utf8.count)
        XCTAssertTrue(burst.hasPrefix(mid))

        // After enough time passes, full text is visible.
        let end = pacer.visibleText(in: burst, at: 20.0)
        XCTAssertEqual(end, burst)
    }
}
