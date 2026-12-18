import SwiftUI

private enum MarbleActivityLiveSelection: Equatable {
    case desktop
    case terminal(String)
}

/// Live desktop/terminal strip inside the Activity tab. It follows the host's
/// active focus until the owner chooses or pins a target; terminal bytes stay
/// inside MarbleTerminalController and SwiftTerm.
struct MarbleActivityLivePanel: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel

    @State private var live = MarbleActivityLive()
    @State private var cliSessions: [MarbleCliSession] = []
    @State private var selection: MarbleActivityLiveSelection = .desktop
    @State private var errorMessage: String?
    @State private var hasLoaded = false
    @State private var actionInFlight = false

    private var terminals: [MarbleTerminalSession] {
        live.terminals.sorted {
            if $0.active != $1.active { return $0.active && !$1.active }
            if $0.running != $1.running { return $0.running && !$1.running }
            return $0.updatedAt > $1.updatedAt
        }
    }

    private var selectedTerminal: MarbleTerminalSession? {
        guard case .terminal(let id) = selection else { return nil }
        return terminals.first { $0.id == id }
    }

    private var selectionTitle: String {
        switch selection {
        case .desktop: return "Desktop"
        case .terminal:
            guard let selectedTerminal else { return "Terminal" }
            return terminalMenuTitle(selectedTerminal)
        }
    }

    private var activeMarbleName: String? {
        guard let id = live.activeMarbleId else { return nil }
        return store.prism.marbles.first { $0.id == id }?.name ?? (id == "lead" ? "Lead" : id.capitalized)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            header
            content
            cliList
            if let errorMessage {
                Text(errorMessage)
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.problem)
            } else if !hasLoaded {
                ProgressView()
                    .frame(maxWidth: .infinity, alignment: .center)
                    .padding(.vertical, 12)
            }
        }
        .padding(12)
        .background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: MarbleSurfaceMetrics.cardRadius, style: .continuous))
        .task {
            while !Task.isCancelled {
                if navigation.state.tab == .activity {
                    await refresh()
                }
                try? await Task.sleep(for: .seconds(2))
            }
        }
        .onChange(of: navigation.state.tab) { _, tab in
            if tab == .activity {
                Task { await refresh() }
            }
        }
    }

    private var header: some View {
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Live control")
                    .font(MarbleFont.subheadlineSemibold)
                    .foregroundStyle(MarbleTheme.ink)
                Text(live.pinned.isPinned ? "Pinned" : followLabel)
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
            }
            Spacer(minLength: 6)
            newTerminalButton
            targetMenu
            pinButton
        }
    }

    private var followLabel: String {
        if let activeMarbleName { return "Following \(activeMarbleName)" }
        return "Following activity"
    }

    private var targetMenu: some View {
        Menu {
            Button {
                choose(.desktop)
            } label: {
                Label("Desktop", systemImage: "display")
            }
            if !terminals.isEmpty {
                Divider()
                ForEach(terminals) { terminal in
                    Button {
                        choose(.terminal(terminal.id))
                    } label: {
                        Label(terminalMenuTitle(terminal), systemImage: terminal.kind == "cli" ? "chevron.left.forwardslash.chevron.right" : "terminal")
                    }
                }
            }
        } label: {
            HStack(spacing: 4) {
                Text(selectionTitle)
                    .lineLimit(1)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2)
            }
            .font(MarbleFont.captionSemibold)
            .foregroundStyle(MarbleTheme.ink)
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .background(MarbleTheme.wash, in: Capsule())
        }
        .disabled(actionInFlight)
        .accessibilityLabel("Choose live terminal or desktop")
    }

    private var newTerminalButton: some View {
        Button {
            Task { await createTerminal() }
        } label: {
            Label("New", systemImage: "plus")
                .font(MarbleFont.captionSemibold)
                .foregroundStyle(MarbleTheme.onTint)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(MarbleTheme.tint, in: Capsule())
        }
        .buttonStyle(.plain)
        .disabled(actionInFlight)
        .accessibilityLabel("New terminal")
        .accessibilityIdentifier("activity.newTerminal")
    }

    private var pinButton: some View {
        Button(live.pinned.isPinned ? "Unpin" : "Pin") {
            Task { await togglePin() }
        }
        .font(MarbleFont.captionSemibold)
        .foregroundStyle(live.pinned.isPinned ? MarbleTheme.onTint : MarbleTheme.ink)
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(live.pinned.isPinned ? MarbleTheme.tint : MarbleTheme.wash, in: Capsule())
        .buttonStyle(.plain)
        .disabled(actionInFlight)
    }

    @ViewBuilder
    private var content: some View {
        switch selection {
        case .desktop:
            if live.desktop.available {
                MarbleActivityDesktopPanel()
            } else {
                emptyTerminalState
            }
        case .terminal(let id):
            if let terminal = terminals.first(where: { $0.id == id }) {
                MarbleTerminalLivePanel(
                    session: terminal,
                    actionsDisabled: actionInFlight,
                    onStop: {
                        Task { await stopTerminalTarget(terminal) }
                    },
                    onDismiss: {
                        Task { await dismissTerminal(terminal.id) }
                    }
                )
                    .id(terminal.id)
            } else {
                missingTerminal
            }
        }
    }

    private var emptyTerminalState: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Open a shell on this host and control it here.")
                .font(MarbleFont.footnote)
                .foregroundStyle(MarbleTheme.muted)
            Button {
                Task { await createTerminal() }
            } label: {
                Label("New terminal", systemImage: "terminal")
                    .font(MarbleFont.captionSemibold)
                    .foregroundStyle(MarbleTheme.tint)
            }
            .buttonStyle(.plain)
            .disabled(actionInFlight)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 8)
    }

    private var missingTerminal: some View {
        Text("That terminal is no longer running.")
            .font(MarbleFont.footnote)
            .foregroundStyle(MarbleTheme.muted)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, 18)
    }

    @ViewBuilder
    private var cliList: some View {
        let running = cliSessions.filter(\.isActive)
        if !running.isEmpty {
            Divider()
            VStack(alignment: .leading, spacing: 6) {
                Text("Coding CLIs")
                    .font(MarbleFont.captionSemibold)
                    .foregroundStyle(MarbleTheme.muted)
                ForEach(running) { session in
                    cliRow(session)
                }
            }
        }
    }

    private func cliRow(_ session: MarbleCliSession) -> some View {
        let terminal = terminals.first { $0.cliSessionId == session.id || $0.id == session.terminalId }
        return HStack(spacing: 9) {
            Image(systemName: "chevron.left.forwardslash.chevron.right")
                .font(.caption.weight(.semibold))
                .foregroundStyle(MarbleTheme.tint)
                .frame(width: 20)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 5) {
                    Text(session.displayCLI)
                        .font(MarbleFont.footnoteSemibold)
                        .foregroundStyle(MarbleTheme.ink)
                    Text(marbleName(session.marbleId))
                        .font(MarbleFont.caption)
                        .foregroundStyle(MarbleTheme.muted)
                }
                Text(session.promptPreview.isEmpty ? session.workspace : session.promptPreview)
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if session.waitingReason != "none" {
                Text(session.waitingReason == "approval" ? "Approval" : "Input")
                    .font(MarbleFont.caption2)
                    .foregroundStyle(MarbleTheme.waiting)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(MarbleTheme.wash, in: Capsule())
            }
            if let terminal {
                Button("View") {
                    choose(.terminal(terminal.id))
                }
                .font(MarbleFont.captionSemibold)
                .buttonStyle(.plain)
                .foregroundStyle(MarbleTheme.tint)
            }
            Button("Stop") {
                Task { await stopCLI(session) }
            }
            .font(MarbleFont.captionSemibold)
            .buttonStyle(.plain)
            .foregroundStyle(MarbleTheme.problem)
        }
        .padding(.vertical, 3)
    }

    private func terminalMenuTitle(_ terminal: MarbleTerminalSession) -> String {
        let title: String
        if !terminal.title.isEmpty {
            title = terminal.title
        } else if let cliId = terminal.cliSessionId,
                  let session = cliSessions.first(where: { $0.id == cliId }) {
            title = session.displayCLI
        } else {
            title = terminal.kind == "cli" ? "CLI terminal" : "Terminal"
        }
        let duplicateTitle = terminals.filter {
            $0.title == terminal.title && $0.kind == terminal.kind
        }.count > 1
        let distinguished = duplicateTitle ? "\(title) · \(String(terminal.id.suffix(4)))" : title
        return terminal.running ? distinguished : "\(distinguished) · Exited"
    }

    private func marbleName(_ id: String) -> String {
        store.prism.marbles.first { $0.id == id }?.name ?? (id == "lead" ? "Lead" : id.capitalized)
    }

    private func choose(_ next: MarbleActivityLiveSelection) {
        selection = next
        switch next {
        case .desktop:
            live.pinned = MarbleActivityPin(kind: "desktop")
        case .terminal(let id):
            live.pinned = MarbleActivityPin(kind: "terminal", terminalId: id)
        }
        Task { await pin(next) }
    }

    private func togglePin() async {
        if live.pinned.isPinned {
            await unpin()
        } else {
            await pin(selection)
        }
    }

    private func pin(_ target: MarbleActivityLiveSelection) async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            let next: MarbleActivityLive
            switch target {
            case .desktop:
                next = try await api.pinActivity(kind: "desktop")
            case .terminal(let id):
                next = try await api.pinActivity(kind: "terminal", terminalId: id)
            }
            apply(next)
            errorMessage = nil
        } catch {
            errorMessage = "Couldn’t pin the live view."
        }
    }

    private func unpin() async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            let next = try await api.unpinActivity()
            apply(next)
            errorMessage = nil
        } catch {
            errorMessage = "Couldn’t unpin the live view."
        }
    }

    private func createTerminal() async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            let size = MarbleTerminalGeometry.inlineSpawnDimensions()
            let terminal = try await api.createTerminal(cols: size.cols, rows: size.rows)
            upsertTerminal(terminal)
            errorMessage = nil
            choose(.terminal(terminal.id))
            await refresh()
        } catch {
            errorMessage = "Couldn’t open a terminal."
        }
    }

    private func stopTerminalTarget(_ terminal: MarbleTerminalSession) async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            if terminal.kind == "cli", let cliSessionId = terminal.cliSessionId {
                _ = try await api.stopCliSession(id: cliSessionId)
            } else {
                let updated = try await api.stopTerminal(id: terminal.id)
                upsertTerminal(updated)
            }
            errorMessage = nil
            await refresh()
        } catch {
            errorMessage = terminal.kind == "cli" ? "Couldn’t stop the CLI session." : "Couldn’t stop the terminal."
        }
    }

    private func dismissTerminal(_ id: String) async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            _ = try await api.dismissTerminal(id: id)
            live.terminals.removeAll { $0.id == id }
            if live.pinned.terminalId == id {
                live.pinned = MarbleActivityPin()
            }
            if case .terminal(let selectedId) = selection, selectedId == id {
                if let next = live.terminals.first(where: \.running)?.id {
                    selection = .terminal(next)
                } else {
                    selection = .desktop
                }
            }
            errorMessage = nil
            await refresh()
        } catch {
            errorMessage = "Couldn’t dismiss the terminal."
        }
    }

    private func upsertTerminal(_ terminal: MarbleTerminalSession) {
        if let index = live.terminals.firstIndex(where: { $0.id == terminal.id }) {
            live.terminals[index] = terminal
        } else {
            live.terminals.append(terminal)
        }
    }

    private func stopCLI(_ session: MarbleCliSession) async {
        guard let api = store.api else { return }
        do {
            _ = try await api.stopCliSession(id: session.id)
            await refresh()
        } catch {
            errorMessage = "Couldn’t stop the CLI session."
        }
    }

    private func refresh() async {
        guard let api = store.api else { return }
        do {
            async let liveResult = api.activityLive()
            async let cliResult = api.cliSessions()
            async let terminalResult = api.terminals()
            let (nextLive, nextCLI, listedTerminals) = try await (liveResult, cliResult, terminalResult)
            var mergedLive = nextLive
            var byId = Dictionary(uniqueKeysWithValues: listedTerminals.map { ($0.id, $0) })
            for terminal in nextLive.terminals where byId[terminal.id] == nil {
                byId[terminal.id] = terminal
            }
            mergedLive.terminals = Array(byId.values)
            cliSessions = nextCLI
            apply(mergedLive)
            errorMessage = nil
            hasLoaded = true
        } catch {
            if !hasLoaded {
                errorMessage = "Live desktop and terminal activity are unavailable."
            }
        }
    }

    private func apply(_ next: MarbleActivityLive) {
        live = next
        if next.pinned.isPinned {
            if next.pinned.kind == "desktop" {
                selection = .desktop
            } else if let terminalId = next.pinned.terminalId,
                      next.terminals.contains(where: { $0.id == terminalId }) {
                selection = .terminal(terminalId)
            }
        } else {
            let selectedTerminalStillExists: Bool
            if case .terminal(let id) = selection {
                selectedTerminalStillExists = next.terminals.contains { $0.id == id }
            } else {
                selectedTerminalStillExists = false
            }
            var replacementTerminalId: String?
            if case .terminal(let selectedId) = selection,
               let selected = next.terminals.first(where: { $0.id == selectedId }),
               !selected.running,
               let cliSessionId = selected.cliSessionId,
               cliSessions.first(where: { $0.id == cliSessionId })?.isActive == true,
               let replacement = next.terminals.first(where: {
                   $0.id != selectedId && $0.cliSessionId == cliSessionId && $0.running
               }) {
                replacementTerminalId = replacement.id
            }
            if let replacementTerminalId {
                selection = .terminal(replacementTerminalId)
            } else if !selectedTerminalStillExists {
                switch next.focus.kind {
                case "desktop", "browser":
                    selection = .desktop
                case "terminal":
                    if let terminalId = focusTerminalId(in: next) {
                        selection = .terminal(terminalId)
                    }
                default:
                    break
                }
            }
        }
        validateSelection()
    }

    private func focusTerminalId(in activity: MarbleActivityLive) -> String? {
        if let terminalId = activity.focus.terminalId,
           activity.terminals.contains(where: { $0.id == terminalId }) {
            return terminalId
        }
        if let cliSessionId = activity.focus.cliSessionId,
           let terminal = activity.terminals.first(where: { $0.cliSessionId == cliSessionId }) {
            return terminal.id
        }
        return activity.terminals.first(where: { $0.active && $0.running })?.id
            ?? activity.terminals.first(where: \.running)?.id
    }

    private func validateSelection() {
        guard !live.pinned.isPinned else { return }
        switch selection {
        case .desktop:
            if !live.desktop.available, let terminalId = terminals.first(where: \.running)?.id {
                selection = .terminal(terminalId)
            }
        case .terminal(let id):
            if !terminals.contains(where: { $0.id == id }) {
                if let terminalId = terminals.first(where: \.running)?.id {
                    selection = .terminal(terminalId)
                } else {
                    selection = .desktop
                }
            }
        }
    }
}

private struct MarbleActivityDesktopPanel: View {
    @EnvironmentObject private var navigation: MarbleNavigationModel

    var body: some View {
        MarbleDesktopLiveView(
            conversationId: nil,
            embedded: true,
            externallyActive: navigation.state.tab == .activity
        )
            .frame(height: 250)
            .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
            .accessibilityLabel("Live desktop")
    }
}

private struct MarbleTerminalLivePanel: View {
    @EnvironmentObject private var store: MarbleStore
    @StateObject private var controller = MarbleTerminalController()

    let session: MarbleTerminalSession
    var actionsDisabled = false
    var onStop: () -> Void = {}
    var onDismiss: () -> Void = {}

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: session.kind == "cli" ? "chevron.left.forwardslash.chevron.right" : "terminal")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(MarbleTheme.tint)
                Text(session.title.isEmpty ? "Terminal" : session.title)
                    .font(MarbleFont.captionSemibold)
                    .foregroundStyle(MarbleTheme.ink)
                    .lineLimit(1)
                Spacer()
                Text(session.running ? "\(session.cols)×\(session.rows)" : "Exited")
                    .font(MarbleFont.caption2)
                    .foregroundStyle(MarbleTheme.muted)
                if session.running {
                    Button("Stop", action: onStop)
                        .font(MarbleFont.captionSemibold)
                        .buttonStyle(.plain)
                        .foregroundStyle(MarbleTheme.problem)
                        .disabled(actionsDisabled)
                        .accessibilityLabel("Stop terminal")
                } else {
                    Button("Dismiss", action: onDismiss)
                        .font(MarbleFont.captionSemibold)
                        .buttonStyle(.plain)
                        .foregroundStyle(MarbleTheme.tint)
                        .disabled(actionsDisabled)
                }
            }
            MarbleTerminalEmulatorView(
                interactive: session.running,
                onReady: { terminal in
                    controller.attachTerminalView(terminal)
                },
                onInput: { bytes in
                    controller.sendInput(bytes)
                },
                onResize: { cols, rows in
                    controller.sendResize(cols: cols, rows: rows)
                }
            )
            .frame(height: 260)
            .background(Color.black)
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            .accessibilityLabel("Live terminal")
            if let status = controller.statusText {
                Text(status)
                    .font(MarbleFont.caption)
                    .foregroundStyle(controller.phase == .failed ? MarbleTheme.problem : MarbleTheme.muted)
            }
        }
        .task {
            guard let api = store.api else { return }
            controller.connect(api: api, terminalId: session.id)
        }
        .onDisappear {
            controller.disconnect()
        }
    }
}
