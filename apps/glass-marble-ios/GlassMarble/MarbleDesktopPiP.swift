import AVFoundation
import AVKit
import CoreMedia
import CoreVideo
import Foundation
import QuartzCore
import UIKit
import WebRTC

/// UIView backed by the sample-buffer layer AVKit is allowed to float in
/// Picture in Picture. The same layer also renders the inline desktop video,
/// so PiP never depends on a hidden or off-screen representation.
final class MarbleDesktopSampleBufferVideoView: UIView {
    override class var layerClass: AnyClass { AVSampleBufferDisplayLayer.self }

    var displayLayer: AVSampleBufferDisplayLayer {
        guard let displayLayer = layer as? AVSampleBufferDisplayLayer else {
            preconditionFailure("Marble desktop video view must use AVSampleBufferDisplayLayer")
        }
        return displayLayer
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        commonInit()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        backgroundColor = .black
        displayLayer.videoGravity = .resizeAspect
        displayLayer.flushAndRemoveImage()
    }
}

/// Converts decoded WebRTC frames into CMSampleBuffers. Hardware-decoded H.264
/// normally arrives as CVPixelBuffer-backed frames and is only wrapped; the
/// planar-copy fallback keeps software-decoded frames visible as well.
final class MarbleDesktopSampleBufferRenderer: NSObject, RTCVideoRenderer {
    private weak var displayLayer: AVSampleBufferDisplayLayer?
    /// AVSampleBufferVideoRenderer is explicitly safe to enqueue from any
    /// thread, unlike the layer's own enqueue path, and it owns readiness
    /// reporting for the same underlying display. The decoded-frame callback
    /// arrives on a WebRTC worker thread, so every media operation in this
    /// class goes through the renderer rather than the layer.
    private let videoRenderer: AVSampleBufferVideoRenderer
    private let processingQueue = DispatchQueue(label: "marble.desktop.pip.frames", qos: .userInitiated)
    private let pauseLock = NSLock()
    private let frameStateLock = NSLock()
    private var paused = false
    private var pictureInPictureActive = false
    private var latestFrame: RTCVideoFrame?
    private var processingFrame = false
    private var pixelBufferPool: CVPixelBufferPool?
    private var pixelBufferPoolWidth = 0
    private var pixelBufferPoolHeight = 0
    private var cachedFormatDescription: CMVideoFormatDescription?
    private var cachedFormatWidth = 0
    private var cachedFormatHeight = 0
    private var cachedFormatPixelFormat: OSType = 0

    init(displayLayer: AVSampleBufferDisplayLayer) {
        self.displayLayer = displayLayer
        videoRenderer = displayLayer.sampleBufferRenderer
        super.init()
    }

    func reset() {
        frameStateLock.lock()
        latestFrame = nil
        frameStateLock.unlock()
        videoRenderer.flush()
        Task { @MainActor [weak self] in
            self?.displayLayer?.flushAndRemoveImage()
        }
    }

    func setPaused(_ next: Bool) {
        pauseLock.lock()
        paused = next
        pauseLock.unlock()
    }

    func isPaused() -> Bool {
        pauseLock.lock()
        let value = paused
        pauseLock.unlock()
        return value
    }

    func setPictureInPictureActive(_ active: Bool) {
        pauseLock.lock()
        pictureInPictureActive = active
        pauseLock.unlock()
    }

    private func shouldRenderFrames() -> Bool {
        pauseLock.lock()
        let value = !paused || !pictureInPictureActive
        pauseLock.unlock()
        return value
    }

    func setSize(_ size: CGSize) {}

    func renderFrame(_ frame: RTCVideoFrame?) {
        guard let frame, shouldRenderFrames() else { return }
        frameStateLock.lock()
        latestFrame = frame
        let shouldStart = !processingFrame
        if shouldStart { processingFrame = true }
        frameStateLock.unlock()
        if shouldStart { processNextFrame() }
    }

    /// Convert at most one frame at a time and retain only the newest frame
    /// while conversion is busy. Dropping stale intermediates preserves low
    /// desktop latency if cropping or planar conversion cannot keep realtime.
    private func processNextFrame() {
        frameStateLock.lock()
        guard let frame = latestFrame else {
            processingFrame = false
            frameStateLock.unlock()
            return
        }
        latestFrame = nil
        frameStateLock.unlock()

        processingQueue.async { [weak self] in
            guard let self else { return }
            autoreleasepool {
                if self.shouldRenderFrames() {
                    if self.videoRenderer.status == .failed {
                        self.videoRenderer.flush()
                    }
                    if self.videoRenderer.isReadyForMoreMediaData, let sampleBuffer = self.sampleBuffer(for: frame) {
                        self.videoRenderer.enqueue(sampleBuffer)
                    }
                }
            }
            self.processNextFrame()
        }
    }

    private func sampleBuffer(for frame: RTCVideoFrame) -> CMSampleBuffer? {
        let pixelBuffer: CVPixelBuffer?
        if let buffer = frame.buffer as? RTCCVPixelBuffer, !buffer.requiresCropping() {
            pixelBuffer = buffer.pixelBuffer
        } else if let buffer = frame.buffer as? RTCI420Buffer {
            pixelBuffer = makePixelBuffer(fromI420: buffer)
        } else {
            pixelBuffer = makePixelBuffer(fromI420: frame.buffer.toI420())
        }
        guard let pixelBuffer else { return nil }

        let formatWidth = CVPixelBufferGetWidth(pixelBuffer)
        let formatHeight = CVPixelBufferGetHeight(pixelBuffer)
        let formatPixelFormat = CVPixelBufferGetPixelFormatType(pixelBuffer)
        if cachedFormatWidth != formatWidth || cachedFormatHeight != formatHeight
            || cachedFormatPixelFormat != formatPixelFormat || cachedFormatDescription == nil {
            var createdFormatDescription: CMVideoFormatDescription?
            guard CMVideoFormatDescriptionCreateForImageBuffer(
                allocator: kCFAllocatorDefault,
                imageBuffer: pixelBuffer,
                formatDescriptionOut: &createdFormatDescription
            ) == noErr, let createdFormatDescription else { return nil }
            cachedFormatDescription = createdFormatDescription
            cachedFormatWidth = formatWidth
            cachedFormatHeight = formatHeight
            cachedFormatPixelFormat = formatPixelFormat
        }
        guard let formatDescription = cachedFormatDescription else { return nil }

        // Without a control timebase the display layer interprets timestamps
        // against the host-time clock. Remote frame timestamps use a different
        // epoch, so live frames are presented at their local arrival time.
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(seconds: CACurrentMediaTime(), preferredTimescale: 90_000),
            decodeTimeStamp: .invalid
        )
        var sampleBuffer: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pixelBuffer,
            formatDescription: formatDescription,
            sampleTiming: &timing,
            sampleBufferOut: &sampleBuffer
        ) == noErr, let sampleBuffer else { return nil }
        markDisplayImmediately(sampleBuffer)
        return sampleBuffer
    }

    private func markDisplayImmediately(_ sampleBuffer: CMSampleBuffer) {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: true),
              CFArrayGetCount(attachments) > 0 else { return }
        let dictionary = unsafeBitCast(
            CFArrayGetValueAtIndex(attachments, 0),
            to: CFMutableDictionary.self
        )
        CFDictionarySetValue(
            dictionary,
            Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
            Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
        )
    }

    private func makePixelBuffer(fromI420 buffer: any RTCI420BufferProtocol) -> CVPixelBuffer? {
        let width = Int(buffer.width)
        let height = Int(buffer.height)
        guard width > 0, height > 0 else { return nil }
        preparePixelBufferPool(width: width, height: height)
        guard let pool = pixelBufferPool else { return nil }
        var output: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &output) == kCVReturnSuccess,
              let pixelBuffer = output else { return nil }

        let lockFlags = CVPixelBufferLockFlags(rawValue: 0)
        guard CVPixelBufferLockBaseAddress(pixelBuffer, lockFlags) == kCVReturnSuccess else { return nil }
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, lockFlags) }

        guard let yBase = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 0),
              let uvBase = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 1) else { return nil }
        let yDestinationStride = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 0)
        let uvDestinationStride = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 1)
        let ySourceStride = Int(buffer.strideY)
        let uSourceStride = Int(buffer.strideU)
        let vSourceStride = Int(buffer.strideV)
        let chromaWidth = (width + 1) / 2
        let chromaHeight = (height + 1) / 2
        guard ySourceStride >= width, uSourceStride >= chromaWidth, vSourceStride >= chromaWidth,
              yDestinationStride >= width, uvDestinationStride >= chromaWidth * 2 else { return nil }

        for row in 0..<height {
            memcpy(
                yBase.advanced(by: row * yDestinationStride),
                buffer.dataY.advanced(by: row * ySourceStride),
                width
            )
        }
        for row in 0..<chromaHeight {
            let destination = uvBase.advanced(by: row * uvDestinationStride).assumingMemoryBound(to: UInt8.self)
            let uRow = buffer.dataU.advanced(by: row * uSourceStride)
            let vRow = buffer.dataV.advanced(by: row * vSourceStride)
            for column in 0..<chromaWidth {
                destination[column * 2] = uRow[column]
                destination[column * 2 + 1] = vRow[column]
            }
        }
        return pixelBuffer
    }

    private func preparePixelBufferPool(width: Int, height: Int) {
        guard width != pixelBufferPoolWidth || height != pixelBufferPoolHeight || pixelBufferPool == nil else { return }
        pixelBufferPool = nil
        pixelBufferPoolWidth = width
        pixelBufferPoolHeight = height
        let poolAttributes: [String: Any] = [
            kCVPixelBufferPoolMinimumBufferCountKey as String: 4,
        ]
        let pixelBufferAttributes: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferWidthKey as String: width,
            kCVPixelBufferHeightKey as String: height,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:],
        ]
        var pool: CVPixelBufferPool?
        guard CVPixelBufferPoolCreate(
            kCFAllocatorDefault,
            poolAttributes as CFDictionary,
            pixelBufferAttributes as CFDictionary,
            &pool
        ) == kCVReturnSuccess else { return }
        pixelBufferPool = pool
    }
}

/// Unisolated playback delegate required by AVKit. Its only mutable state is
/// the renderer's lock-protected pause flag, so synchronous PiP queries never
/// need to hop across actors.
private final class MarbleDesktopPiPPlaybackDelegate: NSObject, AVPictureInPictureSampleBufferPlaybackDelegate {
    private let renderer: MarbleDesktopSampleBufferRenderer

    init(renderer: MarbleDesktopSampleBufferRenderer) {
        self.renderer = renderer
        super.init()
    }

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        setPlaying playing: Bool
    ) {
        renderer.setPaused(!playing)
        DispatchQueue.main.async {
            pictureInPictureController.invalidatePlaybackState()
        }
    }

    func pictureInPictureControllerTimeRangeForPlayback(
        _ pictureInPictureController: AVPictureInPictureController
    ) -> CMTimeRange {
        CMTimeRange(start: .zero, duration: .positiveInfinity)
    }

    func pictureInPictureControllerIsPlaybackPaused(
        _ pictureInPictureController: AVPictureInPictureController
    ) -> Bool {
        renderer.isPaused()
    }

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        didTransitionToRenderSize newRenderSize: CMVideoDimensions
    ) {}

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        skipByInterval skipInterval: CMTime,
        completion completionHandler: @escaping @Sendable () -> Void
    ) {
        completionHandler()
    }

    func pictureInPictureControllerShouldProhibitBackgroundAudioPlayback(
        _ pictureInPictureController: AVPictureInPictureController
    ) -> Bool {
        true
    }
}

/// Keeps AVKit delegate conformance outside the MainActor-isolated controller;
/// the callbacks themselves publish state back on the main actor.
private final class MarbleDesktopPiPControllerDelegate: NSObject, AVPictureInPictureControllerDelegate {
    var onStart: (@Sendable () -> Void)?
    var onStop: (@Sendable () -> Void)?

    func pictureInPictureControllerDidStartPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        onStart?()
    }

    func pictureInPictureControllerDidStopPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        onStop?()
    }

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        restoreUserInterfaceForPictureInPictureStopWithCompletionHandler completionHandler: @escaping @Sendable (Bool) -> Void
    ) {
        completionHandler(true)
    }
}

/// Owns the persistent video surface, renderer, and AVKit PiP controller. The
/// surface is reparented by the visible desktop view rather than recreated, so
/// entering or leaving PiP does not tear down the WebRTC peer connection.
@MainActor
final class MarbleDesktopPiPController: NSObject, ObservableObject {
    static let shared = MarbleDesktopPiPController()

    private static let automaticStartKey = "marble.desktop.pip.startAutomatically"

    @Published private(set) var isPictureInPictureActive = false
    @Published private(set) var isPictureInPictureSupported = false
    @Published var startsAutomatically: Bool {
        didSet {
            UserDefaults.standard.set(startsAutomatically, forKey: Self.automaticStartKey)
            updateAutomaticStart()
        }
    }

    let videoSurface: MarbleDesktopSampleBufferVideoView

    private let renderer: MarbleDesktopSampleBufferRenderer
    private let playbackDelegate: MarbleDesktopPiPPlaybackDelegate
    private let controllerDelegate: MarbleDesktopPiPControllerDelegate
    private var pipController: AVPictureInPictureController?
    private var attachedTrack: RTCVideoTrack?
    private var didConfigurePiP = false

    private override init() {
        let surface = MarbleDesktopSampleBufferVideoView(frame: .zero)
        videoSurface = surface
        renderer = MarbleDesktopSampleBufferRenderer(displayLayer: surface.displayLayer)
        playbackDelegate = MarbleDesktopPiPPlaybackDelegate(renderer: renderer)
        controllerDelegate = MarbleDesktopPiPControllerDelegate()
        startsAutomatically = UserDefaults.standard.bool(forKey: Self.automaticStartKey)
        super.init()
        controllerDelegate.onStart = { [weak self] in
            Task { @MainActor [weak self] in
                self?.renderer.setPictureInPictureActive(true)
                self?.isPictureInPictureActive = true
            }
        }
        controllerDelegate.onStop = { [weak self] in
            Task { @MainActor [weak self] in
                self?.renderer.setPictureInPictureActive(false)
                self?.renderer.setPaused(false)
                self?.isPictureInPictureActive = false
                self?.pipController?.invalidatePlaybackState()
            }
        }
        isPictureInPictureSupported = AVPictureInPictureController.isPictureInPictureSupported()
    }

    private func configurePiPIfNeeded() {
        guard !didConfigurePiP else { return }
        didConfigurePiP = true
        videoSurface.displayLayer.videoGravity = .resizeAspect
        isPictureInPictureSupported = AVPictureInPictureController.isPictureInPictureSupported()
        guard isPictureInPictureSupported else { return }
        let source = AVPictureInPictureController.ContentSource(
            sampleBufferDisplayLayer: videoSurface.displayLayer,
            playbackDelegate: playbackDelegate
        )
        pipController = AVPictureInPictureController(contentSource: source)
        pipController?.delegate = controllerDelegate
        configureAudioSessionForPiP()
        updateAutomaticStart()
    }

    func attach(track: RTCVideoTrack?) {
        configurePiPIfNeeded()
        guard attachedTrack !== track else { return }
        if let attachedTrack {
            attachedTrack.remove(renderer)
        }
        attachedTrack = track
        renderer.reset()
        if let track {
            track.add(renderer)
        }
        pipController?.invalidatePlaybackState()
    }

    func startPictureInPicture() {
        configurePiPIfNeeded()
        configureAudioSessionForPiP()
        renderer.setPaused(false)
        pipController?.invalidatePlaybackState()
        pipController?.startPictureInPicture()
    }

    func stopPictureInPicture() {
        renderer.setPaused(false)
        pipController?.stopPictureInPicture()
        pipController?.invalidatePlaybackState()
    }

    func shutdown() {
        attach(track: nil)
        stopPictureInPicture()
    }

    private func updateAutomaticStart() {
        pipController?.canStartPictureInPictureAutomaticallyFromInline = startsAutomatically
    }

    private func configureAudioSessionForPiP() {
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .moviePlayback, options: [.mixWithOthers])
        try? session.setActive(true)
    }
}
