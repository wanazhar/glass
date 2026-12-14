import SwiftUI

/// Host-managed connectors and the exact capability grants each Marble has
/// given them. Credentials are write-only on the host; this screen only notes
/// their presence and never asks the host to return secret material.
struct ConnectorsView: View {
    @EnvironmentObject private var store: MarbleStore

    var body: some View {
        Form {
            if let error = store.connectorsError {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                        Button("Reload connectors") {
                            Task { await store.loadConnectors() }
                        }
                    }
                }
                .marbleRowBackground()
            }

            if store.connectorsLoading && store.connectors.isEmpty {
                Section {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading connectors…")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .marbleRowBackground()
            } else if store.connectors.isEmpty && store.connectorsError == nil {
                Section {
                    Text("No connectors are configured on this host.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } footer: {
                    Text("Connectors are configured on the host. This iPhone can sign in through the governed browser and change what each Marble is allowed to use.")
                }
                .marbleRowBackground()
            }

            ForEach(store.connectors) { connector in
                ConnectorSection(connector: connector)
            }
        }
        .marbleFormBackground()
        .navigationTitle("Connectors")
        .navigationBarTitleDisplayMode(.inline)
        .task { await store.loadConnectors() }
        .refreshable { await store.loadConnectors() }
    }
}

private struct ConnectorSection: View {
    let connector: MarbleConnector
    @EnvironmentObject private var store: MarbleStore
    @State private var savingGrant = false
    @State private var startingOAuth = false
    @State private var oauthFlow: MarbleConnectorOAuth?

    var body: some View {
        Section {
            VStack(alignment: .leading, spacing: 5) {
                HStack(alignment: .firstTextBaseline) {
                    Text(connector.name)
                        .font(.body.weight(.semibold))
                    Spacer()
                    Text(connector.enabled ? "On" : "Off")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(connector.enabled ? .secondary : MarbleTheme.problem)
                }
                Text(summary)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                Text("For \(store.connectorMarbleName(connector.marbleId))")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                if connector.credentialRef != nil {
                    Label("Credentials stay in the Marble vault", systemImage: "lock.fill")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                if !connector.lastError.isEmpty {
                    Text(connector.lastError)
                        .font(.footnote)
                        .foregroundStyle(MarbleTheme.problem)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if !connector.scopes.isEmpty {
                    Text("Service scopes: \(connector.scopes.joined(separator: ", "))")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if !connector.tools.isEmpty {
                    Text(toolSummary)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(.vertical, 2)

            if needsOAuth {
                Button {
                    startOAuth()
                } label: {
                    Label(oauthButtonTitle, systemImage: "person.badge.key")
                        .font(.subheadline.weight(.medium))
                }
                .disabled(startingOAuth)
                if startingOAuth {
                    ProgressView()
                        .controlSize(.small)
                }
            }

            if connector.grants.isEmpty {
                Text("No permissions granted.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(connector.grants) { grant in
                    HStack(alignment: .firstTextBaseline) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(grant.scopeLabel)
                                .font(.subheadline)
                            Text(grantDetail(grant))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Revoke", role: .destructive) {
                            revoke(grant)
                        }
                        .font(.subheadline)
                        .disabled(savingGrant)
                    }
                }
            }

            if !missingScopes.isEmpty {
                ForEach(missingScopes, id: \.self) { scope in
                    Button {
                        grant(scope)
                    } label: {
                        Label("Allow \(scopeLabel(scope).lowercased())", systemImage: "plus.circle")
                    }
                    .disabled(savingGrant)
                }
            }
        } footer: {
            Text("Grants let \(store.connectorMarbleName(connector.marbleId)) use this connector while it is on. Revoking one stops future uses.")
        }
        .marbleRowBackground()
        .sheet(item: $oauthFlow) { flow in
            ConnectorOAuthView(flow: flow, connector: connector)
        }
    }

    private var needsOAuth: Bool {
        connector.enabled && ["required", "pending", "expired", "error"].contains(connector.auth.status)
    }

    private var oauthButtonTitle: String {
        switch connector.auth.status {
        case "pending": return "Continue sign-in"
        case "expired": return "Sign in again"
        case "error": return "Retry sign-in"
        default: return "Sign in"
        }
    }

    private var pendingOAuthFlow: MarbleConnectorOAuth? {
        store.pendingConnectorOAuthFlow(for: connector.id)
    }

    private func startOAuth() {
        guard !startingOAuth else { return }
        startingOAuth = true
        Task {
            if connector.auth.status == "pending" {
                if pendingOAuthFlow == nil { await store.refresh() }
                if let flow = pendingOAuthFlow {
                    startingOAuth = false
                    oauthFlow = flow
                    return
                }
            }
            let flow = await store.startConnectorOAuth(connector)
            startingOAuth = false
            if let flow { oauthFlow = flow }
        }
    }

    private func grant(_ scope: String) {
        guard !savingGrant else { return }
        savingGrant = true
        Task {
            await store.grantConnector(connector, scope: scope)
            savingGrant = false
        }
    }

    private func revoke(_ grant: MarbleConnectorGrant) {
        guard !savingGrant else { return }
        savingGrant = true
        Task {
            await store.revokeConnectorGrant(connector, grant: grant)
            savingGrant = false
        }
    }

    private var summary: String {
        var parts = [connector.kindLabel, connector.auth.label]
        if let url = connector.url, !url.isEmpty {
            parts.append(URLComponents(string: url)?.host ?? "Configured URL")
        } else if let command = connector.transport?.command, !command.isEmpty {
            parts.append(command)
        }
        return parts.joined(separator: " · ")
    }

    private var toolSummary: String {
        let names = connector.tools.prefix(3).map(\.name)
        var text = "Tools: \(names.joined(separator: ", "))"
        if connector.tools.count > names.count {
            text += ", +\(connector.tools.count - names.count) more"
        }
        return text
    }

    private var missingScopes: [String] {
        // Connector `scopes` are upstream service scopes such as GitHub's
        // `repo`; control grants use the contract's action verbs.
        ["write", "send", "delete"].filter { scope in
            !connector.grants.contains { $0.scope == scope }
        }
    }

    private func scopeLabel(_ scope: String) -> String {
        switch scope {
        case "read": return "Read"
        case "write": return "Write"
        case "send": return "Send"
        case "delete": return "Delete"
        default: return scope.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }

    private func grantDetail(_ grant: MarbleConnectorGrant) -> String {
        var parts: [String] = []
        if grant.createdAt > 0 {
            let date = Date(timeIntervalSince1970: Double(grant.createdAt) / 1000)
            parts.append("Allowed \(date.formatted(date: .abbreviated, time: .shortened))")
        }
        parts.append(grant.uses == 0 ? "Not used yet" : grant.uses == 1 ? "Used once" : "Used \(grant.uses) times")
        return parts.joined(separator: " · ")
    }
}
