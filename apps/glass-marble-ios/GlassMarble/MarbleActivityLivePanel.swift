import SwiftTerm
import SwiftUI
import UIKit

private enum MarbleActivityLiveSelection: Equatable {
    case desktop
    case terminal(String)
}

private enum MarbleActivityFullscreenMode: String, Identifiable {
    case desktop
    case terminal

    var id: String { rawValue }
}

private func sortedActivityTerminals(_ terminals: [MarbleTerminalSession]) -> [MarbleTerminalSession] {
    terminals.sorted {
        if $0.createdAt != $1.createdAt { return $0.createdAt < $1.createdAt }
        return $0.id < $1.id
    }
}

private func activityTerminalTitle(
    _ terminal: MarbleTerminalSession,
    terminals: [MarbleTerminalSession],
    cliSessions: [MarbleCliSession]
) -> String {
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

/// Live desktop/terminal strip inside the Activity tab. Terminal bytes stay
/// inside MarbleTerminalController and SwiftTerm; session controllers are owned
/// here so switching terminals or expanding/collapsing full screen neither drops
/// their websockets nor rebuilds their persistent SwiftTerm surfaces.
struct MarbleActivityLivePanel: View {
    @EnvironmentObject private var store: MarbleStore
    @EnvironmentObject private var navigation: MarbleNavigationModel

    @State private var live = MarbleActivityLive()
    @State private var cliSessions: [MarbleCliSession] = []
    @State private var selection: MarbleActivityLiveSelection = .desktop
    @State private var errorMessage: String?
    @State private var hasLoaded = false
    @State private var actionInFlight = false
    @State private var fullscreenMode: MarbleActivityFullscreenMode?
    @State private var cliCloseCandidate: MarbleTerminalSession?
    @StateObject private var terminalControllers = MarbleTerminalControllerCache()
    @State private var terminalFontSize = MarbleTerminalGeometry.defaultFontSize
    @State private var hasManualSelection = false

    private var terminals: [MarbleTerminalSession] {
        sortedActivityTerminals(live.terminals)
    }

    private var selectedTerminal: MarbleTerminalSession? {
        guard case .terminal(let id) = selection else { return nil }
        return terminals.first { $0.id == id }
    }

    private var activeMarbleName: String? {
        guard let id = live.activeMarbleId else { return nil }
        return store.prism.marbles.first { $0.id == id }?.name ?? (id == "lead" ? "Lead" : id.capitalized)
    }

    private var canExpandSelection: Bool {
        switch selection {
        case .desktop:
            return live.desktop.available
        case .terminal:
            return selectedTerminal != nil
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            header
            targetStrip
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
            } else {
                terminalControllers.disconnectAll()
            }
        }
        .onChange(of: selection) { _, _ in
            syncTerminalConnection()
            if fullscreenMode == .terminal, selectedTerminal == nil {
                fullscreenMode = nil
            }
        }
        .onDisappear {
            if fullscreenMode == nil {
                terminalControllers.disconnectAll()
            }
        }
        .confirmationDialog("Close this running CLI?", isPresented: Binding(
            get: { cliCloseCandidate != nil },
            set: { if !$0 { cliCloseCandidate = nil } }
        ), titleVisibility: .visible, presenting: cliCloseCandidate) { terminal in
            Button("Close view") {
                closeTerminalView(terminal)
            }
            Button("Stop CLI", role: .destructive) {
                Task { await stopCLIAndCloseTerminal(terminal) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { terminal in
            Text("\(terminalMenuTitle(terminal)) is still running. Close only this view, or stop the agent CLI and close its terminal.")
        }
        .fullScreenCover(item: $fullscreenMode) { mode in
            Group {
                switch mode {
                case .desktop:
                    MarbleDesktopLiveView(conversationId: nil)
                        .environmentObject(store)
                        .environmentObject(navigation)
                case .terminal:
                    MarbleTerminalFullscreenView(
                        controllers: terminalControllers,
                        live: $live,
                        cliSessions: $cliSessions,
                        selection: $selection,
                        hasManualSelection: $hasManualSelection,
                        fontSize: $terminalFontSize,
                        onCreateTerminal: {
                            await createTerminal()
                        },
                        onCloseTerminal: { terminal in
                            closeTerminal(terminal)
                        },
                        onCloseTerminalView: { terminal in
                            closeTerminalView(terminal)
                        },
                        onStopAndCloseTerminal: { terminal in
                            await stopCLIAndCloseTerminal(terminal)
                        }
                    )
                }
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
            expandButton
        }
    }

    private var followLabel: String {
        if let activeMarbleName { return "Following \(activeMarbleName)" }
        return "Following activity"
    }

    private var expandButton: some View {
        Button {
            hasManualSelection = true
            switch selection {
            case .desktop:
                fullscreenMode = .desktop
            case .terminal:
                if selectedTerminal != nil {
                    fullscreenMode = .terminal
                }
            }
        } label: {
            Image(systemName: "arrow.up.left.and.arrow.down.right")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(canExpandSelection ? MarbleTheme.tint : MarbleTheme.muted.opacity(0.55))
                .frame(width: 36, height: 36)
                .background(MarbleTheme.wash, in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .disabled(!canExpandSelection)
        .accessibilityLabel(selection == .desktop ? "Expand desktop" : "Expand terminal")
        .accessibilityIdentifier("activity.live.expand")
    }

    private var targetStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                desktopPill
                ForEach(terminals) { terminal in
                    terminalPill(terminal)
                }
                addTerminalPill
            }
            .padding(.horizontal, 2)
            .padding(.vertical, 3)
        }
        .frame(height: 42)
        .accessibilityElement(children: .contain)
    }

    private var desktopPill: some View {
        let selected = selection == .desktop
        let pinned = live.pinned.kind == "desktop"
        let primary = selected ? MarbleTheme.onTint : MarbleTheme.ink
        return Button {
            choose(.desktop)
        } label: {
            HStack(spacing: 5) {
                Image(systemName: "display")
                    .font(.caption.weight(.semibold))
                Text("Desktop")
                    .lineLimit(1)
                if pinned {
                    Image(systemName: "pin.fill")
                        .font(.caption2)
                }
            }
            .font(MarbleFont.captionSemibold)
            .foregroundStyle(primary)
            .padding(.horizontal, 12)
            .frame(minHeight: 36)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .background(selected ? MarbleTheme.tint : MarbleTheme.wash, in: Capsule())
        .disabled(actionInFlight)
        .contextMenu {
            pinMenuButton(pinned: pinned, target: .desktop)
        }
        .accessibilityLabel("Show desktop")
    }

    private func terminalPill(_ terminal: MarbleTerminalSession) -> some View {
        let selected = selection == .terminal(terminal.id)
        let pinned = live.pinned.kind == "terminal" && live.pinned.terminalId == terminal.id
        let primary = selected ? MarbleTheme.onTint : MarbleTheme.ink
        return HStack(spacing: 0) {
            Button {
                choose(.terminal(terminal.id))
            } label: {
                HStack(spacing: 5) {
                    Circle()
                        .fill(terminal.running ? MarbleTheme.ready : primary.opacity(0.5))
                        .frame(width: 5, height: 5)
                    Image(systemName: terminal.kind == "cli" ? "chevron.left.forwardslash.chevron.right" : "terminal")
                        .font(.caption.weight(.semibold))
                    Text(terminalMenuTitle(terminal))
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .frame(maxWidth: 112, alignment: .leading)
                    if pinned {
                        Image(systemName: "pin.fill")
                            .font(.caption2)
                    }
                }
                .font(MarbleFont.captionSemibold)
                .foregroundStyle(primary)
                .padding(.leading, 10)
                .frame(minHeight: 36)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            Button {
                closeTerminal(terminal)
            } label: {
                Image(systemName: "xmark")
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(primary.opacity(0.86))
                    .frame(width: 36, height: 36)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(actionInFlight)
            .accessibilityLabel("Close \(terminalMenuTitle(terminal))")
        }
        .background(selected ? MarbleTheme.tint : MarbleTheme.wash, in: Capsule())
        .clipShape(Capsule())
        .contextMenu {
            pinMenuButton(pinned: pinned, target: .terminal(terminal.id))
        }
        .accessibilityElement(children: .contain)
    }

    private var addTerminalPill: some View {
        Button {
            Task { await createTerminal() }
        } label: {
            Image(systemName: "plus")
                .font(.caption.weight(.bold))
                .foregroundStyle(MarbleTheme.onTint)
                .frame(width: 36, height: 36)
                .background(MarbleTheme.tint, in: Capsule())
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .disabled(actionInFlight)
        .accessibilityLabel("New terminal")
        .accessibilityIdentifier("activity.newTerminal")
    }

    @ViewBuilder
    private func pinMenuButton(pinned: Bool, target: MarbleActivityLiveSelection) -> some View {
        if pinned {
            Button {
                Task { await unpin() }
            } label: {
                Label("Unpin", systemImage: "pin.slash")
            }
        } else {
            Button {
                Task { await pin(target) }
            } label: {
                Label("Pin", systemImage: "pin")
            }
        }
    }

    @ViewBuilder
    private var content: some View {
        switch selection {
        case .desktop:
            if live.desktop.available {
                MarbleActivityDesktopPanel(active: fullscreenMode != .desktop)
            } else {
                emptyLiveState
            }
        case .terminal(let id):
            if let terminal = terminals.first(where: { $0.id == id }) {
                if fullscreenMode == .terminal {
                    terminalExpandedPlaceholder
                } else {
                    MarbleTerminalInlinePanel(
                        session: terminal,
                        controller: terminalControllers.controller(for: terminal.id),
                        fontSize: $terminalFontSize
                    )
                }
            } else {
                missingTerminal
            }
        }
    }

    private var terminalExpandedPlaceholder: some View {
        ZStack {
            MarbleTerminalTheme.background
            Label("Terminal is full screen", systemImage: "arrow.up.left.and.arrow.down.right")
                .font(MarbleFont.captionSemibold)
                .foregroundStyle(.white.opacity(0.72))
        }
        .frame(height: MarbleTerminalGeometry.inlineHeight)
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private var emptyLiveState: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Open a shell on this host and control it here.")
                .font(MarbleFont.footnote)
                .foregroundStyle(MarbleTheme.muted)
            Button {
                Task { await createTerminal() }
            } label: {
                Label("New terminal", systemImage: "terminal")
                    .font(MarbleFont.captionSemibold)
                    .foregroundStyle(MarbleTheme.onTint)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .background(MarbleTheme.tint, in: Capsule())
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
                Button {
                    choose(.terminal(terminal.id))
                } label: {
                    Image(systemName: "eye")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(MarbleTheme.tint)
                        .frame(width: 36, height: 36)
                        .background(MarbleTheme.wash, in: Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("View \(session.displayCLI) terminal")
            }
            Button {
                Task { await stopCLI(session) }
            } label: {
                Text("Stop")
                    .font(MarbleFont.captionSemibold)
                    .foregroundStyle(MarbleTheme.problem)
                    .padding(.horizontal, 10)
                    .frame(minHeight: 36)
                    .background(MarbleTheme.wash, in: Capsule())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Stop \(session.displayCLI)")
        }
        .padding(.vertical, 3)
    }

    private func terminalMenuTitle(_ terminal: MarbleTerminalSession) -> String {
        activityTerminalTitle(terminal, terminals: terminals, cliSessions: cliSessions)
    }

    private func marbleName(_ id: String) -> String {
        store.prism.marbles.first { $0.id == id }?.name ?? (id == "lead" ? "Lead" : id.capitalized)
    }

    private func choose(_ next: MarbleActivityLiveSelection) {
        guard selection != next else { return }
        hasManualSelection = true
        selection = next
        syncTerminalConnection()
    }

    private func syncTerminalConnection() {
        guard navigation.state.tab == .activity else {
            terminalControllers.disconnectAll()
            return
        }
        guard case .terminal(let id) = selection,
              terminals.contains(where: { $0.id == id }),
              let api = store.api else {
            return
        }
        terminalControllers.controller(for: id).connect(api: api, terminalId: id)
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
            hasManualSelection = true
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
            let size = MarbleTerminalGeometry.inlineSpawnDimensions(fontSize: terminalFontSize)
            let terminal = try await api.createTerminal(cols: size.cols, rows: size.rows)
            upsertTerminal(terminal)
            errorMessage = nil
            choose(.terminal(terminal.id))
            await refresh()
        } catch {
            errorMessage = "Couldn’t open a terminal."
        }
    }

    private func closeTerminal(_ terminal: MarbleTerminalSession) {
        guard !actionInFlight else { return }
        if terminal.kind == "cli" {
            if terminal.running {
                cliCloseCandidate = terminal
            } else {
                Task { await dismissTerminal(terminal.id) }
            }
        } else {
            Task { await stopAndDismissTerminal(terminal) }
        }
    }

    private func stopAndDismissTerminal(_ terminal: MarbleTerminalSession) async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            if terminal.running {
                _ = try await api.stopTerminal(id: terminal.id)
            }
            _ = try await api.dismissTerminal(id: terminal.id)
            removeTerminalLocally(id: terminal.id)
            errorMessage = nil
            await refresh()
        } catch {
            await refresh()
            errorMessage = "Couldn’t close the terminal."
        }
    }

    private func stopCLIAndCloseTerminal(_ terminal: MarbleTerminalSession) async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            if terminal.running {
                if let cliSessionId = terminal.cliSessionId {
                    _ = try await api.stopCliSession(id: cliSessionId)
                } else {
                    _ = try await api.stopTerminal(id: terminal.id)
                }
            }
            _ = try await api.dismissTerminal(id: terminal.id)
            removeTerminalLocally(id: terminal.id)
            errorMessage = nil
            await refresh()
        } catch {
            await refresh()
            errorMessage = "Couldn’t stop and close the CLI terminal."
        }
    }

    private func closeTerminalView(_ terminal: MarbleTerminalSession) {
        if live.pinned.kind == "terminal", live.pinned.terminalId == terminal.id {
            live.pinned = MarbleActivityPin()
            Task { await unpin() }
        }
        guard selection == .terminal(terminal.id) else { return }
        if let next = terminals.first(where: { $0.id != terminal.id && $0.running })?.id {
            choose(.terminal(next))
        } else {
            choose(.desktop)
        }
    }

    private func dismissTerminal(_ id: String) async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            _ = try await api.dismissTerminal(id: id)
            removeTerminalLocally(id: id)
            errorMessage = nil
            await refresh()
        } catch {
            errorMessage = "Couldn’t dismiss the terminal."
        }
    }

    private func removeTerminalLocally(id: String) {
        terminalControllers.remove(terminalId: id)
        live.terminals.removeAll { $0.id == id }
        if live.pinned.terminalId == id {
            live.pinned = MarbleActivityPin()
        }
        if case .terminal(let selectedId) = selection, selectedId == id {
            if let next = terminals.first(where: { $0.id != id && $0.running })?.id {
                selection = .terminal(next)
            } else {
                selection = .desktop
            }
        }
        syncTerminalConnection()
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
            if cliSessions != nextCLI {
                cliSessions = nextCLI
            }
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
        if live != next {
            live = next
        }
        terminalControllers.removeMissing(validTerminalIds: Set(next.terminals.map(\.id)))
        if next.pinned.isPinned, !hasManualSelection {
            if next.pinned.kind == "desktop" {
                selection = .desktop
            } else if let terminalId = next.pinned.terminalId,
                      next.terminals.contains(where: { $0.id == terminalId }) {
                selection = .terminal(terminalId)
            }
        } else {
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
            } else if !hasManualSelection {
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
        syncTerminalConnection()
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
    var active = true

    var body: some View {
        MarbleDesktopLiveView(
            conversationId: nil,
            embedded: true,
            externallyActive: navigation.state.tab == .activity && active
        )
        .frame(height: 250)
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        .accessibilityLabel("Live desktop")
    }
}

private struct MarbleTerminalInlinePanel: View {
    let session: MarbleTerminalSession
    @ObservedObject var controller: MarbleTerminalController
    @Binding var fontSize: CGFloat

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            VStack(spacing: 0) {
                MarbleTerminalEmulatorView(
                    controller: controller,
                    interactive: session.running,
                    fontSize: fontSize,
                    autofocus: false
                )
                .frame(height: MarbleTerminalGeometry.inlineHeight)
                .background(MarbleTerminalTheme.background)
                .accessibilityLabel("Live terminal")
                if controller.terminalFocused, session.running {
                    MarbleTerminalShortcutRow(
                        controller: controller,
                        interactive: session.running,
                        onDismissKeyboard: {
                            controller.dismissKeyboard()
                        }
                    )
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                }
            }
            .background(MarbleTerminalTheme.background)
            .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
            .animation(.easeOut(duration: 0.16), value: controller.terminalFocused)
            if let status = controller.statusText {
                Text(status)
                    .font(MarbleFont.caption)
                    .foregroundStyle(controller.phase == .failed ? MarbleTheme.problem : MarbleTheme.muted)
            }
        }
    }
}

private struct MarbleTerminalFullscreenView: View {
    @Environment(\.dismiss) private var dismiss
    let controllers: MarbleTerminalControllerCache
    @Binding var live: MarbleActivityLive
    @Binding var cliSessions: [MarbleCliSession]
    @Binding var selection: MarbleActivityLiveSelection
    @Binding var hasManualSelection: Bool
    @Binding var fontSize: CGFloat
    var onCreateTerminal: () async -> Void
    var onCloseTerminal: (MarbleTerminalSession) -> Void
    var onCloseTerminalView: (MarbleTerminalSession) -> Void
    var onStopAndCloseTerminal: (MarbleTerminalSession) async -> Void

    @State private var pinchBaseFontSize: CGFloat?
    @State private var extraKeysOpen = false
    @State private var customizeKeysPresented = false
    @State private var createInFlight = false
    @State private var closeCandidate: MarbleTerminalSession?

    private var terminals: [MarbleTerminalSession] {
        sortedActivityTerminals(live.terminals)
    }

    private var selectedTerminal: MarbleTerminalSession? {
        guard case .terminal(let id) = selection else { return nil }
        return terminals.first { $0.id == id }
    }

    var body: some View {
        ZStack {
            MarbleTerminalTheme.background.ignoresSafeArea()
            VStack(spacing: 0) {
                if let terminal = selectedTerminal {
                    terminalContent(terminal)
                } else {
                    missingTerminal
                }
            }
        }
        .preferredColorScheme(.dark)
        .statusBarHidden(true)
        .sheet(isPresented: $customizeKeysPresented) {
            MarbleTerminalCustomizeKeysSheet()
        }
        .confirmationDialog("Close this running CLI?", isPresented: Binding(
            get: { closeCandidate != nil },
            set: { if !$0 { closeCandidate = nil } }
        ), titleVisibility: .visible, presenting: closeCandidate) { terminal in
            Button("Close view") {
                closeCandidate = nil
                onCloseTerminalView(terminal)
            }
            Button("Stop CLI", role: .destructive) {
                closeCandidate = nil
                Task { await onStopAndCloseTerminal(terminal) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { terminal in
            Text("\(terminalTitle(terminal)) is still running. Close only this view, or stop the agent CLI and close its terminal.")
        }
    }

    private func terminalTitle(_ terminal: MarbleTerminalSession) -> String {
        activityTerminalTitle(terminal, terminals: terminals, cliSessions: cliSessions)
    }

    private func terminalContent(_ terminal: MarbleTerminalSession) -> some View {
        let controller = controllers.controller(for: terminal.id)
        return VStack(spacing: 0) {
            MarbleTerminalEmulatorView(
                controller: controller,
                interactive: terminal.running,
                fontSize: fontSize,
                autofocus: terminal.running && !extraKeysOpen,
                tapToFocus: !extraKeysOpen
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .layoutPriority(1)
            .background(MarbleTerminalTheme.background)
            .simultaneousGesture(pinchGesture)
            .accessibilityLabel("Full screen terminal")
            bottomControlBar(terminal: terminal, controller: controller)
            MarbleTerminalShortcutRow(
                controller: controller,
                interactive: terminal.running,
                onDismissKeyboard: {
                    controller.dismissKeyboard()
                }
            )
            if extraKeysOpen {
                MarbleTerminalExtraKeysGrid(
                    controller: controller,
                    interactive: terminal.running,
                    onCustomize: {
                        customizeKeysPresented = true
                    }
                )
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .animation(.easeOut(duration: 0.18), value: extraKeysOpen)
    }

    private func bottomControlBar(terminal: MarbleTerminalSession, controller: MarbleTerminalController) -> some View {
        HStack(spacing: 7) {
            controlCircle(accessibilityLabel: "Close terminal full screen") {
                dismiss()
            } content: {
                Image(systemName: "chevron.left")
            }
            .accessibilityIdentifier("terminal.fullscreen.done")
            activeTerminalPill(terminal)
            controlCircle(accessibilityLabel: "New terminal") {
                guard !createInFlight else { return }
                createInFlight = true
                Task {
                    await onCreateTerminal()
                    createInFlight = false
                }
            } content: {
                Image(systemName: "plus")
            }
            .disabled(createInFlight)
            .opacity(createInFlight ? 0.45 : 1)
            fontMenu
            controlCircle(accessibilityLabel: extraKeysOpen ? "Show keyboard" : "Show extra keys") {
                if extraKeysOpen {
                    extraKeysOpen = false
                    if terminal.running {
                        controller.focusTerminal()
                    }
                } else {
                    controller.dismissKeyboard()
                    extraKeysOpen = true
                }
            } content: {
                if extraKeysOpen {
                    Text("ABC")
                        .font(.caption2.weight(.bold))
                } else {
                    Image(systemName: "square.grid.2x2")
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(Color(white: 0.075))
        .accessibilityElement(children: .contain)
    }

    private func activeTerminalPill(_ terminal: MarbleTerminalSession) -> some View {
        HStack(spacing: 0) {
            Menu {
                ForEach(terminals) { candidate in
                    Button {
                        hasManualSelection = true
                        selection = .terminal(candidate.id)
                    } label: {
                        Label(
                            terminalTitle(candidate),
                            systemImage: candidate.id == terminal.id ? "checkmark" : "terminal"
                        )
                    }
                }
            } label: {
                HStack(spacing: 5) {
                    Circle()
                        .fill(terminal.running ? MarbleTheme.ready : Color.white.opacity(0.45))
                        .frame(width: 5, height: 5)
                    Text(terminalTitle(terminal))
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .frame(maxWidth: 104, alignment: .leading)
                }
                .font(.caption.weight(.semibold))
                .foregroundStyle(.white.opacity(0.94))
                .padding(.leading, 10)
                .padding(.trailing, 2)
                .frame(height: 36)
                .contentShape(Rectangle())
            }
            .accessibilityLabel("Switch terminal")
            Button {
                closeTerminalFromFullscreen(terminal)
            } label: {
                Image(systemName: "xmark")
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(.white.opacity(0.82))
                    .frame(width: 34, height: 36)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Close \(terminalTitle(terminal))")
        }
        .background(Color.white.opacity(0.12), in: Capsule())
        .clipShape(Capsule())
    }

    private var fontMenu: some View {
        Menu {
            Button {
                fontSize = MarbleTerminalGeometry.clampedFontSize(fontSize - 1)
            } label: {
                Label("Smaller font", systemImage: "minus")
            }
            Button {
                fontSize = MarbleTerminalGeometry.clampedFontSize(fontSize + 1)
            } label: {
                Label("Larger font", systemImage: "plus")
            }
            Button {
                fontSize = MarbleTerminalGeometry.defaultFontSize
            } label: {
                Label("Default size", systemImage: "arrow.counterclockwise")
            }
        } label: {
            Image(systemName: "textformat.size")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 36, height: 36)
                .background(Color.white.opacity(0.12), in: Circle())
                .contentShape(Circle())
        }
        .accessibilityLabel("Terminal font settings")
    }

    private func controlCircle<Content: View>(
        accessibilityLabel: String,
        action: @escaping () -> Void,
        @ViewBuilder content: () -> Content
    ) -> some View {
        Button(action: action) {
            content()
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 36, height: 36)
                .background(Color.white.opacity(0.12), in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(accessibilityLabel)
    }

    private func closeTerminalFromFullscreen(_ terminal: MarbleTerminalSession) {
        if terminal.kind == "cli", terminal.running {
            closeCandidate = terminal
        } else {
            onCloseTerminal(terminal)
        }
    }

    private var pinchGesture: some Gesture {
        MagnificationGesture()
            .onChanged { scale in
                let base = pinchBaseFontSize ?? fontSize
                if pinchBaseFontSize == nil {
                    pinchBaseFontSize = fontSize
                }
                let quantized = (base * scale * 2).rounded() / 2
                fontSize = MarbleTerminalGeometry.clampedFontSize(quantized)
            }
            .onEnded { _ in
                pinchBaseFontSize = nil
            }
    }

    private var missingTerminal: some View {
        VStack(spacing: 12) {
            Image(systemName: "terminal")
                .font(.system(size: 32))
                .foregroundStyle(.white.opacity(0.55))
            Text("That terminal is no longer available.")
                .font(.subheadline)
                .foregroundStyle(.white.opacity(0.8))
            Button("Done") { dismiss() }
                .buttonStyle(.borderedProminent)
                .tint(MarbleTheme.tint)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
