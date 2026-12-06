import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
#if canImport(ImageIO)
import ImageIO
#endif
import XCTest
@testable import MarbleCore

private actor DesktopStreamProbeProgress {
    private var statusCode: Int?
    private var responseSeconds: Double?
    private var bytesRead = 0
    private var contentType: String?
    private var contentEncoding: String?
    private var expectedContentLength: Int64?
    private var responsePath: String?

    func recordResponse(
        statusCode: Int,
        responseSeconds: Double,
        contentType: String?,
        contentEncoding: String?,
        expectedContentLength: Int64,
        responsePath: String?
    ) {
        self.statusCode = statusCode
        self.responseSeconds = responseSeconds
        self.contentType = contentType
        self.contentEncoding = contentEncoding
        self.expectedContentLength = expectedContentLength
        self.responsePath = responsePath
    }

    func recordBytes(_ count: Int) {
        bytesRead += count
    }

    func snapshot() -> (
        statusCode: Int?,
        responseSeconds: Double?,
        bytesRead: Int,
        contentType: String?,
        contentEncoding: String?,
        expectedContentLength: Int64?,
        responsePath: String?
    ) {
        (statusCode, responseSeconds, bytesRead, contentType, contentEncoding, expectedContentLength, responsePath)
    }
}

private struct DesktopStreamProbeResult: Sendable {
    var statusCode: Int?
    var responseSeconds: Double?
    var jpeg: Data?
    var bytesRead: Int
    var error: String?
    var timedOut: Bool
}

private func desktopStreamHeaderSummary(_ data: Data) -> String {
    let boundary = Data("--glassframe\r\n".utf8)
    let beginsWithBoundary = data.starts(with: boundary) || data.starts(with: Data("\r\n--glassframe\r\n".utf8))
    if data.starts(with: Data([0xff, 0xd8])) {
        let end = data.range(of: Data([0xff, 0xd9]))?.lowerBound
        return "raw-jpeg=true, bytes=\(data.count), eoi-offset=\(end.map { data.distance(from: data.startIndex, to: $0) }.map(String.init) ?? "none")"
    }
    guard let end = data.range(of: Data("\r\n\r\n".utf8)) else {
        return "boundary=\(beginsWithBoundary), header-terminator=missing, bytes=\(data.count)"
    }
    let header = String(decoding: data[..<end.lowerBound], as: UTF8.self)
    let fields = header.components(separatedBy: "\r\n").map { line -> String in
        guard let colon = line.firstIndex(of: ":") else { return "invalid-header-line" }
        let name = line[..<colon].lowercased()
        let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
        if ["content-type", "content-length", "x-frame-seq", "x-frame-age-ms",
            "x-frame-encode-ms", "x-frame-send-ms", "x-glass-heartbeat"].contains(name) {
            return "\(name)=\(value)"
        }
        return "\(name)=<redacted>"
    }.joined(separator: ",")
    return "boundary=\(beginsWithBoundary), header={\(fields)}, bytes=\(data.count)"
}

final class MarbleDesktopTests: XCTestCase {
    func testViewportLetterboxesAndClampsTouches() {
        let viewport = MarbleDesktopViewport(
            container: CGSize(width: 400, height: 400),
            image: CGSize(width: 1280, height: 800)
        )
        XCTAssertEqual(viewport.pictureRect, CGRect(x: 0, y: 75, width: 400, height: 250))
        XCTAssertNil(viewport.desktopPoint(at: CGPoint(x: 200, y: 50)))
        XCTAssertEqual(viewport.desktopPoint(at: CGPoint(x: 200, y: 50), clamped: true),
                       CGPoint(x: 0.5, y: 0))
    }

    func testViewportMapsZoomedAndPannedPointsBothWays() throws {
        var viewport = MarbleDesktopViewport(
            container: CGSize(width: 400, height: 400),
            image: CGSize(width: 1280, height: 800)
        )
        viewport.zoom = 2
        viewport.pan = CGSize(width: 100, height: 0)
        let point = try XCTUnwrap(viewport.desktopPoint(at: CGPoint(x: 300, y: 200)))
        XCTAssertEqual(point.x, 0.5, accuracy: 0.0001)
        XCTAssertEqual(point.y, 0.5, accuracy: 0.0001)
        let screen = viewport.screenPoint(for: point)
        XCTAssertEqual(screen.x, 300, accuracy: 0.0001)
        XCTAssertEqual(screen.y, 200, accuracy: 0.0001)
    }

    func testViewportClampsPanToPictureBounds() {
        let viewport = MarbleDesktopViewport(
            container: CGSize(width: 400, height: 400),
            image: CGSize(width: 1280, height: 800)
        )
        var zoomed = viewport
        zoomed.zoom = 2
        XCTAssertEqual(zoomed.clampedPan(CGSize(width: 9_999, height: 0)).width, 200)
        XCTAssertEqual(viewport.clampedPan(CGSize(width: 50, height: 50)), .zero)
    }

    func testDesktopInputUsesGlassPointerShapeAndClampsCoordinates() throws {
        let data = try MarbleDesktopInput.click(x: 2, y: -0.5, button: .left).encoded()
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(body["action"] as? String, "pointer-click")
        XCTAssertEqual(body["button"] as? String, "left")
        XCTAssertEqual(body["x"] as? Double, 1)
        XCTAssertEqual(body["y"] as? Double, 0)
    }

    func testDesktopGestureMapperProducesDragScrollAndTapInputs() {
        var mapper = MarbleDesktopGestureMapper()
        XCTAssertEqual(mapper.inputs(touchCount: 1, phase: .began, x: 0.2, y: 0.3), [
            .button(x: 0.2, y: 0.3, button: .left, pressed: true)
        ])
        XCTAssertEqual(mapper.inputs(touchCount: 1, phase: .changed, x: 0.4, y: 0.5), [
            .move(x: 0.4, y: 0.5)
        ])
        XCTAssertEqual(mapper.inputs(touchCount: 1, phase: .ended, x: 0.4, y: 0.5), [
            .button(x: 0.4, y: 0.5, button: .left, pressed: false)
        ])
        XCTAssertEqual(mapper.inputs(touchCount: 2, phase: .began, x: 0.4, y: 0.5), [])
        XCTAssertEqual(mapper.inputs(
            touchCount: 2, phase: .changed, x: 0.4, y: 0.5, deltaX: 1, deltaY: -8
        ), [.scroll(x: 0.4, y: 0.5, deltaX: 1, deltaY: -8)])
        XCTAssertEqual(MarbleDesktopGestureMapper.tap(x: 0.7, y: 0.8), .click(x: 0.7, y: 0.8, button: .left))
    }

    func testStreamParserHandlesChunkedFramesAndHeartbeats() throws {
        var parser = MarbleDesktopStreamParser()
        let jpeg = Data("JPEG".utf8)
        let header = Data(
            "--glassframe\r\nContent-Type: image/jpeg\r\nContent-Length: \(jpeg.count)\r\nX-Frame-Seq: 7\r\nX-Frame-Age-Ms: 3\r\n\r\n".utf8
        )
        var frame = header
        frame.append(jpeg)
        frame.append(Data("\r\n".utf8))
        XCTAssertTrue(try parser.feed(frame.prefix(28)).isEmpty)
        let frames = try parser.feed(frame.dropFirst(28))
        XCTAssertEqual(frames, [MarbleDesktopFrame(jpeg: Data("JPEG".utf8), sequence: 7, ageMs: 3)])

        let heartbeat = Data("--glassframe\r\nContent-Length: 0\r\nX-Glass-Heartbeat: 1\r\n\r\n\r\n".utf8)
        XCTAssertTrue(try parser.feed(heartbeat).isEmpty)
    }

    func testStreamParserRejectsInvalidAndOversizedParts() {
        var parser = MarbleDesktopStreamParser()
        XCTAssertThrowsError(try parser.feed(Data("not-a-frame".utf8))) { error in
            XCTAssertEqual(error as? MarbleDesktopStreamParser.Failure, .malformed)
        }
        var large = MarbleDesktopStreamParser()
        let header = "--glassframe\r\nContent-Length: \(8 * 1024 * 1024 + 1)\r\n\r\n"
        XCTAssertThrowsError(try large.feed(Data(header.utf8))) { error in
            XCTAssertEqual(error as? MarbleDesktopStreamParser.Failure, .tooLarge)
        }
    }

    func testLiveDesktopStreamYieldsDecodableJPEGWithinThreeSecondsWhenOptedIn() async throws {
        #if canImport(ImageIO)
        let environment = ProcessInfo.processInfo.environment
        guard environment["MARBLE_HOST_TESTS"] == "1",
              let urlValue = environment["MARBLE_DESKTOP_STREAM_URL"],
              let tokenFile = environment["MARBLE_DESKTOP_STREAM_TOKEN_FILE"] else {
            throw XCTSkip("Set MARBLE_DESKTOP_STREAM_URL and MARBLE_DESKTOP_STREAM_TOKEN_FILE to run this live check.")
        }
        guard let url = URL(string: urlValue) else {
            XCTFail("MARBLE_DESKTOP_STREAM_URL is not a valid URL.")
            return
        }
        let token = try String(contentsOfFile: tokenFile, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !token.isEmpty else {
            XCTFail("The desktop stream token file is empty.")
            return
        }

        var request = URLRequest(url: url)
        request.timeoutInterval = 6
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue(
            token.lowercased().hasPrefix("bearer ") ? token : "Bearer \(token)",
            forHTTPHeaderField: "Authorization"
        )
        let session = URLSession(configuration: .ephemeral)
        defer { session.invalidateAndCancel() }

        let progress = DesktopStreamProbeProgress()
        let startedAt = Date.now
        let parserBatchSize = 4 * 1024
        let result = try await withThrowingTaskGroup(of: DesktopStreamProbeResult.self) { group in
            group.addTask {
                var statusCode: Int?
                var responseSeconds: Double?
                var parser = MarbleDesktopStreamParser()
                var chunk = Data()
                var parserInput = Data()
                do {
                    let (bytes, response) = try await session.bytes(for: request)
                    responseSeconds = Date.now.timeIntervalSince(startedAt)
                    guard let response = response as? HTTPURLResponse else {
                        return DesktopStreamProbeResult(
                            statusCode: nil,
                            responseSeconds: responseSeconds,
                            jpeg: nil,
                            bytesRead: 0,
                            error: "non-HTTP response",
                            timedOut: false
                        )
                    }
                    statusCode = response.statusCode
                    await progress.recordResponse(
                        statusCode: response.statusCode,
                        responseSeconds: responseSeconds ?? 0,
                        contentType: response.value(forHTTPHeaderField: "Content-Type"),
                        contentEncoding: response.value(forHTTPHeaderField: "Content-Encoding"),
                        expectedContentLength: response.expectedContentLength,
                        responsePath: response.url?.path
                    )
                    guard response.statusCode == 200 else {
                        return DesktopStreamProbeResult(
                            statusCode: response.statusCode,
                            responseSeconds: responseSeconds,
                            jpeg: nil,
                            bytesRead: 0,
                            error: "HTTP \(response.statusCode)",
                            timedOut: false
                        )
                    }

                    for try await byte in bytes {
                        try Task.checkCancellation()
                        chunk.append(byte)
                        if chunk.count >= parserBatchSize {
                            let batch = chunk
                            chunk.removeAll(keepingCapacity: true)
                            await progress.recordBytes(batch.count)
                            parserInput = batch
                            if let frame = try parser.feed(batch).first {
                                let snapshot = await progress.snapshot()
                                return DesktopStreamProbeResult(
                                    statusCode: statusCode,
                                    responseSeconds: responseSeconds,
                                    jpeg: frame.jpeg,
                                    bytesRead: snapshot.bytesRead,
                                    error: nil,
                                    timedOut: false
                                )
                            }
                        }
                    }
                    if !chunk.isEmpty {
                        await progress.recordBytes(chunk.count)
                        parserInput = chunk
                        if let frame = try parser.feed(chunk).first {
                            let snapshot = await progress.snapshot()
                            return DesktopStreamProbeResult(
                                statusCode: statusCode,
                                responseSeconds: responseSeconds,
                                jpeg: frame.jpeg,
                                bytesRead: snapshot.bytesRead,
                                error: nil,
                                timedOut: false
                            )
                        }
                    }
                    let snapshot = await progress.snapshot()
                    return DesktopStreamProbeResult(
                        statusCode: statusCode,
                        responseSeconds: responseSeconds,
                        jpeg: nil,
                        bytesRead: snapshot.bytesRead,
                        error: "stream ended before a complete frame",
                        timedOut: false
                    )
                } catch let failure as MarbleDesktopStreamParser.Failure {
                    let snapshot = await progress.snapshot()
                    return DesktopStreamProbeResult(
                        statusCode: statusCode,
                        responseSeconds: responseSeconds,
                        jpeg: nil,
                        bytesRead: snapshot.bytesRead,
                        error: "parser \(failure); \(desktopStreamHeaderSummary(parserInput))",
                        timedOut: false
                    )
                } catch {
                    let nsError = error as NSError
                    var errorDescription = "network \(nsError.domain) \(nsError.code)"
                    if !chunk.isEmpty {
                        await progress.recordBytes(chunk.count)
                        do {
                            if let frame = try parser.feed(chunk).first {
                                let snapshot = await progress.snapshot()
                                return DesktopStreamProbeResult(
                                    statusCode: statusCode,
                                    responseSeconds: responseSeconds,
                                    jpeg: frame.jpeg,
                                    bytesRead: snapshot.bytesRead,
                                    error: errorDescription,
                                    timedOut: false
                                )
                            }
                        } catch let parserFailure as MarbleDesktopStreamParser.Failure {
                            errorDescription += "; parser \(parserFailure); \(desktopStreamHeaderSummary(chunk))"
                        } catch {
                            errorDescription += "; parser error; \(desktopStreamHeaderSummary(chunk))"
                        }
                    }
                    let snapshot = await progress.snapshot()
                    return DesktopStreamProbeResult(
                        statusCode: statusCode,
                        responseSeconds: responseSeconds,
                        jpeg: nil,
                        bytesRead: snapshot.bytesRead,
                        error: errorDescription,
                        timedOut: false
                    )
                }
            }
            group.addTask {
                try? await Task.sleep(for: .seconds(3))
                let snapshot = await progress.snapshot()
                return DesktopStreamProbeResult(
                    statusCode: snapshot.statusCode,
                    responseSeconds: snapshot.responseSeconds,
                    jpeg: nil,
                    bytesRead: snapshot.bytesRead,
                    error: nil,
                    timedOut: true
                )
            }
            let result = try await group.next()!
            group.cancelAll()
            return result
        }
        let elapsed = Date.now.timeIntervalSince(startedAt)
        let snapshot = await progress.snapshot()
        let responseSeconds = result.responseSeconds ?? snapshot.responseSeconds
        let responseTime = responseSeconds.map { String(format: "%.2f", $0) } ?? "none"
        let statusCode = result.statusCode ?? snapshot.statusCode
        let status = statusCode.map { String($0) } ?? "none"
        let bytesRead = max(result.bytesRead, snapshot.bytesRead)
        let expectedContentLength = snapshot.expectedContentLength.map { String($0) } ?? "unknown"
        let responsePath = snapshot.responsePath ?? "none"
        print(
            "Desktop stream probe: HTTP \(status), path \(responsePath), type \(snapshot.contentType ?? "none"), " +
                "encoding \(snapshot.contentEncoding ?? "none"), batch \(parserBatchSize), " +
                "length \(expectedContentLength), response \(responseTime)s, elapsed \(String(format: "%.2f", elapsed))s, " +
                "bytes \(bytesRead), error \(result.error ?? (result.timedOut ? "3-second deadline" : "none"))"
        )

        guard statusCode == 200 else {
            XCTFail("Desktop stream did not return HTTP 200: \(result.error ?? "no response").")
            return
        }
        guard !result.timedOut, let jpeg = result.jpeg else {
            XCTFail(
                "No complete frame within 3 seconds; bytes=\(bytesRead), response=\(responseTime)s, error=\(result.error ?? "none")."
            )
            return
        }
        let source = CGImageSourceCreateWithData(jpeg as CFData, nil)
        XCTAssertNotNil(source.flatMap { CGImageSourceCreateImageAtIndex($0, 0, nil) }, "The first frame was not a decodable JPEG.")
        XCTAssertLessThanOrEqual(elapsed, 3, "The first decodable frame arrived after the 3-second deadline.")
        #else
        throw XCTSkip("ImageIO is required to validate a live JPEG frame.")
        #endif
    }

    func testDesktopStatusDecodesUnavailableAndControlQueue() throws {
        let unavailable = try JSONDecoder().decode(
            MarbleDesktopStatus.self,
            from: Data(#"{"available":false,"holder":{"kind":null},"queue":[],"reason":"No desktop on this host"}"#.utf8)
        )
        XCTAssertFalse(unavailable.available)
        XCTAssertEqual(unavailable.reason, "No desktop on this host")
        XCTAssertNil(unavailable.holder)
        XCTAssertNil(unavailable.visibleHolder)
        XCTAssertTrue(unavailable.visibleQueue.isEmpty)

        let hiddenControls = MarbleDesktopStatus(
            available: false,
            holder: MarbleDesktopHolder(kind: "marble", marble: "lead", name: "Lead"),
            queue: [MarbleDesktopQueueItem(marble: "engineer", name: "Engineer")]
        )
        XCTAssertNil(hiddenControls.visibleHolder)
        XCTAssertTrue(hiddenControls.visibleQueue.isEmpty)

        let status = try JSONDecoder().decode(
            MarbleDesktopStatus.self,
            from: Data(#"{"available":true,"holder":{"kind":"marble","marble":"lead","name":"Lead"},"queue":[{"marble":"engineer","name":"Engineer"}],"needsUser":{"reason":"sign in","marble":"lead"}}"#.utf8)
        )
        XCTAssertEqual(status.holder?.marble, "lead")
        XCTAssertEqual(status.queue.map(\.name), ["Engineer"])
        XCTAssertEqual(status.needsUser?.reason, "sign in")
    }

    func testDesktopControlEventHolderWithMissingOrEmptyKindIsNormalizedAway() throws {
        let missingKind = try decodeEvent(
            #"{"sequence":4,"conversationId":"chat","taskId":"turn","kind":"desktop.control","data":{"holder":{"kind":null},"queue":[]}}"#
        )
        XCTAssertNil(MarbleDesktopHolder.normalized(missingKind.data.holder))

        let emptyKind = try decodeEvent(
            #"{"sequence":5,"conversationId":"chat","taskId":"turn","kind":"desktop.control","data":{"holder":{"kind":""},"queue":[]}}"#
        )
        XCTAssertNil(MarbleDesktopHolder.normalized(emptyKind.data.holder))
    }

    func testApprovalFlowDecodesHostSignInModesAndOnlyDesktopTakesControl() throws {
        let browserCredentials = try decodeApprovalPending(#"{"sequence":1,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"browser-credentials","callId":"call","tool":"glass.browser.fill_form","arguments":{},"category":"sign_in","rememberable":false,"signIn":{"kind":"browser","origin":"https://shopee.com.my","mode":"credentials","fields":[{"id":"username","label":"Username","secret":false}]}}}"#)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: browserCredentials), .browserSignIn)

        let browserApprove = try decodeApprovalPending(#"{"sequence":2,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"browser-approve","callId":"call","tool":"glass.browser.click","arguments":{},"category":"sign_in","rememberable":false,"signIn":{"kind":"browser","origin":"https://shopee.com.my","mode":"approve","fields":[{"id":"username","label":"Username","secret":false}]}}}"#)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: browserApprove), .browserApproval(origin: "https://shopee.com.my"))

        let browserLegacyCredentials = try decodeApprovalPending(#"{"sequence":3,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"browser-legacy","callId":"call","tool":"glass.browser.fill_form","arguments":{},"category":"sign_in","rememberable":false,"signIn":{"kind":"browser","origin":"https://example.com","fields":[{"id":"username","label":"Username","secret":false}]}}}"#)
        XCTAssertEqual(browserLegacyCredentials.signIn?.mode, .credentials)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: browserLegacyCredentials), .browserSignIn)

        let browserEmptyFields = try decodeApprovalPending(#"{"sequence":4,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"browser-empty","callId":"call","tool":"glass.browser.click","arguments":{},"category":"sign_in","rememberable":false,"signIn":{"kind":"browser","origin":"https://example.com","fields":[]}}}"#)
        XCTAssertEqual(browserEmptyFields.signIn?.mode, .approve)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: browserEmptyFields), .browserApproval(origin: "https://example.com"))

        let browserUnknownMode = try decodeApprovalPending(#"{"sequence":5,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"browser-unknown","callId":"call","tool":"glass.browser.fill_form","arguments":{},"category":"sign_in","signIn":{"kind":"browser","fields":[{"id":"username","label":"Username","secret":false}],"mode":"future"}}}"#)
        XCTAssertEqual(browserUnknownMode.signIn?.mode, .credentials)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: browserUnknownMode), .browserSignIn)

        let desktop = try decodeApprovalPending(#"{"sequence":6,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"desktop","callId":"call","tool":"glass.desktop.act","arguments":{},"category":"sign_in","signIn":{"kind":"desktop"}}}"#)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: desktop), .desktopSignIn)

        let signInWithoutMetadata = try decodeApprovalPending(#"{"sequence":7,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"ordinary-sign-in","callId":"call","tool":"glass.desktop.act","arguments":{},"category":"sign_in"}}"#)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: signInWithoutMetadata), .ordinary)

        let paymentWithoutMetadata = try decodeApprovalPending(#"{"sequence":8,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"payment","callId":"call","tool":"glass.browser.click","arguments":{},"category":"payment"}}"#)
        XCTAssertEqual(MarbleApprovalFlow.flow(for: paymentWithoutMetadata), .needsYou(.payment))

        let flows = [
            MarbleApprovalFlow.flow(for: browserCredentials),
            MarbleApprovalFlow.flow(for: browserApprove),
            MarbleApprovalFlow.flow(for: browserLegacyCredentials),
            MarbleApprovalFlow.flow(for: browserEmptyFields),
            MarbleApprovalFlow.flow(for: browserUnknownMode),
            MarbleApprovalFlow.flow(for: desktop),
            MarbleApprovalFlow.flow(for: signInWithoutMetadata),
            MarbleApprovalFlow.flow(for: paymentWithoutMetadata)
        ]
        XCTAssertEqual(flows.map(\.takesDesktopControl), [false, false, false, false, false, true, false, false])
    }

    func testDesktopAndBrowserStepEventsDecodeTheirContractFields() throws {
        let browser = try decodeEvent(#"{"sequence":1,"conversationId":"chat","taskId":"turn","kind":"browser.step","at":"2026-02-03T04:05:06Z","data":{"marble":"researcher","tool":"navigate","origin":"https://example.com","summary":"Opened example.com","thumbnailAttachmentId":"image-1"}}"#)
        let browserStep = try XCTUnwrap(MarbleDesktopActivity.from(browser))
        XCTAssertEqual(browserStep.kind, .browser)
        XCTAssertEqual(browserStep.origin, "https://example.com")
        XCTAssertEqual(browserStep.thumbnailAttachmentID, "image-1")
        XCTAssertEqual(browserStep.at, try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-02-03T04:05:06Z")))

        let desktop = try decodeEvent(#"{"sequence":2,"conversationId":"chat","taskId":"turn","kind":"desktop.step","data":{"marble":"lead","tool":"click","app":"Chromium","summary":"Opened order page"}}"#)
        let desktopStep = try XCTUnwrap(MarbleDesktopActivity.from(desktop))
        XCTAssertEqual(desktopStep.kind, .desktop)
        XCTAssertEqual(desktopStep.app, "Chromium")
        let receivedAt = Date(timeIntervalSince1970: 123)
        XCTAssertEqual(try XCTUnwrap(MarbleDesktopActivity.from(desktop, receivedAt: receivedAt)).at, receivedAt)
        XCTAssertNil(MarbleDesktopActivity.from(try decodeEvent(#"{"sequence":3,"conversationId":"chat","taskId":"turn","kind":"tool_start","data":{}}"#)))
    }

    func testSoloBrowserActivityGroupsStepsAndSettlesInPastTense() throws {
        let events = try [
            decodeEvent(#"{"sequence":1,"conversationId":"chat","taskId":"solo-turn","kind":"browser.step","at":"2026-02-03T04:05:06Z","data":{"marble":"researcher","tool":"navigate","origin":"https://example.com","summary":"Opened page"}}"#),
            decodeEvent(#"{"sequence":2,"conversationId":"chat","taskId":"solo-turn","kind":"browser.step","at":"2026-02-03T04:05:07Z","data":{"marble":"researcher","tool":"find","origin":"https://example.com","summary":"Found the price"}}"#),
            decodeEvent(#"{"sequence":3,"conversationId":"chat","taskId":"solo-turn","kind":"browser.step","at":"2026-02-03T04:05:08Z","data":{"marble":"researcher","tool":"extract","origin":"https://example.com","summary":"Read the page"}}"#)
        ]
        let activities = events.compactMap { MarbleDesktopActivity.from($0) }
        let running = MarbleTask(
            id: "solo-turn", conversationId: "chat", status: "running",
            owner: "Researcher", prompt: "research", at: 1_700_000_000_000, marbleId: "researcher"
        )
        let settled = MarbleTask(
            id: "solo-turn", conversationId: "chat", status: "completed",
            owner: "Researcher", prompt: "research", at: 1_700_000_000_000, marbleId: "researcher"
        )
        let live = MarbleDesktopActivitySummary.groups(activities: activities, tasks: [running])
        let done = MarbleDesktopActivitySummary.groups(activities: activities, tasks: [settled])
        XCTAssertEqual(live.count, 1)
        XCTAssertEqual(live.first?.statusLine(name: "Researcher"), "Researcher is browsing · 3 steps")
        XCTAssertEqual(done.first?.statusLine(name: "Researcher"), "Researcher browsed · 3 steps")
    }

    func testDesktopControlEventDecodesHolderQueueAndNeedsUser() throws {
        let event = try decodeEvent(#"{"sequence":4,"conversationId":"chat","taskId":"turn","kind":"desktop.control","data":{"holder":{"kind":"user","name":"You"},"queue":[{"marble":"engineer","name":"Engineer"}],"needsUser":{"reason":"sign in","marble":"lead"}}}"#)
        XCTAssertEqual(event.data.holder?.kind, "user")
        XCTAssertEqual(event.data.queue?.first?.name, "Engineer")
        XCTAssertEqual(event.data.needsUser?.reason, "sign in")
    }

    func testAutonomyDefaultsMissingKeysAndLocksSignInAndPaymentOn() throws {
        let defaults = try JSONDecoder().decode(MarbleAutonomy.self, from: Data("{}".utf8))
        XCTAssertTrue(defaults.signIn)
        XCTAssertTrue(defaults.payment)
        XCTAssertTrue(defaults.sendAsUser)
        XCTAssertTrue(defaults.delete)
        XCTAssertTrue(defaults.irreversible)
        XCTAssertFalse(defaults.askBeforeEverything)

        let attemptedUnlock = try JSONDecoder().decode(
            MarbleAutonomy.self,
            from: Data(#"{"signIn":false,"payment":false,"delete":false}"#.utf8)
        )
        XCTAssertTrue(attemptedUnlock.signIn)
        XCTAssertTrue(attemptedUnlock.payment)
        XCTAssertFalse(attemptedUnlock.delete)
        XCTAssertTrue(attemptedUnlock.sendAsUser)
    }

    func testCapabilityTogglesAddAndRemoveOneNativeSwitchWithoutChangingAllowed() throws {
        let computer = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "computer" })
        let browse = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "browse" })
        let websiteActions = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "website-actions" })
        var tools = MarbleAgentCard.Tools(
            native: ["web_fetch", "custom.tool"],
            allowed: ["glass.workspace.read"]
        )
        let originalNative = tools.native
        let originalAllowed = tools.allowed

        for group in [computer, browse, websiteActions] {
            XCTAssertFalse(MarbleAgentTools.accessGroupEnabled(group, native: tools.native))
            tools.native = MarbleAgentTools.nativeTools(tools.native, group: group, enabled: true)
            XCTAssertEqual(tools.native, originalNative + [group.switchID])
            XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(group, native: tools.native))
            XCTAssertEqual(tools.allowed, originalAllowed)

            tools.native = MarbleAgentTools.nativeTools(tools.native, group: group, enabled: false)
            XCTAssertEqual(tools.native, originalNative)
            XCTAssertFalse(MarbleAgentTools.accessGroupEnabled(group, native: tools.native))
            XCTAssertEqual(tools.allowed, originalAllowed)
        }
    }

    func testComputerSwitchDefaultsOnlyForUnconfiguredLead() throws {
        let computer = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "computer" })
        let missing = try JSONDecoder().decode(MarbleAgentCard.Tools.self, from: Data(#"{"allowed":[]}"#.utf8))
        let leadDefaults = MarbleAgentTools.nativeWithDefaults(
            missing.native, configured: missing.nativeConfigured, marbleId: "lead"
        )
        XCTAssertEqual(leadDefaults, [computer.switchID])
        XCTAssertEqual(MarbleAgentTools.nativeWithDefaults(
            missing.native, configured: missing.nativeConfigured, marbleId: "researcher"
        ), [])

        let explicitEmpty = try JSONDecoder().decode(MarbleAgentCard.Tools.self, from: Data(#"{"native":[]}"#.utf8))
        XCTAssertTrue(explicitEmpty.nativeConfigured)
        XCTAssertEqual(MarbleAgentTools.nativeWithDefaults(
            explicitEmpty.native, configured: explicitEmpty.nativeConfigured, marbleId: "lead"
        ), [])
    }

    func testLegacyBrowserShowsBothGroupsAndSplitsOnChange() throws {
        let browse = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "browse" })
        let websiteActions = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "website-actions" })
        let legacy = try JSONDecoder().decode(
            MarbleAgentCard.Tools.self,
            from: Data(#"{"native":["web_fetch","browser"]}"#.utf8)
        )
        XCTAssertEqual(legacy.native, ["web_fetch", "browser"])
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(browse, native: legacy.native))
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(websiteActions, native: legacy.native))

        let readDisabled = MarbleAgentTools.nativeTools(legacy.native, group: browse, enabled: false)
        XCTAssertEqual(readDisabled, ["web_fetch", "browser_act"])
        XCTAssertFalse(MarbleAgentTools.accessGroupEnabled(browse, native: readDisabled))
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(websiteActions, native: readDisabled))

        let actChanged = MarbleAgentTools.nativeTools(legacy.native, group: websiteActions, enabled: true)
        XCTAssertEqual(actChanged, ["web_fetch", "browser_read", "browser_act"])
        XCTAssertFalse(actChanged.contains("browser"))
    }

    func testLegacyBrowserSurvivesUnrelatedAutonomySave() throws {
        var shopper = try JSONDecoder().decode(
            MarbleAgentCard.self,
            from: Data(#"{"voice":"","model":"","whenToSpeak":"relevant","tools":{"native":["browser"],"allowed":[]},"inEveryone":false}"#.utf8)
        )
        let browse = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "browse" })
        let websiteActions = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "website-actions" })
        XCTAssertEqual(shopper.tools.native, ["browser"])
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(browse, native: shopper.tools.native))
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(websiteActions, native: shopper.tools.native))

        shopper.autonomy = MarbleAutonomy(sendAsUser: false)
        let saved = try JSONDecoder().decode(MarbleAgentCard.self, from: JSONEncoder().encode(shopper))

        XCTAssertEqual(saved.tools.native, ["browser"])
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(browse, native: saved.tools.native))
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(websiteActions, native: saved.tools.native))
        XCTAssertFalse(saved.autonomySettings.sendAsUser)
    }

    func testRetiredNativeIDsAreStrippedAndSwitchIDsKept() throws {
        let retained = ["browser_read", "browser_act", "desktop_control", "browser", "web_fetch", "desktop_future"]
        let filtered = MarbleAgentTools.filteredNativeTools(
            Array(MarbleAgentTools.retiredNativeToolIDs) + retained
        )
        XCTAssertEqual(filtered, retained)

        let card = try JSONDecoder().decode(
            MarbleAgentCard.Tools.self,
            from: Data(#"{"native":["desktop_status","desktop_screenshot","desktop_observe","desktop_act","desktop_input","desktop_launch_app","desktop_clipboard","desktop_windows","desktop_files","desktop_wait","desktop_record","desktop","browser_read","browser_act","desktop_control","browser"],"allowed":["glass.browser.navigate","glass.desktop.act","glass.workspace.read"]}"#.utf8)
        )
        XCTAssertEqual(card.native, ["browser_read", "browser_act", "desktop_control", "browser"])
        XCTAssertEqual(card.allowed, ["glass.workspace.read"])
        let encoded = String(data: try JSONEncoder().encode(card), encoding: .utf8)
        XCTAssertFalse(try XCTUnwrap(encoded).contains("glass.browser."))
        XCTAssertFalse(try XCTUnwrap(encoded).contains("glass.desktop."))
    }

    func testNativeAllDoesNotGainCapabilitySwitches() throws {
        let allLegacyTools = try JSONDecoder().decode(
            MarbleAgentCard.Tools.self, from: Data(#"{"native":true}"#.utf8)
        )
        XCTAssertEqual(allLegacyTools.native, MarbleAgentTools.nativeChoices.map(\.1))
        XCTAssertTrue(allLegacyTools.nativeConfigured)
        XCTAssertTrue(MarbleAgentTools.accessSwitchIDs.isDisjoint(with: Set(allLegacyTools.native)))
        XCTAssertEqual(allLegacyTools.allowed, [])
    }

    func testApprovalCategoryAndAgentAutonomyDecodeIntoSharedTypes() throws {
        let approval = try JSONDecoder().decode(
            MarbleApproval.self,
            from: Data(#"{"requestId":"approval","callId":"call","tool":"glass.desktop.act","arguments":{},"category":"sign_in","detail":"Shopee"}"#.utf8)
        )
        XCTAssertEqual(approval.category, .signIn)
        XCTAssertEqual(approval.detail, "Shopee")

        let card = try JSONDecoder().decode(
            MarbleAgentCard.self,
            from: Data(#"{"voice":"","model":"","whenToSpeak":"relevant","tools":{"native":[],"allowed":[]},"autonomy":{"signIn":false,"payment":false,"sendAsUser":false,"delete":false,"irreversible":false,"askBeforeEverything":true},"inEveryone":false}"#.utf8)
        )
        XCTAssertNotNil(card.autonomy)
        XCTAssertTrue(card.autonomySettings.signIn)
        XCTAssertTrue(card.autonomySettings.payment)
        XCTAssertFalse(card.autonomySettings.sendAsUser)
        XCTAssertFalse(card.autonomySettings.delete)
        XCTAssertFalse(card.autonomySettings.irreversible)
        XCTAssertTrue(card.autonomySettings.askBeforeEverything)
    }

    func testBrowserSignInApprovalDecodesAndBuildsOnlyTransientCredentialsBody() throws {
        let approval = try JSONDecoder().decode(
            MarbleApproval.self,
            from: Data(#"{"requestId":"approval","callId":"call","tool":"browser","arguments":{},"category":"sign_in","signIn":{"kind":"browser","origin":"https://shop.example","fields":[{"id":"email","label":"Username","secret":false},{"id":"otp","label":"Verification code","secret":true}]}}"#.utf8)
        )
        XCTAssertEqual(approval.signIn?.kind, "browser")
        XCTAssertEqual(approval.signIn?.origin, "https://shop.example")
        XCTAssertEqual(approval.signIn?.fields, [
            MarbleApprovalSignIn.Field(id: "email", label: "Username", secret: false),
            MarbleApprovalSignIn.Field(id: "otp", label: "Verification code", secret: true)
        ])
        XCTAssertTrue(approval.rememberable)

        let malformed = try JSONDecoder().decode(
            MarbleApproval.self,
            from: Data(#"{"requestId":"old","callId":"call","tool":"browser","arguments":{},"signIn":{"kind":"browser","fields":"invalid"}}"#.utf8)
        )
        XCTAssertEqual(malformed.signIn?.kind, "browser")
        XCTAssertEqual(malformed.signIn?.fields, [])

        let body = MarbleApprovalDecisionBody(
            remember: true,
            credentials: ["email": "person@example.com", "otp": "123456"]
        )
        let encoded = try XCTUnwrap(
            JSONSerialization.jsonObject(with: JSONEncoder().encode(body)) as? [String: Any]
        )
        XCTAssertEqual(encoded["remember"] as? Bool, true)
        XCTAssertEqual(encoded["credentials"] as? [String: String], ["email": "person@example.com", "otp": "123456"])

        let credentialsOnly = MarbleApprovalDecisionBody(credentials: ["email": "person@example.com"])
        let credentialsOnlyBody = try XCTUnwrap(
            JSONSerialization.jsonObject(with: JSONEncoder().encode(credentialsOnly)) as? [String: Any]
        )
        XCTAssertNil(credentialsOnlyBody["remember"])
        XCTAssertEqual(credentialsOnlyBody["credentials"] as? [String: String], ["email": "person@example.com"])
    }

    func testRememberableDefaultsTrueAndCanBeDisabled() throws {
        let missing = try JSONDecoder().decode(
            MarbleApproval.self,
            from: Data(#"{"requestId":"default","callId":"call","tool":"tool","arguments":{}}"#.utf8)
        )
        let disabled = try JSONDecoder().decode(
            MarbleApproval.self,
            from: Data(#"{"requestId":"no-remember","callId":"call","tool":"tool","arguments":{},"rememberable":false}"#.utf8)
        )
        XCTAssertTrue(missing.rememberable)
        XCTAssertFalse(disabled.rememberable)
    }

    func testNeedsYouActionsAndDestructiveRolesByCategory() {
        XCTAssertEqual(MarbleNeedsYouPresentation.actions(category: .signIn, detail: "Shopee"),
                       MarbleNeedsYouActions(main: "Sign in", secondary: "Not now", mainIsDestructive: false))
        XCTAssertEqual(MarbleNeedsYouPresentation.actions(category: .payment, detail: "RM 42.90 at Grab"),
                       MarbleNeedsYouActions(main: "Pay RM 42.90", secondary: "Cancel", mainIsDestructive: false))
        XCTAssertEqual(MarbleNeedsYouPresentation.actions(category: .sendAsUser, detail: "the message"),
                       MarbleNeedsYouActions(main: "Send", secondary: "Don’t send", mainIsDestructive: false))
        XCTAssertTrue(MarbleNeedsYouPresentation.actions(category: .delete, detail: "the order").mainIsDestructive)
        XCTAssertTrue(MarbleNeedsYouPresentation.actions(category: .irreversible, detail: "change").mainIsDestructive)
    }

    func testNeedsYouCardAndLiveActivityCopyUsesCategoryAndDetail() {
        let guidance = "Ask the person to sign in; never type a chat-supplied password or code."
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(
                category: .signIn,
                detail: guidance,
                origin: "https://the-internet.herokuapp.com"
            ),
            "I need you to sign in to the-internet.herokuapp.com."
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .signIn, detail: guidance),
            "I need you to sign in."
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .payment, detail: "RM 42.90 at Grab"),
            "Ready to pay RM 42.90 at Grab — confirm?"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .sendAsUser, detail: "to Alex"),
            "Ready to send to Alex as you — confirm?"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .delete, detail: "the order"),
            "Ready to delete the order — confirm?"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .irreversible, detail: "this change"),
            "Ready to make this change — confirm?"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.liveActivityReason(
                category: .signIn,
                detail: guidance,
                origin: "https://the-internet.herokuapp.com"
            ),
            "sign in to the-internet.herokuapp.com"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.liveActivityReason(category: .signIn, detail: guidance),
            "sign in"
        )
    }

    func testNeedsYouResolvedNotesQueueAndHandoffCopy() {
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .signIn,
            detail: "Ask the person to sign in; never type a chat-supplied password or code.",
            approved: true,
            time: "9:12 PM",
            origin: "https://the-internet.herokuapp.com"
        ), "You signed in to the-internet.herokuapp.com · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .payment, detail: "RM 42.90 at Grab", approved: false, time: "9:12 PM"
        ), "You declined RM 42.90 at Grab · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.queueLine(name: "Engineer"),
                       "Engineer is waiting for the computer")
        XCTAssertEqual(MarbleNeedsYouPresentation.handoffLine(
            from: "Researcher", instruction: "check the order page"
        ), "Researcher asked Lead to check the order page")
    }

    func testThumbnailRefreshRequiresVisibleActiveApp() {
        XCTAssertTrue(MarbleNeedsYouPresentation.shouldRefreshThumbnail(isVisible: true, appIsActive: true))
        XCTAssertFalse(MarbleNeedsYouPresentation.shouldRefreshThumbnail(isVisible: false, appIsActive: true))
        XCTAssertFalse(MarbleNeedsYouPresentation.shouldRefreshThumbnail(isVisible: true, appIsActive: false))
    }

    func testNeedsYouDeepLinkUsesHostNamesAndAcceptsLegacyNames() throws {
        let url = try XCTUnwrap(MarbleNeedsYouLink.url(
            conversationId: "chat / 1", approvalId: "approval?2"
        ))
        XCTAssertEqual(
            URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.map(\.name),
            ["conversation", "card"]
        )
        XCTAssertEqual(MarbleNeedsYouLink.target(from: url), MarbleNeedsYouTarget(
            conversationId: "chat / 1", approvalId: "approval?2"
        ))
        let hostURL = try XCTUnwrap(URL(string:
            "glassmarble://needs-you?conversation=chat-18eea5459833ab00-26d&card=approval-1a24b0c939f-5"
        ))
        XCTAssertEqual(MarbleNeedsYouLink.target(from: hostURL), MarbleNeedsYouTarget(
            conversationId: "chat-18eea5459833ab00-26d", approvalId: "approval-1a24b0c939f-5"
        ))
        let legacyURL = try XCTUnwrap(URL(string:
            "glassmarble://needs-you?conversationId=old-chat&approvalId=old-approval"
        ))
        XCTAssertEqual(MarbleNeedsYouLink.target(from: legacyURL), MarbleNeedsYouTarget(
            conversationId: "old-chat", approvalId: "old-approval"
        ))
        XCTAssertNil(MarbleNeedsYouLink.target(from: URL(string: "https://example.com")!))
    }

    private func decodeEvent(_ json: String) throws -> MarbleEvent {
        try JSONDecoder().decode(MarbleEvent.self, from: Data(json.utf8))
    }

    private func decodeApprovalPending(_ json: String) throws -> MarbleApproval {
        let event = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any])
        let data = try XCTUnwrap(event["data"] as? [String: Any])
        return try JSONDecoder().decode(
            MarbleApproval.self,
            from: JSONSerialization.data(withJSONObject: data)
        )
    }
}
