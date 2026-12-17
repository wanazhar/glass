import Foundation
import SwiftTerm
import SwiftUI
import UIKit

/// SwiftTerm surface bound to the authenticated terminal controller. SwiftTerm
/// owns terminal parsing, colors, cursor state, selection, resize geometry, and
/// scrollback; callbacks here only transport bytes and never inspect or log them.
struct MarbleTerminalEmulatorView: UIViewRepresentable {
    var interactive = true
    var onReady: (TerminalView) -> Void
    var onInput: (ArraySlice<UInt8>) -> Void
    var onResize: (Int, Int) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onInput: onInput, onResize: onResize)
    }

    func makeUIView(context: Context) -> TerminalView {
        TerminalView.textInputDebugEnabled = false
        let terminal = TerminalView(frame: .zero)
        terminal.getTerminal().silentLog = true
        terminal.terminalDelegate = context.coordinator
        terminal.nativeBackgroundColor = .black
        terminal.nativeForegroundColor = UIColor(white: 0.92, alpha: 1)
        terminal.caretColor = UIColor(white: 0.92, alpha: 1)
        terminal.font = UIFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        terminal.inputAccessoryView = MarbleTerminalAccessoryView(terminalView: terminal)
        context.coordinator.terminalView = terminal
        context.coordinator.interactive = interactive
        let focusTap = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.focusTerminal))
        focusTap.cancelsTouchesInView = false
        terminal.addGestureRecognizer(focusTap)
        DispatchQueue.main.async {
            onReady(terminal)
            if interactive {
                _ = terminal.becomeFirstResponder()
                DispatchQueue.main.async {
                    _ = terminal.becomeFirstResponder()
                }
            }
        }
        return terminal
    }

    func updateUIView(_ terminal: TerminalView, context: Context) {
        context.coordinator.onInput = onInput
        context.coordinator.onResize = onResize
        context.coordinator.interactive = interactive
        if !interactive, terminal.isFirstResponder {
            _ = terminal.resignFirstResponder()
        }
    }

    static func dismantleUIView(_ terminal: TerminalView, coordinator: Coordinator) {
        terminal.updateUiClosed()
    }

    final class Coordinator: NSObject, TerminalViewDelegate {
        var onInput: (ArraySlice<UInt8>) -> Void
        var onResize: (Int, Int) -> Void
        var interactive = true
        weak var terminalView: TerminalView?

        init(onInput: @escaping (ArraySlice<UInt8>) -> Void, onResize: @escaping (Int, Int) -> Void) {
            self.onInput = onInput
            self.onResize = onResize
        }

        @objc func focusTerminal() {
            guard interactive else { return }
            _ = terminalView?.becomeFirstResponder()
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

        func requestOpenLink(source: TerminalView, link: String, params: [String: String]) {
            guard let url = URL(string: link),
                  let scheme = url.scheme?.lowercased(),
                  scheme == "http" || scheme == "https" else { return }
            Task { @MainActor in
                UIApplication.shared.open(url)
            }
        }

        func bell(source: TerminalView) {
            Task { @MainActor in
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
            }
        }

        func clipboardCopy(source: TerminalView, content: Data) {}
        func iTermContent(source: TerminalView, content: ArraySlice<UInt8>) {}
        func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
    }
}

/// Compact terminal key bar. The Ctrl key arms SwiftTerm's one-shot control
/// modifier; all other buttons send terminal input through the normal terminal
/// input path so application cursor modes and bracketed paste stay correct.
final class MarbleTerminalAccessoryView: UIVisualEffectView {
    private weak var terminalView: TerminalView?
    private weak var controlButton: UIButton?
    private var controlResetObserver: NSObjectProtocol?

    init(terminalView: TerminalView) {
        self.terminalView = terminalView
        super.init(effect: UIBlurEffect(style: .systemChromeMaterialDark))
        frame = CGRect(x: 0, y: 0, width: 640, height: 46)
        autoresizingMask = [.flexibleWidth, .flexibleHeight]
        buildButtons()
        controlResetObserver = NotificationCenter.default.addObserver(
            forName: .terminalViewControlModifierReset,
            object: terminalView,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in self?.updateControlButton() }
        }
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        buildButtons()
    }

    deinit {
        if let controlResetObserver {
            NotificationCenter.default.removeObserver(controlResetObserver)
        }
    }

    private func buildButtons() {
        let scrollView = UIScrollView()
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.translatesAutoresizingMaskIntoConstraints = false
        contentView.addSubview(scrollView)
        NSLayoutConstraint.activate([
            scrollView.leadingAnchor.constraint(equalTo: contentView.leadingAnchor),
            scrollView.trailingAnchor.constraint(equalTo: contentView.trailingAnchor),
            scrollView.topAnchor.constraint(equalTo: contentView.topAnchor),
            scrollView.bottomAnchor.constraint(equalTo: contentView.bottomAnchor),
        ])

        let stack = UIStackView()
        stack.axis = .horizontal
        stack.alignment = .center
        stack.spacing = 6
        stack.translatesAutoresizingMaskIntoConstraints = false
        scrollView.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: scrollView.contentLayoutGuide.leadingAnchor, constant: 8),
            stack.trailingAnchor.constraint(equalTo: scrollView.contentLayoutGuide.trailingAnchor, constant: -8),
            stack.topAnchor.constraint(equalTo: scrollView.contentLayoutGuide.topAnchor, constant: 5),
            stack.bottomAnchor.constraint(equalTo: scrollView.contentLayoutGuide.bottomAnchor, constant: -5),
            stack.heightAnchor.constraint(equalTo: scrollView.frameLayoutGuide.heightAnchor, constant: -10),
        ])

        let control = button("Ctrl", action: #selector(controlTapped))
        controlButton = control
        [
            control,
            button("Esc", action: #selector(escapeTapped)),
            button("Tab", action: #selector(tabTapped)),
            button("Del", action: #selector(deleteTapped)),
            button("←", action: #selector(leftTapped)),
            button("↑", action: #selector(upTapped)),
            button("↓", action: #selector(downTapped)),
            button("→", action: #selector(rightTapped)),
            button("Paste", action: #selector(pasteTapped)),
        ].forEach(stack.addArrangedSubview)
    }

    private func button(_ title: String, action: Selector) -> UIButton {
        let button = UIButton(type: .system)
        button.setTitle(title, for: .normal)
        button.titleLabel?.font = .systemFont(ofSize: 14, weight: .semibold)
        button.tintColor = .white
        button.backgroundColor = UIColor.white.withAlphaComponent(0.12)
        button.layer.cornerRadius = 8
        button.addTarget(self, action: action, for: .touchUpInside)
        button.heightAnchor.constraint(equalToConstant: 34).isActive = true
        button.widthAnchor.constraint(greaterThanOrEqualToConstant: 42).isActive = true
        return button
    }

    private func updateControlButton() {
        let armed = terminalView?.controlModifier == true
        controlButton?.backgroundColor = armed
            ? UIColor.tintColor.withAlphaComponent(0.75)
            : UIColor.white.withAlphaComponent(0.12)
    }

    private func send(_ bytes: [UInt8]) {
        terminalView?.send(data: bytes[...])
    }

    private func sendCursorKey(normal: [UInt8], application: [UInt8]) {
        guard let terminalView else { return }
        send(terminalView.getTerminal().applicationCursor ? application : normal)
    }

    @objc private func controlTapped() {
        guard let terminalView else { return }
        terminalView.controlModifier.toggle()
        updateControlButton()
    }

    @objc private func escapeTapped() { send([0x1b]) }
    @objc private func tabTapped() { send([0x09]) }
    @objc private func deleteTapped() { send([0x1b, 0x5b, 0x33, 0x7e]) }
    @objc private func leftTapped() {
        sendCursorKey(normal: EscapeSequences.moveLeftNormal, application: EscapeSequences.moveLeftApp)
    }
    @objc private func upTapped() {
        sendCursorKey(normal: EscapeSequences.moveUpNormal, application: EscapeSequences.moveUpApp)
    }
    @objc private func downTapped() {
        sendCursorKey(normal: EscapeSequences.moveDownNormal, application: EscapeSequences.moveDownApp)
    }
    @objc private func rightTapped() {
        sendCursorKey(normal: EscapeSequences.moveRightNormal, application: EscapeSequences.moveRightApp)
    }
    @objc private func pasteTapped() { terminalView?.paste(nil) }
}
