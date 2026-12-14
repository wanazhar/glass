import Foundation

enum MarbleMemoryCapabilities {
    static let saveKindOrder = ["fact", "preference", "role", "behaviorRule", "workstream", "person"]
    static let legacySaveKinds = ["fact", "preference", "role"]

    /// Hosts before the Wave 2 memory contract do not advertise memory kinds.
    /// They already preserve facts, preferences, and roles, while the richer
    /// Wave 2 kinds normalize to facts. Only expose richer kinds after the host
    /// advertises them, so a chosen rule or person cannot be stored as the wrong kind.
    static func saveKinds(advertised: [String]?) -> [String] {
        guard let advertised, !advertised.isEmpty else { return legacySaveKinds }
        let supported = saveKindOrder.filter { advertised.contains($0) }
        return supported.isEmpty ? legacySaveKinds : supported
    }

    /// Contract hosts advertise their exact character limit. Hosts before that
    /// document use the long-standing 280-character memory limit; once a host
    /// advertises memory kinds without limits, keep the contract default.
    static func factCharacterLimit(limits: MarbleMemoryLimits?, advertisedKinds: [String]?) -> Int {
        if let configured = limits?.factChars, configured > 0 { return configured }
        return advertisedKinds == nil ? 280 : 2_000
    }

    /// Matches the host's duplicate-memory comparison: whitespace is
    /// collapsed and ASCII letter case is ignored within one owner's memories.
    static func normalizedKey(_ text: String) -> String {
        asciiLowercased(normalizedText(text))
    }

    static func normalizedCharacterCount(_ text: String) -> Int {
        normalizedText(text).unicodeScalars.count
    }

    private static func normalizedText(_ text: String) -> String {
        var result = ""
        var pendingSpace = false
        for scalar in text.unicodeScalars {
            if scalar.properties.isWhitespace {
                if !result.isEmpty { pendingSpace = true }
            } else {
                if pendingSpace {
                    result.append(" ")
                    pendingSpace = false
                }
                result.unicodeScalars.append(scalar)
            }
        }
        return result
    }

    private static func asciiLowercased(_ text: String) -> String {
        var result = ""
        for scalar in text.unicodeScalars {
            if (65...90).contains(scalar.value), let lowered = Unicode.Scalar(scalar.value + 32) {
                result.unicodeScalars.append(lowered)
            } else {
                result.unicodeScalars.append(scalar)
            }
        }
        return result
    }

    private static func normalizedBytes(_ text: String) -> [UInt8] {
        Array(normalizedKey(text).utf8)
    }

    static func fact(matching text: String, owner: String, in facts: [MarbleMemoryFact]) -> MarbleMemoryFact? {
        let key = normalizedBytes(text)
        guard !key.isEmpty else { return nil }
        return facts.first { $0.owner == owner && normalizedBytes($0.text) == key }
    }

    static func conflictingKind(
        for text: String,
        owner: String,
        kind: String?,
        in facts: [MarbleMemoryFact]
    ) -> MarbleMemoryFact? {
        guard let kind,
              let existing = fact(matching: text, owner: owner, in: facts),
              existing.kind != kind else { return nil }
        return existing
    }
}
