import ActivityKit
import AppIntents
import Foundation

struct MarbleWorkActivityAttributes: ActivityAttributes {
    struct PeerAgent: Codable, Hashable {
        let name: String
        let glyph: String
        let hue: Int
    }

    struct ConcurrentWork: Codable, Hashable {
        let names: [String]
        let count: Int
        var peers: [PeerAgent] = []
    }

    struct ContentState: Codable, Hashable {
        let taskID: String
        let agentName: String
        let glyph: String
        let hue: Int
        let isEveryone: Bool
        let phase: MarbleWorkPhase
        let startedAt: Date
        var toolLabel: String? = nil
        var concurrentWork: ConcurrentWork? = nil
        var aggregateTaskIDs: [String]? = nil
        var needsYouReason: String? = nil
        var conversationId: String? = nil
        var approvalId: String? = nil

        var listedTaskIDs: [String] {
            (aggregateTaskIDs ?? [taskID]).filter { !$0.hasPrefix("needs-you:") }
        }
    }

    let hostID: String
}

struct MarbleStopTurnIntent: LiveActivityIntent {
    static let title: LocalizedStringResource = "Stop listed turns"
    static let isDiscoverable = false

    @Parameter(title: "Turns") var taskIDs: [String]
    @Parameter(title: "Host") var hostID: String

    init() {}

    init(taskIDs: [String], hostID: String) {
        self.taskIDs = taskIDs
        self.hostID = hostID
    }

    @MainActor
    func perform() async throws -> some IntentResult {
        #if !MARBLE_WIDGET_EXTENSION
        try await MarbleStore.stopTurnsFromLiveActivity(taskIDs: taskIDs, hostID: hostID)
        #endif
        return .result()
    }
}
