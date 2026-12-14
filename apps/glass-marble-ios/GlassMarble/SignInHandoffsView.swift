import SwiftUI

struct SignInHandoffsView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var creatingProfile = false
    @State private var creatingHandoff = false
    @State private var deletingProfile: MarbleBrowserProfile?

    private var openHandoffs: [MarbleSignInHandoff] {
        store.signInHandoffs.filter(\.isCurrentlyOpen)
    }

    var body: some View {
        List {
            if store.signInRoutesAvailable == false {
                Section {
                    Label("Browser sign-ins are not supported by this host.", systemImage: "person.badge.key")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                .marbleRowBackground()
            } else {
            if let error = store.signInHandoffsError {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                        Button("Reload sign-ins") {
                            Task { await store.loadSignInHandoffs() }
                        }
                    }
                }
                .marbleRowBackground()
            }

            Section {
                if store.signInHandoffsLoading && store.signInHandoffs.isEmpty {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading sign-ins…")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                } else if openHandoffs.isEmpty {
                    Text("No sign-in is waiting.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(openHandoffs) { handoff in
                        NavigationLink {
                            SignInHandoffDetailView(handoffID: handoff.id, fallback: handoff)
                        } label: {
                            SignInHandoffRow(handoff: handoff)
                        }
                    }
                }
                Button {
                    creatingHandoff = true
                } label: {
                    Label("Start a sign-in", systemImage: "plus.circle")
                }
                .disabled(store.browserProfiles.isEmpty)
            } header: {
                MarbleSectionHeader("Waiting for you")
            } footer: {
                Text("The browser stays on your host. Open the live frame, sign in there, then finish the handoff so the marble can continue.")
            }
            .marbleRowBackground()

            Section {
                if store.browserProfiles.isEmpty {
                    Text("No browser profiles reported yet.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(store.browserProfiles) { profile in
                        HStack(alignment: .firstTextBaseline) {
                            VStack(alignment: .leading, spacing: 3) {
                                Text(profile.name)
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(MarbleTheme.ink)
                                Text(profileDetail(profile))
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            Spacer()
                            if profile.persistent {
                                Text("Persistent")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .swipeActions {
                            Button("Delete", role: .destructive) {
                                deletingProfile = profile
                            }
                        }
                    }
                }
                Button {
                    creatingProfile = true
                } label: {
                    Label("New browser profile", systemImage: "plus.circle")
                }
            } header: {
                MarbleSectionHeader("Browser profiles")
            } footer: {
                Text("Each marble can keep a persistent browser profile. Passwords and one-time codes are typed only by you or through a secret-fill approval.")
            }
            .marbleRowBackground()
            }

        }
        .marbleFormBackground()
        .navigationTitle("Sign-ins")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: store.signInHandoffs.contains(where: \.isCurrentlyOpen)) {
            await store.loadSignInHandoffs()
            while !Task.isCancelled && store.signInHandoffs.contains(where: \.isCurrentlyOpen) {
                try? await Task.sleep(for: .seconds(15))
                guard !Task.isCancelled else { return }
                await store.loadSignInHandoffs()
            }
        }
        .refreshable { await store.loadSignInHandoffs() }
        .sheet(isPresented: $creatingProfile) {
            BrowserProfileSheet()
        }
        .sheet(isPresented: $creatingHandoff) {
            SignInHandoffSheet()
        }
        .confirmationDialog("Delete this browser profile?", isPresented: Binding(
            get: { deletingProfile != nil },
            set: { if !$0 { deletingProfile = nil } }
        ), titleVisibility: .visible, presenting: deletingProfile) { profile in
            Button("Delete", role: .destructive) {
                Task { await store.deleteBrowserProfile(profile) }
            }
        } message: { profile in
            Text("\(profile.name) keeps cookies and other signed-in browser state on the host.")
        }
    }

    private func profileDetail(_ profile: MarbleBrowserProfile) -> String {
        let owner = store.prism.marbles.first { $0.id == profile.marbleId }?.name ?? profile.marbleId
        var parts = [owner]
        if profile.lastUsedAt > 0 {
            parts.append("used \(signInDate(profile.lastUsedAt).formatted(.relative(presentation: .named)))")
        } else if profile.createdAt > 0 {
            parts.append("created \(signInDate(profile.createdAt).formatted(.relative(presentation: .named)))")
        }
        return parts.joined(separator: " · ")
    }
}

private struct SignInHandoffRow: View {
    @EnvironmentObject private var store: MarbleStore
    let handoff: MarbleSignInHandoff

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: handoff.isCurrentlyOpen ? "person.badge.key" : "checkmark.circle")
                .foregroundStyle(handoff.isCurrentlyOpen ? MarbleTheme.waiting : MarbleTheme.ready)
                .frame(width: 22)
            VStack(alignment: .leading, spacing: 3) {
                Text(handoff.originHost.isEmpty ? "Browser sign-in" : handoff.originHost)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
            Spacer()
            Text(handoff.isExpired ? "Expired" : handoff.status.capitalized)
                .font(.caption.weight(.medium))
                .foregroundStyle(handoff.isCurrentlyOpen ? MarbleTheme.waiting : .secondary)
        }
        .padding(.vertical, 3)
    }

    private var detail: String {
        let owner = store.prism.marbles.first { $0.id == handoff.marbleId }?.name ?? handoff.marbleId
        var parts = [owner]
        if handoff.expiresAt > 0, handoff.isCurrentlyOpen {
            parts.append("expires \(signInDate(handoff.expiresAt).formatted(.relative(presentation: .named)))")
        } else if handoff.createdAt > 0 {
            parts.append(signInDate(handoff.createdAt).formatted(.relative(presentation: .named)))
        }
        return parts.joined(separator: " · ")
    }
}

struct SignInHandoffDetailView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let handoffID: String
    let fallback: MarbleSignInHandoff
    @State private var showsDesktop = false
    @State private var actionRunning = false

    private var handoff: MarbleSignInHandoff {
        store.signInHandoffs.first { $0.id == handoffID } ?? fallback
    }

    var body: some View {
        Form {
            Section {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .firstTextBaseline) {
                        Text(handoff.originHost.isEmpty ? "Browser sign-in" : handoff.originHost)
                            .font(.headline)
                            .foregroundStyle(MarbleTheme.ink)
                        Spacer()
                        Text(handoff.isExpired ? "Expired" : handoff.status.capitalized)
                            .font(.caption.weight(.medium))
                            .foregroundStyle(handoff.isCurrentlyOpen ? MarbleTheme.waiting : .secondary)
                    }
                    Text("Use the host browser frame to sign in. Marble cannot type passwords or one-time codes.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(.vertical, 2)
            }
            .marbleRowBackground()

            if handoff.isCurrentlyOpen {
                Section {
                    Button {
                        showsDesktop = true
                        Task { try? await store.setDesktopControl(.take) }
                    } label: {
                        VStack(alignment: .leading, spacing: 8) {
                            MarbleDesktopThumbnail(width: nil, height: 210, cornerRadius: 12)
                            Label("Open live browser", systemImage: "rectangle.expand.vertical")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(MarbleTheme.tint)
                        }
                    }
                    .buttonStyle(.plain)
                } header: {
                    MarbleSectionHeader("Host browser")
                } footer: {
                    Text("The live view forwards touch and keyboard input through the host's existing desktop transport.")
                }
                .marbleRowBackground()
            }

            Section {
                LabeledContent("Agent", value: ownerName)
                if !handoff.origin.isEmpty { LabeledContent("Origin", value: handoff.displayOrigin) }
                if !profileName.isEmpty { LabeledContent("Profile", value: profileName) }
                if handoff.createdAt > 0 { LabeledContent("Created", value: signInDate(handoff.createdAt).formatted(date: .abbreviated, time: .shortened)) }
                if handoff.expiresAt > 0 { LabeledContent("Expires", value: signInDate(handoff.expiresAt).formatted(date: .abbreviated, time: .shortened)) }
                if handoff.resolvedAt > 0 { LabeledContent("Resolved", value: signInDate(handoff.resolvedAt).formatted(date: .abbreviated, time: .shortened)) }
            } header: {
                MarbleSectionHeader("Details")
            }
            .marbleRowBackground()

            if handoff.isCurrentlyOpen {
                Section {
                    Button {
                        run { await store.completeSignInHandoff(id: handoff.id) }
                    } label: {
                        Label("I finished signing in", systemImage: "checkmark.circle")
                    }
                    Button {
                        Task { await store.loadSignInHandoffs() }
                    } label: {
                        Label("Check status", systemImage: "arrow.clockwise")
                    }
                    Button(role: .destructive) {
                        run { await store.cancelSignInHandoff(id: handoff.id) }
                    } label: {
                        Label("Cancel sign-in", systemImage: "xmark.circle")
                    }
                } header: {
                    MarbleSectionHeader("Actions")
                } footer: {
                    Text("Completing or cancelling resumes the paused task on the host.")
                }
                .marbleRowBackground()
                .disabled(actionRunning)
            }

            if let error = store.signInHandoffsError {
                Section {
                    Text(error)
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.problem)
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Sign-in")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            await store.loadSignInHandoffs()
            while !Task.isCancelled && handoff.isCurrentlyOpen {
                try? await Task.sleep(for: .seconds(5))
                guard !Task.isCancelled else { return }
                await store.loadSignInHandoffs()
            }
        }
        .fullScreenCover(isPresented: $showsDesktop) {
            MarbleDesktopLiveView(conversationId: handoff.conversationId.isEmpty ? nil : handoff.conversationId, signInNote: true)
                .environmentObject(store)
        }
        .onChange(of: handoff.status) { _, status in
            if status == "completed" { dismiss() }
        }
    }

    private var ownerName: String {
        store.prism.marbles.first { $0.id == handoff.marbleId }?.name ?? handoff.marbleId
    }

    private var profileName: String {
        store.browserProfiles.first { $0.id == handoff.profileId }?.name ?? handoff.profileId
    }

    private func run(_ operation: @escaping () async -> Bool) {
        guard !actionRunning else { return }
        actionRunning = true
        Task {
            _ = await operation()
            actionRunning = false
        }
    }
}

private struct SignInHandoffSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var marbleId = "marble"
    @State private var profileId = ""
    @State private var origin = ""
    @State private var saving = false

    private var profiles: [MarbleBrowserProfile] {
        store.browserProfiles.filter { $0.marbleId == marbleId }
    }

    private var originComponents: URLComponents? {
        var value = origin.trimmingCharacters(in: .whitespacesAndNewlines)
        if !value.isEmpty && !value.contains("://") { value = "https://" + value }
        guard var components = URLComponents(string: value),
              ["http", "https"].contains(components.scheme?.lowercased() ?? ""),
              components.host?.isEmpty == false else { return nil }
        components.user = nil
        components.password = nil
        components.path = ""
        components.query = nil
        components.fragment = nil
        return components
    }

    private var normalizedOrigin: String {
        originComponents?.string ?? ""
    }

    private var validOrigin: Bool {
        originComponents != nil
    }

    private var canSave: Bool {
        !profileId.isEmpty && validOrigin && !saving
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    if !store.prism.marbles.isEmpty {
                        Picker("Agent", selection: $marbleId) {
                            ForEach(store.prism.marbles) { marble in
                                Text(marble.name).tag(marble.id)
                            }
                        }
                    }
                    if profiles.isEmpty {
                        Text("Create a browser profile for this agent first.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    } else {
                        Picker("Browser profile", selection: $profileId) {
                            ForEach(profiles) { profile in
                                Text(profile.name).tag(profile.id)
                            }
                        }
                    }
                    TextField("Site or origin", text: $origin, prompt: Text("example.com"))
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                } footer: {
                    Text("The host opens this origin in the selected governed browser profile.")
                }
                .marbleRowBackground()

                if let error = store.signInHandoffsError {
                    Section {
                        Text(error)
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                    .marbleRowBackground()
                }
            }
            .marbleFormBackground()
            .navigationTitle("Start sign-in")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Start") {
                        guard canSave else { return }
                        saving = true
                        Task {
                            let created = await store.createSignInHandoff(
                                marbleId: marbleId,
                                profileId: profileId,
                                origin: normalizedOrigin
                            )
                            saving = false
                            if created != nil { dismiss() }
                        }
                    }
                    .disabled(!canSave)
                }
            }
            .onAppear(perform: chooseDefaults)
            .onChange(of: store.browserProfiles) { chooseDefaults() }
            .onChange(of: store.prism.marbles) { chooseDefaults() }
            .onChange(of: marbleId) {
                profileId = profiles.first?.id ?? ""
            }
        }
        .marbleSheetSurface()
    }

    private func chooseDefaults() {
        if !store.prism.marbles.contains(where: { $0.id == marbleId }) || profiles.isEmpty,
           let withProfile = store.prism.marbles.first(where: { marble in
               store.browserProfiles.contains { $0.marbleId == marble.id }
           }) {
            marbleId = withProfile.id
        } else if let first = store.prism.marbles.first,
                  !store.prism.marbles.contains(where: { $0.id == marbleId }) {
            marbleId = first.id
        }
        if profileId.isEmpty || !profiles.contains(where: { $0.id == profileId }) {
            profileId = profiles.first?.id ?? ""
        }
    }
}

private struct BrowserProfileSheet: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @State private var marbleId = "marble"
    @State private var name = ""
    @State private var saving = false

    private var canSave: Bool {
        !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !saving
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    if store.prism.marbles.isEmpty {
                        Text("Marble")
                    } else {
                        Picker("Agent", selection: $marbleId) {
                            ForEach(store.prism.marbles) { marble in
                                Text(marble.name).tag(marble.id)
                            }
                        }
                    }
                    TextField("Profile name", text: $name)
                } footer: {
                    Text("Profile names become safe host directory names. Browser credentials stay on the host.")
                }
                .marbleRowBackground()

                if let error = store.signInHandoffsError {
                    Section {
                        Text(error)
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                    .marbleRowBackground()
                }
            }
            .marbleFormBackground()
            .navigationTitle("Browser profile")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Create") {
                        guard canSave else { return }
                        saving = true
                        Task {
                            let created = await store.createBrowserProfile(
                                marbleId: marbleId,
                                name: name.trimmingCharacters(in: .whitespacesAndNewlines)
                            )
                            saving = false
                            if created != nil { dismiss() }
                        }
                    }
                    .disabled(!canSave)
                }
            }
            .onAppear {
                if let first = store.prism.marbles.first, !store.prism.marbles.contains(where: { $0.id == marbleId }) {
                    marbleId = first.id
                }
            }
        }
        .marbleSheetSurface()
    }
}

private func signInDate(_ raw: UInt64) -> Date {
    let seconds = raw >= 100_000_000_000 ? Double(raw) / 1_000 : Double(raw)
    return Date(timeIntervalSince1970: seconds)
}
