import Foundation

/// Plain words for one recorded control decision: what Marble wanted to do
/// and how it was settled, instead of raw tool names and request ids. The
/// raw values stay available behind a tap.
enum MarbleDecisionWords {
    static func approvalSummary(_ approval: MarbleApproval) -> (action: String, path: String?, preview: String?, fullChange: String?) {
        let action = action(tool: approval.tool)
        let detail = approval.detail
        guard case .object(let arguments) = approval.arguments else {
            return (action, nil, detail, nil)
        }
        func text(_ key: String) -> String? {
            guard case .string(let raw) = arguments[key],
                  !raw.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
            return raw
        }
        let path = text("path")
        let excerpt = detail ?? ["content", "query", "prompt", "command"].lazy.compactMap(text).first
        let preview = excerpt.map { $0.count > 240 ? String($0.prefix(240)) + "…" : $0 }
        let fullChange = approval.tool == "glass.workspace.write" ? text("content") : nil
        return (action, path, preview, fullChange)
    }

    /// What the call would have done, e.g. "Write to workspace".
    static func action(tool: String) -> String {
        switch tool {
        case "glass.workspace.write": return "Write to workspace"
        case "glass.workspace.read": return "Read from workspace"
        case "glass.workspace.list": return "List workspace files"
        case "glass.workspace.search": return "Search workspace"
        case "glass.crates.list": return "List workspace crates"
        case "glass.browser.navigate": return "Browse the web"
        case "glass.browser.click", "glass.browser.type", "glass.browser.key":
            return "Act on a website"
        case "glass.desktop.status": return "Check computer status"
        case "glass.desktop.screenshot": return "Capture the computer screen"
        case "glass.desktop.observe": return "Observe the computer"
        case "glass.desktop.act", "glass.desktop.input": return "Control the computer"
        case "glass.desktop.launch_app": return "Open a computer app"
        case "glass.desktop.windows": return "List computer windows"
        case "glass.desktop.wait": return "Wait for the computer"
        case let tool where tool.hasPrefix("glass.browser."):
            return "Browser: " + tool.dropFirst("glass.browser.".count).replacingOccurrences(of: "_", with: " ")
        case "glass.marble.ask": return "Ask another Marble"
        case "glass.marble.handoff": return "Hand off to another Marble"
        case "glass.reply.attach": return "Attach to the reply"
        case "state": return "Update notes"
        case "ask_user_question": return "Ask you"
        default:
            var name = tool
            if name.hasPrefix("glass.") { name = String(name.dropFirst("glass.".count)) }
            let words = name
                .split(whereSeparator: { $0 == "." || $0 == "_" || $0 == "-" })
                .joined(separator: " ")
            guard let first = words.first else { return "Use a tool" }
            return first.uppercased() + words.dropFirst()
        }
    }

    /// How it was settled, e.g. "Denied by you".
    static func outcome(decision: String, reason: String) -> String {
        let lowered = reason.lowercased()
        switch lowered {
        case "approved on this surface": return "Allowed by you"
        case "declined on this surface": return "Denied by you"
        case "cancelled before this tool call ran": return "Cancelled before it ran"
        case "cancelled while this tool call was running": return "Stopped while running"
        case "host policy approves governed tools": return "Allowed by host policy"
        case "host policy declines governed tools": return "Denied by host policy"
        case "asking another marble needs no approval": return "Allowed automatically"
        default: break
        }
        // Policy reasons describe the rule that applied, not which way it
        // went: an observe-profile read is allowed for the same reason a
        // write is blocked. Word them by the decision.
        let readOnly = lowered.contains("read-only") || lowered.contains("reads only")
        if wentAhead(decision: decision) {
            if lowered.hasPrefix("grant ") { return "Allowed by a saved permission" }
            if readOnly { return "Allowed in read-only mode" }
            if lowered.contains("profile answers governed calls") { return "Allowed automatically" }
        } else if decision == "denied" {
            if lowered.contains("denied path rule") { return "Blocked: off-limits folder" }
            if readOnly { return "Blocked: read-only mode" }
        }
        switch decision {
        case "approved": return "Allowed by you"
        case "allowed": return "Allowed automatically"
        case "denied": return "Denied"
        default:
            guard let first = decision.first else { return "Decided" }
            return first.uppercased() + decision.dropFirst()
        }
    }

    /// Whether the call went ahead, for the row's symbol and colour.
    static func wentAhead(decision: String) -> Bool {
        decision == "approved" || decision == "allowed"
    }
}
