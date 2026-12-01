import Foundation
import SwiftUI
import UIKit

/// Place around the Chats root view to run the splash once per root lifetime.
@available(iOS 17.0, *)
public struct MarbleLaunchIntro<Chats: View>: View {
    private let chats: Chats
    private let preferPageMatteInLightMode: Bool

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var showingSplash = true
    @State private var videoIsReady = false

    public init(
        preferPageMatteInLightMode: Bool = false,
        @ViewBuilder chats: () -> Chats
    ) {
        self.preferPageMatteInLightMode = preferPageMatteInLightMode
        self.chats = chats()
    }

    public var body: some View {
        ZStack {
            chats
                .allowsHitTesting(!showingSplash)
                .accessibilityHidden(showingSplash)

            if showingSplash {
                splash
                    .transition(.opacity)
                    .zIndex(1)
            }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .background { showChats() }
        }
    }

    private var splash: some View {
        let url = scenePhase == .active && !reduceMotion ? introductionURL : nil
        return GeometryReader { frame in
            ZStack {
                pageColor

                if let url {
                    MarblePlayerView(url: url, loop: false, onFinished: { showChats() }) { ready in
                        if ready {
                            withAnimation(.easeOut(duration: 0.12)) { videoIsReady = true }
                        }
                    }
                    .id(url)
                    .frame(width: 160, height: 160)
                }

                if !videoIsReady {
                    pageColor
                    launchImage
                        .resizable()
                        .interpolation(.high)
                        .scaledToFit()
                        .frame(width: 160, height: 160)
                }
            }
            .frame(width: frame.size.width, height: frame.size.height)
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
        .onChange(of: url) { videoIsReady = false }
        .task(id: scenePhase) {
            guard scenePhase == .active else { return }
            if reduceMotion || url == nil {
                showChats()
                return
            }

            // Leave the splash even if a corrupt or unsupported asset never starts.
            do {
                try await Task.sleep(nanoseconds: 3_000_000_000)
                showChats()
            } catch {
                return
            }
        }
        .onChange(of: reduceMotion) { _, enabled in
            if enabled && scenePhase == .active { showChats() }
        }
    }

    private var launchImage: Image {
        if let catalogImage = UIImage(named: "MarbleLaunch") {
            return Image(uiImage: catalogImage)
        }
        if let url = Bundle.main.url(
            forResource: "marble-launch@3x",
            withExtension: "png",
            subdirectory: "MarbleAvatarAssets/Stills/480"
        ), let png = UIImage(contentsOfFile: url.path) {
            return Image(uiImage: png)
        }
        return Image("MarbleLaunch")
    }

    private var pageColor: Color {
        let rgb = colorScheme == .dark ? (32.0, 27.0, 26.0) : (247.0, 242.0, 235.0)
        return Color(.sRGB, red: rgb.0 / 255, green: rgb.1 / 255, blue: rgb.2 / 255, opacity: 1)
    }

    private var introductionURL: URL? {
        let variants = colorScheme == .dark
            ? ["alpha"]
            : preferPageMatteInLightMode ? ["page", "alpha"] : ["alpha", "page"]
        return variants.lazy.compactMap { variant in
            Bundle.main.url(
                forResource: "marble-intro@3x",
                withExtension: "mp4",
                subdirectory: "MarbleAvatarAssets/Video/\(variant)/480"
            )
        }.first
    }

    @MainActor private func showChats() {
        guard showingSplash else { return }
        withAnimation(.easeInOut(duration: 0.30)) {
            showingSplash = false
        }
    }
}
