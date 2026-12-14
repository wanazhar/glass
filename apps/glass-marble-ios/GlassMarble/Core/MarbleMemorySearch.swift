import Foundation

enum MarbleMemoryLocalSearch {
    /// Fallback for hosts before `/api/memory/search`. The memory document has
    /// already been authorized and scoped by the host, so this substring pass
    /// must not broaden visibility beyond the browse view's owner rule.
    static func hits(
        in facts: [MarbleMemoryFact],
        query: String,
        kind: String? = nil,
        owner: String? = nil,
        limit: Int = 20
    ) -> [MarbleMemorySearchHit] {
        facts.filter { fact in
            if let kind, !kind.isEmpty, fact.kind != kind { return false }
            if let owner, !owner.isEmpty, !(fact.shared || fact.owner.isEmpty || fact.owner == owner) { return false }
            return fact.text.localizedCaseInsensitiveContains(query)
        }
        .prefix(limit)
        .map { MarbleMemorySearchHit(memory: $0, score: 1, snippet: $0.text) }
    }
}
