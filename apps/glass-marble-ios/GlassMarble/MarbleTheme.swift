import SwiftUI
import UIKit

enum MarbleFont {
    static let largeTitle: Font = .title.bold()
    static let title: Font = .title3.weight(.semibold)
    static let title2: Font = .headline
    static let title3: Font = .subheadline.weight(.semibold)
    static let headline: Font = .subheadline.weight(.semibold)
    static let body: Font = .subheadline
    static let bodyMedium: Font = .subheadline.weight(.medium)
    static let callout: Font = .footnote
    static let subheadline: Font = .footnote
    static let subheadlineMedium: Font = .footnote.weight(.medium)
    static let subheadlineSemibold: Font = .footnote.weight(.semibold)
    static let footnote: Font = .caption
    static let footnoteMedium: Font = .caption.weight(.medium)
    static let footnoteSemibold: Font = .caption.weight(.semibold)
    static let caption: Font = .caption2
    static let captionMedium: Font = .caption2.weight(.medium)
    static let captionSemibold: Font = .caption2.weight(.semibold)
    static let caption2: Font = .caption2.weight(.medium)

    static func applyGlobalAppearance() {
        let nav = UINavigationBar.appearance()
        nav.titleTextAttributes = [.foregroundColor: UIColor(MarbleTheme.ink)]
        nav.largeTitleTextAttributes = [.foregroundColor: UIColor(MarbleTheme.ink)]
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
    static let placeholder = adaptive(0x897B75, 0xA28E85)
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

/// Shared composer geometry (A3 / R6): one circle diameter for every drawn
/// composer button and one filled primary action.
enum MarbleComposerMetrics {
    static let circleDiameter: CGFloat = 36
}

/// Unified trailing value label (A12 / R8) — readable contrast everywhere,
/// never disabled-looking `.tertiary` or dimmed opacity.
struct MarbleTrailingValue: View {
    let text: String
    var showChevron = false

    init(_ text: String, showChevron: Bool = false) {
        self.text = text
        self.showChevron = showChevron
    }

    var body: some View {
        HStack(spacing: 4) {
            Text(text)
                .font(MarbleFont.subheadline)
                .foregroundStyle(MarbleTheme.muted)
                .lineLimit(1)
                .truncationMode(.tail)
            if showChevron {
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(MarbleTheme.muted.opacity(0.85))
                    .accessibilityHidden(true)
            }
        }
    }
}

extension View {
    /// Unified trailing value styling (A12 / R8).
    func marbleTrailingValue() -> some View {
        self
            .font(MarbleFont.subheadline)
            .foregroundStyle(MarbleTheme.muted)
            .lineLimit(1)
    }

    /// Standard native scroll-edge navigation appearance (V items / R3):
    /// keeps the navigation bar legible over scrolled content without custom chrome.
    func marbleNativeScrollEdge(navigationBarVisibility: Visibility = .automatic) -> some View {
        self
            .scrollBounceBehavior(.basedOnSize)
            .toolbarBackground(.regularMaterial, for: .navigationBar)
            .toolbarBackgroundVisibility(navigationBarVisibility, for: .navigationBar)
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

extension EnvironmentValues {
    @Entry var marbleDisclosureScroll: ScrollViewProxy? = nil
}

struct MarbleDisclosureStyle: DisclosureGroupStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.marbleDisclosureScroll) private var scroll
    let revealAnchor: String

    func makeBody(configuration: Configuration) -> some View {
        Group {
            Button {
                let expanding = !configuration.isExpanded
                withAnimation(reduceMotion ? nil : .default) {
                    configuration.isExpanded = expanding
                } completion: {
                    if expanding && configuration.isExpanded {
                        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.22)) {
                            scroll?.scrollTo(revealAnchor, anchor: .bottom)
                        }
                    }
                }
            } label: {
                HStack {
                    configuration.label
                        .foregroundStyle(MarbleTheme.ink)
                    Spacer(minLength: 8)
                    Image(systemName: "chevron.forward")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.tertiary)
                        .rotationEffect(.degrees(configuration.isExpanded ? 90 : 0))
                        .accessibilityHidden(true)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(configuration.isExpanded ? "Expanded" : "Collapsed")
            if configuration.isExpanded {
                configuration.content
            }
        }
    }
}

enum MarbleSurfaceMetrics {
    static let cardRadius: CGFloat = 24
    static let rowHeight: CGFloat = 56
    static let rowInset: CGFloat = 16
    static let rowPadding: CGFloat = 8
    static let pageMargin: CGFloat = 16
    static let spacing: CGFloat = 14
}

struct MarbleSectionHeader: View {
    var title: LocalizedStringKey

    init(_ title: LocalizedStringKey) {
        self.title = title
    }

    var body: some View {
        Text(title)
            .font(.footnote.weight(.semibold))
            .foregroundStyle(MarbleTheme.muted)
            .textCase(nil)
            .accessibilityAddTraits(.isHeader)
    }
}

struct MarbleCardDivider: View {
    var leading: CGFloat = MarbleSurfaceMetrics.rowInset

    var body: some View {
        Divider()
            .overlay(MarbleTheme.line)
            .padding(.leading, leading)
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
                    .foregroundStyle(MarbleTheme.ink)
                Spacer(minLength: 0)
                valueLabel
                    .multilineTextAlignment(.trailing)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(title)
                    .foregroundStyle(MarbleTheme.ink)
                valueLabel
                    .frame(maxWidth: .infinity, alignment: .trailing)
                    .multilineTextAlignment(.trailing)
            }
        }
        .font(MarbleFont.body)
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
            .toolbarBackground(.regularMaterial, for: .navigationBar)
            .toolbarBackgroundVisibility(.automatic, for: .navigationBar)
    }

    func marbleFormBackground() -> some View {
        listStyle(.insetGrouped)
            .listSectionSpacing(MarbleSurfaceMetrics.spacing)
            .environment(\.defaultMinListRowHeight, MarbleSurfaceMetrics.rowHeight)
            .font(MarbleFont.body)
            .scrollContentBackground(.hidden)
            .marbleScrollEdges()
            .marbleSurface()
    }

    func marbleSurface() -> some View {
        background { MarbleTheme.paper.ignoresSafeArea() }
    }

    func marbleRowBackground(_ color: Color = MarbleTheme.card) -> some View {
        listRowBackground(color)
            .listRowSeparatorTint(MarbleTheme.line)
    }

    func marbleCard() -> some View {
        background(MarbleTheme.card, in: RoundedRectangle(cornerRadius: MarbleSurfaceMetrics.cardRadius))
    }

    func marbleCardRow() -> some View {
        padding(.horizontal, MarbleSurfaceMetrics.rowInset)
            .padding(.vertical, MarbleSurfaceMetrics.rowPadding)
            .frame(maxWidth: .infinity, minHeight: MarbleSurfaceMetrics.rowHeight, alignment: .leading)
    }

    func marbleSheetSurface() -> some View {
        presentationBackground(MarbleTheme.paper)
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
    var subtitle: String? = nil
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

    private var resolvedTitles: (primary: String, secondary: String?) {
        if let subtitle, !subtitle.isEmpty, subtitle != title {
            let prefix = "\(title) · "
            return (title, subtitle.hasPrefix(prefix) ? String(subtitle.dropFirst(prefix.count)) : subtitle)
        }
        let parts = title.components(separatedBy: " · ")
        if parts.count == 2, !parts[0].isEmpty, !parts[1].isEmpty {
            return (parts[0], parts[1])
        }
        return (title, nil)
    }

    var body: some View {
        let connectionText = connectionText
        let names = resolvedTitles
        HStack(spacing: 6) {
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
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 5) {
                    Text(names.primary)
                        .font(.subheadline.weight(.semibold))
                        .lineLimit(names.secondary == nil ? 2 : 1)
                        .minimumScaleFactor(0.85)
                    Circle()
                        .fill(connectionText == nil ? MarbleTheme.ready : MarbleTheme.waiting)
                        .frame(width: 5, height: 5)
                }
                if let secondary = names.secondary {
                    Text(secondary)
                        .font(.caption2)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(2)
                        .minimumScaleFactor(0.85)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel([names.primary, names.secondary, connectionText ?? "Connected"].compactMap { $0 }.joined(separator: ", "))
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
    var collaborationStatus: String? = nil
    var onCollaborationStatus: (() -> Void)? = nil
    var stopID: String? = nil
    var onStop: (() -> Void)? = nil

    private var title: String { retrying ? "\(name) is retrying…" : status ?? "\(name) is working…" }

    var body: some View {
        MarbleProgressRow {
            MarbleWorkingDots()
                .scaleEffect(0.65)
        } content: {
            if let collaborationStatus, let onCollaborationStatus {
                Button(action: onCollaborationStatus) {
                    Text(collaborationStatus)
                        .multilineTextAlignment(.leading)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(collaborationStatus)
                .accessibilityIdentifier("transcript.collaborationStatus")
            } else {
                Text(title)
                    .accessibilityIdentifier("\(name) is working")
            }
            if let onStop {
                Spacer(minLength: 4)
                Button("Stop", role: .destructive, action: onStop)
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                    .accessibilityLabel("Stop \(name)")
                    .accessibilityIdentifier(stopID ?? "stop")
            }
        }
    }
}
