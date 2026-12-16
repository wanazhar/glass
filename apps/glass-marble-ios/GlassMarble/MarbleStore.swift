import ActivityKit
import CryptoKit
import Foundation
import Network
import OSLog
import SwiftUI
import UIKit
import UserNotifications

/// Observable product store shared by every iOS surface.
@MainActor
final class MarbleStore: ObservableObject {
    #if DEBUG
    private var fixtureThreads: [String: MarbleThreadPage]?
    private var fixturePendingEveryone: [MarbleEntry]?
    private var fixtureEveryoneSend = false
    #endif
    /// Kept for the views' tone mapping; the label itself comes from the
    /// Core reducer so every surface says the same word.
    enum Connection: String {
        case idle
        case connecting
        case live
        case offline
    }

    /// One conversation's in-flight reply parts; several chats can stream at
    /// once, so each keeps its own instead of sharing one buffer.
    private struct LiveBuffers: Equatable {
        var text = ""
        var reasoning = ""
        var taskId: String?

        var isEmpty: Bool {
            text.isEmpty && reasoning.isEmpty && taskId == nil
        }
    }

    @Published private(set) var state: MarbleState = .empty
    private var status = MarbleConnectionStatus() {
        didSet { connection = connectionFor(status.state) }
    }
    @Published private(set) var connection: Connection = .idle

    private func connectionFor(_ state: MarbleConnectionStatus.State) -> Connection {
        switch state {
        case .connected: return .live
        case .connecting: return .connecting
        case .offline: return .offline
        case .signedOut: return .idle
        }
    }
    @Published private(set) var endpoint: MarbleEndpoint?
    /// False until a host has been chosen and validated; drives onboarding.
    @Published private(set) var onboarded: Bool
    @Published var selectedConversationId: String? {
        didSet {
            guard oldValue != selectedConversationId else { return }
            // Seed the buffer from the host's task table so Stop/steer show
            // even for a turn that began before this surface was watching.
            if let id = selectedConversationId {
                var buffers = live[id] ?? LiveBuffers()
                if let taskId = mainChatTask(in: id, state: state)?.id, buffers.taskId == nil {
                    buffers.taskId = taskId
                    live[id] = buffers
                }
            }
            syncLive()
            if selectedConversationId != nil {
                Task {
                    await loadTranscript()
                    await refresh()
                }
            }
        }
    }
    @Published private var transcriptHistoryLoadedFor: String?
    private var transcriptRevision: Int = -1
    /// Everyone and each marble's own chat, paged from the host: a lean state
    /// poll carries no transcript, so these never come from `state`.
    @Published private(set) var everyoneTimeline: [MarbleEntry] = []
    @Published private var everyoneHistoryLoaded = false
    @Published private(set) var marbleTranscripts: [String: [MarbleEntry]] = [:]
    @Published private(set) var historyBefore: [String: String] = [:]
    @Published private(set) var threadPages: [String: MarbleThreadPage] = [:]
    @Published private(set) var everyoneThreadList: [MarbleThread]?
    @Published private(set) var groupThreadList: [MarbleThread] = []
    private var loadingOlder: [String: String] = [:]
    private var loadingOlderThreads: [String: String] = [:]
    private var deletedConversationIDs: Set<String> = []
    private var deletionSequence: UInt64 = 0
    private var conversationDeletions: [String: UInt64] = [:]
    @Published private(set) var historyErrors: Set<String> = []
    @Published private(set) var threadUpdates: [String: MarbleThread] = [:]
    @Published private(set) var threadEventSequences: [String: UInt64] = [:]
    @Published private(set) var threadHostRevision: UInt64 = 0
    @Published private(set) var threadStreamRevision: UInt64 = 0
    @Published private(set) var foregroundRevision: UInt64 = 0
    private var everyoneThreadRequest: UInt64 = 0
    private var threadTaskIds: Set<String> = []
    private var chatsRevision: Int = -1
    /// Advanced on every host change or sign-out so late replies from the
    /// previous host are dropped rather than shown.
    private var hostGeneration = MarbleConnectionGeneration()
    @Published private(set) var liveText = ""
    @Published private(set) var liveReasoning = ""
    @Published private var toolsByTurn: [String: [MarbleToolActivity]] = [:]
    @Published private var reasoningByTurn: [String: String] = [:]
    @Published private var reasoningDurationByTurn: [String: TimeInterval] = [:]
    @Published private(set) var desktopActivitiesByConversation: [String: [MarbleDesktopActivity]] = [:]
    @Published private(set) var desktopControlsByConversation: [String: MarbleDesktopStatus] = [:]
    @Published private(set) var hostAutonomy = MarbleAutonomy()
    private var reasoningTurnIds: [String] = []
    @Published private var awaitingTranscript: [String: String] = [:]
    @Published private var publishedEveryoneWork: [String: [String]] = [:]
    private var recentToolTurnIDs: [String] = []
    var liveTools: [MarbleToolActivity] {
        guard let activeTaskId, let selectedConversationId,
              !hasTranscriptToolRows(in: selectedConversationId, taskId: activeTaskId) else { return [] }
        return tools(for: activeTaskId)
    }
    @Published private(set) var activeTaskId: String?
    @Published var errorMessage: String?
    @Published var humanInputRequests: [MarbleHumanInputRequest] = []
    var humanInput: MarbleHumanInputRequest? { humanInputRequests.first }
    /// Last accepted Prism change, shown inside the Prism sheet.
    @Published var prismNotice: String?
    @Published var needsToken = false
    /// Reported by `/healthz` during refresh, for the About section.
    @Published private(set) var hostBuild: MarbleHealth.Build?
    @Published private(set) var engineHealth: MarbleHealth.RuntimeHealth?
    @Published private(set) var changingHostPause = false
    @Published var hostPauseError: String?
    private var hostPauseRevision: UInt64 = 0

    static var appCommit: String? {
        Bundle.main.object(forInfoDictionaryKey: "MarbleGitCommit") as? String
    }

    static var appSourceTree: String? {
        Bundle.main.object(forInfoDictionaryKey: "MarbleSourceTree") as? String
    }

    var hostVersionMismatch: Bool {
        hostBuild?.differs(from: Self.appCommit, appSourceTree: Self.appSourceTree) == true
    }

    private var client: MarbleClient?
    /// Authenticated host client for contract surfaces whose state is local to one screen.
    var api: MarbleClient? { client }
    private let speaker = MarbleSpeaker()
    private var streamTask: Task<Void, Never>?
    private var sequence: UInt64 = 0
    private var hostPID: Int?
    private var started = false
    /// Per-conversation live buffers; `liveText` & friends mirror the selected one.
    @Published private var live: [String: LiveBuffers] = [:]
    private var backoffSeconds: Double = 1
    private var lastReconnectAt: TimeInterval = 0
    private var pathMonitor: NWPathMonitor?
    /// NWPathMonitor reports the current path on its first callback; only
    /// real changes after that are worth a reconnect.
    private var pathMonitorSeenFirst = false
    private var appInBackground = false
    private var activityStartedForTransition = false
    private var streamConnectedAt: Date?
    private let backgroundConnection = MarbleBackgroundConnection()
    private let workActivity = MarbleWorkActivity()
    private var workProgress = MarbleWorkProgress()
    private var workBackgroundTask: UIBackgroundTaskIdentifier = .invalid
    private var canStreamInBackground: Bool {
        backgroundConnection.isKeepingAlive || workBackgroundTask != .invalid
    }
    private static let streamLog = Logger(subsystem: "com.wanazhar.glassmarble", category: "stream")
    private static let backgroundConnectionKey = "marble.backgroundConnection"
    private static let connectionPausedKey = "marble.connectionPaused"
    static weak var liveActivityStore: MarbleStore?
    @Published private(set) var locationPermissionDenied = false
    @Published private(set) var connectionPaused = UserDefaults.standard.bool(forKey: MarbleStore.connectionPausedKey)
    @Published var backgroundConnectionEnabled = UserDefaults.standard.bool(forKey: MarbleStore.backgroundConnectionKey) {
        didSet {
            UserDefaults.standard.set(backgroundConnectionEnabled, forKey: Self.backgroundConnectionKey)
            updateBackgroundConnection()
        }
    }
    private var notificationCursor = MarbleNotificationCursor()
    var shouldPresentReply: ((String, String?, Bool) -> Bool)?

    /// Local-notification opt-in, persisted between launches (default off).
    private static let localNotificationsKey = "marble.localNotifications"
    @Published var localNotificationsEnabled: Bool {
        didSet {
            UserDefaults.standard.set(localNotificationsEnabled, forKey: Self.localNotificationsKey)
            if localNotificationsEnabled { Task { await requestLocalNotificationPermission() } }
        }
    }

    init() {
        let endpoint = MarblePreferences.baseURL.map {
            MarbleEndpoint(baseURL: $0, token: MarblePreferences.token)
        }
        self.endpoint = endpoint
        self.onboarded = endpoint != nil
        self.localNotificationsEnabled = UserDefaults.standard.bool(
            forKey: Self.localNotificationsKey
        )
        if !connectionPaused { self.client = endpoint.map { MarbleClient(endpoint: $0) } }
        if let endpoint {
            restoreCache(for: endpoint)
        }
        backgroundConnection.authorizationChanged = { [weak self] in
            self?.updateBackgroundConnection()
        }
    }

    // MARK: - Derived product state

    var selectedConversation: MarbleConversation? {
        state.conversation(selectedConversationId)
    }

    var transcript: [MarbleEntry] {
        transcript(for: selectedConversationId)
    }

    func transcript(for id: String?) -> [MarbleEntry] {
        guard let id else { return [] }
        return (marbleTranscripts[id] ?? state.transcript(for: id)).filter { $0.threadId == nil }
    }

    func loadChatSwitcherPreviews(for conversations: [MarbleConversation]) async {
        guard client != nil else { return }
        let revision = state.revision
        let ids = conversations.map(\.id).filter {
            $0 != selectedConversationId && (marbleHistoryRevisions[$0] ?? -1) != revision
        }
        for offset in stride(from: 0, to: ids.count, by: 4) {
            let batch = ids[offset..<min(offset + 4, ids.count)]
            await withTaskGroup(of: Void.self) { group in
                for id in batch {
                    group.addTask { await self.loadMarbleHistory(id, revision: revision) }
                }
            }
        }
    }

    var isWorking: Bool { activeTaskId != nil }

    func isHeldByPause(in conversationId: String?) -> Bool {
        state.tasks.heldByPause(control.paused, in: conversationId)
    }

    var everyoneHistoryLoading: Bool {
        #if DEBUG
        if fixturePendingEveryone != nil { return true }
        #endif
        return !everyoneHistoryLoaded && client != nil && !status.isOffline
            && !historyErrors.contains(everyoneConversationId)
    }

    func transcriptHistoryLoading(_ conversationId: String?) -> Bool {
        guard let conversationId, client != nil, !status.isOffline else { return false }
        return transcriptHistoryLoadedFor != conversationId && !historyErrors.contains(conversationId)
    }

    func marbleHistoryLoading(_ marble: MarblePrismMarble) -> Bool {
        !marble.conversationId.isEmpty && marbleTranscripts[marble.conversationId] == nil
            && client != nil && !status.isOffline && !historyErrors.contains(marble.conversationId)
    }

    /// One plain line under a chat row: what that chat needs or is doing,
    /// or nothing at all when it is just sitting there.
    func stateLine(for conversation: MarbleConversation) -> String? {
        let tasks = state.tasks.filter { $0.conversationId == conversation.id }
        if tasks.contains(where: { $0.status == "running" }) { return "Working…" }
        if let latest = tasks.sorted(by: { $0.at > $1.at }).first {
            switch latest.status {
            case "cancelled", "interrupted": return "Cancelled before replying"
            case "failed": return "Failed before replying"
            case "queued": return "Waiting"
            default: break
            }
        }
        return nil
    }

    /// Marble's own control layer, as published by the host.
    var control: MarbleControl { state.controlState }

    /// What the assistant is doing, when the host reports it.
    var presence: MarblePresence { state.presenceInfo }
    var memory: MarbleMemory { state.memoryState }
    var routines: MarbleRoutines { state.routineState }
    var voice: MarbleVoice { state.voiceSettings }
    var prism: MarblePrism { state.prismState }
    var model: String { state.model ?? "" }

    /// The full tool inventory, fetched on demand because it changes slowly.
    @Published private(set) var toolInventory: MarbleToolInventory = .empty
    /// The workspace crate map, fetched when the control sheet opens.
    @Published private(set) var crates: MarbleCrateMap?
    @Published private(set) var cratesLoading = false
    @Published private(set) var cratesError: String?
    /// False until the first state arrives, so the transcript can show shaped
    /// placeholders instead of an empty conversation that looks settled.
    @Published private(set) var loaded = false

    /// The one status word every surface shows — the connection label with
    /// work overlays on top, so Chats, the chat header, and Settings never
    /// disagree about what Marble is doing.
    var statusLabel: String {
        if connectionPaused { return "Disconnected" }
        if control.paused || presence.status == "paused" { return "Paused" }
        if isWorking { return "Working" }
        if presence.status == "waiting" { return "Waiting" }
        if presence.status == "working" { return "Working" }
        return status.label
    }

    // MARK: - Lifecycle

    func start() {
        guard onboarded, !started else { return }
        started = true
        MarbleDiagnostics.shared.log("app_start", fields: [
            "host": endpoint?.displayHost ?? "",
            "commit": Self.appCommit ?? "",
        ])
        startPathMonitor()
        let oldActivities = Activity<MarbleConnectionActivityAttributes>.activities
        Task {
            for activity in oldActivities { await activity.end(nil, dismissalPolicy: .immediate) }
        }
        if !connectionPaused, !appInBackground { listen() }
    }

    /// A new host+token that passed onboarding validation.
    func apply(_ endpoint: MarbleEndpoint) {
        stopStreaming()
        hostBuild = nil
        engineHealth = nil
        setConnectionPaused(false)
        self.endpoint = endpoint
        MarblePreferences.save(endpoint)
        client = MarbleClient(endpoint: endpoint)
        onboarded = true
        sequence = 0
        hostPID = nil
        notificationCursor = MarbleNotificationCursor()
        needsToken = false
        transcriptHistoryLoadedFor = nil
        transcriptRevision = -1
        hostGeneration.advance()
        resetChats()
        restoreCache(for: endpoint)
        live = [:]
        syncLive()
        started = true
        startPathMonitor()
        let generation = hostGeneration.current
        Task {
            await loginIfNeeded()
            guard hostGeneration.isCurrent(generation), !appInBackground else { return }
            listen()
        }
        Task { await offerLocalNotificationsOnFirstUse() }
    }

    /// Forget host and token and return to onboarding.
    func signOut() {
        stopStreaming()
        hostBuild = nil
        engineHealth = nil
        attachmentImageCache.removeAll()
        setConnectionPaused(false)
        if let endpoint { Self.removeCache(for: endpoint) }
        MarblePreferences.signOut()
        client = nil
        endpoint = nil
        onboarded = false
        started = false
        sequence = 0
        hostPID = nil
        notificationCursor = MarbleNotificationCursor()
        state = .empty
        transcriptHistoryLoadedFor = nil
        transcriptRevision = -1
        hostGeneration.advance()
        resetChats()
        live = [:]
        syncLive()
        status.signedOut()
        loaded = false
    }

    /// Reconnect right now: scene became active or the network path changed.
    /// Coalesced — a foregrounding, a path callback, and a retry can all land
    /// within a second of each other, and only one attempt should run.
    func reconnect(force: Bool = false) {
        guard onboarded, !appInBackground, !connectionPaused || force else { return }
        // The live stream owns retries while background keep-alive is armed.
        guard force || !backgroundConnection.isKeepingAlive else { return }
        if connectionPaused, let endpoint {
            client = MarbleClient(endpoint: endpoint)
            setConnectionPaused(false)
        }
        let now = Date().timeIntervalSinceReferenceDate
        guard force || now - lastReconnectAt >= 1 else { return }
        lastReconnectAt = now
        backoffSeconds = 1
        listen()
    }

    func appWillResignActive() {
        guard !workActivity.hasActivity, backgroundConnectionEnabled, let streamConnectedAt, let endpoint else { return }
        activityStartedForTransition = backgroundConnection.startActivity(
            connectedAt: streamConnectedAt, host: endpoint.displayHost
        )
    }

    func appBecameActive() {
        let wasBackgrounded = appInBackground
        appInBackground = false
        MarbleDiagnostics.shared.log("app_active", fields: ["wasBackgrounded": wasBackgrounded])
        endWorkBackgroundTask()
        if activityStartedForTransition, !wasBackgrounded {
            backgroundConnection.endActivity()
        }
        activityStartedForTransition = false
        updateBackgroundConnection()
        guard wasBackgrounded, !connectionPaused else { return }
        foregroundRevision &+= 1
        if streamTask == nil {
            status.resume()
            reconnect(force: true)
        }
        Task { await refresh() }
    }

    func appDidEnterBackground() {
        appInBackground = true
        MarbleDiagnostics.shared.log("app_background", fields: [
            "keepingAlive": backgroundConnection.isKeepingAlive,
            "workActivity": workActivity.hasActivity,
        ])
        if workActivity.hasActivity, !backgroundConnection.isKeepingAlive {
            // Give the active turn a bounded window to deliver its settlement to ActivityKit.
            workBackgroundTask = UIApplication.shared.beginBackgroundTask(withName: "Marble turn activity") { [weak self] in
                Task { @MainActor in self?.endWorkBackgroundTask() }
            }
        }
        if !canStreamInBackground {
            status.suspend()
            stopStreaming()
        }
        saveCursor()
        saveCache()
    }

    func sceneDisconnected() {
        appInBackground = true
        endWorkBackgroundTask()
        status.suspend()
        stopStreaming()
        saveCursor()
        saveCache()
    }

    static func disconnectFromLiveActivity() {
        guard let store = liveActivityStore else {
            // A Live Activity button can wake the app without creating a scene.
            UserDefaults.standard.set(true, forKey: connectionPausedKey)
            return
        }
        store.setConnectionPaused(true)
        store.stopStreaming()
        store.client = nil
        store.hostGeneration.advance()
        store.status = MarbleConnectionStatus()
    }

    private func endWorkBackgroundTask() {
        guard workBackgroundTask != .invalid else { return }
        let task = workBackgroundTask
        workBackgroundTask = .invalid
        if appInBackground, !canStreamInBackground {
            status.suspend()
            stopStreaming()
        }
        UIApplication.shared.endBackgroundTask(task)
    }

    static func stopTurnsFromLiveActivity(taskIDs: [String], hostID: String) async throws {
        let store = liveActivityStore
        let endpoint = store?.endpoint ?? MarblePreferences.baseURL.map {
            MarbleEndpoint(baseURL: $0, token: MarblePreferences.token)
        }
        guard let endpoint, MarbleWorkActivity.hostID(endpoint.baseURL) == hostID else { return }
        let client = store?.client ?? MarbleClient(endpoint: endpoint)
        try await MarbleWorkActivityChange.stop(taskIDs: taskIDs) { try await client.cancel(taskId: $0) }
        if let store, store.streamConnectedAt != nil { return }
        let stopped = Set(taskIDs)
        for activity in Activity<MarbleWorkActivityAttributes>.activities
            where activity.attributes.hostID == hostID && stopped.isSuperset(of: activity.content.state.listedTaskIDs) {
            await activity.end(nil, dismissalPolicy: .immediate)
        }
    }

    private func syncWorkActivity() {
        guard let endpoint, !needsToken, !connectionPaused else { return }
        let running = state.tasks.filter { $0.isRunning && !workProgress.isFinished($0.id) }
        let now = Date.now
        var content = running.sorted { ($0.at, $0.id) < ($1.at, $1.id) }.map { task -> MarbleWorkActivity.State in
            let agent = prism.marbles.first { $0.id == task.marbleId || activeTaskIds(for: $0).contains(task.id) }
                ?? prism.marbles.first(where: \.isDefault)
            let style = agent.map(rosterStyle(for:))
            return .init(
                taskID: task.id, agentName: agent?.name ?? "Marble",
                glyph: style?.glyph ?? "circle", hue: style?.hue ?? MarbleSpeakerStyle.defaultHue,
                isEveryone: task.conversationId == everyoneConversationId
                    || task.conversationId.hasPrefix("everyone-session-")
                    || everyoneTaskIds.contains(task.id),
                phase: workProgress.phase(for: task.id),
                startedAt: task.at == 0 ? now : min(now, Date(timeIntervalSince1970: Double(task.at) / 1_000)),
                toolLabel: workProgress.tool(for: task.id).map { MarbleDecisionWords.action(tool: $0) }
            )
        }
        if let approval = state.approvals.first(where: {
            $0.category != nil && $0.conversationId?.isEmpty == false
        }), let category = approval.category, let conversationId = approval.conversationId {
            let agent = approval.agentId.flatMap { id in prism.marbles.first { $0.id == id } }
                ?? prism.marbles.first(where: { $0.conversationId == conversationId })
                ?? prism.marbles.first(where: \.isDefault)
            let style = agent.map(rosterStyle(for:))
            content.insert(.init(
                taskID: "needs-you:\(approval.id)",
                agentName: approval.agentName ?? agent?.name ?? "Marble",
                glyph: style?.glyph ?? "circle",
                hue: style?.hue ?? MarbleSpeakerStyle.defaultHue,
                isEveryone: conversationId == everyoneConversationId
                    || conversationId.hasPrefix("everyone-session-"),
                phase: .thinking,
                startedAt: now,
                needsYouReason: MarbleNeedsYouPresentation.liveActivityReason(
                    category: category,
                    detail: approval.notificationDetail,
                    origin: approval.signIn?.origin
                ),
                conversationId: conversationId,
                approvalId: approval.id
            ), at: 0)
        }
        if let request = humanInput, let conversationId = request.conversationId {
            let agent = request.agentId.flatMap { id in prism.marbles.first { $0.id == id } }
                ?? prism.marbles.first(where: { $0.conversationId == conversationId })
                ?? prism.marbles.first(where: \.isDefault)
            let style = agent.map(rosterStyle(for:))
            content.insert(.init(
                taskID: "needs-you:\(request.id)",
                agentName: request.agentName ?? agent?.name ?? "Marble",
                glyph: style?.glyph ?? "circle",
                hue: style?.hue ?? MarbleSpeakerStyle.defaultHue,
                isEveryone: conversationId == everyoneConversationId
                    || conversationId.hasPrefix("everyone-session-"),
                phase: .thinking,
                startedAt: now,
                needsYouReason: "answer a question",
                conversationId: conversationId,
                approvalId: request.id
            ), at: 0)
        }
        workActivity.present(content, hostID: MarbleWorkActivity.hostID(endpoint.baseURL),
                             canStart: !appInBackground, streamIsLive: streamConnectedAt != nil)
        if workActivity.hasActivity {
            backgroundConnection.endActivity()
        } else if content.isEmpty, workBackgroundTask != .invalid {
            let backgroundTask = workBackgroundTask
            Task {
                await workActivity.waitForChanges()
                if workBackgroundTask == backgroundTask, !workActivity.hasActivity {
                    endWorkBackgroundTask()
                }
            }
        }
    }

    private func setConnectionPaused(_ paused: Bool) {
        connectionPaused = paused
        UserDefaults.standard.set(paused, forKey: Self.connectionPausedKey)
    }

    private func updateBackgroundConnection() {
        let keepAlive = backgroundConnectionEnabled && !connectionPaused && !needsToken
            && (streamConnectedAt != nil || backgroundConnection.isKeepingAlive)
        backgroundConnection.setLocationNeeded(keepAlive, canStart: !appInBackground)
        locationPermissionDenied = backgroundConnectionEnabled && backgroundConnection.permissionDenied
        if !backgroundConnection.isKeepingAlive {
            backgroundConnection.endActivity()
            if appInBackground, !canStreamInBackground, streamTask != nil {
                status.suspend()
                stopStreaming()
            }
        }
    }

    private func streamDisconnected(keepingAlive: Bool = false) {
        let wasConnected = streamConnectedAt != nil
        streamConnectedAt = nil
        if wasConnected { Self.streamLog.debug("SSE disconnected") }
        if keepingAlive {
            if wasConnected { backgroundConnection.showReconnecting() }
            return
        }
        backgroundConnection.setLocationNeeded(false, canStart: false)
        backgroundConnection.endActivity()
    }

    private func stopStreaming() {
        streamTask?.cancel()
        streamTask = nil
        streamDisconnected()
    }

    // MARK: - On-device cache

    private static let cursorKeyPrefix = "marble.eventCursor."
    private static let hostPIDKeyPrefix = "marble.hostPID."
    private static let notificationCursorKeyPrefix = "marble.replyNotificationCursor."

    private func saveNotificationCursor() {
        guard let endpoint,
              let data = try? JSONEncoder().encode(notificationCursor) else { return }
        UserDefaults.standard.set(data, forKey: Self.notificationCursorKeyPrefix + endpoint.baseURL.absoluteString)
    }

    private static func cacheURL(for endpoint: MarbleEndpoint) -> URL? {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
            .appendingPathComponent(MarbleChatCache.fileName(for: endpoint.baseURL.absoluteString))
    }

    private static func removeCache(for endpoint: MarbleEndpoint) {
        if let url = cacheURL(for: endpoint) { try? FileManager.default.removeItem(at: url) }
        UserDefaults.standard.removeObject(forKey: cursorKeyPrefix + endpoint.baseURL.absoluteString)
        UserDefaults.standard.removeObject(forKey: hostPIDKeyPrefix + endpoint.baseURL.absoluteString)
        UserDefaults.standard.removeObject(forKey: notificationCursorKeyPrefix + endpoint.baseURL.absoluteString)
    }

    /// Show the last fetched chats for this host straight away, and resume
    /// its event stream from the last event seen.
    private func restoreCache(for endpoint: MarbleEndpoint) {
        if let data = UserDefaults.standard.data(forKey: Self.notificationCursorKeyPrefix + endpoint.baseURL.absoluteString) {
            notificationCursor = (try? JSONDecoder().decode(MarbleNotificationCursor.self, from: data)) ?? MarbleNotificationCursor()
        }
        sequence = UInt64(UserDefaults.standard.integer(
            forKey: Self.cursorKeyPrefix + endpoint.baseURL.absoluteString
        ))
        hostPID = UserDefaults.standard.object(forKey: Self.hostPIDKeyPrefix + endpoint.baseURL.absoluteString) as? Int
        guard let url = Self.cacheURL(for: endpoint),
              let data = try? Data(contentsOf: url),
              let cache = MarbleChatCache.decoded(data) else { return }
        state.prism = cache.roster
        state.conversations = cache.conversations ?? []
        historyBefore = cache.before ?? [:]
        everyoneTimeline = cachedEntries(cache.everyone, for: everyoneConversationId)
        marbleTranscripts = Dictionary(uniqueKeysWithValues: cache.transcripts.map { id, entries in
            (id, cachedEntries(entries, for: id))
        })
        threadPages = cache.threads ?? [:]
        everyoneThreadList = cache.everyoneThreads
    }

    private func saveCache(discardOnFailure: Bool = false) {
        guard let endpoint, let url = Self.cacheURL(for: endpoint) else { return }
        var cache = MarbleChatCache(everyone: [], transcripts: [:], before: [:])
        cache.roster = state.prism
        cache.conversations = state.conversations
        cache.everyoneThreads = everyoneThreadList
        for (id, entries) in marbleTranscripts {
            let (rows, before) = MarbleHistoryWindow.cached(entries, before: historyBefore[id])
            cache.transcripts[id] = rows
            cache.before?[id] = before
        }
        let (rows, before) = MarbleHistoryWindow.cached(
            everyoneTimeline, before: historyBefore[everyoneConversationId]
        )
        cache.everyone = rows
        cache.before?[everyoneConversationId] = before
        cache.threads = threadPages.mapValues { page in
            var snapshot = page
            (snapshot.entries, snapshot.nextBefore) = MarbleHistoryWindow.cached(page.entries, before: page.nextBefore)
            return snapshot
        }
        do {
            try cache.encoded().write(to: url, options: .atomic)
        } catch {
            if discardOnFailure { try? FileManager.default.removeItem(at: url) }
        }
    }

    private func cachedEntries(_ entries: [MarbleEntry], for id: String) -> [MarbleEntry] {
        let (rows, before) = MarbleHistoryWindow.cached(entries, before: historyBefore[id])
        historyBefore[id] = before
        return rows
    }

    private func saveCursor() {
        guard let endpoint else { return }
        UserDefaults.standard.set(
            Int(clamping: sequence),
            forKey: Self.cursorKeyPrefix + endpoint.baseURL.absoluteString
        )
    }

    private func startPathMonitor() {
        guard pathMonitor == nil else { return }
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                if !self.pathMonitorSeenFirst {
                    self.pathMonitorSeenFirst = true
                    return
                }
                // Any path change is worth a reconnection attempt: the stream
                // may be dead even when the path still reports satisfied.
                self.reconnect()
            }
        }
        monitor.start(queue: DispatchQueue(label: "marble.pathmonitor"))
        pathMonitor = monitor
    }

    private func loginIfNeeded() async {
        guard let client, let token = endpoint?.token, !token.isEmpty else { return }
        do {
            try await client.login(token: token)
        } catch {
            // The bearer header still authenticates every later request.
        }
    }

    // MARK: - Product actions

    private var refreshing = false
    private var needsRefresh = false

    func refresh() async {
        needsRefresh = true
        guard !refreshing else { return }
        refreshing = true
        while needsRefresh {
            needsRefresh = false
            await refreshPass()
        }
        refreshing = false
    }

    private func refreshPass() async {
        #if DEBUG
        if client == nil, ProcessInfo.processInfo.arguments.contains("-MarbleCancellationFixture") {
            if selectedConversationId != nil {
                presentError(URLError(.cancelled))
            } else {
                do { try await Task.sleep(for: .seconds(20)) }
                catch { presentError(error) }
            }
            return
        }
        #endif
        guard let client else { return }
        let generation = hostGeneration.current
        let knownDeletions = deletionSequence
        let knownPauseRevision = hostPauseRevision
        do {
            async let healthFetch = client.health()
            var snapshot = try await client.state()
            guard hostGeneration.isCurrent(generation) else { return }
            snapshot.scopeInlineActionsUsingTasks()
            if knownDeletions == deletionSequence {
                snapshot.reconcileDeletedConversations(&deletedConversationIDs)
            }
            if knownPauseRevision != hostPauseRevision { snapshot.control = state.control }
            removeDeletedConversations(from: &snapshot)
            let previousChats = Set(state.conversations.map(\.id))
            if !previousChats.isSubset(of: Set(snapshot.conversations.map(\.id))) {
                invalidateEveryoneHistory()
            }
            if state != snapshot { state = snapshot }
            if !boardTaskRoutesAvailable {
                boardTasks = snapshot.tasks.sorted { $0.sortDate > $1.sortDate }
            }
            scanNeedsYouNotifications()
            let finished = Set(snapshot.tasks.filter { !$0.isRunning && $0.status != "queued" }.map(\.id))
            for id in finished where !settledToolTasks.contains(id) && live.values.contains(where: { $0.taskId == id }) {
                finishTools(for: id)
            }
            if !everyoneTaskIds.isDisjoint(with: finished) { everyoneTaskIds.subtract(finished) }
            needsToken = false
            syncWorkActivity()
            errorMessage = nil
            status.refreshSucceeded()
            if signInRoutesAvailable == nil {
                Task { await self.probeSignInRoutes() }
            }
            if let health = try? await healthFetch {
                guard hostGeneration.isCurrent(generation) else { return }
                updateHostHealth(health)
            }
            guard hostGeneration.isCurrent(generation) else { return }
            // Navigation owns which chat is on screen. A refresh may only
            // clear a selection whose conversation disappeared — never choose
            // one, or a poll would re-push a chat the person just left.
            if let selected = selectedConversationId,
               snapshot.conversation(selected) == nil {
                selectedConversationId = nil
            }
            // Several chats run at once, one engine lane each. This surface is
            // looking at one of them, so only that chat's turn makes it busy.
            // The buffer is the single source of truth for activeTaskId;
            // writing the buffer keeps later syncLive() calls from reverting it.
            let selectedTask = mainChatTask(in: selectedConversationId, state: snapshot)?.id
            let selectedId = selectedConversationId ?? ""
            var buffers = live[selectedId] ?? LiveBuffers()
            let settledSelectedTask = buffers.taskId.map { finished.contains($0) || settledToolTasks.contains($0) } == true
            if buffers.taskId != selectedTask || settledSelectedTask {
                if let selectedTask {
                    buffers.taskId = selectedTask
                } else if buffers.text.isEmpty && buffers.reasoning.isEmpty {
                    buffers.taskId = nil
                }
                live[selectedId] = buffers.isEmpty ? nil : buffers
                syncLive()
            }
            if !loaded { loaded = true }
            async let selectedHistory: Void = loadTranscript()
            await loadChats()
            await selectedHistory
        } catch MarbleClientError.unauthorized {
            guard hostGeneration.isCurrent(generation) else { return }
            markUnauthorized()
            status.refreshFailed("The token was rejected")
            loaded = true
        } catch {
            guard hostGeneration.isCurrent(generation), let message = MarbleErrorPresenter.message(for: error) else { return }
            loaded = true
            guard status.refreshFailed(message) else {
                // Just back in the app: the network is often still waking up.
                Task {
                    try? await Task.sleep(for: .seconds(1))
                    await self.refresh()
                }
                return
            }
            errorMessage = message
        }
    }

    private func resetChats() {
        resetChatActivity()
        desktopActivitiesByConversation = [:]
        desktopControlsByConversation = [:]
        hostAutonomy = MarbleAutonomy()
        browserProfiles = []
        signInHandoffs = []
        signInHandoffsLoading = false
        signInHandoffsLoaded = false
        signInHandoffsError = nil
        signInRoutesAvailable = nil
        signInLoadGeneration &+= 1
        signInEventsReloadTask?.cancel()
        signInEventsReloadTask = nil
        boardTasks = []
        boardWorkers = []
        boardLoading = false
        boardError = nil
        boardTaskRoutesAvailable = true
        boardLoadGeneration &+= 1
        boardEventsReloadTask?.cancel()
        boardEventsReloadTask = nil
        teamBoards = [:]
        teamBoardLoading = []
        teamBoardErrors = [:]
        teamBoardLoadGenerations = [:]
        councils = []
        councilsLoading = false
        councilsLoaded = false
        councilsError = nil
        councilLoadGeneration &+= 1
        councilEventsReloadTask?.cancel()
        councilEventsReloadTask = nil
        learnedRules = []
        learningDigest = nil
        learningOutcomes = []
        learningLoading = false
        learningLoaded = false
        learningError = nil
        learningLoadGeneration &+= 1
        memorySearchTask?.cancel()
        memorySearchHits = []
        memorySearchLoading = false
        memorySearchError = nil
        connectors = []
        connectorsLoading = false
        connectorsLoaded = false
        connectorsError = nil
        connectorLoadGeneration &+= 1
        outgoing = []
        attachmentImageLoadEpoch &+= 1
        attachmentImageLoads = [:]
        attachmentImageCache.clearMemory()
        draftResolutions = [:]
        everyoneTimeline = []
        everyoneHistoryLoaded = false
        marbleTranscripts = [:]
        historyBefore = [:]
        threadPages = [:]
        everyoneThreadList = nil
        groupThreadList = []
        loadingOlder = [:]
        loadingOlderThreads = [:]
        deletedConversationIDs = []
        conversationDeletions = [:]
        everyoneHistoryRevision = -1
        everyoneHistoryGeneration = 0
        everyoneHistoryNeedsReload = false
        everyoneHistoryRequest = nil
        marbleHistoryRevisions = [:]
        historyErrors = []
        chatsRevision = -1
    }

    private func resetChatActivity() {
        workActivity.end()
        workProgress = MarbleWorkProgress()
        workingLines.removeAll()
        everyoneTaskIds = []
        toolsByTurn = [:]
        settledToolTasks = []
        reasoningByTurn = [:]
        reasoningDurationByTurn = [:]
        reasoningTurnIds = []
        awaitingTranscript = [:]
        publishedEveryoneWork = [:]
        recentToolTurnIDs = []
        retryingTurns = []
        retryFailures = []
        threadUpdates = [:]
        threadEventSequences = [:]
        threadTaskIds = []
        liveEntries = [:]
        automaticRetries = []
        replyRevealStarts = [:]
        narration = MarbleReplyNarration()
        if narratedTaskId != nil { speaker.stop(); narratedTaskId = nil }
        pendingEventRefresh?.cancel()
        pendingEventRefresh = nil
    }

    /// Fetch the Everyone timeline and every marble's own chat once per
    /// document revision.
    private func loadChats() async {
        guard client != nil, chatsRevision != state.revision || everyoneHistoryNeedsReload else { return }
        let revision = state.revision
        let generation = hostGeneration.current
        let marbleIds = Set(prism.marbles.filter {
            marbleTranscripts[$0.conversationId] == nil || isAgentWorking($0)
                || $0.conversationId == displayedMarbleConversation
                || awaitingTranscript[$0.conversationId] != nil || liveEntries[$0.conversationId] != nil
        }.map(\.conversationId)).subtracting(["", selectedConversationId ?? ""])
        await withTaskGroup(of: Void.self) { group in
            for id in marbleIds {
                group.addTask { await self.loadMarbleHistory(id, revision: revision) }
            }
            group.addTask { await self.loadEveryoneHistory(revision: revision) }
        }
        guard hostGeneration.isCurrent(generation), chatsRevision <= revision else { return }
        chatsRevision = revision
        publishedEveryoneWork = Dictionary(uniqueKeysWithValues: prism.marbles.compactMap { marble in
            guard isAgentWorking(marble) else { return nil }
            let tasks = activeTaskIds(for: marble)
            return tasks.isEmpty ? nil : (marble.id, tasks)
        })
        saveCache()
    }

    private var everyoneHistoryRevision = -1
    private var everyoneHistoryGeneration: UInt64 = 0
    private var everyoneHistoryNeedsReload = false
    private var everyoneHistoryRequest: UUID?
    private var marbleHistoryRevisions: [String: Int] = [:]

    private func invalidateEveryoneHistory() {
        // A newest page only proves its own contents. An overlapping
        // prefix can still contain mirrors removed by deleting a chat.
        everyoneHistoryGeneration &+= 1
        everyoneHistoryNeedsReload = true
        everyoneHistoryRequest = nil
    }

    private func loadEveryoneHistory(revision: Int, resetWindow: Bool = false) async {
        guard let client else { return }
        let generation = hostGeneration.current
        let historyGeneration = everyoneHistoryGeneration
        let request = UUID()
        everyoneHistoryRequest = request
        defer {
            if everyoneHistoryRequest == request { everyoneHistoryRequest = nil }
        }
        do {
            let page = try await client.everyone()
            guard hostGeneration.isCurrent(generation), everyoneHistoryGeneration == historyGeneration,
                  everyoneHistoryRevision <= revision else { return }
            if historyErrors.contains(everyoneConversationId) { historyErrors.remove(everyoneConversationId) }
            updateHistory(everyoneConversationId, entries: page.entries,
                          nextBefore: page.hasMore == true ? page.nextBefore : nil,
                          reset: resetWindow || everyoneHistoryNeedsReload)
            everyoneHistoryNeedsReload = false
            confirmEntries(page.entries, conversationId: everyoneConversationId)
            confirmOutgoing(page.entries, to: .everyone())
            if !everyoneHistoryLoaded { everyoneHistoryLoaded = true }
            everyoneHistoryRevision = revision
        } catch {
            guard hostGeneration.isCurrent(generation), everyoneHistoryGeneration == historyGeneration,
                  everyoneHistoryRevision <= revision,
                  let message = MarbleErrorPresenter.message(for: error) else { return }
            if !historyErrors.contains(everyoneConversationId) { historyErrors.insert(everyoneConversationId) }
            errorMessage = message
        }
    }

    func openEveryoneHistory() async {
        #if DEBUG
        if let pending = fixturePendingEveryone {
            try? await Task.sleep(for: .seconds(5))
            guard !Task.isCancelled else { return }
            everyoneTimeline = pending
            fixturePendingEveryone = nil
            everyoneHistoryLoaded = true
            return
        }
        #endif
        if !everyoneHistoryLoaded, everyoneHistoryRequest == nil {
            await loadEveryoneHistory(revision: state.revision)
        }
        await refresh()
    }

    func openMarbleHistory(_ marble: MarblePrismMarble) async {
        guard !marble.conversationId.isEmpty else { return }
        displayedMarbleConversation = marble.conversationId
        async let snapshot: Void = refresh()
        await loadMarbleHistory(marble.conversationId, revision: state.revision)
        await snapshot
    }

    private var displayedMarbleConversation: String?

    func closeMarbleHistory(_ id: String) {
        if displayedMarbleConversation == id { displayedMarbleConversation = nil }
    }

    private func loadMarbleHistory(_ id: String, revision: Int, resetWindow: Bool = false) async {
        guard let client, !deletedConversationIDs.contains(id) else { return }
        let generation = hostGeneration.current
        do {
            let page = try await client.transcript(conversationId: id)
            guard hostGeneration.isCurrent(generation), !Task.isCancelled,
                  !deletedConversationIDs.contains(id),
                  (marbleHistoryRevisions[id] ?? -1) <= revision else { return }
            if historyErrors.contains(id) { historyErrors.remove(id) }
            updateHistory(id, entries: page.entries, nextBefore: page.hasMore == true ? page.nextBefore : nil,
                          reset: resetWindow)
            confirmEntries(page.entries, conversationId: id)
            if let marble = prism.marbles.first(where: { $0.conversationId == id && !$0.isDefault }) {
                confirmOutgoing(page.entries, to: .marble(marble.id))
            }
            marbleHistoryRevisions[id] = revision
            if state.runningTask(for: id) == nil { awaitingTranscript.removeValue(forKey: id) }
        } catch MarbleClientError.notFound {
            // A named Marble can exist before its first conversation is ready.
            guard hostGeneration.isCurrent(generation), !Task.isCancelled,
                  !deletedConversationIDs.contains(id),
                  (marbleHistoryRevisions[id] ?? -1) <= revision else { return }
            if marbleTranscripts[id] == nil { marbleTranscripts[id] = [] }
        } catch {
            guard hostGeneration.isCurrent(generation), !Task.isCancelled,
                  !deletedConversationIDs.contains(id),
                  let message = MarbleErrorPresenter.message(for: error) else { return }
            if !historyErrors.contains(id) { historyErrors.insert(id) }
            errorMessage = message
        }
    }

    /// Refresh the selected chat's latest page, retaining any loaded older pages.
    private func loadTranscript(resetWindow: Bool = false) async {
        guard let client else { return }
        guard let conversationId = selectedConversationId else {
            transcriptHistoryLoadedFor = nil
            transcriptRevision = -1
            return
        }
        if transcriptHistoryLoadedFor != conversationId {
            transcriptRevision = -1
        }
        guard resetWindow || transcriptRevision != state.revision else { return }
        let generation = hostGeneration.current
        let revision = state.revision
        do {
            let page = try await client.transcript(conversationId: conversationId)
            guard hostGeneration.isCurrent(generation), selectedConversationId == conversationId,
                  transcriptRevision <= revision else { return }
            if historyErrors.contains(conversationId) { historyErrors.remove(conversationId) }
            updateHistory(conversationId, entries: page.entries,
                          nextBefore: page.hasMore == true ? page.nextBefore : nil, reset: resetWindow)
            confirmEntries(page.entries, conversationId: conversationId)
            confirmOutgoing(page.entries, to: .conversation(conversationId))
            transcriptRevision = revision
            if transcriptHistoryLoadedFor != conversationId { transcriptHistoryLoadedFor = conversationId }
            if state.runningTask(for: conversationId) == nil {
                awaitingTranscript.removeValue(forKey: conversationId)
            }
        } catch MarbleClientError.notFound {
            guard hostGeneration.isCurrent(generation), selectedConversationId == conversationId else { return }
            purgeConversation(conversationId)
            errorMessage = "This chat no longer exists"
        } catch {
            guard hostGeneration.isCurrent(generation), selectedConversationId == conversationId,
                  let message = MarbleErrorPresenter.message(for: error) else { return }
            if !historyErrors.contains(conversationId) { historyErrors.insert(conversationId) }
            errorMessage = message
        }
    }

    private func historyEntries(_ id: String) -> [MarbleEntry] {
        id == everyoneConversationId ? everyoneTimeline : marbleTranscripts[id] ?? []
    }

    private func setHistory(_ entries: [MarbleEntry], for id: String, before: String?) {
        if historyBefore[id] != before { historyBefore[id] = before }
        if id == everyoneConversationId {
            if everyoneTimeline != entries { everyoneTimeline = entries }
        } else if marbleTranscripts[id] != entries {
            marbleTranscripts[id] = entries
        }
    }

    private func updateHistory(_ id: String, entries: [MarbleEntry], nextBefore: String?, reset: Bool) {
        let (rows, cursor) = MarbleHistoryWindow.refreshing(
            historyEntries(id), before: historyBefore[id], with: entries, nextBefore: nextBefore, invalidated: reset
        )
        setHistory(rows, for: id, before: cursor)
    }

    func loadOlderHistory(_ id: String, beforePrepend: () -> Void = {}) async {
        guard let client, let before = historyBefore[id], loadingOlder[id] == nil,
              !deletedConversationIDs.contains(id),
              id != everyoneConversationId || !everyoneHistoryNeedsReload else { return }
        let generation = hostGeneration.current
        let historyGeneration = everyoneHistoryGeneration
        loadingOlder[id] = before
        defer {
            if hostGeneration.isCurrent(generation) { loadingOlder[id] = nil }
        }
        do {
            let entries: [MarbleEntry]
            let next: String?
            let paged: Bool
            if id == everyoneConversationId {
                let page = try await client.everyone(before: before)
                (entries, next, paged) = (page.entries, page.hasMore == true ? page.nextBefore : nil, page.hasMore != nil)
            } else {
                let page = try await client.transcript(conversationId: id, before: before)
                (entries, next, paged) = (page.entries, page.hasMore == true ? page.nextBefore : nil, page.hasMore != nil)
            }
            guard hostGeneration.isCurrent(generation), historyBefore[id] == before,
                  id != everyoneConversationId || everyoneHistoryGeneration == historyGeneration else { return }
            if paged {
                let current = historyEntries(id)
                let rows = MarbleHistoryWindow.prepending(entries, to: current)
                if rows.count > current.count { beforePrepend() }
                setHistory(rows, for: id, before: next)
            } else {
                await reloadNewestHistory(id)
            }
        } catch MarbleClientError.unknownHistoryCursor {
            guard hostGeneration.isCurrent(generation), historyBefore[id] == before,
                  id != everyoneConversationId || everyoneHistoryGeneration == historyGeneration else { return }
            await reloadNewestHistory(id)
        } catch {
            // Leave the cursor in place so another upward scroll can retry.
        }
    }

    private func reloadNewestHistory(_ id: String) async {
        if id == everyoneConversationId {
            await loadEveryoneHistory(revision: state.revision, resetWindow: true)
        } else if selectedConversationId == id {
            await loadTranscript(resetWindow: true)
        } else {
            await loadMarbleHistory(id, revision: state.revision, resetWindow: true)
        }
    }

    @Published private var outgoing: [MarbleOutgoing] = []

    func lastOutgoing(to target: MarbleSendTarget) -> UUID? {
        outgoing.last(where: { $0.target == target })?.id
    }

    func outgoingPresentation(_ entries: [MarbleEntry], to target: MarbleSendTarget,
                              conversationId: String?) -> MarbleOutgoingPresentation {
        let messages = outgoing.filter { $0.target == target }.map { message in
            var message = message
            if case let .accepted(taskId?, _) = message.delivery,
               settledToolTasks.contains(taskId) || state.tasks.contains(where: { $0.id == taskId
                   && ["cancelled", "interrupted", "failed", "error"].contains($0.status) }) {
                message.responders = []
            }
            return message
        }
        let liveRows = conversationId.flatMap { liveEntries[$0] } ?? []
        let visible = MarbleEveryoneTimeline.applying(liveRows.filter { $0.threadId == target.threadId }, to: entries)
        return MarbleOutgoingPresentation(durable: MarbleHumanActionReceipts.deduplicating(visible), outgoing: messages,
                                          conversationId: conversationId ?? "")
    }

    @Published var activitySnapshot: MarbleActivitySnapshot = .empty

    func refreshActivity(filter: MarbleActivityFilter = .all) async {
        guard let client else { return }
        do {
            activitySnapshot = try await client.fetchActivity(filter: filter)
        } catch {
            // Fall back cleanly to local state projection if older host doesn't expose /api/activity.
        }
    }

    func uploadAttachment(scopeId: String, name: String, mediaType: String, data: Data) async throws -> MarbleAttachment {
        try await withChatClient {
            try await $0.uploadAttachment(scopeId: scopeId, name: name, mediaType: mediaType, data: data)
        }
    }

    func deleteAttachment(scopeId: String, id: String) async {
        guard let client else { return }
        try? await client.deleteAttachment(scopeId: scopeId, id: id)
    }

    private let attachmentImageCache = MarbleAttachmentImageCache()
    private var attachmentImageLoads: [String: Task<UIImage?, Error>] = [:]
    private var attachmentImageLoadEpoch: UInt64 = 0

    private var attachmentCacheHost: String {
        endpoint?.baseURL.absoluteString ?? "signed-out"
    }

    func cachedAttachmentImage(id: String) -> UIImage? {
        attachmentImageCache.image(host: attachmentCacheHost, id: id)
    }

    @discardableResult
    func cacheAttachmentImage(id: String, data: Data) -> UIImage? {
        attachmentImageCache.store(
            host: attachmentCacheHost,
            id: id,
            data: data,
            epoch: attachmentImageCache.currentEpoch
        )
    }

    func loadAttachmentData(_ attachment: MarbleAttachment) async throws -> Data {
        try await withChatClient {
            try await $0.fetchAttachment(scopeId: attachment.scopeId, id: attachment.id)
        }
    }

    func loadAttachmentImage(_ attachment: MarbleAttachment) async throws -> UIImage? {
        if let cached = cachedAttachmentImage(id: attachment.id) { return cached }
        if let inFlight = attachmentImageLoads[attachment.id] {
            return try await inFlight.value
        }
        guard let client else { throw MarbleClientError.offline("") }
        let host = attachmentCacheHost
        let cache = attachmentImageCache
        let epoch = cache.currentEpoch
        let loadEpoch = attachmentImageLoadEpoch
        let id = attachment.id
        let scopeId = attachment.scopeId
        // One unstructured fetch owns the download and the cache write. View tasks
        // come and go during layout, but every waiter shares this same result.
        let fetch = Task<UIImage?, Error> {
            defer {
                if self.attachmentImageLoadEpoch == loadEpoch {
                    self.attachmentImageLoads[id] = nil
                }
            }
            let data = try await client.fetchAttachment(scopeId: scopeId, id: id)
            return cache.store(host: host, id: id, data: data, epoch: epoch)
        }
        attachmentImageLoads[id] = fetch
        return try await fetch.value
    }

    func loadLinkPreview(url: String) async throws -> MarbleLinkPreview {
        try await withChatClient { try await $0.linkPreview(url: url) }
    }

    func loadLinkPreviewImage(id: String) async throws -> UIImage? {
        let attachment = MarbleAttachment(
            id: id, scopeId: "link-preview", name: "preview.jpg",
            mediaType: "image/jpeg", sizeBytes: 0, isImage: true
        )
        return try await loadAttachmentImage(attachment)
    }

    func send(_ text: String, to target: MarbleSendTarget, entries: [MarbleEntry],
              attachments: [MarbleAttachment] = [],
              onConversation: ((String) -> Void)? = nil) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        #if DEBUG
        let isFixtureSend = fixtureEveryoneSend && target == .everyone()
        #else
        let isFixtureSend = false
        #endif
        guard client != nil || isFixtureSend, (!trimmed.isEmpty || !attachments.isEmpty),
              canSend(to: target) else { return false }
        let responders: [String]
        switch target {
        case .everyone(let thread):
            responders = thread == nil ? MarbleMentions.responders(in: trimmed, roster: prism.marbles) : []
        case .marble(let id): responders = [id]
        case .conversation(let id, _):
            responders = id == marbleGroupConversationId ? []
                : [state.conversation(id)?.marbleId ?? prism.marbles.first(where: { $0.conversationId == id })?.id ?? "marble"]
        }
        let previous = target.isEveryone
            ? outgoingPresentation(entries, to: target, conversationId: everyoneConversationId).entries
            : entries
        let message = MarbleOutgoing(target: target, text: trimmed, responders: responders, entries: previous, attachments: attachments)
        if let onConversation { draftResolutions[message.id] = onConversation }
        outgoing.append(message)
        if !isFixtureSend { transmit(message) }
        return true
    }

    func retrySend(_ id: UUID) {
        guard client != nil,
              let index = outgoing.firstIndex(where: { $0.id == id && $0.delivery == .failed }),
              canSend(to: outgoing[index].target) else { return }
        outgoing[index].delivery = .sending
        transmit(outgoing[index])
    }

    private func canSend(to target: MarbleSendTarget) -> Bool {
        if let id = target.conversationId,
           isDeletedConversation(id) || conversationDeletions[id] == hostGeneration.current {
            return false
        }
        return MarbleOutgoing.canStart(target, alongside: outgoing)
    }

    private func transmit(_ message: MarbleOutgoing) {
        Task {
            var conversationID: String?
            var taskID: String?
            var entryID: String?
            var clientMessageID: String?
            var busyNames: [String] = []
            do {
                try await withChatClient { client in
                    switch message.target {
                    case .everyone(let thread):
                        let reply = try await client.sendEveryone(
                            text: message.text,
                            threadId: thread,
                            clientMessageId: message.id,
                            attachmentIds: message.attachments.map(\.id)
                        )
                        guard reply.ok else { throw MarbleClientError.conflict("The message wasn’t accepted.") }
                        taskID = reply.taskId
                        entryID = reply.entryId
                        clientMessageID = reply.clientMessageID
                        busyNames = reply.busy
                    case .conversation(let id, let thread):
                        let reply = try await client.send(
                            text: message.text,
                            conversationId: id,
                            threadId: thread,
                            clientMessageId: message.id,
                            attachmentIds: message.attachments.map(\.id)
                        )
                        guard reply.accepted || reply.queued == true else {
                            throw MarbleClientError.conflict("The message wasn’t accepted.")
                        }
                        conversationID = reply.conversationId
                        taskID = reply.taskId
                        entryID = reply.entry_id
                        clientMessageID = reply.client_message_id
                    case .marble(let id):
                        guard let marble = prism.marbles.first(where: { $0.id == id }) else {
                            throw MarbleClientError.notFound
                        }
                        if marble.conversationId.isEmpty {
                            let reply = try await client.dispatchSwarm(
                                text: message.text,
                                marbles: [id],
                                clientMessageId: message.id,
                                attachmentIds: message.attachments.map(\.id)
                            )
                            entryID = reply.entry_id
                            clientMessageID = reply.client_message_id
                            taskID = reply.taskId
                        } else {
                            let reply = try await client.send(
                                text: message.text,
                                conversationId: marble.conversationId,
                                clientMessageId: message.id,
                                attachmentIds: message.attachments.map(\.id)
                            )
                            guard reply.accepted || reply.queued == true else {
                                throw MarbleClientError.conflict("The message wasn’t accepted.")
                            }
                            conversationID = reply.conversationId
                            taskID = reply.taskId
                            entryID = reply.entry_id
                            clientMessageID = reply.client_message_id
                        }
                    }
                }
                if let clientMessageID, UUID(uuidString: clientMessageID) != message.id {
                    throw MarbleClientError.decoding("The send response used a different message ID.")
                }
                guard let index = outgoing.firstIndex(where: { $0.id == message.id }) else { return }
                var accepted = outgoing[index]
                let noEmptyTask = taskID.flatMap { $0.isEmpty ? nil : $0 }
                let previousTask: String?
                if case let .accepted(taskId, _) = accepted.delivery { previousTask = taskId }
                else { previousTask = nil }
                accepted.delivery = .accepted(taskId: noEmptyTask ?? previousTask,
                                              entryId: accepted.confirmedEntryID ?? entryID)
                let busyIDs = Set(prism.marbles.filter { marble in
                    busyNames.contains { $0.caseInsensitiveCompare(marble.name) == .orderedSame }
                        || (marble.isDefault && busyNames.contains("Marble"))
                }.map(\.id))
                accepted.responders.removeAll { busyIDs.contains($0) }
                let resolved = moveDraft(&accepted, to: conversationID)
                outgoing[index] = accepted
                if let noEmptyTask, message.target == .everyone() { everyoneTaskIds.insert(noEmptyTask) }
                if let resolved { finishDraftResolution(message.id, conversationID: resolved) }
                await refresh()
            } catch {
                guard let index = outgoing.firstIndex(where: { $0.id == message.id }) else { return }
                outgoing[index].recordFailure(MarbleClientError.from(error))
                if outgoing[index].delivery == .pending { scheduleEventRefresh() }
            }
        }
    }

    private var draftResolutions: [UUID: (String) -> Void] = [:]

    private func moveDraft(_ message: inout MarbleOutgoing, to conversationID: String?) -> String? {
        guard let conversationID, !conversationID.isEmpty else { return nil }
        switch message.target {
        case .conversation(nil, nil), .marble:
            message.target = .conversation(conversationID)
            return conversationID
        default:
            return nil
        }
    }

    private func finishDraftResolution(_ id: UUID, conversationID: String) {
        if selectedConversationId == nil { selectedConversationId = conversationID }
        draftResolutions.removeValue(forKey: id)?(conversationID)
    }

    private func confirmOutgoing(_ entries: [MarbleEntry], to target: MarbleSendTarget) {
        guard outgoing.contains(where: { $0.target == target && $0.confirmedEntryID == nil }) else { return }
        var messages = outgoing
        var claimed = Set(messages.compactMap(\.confirmedEntryID))
        for index in messages.indices where messages[index].target == target && messages[index].confirmedEntryID == nil {
            guard let match = messages[index].match(in: entries), claimed.insert(match.id).inserted else { continue }
            messages[index].confirm(match)
        }
        if messages != outgoing { outgoing = messages }
    }

    /// Queue a follow-up behind a busy agent so it runs right after the active turn finishes.
    @discardableResult
    func queueFollowUp(
        _ text: String,
        conversationId: String?,
        marbleId: String? = nil,
        threadId: String? = nil,
        attachments: [MarbleAttachment] = []
    ) async -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty || !attachments.isEmpty else { return false }
        let sendText = trimmed.isEmpty ? "See attached." : trimmed
        do {
            let reply = try await client.sendFollowUp(
                text: sendText,
                conversationId: conversationId,
                marbleId: marbleId,
                threadId: threadId,
                clientMessageId: UUID(),
                attachmentIds: attachments.isEmpty ? nil : attachments.map(\.id)
            )
            guard reply.accepted || reply.queued == true else {
                errorMessage = "The follow-up wasn’t accepted."
                return false
            }
            errorMessage = nil
            // The POST already carries the acceptance. Refreshing the whole
            // product here can occupy the composer for a full network timeout,
            // so state catches up through the event-driven refresh instead.
            scheduleEventRefresh()
            return true
        } catch {
            presentError(error)
            return false
        }
    }

    /// Follow-ups waiting on the host for this chat (control queue or queued default-worker tasks).
    func followUpPresentation(_ entries: [MarbleEntry], conversationId: String?, marbleId: String? = nil) -> MarbleFollowUpPresentation {
        var seen: Set<String> = []
        let queue = (state.control?.queue ?? []).filter { item in
            guard item.threadId?.isEmpty != false else { return false }
            let matchesConversation = conversationId.map { !$0.isEmpty && item.conversationId == $0 } ?? false
            let matchesMarble = marbleId.map { !$0.isEmpty && item.marbleId == $0 && (item.conversationId == nil || item.conversationId == conversationId) } ?? false
            return (matchesConversation || matchesMarble) && seen.insert(item.id).inserted
        }
        var presentation = MarbleFollowUpPresentation(entries: entries, queue: queue, conversationId: conversationId)
        if let conversationId, !conversationId.isEmpty {
            presentation.markQueued(state.tasks.filter {
                $0.status == "queued" && $0.conversationId == conversationId && !seen.contains($0.id)
            })
        }
        return presentation
    }

    /// Send a correction into the turn that is running now.
    /// Returns whether the host accepted the correction, so the composer
    /// keeps the draft when it did not.
    @discardableResult
    func steer(_ text: String, conversationId: String?, taskId: String?) async -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else { return false }
        guard let taskId else {
            errorMessage = "Nothing is running to correct"
            return false
        }
        do {
            try await client.steer(
                text: trimmed,
                conversationId: conversationId,
                taskId: taskId
            )
            errorMessage = nil
            return true
        } catch {
            presentError(error)
            return false
        }
    }

    /// Repeat a failed, cancelled, or interrupted turn.
    @Published private(set) var retryingTurns: Set<String> = []
    @Published private(set) var retryFailures: Set<String> = []

    func retry(taskId: String) async {
        guard let client, !taskId.isEmpty, retryingTurns.insert(taskId).inserted else { return }
        let generation = hostGeneration.current
        retryFailures.remove(taskId)
        do {
            try await client.retry(taskId: taskId)
            guard hostGeneration.isCurrent(generation) else { return }
            await refresh()
        } catch {
            guard hostGeneration.isCurrent(generation) else { return }
            retryFailures.insert(taskId)
        }
        guard hostGeneration.isCurrent(generation) else { return }
        retryingTurns.remove(taskId)
    }

    func tools(for taskID: String) -> [MarbleToolActivity] { toolsByTurn[taskID] ?? [] }

    func collaborationTools(for conversationId: String?) -> [MarbleToolActivity] {
        guard let conversationId else { return liveTools }
        return toolsByTurn.flatMap { taskId, calls -> [MarbleToolActivity] in
            let belongsToConversation = state.tasks.contains {
                $0.id == taskId && $0.conversationId == conversationId
            }
            guard belongsToConversation || calls.contains(where: {
                $0.entryIDs[conversationId] != nil
            }) else { return [] }
            return calls
        }
        .sorted { $0.sequence < $1.sequence }
    }

    func toolActivity(for entry: MarbleEntry) -> MarbleToolActivity? {
        guard var tool = MarbleToolActivity.fromTranscript(entry) else { return nil }
        if let live = tools(for: entry.taskId).first(where: { $0.entryIDs[entry.conversationId] == entry.id }) {
            // Keep the durable label; a persisted start row can lag the SSE end.
            if live.status != .running { tool.status = live.status }
            tool.sender = live.sender
            if tool.pebbleTasks.isEmpty { tool.pebbleTasks = live.pebbleTasks }
            if tool.ended == nil { tool.ended = live.ended }
            if tool.details?.elapsedMs == nil { tool.details = live.details ?? tool.details }
        }
        if tool.status == .running && (settledToolTasks.contains(entry.taskId)
            || state.tasks.contains(where: { $0.id == entry.taskId && !$0.isRunning && $0.status != "queued" })) {
            tool.status = .finished
        }
        return tool
    }

    func withLiveToolRows(_ entries: [MarbleEntry], conversationId: String?, threadId: String? = nil) -> [MarbleEntry] {
        guard let conversationId, !toolsByTurn.isEmpty else { return entries }
        var activeTasks = Set(state.tasks.filter { isRunActive($0, entries: entries) }.map(\.id))
        if let task = live[conversationId]?.taskId, !settledToolTasks.contains(task) { activeTasks.insert(task) }
        return MarbleToolActivity.insertingLiveRows(
            toolsByTurn, into: entries, activeTasks: activeTasks,
            conversationId: conversationId, threadId: threadId
        )
    }

    func hasTranscriptToolRows(in conversationId: String, taskId: String) -> Bool {
        guard !taskId.isEmpty else { return false }
        let entries: [MarbleEntry]
        if conversationId == everyoneConversationId {
            entries = everyoneEntries
        } else if conversationId == selectedConversationId {
            entries = transcript
        } else {
            entries = marbleTranscripts[conversationId] ?? []
        }
        return entries.contains { $0.kind == "tool" && $0.taskId == taskId }
            || tools(for: taskId).contains { $0.entryIDs[conversationId] != nil }
    }

    func reasoning(for taskId: String) -> String {
        guard !taskId.isEmpty else { return "" }
        if let streamed = reasoningByTurn[taskId] { return streamed }
        guard let task = state.tasks.first(where: { $0.id == taskId }),
              let entries = marbleTranscripts[task.conversationId] else { return "" }
        return entries.filter { $0.taskId == taskId && $0.kind == "reasoning" }.map(\.text).joined(separator: "\n\n")
    }

    func reasoningDuration(for taskId: String) -> TimeInterval? {
        reasoningDurationByTurn[taskId]
    }

    func isTaskWorking(_ task: MarbleTask) -> Bool {
        isRunActive(task) && prism.marbles.contains { marble in
            isAgentWorking(marble) && activeTaskIds(for: marble).contains(task.id)
        }
    }

    func isRunActive(_ task: MarbleTask, entries: [MarbleEntry] = []) -> Bool {
        MarbleRunReconciliation.isActive(task, settled: settledToolTasks, entries: entries)
    }

    func isRunSettled(_ id: String) -> Bool {
        settledToolTasks.contains(id) || state.tasks.contains {
            $0.id == id && !$0.isRunning && $0.status != "queued"
        }
    }

    func isAwaitingReply(in conversationId: String?, entries: [MarbleEntry]) -> Bool {
        guard let conversationId, let taskId = awaitingTranscript[conversationId],
              !settledToolTasks.contains(taskId) else { return false }
        return !entries.contains { $0.taskId == taskId && ["assistant", "failure", "error"].contains($0.kind) }
    }

    func isAgentWorking(_ marble: MarblePrismMarble) -> Bool {
        let reported = marble.activeTaskIds(presence: presence.agents?[marble.id])
        return marble.isWorking(presence: presence.agents?[marble.id])
            && (reported.isEmpty || reported.contains { !isRunSettled($0) })
    }

    func agentState(for marble: MarblePrismMarble) -> String {
        let reported = marble.displayState(presence: presence.agents?[marble.id])
        return reported == "Working…" && !isAgentWorking(marble) ? "Idle" : reported
    }

    private func activeTaskIds(for marble: MarblePrismMarble) -> [String] {
        marble.activeTaskIds(presence: presence.agents?[marble.id]).filter { !isRunSettled($0) }
    }

    func agentName(for taskId: String) -> String? {
        guard !taskId.isEmpty else { return nil }
        let owner = state.tasks.first { $0.id == taskId }?.marbleId
        if let marble = prism.marbles.first(where: { $0.id == owner || activeTaskIds(for: $0).contains(taskId) }) {
            return marble.name
        }
        if owner == "marble" { return "Marble" }
        return nil
    }

    func agentName(for task: MarbleTask) -> String? {
        if let owner = task.marbleId, !owner.isEmpty {
            if let marble = prism.marbles.first(where: { $0.id == owner }) {
                return marble.name
            }
            if owner == "marble" { return "Marble" }
        }
        return agentName(for: task.id) ?? agentName(forConversation: task.conversationId)
    }

    func agentName(forConversation conversationId: String?) -> String? {
        guard let conversationId, !conversationId.isEmpty else { return nil }
        if let direct = prism.marbles.first(where: { $0.conversationId == conversationId }) {
            return direct.name
        }
        if let owner = state.conversations.first(where: { $0.id == conversationId })?.marbleId,
           !owner.isEmpty {
            if let marble = prism.marbles.first(where: { $0.id == owner }) {
                return marble.name
            }
            if owner == "marble" { return "Marble" }
        }
        return nil
    }

    func activeAgentName(
        conversationId: String?,
        taskId: String? = nil,
        responders: [String] = []
    ) -> String {
        if let taskId, !taskId.isEmpty, let byTask = agentName(for: taskId) {
            return byTask
        }
        if let firstResponder = responders.first {
            if let byResponder = prism.marbles.first(where: { $0.id == firstResponder })?.name {
                return byResponder
            }
            if firstResponder == "marble" { return "Marble" }
        }
        if let byConversation = agentName(forConversation: conversationId) {
            return byConversation
        }
        return "Marble"
    }

    func latestTurn(in conversationID: String?) -> MarbleTask? {
        guard let conversationID, !conversationID.isEmpty else { return nil }
        return state.tasks.last { $0.conversationId == conversationID && !threadTaskIds.contains($0.id) }
    }

    private func mainChatTask(in id: String?, state: MarbleState) -> MarbleTask? {
        guard let id else { return nil }
        let known = transcript(for: id)
        return state.tasks.first {
            $0.conversationId == id && !threadTaskIds.contains($0.id) && isRunActive($0, entries: known)
        }
    }

    var everyoneTurns: [MarbleTask] {
        let ids = Set(everyoneEntries.map(\.taskId)).union(everyoneTaskIds)
        return state.tasks.filter {
            !threadTaskIds.contains($0.id) && (ids.contains($0.id) || $0.conversationId == everyoneConversationId)
        }
    }

    /// Transcript search across every conversation.
    func search(query: String, threadId: String? = nil) async throws -> [MarbleSearchResult] {
        try await withChatClient { try await $0.messageSearch(query: query, threadId: threadId) }
    }

    func threads(in conversationId: String) async throws -> [MarbleThread] {
        #if DEBUG
        if let fixtureThreads {
            return fixtureThreads.values.map(\.thread).filter { $0.conversationId == conversationId }
        }
        #endif
        return try await withChatClient { try await $0.threads(conversationId: conversationId) }
    }

    func refreshEveryoneThreads() async throws {
        let revision = threadHostRevision
        everyoneThreadRequest &+= 1
        let request = everyoneThreadRequest
        let threads: [MarbleThread]
        do {
            threads = try await self.threads(in: everyoneConversationId)
                .sorted { $0.summary.lastActivityAt > $1.summary.lastActivityAt }
        } catch {
            try Task.checkCancellation()
            guard revision == threadHostRevision, request == everyoneThreadRequest else { throw CancellationError() }
            throw error
        }
        try Task.checkCancellation()
        guard revision == threadHostRevision, request == everyoneThreadRequest else { throw CancellationError() }
        guard everyoneThreadList != threads else { return }
        everyoneThreadList = threads
        saveCache()
    }

    func refreshGroupThreads() async throws {
        let revision = threadHostRevision
        let threads = try await self.threads(in: marbleGroupConversationId)
        try Task.checkCancellation()
        guard revision == threadHostRevision else { throw CancellationError() }
        groupThreadList = threads
    }

    func threadPage(_ id: String) -> MarbleThreadPage? {
        #if DEBUG
        if let page = fixtureThreads?[id] { return page }
        #endif
        return threadPages[id]
    }

    func collaborationEntries(threadIDs: Set<String>, conversationIDs: Set<String> = []) -> [MarbleEntry] {
        let threadEntries = threadIDs.sorted().flatMap { id in
            (threadPage(id)?.entries ?? []).map { entry in
                var scoped = entry
                if scoped.threadId == nil { scoped.threadId = id }
                return scoped
            }
        }
        return threadEntries + conversationIDs.sorted().flatMap { transcript(for: $0) }
    }

    func loadCollaborationHistory(threadIDs: Set<String>, conversationIDs: Set<String>) async {
        for id in conversationIDs where !Task.isCancelled {
            await loadMarbleHistory(id, revision: state.revision)
        }
        for id in threadIDs where !Task.isCancelled {
            try? await loadThreadHistory(id)
        }
    }

    func collaborationWorkerTools(taskIDs: Set<String>, threadIDs: Set<String>) -> [MarbleToolActivity] {
        toolsByTurn.values.flatMap { $0 }.filter { tool in
            taskIDs.contains(tool.taskID ?? "") || tool.threadId.map(threadIDs.contains) == true
        }
        .sorted { $0.sequence < $1.sequence }
    }

    func loadThreadHistory(_ id: String, resetWindow: Bool = false) async throws {
        #if DEBUG
        if let page = fixtureThreads?[id], id == "fixture-missed-event",
           !MarbleRunReconciliation.hasFinalEntry(for: id, in: page.entries) {
            try await Task.sleep(for: .seconds(4))
            var final = MarbleEntry(conversationId: page.thread.conversationId, kind: "assistant",
                                    text: "I checked the tests. All three now pass.", taskId: id,
                                    at: UInt64(Date().timeIntervalSince1970 * 1000),
                                    speaker: "m-ben", speakerName: "Ben")
            final.serverID = "\(id)-reply"
            final.threadId = id
            confirmEntries([final], conversationId: page.thread.conversationId)
            objectWillChange.send()
            fixtureThreads?[id]?.entries.append(final)
        }
        if fixtureThreads?[id] != nil { return }
        #endif
        var page = try await withChatClient { try await $0.thread(id: id) }
        let conversation = page.thread.conversationId
        guard !deletedConversationIDs.contains(conversation) else { throw MarbleClientError.notFound }
        let target: MarbleSendTarget = conversation == everyoneConversationId
            ? .everyone(thread: id) : .conversation(conversation, thread: id)
        confirmOutgoing(page.entries, to: target)
        confirmEntries(page.entries, conversationId: conversation)
        let previous = resetWindow ? nil : threadPages[id]
        (page.entries, page.nextBefore) = MarbleHistoryWindow.refreshing(
            previous?.entries ?? [], before: previous?.nextBefore, with: page.entries,
            nextBefore: page.hasMore == true ? page.nextBefore : nil
        )
        if threadPages[id] != page {
            threadPages[id] = page
            saveCache()
        }
    }

    func loadOlderThread(_ id: String, beforePrepend: () -> Void = {}) async {
        guard let before = threadPages[id]?.nextBefore, loadingOlderThreads[id] == nil else { return }
        let generation = hostGeneration.current
        loadingOlderThreads[id] = before
        defer {
            if hostGeneration.isCurrent(generation) { loadingOlderThreads[id] = nil }
        }
        do {
            var older = try await withChatClient { try await $0.thread(id: id, before: before) }
            guard let current = threadPages[id], current.nextBefore == before else { return }
            if older.hasMore == nil {
                try await loadThreadHistory(id, resetWindow: true)
                return
            }
            older.entries = MarbleHistoryWindow.prepending(older.entries, to: current.entries)
            if older.hasMore != true { older.nextBefore = nil }
            if older.entries.count > current.entries.count { beforePrepend() }
            threadPages[id] = older
        } catch MarbleClientError.unknownHistoryCursor {
            guard hostGeneration.isCurrent(generation), threadPages[id]?.nextBefore == before else { return }
            try? await loadThreadHistory(id, resetWindow: true)
        } catch {
            // Keep the current rows and allow another scroll to retry.
        }
    }

    func startThread(from entry: MarbleEntry) async throws -> MarbleThread {
        guard let id = entry.serverID else { throw MarbleClientError.notFound }
        let thread = try await withChatClient {
            try await $0.createThread(conversationId: entry.conversationId, parentEntryId: id)
        }
        threadUpdates[thread.id] = thread
        return thread
    }

    func startEveryoneThread(title: String) async throws -> MarbleThread {
        let thread = try await withChatClient {
            try await $0.createThread(conversationId: everyoneConversationId, title: title)
        }
        threadUpdates[thread.id] = thread
        return thread
    }

    func startGroupThread(title: String, group: MarbleGroupThread) async throws -> MarbleThread {
        let thread = try await withChatClient {
            try await $0.createThread(conversationId: marbleGroupConversationId, title: title, group: group)
        }
        threadUpdates[thread.id] = thread
        return thread
    }

    func updateGroupMembers(_ id: String, members: [String]) async throws {
        try await withChatClient { try await $0.updateGroupMembers(id, members: members) }
        try await loadThreadHistory(id)
    }

    func respondToGroupSuggestion(_ id: String, agentId: String, add: Bool) async throws {
        try await withChatClient { try await $0.respondToGroupSuggestion(id, agentId: agentId, add: add) }
        try await loadThreadHistory(id)
    }

    func updateEveryoneThread(_ id: String, action: String) async throws {
        try await withChatClient { try await $0.updateEveryoneThread(id, action: action) }
        threadPages.removeValue(forKey: id)
        threadUpdates.removeValue(forKey: id)
        if action == "delete" || action == "archive" {
            groupThreadList.removeAll { $0.id == id }
        }
    }

    func threadSummary(for entry: MarbleEntry) -> MarbleThreadSummary? {
        if let id = entry.thread?.id {
            return threadUpdates[id]?.summary ?? entry.thread
        }
        guard let id = entry.serverID else { return nil }
        return threadUpdates.values.first {
            $0.conversationId == entry.conversationId && $0.parentEntryId == id
        }?.summary
    }

    func transcript(conversationId: String, around entryId: String) async throws -> [MarbleEntry] {
        let page = try await withChatClient {
            try await $0.transcript(conversationId: conversationId, around: entryId)
        }
        return page.entries.filter { $0.threadId == nil }
    }

    private func withChatClient<T>(_ operation: (MarbleClient) async throws -> T) async throws -> T {
        guard let client else { throw MarbleClientError.offline("") }
        let generation = hostGeneration.current
        let result = try await operation(client)
        try Task.checkCancellation()
        guard hostGeneration.isCurrent(generation) else { throw CancellationError() }
        return result
    }

    func addMarble(
        name: String, role: String = "", glyph: String, hue: Int,
        workspace: String = "", persona: String = "", card: MarbleAgentCard? = nil,
        duplicateId: String? = nil
    ) async -> String? {
        guard let client else {
            errorMessage = "Reconnect to your host to create a Marble."
            return nil
        }
        let existing = Set(prism.marbles.map(\.id))
        do {
            let draft = MarbleClient.MarbleDraft(
                name: name,
                role: role,
                glyph: glyph,
                hue: hue,
                workspace: workspace,
                persona: persona,
                card: card,
                duplicateId: duplicateId
            )
            let updated = try await client.addMarble(draft)
            errorMessage = nil
            prismNotice = "\(draft.name) is here."
            await refresh()
            return updated.marbles.first { !existing.contains($0.id) && $0.name == draft.name }?.id
        } catch {
            prismNotice = nil
            presentError(error)
        }
        return nil
    }

    /// Edit one marble: name, look, or its personality.
    func updateMarble(_ id: String, update: MarbleClient.MarbleUpdate) async {
        guard let client else { return }
        do {
            _ = try await client.updateMarble(id: id, update)
            errorMessage = nil
        } catch {
            presentError(error)
        }
        await refresh()
    }

    /// Forget the tool tips one agent saved; later chats start without them.
    func clearToolTips(_ id: String) async {
        guard let client else { return }
        do {
            try await client.clearToolTips(id: id)
            errorMessage = nil
        } catch {
            presentError(error)
        }
        await refresh()
    }

    /// Default-Marble turns this iPhone started from Everyone.
    @Published private(set) var everyoneTaskIds: Set<String> = []

    /// Names to show a thinking bubble for under the Everyone timeline.
    var everyoneThinking: [MarblePrismMarble] {
        let visibleOutcomes = Set(everyoneEntries.filter {
            ["assistant", "failure", "error"].contains($0.kind)
        }.map(\.taskId))
        return prism.marbles.filter { marble in
            let activeIds = activeTaskIds(for: marble)
            let mainIds = activeIds.filter { !threadTaskIds.contains($0) }
            return MarbleEveryoneTimeline.showsThinking(
                working: isAgentWorking(marble) && (activeIds.isEmpty || !mainIds.isEmpty),
                activeTaskIds: mainIds,
                previousTaskIds: (publishedEveryoneWork[marble.id] ?? []).filter { !threadTaskIds.contains($0) },
                visibleOutcomes: visibleOutcomes
            )
        }
    }

    /// The shared plane's timeline, as last fetched from the host.
    var everyoneEntries: [MarbleEntry] {
        let entries = everyoneTimeline.isEmpty ? state.transcript(for: everyoneConversationId) : everyoneTimeline
        return entries.filter { $0.threadId == nil }
    }

    /// Settings → Data: wipe the shared plane's history on the host.
    func clearEveryone() async {
        guard let client else { return }
        do {
            try await client.clearEveryone()
            setHistory([], for: everyoneConversationId, before: nil)
            clearEveryoneThreads()
            await refresh()
        } catch {
            prismNotice = MarbleErrorPresenter.message(for: error, fallback: "Couldn’t clear Everyone. Try again.")
        }
    }

    private func clearEveryoneThreads() {
        threadPages = threadPages.filter { $0.value.thread.conversationId != everyoneConversationId }
        threadUpdates = threadUpdates.filter { $0.value.conversationId != everyoneConversationId }
        everyoneThreadList = []
        threadHostRevision &+= 1
        saveCache()
    }

    /// The marble a transcript row is speaking as, for its label and dot.
    func speakerStyle(for entry: MarbleEntry) -> MarbleSpeakerStyle? {
        guard var style = MarbleSpeakerStyle.for(entry: entry, marbles: prism.marbles) else { return nil }
        if let agent = prism.marbles.first(where: { $0.id == entry.speaker || $0.name == entry.speakerName }) {
            let identity = rosterStyle(for: agent)
            style.hue = identity.hue
            style.glyph = identity.glyph
        }
        return style
    }

    /// A marble's own chat transcript once it has a durable conversation.
    func marbleTranscript(_ marble: MarblePrismMarble) -> [MarbleEntry] {
        let entries = marbleTranscripts[marble.conversationId] ?? state.transcript(for: marble.conversationId)
        return entries.filter { $0.threadId == nil }
    }

    /// Stop the turn a marble is working on in its own chat.
    func stop(_ marble: MarblePrismMarble) async {
        guard let client, !marble.taskId.isEmpty else { return }
        do {
            try await client.cancel(taskId: marble.taskId)
        } catch {
            presentError(error)
        }
        await refresh()
    }

    func removeMarble(_ marble: MarblePrismMarble) async {
        guard let client else { return }
        do {
            try await client.removeMarble(id: marble.id)
            errorMessage = nil
            prismNotice = "\(marble.name) was removed. Its chat stays readable."
        } catch {
            prismNotice = nil
            presentError(error)
        }
        await refresh()
    }

    func loadTools() async {
        guard let client else { return }
        do {
            toolInventory = try await client.tools()
        } catch {
            presentError(error)
        }
    }

    func desktopActivities(for conversationId: String?) -> [MarbleDesktopActivity] {
        guard let conversationId else { return [] }
        return desktopActivitiesByConversation[conversationId] ?? []
    }

    func desktopControl(for _: String?, threadId _: String? = nil) -> MarbleDesktopStatus? {
        // Desktop control is host-wide: the holder, queue, and sign-in request
        // are not scoped to the engine conversation that last touched the desktop.
        desktopControlsByConversation[""]
    }

    func fetchDesktopStatus() async throws -> MarbleDesktopStatus {
        guard let client else { throw URLError(.notConnectedToInternet) }
        return try await client.desktopStatus()
    }

    func fetchDesktopFrame() async throws -> MarbleDesktopFrame? {
        guard let client else { throw URLError(.notConnectedToInternet) }
        return try await client.desktopFrame()
    }

    func desktopStream() async throws -> AsyncThrowingStream<MarbleDesktopFrame, any Error> {
        guard let client else { throw URLError(.notConnectedToInternet) }
        return try await client.desktopStream()
    }

    func setDesktopControl(_ action: MarbleDesktopControlAction, conversationId: String? = nil, threadId: String? = nil) async throws {
        guard let client else { throw URLError(.notConnectedToInternet) }
        let surfaceConversationId = conversationId ?? selectedConversationId
        try await client.setDesktopControl(action)
        if action == .take,
           let fallback = fallbackTranscriptAction(
               kinds: ["desktopControl"],
               conversationId: surfaceConversationId,
               threadId: threadId,
               payloadIdentifierKeys: ["requestId", "request", "id"],
               allowPayloadIdentifiers: true
           ) {
            resolveTranscriptHumanActions(status: "approved") { $0.id == fallback.id }
        }
        await refreshDesktopStatus(for: surfaceConversationId)
        scheduleEventRefresh()
    }

    func sendDesktopInput(_ input: MarbleDesktopInput) async throws {
        guard let client else { throw URLError(.notConnectedToInternet) }
        try await client.sendDesktopInput(input)
    }

    func fetchAttachmentData(scopeId: String, id: String) async throws -> Data {
        guard let client else { throw URLError(.notConnectedToInternet) }
        return try await client.fetchAttachment(scopeId: scopeId, id: id)
    }

    func refreshDesktopStatus(for _: String?) async {
        guard let client else { return }
        do {
            desktopControlsByConversation[""] = try await client.desktopStatus()
        } catch {
            presentError(error)
        }
    }

    func loadAutonomySettings() async {
        guard let client else { return }
        do {
            hostAutonomy = try await client.settings().autonomySettings
        } catch {
            presentError(error)
        }
    }

    func setAutonomy(_ autonomy: MarbleAutonomy, marbleId: String? = nil) async {
        guard let client else { return }
        do {
            if let marbleId {
                var card = prism.marbles.first(where: { $0.id == marbleId })?.card ?? MarbleAgentCard()
                card.autonomy = autonomy
                state.prism = try await client.updateMarble(id: marbleId, .init(card: card))
            } else {
                try await client.updateAutonomy(autonomy)
                hostAutonomy = autonomy
            }
            errorMessage = nil
        } catch {
            presentError(error)
        }
    }

    /// Read the workspace crate map. A host outside a workspace has none, which
    /// is a plain answer rather than a failure of the sheet.
    func loadCrates() async {
        guard let client else { return }
        cratesLoading = true
        do {
            crates = try await client.crates()
            cratesError = nil
        } catch {
            if let message = MarbleErrorPresenter.message(for: error) {
                crates = nil
                cratesError = message
            }
        }
        cratesLoading = false
    }

    func cancelActiveTask() async {
        guard let taskId = activeTaskId else { return }
        await cancel(taskID: taskId)
    }

    func cancel(taskID: String) async {
        guard !taskID.isEmpty, let client else { return }
        do {
            try await client.cancel(taskId: taskID)
        } catch {
            presentError(error)
        }
    }

    struct MarbleDecisionOutcome {
        var succeeded: Bool
        var grantCreated: Bool
    }

    @discardableResult
    func decide(
        _ approval: MarbleApproval,
        allow: Bool,
        grantMode: MarbleApprovalGrantMode = .once,
        credentials: [String: String]? = nil
    ) async -> MarbleDecisionOutcome {
        guard let client else { return MarbleDecisionOutcome(succeeded: false, grantCreated: false) }
        var succeeded = false
        var grantCreated = false
        do {
            grantCreated = try await client.decide(
                requestId: approval.requestId,
                allow: allow,
                grantMode: approval.rememberable ? grantMode : .once,
                credentials: credentials
            )
            succeeded = true
            state.approvals.removeAll {
                $0.id == approval.id || $0.requestId == approval.requestId
            }
            let resolvedTranscriptAction = resolveApprovalTranscriptActions(
                approval: approval,
                status: allow ? "approved" : "denied"
            )
            if !resolvedTranscriptAction {
                insertApprovalReceipt(approval: approval, status: allow ? "approved" : "denied")
            }
        } catch {
            presentError(error)
        }
        MarbleDiagnostics.shared.log("approval_decision_sent", fields: [
            "requestId": approval.requestId,
            "tool": approval.tool,
            "allow": allow,
            "grantMode": (approval.rememberable ? grantMode : .once).rawValue,
            "succeeded": succeeded,
            "conversationId": approval.conversationId ?? "",
        ])
        await refresh()
        return MarbleDecisionOutcome(succeeded: succeeded, grantCreated: grantCreated)
    }

    // MARK: - Control layer

    func setProfile(_ profile: String) async {
        guard let client else { return }
        do {
            try await client.setProfile(profile)
        } catch {
            presentError(error)
        }
        await refresh()
    }

    func setPaused(_ paused: Bool) async {
        await changeHostPause { try await $0.setPaused(paused) }
    }

    func stopEverything() async {
        await changeHostPause { try await $0.stopEverything() }
    }

    private func changeHostPause(_ request: (MarbleClient) async throws -> MarbleControl) async {
        guard !changingHostPause else { return }
        changingHostPause = true
        defer { changingHostPause = false }
        do {
            let control = try await withChatClient(request)
            hostPauseRevision &+= 1
            state.control = control
            saveCache()
        } catch is CancellationError {
            return
        } catch {
            hostPauseError = MarbleErrorPresenter.message(for: error)
            return
        }
        await refresh()
    }

    func revokeGrant(_ grantId: String) async {
        guard let client else { return }
        do {
            try await client.revokeGrant(grantId)
        } catch {
            presentError(error)
        }
        await refresh()
    }

    /// Host-wide and per-marble model state reported by the host.
    @Published var availableModels: [MarbleModelList.Model] = []
    @Published private(set) var activeModel = ""
    @Published private(set) var modelAssignments: [MarbleModelList.MarbleAssignment] = []
    /// True only when the host supplied the parity `marbles` array; older
    /// hosts omit it and still keep selections in each marble's card.
    @Published private(set) var modelAssignmentsAuthoritative = false
    @Published var modelError: String?
    @Published var providerStatus: MarbleAuthStatus?

    func loadModels() async {
        guard let client else {
            modelError = "Connect to your host to choose models."
            return
        }
        do {
            let list = try await client.models()
            availableModels = list.models
            activeModel = list.activeModel ?? ""
            modelAssignments = list.marbles
            modelAssignmentsAuthoritative = list.includesMarbleAssignments
            modelError = nil
        } catch {
            modelError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t load models. Try again."
        }
    }

    func modelSelection(for marbleId: String) -> String {
        if let assignment = modelAssignments.first(where: { $0.id == marbleId }) {
            return assignment.model
        }
        if modelAssignmentsAuthoritative { return "" }
        return prism.marbles.first { $0.id == marbleId }?.card?.model ?? ""
    }

    func effectiveModel(for marbleId: String) -> String {
        if let assignment = modelAssignments.first(where: { $0.id == marbleId }),
           !assignment.effectiveModel.isEmpty {
            return assignment.effectiveModel
        }
        let selected = modelSelection(for: marbleId)
        if !selected.isEmpty { return selected }
        if !model.isEmpty { return model }
        return activeModel
    }

    func modelLabel(for marble: MarblePrismMarble) -> String {
        modelSelection(for: marble.id).isEmpty ? "Host default" : modelSelection(for: marble.id)
    }

    /// Save one marble's model through the host's per-marble route. Nil means
    /// the save failed and `modelError` already says why.
    func setMarbleModel(_ marbleId: String, model: String) async -> MarbleModelUpdate? {
        guard let client else { return nil }
        do {
            let reply = try await client.setMarbleModel(marbleId: marbleId, model: model)
            let assignment = MarbleModelList.MarbleAssignment(
                id: marbleId,
                model: reply.model,
                effectiveModel: reply.effectiveModel,
                inherits: reply.model.isEmpty
            )
            if let index = modelAssignments.firstIndex(where: { $0.id == marbleId }) {
                modelAssignments[index] = assignment
            } else {
                modelAssignments.append(assignment)
            }
            errorMessage = nil
            modelError = nil
            await refresh()
            return reply
        } catch {
            modelError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t save that model. Try again."
            return nil
        }
    }

    // MARK: - Connectors

    @Published private(set) var connectors: [MarbleConnector] = []
    @Published private(set) var connectorsLoading = false
    @Published private(set) var connectorsLoaded = false
    @Published var connectorsError: String?
    private var connectorLoadGeneration = 0

    func connectorMarbleName(_ marbleId: String) -> String {
        if let marble = prism.marbles.first(where: { $0.id == marbleId }) {
            return marble.name
        }
        return marbleId == "marble" ? "Marble" : "Removed Marble"
    }

    func loadConnectors() async {
        guard let client else {
            connectorLoadGeneration += 1
            connectors = []
            connectorsLoading = false
            connectorsLoaded = false
            connectorsError = "Connect to your host to see connectors."
            return
        }
        connectorLoadGeneration += 1
        let generation = connectorLoadGeneration
        connectorsLoading = true
        defer {
            if generation == connectorLoadGeneration { connectorsLoading = false }
        }
        do {
            let fetched = try await client.connectors()
            guard generation == connectorLoadGeneration else { return }
            connectors = fetched
            connectorsLoaded = true
            connectorsError = nil
        } catch {
            guard generation == connectorLoadGeneration else { return }
            connectorsLoaded = false
            connectorsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t load connectors. Try again."
        }
    }

    private func replaceConnector(_ connector: MarbleConnector) {
        if let index = connectors.firstIndex(where: { $0.id == connector.id }) {
            connectors[index] = connector
        } else {
            connectors.append(connector)
        }
    }

    /// The contract embeds the active OAuth flow in its inline transcript
    /// action rather than exposing a flow-list route. Search every loaded
    /// transcript surface, including rows that have only arrived over SSE.
    func pendingConnectorOAuthFlow(for connectorId: String) -> MarbleConnectorOAuth? {
        let entries = state.transcript
            + everyoneTimeline
            + marbleTranscripts.values.flatMap { $0 }
            + threadPages.values.flatMap(\.entries)
            + liveEntries.values.flatMap { $0 }
        var seen: Set<String> = []
        for action in entries.compactMap(\.humanAction) {
            guard seen.insert(action.id).inserted,
                  action.kind == "connectorOAuth", action.isPending,
                  let flow = action.connectorOAuthFlow else { continue }
            if flow.connectorId == connectorId || action.connectorId == connectorId {
                return flow
            }
        }
        return nil
    }

    @discardableResult
    func grantConnector(_ connector: MarbleConnector, scope: String) async -> Bool {
        guard let client else { return false }
        do {
            replaceConnector(try await client.grantConnector(id: connector.id, scope: scope))
            errorMessage = nil
            connectorsError = nil
            await refresh()
            return true
        } catch {
            connectorsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t update that connector permission. Try again."
            return false
        }
    }

    @discardableResult
    func revokeConnectorGrant(_ connector: MarbleConnector, grant: MarbleConnectorGrant) async -> Bool {
        guard let client else { return false }
        do {
            replaceConnector(try await client.revokeConnectorGrant(id: connector.id, grantId: grant.id))
            errorMessage = nil
            connectorsError = nil
            await refresh()
            return true
        } catch {
            connectorsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t update that connector permission. Try again."
            return false
        }
    }

    func startConnectorOAuth(_ connector: MarbleConnector) async -> MarbleConnectorOAuth? {
        guard let client else {
            connectorsError = "Connect to your host before signing in a connector."
            return nil
        }
        do {
            let flow = try await client.startConnectorOAuth(id: connector.id)
            connectorsError = nil
            await loadConnectors()
            await refresh()
            return flow
        } catch {
            connectorsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t start that connector sign-in. Try again."
            return nil
        }
    }

    @discardableResult
    func completeConnectorOAuth(
        connectorId: String,
        oauthId: String,
        code: String? = nil,
        state: String? = nil,
        error: String? = nil
    ) async -> Bool {
        guard let client else {
            connectorsError = "Connect to your host before finishing a connector sign-in."
            return false
        }
        do {
            replaceConnector(try await client.completeConnectorOAuth(
                id: connectorId,
                oauthId: oauthId,
                code: code,
                state: state,
                error: error
            ))
            connectorsError = nil
            resolveConnectorOAuthTranscriptActions(
                connectorId: connectorId,
                oauthId: oauthId,
                status: error == nil ? "approved" : "denied"
            )
            await loadConnectors()
            await refresh()
            return true
        } catch {
            connectorsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t finish that connector sign-in. Try again."
            return false
        }
    }

    @discardableResult
    func cancelConnectorOAuth(connectorId: String, oauthId: String) async -> Bool {
        guard let client else {
            connectorsError = "Connect to your host before cancelling a connector sign-in."
            return false
        }
        do {
            replaceConnector(try await client.cancelConnectorOAuth(id: connectorId, oauthId: oauthId))
            connectorsError = nil
            resolveConnectorOAuthTranscriptActions(
                connectorId: connectorId,
                oauthId: oauthId,
                status: "cancelled"
            )
            await loadConnectors()
            await refresh()
            return true
        } catch {
            connectorsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t cancel that connector sign-in. Try again."
            return false
        }
    }

    @discardableResult
    func decideChannelDraft(id: String, approve: Bool, conversationId: String? = nil, threadId: String? = nil) async -> Bool {
        guard let client else { return false }
        do {
            if approve {
                try await client.approveChannelDraft(id: id)
            } else {
                try await client.discardChannelDraft(id: id)
            }
            errorMessage = nil
            resolveEntityTranscriptActions(
                kind: "sendConfirmation",
                identifiers: [id],
                payloadKeys: ["draftId", "channelDraftId", "draft", "channelDraft", "requestId", "id"],
                status: approve ? "approved" : "denied",
                conversationId: conversationId,
                threadId: threadId
            )
            await refresh()
            return true
        } catch {
            presentError(error)
            return false
        }
    }

    // MARK: - Browser sign-in handoffs

    @Published private(set) var browserProfiles: [MarbleBrowserProfile] = []
    @Published private(set) var signInHandoffs: [MarbleSignInHandoff] = []
    @Published private(set) var signInHandoffsLoaded = false
    @Published private(set) var signInHandoffsLoading = false
    @Published private(set) var signInRoutesAvailable: Bool?
    @Published var signInHandoffsError: String?
    private var signInLoadGeneration = 0
    private var signInRouteProbeGeneration: UInt64?

    /// Settings advertises this surface only after lightweight probes confirm
    /// both contract routes. A missing route means a pre-contract host; other
    /// network failures leave the capability unknown until a later refresh retries.
    func probeSignInRoutes() async {
        let generation = hostGeneration.current
        guard let client, signInRoutesAvailable == nil,
              signInRouteProbeGeneration != generation else { return }
        signInRouteProbeGeneration = generation
        defer {
            if signInRouteProbeGeneration == generation { signInRouteProbeGeneration = nil }
        }
        do {
            async let profilesResponse = client.browserProfiles()
            async let handoffsResponse = client.signInHandoffs(status: "active")
            _ = try await profilesResponse
            _ = try await handoffsResponse
            guard hostGeneration.isCurrent(generation) else { return }
            signInRoutesAvailable = true
        } catch MarbleClientError.notFound {
            guard hostGeneration.isCurrent(generation) else { return }
            signInRoutesAvailable = false
        } catch {
            // Keep the capability unknown on transient network failures.
        }
    }

    func loadSignInHandoffs() async {
        guard let client else {
            browserProfiles = []
            signInHandoffs = []
            signInLoadGeneration += 1
            signInHandoffsLoading = false
            signInHandoffsLoaded = false
            signInHandoffsError = "Connect to your host to see sign-in handoffs."
            return
        }
        signInLoadGeneration += 1
        let generation = signInLoadGeneration
        signInHandoffsLoading = true
        defer {
            if generation == signInLoadGeneration { signInHandoffsLoading = false }
        }
        async let activeHandoffsResponse = client.signInHandoffs(status: "active")
        async let pendingHandoffsResponse = client.signInHandoffs(status: "pending")
        async let profilesResponse = client.browserProfiles()
        var activeHandoffs: [MarbleSignInHandoff]?
        var pendingHandoffs: [MarbleSignInHandoff]?
        var fetchedProfiles: [MarbleBrowserProfile]?
        var activeHandoffsError: Error?
        var pendingHandoffsError: Error?
        var profilesError: Error?
        do {
            activeHandoffs = try await activeHandoffsResponse
        } catch {
            activeHandoffsError = error
        }
        do {
            pendingHandoffs = try await pendingHandoffsResponse
        } catch {
            pendingHandoffsError = error
        }
        do {
            fetchedProfiles = try await profilesResponse.sorted {
                $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending
            }
        } catch {
            profilesError = error
        }
        guard generation == signInLoadGeneration else { return }
        if activeHandoffs != nil || fetchedProfiles != nil {
            signInRoutesAvailable = true
        } else if [activeHandoffsError, pendingHandoffsError, profilesError].allSatisfy({
            $0 as? MarbleClientError == .notFound
        }) {
            signInRoutesAvailable = false
        }
        if let activeHandoffs {
            var seen: Set<String> = []
            var merged = (activeHandoffs + (pendingHandoffs ?? [])).filter {
                seen.insert($0.id).inserted
            }
            for existing in signInHandoffs
            where !existing.isCurrentlyOpen && !merged.contains(where: { $0.id == existing.id }) {
                merged.append(existing)
            }
            signInHandoffs = merged.sorted { $0.createdAt > $1.createdAt }
            signInHandoffsLoaded = true
        }
        if let fetchedProfiles { browserProfiles = fetchedProfiles }
        if activeHandoffs == nil, let handoffsError = activeHandoffsError ?? pendingHandoffsError {
            signInHandoffsLoaded = false
            signInHandoffsError = MarbleErrorPresenter.message(for: handoffsError)
                ?? "Couldn’t load sign-in handoffs. Try again."
        } else if let profilesError {
            signInHandoffsError = MarbleErrorPresenter.message(for: profilesError)
                ?? "Couldn’t load browser profiles. Try again."
        } else {
            signInHandoffsError = nil
        }
    }

    @discardableResult
    func createBrowserProfile(marbleId: String, name: String) async -> MarbleBrowserProfile? {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else {
            signInHandoffsError = "Enter a browser profile name."
            return nil
        }
        do {
            let profile = try await client.createBrowserProfile(marbleId: marbleId, name: trimmed)
            if let index = browserProfiles.firstIndex(where: { $0.id == profile.id }) {
                browserProfiles[index] = profile
            } else {
                browserProfiles.append(profile)
            }
            browserProfiles.sort { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
            signInHandoffsError = nil
            return profile
        } catch {
            signInHandoffsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t create that browser profile. Try again."
            return nil
        }
    }

    @discardableResult
    func deleteBrowserProfile(_ profile: MarbleBrowserProfile) async -> Bool {
        guard let client else { return false }
        do {
            try await client.deleteBrowserProfile(id: profile.id)
            browserProfiles.removeAll { $0.id == profile.id }
            signInHandoffsError = nil
            return true
        } catch {
            signInHandoffsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t delete that browser profile. Try again."
            return false
        }
    }

    private func replaceSignInHandoff(_ handoff: MarbleSignInHandoff) {
        if let index = signInHandoffs.firstIndex(where: { $0.id == handoff.id }) {
            signInHandoffs[index] = handoff
        } else {
            signInHandoffs.insert(handoff, at: 0)
        }
    }

    func signInHandoff(id: String) -> MarbleSignInHandoff? {
        signInHandoffs.first { $0.id == id }
    }

    @discardableResult
    func createSignInHandoff(marbleId: String, profileId: String, origin: String) async -> MarbleSignInHandoff? {
        guard let client else {
            signInHandoffsError = "Connect to your host before starting a sign-in."
            return nil
        }
        do {
            let handoff = try await client.createSignInHandoff(marbleId: marbleId, profileId: profileId, origin: origin)
            replaceSignInHandoff(handoff)
            signInHandoffsError = nil
            await refresh()
            return handoff
        } catch {
            signInHandoffsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t start that sign-in. Try again."
            return nil
        }
    }

    @discardableResult
    func completeSignInHandoff(id: String) async -> Bool {
        guard let client else {
            signInHandoffsError = "Connect to your host before completing a sign-in."
            return false
        }
        do {
            replaceSignInHandoff(try await client.completeSignInHandoff(id: id))
            signInHandoffsError = nil
            resolveSignInHandoffTranscriptAction(id: id, status: "approved")
            await loadSignInHandoffs()
            await refresh()
            return true
        } catch {
            signInHandoffsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t complete that sign-in. Try again."
            return false
        }
    }

    @discardableResult
    func cancelSignInHandoff(id: String) async -> Bool {
        guard let client else {
            signInHandoffsError = "Connect to your host before cancelling a sign-in."
            return false
        }
        do {
            replaceSignInHandoff(try await client.cancelSignInHandoff(id: id))
            signInHandoffsError = nil
            resolveSignInHandoffTranscriptAction(id: id, status: "cancelled")
            await loadSignInHandoffs()
            await refresh()
            return true
        } catch {
            signInHandoffsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t cancel that sign-in. Try again."
            return false
        }
    }

    // MARK: - Task board

    @Published private(set) var boardTasks: [MarbleTask] = []
    @Published private(set) var boardWorkers: [MarbleWorker] = []
    @Published private(set) var boardLoading = false
    @Published private(set) var boardTaskRoutesAvailable = true
    @Published var boardError: String?
    private var boardEventsReloadTask: Task<Void, Never>?
    private var signInEventsReloadTask: Task<Void, Never>?
    private var boardLoadGeneration = 0

    private func scheduleTaskBoardReload() {
        boardEventsReloadTask?.cancel()
        boardEventsReloadTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(250))
            guard !Task.isCancelled, let self else { return }
            await self.loadTaskBoard()
        }
    }

    private func scheduleSignInHandoffsReload() {
        signInEventsReloadTask?.cancel()
        signInEventsReloadTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(180))
            guard !Task.isCancelled, let self else { return }
            await self.loadSignInHandoffs()
        }
    }

    func loadTaskBoard() async {
        guard let client else {
            boardLoadGeneration += 1
            boardTasks = []
            boardWorkers = []
            boardLoading = false
            boardError = "Connect to your host to see tasks."
            return
        }
        boardLoadGeneration += 1
        let generation = boardLoadGeneration
        boardLoading = true
        defer {
            if generation == boardLoadGeneration { boardLoading = false }
        }
        async let tasksResponse = client.tasks()
        async let workersResponse = client.workers()
        var fetchedTasks: [MarbleTask]?
        var fetchedWorkers: [MarbleWorker]?
        var tasksError: Error?
        var workersError: Error?
        do {
            fetchedTasks = try await tasksResponse.sorted { $0.sortDate > $1.sortDate }
        } catch {
            tasksError = error
        }
        do {
            fetchedWorkers = try await workersResponse.sorted { $0.updatedAt > $1.updatedAt }
        } catch {
            workersError = error
        }
        guard generation == boardLoadGeneration else { return }
        let tasksUnsupported = tasksError as? MarbleClientError == .notFound
        let workersUnsupported = workersError as? MarbleClientError == .notFound
        if let fetchedTasks {
            boardTasks = fetchedTasks
            boardTaskRoutesAvailable = true
        } else if tasksUnsupported {
            boardTasks = state.tasks.sorted { $0.sortDate > $1.sortDate }
            boardTaskRoutesAvailable = false
        }
        if let fetchedWorkers {
            boardWorkers = fetchedWorkers
        } else if workersUnsupported {
            boardWorkers = []
        }
        if let tasksError, !tasksUnsupported {
            boardError = MarbleErrorPresenter.message(for: tasksError)
                ?? "Couldn’t load tasks. Try again."
        } else if let workersError, !workersUnsupported {
            boardError = MarbleErrorPresenter.message(for: workersError)
                ?? "Couldn’t load workers. Try again."
        } else {
            boardError = nil
        }
    }

    private func replaceBoardTask(_ task: MarbleTask) {
        if let index = boardTasks.firstIndex(where: { $0.id == task.id }) {
            boardTasks[index] = task
        } else {
            boardTasks.insert(task, at: 0)
        }
        boardTasks.sort { $0.sortDate > $1.sortDate }
    }

    private func replaceBoardWorker(_ worker: MarbleWorker) {
        if let index = boardWorkers.firstIndex(where: { $0.id == worker.id }) {
            boardWorkers[index] = worker
        } else {
            boardWorkers.insert(worker, at: 0)
        }
        boardWorkers.sort { $0.updatedAt > $1.updatedAt }
    }

    @discardableResult
    func createBoardTask(marbleId: String, conversationId: String, title: String, prompt: String, kind: String? = nil) async -> MarbleTask? {
        guard let client else {
            boardError = "Connect to your host before creating a task."
            return nil
        }
        guard boardTaskRoutesAvailable else {
            boardError = "This host cannot create board tasks yet."
            return nil
        }
        do {
            let task = try await client.createTask(
                marbleId: marbleId,
                conversationId: conversationId,
                title: title,
                prompt: prompt,
                kind: kind
            )
            replaceBoardTask(task)
            boardError = nil
            await refresh()
            return task
        } catch {
            boardError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t create that task. Try again."
            return nil
        }
    }

    @discardableResult
    func cancelBoardTask(_ task: MarbleTask) async -> Bool {
        guard let client else { return false }
        do {
            if let updated = try await client.cancelBoardTask(id: task.id) {
                replaceBoardTask(updated)
            }
            boardError = nil
            await refresh()
            return true
        } catch {
            boardError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t cancel that task. Try again."
            return false
        }
    }

    @discardableResult
    func retryBoardTask(_ task: MarbleTask) async -> Bool {
        guard let client else { return false }
        do {
            replaceBoardTask(try await client.retryBoardTask(id: task.id))
            boardError = nil
            await refresh()
            return true
        } catch {
            boardError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t retry that task. Try again."
            return false
        }
    }

    @discardableResult
    func steerBoardTask(_ task: MarbleTask, message: String) async -> Bool {
        let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else { return false }
        do {
            replaceBoardTask(try await client.steerBoardTask(id: task.id, message: trimmed))
            boardError = nil
            await refresh()
            return true
        } catch {
            boardError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t send that instruction. Try again."
            return false
        }
    }

    @discardableResult
    func steerBoardWorker(_ worker: MarbleWorker, message: String) async -> Bool {
        let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else { return false }
        do {
            replaceBoardWorker(try await client.steerWorker(id: worker.id, message: trimmed))
            boardError = nil
            await refresh()
            return true
        } catch {
            boardError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t send that instruction. Try again."
            return false
        }
    }

    @discardableResult
    func stopBoardWorker(_ worker: MarbleWorker) async -> Bool {
        guard let client else { return false }
        do {
            replaceBoardWorker(try await client.stopWorker(id: worker.id))
            boardError = nil
            await refresh()
            return true
        } catch {
            boardError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t stop that worker. Try again."
            return false
        }
    }

    // MARK: - Team boards, councils, and learning

    @Published private(set) var teamBoards: [String: MarbleTeamBoard] = [:]
    @Published private(set) var teamBoardLoading: Set<String> = []
    @Published private(set) var teamBoardErrors: [String: String] = [:]
    private var teamBoardLoadGenerations: [String: UInt64] = [:]

    func teamBoard(for taskId: String) -> MarbleTeamBoard? { teamBoards[taskId] }
    func teamBoardError(for taskId: String) -> String? { teamBoardErrors[taskId] }
    func teamBoardIsLoading(_ taskId: String) -> Bool { teamBoardLoading.contains(taskId) }

    func loadTeamBoard(taskId: String) async {
        guard !taskId.isEmpty else { return }
        guard let client else {
            teamBoardErrors[taskId] = "Connect to your host to see the team board."
            return
        }
        let generation = (teamBoardLoadGenerations[taskId] ?? 0) &+ 1
        teamBoardLoadGenerations[taskId] = generation
        teamBoardLoading.insert(taskId)
        defer {
            if teamBoardLoadGenerations[taskId] == generation {
                teamBoardLoading.remove(taskId)
            }
        }
        do {
            let board = try await client.teamBoard(taskId: taskId)
            guard teamBoardLoadGenerations[taskId] == generation else { return }
            teamBoards[taskId] = board
            teamBoardErrors.removeValue(forKey: taskId)
        } catch {
            guard teamBoardLoadGenerations[taskId] == generation else { return }
            teamBoardErrors[taskId] = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t load the team board. Try again."
        }
    }

    @discardableResult
    func createTeamBoardItem(taskId: String, ownerMarbleId: String, title: String) async -> Bool {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !taskId.isEmpty, !ownerMarbleId.isEmpty, !trimmed.isEmpty else { return false }
        do {
            teamBoards[taskId] = try await client.createTeamBoardItem(
                taskId: taskId,
                ownerMarbleId: ownerMarbleId,
                title: trimmed
            )
            teamBoardErrors.removeValue(forKey: taskId)
            return true
        } catch {
            teamBoardErrors[taskId] = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t add that board item. Try again."
            return false
        }
    }

    @discardableResult
    func updateTeamBoardItem(
        taskId: String,
        itemId: String,
        status: String? = nil,
        handoffNote: MarbleTeamHandoffNote? = nil
    ) async -> Bool {
        guard let client, !taskId.isEmpty, !itemId.isEmpty else { return false }
        do {
            teamBoards[taskId] = try await client.updateTeamBoardItem(
                taskId: taskId,
                itemId: itemId,
                status: status,
                handoffNote: handoffNote
            )
            teamBoardErrors.removeValue(forKey: taskId)
            return true
        } catch {
            teamBoardErrors[taskId] = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t update that board item. Try again."
            return false
        }
    }

    @Published private(set) var councils: [MarbleCouncil] = []
    @Published private(set) var councilsLoading = false
    @Published private(set) var councilsLoaded = false
    @Published var councilsError: String?
    private var councilLoadGeneration: UInt64 = 0
    private var councilEventsReloadTask: Task<Void, Never>?

    func loadCouncils() async {
        guard let client else {
            councilLoadGeneration &+= 1
            councils = []
            councilsLoading = false
            councilsLoaded = false
            councilsError = nil
            return
        }
        councilLoadGeneration &+= 1
        let generation = councilLoadGeneration
        councilsLoading = true
        defer {
            if generation == councilLoadGeneration { councilsLoading = false }
        }
        do {
            let fetched = try await client.councils()
            guard generation == councilLoadGeneration else { return }
            councils = fetched.sorted {
                ($0.createdAt, $0.updatedAt, $0.id) < ($1.createdAt, $1.updatedAt, $1.id)
            }
            councilsLoaded = true
            councilsError = nil
        } catch MarbleClientError.notFound {
            guard generation == councilLoadGeneration else { return }
            councils = []
            councilsLoaded = true
            councilsError = nil
        } catch {
            guard generation == councilLoadGeneration else { return }
            councilsLoaded = true
            councilsError = MarbleErrorPresenter.message(for: error)
        }
    }

    func council(id: String) -> MarbleCouncil? {
        councils.first { $0.id == id }
    }

    private func replaceCouncil(_ council: MarbleCouncil) {
        if let index = councils.firstIndex(where: { $0.id == council.id }) {
            councils[index] = council
        } else {
            councils.append(council)
        }
        councils.sort {
            ($0.createdAt, $0.updatedAt, $0.id) < ($1.createdAt, $1.updatedAt, $1.id)
        }
    }

    func councils(surfaceConversation conversationId: String?, surfaceThread threadId: String?) -> [MarbleCouncil] {
        councils.filter { council in
            MarbleCouncilSurface.matches(
                council,
                conversationId: conversationId,
                threadId: threadId,
                tasks: boardTasks + state.tasks,
                taskThreads: state.taskThreads ?? [:]
            )
        }
    }

    @discardableResult
    func cancelCouncil(_ council: MarbleCouncil) async -> Bool {
        guard let client else { return false }
        do {
            replaceCouncil(try await client.cancelCouncil(id: council.id))
            councilsError = nil
            return true
        } catch {
            councilsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t cancel that council. Try again."
            return false
        }
    }

    @discardableResult
    func overruleCouncil(_ council: MarbleCouncil, decision: String) async -> Bool {
        let trimmed = decision.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else { return false }
        do {
            replaceCouncil(try await client.overruleCouncil(id: council.id, decision: trimmed))
            councilsError = nil
            return true
        } catch {
            councilsError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t record that decision. Try again."
            return false
        }
    }

    private func scheduleCouncilsReload() {
        councilEventsReloadTask?.cancel()
        councilEventsReloadTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(180))
            guard !Task.isCancelled, let self else { return }
            await self.loadCouncils()
        }
    }

    @Published private(set) var learnedRules: [MarbleLearnedRule] = []
    @Published private(set) var learningDigest: MarbleLearningDigest?
    @Published private(set) var learningOutcomes: [MarbleTaskOutcome] = []
    @Published private(set) var learningLoading = false
    @Published private(set) var learningLoaded = false
    @Published var learningError: String?
    private var learningLoadGeneration: UInt64 = 0

    func loadLearning() async {
        guard let client else {
            learningLoadGeneration &+= 1
            learnedRules = []
            learningDigest = nil
            learningOutcomes = []
            learningLoading = false
            learningLoaded = false
            learningError = "Connect to your host to see learning."
            return
        }
        learningLoadGeneration &+= 1
        let generation = learningLoadGeneration
        learningLoading = true
        defer {
            if generation == learningLoadGeneration { learningLoading = false }
        }
        var rules: [MarbleLearnedRule]?
        var digest: MarbleLearningDigest?
        var outcomes: [MarbleTaskOutcome]?
        var errors: [Error] = []
        do { rules = try await client.learnedRules() } catch { errors.append(error) }
        do { digest = try await client.learningDigest() } catch { errors.append(error) }
        do { outcomes = try await client.taskOutcomes() } catch { errors.append(error) }
        guard generation == learningLoadGeneration else { return }
        if let rules {
            learnedRules = Self.sortedLearnedRules(rules)
        }
        if let digest { learningDigest = digest }
        if let outcomes {
            learningOutcomes = outcomes.sorted { ($0.createdAt, $0.id) > ($1.createdAt, $1.id) }
        }
        learningLoaded = true
        if rules == nil && digest == nil && outcomes == nil,
           errors.allSatisfy({ ($0 as? MarbleClientError) == .notFound }) {
            learnedRules = []
            learningDigest = nil
            learningOutcomes = []
            learningError = nil
        } else if let first = errors.first(where: { ($0 as? MarbleClientError) != .notFound }) {
            learningError = MarbleErrorPresenter.message(for: first)
                ?? "Some learning information couldn’t be loaded."
        } else {
            learningError = nil
        }
    }

    private static func learnedRuleRank(_ status: String) -> Int {
        switch status {
        case "active": return 0
        case "proposed": return 1
        default: return 2
        }
    }

    private static func sortedLearnedRules(_ rules: [MarbleLearnedRule]) -> [MarbleLearnedRule] {
        rules.sorted { lhs, rhs in
            let leftRank = learnedRuleRank(lhs.status)
            let rightRank = learnedRuleRank(rhs.status)
            if leftRank != rightRank { return leftRank < rightRank }
            if lhs.kind != rhs.kind { return lhs.kind < rhs.kind }
            if lhs.text != rhs.text { return lhs.text < rhs.text }
            return lhs.id < rhs.id
        }
    }

    private func replaceLearnedRule(_ rule: MarbleLearnedRule) {
        if let index = learnedRules.firstIndex(where: { $0.id == rule.id }) {
            learnedRules[index] = rule
        } else {
            learnedRules.append(rule)
        }
        learnedRules = Self.sortedLearnedRules(learnedRules)
        if var digest = learningDigest,
           let proposed = digest.proposedRules.firstIndex(where: { $0.id == rule.id }) {
            if rule.status == "proposed" {
                digest.proposedRules[proposed] = rule
            } else {
                digest.proposedRules.remove(at: proposed)
            }
            learningDigest = digest
        }
    }

    @discardableResult
    func setLearnedRuleStatus(id: String, status: String) async -> Bool {
        guard let client, !id.isEmpty, !status.isEmpty else { return false }
        do {
            replaceLearnedRule(try await client.setLearnedRuleStatus(id: id, status: status))
            learningError = nil
            return true
        } catch {
            learningError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t update that learned rule. Try again."
            return false
        }
    }

    @discardableResult
    func undoLearnedRule(id: String) async -> Bool {
        guard let client, !id.isEmpty else { return false }
        do {
            replaceLearnedRule(try await client.undoLearnedRule(id: id))
            learningError = nil
            return true
        } catch {
            learningError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t undo that learned rule. Try again."
            return false
        }
    }

    @discardableResult
    func runLearningDream() async -> String? {
        guard let client else {
            learningError = "Connect to your host before running consolidation."
            return nil
        }
        do {
            let taskId = try await client.runLearningDream()
            learningError = nil
            if let taskId, !taskId.isEmpty {
                scheduleTaskBoardReload()
            }
            return taskId
        } catch {
            learningError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t start learning consolidation. Try again."
            return nil
        }
    }

    func commands() async -> [MarbleCommand] {
        guard let client else { return [] }
        return (try? await client.commands()) ?? []
    }

    func refreshHumanInput() async {
        guard let client else { humanInputRequests = []; return }
        let open = (try? await client.humanInputRequests()) ?? []
        if humanInputRequests != open {
            humanInputRequests = open
        }
        scanNeedsYouNotifications()
    }

    /// Answer the open request; returns a problem to show, or nil once sent.
    func answerHumanInput(
        _ request: MarbleHumanInputRequest, secret: String?, answers: [[String]]? = nil
    ) async -> String? {
        guard let client else { return "Marble isn't connected to your host." }
        let resolutionStatus = secret == nil && answers == nil ? "declined" : "answered"
        do {
            try await client.answerHumanInput(ticket: request.ticket, secret: secret, answers: answers)
            humanInputRequests.removeAll { $0.ticket == request.ticket }
            let resolvedTranscriptAction = resolveHumanInputTranscriptActions(
                request: request,
                status: resolutionStatus
            )
            if !resolvedTranscriptAction {
                insertHumanInputReceipt(request: request, status: resolutionStatus)
            }
            // The host publishes `human_input_closed` immediately after taking
            // the answer; waiting on a second foreground GET here can hold the
            // question card and composer hostage for the full network timeout.
            scheduleEventRefresh()
            return nil
        } catch {
            if (error as? MarbleHumanInputError)?.reason == "unknown_request" {
                humanInputRequests.removeAll { $0.ticket == request.ticket }
                let resolvedTranscriptAction = resolveHumanInputTranscriptActions(request: request, status: resolutionStatus)
                if !resolvedTranscriptAction {
                    insertHumanInputReceipt(request: request, status: resolutionStatus)
                }
                scheduleEventRefresh()
                return nil
            }
            return error.localizedDescription
        }
    }

    private func insertHumanInputReceipt(request: MarbleHumanInputRequest, status: String) {
        let question = request.questions?.first
        let kind = request.isQuestion ? "question" : "secret"
        let header = question?.header ?? ""
        let questionText = question?.question ?? ""
        let title = request.isQuestion && !header.isEmpty ? header : (request.isQuestion ? "Question" : "Secret request")
        let body: String
        if request.isQuestion {
            body = question?.isSecret == true ? "" : (questionText.isEmpty ? request.purpose : questionText)
        } else {
            body = request.purpose
        }
        insertLegacyHumanActionReceipt(
            id: request.ticket,
            kind: kind,
            status: status,
            title: title,
            body: body,
            conversationId: request.conversationId ?? request.engineConversationId,
            threadId: request.threadId,
            speaker: request.agentId ?? "",
            speakerName: request.agentName ?? ""
        )
    }

    @discardableResult
    private func resolveHumanInputTranscriptActions(request: MarbleHumanInputRequest, status: String) -> Bool {
        let keys = ["ticket", "humanInputRequestId", "humanInputId", "humanInput", "requestId", "request", "id"]
        var matched = false
        resolveTranscriptHumanActions(status: status) { action in
            guard ["question", "secret"].contains(action.kind) else { return false }
            let exact = action.id == request.ticket || keys.contains { action.payload?.string([$0]) == request.ticket }
            if exact { matched = true }
            return exact
        }
        guard !matched else { return true }
        let kind = request.isQuestion ? "question" : "secret"
        guard let fallback = fallbackTranscriptAction(
            kinds: [kind],
            conversationId: request.conversationId ?? request.engineConversationId,
            threadId: request.threadId,
            payloadIdentifierKeys: keys
        ) else { return false }
        return resolveTranscriptHumanActions(status: status) { $0.id == fallback.id }
    }

    private func insertApprovalReceipt(approval: MarbleApproval, status: String) {
        let isSend = approval.tool == "glass.channel.send" || approval.tool.hasSuffix(".channel.send")
        let kind: String
        if approval.signIn != nil {
            kind = "signInHandoff"
        } else if isSend {
            kind = "sendConfirmation"
        } else if approval.category == .desktopControl {
            kind = "desktopControl"
        } else {
            kind = "approval"
        }
        let title: String
        switch kind {
        case "signInHandoff": title = "Sign in"
        case "sendConfirmation": title = "Send confirmation"
        case "desktopControl": title = "Desktop control"
        default: title = "Approval"
        }
        var payload = ["approvalId": approval.id]
        if !approval.requestId.isEmpty { payload["requestId"] = approval.requestId }
        if !approval.callId.isEmpty { payload["callId"] = approval.callId }
        let receiptSourceId = [approval.requestId, approval.id, approval.callId].first { !$0.isEmpty } ?? approval.id
        insertLegacyHumanActionReceipt(
            id: receiptSourceId,
            kind: kind,
            status: status,
            title: title,
            body: approval.detail ?? approval.reason ?? "",
            conversationId: approval.conversationId ?? approval.engineConversationId,
            threadId: approval.threadId,
            turnId: approval.taskId,
            taskId: approval.taskId,
            payload: payload,
            speaker: approval.agentId ?? "",
            speakerName: approval.agentName ?? ""
        )
    }

    @discardableResult
    private func resolveApprovalTranscriptActions(approval: MarbleApproval, status: String) -> Bool {
        let keys = ["requestId", "approvalId", "approval", "request", "callId", "toolCallId", "toolCall", "id"]
        let payloadIdentifierKeys = keys + [
            "handoffId", "signInHandoffId", "handoff", "signInHandoff", "handoff_id",
            "draftId", "channelDraftId", "draft", "channelDraft", "draft_id",
        ]
        var identifiers = [approval.requestId, approval.callId]
        for key in payloadIdentifierKeys {
            if let value = approval.arguments.string([key]), !identifiers.contains(value) {
                identifiers.append(value)
            }
        }
        identifiers = identifiers.filter { !$0.isEmpty }
        guard !identifiers.isEmpty else { return false }
        var matched = false
        resolveTranscriptHumanActions(status: status) { action in
            guard ["approval", "sendConfirmation", "signInHandoff"].contains(action.kind) else { return false }
            let exact = identifiers.contains(action.id) || payloadIdentifierKeys.contains { key in
                guard let value = action.payload?.string([key]) else { return false }
                return identifiers.contains(value)
            }
            if exact { matched = true }
            return exact
        }
        guard !matched else { return true }
        let isSend = approval.tool == "glass.channel.send" || approval.tool.hasSuffix(".channel.send")
        let kinds: [String]
        if approval.signIn != nil {
            kinds = ["signInHandoff", "approval"]
        } else if isSend {
            kinds = ["sendConfirmation", "approval"]
        } else {
            kinds = ["approval"]
        }
        guard let fallback = fallbackTranscriptAction(
            kinds: kinds,
            conversationId: approval.conversationId ?? approval.engineConversationId,
            threadId: approval.threadId,
            payloadIdentifierKeys: payloadIdentifierKeys
        ) else { return false }
        return resolveTranscriptHumanActions(status: status) { $0.id == fallback.id }
    }

    @discardableResult
    private func resolveEntityTranscriptActions(
        kind: String,
        identifiers: [String],
        payloadKeys: [String],
        status: String,
        conversationId: String? = nil,
        threadId: String? = nil,
        allowScopedFallback: Bool = true
    ) -> Bool {
        let identifiers = identifiers.filter { !$0.isEmpty }
        guard !identifiers.isEmpty else { return false }
        var matched = false
        resolveTranscriptHumanActions(status: status) { action in
            guard action.kind == kind else { return false }
            let exact = identifiers.contains(action.id) || payloadKeys.contains { key in
                guard let value = action.payload?.string([key]) else { return false }
                return identifiers.contains(value)
            }
            if exact { matched = true }
            return exact
        }
        guard !matched, allowScopedFallback else { return matched }
        guard let fallback = fallbackTranscriptAction(
            kinds: [kind],
            conversationId: conversationId,
            threadId: threadId,
            payloadIdentifierKeys: payloadKeys
        ) else { return false }
        return resolveTranscriptHumanActions(status: status) { $0.id == fallback.id }
    }

    /// OAuth payloads can name either the flow or only its connector. A flow
    /// match is exact; a connector-only legacy payload is broader because it
    /// has no narrower identity to compare. Never let the connector id erase
    /// another pending flow that does carry its own oauth id.
    private func resolveConnectorOAuthTranscriptActions(connectorId: String, oauthId: String, status: String) {
        resolveTranscriptHumanActions(status: status) { action in
            guard action.kind == "connectorOAuth" else { return false }
            if action.id == oauthId { return true }
            let actionOAuthId = action.connectorOAuthId ?? action.connectorOAuthFlow?.oauthId
            if let actionOAuthId, !actionOAuthId.isEmpty {
                return actionOAuthId == oauthId
            }
            let actionConnectorId = action.connectorId ?? action.connectorOAuthFlow?.connectorId
            return actionConnectorId == connectorId
        }
    }

    private func resolveSignInHandoffTranscriptAction(id: String, status: String) {
        let handoff = signInHandoff(id: id)
        resolveEntityTranscriptActions(
            kind: "signInHandoff",
            identifiers: [id],
            payloadKeys: ["handoffId", "signInHandoffId", "handoff", "signInHandoff", "requestId", "id"],
            status: status,
            conversationId: handoff?.conversationId,
            threadId: nil
        )
    }

    @discardableResult
    private func resolveMemoryConsentTranscriptAction(consent: MarbleMemoryConsent?, id: String, status: String) -> Bool {
        resolveEntityTranscriptActions(
            kind: "memoryConsent",
            identifiers: [id],
            payloadKeys: ["consentId", "memoryConsentId", "memoryConsent", "requestId", "request", "id"],
            status: status,
            conversationId: consent?.conversationId,
            threadId: consent?.threadId
        )
    }

    @discardableResult
    private func resolveMemoryPruningTranscriptAction(proposal: MarblePruningProposal?, id: String, status: String) -> Bool {
        resolveEntityTranscriptActions(
            kind: "memoryConsent",
            identifiers: [id],
            payloadKeys: ["pruningId", "memoryConsentId", "memoryConsent", "requestId", "request", "id"],
            status: status,
            conversationId: proposal?.conversationId,
            threadId: proposal?.threadId
        )
    }

    private func fallbackTranscriptAction(
        kinds: [String],
        conversationId: String?,
        threadId: String?,
        payloadIdentifierKeys: [String],
        allowPayloadIdentifiers: Bool = false
    ) -> MarbleHumanAction? {
        guard conversationId?.isEmpty == false || threadId?.isEmpty == false else { return nil }
        let entries = state.transcript + everyoneTimeline
            + marbleTranscripts.values.flatMap { $0 }
            + threadPages.values.flatMap(\.entries)
            + liveEntries.values.flatMap { $0 }
        let conversationsByTask = Dictionary(
            state.tasks.map { ($0.id, $0.conversationId) },
            uniquingKeysWith: { first, _ in first }
        )
        for entry in entries {
            guard let action = entry.humanAction,
                  action.isPending,
                  kinds.contains(action.kind) else { continue }
            let hasIdentifier = payloadIdentifierKeys.contains {
                action.payload?.string([$0])?.isEmpty == false
            }
            guard allowPayloadIdentifiers || !hasIdentifier else { continue }
            let taskIds = [action.turnId, action.taskId, entry.taskId.isEmpty ? nil : entry.taskId]
            let entryConversation = !entry.conversationId.isEmpty ? entry.conversationId : taskIds
                .compactMap { $0.flatMap { conversationsByTask[$0] } }
                .first { !$0.isEmpty } ?? ""
            guard !entryConversation.isEmpty || entry.threadId?.isEmpty == false else { continue }
            if MarbleChatActionMatching.matches(
                itemConversation: entryConversation,
                itemThread: entry.threadId,
                surfaceConversation: conversationId,
                surfaceThread: threadId
            ) {
                return action
            }
        }
        return nil
    }

    @discardableResult
    private func resolveTranscriptHumanActions(
        status: String,
        matching predicate: (MarbleHumanAction) -> Bool
    ) -> Bool {
        var matched = false
        let resolvedAt = UInt64(Date().timeIntervalSince1970 * 1_000)
        func update(_ entries: [MarbleEntry]) -> [MarbleEntry] {
            var rows = entries
            for index in rows.indices {
                guard let existing = rows[index].humanAction, predicate(existing) else { continue }
                matched = true
                guard existing.isPending else { continue }
                var action = existing
                action.status = status
                if action.resolvedAt == 0 { action.resolvedAt = resolvedAt }
                rows[index].humanAction = action
            }
            return rows
        }
        let stateRows = update(state.transcript)
        if stateRows != state.transcript { state.transcript = stateRows }
        let everyoneRows = update(everyoneTimeline)
        if everyoneRows != everyoneTimeline { everyoneTimeline = everyoneRows }
        for conversationId in marbleTranscripts.keys {
            guard let rows = marbleTranscripts[conversationId] else { continue }
            let updated = update(rows)
            if updated != rows { marbleTranscripts[conversationId] = updated }
        }
        for threadId in threadPages.keys {
            guard var page = threadPages[threadId] else { continue }
            let updated = update(page.entries)
            if updated != page.entries {
                page.entries = updated
                threadPages[threadId] = page
            }
        }
        for conversationId in liveEntries.keys {
            guard let rows = liveEntries[conversationId] else { continue }
            let updated = update(rows)
            if updated != rows { liveEntries[conversationId] = updated }
        }
        return matched
    }

    /// Older hosts close backing approval/question objects without persisting a
    /// contract human-action row. Keep a local, non-secret receipt in the same
    /// surface so the finished step does not vanish; contract hosts never take
    /// this path because their durable row was resolved instead.
    private func insertLegacyHumanActionReceipt(
        id: String,
        kind: String,
        status: String,
        title: String,
        body: String = "",
        conversationId: String?,
        threadId: String?,
        turnId: String? = nil,
        taskId: String? = nil,
        payload: [String: String] = [:],
        speaker: String = "",
        speakerName: String = ""
    ) {
        guard !id.isEmpty, let requestedConversationId = conversationId, !requestedConversationId.isEmpty else { return }
        var conversationId = requestedConversationId
        let rawThreadId = threadId ?? ""
        let explicitThreadId = rawThreadId.isEmpty ? nil : rawThreadId
        let effectiveThreadId = explicitThreadId ?? MarbleState.scopedThreadId(in: requestedConversationId)
        if let effectiveThreadId {
            let parentConversationId = threadPages[effectiveThreadId]?.thread.conversationId
                ?? state.threads?.first(where: { $0.id == effectiveThreadId })?.conversationId
            if let parentConversationId, !parentConversationId.isEmpty {
                conversationId = parentConversationId
            } else if effectiveThreadId.hasPrefix("group-thread-") {
                conversationId = marbleGroupConversationId
            } else if requestedConversationId.hasPrefix("everyone-session-") {
                conversationId = everyoneConversationId
            }
        } else if requestedConversationId == everyoneConversationId
            || requestedConversationId.hasPrefix("everyone-session-") {
            conversationId = everyoneConversationId
        }
        let receiptId = MarbleHumanActionReceipts.receiptId(kind: kind, id: id)
        var receiptPayload = payload
        if receiptPayload["requestId"] == nil { receiptPayload["requestId"] = id }
        let existingRows = historyEntries(conversationId) + (liveEntries[conversationId] ?? [])
        guard !existingRows.contains(where: { $0.serverID == receiptId || $0.humanAction?.id == receiptId }) else { return }
        let now = UInt64(Date().timeIntervalSince1970 * 1_000)
        let owningTurnId = receiptTurnId(
            conversationId: conversationId,
            threadId: effectiveThreadId,
            explicitTaskId: turnId
        )
        var entry = MarbleEntry(
            conversationId: conversationId,
            kind: "human_action",
            text: body,
            taskId: owningTurnId,
            at: now,
            speaker: speaker,
            speakerName: speakerName
        )
        entry.serverID = receiptId
        entry.threadId = effectiveThreadId
        let explicitTaskId = taskId ?? ""
        entry.humanAction = MarbleHumanAction(
            id: receiptId,
            kind: kind,
            status: status,
            title: title,
            body: body,
            createdAt: now,
            resolvedAt: now,
            turnId: owningTurnId.isEmpty ? nil : owningTurnId,
            taskId: explicitTaskId.isEmpty ? (owningTurnId.isEmpty ? nil : owningTurnId) : explicitTaskId,
            payload: .object(receiptPayload.mapValues { .string($0) })
        )
        presentEntry(entry)
    }

    private func receiptTurnId(conversationId: String, threadId: String?, explicitTaskId: String?) -> String {
        if let explicitTaskId, !explicitTaskId.isEmpty { return explicitTaskId }
        if let threadId, !threadId.isEmpty {
            let threadTasks = state.tasks.filter {
                state.taskThreads?[$0.id] == threadId
                    || $0.conversationId.hasPrefix("everyone-session-\(threadId)__")
                    || $0.conversationId.hasPrefix("ticket-session-\(threadId)__")
            }
            if let active = threadTasks.filter(\.isActive).max(by: { $0.sortDate < $1.sortDate }) {
                return active.id
            }
            if let latest = threadTasks.max(by: { $0.sortDate < $1.sortDate }) {
                return latest.id
            }
        }
        let conversationTasks = state.tasks.filter { $0.conversationId == conversationId }
        if let active = conversationTasks.filter(\.isActive).max(by: { $0.sortDate < $1.sortDate }) {
            return active.id
        }
        if let latest = conversationTasks.max(by: { $0.sortDate < $1.sortDate }) {
            return latest.id
        }
        let rows = historyEntries(conversationId) + (liveEntries[conversationId] ?? [])
        let scoped = rows.filter { entry in
            guard !entry.taskId.isEmpty else { return false }
            if let threadId, !threadId.isEmpty { return entry.threadId == threadId }
            return entry.threadId == nil
        }
        let candidates = scoped.isEmpty ? rows.filter { !$0.taskId.isEmpty } : scoped
        return candidates.max(by: { $0.at < $1.at })?.taskId ?? ""
    }

    func runCommand(_ name: String, conversationId: String) async -> String {
        guard let client else { return "Marble isn't connected to your host." }
        do {
            return try await client.runCommand(name: name, conversationId: conversationId)
        } catch {
            return error.localizedDescription
        }
    }
    func loadProviderStatus() async {
        guard let client else { return }
        providerStatus = try? await client.authStatus()
    }

    func conversationStats(_ id: String) async -> MarbleConversationStats? {
        guard let client else { return nil }
        do {
            return try await client.conversationStats(id: id)
        } catch {
            presentError(error)
            return nil
        }
    }

    /// Returns the new chat's id.
    func fork(conversationId id: String, from entryId: String?) async -> String? {
        guard let client else { return nil }
        do {
            let created = try await client.forkConversation(id: id, entryId: entryId)
            await refresh()
            return created.id
        } catch {
            presentError(error)
            return nil
        }
    }

    func rewind(conversationId id: String, to entryId: String) async {
        guard let client else { return }
        do {
            try await client.rewindConversation(id: id, entryId: entryId)
        } catch {
            presentError(error)
        }
        await refresh()
    }

    func setModel(_ model: String?) async {
        guard let client else { return }
        var saveError: String?
        do {
            try await client.setModel(model ?? "")
            modelError = nil
        } catch {
            saveError = MarbleErrorPresenter.message(for: error)
                ?? "Couldn’t save that model. Try again."
            modelError = saveError
        }
        await refresh()
        await loadModels()
        if let saveError { modelError = saveError }
    }

    /// Download an export document to a temp file for sharing.
    func exportFile(conversationId: String? = nil) async -> URL? {
        guard let client else { return nil }
        do {
            let data = try await client.export(conversationId: conversationId)
            let name = conversationId == nil
                ? "marble-export.json"
                : "marble-conversation-\(conversationId!.suffix(8)).json"
            let url = FileManager.default.temporaryDirectory.appendingPathComponent(name)
            try data.write(to: url, options: .atomic)
            return url
        } catch {
            presentError(error)
            return nil
        }
    }

    func setRoutineQuiet(_ quiet: MarbleQuietHours) async {
        guard let client else { return }
        do {
            try await client.setRoutineQuiet(quiet)
        } catch {
            presentError(error)
        }
        await refresh()
    }

    func login(token: String) async {
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, let baseURL = endpoint?.baseURL else { return }
        do {
            try await client.login(token: trimmed)
            apply(MarbleEndpoint(baseURL: baseURL, token: trimmed))
        } catch {
            presentError(error)
        }
    }

    // MARK: - Remembering

    /// Returns nil after a successful save, or the message the memory form
    /// should keep beside its draft after a rejection or failed request.
    @discardableResult
    func remember(
        _ text: String,
        owner: String = "",
        kind: String? = nil,
        metadata: MarbleJSON? = nil
    ) async -> String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "Enter a memory first." }
        guard let client else { return "Connect to a host before saving memories." }
        if let existing = MarbleMemoryCapabilities.conflictingKind(for: trimmed, owner: owner, kind: kind, in: memory.facts) {
            return "This memory is already saved as \(existing.kindLabel). Edit the existing memory to change its kind."
        }
        var rememberedFact: MarbleMemoryFact?
        do {
            let reply = try await client.remember(text: trimmed, owner: owner, kind: kind, metadata: metadata)
            state.memory = reply.memory
            rememberedFact = reply.remembered
            errorMessage = nil
        } catch {
            presentError(error)
            let operationMessage = errorMessage
            await refresh()
            if operationMessage != nil { errorMessage = operationMessage }
            return operationMessage ?? "Couldn’t save the memory. Try again."
        }
        await refresh()
        if let kind, let rememberedFact, rememberedFact.kind != kind {
            return "This memory is already saved as \(rememberedFact.kindLabel). Edit the existing memory to change its kind."
        }
        if let existing = MarbleMemoryCapabilities.conflictingKind(for: trimmed, owner: owner, kind: kind, in: memory.facts) {
            return "This memory is already saved as \(existing.kindLabel). Edit the existing memory to change its kind."
        }
        return nil
    }

    @Published private(set) var memorySearchHits: [MarbleMemorySearchHit] = []
    @Published private(set) var memorySearchLoading = false
    @Published var memorySearchError: String?
    private var memorySearchTask: Task<Void, Never>?

    func searchMemory(query: String, kind: String? = nil, owner: String? = nil) {
        memorySearchTask?.cancel()
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else {
            memorySearchHits = []
            memorySearchLoading = false
            memorySearchError = nil
            return
        }
        memorySearchLoading = true
        memorySearchError = nil
        memorySearchTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(180))
            guard !Task.isCancelled, let self else { return }
            do {
                let hits = try await client.searchMemory(query: trimmed, kind: kind, owner: owner)
                guard !Task.isCancelled else { return }
                memorySearchHits = hits
                memorySearchLoading = false
                memorySearchError = nil
            } catch MarbleClientError.notFound {
                guard !Task.isCancelled else { return }
                memorySearchHits = MarbleMemoryLocalSearch.hits(in: memory.facts, query: trimmed, kind: kind, owner: owner)
                memorySearchLoading = false
                memorySearchError = nil
            } catch {
                guard !Task.isCancelled else { return }
                memorySearchHits = []
                memorySearchLoading = false
                memorySearchError = MarbleErrorPresenter.message(for: error)
                    ?? "Couldn’t search memory. Try again."
            }
        }
    }

    func clearMemorySearch() {
        memorySearchTask?.cancel()
        memorySearchHits = []
        memorySearchLoading = false
        memorySearchError = nil
    }

    /// The facts one marble keeps, plus the shared ones every marble gets.
    func memories(for marbleId: String) -> [MarbleMemoryFact] {
        memory.facts.filter { $0.shared || $0.owner.isEmpty || $0.owner == marbleId }
    }

    func knowledgeAgentName(_ id: String) -> String {
        prism.marbles.first { $0.id == id }?.name ?? id
    }

    func knowledgeSource(conversationId: String?, threadId: String?, date: UInt64) -> String {
        let threadTitle = threadId.flatMap { threadUpdates[$0]?.title ?? threadPages[$0]?.thread.title }
        let chatTitle = conversationId.flatMap { state.conversation($0)?.title }
        let source = [threadTitle, chatTitle].compactMap { $0 }.first { !$0.isEmpty }
            ?? (threadId != nil ? "Thread" : conversationId?.isEmpty == false ? "Private chat" : "Added in Memory")
        return "\(source) · \(knowledgeDate(date))"
    }

    func savedKnowledge(for entry: MarbleEntry) -> [MarbleSavedItem] {
        guard let id = entry.serverID else { return [] }
        let facts: [MarbleSavedItem] = memory.facts.filter { $0.sourceEntryId == id }.map { .memory($0) }
        let skills: [MarbleSavedItem] = (memory.skills ?? [])
            .filter { $0.sourceEntryId == id && $0.learnedFrom == nil }.map { .skill($0) }
        return facts + skills
    }

    func updateKnowledge(
        id: String, _ action: MarbleClient.KnowledgeAction, _ input: MarbleClient.KnowledgeInput = .init()
    ) async {
        guard let client else { return }
        let consent = memory.consentRequests?.first { $0.id == id }
        let pruning = memory.pruningProposals?.first { $0.id == id }
        let succeeded = await perform { state.memory = try await client.updateKnowledge(id: id, action, input) }
        if succeeded, action == .confirmPruning {
            let status = (input.selected?.isEmpty ?? true) ? "declined" : "approved"
            let resolvedTranscriptAction = resolveMemoryPruningTranscriptAction(
                proposal: pruning,
                id: id,
                status: status
            )
            if !resolvedTranscriptAction, let pruning {
                insertLegacyHumanActionReceipt(
                    id: id,
                    kind: "memoryConsent",
                    status: status,
                    title: "Memory cleanup",
                    body: "Marble proposes forgetting \(pruning.itemIds.count) saved \(pruning.itemIds.count == 1 ? "item" : "items"); review the list before anything is deleted.",
                    conversationId: pruning.conversationId,
                    threadId: pruning.threadId,
                    turnId: pruning.taskId,
                    taskId: pruning.taskId,
                    payload: ["memoryConsentId": id, "pruningId": id, "decision": "pruneMemory"],
                    speaker: pruning.agentId ?? "",
                    speakerName: pruning.agentName ?? ""
                )
            }
        }
        if succeeded, action == .resolveConsent {
            let status = input.factId?.isEmpty == false ? "approved" : "declined"
            let resolvedTranscriptAction = resolveMemoryConsentTranscriptAction(
                consent: consent,
                id: id,
                status: status
            )
            if !resolvedTranscriptAction, let consent {
                insertLegacyHumanActionReceipt(
                    id: id,
                    kind: "memoryConsent",
                    status: status,
                    title: "Memory permission",
                    conversationId: consent.conversationId,
                    threadId: consent.threadId,
                    turnId: consent.taskId,
                    taskId: consent.taskId,
                    speaker: consent.agentId ?? "",
                    speakerName: consent.agentName ?? ""
                )
            }
        }
    }

    func createConversation(marbleId: String? = nil) async throws -> MarbleConversation {
        let conversation: MarbleConversation
        #if DEBUG
        if fixtureThreads != nil {
            conversation = MarbleConversation(
                id: UUID().uuidString, title: "", taskIds: [],
                updatedAt: UInt64(Date().timeIntervalSince1970 * 1000), marbleId: marbleId
            )
            state.conversations.append(conversation)
            return conversation
        }
        #endif
        conversation = try await withChatClient { try await $0.createConversation(marbleId: marbleId) }
        if state.conversation(conversation.id) == nil {
            state.conversations.append(conversation)
        }
        scheduleEventRefresh()
        return conversation
    }

    func rename(_ conversation: MarbleConversation, title: String) async {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else { return }
        await perform { try await client.renameConversation(id: conversation.id, title: trimmed) }
    }

    func isDeletedConversation(_ id: String) -> Bool {
        deletedConversationIDs.contains(id)
    }

    func archiveConversation(_ id: String, archived: Bool) async {
        do {
            try await withChatClient { try await $0.archiveConversation(id: id, archived: archived) }
            if let index = state.conversations.firstIndex(where: { $0.id == id }) {
                state.conversations[index].archived = archived
            }
            errorMessage = nil
            scheduleEventRefresh()
        } catch is CancellationError {
        } catch {
            presentError(error)
        }
    }

    func restoreDeletedChat(_ id: String) async {
        do {
            try await withChatClient { try await $0.restoreDeletedChat(id: id) }
            errorMessage = nil
            await refresh()
        } catch is CancellationError {
        } catch {
            presentError(error)
        }
    }

    func delete(conversationId id: String) async -> Bool {
        let generation = hostGeneration.current
        guard !isDeletedConversation(id), conversationDeletions[id] != generation else { return false }
        guard !outgoing.contains(where: { $0.target.conversationId == id && $0.delivery == .sending }) else {
            errorMessage = "Wait for the message to send before deleting this chat."
            return false
        }
        conversationDeletions[id] = generation
        defer {
            if conversationDeletions[id] == generation { conversationDeletions.removeValue(forKey: id) }
        }
        do {
            try await withChatClient { try await $0.deleteConversation(id: id) }
            purgeConversation(id)
            errorMessage = nil
            scheduleEventRefresh()
            return true
        } catch is CancellationError {
            return false
        } catch {
            guard hostGeneration.isCurrent(generation) else { return false }
            presentError(error)
            await refresh()
            return false
        }
    }

    private func removeDeletedConversations(from snapshot: inout MarbleState) {
        guard !deletedConversationIDs.isEmpty else { return }
        snapshot.conversations.removeAll { deletedConversationIDs.contains($0.id) }
        snapshot.transcript.removeAll { deletedConversationIDs.contains($0.conversationId) }
        snapshot.tasks.removeAll { deletedConversationIDs.contains($0.conversationId) }
    }

    private func purgeConversation(_ id: String) {
        deletionSequence &+= 1
        guard deletedConversationIDs.insert(id).inserted else { return }
        invalidateEveryoneHistory()
        let transcript = marbleTranscripts[id] ?? state.transcript(for: id)
        let taskIDs = Set(state.tasks.filter { $0.conversationId == id }.map(\.id)
            + transcript.map(\.taskId).filter { !$0.isEmpty })
        var snapshot = state
        removeDeletedConversations(from: &snapshot)
        state = snapshot
        if selectedConversationId == id { selectedConversationId = nil }
        if transcriptHistoryLoadedFor == id {
            transcriptHistoryLoadedFor = nil
            transcriptRevision = -1
        }
        var cache = MarbleChatCache(everyone: everyoneTimeline, transcripts: marbleTranscripts)
        cache.removeConversation(id)
        marbleTranscripts = cache.transcripts
        if everyoneTimeline != cache.everyone { everyoneTimeline = cache.everyone }
        everyoneTimeline.removeAll { taskIDs.contains($0.taskId) }
        if !taskIDs.isEmpty {
            syncWorkActivity()
        }
        liveEntries[everyoneConversationId]?.removeAll { taskIDs.contains($0.taskId) }
        marbleHistoryRevisions.removeValue(forKey: id)
        historyBefore.removeValue(forKey: id)
        threadPages = threadPages.filter { $0.value.thread.conversationId != id }
        historyErrors.remove(id)
        awaitingTranscript.removeValue(forKey: id)
        live.removeValue(forKey: id)
        liveEntries.removeValue(forKey: id)
        for taskID in taskIDs {
            reasoningByTurn.removeValue(forKey: taskID)
            reasoningDurationByTurn.removeValue(forKey: taskID)
            toolsByTurn.removeValue(forKey: taskID)
            replyRevealStarts.removeValue(forKey: taskID)
            cancelNarration(for: taskID)
        }
        reasoningTurnIds.removeAll { taskIDs.contains($0) }
        recentToolTurnIDs.removeAll { taskIDs.contains($0) }
        settledToolTasks.subtract(taskIDs)
        threadTaskIds.subtract(taskIDs)
        retryingTurns.subtract(taskIDs)
        retryFailures.subtract(taskIDs)
        outgoing.removeAll { $0.target.conversationId == id }
        let removedThreads = threadUpdates.values.filter { $0.conversationId == id }.map(\.id)
        for threadID in removedThreads {
            threadUpdates.removeValue(forKey: threadID)
            threadEventSequences.removeValue(forKey: threadID)
        }
        saveCache(discardOnFailure: true)
    }

    func update(_ fact: MarbleMemoryFact, text: String, kind: String? = nil) async {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmed.isEmpty else { return }
        await perform {
            _ = try await client.updateMemory(id: fact.id, text: trimmed, kind: kind ?? fact.kind)
        }
    }

    func forget(_ fact: MarbleMemoryFact) async {
        guard let client else { return }
        await perform { _ = try await client.forgetMemory(id: fact.id) }
    }

    func accept(_ suggestion: MarbleMemorySuggestion) async {
        guard let client else { return }
        await perform { _ = try await client.acceptSuggestion(id: suggestion.id) }
    }

    func dismiss(_ suggestion: MarbleMemorySuggestion) async {
        guard let client else { return }
        await perform { _ = try await client.dismissSuggestion(id: suggestion.id) }
    }

    // MARK: - Routines

    @discardableResult
    func addRoutine(
        marbleId: String,
        title: String,
        prompt: String,
        schedule: MarbleRoutineSchedule,
        delivery: MarbleRoutineDelivery,
        catchUp: Bool,
        conversationId: String? = nil
    ) async -> Bool {
        let trimmedPrompt = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmedPrompt.isEmpty, !marbleId.isEmpty else { return false }
        return await perform {
            _ = try await client.addRoutine(
                marbleId: marbleId,
                title: title.trimmingCharacters(in: .whitespacesAndNewlines),
                prompt: trimmedPrompt,
                schedule: schedule,
                delivery: delivery,
                catchUp: catchUp,
                conversationId: conversationId
            )
        }
    }

    @discardableResult
    func updateRoutine(
        _ routine: MarbleRoutine,
        marbleId: String,
        title: String,
        prompt: String,
        schedule: MarbleRoutineSchedule,
        delivery: MarbleRoutineDelivery,
        catchUp: Bool,
        conversationId: String? = nil
    ) async -> Bool {
        let trimmedPrompt = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let client, !trimmedPrompt.isEmpty, !marbleId.isEmpty else { return false }
        return await perform {
            _ = try await client.updateRoutine(
                id: routine.id,
                marbleId: marbleId,
                title: title.trimmingCharacters(in: .whitespacesAndNewlines),
                prompt: trimmedPrompt,
                schedule: schedule,
                delivery: delivery,
                catchUp: catchUp,
                conversationId: conversationId
            )
        }
    }

    /// Align `daily:` routines with this phone's timezone.
    func useLocalRoutineTime() async {
        guard let client else { return }
        let minutes = TimeZone.current.secondsFromGMT() / 60
        await perform { try await client.setRoutineOffset(minutes: minutes) }
    }

    func run(_ routine: MarbleRoutine) async {
        guard let client else { return }
        await perform { try await client.runRoutine(id: routine.id) }
    }

    func setRoutine(_ routine: MarbleRoutine, enabled: Bool) async {
        guard let client else { return }
        await perform { try await client.setRoutine(id: routine.id, enabled: enabled) }
    }

    /// Stop one running task from anywhere (Activity's "Running now" list).
    func cancel(_ task: MarbleTask) async {
        guard let client else { return }
        do {
            try await client.cancel(taskId: task.id)
        } catch {
            presentError(error)
        }
        await refresh()
    }

    func setRoutineCatchUp(_ routine: MarbleRoutine, enabled: Bool) async {
        guard let client else { return }
        do {
            try await client.setRoutineCatchUp(id: routine.id, enabled: enabled)
        } catch {
            presentError(error)
        }
        await refresh()
    }

    func setAllRoutineCatchUp(_ enabled: Bool) async {
        guard let client else { return }
        var failure: Error?
        for routine in routines.routines where (routine.catchUp ?? true) != enabled {
            do {
                try await client.setRoutineCatchUp(id: routine.id, enabled: enabled)
            } catch {
                if failure == nil { failure = error }
            }
        }
        if let failure { presentError(failure) }
        await refresh()
    }

    func remove(_ routine: MarbleRoutine) async {
        guard let client else { return }
        await perform { try await client.removeRoutine(id: routine.id) }
    }

    // MARK: - Voice and push

    private var narration = MarbleReplyNarration()
    private var narratedTaskId: String?

    private func isNarrationVisible(in conversationId: String) -> Bool {
        MarbleReplyNarration.isVisible(
            conversationId, selected: selectedConversationId, rosterChat: displayedMarbleConversation
        )
    }

    func toggleVoice() async {
        guard let client else { return }
        let wasEnabled = voice.enabled
        await perform { _ = try await client.setVoice(enabled: !wasEnabled) }
        if wasEnabled {
            narration = MarbleReplyNarration()
            speaker.stop()
            narratedTaskId = nil
        }
    }

    func speakLastReply(_ text: String) {
        Task { await speak(text) }
    }

    private func speak(_ text: String, utterance: MarbleReplyNarration.Utterance? = nil) async {
        guard let client, voice.enabled, !text.isEmpty else { return }
        if let utterance, !narration.isQueued(utterance) { return }
        var spoken = text
        if let shaped = try? await client.speak(text: text), !shaped.isEmpty {
            spoken = shaped
        }
        if let utterance, !narration.take(utterance) { return }
        guard voice.enabled else { return }
        narratedTaskId = utterance?.taskId
        speaker.speak(spoken, rate: Float(voice.rate))
    }

    private func cancelNarration(for taskId: String) {
        narration.cancel(taskId: taskId)
        if narratedTaskId == taskId {
            speaker.stop()
            narratedTaskId = nil
        }
    }

    private func narrateFinalReply(_ entry: MarbleEntry) {
        guard voice.enabled, isNarrationVisible(in: entry.conversationId),
              let utterance = narration.finalReply(entry) else { return }
        Task { await speak(utterance.text, utterance: utterance) }
    }

    // MARK: - Local notifications

    func requestLocalNotificationPermission() async -> Bool {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        if settings.authorizationStatus == .authorized { return true }
        return (try? await UNUserNotificationCenter.current()
            .requestAuthorization(options: [.alert, .sound, .badge])) ?? false
    }

    /// Ids of approvals/tickets already alerted for. Marked only when a
    /// notification actually posts: an approval seen in the foreground stays
    /// eligible, so locking the phone with it still pending can still alert.
    private var notifiedNeedsYou: Set<String> = []

    /// First use asks once for permission and turns the preference on when
    /// granted, so a locked phone can actually surface approvals; the settings
    /// toggle remains for opting out. After the first answer the status is
    /// determined and this never asks again.
    private func offerLocalNotificationsOnFirstUse() async {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        guard settings.authorizationStatus == .notDetermined else { return }
        let granted = await requestLocalNotificationPermission()
        if granted && !localNotificationsEnabled {
            localNotificationsEnabled = true
        }
    }

    /// Mirror of the reply notification path for approvals and human-input
    /// tickets: a new needs-you while backgrounded posts a local notification
    /// whose tap opens the waiting conversation.
    private func scanNeedsYouNotifications() {
        for approval in state.approvals where approval.conversationId?.isEmpty == false {
            guard !notifiedNeedsYou.contains(approval.id) else { continue }
            let agent = approval.agentId.flatMap { id in prism.marbles.first { $0.id == id } }
                ?? prism.marbles.first(where: { $0.conversationId == approval.conversationId })
                ?? prism.marbles.first(where: \.isDefault)
            let reason = MarbleNeedsYouPresentation.liveActivityReason(
                category: approval.category ?? .irreversible,
                detail: approval.notificationDetail,
                origin: approval.signIn?.origin
            )
            if postNeedsYouNotification(
                id: "approval.\(approval.id)",
                conversationId: approval.conversationId ?? "",
                threadId: approval.threadId,
                cardId: approval.id,
                agentName: approval.agentName ?? agent?.name ?? "Marble",
                body: reason
            ) {
                notifiedNeedsYou.insert(approval.id)
            }
        }
        for request in humanInputRequests {
            guard let conversationId = request.conversationId,
                  !notifiedNeedsYou.contains(request.id) else { continue }
            let agent = request.agentId.flatMap { id in prism.marbles.first { $0.id == id } }
                ?? prism.marbles.first(where: { $0.conversationId == conversationId })
                ?? prism.marbles.first(where: \.isDefault)
            let question = request.questions?.first?.question.trimmingCharacters(in: .whitespacesAndNewlines)
            let purpose = request.purpose.trimmingCharacters(in: .whitespacesAndNewlines)
            let body = question.flatMap { $0.isEmpty ? nil : $0 }
                ?? (purpose.isEmpty ? "answer a question" : purpose)
            if postNeedsYouNotification(
                id: "question.\(request.id)",
                conversationId: conversationId,
                threadId: request.threadId,
                cardId: request.ticket,
                agentName: request.agentName ?? agent?.name ?? "Marble",
                body: body
            ) {
                notifiedNeedsYou.insert(request.id)
            }
        }
    }

    @discardableResult
    private func postNeedsYouNotification(
        id: String, conversationId: String, threadId: String?, cardId: String, agentName: String, body: String
    ) -> Bool {
        guard localNotificationsEnabled, appInBackground,
              backgroundConnection.isKeepingAlive, !conversationId.isEmpty else { return false }
        let content = UNMutableNotificationContent()
        content.title = "\(agentName) needs you"
        content.body = String(body.prefix(180))
        content.sound = .default
        var marble = [
            "conversationId": conversationId,
            "cardId": cardId,
        ]
        if let threadId, !threadId.isEmpty { marble["threadId"] = threadId }
        content.userInfo = ["marble": marble]
        let notificationIdentifier = "marble.needsyou.\(id)"
        let notificationTitle = content.title
        let notificationBody = content.body
        let request = UNNotificationRequest(
            identifier: notificationIdentifier,
            content: content,
            trigger: nil
        )
        UNUserNotificationCenter.current().add(request) { error in
            MarbleDiagnostics.shared.log("local_notification_post", fields: [
                "type": "needs_you",
                "status": error == nil ? "posted" : "failed",
                "error": error?.localizedDescription ?? "",
                "dedupeKey": notificationIdentifier,
                "eventId": id,
                "conversationId": conversationId,
                "title": notificationTitle,
                "body": notificationBody,
            ])
        }
        return true
    }

    private func handleReply(_ event: MarbleEvent, liveAfter: UInt64?) {
        let previous = notificationCursor
        let reply = notificationCursor.consume(event, liveAfter: liveAfter)
        if previous != notificationCursor { saveNotificationCursor() }
        guard let reply, localNotificationsEnabled else { return }
        let conversationId = event.conversationId
        let threadId = event.data.threadId
        let mirroredInEveryone = MarbleNotificationCursor.isMirroredInEveryone(
            event, entries: (liveEntries[everyoneConversationId] ?? []) + everyoneEntries
        )
        guard appInBackground ? backgroundConnection.isKeepingAlive
            : shouldPresentReply?(conversationId, threadId, mirroredInEveryone) == true else { return }
        notificationCursor.notified(reply.entry)
        saveNotificationCursor()
        let content = UNMutableNotificationContent()
        content.title = reply.title
        let promptText = event.data.taskPrompt?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let prompt = promptText.prefix(88)
        let answer = reply.text.trimmingCharacters(in: .whitespacesAndNewlines)
        content.body = String((prompt.isEmpty ? answer : "\(prompt) — \(answer)").prefix(180))
        content.sound = .default
        var marble = ["conversationId": conversationId]
        marble["threadId"] = threadId
        if mirroredInEveryone { marble["mirroredInEveryone"] = "true" }
        content.userInfo = ["marble": marble]
        let notificationIdentifier = "marble.reply.\(reply.dedupeKey)"
        let notificationTitle = content.title
        let notificationBody = content.body
        let request = UNNotificationRequest(
            identifier: notificationIdentifier,
            content: content,
            trigger: nil
        )
        UNUserNotificationCenter.current().add(request) { error in
            MarbleDiagnostics.shared.log("local_notification_post", fields: [
                "type": "reply",
                "status": error == nil ? "posted" : "failed",
                "error": error?.localizedDescription ?? "",
                "dedupeKey": reply.dedupeKey,
                "eventId": reply.entry.id,
                "conversationId": conversationId,
                "threadId": threadId ?? "",
                "taskId": event.data.taskId ?? event.taskId,
                "eventSequence": event.sequence,
                "title": notificationTitle,
                "body": notificationBody,
            ])
        }
    }

    @discardableResult
    private func perform(_ operation: () async throws -> Void) async -> Bool {
        do {
            try await operation()
            errorMessage = nil
        } catch {
            presentError(error)
            let operationMessage = errorMessage
            await refresh()
            if operationMessage != nil { errorMessage = operationMessage }
            return false
        }
        await refresh()
        return true
    }

    // MARK: - Streaming

    private func updateHostHealth(_ health: MarbleHealth) {
        if hostBuild != health.build { hostBuild = health.build }
        if engineHealth != health.runtime { engineHealth = health.runtime }
    }

    private func listen() {
        stopStreaming()
        status.reconnectStarted()
        let client = self.client
        let generation = hostGeneration.current
        streamTask = Task { [weak self] in
            var generation = generation
            var delivery = MarbleReplyDeliveryWindow()
            while !Task.isCancelled {
                guard let self, let client else { return }
                var endedReason: String? = nil
                do {
                    let health = try await client.health(timeout: 3)
                    guard !Task.isCancelled, self.hostGeneration.isCurrent(generation) else { return }
                    self.updateHostHealth(health)
                    if self.prepareForStream(health) {
                        delivery.hostRestarted(keepingAlive: self.backgroundConnection.isKeepingAlive)
                    }
                    generation = self.hostGeneration.current
                    stream: for try await update in client.events(since: self.sequence) {
                        guard !Task.isCancelled, self.hostGeneration.isCurrent(generation) else { return }
                        switch update {
                        case .opened:
                            self.status.streamOpened()
                            let openedGeneration = generation
                            // A newly restarted host may not send any live event.
                            Task {
                                guard self.hostGeneration.isCurrent(openedGeneration) else { return }
                                await self.refresh()
                                await self.refreshHumanInput()
                            }
                        case .activity:
                            self.status.streamEvent()
                            if self.workActivity.hasActivity { self.syncWorkActivity() }
                        case .baseline(let cursor):
                            // A restart can land between /healthz and /api/events.
                            if cursor < self.sequence { break stream }
                            delivery.opened(at: cursor, keepingAlive: self.backgroundConnection.isKeepingAlive)
                            // Empty threads may be created without an SSE event.
                            self.threadStreamRevision &+= 1
                            self.backoffSeconds = 1
                            let connectedAt = Date.now
                            self.streamConnectedAt = connectedAt
                            Self.streamLog.debug("SSE connected")
                            MarbleDiagnostics.shared.log("stream_connected", fields: [
                                "sequence": self.sequence,
                                "keepingAlive": self.backgroundConnection.isKeepingAlive,
                            ])
                            MarbleDiagnostics.shared.flush(using: client, force: true)
                            self.updateBackgroundConnection()
                            self.backgroundConnection.refreshActivity(connectedAt: connectedAt)
                        case .event(let event):
                            self.status.streamEvent()
                            MarbleDiagnostics.shared.flush(using: client)
                            self.handle(event, liveAfter: delivery.liveAfter)
                        }
                    }
                } catch MarbleClientError.unauthorized {
                    guard !Task.isCancelled, self.hostGeneration.isCurrent(generation) else { return }
                    self.markUnauthorized()
                    return
                } catch {
                    guard !Task.isCancelled, self.hostGeneration.isCurrent(generation) else { return }
                    endedReason = MarbleErrorPresenter.message(for: error)
                    MarbleDiagnostics.shared.log("stream_error", fields: [
                        "error": endedReason ?? "unknown",
                        "sequence": self.sequence,
                    ])
                    self.markOffline(error)
                }
                if Task.isCancelled { return }
                let keepingAlive = self.backgroundConnection.isKeepingAlive
                delivery.interrupted(keepingAlive: keepingAlive)
                self.streamDisconnected(keepingAlive: keepingAlive)
                self.status.streamEnded(endedReason)
                self.loaded = true
                if self.appInBackground && !self.canStreamInBackground {
                    self.streamTask = nil
                    return
                }
                status.reconnectStarted()
                let delay = self.backoffSeconds
                self.backoffSeconds = min(self.backoffSeconds * 2, 4)
                try? await Task.sleep(for: .seconds(delay))
            }
        }
    }

    private func prepareForStream(_ health: MarbleHealth) -> Bool {
        let resume = MarbleResumeCursor.resume(
            saved: sequence, hostSequence: health.sequence, previousPID: hostPID, hostPID: health.pid
        )
        sequence = resume.since
        if resume.restarted {
            // Keep cached rows visible while fetching fresh transcripts.
            hostGeneration.advance()
            threadHostRevision &+= 1
            resetChatActivity()
            live = [:]
            syncLive()
            transcriptRevision = -1
            loadingOlder = [:]
            loadingOlderThreads = [:]
            chatsRevision = -1
            everyoneHistoryRevision = -1
            marbleHistoryRevisions = [:]
            // A restart can be an upgrade at the same address. Probe route
            // support again instead of keeping a 404 from the old process.
            signInRoutesAvailable = nil
            signInLoadGeneration &+= 1
            signInHandoffsLoading = false
            boardTaskRoutesAvailable = true
            boardLoadGeneration &+= 1
            boardLoading = false
            saveCursor()
        }
        if let pid = health.pid, hostPID != pid {
            hostPID = pid
            if let endpoint {
                UserDefaults.standard.set(pid, forKey: Self.hostPIDKeyPrefix + endpoint.baseURL.absoluteString)
            }
        }
        return resume.restarted
    }

    /// Mirror the selected conversation's buffers into the published fields.
    private func syncLive() {
        let buffers = live[selectedConversationId ?? ""] ?? LiveBuffers()
        if liveText != buffers.text { liveText = buffers.text }
        if liveReasoning != buffers.reasoning { liveReasoning = buffers.reasoning }
        let running = buffers.taskId.flatMap { settledToolTasks.contains($0) ? nil : $0 }
        if activeTaskId != running { activeTaskId = running }
    }

    @Published private var liveEntries: [String: [MarbleEntry]] = [:]
    @Published private(set) var automaticRetries: Set<String> = []
    private var replyRevealStarts: [String: Date] = [:]
    private var pendingEventRefresh: Task<Void, Never>?

    @Published private(set) var workingLines: [String: String] = [:]

    func replyRevealStart(for entry: MarbleEntry) -> Date? {
        guard entry.kind == "assistant", entry.cancelled != true else { return nil }
        return replyRevealStarts[entry.taskId]
    }

    private func scheduleEventRefresh() {
        guard pendingEventRefresh == nil else { return }
        let generation = hostGeneration.current
        pendingEventRefresh = Task {
            try? await Task.sleep(for: .milliseconds(40))
            guard hostGeneration.isCurrent(generation), !Task.isCancelled else { return }
            pendingEventRefresh = nil
            await refresh()
        }
    }

    private func presentReply(_ event: MarbleEvent) {
        guard let id = event.data.entryId else { return }
        let durable = event.data.threadId.flatMap { threadPages[$0]?.entries } ?? historyEntries(event.conversationId)
        let reserved = liveEntries[event.conversationId]?.first { $0.id == id }
            ?? durable.first { $0.id == id }
        guard var entry = MarbleEveryoneTimeline.settling(
            event, reserved: reserved, at: UInt64(Date().timeIntervalSince1970 * 1000)
        ) else { return }
        if entry.speaker.isEmpty {
            entry.speaker = prism.marbles.first { $0.name == entry.speakerName }?.id ?? ""
        }
        if entry.kind == "assistant", entry.cancelled != true, reserved?.kind != "assistant" {
            let now = Date()
            replyRevealStarts = replyRevealStarts.filter { now.timeIntervalSince($0.value) < MarbleReplyReveal.duration }
            replyRevealStarts[entry.taskId] = now
        }
        presentEntry(entry)
        if entry.kind == "failure" {
            cancelNarration(for: entry.taskId)
        } else {
            narrateFinalReply(entry)
        }
        if automaticRetries.contains(entry.taskId) { automaticRetries.remove(entry.taskId) }
        if entry.threadId == nil {
            if live[event.conversationId]?.taskId == event.taskId {
                live.removeValue(forKey: event.conversationId)
                if selectedConversationId == event.conversationId { syncLive() }
            }
        }
    }

    private func presentEntry(_ entry: MarbleEntry) {
        let previous = liveEntries[entry.conversationId] ?? []
        let rows = MarbleEveryoneTimeline.applying([entry], to: previous)
        if rows != previous { liveEntries[entry.conversationId] = rows }
    }

    private func presentOutgoingEntry(_ entry: MarbleEntry) {
        guard let clientID = entry.clientMessageID.flatMap(UUID.init(uuidString:)),
              let index = outgoing.firstIndex(where: {
                  $0.id == clientID && $0.target.threadId == entry.threadId
              }) else { return }
        var message = outgoing[index]
        switch message.target {
        case .everyone:
            guard entry.conversationId == everyoneConversationId else { return }
        case .conversation(let id, _):
            guard entry.conversationId != everyoneConversationId, id == nil || id == entry.conversationId else { return }
        case .marble(let id):
            let known = prism.marbles.first { $0.id == id }?.conversationId ?? ""
            guard entry.conversationId != everyoneConversationId,
                  known.isEmpty || known == entry.conversationId else { return }
        }
        if message.confirmedEntryID != entry.id { presentEntry(entry) }
        message.confirm(entry)
        let resolved = moveDraft(&message, to: entry.conversationId)
        if outgoing[index] != message { outgoing[index] = message }
        if let resolved { finishDraftResolution(clientID, conversationID: resolved) }
    }

    private func confirmEntries(_ entries: [MarbleEntry], conversationId: String) {
        let candidates = Set(state.tasks.filter(\.isRunning).map(\.id))
        for id in Set(entries.map(\.taskId)).intersection(candidates)
        where MarbleRunReconciliation.hasFinalEntry(for: id, in: entries) {
            finishTools(for: id)
            workingLines.removeValue(forKey: id)
        }
        if isNarrationVisible(in: conversationId), voice.enabled {
            for entry in entries { narrateFinalReply(entry) }
        }
        if let rows = liveEntries[conversationId] {
            let durable = Dictionary(entries.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let remaining = rows.filter { update in
                guard let saved = durable[update.id] else { return true }
                return saved.kind == "pending" && (update.kind != "pending" || saved.taskId != update.taskId)
            }
            if remaining != rows { liveEntries[conversationId] = remaining.isEmpty ? nil : remaining }
        }
        if let buffers = live[conversationId], let taskId = buffers.taskId,
           MarbleRunReconciliation.hasFinalEntry(for: taskId, in: entries) {
            live.removeValue(forKey: conversationId)
            if selectedConversationId == conversationId { syncLive() }
        }
    }

    @Published private var settledToolTasks: Set<String> = []

    private func finishTools(for taskId: String) {
        guard !taskId.isEmpty, !settledToolTasks.contains(taskId) else { return }
        settledToolTasks.insert(taskId)
        var calls = tools(for: taskId)
        MarbleToolActivity.finishRunning(&calls)
        if !calls.isEmpty && toolsByTurn[taskId] != calls { toolsByTurn[taskId] = calls }
    }

    private func recordTool(_ event: MarbleEvent) {
        guard !event.taskId.isEmpty else { return }
        var calls = tools(for: event.taskId)
        MarbleToolActivity.apply(event, to: &calls)
        if settledToolTasks.contains(event.taskId) { MarbleToolActivity.finishRunning(&calls) }
        guard !calls.isEmpty else { return }
        if toolsByTurn[event.taskId] == nil {
            if recentToolTurnIDs.count >= 64 {
                let oldest = recentToolTurnIDs.removeFirst()
                toolsByTurn.removeValue(forKey: oldest)
            }
            recentToolTurnIDs.append(event.taskId)
        }
        if toolsByTurn[event.taskId] != calls { toolsByTurn[event.taskId] = calls }
    }

    private func recordReasoning(_ text: String, taskId: String) {
        guard !taskId.isEmpty, !text.isEmpty else { return }
        if reasoningByTurn[taskId] == nil {
            if reasoningTurnIds.count >= 64 {
                reasoningByTurn.removeValue(forKey: reasoningTurnIds.removeFirst())
            }
            reasoningTurnIds.append(taskId)
        }
        reasoningByTurn[taskId, default: ""] += text
    }

    private func recordReasoningDuration(_ milliseconds: UInt64, taskId: String) {
        guard !taskId.isEmpty else { return }
        reasoningDurationByTurn[taskId] = TimeInterval(milliseconds) / 1_000
    }

    private func handle(_ event: MarbleEvent, liveAfter: UInt64? = nil) {
        if event.sequence > 0 {
            guard event.sequence > sequence else { return }
            sequence = event.sequence
        }
        if event.kind == "conversation", event.data.restored != nil {
            scheduleEventRefresh()
            return
        }
        guard !deletedConversationIDs.contains(event.conversationId) else { return }
        if event.kind == "conversation", let id = event.data.deleted, !id.isEmpty {
            purgeConversation(id)
            scheduleEventRefresh()
            return
        }
        if workProgress.apply(event) { syncWorkActivity() }
        if ["settled", "reply", "error"].contains(event.kind) { finishTools(for: event.taskId) }
        if ["tool_start", "tool_end", "tool_progress"].contains(event.kind) { recordTool(event) }
        if event.kind == "text_reset" || event.kind == "error" {
            cancelNarration(for: event.taskId)
        }
        let taskId = event.data.taskId ?? event.taskId
        if event.kind == "task_retry" {
            settledToolTasks.remove(taskId)
            workingLines.removeValue(forKey: taskId)
            if !taskId.isEmpty { automaticRetries.insert(taskId) }
            return
        }
        if event.kind == "working", let text = event.data.text, !taskId.isEmpty {
            guard !settledToolTasks.contains(taskId) else { return }
            workingLines[taskId] = text
        } else if ["settled", "reply", "error"].contains(event.kind) {
            workingLines.removeValue(forKey: taskId)
        }
        if event.kind == "reasoning" { recordReasoning(event.data.text ?? "", taskId: event.taskId) }
        if event.kind == "reasoning_end", let duration = event.data.durationMs {
            recordReasoningDuration(duration, taskId: event.taskId)
        }
        if event.kind == "entry_removed", let id = event.data.entryId {
            liveEntries[event.conversationId]?.removeAll { $0.id == id }
            workingLines.removeValue(forKey: taskId)
            if let threadId = event.data.threadId {
                threadPages[threadId]?.entries.removeAll { $0.id == id }
                if event.sequence > 0 { threadEventSequences[threadId] = event.sequence }
            }
            saveCache()
            saveCursor()
            scheduleEventRefresh()
            return
        }
        if event.kind == "entry" {
            if var entry = event.entryUpdate,
               entry.kind == "pending" || entry.kind == "system" || entry.humanAction != nil,
               liveAfter.map({ event.sequence > $0 }) == true {
                if entry.conversationId.isEmpty { entry.conversationId = event.conversationId }
                if entry.conversationId.isEmpty {
                    let taskIds = [
                        event.taskId.isEmpty ? nil : event.taskId,
                        entry.humanAction?.turnId,
                        entry.humanAction?.taskId,
                        entry.taskId.isEmpty ? nil : entry.taskId,
                    ]
                    entry.conversationId = taskIds.compactMap { id in
                        id.flatMap { taskId in state.tasks.first { $0.id == taskId }?.conversationId }
                    }.first ?? ""
                }
                if entry.threadId == nil { entry.threadId = event.data.threadId }
                presentEntry(entry)
                if entry.kind == "system" {
                    automaticRetries.remove(entry.taskId)
                }
            }
            if let entry = event.userEntry { presentOutgoingEntry(entry) }
            if let threadId = event.entryUpdate?.threadId ?? event.data.threadId, event.sequence > 0 {
                threadEventSequences[threadId] = event.sequence
            }
            switch event.entryUpdate?.humanAction?.kind {
            case "signInHandoff": scheduleSignInHandoffsReload()
            case "connectorOAuth": Task { await loadConnectors() }
            default: break
            }
            scheduleEventRefresh()
            return
        }
        if ["task.created", "task.updated", "task.settled", "worker.updated"].contains(event.kind) {
            scheduleTaskBoardReload()
            if teamBoards.keys.contains(event.taskId) {
                Task { await loadTeamBoard(taskId: event.taskId) }
            }
        }
        if event.kind.hasPrefix("team_board") || event.kind.hasPrefix("teamBoard") {
            let loadedBoards = Array(teamBoards.keys)
            for taskId in loadedBoards {
                Task { await loadTeamBoard(taskId: taskId) }
            }
        }
        if event.kind.hasPrefix("council") {
            scheduleCouncilsReload()
        }
        if event.kind.hasPrefix("learning") {
            Task { await loadLearning() }
        }
        if event.kind.hasPrefix("human_action") || event.kind.hasPrefix("humanAction") {
            scheduleEventRefresh()
        }
        if event.kind.hasPrefix("sign_in_handoff") || event.kind.hasPrefix("signInHandoff") {
            scheduleSignInHandoffsReload()
        }
        if event.kind.hasPrefix("connector.oauth") || event.kind.hasPrefix("connectorOAuth")
            || event.kind == "connector.updated" {
            Task { await loadConnectors() }
        }
        if event.kind == "human_input" || event.kind == "human_input_closed" {
            scheduleEventRefresh()
            Task { await refreshHumanInput() }
        }
        if event.kind == "reply" {
            if let liveAfter, event.sequence > liveAfter { presentReply(event) }
            if selectedConversationId == event.conversationId { syncLive() }
            handleReply(event, liveAfter: liveAfter)
            saveCursor()
            if let threadId = event.data.threadId, event.sequence > 0 {
                threadEventSequences[threadId] = event.sequence
            }
            scheduleEventRefresh()
            return
        }
        if let threadId = event.data.threadId {
            if !event.taskId.isEmpty, threadTaskIds.insert(event.taskId).inserted,
               live[event.conversationId]?.taskId == event.taskId {
                live.removeValue(forKey: event.conversationId)
                if selectedConversationId == event.conversationId { syncLive() }
            }
            if ["everyone", "settled"].contains(event.kind), event.sequence > 0 {
                threadEventSequences[threadId] = event.sequence
            }
            if [
                "state", "approval_pending", "approval_resolved", "error", "settled",
                "human_input", "human_input_closed", "memory_suggestion",
            ].contains(event.kind) {
                scheduleEventRefresh()
            }
            if event.kind == "settled" { saveCursor() }
            return
        }
        var buffers = live[event.conversationId] ?? LiveBuffers()
        let forActive = event.conversationId.isEmpty
            || event.conversationId == (selectedConversationId ?? "")
        switch event.kind {
        case "reasoning":
            let text = event.data.text ?? ""
            if !event.taskId.isEmpty && buffers.taskId == nil {
                buffers.taskId = event.taskId
            }
            if buffers.taskId == event.taskId || event.taskId.isEmpty {
                buffers.reasoning += text
            }
        case "approval_pending":
            scheduleEventRefresh()
        case "approval_resolved", "state", "memory", "memory_suggestion", "control":
            scheduleEventRefresh()
        case "browser.step", "desktop.step":
            if let activity = MarbleDesktopActivity.from(event) {
                var activities = desktopActivitiesByConversation[event.conversationId] ?? []
                if !activities.contains(where: { $0.id == activity.id }) {
                    activities.append(activity)
                }
                desktopActivitiesByConversation[event.conversationId] = Array(activities.suffix(200))
            }
        case "desktop.control":
            desktopControlsByConversation[""] = MarbleDesktopStatus(
                available: true,
                holder: MarbleDesktopHolder.normalized(event.data.holder),
                queue: event.data.queue ?? [],
                needsUser: event.data.needsUser
            )
            Task { await refreshDesktopStatus(for: nil) }
            scheduleEventRefresh()
        case "everyone":
            everyoneTimeline = MarbleEveryoneTimeline.applying(event, to: everyoneTimeline)
            if event.data.cleared != nil {
                historyBefore[everyoneConversationId] = nil
                clearEveryoneThreads()
            }
            chatsRevision = -1
            scheduleEventRefresh()
        case "thread":
            if let thread = event.data.thread {
                threadUpdates[thread.id] = thread
                if event.sequence > 0 { threadEventSequences[thread.id] = event.sequence }
            }
        case "settled":
            guard buffers.taskId == nil || event.taskId.isEmpty || buffers.taskId == event.taskId else { break }
            if !event.taskId.isEmpty, !event.conversationId.isEmpty, event.data.cancelled != true {
                awaitingTranscript[event.conversationId] = event.taskId
                if isNarrationVisible(in: event.conversationId), voice.enabled,
                   liveAfter.map({ event.sequence > $0 }) == true {
                    // The durable reply follows settlement. Only its final
                    // text (or the confirmed transcript) can be narrated.
                    narration.awaitFinal(taskId: event.taskId, conversationId: event.conversationId)
                }
            } else if event.data.cancelled == true {
                cancelNarration(for: event.taskId)
            }
            if buffers.text.isEmpty || event.data.cancelled == true { buffers = LiveBuffers() }
            saveCursor()
            scheduleEventRefresh()
        case "error":
            if event.taskId.isEmpty {
                errorMessage = "Marble couldn’t finish the request."
            } else if buffers.taskId == event.taskId {
                buffers = LiveBuffers()
            }
            scheduleEventRefresh()
        case "cancel_requested":
            errorMessage = nil
        case "turn_start":
            if !event.taskId.isEmpty && buffers.taskId != event.taskId {
                buffers = LiveBuffers(taskId: event.taskId)
            }
        default:
            break
        }
        live[event.conversationId] = buffers.isEmpty ? nil : buffers
        if forActive { syncLive() }
    }

    private func markUnauthorized() {
        needsToken = true
        workActivity.end()
        stopStreaming()
    }

    private func markOffline(_ error: Error) {
        if let clientError = error as? MarbleClientError, clientError == .unauthorized {
            markUnauthorized()
            return
        }
        // iOS drops connections in the background; that is not news.
        guard !appInBackground, !status.suspended else { return }
        presentError(error)
    }

    func presentError(_ error: Error) {
        if let message = MarbleErrorPresenter.message(for: error) {
            errorMessage = message
        }
    }
}

/// Attachment images survive process relaunches without making the transcript
/// store responsible for byte arrays. The memory tier keeps scrolling cheap;
/// the small per-host disk tier is best-effort and disappears on sign-out.
private final class MarbleAttachmentImageCache: @unchecked Sendable {
    private static let memoryCountLimit = 32
    private static let memoryByteLimit = 64 * 1024 * 1024
    private static let diskByteLimit = 96 * 1024 * 1024
    private static let diskFileLimit = 128

    private let memory = NSCache<NSString, UIImage>()
    private let lock = NSLock()
    private var diskMisses: Set<String> = []
    private var generation: UInt64 = 0

    init() {
        memory.countLimit = Self.memoryCountLimit
        memory.totalCostLimit = Self.memoryByteLimit
    }

    var currentEpoch: UInt64 {
        lock.lock()
        defer { lock.unlock() }
        return generation
    }

    func image(host: String, id: String) -> UIImage? {
        let key = memoryKey(host: host, id: id)
        if let image = memory.object(forKey: key as NSString) { return image }
        lock.lock()
        let missed = diskMisses.contains(key)
        let readEpoch = generation
        lock.unlock()
        guard !missed, let file = diskFile(host: host, id: id) else { return nil }
        guard let data = try? Data(contentsOf: file, options: .mappedIfSafe),
              let image = UIImage(data: data) else {
            try? FileManager.default.removeItem(at: file)
            lock.lock()
            diskMisses.insert(key)
            lock.unlock()
            return nil
        }
        lock.lock()
        if generation == readEpoch {
            memory.setObject(image, forKey: key as NSString, cost: Self.memoryCost(for: image, data: data))
        }
        lock.unlock()
        return image
    }

    @discardableResult
    func store(host: String, id: String, data: Data, epoch: UInt64) -> UIImage? {
        guard let image = UIImage(data: data) else { return nil }
        let key = memoryKey(host: host, id: id)
        let file = diskFile(host: host, id: id)
        var wroteDisk = false
        if let file {
            do {
                let directory = file.deletingLastPathComponent()
                try FileManager.default.createDirectory(
                    at: directory,
                    withIntermediateDirectories: true,
                    attributes: [.posixPermissions: 0o700]
                )
                try data.write(to: file, options: .atomic)
                try FileManager.default.setAttributes(
                    [.posixPermissions: 0o600],
                    ofItemAtPath: file.path
                )
                wroteDisk = true
            } catch {
                // A cache write is best-effort; the memory image is already usable.
            }
        }

        lock.lock()
        let current = generation
        let valid = epoch == current
        if valid {
            memory.setObject(image, forKey: key as NSString, cost: Self.memoryCost(for: image, data: data))
            if wroteDisk { diskMisses.remove(key) }
        }
        lock.unlock()

        if wroteDisk, let directory = file?.deletingLastPathComponent() {
            if valid {
                prune(directory: directory)
            } else {
                try? FileManager.default.removeItem(at: directory.appendingPathComponent(Self.digest(id)))
            }
        }
        return image
    }

    func clearMemory() {
        memory.removeAllObjects()
        lock.lock()
        diskMisses.removeAll()
        lock.unlock()
    }

    func removeAll() {
        lock.lock()
        generation &+= 1
        diskMisses.removeAll()
        memory.removeAllObjects()
        lock.unlock()
        if let root = Self.root {
            try? FileManager.default.removeItem(at: root)
        }
    }

    private func memoryKey(host: String, id: String) -> String {
        "\(host)\u{1f}\(id)"
    }

    private static var root: URL? {
        FileManager.default
            .urls(for: .cachesDirectory, in: .userDomainMask)
            .first?
            .appendingPathComponent("MarbleAttachmentImages", isDirectory: true)
    }

    private func diskFile(host: String, id: String) -> URL? {
        Self.root?
            .appendingPathComponent(Self.digest(host), isDirectory: true)
            .appendingPathComponent(Self.digest(id), isDirectory: false)
    }

    private static func digest(_ value: String) -> String {
        SHA256.hash(data: Data(value.utf8))
            .map { String(format: "%02x", $0) }
            .joined()
    }

    private static func memoryCost(for image: UIImage, data: Data) -> Int {
        guard let pixels = image.cgImage else { return data.count }
        let decoded = Int64(pixels.width) * Int64(pixels.height) * 4
        return Int(min(Int64(memoryByteLimit), max(Int64(data.count), decoded)))
    }

    private func prune(directory: URL) {
        let keys: [URLResourceKey] = [.contentModificationDateKey, .fileSizeKey, .isRegularFileKey]
        guard let files = try? FileManager.default.contentsOfDirectory(
            at: directory,
            includingPropertiesForKeys: keys,
            options: [.skipsHiddenFiles]
        ) else { return }
        let entries: [(url: URL, modified: Date, size: Int)] = files.compactMap { url in
            guard let values = try? url.resourceValues(forKeys: Set(keys)),
                  values.isRegularFile == true else { return nil }
            return (url, values.contentModificationDate ?? .distantPast, values.fileSize ?? 0)
        }
        var keptBytes = 0
        var kept = 0
        for entry in entries.sorted(by: { $0.modified > $1.modified }) {
            if kept < Self.diskFileLimit && keptBytes + entry.size <= Self.diskByteLimit {
                kept += 1
                keptBytes += entry.size
            } else {
                try? FileManager.default.removeItem(at: entry.url)
            }
        }
    }
}

#if DEBUG
extension MarbleStore {
    func presentTestWorkActivity(agentCount: Int) {
        let agents = [("Marble", "circle", 250), ("Engineer", "square", 144)]
        let states = agents.prefix(agentCount).enumerated().map { index, agent in
            MarbleWorkActivity.State(taskID: "fixture-work-\(index)", agentName: agent.0,
                                     glyph: agent.1, hue: agent.2, isEveryone: false,
                                     phase: .thinking, startedAt: .now)
        }
        workActivity.present(states, hostID: "fixture", canStart: true, streamIsLive: true)
    }

    /// In-memory fixture for XCUITest runs (`-MarbleUITestFixture`): a seeded
    /// host state and a timer that keeps "streaming" so scroll-follow and
    /// navigation can be exercised without any network. Debug builds only;
    /// release binaries must not contain this symbol.
    static func uiTestFixture() -> MarbleStore {
        let store = MarbleStore()
        store.client = nil
        let proof = ProcessInfo.processInfo.arguments.contains("-MarbleDesignProof")
        store.endpoint = proof
            ? URL(string: "https://wanazhar-oci.tailc2d6bf.ts.net").map { MarbleEndpoint(baseURL: $0, token: nil) }
            : nil
        store.needsToken = false
        store.resetChats()
        store.started = true
        store.connectionPaused = false
        store.onboarded = true
        store.loaded = true
        store.fixtureEveryoneSend = ProcessInfo.processInfo.arguments.contains("-MarbleUITestEveryoneSend")
        store.status.streamOpened()
        var state = MarbleState.empty
        let now = UInt64(Date().timeIntervalSince1970)
        let updates = [
            """
            I checked the release candidate on a clean install. The first launch lands in Chats, and opening the workspace restores the last conversation without fetching the entire history.

            Two things are still worth checking:
            - Return from Settings without saving a changed model.
            - Open a long reply and drag the keyboard down midway through reading.
            """,
            """
            The workspace report is ready. The import now validates the manifest before writing to disk, so a missing key leaves the previous configuration intact.

            To confirm that path locally:
            ```sh
            swift test --filter WorkspaceImportTests
            ```

            The migration is safe to retry. I’d leave the old snapshot in place until the next successful sync.
            """,
            """
            The three checks passed after I updated the fixture. I also reviewed the error path and made sure the retry button stays available after a timeout.

            Next I’ll test the handoff with a slower connection. That should tell us whether we need to keep the previous results on screen while the new request is running.
            """,
        ]
        state.conversations = (0..<200).map { index in
            MarbleConversation(
                id: "fixture-\(index)",
                title: proof && index == 0 ? "Release checklist" : "Fixture conversation \(index)",
                taskIds: ["task-\(index)"],
                updatedAt: now - UInt64(index * 60)
            )
        }
        state.transcript = (0..<300).map { index in
            MarbleEntry(
                conversationId: "fixture-0",
                kind: index.isMultiple(of: 2) ? "user" : "assistant",
                text: proof ? (index.isMultiple(of: 2)
                    ? "Can you check the release candidate?\n\nPlease note what you tested and flag anything we should verify on a physical device."
                    : updates[index % updates.count]) : "Fixture message \(index)",
                taskId: "task-0",
                at: now - UInt64((300 - index) * 5)
            )
        }
        // A second chat carries a short transcript so row-navigation tests
        // can assert its own messages appear, not conversation 0's.
        let fixtureDay = Calendar.current.startOfDay(for: Date())
        for index in 0..<3 {
            state.transcript.append(MarbleEntry(
                conversationId: "fixture-2", kind: index == 0 ? "user" : "assistant",
                text: "Fixture message \(index)", taskId: "task-2",
                at: UInt64(fixtureDay.addingTimeInterval(39_600 + Double(index * 420)).timeIntervalSince1970 * 1_000)
            ))
        }
        state.transcript.insert(
            MarbleEntry(conversationId: "fixture-0", kind: "reasoning",
                        text: "Working out the fixture reply step by step.",
                        taskId: "task-0", at: now - 10),
            at: 200
        )
        // A cancelled turn so the "Cancelled before replying" footnote shows.
        state.tasks.append(MarbleTask(
            id: "task-cancelled", conversationId: "fixture-0", status: "cancelled",
            owner: "agent", prompt: "a cancelled fixture turn", at: now - 5
        ))
        // Activity: one approval waiting, one running turn, recent decisions.
        state.tasks.append(MarbleTask(
            id: "task-0", conversationId: "fixture-0", status: "completed",
            owner: "agent", prompt: "Review the workspace documentation", at: now - 600
        ))
        state.approvals = [
            MarbleApproval(
                requestId: "req-fixture-1", callId: "call-1", tool: "glass.workspace.write",
                arguments: .object(["path": .string("Sources/App.swift"),
                                    "content": .string("""
                                        import SwiftUI

                                        @main
                                        struct WorkspaceApp: App {
                                            var body: some Scene {
                                                WindowGroup {
                                                    Text("Workspace ready — the full replacement is visible at the end")
                                                }
                                            }
                                        }
                                        """)]),
                conflict: nil
            )
        ]
        state.tasks.append(MarbleTask(
            id: "task-running", conversationId: "fixture-1", status: "running",
            owner: "agent", prompt: "renaming the fixture files", at: now - 30
        ))
        state.control = MarbleControl(
            profile: "workspace",
            paused: false,
            grants: [
                MarbleGrant(
                    id: "grant-1", tool: "glass.read",
                    pathPrefix: "", createdAt: now - 3600, uses: 12
                )
            ],
            deniedPaths: ["/private/keys"],
            ledger: [
                MarbleControlEntry(
                    at: now - 600, conversationId: "fixture-0", taskId: "task-0",
                    tool: "glass.read", path: "README.md", decision: "allowed",
                    reason: "read profile"
                ),
                MarbleControlEntry(
                    at: now - 300, conversationId: "fixture-0", taskId: "task-0",
                    tool: "glass.write", path: "/private/keys/x", decision: "denied",
                    reason: "off-limits folder"
                ),
            ],
            queue: [],
            profiles: [
                MarbleProfileOption(
                    id: "observe", label: "Read only",
                    description: "read the workspace", allowsWrites: false, prompts: false
                ),
                MarbleProfileOption(
                    id: "workspace", label: "Ask before changes",
                    description: "ask first", allowsWrites: true, prompts: true
                ),
                MarbleProfileOption(
                    id: "unattended", label: "Don't ask",
                    description: "act without asking", allowsWrites: true, prompts: false
                ),
            ]
        )
        state.memory = MarbleMemory(
            facts: [
                MarbleMemoryFact(
                    id: "fact-1", text: "The project builds with Swift 6.4.2.",
                    kind: "fact", createdAt: now - 7200, uses: 3
                )
            ],
            suggestions: [
                MarbleMemorySuggestion(
                    id: "sug-1", text: "Azhar prefers concise replies.",
                    kind: "preference", reason: "seen in three conversations"
                )
            ],
            count: 1, limit: nil
        )
        state.routines = MarbleRoutines(
            routines: [
                MarbleRoutine(
                    id: "routine-1", title: "Morning check",
                    prompt: "Summarise overnight builds",
                    schedule: .cron(expression: "30 9 * * *", timezone: "local"),
                    conversationId: nil, enabled: true, createdAt: now - 86400,
                    lastRunAt: now - 3600, nextRunAt: now + 50400, runs: 7,
                    lastTaskId: "task-9", lastStatus: "completed",
                    missedRuns: nil, missedLastGap: nil, catchUp: true
                ),
                MarbleRoutine(
                    id: "routine-2", title: "Frequent sweep",
                    prompt: "Sweep the fixture workspace",
                    schedule: .interval(everySeconds: 7_200, startAt: 0, endAt: 0),
                    conversationId: nil, enabled: false, createdAt: now - 172800,
                    lastRunAt: 0, nextRunAt: 0, runs: 0,
                    lastTaskId: "", lastStatus: "",
                    missedRuns: nil, missedLastGap: nil, catchUp: nil
                ),
            ],
            count: 2, limit: nil, enabled: 1,
            offsetMinutes: 0, quietHours: .off
        )
        // Two named marbles plus the default: the roster, the Everyone
        // timeline, and one ask between them, all without a network.
        state.prism = MarblePrism(
            marbles: [
                MarblePrismMarble(
                    id: "marble", name: "Marble", role: "The default assistant",
                    glyph: "circle", hue: 210, workspace: "", state: "idle",
                    conversationId: "", taskId: "", lastAt: 0, runs: 3,
                    lastError: "", persona: "", isDefault: true
                ),
                MarblePrismMarble(
                    id: "m-ada", name: "Ada", role: proof ? "Engineer" : "",
                    glyph: "star", hue: 45, workspace: "", state: "idle",
                    conversationId: "fixture-ada", taskId: "", lastAt: 0, runs: 2,
                    lastError: "",
                    persona: "Warm and encouraging; celebrates progress and explains things simply.",
                    isDefault: false
                ),
                MarblePrismMarble(
                    id: "m-ben", name: "Ben", role: proof ? "Reviewer" : "",
                    glyph: "hex", hue: 145, workspace: "", state: "working",
                    conversationId: "fixture-ben", taskId: "task-ben-1", lastAt: 0,
                    runs: 5, lastError: "",
                    persona: "Careful and methodical; checks work twice and says what it verified.",
                    isDefault: false
                ),
            ],
            limit: 8, swarms: 0, dispatched: 4, working: 1, engine: true
        )
        state.prism?.marbles[1].card = .init(
            voice: "Warm", model: "Fixture model",
            tools: .init(native: ["web_search", "web_fetch"], allowed: ["glass.workspace.read", "glass.workspace.search"]),
            inEveryone: true
        )
        state.tasks.append(MarbleTask(
            id: "task-ben-1", conversationId: "fixture-ben", status: "running",
            owner: "prism", prompt: "checking the fixture tests", at: now - 20
        ))
        state.conversations.append(MarbleConversation(
            id: "everyone", title: "Everyone",
            taskIds: [], updatedAt: now
        ))
        state.transcript.append(contentsOf: [
            MarbleEntry(
                conversationId: "everyone", kind: "user",
                text: "@Ada can you look at the failing tests?",
                taskId: "", at: now - 40, speaker: "user", speakerName: "You"
            ),
            MarbleEntry(
                conversationId: "everyone", kind: "handoff",
                text: "Ada asked Ben to check the failing tests.",
                taskId: "task-ada-1", at: now - 35,
                speaker: "m-ada", speakerName: "Ada",
                handoff: MarbleHandoff(
                    from: "m-ada", fromName: "Ada", to: "m-ben", toName: "Ben",
                    instruction: "check the failing tests",
                    status: "asked", summary: ""
                )
            ),
            MarbleEntry(
                conversationId: "everyone", kind: "handoff",
                text: "Ben finished: three tests were flaky; I re-ran them.",
                taskId: "task-ada-1", at: now - 30,
                speaker: "m-ada", speakerName: "Ada",
                handoff: MarbleHandoff(
                    from: "m-ada", fromName: "Ada", to: "m-ben", toName: "Ben",
                    instruction: "check the failing tests",
                    status: "finished",
                    summary: "three tests were flaky; I re-ran them"
                )
            ),
            MarbleEntry(
                conversationId: "everyone", kind: "assistant",
                text: "Ben checked the fixture tests — three were flaky and are re-running now.",
                taskId: "task-ada-1", at: now - 28,
                speaker: "m-ada", speakerName: "Ada"
            ),
        ])
        state.transcript.append(contentsOf: [
            MarbleEntry(
                conversationId: "fixture-ada", kind: "user",
                text: "hello Ada", taskId: "task-ada-0", at: now - 50,
                speaker: "user", speakerName: "You"
            ),
            MarbleEntry(
                conversationId: "fixture-ada", kind: "assistant",
                text: "Hello! Lovely to meet you — what shall we work on?",
                taskId: "task-ada-0", at: now - 48,
                speaker: "m-ada", speakerName: "Ada"
            ),
        ])
        state.transcript += (0..<60).map { index in
            var entry = MarbleEntry(conversationId: everyoneConversationId, kind: "assistant",
                                    text: proof ? updates[index % updates.count] : "Everyone history row \(index)",
                                    taskId: "everyone-fixture-\(index)",
                                    at: now - UInt64(120 - index), speaker: "m-ada", speakerName: "Ada")
            entry.serverID = "everyone-fixture-entry-\(index)"
            return entry
        }
        if ProcessInfo.processInfo.arguments.contains("-MarbleUITestDelayedEveryone") {
            store.fixturePendingEveryone = state.transcript(for: everyoneConversationId)
            state.transcript.removeAll { $0.conversationId == everyoneConversationId }
        }
        store.fixtureThreads = [:]
        if ProcessInfo.processInfo.arguments.contains("-MarbleUITestGroupChat") {
            let fields: [String: Any] = [
                "id": "fixture-group", "conversation_id": marbleGroupConversationId, "parent_entry_id": "",
                "title": "Fixture group chat", "reply_count": 0, "last_activity_at": now,
                "created_at": now,
                "group": ["members": ["m-ada", "m-ben"], "goal": "", "doneWhen": "", "closed": false, "suggestions": []]
            ]
            if let data = try? JSONSerialization.data(withJSONObject: fields),
               let thread = try? JSONDecoder().decode(MarbleThread.self, from: data) {
                store.fixtureThreads?[thread.id] = MarbleThreadPage(thread: thread, entries: [])
            }
        }
        for count in [2, 60] {
            let id = "fixture-thread-\(count)"
            let parentId = "\(id)-parent"
            let fields: [String: Any] = [
                "id": id, "conversation_id": everyoneConversationId, "parent_entry_id": parentId,
                "parent_preview": proof ? (count == 60 ? "Workspace release review" : "Check the failing tests and report back") : "Thread with \(count) fixture replies",
                "reply_count": count,
                "last_activity_at": now - UInt64(60 - count), "created_at": now - 120
            ]
            if let data = try? JSONSerialization.data(withJSONObject: fields),
               let thread = try? JSONDecoder().decode(MarbleThread.self, from: data) {
                let rows = (0...count).map { index in
                    var entry = MarbleEntry(conversationId: everyoneConversationId, kind: "assistant",
                                            text: proof ? updates[index % updates.count] : "Thread \(count) history row \(index)",
                                            taskId: "\(id)-\(index)",
                                            at: now - UInt64(60 - index))
                    entry.serverID = index == 0 ? parentId : "\(id)-entry-\(index)"
                    return entry
                }
                store.fixtureThreads?[id] = MarbleThreadPage(thread: thread, entries: rows)
            }
        }
        if ProcessInfo.processInfo.arguments.contains("-MarbleMissedCompletionFixture") {
            let id = "fixture-missed-event"
            let parentId = "\(id)-parent"
            let fields: [String: Any] = [
                "id": id, "conversation_id": everyoneConversationId, "parent_entry_id": parentId,
                "parent_preview": "Check the failing tests", "title": "Check the failing tests and report what changed",
                "reply_count": 1, "last_activity_at": now, "created_at": now,
                "group": ["members": ["m-ben"], "goal": "", "doneWhen": "", "closed": false, "suggestions": []]
            ]
            if let data = try? JSONSerialization.data(withJSONObject: fields),
               let thread = try? JSONDecoder().decode(MarbleThread.self, from: data) {
                var entry = MarbleEntry(conversationId: everyoneConversationId, kind: "user",
                                        text: "Check the failing tests and report back.", taskId: "", at: now * 1000)
                entry.serverID = parentId
                entry.routing = .init(mode: "named", names: ["Ben"])
                let status = MarbleEntry(conversationId: everyoneConversationId, kind: "system",
                                         text: "Checking the workspace", taskId: id, at: now * 1000 + 1)
                let reasoning = MarbleEntry(conversationId: everyoneConversationId, kind: "reasoning",
                                            text: "Re-run the three flaky tests first.", taskId: id, at: now * 1000 + 2,
                                            speaker: "m-ben", speakerName: "Ben")
                let tool = MarbleEntry(conversationId: everyoneConversationId, kind: "tool",
                                       text: "glass.workspace.read · Tests/AppTests.swift · running",
                                       taskId: id, at: now * 1000 + 3)
                store.fixtureThreads?[id] = MarbleThreadPage(thread: thread, entries: [entry, status, reasoning, tool])
                store.everyoneThreadList = [thread]
                state.tasks.append(MarbleTask(id: id, conversationId: "everyone-session-\(id)__m-ben",
                                              status: "running", owner: "prism", prompt: entry.text, at: now,
                                              marbleId: "m-ben"))
            }
        }
        if ProcessInfo.processInfo.arguments.contains("-MarbleUITestActivityIdle") {
            state.tasks = []
            state.control?.ledger = []
            state.approvals = []
            state.memory?.suggestions = []
        }
        if ProcessInfo.processInfo.arguments.contains("-MarbleUITestActivityNoApprovals") {
            state.approvals = []
        }
        store.state = state
        // The long chat keeps emitting text so streaming-follow behavior is testable.
        if !ProcessInfo.processInfo.arguments.contains("-MarbleFixturePauseStreaming") {
            Task { @MainActor [weak store] in
                var tick = 0
                while !Task.isCancelled {
                    try? await Task.sleep(for: .milliseconds(400))
                    guard let store else { return }
                    tick += 1
                    store.live["fixture-0", default: LiveBuffers()].text =
                        "Streaming fixture reply \(tick) " + String(repeating: "…", count: tick % 40)
                    store.syncLive()
                }
            }
        }
        return store
    }
}
#endif
