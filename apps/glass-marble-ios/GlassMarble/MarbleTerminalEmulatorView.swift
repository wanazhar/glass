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
        let font = MarbleTerminalTheme.font(size: clampedFontSize(fontSize))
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

/// Shared terminal palette and font. The charcoal default background is softer
/// than pure black, while the ANSI palette keeps bright shell colors legible.
enum MarbleTerminalTheme {
    static let backgroundUIColor = color(0x1C1C22)
    static let foregroundUIColor = color(0xF2F2F7)
    static let background = Color(uiColor: backgroundUIColor)

    static func font(size: CGFloat) -> UIFont {
        let pointSize = MarbleTerminalGeometry.clampedFontSize(size)
        for name in ["JetBrainsMonoNFM-Regular", "JetBrainsMono NFM"] {
            if let font = UIFont(name: name, size: pointSize) {
                return font
            }
        }
        return UIFont.monospacedSystemFont(ofSize: pointSize, weight: .regular)
    }

    static func configure(_ terminal: TerminalView) {
        terminal.nativeBackgroundColor = backgroundUIColor
        terminal.nativeForegroundColor = foregroundUIColor
        terminal.caretColor = foregroundUIColor
        terminal.backgroundColor = backgroundUIColor
        terminal.installColors(ansiColors)
    }

    private static func color(_ hex: UInt32) -> UIColor {
        UIColor(
            red: CGFloat((hex >> 16) & 0xff) / 255,
            green: CGFloat((hex >> 8) & 0xff) / 255,
            blue: CGFloat(hex & 0xff) / 255,
            alpha: 1
        )
    }

    private static func swiftColor(_ red: UInt16, _ green: UInt16, _ blue: UInt16) -> SwiftTerm.Color {
        SwiftTerm.Color(red8: red, green8: green, blue8: blue)
    }

    private static let ansiColors: [SwiftTerm.Color] = [
        swiftColor(0x2A, 0x2A, 0x33), // black
        swiftColor(0xFF, 0x6B, 0x6B), // red
        swiftColor(0x6E, 0xE7, 0xA8), // green
        swiftColor(0xFF, 0xD8, 0x66), // yellow
        swiftColor(0x82, 0xAA, 0xFF), // blue
        swiftColor(0xC7, 0x92, 0xEA), // magenta
        swiftColor(0x5C, 0xE1, 0xE6), // cyan
        swiftColor(0xD8, 0xDE, 0xE9), // white
        swiftColor(0x6B, 0x72, 0x80), // bright black
        swiftColor(0xFF, 0x85, 0x85), // bright red
        swiftColor(0x8C, 0xFF, 0xC0), // bright green
        swiftColor(0xFF, 0xE0, 0x82), // bright yellow
        swiftColor(0x9B, 0xC4, 0xFF), // bright blue
        swiftColor(0xDD, 0xB3, 0xFF), // bright magenta
        swiftColor(0x8C, 0xF8, 0xFF), // bright cyan
        swiftColor(0xFF, 0xFF, 0xFF), // bright white
    ]
}

/// Enables SwiftTerm's GPU renderer once UIKit attaches the view. If Metal is
/// unavailable the throwing setup fails silently and SwiftTerm remains on its
/// CoreGraphics path. The same instance is never discarded while its terminal
/// session is active; SwiftUI hosts reparent it instead.
final class MarbleAcceleratedTerminalView: TerminalView {
    var onFocusChange: ((Bool) -> Void)?

    override func becomeFirstResponder() -> Bool {
        let didBecome = super.becomeFirstResponder()
        if didBecome { onFocusChange?(true) }
        return didBecome
    }

    override func resignFirstResponder() -> Bool {
        let didResign = super.resignFirstResponder()
        if didResign { onFocusChange?(false) }
        return didResign
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        guard window != nil, !isUsingMetalRenderer else { return }
        Task { @MainActor [weak self] in
            guard let self, self.window != nil, !self.isUsingMetalRenderer else { return }
            try? self.setUseMetal(true)
        }
    }
}

/// Persistent SwiftTerm delegate owned by MarbleTerminalController. Terminal
/// bytes are transported only through the controller callbacks and are never
/// inspected, logged, or persisted here.
@MainActor
final class MarbleTerminalViewDelegate: NSObject, TerminalViewDelegate {
    var onInput: (ArraySlice<UInt8>) -> Void = { _ in }
    var onResize: (Int, Int) -> Void = { _, _ in }
    var onFocusRequest: () -> Void = {}

    @objc func requestTerminalFocus() {
        onFocusRequest()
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

/// Plain UIKit container that can accept the persistent TerminalView when the
/// inline and full-screen SwiftUI representations trade places.
final class MarbleTerminalReparentingHost: UIView {
    var onAttachedToWindow: (() -> Void)?

    func install(_ terminal: TerminalView) {
        if terminal.superview !== self {
            terminal.removeFromSuperview()
            addSubview(terminal)
        }
        terminal.frame = bounds
        terminal.autoresizingMask = [.flexibleWidth, .flexibleHeight]
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        for subview in subviews {
            subview.frame = bounds
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            onAttachedToWindow?()
        }
    }
}

/// Reparenting host for the controller-owned persistent SwiftTerm surface. It
/// deliberately does not dismantle, reset, close, or journal-replay the
/// terminal when SwiftUI removes this representable.
struct MarbleTerminalEmulatorView: UIViewRepresentable {
    var controller: MarbleTerminalController
    var interactive = true
    var fontSize: CGFloat = MarbleTerminalGeometry.defaultFontSize
    var autofocus = false
    var tapToFocus = true

    final class Coordinator {
        var autofocusedControllerID: ObjectIdentifier?
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> MarbleTerminalReparentingHost {
        TerminalView.textInputDebugEnabled = false
        let host = MarbleTerminalReparentingHost(frame: .zero)
        host.backgroundColor = MarbleTerminalTheme.backgroundUIColor
        host.install(controller.terminalView)
        attachFocusHandler(to: host, coordinator: context.coordinator)
        controller.setFontSize(fontSize)
        controller.allowsTapFocus = tapToFocus
        return host
    }

    func updateUIView(_ host: MarbleTerminalReparentingHost, context: Context) {
        host.install(controller.terminalView)
        attachFocusHandler(to: host, coordinator: context.coordinator)
        controller.setFontSize(fontSize)
        controller.allowsTapFocus = tapToFocus
        if !interactive {
            controller.dismissKeyboard()
        } else if autofocus, host.window != nil {
            focusOnce(controller: controller, coordinator: context.coordinator)
        }
    }

    private func attachFocusHandler(to host: MarbleTerminalReparentingHost, coordinator: Coordinator) {
        host.onAttachedToWindow = { [weak controller] in
            guard interactive, autofocus, let controller else { return }
            focusOnce(controller: controller, coordinator: coordinator)
        }
    }

    private func focusOnce(controller: MarbleTerminalController, coordinator: Coordinator) {
        let identifier = ObjectIdentifier(controller)
        guard coordinator.autofocusedControllerID != identifier else { return }
        coordinator.autofocusedControllerID = identifier
        Task { @MainActor in
            controller.focusTerminal()
        }
    }
}
