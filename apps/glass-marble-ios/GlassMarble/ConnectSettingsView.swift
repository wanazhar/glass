import SwiftUI
import UIKit

/// Settings submenus, grouped by what they are for. Activity and Scheduled
/// live here instead of in their own tabs.
enum MarbleSettingsRoute: String, Hashable, CaseIterable {
    case connection, marbles, autonomy, connectors, signIns, pages, channels, activity, tasks, usage, scheduled, notifications, data, about

    var title: String {
        switch self {
        case .connection: "Connection"
        case .marbles: "Agents and models"
        case .autonomy: "What Marbles can do on their own"
        case .connectors: "Connectors"
        case .signIns: "Browser sign-ins"
        case .pages: "Pages"
        case .channels: "Channels"
        case .activity: "Approvals"
        case .tasks: "Task board"
        case .usage: "Usage"
        case .scheduled: "Scheduled"
        case .notifications: "Notifications"
        case .data: "Chats and data"
        case .about: "About"
        }
    }

    var systemImage: String {
        switch self {
        case .connection: "desktopcomputer"
        case .marbles: "circle.hexagongrid"
        case .autonomy: "hand.raised"
        case .connectors: "cable.connector"
        case .signIns: "person.badge.key"
        case .pages: "doc.richtext"
        case .channels: "bubble.left.and.text.bubble.right"
        case .activity: "checkmark.shield"
        case .tasks: "checklist"
        case .usage: "chart.bar"
        case .scheduled: "clock"
        case .notifications: "bell"
        case .data: "tray.full"
        case .about: "info.circle"
        }
    }

    @MainActor @ViewBuilder
    var destination: some View {
        switch self {
        case .connection: ConnectionSettingsView()
        case .marbles: MarblesModelsSettingsView()
        case .autonomy: MarbleAutonomySettingsView()
        case .connectors: ConnectorsView()
        case .signIns: SignInHandoffsView()
        case .pages: MarblePagesView()
        case .channels: MarbleChannelsView()
        case .activity: ApprovalPolicySettingsView()
        case .tasks: TaskBoardView()
        case .usage: MarbleUsageView()
        case .scheduled: ScheduledView()
        case .notifications: NotificationSettingsView()
        case .data: DataSettingsView()
        case .about: AboutSettingsView()
        }
    }
}

/// Settings: native grouped clusters, each opening its own screen.
struct SettingsView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var confirmStop = false

    var body: some View {
        List {
            Section {
                NavigationLink(value: MarbleSettingsRoute.connection) {
                    rowLabel(.connection, title: store.endpoint?.shortHost ?? "Host", detail: Text(store.statusLabel))
                }
                .accessibilityIdentifier("settings.connection")
                link(.marbles)
                link(.autonomy)
                link(.connectors)
                link(.channels)
                link(.pages)
                if store.signInRoutesAvailable == true {
                    link(.signIns)
                }
            }
            .marbleRowBackground()
            Section {
                NavigationLink(value: MarbleSettingsRoute.activity) {
                    rowLabel(.activity, detail: waiting > 0 ? Text("\(waiting) waiting") : nil)
                }
                .accessibilityIdentifier("settings.activity")
                NavigationLink(value: MarbleSettingsRoute.tasks) {
                    rowLabel(.tasks, detail: activeTaskCount > 0 ? Text("\(activeTaskCount) active") : nil)
                }
                .accessibilityIdentifier("settings.tasks")
                link(.usage)
                NavigationLink(value: MarbleSettingsRoute.scheduled) {
                    let count = store.routines.routines.count
                    rowLabel(.scheduled, detail: count > 0 ? Text("\(count)") : nil)
                }
                .accessibilityIdentifier("settings.scheduled")
            }
            .marbleRowBackground()
            Section {
                link(.notifications)
                link(.data)
                link(.about)
            }
            .marbleRowBackground()
            Section {
                Button(role: .destructive) {
                    confirmStop = true
                } label: {
                    MarbleSettingsLabel("Stop everything", systemImage: "stop.circle")
                        .foregroundStyle(.red)
                }
                .accessibilityIdentifier("settings.stopEverything")
                .disabled(store.changingHostPause)
            } footer: {
                Text("Cancels every running turn and pauses the host.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .marbleNativeScrollEdge()
        .safeAreaInset(edge: .bottom, spacing: 0) {
            MarbleHostNotices()
        }
        .navigationTitle("Settings")
        .navigationDestination(for: MarbleSettingsRoute.self) { $0.destination }
        .task { await store.probeSignInRoutes() }
        .alert("Pause the host?", isPresented: $confirmStop) {
            Button("Cancel", role: .cancel) {}
            Button("Stop everything", role: .destructive) {
                Task { await store.stopEverything() }
            }
        } message: {
            Text("This cancels every running turn and pauses the host. New messages wait until you resume.")
        }
    }

    private var waiting: Int {
        store.state.approvals.count + store.memory.suggestions.count
    }

    private var activeTaskCount: Int {
        var latest: [String: MarbleTask] = [:]
        for task in store.boardTasks + store.state.tasks {
            if task.sortDate >= (latest[task.id]?.sortDate ?? 0) { latest[task.id] = task }
        }
        return latest.values.filter(\.isActive).count
    }

    private func link(_ route: MarbleSettingsRoute) -> some View {
        NavigationLink(value: route) {
            rowLabel(route)
        }
        .accessibilityIdentifier("settings.\(route.rawValue)")
    }

    private func rowLabel(_ route: MarbleSettingsRoute, title: String? = nil, detail: Text? = nil) -> some View {
        MarbleSettingsLabel(title ?? route.title, systemImage: route.systemImage, detail: detail)
    }
}

struct MarbleAutonomySettingsView: View {
    @EnvironmentObject private var store: MarbleStore
    var marbleId: String? = nil
    @State private var settings = MarbleAutonomy()

    var body: some View {
        Form {
            Section {
                Toggle("Sign-ins", isOn: binding(\.signIn))
                    .disabled(true)
                    .accessibilityIdentifier("autonomy.signIn")
                Toggle("Payments and purchases", isOn: binding(\.payment))
                    .disabled(true)
                    .accessibilityIdentifier("autonomy.payment")
                Toggle("Sending or posting as you", isOn: binding(\.sendAsUser))
                    .disabled(true)
                    .accessibilityIdentifier("autonomy.sendAsUser")
                Toggle("Deleting things", isOn: binding(\.delete))
                    .accessibilityIdentifier("autonomy.delete")
                Toggle("Irreversible changes", isOn: binding(\.irreversible))
                    .accessibilityIdentifier("autonomy.irreversible")
                Toggle("Ask before everything", isOn: binding(\.askBeforeEverything))
                    .accessibilityIdentifier("autonomy.askBeforeEverything")
            } footer: {
                Text("Marbles read, browse, search and make changes you can undo on their own, and ask you first for anything switched on here.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("What Marbles can do on their own")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: marbleId) {
            await store.loadAutonomySettings()
            if let marbleId,
               let marble = store.prism.marbles.first(where: { $0.id == marbleId }) {
                settings = marble.card?.autonomy ?? store.hostAutonomy
            } else {
                settings = store.hostAutonomy
            }
        }
    }

    private func binding(_ keyPath: WritableKeyPath<MarbleAutonomy, Bool>) -> Binding<Bool> {
        Binding(
            get: { settings[keyPath: keyPath] },
            set: { value in
                var updated = settings
                updated[keyPath: keyPath] = value
                settings = updated
                Task { await store.setAutonomy(updated, marbleId: marbleId) }
            }
        )
    }
}

private struct MarbleSettingsLabel: View {
    let title: String
    let systemImage: String
    var detail: Text?

    init(_ title: String, systemImage: String, detail: Text? = nil) {
        self.title = title
        self.systemImage = systemImage
        self.detail = detail
    }

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: systemImage)
                .font(MarbleFont.body)
                .frame(width: 22)
                .accessibilityHidden(true)
            MarbleAdaptiveRow(spacing: 5) {
                Text(title).font(MarbleFont.body).lineLimit(1)
                if let detail {
                    detail
                        .marbleTrailingValue()
                        .fixedSize(horizontal: true, vertical: false)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
        }
        .accessibilityElement(children: .combine)
    }
}

/// The host this iPhone talks to, how the connection is, and how to leave it.
struct ConnectionSettingsView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var showsChangeHost = false

    var body: some View {
        Form {
            Section {
                MarbleValueRow("Host", value: store.endpoint?.shortHost ?? "Not connected")
                MarbleValueRow("Status", value: store.statusLabel)
                Button(store.connectionPaused ? "Connect" : "Reconnect now") { store.reconnect(force: true) }
            }
            .marbleRowBackground()
            Section {
                Toggle("Keep connection alive in background", isOn: $store.backgroundConnectionEnabled)
                    .accessibilityIdentifier("settings.backgroundConnection")
                if store.locationPermissionDenied {
                    Text("Allow location while using Marble in iPhone Settings to keep the connection open.")
                        .foregroundStyle(.secondary)
                }
            } footer: {
                Text("While connected, Marble uses low-accuracy location updates to stay online. This can use more battery, and iOS shows the location indicator. Marble does not save or send your location.")
            }
            .marbleRowBackground()
            Section {
                MarbleAppVersionRows()
                MarbleHostVersionRow()
            }
            .marbleRowBackground()
            Section {
                Button("Change host…") { showsChangeHost = true }
                Button("Sign out", role: .destructive) { store.signOut() }
            } footer: {
                Text("Signing out forgets this host and token on this iPhone.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .frame(maxWidth: 660)
        .frame(maxWidth: .infinity)
        .marbleSurface()
        .navigationTitle("Connection")
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $showsChangeHost) {
            NavigationStack { ChangeHostView() }
                .marbleSheetSurface()
        }
    }
}

/// Which model answers, what Marble may do, and what it remembers.
struct MarblesModelsSettingsView: View {
    var body: some View {
        List {
            Section {
                NavigationLink { ModelSettingsView() } label: { MarbleSettingsLabel("Model", systemImage: "cpu") }
                NavigationLink { PermissionsView() } label: { MarbleSettingsLabel("Permissions", systemImage: "hand.raised") }
                NavigationLink { MemoryView() } label: { MarbleSettingsLabel("Memory", systemImage: "brain") }
                NavigationLink { WhatMarbleCanUseView() } label: {
                    MarbleSettingsLabel("What Marble can use", systemImage: "wrench.and.screwdriver")
                }
            } footer: {
                Text("Edit each agent’s personality and appearance in Agents.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Agents and models")
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// Alerts and spoken replies on this iPhone.
struct NotificationSettingsView: View {
    @EnvironmentObject private var store: MarbleStore

    var body: some View {
        Form {
            Section {
                Toggle("Alerts on this iPhone", isOn: Binding(
                    get: { store.localNotificationsEnabled },
                    set: { store.localNotificationsEnabled = $0 }
                ))
                Toggle("Read replies aloud", isOn: Binding(
                    get: { store.voice.enabled },
                    set: { _ in Task { await store.toggleVoice() } }
                ))
            } footer: {
                Text("Marble alerts you to new replies in other chats. With background connection enabled, alerts can also arrive while Marble is in the background.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Notifications")
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// Export and clearing.
struct DataSettingsView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var confirmClearEveryone = false
    @State private var exportURL: URL?

    var body: some View {
        Form {
            Section {
                Button("Export all chats") {
                    Task { exportURL = await store.exportFile() }
                }
                if let exportURL {
                    ShareLink(item: exportURL) {
                        Label("Share \(exportURL.lastPathComponent)", systemImage: "square.and.arrow.up")
                    }
                }
            }
            .marbleRowBackground()
            Section {
                Button("Clear the Everyone chat", role: .destructive) {
                    confirmClearEveryone = true
                }
            } footer: {
                Text("Clearing Everyone erases what was said there, including agent replies. Private chats are untouched.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Chats and data")
        .navigationBarTitleDisplayMode(.inline)
        .confirmationDialog(
            "Clear the Everyone chat?",
            isPresented: $confirmClearEveryone,
            titleVisibility: .visible
        ) {
            Button("Clear Everyone", role: .destructive) {
                Task { await store.clearEveryone() }
            }
        } message: {
            Text("Everything in the shared chat is erased. Other chats stay.")
        }
    }
}

/// This app's version and the host's facts.
struct AboutSettingsView: View {
    var body: some View {
        List {
            Section {
                MarbleAppVersionRows()
                MarbleHostVersionRow()
                NavigationLink("About this host") { AboutHostView() }
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("About")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct MarbleAppVersionRows: View {
    var body: some View {
        MarbleValueRow("App version", value: versionLabel)
        if let commit = MarbleStore.appCommit, !commit.isEmpty, !commit.hasPrefix("$(") {
            MarbleValueRow("App commit", value: String(commit.prefix(12)))
        }
    }

    private var versionLabel: String {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "dev"
        guard let build = info?["CFBundleVersion"] as? String, !build.isEmpty else { return version }
        return "\(version) (\(build))"
    }
}

private struct MarbleHostVersionRow: View {
    @EnvironmentObject private var store: MarbleStore

    var body: some View {
        if let build = store.hostBuild {
            MarbleValueRow("Host version", value: "\(build.version) · \(build.gitCommitShort)")
        } else {
            Text("Host version unknown (older host — update it)")
                .foregroundStyle(.secondary)
        }
    }
}

/// Host address + token, validated before it is saved.
struct ChangeHostView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var address = ""
    @State private var token = ""
    @State private var checking = false
    @State private var note: String?

    var body: some View {
        Form {
            Section(header: MarbleSectionHeader("Host")) {
                TextField("https://marble.example.ts.net", text: $address)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.URL)
                SecureField("Access token", text: $token)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
            }
            .marbleRowBackground()
            Section {
                Button(checking ? "Checking…" : "Save") { changeHost() }
                    .disabled(checking)
                if let note {
                    Text(note)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            } footer: {
                Text("The address is checked against the host before it is saved. The token is kept in the iOS keychain.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Change host")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") { dismiss() }
            }
        }
        .onAppear {
            address = store.endpoint?.baseURL.absoluteString ?? ""
        }
    }

    private func changeHost() {
        checking = true
        let rawAddress = address
        let rawToken = token.trimmingCharacters(in: .whitespacesAndNewlines)
        Task {
            defer { checking = false }
            let (verdict, endpoint) = await MarbleProbe.check(host: rawAddress, token: rawToken)
            guard verdict != .cancelled, !Task.isCancelled else { return }
            if verdict.isReady, let endpoint {
                store.apply(endpoint)
                dismiss()
            }
            note = verdict.message
        }
    }
}

/// How much Marble may do on its own: the three host postures in plain words.
struct PermissionsView: View {
    @EnvironmentObject private var store: MarbleStore

    var body: some View {
        Form {
            Section {
                permissionRow("observe", "Read only")
                permissionRow("workspace", "Ask before changes")
                permissionRow("unattended", "Don't ask")
            } footer: {
                Text(footer)
            }
            .marbleRowBackground()

            Section(header: MarbleSectionHeader("Always allowed")) {
                if store.control.grants.isEmpty {
                    Text("Nothing is always allowed yet. Allow once inside a chat's approval and it lands here.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                ForEach(store.control.grants) { grant in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(grant.tool)
                            .font(.subheadline)
                        Text(grant.scopeLabel)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                    .fixedSize(horizontal: false, vertical: true)
                    .swipeActions(edge: .trailing) {
                        Button("Remove", role: .destructive) {
                            Task { await store.revokeGrant(grant.id) }
                        }
                    }
                }
            }
            .marbleRowBackground()

            Section(header: MarbleSectionHeader("Off-limits folders")) {
                if store.control.deniedPaths.isEmpty {
                    Text("No folders are off-limits.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                ForEach(store.control.deniedPaths, id: \.self) { path in
                    Text(path).font(.subheadline).fixedSize(horizontal: false, vertical: true)
                }
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("Permissions")
        .navigationBarTitleDisplayMode(.inline)
    }

    private var footer: String {
        switch store.control.profile {
        case "observe": return "Marble can read the workspace but never changes it."
        case "unattended": return "Marble acts without asking. Off-limits folders still apply."
        default: return "Marble asks you before each change unless it's always allowed."
        }
    }

    private func permissionRow(_ profile: String, _ title: String) -> some View {
        Button {
            Task { await store.setProfile(profile) }
        } label: {
            HStack {
                Text(title).foregroundStyle(.primary)
                Spacer()
                if store.control.profile == profile {
                    Image(systemName: "checkmark").foregroundStyle(.tint)
                }
            }
        }
    }
}

/// Model choice: empty means the host's engine default. Each Marble can
/// inherit that fallback or choose a model through the per-marble host route.
struct ModelSettingsView: View {
    @EnvironmentObject private var store: MarbleStore

    var body: some View {
        Form {
            if let error = store.modelError {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                        Button("Reload models") {
                            Task { await store.loadModels() }
                        }
                    }
                }
                .marbleRowBackground()
            }
            ModelPickerRow()
            if !store.prism.marbles.isEmpty {
                ForEach(store.prism.marbles) { marble in
                    MarblePerMarbleModelPickerRow(marble: marble)
                }
            }
        }
        .marbleFormBackground()
        .navigationTitle("Model")
        .navigationBarTitleDisplayMode(.inline)
        .task { await store.loadModels() }
    }
}

/// Facts about the host this iPhone talks to, plus a read-only tool list.
struct AboutHostView: View {
    @EnvironmentObject private var store: MarbleStore

    var body: some View {
        Form {
            Section(header: MarbleSectionHeader("Host")) {
                if let address = store.endpoint?.displayHost {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("Address").font(MarbleFont.body)
                        Text(address)
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.muted)
                            .textSelection(.enabled)
                    }
                    Button {
                        UIPasteboard.general.string = address
                    } label: {
                        Label("Copy address", systemImage: "document.on.document")
                    }
                } else {
                    MarbleValueRow("Address", value: "Not connected")
                }
                MarbleHostVersionRow()
                MarbleValueRow("Engine", value: store.engineHealth?.health ?? "unknown")
                MarbleValueRow("Provider", value: providerText)
            }
            .marbleRowBackground()
            Section {
                NavigationLink("What Marble can use") { WhatMarbleCanUseView() }
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .navigationTitle("About this host")
        .navigationBarTitleDisplayMode(.inline)
        .task { await store.loadProviderStatus() }
    }

    private var providerText: String {
        guard let status = store.providerStatus else { return "Checking…" }
        let name = status.core?.provider ?? "Provider"
        return status.ready == true ? "\(name), signed in" : "\(name), needs a key"
    }
}

/// One Marble's model picker. Empty means the host-wide fallback above.
private struct MarblePerMarbleModelPickerRow: View {
    let marble: MarblePrismMarble
    @EnvironmentObject private var store: MarbleStore
    @State private var selection = ""
    @State private var saving = false
    @State private var restartRequired = false
    @State private var customDraft = ""

    var body: some View {
        Section {
            Picker("Model", selection: Binding(get: { selection }, set: { choose($0) })) {
                Text("Host default").tag("")
                if !selection.isEmpty,
                   !store.availableModels.contains(where: { $0.id == selection }) {
                    Text(selection)
                        .fixedSize(horizontal: false, vertical: true)
                        .tag(selection)
                }
                ForEach(store.availableModels) { model in
                    Text(model.id)
                        .fixedSize(horizontal: false, vertical: true)
                        .tag(model.id)
                }
            }
            .disabled(saving)

            DisclosureGroup("Use a custom model") {
                TextField("Custom model identifier", text: $customDraft)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Button("Use custom model") {
                    let model = customDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                    if model == selection {
                        customDraft = ""
                    } else {
                        choose(model, clearCustomDraft: true)
                    }
                }
                .disabled(saving || customDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }

            Text("Answers with \(effectiveLabel)")
                .font(.footnote)
                .foregroundStyle(.secondary)
            if restartRequired {
                Text("Marble restarts before using the new model.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        } header: {
            Text(marble.name)
                .font(.footnote.weight(.semibold))
                .foregroundStyle(MarbleTheme.muted)
                .textCase(nil)
        } footer: {
            Text("Host default inherits the model chosen above.")
        }
        .marbleRowBackground()
        .onAppear {
            selection = store.modelSelection(for: marble.id)
        }
        .onChange(of: store.modelSelection(for: marble.id)) { _, newSelection in
            if !saving {
                selection = newSelection
                restartRequired = false
            }
        }
    }

    private var effectiveLabel: String {
        let model = store.effectiveModel(for: marble.id)
        return model.isEmpty ? "the engine default" : model
    }

    private func choose(_ model: String, clearCustomDraft: Bool = false) {
        guard !saving, model != selection else { return }
        let previous = selection
        selection = model
        saving = true
        restartRequired = false
        Task {
            if let reply = await store.setMarbleModel(marble.id, model: model) {
                restartRequired = reply.restartRequired
                if clearCustomDraft { customDraft = "" }
            } else {
                selection = previous
            }
            saving = false
        }
    }
}

/// Host-wide model choice from Core's model list, or a custom id; empty means
/// the engine default.
private struct ModelPickerRow: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var draft = ""
    @State private var saving = false

    var body: some View {
        Section {
            Picker("Model", selection: Binding(get: { store.model }, set: choose)) {
                Text("Engine default").tag("")
                if !store.model.isEmpty, !store.availableModels.contains(where: { $0.id == store.model }) {
                    Text(store.model)
                        .fixedSize(horizontal: false, vertical: true)
                        .tag(store.model)
                }
                ForEach(store.availableModels) { model in
                    Text(model.id)
                        .fixedSize(horizontal: false, vertical: true)
                        .tag(model.id)
                }
            }
            .pickerStyle(.inline)
            .labelsHidden()
            .disabled(saving)
        }
        .marbleRowBackground()
        Section {
            TextField("Model identifier", text: $draft)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            Button("Use custom model") {
                choose(draft.trimmingCharacters(in: .whitespacesAndNewlines))
            }
            .disabled(saving || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        } header: {
            MarbleSectionHeader("Custom model")
        }
        .marbleRowBackground()
    }

    private func choose(_ model: String) {
        guard !saving, model != store.model else { return }
        saving = true
        Task {
            await store.setModel(model.isEmpty ? nil : model)
            if store.model == model { draft = "" }
            saving = false
        }
    }
}

/// Settings -> Approvals (A13): policy and standing grants only, with a link to
/// the Activity tab for run history and live approvals.
struct ApprovalPolicySettingsView: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel
    @State private var savingProfile = false

    var body: some View {
        Form {
            Section {
                ForEach(store.control.profiles) { option in
                    Button {
                        guard !savingProfile, store.control.profile != option.id else { return }
                        savingProfile = true
                        Task {
                            await store.setProfile(option.id)
                            savingProfile = false
                        }
                    } label: {
                        HStack(alignment: .top, spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(option.label)
                                    .font(MarbleFont.bodyMedium)
                                    .foregroundStyle(MarbleTheme.ink)
                                Text(option.description)
                                    .font(MarbleFont.footnote)
                                    .foregroundStyle(MarbleTheme.muted)
                            }
                            Spacer(minLength: 8)
                            if store.control.profile == option.id {
                                Image(systemName: "checkmark")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(MarbleTheme.tint)
                            }
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(savingProfile)
                }
            } header: {
                MarbleSectionHeader("Tool approval policy")
            } footer: {
                Text("Applies to workspace file writes and shell commands across agents.")
            }
            .marbleRowBackground()

            Section {
                if store.control.grants.isEmpty {
                    Text("No remembered grants yet.")
                        .font(MarbleFont.footnote)
                        .foregroundStyle(MarbleTheme.muted)
                } else {
                    ForEach(store.control.grants) { grant in
                        HStack(spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(MarbleDecisionWords.action(tool: grant.tool))
                                    .font(MarbleFont.bodyMedium)
                                    .foregroundStyle(MarbleTheme.ink)
                                Text(grant.scopeLabel)
                                    .font(MarbleFont.footnote)
                                    .foregroundStyle(MarbleTheme.muted)
                            }
                            Spacer(minLength: 8)
                            Button("Revoke", role: .destructive) {
                                Task { await store.revokeGrant(grant.id) }
                            }
                            .font(MarbleFont.footnoteMedium)
                            .buttonStyle(.borderless)
                        }
                    }
                }
            } header: {
                MarbleSectionHeader("Remembered grants")
            }
            .marbleRowBackground()

            Section {
                Button {
                    navigation.selectTab(.activity)
                } label: {
                    HStack {
                        Label("Open Activity", systemImage: "bolt.horizontal.circle")
                            .font(MarbleFont.body)
                            .foregroundStyle(MarbleTheme.ink)
                        Spacer()
                        MarbleTrailingValue(
                            store.state.approvals.isEmpty
                                ? "History"
                                : "\(store.state.approvals.count) pending"
                        )
                    }
                }
                .accessibilityIdentifier("settings.approvals.openActivity")
            } footer: {
                Text("Run history, tool calls, and pending approvals live in the Activity tab.")
            }
            .marbleRowBackground()
        }
        .marbleFormBackground()
        .marbleNativeScrollEdge()
        .navigationTitle("Approvals")
        .navigationBarTitleDisplayMode(.inline)
    }
}
