import ActivityKit
import Foundation

struct ReplyActivityAttributes: ActivityAttributes {
    struct ContentState: Codable, Hashable {
        enum Phase: String, Codable, Hashable {
            case thinking = "Thinking"
            case writing = "Writing"
            case finished = "Reply ready"
            case failed = "Reply stopped"
            case paused = "Updates paused"

            var isActive: Bool { self == .thinking || self == .writing }
        }

        var title: String
        var model: String?
        var phase: Phase
        var tail: String
    }

    let threadID: String
    let startedAt: Date

    var url: URL? {
        var parts = URLComponents()
        parts.scheme = "glass-ios"
        parts.host = "thread"
        parts.queryItems = [URLQueryItem(name: "id", value: threadID)]
        return parts.url
    }

    static func threadID(from url: URL) -> String? {
        guard let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              parts.scheme == "glass-ios", parts.host == "thread", parts.path.isEmpty else { return nil }
        return parts.queryItems?.first { $0.name == "id" && $0.value?.isEmpty == false }?.value
    }
}
