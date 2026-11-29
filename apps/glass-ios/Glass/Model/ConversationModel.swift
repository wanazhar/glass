import Foundation
import GlassAPI
import GlassModels
import GlassTransport
import Observation
import UIKit

/// One conversation: history windows plus the live `/api/events` stream.
@MainActor @Observable
final class ConversationModel {
    enum Connection: Equatable {
        case idle
        case connecting
        case live
        case reconnecting(String)
        case disconnected(String)
    }

    let thread: ThreadSummary
    let composer: ComposerModel
    let parent: ConversationModel?
    let agentID: String?
    private(set) var agents: [Teammate] = []
    private var agentHistory: [String: HistoryPage] = [:]
    private var fetchingAgents: [String: Task<HistoryPage?, Never>] = [:]
    private(set) var timeline = Timeline() {
        didSet {
            if timeline.isActive {
                if replyStartedAt == nil {
                    #if DEBUG
                    replyStartedAt = LensPreview.current == .working ? .now.addingTimeInterval(-72) : .now
                    #else
                    replyStartedAt = .now
                    #endif
                }
                if timeline.isReplyActive { updateReplyActivity() }
            } else {
                if replyStartedAt != nil {
                    let failed = timeline.replyWasStopped || timeline.notice?.isError == true
                    endReplyActivity(failed ? .failed : .finished)
                }
                replyStartedAt = nil
            }
        }
    }
    private(set) var replyStartedAt: Date?
    private(set) var replyStatusKnown = false
    @ObservationIgnored var transcriptOffset: CGFloat?
    var workExpansion: [String: Bool] = [:]
    var expandedReasoning: Set<String> = []

    var replyPhase: ReplyLiveActivity.State.Phase { timeline.activity == "Writing" ? .writing : .thinking }
    private let replyActivity = ReplyLiveActivity()
    private var finalActivityUpdate: Task<Void, Never>?

    private func updateReplyActivity() {
        guard parent == nil, let replyStartedAt else { return }
        let model = (composer.model ?? thread.model).map { ModelName.friendly($0) ?? $0 }
        replyActivity.show(
            .init(title: thread.lensTitle(firstRequest: firstRequest), model: model,
                  phase: replyPhase, tail: replyTail(streamingOnly: true)),
            threadID: thread.id, startedAt: replyStartedAt
        )
    }

    private func endReplyActivity(_ phase: ReplyLiveActivity.State.Phase) {
        if let update = replyActivity.finish(phase: phase, tail: phase == .finished ? replyTail() : nil) {
            finalActivityUpdate = update
        }
    }

    private func replyTail(streamingOnly: Bool = false) -> String {
        for entry in timeline.entries.reversed() {
            if case .user = entry { break }
            if case .assistant(_, let text, let streaming) = entry, !streamingOnly || streaming {
                let clipped = text.suffix(120)
                let words = clipped.split(whereSeparator: \.isWhitespace)
                let excerpt = (clipped.startIndex == text.startIndex ? words[...] : words.dropFirst()).joined(separator: " ")
                return excerpt.isEmpty ? "" : (clipped.startIndex == text.startIndex ? "" : "…") + excerpt
            }
        }
        return ""
    }
    private(set) var connection: Connection = .idle {
        didSet { if parent == nil, connection != oldValue { app.report(connection) } }
    }
    private(set) var originLabel: String?
    private(set) var loadedHistory = false
    private(set) var loadingOlder = false
    private(set) var cursor: EventCursor?
    private(set) var resets = 0
    /// Milliseconds from returning to the app until the stream was live again, for the last return.
    private(set) var lastReconnect: Int?
    private var resumeStarted: ContinuousClock.Instant?
    private var backgroundTask: UIBackgroundTaskIdentifier = .invalid
    /// The stream stayed open through the last background stretch because keep-alive kept Glass running.
    private var keptAlive = false
    /// The scene reached the background since it was last active. Inactive alone (Control Center, the
    /// screen-recording countdown, a Live Activity or notification on top) leaves the stream running.
    private var suspended = false
    /// A failed connect waits here before trying again, backing off between attempts.
    private var retry: Task<Void, Never>?
    private var retries = 0
    /// The next frame is the host's catch-up after (re)connecting: events that already happened.
    private var catchingUp = true
    /// When Glass last came back from the background. A socket iOS froze delivers what it missed right
    /// after this, and those replies are already past.
    private var cameBack: ContinuousClock.Instant?
    private var foregroundWatch: Task<Void, Never>?
    var error: String?

    private let app: AppModel
    private var liveTask: Task<Void, Never>?
    private var starting: Task<Void, Never>?
    private var attempt = UUID()
    /// Incremental frames waiting to be drawn. A fast stream sends far more frames than the timeline can
    /// re-render, so they are applied together at most every `frameInterval`.
    private var pendingFrames: [(frame: EventFrame, receivedAt: ContinuousClock.Instant)] = []
    private var drawTask: Task<Void, Never>?
    private static let frameInterval = Duration.milliseconds(100)

    init(app: AppModel, thread: ThreadSummary, parent: ConversationModel? = nil,
         agentID: String? = nil, seed: HistoryPage? = nil) {
        self.app = app
        self.thread = thread
        self.parent = parent
        self.agentID = agentID
        composer = ComposerModel(app: app, thread: thread)
        originLabel = thread.originLabel
        if let seed {
            timeline.replaceHistory(seed)
            loadedHistory = true
        }
        foregroundWatch = Task { [weak self] in
            for await _ in NotificationCenter.default.notifications(named: UIApplication.willEnterForegroundNotification) {
                guard let self else { return }
                // Kept alive, the stream never stopped, so what arrives next is new.
                if !KeepAlive.shared.running { self.cameBack = .now }
            }
        }
    }

    var title: String { thread.displayTitle }
    var agent: Teammate? { parent?.agents.first { $0.id == agentID } }

    func watchAgents() async {
        guard let api = app.api, parent == nil else { return }
        while !Task.isCancelled {
            await refreshAgents()
            do {
                for try await signal in try await api.teammateSignals(thread: thread.id, sourceRef: thread.sourceRef) {
                    if case .offline = signal { break }
                    await refreshAgents()
                }
            } catch {}
            do { try await Task.sleep(for: .seconds(2)) } catch { return }
        }
    }

    func refreshAgents() async {
        guard let api = app.api else { return }
        if let roster = try? await api.teammates(thread: thread.id, sourceRef: thread.sourceRef), !Task.isCancelled {
            agents = roster
            publishAgentCount()
        }
    }

    func prefetchAgent(_ agent: Teammate) async {
        guard let api = app.api, agentHistory[agent.id] == nil else { return }
        if let pending = fetchingAgents[agent.id] {
            agentHistory[agent.id] = await pending.value
            return
        }
        let pending = Task { [thread] in
            try? await api.agentHistory(agent.id, thread: thread.id, sourceRef: thread.sourceRef)
        }
        fetchingAgents[agent.id] = pending
        agentHistory[agent.id] = await pending.value
        fetchingAgents.removeValue(forKey: agent.id)
    }

    func child(_ agent: Teammate) -> ConversationModel {
        var child = ThreadSummary(session: agent.session ?? agent.id, title: agent.title, workspace: thread.workspace)
        child.model = agent.model
        return ConversationModel(app: app, thread: child, parent: self, agentID: agent.id, seed: agentHistory[agent.id])
    }

    func controlAgent(_ agent: Teammate, retry: Bool = false) async throws {
        guard let api = app.api else { return }
        if retry {
            let original = agent.task?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let instruction = original.isEmpty ? "Retry your last assignment." : "Retry this assignment:\n\n" + original
            try await api.sendToAgent(agent.id, text: instruction, thread: thread.id, sourceRef: thread.sourceRef)
        } else {
            try await api.stopAgent(agent.id, thread: thread.id, sourceRef: thread.sourceRef)
        }
        await refreshAgents()
    }

    func watchChild() async {
        guard let api = app.api, let parent, let agentID else { return }
        repeat {
            try? await refreshChildHistory(api: api, parent: parent, agentID: agentID)
            guard agent?.isWorking == true else { return }
            do { try await Task.sleep(for: .seconds(1)) } catch { return }
        } while !Task.isCancelled
    }

    private func refreshChildHistory(api: GlassClient, parent: ConversationModel, agentID: String) async throws {
        let page = try await api.agentHistory(agentID, thread: parent.thread.id, sourceRef: parent.thread.sourceRef)
        let previous = parent.agentHistory[agentID]
        guard page != previous || !loadedHistory else { return }
        var pages = [page]
        if loadedHistory, let end = previous?.totalBytes {
            var before = page.before
            while before > end {
                let intermediate = try await api.agentHistory(agentID, thread: parent.thread.id,
                                                              sourceRef: parent.thread.sourceRef, before: before)
                guard intermediate.before < before else { return }
                pages.append(intermediate)
                before = intermediate.before
            }
        }
        try Task.checkCancellation()
        if loadedHistory {
            for window in pages.reversed() { timeline.appendHistory(window) }
        } else {
            timeline.replaceHistory(page)
        }
        parent.agentHistory[agentID] = page
        loadedHistory = true
    }

    /// The first message that asks for something, skipping greetings and commands; nil until the start is loaded.
    var firstRequest: String? {
        if timeline.hasOlder { return nil }
        for entry in timeline.entries {
            if case .user(_, let text) = entry, ThreadSummary.excerpt(text) != nil { return text }
        }
        return nil
    }

    /// This app holds the session control channel and may send input.
    var canWrite: Bool { timeline.canWrite && connection == .live }

    /// Ask to take control only once the host has said another client holds it, never while that is still unknown.
    var needsControl: Bool { connection == .live && timeline.controlKnown && !timeline.canWrite }

    /// Glass is trying again on its own: after a dropped stream, or a connect that failed.
    var isRetrying: Bool {
        if case .reconnecting = connection { return true }
        return retry != nil
    }

    var connectionMessage: String? {
        switch connection {
        case .disconnected(let reason): reason
        case .reconnecting: "The connection to your host was interrupted."
        case .idle, .connecting, .live: nil
        }
    }

    var hasEarlier: Bool { timeline.hasOlder }

    /// Loads history, attaches the host connection, and follows live events until stopped.
    func start() async {
        if let starting { return await starting.value }
        let id = attempt
        // Owned by the model so a view rebuild cancelling `.task` cannot abort the first load.
        let task = Task { await attach() }
        starting = task
        await task.value
        if attempt == id { starting = nil }
    }

    private func attach() async {
        guard !Task.isCancelled, liveTask == nil, let api = app.api else { return }
        connection = .connecting
        if !loadedHistory {
            do {
                let page = try await api.history(thread.id, sourceRef: thread.sourceRef)
                let initial = await Self.initialTimeline(page)
                guard !Task.isCancelled else { return }
                timeline = initial
                loadedHistory = true
            } catch {
                return connectFailed(error)
            }
        }
        do {
            let opened = try await api.open(thread.id, sourceRef: thread.sourceRef)
            guard !Task.isCancelled else { return }
            originLabel = opened.originLabel ?? originLabel
        } catch {
            return connectFailed(error)
        }
        Task {
            await composer.refreshContext()
            await composer.refreshChecklist()
        }
        let live = LiveEvents(client: api, thread: thread.id, sourceRef: thread.sourceRef)
        let resume = cursor
        liveTask = Task { [weak self] in
            for await update in live.updates(resume: resume) {
                guard !Task.isCancelled, let self else { return }
                await self.receive(update)
            }
        }
        KeepAlive.shared.hold(keepAliveKey) { [weak self] in self?.stop() }
        publishAgentCount()
    }

    private func publishAgentCount() {
        let active = agents.filter(\.isWorking)
        KeepAlive.shared.updateAgents(keepAliveKey, count: active.count, oldest: active.compactMap(\.startDate).min())
    }

    private var keepAliveKey: String { "conversation:" + thread.id }

    /// Leaving the app: a turn in progress keeps its stream for as long as iOS allows, so "Reply ready"
    /// can still arrive; otherwise the stream closes now instead of dying silently while suspended.
    func suspend() {
        composer.flushDraft()
        suspended = true
        guard liveTask != nil else { return }
        if KeepAlive.shared.running {
            keptAlive = true
            return
        }
        drawPendingFrames()
        guard timeline.isActive else { return stop() }
        guard backgroundTask == .invalid else { return }
        backgroundTask = UIApplication.shared.beginBackgroundTask(withName: "Glass reply") { [weak self] in
            MainActor.assumeIsolated {
                self?.stop()
                self?.endBackgroundTask()
            }
        }
    }

    /// Back in the app: the cached chat is already on screen; open a fresh stream right away from the
    /// last event id, rather than waiting for a socket iOS suspended to time out.
    func resumeNow() async {
        updateReplyActivity()
        let wasAway = suspended
        suspended = false
        if !wasAway {
            // Only inactive: the open stream (or a pending retry) is still the right one. A connection that
            // gave up gets an immediate fresh try.
            guard liveTask == nil, starting == nil, retry == nil, loadedHistory else { return }
            await app.api?.resetConnections()
            return await start()
        }
        endBackgroundTask()
        defer { keptAlive = false }
        // Glass stayed running and the stream stayed open: nothing to reconnect.
        if keptAlive, KeepAlive.shared.running, liveTask != nil {
            lastReconnect = 0
            drawPendingFrames()
            return
        }
        guard loadedHistory else { return await start() }
        resumeStarted = .now
        restartStream()
        // Sockets pooled before the background may be dead without knowing it.
        await app.api?.resetConnections()
        await start()
    }

    func reconnect() async {
        restartStream()
        await app.api?.resetConnections()
        await start()
    }

    /// Drops the stream but keeps the keep-alive hold, so reconnecting never ends and restarts the Live Activity.
    private func restartStream() {
        attempt = UUID()
        starting?.cancel()
        starting = nil
        retry?.cancel()
        retry = nil
        liveTask?.cancel()
        liveTask = nil
        drawPendingFrames()
        connection = .connecting
    }

    private func connectFailed(_ error: GlassError) {
        guard !Task.isCancelled else { return }
        if error.isUnauthorized { return app.handle(error) }
        // A cancelled URLSession task this model did not cancel (iOS tore the socket down) is an
        // interruption to retry, not a reason to sit on "Connecting".
        connection = .disconnected(error == .cancelled ? "The connection to your host was interrupted." : error.localizedDescription)
        retries += 1
        let wait = LiveEvents.defaultDelay(retries)
        let id = attempt
        retry = Task { [weak self] in
            try? await Task.sleep(for: wait)
            guard !Task.isCancelled, let self, self.attempt == id else { return }
            self.retry = nil
            await self.app.api?.resetConnections()
            await self.start()
        }
    }

    private func endBackgroundTask() {
        guard backgroundTask != .invalid else { return }
        UIApplication.shared.endBackgroundTask(backgroundTask)
        backgroundTask = .invalid
    }

    func stop() {
        attempt = UUID()
        starting?.cancel()
        starting = nil
        retry?.cancel()
        retry = nil
        KeepAlive.shared.release(keepAliveKey)
        liveTask?.cancel()
        liveTask = nil
        drawPendingFrames()
        endReplyActivity(.paused)
        connection = .idle
    }

    func loadOlder() async {
        guard let api = app.api, let before = timeline.olderBefore, before > 0, !loadingOlder else { return }
        loadingOlder = true
        defer { loadingOlder = false }
        do {
            let page: HistoryPage
            if let parent, let agentID {
                page = try await api.agentHistory(agentID, thread: parent.thread.id, sourceRef: parent.thread.sourceRef, before: before)
            } else {
                page = try await api.history(thread.id, sourceRef: thread.sourceRef, before: before)
            }
            timeline.prependOlder(page)
        } catch {
            fail(error)
        }
    }

    private nonisolated static func initialTimeline(_ page: HistoryPage) async -> Timeline {
        var timeline = Timeline()
        timeline.replaceHistory(page)
        return timeline
    }

    func dismissNotice() { timeline.dismissNotice() }

    private func drawPendingFrames() {
        drawTask?.cancel()
        drawTask = nil
        guard !pendingFrames.isEmpty else { return }
        var next = timeline
        for (frame, receivedAt) in pendingFrames {
            for event in frame.events {
                if !next.isActive, timeline.isActive {
                    switch event {
                    case .turnStart, .commandStart: timeline = next
                    default: break
                    }
                }
                next.apply(event, now: receivedAt)
            }
        }
        pendingFrames.removeAll()
        timeline = next
    }

    private func receive(_ update: LiveUpdate) async {
        switch update {
        case .connected:
            catchingUp = true
            retries = 0
            connection = .live
            error = nil
            if let started = resumeStarted {
                let elapsed = ContinuousClock.now - started
                lastReconnect = Int(elapsed.components.seconds * 1000 + elapsed.components.attoseconds / 1_000_000_000_000_000)
                resumeStarted = nil
            }
        case .frame(let frame, let id):
            let resumed = cursor != nil
            let replayed = catchingUp || cameBack.map { ContinuousClock.now - $0 < .seconds(3) } == true
            catchingUp = false
            if let id { cursor = id }
            if !frame.reset {
                pendingFrames.append((frame, .now))
                if drawTask == nil {
                    drawTask = Task { [weak self] in
                        try? await Task.sleep(for: Self.frameInterval)
                        guard !Task.isCancelled else { return }
                        self?.drawPendingFrames()
                    }
                }
                let events = frame.live + frame.events
                for event in events { composer.observe(event) }
                if let id { alert(for: events, event: id.description, replayed: replayed) }
                if backgroundTask != .invalid, events.contains(where: {
                    switch $0 {
                    case .done, .replyStopped, .commandDone, .error(_, true, _, _): true
                    default: false
                    }
                }) {
                    drawPendingFrames()
                    await finalActivityUpdate?.value
                    if suspended, !timeline.isActive {
                        stop()
                        endBackgroundTask()
                    }
                }
                return
            }
            drawPendingFrames()
            if !resumed {
                // A fresh stream always opens with a snapshot of the history just loaded.
                timeline.applySnapshot(frame)
            } else {
                guard let api = app.api else { return }
                do {
                    let history = try await api.history(thread.id, sourceRef: thread.sourceRef)
                    guard !Task.isCancelled else { return }
                    timeline.reset(history: history, frame: frame)
                    resets += 1
                } catch {
                    fail(error)
                }
            }
            for event in frame.live + frame.events { composer.observe(event) }
            replyStatusKnown = true
        case .reconnecting(_, let reason):
            connection = .reconnecting(reason)
        case .unauthorized(let message):
            liveTask = nil
            endReplyActivity(.failed)
            endBackgroundTask()
            KeepAlive.shared.release(keepAliveKey)
            app.handle(.unauthorized(message))
        }
    }

    /// One alert per frame, for the most recent reply outcome in it.
    private func alert(for events: [GlassEvent], event: String, replayed: Bool) {
        let title = events.reversed().lazy.compactMap { event -> String? in
            switch event {
            case .done: "Reply ready"
            case .replyStopped: "Reply stopped"
            case .interaction: "Glass needs your answer"
            case .error(_, let settled, _, _) where settled: "Glass stopped with a problem"
            default: nil
            }
        }.first
        guard let title else { return }
        Attention.notify(title, conversation: thread.displayTitle, thread: thread.id, event: event, replayed: replayed)
    }

    private func fail(_ error: GlassError) {
        guard !Task.isCancelled, error != .cancelled else { return }
        if error.isUnauthorized { app.handle(error) } else {
            if connection == .connecting {
                connection = .disconnected(error.localizedDescription)
            } else {
                self.error = error.localizedDescription
            }
        }
    }
}
