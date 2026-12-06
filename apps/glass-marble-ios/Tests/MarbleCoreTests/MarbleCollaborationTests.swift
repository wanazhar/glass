import Foundation
import XCTest
@testable import MarbleCore

final class MarbleCollaborationTests: XCTestCase {
    func testStatusMappingForHandoffsAndPebbles() {
        XCTAssertEqual(MarbleCollaboration.status(forHandoff: "asked"), .asked)
        XCTAssertEqual(MarbleCollaboration.status(forHandoff: "finished"), .replied)
        XCTAssertEqual(MarbleCollaboration.status(forHandoff: "refused"), .notAsked)
        XCTAssertEqual(MarbleCollaboration.status(forHandoff: "failed"), .couldntFinish)
        XCTAssertEqual(MarbleCollaboration.status(forHandoff: "unexpected"), .couldntFinish)
        XCTAssertEqual(MarbleCollaboration.status(forPebble: .running), .running)
        XCTAssertEqual(MarbleCollaboration.status(forPebble: .completed), .done)
        XCTAssertEqual(MarbleCollaboration.status(forPebble: .finished), .done)
        XCTAssertEqual(MarbleCollaboration.status(forPebble: .failed), .failed)
        XCTAssertEqual(MarbleCollaboration.status(forPebble: .denied), .failed)
        XCTAssertEqual(MarbleCollaboration.status(forPebble: .stopped), .failed)
        XCTAssertEqual(MarbleCollaboration.status(forPebble: .refused), .failed)
    }

    func testAskedAndFinishedRowsMergeIntoOneSettledItem() {
        let asked = handoff(status: "asked", at: 1_700_000_000_000)
        let reply = handoff(status: "finished", summary: "Found the cause.", at: 1_700_000_012_000)

        let items = MarbleCollaboration.items(entries: [asked, reply], liveTools: [])

        XCTAssertEqual(items.count, 1)
        XCTAssertEqual(items[0].status, .replied)
        XCTAssertEqual(items[0].summary, "Found the cause.")
        XCTAssertEqual(items[0].started, Date(timeIntervalSince1970: 1_700_000_000))
        XCTAssertEqual(items[0].ended, Date(timeIntervalSince1970: 1_700_000_012))
    }

    func testStatusLinePrioritizesRunningPebblesThenOpenDelegationAskAndHandoff() {
        let running = pebble(status: .running, tasks: ["one", "two"])
        XCTAssertEqual(MarbleCollaboration.statusLine([running], workingName: "Lead"),
                       "Researcher is running 2 pebbles")
        XCTAssertEqual(MarbleCollaboration.statusLine([pebble(status: .running, tasks: ["one"])], workingName: "Lead"),
                       "Researcher is running 1 pebble")

        let delegate = collaboration(kind: .delegate, from: "Lead", to: "Researcher")
        let secondDelegate = collaboration(kind: .delegate, from: "Lead", to: "Finance")
        XCTAssertEqual(MarbleCollaboration.statusLine([delegate, secondDelegate], workingName: "Marble"),
                       "Lead will combine the replies when Researcher and Finance finish")
        XCTAssertEqual(MarbleCollaboration.statusLine([delegate], workingName: "Marble"),
                       "Lead will combine the replies when Researcher finishes")

        let ask = collaboration(kind: .ask, from: "Researcher", to: "Finance")
        XCTAssertEqual(MarbleCollaboration.statusLine([delegate, ask], workingName: "Marble"),
                       "Lead will combine the replies when Researcher finishes")
        XCTAssertEqual(MarbleCollaboration.statusLine([ask], workingName: "Marble"), "Researcher asked Finance")

        let handoff = collaboration(kind: .handoff, from: "Lead", to: "Researcher")
        XCTAssertEqual(MarbleCollaboration.statusLine([handoff], workingName: "Marble"),
                       "Lead handed this to Researcher")
    }

    func testStatusLineSettledPebblesAndNoActivityCases() {
        XCTAssertEqual(MarbleCollaboration.statusLine([pebble(status: .completed, tasks: ["one"])], workingName: "Lead"),
                       "1 pebble finished")
        XCTAssertEqual(MarbleCollaboration.statusLine([pebble(status: .finished, tasks: ["one", "two"])], workingName: "Lead"),
                       "2 pebbles finished")
        XCTAssertEqual(MarbleCollaboration.statusLine([pebble(status: .failed, tasks: ["one", "two"])], workingName: "Lead"),
                       "Couldn't finish 2 pebbles")
        XCTAssertNil(MarbleCollaboration.statusLine([], workingName: "Lead"))
        XCTAssertNil(MarbleCollaboration.statusLine([
            collaboration(kind: .ask, from: "Researcher", to: "Finance", status: .replied)
        ], workingName: "Lead"))
    }

    func testSectionsGroupLeadRoutesAndMoveThemToAsksForOtherChats() {
        let ask = collaboration(kind: .ask, from: "Ada", to: "Ben")
        let followUp = collaboration(kind: .followUp, from: "Ada", to: "Ben")
        let handoff = collaboration(kind: .handoff, from: "Lead", to: "Researcher")
        let delegate = collaboration(kind: .delegate, from: "Lead", to: "Finance")
        let pebbles = pebble(status: .running, tasks: ["one"])
        let items = [ask, followUp, handoff, delegate, pebbles]

        let leadSections = MarbleCollaboration.sections(items, chatMarbleId: "lead")
        XCTAssertEqual(leadSections.map(\.title), ["Asks", "Hand-offs and delegations", "Pebbles"])
        XCTAssertEqual(leadSections[0].items.map(\.kind), [.ask, .followUp])
        XCTAssertEqual(leadSections[1].items.map(\.kind), [.handoff, .delegate])

        let otherSections = MarbleCollaboration.sections(items, chatMarbleId: "researcher")
        XCTAssertEqual(otherSections.map(\.title), ["Asks", "Pebbles"])
        XCTAssertEqual(otherSections[0].items.map(\.kind), [.ask, .followUp, .handoff, .delegate])
        XCTAssertEqual(MarbleCollaboration.sections([], chatMarbleId: "lead"), [])
    }

    func testPebbleTasksParseRealShapedArgumentsAndPopulateLiveActivity() throws {
        let arguments = try JSONDecoder().decode(
            MarbleJSON.self,
            from: #"{"tasks":[{"title":"First","task":"Check source A"},{"title":"Second","task":"Check source B"}]}"#.data(using: .utf8)!
        )
        XCTAssertEqual(MarbleToolActivity.pebbleTasks(from: arguments), ["Check source A", "Check source B"])

        let event = try toolEvent("tool_start", data: #"{"callId":"call-1","tool":"subagent","arguments":{"tasks":[{"title":"First","task":"Check source A"},{"title":"Second","task":"Check source B"}]},"sender":"Researcher","entry_id":"entry-1"}"#)
        var calls: [MarbleToolActivity] = []
        MarbleToolActivity.apply(event, to: &calls)
        XCTAssertEqual(calls.first?.pebbleTasks, ["Check source A", "Check source B"])
        XCTAssertEqual(calls.first?.details?.pebbleTasks, ["Check source A", "Check source B"])
    }

    private func handoff(status: String, summary: String = "", at: UInt64) -> MarbleEntry {
        MarbleEntry(
            conversationId: "chat", kind: "handoff", text: "", taskId: "turn", at: at,
            handoff: MarbleHandoff(
                from: "researcher", fromName: "Researcher", to: "finance", toName: "Finance",
                instruction: "Check the figures", status: status, summary: summary
            )
        )
    }

    private func collaboration(
        kind: MarbleCollaborationItem.Kind,
        from: String,
        to: String,
        status: MarbleCollaborationStatus = .asked
    ) -> MarbleCollaborationItem {
        MarbleCollaborationItem(
            id: "\(kind.rawValue)-\(from)-\(to)", kind: kind,
            fromId: from.lowercased(), fromName: from, toId: to.lowercased(), toName: to,
            instruction: "Check the work", status: status, summary: "",
            started: nil, ended: nil, pebbleCount: 0, pebbleTasks: []
        )
    }

    private func pebble(status: MarbleToolActivity.Status, tasks: [String]) -> MarbleCollaborationItem {
        MarbleCollaborationItem(
            id: "pebbles", kind: .pebbles, fromId: "researcher", fromName: "Researcher",
            toId: "", toName: "", instruction: tasks.joined(separator: "\n"),
            status: MarbleCollaboration.status(forPebble: status), summary: "",
            started: nil, ended: nil, pebbleCount: tasks.count, pebbleTasks: tasks
        )
    }
}

private func toolEvent(_ kind: String, data: String) throws -> MarbleEvent {
    try JSONDecoder().decode(
        MarbleEvent.self,
        from: #"{"sequence":7,"conversationId":"chat","taskId":"turn","kind":"\#(kind)","data":\#(data)}"#.data(using: .utf8)!
    )
}
