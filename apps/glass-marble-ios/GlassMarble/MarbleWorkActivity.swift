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
    private var presentations: [String: Presentation] = [:]
    private var dismissedTasks: Set<String> = []
    private var updateTask: Task<Void, Never>?

    var hasActivity: Bool {
        presentations.values.contains {
            $0.activity.activityState == .active || $0.activity.activityState == .stale
        }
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
                let id = activity.content.state.taskID
                if activity.attributes.hostID == hostID && presentations[id] == nil {
                    presentations[id] = Presentation(activity: activity, content: activity.content)
                } else {
                    enqueue { await activity.end(nil, dismissalPolicy: .immediate) }
                }
            }
            self.hostID = hostID
        }

        let running = Set(states.map(\.taskID))
        dismissedTasks.formIntersection(running)
        for (id, presentation) in presentations {
            let activity = presentation.activity
            if !running.contains(id) {
                presentations.removeValue(forKey: id)
                enqueue { await activity.end(nil, dismissalPolicy: .immediate) }
            } else if activity.activityState == .dismissed || activity.activityState == .ended {
                presentations.removeValue(forKey: id)
                dismissedTasks.insert(id)
            }
        }
        let now = Date.now
        for var state in states {
            // The Island can choose either activity. Give each one the same view of the other turns.
            if states.count > 1 {
                let id = state.taskID
                let peers = states.lazy.filter { $0.taskID != id }.prefix(2)
                state.concurrentWork = .init(
                    names: peers.map(\.agentName),
                    count: states.count - 1,
                    peers: peers.map { .init(name: $0.agentName, glyph: $0.glyph, hue: $0.hue) }
                )
            }
            let content = ActivityContent(state: state, staleDate: now.addingTimeInterval(45))
            if var presentation = presentations[state.taskID] {
                if presentation.content.state == state {
                    guard streamIsLive, (presentation.content.staleDate ?? now).timeIntervalSince(now) <= 25 else {
                        continue
                    }
                }
                presentation.content = content
                presentations[state.taskID] = presentation
                let activity = presentation.activity
                enqueue { await activity.update(content) }
            } else if canStart, !dismissedTasks.contains(state.taskID), ActivityAuthorizationInfo().areActivitiesEnabled {
                do {
                    let activity = try LiveActivity.request(
                        attributes: .init(hostID: hostID), content: content, pushType: nil
                    )
                    presentations[state.taskID] = Presentation(activity: activity, content: content)
                } catch {
                    Self.log.debug("Could not start work Live Activity: \(error.localizedDescription, privacy: .public)")
                }
            }
        }
    }

    func end() {
        for presentation in presentations.values {
            let activity = presentation.activity
            enqueue { await activity.end(nil, dismissalPolicy: .immediate) }
        }
        presentations.removeAll()
        dismissedTasks.removeAll()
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
