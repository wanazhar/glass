import Foundation
import UIKit
import SwiftUI
import WebRTC

enum MarbleWebRTCTransportPhase: Equatable {
    case idle
    case connecting
    case connected
    case reconnecting
    case failed
}

/// Authenticated signaling plus unauthenticated WebRTC media/data transport for
/// the host desktop. The owner credential is used only for the HTTPS signaling
/// routes in MarbleClient, never inside SDP, DTLS, media, or data-channel data.
@MainActor
final class MarbleWebRTCDesktopClient: NSObject, ObservableObject {
    /// The host keeps one active WebRTC desktop viewer. Sharing the client lets
    /// a compact Activity view and a full-screen desktop view render the same
    /// peer connection instead of racing to replace one another.
    static let shared = MarbleWebRTCDesktopClient()

    @Published private(set) var phase: MarbleWebRTCTransportPhase = .idle
    @Published private(set) var videoTrack: RTCVideoTrack?
    @Published private(set) var videoSize = CGSize(width: 1280, height: 800)
    @Published private(set) var realtimeState = MarbleDesktopRealtimeState()
    @Published private(set) var inputReady = false
    @Published private(set) var hasControlState = false
    @Published private(set) var shouldUseMJPEG = false
    @Published private(set) var inputErrorMessage: String?

    var inputUsable: Bool {
        inputReady && phase == .connected
    }

    private struct PendingCandidate {
        var candidate: String
    }

    private struct RealtimeMessage: Decodable {
        var type: String
        var video: MarbleWebRTCVideoInfo?
        var control: MarbleDesktopControlState?
        var inputFocus: MarbleDesktopInputFocus?
        var error: String?
    }

    private var api: MarbleClient?
    private var capability: MarbleWebRTCCapability?
    private var factory: RTCPeerConnectionFactory?
    private var peerConnection: RTCPeerConnection?
    private var inputChannel: RTCDataChannel?
    private var motionChannel: RTCDataChannel?
    private var sessionId: String?
    private var connectTask: Task<Void, Never>?
    private var reconnectTask: Task<Void, Never>?
    private var watchdogTask: Task<Void, Never>?
    private var statsTask: Task<Void, Never>?
    private var heldPointerButtons: Set<MarbleDesktopButton> = []
    private var pendingCandidates: [PendingCandidate] = []
    private var shouldRun = false
    private var hasEverConnected = false
    private var failedInitialAttempts = 0
    private var reconnectAttempt = 0
    private var consumers: [UUID: MarbleWebRTCCapability] = [:]
    private var stopWhenEmptyTask: Task<Void, Never>?

    func acquire(api: MarbleClient, capability: MarbleWebRTCCapability, consumer: UUID) {
        stopWhenEmptyTask?.cancel()
        stopWhenEmptyTask = nil
        consumers[consumer] = capability
        if !shouldRun {
            start(api: api, capability: capability)
        } else {
            self.api = api
            self.capability = capability
        }
    }

    func release(consumer: UUID) {
        consumers.removeValue(forKey: consumer)
        guard consumers.isEmpty, stopWhenEmptyTask == nil else { return }
        stopWhenEmptyTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(750))
            guard let self, !Task.isCancelled, self.consumers.isEmpty else { return }
            self.stop()
        }
    }

    private func start(api: MarbleClient, capability: MarbleWebRTCCapability) {
        guard !shouldRun else { return }
        self.api = api
        self.capability = capability
        if capability.videoWidth > 0, capability.videoHeight > 0 {
            videoSize = CGSize(width: capability.videoWidth, height: capability.videoHeight)
        }
        shouldRun = true
        shouldUseMJPEG = false
        hasEverConnected = false
        failedInitialAttempts = 0
        reconnectAttempt = 0
        phase = .connecting
        connectTask = Task { @MainActor [weak self] in
            await self?.establishConnection()
        }
    }

    func stop() {
        shouldRun = false
        stopWhenEmptyTask?.cancel()
        stopWhenEmptyTask = nil
        connectTask?.cancel()
        connectTask = nil
        reconnectTask?.cancel()
        reconnectTask = nil
        closePeer(notifyHost: true)
        MarbleDesktopPiPController.shared.shutdown()
        phase = .idle
        realtimeState = MarbleDesktopRealtimeState()
    }

    func send(input: MarbleDesktopInput) {
        if case .button(_, _, let button, let pressed) = input {
            if pressed {
                heldPointerButtons.insert(button)
            } else {
                heldPointerButtons.remove(button)
            }
        }
        if case .move = input,
           heldPointerButtons.isEmpty,
           let motion = motionChannel,
           motion.readyState == .open {
            // A backed-up sideband means the network is already behind.
            // Hover positions are latest-wins, so dropping this one is the
            // correct degradation — the next gesture update carries a newer
            // position and nothing of value was lost.
            guard motion.bufferedAmount == 0 else { return }
            sendMessage(["type": "input", "input": input.body], over: motion)
            return
        }
        sendMessage(["type": "input", "input": input.body])
    }

    func sendPaste(_ text: String) {
        sendMessage(["type": "paste", "text": text])
    }

    func sendControl(_ action: MarbleDesktopControlAction) {
        sendMessage(["type": "control", "action": action.rawValue])
    }

    private func establishConnection() async {
        guard shouldRun, let api, let capability else { return }
        closePeer(notifyHost: true)
        pendingCandidates.removeAll()
        inputReady = false
        phase = hasEverConnected || reconnectAttempt > 0 ? .reconnecting : .connecting

        do {
            if factory == nil {
                // Receiver-side belt and braces for the zero-playout contract.
                // The host already stamps playout-delay min=max=0 onto every
                // video packet, which libwebrtc honors per-stream; this process
                // wide trial forces the same immediate-render behavior even if
                // extension negotiation is stripped by a middlebox. It must be
                // installed before the first factory is created, which this
                // lazy creation point guarantees.
                RTCInitFieldTrialDictionary([
                    "WebRTC-ForcePlayoutDelay": "max_ms:0,min_ms:0"
                ])
                factory = RTCPeerConnectionFactory()
            }
            guard let factory else { throw MarbleClientError.invalidURL }

            let configuration = RTCConfiguration()
            configuration.iceServers = []
            configuration.bundlePolicy = .maxBundle
            configuration.rtcpMuxPolicy = .require
            configuration.sdpSemantics = .unifiedPlan
            let constraints = RTCMediaConstraints(mandatoryConstraints: nil, optionalConstraints: nil)
            guard let connection = factory.peerConnection(with: configuration, constraints: constraints, delegate: self) else {
                throw MarbleClientError.invalidURL
            }
            peerConnection = connection

            let transceiverInit = RTCRtpTransceiverInit()
            transceiverInit.direction = .recvOnly
            // The default receiver factory offers H.264, and the host answer is
            // constrained to H.264 only.
            _ = connection.addTransceiver(of: .video, init: transceiverInit)

            let channelConfiguration = RTCDataChannelConfiguration()
            channelConfiguration.isOrdered = true
            channelConfiguration.maxRetransmits = -1
            channelConfiguration.maxPacketLifeTime = -1
            channelConfiguration.isNegotiated = false
            let channelName = capability.inputChannel.isEmpty ? "input" : capability.inputChannel
            guard let channel = connection.dataChannel(forLabel: channelName, configuration: channelConfiguration) else {
                throw MarbleClientError.invalidURL
            }
            channel.delegate = self
            inputChannel = channel

            // The motion sideband is unordered and unreliable: hover pointer
            // positions are stale by definition, so retransmitting one only
            // ever delays newer input behind it. When the host does not
            // advertise the capability the channel is never created and every
            // input falls back to the reliable channel in send(input:).
            if let motionChannelName = capability.motionChannel, !motionChannelName.isEmpty {
                let motionConfiguration = RTCDataChannelConfiguration()
                motionConfiguration.isOrdered = false
                motionConfiguration.maxRetransmits = 0
                motionConfiguration.maxPacketLifeTime = -1
                motionConfiguration.isNegotiated = false
                if let motion = connection.dataChannel(forLabel: motionChannelName, configuration: motionConfiguration) {
                    motion.delegate = self
                    motionChannel = motion
                }
            }

            let offerConstraints = RTCMediaConstraints(
                mandatoryConstraints: [kRTCMediaConstraintsOfferToReceiveVideo: kRTCMediaConstraintsValueTrue],
                optionalConstraints: nil
            )
            let offer = try await makeOffer(on: connection, constraints: offerConstraints)
            try await setLocalDescription(offer, on: connection)
            let answer = try await api.sendWebRTCOffer(sdp: offer.sdp)
            guard shouldRun, connection === peerConnection else { return }
            if let video = answer.video {
                if video.width > 0, video.height > 0 {
                    videoSize = CGSize(width: video.width, height: video.height)
                }
                realtimeState.video = video
            }
            sessionId = answer.sessionId
            let remote = RTCSessionDescription(type: .answer, sdp: answer.sdp)
            try await setRemoteDescription(remote, on: connection)
            flushCandidates()
            watchConnection(for: connection)
        } catch {
            guard shouldRun else { return }
            failConnectionAttempt()
        }
    }

    private func makeOffer(on connection: RTCPeerConnection, constraints: RTCMediaConstraints) async throws -> RTCSessionDescription {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<RTCSessionDescription, Error>) in
            connection.offer(for: constraints) { sdp, error in
                if let error {
                    continuation.resume(throwing: error)
                } else if let sdp {
                    continuation.resume(returning: sdp)
                } else {
                    continuation.resume(throwing: MarbleClientError.invalidURL)
                }
            }
        }
    }

    private func setLocalDescription(_ description: RTCSessionDescription, on connection: RTCPeerConnection) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            connection.setLocalDescription(description) { error in
                if let error { continuation.resume(throwing: error) } else { continuation.resume(returning: ()) }
            }
        }
    }

    private func setRemoteDescription(_ description: RTCSessionDescription, on connection: RTCPeerConnection) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            connection.setRemoteDescription(description) { error in
                if let error { continuation.resume(throwing: error) } else { continuation.resume(returning: ()) }
            }
        }
    }

    private func watchConnection(for connection: RTCPeerConnection) {
        watchdogTask?.cancel()
        watchdogTask = Task { @MainActor [weak self, weak connection] in
            try? await Task.sleep(for: .seconds(10))
            guard let self, let connection, connection === self.peerConnection, self.shouldRun else { return }
            if self.phase == .connecting || self.phase == .reconnecting {
                self.failConnectionAttempt()
            }
        }
    }

    private func failConnectionAttempt() {
        guard shouldRun else { return }
        closePeer(notifyHost: true)
        if hasEverConnected {
            scheduleReconnect()
            return
        }
        failedInitialAttempts += 1
        if failedInitialAttempts >= 2 {
            shouldRun = false
            phase = .failed
            shouldUseMJPEG = true
        } else {
            scheduleReconnect()
        }
    }

    private func scheduleReconnect() {
        guard shouldRun, reconnectTask == nil else { return }
        phase = .reconnecting
        let attempt = reconnectAttempt
        reconnectAttempt += 1
        let delay = min(5.0, 0.75 * pow(1.6, Double(attempt)))
        reconnectTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(Int(delay * 1000)))
            guard let self, !Task.isCancelled, self.shouldRun else { return }
            self.reconnectTask = nil
            await self.establishConnection()
        }
    }

    private func closePeer(notifyHost: Bool) {
        watchdogTask?.cancel()
        watchdogTask = nil
        if notifyHost, let api, let sessionId {
            Task { try? await api.closeWebRTC(sessionId: sessionId) }
        }
        inputChannel?.delegate = nil
        inputChannel?.close()
        inputChannel = nil
        motionChannel?.delegate = nil
        motionChannel?.close()
        motionChannel = nil
        heldPointerButtons.removeAll()
        statsTask?.cancel()
        statsTask = nil
        peerConnection?.delegate = nil
        peerConnection?.close()
        peerConnection = nil
        videoTrack = nil
        MarbleDesktopPiPController.shared.attach(track: nil)
        inputReady = false
        hasControlState = false
        sessionId = nil
        pendingCandidates.removeAll()
    }

    private func handleGeneratedCandidate(_ candidate: RTCIceCandidate) {
        let sdp = candidate.sdp.hasPrefix("candidate:") ? candidate.sdp : "candidate:\(candidate.sdp)"
        let pending = PendingCandidate(candidate: sdp)
        guard sessionId != nil else {
            pendingCandidates.append(pending)
            return
        }
        sendCandidate(pending)
    }

    private func flushCandidates() {
        let candidates = pendingCandidates
        pendingCandidates.removeAll()
        for candidate in candidates { sendCandidate(candidate) }
    }

    private func sendCandidate(_ candidate: PendingCandidate) {
        guard let api, let sessionId else { return }
        Task {
            try? await api.sendWebRTCCandidate(
                sessionId: sessionId,
                candidate: candidate.candidate
            )
        }
    }

    private func handleIceConnectionState(_ state: RTCIceConnectionState, connection: RTCPeerConnection) {
        guard connection === peerConnection, shouldRun else { return }
        switch state {
        case .connected, .completed:
            hasEverConnected = true
            failedInitialAttempts = 0
            reconnectAttempt = 0
            reconnectTask?.cancel()
            reconnectTask = nil
            watchdogTask?.cancel()
            watchdogTask = nil
            phase = .connected
            startStatsPolling(for: connection)
        case .failed:
            failConnectionAttempt()
        case .disconnected:
            guard phase == .connected else { return }
            phase = .reconnecting
            scheduleReconnect()
        case .closed:
            if shouldRun { scheduleReconnect() }
        case .new, .checking, .count:
            break
        @unknown default:
            break
        }
    }

    /// Once-per-second transport telemetry. The jitter-buffer target depth is
    /// the number that proves the playout-delay work end to end: with zero
    /// playout delay negotiated it collapses toward zero because frames are
    /// rendered on decode instead of being smoothed. Dropped and skipped
    /// frames surface encoder or decoder starvation before users feel it.
    private func startStatsPolling(for connection: RTCPeerConnection) {
        statsTask?.cancel()
        statsTask = Task { @MainActor [weak self, weak connection] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled else { return }
                guard let self, let connection, connection === self.peerConnection, self.shouldRun else { return }
                let report = await Self.statistics(for: connection)
                guard !Task.isCancelled else { return }
                for statistics in report.statistics.values {
                    guard statistics.type == "inbound-rtp",
                          (statistics.values["kind"] as? String) == "video" else { continue }
                    let emitted = (statistics.values["jitterBufferEmittedCount"] as? Double) ?? 0
                    let delay = (statistics.values["jitterBufferDelay"] as? Double) ?? 0
                    let targetDelay = (statistics.values["jitterBufferTargetDelay"] as? Double) ?? 0
                    let decodeTime = (statistics.values["totalDecodeTime"] as? Double) ?? 0
                    let decoded = (statistics.values["framesDecoded"] as? Double) ?? 0
                    let meanJitterMs = emitted > 0 ? delay / emitted * 1000 : 0
                    let meanTargetMs = emitted > 0 ? targetDelay / emitted * 1000 : 0
                    let meanDecodeMs = decoded > 0 ? decodeTime / decoded * 1000 : 0
                    print(
                        "marble-webrtc stats: jitter mean \(String(format: "%.1f", meanJitterMs))ms "
                        + "target \(String(format: "%.1f", meanTargetMs))ms "
                        + "decode \(String(format: "%.1f", meanDecodeMs))ms "
                        + "decoded \(Int(decoded)) dropped \(Int((statistics.values["framesDropped"] as? Double) ?? 0)) "
                        + "fps \((statistics.values["framesPerSecond"] as? Double) ?? 0) "
                        + "pli \(Int((statistics.values["pliCount"] as? Double) ?? 0)) "
                        + "nack \(Int((statistics.values["nackCount"] as? Double) ?? 0))"
                    )
                }
            }
        }
    }

    private static func statistics(for connection: RTCPeerConnection) async -> RTCStatisticsReport {
        await withCheckedContinuation { continuation in
            connection.statistics { report in
                continuation.resume(returning: report)
            }
        }
    }

    private func handleVideoTrack(_ track: RTCVideoTrack) {
        videoTrack = track
        MarbleDesktopPiPController.shared.attach(track: track)
    }

    private func handleInputChannelState(_ channel: RTCDataChannel) {
        guard channel === inputChannel else { return }
        inputReady = channel.readyState == .open
        if channel.readyState == .closed, shouldRun, phase == .connected {
            scheduleReconnect()
        }
    }

    private func handleDataMessage(_ data: Data) {
        guard let message = try? decoder().decode(RealtimeMessage.self, from: data) else { return }
        if message.type == "inputError" {
            inputErrorMessage = message.error
            return
        }
        guard message.type == "state" else { return }
        hasControlState = true
        inputErrorMessage = nil
        if let video = message.video {
            realtimeState.video = video
            if video.width > 0, video.height > 0 {
                videoSize = CGSize(width: video.width, height: video.height)
            }
        }
        if let control = message.control { realtimeState.control = control }
        if let focus = message.inputFocus { realtimeState.inputFocus = focus }
    }

    private func decoder() -> JSONDecoder { JSONDecoder() }

    private func sendMessage(_ message: [String: Any], over channel: RTCDataChannel? = nil) {
        guard JSONSerialization.isValidJSONObject(message),
              let data = try? JSONSerialization.data(withJSONObject: message) else { return }
        let target = channel ?? inputChannel
        guard target?.readyState == .open else { return }
        target?.sendData(RTCDataBuffer(data: data, isBinary: false))
    }
}

extension MarbleWebRTCDesktopClient: RTCPeerConnectionDelegate {
    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didChange stateChanged: RTCSignalingState) {}

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didAdd stream: RTCMediaStream) {
        let track = stream.videoTracks.first
        Task { @MainActor [weak self] in
            if let track { self?.handleVideoTrack(track) }
        }
    }

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didRemove stream: RTCMediaStream) {}

    nonisolated func peerConnectionShouldNegotiate(_ peerConnection: RTCPeerConnection) {}

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didChange newState: RTCIceConnectionState) {
        Task { @MainActor [weak self] in
            self?.handleIceConnectionState(newState, connection: peerConnection)
        }
    }

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didChange newState: RTCIceGatheringState) {}

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didGenerate candidate: RTCIceCandidate) {
        Task { @MainActor [weak self] in
            self?.handleGeneratedCandidate(candidate)
        }
    }

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didRemove candidates: [RTCIceCandidate]) {}

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didOpen dataChannel: RTCDataChannel) {}

    nonisolated func peerConnection(_ peerConnection: RTCPeerConnection, didAdd rtpReceiver: RTCRtpReceiver, streams mediaStreams: [RTCMediaStream]) {
        let track = rtpReceiver.track as? RTCVideoTrack
        Task { @MainActor [weak self] in
            if let track { self?.handleVideoTrack(track) }
        }
    }
}

extension MarbleWebRTCDesktopClient: RTCDataChannelDelegate {
    nonisolated func dataChannelDidChangeState(_ dataChannel: RTCDataChannel) {
        Task { @MainActor [weak self] in
            self?.handleInputChannelState(dataChannel)
        }
    }

    nonisolated func dataChannel(_ dataChannel: RTCDataChannel, didReceiveMessageWith buffer: RTCDataBuffer) {
        let data = buffer.data
        Task { @MainActor [weak self] in
            // Host-to-client traffic only ever flows on the reliable input
            // channel; anything arriving on the lossy motion sideband is not
            // a realtime-state message and must not mutate one.
            guard let self, dataChannel === self.inputChannel else { return }
            self.handleDataMessage(data)
        }
    }
}

/// Host that reparents the persistent sample-buffer video surface. Reparenting
/// one UIView keeps the AVSampleBufferDisplayLayer eligible for PiP while
/// avoiding any teardown/recreate step in the WebRTC media path.
@MainActor
final class MarbleWebRTCVideoSurfaceHost: UIView {
    private struct Registration {
        weak var host: MarbleWebRTCVideoSurfaceHost?
    }

    private static var registrations: [Registration] = []
    private static var nextToken: UInt64 = 0

    private weak var hostedSurface: UIView?
    private let token: UInt64
    private var presentationActive = true
    private var presentationPriority = 0

    override init(frame: CGRect) {
        let token = Self.issueToken()
        self.token = token
        super.init(frame: frame)
        Self.register(self)
    }

    required init?(coder: NSCoder) {
        let token = Self.issueToken()
        self.token = token
        super.init(coder: coder)
        Self.register(self)
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        Self.present(surface: MarbleDesktopPiPController.shared.videoSurface)
    }

    func install(_ surface: UIView, active: Bool, priority: Int) {
        presentationActive = active
        presentationPriority = priority
        Self.present(surface: surface)
    }

    private func attach(_ surface: UIView) {
        if hostedSurface !== surface {
            hostedSurface?.removeFromSuperview()
            hostedSurface = surface
        }
        if surface.superview !== self {
            surface.removeFromSuperview()
            addSubview(surface)
        }
        surface.frame = bounds
        surface.autoresizingMask = [.flexibleWidth, .flexibleHeight]
    }

    private static func issueToken() -> UInt64 {
        nextToken += 1
        return nextToken
    }

    private static func register(_ host: MarbleWebRTCVideoSurfaceHost) {
        registrations = registrations.filter { $0.host != nil }
        registrations.append(Registration(host: host))
    }

    /// A host inside a covered view hierarchy still has a window, so window
    /// presence alone cannot tell a visible fullscreen surface from a card
    /// buried underneath it. Walking the presentation chain to the topmost
    /// view controller can: only hosts inside that hierarchy are actually
    /// exposed on screen. When nothing qualifies (transient dismissal states)
    /// every windowed host competes as before.
    private func isInTopmostPresentation() -> Bool {
        guard let window, let root = window.rootViewController else { return false }
        var top = root
        while let presented = top.presentedViewController {
            top = presented
        }
        var node: UIView? = self
        while let current = node {
            if current === top.view { return true }
            node = current.superview
        }
        return false
    }

    private static func present(surface: UIView) {
        registrations = registrations.filter { $0.host != nil }
        let windowed = registrations
            .filter { $0.host?.presentationActive == true && $0.host?.window != nil }
        let exposed = windowed.filter { $0.host?.isInTopmostPresentation() == true }
        let candidates = exposed.isEmpty ? windowed : exposed
        let winner = candidates
            .max { left, right in
                let leftPriority = left.host?.presentationPriority ?? 0
                let rightPriority = right.host?.presentationPriority ?? 0
                if leftPriority != rightPriority { return leftPriority < rightPriority }
                return (left.host?.token ?? 0) < (right.host?.token ?? 0)
            }?
            .host
        winner?.attach(surface)
    }
}

/// Hardware-composited H.264 video surface. The surrounding SwiftUI view
/// applies the same aspect-fit/zoom/pan geometry as the MJPEG fallback, so
/// pointer coordinates remain normalized against the desktop picture rather
/// than the device screen. The persistent surface is also the PiP source.
struct MarbleWebRTCVideoView: UIViewRepresentable {
    var track: RTCVideoTrack?
    var active = true
    var presentationPriority = 0

    func makeUIView(context: Context) -> MarbleWebRTCVideoSurfaceHost {
        let view = MarbleWebRTCVideoSurfaceHost(frame: .zero)
        view.backgroundColor = .black
        view.isOpaque = false
        view.install(
            MarbleDesktopPiPController.shared.videoSurface,
            active: active,
            priority: presentationPriority
        )
        return view
    }

    func updateUIView(_ uiView: MarbleWebRTCVideoSurfaceHost, context: Context) {
        uiView.install(
            MarbleDesktopPiPController.shared.videoSurface,
            active: active,
            priority: presentationPriority
        )
    }
}

private extension MarbleWebRTCCapability {
    var videoWidth: Int { width }
    var videoHeight: Int { height }
}
