import SwiftUI
import UIKit

extension MarbleAgent {
    static func resolve(id: String? = nil, name: String? = nil, glyph: String? = nil) -> MarbleAgent {
        if let id, let matched = MarbleAgent(agentName: id) { return matched }
        if let name, let matched = MarbleAgent(agentName: name) { return matched }
        if let glyph, let matched = MarbleAgent(agentName: glyph) { return matched }
        if let glyph, let matched = MarbleAgent.fromHostGlyph(glyph) { return matched }
        let key = (id ?? name ?? glyph ?? "marble").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let cases = MarbleAgent.allCases
        let index = key.unicodeScalars.reduce(0) { ($0 &* 31) &+ Int($1.value) }
        return cases[abs(index) % cases.count]
    }

    /// Host-compatible glyph name so agent creation/saves work against both current and older hosts.
    var hostGlyph: String {
        switch self {
        case .marble: "circle"
        case .dietrich: "capsule"
        case .ada: "petal"
        case .lead: "hex"
        case .engineer: "square"
        case .designer: "drop"
        case .researcher: "star"
        }
    }

    static func fromHostGlyph(_ glyph: String) -> MarbleAgent? {
        switch glyph.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "marble": .marble
        case "dietrich", "capsule": .dietrich
        case "ada", "petal": .ada
        case "lead", "hex": .lead
        case "engineer", "square": .engineer
        case "designer", "drop": .designer
        case "researcher", "star": .researcher
        default: nil
        }
    }

    var displayName: String {
        switch self {
        case .marble: "Marble (Bear)"
        case .dietrich: "Dietrich (Mochi)"
        case .ada: "Ada (Sprout)"
        case .lead: "Lead (Cat)"
        case .engineer: "Engineer (Cushion)"
        case .designer: "Designer (Star)"
        case .researcher: "Researcher (Moon Cloud)"
        }
    }
}

extension MarbleMood {
    static func from(
        isWorking: Bool,
        isTalking: Bool = false,
        isOffline: Bool = false,
        isPaused: Bool = false,
        settledAt: Date? = nil
    ) -> MarbleMood {
        if isOffline { return .offline }
        if isTalking { return .talking }
        if isWorking { return .thinking }
        if let settledAt, Date().timeIntervalSince(settledAt) < 2.2 { return .done }
        if isPaused { return .sleeping }
        return .idle
    }
}

struct MarbleEveryoneEmptyArt: View {
    var height: CGFloat = 140

    var body: some View {
        if let url = Bundle.main.url(
            forResource: "everyone@3x",
            withExtension: "png",
            subdirectory: "MarbleAvatarAssets/Stills/960"
        ), let image = UIImage(contentsOfFile: url.path) {
            Image(uiImage: image)
                .renderingMode(.original)
                .resizable()
                .interpolation(.high)
                .scaledToFit()
                .frame(maxWidth: 280, maxHeight: height)
                .accessibilityHidden(true)
        }
    }
}

extension MarbleStore {
    func avatarAgent(for marble: MarblePrismMarble) -> MarbleAgent {
        MarbleAgent.resolve(id: marble.id, name: marble.name, glyph: marble.glyph)
    }

    func avatarMood(for marble: MarblePrismMarble, settledAt: Date? = nil) -> MarbleMood {
        let offline = connection == .offline
        let working = isAgentWorking(marble)
        let talking = working && !liveText.isEmpty && activeTaskId.flatMap { taskId in
            state.tasks.first(where: { $0.id == taskId })?.marbleId == marble.id
        } == true
        return MarbleMood.from(
            isWorking: working,
            isTalking: talking,
            isOffline: offline,
            isPaused: state.control?.paused == true,
            settledAt: settledAt
        )
    }

    /// Only one active/working agent plays its loop at a time.
    func isPrimaryActiveAgent(_ marble: MarblePrismMarble) -> Bool {
        if let activeId = activeTaskId,
           let task = state.tasks.first(where: { $0.id == activeId }),
           let marbleId = task.marbleId {
            return marbleId == marble.id
        }
        return prism.marbles.first(where: { isAgentWorking($0) })?.id == marble.id
    }
}

struct MarbleAvatarChoices {
    static let builtIns: [String: (glyph: String, hue: Int)] = [
        "marble": ("circle", 210), "lead": ("hex", 42), "engineer": ("square", 152),
        "designer": ("drop", 280), "researcher": ("star", 329), "reviewer": ("shield", 0),
        "finance": ("diamond", 105), "shopper": ("triangle", 180)
    ]
    private static let shapes = MarbleMentions.glyphs
        + ["diamond", "triangle", "petal", "cross", "moon", "clover", "capsule"]
        + (1...32).map { "roster-\($0)" }

    private var usedGlyphs = Set(MarbleAvatarChoices.builtIns.values.map { $0.glyph })
    private var usedHues = MarbleAvatarChoices.builtIns.values.map { $0.hue }

    var glyphs: [String] { Self.shapes.filter { !usedGlyphs.contains($0) } }

    var hues: [Int] {
        let named = MarbleTheme.hues.map(\.degrees).filter { distance($0) >= 8 }
        return named.isEmpty ? [furthestHue] : named
    }

    private var furthestHue: Int {
        (0..<360).max { lhs, rhs in
            let lhsDistance = distance(lhs)
            let rhsDistance = distance(rhs)
            return lhsDistance == rhsDistance ? lhs < rhs : lhsDistance < rhsDistance
        } ?? 0
    }

    private func distance(_ hue: Int) -> Int {
        usedHues.map {
            let delta = abs($0 - hue)
            return min(delta, 360 - delta)
        }.min() ?? 180
    }

    func available(glyph: String, hue: Int) -> (glyph: String, hue: Int) {
        let hue = (hue % 360 + 360) % 360
        return (glyphs.contains(glyph) ? glyph : glyphs.first ?? "petal",
                distance(hue) >= 8 ? hue : furthestHue)
    }

    mutating func assign(_ agent: MarblePrismMarble) -> (glyph: String, hue: Int) {
        if let fixed = Self.builtIns[agent.id] { return fixed }
        let value = available(glyph: agent.glyph, hue: agent.hue)
        usedGlyphs.insert(value.glyph)
        usedHues.append(value.hue)
        return value
    }
}

extension MarbleStore {
    func rosterStyle(for agent: MarblePrismMarble) -> MarbleSpeakerStyle {
        var choices = MarbleAvatarChoices()
        for member in prism.marbles {
            let look = choices.assign(member)
            if member.id == agent.id { return .init(name: agent.name, hue: look.hue, glyph: look.glyph) }
        }
        let look = choices.assign(agent)
        return .init(name: agent.name, hue: look.hue, glyph: look.glyph)
    }

    func avatarChoices(excluding id: String? = nil) -> MarbleAvatarChoices {
        var all = MarbleAvatarChoices()
        var choices = MarbleAvatarChoices()
        for var member in prism.marbles {
            let look = all.assign(member)
            if member.id != id {
                (member.glyph, member.hue) = look
                _ = choices.assign(member)
            }
        }
        return choices
    }
}

struct PocketPair: View {
    var settled = true

    var body: some View {
        GeometryReader { geometry in
            let size = min(geometry.size.width, geometry.size.height)
            MarbleSilhouette(glyph: "hex")
                .fill(MarbleTheme.clay)
                .frame(width: 0.62 * size, height: 0.60 * size)
                .position(x: (settled ? 0.33 : 0.28) * size, y: (settled ? 0.41 : 0.35) * size)
            MarbleSilhouette(glyph: "drop")
                .fill(MarbleTheme.moss)
                .frame(width: 0.38 * size, height: 0.44 * size)
                .position(x: (settled ? 0.79 : 0.85) * size, y: (settled ? 0.67 : 0.73) * size)
        }
        .accessibilityHidden(true)
    }
}
