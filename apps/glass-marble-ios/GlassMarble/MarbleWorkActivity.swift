import ActivityKit
import CryptoKit
import Foundation
import OSLog

@MainActor
final class MarbleWorkActivity {
    typealias State = MarbleWorkActivityAttributes.ContentState
    private typealias LiveActivity = Activity<MarbleWorkActivityAttributes>

    private static let log = Logger(subsystem: "com.wanazhar.glassmarble", category: "work-activity")
    private struct Presentation {
        let activity: LiveActivity
        var content: ActivityContent<State>
    }

    private var hostID: String?
    private var presentation: Presentation?
    private var dismissedTasks: Set<String> = []
    private var updateTask: Task<Void, Never>?

    var hasActivity: Bool {
        presentation?.activity.activityState == .active || presentation?.activity.activityState == .stale
    }

    static func hostID(_ url: URL) -> String {
        SHA256.hash(data: Data(url.absoluteString.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    func present(_ states: [State], hostID: String, canStart: Bool, streamIsLive: Bool) {
        if self.hostID != hostID {
            end()
            let activities = LiveActivity.activities.filter {
                $0.activityState == .active || $0.activityState == .stale
            }
            for activity in activities {
                if activity.attributes.hostID == hostID,
                   activity.content.state.aggregateTaskIDs != nil, presentation == nil {
                    presentation = Presentation(activity: activity, content: activity.content)
                } else {
                    enqueue { await activity.end(nil, dismissalPolicy: .immediate) }
                    MarbleDiagnostics.shared.log("live_activity_post", fields: [
                        "type": "work",
                        "action": "end_stale",
                        "activityId": activity.id,
                        "dedupeKey": "work|\(activity.attributes.hostID)|stale",
                        "eventId": "work|\(activity.id)|stale",
                    ])
                }
            }
            self.hostID = hostID
        }

        let running = Set(states.map(\.taskID))
        dismissedTasks.formIntersection(running)
        if let presentation, !hasActivity {
            dismissedTasks.formUnion(running.intersection(presentation.content.state.listedTaskIDs))
            self.presentation = nil
        }

        let aggregate = states.first.map { primary in
            var state = primary
            state.aggregateTaskIDs = states.map(\.taskID)
            if states.count > 1 {
                let peers = states.dropFirst().prefix(2)
                state.concurrentWork = .init(
                    names: peers.map(\.agentName),
                    count: states.count - 1,
                    peers: peers.map { .init(name: $0.agentName, glyph: $0.glyph, hue: $0.hue) }
                )
            }
            return state
        }
        let change = MarbleWorkActivityChange.between(presentation?.content.state, aggregate)
        guard let aggregate else {
            if change == .end { end() }
            return
        }
        let now = Date.now
        let content = ActivityContent(state: aggregate, staleDate: now.addingTimeInterval(45))
        if var presentation {
            guard change == .update ||
                (streamIsLive && (presentation.content.staleDate ?? now).timeIntervalSince(now) <= 25) else { return }
            presentation.content = content
            self.presentation = presentation
            let activity = presentation.activity
            enqueue { await activity.update(content) }
            log(action: "update", state: aggregate, activityId: activity.id)
        } else if change == .start, canStart, !running.isSubset(of: dismissedTasks),
                  ActivityAuthorizationInfo().areActivitiesEnabled {
            do {
                let activity = try LiveActivity.request(attributes: .init(hostID: hostID), content: content, pushType: nil)
                presentation = Presentation(activity: activity, content: content)
                log(action: "start", state: aggregate, activityId: activity.id)
            } catch {
                Self.log.debug("Could not start work Live Activity: \(error.localizedDescription, privacy: .public)")
            }
        }
    }

    func end() {
        if let presentation {
            let activity = presentation.activity
            enqueue { await activity.end(nil, dismissalPolicy: .immediate) }
            log(action: "end", state: presentation.content.state, activityId: activity.id)
        }
        presentation = nil
        dismissedTasks.removeAll()
    }

    private func log(action: String, state: State, activityId: String) {
        let taskIds = state.aggregateTaskIDs ?? [state.taskID]
        MarbleDiagnostics.shared.log("live_activity_post", fields: [
            "type": "work",
            "action": action,
            "activityId": activityId,
            "dedupeKey": "work|\(hostID ?? "")|\(taskIds.joined(separator: ","))",
            "eventId": taskIds.joined(separator: ","),
            "taskCount": taskIds.count,
            "agentName": state.agentName,
            "phase": state.phase.rawValue,
            "needsYouReason": state.needsYouReason ?? "",
        ])
    }

    private func enqueue(_ update: @escaping @MainActor () async -> Void) {
        let previous = updateTask
        updateTask = Task {
            await previous?.value
            await update()
        }
    }

    func waitForChanges() async { await updateTask?.value }
}
