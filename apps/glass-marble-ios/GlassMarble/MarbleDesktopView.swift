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

struct MarbleDesktopLiveView: View {
    @EnvironmentObject private var store: MarbleStore
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let conversationId: String?
    var threadId: String? = nil
    var signInNote = false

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
    @State private var showsKeyboard = false
    @State private var keyboardText = ""
    @State private var secureKeyboardInput = false
    @FocusState private var keyboardFocused: Bool

    private var canSendInput: Bool { status?.holder?.kind == "user" }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if status?.available == false {
                unavailable
            } else {
                desktopPicture
            }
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
        .preferredColorScheme(.dark)
        .statusBarHidden()
        .onAppear {
            status = store.desktopControl(for: conversationId)
            startWatching()
        }
        .onChange(of: store.desktopControl(for: conversationId)) { _, nextStatus in
            statusEventRevision += 1
            status = nextStatus
        }
        .onDisappear { stopWatching() }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active {
                startWatching()
            } else {
                stopWatching()
            }
        }
        .sheet(isPresented: $showsKeyboard) {
            keyboardSheet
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
            Button("Done") {
                stopWatching()
                dismiss()
            }
                .font(.caption.weight(.semibold))
                .buttonStyle(.bordered)
                .tint(.white)
                .accessibilityIdentifier("desktop.view.done")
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
        if let name = status?.visibleHolder?.name, !name.isEmpty { return "\(name) is in control" }
        return "Lead is in control"
    }

    private var keyboardBar: some View {
        HStack {
            Spacer()
            Button {
                showsKeyboard = true
            } label: {
                Label("Keyboard", systemImage: "keyboard")
                    .font(.subheadline.weight(.semibold))
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(.ultraThinMaterial, in: Capsule())
            }
            .accessibilityLabel("Open desktop keyboard")
        }
    }

    private var keyboardSheet: some View {
        NavigationStack {
            Form {
                Section("Type on the computer") {
                    Toggle("Hide typed text", isOn: $secureKeyboardInput)
                    Group {
                        if secureKeyboardInput {
                            SecureField("Text", text: $keyboardText)
                        } else {
                            TextField("Text", text: $keyboardText, axis: .vertical)
                                .lineLimit(1...4)
                        }
                    }
                    .focused($keyboardFocused)
                    .accessibilityLabel("Text to type on the computer")
                    Button("Send text") {
                        let text = keyboardText
                        keyboardText = ""
                        showsKeyboard = false
                        Task { await send(.text(text)) }
                    }
                    .disabled(keyboardText.isEmpty)
                }
                Section("Keys") {
                    HStack {
                        keyButton("Tab")
                        keyButton("Enter")
                        keyButton("Escape")
                        keyButton("BackSpace")
                    }
                }
            }
            .marbleFormBackground()
            .navigationTitle("Keyboard")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") {
                        keyboardText = ""
                        showsKeyboard = false
                    }
                }
            }
            .onAppear { keyboardFocused = true }
        }
        .marbleSheetSurface()
    }

    private var desktopPicture: some View {
        GeometryReader { geometry in
            let imageSize = frame.map { CGSize(width: $0.size.width, height: $0.size.height) }
                ?? CGSize(width: 1280, height: 800)
            let viewport = MarbleDesktopViewport(
                container: geometry.size,
                image: imageSize,
                zoom: zoom,
                pan: pan
            )
            ZStack {
                if let frame {
                    Image(uiImage: frame)
                        .resizable()
                        .aspectRatio(contentMode: .fit)
                        .frame(width: geometry.size.width, height: geometry.size.height)
                        .scaleEffect(zoom)
                        .offset(pan)
                } else {
                    ProgressView()
                        .tint(.white)
                        .accessibilityLabel("Connecting to the computer")
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .contentShape(Rectangle())
            .gesture(
                SpatialTapGesture().onEnded { value in
                    guard canSendInput, let point = viewport.desktopPoint(at: value.location) else { return }
                    Task {
                        await send(MarbleDesktopGestureMapper.tap(x: point.x, y: point.y))
                    }
                }
            )
            .overlay {
                MarbleDesktopPanCapture { phase, touches, location, delta in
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
                }
                .allowsHitTesting(true)
            }
            .simultaneousGesture(
                MagnificationGesture()
                    .onChanged { value in
                        zoom = min(max(settledZoom * value, 1), 4)
                        pan = viewport.clampedPan(pan)
                    }
                    .onEnded { _ in settledZoom = zoom }
            )
        }
        .accessibilityLabel("Live computer screen")
    }

    private func keyButton(_ key: String) -> some View {
        Button(key == "BackSpace" ? "Delete" : key) {
            Task { await send(.keyTap(key)) }
        }
        .buttonStyle(.bordered)
    }

    private func startWatching() {
        guard scenePhase == .active, watchTask == nil else { return }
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
    }

    private func startPicture() {
        guard streamTask == nil, pollingTask == nil, scenePhase == .active else { return }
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
        guard pollingTask == nil, scenePhase == .active else { return }
        streamWatchdogTask?.cancel()
        streamWatchdogTask = nil
        streamTask?.cancel()
        streamTask = nil
        lastStreamFrameAt = nil
        errorMessage = nil
        pollingTask = Task { await pollFrames() }
    }

    private func pollFrames() async {
        while !Task.isCancelled && scenePhase == .active {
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
        do {
            try await store.setDesktopControl(canSendInput ? .giveBack : .take, conversationId: conversationId, threadId: threadId)
            await refreshStatus()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func send(_ input: MarbleDesktopInput) async {
        guard canSendInput else { return }
        do {
            try await store.sendDesktopInput(input)
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

private struct MarbleDesktopPanCapture: UIViewRepresentable {
    var action: (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(action: action) }

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.backgroundColor = .clear
        let gesture = UIPanGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.handle(_:)))
        gesture.minimumNumberOfTouches = 1
        gesture.maximumNumberOfTouches = 2
        gesture.delegate = context.coordinator
        gesture.cancelsTouchesInView = false
        view.addGestureRecognizer(gesture)
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {
        context.coordinator.action = action
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var action: (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void
        private var lastTouchCount = 1

        init(action: @escaping (MarbleDesktopGesturePhase, Int, CGPoint, CGSize) -> Void) {
            self.action = action
        }

        @objc func handle(_ gesture: UIPanGestureRecognizer) {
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
            action(phase, touches, location, CGSize(width: translation.x, height: translation.y))
            gesture.setTranslation(.zero, in: gesture.view)
            if gesture.state == .ended || gesture.state == .cancelled || gesture.state == .failed {
                lastTouchCount = 1
            }
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
        ) -> Bool { true }
    }
}
