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

    func testToolAccessGroupsToggleAsAUnitAndPreserveOtherTools() throws {
        let computer = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "computer" })
        let browse = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "browse" })
        let otherTools = ["glass.workspace.read", "custom.tool"]

        let enabled = MarbleAgentTools.allowedTools(otherTools, group: computer, enabled: true)
        XCTAssertEqual(Array(enabled.prefix(otherTools.count)), otherTools)
        XCTAssertTrue(Set(computer.toolIDs).isSubset(of: Set(enabled)))
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(computer, allowed: enabled))
        XCTAssertFalse(MarbleAgentTools.accessGroupEnabled(computer, allowed: Array(enabled.dropLast())))

        let bothEnabled = MarbleAgentTools.allowedTools(enabled, group: browse, enabled: true)
        let computerDisabled = MarbleAgentTools.allowedTools(bothEnabled, group: computer, enabled: false)
        XCTAssertTrue(computer.toolIDs.allSatisfy { !computerDisabled.contains($0) })
        XCTAssertTrue(Set(browse.toolIDs).isSubset(of: Set(computerDisabled)))
        XCTAssertTrue(otherTools.allSatisfy { computerDisabled.contains($0) })
    }

    func testComputerAccessDefaultsOnlyForLeadAndExplicitEmptyStaysOff() throws {
        let computer = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "computer" })
        let leadDefaults = MarbleAgentTools.allowedWithDefaults([], configured: false, marbleId: "lead")
        XCTAssertTrue(Set(computer.toolIDs).isSubset(of: Set(leadDefaults)))
        XCTAssertTrue(MarbleAgentTools.accessGroupEnabled(computer, allowed: leadDefaults))
        XCTAssertEqual(MarbleAgentTools.allowedWithDefaults([], configured: false, marbleId: "researcher"), [])

        let explicitEmpty = try JSONDecoder().decode(
            MarbleAgentCard.Tools.self, from: Data(#"{"allowed":[]}"#.utf8)
        )
        XCTAssertTrue(explicitEmpty.allowedConfigured)
        XCTAssertEqual(
            MarbleAgentTools.allowedWithDefaults(
                explicitEmpty.allowed, configured: explicitEmpty.allowedConfigured, marbleId: "lead"
            ),
            []
        )
    }

    func testLegacyDesktopKeysAreRemovedFromNativeTools() throws {
        let legacy = try JSONDecoder().decode(
            MarbleAgentCard.Tools.self,
            from: Data(#"{"native":["desktop_status","desktop_act","desktop","browser","web_fetch"]}"#.utf8)
        )
        XCTAssertEqual(legacy.native, ["web_fetch"])
        let computer = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "computer" })
        let browse = try XCTUnwrap(MarbleAgentTools.accessGroups.first { $0.id == "browse" })
        XCTAssertTrue(Set(computer.toolIDs).isSubset(of: Set(legacy.allowed)))
        XCTAssertTrue(Set(browse.toolIDs).isSubset(of: Set(legacy.allowed)))
        let encoded = String(data: try JSONEncoder().encode(legacy), encoding: .utf8)
        XCTAssertFalse(try XCTUnwrap(encoded).contains("desktop_"))

        let allLegacyTools = try JSONDecoder().decode(
            MarbleAgentCard.Tools.self, from: Data(#"{"native":true}"#.utf8)
        )
        XCTAssertFalse(Set(computer.toolIDs).isSubset(of: Set(allLegacyTools.allowed)))
        XCTAssertFalse(Set(browse.toolIDs).isSubset(of: Set(allLegacyTools.allowed)))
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
