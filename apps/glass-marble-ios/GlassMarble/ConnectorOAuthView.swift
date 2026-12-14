import SwiftUI

struct ConnectorOAuthView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    let flow: MarbleConnectorOAuth
    let connector: MarbleConnector?
    @State private var code = ""
    @State private var oauthState = ""
    @State private var showsDesktop = false
    @State private var actionRunning = false
    @State private var confirmCancel = false

    private var currentConnector: MarbleConnector? {
        store.connectors.first { $0.id == flow.connectorId } ?? connector
    }

    private var isConnected: Bool {
        currentConnector?.auth.status == "connected"
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(alignment: .firstTextBaseline) {
                            Text(currentConnector?.name ?? "Connector sign-in")
                                .font(.headline)
                                .foregroundStyle(MarbleTheme.ink)
                            Spacer()
                            Text(currentConnector?.auth.label ?? "Sign-in in progress")
                                .font(.caption.weight(.medium))
                                .foregroundStyle(isConnected ? MarbleTheme.ready : MarbleTheme.waiting)
                                .multilineTextAlignment(.trailing)
                        }
                        Text("The provider page is open in the host's governed browser. Sign in there; the connector token is stored only in the host vault.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(.vertical, 2)
                }
                .marbleRowBackground()

                Section {
                    Button {
                        showsDesktop = true
                        Task { try? await store.setDesktopControl(.take) }
                    } label: {
                        VStack(alignment: .leading, spacing: 8) {
                            MarbleDesktopThumbnail(width: nil, height: 210, cornerRadius: 12)
                            Label("Open governed browser", systemImage: "rectangle.expand.vertical")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(MarbleTheme.tint)
                        }
                    }
                    .buttonStyle(.plain)
                } header: {
                    MarbleSectionHeader("Host browser")
                } footer: {
                    Text("Touch and keyboard input are forwarded through the existing host desktop transport.")
                }
                .marbleRowBackground()

                Section {
                    if let provider = providerHost {
                        LabeledContent("Provider", value: provider)
                    }
                    if flow.expiresAt > 0 {
                        LabeledContent("Expires", value: oauthDate(flow.expiresAt).formatted(date: .abbreviated, time: .shortened))
                    }
                    if let account = currentConnector?.auth.account, !account.isEmpty {
                        LabeledContent("Account", value: account)
                    }
                } header: {
                    MarbleSectionHeader("Flow")
                }
                .marbleRowBackground()

                if !isConnected {
                    Section {
                        SecureField("Paste the provider code", text: $code)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        TextField("State, if the provider shows one", text: $oauthState)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                    } header: {
                        MarbleSectionHeader("Manual completion")
                    } footer: {
                        Text("Most providers return to the host automatically. Paste a code only when the provider cannot redirect back.")
                    }
                    .marbleRowBackground()

                    Section {
                        Button {
                            finishWithCode()
                        } label: {
                            Label("Complete with code", systemImage: "checkmark.circle")
                        }
                        .disabled(code.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || actionRunning)
                        Button {
                            Task { await store.loadConnectors() }
                        } label: {
                            Label("Check sign-in status", systemImage: "arrow.clockwise")
                        }
                        Button(role: .destructive) {
                            confirmCancel = true
                        } label: {
                            Label("Cancel sign-in", systemImage: "xmark.circle")
                        }
                        .disabled(actionRunning)
                    } header: {
                        MarbleSectionHeader("Actions")
                    }
                    .marbleRowBackground()
                } else {
                    Section {
                        Label("This connector is signed in.", systemImage: "checkmark.circle.fill")
                            .foregroundStyle(MarbleTheme.ready)
                        Button("Done") { dismiss() }
                    }
                    .marbleRowBackground()
                }

                if let error = store.connectorsError {
                    Section {
                        Text(error)
                            .font(.footnote)
                            .foregroundStyle(MarbleTheme.problem)
                    }
                    .marbleRowBackground()
                }
            }
            .marbleFormBackground()
            .navigationTitle("Connector sign-in")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { dismiss() }
                }
            }
            .task {
                await store.loadConnectors()
                while !Task.isCancelled && !isConnected {
                    try? await Task.sleep(for: .seconds(5))
                    guard !Task.isCancelled else { return }
                    await store.loadConnectors()
                }
            }
            .fullScreenCover(isPresented: $showsDesktop) {
                MarbleDesktopLiveView(conversationId: nil, signInNote: true)
                    .environmentObject(store)
            }
            .confirmationDialog("Cancel this connector sign-in?", isPresented: $confirmCancel, titleVisibility: .visible) {
                Button("Cancel sign-in", role: .destructive) {
                    cancelFlow()
                }
            } message: {
                Text("The host closes the pending OAuth flow and resumes the connector without a token.")
            }
        }
        .marbleSheetSurface()
    }

    private var providerHost: String? {
        guard !flow.authorizationUrl.isEmpty else { return nil }
        return URLComponents(string: flow.authorizationUrl)?.host ?? "Provider"
    }

    private func finishWithCode() {
        let trimmedCode = code.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedState = oauthState.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedCode.isEmpty, !actionRunning else { return }
        actionRunning = true
        code = ""
        Task {
            let succeeded = await store.completeConnectorOAuth(
                connectorId: flow.connectorId,
                oauthId: flow.oauthId,
                code: trimmedCode,
                state: trimmedState.isEmpty ? nil : trimmedState
            )
            actionRunning = false
            if succeeded, store.connectors.first(where: { $0.id == flow.connectorId })?.auth.status == "connected" {
                dismiss()
            }
        }
    }

    private func cancelFlow() {
        guard !actionRunning else { return }
        actionRunning = true
        Task {
            let succeeded = await store.cancelConnectorOAuth(connectorId: flow.connectorId, oauthId: flow.oauthId)
            actionRunning = false
            if succeeded { dismiss() }
        }
    }
}

private func oauthDate(_ raw: UInt64) -> Date {
    let seconds = raw >= 100_000_000_000 ? Double(raw) / 1_000 : Double(raw)
    return Date(timeIntervalSince1970: seconds)
}
