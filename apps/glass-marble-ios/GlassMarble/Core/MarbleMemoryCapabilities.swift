import Foundation

enum MarbleMemoryCapabilities {
    static let saveKindOrder = ["fact", "preference", "role", "behaviorRule", "workstream", "person"]

    /// Hosts before the Wave 2 memory contract do not advertise memory kinds
    /// and normalize every explicit save to a fact. Only expose richer kinds
    /// after the host advertises them, so a chosen rule or person cannot be
    /// silently stored as the wrong kind.
    static func saveKinds(advertised: [String]?) -> [String] {
        guard let advertised, !advertised.isEmpty else { return ["fact"] }
        let supported = saveKindOrder.filter { advertised.contains($0) }
        return supported.isEmpty ? ["fact"] : supported
    }
}
