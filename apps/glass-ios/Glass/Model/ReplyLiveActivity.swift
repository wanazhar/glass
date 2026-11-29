import ActivityKit
import Observation
import os
import UIKit

@MainActor @Observable
final class ReplyLiveActivityDiagnostics {
    static let shared = ReplyLiveActivityDiagnostics()
    var lastResult = "Not requested yet"
}

@MainActor
final class ReplyLiveActivity {
    typealias State = ReplyActivityAttributes.ContentState

    private static let logger = Logger(subsystem: "com.wanazhar.glass", category: "reply-live-activity")
    private var activity: Activity<ReplyActivityAttributes>?
    private var attempted = false
    private var latest: State?
    private var publisher: Task<Void, Never>?

    static func clearPreviousLaunch() {
        let previous = Set(Activity<ReplyActivityAttributes>.activities.map(\.id))
        Task.detached {
            for activity in Activity<ReplyActivityAttributes>.activities where previous.contains(activity.id) {
                await activity.end(nil, dismissalPolicy: .immediate)
            }
        }
    }

    func show(_ state: State, threadID: String, startedAt: Date) {
        latest = state
        guard !attempted, UIApplication.shared.applicationState == .active else { return }
        attempted = true
        let diagnostics = ReplyLiveActivityDiagnostics.shared
        guard ActivityAuthorizationInfo().areActivitiesEnabled else {
            diagnostics.lastResult = "Live Activities are disabled for Glass"
            Self.logger.notice("Reply Live Activity unavailable: disabled in Settings")
            return
        }
        do {
            let activity = try Activity.request(
                attributes: ReplyActivityAttributes(threadID: threadID, startedAt: startedAt),
                content: Self.content(state), pushType: nil
            )
            self.activity = activity
            diagnostics.lastResult = "Started · updates on this iPhone"
            let id = activity.id
            publisher = Task { [weak self] in
                var published = state
                var lastUpdate = ContinuousClock.now
                while !Task.isCancelled {
                    try? await Task.sleep(for: .seconds(1))
                    guard !Task.isCancelled, let next = self?.latest else { return }
                    guard next != published || ContinuousClock.now - lastUpdate >= .seconds(30) else { continue }
                    await Self.publish(next, id: id)
                    published = next
                    lastUpdate = .now
                }
            }
        } catch {
            diagnostics.lastResult = "Request failed: \(error.localizedDescription)"
            Self.logger.error("Reply Live Activity request failed: \(String(describing: error), privacy: .public)")
        }
    }

    func finish(phase: State.Phase, tail: String? = nil) -> Task<Void, Never>? {
        attempted = false
        let state = latest
        latest = nil
        guard let activity, var final = state else { return nil }
        self.activity = nil
        let publisher = publisher
        self.publisher = nil
        publisher?.cancel()
        final.phase = phase
        if let tail, !tail.isEmpty { final.tail = tail }
        let id = activity.id
        return Task.detached {
            await publisher?.value
            for activity in Activity<ReplyActivityAttributes>.activities where activity.id == id {
                await activity.end(ActivityContent(state: final, staleDate: nil), dismissalPolicy: .after(.now + 4))
            }
        }
    }

    private static func publish(_ state: State, id: String) async {
        await Task.detached {
            for activity in Activity<ReplyActivityAttributes>.activities where activity.id == id {
                await activity.update(content(state))
            }
        }.value
    }

    private nonisolated static func content(_ state: State) -> ActivityContent<State> {
        ActivityContent(state: state, staleDate: .now + 90, relevanceScore: 100)
    }
}
