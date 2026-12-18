import Foundation
import SwiftTerm
import SwiftUI
import UIKit

/// Phone-fitted PTY spawn geometry. SwiftTerm still owns the authoritative
/// size after layout and reports every later reflow through `sizeChanged`;
/// these estimates only avoid a desktop-sized shell wrapping its first output
/// before that first resize reaches the host.
enum MarbleTerminalGeometry {
    static let defaultFontSize: CGFloat = 12
    static let minimumFontSize: CGFloat = 9
    static let maximumFontSize: CGFloat = 24
    static let inlineHeight: CGFloat = 240

    static func clampedFontSize(_ size: CGFloat) -> CGFloat {
        min(max(size, minimumFontSize), maximumFontSize)
    }

    static func dimensions(width: CGFloat, height: CGFloat, fontSize: CGFloat = defaultFontSize) -> (cols: Int, rows: Int) {
        let font = UIFont.monospacedSystemFont(ofSize: clampedFontSize(fontSize), weight: .regular)
        let attributes: [NSAttributedString.Key: Any] = [.font: font]
        let cellWidth = max(1, ("W" as NSString).size(withAttributes: attributes).width)
        let cellHeight = max(1, ceil(font.lineHeight))
        let cols = Int((width / cellWidth).rounded(.down))
        let rows = Int((height / cellHeight).rounded(.down))
        return (min(max(cols, 36), 160), min(max(rows, 10), 60))
    }

    static func inlineSpawnDimensions(fontSize: CGFloat = defaultFontSize) -> (cols: Int, rows: Int) {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let screenWidth = scenes.first(where: { $0.activationState == .foregroundActive })?.screen.bounds.width
            ?? scenes.first?.screen.bounds.width
            ?? 390
        // The Activity card and its row insets consume roughly 52 pt on a
        // compact phone; using the terminal's usable width keeps the initial
        // shell near the 45-60 column target instead of the desktop 120.
        return dimensions(width: max(240, screenWidth - 52), height: inlineHeight, fontSize: fontSize)
    }
}

/// Enables SwiftTerm's GPU renderer once UIKit attaches the view. If Metal is
/// unavailable the throwing setup fails silently and SwiftTerm remains on its
/// CoreGraphics path.
private final class MarbleAcceleratedTerminalView: TerminalView {
    override func didMoveToWindow() {
        super.didMoveToWindow()
        guard window != nil, !isUsingMetalRenderer else { return }
        Task { @MainActor [weak self] in
            guard let self, self.window != nil, !self.isUsingMetalRenderer else { return }
            try? self.setUseMetal(true)
        }
    }
}

/// SwiftTerm surface bound to the authenticated terminal controller. SwiftTerm
/// owns terminal parsing, colors, cursor state, selection, resize geometry, and
/// scrollback; callbacks here only transport bytes and never inspect or log them.
struct MarbleTerminalEmulatorView: UIViewRepresentable {
    var interactive = true
    var fontSize: CGFloat = MarbleTerminalGeometry.defaultFontSize
    var autofocus = false
    var onReady: (TerminalView) -> Void
    var onDismantle: (TerminalView) -> Void
    var onInput: (ArraySlice<UInt8>) -> Void
    var onResize: (Int, Int) -> Void
    var onFocusChange: (Bool) -> Void

    func makeCoordinator() -> Coordinator {
        let coordinator = Coordinator(
            onInput: onInput,
            onResize: onResize,
            onFocusChange: onFocusChange
        )
        coordinator.onDismantle = onDismantle
        return coordinator
    }

    func makeUIView(context: Context) -> TerminalView {
        TerminalView.textInputDebugEnabled = false
        let terminal = MarbleAcceleratedTerminalView(frame: .zero)
        terminal.terminalDelegate = context.coordinator
        terminal.nativeBackgroundColor = .black
        terminal.nativeForegroundColor = UIColor(white: 0.92, alpha: 1)
        terminal.caretColor = UIColor(white: 0.92, alpha: 1)
        terminal.font = UIFont.monospacedSystemFont(
            ofSize: MarbleTerminalGeometry.clampedFontSize(fontSize),
            weight: .regular
        )
        // SwiftTerm's stock accessory is easy to clip on narrow phones. The
        // app renders its own SwiftUI key bar beneath the emulator instead.
        terminal.inputAccessoryView = nil
        context.coordinator.terminalView = terminal
        context.coordinator.interactive = interactive
        let focusTap = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.focusTerminal))
        focusTap.cancelsTouchesInView = false
        terminal.addGestureRecognizer(focusTap)
        Task { @MainActor in
            onReady(terminal)
            guard interactive, autofocus else { return }
            if terminal.becomeFirstResponder() {
                onFocusChange(true)
            } else {
                Task { @MainActor in
                    guard interactive, autofocus, !terminal.isFirstResponder else { return }
                    if terminal.becomeFirstResponder() {
                        onFocusChange(true)
                    }
                }
            }
        }
        return terminal
    }

    func updateUIView(_ terminal: TerminalView, context: Context) {
        context.coordinator.onInput = onInput
        context.coordinator.onResize = onResize
        context.coordinator.onFocusChange = onFocusChange
        context.coordinator.interactive = interactive
        let nextFontSize = MarbleTerminalGeometry.clampedFontSize(fontSize)
        if abs(terminal.font.pointSize - nextFontSize) > 0.01 {
            terminal.font = UIFont.monospacedSystemFont(ofSize: nextFontSize, weight: .regular)
        }
        terminal.inputAccessoryView = nil
        if !interactive, terminal.isFirstResponder {
            _ = terminal.resignFirstResponder()
            context.coordinator.onFocusChange(false)
        }
    }

    static func dismantleUIView(_ terminal: TerminalView, coordinator: Coordinator) {
        coordinator.onDismantle?(terminal)
        terminal.terminalDelegate = nil
        closeTerminalViewWhenReady(terminal)
    }

    @MainActor
    private static func closeTerminalViewWhenReady(_ terminal: TerminalView, attemptsRemaining: Int = 20) {
        if terminal.updateUiClosed() || attemptsRemaining <= 0 { return }
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(100))
            closeTerminalViewWhenReady(terminal, attemptsRemaining: attemptsRemaining - 1)
        }
    }

    @MainActor
    final class Coordinator: NSObject, TerminalViewDelegate {
        var onInput: (ArraySlice<UInt8>) -> Void
        var onResize: (Int, Int) -> Void
        var onFocusChange: (Bool) -> Void
        var onDismantle: ((TerminalView) -> Void)?
        var interactive = true
        weak var terminalView: TerminalView?

        init(
            onInput: @escaping (ArraySlice<UInt8>) -> Void,
            onResize: @escaping (Int, Int) -> Void,
            onFocusChange: @escaping (Bool) -> Void
        ) {
            self.onInput = onInput
            self.onResize = onResize
            self.onFocusChange = onFocusChange
        }

        @objc func focusTerminal() {
            guard interactive else { return }
            if terminalView?.becomeFirstResponder() == true {
                onFocusChange(true)
            }
        }

        func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {
            onResize(newCols, newRows)
        }

        func setTerminalTitle(source: TerminalView, title: String) {}
        func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}

        func send(source: TerminalView, data: ArraySlice<UInt8>) {
            onInput(data)
        }

        func scrolled(source: TerminalView, position: Double) {}

        func requestOpenLink(source: TerminalView, request: TerminalLinkRequest) {
            openLink(request.link)
        }

        private func openLink(_ link: String) {
            guard let url = URL(string: link),
                  let scheme = url.scheme?.lowercased(),
                  scheme == "http" || scheme == "https" else { return }
            UIApplication.shared.open(url)
        }

        func bell(source: TerminalView) {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
        }

        func clipboardCopy(source: TerminalView, content: Data) {}
        func iTermContent(source: TerminalView, content: ArraySlice<UInt8>) {}
        func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
    }
}
