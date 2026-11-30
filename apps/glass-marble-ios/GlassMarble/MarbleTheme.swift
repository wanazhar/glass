import SwiftUI
import UIKit

enum MarbleFont {
    enum Weight {
        case regular, medium, semibold, bold, italic

        var postScriptName: String {
            switch self {
            case .regular: "Inter-Regular"
            case .medium: "Inter-Medium"
            case .semibold: "Inter-SemiBold"
            case .bold: "Inter-Bold"
            case .italic: "Inter-Italic"
            }
        }
    }

    static func custom(_ weight: Weight = .regular, size: CGFloat, relativeTo style: Font.TextStyle) -> Font {
        .custom(weight.postScriptName, size: size, relativeTo: style)
    }

    static let largeTitle = custom(.bold, size: 26, relativeTo: .largeTitle)
    static let title = custom(.semibold, size: 20, relativeTo: .title)
    static let title2 = custom(.semibold, size: 17, relativeTo: .title2)
    static let title3 = custom(.semibold, size: 15.5, relativeTo: .title3)
    static let headline = custom(.semibold, size: 14.5, relativeTo: .headline)
    static let body = custom(.regular, size: 14.5, relativeTo: .body)
    static let bodyMedium = custom(.medium, size: 14.5, relativeTo: .body)
    static let callout = custom(.regular, size: 13.5, relativeTo: .callout)
    static let subheadline = custom(.regular, size: 13, relativeTo: .subheadline)
    static let subheadlineMedium = custom(.medium, size: 13, relativeTo: .subheadline)
    static let subheadlineSemibold = custom(.semibold, size: 13, relativeTo: .subheadline)
    static let footnote = custom(.regular, size: 12, relativeTo: .footnote)
    static let footnoteMedium = custom(.medium, size: 12, relativeTo: .footnote)
    static let footnoteSemibold = custom(.semibold, size: 12, relativeTo: .footnote)
    static let caption = custom(.regular, size: 11, relativeTo: .caption)
    static let captionMedium = custom(.medium, size: 11, relativeTo: .caption)
    static let captionSemibold = custom(.semibold, size: 11, relativeTo: .caption)
    static let caption2 = custom(.medium, size: 10.5, relativeTo: .caption2)

    static func uiFont(_ weight: Weight = .regular, size: CGFloat, style: UIFont.TextStyle? = nil) -> UIFont {
        let base = UIFont(name: weight.postScriptName, size: size) ?? .systemFont(ofSize: size)
        guard let style else { return base }
        return UIFontMetrics(forTextStyle: style).scaledFont(for: base)
    }

    static func applyGlobalAppearance() {
        let nav = UINavigationBar.appearance()
        nav.titleTextAttributes = [.font: uiFont(.semibold, size: 15.5)]
        nav.largeTitleTextAttributes = [.font: uiFont(.bold, size: 26)]
        let tab = UITabBarItem.appearance()
        tab.setTitleTextAttributes([.font: uiFont(.medium, size: 10.5)], for: .normal)
        tab.setTitleTextAttributes([.font: uiFont(.semibold, size: 10.5)], for: .selected)
    }
}

enum MarbleTheme {
    private static let paperAsset = "MarblePaper"
    static let paper = Color(paperAsset)
    static let windowPaper = UIColor(named: paperAsset)
    static let tint = adaptive(0x653E52, 0xE3B7CA)
    static let onTint = adaptive(0xFFFFFF, 0x282022)
    static let card = adaptive(0xFFFBF6, 0x2D2523)
    static let wash = adaptive(0xEEE3E0, 0x3C2C32)
    static let ink = adaptive(0x282022, 0xFFF4E9)
    static let muted = adaptive(0x695B59, 0xCBB9AD)
    static let line = adaptive(0xE2D6CB, 0x51443F)
    static let ready = adaptive(0x425A38, 0xBBD6A7)
    static let waiting = adaptive(0x76511F, 0xE9C284)
    static let problem = adaptive(0x913B42, 0xF5ABAF)
    static let clay = adaptive(0xEAB5A5, 0xDEA28F)
    static let moss = adaptive(0xC4D0A3, 0xB3C48C)
    static let panel = RoundedRectangle(cornerRadius: 16, style: .continuous)

    static func adaptive(_ light: UInt32, _ dark: UInt32) -> Color {
        Color(uiColor: UIColor { traits in
            let hex = traits.userInterfaceStyle == .dark ? dark : light
            return UIColor(red: Double(hex >> 16) / 255, green: Double(hex >> 8 & 255) / 255,
                           blue: Double(hex & 255) / 255, alpha: 1)
        })
    }

    static let hues = MarbleAvatarAppearance.hues

    static func paletteIndex(for hue: Int) -> Int {
        let normalized = (hue % 360 + 360) % 360
        return hues.indices.min { lhs, rhs in
            func distance(_ index: Int) -> Int {
                let delta = abs(hues[index].degrees - normalized)
                return min(delta, 360 - delta)
            }
            return distance(lhs) < distance(rhs)
        } ?? 0
    }

    /// The shared hue for a marble's avatar, name and reply.
    static func marble(hue: Int, brightness: Double = 0.72) -> Color {
        Color(
            hue: Double((hue % 360 + 360) % 360) / 360,
            saturation: 0.55, brightness: brightness
        )
    }

    static func status(_ name: String) -> Color {
        switch name {
        case "completed", "done", "live", "ok": return ready
        case "failed", "error", "offline", "blocked", "denied": return problem
        case "running", "cancelled", "interrupted": return waiting
        default: return muted
        }
    }
}

struct MarbleInlineButton: View {
    let title: LocalizedStringKey
    var role: ButtonRole? = nil
    var prominent = false
    var expands = false
    let action: () -> Void

    var body: some View {
        Button(role: role, action: action) {
            Text(title)
                .font(MarbleFont.footnoteMedium)
                .multilineTextAlignment(.center)
                .foregroundStyle(role == .destructive ? Color.red : prominent ? MarbleTheme.onTint : MarbleTheme.ink)
                .padding(.horizontal, 11)
                .padding(.vertical, 3)
                .fixedSize(horizontal: false, vertical: true)
                .frame(minWidth: 40, maxWidth: expands ? .infinity : nil, minHeight: 36)
                .contentShape(Capsule())
                .marbleFloating(tint: prominent ? (role == .destructive ? .red : MarbleTheme.tint) : nil,
                                interactive: true)
        }
        .buttonStyle(.plain)
    }
}

struct MarbleAdaptiveRow<Content: View>: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    var spacing: CGFloat = 8
    @ViewBuilder var content: () -> Content

    var body: some View {
        let layout = typeSize >= .xxxLarge
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: spacing))
            : AnyLayout(HStackLayout(spacing: spacing))
        layout { content() }
    }
}

struct MarbleValueRow: View {
    var title: LocalizedStringKey
    var value: String

    init(_ title: LocalizedStringKey, value: String) {
        self.title = title
        self.value = value
    }

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                Text(title)
                Spacer(minLength: 0)
                valueLabel
                    .multilineTextAlignment(.trailing)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(title)
                valueLabel
            }
        }
        .font(MarbleFont.subheadline)
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private var valueLabel: some View {
        Text(value)
            .font(MarbleFont.subheadline)
            .foregroundStyle(MarbleTheme.muted)
            .fixedSize(horizontal: false, vertical: true)
    }
}

struct MarbleEmptyState<Actions: View>: View {
    let title: Text
    var description: Text? = nil
    var systemImage: String? = nil
    @ViewBuilder var actions: () -> Actions

    var body: some View {
        VStack(spacing: 8) {
            if let systemImage {
                Image(systemName: systemImage)
                    .font(.body)
                    .foregroundStyle(MarbleTheme.muted)
                    .accessibilityHidden(true)
            }
            title
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(MarbleTheme.ink)
                .accessibilityAddTraits(.isHeader)
            if let description {
                description.font(.subheadline).foregroundStyle(MarbleTheme.muted)
            }
            actions()
        }
        .multilineTextAlignment(.center)
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity)
        .padding(.vertical, 20)
    }
}

extension MarbleEmptyState where Actions == EmptyView {
    init(_ title: LocalizedStringKey, description: Text? = nil, systemImage: String? = nil) {
        self.init(title: Text(title), description: description, systemImage: systemImage) { EmptyView() }
    }
}

extension View {
    /// Background for controls that float above the transcript.
    /// Liquid Glass with an opaque fill when transparency is reduced.
    func marbleFloating(in shape: some Shape = Capsule(), tint: Color? = nil, interactive: Bool = false) -> some View {
        modifier(MarbleFloatingMaterial(shape: shape, tint: tint, interactive: interactive))
    }

    func marbleChatBar<Bar: View>(edge: VerticalEdge, @ViewBuilder content: () -> Bar) -> some View {
        safeAreaBar(edge: edge, spacing: 0, content: content)
    }

    func marbleScrollEdges() -> some View {
        scrollEdgeEffectStyle(.soft, for: .all)
    }

    func marbleFormBackground() -> some View {
        scrollContentBackground(.hidden)
            .marbleScrollEdges()
            .marbleSurface()
    }

    func marbleSurface() -> some View {
        background { MarbleTheme.paper.ignoresSafeArea() }
    }

    func marbleRowBackground(_ color: Color = MarbleTheme.card) -> some View {
        listRowBackground(color)
    }

    func marbleSheetSurface() -> some View {
        presentationBackground(MarbleTheme.paper)
    }

    func marbleChatHeader() -> some View {
        padding(.horizontal, 16)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity)
    }
}

private struct MarbleFloatingMaterial<S: Shape>: ViewModifier {
    var shape: S
    var tint: Color?
    var interactive: Bool
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    func body(content: Content) -> some View {
        if reduceTransparency {
            content.background(tint ?? MarbleTheme.card, in: shape)
        } else {
            content.glassEffect(.regular.tint(tint).interactive(interactive), in: shape)
        }
    }
}

/// Chat title with a quiet connection mark: a small green dot while
/// connected, and a word only when it is not.
struct MarbleTitleView: View {
    var title: String
    var avatar: MarbleSpeakerStyle? = nil
    var avatarWorking = false
    @EnvironmentObject private var store: MarbleStore

    private var connectionText: String? {
        if store.needsToken { return "Access token expired" }
        if store.control.paused { return "Paused" }
        if store.connectionPaused { return "Not connected" }
        switch store.connection {
        case .idle: return "Not connected"
        case .connecting: return "Connecting…"
        case .live: return nil
        case .offline: return "Offline"
        }
    }

    var body: some View {
        let connectionText = connectionText
        VStack(spacing: 0) {
            HStack(spacing: 5) {
                if let avatar {
                    MarbleAvatar(
                        agent: MarbleAgent.resolve(name: avatar.name, glyph: avatar.glyph),
                        mood: avatarWorking ? .thinking : .idle,
                        size: .list,
                        surface: .page,
                        isActive: avatarWorking
                    )
                    .scaleEffect(24.0 / 40.0)
                    .frame(width: 24, height: 24)
                }
                Text(title)
                    .font(MarbleFont.subheadlineSemibold)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
                if connectionText == nil {
                    Circle()
                        .fill(MarbleTheme.ready)
                        .frame(width: 5, height: 5)
                }
            }
            if let connectionText {
                Text(connectionText)
                    .font(MarbleFont.caption)
                    .foregroundStyle(MarbleTheme.muted)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(title), \(connectionText ?? "Connected")")
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier("chat.title")
    }
}

/// Toolbar status: a small colored dot plus plain text.
struct MarbleStatusText: View {
    var label: String
    var tone: Color

    var body: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(tone)
                .frame(width: 7, height: 7)
            Text(label)
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }
}

struct MarbleConnectionNotice: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var replacesToken = false

    var body: some View {
        if store.needsToken || store.connectionPaused || store.connection == .offline || store.connection == .connecting {
            VStack(alignment: .leading, spacing: 6) {
                if store.needsToken {
                    Label("Access token expired", systemImage: "key.slash")
                    Button("Replace token") { replacesToken = true }
                } else if store.connectionPaused {
                    Label("Disconnected", systemImage: "network.slash")
                    Button("Connect") { store.reconnect(force: true) }
                } else if store.connection == .offline {
                    Label("Marble is offline", systemImage: "wifi.slash")
                    Text("Check that your host is running and reachable.")
                        .foregroundStyle(MarbleTheme.muted)
                    MarbleInlineButton(title: "Retry connection") { store.reconnect(force: true) }
                } else {
                    ProgressView("Connecting to your host…")
                }
            }
            .font(.subheadline)
            .foregroundStyle(MarbleTheme.ink)
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MarbleTheme.card, in: MarbleTheme.panel)
            .sheet(isPresented: $replacesToken) {
                MarbleOnboardingView(expiredToken: true) { replacesToken = false }
                    .marbleSheetSurface()
            }
        }
    }
}

/// Three dots that rise and fade in turn, the way Messages shows typing.
struct MarbleWorkingDots: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 30, paused: reduceMotion)) { context in
            let time = context.date.timeIntervalSinceReferenceDate
            HStack(spacing: 4) {
                ForEach(0..<3, id: \.self) { index in
                    let phase = reduceMotion ? 0.5 : (sin((time * 2 * .pi / 1.2) - Double(index) * 0.9) + 1) / 2
                    Circle()
                        .fill(Color.secondary)
                        .frame(width: 7, height: 7)
                        .opacity(0.35 + 0.65 * phase)
                        .offset(y: -2.5 * phase)
                }
            }
        }
        .accessibilityHidden(true)
    }
}

/// Where the reply will appear: a small grey bubble with the dots and a
/// quiet line saying who is working.
struct MarbleThinkingBubble: View {
    var name: String = "Marble"
    var retrying = false
    var status: String? = nil
    var speaker: MarbleSpeakerStyle? = nil

    private var title: String { retrying ? "\(name) is retrying…" : status ?? "\(name) is working…" }

    var body: some View {
        HStack(spacing: 8) {
            if let speaker {
                MarbleAvatar(
                    agent: MarbleAgent.resolve(name: speaker.name, glyph: speaker.glyph),
                    mood: .thinking,
                    size: .list,
                    surface: .page,
                    isActive: true
                )
                .scaleEffect(32.0 / 40.0)
                .frame(width: 32, height: 32)
            }
            MarbleWorkingDots()
                .padding(.horizontal, 10)
                .padding(.vertical, 9)
                .background(
                    MarbleTheme.card,
                    in: MarbleTheme.panel
                )
            Text(title)
                .font(MarbleFont.footnote)
                .foregroundStyle(MarbleTheme.muted)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(title)
        .accessibilityIdentifier("\(name) is working")
    }
}
