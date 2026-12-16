import SwiftUI
import UIKit

/// A first-responder keyboard adapter for the remote desktop. UITextView gives
/// committed Unicode text (including emoji and IME commits) without retaining or
/// displaying what the owner types; key presses are forwarded immediately and
/// are never logged.
struct MarbleDesktopKeyboardCapture: UIViewRepresentable {
    var active: Bool
    var secure: Bool
    var onInput: (MarbleDesktopInput) -> Void
    var onPaste: (String) -> Void
    var onDeactivate: () -> Void

    func makeUIView(context: Context) -> MarbleDesktopKeyboardInputView {
        let view = MarbleDesktopKeyboardInputView()
        view.configure(
            active: active,
            secure: secure,
            onInput: onInput,
            onPaste: onPaste,
            onDeactivate: onDeactivate
        )
        return view
    }

    func updateUIView(_ view: MarbleDesktopKeyboardInputView, context: Context) {
        view.configure(
            active: active,
            secure: secure,
            onInput: onInput,
            onPaste: onPaste,
            onDeactivate: onDeactivate
        )
    }
}

final class MarbleDesktopKeyboardInputView: UITextView, UITextViewDelegate {
    private var onInput: (MarbleDesktopInput) -> Void = { _ in }
    private var onPaste: (String) -> Void = { _ in }
    private var onDeactivate: () -> Void = {}
    private var keyboardActive = false
    private var controlArmed = false
    private var pasteInserting = false
    private weak var controlButton: UIButton?
    private let accessory = UIVisualEffectView(effect: UIBlurEffect(style: .systemChromeMaterialDark))

    override init(frame: CGRect, textContainer: NSTextContainer?) {
        super.init(frame: frame, textContainer: textContainer)
        commonInit()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        delegate = self
        isOpaque = false
        backgroundColor = .clear
        textColor = .clear
        tintColor = .clear
        isScrollEnabled = false
        textContainerInset = .zero
        autocorrectionType = .no
        autocapitalizationType = .none
        spellCheckingType = .no
        smartQuotesType = .no
        smartDashesType = .no
        smartInsertDeleteType = .no
        keyboardType = .default
        returnKeyType = .default
        buildAccessory()
        inputAccessoryView = accessory
    }

    func configure(
        active: Bool,
        secure: Bool,
        onInput: @escaping (MarbleDesktopInput) -> Void,
        onPaste: @escaping (String) -> Void,
        onDeactivate: @escaping () -> Void
    ) {
        self.onInput = onInput
        self.onPaste = onPaste
        self.onDeactivate = onDeactivate
        isSecureTextEntry = secure
        if active != keyboardActive {
            keyboardActive = active
            if active {
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.window != nil, self.keyboardActive else { return }
                    self.becomeFirstResponder()
                }
            } else if isFirstResponder {
                _ = resignFirstResponder()
            }
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if keyboardActive, window != nil, !isFirstResponder {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.keyboardActive else { return }
                self.becomeFirstResponder()
            }
        }
    }

    // MARK: - Committed text and IME input

    func textViewDidChange(_ textView: UITextView) {
        guard textView === self else { return }
        let wasPaste = pasteInserting
        guard textView.markedTextRange == nil else { return }
        let text = textView.text ?? ""
        guard !text.isEmpty else { return }
        textView.text = ""
        if wasPaste || shouldUsePaste(for: text) {
            onPaste(text)
        } else {
            routeCommittedText(text)
        }
    }

    func textViewDidEndEditing(_ textView: UITextView) {
        guard textView === self, keyboardActive else { return }
        keyboardActive = false
        controlArmed = false
        updateControlButton()
        onDeactivate()
    }

    override func deleteBackward() {
        if markedTextRange != nil || !(text ?? "").isEmpty {
            super.deleteBackward()
        } else {
            emit(.keyTap("BackSpace"))
        }
    }

    override func paste(_ sender: Any?) {
        pasteInserting = true
        super.paste(sender)
        pasteInserting = false
    }

    private func shouldUsePaste(for text: String) -> Bool {
        guard text != "\n", text != "\r", text != "\t" else { return false }
        return text.count > 512 || text.contains("\n") || text.contains("\r")
    }

    private func routeCommittedText(_ text: String) {
        if controlArmed {
            controlArmed = false
            updateControlButton()
            if let key = shortcutKey(text) {
                emit(.chord(["Control", key]))
                return
            }
        }
        if text == "\r" || text == "\n" {
            emit(.keyTap("Enter"))
        } else if text == "\t" {
            emit(.keyTap("Tab"))
        } else {
            emit(.text(text))
        }
    }

    // MARK: - Hardware keys and shortcuts

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for press in presses {
            guard let key = press.key else { continue }
            if let named = Self.namedKey(for: key.keyCode) {
                emitKeyOrChord(named, modifiers: key.modifierFlags)
                handled = true
            } else if !key.modifierFlags.intersection([.control, .alternate, .command]).isEmpty,
                      let base = shortcutKey(key.charactersIgnoringModifiers) {
                emit(.chord(Self.modifierNames(key.modifierFlags) + [base]))
                handled = true
            }
        }
        if !handled {
            super.pressesBegan(presses, with: event)
        }
    }

    private func emitKeyOrChord(_ key: String, modifiers: UIKeyModifierFlags) {
        let names = Self.modifierNames(modifiers)
        if names.isEmpty {
            emit(.keyTap(key))
        } else {
            emit(.chord(names + [key]))
        }
    }

    private static func modifierNames(_ modifiers: UIKeyModifierFlags) -> [String] {
        var names: [String] = []
        if modifiers.contains(.control) { names.append("Control") }
        if modifiers.contains(.alternate) { names.append("Alt") }
        if modifiers.contains(.shift) { names.append("Shift") }
        if modifiers.contains(.command) { names.append("Meta") }
        return names
    }

    private static func namedKey(for code: UIKeyboardHIDUsage) -> String? {
        switch code {
        case .keyboardReturnOrEnter: return "Enter"
        case .keyboardEscape: return "Escape"
        case .keyboardTab: return "Tab"
        case .keyboardDeleteOrBackspace: return "BackSpace"
        case .keyboardDeleteForward: return "Delete"
        case .keyboardRightArrow: return "ArrowRight"
        case .keyboardLeftArrow: return "ArrowLeft"
        case .keyboardDownArrow: return "ArrowDown"
        case .keyboardUpArrow: return "ArrowUp"
        case .keyboardHome: return "Home"
        case .keyboardEnd: return "End"
        case .keyboardPageUp: return "PageUp"
        case .keyboardPageDown: return "PageDown"
        case .keyboardF1: return "F1"
        case .keyboardF2: return "F2"
        case .keyboardF3: return "F3"
        case .keyboardF4: return "F4"
        case .keyboardF5: return "F5"
        case .keyboardF6: return "F6"
        case .keyboardF7: return "F7"
        case .keyboardF8: return "F8"
        case .keyboardF9: return "F9"
        case .keyboardF10: return "F10"
        case .keyboardF11: return "F11"
        case .keyboardF12: return "F12"
        default: return nil
        }
    }

    private func shortcutKey(_ text: String) -> String? {
        guard text.count == 1, let scalar = text.unicodeScalars.first else { return nil }
        if (1...26).contains(scalar.value), let letter = UnicodeScalar(scalar.value + 64) {
            return String(letter)
        }
        if (65...90).contains(scalar.value) || (97...122).contains(scalar.value) {
            return text.uppercased()
        }
        if CharacterSet.decimalDigits.contains(scalar) || text == " " {
            return text == " " ? "Space" : text
        }
        return nil
    }

    // MARK: - Accessory bar

    private func buildAccessory() {
        accessory.frame = CGRect(x: 0, y: 0, width: 640, height: 46)
        accessory.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        let scrollView = UIScrollView()
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.translatesAutoresizingMaskIntoConstraints = false
        accessory.contentView.addSubview(scrollView)
        NSLayoutConstraint.activate([
            scrollView.leadingAnchor.constraint(equalTo: accessory.contentView.leadingAnchor),
            scrollView.trailingAnchor.constraint(equalTo: accessory.contentView.trailingAnchor),
            scrollView.topAnchor.constraint(equalTo: accessory.contentView.topAnchor),
            scrollView.bottomAnchor.constraint(equalTo: accessory.contentView.bottomAnchor),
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

        let control = accessoryButton("Ctrl", action: #selector(controlTapped))
        controlButton = control
        [
            control,
            accessoryButton("Esc", action: #selector(escapeTapped)),
            accessoryButton("Tab", action: #selector(tabTapped)),
            accessoryButton("Del", action: #selector(deleteTapped)),
            accessoryButton("←", action: #selector(leftTapped)),
            accessoryButton("↑", action: #selector(upTapped)),
            accessoryButton("↓", action: #selector(downTapped)),
            accessoryButton("→", action: #selector(rightTapped)),
            accessoryButton("Paste", action: #selector(pasteTapped)),
        ].forEach(stack.addArrangedSubview)
    }

    private func accessoryButton(_ title: String, action: Selector) -> UIButton {
        let button = UIButton(type: .system)
        button.setTitle(title, for: .normal)
        button.titleLabel?.font = .systemFont(ofSize: 14, weight: .semibold)
        button.tintColor = .white
        button.backgroundColor = UIColor.white.withAlphaComponent(0.12)
        button.layer.cornerRadius = 8
        button.addTarget(self, action: action, for: .touchUpInside)
        button.heightAnchor.constraint(equalToConstant: 34).isActive = true
        return button
    }

    private func updateControlButton() {
        controlButton?.backgroundColor = controlArmed
            ? UIColor.tintColor.withAlphaComponent(0.75)
            : UIColor.white.withAlphaComponent(0.12)
    }

    @objc private func controlTapped() {
        controlArmed.toggle()
        updateControlButton()
    }

    @objc private func escapeTapped() { emit(.keyTap("Escape")) }
    @objc private func tabTapped() { emit(.keyTap("Tab")) }
    @objc private func deleteTapped() { emit(.keyTap("Delete")) }
    @objc private func leftTapped() { emit(.keyTap("ArrowLeft")) }
    @objc private func upTapped() { emit(.keyTap("ArrowUp")) }
    @objc private func downTapped() { emit(.keyTap("ArrowDown")) }
    @objc private func rightTapped() { emit(.keyTap("ArrowRight")) }
    @objc private func pasteTapped() {
        guard let text = UIPasteboard.general.string, !text.isEmpty else { return }
        onPaste(text)
    }

    private func emit(_ input: MarbleDesktopInput) {
        if controlArmed, case .keyTap(let key) = input {
            controlArmed = false
            updateControlButton()
            onInput(.chord(["Control", key]))
            return
        }
        onInput(input)
    }
}
