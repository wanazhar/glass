import SwiftUI
import UIKit
import UserNotifications

/// Read the deep-link target out of a notification.
func marbleConversationId(from userInfo: [AnyHashable: Any]) -> String? {
    guard let marble = userInfo["marble"] as? [String: Any] else { return nil }
    let id = marble["conversationId"] as? String
    return (id?.isEmpty == false) ? id : nil
}

/// Read a waiting approval or question out of a notification.
func marbleNeedsYouTarget(from userInfo: [AnyHashable: Any]) -> MarbleNeedsYouTarget? {
    guard let marble = userInfo["marble"] as? [String: Any],
          let conversationId = marbleConversationId(from: userInfo),
          let cardId = marble["cardId"] as? String,
          !cardId.isEmpty else { return nil }
    return MarbleNeedsYouTarget(
        conversationId: conversationId,
        approvalId: cardId,
        threadId: marble["threadId"] as? String
    )
}

@main
final class MarbleAppDelegate: UIResponder, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        MarbleFont.applyGlobalAppearance()
        #if DEBUG
        if ProcessInfo.processInfo.arguments.contains("-MarbleUITestClipboard") {
            let image = UIGraphicsImageRenderer(size: CGSize(width: 128, height: 96)).image { context in
                UIColor.systemIndigo.setFill()
                context.fill(CGRect(x: 0, y: 0, width: 128, height: 96))
                UIColor.systemYellow.setFill()
                context.cgContext.fillEllipse(in: CGRect(x: 32, y: 16, width: 64, height: 64))
            }
            if let data = image.pngData() {
                UIPasteboard.general.items = [["public.png": data, "public.utf8-plain-text": "Clipboard proof: Indigo Lantern"]]
            }
        }
        #endif
        UNUserNotificationCenter.current().delegate = self
        MarbleBackgroundConnection.endActivitiesFromPreviousLaunch()
        return true
    }

    func applicationWillTerminate(_ application: UIApplication) {
        MarbleBackgroundConnection.endActivitiesBeforeTermination()
    }

    /// A tapped notification opens the conversation that needed attention, not
    /// whatever happened to be selected last time.
    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let userInfo = response.notification.request.content.userInfo
        if let target = marbleNeedsYouTarget(from: userInfo) {
            NotificationCenter.default.post(name: .marbleOpenNeedsYou, object: target)
        } else if let id = marbleConversationId(from: userInfo) {
            NotificationCenter.default.post(name: .marbleOpenConversation, object: id)
        }
        completionHandler()
    }

    /// The open chat already shows its own updates.
    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        let userInfo = notification.request.content.userInfo
        let target = marbleConversationId(from: userInfo)
        let marble = userInfo["marble"] as? [String: Any]
        let threadId = marble?["threadId"] as? String
        let mirroredInEveryone = marble?["mirroredInEveryone"] as? String == "true"
        return await MainActor.run {
            let shouldSuppress = UIApplication.shared.connectedScenes.contains { scene in
                guard scene.activationState == .foregroundActive || scene.activationState == .foregroundInactive,
                      let delegate = scene.delegate as? MarbleSceneDelegate else { return false }
                return !delegate.shouldPresentNotification(
                    target: target, threadId: threadId, mirroredInEveryone: mirroredInEveryone
                )
            }
            return shouldSuppress ? [] : [.banner, .sound, .list]
        }
    }

    func application(
        _ application: UIApplication,
        configurationForConnecting connectingSceneSession: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let configuration = UISceneConfiguration(
            name: "Marble",
            sessionRole: connectingSceneSession.role
        )
        configuration.delegateClass = MarbleSceneDelegate.self
        return configuration
    }
}

final class MarbleScenePhaseBridge: ObservableObject {
    @Published var phase: ScenePhase = .active
}

private struct MarbleSceneHost<Content: View>: View {
    @ObservedObject var scenePhaseBridge: MarbleScenePhaseBridge
    let content: Content

    var body: some View {
        content
            .environment(\.scenePhase, scenePhaseBridge.phase)
    }
}

final class MarbleSceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private let scenePhaseBridge = MarbleScenePhaseBridge()
    #if DEBUG
    private let store: MarbleStore = {
        ProcessInfo.processInfo.arguments.contains("-MarbleUITestFixture")
            ? MarbleStore.uiTestFixture()
            : MarbleStore()
    }()
    #else
    private let store = MarbleStore()
    #endif
    private let navigation = MarbleNavigationModel()
    #if DEBUG
    private var didPresentTestActivity = false
    #endif

    func shouldPresentNotification(target: String?, threadId: String?, mirroredInEveryone: Bool) -> Bool {
        guard store.onboarded, !store.needsToken,
              window?.rootViewController?.presentedViewController == nil else { return true }
        let visibleChat = navigation.state.visibleChat { id in
            store.prism.marbles.first { $0.id == id }?.conversationId
        }
        return MarbleNotificationCursor.shouldPresent(
            target: target,
            visibleChat: visibleChat,
            threadId: threadId,
            visibleThreadId: navigation.state.visibleThreadId,
            mirroredInEveryone: mirroredInEveryone
        )
    }

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else { return }
        MarbleStore.liveActivityStore = store
        store.shouldPresentReply = { [weak self] target, threadId, mirroredInEveryone in
            self?.shouldPresentNotification(
                target: target, threadId: threadId, mirroredInEveryone: mirroredInEveryone
            ) ?? false
        }
        // A notification or deep link can launch the app cold; honour its target too.
        if let response = connectionOptions.notificationResponse {
            let userInfo = response.notification.request.content.userInfo
            if let target = marbleNeedsYouTarget(from: userInfo) {
                navigation.openNeedsYou(target)
            } else if let id = marbleConversationId(from: userInfo) {
                navigation.queuePendingOpen(id)
            }
        }
        if let url = connectionOptions.urlContexts.first?.url {
            openNeedsYouURL(url)
        }
        let root = MarbleSceneHost(scenePhaseBridge: scenePhaseBridge, content: Group {
            if ProcessInfo.processInfo.arguments.contains("-MarbleSkipLaunchIntro") {
                MarbleRootView()
            } else {
                MarbleLaunchIntro {
                    MarbleRootView()
                }
            }
        })
        .font(MarbleFont.body)
        .environmentObject(store)
        .environmentObject(navigation)
        let controller = UIHostingController(rootView: root)
        controller.view.backgroundColor = MarbleTheme.windowPaper

        let window = UIWindow(windowScene: windowScene)
        window.rootViewController = controller
        window.backgroundColor = MarbleTheme.windowPaper
        window.tintColor = UIColor(named: "AccentColor")
        window.makeKeyAndVisible()
        self.window = window
    }

    /// Deep links never reach SwiftUI's `.onOpenURL` here: this app owns its
    /// window through a scene delegate, so URLs arrive as scene URL contexts.
    func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
        for context in URLContexts {
            openNeedsYouURL(context.url)
        }
    }

    private func openNeedsYouURL(_ url: URL) {
        guard let target = MarbleNeedsYouLink.target(from: url),
              !store.isDeletedConversation(target.conversationId) else { return }
        navigation.openNeedsYou(target)
    }

    func sceneWillResignActive(_ scene: UIScene) {
        scenePhaseBridge.phase = .inactive
        store.appWillResignActive()
    }

    func sceneDidEnterBackground(_ scene: UIScene) {
        scenePhaseBridge.phase = .background
        store.appDidEnterBackground()
    }

    func sceneDidBecomeActive(_ scene: UIScene) {
        scenePhaseBridge.phase = .active
        store.appBecameActive()
        #if DEBUG
        let arguments = ProcessInfo.processInfo.arguments
        if !didPresentTestActivity, arguments.contains("-MarbleUITestFixture"),
           let option = arguments.last, let count = ["-MarbleUITestSingleActivity": 1, "-MarbleUITestMultiActivity": 2][option] {
            didPresentTestActivity = true
            store.presentTestWorkActivity(agentCount: count)
        }
        #endif
    }

    func sceneDidDisconnect(_ scene: UIScene) {
        store.sceneDisconnected()
    }
}

extension Notification.Name {
    /// Posted with a conversation id when a notification asks to open one.
    static let marbleOpenConversation = Notification.Name("marble.open.conversation")
    /// Posted with a needs-you target when a notification asks to open one.
    static let marbleOpenNeedsYou = Notification.Name("marble.open.needs.you")
}
