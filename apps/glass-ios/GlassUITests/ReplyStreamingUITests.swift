import UIKit
import XCTest

@MainActor
final class ReplyStreamingUITests: XCTestCase {
    private let title = "Repair incremental sync"

    func testLightDrawerKeepsStreamingTranscript() throws { try drawer("light") }
    func testDarkDrawerKeepsStreamingTranscript() throws { try drawer("dark") }
    func testLightReplyLiveActivity() throws { try liveActivity("light") }
    func testDarkReplyLiveActivity() throws { try liveActivity("dark") }
    func testLightSidebarAndComposerShareClock() throws { try sharedClock("light") }
    func testDarkSidebarAndComposerShareClock() throws { try sharedClock("dark") }

    func testLongPressOnLastCodeChunkCopiesWholeBlock() {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launchArguments = ["-GlassDemo", "-GlassSkipSplash", "-GlassDemoLongCode", "YES"]
        app.launch()
        if UIDevice.current.userInterfaceIdiom == .phone { app.buttons["conversation.back"].tap() }
        thread("harbor-0", in: app).tap()

        let lastChunk = assistant(containing: "let line40 = 40", in: app)
        XCTAssertTrue(lastChunk.waitForExistence(timeout: 8))
        lastChunk.coordinate(withNormalizedOffset: CGVector(dx: 0.25, dy: 0.5)).press(forDuration: 1)
        let copy = app.buttons["code.copyBlock"]
        XCTAssertTrue(copy.waitForExistence(timeout: 5))
        copy.tap()

        let field = app.textViews["composer.field"]
        field.tap()
        field.typeKey(XCUIKeyboardKey.shift, modifierFlags: [])
        field.typeKey("v", modifierFlags: .command)
        XCTAssertEqual(field.value as? String, (1...40).map { "let line\($0) = \($0)" }.joined(separator: "\n"))
    }

    private func launch(_ appearance: String, pages: Int) -> XCUIApplication {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launchArguments = ["-GlassDemo", "-GlassSkipSplash", "-GlassLongStreamingDemo",
                               "-GlassDemoReplyPages", String(pages), "-glass.theme", appearance]
        app.launch()
        if UIDevice.current.userInterfaceIdiom == .phone { app.buttons["conversation.back"].tap() }
        thread("harbor-0", in: app).tap()
        return app
    }

    private func send(_ app: XCUIApplication) {
        let field = app.textViews["composer.field"]
        XCTAssertTrue(field.waitForExistence(timeout: 8))
        field.tap()
        field.typeText("Show the streaming cursor proof.")
        app.buttons["composer.send"].tap()
        XCTAssertTrue(app.buttons["composer.stop"].waitForExistence(timeout: 5))
    }

    private func thread(_ id: String, in app: XCUIApplication) -> XCUIElement {
        app.descendants(matching: .any)["thread.\(id)"].firstMatch
    }

    private func assistant(containing text: String, in app: XCUIApplication) -> XCUIElement {
        app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
    }

    private func drawer(_ appearance: String) throws {
        try XCTSkipUnless(UIDevice.current.userInterfaceIdiom == .phone)
        let app = launch(appearance, pages: 32)
        send(app)
        let preview = app.staticTexts["timeline.reasoning.preview"]
        XCTAssertTrue(preview.waitForExistence(timeout: 4))
        let changed = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            preview.exists && preview.label.contains("Compare the saved cursor")
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [changed], timeout: 6), .completed)
        XCTAssertTrue(assistant(containing: "Page 1:", in: app).waitForExistence(timeout: 8))

        let menu = app.buttons["conversation.back"]
        menu.tap()
        let selected = thread("harbor-0", in: app)
        XCTAssertTrue(selected.label.contains("Writing ·"))
        let elapsed = selected.label
        let advancing = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            selected.label != elapsed
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [advancing], timeout: 5), .completed)
        capture(appearance, "drawer-working")
        selected.tap()
        capture(appearance, "same-thread")
        assertVisibleStream(app)

        menu.tap()
        app.buttons["Close threads"].tap()
        assertVisibleStream(app)
        capture(appearance, "closed-drawer")

        menu.tap()
        thread("harbor-2", in: app).tap()
        XCTAssertTrue(app.buttons["markdown.file"].waitForExistence(timeout: 6))
        capture(appearance, "switched-away")
        menu.tap()
        selected.tap()
        assertVisibleStream(app)
        capture(appearance, "switched-back")

        XCTAssertTrue(app.buttons["composer.stop"].waitForNonExistence(timeout: 70))
        XCTAssertTrue(assistant(containing: "Page 32:", in: app).isHittable)
        capture(appearance, "finished-transcript")
    }

    private func assertVisibleStream(_ app: XCUIApplication) {
        let reply = app.descendants(matching: .any)["timeline.streaming"].firstMatch
        XCTAssertTrue(reply.waitForExistence(timeout: 6))
        let viewport = CGRect(x: app.frame.minX, y: app.frame.minY + 110, width: app.frame.width,
                              height: app.buttons["composer.stop"].frame.minY - app.frame.minY - 155)
        let pages = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Page '"))
        XCTAssertTrue(pages.allElementsBoundByIndex.contains { $0.frame.intersects(viewport) },
                      "Streaming text must be on screen without a jump or scroll")
        XCTAssertTrue(app.buttons["composer.stop"].isHittable)
    }

    private func sharedClock(_ appearance: String) throws {
        try XCTSkipUnless(UIDevice.current.userInterfaceIdiom == .pad, "The regular layout shows Threads and the composer side by side")
        let app = launch(appearance, pages: 20)
        send(app)
        let composer = app.staticTexts["composer.elapsed"]
        func matchingClock(after previous: String = "") -> String {
            let clockPattern = #"(?:Thinking|Writing) · (?:\d+m )?\d+s"#
            var lines: [Substring] = []
            for _ in 0..<12 {
                lines = app.debugDescription.split(separator: "\n").filter {
                    $0.contains("composer.elapsed") || $0.contains("thread.harbor-0'")
                }
                let clocks = lines.compactMap { line in
                    line.range(of: clockPattern, options: .regularExpression).map { String(line[$0]) }
                }
                if clocks.count == 2, clocks[0] == clocks[1], clocks[0] != previous { return clocks[0] }
                usleep(250_000)
            }
            XCTFail("The two visible clocks must tick together: \(lines)")
            return ""
        }
        let first = matchingClock()
        _ = matchingClock(after: first)
        capture(appearance, "shared-clock")
        app.buttons["composer.stop"].tap()
        XCTAssertTrue(composer.waitForNonExistence(timeout: 6))
        let row = thread("harbor-0", in: app)
        XCTAssertFalse(row.label.contains("Thinking ·"))
        XCTAssertFalse(row.label.contains("Writing ·"))
    }

    private func liveActivity(_ appearance: String) throws {
        try XCTSkipUnless(UIDevice.current.userInterfaceIdiom == .phone, "Run on a Dynamic Island iPhone")
        let app = launch(appearance, pages: 18)
        send(app)
        XCTAssertTrue(assistant(containing: "Page 1:", in: app).waitForExistence(timeout: 9))
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        XCUIDevice.shared.press(.home)
        let island = springboard.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier CONTAINS 'element-identifier:activity:'")).firstMatch
        XCTAssertTrue(island.waitForExistence(timeout: 8))
        capture(appearance, "activity-compact")
        island.press(forDuration: 1.2)
        let activityTitle = springboard.staticTexts[title].firstMatch
        XCTAssertTrue(activityTitle.waitForExistence(timeout: 6))
        capture(appearance, "activity-expanded")
        XCUIDevice.shared.press(.home)

        let lock = NSSelectorFromString("pressLockButton")
        XCTAssertTrue(XCUIDevice.shared.responds(to: lock))
        XCUIDevice.shared.perform(lock)
        sleep(2)
        XCUIDevice.shared.perform(lock)
        XCTAssertTrue(activityTitle.waitForExistence(timeout: 8))
        for choice in ["Allow", "Always Allow"] {
            let allow = springboard.buttons[choice].firstMatch
            if allow.exists {
                allow.tap()
                XCTAssertTrue(allow.waitForNonExistence(timeout: 6))
            }
        }
        XCTAssertFalse(springboard.buttons["Allow"].firstMatch.exists)
        XCTAssertFalse(springboard.buttons["Always Allow"].firstMatch.exists)
        XCTAssertTrue(activityTitle.exists)
        capture(appearance, "activity-lock-screen")
        XCTAssertTrue(springboard.staticTexts["Reply ready"].firstMatch.waitForExistence(timeout: 40))
        capture(appearance, "activity-final")
        XCTAssertTrue(activityTitle.waitForNonExistence(timeout: 10))
        capture(appearance, "activity-ended")
    }

    private func capture(_ appearance: String, _ name: String) {
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = "round10-\(appearance)-\(name)"
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
