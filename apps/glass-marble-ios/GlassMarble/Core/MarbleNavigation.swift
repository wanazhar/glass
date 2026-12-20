import Foundation

/// Root-level navigation state for the iOS app: which tab is active and what
/// the Chats stack shows. Kept in Core as a pure value type so every rule —
/// "refresh never navigates", "launch lands on the list", "deleting pops
/// back" — is testable on Linux and impossible for a state refresh to violate.
public enum MarbleTab: String, Sendable, CaseIterable {
    /// The shared chat where every Marble can answer.
    case everyone
    /// The roster: every marble, its chat, and its info.
    case marbles
    case activity
    /// Connection, preferences, and data.
    case settings
}

/// One destination inside a tab's own NavigationStack. The Marbles stack
/// holds marble screens and the default assistant's chats; the Everyone
/// stack only needs a marble's info card when an avatar is tapped.
public enum ChatRoute: Hashable, Sendable {
    /// The shared Everyone live timeline.
    case everyoneLive
    /// All DMs for a specific agent.
    case agentChats(String)
    case threadInbox(String)
    case thread(String)
    case find(String)
    case searchHit(conversationId: String, threadId: String?, entryId: String?)
    /// A not-yet-created conversation. It gains a real id on the first send.
    case draft
    case conversation(String)
    /// One marble's dedicated chat (`marble:<id>` keeps its own engine chat).
    case marbleChat(String)
    /// The default assistant's chats list — its "chat" is every conversation.
    case marbleChats
    case archivedChats
    /// A marble's info screen: personality, look, memory, what it can do.
    case marbleInfo(String)
}

public struct MarbleNeedsYouTarget: Equatable, Sendable {
    public var conversationId: String
    public var approvalId: String
    public var threadId: String?

    public init(conversationId: String, approvalId: String, threadId: String? = nil) {
        self.conversationId = conversationId
        self.approvalId = approvalId
        self.threadId = threadId?.isEmpty == false ? threadId : nil
    }
}

public enum MarbleNeedsYouLink {
    public static let scheme = "glassmarble"

    public static func url(conversationId: String, approvalId: String, threadId: String? = nil) -> URL? {
        var components = URLComponents()
        components.scheme = scheme
        components.host = "needs-you"
        var queryItems = [URLQueryItem(name: "conversation", value: conversationId)]
        if let threadId, !threadId.isEmpty {
            queryItems.append(URLQueryItem(name: "thread", value: threadId))
        }
        queryItems.append(URLQueryItem(name: "card", value: approvalId))
        components.queryItems = queryItems
        return components.url
    }

    public static func target(from url: URL) -> MarbleNeedsYouTarget? {
        guard url.scheme == scheme, url.host == "needs-you",
              let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return nil }
        let queryItems = components.queryItems ?? []
        guard let conversationId = queryItems.first(where: { $0.name == "conversation" })?.value
                ?? queryItems.first(where: { $0.name == "conversationId" })?.value,
              !conversationId.isEmpty,
              let approvalId = queryItems.first(where: { $0.name == "card" })?.value
                ?? queryItems.first(where: { $0.name == "approvalId" })?.value,
              !approvalId.isEmpty else { return nil }
        let threadId = queryItems.first(where: { $0.name == "thread" })?.value
            ?? queryItems.first(where: { $0.name == "threadId" })?.value
        return MarbleNeedsYouTarget(conversationId: conversationId, approvalId: approvalId, threadId: threadId)
    }
}

public struct MarbleNavigation: Sendable, Equatable {
    public private(set) var tab: MarbleTab = .everyone
    /// The Agents stack's path; empty means the agent configuration list is on top.
    public internal(set) var chatPath: [ChatRoute] = []
    /// The Chats stack's path; empty means the Chats hub is on top.
    public internal(set) var everyonePath: [ChatRoute] = []
    /// What the chat on screen should load; nil for a draft or marble screen.
    public var viewingConversationId: String? {
        let active = tab == .everyone ? everyonePath : chatPath
        return active.last.flatMap { route in
            if case let .conversation(id) = route { return id }
            return nil
        }
    }

    /// Visible chat for foreground notifications. Inactive tabs can retain
    /// their paths even while another screen is on top.
    func visibleChat(namedConversation: (String) -> String?) -> String? {
        switch activeChatRoute {
        case .everyoneLive: return everyoneConversationId
        case .marbleChat(let id): return namedConversation(id)
        case .conversation(let id), .searchHit(let id, nil, _): return id
        default: return nil
        }
    }

    func visibleTranscriptConversation(
        namedConversation: (String) -> String?,
        threadConversation: (String) -> String?
    ) -> String? {
        switch activeChatRoute {
        case .everyoneLive: return everyoneConversationId
        case .marbleChat(let id): return namedConversation(id)
        case .conversation(let id): return id
        case .searchHit(let id, nil, _): return id
        case .thread(let id), .searchHit(_, let id?, _): return threadConversation(id)
        default: return nil
        }
    }

    var visibleThreadId: String? {
        switch activeChatRoute {
        case .thread(let id), .searchHit(_, let id?, _): return id
        default: return nil
        }
    }

    private var activeChatRoute: ChatRoute? {
        switch tab {
        case .everyone: return everyonePath.last
        case .marbles: return chatPath.last
        case .activity, .settings: return nil
        }
    }
    /// Set by the scene when a notification launch arrives before the view
    /// exists; the Chats tab drains it on first appearance.
    public private(set) var pendingOpen: String?
    public private(set) var pendingNeedsYou: MarbleNeedsYouTarget?

    /// Cold start lands on Chats.
    public mutating func launch() {
        tab = .everyone
        chatPath = []
        everyonePath = []
    }

    public mutating func selectTab(_ newTab: MarbleTab) {
        tab = newTab
    }

    mutating func openThread(_ id: String) {
        if tab == .everyone {
            everyonePath.append(.thread(id))
        } else {
            chatPath.append(.thread(id))
        }
    }

    /// A list row or transcript-search hit; replaces any draft on top.
    public mutating func openConversation(_ id: String) {
        tab = .everyone
        let route: ChatRoute = id == everyoneConversationId || id.hasPrefix("everyone-session-")
            ? .everyoneLive
            : .conversation(id)
        if case .draft = everyonePath.last {
            everyonePath[everyonePath.count - 1] = route
        } else {
            everyonePath.append(route)
        }
    }

    /// The toolbar's compose button pushes a draft chat.
    public mutating func newChat() {
        tab = .everyone
        openNewChat(nil)
    }

    /// Compose from the current inbox and return there on Back.
    mutating func openNewChat(_ id: String?) {
        let route = id.map(ChatRoute.conversation) ?? .draft
        switch tab {
        case .everyone:
            if everyonePath.last != route { everyonePath.append(route) }
        case .marbles:
            if chatPath.last != route { chatPath.append(route) }
        case .activity, .settings:
            tab = .everyone
            if everyonePath.last != route { everyonePath.append(route) }
        }
    }

    mutating func openNewAgentChat(_ chat: MarbleConversation, agentId: String) {
        guard (chat.marbleId ?? "marble") == agentId else { return }
        openNewChat(chat.id)
    }

    /// Open a marble's DM inside Chats.
    public mutating func openMarble(_ id: String) {
        tab = .everyone
        everyonePath.append(id == "marble" ? .marbleChats : .marbleChat(id))
    }

    /// A marble's configuration screen, from Agents or a chat avatar.
    public mutating func openMarbleInfo(_ id: String, fromEveryone: Bool = false) {
        if fromEveryone {
            tab = .everyone
            everyonePath.append(.marbleInfo(id))
        } else {
            tab = .marbles
            chatPath.append(.marbleInfo(id))
        }
    }

    /// The first send resolved the draft into a real conversation.
    public mutating func draftResolved(_ id: String) {
        if tab == .everyone, case .draft = everyonePath.last {
            everyonePath[everyonePath.count - 1] = .conversation(id)
            return
        }
        guard case .draft = chatPath.last else { return }
        chatPath[chatPath.count - 1] = .conversation(id)
    }

    public mutating func back() {
        if tab == .everyone, !everyonePath.isEmpty {
            everyonePath.removeLast()
        } else if !chatPath.isEmpty {
            chatPath.removeLast()
        }
    }

    /// Remove every path to the deleted conversation, including destinations
    /// pushed from it and search results on the other tab.
    public mutating func deleted(_ id: String) {
        func belongsToConversation(_ route: ChatRoute) -> Bool {
            switch route {
            case .conversation(let existing), .threadInbox(let existing), .find(let existing), .searchHit(let existing, _, _):
                return existing == id
            default:
                return false
            }
        }
        if let index = chatPath.firstIndex(where: belongsToConversation) {
            chatPath.removeSubrange(index...)
        }
        if let index = everyonePath.firstIndex(where: belongsToConversation) {
            everyonePath.removeSubrange(index...)
        }
        if pendingOpen == id { pendingOpen = nil }
        if pendingNeedsYou?.conversationId == id { pendingNeedsYou = nil }
    }

    /// A notification tap takes the person straight to that chat in Chats.
    public mutating func notificationTapped(_ id: String) {
        tab = .everyone
        if id == everyoneConversationId || id.hasPrefix("everyone-session-") {
            everyonePath = [.everyoneLive]
            return
        }
        everyonePath = [.conversation(id)]
    }

    public mutating func openNeedsYou(_ target: MarbleNeedsYouTarget) {
        if let threadId = target.threadId, !threadId.isEmpty {
            tab = .everyone
            everyonePath = [.thread(threadId)]
        } else {
            notificationTapped(target.conversationId)
        }
        pendingNeedsYou = target
    }

    func suppressesNeedsYouQuestionSheet(ticket: String, conversationId: String?) -> Bool {
        guard let target = pendingNeedsYou,
              target.approvalId == ticket,
              target.conversationId == conversationId else { return false }
        return true
    }

    public mutating func clearPendingNeedsYou() {
        pendingNeedsYou = nil
    }

    /// A launch-time notification target, queued until the view exists.
    public mutating func queuePendingOpen(_ id: String) {
        pendingOpen = id
    }

    public mutating func drainPendingOpen() -> String? {
        defer { pendingOpen = nil }
        return pendingOpen
    }

    /// State refreshes are data, not navigation. Explicitly a no-op so a poll
    /// can never re-push a chat the person just left.
    public mutating func refreshed() {}

    public mutating func signOut() {
        tab = .everyone
        chatPath = []
        everyonePath = []
        pendingOpen = nil
        pendingNeedsYou = nil
    }
}

/// Whether the transcript should keep following new output. Once the person
/// scrolls away from the bottom the transcript must not yank them back; a
/// "Jump to latest" affordance takes over until they return near the end.
public struct MarbleScrollFollow: Sendable, Equatable {
    /// Distance from the bottom (points) that still counts as "at the end".
    public var snapThreshold: Double
    public private(set) var following = true
    private var atBottom = true

    public init(snapThreshold: Double = 12) {
        self.snapThreshold = snapThreshold
    }

    /// The person moved the scroll position; only their movement re-arms or
    /// disarms following.
    public mutating func userMoved(distanceFromBottom: Double) {
        layoutMoved(distanceFromBottom: distanceFromBottom)
        following = distanceFromBottom <= snapThreshold
    }

    /// Layout can reach the bottom by shrinking history or growing the
    /// viewport, even when the reader hasn't moved the scroll position.
    public mutating func layoutMoved(distanceFromBottom: Double) {
        atBottom = distanceFromBottom <= 1
    }

    public var showJumpButton: Bool { !following && !atBottom }

    static func needsOutgoingReveal(rowY: Double?, visibleTopY: Double) -> Bool {
        rowY.map { $0 < visibleTopY } ?? true
    }

    mutating func pauseFollowing() { following = false }

    /// Tapping the button re-arms following and scrolls.
    public mutating func jumpToLatest() {
        following = true
    }
}

/// Anchors a transcript row before prepending older history so the reader's
/// viewport stays on the same line, including when one tall reply spans the
/// entire viewport.
public struct MarblePrependAnchor: Sendable, Equatable {
    public let id: String
    public let rowY: Double
    public let offset: Double
    public let passes: Int

    public init(id: String, rowY: Double, offset: Double, passes: Int = 0) {
        self.id = id
        self.rowY = rowY
        self.offset = offset
        self.passes = passes
    }

    public static func capture(rowPositions: [String: Double], contentY: Double) -> Self? {
        let spanning = rowPositions
            .filter { $0.value <= contentY }
            .max { $0.value < $1.value }
        let chosen = spanning ?? rowPositions.min { $0.value < $1.value }
        guard let row = chosen else { return nil }
        return Self(id: row.key, rowY: row.value, offset: contentY)
    }

    public func restoredOffset(for updatedRowY: Double) -> (targetY: Double, next: Self)? {
        guard passes < 3 else { return nil }
        let delta = updatedRowY - rowY
        guard delta > 0.5 else { return nil }
        let targetY = max(0, offset + delta)
        return (targetY, Self(id: id, rowY: updatedRowY, offset: targetY, passes: passes + 1))
    }
}
