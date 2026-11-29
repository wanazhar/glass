import SwiftUI

@main
struct GlassApp: App {
    @State private var model: AppModel = {
        let arguments = ProcessInfo.processInfo.arguments
        #if DEBUG
        if arguments.contains("-GlassDemo") {
            return .demo(threadCount: arguments.contains("-GlassDrawerPerformance") ? 1_000 : 336)
        }
        #endif
        let model = AppModel()
        if ProcessInfo.processInfo.arguments.contains("-GlassResetState") { model.resetForTesting() }
        return model
    }()

    init() {
        Attention.install()
        KeepAlive.install()
        ReplyLiveActivity.clearPreviousLaunch()
        // One title treatment on every screen: the semibold Dynamic Type titles of the main Settings page.
        let bar = UINavigationBar.appearance()
        bar.largeTitleTextAttributes = [.font: UIFontMetrics(forTextStyle: .largeTitle)
            .scaledFont(for: .systemFont(ofSize: 34, weight: .semibold))]
        bar.titleTextAttributes = [.font: UIFontMetrics(forTextStyle: .headline)
            .scaledFont(for: .systemFont(ofSize: 17, weight: .semibold))]
    }

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(model)
        }
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    #if DEBUG
    @Environment(\.scenePhase) private var scenePhase
    #endif
    @AppStorage(ThemePreference.key) private var theme: ThemePreference = .system
    @State private var showsSplash = !ProcessInfo.processInfo.arguments.contains("-GlassResetState")
        && !ProcessInfo.processInfo.arguments.contains("-GlassSkipSplash")
    private var demoLaunchFrame: String? {
        #if DEBUG
        guard ProcessInfo.processInfo.arguments.contains("-GlassDemo") else { return nil }
        if LensPreview.current == .splash { return "ripple" }
        return UserDefaults.standard.string(forKey: "GlassLaunchFrame")
        #else
        return nil
        #endif
    }

    var body: some View {
        Group {
            if model.endpoint == nil || model.phase == .unpaired {
                PairingView()
            } else {
                ThreadsView()
            }
        }
        .accessibilityHidden(showsSplash)
        .overlay {
            if showsSplash {
                LaunchView(sample: launchSample, reduced: reduceMotion) { showsSplash = false }
            }
        }
        .preferredColorScheme(theme.colorScheme)
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.2), value: model.phase == .unpaired)
        .task(id: model.endpoint) {
            if model.phase == .connecting { await model.refresh() }
        }
        .onOpenURL { url in
            if let id = ReplyActivityAttributes.threadID(from: url) { model.pendingThreadLink = id }
        }
        #if DEBUG
        .task(id: scenePhase) {
            if scenePhase == .active, ProcessInfo.processInfo.arguments.contains("-GlassLiveActivityPreview") {
                KeepAlive.shared.previewActivity()
            }
        }
        #endif
    }

    private var launchSample: Double? {
        switch demoLaunchFrame {
        case "start": 0
        case "ripple": 0.45
        case "handoff": LaunchView.duration
        default: nil
        }
    }
}
