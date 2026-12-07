import SwiftUI

struct ConfiguredAgentToolsView: View {
    let marble: MarblePrismMarble
    @EnvironmentObject private var store: MarbleStore
    @State private var card: MarbleAgentCard?
    @State private var saving = false

    init(marble: MarblePrismMarble) {
        self.marble = marble
        _card = State(initialValue: marble.card)
    }

    var body: some View {
        List {
            if let card {
                let tools = card.tools
                Section {
                    ForEach(MarbleAgentTools.nativeChoices, id: \.1) { label, tool in
                        ConfiguredToolStateRow(title: LocalizedStringKey(label), isOn: tools.native.contains(tool))
                            .accessibilityIdentifier("agent.native.\(tool)")
                    }
                    MarbleValueRow("Pebbles at once", value: "\(tools.pebbleLimit)")
                } header: {
                    MarbleSectionHeader("Core tools")
                } footer: {
                    Text("Read-only access hides tools that change files or the computer.")
                }
                .marbleRowBackground()
                Section {
                    ForEach(MarbleAgentTools.accessGroups) { group in
                        Toggle(LocalizedStringKey(group.title), isOn: Binding(
                            get: { MarbleAgentTools.accessGroupEnabled(group, native: card.tools.native) },
                            set: { enabled in setAccessGroup(group, enabled: enabled) }
                        ))
                        .disabled(saving)
                        .accessibilityIdentifier("agent.allowed.\(group.id)")
                    }
                    ForEach(MarbleAgentTools.choices, id: \.1) { label, tool in
                        ConfiguredToolStateRow(title: LocalizedStringKey(label), isOn: tools.allowed.contains(tool))
                            .accessibilityIdentifier("agent.tool.\(tool)")
                    }
                    ForEach(tools.allowed.filter { allowed in
                        !(MarbleAgentTools.choices + MarbleAgentTools.alwaysHeld).contains { $0.1 == allowed }
                            && !allowed.hasPrefix("glass.browser.")
                            && !allowed.hasPrefix("glass.desktop.")
                    }, id: \.self) { tool in
                        ConfiguredToolStateRow(title: LocalizedStringKey(MarbleAgentTools.label(for: tool)), isOn: true)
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
        .navigationTitle("\(marble.name)’s tools")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func setAccessGroup(_ group: MarbleAgentTools.AccessGroup, enabled: Bool) {
        guard let current = card else { return }
        let updated = MarbleAgentTools.applyingAccessGroup(group, enabled: enabled, to: current)
        card = updated
        saving = true
        Task {
            await store.updateMarble(marble.id, update: .init(card: updated))
            card = store.prism.marbles.first { $0.id == marble.id }?.card ?? updated
            saving = false
        }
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

/// The lessons one agent saved about its tools, shown so a person can see
/// what it learned and clear it.
struct MarbleToolTipsView: View {
    var marbleId: String
    @EnvironmentObject private var store: MarbleStore
    @State private var confirmClear = false

    private var tips: [MarbleToolTip] {
        (store.prism.toolTips?[marbleId] ?? []).sorted { ($0.at ?? 0) > ($1.at ?? 0) }
    }

    private var name: String {
        store.prism.marbles.first { $0.id == marbleId }?.name ?? "This agent"
    }

    var body: some View {
        List {
            Section {
                if tips.isEmpty {
                    Text("No tips yet. When \(name) learns how to use a tool better, the lesson shows here.")
                        .foregroundStyle(MarbleTheme.muted)
                } else {
                    ForEach(tips, id: \.self) { tip in
                        VStack(alignment: .leading, spacing: 3) {
                            Text(MarbleAgentTools.label(for: tip.tool))
                                .font(.subheadline.weight(.semibold))
                            Text(tip.tip)
                                .font(.subheadline)
                                .foregroundStyle(MarbleTheme.muted)
                        }
                        .accessibilityElement(children: .combine)
                    }
                }
            } footer: {
                Text("\(name) reads these at the start of each chat.")
            }
            .marbleRowBackground()
            if !tips.isEmpty {
                Section {
                    Button("Clear tool tips", role: .destructive) { confirmClear = true }
                        .accessibilityIdentifier("agent.tips.clear")
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Tool tips")
        .navigationBarTitleDisplayMode(.inline)
        .confirmationDialog("Clear \(name)’s tool tips?", isPresented: $confirmClear, titleVisibility: .visible) {
            Button("Clear tool tips", role: .destructive) {
                Task { await store.clearToolTips(marbleId) }
            }
        }
    }
}
