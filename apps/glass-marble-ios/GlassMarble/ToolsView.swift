import SwiftUI

enum MarbleAgentTools {
    static let choices = [
        ("List workspace", "glass.workspace.list"),
        ("Read files", "glass.workspace.read"),
        ("Search files", "glass.workspace.search"),
        ("Write files", "glass.workspace.write"),
        ("Ask another agent", "glass.marble.ask"),
        ("List repository crates", "glass.crates.list"),
    ]

}

struct ConfiguredAgentToolsView: View {
    var agentName: String
    var tools: MarbleAgentCard.Tools?

    var body: some View {
        List {
            if let tools {
                Section {
                    ConfiguredToolStateRow(title: "Native tools", isOn: tools.native, onLabel: "Enabled")
                } footer: {
                    Text("Core’s native tools are enabled or disabled as a group.")
                }
                .marbleRowBackground()
                Section {
                    ForEach(MarbleAgentTools.choices, id: \.1) { label, tool in
                        ConfiguredToolStateRow(title: LocalizedStringKey(label), isOn: tools.allowed.contains(tool))
                            .accessibilityIdentifier("agent.tool.\(tool)")
                    }
                    ForEach(tools.allowed.filter { allowed in !MarbleAgentTools.choices.contains { $0.1 == allowed } }, id: \.self) { tool in
                        ConfiguredToolStateRow(title: LocalizedStringKey(tool), isOn: true)
                    }
                } header: {
                    MarbleSectionHeader("Workspace actions")
                }
                .marbleRowBackground()
            } else {
                Section {
                    MarbleValueRow("Tool access", value: "Host defaults")
                } footer: {
                    Text("This agent doesn’t have a separate tool configuration.")
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("\(agentName)’s tools")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct ConfiguredToolStateRow: View {
    let title: LocalizedStringKey
    let isOn: Bool
    var onLabel: LocalizedStringKey = "On"

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                Text(title)
                Spacer(minLength: 0)
                state
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(title)
                state
                    .frame(maxWidth: .infinity, alignment: .trailing)
            }
        }
        .font(MarbleFont.body)
        .foregroundStyle(MarbleTheme.ink)
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private var state: some View {
        HStack(spacing: 5) {
            if isOn {
                Image(systemName: "checkmark")
                    .font(MarbleFont.footnoteMedium)
                    .foregroundStyle(MarbleTheme.tint)
                    .accessibilityHidden(true)
                Text(onLabel)
            } else {
                Text("Off")
                    .foregroundStyle(MarbleTheme.muted)
            }
        }
    }
}

/// Everything this marble can reach for, split by who owns the call.
///
/// Core executes its own coding tools inside the session; Marble shows what it
/// has seen them do but cannot approve them. The `glass.*` integrations are the
/// opposite: Marble classifies each one through the control layer before it
/// runs. Listing both is the difference between a capability claim and a record.
struct WhatMarbleCanUseView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss

    var body: some View {
            List {
                // A sheet covers the chat's error strip, so a failed load
                // has to say so here.
                if let error = store.errorMessage {
                    Section {
                        Text(error)
                            .font(.footnote)
                            .foregroundStyle(.red)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .marbleRowBackground()
                }

                Section(header: MarbleSectionHeader("Tools this host has used")) {
                    if store.toolInventory.observed.isEmpty {
                        Text("No Core tool has run on this host yet.")
                            .foregroundStyle(.secondary)
                    }
                    ForEach(store.toolInventory.observed) { tool in
                        ToolRow(
                            tag: "core",
                            title: tool.name,
                            detail: "\(tool.runs) run\(tool.runs == 1 ? "" : "s")"
                                + (tool.errors > 0 ? " · \(tool.errors) failed" : ""),
                            tone: .secondary
                        )
                    }
                }
                .marbleRowBackground()

                Section(header: MarbleSectionHeader("Workspace actions Marble manages")) {
                    if store.toolInventory.governed.isEmpty {
                        Text("No workspace actions are registered.")
                            .foregroundStyle(.secondary)
                    }
                    ForEach(store.toolInventory.governed) { tool in
                        ToolRow(
                            tag: tool.effect,
                            title: tool.name,
                            detail: tool.description,
                            tone: tool.effect == "write" ? .red : .green
                        )
                    }
                }
                .marbleRowBackground()
            }
            .refreshable { await store.loadTools() }
            .marbleFormBackground()
            .navigationTitle("What Marble can use")
            .navigationBarTitleDisplayMode(.inline)
            .task { await store.loadTools() }
    }
}

private struct ToolRow: View {
    var tag: String
    var title: String
    var detail: String
    var tone: Color

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            MarbleAdaptiveRow(spacing: 4) {
                Text(tag)
                    .font(.footnote)
                    .foregroundStyle(tone)
                Text(title)
                    .font(.subheadline.monospaced())
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !detail.isEmpty {
                Text(MarbleMarkdownView.inline(detail))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}
