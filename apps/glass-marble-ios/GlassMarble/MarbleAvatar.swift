import AVFoundation
import Foundation
import SwiftUI
import UIKit

public enum MarbleAgent: String, CaseIterable, Sendable {
    case marble, dietrich, ada, lead, engineer, designer, researcher

    public init?(agentName: String) {
        self.init(rawValue: agentName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
    }
}

public enum MarbleMood: String, CaseIterable, Sendable {
    case idle, thinking, talking, sleeping, offline, done
}

public enum MarbleAvatarSize: Int, CaseIterable, Sendable {
    case activity = 24
    case list = 40
    case roster = 46
    case row = 56
    case profile = 120
    case hero = 160

    public var points: CGFloat { CGFloat(rawValue) }
    fileprivate var pixels: Int {
        (self == .roster ? Self.row.rawValue : self == .activity ? Self.list.rawValue : rawValue) * 3
    }
}

public enum MarbleAvatarSurface: String, Sendable {
    case card, page, transparent
}

@available(iOS 17.0, *)
public struct MarbleAvatar: View {
    public var agent: MarbleAgent
    public var mood: MarbleMood
    public var size: MarbleAvatarSize
    public var surface: MarbleAvatarSurface
    /// Set true for the one agent whose clip should play.
    public var isActive: Bool
    public var onDone: (@MainActor @Sendable () -> Void)?

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.scenePhase) private var scenePhase
    @State private var blinking = false
    @State private var readyURL: URL?
    @State private var playedDone = false

    public init(
        agent: MarbleAgent,
        mood: MarbleMood = .idle,
        size: MarbleAvatarSize = .list,
        surface: MarbleAvatarSurface = .card,
        isActive: Bool = false,
        onDone: (@MainActor @Sendable () -> Void)? = nil
    ) {
        self.agent = agent
        self.mood = mood
        self.size = size
        self.surface = surface
        self.isActive = isActive
        self.onDone = onDone
    }

    public var body: some View {
        let videoURL = canPlay ? clipURL : nil
        let motionVisible = videoURL != nil && videoURL == readyURL
        let blinkID = canBlink ? agent.rawValue : ""
        ZStack {
            still(showBlink: canBlink && blinking)
                .id(mood)
                .transition(.opacity)
                .opacity(motionVisible ? 0 : 1)

            if let videoURL {
                MarbleClip(url: videoURL, loop: mood != .done, onFinished: {
                    if mood == .done { finishDone() }
                }) { ready in
                    withAnimation(.easeInOut(duration: 0.30)) {
                        if ready {
                            readyURL = videoURL
                        } else if readyURL == videoURL {
                            readyURL = nil
                        }
                    }
                }
                .id(videoURL)
                .transition(.opacity)
                .zIndex(1)
            }
        }
        .frame(width: size.points, height: size.points)
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.30), value: mood)
        .animation(canPlay ? .easeInOut(duration: 0.30) : nil, value: videoURL)
        .onChange(of: videoURL) { readyURL = nil }
        .onChange(of: mood) { _, nextMood in
            if nextMood != .done { playedDone = false }
        }
        .task(id: skipDoneAnimation) {
            if skipDoneAnimation { finishDone() }
        }
        .task(id: blinkID) {
            blinking = false
            guard !blinkID.isEmpty else { return }
            do {
                while !Task.isCancelled {
                    try await Task.sleep(nanoseconds: UInt64.random(in: 4_500_000_000...8_500_000_000))
                    blinking = true
                    try await Task.sleep(nanoseconds: 135_000_000)
                    blinking = false
                }
            } catch {
                blinking = false
            }
        }
        .accessibilityHidden(true)
    }

    private var canPlay: Bool {
        let requested = mood == .done ? !playedDone : isActive
        return requested && !reduceMotion && scenePhase == .active
    }

    private var skipDoneAnimation: Bool {
        mood == .done && !playedDone && (reduceMotion || clipURL == nil)
    }

    private func finishDone() {
        guard !playedDone else { return }
        playedDone = true
        onDone?()
    }

    private var canBlink: Bool {
        (size == .list || size == .roster) && mood == .idle && !isActive && !reduceMotion && scenePhase == .active
    }

    private var clipURL: URL? {
        let alpha = colorScheme == .dark || surface == .transparent
        let folder = alpha ? "alpha" : surface.rawValue
        return Bundle.main.url(
            forResource: "\(agent.rawValue)-\(mood.rawValue)@3x",
            withExtension: "mp4",
            subdirectory: "MarbleAvatarAssets/Video/\(folder)/\(size.pixels)"
        )
    }

    @ViewBuilder
    private func still(showBlink: Bool) -> some View {
        let suffix = showBlink ? "-blink" : mood == .idle ? "" : "-\(mood.rawValue)"
        if let image = loadStill(suffix: suffix) ?? loadStill(suffix: "") {
            Image(uiImage: image)
                .renderingMode(.original)
                .resizable()
                .interpolation(.high)
                .scaledToFit()
        }
    }

    private func loadStill(suffix: String) -> UIImage? {
        guard let url = Bundle.main.url(
            forResource: "\(agent.rawValue)\(suffix)@3x",
            withExtension: "png",
            subdirectory: "MarbleAvatarAssets/Stills/\(size.pixels)"
        ) else { return nil }
        return UIImage(contentsOfFile: url.path)
    }
}

@available(iOS 15.0, *)
private struct MarbleClip: View {
    let url: URL
    let loop: Bool
    let onFinished: @MainActor @Sendable () -> Void
    let onReady: @MainActor @Sendable (Bool) -> Void
    @State private var ready = false

    // Preserve the wool and fade the outer matte into the surrounding theme.
    private static let edgeStops: [Gradient.Stop] = [
        .init(color: .clear, location: 0),
        .init(color: .black, location: 0.045),
        .init(color: .black, location: 0.955),
        .init(color: .clear, location: 1)
    ]

    var body: some View {
        MarblePlayerView(url: url, loop: loop, onFinished: { onFinished() }) { ready in
            withAnimation(.easeInOut(duration: 0.30)) { self.ready = ready }
            onReady(ready)
        }
        .mask {
            LinearGradient(stops: Self.edgeStops, startPoint: .leading, endPoint: .trailing)
                .mask {
                    LinearGradient(stops: Self.edgeStops, startPoint: .top, endPoint: .bottom)
                }
        }
        .opacity(ready ? 1 : 0)
        .allowsHitTesting(false)
    }
}

@available(iOS 15.0, *)
struct MarblePlayerView: UIViewRepresentable {
    let url: URL
    let loop: Bool
    let onFinished: @MainActor @Sendable () -> Void
    let onReady: @MainActor @Sendable (Bool) -> Void

    func makeUIView(context: Context) -> MarblePlayerSurface {
        let view = MarblePlayerSurface()
        view.load(url, loop: loop, onFinished: onFinished, onReady: onReady)
        return view
    }

    func updateUIView(_ view: MarblePlayerSurface, context: Context) {}

    static func dismantleUIView(_ view: MarblePlayerSurface, coordinator: ()) {
        view.stop()
    }
}

final class MarblePlayerSurface: UIView {
    override class var layerClass: AnyClass { AVPlayerLayer.self }
    private var playerLayer: AVPlayerLayer { layer as! AVPlayerLayer }
    private var player: AVQueuePlayer?
    private var looper: AVPlayerLooper?
    private var readiness: NSKeyValueObservation?
    private var terminalObservers: [NSObjectProtocol] = []

    func load(
        _ url: URL,
        loop: Bool,
        onFinished: @escaping @MainActor @Sendable () -> Void,
        onReady: @escaping @MainActor @Sendable (Bool) -> Void
    ) {

        isOpaque = false
        backgroundColor = .clear
        playerLayer.isOpaque = false
        playerLayer.backgroundColor = UIColor.clear.cgColor
        playerLayer.videoGravity = .resizeAspect
        let player = AVQueuePlayer()
        player.isMuted = true
        self.player = player
        let item = AVPlayerItem(url: url)
        if loop {
            looper = AVPlayerLooper(player: player, templateItem: item)
        } else {
            player.insert(item, after: nil)
            // Keep the last presented frame while the parent view fades it out.
            player.actionAtItemEnd = .pause
            let terminalEvents: [Notification.Name] = [
                .AVPlayerItemDidPlayToEndTime, .AVPlayerItemFailedToPlayToEndTime
            ]
            terminalObservers = terminalEvents.map { name in
                NotificationCenter.default.addObserver(forName: name, object: item, queue: .main) { _ in
                    DispatchQueue.main.async { onFinished() }
                }
            }
        }
        readiness = playerLayer.observe(\.isReadyForDisplay, options: [.initial, .new]) { layer, _ in
            let ready = layer.isReadyForDisplay
            DispatchQueue.main.async { onReady(ready) }
        }
        playerLayer.player = player
        player.play()
    }

    func stop() {
        readiness = nil
        for observer in terminalObservers { NotificationCenter.default.removeObserver(observer) }
        terminalObservers.removeAll()
        looper?.disableLooping()
        looper = nil
        player?.pause()
        player?.removeAllItems()
        playerLayer.player = nil
        player = nil
    }
}
