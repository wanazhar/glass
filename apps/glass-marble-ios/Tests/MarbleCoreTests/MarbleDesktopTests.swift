import Foundation
import XCTest
@testable import MarbleCore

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

    func testStreamParserHandlesChunkedFramesAndHeartbeats() throws {
        var parser = MarbleDesktopStreamParser()
        let frame = Data("--glassframe\r\nContent-Length: 4\r\nX-Frame-Seq: 7\r\nX-Frame-Age-Ms: 3\r\n\r\nJPEG\r\n".utf8)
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

    func testDesktopStatusDecodesUnavailableAndControlQueue() throws {
        let unavailable = try JSONDecoder().decode(
            MarbleDesktopStatus.self,
            from: Data(#"{"available":false,"reason":"No desktop on this host"}"#.utf8)
        )
        XCTAssertFalse(unavailable.available)
        XCTAssertEqual(unavailable.reason, "No desktop on this host")

        let status = try JSONDecoder().decode(
            MarbleDesktopStatus.self,
            from: Data(#"{"available":true,"holder":{"kind":"marble","marble":"lead","name":"Lead"},"queue":[{"marble":"engineer","name":"Engineer"}],"needsUser":{"reason":"sign in","marble":"lead"}}"#.utf8)
        )
        XCTAssertEqual(status.holder?.marble, "lead")
        XCTAssertEqual(status.queue.map(\.name), ["Engineer"])
        XCTAssertEqual(status.needsUser?.reason, "sign in")
    }

    func testDesktopAndBrowserStepEventsDecodeTheirContractFields() throws {
        let browser = try decodeEvent(#"{"sequence":1,"conversationId":"chat","taskId":"turn","kind":"browser.step","data":{"marble":"researcher","tool":"navigate","origin":"https://example.com","summary":"Opened example.com","thumbnailAttachmentId":"image-1"}}"#)
        let browserStep = try XCTUnwrap(MarbleDesktopActivity.from(browser))
        XCTAssertEqual(browserStep.kind, .browser)
        XCTAssertEqual(browserStep.origin, "https://example.com")
        XCTAssertEqual(browserStep.thumbnailAttachmentID, "image-1")

        let desktop = try decodeEvent(#"{"sequence":2,"conversationId":"chat","taskId":"turn","kind":"desktop.step","data":{"marble":"lead","tool":"click","app":"Chromium","summary":"Opened order page"}}"#)
        let desktopStep = try XCTUnwrap(MarbleDesktopActivity.from(desktop))
        XCTAssertEqual(desktopStep.kind, .desktop)
        XCTAssertEqual(desktopStep.app, "Chromium")
        XCTAssertNil(MarbleDesktopActivity.from(try decodeEvent(#"{"sequence":3,"conversationId":"chat","taskId":"turn","kind":"tool_start","data":{}}"#)))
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

    func testComputerAccessUsesHostDesktopToolNamesAndLeadDefault() throws {
        XCTAssertTrue(MarbleAgentTools.computerAccessEnabled(native: [], configured: false, marbleId: "lead"))
        XCTAssertFalse(MarbleAgentTools.computerAccessEnabled(native: [], configured: false, marbleId: "researcher"))
        XCTAssertFalse(MarbleAgentTools.computerAccessEnabled(native: [], configured: true, marbleId: "lead"))

        let enabled = MarbleAgentTools.nativeTools(["web_fetch"], computerAccess: true)
        XCTAssertEqual(enabled.first, "web_fetch")
        XCTAssertTrue(Set(MarbleAgentTools.computerToolIDs).isSubset(of: Set(enabled)))
        XCTAssertFalse(enabled.contains("desktop"))
        XCTAssertEqual(MarbleAgentTools.nativeTools(enabled, computerAccess: false), ["web_fetch"])
    }

    func testLegacyAllToolsExpandsComputerGroupAndExplicitEmptyIsOff() throws {
        let legacy = try JSONDecoder().decode(
            MarbleAgentCard.Tools.self,
            from: Data(#"{"native":true}"#.utf8)
        )
        XCTAssertTrue(Set(MarbleAgentTools.computerToolIDs).isSubset(of: Set(legacy.native)))
        XCTAssertFalse(legacy.native.contains("desktop"))

        let absent = try JSONDecoder().decode(MarbleAgentCard.Tools.self, from: Data("{}".utf8))
        let empty = try JSONDecoder().decode(MarbleAgentCard.Tools.self, from: Data(#"{"native":[]}"#.utf8))
        XCTAssertFalse(absent.nativeConfigured)
        XCTAssertTrue(empty.nativeConfigured)
        XCTAssertFalse(MarbleAgentTools.computerAccessEnabled(
            native: empty.native, configured: empty.nativeConfigured, marbleId: "lead"
        ))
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
        XCTAssertEqual(
            MarbleNeedsYouPresentation.sentence(category: .signIn, detail: "Shopee"),
            "I need you to sign in to Shopee."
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
            MarbleNeedsYouPresentation.liveActivityReason(category: .signIn, detail: "Shopee"),
            "sign in to Shopee"
        )
    }

    func testNeedsYouResolvedNotesQueueAndHandoffCopy() {
        XCTAssertEqual(MarbleNeedsYouPresentation.resolvedLine(
            category: .signIn, detail: "Shopee", approved: true, time: "9:12 PM"
        ), "You signed in to Shopee · 9:12 PM")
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

    func testNeedsYouDeepLinkRoundTripsEscapedIdentifiers() throws {
        let url = try XCTUnwrap(MarbleNeedsYouLink.url(
            conversationId: "chat / 1", approvalId: "approval?2"
        ))
        XCTAssertEqual(MarbleNeedsYouLink.target(from: url), MarbleNeedsYouTarget(
            conversationId: "chat / 1", approvalId: "approval?2"
        ))
        XCTAssertNil(MarbleNeedsYouLink.target(from: URL(string: "https://example.com")!))
    }

    func testBrowserStepBuildsFaviconURLFromOrigin() throws {
        XCTAssertEqual(
            MarbleDesktopActivity.faviconURL(origin: "https://example.com/shop"),
            URL(string: "https://example.com/favicon.ico")
        )
        XCTAssertNil(MarbleDesktopActivity.faviconURL(origin: nil))
    }

    private func decodeEvent(_ json: String) throws -> MarbleEvent {
        try JSONDecoder().decode(MarbleEvent.self, from: Data(json.utf8))
    }
}
