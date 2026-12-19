import SwiftUI
import UIKit

struct MarbleDesktopControlRow: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.scenePhase) private var scenePhase

    let status: MarbleDesktopStatus
    let open: () -> Void

    private var holderName: String {
        status.visibleHolder?.name
            ?? status.visibleHolder?.marble.map { $0 == "lead" ? "Lead" : $0.capitalized }
            ?? "Lead"
    }

    private var title: String {
        status.visibleHolder?.kind == "user" ? "You’re using the computer" : "\(holderName) is using the computer"
    }

    var body: some View {
        Button(action: open) {
            HStack(spacing: 10) {
                MarbleAvatar(
                    agent: MarbleAgent(agentName: holderName) ?? .marble,
                    mood: .thinking,
                    size: .activity,
                    surface: .page,
                    isActive: scenePhase == .active
                )
                .frame(width: 30, height: 30)
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(MarbleTheme.ink)
                    Text("Tap to open the live view")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                MarbleDesktopThumbnail()
                    .environmentObject(store)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
        .accessibilityHint("Opens the live computer view")
        .accessibilityIdentifier("transcript.desktopControl")
    }
}

struct MarbleDesktopThumbnail: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var image: UIImage?
    @State private var isVisible = false
    var width: CGFloat? = 44
    var height: CGFloat = 44
    var cornerRadius: CGFloat = 8

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: cornerRadius)
                .fill(MarbleTheme.wash)
            if let image {
                Image(uiImage: image)
                    .resizable()
                    .scaledToFill()
                    .transition(reduceMotion ? .identity : .opacity)
            } else {
                Image(systemName: "display")
                    .font(.caption)
                    .foregroundStyle(MarbleTheme.muted)
            }
        }
        .frame(width: width, height: height)
        .frame(maxWidth: width == nil ? .infinity : nil)
        .clipShape(RoundedRectangle(cornerRadius: cornerRadius))
        .accessibilityLabel("Live computer screen")
        .onAppear { isVisible = true }
        .onDisappear { isVisible = false }
        .task {
            while !Task.isCancelled {
                if MarbleNeedsYouPresentation.shouldRefreshThumbnail(
                    isVisible: isVisible,
                    appIsActive: scenePhase == .active
                ), let frame = try? await store.fetchDesktopFrame(), let next = UIImage(data: frame.jpeg) {
                    withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.2)) {
                        image = next
                    }
                }
                try? await Task.sleep(for: .seconds(1))
            }
        }
    }
}

private struct MarbleDesktopDarkPresentation: ViewModifier {
    var enabled: Bool

    func body(content: Content) -> some View {
        if enabled {
            content.preferredColorScheme(.dark)
        } else {
            content
        }
    }
}

private enum MarbleDesktopInputMode: Equatable {
    case mouse
    case touch

    var title: String { self == .mouse ? "Mouse" : "Touch" }
    var systemImage: String { self == .mouse ? "computermouse" : "hand.point.up" }
}

struct MarbleDesktopLiveView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let conversationId: String?
    var threadId: String? = nil
    var signInNote = false
    var embedded = false
    var externallyActive = true

    @ObservedObject private var webRTC = MarbleWebRTCDesktopClient.shared
    @ObservedObject private var pipController = MarbleDesktopPiPController.shared
    @State private var webRTCConsumerID = UUID()
    @State private var status: MarbleDesktopStatus?
    @State private var statusEventRevision = 0
    @State private var frame: UIImage?
    @State private var errorMessage: String?
    @State private var watchTask: Task<Void, Never>?
    @State private var streamTask: Task<Void, Never>?
    @State private var pollingTask: Task<Void, Never>?
    @State private var streamWatchdogTask: Task<Void, Never>?
    @State private var lastStreamFrameAt: Date?
    @State private var zoom: CGFloat = 1
    @State private var settledZoom: CGFloat = 1
    @State private var pan = CGSize.zero
    @State private var keyboardActive = false
    @State private var inputFocusWasEditable = false
    @State private var pinchActive = false
    @State private var inputMode: MarbleDesktopInputMode
    @State private var cursorPosition = CGPoint(x: 0.5, y: 0.5)
    @State private var controlsSheetPresented = false
    @State private var orientationOverrideActive = false

    init(
        conversationId: String?,
        threadId: String? = nil,
        signInNote: Bool = false,
        embedded: Bool = false,
        externallyActive: Bool = true
    ) {
        self.conversationId = conversationId
        self.threadId = threadId
        self.signInNote = signInNote
        self.embedded = embedded
        self.externallyActive = externallyActive
        _inputMode = State(initialValue: embedded ? .touch : .mouse)
    }

    private var wantsWebRTC: Bool {
        status?.webrtc?.supported == true && !webRTC.shouldUseMJPEG
    }

    private var hasRealtimeControlState: Bool {
        wantsWebRTC && webRTC.inputUsable && webRTC.hasControlState
    }

    private var canSendInput: Bool {
        if hasRealtimeControlState {
            return webRTC.realtimeState.control.holder == "user"
        }
        return status?.holder?.kind == "user"
    }

    private var usingWebRTCVideo: Bool {
        wantsWebRTC && webRTC.videoTrack != nil
    }

    private var viewingActive: Bool {
        scenePhase == .active && externallyActive
    }

    var body: some View {
        GeometryReader { rootGeometry in
            let landscapeLayout = !embedded && rootGeometry.size.width > rootGeometry.size.height
            ZStack {
                if embedded {
                    Color.black
                } else {
                    Color.black.ignoresSafeArea()
                }
                if status?.available == false {
                    unavailable
                } else {
                    desktopPicture
                }
                MarbleDesktopKeyboardCapture(
                    active: keyboardActive,
                    secure: webRTC.realtimeState.inputFocus.secure,
                    onInput: { input in
                        sendLowLatency(input)
                    },
                    onPaste: { text in
                        Task { await sendPaste(text) }
                    },
                    onDeactivate: {
                        keyboardActive = false
                    }
                )
                .frame(width: 2, height: 2)
                .opacity(0.01)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
                if !embedded, canSendInput {
                    desktopControlOverlay(landscape: landscapeLayout)
                }
                VStack(spacing: 0) {
                    if !landscapeLayout {
                        controlBar
                    }
                    Spacer(minLength: 0)
                    if embedded {
                        if canSendInput {
                            embeddedKeyboardBar
                        }
                    } else {
                        bottomToolbar(landscape: landscapeLayout)
                    }
                }
                .padding(.horizontal, landscapeLayout ? 8 : 12)
                .padding(.top, landscapeLayout ? 0 : 8)
                .padding(.bottom, landscapeLayout ? 8 : 10)
            }
            .modifier(MarbleDesktopDarkPresentation(enabled: !embedded))
            .statusBarHidden(!embedded)
            .sheet(isPresented: $controlsSheetPresented) {
                controlsSheet(landscape: landscapeLayout)
            }
            .onAppear {
                status = store.desktopControl(for: conversationId)
                startWatching()
            }
            .onChange(of: store.desktopControl(for: conversationId)) { _, nextStatus in
                statusEventRevision += 1
                status = nextStatus
            }
            .onChange(of: webRTC.shouldUseMJPEG) { _, fallback in
                if fallback {
                    startMJPEGPicture()
                }
            }
            .onChange(of: webRTC.realtimeState.inputFocus) { _, focus in
                guard wantsWebRTC else { return }
                if focus.editable, !inputFocusWasEditable, canSendInput {
                    keyboardActive = true
                } else if !focus.editable, inputFocusWasEditable {
                    keyboardActive = false
                }
                inputFocusWasEditable = focus.editable
            }
            .onChange(of: webRTC.realtimeState.control) { _, control in
                guard wantsWebRTC else { return }
                if control.holder == "user", webRTC.realtimeState.inputFocus.editable {
                    keyboardActive = true
                } else if control.holder != "user" {
                    keyboardActive = false
                }
            }
            .onDisappear {
                if pipController.isPictureInPictureActive {
                    pipController.stopPictureInPicture()
                }
                stopWatching()
                restoreOrientationOverride()
            }
            .onChange(of: scenePhase) { _, phase in
                if phase == .active, externallyActive {
                    startWatching()
                } else {
                    pauseWatching(keepWebRTCConsumer: shouldKeepWebRTCAliveInBackground)
                }
            }
            .onChange(of: externallyActive) { _, active in
                if active, scenePhase == .active {
                    startWatching()
                } else {
                    pauseWatching(keepWebRTCConsumer: false)
                }
            }
        }
    }

    private var shouldKeepWebRTCAliveInBackground: Bool {
        pipController.isPictureInPictureActive || pipController.startsAutomatically
    }

    private var unavailable: some View {
        VStack(spacing: 10) {
            Image(systemName: "display")
                .font(.system(size: 34, weight: .regular))
                .foregroundStyle(.secondary)
            Text(status?.reason == "No desktop on this host" ? "No desktop on this host" : status?.reason ?? "No desktop on this host")
                .font(.headline)
            if let errorMessage, status?.reason != "No desktop on this host" {
                Text(errorMessage)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
        }
        .foregroundStyle(.white)
        .padding(28)
        .accessibilityElement(children: .combine)
    }

    private var controlBar: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(controlTitle)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.white)
                if signInNote {
                    Text("Sign in, then tap Give back")
                        .font(.caption)
                        .foregroundStyle(.white.opacity(0.82))
                } else if wantsWebRTC, webRTC.phase == .reconnecting {
                    Text("Reconnecting realtime video…")
                        .font(.caption)
                        .foregroundStyle(.white.opacity(0.82))
                } else if wantsWebRTC, let inputError = webRTC.inputErrorMessage {
                    Text(inputError)
                        .font(.caption)
                        .foregroundStyle(.white.opacity(0.82))
                        .lineLimit(1)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if status?.available == true {
                Button(canSendInput ? "Give back" : "Take control") {
                    Task { await changeControl() }
                }
                .font(.caption.weight(.semibold))
                .buttonStyle(.borderedProminent)
                .tint(MarbleTheme.tint)
                .disabled(status == nil)
                .accessibilityIdentifier(canSendInput ? "desktop.control.giveBack" : "desktop.control.take")
            }
            if !embedded {
                Button("Done") {
                    finishDesktop()
                }
                .font(.caption.weight(.semibold))
                .buttonStyle(.bordered)
                .tint(.white)
                .accessibilityIdentifier("desktop.view.done")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
        .accessibilityElement(children: .contain)
        .accessibilityLabel(controlTitle)
    }

    private var controlTitle: String {
        if let status, !status.available { return status.reason ?? "No desktop on this host" }
        if canSendInput { return "You’re in control" }
        if hasRealtimeControlState {
            let control = webRTC.realtimeState.control
            if control.holder == "agent" {
                if let marble = control.marble,
                   let name = store.prism.marbles.first(where: { $0.id == marble })?.name,
                   !name.isEmpty {
                    return "\(name) is in control"
                }
                if let marble = control.marble, marble != "lead", !marble.isEmpty {
                    return "\(marble.capitalized) is in control"
                }
                return "Lead is in control"
            }
            if control.holder == "none" { return "No one is in control" }
        }
        if let name = status?.visibleHolder?.name, !name.isEmpty { return "\(name) is in control" }
        return "Lead is in control"
    }

    private var embeddedKeyboardBar: some View {
        HStack {
            Spacer()
            Button {
                keyboardActive.toggle()
            } label: {
                Label(keyboardActive ? "Hide keyboard" : "Keyboard", systemImage: "keyboard")
                    .font(.subheadline.weight(.semibold))
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(.ultraThinMaterial, in: Capsule())
            }
            .accessibilityLabel(keyboardActive ? "Hide desktop keyboard" : "Open desktop keyboard")
        }
    }

    private func bottomToolbar(landscape: Bool) -> some View {
        HStack(spacing: landscape ? 8 : 7) {
            if landscape {
                controlsButton(iconOnly: true)
                keyboardToolbarButton(iconOnly: true)
                inputModeButton(iconOnly: true)
                doneToolbarButton
            } else {
                inputModeButton(iconOnly: false)
                keyboardToolbarButton(iconOnly: false)
                controlsButton(iconOnly: false)
            }
        }
        .padding(.horizontal, landscape ? 10 : 8)
        .padding(.vertical, landscape ? 7 : 6)
        .background(.ultraThinMaterial, in: Capsule())
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .contain)
    }

    private func inputModeButton(iconOnly: Bool) -> some View {
        toolbarButton(
            title: inputMode.title,
            systemImage: inputMode.systemImage,
            iconOnly: iconOnly,
            disabled: !canSendInput,
            accessibilityLabel: inputMode == .mouse ? "Switch to touch input" : "Switch to mouse trackpad input"
        ) {
            toggleInputMode()
        }
    }

    private func keyboardToolbarButton(iconOnly: Bool) -> some View {
        toolbarButton(
            title: keyboardActive ? "Hide" : "Keyboard",
            systemImage: keyboardActive ? "keyboard.chevron.compact.down" : "keyboard",
            iconOnly: iconOnly,
            disabled: !canSendInput,
            accessibilityLabel: keyboardActive ? "Hide desktop keyboard" : "Show desktop keyboard"
        ) {
            keyboardActive.toggle()
        }
    }

    private func controlsButton(iconOnly: Bool) -> some View {
        toolbarButton(
            title: "Controls",
            systemImage: "slider.horizontal.3",
            iconOnly: iconOnly,
            disabled: false,
            accessibilityLabel: "Open desktop controls"
        ) {
            controlsSheetPresented = true
        }
    }

    private var doneToolbarButton: some View {
        toolbarButton(
            title: "Done",
            systemImage: "xmark",
            iconOnly: true,
            disabled: false,
            accessibilityLabel: "Close desktop"
        ) {
            finishDesktop()
        }
    }

    private func toolbarButton(
        title: String,
        systemImage: String,
        iconOnly: Bool,
        disabled: Bool,
        accessibilityLabel: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Group {
                if iconOnly {
                    Image(systemName: systemImage)
                        .font(.system(size: 15, weight: .semibold))
                        .frame(width: 38, height: 38)
                        .background(Color.white.opacity(0.10), in: Circle())
                        .contentShape(Circle())
                } else {
                    Label(title, systemImage: systemImage)
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 11)
                        .frame(minHeight: 38)
                        .background(Color.white.opacity(0.10), in: Capsule())
                        .contentShape(Capsule())
                }
            }
            .foregroundStyle(.white)
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.42 : 1)
        .accessibilityLabel(accessibilityLabel)
    }

    private func controlsSheet(landscape: Bool) -> some View {
        NavigationStack {
            List {
                Section {
                    Button {
                        requestOrientation(landscape: !landscape)
                    } label: {
                        Label(
                            landscape ? "Switch to portrait" : "Switch to landscape",
                            systemImage: landscape ? "rectangle.portrait" : "rectangle.landscape"
                        )
                    }
                    Toggle("Start PiP automatically", isOn: $pipController.startsAutomatically)
                    if pipController.isPictureInPictureSupported || usingWebRTCVideo {
                        Button {
                            if pipController.isPictureInPictureActive {
                                pipController.stopPictureInPicture()
                            } else {
                                pipController.startPictureInPicture()
                            }
                        } label: {
                            Label(
                                pipController.isPictureInPictureActive ? "Stop Picture in Picture" : "Start Picture in Picture",
                                systemImage: "pip"
                            )
                        }
                        .disabled(!usingWebRTCVideo && !pipController.isPictureInPictureActive)
                    }
                } header: {
                    Text("Display")
                } footer: {
                    Text("Landscape uses the full screen with compact controls. PiP keeps the realtime desktop session alive while you multitask.")
                }
                Section("Computer control") {
                    Button {
                        controlsSheetPresented = false
                        Task { await changeControl() }
                    } label: {
                        Label(
                            canSendInput ? "Give back control" : "Take control",
                            systemImage: canSendInput ? "hand.raised" : "hand.point.up"
                        )
                    }
                    .disabled(status?.available != true)
                }
            }
            .navigationTitle("Controls")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Done") { controlsSheetPresented = false }
                }
            }
        }
        .presentationDetents([.medium])
        .presentationDragIndicator(.visible)
        .preferredColorScheme(.dark)
    }

    private func desktopControlOverlay(landscape: Bool) -> some View {
        ZStack {
            MarbleDesktopScrollPill(horizontal: landscape) { amount in
                sendMouseScroll(amount)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: landscape ? .bottomLeading : .trailing)
            .padding(.trailing, landscape ? 0 : 8)
            .padding(.leading, landscape ? 12 : 0)
            .padding(.bottom, landscape ? 76 : 0)
            if inputMode == .mouse {
                if landscape {
                    VStack(spacing: 12) {
                        pointerButton(title: "L", button: .left, accessibilityLabel: "Left click")
                        pointerButton(title: "R", button: .right, accessibilityLabel: "Right click")
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
                    .padding(.leading, 10)
                } else {
                    HStack(spacing: 18) {
                        pointerButton(title: "L", button: .left, accessibilityLabel: "Left click")
                        pointerButton(title: "R", button: .right, accessibilityLabel: "Right click")
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                    .padding(.bottom, 86)
                }
            }
        }
        .accessibilityElement(children: .contain)
    }

    private func pointerButton(title: String, button: MarbleDesktopButton, accessibilityLabel: String) -> some View {
        MarbleDesktopPointerButton(title: title, accessibilityLabel: accessibilityLabel) { pressed in
            sendMouseButton(button, pressed: pressed)
        }
    }

    private var desktopPicture: some View {
        GeometryReader { geometry in
            let imageSize = usingWebRTCVideo
                ? webRTC.videoSize
                : frame.map { CGSize(width: $0.size.width, height: $0.size.height) } ?? CGSize(width: 1280, height: 800)
            let viewport = MarbleDesktopViewport(
                container: geometry.size,
                image: imageSize,
                zoom: zoom,
                pan: pan
            )
            ZStack {
                if usingWebRTCVideo {
                    MarbleWebRTCVideoView(
                        track: webRTC.videoTrack,
                        active: externallyActive,
                        presentationPriority: embedded ? 0 : 100
                    )
                    .frame(width: geometry.size.width, height: geometry.size.height)
                    .scaleEffect(zoom)
                    .offset(pan)
                } else if let frame {
                    Image(uiImage: frame)
                        .resizable()
                        .aspectRatio(contentMode: .fit)
                        .frame(width: geometry.size.width, height: geometry.size.height)
                        .scaleEffect(zoom)
                        .offset(pan)
                } else {
                    ProgressView()
                        .tint(.white)
                        .accessibilityLabel(wantsWebRTC ? "Connecting realtime computer video" : "Connecting to the computer")
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .contentShape(Rectangle())
            .overlay {
                MarbleDesktopInputCapture(
                    pan: { phase, touches, location, delta in
                        handleDesktopPan(phase: phase, touches: touches, location: location, delta: delta, viewport: viewport)
                    },
                    tap: { location in
                        handleDesktopTap(location, viewport: viewport)
                    },
                    longPress: { location in
                        handleDesktopLongPress(location, viewport: viewport)
                    }
                )
                .allowsHitTesting(true)
            }
            .simultaneousGesture(
                MagnificationGesture()
                    .onChanged { value in
                        if abs(value - 1) > 0.01 { pinchActive = true }
                        zoom = min(max(settledZoom * value, 1), 4)
                        pan = viewport.clampedPan(pan)
                    }
                    .onEnded { _ in
                        settledZoom = zoom
                        pinchActive = false
                    }
            )
        }
        .accessibilityLabel("Live computer screen")
    }

    private func handleDesktopPan(
        phase: MarbleDesktopGesturePhase,
        touches: Int,
        location: CGPoint,
        delta: CGSize,
        viewport: MarbleDesktopViewport
    ) {
        if pinchActive { return }
        if touches == 2, zoom > 1.02, phase == .changed {
            pan = viewport.clampedPan(CGSize(
                width: pan.width + delta.width,
                height: pan.height + delta.height
            ))
            return
        }
        if inputMode == .touch, touches == 1, zoom > 1.02, phase == .changed {
            pan = viewport.clampedPan(CGSize(
                width: pan.width + delta.width,
                height: pan.height + delta.height
            ))
            return
        }
        guard canSendInput else { return }
        switch inputMode {
        case .mouse:
            guard touches == 1, phase == .changed else { return }
            moveMouseCursor(by: delta, viewport: viewport)
        case .touch:
            guard phase == .changed,
                  let point = viewport.desktopPoint(at: location, clamped: true) else { return }
            cursorPosition = point
            let scrollScale: CGFloat = touches == 2 ? 2.2 : 1.7
            sendLowLatency(.scroll(
                x: point.x,
                y: point.y,
                deltaX: Double(delta.width * scrollScale),
                deltaY: Double(delta.height * scrollScale)
            ))
        }
    }

    private func handleDesktopTap(_ location: CGPoint, viewport: MarbleDesktopViewport) {
        guard canSendInput else { return }
        if inputMode == .mouse {
            sendLowLatency(.click(x: cursorPosition.x, y: cursorPosition.y, button: .left))
            return
        }
        guard let point = viewport.desktopPoint(at: location, clamped: true) else { return }
        cursorPosition = point
        sendLowLatency(.click(x: point.x, y: point.y, button: .left))
    }

    private func handleDesktopLongPress(_ location: CGPoint, viewport: MarbleDesktopViewport) {
        guard canSendInput else { return }
        if inputMode == .mouse {
            sendLowLatency(.click(x: cursorPosition.x, y: cursorPosition.y, button: .right))
            return
        }
        guard let point = viewport.desktopPoint(at: location, clamped: true) else { return }
        cursorPosition = point
        sendLowLatency(.click(x: point.x, y: point.y, button: .right))
    }

    private func moveMouseCursor(by delta: CGSize, viewport: MarbleDesktopViewport) {
        let rect = viewport.pictureRect
        guard rect.width > 0, rect.height > 0 else { return }
        let distance = (delta.width * delta.width + delta.height * delta.height).squareRoot()
        let acceleration = 1 + min(distance / 44, 0.85)
        let sensitivity: CGFloat = 1.18
        let scale = max(zoom, 1)
        let next = CGPoint(
            x: min(max(cursorPosition.x + delta.width / (rect.width * scale) * sensitivity * acceleration, 0), 1),
            y: min(max(cursorPosition.y + delta.height / (rect.height * scale) * sensitivity * acceleration, 0), 1)
        )
        guard next != cursorPosition else { return }
        cursorPosition = next
        sendLowLatency(.move(x: next.x, y: next.y))
    }

    private func sendMouseButton(_ button: MarbleDesktopButton, pressed: Bool) {
        guard canSendInput else { return }
        sendLowLatency(.button(
            x: cursorPosition.x,
            y: cursorPosition.y,
            button: button,
            pressed: pressed
        ))
    }

    private func sendMouseScroll(_ amount: Double) {
        guard canSendInput else { return }
        sendLowLatency(.scroll(
            x: cursorPosition.x,
            y: cursorPosition.y,
            deltaX: 0,
            deltaY: amount
        ))
    }

    private func sendLowLatency(_ input: MarbleDesktopInput) {
        guard canSendInput else { return }
        if wantsWebRTC, webRTC.inputUsable {
            webRTC.send(input: input)
        } else {
            Task { await send(input) }
        }
    }

    private func toggleInputMode() {
        inputMode = inputMode == .mouse ? .touch : .mouse
        guard inputMode == .mouse, canSendInput else { return }
        sendLowLatency(.move(x: cursorPosition.x, y: cursorPosition.y))
    }

    private func finishDesktop() {
        controlsSheetPresented = false
        if pipController.isPictureInPictureActive {
            pipController.stopPictureInPicture()
        }
        stopWatching()
        restoreOrientationOverride()
        dismiss()
    }

    private var activeWindowScene: UIWindowScene? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        return scenes.first(where: { $0.activationState == .foregroundActive }) ?? scenes.first
    }

    private func requestOrientation(landscape: Bool) {
        guard let scene = activeWindowScene else { return }
        orientationOverrideActive = true
        scene.requestGeometryUpdate(.iOS(interfaceOrientations: landscape ? .landscape : .portrait)) { _ in }
    }

    private func restoreOrientationOverride() {
        guard orientationOverrideActive, let scene = activeWindowScene else { return }
        orientationOverrideActive = false
        scene.requestGeometryUpdate(.iOS(interfaceOrientations: .all)) { _ in }
    }

    private func startWatching() {
        guard viewingActive, watchTask == nil else { return }
        watchTask = Task {
            await refreshStatus()
            if status?.available == true { startPicture() }
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(3))
                guard !Task.isCancelled else { break }
                await refreshStatus()
                if status?.available == true, streamTask == nil, pollingTask == nil { startPicture() }
            }
        }
    }

    private func pauseWatching(keepWebRTCConsumer: Bool) {
        watchTask?.cancel()
        watchTask = nil
        streamWatchdogTask?.cancel()
        streamWatchdogTask = nil
        streamTask?.cancel()
        streamTask = nil
        pollingTask?.cancel()
        pollingTask = nil
        lastStreamFrameAt = nil
        keyboardActive = false
        inputFocusWasEditable = false
        if !keepWebRTCConsumer {
            webRTC.release(consumer: webRTCConsumerID)
        }
    }

    private func stopWatching() {
        pauseWatching(keepWebRTCConsumer: false)
    }

    private func startPicture() {
        guard streamTask == nil, pollingTask == nil, viewingActive else { return }
        if wantsWebRTC {
            startWebRTC()
        } else {
            startMJPEGPicture()
        }
    }

    private func startWebRTC() {
        guard let api = store.api, let capability = status?.webrtc, capability.supported else {
            startMJPEGPicture()
            return
        }
        errorMessage = nil
        webRTC.acquire(api: api, capability: capability, consumer: webRTCConsumerID)
    }

    private func startMJPEGPicture() {
        guard streamTask == nil, pollingTask == nil, viewingActive else { return }
        errorMessage = nil
        streamTask = Task {
            if let initial = try? await store.fetchDesktopFrame() {
                await show(initial)
            }
            guard !Task.isCancelled else { return }
            let startedAt = Date.now
            lastStreamFrameAt = nil
            startStreamWatchdog(startedAt: startedAt)
            do {
                let stream = try await store.desktopStream()
                for try await next in stream {
                    guard !Task.isCancelled else { return }
                    lastStreamFrameAt = Date.now
                    await show(next)
                }
                guard !Task.isCancelled else { return }
            } catch {
                guard !Task.isCancelled else { return }
            }
            startPolling()
        }
    }

    private func startStreamWatchdog(startedAt: Date) {
        streamWatchdogTask?.cancel()
        streamWatchdogTask = Task { @MainActor in
            while !Task.isCancelled {
                let lastFrameAt = lastStreamFrameAt ?? startedAt
                let limit: TimeInterval = lastStreamFrameAt == nil ? 2 : 3
                if Date.now.timeIntervalSince(lastFrameAt) >= limit {
                    startPolling()
                    return
                }
                try? await Task.sleep(for: .milliseconds(250))
            }
        }
    }

    private func startPolling() {
        guard pollingTask == nil, viewingActive else { return }
        streamWatchdogTask?.cancel()
        streamWatchdogTask = nil
        streamTask?.cancel()
        streamTask = nil
        lastStreamFrameAt = nil
        errorMessage = nil
        pollingTask = Task { await pollFrames() }
    }

    private func pollFrames() async {
        while !Task.isCancelled && viewingActive {
            do {
                if let next = try await store.fetchDesktopFrame() { await show(next) }
            } catch {
                if frame == nil { errorMessage = error.localizedDescription }
            }
            try? await Task.sleep(for: .seconds(1))
        }
    }

    private func show(_ next: MarbleDesktopFrame) async {
        guard let image = UIImage(data: next.jpeg) else { return }
        withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.12)) {
            frame = image
        }
        errorMessage = nil
    }

    private func refreshStatus() async {
        let revision = statusEventRevision
        do {
            let nextStatus = try await store.fetchDesktopStatus()
            guard revision == statusEventRevision else { return }
            status = nextStatus
            errorMessage = nil
        } catch {
            guard revision == statusEventRevision else { return }
            errorMessage = error.localizedDescription
        }
    }

    private func changeControl() async {
        let action: MarbleDesktopControlAction = canSendInput ? .giveBack : .take
        do {
            if wantsWebRTC, webRTC.inputUsable {
                webRTC.sendControl(action)
            } else {
                try await store.setDesktopControl(action, conversationId: conversationId, threadId: threadId)
            }
            await refreshStatus()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func send(_ input: MarbleDesktopInput) async {
        guard canSendInput else { return }
        if wantsWebRTC, webRTC.inputUsable {
            webRTC.send(input: input)
            return
        }
        do {
            try await store.sendDesktopInput(input)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func sendPaste(_ text: String) async {
        guard canSendInput, !text.isEmpty else { return }
        if wantsWebRTC, webRTC.inputUsable {
            webRTC.sendPaste(text)
            return
        }
        do {
            let normalized = text.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
            for chunk in MarbleDesktopTextChunks(normalized, maximumUTF8Bytes: 480) {
                try await store.sendDesktopInput(.text(chunk))
            }
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

private struct MarbleDesktopScrollPill: View {
    var horizontal: Bool
    var onScroll: (Double) -> Void

    @State private var deflection: CGFloat = 0
    private let timer = Timer.publish(every: 1.0 / 30.0, on: .main, in: .common).autoconnect()

    private var travel: CGFloat { horizontal ? 39 : 39 }
    private var pillSize: CGSize { horizontal ? CGSize(width: 128, height: 48) : CGSize(width: 48, height: 128) }

    var body: some View {
        ZStack {
            Capsule(style: .continuous)
                .fill(.ultraThinMaterial)
                .overlay {
                    Capsule(style: .continuous)
                        .stroke(Color.white.opacity(0.16), lineWidth: 1)
                }
            Image(systemName: horizontal ? "chevron.left" : "chevron.up")
                .font(.caption.weight(.bold))
                .foregroundStyle(.white.opacity(0.64))
                .offset(horizontal ? CGSize(width: -49, height: 0) : CGSize(width: 0, height: -49))
            Image(systemName: horizontal ? "chevron.right" : "chevron.down")
                .font(.caption.weight(.bold))
                .foregroundStyle(.white.opacity(0.64))
                .offset(horizontal ? CGSize(width: 49, height: 0) : CGSize(width: 0, height: 49))
            Circle()
                .fill(Color.white.opacity(0.27))
                .overlay {
                    Circle()
                        .stroke(Color.white.opacity(0.22), lineWidth: 1)
                }
                .frame(width: horizontal ? 34 : 34, height: 34)
                .offset(horizontal
                    ? CGSize(width: deflection * travel, height: 0)
                    : CGSize(width: 0, height: deflection * travel)
                )
                .shadow(color: .black.opacity(0.28), radius: 5, y: 2)
        }
        .frame(width: pillSize.width, height: pillSize.height)
        .contentShape(Capsule())
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { value in
                    let raw = horizontal ? value.translation.width / travel : value.translation.height / travel
                    deflection = min(max(raw, -1), 1)
                }
                .onEnded { _ in
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.68)) {
                        deflection = 0
                    }
                }
        )
        .onReceive(timer) { _ in
            guard abs(deflection) > 0.06 else { return }
            onScroll(Double(deflection) * 24)
        }
        .accessibilityLabel("Scroll")
        .accessibilityHint("Drag away from center to scroll continuously")
    }
}

private struct MarbleDesktopPointerButton: View {
    var title: String
    var accessibilityLabel: String
    var onPressedChange: (Bool) -> Void

    @State private var pressed = false

    var body: some View {
        Text(title)
            .font(.headline.weight(.bold))
            .foregroundStyle(.white)
            .frame(width: 54, height: 54)
            .background(.ultraThinMaterial, in: Circle())
            .overlay {
                Circle()
                    .stroke(pressed ? MarbleTheme.tint.opacity(0.9) : Color.white.opacity(0.18), lineWidth: 1.5)
            }
            .scaleEffect(pressed ? 0.9 : 1)
            .shadow(color: .black.opacity(0.28), radius: 6, y: 3)
            .contentShape(Circle())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { _ in
                        guard !pressed else { return }
                        pressed = true
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        onPressedChange(true)
                    }
                    .onEnded { _ in
                        guard pressed else { return }
                        pressed = false
                        onPressedChange(false)
                    }
            )
            .animation(.spring(response: 0.2, dampingFraction: 0.7), value: pressed)
            .accessibilityLabel(accessibilityLabel)
            .accessibilityHint("Touch and hold while moving the pointer to drag")
    }
}

private struct MarbleDesktopInputCapture: UIViewRepresentable {
    var pan: (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void
    var tap: (CGPoint) -> Void
    var longPress: (CGPoint) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(pan: pan, tap: tap, longPress: longPress)
    }

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.backgroundColor = .clear

        let panGesture = UIPanGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.handlePan(_:)))
        panGesture.minimumNumberOfTouches = 1
        panGesture.maximumNumberOfTouches = 2
        panGesture.delegate = context.coordinator
        panGesture.cancelsTouchesInView = false
        view.addGestureRecognizer(panGesture)

        let tapGesture = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.handleTap(_:)))
        tapGesture.numberOfTapsRequired = 1
        tapGesture.numberOfTouchesRequired = 1
        tapGesture.delegate = context.coordinator
        view.addGestureRecognizer(tapGesture)

        let longPressGesture = UILongPressGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.handleLongPress(_:)))
        longPressGesture.minimumPressDuration = 0.55
        longPressGesture.numberOfTouchesRequired = 1
        longPressGesture.allowableMovement = 12
        longPressGesture.delegate = context.coordinator
        view.addGestureRecognizer(longPressGesture)
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {
        context.coordinator.pan = pan
        context.coordinator.tap = tap
        context.coordinator.longPress = longPress
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var pan: (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void
        var tap: (CGPoint) -> Void
        var longPress: (CGPoint) -> Void
        private var lastTouchCount = 1
        private var longPressTriggered = false
        private var suppressTapUntil = Date.distantPast

        init(
            pan: @escaping (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void,
            tap: @escaping (CGPoint) -> Void,
            longPress: @escaping (CGPoint) -> Void
        ) {
            self.pan = pan
            self.tap = tap
            self.longPress = longPress
        }

        @objc func handlePan(_ gesture: UIPanGestureRecognizer) {
            let touches = gesture.numberOfTouches > 0 ? gesture.numberOfTouches : lastTouchCount
            if gesture.numberOfTouches > 0 { lastTouchCount = gesture.numberOfTouches }
            let phase: MarbleDesktopGesturePhase
            switch gesture.state {
            case .began: phase = .began
            case .changed: phase = .changed
            case .ended: phase = .ended
            default: phase = .cancelled
            }
            let location = gesture.location(in: gesture.view)
            let translation = gesture.translation(in: gesture.view)
            if gesture.state == .began {
                longPressTriggered = false
            }
            if longPressTriggered {
                if gesture.state == .ended || gesture.state == .cancelled {
                    longPressTriggered = false
                    lastTouchCount = 1
                }
                gesture.setTranslation(.zero, in: gesture.view)
                return
            }
            pan(phase, touches, location, CGSize(width: translation.x, height: translation.y))
            gesture.setTranslation(.zero, in: gesture.view)
            if gesture.state == .ended || gesture.state == .cancelled || gesture.state == .failed {
                lastTouchCount = 1
            }
        }

        @objc func handleTap(_ gesture: UITapGestureRecognizer) {
            guard gesture.state == .ended else { return }
            if longPressTriggered || Date() < suppressTapUntil {
                longPressTriggered = false
                suppressTapUntil = .distantPast
                return
            }
            tap(gesture.location(in: gesture.view))
        }

        @objc func handleLongPress(_ gesture: UILongPressGestureRecognizer) {
            switch gesture.state {
            case .began:
                longPressTriggered = true
                longPress(gesture.location(in: gesture.view))
            case .ended, .cancelled, .failed:
                guard longPressTriggered else { return }
                longPressTriggered = false
                suppressTapUntil = Date().addingTimeInterval(0.2)
            default:
                return
            }
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
        ) -> Bool {
            if gestureRecognizer is UITapGestureRecognizer, otherGestureRecognizer is UILongPressGestureRecognizer {
                return false
            }
            if gestureRecognizer is UILongPressGestureRecognizer, otherGestureRecognizer is UITapGestureRecognizer {
                return false
            }
            return true
        }
    }
}

private struct MarbleDesktopTextChunks: Sequence, IteratorProtocol {
    private let text: String
    private let maximumUTF8Bytes: Int
    private var index: String.Index

    init(_ text: String, maximumUTF8Bytes: Int) {
        self.text = text
        self.maximumUTF8Bytes = maximumUTF8Bytes
        self.index = text.startIndex
    }

    func makeIterator() -> MarbleDesktopTextChunks { self }

    mutating func next() -> String? {
        guard index < text.endIndex else { return nil }
        var end = index
        var bytes = 0
        while end < text.endIndex {
            let next = text.index(after: end)
            let width = text[end..<next].utf8.count
            if bytes + width > maximumUTF8Bytes, end > index { break }
            bytes += width
            end = next
            if bytes >= maximumUTF8Bytes { break }
        }
        let chunk = String(text[index..<end])
        index = end
        return chunk
    }
}
