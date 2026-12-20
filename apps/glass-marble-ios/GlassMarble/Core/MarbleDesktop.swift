import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import CoreGraphics
#if canImport(ImageIO)
import ImageIO
#endif

struct MarbleDesktopHolder: Decodable, Equatable {
    var kind: String?
    var marble: String?
    var name: String?

    static func normalized(_ holder: MarbleDesktopHolder?) -> MarbleDesktopHolder? {
        guard let holder, let kind = holder.kind, !kind.isEmpty else { return nil }
        return holder
    }
}

struct MarbleDesktopQueueItem: Decodable, Equatable, Identifiable {
    var marble: String
    var name: String
    var id: String { marble }
}

struct MarbleDesktopNeedsUser: Decodable, Equatable {
    var reason: String
    var marble: String?
}

struct MarbleDesktopStatus: Decodable, Equatable {
    var available: Bool
    var reason: String?
    var holder: MarbleDesktopHolder?
    var queue: [MarbleDesktopQueueItem]
    var needsUser: MarbleDesktopNeedsUser?
    var webrtc: MarbleWebRTCCapability?

    var visibleHolder: MarbleDesktopHolder? { available ? holder : nil }
    var visibleQueue: [MarbleDesktopQueueItem] { available ? queue : [] }

    init(
        available: Bool = false,
        reason: String? = nil,
        holder: MarbleDesktopHolder? = nil,
        queue: [MarbleDesktopQueueItem] = [],
        needsUser: MarbleDesktopNeedsUser? = nil,
        webrtc: MarbleWebRTCCapability? = nil
    ) {
        self.available = available
        self.reason = reason
        self.holder = MarbleDesktopHolder.normalized(holder)
        self.queue = queue
        self.needsUser = needsUser
        self.webrtc = webrtc
    }

    private enum CodingKeys: String, CodingKey { case available, reason, holder, queue, needsUser, webrtc }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        available = try container.decodeIfPresent(Bool.self, forKey: .available) ?? false
        reason = try container.decodeIfPresent(String.self, forKey: .reason)
        holder = MarbleDesktopHolder.normalized(
            try container.decodeIfPresent(MarbleDesktopHolder.self, forKey: .holder)
        )
        queue = try container.decodeIfPresent([MarbleDesktopQueueItem].self, forKey: .queue) ?? []
        needsUser = try container.decodeIfPresent(MarbleDesktopNeedsUser.self, forKey: .needsUser)
        webrtc = try container.decodeIfPresent(MarbleWebRTCCapability.self, forKey: .webrtc)
    }
}

enum MarbleDesktopControlAction: String, Encodable {
    case take
    case giveBack = "give_back"
}

struct MarbleDesktopActivity: Equatable, Identifiable {
    enum Kind: String { case browser, desktop }

    var id: String
    var kind: Kind
    var conversationID: String
    var taskID: String
    var sequence: UInt64
    var at: Date
    var marble: String
    var tool: String
    var origin: String?
    var app: String?
    var summary: String
    var thumbnailAttachmentID: String?

    static func from(_ event: MarbleEvent, receivedAt: Date = .now) -> MarbleDesktopActivity? {
        let kind: Kind
        switch event.kind {
        case "browser.step": kind = .browser
        case "desktop.step": kind = .desktop
        default: return nil
        }
        guard let marble = event.data.marble, let summary = event.data.summary else { return nil }
        return MarbleDesktopActivity(
            id: "\(event.taskId):\(event.sequence)",
            kind: kind,
            conversationID: event.conversationId,
            taskID: event.taskId,
            sequence: event.sequence,
            at: (event.at?.iso8601 ?? event.data.at?.iso8601).flatMap(parseDate) ?? receivedAt,
            marble: marble,
            tool: event.data.tool ?? "",
            origin: event.data.origin,
            app: event.data.app,
            summary: summary,
            thumbnailAttachmentID: event.data.thumbnailAttachmentId
        )
    }

    private static func parseDate(_ value: String) -> Date? {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = formatter.date(from: value) { return date }
        formatter.formatOptions = [.withInternetDateTime]
        return formatter.date(from: value)
    }
}

struct MarbleDesktopActivitySummary: Identifiable, Equatable {
    var conversationID: String
    var taskID: String
    var marbleID: String
    var kind: MarbleDesktopActivity.Kind
    var stepCount: Int
    var isRunning: Bool

    var id: String { "\(conversationID):\(taskID):\(marbleID)" }

    func statusLine(name: String) -> String {
        let action: String
        switch (kind, isRunning) {
        case (.browser, true): action = "is browsing"
        case (.browser, false): action = "browsed"
        case (.desktop, true): action = "is using the computer"
        case (.desktop, false): action = "used the computer"
        }
        return "\(name) \(action) · \(stepCount) \(stepCount == 1 ? "step" : "steps")"
    }

    static func groups(
        activities: [MarbleDesktopActivity],
        tasks: [MarbleTask],
        excludingTaskIDs: Set<String> = []
    ) -> [MarbleDesktopActivitySummary] {
        struct Key: Hashable {
            var conversationID: String
            var taskID: String
            var marbleID: String
        }
        var order = [Key]()
        var grouped = [Key: [MarbleDesktopActivity]]()
        for activity in activities.sorted(by: { $0.at < $1.at }) where !excludingTaskIDs.contains(activity.taskID) {
            let key = Key(
                conversationID: activity.conversationID,
                taskID: activity.taskID,
                marbleID: activity.marble
            )
            if grouped[key] == nil { order.append(key) }
            grouped[key, default: []].append(activity)
        }
        return order.reversed().compactMap { key in
            guard let events = grouped[key], let latest = events.last else { return nil }
            return MarbleDesktopActivitySummary(
                conversationID: key.conversationID,
                taskID: key.taskID,
                marbleID: key.marbleID,
                kind: latest.kind,
                stepCount: events.count,
                isRunning: tasks.first { $0.id == key.taskID }?.isRunning ?? true
            )
        }
    }
}

struct MarbleDesktopViewport: Equatable {
    var container: CGSize
    var image: CGSize
    var zoom: CGFloat = 1
    var pan: CGSize = .zero

    var pictureRect: CGRect {
        guard image.width > 0, image.height > 0, container.width > 0, container.height > 0 else { return .zero }
        let scale = min(container.width / image.width, container.height / image.height)
        let size = CGSize(width: image.width * scale, height: image.height * scale)
        return CGRect(x: (container.width - size.width) / 2, y: (container.height - size.height) / 2,
                      width: size.width, height: size.height)
    }

    private var center: CGPoint { CGPoint(x: container.width / 2, y: container.height / 2) }

    func desktopPoint(at point: CGPoint, clamped: Bool = false) -> CGPoint? {
        let rect = pictureRect
        guard rect.width > 0, zoom > 0 else { return nil }
        let x = ((point.x - center.x - pan.width) / zoom + center.x - rect.minX) / rect.width
        let y = ((point.y - center.y - pan.height) / zoom + center.y - rect.minY) / rect.height
        if clamped { return CGPoint(x: min(max(x, 0), 1), y: min(max(y, 0), 1)) }
        guard (0...1).contains(x), (0...1).contains(y) else { return nil }
        return CGPoint(x: x, y: y)
    }

    func screenPoint(for desktop: CGPoint) -> CGPoint {
        let rect = pictureRect
        let content = CGPoint(x: rect.minX + desktop.x * rect.width, y: rect.minY + desktop.y * rect.height)
        return CGPoint(x: (content.x - center.x) * zoom + center.x + pan.width,
                       y: (content.y - center.y) * zoom + center.y + pan.height)
    }

    func clampedPan(_ proposed: CGSize) -> CGSize {
        let rect = pictureRect
        let limitX = max(0, (rect.width * zoom - container.width) / 2 + max(0, container.width - rect.width) / 2 * zoom)
        let limitY = max(0, (rect.height * zoom - container.height) / 2 + max(0, container.height - rect.height) / 2 * zoom)
        return CGSize(width: min(max(proposed.width, -limitX), limitX),
                      height: min(max(proposed.height, -limitY), limitY))
    }
}

enum MarbleDesktopButton: String, Equatable, Hashable { case left, middle, right }

enum MarbleDesktopGesturePhase: Equatable { case began, changed, ended, cancelled }

struct MarbleDesktopGestureMapper: Equatable {
    private(set) var pointerDown = false
    private var dragStartX = 0.0
    private var dragStartY = 0.0

    mutating func inputs(
        touchCount: Int,
        phase: MarbleDesktopGesturePhase,
        x: Double,
        y: Double,
        deltaX: Double = 0,
        deltaY: Double = 0
    ) -> [MarbleDesktopInput] {
        if touchCount >= 2 {
            var result: [MarbleDesktopInput] = []
            if pointerDown {
                result.append(.button(x: x, y: y, button: .left, pressed: false))
                pointerDown = false
            }
            if phase == .changed {
                result.append(.scroll(x: x, y: y, deltaX: deltaX, deltaY: deltaY))
            }
            return result
        }
        guard touchCount == 1 else { return [] }
        switch phase {
        case .began:
            pointerDown = false
            dragStartX = x
            dragStartY = y
            return []
        case .changed:
            if pointerDown { return [.move(x: x, y: y)] }
            let dragX = x - dragStartX
            let dragY = y - dragStartY
            guard dragX * dragX + dragY * dragY >= 0.000064 else { return [] }
            pointerDown = true
            return [.button(x: dragStartX, y: dragStartY, button: .left, pressed: true), .move(x: x, y: y)]
        case .ended:
            if pointerDown {
                pointerDown = false
                return [.button(x: x, y: y, button: .left, pressed: false)]
            }
            return [.click(x: x, y: y, button: .left)]
        case .cancelled:
            if pointerDown {
                pointerDown = false
                return [.button(x: x, y: y, button: .left, pressed: false)]
            }
            return []
        }
    }

    static func tap(x: Double, y: Double) -> MarbleDesktopInput {
        .click(x: x, y: y, button: .left)
    }
}

enum MarbleDesktopInput: Equatable {
    case move(x: Double, y: Double)
    case click(x: Double, y: Double, button: MarbleDesktopButton)
    case doubleClick(x: Double, y: Double, button: MarbleDesktopButton)
    case tripleClick(x: Double, y: Double, button: MarbleDesktopButton)
    case drag(x: Double, y: Double, toX: Double, toY: Double)
    case button(x: Double?, y: Double?, button: MarbleDesktopButton, pressed: Bool)
    case scroll(x: Double, y: Double, deltaX: Double, deltaY: Double)
    case key(String, pressed: Bool)
    case keyTap(String)
    case chord([String])
    case text(String)

    static let keys: Set<String> = {
        var keys: Set<String> = ["Enter", "Escape", "Tab", "BackSpace", "Delete", "Home", "End", "PageUp", "PageDown",
                                 "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Shift", "Control", "Alt", "Meta", "Space"]
        for number in 1...12 { keys.insert("F\(number)") }
        return keys
    }()

    private static func clamp(_ value: Double) -> Double { min(max(value, 0), 1) }

    var body: [String: Any] {
        switch self {
        case .move(let x, let y):
            return ["action": "pointer-move", "x": Self.clamp(x), "y": Self.clamp(y)]
        case .click(let x, let y, let button):
            return ["action": "pointer-click", "x": Self.clamp(x), "y": Self.clamp(y), "button": button.rawValue]
        case .doubleClick(let x, let y, let button):
            return ["action": "pointer-double-click", "x": Self.clamp(x), "y": Self.clamp(y), "button": button.rawValue]
        case .tripleClick(let x, let y, let button):
            return ["action": "pointer-triple-click", "x": Self.clamp(x), "y": Self.clamp(y), "button": button.rawValue]
        case .drag(let x, let y, let toX, let toY):
            return [
                "action": "pointer-drag",
                "x": Self.clamp(x), "y": Self.clamp(y),
                "toX": Self.clamp(toX), "toY": Self.clamp(toY),
            ]
        case .button(let x, let y, let button, let pressed):
            var body: [String: Any] = ["action": "pointer-button", "button": button.rawValue, "pressed": pressed]
            if let x, let y { body["x"] = Self.clamp(x); body["y"] = Self.clamp(y) }
            return body
        case .scroll(let x, let y, let deltaX, let deltaY):
            return ["action": "scroll", "x": Self.clamp(x), "y": Self.clamp(y),
                    "deltaX": min(max(deltaX, -800), 800), "deltaY": min(max(deltaY, -800), 800)]
        case .key(let key, let pressed):
            return ["action": "key", "key": key, "pressed": pressed]
        case .keyTap(let key):
            return ["action": "key-tap", "key": key]
        case .chord(let keys):
            return ["action": "key-chord", "keys": keys]
        case .text(let text):
            return ["action": "text", "text": text]
        }
    }

    func encoded() throws -> Data { try JSONSerialization.data(withJSONObject: body) }
}

struct MarbleDesktopFrame: Equatable {
    var jpeg: Data
    var sequence: Int
    var ageMs: Int?
    var encodeMs: Int?
    var sendMs: Int?
}

struct MarbleDesktopStreamParser {
    enum Failure: Error, Equatable { case malformed, tooLarge }
    private static let boundary = Data("--glassframe\r\n".utf8)
    private static let headerEnd = Data("\r\n\r\n".utf8)
    private static let maxFrame = 8 * 1024 * 1024
    private var buffer = Data()

    mutating func feed(_ chunk: Data) throws -> [MarbleDesktopFrame] {
        buffer.append(chunk)
        var frames: [MarbleDesktopFrame] = []
        while true {
            while buffer.starts(with: Data("\r\n".utf8)) { buffer.removeFirst(2) }
            guard buffer.count >= Self.boundary.count else {
                guard Self.boundary.starts(with: buffer) else { throw Failure.malformed }
                break
            }
            guard buffer.starts(with: Self.boundary) else { throw Failure.malformed }
            let afterBoundary = buffer.index(buffer.startIndex, offsetBy: Self.boundary.count)
            guard let end = buffer.range(of: Self.headerEnd, in: afterBoundary..<buffer.endIndex) else {
                if buffer.count > 4096 { throw Failure.malformed }
                break
            }
            guard let header = String(data: buffer[afterBoundary..<end.lowerBound], encoding: .utf8) else {
                throw Failure.malformed
            }
            var fields: [String: String] = [:]
            for line in header.components(separatedBy: "\r\n") {
                guard let colon = line.firstIndex(of: ":") else { throw Failure.malformed }
                fields[String(line[..<colon]).lowercased()] =
                    line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            }
            guard let length = fields["content-length"].flatMap(Int.init), length >= 0 else { throw Failure.malformed }
            guard length <= Self.maxFrame else { throw Failure.tooLarge }
            let bodyStart = end.upperBound
            guard buffer.distance(from: bodyStart, to: buffer.endIndex) >= length + 2 else { break }
            let bodyEnd = buffer.index(bodyStart, offsetBy: length)
            if length > 0, fields["x-glass-heartbeat"] == nil {
                frames.append(MarbleDesktopFrame(
                    jpeg: Data(buffer[bodyStart..<bodyEnd]),
                    sequence: fields["x-frame-seq"].flatMap(Int.init) ?? 0,
                    ageMs: fields["x-frame-age-ms"].flatMap(Int.init),
                    encodeMs: fields["x-frame-encode-ms"].flatMap(Int.init),
                    sendMs: fields["x-frame-send-ms"].flatMap(Int.init)
                ))
            }
            buffer = Data(buffer[buffer.index(bodyEnd, offsetBy: 2)...])
        }
        return frames
    }
}

struct MarbleDesktopStreamPartAssembler {
    enum Event {
        case response(contentType: String?)
        case data(Data)
        case completed
    }

    private enum BodyKind: Equatable {
        case pending
        case multipart
        case jpeg
        case ignored
    }

    private static let multipartBoundary = Data("--glassframe\r\n".utf8)
    private static let multipartBoundaryWithPrefix = Data("\r\n--glassframe\r\n".utf8)
    private static let jpegStart = Data([0xff, 0xd8])
    private static let jpegEnd = Data([0xff, 0xd9])
    private static let maxPartSize = 8 * 1024 * 1024

    private var body = Data()
    private var bodyKind = BodyKind.pending
    private var contentType: String?
    private var parser = MarbleDesktopStreamParser()

    mutating func consume(_ event: Event) throws -> [MarbleDesktopFrame] {
        switch event {
        case .response(let contentType):
            let frames = try flushPart()
            body.removeAll(keepingCapacity: true)
            bodyKind = .pending
            self.contentType = contentType?.lowercased()
            return frames
        case .data(let data):
            guard !data.isEmpty else { return [] }
            switch bodyKind {
            case .multipart:
                return try parser.feed(data)
            case .jpeg:
                try appendToBody(data)
                return []
            case .ignored:
                return []
            case .pending:
                try appendToBody(data)
                if Self.startsWithMultipartBoundary(body) {
                    bodyKind = .multipart
                    let buffered = body
                    body.removeAll(keepingCapacity: true)
                    return try parser.feed(buffered)
                }
                if Self.isMultipartBoundaryPrefix(body) || Self.jpegStart.starts(with: body) {
                    return []
                }
                if body.starts(with: Self.jpegStart) {
                    let isJPEGContentType = contentType.map {
                        $0.hasPrefix("image/jpeg") || $0.hasPrefix("application/octet-stream")
                            || $0.hasPrefix("multipart/")
                    } ?? true
                    guard isJPEGContentType else {
                        body.removeAll(keepingCapacity: true)
                        bodyKind = .ignored
                        return []
                    }
                    bodyKind = .jpeg
                    return []
                }
                body.removeAll(keepingCapacity: true)
                bodyKind = .ignored
                return []
            }
        case .completed:
            return try flushPart()
        }
    }

    private mutating func appendToBody(_ data: Data) throws {
        guard data.count <= Self.maxPartSize - body.count else {
            throw MarbleDesktopStreamParser.Failure.tooLarge
        }
        body.append(data)
    }

    private mutating func flushPart() throws -> [MarbleDesktopFrame] {
        defer {
            body.removeAll(keepingCapacity: true)
            bodyKind = .pending
            contentType = nil
        }
        guard bodyKind == .jpeg,
              body.starts(with: Self.jpegStart),
              body.suffix(Self.jpegEnd.count).elementsEqual(Self.jpegEnd)
        else { return [] }
        return [MarbleDesktopFrame(jpeg: body, sequence: 0)]
    }

    private static func startsWithMultipartBoundary(_ data: Data) -> Bool {
        data.starts(with: multipartBoundary) || data.starts(with: multipartBoundaryWithPrefix)
    }

    private static func isMultipartBoundaryPrefix(_ data: Data) -> Bool {
        multipartBoundary.starts(with: data) || multipartBoundaryWithPrefix.starts(with: data)
    }
}

final class MarbleDesktopStreamReader: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    typealias AuthenticationChallengeHandler = (
        URLSession,
        URLAuthenticationChallenge,
        @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) -> Void

    private let configuration: URLSessionConfiguration
    private let authenticationChallengeHandler: AuthenticationChallengeHandler?
    private let taskLock = NSLock()
    private var session: URLSession?
    private var task: URLSessionDataTask?
    private var responseContinuation: CheckedContinuation<Void, Error>?
    private var continuation: AsyncThrowingStream<MarbleDesktopFrame, any Error>.Continuation?
    private var assembler = MarbleDesktopStreamPartAssembler()
    private var finished = false

    init(
        configuration: URLSessionConfiguration,
        authenticationChallengeHandler: AuthenticationChallengeHandler? = nil
    ) {
        self.configuration = configuration
        self.authenticationChallengeHandler = authenticationChallengeHandler
        super.init()
    }

    func open(_ request: URLRequest) async throws -> AsyncThrowingStream<MarbleDesktopFrame, any Error> {
        let pair = AsyncThrowingStream<MarbleDesktopFrame, any Error>.makeStream()
        continuation = pair.continuation
        pair.continuation.onTermination = { [weak self] _ in self?.cancelTask() }

        do {
            try await withTaskCancellationHandler {
                try await withCheckedThrowingContinuation { (responseContinuation: CheckedContinuation<Void, Error>) in
                    self.responseContinuation = responseContinuation
                    guard !Task.isCancelled else {
                        responseContinuation.resume(throwing: CancellationError())
                        return
                    }
                    let session = URLSession(configuration: configuration, delegate: self, delegateQueue: nil)
                    let task = session.dataTask(with: request)
                    setTask(task, session: session)
                    task.resume()
                }
            } onCancel: {
                cancelTask()
            }
            return pair.stream
        } catch {
            cancelTask()
            throw error
        }
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(MarbleEndpoint.allowsRedirect(from: response.url, to: request.url) ? request : nil)
    }

    func urlSession(
        _ session: URLSession,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        if let authenticationChallengeHandler {
            authenticationChallengeHandler(session, challenge, completionHandler)
        } else {
            completionHandler(.performDefaultHandling, nil)
        }
    }

    func urlSession(
        _ session: URLSession,
        dataTask: URLSessionDataTask,
        didReceive response: URLResponse,
        completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
    ) {
        do {
            let frames = try assembler.consume(.response(contentType: response.mimeType))
            yield(frames)
            try marbleValidateStatus(response)
            if let responseContinuation {
                self.responseContinuation = nil
                responseContinuation.resume(returning: ())
            }
            completionHandler(.allow)
        } catch {
            completionHandler(.cancel)
            finish(throwing: error)
        }
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        do {
            yield(try assembler.consume(.data(data)))
        } catch {
            finish(throwing: error)
            cancelTask()
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        var completionError = error.map(MarbleClientError.requestError)
        if !finished {
            do {
                yield(try assembler.consume(.completed))
            } catch {
                completionError = error
            }
            if responseContinuation != nil, completionError == nil {
                completionError = MarbleClientError.offline("The host ended the desktop stream before responding.")
            }
            finish(throwing: completionError)
        }
        clearTaskAndSession()
        session.finishTasksAndInvalidate()
    }

    private func yield(_ frames: [MarbleDesktopFrame]) {
        guard !finished else { return }
        for frame in frames where Self.isDecodableJPEG(frame.jpeg) {
            continuation?.yield(frame)
        }
    }

    private func finish(throwing error: Error?) {
        guard !finished else { return }
        finished = true
        if let responseContinuation {
            self.responseContinuation = nil
            responseContinuation.resume(throwing: error ?? MarbleClientError.offline("The host closed the desktop stream."))
        }
        if let continuation {
            self.continuation = nil
            if let error {
                continuation.finish(throwing: error)
            } else {
                continuation.finish()
            }
        }
    }

    private func setTask(_ task: URLSessionDataTask, session: URLSession) {
        taskLock.lock()
        self.task = task
        self.session = session
        taskLock.unlock()
    }

    private func cancelTask() {
        taskLock.lock()
        let task = self.task
        taskLock.unlock()
        task?.cancel()
    }

    private func clearTaskAndSession() {
        taskLock.lock()
        task = nil
        session = nil
        taskLock.unlock()
    }

    private static func isDecodableJPEG(_ data: Data) -> Bool {
        #if canImport(ImageIO)
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return false }
        return CGImageSourceCreateImageAtIndex(source, 0, nil) != nil
        #else
        return data.starts(with: Data([0xff, 0xd8]))
            && data.suffix(2).elementsEqual(Data([0xff, 0xd9]))
        #endif
    }
}

struct MarbleDesktopUpdate: Decodable, Equatable {
    struct Tile: Decodable, Equatable {
        var index: Int
        var x: Int
        var y: Int
        var width: Int
        var height: Int
        var hash: String
        var mime: String?
        var data: String
    }

    struct Invalid: Error, Equatable { var reason: String }
    var version: Int
    var sessionId: String
    var frameSeq: Int
    var frameTimeMs: Double
    var width: Int
    var height: Int
    var tileSize: Int
    var columns: Int
    var hashes: [String]?
    var full: String?
    var tiles: [Tile]

    static let tileCount = 260

    private static func isHash(_ value: String) -> Bool {
        value.utf8.count == 16 && value.utf8.allSatisfy {
            (48...57).contains($0) || (97...102).contains($0)
        }
    }

    func validate(session: String, after: Int, hasBase: Bool) throws(Invalid) {
        guard version == 1, sessionId == session, width == 1280, height == 800, tileSize == 64, columns == 20,
              frameSeq > after, frameTimeMs >= 0, tiles.count <= Self.tileCount else {
            throw Invalid(reason: "update")
        }
        if full != nil {
            guard let hashes, hashes.count == Self.tileCount, hashes.allSatisfy(Self.isHash), tiles.isEmpty else {
                throw Invalid(reason: "full frame")
            }
            return
        }
        guard hasBase else { throw Invalid(reason: "no base frame") }
        var seen: Set<Int> = []
        for tile in tiles {
            guard (0..<Self.tileCount).contains(tile.index), seen.insert(tile.index).inserted,
                  tile.x == (tile.index % columns) * tileSize, tile.y == (tile.index / columns) * tileSize,
                  tile.width == min(tileSize, width - tile.x), tile.height == min(tileSize, height - tile.y),
                  Self.isHash(tile.hash), ["image/png", "image/jpeg"].contains(tile.mime ?? "image/png") else {
                throw Invalid(reason: "tile")
            }
        }
    }
}

enum MarbleNeedsYouCategory: String, Codable, Equatable {
    case signIn = "sign_in"
    case payment
    case sendAsUser = "send_as_user"
    case delete
    case irreversible
    case desktopControl = "desktop_control"
}

enum MarbleApprovalFlow: Equatable {
    case browserSignIn
    case browserApproval(origin: String?)
    case desktopSignIn
    case needsYou(MarbleNeedsYouCategory)
    case ordinary

    static func flow(for approval: MarbleApproval) -> MarbleApprovalFlow {
        if let signIn = approval.signIn, signIn.kind == "browser" {
            if signIn.mode == .credentials, !signIn.fields.isEmpty { return .browserSignIn }
            return .browserApproval(origin: signIn.origin)
        }
        if approval.signIn?.kind == "desktop" { return .desktopSignIn }
        if approval.category == .signIn && approval.signIn == nil { return .ordinary }
        if let category = approval.category { return .needsYou(category) }
        return .ordinary
    }

    var takesDesktopControl: Bool { self == .desktopSignIn }
}

struct MarbleAutonomy: Codable, Equatable {
    var signIn = true
    var payment = true
    var sendAsUser = true
    var delete = true
    var irreversible = true
    var askBeforeEverything = false

    private enum CodingKeys: String, CodingKey {
        case signIn, payment, sendAsUser, delete, irreversible, askBeforeEverything
    }

    init(
        delete: Bool = true,
        irreversible: Bool = true,
        askBeforeEverything: Bool = false
    ) {
        self.signIn = true
        self.payment = true
        self.sendAsUser = true
        self.delete = delete
        self.irreversible = irreversible
        self.askBeforeEverything = askBeforeEverything
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        signIn = true
        payment = true
        sendAsUser = true
        delete = try container.decodeIfPresent(Bool.self, forKey: .delete) ?? true
        irreversible = try container.decodeIfPresent(Bool.self, forKey: .irreversible) ?? true
        askBeforeEverything = try container.decodeIfPresent(Bool.self, forKey: .askBeforeEverything) ?? false
    }
}

struct MarbleNeedsYouActions: Equatable {
    var main: String
    var secondary: String
    var mainIsDestructive: Bool
}

enum MarbleNeedsYouPresentation {
    /// Approval details arrive as user-facing verb phrases ("pay RM 42.90",
    /// "delete this element on the page"), so compositions use them verbatim
    /// rather than prepending a category verb of their own.
    static func sentence(category: MarbleNeedsYouCategory, detail: String?, origin: String? = nil) -> String {
        let subject = detail?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        switch category {
        case .signIn:
            return originHost(origin).map { "I need you to sign in to \($0)." } ?? "I need you to sign in."
        case .payment:
            return subject.isEmpty ? "Ready to make this payment — confirm?" : "Ready to \(subject) — confirm?"
        case .sendAsUser:
            return subject.isEmpty ? "Ready to send this as you — confirm?" : "Ready to \(subject) — confirm?"
        case .delete:
            return subject.isEmpty ? "Ready to delete this item — confirm?" : "Ready to \(subject) — confirm?"
        case .irreversible:
            return subject.isEmpty ? "Ready to make this change — confirm?" : "Ready to \(subject) — confirm?"
        case .desktopControl:
            return subject.isEmpty ? "Ready to control the computer — confirm?" : "Ready to \(subject) — confirm?"
        }
    }

    static func liveActivityReason(category: MarbleNeedsYouCategory, detail: String?, origin: String? = nil) -> String {
        let subject = detail?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if category == .signIn {
            return originHost(origin).map { "sign in to \($0)" } ?? "sign in"
        }
        guard subject.isEmpty else { return subject }
        switch category {
        case .signIn: return originHost(origin).map { "sign in to \($0)" } ?? "sign in"
        case .payment: return "confirm a payment"
        case .sendAsUser: return "send a message"
        case .delete: return "delete an item"
        case .irreversible: return "confirm a change"
        case .desktopControl: return "control the computer"
        }
    }

    static func actions(
        category: MarbleNeedsYouCategory,
        detail: String?,
        tool: String? = nil
    ) -> MarbleNeedsYouActions {
        let desktopAction = tool?.hasPrefix("glass.desktop.") == true
        switch category {
        case .signIn:
            return MarbleNeedsYouActions(main: "Sign in", secondary: "Not now", mainIsDestructive: false)
        case .payment:
            let amount = paymentAmount(in: detail)
            return MarbleNeedsYouActions(main: amount.map { "Pay \($0)" } ?? "Pay",
                                          secondary: "Cancel", mainIsDestructive: false)
        case .sendAsUser:
            return desktopAction
                ? MarbleNeedsYouActions(main: "Run", secondary: "Don’t run", mainIsDestructive: false)
                : MarbleNeedsYouActions(main: "Send", secondary: "Don’t send", mainIsDestructive: false)
        case .delete:
            return MarbleNeedsYouActions(main: "Delete", secondary: "Keep", mainIsDestructive: true)
        case .irreversible:
            return MarbleNeedsYouActions(main: "Continue", secondary: "Not now", mainIsDestructive: true)
        case .desktopControl:
            return desktopAction
                ? MarbleNeedsYouActions(main: "Run", secondary: "Don’t run", mainIsDestructive: false)
                : MarbleNeedsYouActions(main: "Allow", secondary: "Deny", mainIsDestructive: false)
        }
    }

    static func signInFailed(
        approval: MarbleApproval,
        decidedAt: Date,
        entries: [MarbleEntry]
    ) -> Bool {
        guard let conversationId = approval.conversationId else { return false }
        let earliestFailure = (decidedAt.timeIntervalSince1970 - 2) * 1_000
        return entries.contains { entry in
            guard entry.conversationId == conversationId,
                  entry.kind == "tool",
                  entry.toolDetails?.status == "failed" else { return false }
            if let callId = entry.toolDetails?.callId {
                return callId == approval.callId
            }
            let tool = entry.text.components(separatedBy: " · ").first ?? entry.text
            return tool == approval.tool && Double(entry.at) >= earliestFailure
        }
    }

    static func resolvedLine(
        category: MarbleNeedsYouCategory,
        detail: String,
        approved: Bool,
        time: String,
        origin: String? = nil,
        failed: Bool = false
    ) -> String {
        guard approved else {
            if category == .signIn {
                let action = originHost(origin).map { "You declined sign-in to \($0)" } ?? "You declined sign-in"
                return "\(action) · \(time)"
            }
            let action: String
            switch category {
            case .payment: action = "You declined the payment"
            case .sendAsUser: action = "You declined to send the message"
            case .delete: action = "You declined the deletion"
            case .irreversible: action = "You declined the change"
            case .desktopControl: action = "You declined computer control"
            case .signIn: action = "You declined sign-in"
            }
            return "\(action) · \(time)"
        }
        if category == .signIn, failed {
            let action = originHost(origin).map { "Sign-in to \($0) didn't go through" }
                ?? "Sign-in didn't go through"
            return "\(action) · \(time)"
        }
        let action: String
        switch category {
        case .signIn: action = originHost(origin).map { "You allowed sign-in to \($0)" } ?? "You allowed sign-in"
        case .payment:
            if let amount = paymentAmount(in: detail) {
                action = "You paid \(amount)"
            } else {
                action = "You confirmed the payment"
            }
        case .sendAsUser:
            action = detail.hasPrefix("send ")
                ? "You sent \(detail.dropFirst(5))"
                : "You sent the message"
        case .delete:
            action = detail.hasPrefix("delete ")
                ? "You deleted \(detail.dropFirst(7))"
                : "You deleted it"
        case .irreversible:
            action = "You confirmed the change"
        case .desktopControl:
            action = "You allowed computer control"
        }
        return "\(action) · \(time)"
    }

    static func queueLine(name: String) -> String { "\(name) is waiting for the computer" }

    private static func originHost(_ origin: String?) -> String? {
        guard let origin = origin?.trimmingCharacters(in: .whitespacesAndNewlines), !origin.isEmpty else {
            return nil
        }
        let candidate = origin.contains("://") ? origin : "https://\(origin)"
        return URLComponents(string: candidate)?.host
    }

    static func handoffLine(from: String, instruction: String) -> String {
        let task = instruction.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !task.isEmpty else { return "\(from) asked Lead for help on the computer" }
        return "\(from) asked Lead to \(task.prefix(1).lowercased() + task.dropFirst())"
    }

    static func shouldRefreshThumbnail(isVisible: Bool, appIsActive: Bool) -> Bool {
        isVisible && appIsActive
    }

    private static func paymentAmount(in detail: String?) -> String? {
        guard let detail else { return nil }
        var text = detail.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.hasPrefix("pay ") { text = String(text.dropFirst(4)) }
        let components = text.components(separatedBy: " at ")
        let candidate = components.first?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !candidate.isEmpty, candidate.rangeOfCharacter(from: .decimalDigits) != nil else { return nil }
        return candidate
    }
}
