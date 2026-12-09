import Foundation

struct MarbleDetectedLink: Equatable {
    var title: String?
    var url: String
}

struct MarbleLinkPreview: Decodable, Equatable {
    var url: String
    var title: String?
    var siteName: String?
    var imageAttachmentId: String?
}

enum MarbleAttachmentPresentation {
    static func gridColumnCount(_ count: Int) -> Int {
        count > 1 ? 2 : 1
    }

    static func fileType(name: String, mediaType: String) -> String {
        if mediaType.hasPrefix("video/") { return "Video" }
        if mediaType.hasPrefix("image/") { return "Image" }
        let ext = (name as NSString).pathExtension
        return ext.isEmpty ? "File" : ext.uppercased()
    }

    static func fileSize(_ bytes: UInt64) -> String {
        guard bytes >= 1_024 else { return "\(bytes) B" }
        let units = ["KB", "MB", "GB"]
        var value = Double(bytes)
        for unit in units {
            value /= 1_024
            if value < 1_024 || unit == units.last {
                return value >= 10
                    ? "\(Int(value.rounded())) \(unit)"
                    : String(format: "%.1f %@", value, unit)
            }
        }
        return "\(bytes) B"
    }

    static func chipText(name: String, mediaType: String, sizeBytes: UInt64) -> String {
        "\(name), \(fileType(name: name, mediaType: mediaType)), \(fileSize(sizeBytes))"
    }
}

enum MarbleOutputPresentation {
    static let previewLimit = 8_000

    static func isCapped(_ text: String, limit: Int = previewLimit) -> Bool {
        text.count > max(0, limit)
    }

    static func preview(_ text: String, limit: Int = previewLimit) -> String {
        guard isCapped(text, limit: limit) else { return text }
        return String(text.prefix(max(0, limit)))
    }

    static func links(in text: String) -> [MarbleDetectedLink] {
        var links: [(offset: Int, link: MarbleDetectedLink)] = []
        var explicitRanges: [Range<String.Index>] = []
        var cursor = text.startIndex

        while let open = text[cursor...].firstIndex(of: "[") {
            guard let labelEnd = text[open...].firstIndex(of: "]") else { break }
            let openingParen = text.index(after: labelEnd)
            guard openingParen < text.endIndex, text[openingParen] == "(" else {
                cursor = text.index(after: open)
                continue
            }
            let destinationStart = text.index(after: openingParen)
            var index = destinationStart
            var depth = 0
            var closingParen: String.Index?
            while index < text.endIndex {
                let character = text[index]
                if character.isWhitespace { break }
                if character == "(" { depth += 1 }
                if character == ")" {
                    if depth == 0 {
                        closingParen = index
                        break
                    }
                    depth -= 1
                }
                index = text.index(after: index)
            }
            guard let closingParen else {
                cursor = text.index(after: open)
                continue
            }
            let destination = String(text[destinationStart..<closingParen])
            if let url = httpURL(destination) {
                let end = text.index(after: closingParen)
                explicitRanges.append(open..<end)
                links.append((
                    text.distance(from: text.startIndex, to: open),
                    MarbleDetectedLink(title: String(text[text.index(after: open)..<labelEnd]), url: url.absoluteString)
                ))
                cursor = end
            } else {
                cursor = text.index(after: open)
            }
        }

        cursor = text.startIndex
        while let scheme = text.range(of: #"https?://"#, options: .regularExpression, range: cursor..<text.endIndex) {
            let start = scheme.lowerBound
            if let explicit = explicitRanges.first(where: { $0.contains(start) }) {
                cursor = explicit.upperBound
                continue
            }
            var end = scheme.upperBound
            var depth = 0
            while end < text.endIndex {
                let character = text[end]
                if character.isWhitespace || character == "<" || character == ">" || character == "\"" {
                    break
                }
                if character == "(" { depth += 1 }
                if character == ")" {
                    if depth == 0 { break }
                    depth -= 1
                }
                end = text.index(after: end)
            }
            var raw = String(text[start..<end])
            while let last = raw.last, ".,;:!?".contains(last) { raw.removeLast() }
            if let url = httpURL(raw) {
                links.append((
                    text.distance(from: text.startIndex, to: start),
                    MarbleDetectedLink(title: nil, url: url.absoluteString)
                ))
            }
            cursor = end > start ? end : text.index(after: start)
        }
        return links.sorted { $0.offset < $1.offset }.map(\.link)
    }

    private static func httpURL(_ value: String) -> URL? {
        guard let url = URL(string: value), ["http", "https"].contains(url.scheme?.lowercased() ?? ""),
              url.host != nil else { return nil }
        return url
    }
}

struct MarbleChatSwitcherFilter: Identifiable, Equatable {
    var id: String
    var title: String
}

enum MarbleChatSwitcher {
    static func filters(
        for conversations: [MarbleConversation],
        ownerNames: [String: String]
    ) -> [MarbleChatSwitcherFilter] {
        var groups: [String: String] = [:]
        for conversation in conversations {
            for membership in memberships(for: conversation, ownerNames: ownerNames) {
                groups[membership.id] = membership.title
            }
        }
        return [.init(id: "all", title: "All")]
            + groups.keys.sorted { (groups[$0] ?? $0).localizedCaseInsensitiveCompare(groups[$1] ?? $1) == .orderedAscending }
                .map { MarbleChatSwitcherFilter(id: $0, title: groups[$0] ?? $0) }
    }

    static func filtered(
        _ conversations: [MarbleConversation],
        by filterID: String,
        ownerNames: [String: String]
    ) -> [MarbleConversation] {
        guard filterID != "all" else { return conversations }
        return conversations.filter {
            memberships(for: $0, ownerNames: ownerNames).contains { $0.id == filterID }
        }
    }

    private static func memberships(
        for conversation: MarbleConversation,
        ownerNames: [String: String]
    ) -> [MarbleChatSwitcherFilter] {
        var result: [MarbleChatSwitcherFilter] = []
        if let id = conversation.groupId, !id.isEmpty {
            result.append(.init(id: "group:\(id)", title: conversation.groupName?.isEmpty == false ? conversation.groupName! : "Group"))
        }
        if let id = conversation.projectId, !id.isEmpty {
            result.append(.init(id: "project:\(id)", title: conversation.projectName?.isEmpty == false ? conversation.projectName! : "Project"))
        }
        if result.isEmpty {
            let owner = conversation.marbleId ?? "marble"
            result.append(.init(id: "owner:\(owner)", title: ownerNames[owner] ?? "Chats"))
        }
        return result
    }
}

enum MarbleOpenChats {
    static func decode(_ storedValue: String) -> [String]? {
        guard !storedValue.isEmpty else { return nil }
        guard let data = storedValue.data(using: .utf8),
              let ids = try? JSONDecoder().decode([String].self, from: data) else { return [] }
        return ids
    }

    static func encode(_ ids: [String]) -> String {
        guard let data = try? JSONEncoder().encode(ids),
              let value = String(data: data, encoding: .utf8) else { return "[]" }
        return value
    }

    static func orderedIDs(stored: [String]?, conversations: [MarbleConversation]) -> [String] {
        let available = conversations
            .filter { $0.archived != true && !$0.isInternalSession }
            .sorted { $0.updatedAt > $1.updatedAt }
        guard let stored else { return available.map(\.id) }
        let availableIDs = Set(available.map(\.id))
        var seen: Set<String> = []
        return stored.filter { availableIDs.contains($0) && seen.insert($0).inserted }
    }

    static func opened(_ id: String, among ids: [String]) -> [String] {
        var seen: Set<String> = []
        let remaining = ids.filter { !$0.isEmpty && $0 != id && seen.insert($0).inserted }
        guard !id.isEmpty else { return remaining }
        return [id] + remaining
    }

    static func closed(_ id: String, from ids: [String]) -> [String] {
        ids.filter { $0 != id }
    }
}

enum MarbleReasoningPresentation {
    static func combine(_ parts: [String]) -> String {
        var seen: Set<String> = []
        return parts
            .flatMap { $0.components(separatedBy: "\n\n") }
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty && seen.insert($0.lowercased()).inserted }
            .joined(separator: "\n\n")
    }

    static func title(duration: TimeInterval?) -> String {
        guard let duration else { return "Thought" }
        let seconds = max(0, Int(duration))
        if seconds < 60 { return "Thought for \(seconds)s" }
        return "Thought for \(seconds / 60)m \(seconds % 60)s"
    }
}

enum MarbleCodeTokenKind: Equatable {
    case plain
    case keyword
    case string
    case comment
    case number
}

struct MarbleCodeToken: Equatable {
    var text: String
    var kind: MarbleCodeTokenKind
}

enum MarbleCodeHighlight {
    private static let keywords: Set<String> = [
        "async", "await", "break", "case", "class", "const", "continue", "def", "do",
        "else", "enum", "export", "false", "for", "func", "function", "if", "import",
        "in", "let", "match", "nil", "null", "private", "public", "return", "self",
        "static", "struct", "switch", "throw", "true", "try", "var", "while"
    ]

    static func tokens(in source: String) -> [MarbleCodeToken] {
        let pattern = #"(?m)(//[^\n]*|#[^\n]*)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')|(\b\d+(?:\.\d+)?\b)|([A-Za-z_][A-Za-z_0-9]*)"#
        guard let expression = try? NSRegularExpression(pattern: pattern) else {
            return source.isEmpty ? [] : [.init(text: source, kind: .plain)]
        }
        let nsSource = source as NSString
        var result: [MarbleCodeToken] = []
        var cursor = 0
        for match in expression.matches(in: source, range: NSRange(location: 0, length: nsSource.length)) {
            if match.range.location > cursor {
                result.append(.init(text: nsSource.substring(with: NSRange(location: cursor, length: match.range.location - cursor)),
                                    kind: .plain))
            }
            let text = nsSource.substring(with: match.range)
            let kind: MarbleCodeTokenKind
            if match.range(at: 1).location != NSNotFound { kind = .comment }
            else if match.range(at: 2).location != NSNotFound { kind = .string }
            else if match.range(at: 3).location != NSNotFound { kind = .number }
            else if Self.keywords.contains(text) { kind = .keyword }
            else { kind = .plain }
            result.append(.init(text: text, kind: kind))
            cursor = NSMaxRange(match.range)
        }
        if cursor < nsSource.length {
            result.append(.init(text: nsSource.substring(from: cursor), kind: .plain))
        }
        return result
    }
}
