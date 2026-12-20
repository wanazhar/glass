import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
#if canImport(ImageIO)
import ImageIO
#endif
import XCTest
@testable import MarbleCore

private struct DesktopStreamProbeResult: Sendable {
    var jpeg: Data?
    var error: String?
    var elapsed: TimeInterval
    var timedOut: Bool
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
        XCTAssertEqual(mapper.inputs(touchCount: 1, phase: .began, x: 0.2, y: 0.3), [])
        XCTAssertEqual(mapper.inputs(touchCount: 1, phase: .changed, x: 0.201, y: 0.301), [])
        XCTAssertEqual(mapper.inputs(touchCount: 1, phase: .changed, x: 0.4, y: 0.5), [
            .button(x: 0.2, y: 0.3, button: .left, pressed: true),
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

    func testStreamPartAssemblerFlushesJPEGPartsAndSkipsHeartbeats() throws {
        let jpeg = Data([0xff, 0xd8, 0x01, 0xff, 0xd9])
        var assembler = MarbleDesktopStreamPartAssembler()
        XCTAssertTrue(try assembler.consume(.response(contentType: "image/jpeg")).isEmpty)
        XCTAssertTrue(try assembler.consume(.data(jpeg.prefix(2))).isEmpty)
        XCTAssertTrue(try assembler.consume(.data(jpeg.dropFirst(2))).isEmpty)
        XCTAssertEqual(
            try assembler.consume(.response(contentType: "text/plain")),
            [MarbleDesktopFrame(jpeg: jpeg, sequence: 0)]
        )

        XCTAssertTrue(try assembler.consume(.data(Data("heartbeat".utf8))).isEmpty)
        XCTAssertTrue(try assembler.consume(.response(contentType: "image/jpeg")).isEmpty)
        XCTAssertTrue(try assembler.consume(.data(Data())).isEmpty)
        XCTAssertTrue(try assembler.consume(.completed).isEmpty)
    }

    func testStreamPartAssemblerFallsBackToMultipartBoundaries() throws {
        let jpeg = Data("JPEG".utf8)
        var part = Data("--glassframe\r\nContent-Type: image/jpeg\r\nContent-Length: \(jpeg.count)\r\n\r\n".utf8)
        part.append(jpeg)
        part.append(Data("\r\n--glassframe\r\nContent-Length: 0\r\nX-Glass-Heartbeat: 1\r\n\r\n\r\n".utf8))
        var assembler = MarbleDesktopStreamPartAssembler()
        XCTAssertTrue(try assembler.consume(.response(contentType: "multipart/x-mixed-replace; boundary=glassframe")).isEmpty)
        XCTAssertTrue(try assembler.consume(.data(part.prefix(12))).isEmpty)
        XCTAssertEqual(
            try assembler.consume(.data(part.dropFirst(12))),
            [MarbleDesktopFrame(jpeg: jpeg, sequence: 0)]
        )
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
        let startedAt = Date.now
        let reader = MarbleDesktopStreamReader(configuration: .ephemeral)
        let result = await withTaskGroup(of: DesktopStreamProbeResult.self) { group in
            group.addTask {
                do {
                    let stream = try await reader.open(request)
                    for try await frame in stream {
                        return DesktopStreamProbeResult(
                            jpeg: frame.jpeg,
                            error: nil,
                            elapsed: Date.now.timeIntervalSince(startedAt),
                            timedOut: false
                        )
                    }
                    return DesktopStreamProbeResult(
                        jpeg: nil,
                        error: "stream ended before a frame",
                        elapsed: Date.now.timeIntervalSince(startedAt),
                        timedOut: false
                    )
                } catch {
                    let nsError = error as NSError
                    return DesktopStreamProbeResult(
                        jpeg: nil,
                        error: "\(nsError.domain) \(nsError.code)",
                        elapsed: Date.now.timeIntervalSince(startedAt),
                        timedOut: false
                    )
                }
            }
            group.addTask {
                try? await Task.sleep(for: .seconds(3))
                return DesktopStreamProbeResult(
                    jpeg: nil,
                    error: "3-second deadline",
                    elapsed: Date.now.timeIntervalSince(startedAt),
                    timedOut: true
                )
            }
            let result = await group.next()!
            group.cancelAll()
            return result
        }
        print(
            "Desktop stream reader probe: \(result.error ?? "frame received"), " +
                "bytes \(result.jpeg?.count ?? 0), elapsed \(String(format: "%.2f", result.elapsed))s"
        )
        guard !result.timedOut, let jpeg = result.jpeg else {
            XCTFail(
                "No decodable frame within 3 seconds: \(result.error ?? "no frame")."
            )
            return
        }
        let source = CGImageSourceCreateWithData(jpeg as CFData, nil)
        XCTAssertNotNil(source.flatMap { CGImageSourceCreateImageAtIndex($0, 0, nil) }, "The first frame was not a decodable JPEG.")
        XCTAssertLessThanOrEqual(result.elapsed, 3, "The first decodable frame arrived after the 3-second deadline.")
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

    func testApprovalEventsDecodeSeparateOwnerAndNotificationDetails() throws {
        let approval = try decodeApprovalPending(#"{"sequence":9,"conversationId":"chat","taskId":"turn","kind":"approval_pending","data":{"requestId":"desktop-delete","callId":"call","tool":"glass.desktop.input","arguments":{},"category":"delete","detail":"run a destructive command in Terminal: rm -rf ~","notificationDetail":"type text in Terminal"}}"#)
        XCTAssertEqual(approval.detail, "run a destructive command in Terminal: rm -rf ~")
        XCTAssertEqual(approval.notificationDetail, "type text in Terminal")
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

    func testAutonomyDefaultsMissingKeysAndLocksOwnerOnlyActionsOn() throws {
        let defaults = try JSONDecoder().decode(MarbleAutonomy.self, from: Data("{}".utf8))
        XCTAssertTrue(defaults.signIn)
        XCTAssertTrue(defaults.payment)
        XCTAssertTrue(defaults.sendAsUser)
        XCTAssertTrue(defaults.delete)
        XCTAssertTrue(defaults.irreversible)
        XCTAssertFalse(defaults.askBeforeEverything)

        let attemptedUnlock = try JSONDecoder().decode(
            MarbleAutonomy.self,
            from: Data(#"{"signIn":false,"payment":false,"sendAsUser":false,"delete":false}"#.utf8)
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

    func testAccessGroupCardUpdateSplitsLegacyBrowserOnlyWhenEdited() throws {
        let browse = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "browse" })
        let computer = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "computer" })
        var original = MarbleAgentCard()
        original.voice = "steady"
        original.tools.native = ["browser", "web_fetch", "bash"]

        let browserEdited = MarbleAgentTools.applyingAccessGroup(browse, enabled: false, to: original)
        XCTAssertEqual(browserEdited.tools.native, ["web_fetch", "bash", "browser_act"])
        XCTAssertTrue(browserEdited.tools.nativeConfigured)
        XCTAssertEqual(browserEdited.voice, "steady")
        XCTAssertEqual(original.tools.native, ["browser", "web_fetch", "bash"])

        let computerEdited = MarbleAgentTools.applyingAccessGroup(computer, enabled: true, to: original)
        XCTAssertEqual(computerEdited.tools.native, ["browser", "web_fetch", "bash", "desktop_control"])
        XCTAssertTrue(computerEdited.tools.nativeConfigured)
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

        shopper.autonomy = MarbleAutonomy(delete: false)
        let saved = try JSONDecoder().decode(MarbleAgentCard.self, from: JSONEncoder().encode(shopper))

        XCTAssertEqual(saved.tools.native, ["browser"])
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(browse, native: saved.tools.native))
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(websiteActions, native: saved.tools.native))
        XCTAssertTrue(saved.autonomySettings.sendAsUser)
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
        XCTAssertTrue(card.autonomySettings.sendAsUser)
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
            grantMode: .always,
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

    func testToolDetailsDecodesAndRoundTripsOptionalFailureMetadata() throws {
        let failed = try JSONDecoder().decode(
            MarbleToolDetails.self,
            from: Data(#"{"command":"browser","output":"login failed","elapsedMs":42,"status":"failed","callId":"call-1"}"#.utf8)
        )
        XCTAssertEqual(failed.status, "failed")
        XCTAssertEqual(failed.callId, "call-1")
        XCTAssertEqual(try JSONDecoder().decode(
            MarbleToolDetails.self,
            from: JSONEncoder().encode(failed)
        ), failed)

        let legacy = try JSONDecoder().decode(
            MarbleToolDetails.self,
            from: Data(#"{"command":"browser","output":"result","elapsedMs":12}"#.utf8)
        )
        XCTAssertNil(legacy.status)
        XCTAssertNil(legacy.callId)
        XCTAssertEqual(try JSONDecoder().decode(
            MarbleToolDetails.self,
            from: JSONEncoder().encode(legacy)
        ), legacy)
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

    func testSignInFailureMatchesCallIdAndToolTimestamp() {
        let decidedAt = Date(timeIntervalSince1970: 1_700_000_000)
        let decidedAtMs: UInt64 = 1_700_000_000_000
        let approval = signInApproval()
        let callMatched = toolEntry(
            conversationId: "chat",
            toolLabel: "another_tool",
            at: decidedAtMs - 10_000,
            status: "failed",
            callId: approval.callId
        )
        XCTAssertTrue(MarbleNeedsYouPresentation.signInFailed(
            approval: approval, decidedAt: decidedAt, entries: [callMatched]
        ))

        let toolAndTimeMatched = toolEntry(
            conversationId: "chat",
            toolLabel: approval.tool,
            at: decidedAtMs - 1_000,
            status: "failed"
        )
        XCTAssertTrue(MarbleNeedsYouPresentation.signInFailed(
            approval: approval, decidedAt: decidedAt, entries: [toolAndTimeMatched]
        ))

        let mismatchedCallId = toolEntry(
            conversationId: "chat",
            toolLabel: approval.tool,
            at: decidedAtMs,
            status: "failed",
            callId: "other-call"
        )
        XCTAssertFalse(MarbleNeedsYouPresentation.signInFailed(
            approval: approval, decidedAt: decidedAt, entries: [mismatchedCallId]
        ))
    }

    func testSignInFailureIgnoresOldOtherConversationAndSuccessfulToolRows() {
        let decidedAt = Date(timeIntervalSince1970: 1_700_000_000)
        let decidedAtMs: UInt64 = 1_700_000_000_000
        let approval = signInApproval()
        let oldFailure = toolEntry(
            conversationId: "chat",
            toolLabel: approval.tool,
            at: decidedAtMs - 2_001,
            status: "failed"
        )
        let otherConversation = toolEntry(
            conversationId: "other-chat",
            toolLabel: "another_tool",
            at: decidedAtMs,
            status: "failed",
            callId: approval.callId
        )
        let successfulCall = toolEntry(
            conversationId: "chat",
            toolLabel: "another_tool",
            at: decidedAtMs,
            status: "ok",
            callId: approval.callId
        )
        for entry in [oldFailure, otherConversation, successfulCall] {
            XCTAssertFalse(MarbleNeedsYouPresentation.signInFailed(
                approval: approval, decidedAt: decidedAt, entries: [entry]
            ))
        }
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
            MarbleNeedsYouPresentation.sentence(category: .payment, detail: "pay RM 42.90 at Grab"),
            "Ready to pay RM 42.90 at Grab — confirm?"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .sendAsUser, detail: "send a message to Alex"),
            "Ready to send a message to Alex — confirm?"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .delete, detail: "delete this element on the page"),
            "Ready to delete this element on the page — confirm?"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .irreversible, detail: "make this irreversible change"),
            "Ready to make this irreversible change — confirm?"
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
        XCTAssertEqual(
            MarbleNeedsYouPresentation.liveActivityReason(category: .delete, detail: "delete this element on the page"),
            "delete this element on the page"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.liveActivityReason(category: .payment, detail: "pay RM 42.90"),
            "pay RM 42.90"
        )
        XCTAssertEqual(
            MarbleNeedsYouPresentation.liveActivityReason(category: .delete, detail: nil),
            "delete an item"
        )
    }

    func testNeedsYouResolvedNotesQueueAndHandoffCopy() {
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .signIn,
            detail: "Ask the person to sign in; never type a chat-supplied password or code.",
            approved: true,
            time: "9:12 PM",
            origin: "https://the-internet.herokuapp.com"
        ), "You allowed sign-in to the-internet.herokuapp.com · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .signIn,
            detail: "Ask the person to sign in; never type a chat-supplied password or code.",
            approved: true,
            time: "9:12 PM"
        ), "You allowed sign-in · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .signIn,
            detail: "Ask the person to sign in; never type a chat-supplied password or code.",
            approved: true,
            time: "9:12 PM",
            origin: "https://the-internet.herokuapp.com",
            failed: true
        ), "Sign-in to the-internet.herokuapp.com didn't go through · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .signIn,
            detail: "Ask the person to sign in; never type a chat-supplied password or code.",
            approved: true,
            time: "9:12 PM",
            failed: true
        ), "Sign-in didn't go through · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .signIn,
            detail: "Ask the person to sign in; never type a chat-supplied password or code.",
            approved: false,
            time: "9:12 PM",
            origin: "https://the-internet.herokuapp.com"
        ), "You declined sign-in to the-internet.herokuapp.com · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .payment,
            detail: "pay RM 42.90 at Grab",
            approved: true,
            time: "9:12 PM"
        ), "You paid RM 42.90 · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .payment, detail: "make this payment", approved: true, time: "9:12 PM"
        ), "You confirmed the payment · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .sendAsUser, detail: "send a message to Alex", approved: true, time: "9:12 PM"
        ), "You sent a message to Alex · 9:12 PM")
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .delete, detail: "delete the order", approved: true, time: "9:12 PM"
        ), "You deleted the order · 9:12 PM")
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
        let threadURL = try XCTUnwrap(MarbleNeedsYouLink.url(
            conversationId: "chat", approvalId: "approval", threadId: "thread 1"
        ))
        XCTAssertEqual(MarbleNeedsYouLink.target(from: threadURL), MarbleNeedsYouTarget(
            conversationId: "chat", approvalId: "approval", threadId: "thread 1"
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

    private func signInApproval() -> MarbleApproval {
        MarbleApproval(
            requestId: "approval",
            callId: "call-1",
            tool: "browser",
            arguments: .object([:]),
            conversationId: "chat"
        )
    }

    private func toolEntry(
        conversationId: String,
        toolLabel: String,
        at: UInt64,
        status: String,
        callId: String? = nil
    ) -> MarbleEntry {
        var entry = MarbleEntry(
            conversationId: conversationId,
            kind: "tool",
            text: "\(toolLabel) · result",
            taskId: "task",
            at: at
        )
        entry.toolDetails = MarbleToolDetails(
            command: toolLabel,
            output: "",
            elapsedMs: nil,
            status: status,
            callId: callId
        )
        return entry
    }
}
