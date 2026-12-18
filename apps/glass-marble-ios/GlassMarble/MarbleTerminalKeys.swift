import Foundation
import SwiftUI
import UIKit

/// Stable identifiers for every terminal quick key. Raw values are persisted
/// in UserDefaults, so existing spellings must remain stable.
enum MarbleTerminalKeyID: String, Codable, CaseIterable, Identifiable {
    case escape = "esc"
    case tab
    case ctrl
    case alt
    case controlC = "ctrl-c"
    case home
    case pageUp = "pgup"
    case pageDown = "pgdn"
    case end
    case shiftTab = "shift-tab"
    case left
    case up
    case down
    case right
    case slash
    case pipe
    case tilde
    case dash
    case asterisk
    case dollar
    case percent
    case caret
    case leftBrace = "left-brace"
    case rightBrace = "right-brace"
    case leftBracket = "left-bracket"
    case rightBracket = "right-bracket"
    case equals
    case colon
    case semicolon
    case bang
    case lessThan = "less-than"
    case greaterThan = "greater-than"
    case leftParen = "left-paren"
    case rightParen = "right-paren"
    case paste
    case forwardDelete = "del"
    case insert = "ins"
    case at
    case keyboard

    var id: String { rawValue }

    var title: String {
        switch self {
        case .escape: return "esc"
        case .tab: return "tab"
        case .ctrl: return "ctrl"
        case .alt: return "alt"
        case .controlC: return "^C"
        case .home: return "home"
        case .pageUp: return "pgUp"
        case .pageDown: return "pgDn"
        case .end: return "end"
        case .shiftTab: return "shift tab"
        case .left: return "◄"
        case .up: return "▲"
        case .down: return "▼"
        case .right: return "►"
        case .slash: return "/"
        case .pipe: return "|"
        case .tilde: return "~"
        case .dash: return "-"
        case .asterisk: return "*"
        case .dollar: return "$"
        case .percent: return "%"
        case .caret: return "^"
        case .leftBrace: return "{"
        case .rightBrace: return "}"
        case .leftBracket: return "["
        case .rightBracket: return "]"
        case .equals: return "="
        case .colon: return ":"
        case .semicolon: return ";"
        case .bang: return "!"
        case .lessThan: return "<"
        case .greaterThan: return ">"
        case .leftParen: return "("
        case .rightParen: return ")"
        case .paste: return "paste"
        case .forwardDelete: return "del"
        case .insert: return "ins"
        case .at: return "@"
        case .keyboard: return "hide"
        }
    }

    var accessibilityLabel: String {
        switch self {
        case .escape: return "Escape"
        case .tab: return "Tab"
        case .ctrl: return "Control modifier"
        case .alt: return "Alt modifier"
        case .controlC: return "Control C"
        case .home: return "Home"
        case .pageUp: return "Page up"
        case .pageDown: return "Page down"
        case .end: return "End"
        case .shiftTab: return "Shift tab"
        case .left: return "Left arrow"
        case .up: return "Up arrow"
        case .down: return "Down arrow"
        case .right: return "Right arrow"
        case .paste: return "Paste"
        case .forwardDelete: return "Forward delete"
        case .insert: return "Insert"
        case .keyboard: return "Hide keyboard"
        default: return "Terminal key \(title)"
        }
    }

    var isModifier: Bool { self == .ctrl || self == .alt }
    var isKeyboardControl: Bool { self == .keyboard }
    var systemImage: String? { self == .keyboard ? "keyboard.chevron.compact.down" : nil }

    static let defaultCompact: [MarbleTerminalKeyID] = [
        .escape, .tab, .ctrl, .alt, .left, .up, .down, .right, .paste, .keyboard,
    ]

    /// The full Termius-style extra-keys grid requested for full-screen use.
    static let gridOrder: [MarbleTerminalKeyID] = [
        .escape, .tab, .ctrl, .alt, .controlC, .home, .pageUp, .pageDown, .end, .shiftTab,
        .left, .up, .down, .right,
        .slash, .pipe, .tilde, .dash, .asterisk, .dollar, .percent, .caret,
        .leftBrace, .rightBrace, .leftBracket, .rightBracket,
        .equals, .colon, .semicolon, .bang, .lessThan, .greaterThan,
        .leftParen, .rightParen,
        .paste, .forwardDelete, .insert, .at,
    ]
}

/// User-customized compact shortcut-row membership and ordering.
@MainActor
final class MarbleTerminalKeyboardSettings: ObservableObject {
    static let shared = MarbleTerminalKeyboardSettings()

    private static let storageKey = "marble.terminal.shortcut-row.v1"

    @Published private(set) var compactKeyIDs: [MarbleTerminalKeyID] {
        didSet { persist() }
    }

    private init() {
        if let data = UserDefaults.standard.data(forKey: Self.storageKey),
           let decoded = try? JSONDecoder().decode([MarbleTerminalKeyID].self, from: data) {
            compactKeyIDs = Self.sanitized(decoded)
        } else {
            compactKeyIDs = MarbleTerminalKeyID.defaultCompact
        }
    }

    func isVisible(_ key: MarbleTerminalKeyID) -> Bool {
        compactKeyIDs.contains(key)
    }

    func toggle(_ key: MarbleTerminalKeyID) {
        if let index = compactKeyIDs.firstIndex(of: key) {
            guard compactKeyIDs.count > 1 else { return }
            compactKeyIDs.remove(at: index)
        } else {
            compactKeyIDs.append(key)
        }
    }

    func move(fromOffsets source: IndexSet, destination: Int) {
        compactKeyIDs.move(fromOffsets: source, toOffset: destination)
    }

    func reset() {
        compactKeyIDs = MarbleTerminalKeyID.defaultCompact
    }

    private func persist() {
        guard let data = try? JSONEncoder().encode(compactKeyIDs) else { return }
        UserDefaults.standard.set(data, forKey: Self.storageKey)
    }

    private static func sanitized(_ keys: [MarbleTerminalKeyID]) -> [MarbleTerminalKeyID] {
        var seen = Set<MarbleTerminalKeyID>()
        let result = keys.filter { seen.insert($0).inserted }
        return result.isEmpty ? MarbleTerminalKeyID.defaultCompact : result
    }
}

/// Compact horizontally scrolling shortcut row shown directly above the iOS
/// keyboard. Its contents and ordering come from the persisted customization.
struct MarbleTerminalShortcutRow: View {
    @ObservedObject var controller: MarbleTerminalController
    @ObservedObject private var settings = MarbleTerminalKeyboardSettings.shared
    var interactive = true
    var onDismissKeyboard: () -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(settings.compactKeyIDs) { key in
                    shortcutButton(key)
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
        }
        .frame(height: 46)
        .background(Color(white: 0.075))
        .accessibilityElement(children: .contain)
    }

    private func shortcutButton(_ key: MarbleTerminalKeyID) -> some View {
        let active = key == .ctrl && controller.controlModifierArmed
            || key == .alt && controller.altModifierArmed
        let requiresTerminal = !key.isKeyboardControl
        return Button {
            if key.isKeyboardControl {
                onDismissKeyboard()
            } else {
                controller.performExtraKey(key)
            }
        } label: {
            Group {
                if let systemImage = key.systemImage {
                    Image(systemName: systemImage)
                } else {
                    Text(key.title)
                }
            }
            .font(.caption.weight(.semibold))
            .foregroundStyle(active ? MarbleTheme.onTint : Color.white.opacity(0.92))
            .padding(.horizontal, key.systemImage == nil ? 9 : 0)
            .frame(minWidth: 38, minHeight: 36)
                .background(
                    active ? MarbleTheme.tint : Color.white.opacity(0.11),
                    in: RoundedRectangle(cornerRadius: 9, style: .continuous)
                )
                .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
        .buttonStyle(.plain)
        .disabled(requiresTerminal && !interactive)
        .opacity(requiresTerminal && !interactive ? 0.45 : 1)
        .accessibilityLabel(key.accessibilityLabel)
    }
}

/// Full replacement keyboard surface with the complete extra-key set. The grid
/// scrolls internally on very narrow devices instead of clipping keys.
struct MarbleTerminalExtraKeysGrid: View {
    @ObservedObject var controller: MarbleTerminalController
    var interactive = true
    var onCustomize: () -> Void

    var body: some View {
        VStack(spacing: 8) {
            HStack {
                Label("Extra keys", systemImage: "square.grid.2x2")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.white.opacity(0.82))
                Spacer()
                Button("Customize", action: onCustomize)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(MarbleTheme.tint)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(Color.white.opacity(0.10), in: Capsule())
            }
            .padding(.horizontal, 12)
            .padding(.top, 8)
            ScrollView(showsIndicators: false) {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 46), spacing: 6)], spacing: 6) {
                    ForEach(MarbleTerminalKeyID.gridOrder) { key in
                        gridButton(key)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.bottom, 10)
            }
        }
        .frame(height: 310)
        .background(Color(white: 0.065))
        .accessibilityElement(children: .contain)
    }

    private func gridButton(_ key: MarbleTerminalKeyID) -> some View {
        let active = key == .ctrl && controller.controlModifierArmed
            || key == .alt && controller.altModifierArmed
        return Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            controller.performExtraKey(key)
        } label: {
            Text(key.title)
                .font(key.title.count > 5 ? .caption2.weight(.semibold) : .caption.weight(.semibold))
                .minimumScaleFactor(0.72)
                .lineLimit(2)
                .multilineTextAlignment(.center)
                .foregroundStyle(active ? MarbleTheme.onTint : Color.white.opacity(0.92))
                .frame(maxWidth: .infinity, minHeight: 35)
                .background(
                    active ? MarbleTheme.tint : Color.white.opacity(0.115),
                    in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                )
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .disabled(!interactive)
        .opacity(interactive ? 1 : 0.45)
        .accessibilityLabel(key.accessibilityLabel)
    }
}

/// Toggle and reorder the persisted compact-row key set.
struct MarbleTerminalCustomizeKeysSheet: View {
    @Environment(\.dismiss) private var dismiss
    @ObservedObject private var settings = MarbleTerminalKeyboardSettings.shared

    private var hiddenKeys: [MarbleTerminalKeyID] {
        MarbleTerminalKeyID.allCases.filter { !settings.compactKeyIDs.contains($0) }
    }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    ForEach(settings.compactKeyIDs) { key in
                        keyRow(key, visible: true)
                    }
                    .onMove { source, destination in
                        settings.move(fromOffsets: source, destination: destination)
                    }
                } header: {
                    Text("Shortcut row")
                } footer: {
                    Text("Tap a checked key to remove it. Drag to reorder; changes are saved immediately.")
                }
                if !hiddenKeys.isEmpty {
                    Section("Available keys") {
                        ForEach(hiddenKeys) { key in
                            keyRow(key, visible: false)
                        }
                    }
                }
                Section {
                    Button("Restore defaults", role: .destructive) {
                        settings.reset()
                    }
                }
            }
            .environment(\.editMode, .constant(EditMode.active))
            .navigationTitle("Customize keys")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .preferredColorScheme(.dark)
    }

    private func keyRow(_ key: MarbleTerminalKeyID, visible: Bool) -> some View {
        Button {
            settings.toggle(key)
        } label: {
            HStack(spacing: 10) {
                Image(systemName: visible ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(visible ? MarbleTheme.tint : Color.white.opacity(0.5))
                Text(key.title)
                    .foregroundStyle(.white)
                Spacer()
                if key.isModifier {
                    Text("sticky")
                        .font(.caption2)
                        .foregroundStyle(.white.opacity(0.55))
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel((visible ? "Remove " : "Add ") + key.accessibilityLabel)
    }
}
