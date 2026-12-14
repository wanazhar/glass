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
}
