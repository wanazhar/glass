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
    @State private var gestureMapper = MarbleDesktopGestureMapper()
    @State private var keyboardActive = false
    @State private var inputFocusWasEditable = false
    @State private var pinchActive = false

    private var wantsWebRTC: Bool {
        status?.webrtc?.supported == true && !webRTC.shouldUseMJPEG
    }

    private var hasRealtimeControlState: Bool {
        wantsWebRTC && webRTC.inputReady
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
                    Task { await send(input) }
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
            VStack(spacing: 0) {
                controlBar
                Spacer(minLength: 0)
                if canSendInput {
                    keyboardBar
                }
            }
            .padding(.horizontal, 12)
            .padding(.top, 8)
            .padding(.bottom, 10)
        }
        .modifier(MarbleDesktopDarkPresentation(enabled: !embedded))
        .statusBarHidden(!embedded)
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
        .onDisappear { stopWatching() }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active, externallyActive {
                startWatching()
            } else {
                stopWatching()
            }
        }
        .onChange(of: externallyActive) { _, active in
            if active, scenePhase == .active {
                startWatching()
            } else {
                stopWatching()
            }
        }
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
                    stopWatching()
                    dismiss()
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

    private var keyboardBar: some View {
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
                    MarbleWebRTCVideoView(track: webRTC.videoTrack)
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
                        if pinchActive { return }
                        if touches == 2, zoom > 1.02, phase == .changed {
                            pan = viewport.clampedPan(CGSize(
                                width: pan.width + delta.width,
                                height: pan.height + delta.height
                            ))
                            return
                        }
                        if canSendInput, let point = viewport.desktopPoint(at: location, clamped: true) {
                            let inputs = gestureMapper.inputs(
                                touchCount: touches,
                                phase: phase,
                                x: point.x,
                                y: point.y,
                                deltaX: delta.width,
                                deltaY: delta.height
                            )
                            for input in inputs { Task { await send(input) } }
                        } else if touches == 1, zoom > 1, phase == .changed {
                            pan = viewport.clampedPan(CGSize(
                                width: pan.width + delta.width,
                                height: pan.height + delta.height
                            ))
                        }
                    },
                    longPress: { location in
                        guard canSendInput, let point = viewport.desktopPoint(at: location) else { return }
                        Task { await send(.click(x: point.x, y: point.y, button: .right)) }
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

    private func stopWatching() {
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
        webRTC.release(consumer: webRTCConsumerID)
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
            if wantsWebRTC, webRTC.inputReady {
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
        if wantsWebRTC {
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
        if wantsWebRTC {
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

private struct MarbleDesktopInputCapture: UIViewRepresentable {
    var pan: (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void
    var longPress: (CGPoint) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(pan: pan, longPress: longPress)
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
        context.coordinator.longPress = longPress
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var pan: (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void
        var longPress: (CGPoint) -> Void
        private var lastTouchCount = 1
        private var longPressTriggered = false

        init(
            pan: @escaping (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void,
            longPress: @escaping (CGPoint) -> Void
        ) {
            self.pan = pan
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

        @objc func handleLongPress(_ gesture: UILongPressGestureRecognizer) {
            guard gesture.state == .began else { return }
            longPressTriggered = true
            longPress(gesture.location(in: gesture.view))
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
        ) -> Bool { true }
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
