import XCTest

/// Navigation, scrolling, and screenshot coverage for the new IA.
/// Run on a Mac simulator:
///   xcodebuild test -project apps/glass-marble-ios/GlassMarble.xcodeproj \
///     -scheme "Glass Marble" \
///     -destination 'platform=iOS Simulator,name=iPhone 14 Pro Max' \
///     -resultBundlePath /tmp/marble-ui.xcresult
/// Export attachments:
///   xcrun xcresulttool export attachments --path /tmp/marble-ui.xcresult --output-path /tmp/marble-shots
final class GlassMarbleUITests: XCTestCase {
    private var app: XCUIApplication!

    private func shot(_ name: String) {
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    override func setUpWithError() throws {
        continueAfterFailure = false
        app = XCUIApplication()
        app.launchArguments = ["-MarbleUITestFixture", "-MarbleSkipLaunchIntro"]
        app.launch()
    }

    func testColdOpenShowsLatestEveryoneAndThreadHistoryWithoutScrolling() {
        openEveryoneHistory()
        assertHittable("Everyone history row 59")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        for count in [60, 2] {
            app.staticTexts["Thread with \(count) fixture replies"].tap()
            assertHittable("Thread \(count) history row \(count)")
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
    }

    func testColdOpenWaitsForLateHistoryAndShowsLatestWithoutScrolling() {
        app.terminate()
        app.launchArguments.append("-MarbleUITestDelayedEveryone")
        app.launch()
        openEveryoneHistory()
        XCTAssertTrue(app.descendants(matching: .any)["Loading messages"].firstMatch.waitForExistence(timeout: 2))
        XCTAssertFalse(app.staticTexts["No one has spoken yet"].exists)
        // Allow an accessibility poll after the fixture's five-second delay.
        assertHittable("Everyone history row 59", timeout: 10)
    }

    func testLatestMessageStaysAboveKeyboardOnColdOpen() {
        app.terminate()
        app.launchArguments.append("-MarbleUITestActivityIdle")
        app.launch()
        openDefaultChats()
        app.staticTexts["Fixture conversation 2"].tap()
        let newest = app.staticTexts["Fixture message 2"]
        assertHittable("Fixture message 2")
        shot("long-conversation-header")
        let field = app.textFields["composer.field"]
        field.tap()
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 5))
        assertHittable("Fixture message 2")
        XCTAssertLessThanOrEqual(newest.frame.maxY, field.frame.minY)
        XCTAssertLessThanOrEqual(field.frame.maxY, app.keyboards.firstMatch.frame.minY)
        shot("latest-with-keyboard")
    }

    func testEveryoneSavedMessageCanBeCopied() {
        openEveryoneHistory()
        let text = "Everyone history row 59"
        assertHittable(text)

        app.staticTexts[text].firstMatch.press(forDuration: 1)
        XCTAssertTrue(app.buttons["Reply in thread"].firstMatch.isHittable)
        let copy = app.buttons["Copy"].firstMatch
        XCTAssertTrue(copy.isHittable)
        copy.tap()

        let composer = app.textFields.firstMatch
        composer.tap()
        composer.press(forDuration: 1)
        app.menuItems["Paste"].tap()
        XCTAssertEqual(composer.value as? String, text)
    }

    func testSwipeToSendWaitsForFinalDictation() {
        app.terminate()
        app.launchArguments += ["-MarbleDesignProof", "-MarbleUITestVoiceLevels", "-MarbleUITestEveryoneSend"]
        app.launch()
        app.buttons["chats.everyone.live"].tap()
        app.buttons["Dictate"].tap()
        let send = app.buttons["Send dictation"]
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "exists == true AND enabled == true"), object: send
        )], timeout: 5), .completed)
        let cancelStart = send.coordinate(withNormalizedOffset: CGVector(dx: -0.7, dy: 0.5))
        cancelStart.press(forDuration: 0.05, thenDragTo: cancelStart.withOffset(CGVector(dx: -150, dy: 0)))
        XCTAssertTrue(app.buttons["Dictate"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts["Please summarize the workspace results."].exists)
        app.buttons["Dictate"].tap()
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "exists == true AND enabled == true"), object: send
        )], timeout: 5), .completed)
        let start = send.coordinate(withNormalizedOffset: CGVector(dx: -0.7, dy: 0.5))
        let end = start.withOffset(CGVector(dx: 0, dy: -110))
        start.press(forDuration: 0.05, thenDragTo: end)
        assertHittable("Please summarize the workspace results.", timeout: 15)
        XCTAssertFalse(app.staticTexts["Please summarize"].exists)
        let echo = app.staticTexts.matching(identifier: "Please summarize the workspace results.")
        XCTAssertEqual(echo.count, 1)
    }

    func testMissingMicrophoneNoticeAppearsAboveComposer() {
        app.terminate()
        app.launchArguments += ["-MarbleDesignProof", "-MarbleUITestVoiceNoInput"]
        app.launch()
        app.buttons["chats.everyone.live"].tap()
        app.buttons["Dictate"].tap()
        let notice = app.staticTexts["No microphone input is available."]
        XCTAssertTrue(notice.waitForExistence(timeout: 5))
        let field = app.textFields["composer.field"]
        XCTAssertLessThan(notice.frame.maxY, field.frame.minY)
        XCTAssertLessThan(field.frame.minY - notice.frame.maxY, 45)
        shot("inline-microphone-notice")
    }

    func testSingleWorkLiveActivity() {
        captureWorkLiveActivity("Single")
    }

    func testMultiAgentWorkLiveActivity() {
        captureWorkLiveActivity("Multi")
    }

    func testMinimalWorkLiveActivities() throws {
        guard let bundleID = ProcessInfo.processInfo.environment["MARBLE_ISLAND_FIXTURE_BUNDLE"] else {
            throw XCTSkip("Requires a second Simulator app bundle to show two Live Activities")
        }
        let companion = XCUIApplication(bundleIdentifier: bundleID)
        for variant in ["Single", "Multi"] {
            let arguments = ["-MarbleUITestFixture", "-MarbleSkipLaunchIntro", "-MarbleUITest\(variant)Activity"]
            companion.launchArguments = arguments
            companion.launch()
            XCTAssertTrue(companion.buttons["chats.everyone.live"].waitForExistence(timeout: 5))
            app.terminate()
            app.launchArguments = arguments
            app.launch()
            XCTAssertTrue(app.buttons["chats.everyone.live"].waitForExistence(timeout: 5))
            XCUIDevice.shared.press(.home)
            Thread.sleep(forTimeInterval: 2)
            shot("live-\(variant)-minimal")
        }
        companion.terminate()
    }

    private func captureWorkLiveActivity(_ variant: String) {
        app.terminate()
        app.launchArguments.append("-MarbleUITest\(variant)Activity")
        app.launch()
        XCTAssertTrue(app.buttons["chats.everyone.live"].waitForExistence(timeout: 5))
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 1)
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        let island = springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.035))
        shot("live-\(variant)-compact")
        island.press(forDuration: 1)
        shot("live-\(variant)-expanded")
        _ = XCUIDevice.shared.perform(NSSelectorFromString("pressLockButton"))
        Thread.sleep(forTimeInterval: 1)
        _ = XCUIDevice.shared.perform(NSSelectorFromString("pressLockButton"))
        Thread.sleep(forTimeInterval: 1)
        let allow = springboard.buttons["Allow"].firstMatch
        let alwaysAllow = springboard.buttons["Always Allow"].firstMatch
        if alwaysAllow.waitForExistence(timeout: 2) {
            alwaysAllow.tap()
        } else if allow.exists {
            allow.tap()
        }
        shot("live-\(variant)-lock-screen")
        XCUIDevice.shared.press(.home)
        app.activate()
    }

    func testTypedSendBringsOutgoingMessageIntoView() {
        app.terminate()
        app.launchArguments += ["-MarbleDesignProof", "-MarbleUITestEveryoneSend"]
        app.launch()
        app.buttons["chats.everyone.live"].tap()
        let field = app.textFields["composer.field"]
        field.tap()
        let message = "The import report is ready for review."
        field.typeText(message)
        XCTAssertEqual(field.value as? String, message)
        let send = app.buttons["composer.send"]
        XCTAssertTrue(send.isHittable)
        send.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        XCTAssertTrue(send.waitForNonExistence(timeout: 5), "Sending should clear the composer")
        let matches = app.staticTexts.matching(identifier: message)
        let row = matches.firstMatch
        let visible = NSPredicate { _, _ in
            guard row.exists else { return false }
            let frame = row.frame
            return !frame.isEmpty && frame.minY >= self.app.navigationBars.firstMatch.frame.maxY
                && frame.maxY <= field.frame.minY
        }
        let result = XCTWaiter.wait(for: [XCTNSPredicateExpectation(
            predicate: visible, object: nil
        )], timeout: 15)
        if result != .completed {
            shot("Outgoing message missing")
            print("Outgoing row: \(row.exists ? row.frame : .null), navigation bar: \(app.navigationBars.firstMatch.frame), composer: \(field.frame)")
        }
        XCTAssertEqual(result, .completed, "Outgoing message did not scroll above the composer")
        XCTAssertEqual(matches.count, 1)
    }

    func testComposerGrowsWithEachLineThenScrollsInternally() {
        app.terminate()
        app.launchArguments += ["-MarbleDesignProof"]
        app.launch()
        app.staticTexts["Workspace release review"].tap()
        let field = app.textFields["composer.field"]
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        let lines = [
            "The import is ready.", "I ran the smoke tests.", "The old snapshot is safe.",
            "Retry kept the queued work.", "The log includes each step.", "I checked a clean install.",
            "Next is a slower network.", "Then I will post the report.", "No host changes are needed."
        ]
        var previousHeight = field.frame.height
        for (index, line) in lines.enumerated() {
            field.typeText((index == 0 ? "" : "\n") + line)
            let height = field.frame.height
            if (2...5).contains(index) {
                XCTAssertGreaterThan(height, previousHeight)
            } else if index >= 6 {
                XCTAssertEqual(height, previousHeight, accuracy: 2)
            }
            previousHeight = height
            shot("composer-line-\(index + 1)")
        }
        let top = field.coordinate(withNormalizedOffset: CGVector(dx: 0.55, dy: 0.20))
        let bottom = field.coordinate(withNormalizedOffset: CGVector(dx: 0.55, dy: 0.80))
        top.press(forDuration: 0.05, thenDragTo: bottom)
        shot("composer-scrolled-to-start")
        bottom.press(forDuration: 0.05, thenDragTo: top)
        shot("composer-scrolled-to-end")
    }

    func testEveryoneSendKeepsHistoryAndThreeWorkingAgentsVisible() {
        app.terminate()
        app.launchArguments.append("-MarbleUITestEveryoneSend")
        app.launch()
        openEveryoneHistory()
        assertHittable("Everyone history row 59")

        let message = "@everyone whats the system time?"
        let field = app.textFields.firstMatch
        field.tap()
        field.typeText(message)
        app.buttons["Send"].tap()

        assertHittable(message)
        for name in ["Marble", "Ada", "Ben"] {
            let indicator = app.descendants(matching: .any)["\(name) is working"].firstMatch
            XCTAssertTrue(indicator.waitForExistence(timeout: 3))
            XCTAssertTrue(indicator.isHittable)
        }
        assertHittable("Everyone history row 59", timeout: 15)
    }

    func testReturningFromFindDoesNotRepeatTheLastSendScroll() {
        app.terminate()
        app.launchArguments.append("-MarbleUITestEveryoneSend")
        app.launch()
        selectTab("Chats")
        app.buttons["chats.everyone.live"].tap()
        let field = app.textFields["composer.field"]
        field.tap()
        let message = "@everyone check the latest status"
        field.typeText(message)
        let send = app.buttons["composer.send"]
        send.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        XCTAssertTrue(send.waitForNonExistence(timeout: 5))
        assertHittable(message, timeout: 15)

        let earlier = app.staticTexts["Everyone history row 50"]
        let origin = app.coordinate(withNormalizedOffset: .zero)
        let top = app.navigationBars["Everyone"].frame.maxY
        let x = app.frame.midX
        let start = origin.withOffset(CGVector(dx: x, dy: top + 40))
        let end = origin.withOffset(CGVector(dx: x, dy: top + 210))
        for _ in 0..<8 where !earlier.isHittable {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.15)
        }
        XCTAssertTrue(earlier.isHittable)
        XCTAssertFalse(app.staticTexts[message].isHittable)
        let find = app.navigationBars["Find"]
        let findButton = app.buttons["Find"]
        findButton.tap()
        if !find.waitForExistence(timeout: 2) && findButton.isHittable { findButton.tap() }
        XCTAssertTrue(find.waitForExistence(timeout: 5))
        find.buttons.element(boundBy: 0).tap()
        assertHittable("Everyone history row 50")
        XCTAssertFalse(app.staticTexts[message].isHittable)
    }

    func testColdOpenShowsLatestNamedAndDefaultHistoryWithoutScrolling() {
        app.tabBars.buttons["Agents"].tap()
        app.staticTexts["Ada"].press(forDuration: 1)
        app.buttons["Open chat"].tap()
        assertHittable("Hello! Lovely to meet you — what shall we work on?")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        openDefaultChats()
        app.staticTexts["Fixture conversation 0"].tap()
        assertHittable("Fixture message 299")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.staticTexts["Fixture conversation 2"].tap()
        assertHittable("Fixture message 2")
    }

    private func openEveryoneHistory() {
        selectTab("Chats")
        app.buttons["chats.everyone.viewAll"].tap()
        app.staticTexts["Earlier messages"].tap()
    }

    private func openDefaultChats() {
        selectTab("Chats")
        let viewAll = app.buttons["chats.agent.marble.viewAll"]
        for _ in 0..<3 where !viewAll.isHittable { app.swipeUp() }
        viewAll.tap()
    }

    private func assertHittable(
        _ text: String, timeout: TimeInterval = 5, file: StaticString = #filePath, line: UInt = #line
    ) {
        let message = app.staticTexts[text].firstMatch
        let visible = NSPredicate { _, _ in message.exists && message.isHittable }
        let expectation = XCTNSPredicateExpectation(predicate: visible, object: nil)
        let result = XCTWaiter.wait(for: [expectation], timeout: timeout)
        if result != .completed {
            shot("Latest message missing")
            print(app.debugDescription)
        }
        XCTAssertEqual(result, .completed, "Latest message did not appear without scrolling: \(text)", file: file, line: line)
    }

    func testLaunchLeavesTheTabsVisibleWithNoChatPushed() {
        XCTAssertTrue(app.tabBars.buttons["Chats"].exists)
        XCTAssertTrue(app.tabBars.buttons["Agents"].exists)
        openDefaultChats()
        XCTAssertTrue(app.staticTexts["Fixture conversation 0"].waitForExistence(timeout: 5))
        shot("01-chats-list")
    }

    func testChatsToolbarOpensEveryoneAndGroupCreation() {
        app.terminate()
        app.launchArguments.append("-MarbleUITestGroupChat")
        app.launch()
        XCTAssertTrue(app.staticTexts["Fixture group chat"].waitForExistence(timeout: 5))
        shot("group-chat-row")
        app.buttons["chats.newChat"].tap()
        XCTAssertTrue(app.navigationBars["New Chat"].exists)
        XCTAssertTrue(app.textFields["Topic (optional)"].exists)
        shot("new-chat-everyone")
        app.buttons["Group"].tap()
        XCTAssertTrue(app.textFields["Group name (optional)"].waitForExistence(timeout: 5))
        let create = app.buttons["newChat.create"].firstMatch
        XCTAssertTrue(create.wait(for: \.isEnabled, toEqual: false, timeout: 5))
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Ada")).firstMatch.tap()
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Ben")).firstMatch.tap()
        XCTAssertTrue(create.wait(for: \.isEnabled, toEqual: true, timeout: 5))
        shot("new-chat-group-members")
    }

    func testEveryTabIsReachable() {
        for tab in ["Agents", "Chats", "Activity", "Settings"] {
            selectTab(tab)
            XCTAssertTrue(app.tabBars.buttons[tab].isSelected, "\(tab) tab did not select")
            shot("02-tab-" + tab.lowercased())
        }
        selectTab("Chats")
        // And the detail screens under Settings.
        selectTab("Settings")
        app.buttons["settings.marbles"].tap()
        app.buttons["Permissions"].tap()
        shot("03-settings-permissions")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.buttons["Memory"].tap()
        shot("04-settings-memory")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.navigationBars.buttons.element(boundBy: 0).tap()
        app.buttons["settings.about"].tap()
        app.buttons["About this host"].tap()
        shot("05-settings-about")
        app.buttons["What Marble can use"].tap()
        shot("06-settings-tools")
    }

    func testRootNavigationEdgesAfterScrolling() {
        for tab in ["Chats", "Agents", "Activity", "Settings"] {
            selectTab(tab)
            app.swipeUp(velocity: .slow)
            XCTAssertTrue(app.navigationBars[tab].exists)
            shot("scrolled-" + tab.lowercased())
        }
    }

    func testScheduleTrailingMenus() {
        selectTab("Settings")
        app.buttons["settings.scheduled"].tap()
        app.buttons["Add schedule"].tap()
        XCTAssertTrue(app.navigationBars["Add schedule"].exists)
        shot("schedule-trailing-values")
        let repeatMenu = app.buttons["Repeat"]
        selectScheduleOption("Cron schedule", in: repeatMenu)
        XCTAssertTrue(app.textFields["Timezone"].waitForExistence(timeout: 5))
        selectScheduleOption("Ada", in: app.buttons["For"])
        shot("schedule-trailing-values-changed")
    }

    private func selectScheduleOption(
        _ title: String, in menu: XCUIElement, file: StaticString = #filePath, line: UInt = #line
    ) {
        let option = app.buttons[title]
        menu.tap()
        let ready = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in option.exists && option.isHittable }, object: nil
        )
        guard XCTWaiter.wait(for: [ready], timeout: 5) == .completed else {
            XCTFail("Schedule menu option is not hittable: \(title)", file: file, line: line)
            return
        }
        option.tap()
        let selected = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in menu.value as? String == title }, object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [selected], timeout: 5), .completed,
                       "Schedule menu did not select \(title)", file: file, line: line)
    }

    func testActivityIdleAndWorkingWithoutApprovals() {
        app.terminate()
        app.launchArguments.append("-MarbleUITestActivityNoApprovals")
        app.launch()
        selectTab("Activity")
        XCTAssertTrue(app.staticTexts["Working now"].exists)
        XCTAssertFalse(app.staticTexts["Needs you"].exists)
        shot("activity-working-without-approvals")
        app.terminate()
        app.launchArguments.append("-MarbleUITestActivityIdle")
        app.launch()
        selectTab("Activity")
        XCTAssertFalse(app.staticTexts["Working now"].exists)
        XCTAssertFalse(app.staticTexts["Needs you"].exists)
        XCTAssertTrue(app.staticTexts["No agent runs yet."].isHittable)
        shot("activity-idle")
    }

    func testMotionEvidence() {
        app.terminate()
        app.launchArguments += ["-MarbleDesignProof", "-MarbleUITestVoiceLevels"]
        app.launch()
        for _ in 0..<5 {
            selectTab("Agents")
            app.swipeUp(velocity: .slow)
            app.swipeDown(velocity: .slow)
            selectTab("Chats")
        }
        app.swipeUp(velocity: .slow)
        app.swipeDown(velocity: .slow)
        selectTab("Activity")
        app.swipeUp(velocity: .slow)
        app.swipeDown(velocity: .slow)
        app.swipeDown(velocity: .slow)
        exerciseKeyboardAndVoiceMotion()
    }

    func testKeyboardAndVoiceMotion() {
        app.terminate()
        app.launchArguments += ["-MarbleDesignProof", "-MarbleUITestVoiceLevels"]
        app.launch()
        exerciseKeyboardAndVoiceMotion()
    }

    private func exerciseKeyboardAndVoiceMotion() {
        selectTab("Chats")
        app.buttons["chats.everyone.live"].tap()
        let field = app.textFields["composer.field"]
        field.tap()
        // Typing brings the software keyboard on screen even when the Simulator has a hardware keyboard connected.
        field.typeText("x" + XCUIKeyboardKey.delete.rawValue)
        XCTAssertTrue(app.keyboards.firstMatch.exists)
        shot("motion-keyboard-open")
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.4))
        start.press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.92)))
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 5))
        app.buttons["Dictate"].tap()
        XCTAssertTrue(app.buttons["Send dictation"].waitForExistence(timeout: 5))
    }

    func testNewAgentPreviewAndCollapsedAdvancedSettings() {
        selectTab("Agents")
        app.buttons["New agent"].tap()
        let create = app.buttons["Create"]
        XCTAssertFalse(create.isEnabled)
        let name = app.textFields["Name"]
        XCTAssertTrue(name.waitForExistence(timeout: 5))
        name.tap()
        name.typeText("Sage")
        XCTAssertTrue(create.isEnabled)
        let preview = app.descendants(matching: .any)["agent.preview"].firstMatch
        XCTAssertTrue(preview.exists)
        XCTAssertTrue(preview.label.contains("Sage"))
        XCTAssertFalse(app.textFields["Voice"].exists)
        XCTAssertFalse(app.switches["Native tools"].exists)
    }

    func testProfileShowsConfiguredToolsFromTheAgentCard() {
        selectTab("Agents")
        app.staticTexts["Ada"].tap()
        let workspace = app.buttons["Workspace and abilities"]
        XCTAssertTrue(workspace.waitForExistence(timeout: 5))
        workspace.tap()
        XCTAssertTrue(app.buttons["Tools"].isHittable)
        app.buttons["Tools"].tap()
        XCTAssertTrue(app.navigationBars["Ada’s tools"].exists)
        let read = app.descendants(matching: .any)["agent.tool.glass.workspace.read"].firstMatch
        let lastRow = app.descendants(matching: .any)["agent.tool.glass.workspace.write"].firstMatch
        for _ in 0..<6 where !(read.exists && lastRow.exists) { app.swipeUp(velocity: .slow) }
        XCTAssertTrue(read.waitForExistence(timeout: 5))
        XCTAssertTrue(read.label.contains("Read files"))
        XCTAssertTrue(read.label.contains("On"))
        let search = app.descendants(matching: .any)["agent.tool.glass.workspace.search"].firstMatch
        XCTAssertTrue(search.label.contains("Search files"))
        XCTAssertTrue(search.label.contains("On"))
        let write = app.descendants(matching: .any)["agent.tool.glass.workspace.write"].firstMatch
        XCTAssertTrue(write.label.contains("Write files"))
        XCTAssertTrue(write.label.contains("Off"))
        shot("ada-tools-on-off")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let turnSettings = app.buttons["Turn settings"]
        for _ in 0..<3 where !turnSettings.isHittable { app.swipeUp() }
        XCTAssertTrue(turnSettings.isHittable)
        turnSettings.tap()
        let speak = app.buttons["When to speak"]
        XCTAssertTrue(speak.waitForExistence(timeout: 5))
        for _ in 0..<3 where !speak.isHittable { app.swipeUp() }
        XCTAssertTrue(speak.isHittable)
        XCTAssertTrue(app.textFields["Voice"].isHittable)
        shot("ada-turn-settings")
    }

    func testProfileNavigationEdgeAfterScrolling() {
        selectTab("Agents")
        app.staticTexts["Ada"].tap()
        let turnSettings = app.buttons["Turn settings"]
        for _ in 0..<3 where !turnSettings.isHittable { app.swipeUp() }
        XCTAssertTrue(turnSettings.isHittable)
        shot("scrolled-profile")
    }

    func testProfileDisclosureRevealsTurnSettings() {
        selectTab("Agents")
        app.staticTexts["Ada"].tap()
        let header = app.buttons["Turn settings"]
        for _ in 0..<4 where !header.isHittable {
            app.swipeUp(velocity: .slow)
        }
        XCTAssertTrue(header.isHittable)
        header.tap()
        let voice = app.textFields["Voice"]
        XCTAssertTrue(voice.wait(for: \.isHittable, toEqual: true, timeout: 5))
        shot("profile-auto-reveal")
    }

    func testActivityExpansionRevealsRunDetails() {
        selectTab("Activity")
        let run = app.buttons.containing(.staticText, identifier: "a cancelled fixture turn").firstMatch
        for _ in 0..<4 where !run.isHittable {
            app.swipeUp(velocity: .slow)
        }
        XCTAssertTrue(run.isHittable)
        run.tap()
        let details = app.buttons["Open chat"].firstMatch
        XCTAssertTrue(details.wait(for: \.isHittable, toEqual: true, timeout: 5))
        shot("activity-auto-reveal")
    }

    func testProfileSaveOnlyEnablesForEdits() {
        selectTab("Agents")
        app.staticTexts["Ada"].tap()
        let save = app.navigationBars.buttons["Save"]
        XCTAssertTrue(save.waitForExistence(timeout: 5))
        XCTAssertFalse(save.isEnabled)
        shot("phase2-profile")
        let role = app.textFields["Role"]
        role.tap()
        role.typeText("Reviewer")
        XCTAssertTrue(save.isEnabled)
    }

    func testCancellationIsSilentOnProfileAndInChat() {
        app.terminate()
        app.launchArguments.append("-MarbleCancellationFixture")
        app.launch()
        selectTab("Agents")
        app.staticTexts["Ada"].tap()
        app.buttons["Memory"].tap()
        XCTAssertTrue(app.navigationBars["Memory & Skills"].waitForExistence(timeout: 5))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.navigationBars["Profile"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", "couldn’t complete")).firstMatch.exists)
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", "CancellationError")).firstMatch.exists)
        shot("phase3-profile-return")

        app.navigationBars.buttons.element(boundBy: 0).tap()
        selectTab("Chats")
        app.staticTexts["Fixture conversation 2"].tap()
        XCTAssertTrue(app.textFields["composer.field"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", "couldn’t complete")).firstMatch.exists)
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", "cancelled")).firstMatch.exists)
        shot("phase3-chat-no-error")
    }

    func testApprovalSummaryInActivityAndChat() {
        selectTab("Activity")
        let file = app.staticTexts["Sources/App.swift"]
        XCTAssertTrue(file.waitForExistence(timeout: 5))
        for action in ["Deny", "Always allow", "Allow once"] {
            XCTAssertTrue(app.buttons[action].isHittable)
        }
        shot("phase3-approval-activity")
        selectTab("Chats")
        app.staticTexts["Fixture conversation 2"].tap()
        XCTAssertTrue(file.waitForExistence(timeout: 5))
        XCTAssertTrue(app.buttons["Allow once"].isHittable)
        shot("phase3-approval-chat")
    }

    func testActivityTabShowsApprovalAndFoldedRunTools() {
        selectTab("Activity")
        XCTAssertTrue(app.navigationBars["Activity"].exists)
        XCTAssertTrue(app.staticTexts["Needs you"].exists)
        XCTAssertTrue(app.buttons["Allow once"].isHittable)
        XCTAssertTrue(app.buttons["Deny"].isHittable)
        shot("activity-busy-approval")
        let toolsRun = app.buttons.containing(.staticText, identifier: "Review the workspace documentation").firstMatch
        app.swipeUp(velocity: .slow)
        for _ in 0..<4 where !toolsRun.isHittable {
            app.swipeUp(velocity: .slow)
        }
        XCTAssertTrue(app.staticTexts["Today"].exists)
        XCTAssertTrue(toolsRun.isHittable)
        XCTAssertFalse(app.staticTexts["README.md"].isHittable)
        shot("activity-busy-folded")
        toolsRun.tap()
        XCTAssertTrue(app.staticTexts["README.md"].wait(for: \.isHittable, toEqual: true, timeout: 5))
        shot("activity-busy-expanded")
    }

    func testApprovalShowsFullReplacement() {
        for tab in ["Activity", "Chats"] {
            selectTab(tab)
            let show = app.buttons["Show full change"]
            if tab == "Chats" {
                app.staticTexts["Fixture conversation 2"].tap()
            }
            XCTAssertTrue(show.waitForExistence(timeout: 5))
            show.tap()
            let content = app.staticTexts["approval.fullChange"]
            XCTAssertTrue(content.waitForExistence(timeout: 5))
            XCTAssertTrue(content.label.contains("Workspace ready"))
            XCTAssertTrue(content.isHittable)
            shot("full-approval-" + tab.lowercased())
            let code = app.scrollViews["approval.codeScroll"]
            XCTAssertTrue(code.exists)
            XCTAssertGreaterThan(code.frame.minX, app.frame.minX)
            XCTAssertLessThan(code.frame.maxX, app.frame.maxX)
            XCTAssertTrue(content.label.contains("visible at the end"))
            code.swipeLeft(velocity: .fast)
            code.swipeLeft(velocity: .fast)
            shot("scrolled-approval-" + tab.lowercased())
            app.buttons["Done"].tap()
            XCTAssertTrue(show.waitForExistence(timeout: 5))
        }
    }

    func testActivityAndScheduledScreens() {
        selectTab("Settings")
        app.buttons["settings.activity"].tap()
        XCTAssertTrue(app.navigationBars["Approvals"].exists)
        XCTAssertFalse(app.staticTexts["Needs you"].exists)
        shot("approvals-policy")
        app.buttons["settings.approvals.openActivity"].tap()
        XCTAssertTrue(app.staticTexts["Needs you"].waitForExistence(timeout: 5))
        shot("12-activity-items")
        let filter = app.segmentedControls["activity.filter"]
        for _ in 0..<3 where !filter.buttons["Denied"].isHittable {
            app.swipeUp(velocity: .slow)
        }
        XCTAssertTrue(app.buttons["All"].exists)
        XCTAssertTrue(app.buttons["Approvals"].exists)
        shot("activity-segmented-filter")
        filter.buttons["Denied"].tap()
        XCTAssertTrue(app.staticTexts["a cancelled fixture turn"].waitForExistence(timeout: 5))
        XCTAssertEqual(app.staticTexts.matching(identifier: "renaming the fixture files").count, 1)
        selectTab("Settings")
        if app.navigationBars["Approvals"].exists {
            app.navigationBars.buttons.element(boundBy: 0).tap()
        }
        app.buttons["settings.scheduled"].tap()
        XCTAssertTrue(app.staticTexts["Morning check"].waitForExistence(timeout: 5))
        shot("13-scheduled-list")
        app.buttons["Add schedule"].tap()
        shot("14-scheduled-add-sheet")
        app.buttons["Cancel"].tap()
    }

    private func selectTab(_ title: String) {
        let button = app.tabBars.buttons[title]
        XCTAssertTrue(button.waitForExistence(timeout: 5))
        button.tap()
        if !button.isSelected {
            button.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.30)).tap()
        }
        XCTAssertTrue(button.isSelected, "\(title) tab did not select")
    }

    func testConversationRowOpensItsChat() {
        app.staticTexts["Fixture conversation 2"].tap()
        assertHittable("Fixture message 2")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.staticTexts["Fixture conversation 3"].waitForExistence(timeout: 5))
    }

    func testThreadSearchOpensOnlyFromThreadOptions() {
        app.staticTexts["Thread with 2 fixture replies"].tap()
        XCTAssertTrue(app.textFields["composer.field"].waitForExistence(timeout: 5))
        shot("long-thread-header")
        XCTAssertFalse(app.searchFields["Search this thread"].exists)
        let field = app.searchFields["Search this thread"]
        let search = app.buttons["Search thread"]
        // iOS 26's endless nav-bar glass animations keep the app from ever
        // reporting idle, and a menu tap made during that wait can be dropped.
        for _ in 0..<3 where !field.exists {
            if !search.exists { app.buttons["Thread options"].tap() }
            if search.waitForExistence(timeout: 5) { search.tap() }
            _ = field.waitForExistence(timeout: 5)
        }
        XCTAssertTrue(field.exists)
        app.buttons["Done"].tap()
        XCTAssertTrue(app.textFields["composer.field"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.searchFields["Search this thread"].exists)
    }

    func testComposerExpandsAndTabBarReturnsAfterBackSwipe() {
        app.staticTexts["Fixture conversation 0"].tap()
        let field = app.textFields["composer.field"]
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        XCTAssertFalse(app.tabBars.buttons["Chats"].isHittable)
        let collapsedHeight = field.frame.height
        field.tap()
        field.typeText("First\nSecond\nThird\nFourth\nFifth\nSixth")
        let expandedHeight = field.frame.height
        XCTAssertGreaterThan(expandedHeight, collapsedHeight)
        field.typeText("\nSeventh\nEighth")
        XCTAssertLessThanOrEqual(field.frame.height, expandedHeight + 2)

        let edge = app.coordinate(withNormalizedOffset: CGVector(dx: 0.01, dy: 0.35))
        let right = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.35))
        edge.press(forDuration: 0.05, thenDragTo: right)
        XCTAssertTrue(app.tabBars.buttons["Chats"].waitForExistence(timeout: 5))
    }

    func testComposeOpensASavedChatThatCanBeReopened() {
        openDefaultChats()
        app.buttons["chat.compose"].tap()
        app.buttons["Private chat"].tap()
        XCTAssertTrue(app.textFields["composer.field"].waitForExistence(timeout: 5))
        assertHittable("No messages yet")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.buttons["chat.compose"].isHittable)
        app.staticTexts["New chat"].tap()
        XCTAssertTrue(app.textFields["composer.field"].waitForExistence(timeout: 5))
        assertHittable("No messages yet")
    }

    func testPickerOpensNewMarbleAndEveryoneIsOneTapAway() {
        selectTab("Agents")
        XCTAssertTrue(app.tabBars.buttons["Agents"].isSelected)
        let newMarble = app.buttons["New agent"]
        XCTAssertTrue(newMarble.isHittable)
        newMarble.tap()
        XCTAssertTrue(app.textFields["Name"].waitForExistence(timeout: 5))
        app.buttons["Cancel"].tap()
        selectTab("Chats")
        app.buttons["chats.everyone.live"].tap()
        assertHittable("Everyone history row 59")
    }

    func testConversationListSearchOpensMatchingChat() {
        openDefaultChats()
        searchConversations("conversation 150")
        let hit = app.staticTexts["Fixture conversation 150"]
        XCTAssertTrue(hit.waitForExistence(timeout: 5))
        hit.tap()
        let title = app.descendants(matching: .any)["chat.title"].firstMatch
        XCTAssertTrue(title.waitForExistence(timeout: 5))
        XCTAssertTrue(title.label.contains("Fixture conversation 150,"), title.label)
    }

    func testConversationListSearchFindsSavedEmptyChatByDisplayedTitle() {
        openDefaultChats()
        app.buttons["chat.compose"].tap()
        app.buttons["Private chat"].tap()
        assertHittable("No messages yet")
        app.navigationBars.buttons.element(boundBy: 0).tap()

        let list = app.collectionViews.firstMatch
        let emptyChat = list.staticTexts["New chat"]
        let otherChat = list.staticTexts["Fixture conversation 0"]
        XCTAssertTrue(emptyChat.waitForExistence(timeout: 5))
        XCTAssertTrue(otherChat.exists)

        searchConversations("New chat")
        XCTAssertTrue(otherChat.waitForNonExistence(timeout: 5))
        XCTAssertTrue(emptyChat.isHittable)
        emptyChat.tap()
        assertHittable("No messages yet")
    }

    private func searchConversations(_ query: String) {
        let search = app.searchFields.firstMatch
        if !search.exists {
            let button = app.buttons["Search"].firstMatch
            if button.exists {
                button.tap()
            } else {
                app.collectionViews.firstMatch.swipeDown()
            }
        }
        XCTAssertTrue(search.waitForExistence(timeout: 5))
        search.tap()
        search.typeText(query)
    }

    func testOnboardingScreenshot() {
        let fresh = XCUIApplication()
        fresh.launch()
        shot("15-onboarding")
    }

    func testBackFromChatStaysOnListWhileRefreshesFire() {
        openDefaultChats()
        app.staticTexts["Fixture conversation 0"].tap()
        XCTAssertTrue(app.navigationBars.buttons.element(boundBy: 0).waitForExistence(timeout: 5))
        shot("07-chat-open")
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.staticTexts["Fixture conversation 1"].waitForExistence(timeout: 5))
        sleep(5)
        XCTAssertTrue(app.staticTexts["Fixture conversation 1"].exists)
    }

    func testConversationListScrollsToLastRow() {
        openDefaultChats()
        let last = app.staticTexts["Fixture conversation 199"]
        let list = app.collectionViews.firstMatch
        XCTAssertTrue(list.exists)
        let deadline = Date().addingTimeInterval(120)
        while !last.isHittable && Date() < deadline {
            list.swipeUp(velocity: .fast)
        }
        XCTAssertTrue(last.isHittable, "200-row list did not scroll to the last row")
    }

    func testChatScrollComposerReasoningAndShots() {
        openDefaultChats()
        app.staticTexts["Fixture conversation 0"].tap()
        XCTAssertTrue(app.staticTexts["Fixture message 299"].waitForExistence(timeout: 5))
        shot("08-composer-empty")
        // Reasoning disclosure collapsed then expanded.
        let reasoning = app.buttons["Reasoning"]
        if reasoning.waitForExistence(timeout: 3) {
            shot("09-reasoning-collapsed")
            reasoning.tap()
            shot("10-reasoning-expanded")
        }
        // Composer with text and keyboard shown.
        let field = app.textFields.element(boundBy: 0)
        field.tap()
        field.typeText("A draft message for the composer shot")
        XCTAssertTrue(app.keyboards.firstMatch.exists)
        shot("11-composer-draft-keyboard")
        // Scroll away: streaming must not yank, jump button returns.
        let transcript = app.scrollViews.containing(.staticText, identifier: "Fixture message 299").firstMatch
        let latest = app.staticTexts["Fixture message 299"]
        let jump = app.buttons["Jump to latest"]
        XCTAssertTrue(transcript.exists)
        let dismissalStart = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.4))
        let dismissalEnd = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.92))
        dismissalStart.press(forDuration: 0.05, thenDragTo: dismissalEnd)
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 5))
        shot("p1-keyboard-dismissed")
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.35))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.66))
        for _ in 0..<3 where !jump.exists || latest.isHittable {
            start.press(forDuration: 0.05, thenDragTo: end)
        }
        XCTAssertTrue(jump.waitForExistence(timeout: 5))
        sleep(3)
        XCTAssertTrue(jump.isHittable)
        XCTAssertFalse(latest.isHittable)
        shot("p1-jump-visible")
        for _ in 0..<10 where !latest.isHittable || jump.exists {
            end.press(forDuration: 0.05, thenDragTo: start)
        }
        assertHittable("Fixture message 299")
        XCTAssertTrue(jump.waitForNonExistence(timeout: 5))
        shot("p1-jump-hidden-at-bottom")
        for _ in 0..<3 where !jump.exists {
            start.press(forDuration: 0.05, thenDragTo: end)
        }
        XCTAssertTrue(jump.waitForExistence(timeout: 5))
        jump.tap()
        assertHittable("Fixture message 299")
        XCTAssertFalse(jump.exists)
    }

    func testTranscriptDayGapAndExactTime() {
        openDefaultChats()
        app.staticTexts["Fixture conversation 2"].tap()
        assertHittable("Fixture message 2")
        let day = Calendar.current.startOfDay(for: Date())
        let lastMessageTime = day.addingTimeInterval(40_440)
        assertHittable(day.formatted(date: .abbreviated, time: .omitted))
        assertHittable(lastMessageTime.formatted(date: .omitted, time: .shortened))
        shot("p1-day-separator-and-time-gap")
        app.staticTexts["Fixture message 2"].press(forDuration: 1)
        let exactTime = app.buttons[lastMessageTime.formatted(date: .abbreviated, time: .standard)]
        XCTAssertTrue(exactTime.waitForExistence(timeout: 5))
        shot("p1-long-press-exact-time")
    }
}
