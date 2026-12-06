import Foundation

/// New thread/search routes use snake_case. Accept camelCase replies too,
/// matching the rest of the host's transcript format.
struct MarbleThreadKey: CodingKey {
    var stringValue: String
    var intValue: Int? { nil }

    init(_ value: String) { stringValue = value }
    init?(stringValue: String) { self.init(stringValue) }
    init?(intValue: Int) { return nil }
}

extension KeyedDecodingContainer<MarbleThreadKey> {
    func optional<T: Decodable>(_ key: String, _ alias: String? = nil) throws -> T? {
        if let value = try decodeIfPresent(T.self, forKey: .init(key)) { return value }
        guard let alias else { return nil }
        return try decodeIfPresent(T.self, forKey: .init(alias))
    }

    func required<T: Decodable>(_ key: String, _ alias: String? = nil) throws -> T {
        if let value: T = try optional(key, alias) { return value }
        return try decode(T.self, forKey: .init(key))
    }
}

struct MarbleThreadSummary: Codable, Hashable, Sendable {
    let id: String
    let replyCount: Int
    let lastActivityAt: UInt64

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: MarbleThreadKey.self)
        id = try values.required("id")
        replyCount = try values.required("reply_count", "replyCount")
        lastActivityAt = try values.required("last_activity_at", "lastActivityAt")
    }

    /// A thread whose answer went to the main chat keeps only the working steps.
    var replyLabel: String {
        switch replyCount {
        case 0: "Working steps"
        case 1: "1 reply"
        default: "\(replyCount) replies"
        }
    }
}

let marbleGroupConversationId = "group-chats"

struct MarbleGroupThread: Codable, Hashable, Sendable {
    struct Suggestion: Codable, Hashable, Identifiable, Sendable {
        let agentId: String
        let suggestedBy: String
        var id: String { agentId }
    }

    var members: [String]
    var goal = ""
    var doneWhen = ""
    var closed = false
    var suggestions: [Suggestion] = []
}

struct MarbleThread: Codable, Identifiable, Hashable, Sendable {
    let summary: MarbleThreadSummary
    let conversationId: String
    let parentEntryId: String
    let parentPreview: String
    let parentSender: String
    let createdAt: UInt64
    let participants: [String]
    let title: String
    let archived: Bool
    let group: MarbleGroupThread?

    var id: String { summary.id }

    init(from decoder: Decoder) throws {
        summary = try MarbleThreadSummary(from: decoder)
        let values = try decoder.container(keyedBy: MarbleThreadKey.self)
        conversationId = try values.required("conversation_id", "conversationId")
        parentEntryId = try values.required("parent_entry_id", "parentEntryId")
        parentPreview = try values.optional("parent_preview", "parentPreview") ?? ""
        parentSender = try values.optional("parent_sender", "parentSender") ?? ""
        createdAt = try values.required("created_at", "createdAt")
        participants = try values.optional("participants") ?? []
        title = try values.optional("title") ?? ""
        archived = try values.optional("archived") ?? false
        group = try values.optional("group")
    }

    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: MarbleThreadKey.self)
        try values.encode(id, forKey: .init("id"))
        try values.encode(summary.replyCount, forKey: .init("replyCount"))
        try values.encode(summary.lastActivityAt, forKey: .init("lastActivityAt"))
        try values.encode(conversationId, forKey: .init("conversationId"))
        try values.encode(parentEntryId, forKey: .init("parentEntryId"))
        try values.encode(parentPreview, forKey: .init("parentPreview"))
        try values.encode(parentSender, forKey: .init("parentSender"))
        try values.encode(createdAt, forKey: .init("createdAt"))
        try values.encode(participants, forKey: .init("participants"))
        try values.encode(title, forKey: .init("title"))
        try values.encode(archived, forKey: .init("archived"))
        try values.encodeIfPresent(group, forKey: .init("group"))
    }
}

struct MarbleThreadPage: Codable, Equatable {
    let thread: MarbleThread
    var entries: [MarbleEntry]
    var hasMore: Bool? = nil
    var nextBefore: String? = nil
}

struct MarbleSearchResult: Decodable, Identifiable, Hashable, Sendable {
    let id: String
    let entryId: String?
    let conversationId: String
    let threadId: String?
    let sender: String
    let createdAt: UInt64
    let snippet: String
    let matchRanges: [[Int]]

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: MarbleThreadKey.self)
        let entryId: String = try values.required("entry_id", "entryId")
        self.id = entryId
        self.entryId = entryId
        conversationId = try values.required("conversation_id", "conversationId")
        threadId = try values.optional("thread_id", "threadId")
        sender = try values.optional("sender") ?? ""
        createdAt = try values.required("created_at", "createdAt")
        snippet = try values.required("snippet")
        matchRanges = try values.optional("match_ranges", "matchRanges") ?? []
    }

    init(legacy hit: MarbleSearchHit) {
        id = hit.id
        entryId = nil
        conversationId = hit.conversationId
        threadId = nil
        sender = hit.kind == "user" ? "You" : hit.title
        createdAt = hit.at
        snippet = hit.text
        matchRanges = []
    }

    /// Offsets from the host are UTF-8 byte offsets in the returned snippet.
    /// Ignore malformed or overlapping ranges without losing the snippet.
    var highlights: [Range<String.Index>] {
        var ranges: [Range<String.Index>] = []
        for pair in matchRanges.sorted(by: { ($0.first ?? 0) < ($1.first ?? 0) }) {
            guard pair.count == 2, pair[0] >= 0, pair[1] > 0,
                  let start = snippet.utf8.index(snippet.utf8.startIndex, offsetBy: pair[0], limitedBy: snippet.utf8.endIndex),
                  let end = snippet.utf8.index(start, offsetBy: pair[1], limitedBy: snippet.utf8.endIndex),
                  let lower = String.Index(start, within: snippet), let upper = String.Index(end, within: snippet),
                  ranges.last.map({ $0.upperBound <= lower }) ?? true else { continue }
            ranges.append(lower..<upper)
        }
        return ranges
    }
}
