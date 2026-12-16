import SwiftUI
import UIKit

/// Slack/email channels and their draft-and-confirm queue.
struct MarbleChannelsView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var channels: [MarbleChannel] = []
    @State private var drafts: [MarbleChannelDraft] = []
    @State private var loading = false
    @State private var loaded = false
    @State private var errorMessage: String?
    @State private var creatingChannel = false
    @State private var creatingDraft = false

    private var pendingDrafts: [MarbleChannelDraft] {
        drafts.filter(\.isDraft).sorted { $0.updatedAt > $1.updatedAt }
    }

    private var finishedDrafts: [MarbleChannelDraft] {
        drafts.filter { !$0.isDraft }.sorted { $0.updatedAt > $1.updatedAt }
    }

    var body: some View {
        List {
            Section {
                if loading && channels.isEmpty {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading channels…").foregroundStyle(.secondary)
                    }
                } else if channels.isEmpty {
                    Text("No channels yet.")
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(channels) { channel in
                        NavigationLink {
                            MarbleChannelDetailView(channel: channel) { updated in
                                upsert(channel: updated)
                            } onDelete: {
                                channels.removeAll { $0.id == channel.id }
                            }
                        } label: {
                            MarbleChannelRow(channel: channel)
                        }
                    }
                }
                if let errorMessage {
                    Text(errorMessage)
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.problem)
                }
            } header: {
                Text("Channels")
            } footer: {
                Text("Slack and email drafts stay here until you approve them.")
            }
            .marbleRowBackground()

            Section {
                if pendingDrafts.isEmpty {
                    Text("No drafts waiting.")
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(pendingDrafts) { draft in
                        NavigationLink {
                            MarbleChannelDraftDetailView(draft: draft, channels: channels) { updated in
                                upsert(draft: updated)
                            } onResolve: {
                                drafts.removeAll { $0.id == draft.id }
                            }
                        } label: {
                            MarbleChannelDraftRow(draft: draft, channels: channels)
                        }
                    }
                }
            } header: {
                Text("Waiting for approval")
            }
            .marbleRowBackground()

            if !finishedDrafts.isEmpty {
                Section("Recent drafts") {
                    ForEach(finishedDrafts.prefix(12)) { draft in
                        NavigationLink {
                            MarbleChannelDraftDetailView(draft: draft, channels: channels) { updated in
                                upsert(draft: updated)
                            } onResolve: {
                                drafts.removeAll { $0.id == draft.id }
                            }
                        } label: {
                            MarbleChannelDraftRow(draft: draft, channels: channels)
                        }
                    }
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Channels")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Menu {
                    Button("New channel", systemImage: "plus.rectangle") { creatingChannel = true }
                    Button("New draft", systemImage: "square.and.pencil") { creatingDraft = true }
                        .disabled(channels.isEmpty)
                } label: {
                    Image(systemName: "plus")
                }
                .accessibilityLabel("Add channel or draft")
            }
        }
        .sheet(isPresented: $creatingChannel) {
            NavigationStack {
                MarbleChannelCreateSheet { channel in
                    upsert(channel: channel)
                }
            }
            .marbleSheetSurface()
        }
        .sheet(isPresented: $creatingDraft) {
            NavigationStack {
                MarbleChannelDraftCreateSheet(channels: channels) { draft in
                    upsert(draft: draft)
                }
            }
            .marbleSheetSurface()
        }
        .refreshable { await load() }
        .task {
            await store.loadConnectors()
            await load()
        }
    }

    private func upsert(channel: MarbleChannel) {
        if let index = channels.firstIndex(where: { $0.id == channel.id }) {
            channels[index] = channel
        } else {
            channels.append(channel)
        }
    }

    private func upsert(draft: MarbleChannelDraft) {
        if let index = drafts.firstIndex(where: { $0.id == draft.id }) {
            drafts[index] = draft
        } else {
            drafts.append(draft)
        }
    }

    private func load() async {
        guard let api = store.api else {
            errorMessage = "Connect to the host to use channels."
            loaded = true
            return
        }
        loading = true
        errorMessage = nil
        defer { loading = false; loaded = true }
        do {
            async let fetchedChannels = api.channels()
            async let fetchedDrafts = api.channelDrafts()
            channels = try await fetchedChannels
            drafts = try await fetchedDrafts
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "Channels could not be loaded."
        }
    }
}

private struct MarbleChannelRow: View {
    @EnvironmentObject private var store: MarbleStore
    let channel: MarbleChannel

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(channel.name)
                    .font(MarbleFont.body)
                    .lineLimit(1)
                Spacer(minLength: 8)
                if !channel.enabled {
                    Text("Off")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            HStack(spacing: 6) {
                Text(channel.kindLabel)
                Text("·")
                Text(ownerName)
                if !channel.inbound.addressOrChannel.isEmpty {
                    Text("·")
                    Text(channel.inbound.addressOrChannel)
                }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            .lineLimit(1)
            if !channel.lastError.isEmpty {
                Text(channel.lastError)
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.problem)
                    .lineLimit(2)
            }
        }
        .padding(.vertical, 2)
    }

    private var ownerName: String {
        store.prism.marbles.first { $0.id == channel.marbleId }?.name ?? (channel.marbleId == "marble" ? "Marble" : channel.marbleId.capitalized)
    }
}

private struct MarbleChannelDraftRow: View {
    let draft: MarbleChannelDraft
    let channels: [MarbleChannel]

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(displayTitle)
                    .font(MarbleFont.body)
                    .lineLimit(1)
                Spacer(minLength: 8)
                Text(draft.status.capitalized)
                    .font(.caption)
                    .foregroundStyle(draft.status == "failed" ? MarbleTheme.problem : .secondary)
            }
            Text(channelName)
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(draft.body)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(2)
        }
        .padding(.vertical, 2)
    }

    private var channel: MarbleChannel? {
        channels.first { $0.id == draft.channelId }
    }

    private var displayTitle: String {
        if channel?.kind != "slack", let subject = draft.subject, !subject.isEmpty { return subject }
        return draft.target
    }

    private var channelName: String {
        channel?.name ?? draft.channelId
    }
}

private struct MarbleChannelCreateSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let onCreate: (MarbleChannel) -> Void

    @State private var kind = "slack"
    @State private var name = ""
    @State private var marbleId = "marble"
    @State private var connectorId = ""
    @State private var inboundAddress = ""
    @State private var outboundTarget = ""
    @State private var inboundEnabled = true
    @State private var sendAsUser = false
    @State private var saving = false
    @State private var errorMessage: String?

    var body: some View {
        Form {
            Section {
                Picker("Kind", selection: $kind) {
                    Text("Slack").tag("slack")
                    Text("Email").tag("email")
                }
                TextField("Name", text: $name)
                Picker("Agent", selection: $marbleId) {
                    Text("Marble").tag("marble")
                    ForEach(store.prism.marbles.filter { $0.id != "marble" }) { marble in
                        Text(marble.name).tag(marble.id)
                    }
                }
                Picker("Connector", selection: $connectorId) {
                    Text("None").tag("")
                    ForEach(store.connectors.filter { matchesKind($0) }) { connector in
                        Text(connector.name).tag(connector.id)
                    }
                }
            }
            .marbleRowBackground()
            Section("Inbound") {
                Toggle("Receive messages", isOn: $inboundEnabled)
                TextField(kind == "email" ? "Email address" : "Slack channel", text: $inboundAddress)
            }
            .marbleRowBackground()
            Section {
                TextField(kind == "email" ? "Default recipient" : "Default channel", text: $outboundTarget)
                if kind == "email" {
                    Toggle("Send as you", isOn: $sendAsUser)
                }
            } header: {
                Text("Outbound")
            } footer: {
                Text(kind == "email"
                     ? "Sending as you still requires approval for each draft."
                     : "Slack posts use the app/bot identity.")
            }
            .marbleRowBackground()
            if let errorMessage {
                Section {
                    Text(errorMessage).foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("New channel")
        .navigationBarTitleDisplayMode(.inline)
        .onChange(of: kind) {
            connectorId = ""
            if kind == "slack" { sendAsUser = false }
        }
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") { dismiss() }
            }
            ToolbarItem(placement: .confirmationAction) {
                Button("Create") { Task { await create() } }
                    .disabled(saving || name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
    }

    private func matchesKind(_ connector: MarbleConnector) -> Bool {
        if kind == "email" { return ["gmail", "email"].contains(connector.kind) }
        return connector.kind == "slack"
    }

    private func create() async {
        guard let api = store.api else { return }
        saving = true
        errorMessage = nil
        defer { saving = false }
        do {
            let channel = try await api.createChannel(
                marbleId: marbleId,
                kind: kind,
                name: name.trimmingCharacters(in: .whitespacesAndNewlines),
                connectorId: connectorId.isEmpty ? nil : connectorId,
                inbound: MarbleChannelInbound(enabled: inboundEnabled, addressOrChannel: inboundAddress),
                outbound: MarbleChannelOutbound(defaultTarget: outboundTarget, sendAsUser: kind == "email" && sendAsUser)
            )
            onCreate(channel)
            dismiss()
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The channel could not be created."
        }
    }
}

private struct MarbleChannelDetailView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let channel: MarbleChannel
    let onChange: (MarbleChannel) -> Void
    let onDelete: () -> Void

    @State private var edited: MarbleChannel
    @State private var saving = false
    @State private var testing = false
    @State private var deleting = false
    @State private var testResult: String?
    @State private var errorMessage: String?
    @State private var confirmDelete = false

    init(channel: MarbleChannel, onChange: @escaping (MarbleChannel) -> Void, onDelete: @escaping () -> Void) {
        self.channel = channel
        self.onChange = onChange
        self.onDelete = onDelete
        _edited = State(initialValue: channel)
    }

    var body: some View {
        Form {
            Section {
                TextField("Name", text: $edited.name)
                Toggle("Enabled", isOn: $edited.enabled)
                Picker("Agent", selection: $edited.marbleId) {
                    Text("Marble").tag("marble")
                    ForEach(store.prism.marbles.filter { $0.id != "marble" }) { marble in
                        Text(marble.name).tag(marble.id)
                    }
                }
                Picker("Connector", selection: connectorBinding) {
                    Text("None").tag("")
                    ForEach(store.connectors.filter { connectorMatches($0) }) { connector in
                        Text(connector.name).tag(connector.id)
                    }
                }
            }
            .marbleRowBackground()
            Section("Inbound") {
                Toggle("Receive messages", isOn: $edited.inbound.enabled)
                TextField(edited.kind == "email" ? "Email address" : "Slack channel", text: $edited.inbound.addressOrChannel)
                if edited.kind == "slack", let webhook = edited.inbound.webhookPath, !webhook.isEmpty {
                    MarbleValueRow("Slack Events API", value: webhook)
                    Button {
                        UIPasteboard.general.string = slackEventsURL(for: webhook)
                    } label: {
                        Label("Copy Events API URL", systemImage: "doc.on.doc")
                    }
                }
            }
            .marbleRowBackground()
            Section {
                TextField(edited.kind == "email" ? "Default recipient" : "Default channel", text: $edited.outbound.defaultTarget)
                if edited.kind == "email" {
                    Toggle("Send as you", isOn: $edited.outbound.sendAsUser)
                }
            } header: {
                Text("Outbound")
            } footer: {
                Text(edited.kind == "email"
                     ? "Sending as you still asks before anything leaves the host."
                     : "Slack posts use the app/bot identity.")
            }
            .marbleRowBackground()
            if !edited.lastError.isEmpty {
                Section("Last error") {
                    Text(edited.lastError)
                        .foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
            if let testResult {
                Section("Test") {
                    Text(testResult)
                        .foregroundStyle(.secondary)
                }
                .marbleRowBackground()
            }
            if let errorMessage {
                Section {
                    Text(errorMessage)
                        .foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
            Section {
                Button(testing ? "Testing…" : "Test channel") { Task { await test() } }
                    .disabled(testing || saving || deleting)
                Button("Delete channel", role: .destructive) { confirmDelete = true }
                    .disabled(testing || saving || deleting)
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle(edited.name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Save") { Task { await save() } }
                    .disabled(saving || deleting || edited == channel)
            }
        }
        .confirmationDialog("Delete this channel?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button("Delete channel", role: .destructive) { Task { await deleteChannel() } }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Drafts for this channel stay in history, but Marble stops receiving and sending here.")
        }
    }

    private var connectorBinding: Binding<String> {
        Binding(
            get: { edited.connectorId ?? "" },
            set: { edited.connectorId = $0.isEmpty ? nil : $0 }
        )
    }

    private func connectorMatches(_ connector: MarbleConnector) -> Bool {
        if edited.kind == "email" { return ["gmail", "email"].contains(connector.kind) }
        return connector.kind == "slack"
    }

    private func slackEventsURL(for path: String) -> String {
        if path.hasPrefix("http://") || path.hasPrefix("https://") { return path }
        var base = store.endpoint?.baseURL.absoluteString ?? ""
        while base.hasSuffix("/") { base.removeLast() }
        guard !base.isEmpty else { return path }
        return base + (path.hasPrefix("/") ? path : "/\(path)")
    }

    private func patchJSON() -> MarbleJSON {
        .object([
            "name": .string(edited.name),
            "enabled": .bool(edited.enabled),
            "marbleId": .string(edited.marbleId),
            "connectorId": edited.connectorId.map(MarbleJSON.string) ?? .null,
            "inbound": .object([
                "enabled": .bool(edited.inbound.enabled),
                "addressOrChannel": .string(edited.inbound.addressOrChannel),
            ]),
            "outbound": .object([
                "defaultTarget": .string(edited.outbound.defaultTarget),
                "sendAsUser": .bool(edited.kind == "email" && edited.outbound.sendAsUser),
            ]),
        ])
    }

    private func save() async {
        guard let api = store.api else { return }
        saving = true
        errorMessage = nil
        defer { saving = false }
        do {
            let updated = try await api.updateChannel(id: channel.id, patch: patchJSON())
            edited = updated
            onChange(updated)
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The channel could not be saved."
        }
    }

    private func test() async {
        guard let api = store.api else { return }
        testing = true
        errorMessage = nil
        testResult = nil
        defer { testing = false }
        do {
            let result = try await api.testChannel(id: channel.id)
            if let error = result.error, !error.isEmpty {
                testResult = error
            } else {
                let inbound = result.inbound == true ? "inbound ok" : "inbound unavailable"
                let outbound = result.outbound == true ? "outbound ok" : "outbound unavailable"
                testResult = "\(inbound), \(outbound)"
            }
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The channel test failed."
        }
    }

    private func deleteChannel() async {
        guard let api = store.api else { return }
        deleting = true
        errorMessage = nil
        defer { deleting = false }
        do {
            try await api.deleteChannel(id: channel.id)
            onDelete()
            dismiss()
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The channel could not be deleted."
        }
    }
}

private struct MarbleChannelDraftCreateSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let channels: [MarbleChannel]
    let onCreate: (MarbleChannelDraft) -> Void

    @State private var channelId = ""
    @State private var target = ""
    @State private var subject = ""
    @State private var bodyText = ""
    @State private var saving = false
    @State private var errorMessage: String?

    var body: some View {
        Form {
            Section {
                Picker("Channel", selection: $channelId) {
                    ForEach(channels) { channel in
                        Text(channel.name).tag(channel.id)
                    }
                }
                TextField(selectedChannel?.kind == "email" ? "Recipient" : "Target channel", text: $target)
                if selectedChannel?.kind == "email" {
                    TextField("Subject", text: $subject)
                }
            }
            .marbleRowBackground()
            Section("Message") {
                TextField("Message", text: $bodyText, axis: .vertical)
                    .lineLimit(5...12)
            }
            .marbleRowBackground()
            if let errorMessage {
                Section {
                    Text(errorMessage).foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("New draft")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            ToolbarItem(placement: .confirmationAction) {
                Button("Create") { Task { await create() } }
                    .disabled(saving || channelId.isEmpty || target.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || bodyText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .onAppear {
            if channelId.isEmpty { channelId = channels.first?.id ?? "" }
        }
    }

    private var selectedChannel: MarbleChannel? {
        channels.first { $0.id == channelId }
    }

    private func create() async {
        guard let api = store.api else { return }
        saving = true
        errorMessage = nil
        defer { saving = false }
        do {
            let trimmedSubject = subject.trimmingCharacters(in: .whitespacesAndNewlines)
            let draft = try await api.createChannelDraft(
                channelId: channelId,
                target: target.trimmingCharacters(in: .whitespacesAndNewlines),
                subject: selectedChannel?.kind == "email" && !trimmedSubject.isEmpty ? trimmedSubject : nil,
                body: bodyText
            )
            onCreate(draft)
            dismiss()
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The draft could not be created."
        }
    }
}

private struct MarbleChannelDraftDetailView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let draft: MarbleChannelDraft
    let channels: [MarbleChannel]
    let onChange: (MarbleChannelDraft) -> Void
    let onResolve: () -> Void

    @State private var edited: MarbleChannelDraft
    @State private var saving = false
    @State private var resolving = false
    @State private var errorMessage: String?
    @State private var confirmDiscard = false

    init(
        draft: MarbleChannelDraft,
        channels: [MarbleChannel],
        onChange: @escaping (MarbleChannelDraft) -> Void,
        onResolve: @escaping () -> Void
    ) {
        self.draft = draft
        self.channels = channels
        self.onChange = onChange
        self.onResolve = onResolve
        _edited = State(initialValue: draft)
    }

    var body: some View {
        Form {
            Section {
                MarbleValueRow("Channel", value: channelName)
                MarbleValueRow("Status", value: edited.status.capitalized)
                TextField("Target", text: $edited.target)
                    .disabled(!edited.isDraft)
                if channel?.kind == "email" {
                    TextField("Subject", text: subjectBinding)
                        .disabled(!edited.isDraft)
                }
            }
            .marbleRowBackground()
            Section("Message") {
                if edited.isDraft {
                    TextField("Message", text: $edited.body, axis: .vertical)
                        .lineLimit(6...16)
                } else {
                    Text(edited.body)
                        .textSelection(.enabled)
                }
            }
            .marbleRowBackground()
            if !edited.error.isEmpty {
                Section("Error") {
                    Text(edited.error).foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
            if let errorMessage {
                Section {
                    Text(errorMessage).foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
            if edited.isDraft {
                Section {
                    Button("Approve and send") { Task { await resolve(approve: true) } }
                        .disabled(saving || resolving)
                    Button("Discard draft", role: .destructive) { confirmDiscard = true }
                        .disabled(saving || resolving)
                } footer: {
                    Text("Nothing is sent until you approve it here or in chat.")
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Draft")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if edited.isDraft {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { Task { await save() } }
                        .disabled(saving || resolving || edited == draft)
                }
            }
        }
        .confirmationDialog("Discard this draft?", isPresented: $confirmDiscard, titleVisibility: .visible) {
            Button("Discard", role: .destructive) { Task { await resolve(approve: false) } }
            Button("Cancel", role: .cancel) {}
        }
    }

    private var channel: MarbleChannel? {
        channels.first { $0.id == edited.channelId }
    }

    private var channelName: String {
        channel?.name ?? edited.channelId
    }

    private var subjectBinding: Binding<String> {
        Binding(
            get: { edited.subject ?? "" },
            set: { edited.subject = $0.isEmpty ? nil : $0 }
        )
    }

    private func save() async -> Bool {
        guard let api = store.api else { return false }
        saving = true
        errorMessage = nil
        defer { saving = false }
        do {
            let updated = try await api.updateChannelDraft(
                id: edited.id,
                target: edited.target,
                subject: channel?.kind == "slack" ? "" : edited.subject,
                body: edited.body
            )
            edited = updated
            onChange(updated)
            return true
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The draft could not be saved."
            return false
        }
    }

    private func resolve(approve: Bool) async {
        guard let api = store.api else { return }
        resolving = true
        errorMessage = nil
        defer { resolving = false }
        if approve, edited != draft {
            let saved = await save()
            guard saved else { return }
        }
        do {
            if approve {
                try await api.approveChannelDraft(id: edited.id)
            } else {
                try await api.discardChannelDraft(id: edited.id)
            }
            onResolve()
            dismiss()
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? (approve ? "The draft could not be sent." : "The draft could not be discarded.")
        }
    }
}
