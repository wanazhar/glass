import XCTest
import UIKit

final class MarbleEvidenceTests: XCTestCase {
    private let app = XCUIApplication()

    private func shot(_ name: String) {
        let image = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        image.name = name
        image.lifetime = .keepAlways
        add(image)
    }

    /// iPad's floating tab bar exposes its items as cells, not as tab bar buttons.
    private func tab(_ name: String) -> XCUIElement {
        let bar = app.tabBars.buttons[name]
        if bar.exists { return bar }
        return app.descendants(matching: .any)
            .matching(NSPredicate(format: "label == %@", name))
            .allElementsBoundByIndex
            .first { $0.frame.minY < 80 && $0.isHittable } ?? bar
    }

    private func button(_ label: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label == %@ OR identifier == %@", label, label)).firstMatch
    }

    private func check(_ element: XCUIElement, timeout: Double = 9) {
        XCTAssertTrue(element.waitForExistence(timeout: timeout), "Missing \(element)")
    }

    private func back() { app.navigationBars.buttons.element(boundBy: 0).tap() }

    private func checkCapsule(_ title: String) {
        let control = button(title)
        check(control)
        XCTAssertEqual(control.frame.height, 44, accuracy: 1)
    }

    private func start(address: String = "http://127.0.0.1:4783", expectedAgent: String = "Ada") throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_EVIDENCE"] == "1",
                          "Requires a seeded local Marble host")
        continueAfterFailure = false
        app.launch()
        let connect = button("Connect to host")
        let picker = app.staticTexts[expectedAgent].firstMatch
        if connect.waitForExistence(timeout: 5) {
            shot("disconnected")
            connect.tap()
            let host = app.textFields.firstMatch
            check(host)
            shot("pairing")
            host.tap()
            host.typeText(address)
            let token = app.secureTextFields.firstMatch
            token.tap()
            token.typeText("marble-local-test")
            if app.keyboards.buttons["Done"].exists { app.keyboards.buttons["Done"].tap() }
            button("Connect").tap()
        }
        check(picker, timeout: 18)
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        for action in ["Not Now", "Don't Allow"] {
            let systemButton = springboard.buttons[action].firstMatch
            let appButton = app.buttons[action].firstMatch
            if systemButton.exists { systemButton.tap() }
            else if appButton.exists { appButton.tap() }
        }
        if app.buttons["Allow"].firstMatch.exists { app.buttons["Allow"].firstMatch.tap() }
        shot("picker")
    }

    func testHostedScreens() throws {
        try start()
        app.staticTexts["Cleo"].firstMatch.tap()
        check(app.staticTexts["Nothing yet"])
        shot("empty")
        back()
        button("New agent").tap()
        check(app.textFields["Name"])
        shot("new-marble")
        button("Cancel").tap()
        app.staticTexts["Ada"].firstMatch.tap()
        check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "packing list")).firstMatch)
        shot("chat")
        button("About this agent").tap()
        check(app.staticTexts["Profile"].firstMatch)
        shot("profile")
        button("Memory").tap()
        check(app.staticTexts["Keep Sunday mornings free."].firstMatch)
        shot("memory")
        app.staticTexts["Keep Sunday mornings free."].firstMatch.tap()
        check(app.staticTexts["Edit memory"].firstMatch)
        shot("edit-memory")
        button("Cancel").tap()
        back()
        back()
        button("Chat options").tap()
        button("Threads").tap()
        check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "packing list")).firstMatch)
        shot("threads")
        back()
        back()
        tab("Everyone").tap()
        app.staticTexts["Earlier messages"].tap()
        check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "What should we plan first")).firstMatch)
        shot("everyone")
        button("Find").tap()
        let search = app.searchFields.firstMatch
        check(search)
        search.tap()
        search.typeText("plan")
        check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", "What should we plan first")).firstMatch)
        shot("find")
    }

    func testHostedKnowledge() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_KNOWLEDGE_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local knowledge fixture")
        }
        try start(address: address, expectedAgent: "Marble")
        shot("p3-agents")
        let ada = app.staticTexts["Ada"].firstMatch
        for _ in 0..<4 where !ada.isHittable { app.swipeUp() }
        XCTAssertTrue(ada.isHittable)
        shot("p3-peach-avatar")
        ada.tap()
        let composer = app.descendants(matching: .any)["composer.field"].firstMatch
        func send(_ prompt: String) {
            check(composer)
            composer.tap()
            composer.typeText(prompt)
            button("Send").tap()
            let tutorial = button("Continue")
            if tutorial.exists { tutorial.tap() }
        }
        let remembered = app.buttons.containing(NSPredicate(format: "label CONTAINS %@", "Remembered")).firstMatch
        let skillSaved = app.buttons.containing(NSPredicate(format: "label CONTAINS %@", "Skill saved")).firstMatch
        send("Record my lasting preference")
        check(remembered, timeout: 15)
        shot("p3-remembered")
        remembered.tap()
        check(app.navigationBars["Remembered"])
        shot("p3-memory-source")
        let memory = app.textFields["knowledge.memory.text"].firstMatch
        check(memory)
        memory.tap()
        memory.tap(withNumberOfTaps: 3, numberOfTouches: 1)
        memory.typeText(XCUIKeyboardKey.delete.rawValue)
        XCTAssertFalse(button("Save").isEnabled)
        shot("p3-blank-memory-save-disabled")
        memory.typeText("New wording")
        XCTAssertTrue(button("Save").isEnabled)
        button("Cancel").tap()
        send("Save our repeatable checklist")
        check(skillSaved, timeout: 15)
        shot("p3-skill-saved")
        send("Ada, teach Dietrich how you did that")
        check(app.staticTexts["I can help with that."].firstMatch, timeout: 15)
        send("I'm done with the cobalt project")
        check(app.staticTexts["Suggested cleanup"], timeout: 15)
        let keepSkill = button("Cobalt project checklist — Plan a release")
        check(keepSkill)
        XCTAssertTrue(keepSkill.isSelected)
        keepSkill.tap()
        XCTAssertFalse(keepSkill.isSelected)
        checkCapsule("Delete selected")
        checkCapsule("Keep all")
        shot("p3-pruning")
        button("Delete selected").tap()
        XCTAssertTrue(app.staticTexts["Suggested cleanup"].waitForNonExistence(timeout: 10))
        button("About this agent").tap()
        button("Memory").tap()
        let deleted = button("Recently Deleted")
        for _ in 0..<3 where !deleted.isHittable { app.swipeUp() }
        deleted.tap()
        check(button("Restore"))
        shot("p3-recently-deleted")
        button("Restore").tap()
        check(app.staticTexts["Nothing recently deleted."])
    }

    func testHostedLearnedSkillAndSharing() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_LEARNED_SKILL_EVIDENCE_URL"] else {
            throw XCTSkip("Requires a local host seeded with Dietrich's learned skill")
        }
        try start(address: address, expectedAgent: "Marble")
        let everyoneLink = app.buttons["Everyone"].firstMatch
        check(everyoneLink)
        everyoneLink.tap()
        check(app.navigationBars["Everyone"])
        tab("Agents").tap()
        let dietrich = app.staticTexts["Dietrich"].firstMatch
        for _ in 0..<4 where !dietrich.isHittable { app.swipeUp() }
        XCTAssertTrue(dietrich.isHittable)
        dietrich.tap()
        button("About this agent").tap()
        button("Memory").tap()
        let placeholder = app.textFields["What should Dietrich remember?"]
        for _ in 0..<4 where !placeholder.isHittable { app.swipeUp() }
        XCTAssertTrue(placeholder.isHittable)
        shot("p4-dietrich-memory")
        for _ in 0..<4 where !app.staticTexts["Cobalt project checklist"].firstMatch.isHittable { app.swipeDown() }
        let attribution = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH %@", "Learned from Ada, ")).firstMatch
        check(attribution)
        shot("p3-learned-skill")
        app.staticTexts["Cobalt project checklist"].firstMatch.tap()
        let name = app.textFields["Name"]
        check(name)
        name.tap()
        name.typeText(" for launch")
        button("Share with agents").tap()
        let engineer = app.switches["Engineer"]
        check(engineer)
        engineer.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.5)).tap()
        XCTAssertEqual(engineer.value as? String, "1")
        shot("p3-share-skill")
        back()
        check(button("Share with 1 agent"))
        shot("p4-one-agent")
        button("Save").tap()
        check(app.staticTexts["Cobalt project checklist for launch"])
    }

    func testHostedPrivateMemoryConsent() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_MEMORY_CONSENT_EVIDENCE_URL"] else {
            throw XCTSkip("Requires a local group with a pending private memory request")
        }
        try start(address: address, expectedAgent: "Marble")
        app.staticTexts["Marble"].firstMatch.tap()
        let thread = app.staticTexts["Cobalt group"]
        check(thread)
        thread.tap()
        let choose = app.buttons.matching(NSPredicate(format: "label == %@ AND enabled == YES", "Choose memory")).firstMatch
        check(choose)
        checkCapsule("Choose memory")
        checkCapsule("Not now")
        XCTAssertFalse(app.staticTexts["I plan trips using cobalt maps"].exists)
        shot("p3-memory-consent")
        choose.tap()
        check(app.navigationBars["Allow in this chat"])
        let fact = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "I plan trips using cobalt maps")).firstMatch
        check(fact)
        shot("p3-choose-memory")
        fact.tap()
        let field = app.descendants(matching: .any)["composer.field"].firstMatch
        let readyToType = XCTNSPredicateExpectation(predicate: NSPredicate(format: "hittable == YES"), object: field)
        XCTAssertEqual(XCTWaiter.wait(for: [readyToType], timeout: 5), .completed)
        field.tap()
        field.typeText("Which facts are in my saved memories?")
        button("Send").tap()
        check(app.staticTexts["Memory available."], timeout: 15)
        shot("p3-memory-consent-granted")
    }

    func testHostedAgentCards() throws {
        try start(address: "http://127.0.0.1:4785", expectedAgent: "Engineer")
        let engineer = app.staticTexts["Engineer"].firstMatch
        check(engineer)
        shot("p2-agent-roster")
        engineer.tap()
        button("About this agent").tap()
        check(app.textFields["Name"])
        shot("p2-agent-card")
        let allowed = button("Allowed tools")
        for _ in 0..<4 where !allowed.isHittable { app.swipeUp() }
        allowed.tap()
        let native = app.switches["Native tools"]
        for _ in 0..<4 where !native.isHittable { app.swipeUp() }
        XCTAssertTrue(native.isHittable)
        shot("p2-agent-allowed-tools")
        let duplicate = button("Duplicate agent")
        for _ in 0..<4 where !duplicate.isHittable { app.swipeUp() }
        duplicate.tap()
        check(app.textFields["Name"])
        XCTAssertEqual(app.textFields["Name"].value as? String, "Engineer copy")
        shot("p2-duplicate-agent")
        button("Cancel").tap()
        back()
        back()
        let create = button("New agent")
        for _ in 0..<4 where !create.isHittable { app.swipeUp() }
        create.tap()
        check(app.textFields["Name"])
        shot("p2-new-agent")
        button("Cancel").tap()
    }

    func testHostedAgentImport() throws {
        try start(address: "http://127.0.0.1:4785", expectedAgent: "Engineer")
        let action = button("Import agent")
        for _ in 0..<5 where !action.isHittable { app.swipeUp() }
        action.tap()
        let editor = app.textViews.firstMatch
        check(editor)
        editor.tap()
        editor.typeText(#"{"name":"Sage","role":"Release librarian","persona":"Summarize release notes","glyph":"circle","hue":45,"workspace":""}"#)
        let load = button("Load card")
        if !load.isHittable { app.swipeUp() }
        load.tap()
        let name = app.textFields["Name"]
        check(name)
        XCTAssertEqual(name.value as? String, "Sage")
        XCTAssertEqual(app.textFields["Role"].value as? String, "Release librarian")
        shot("p2-import-agent-preview")
        button("Create").tap()
        check(button("About this agent"), timeout: 35)
        back()
        let imported = app.staticTexts["Sage"].firstMatch
        for _ in 0..<5 where !imported.isHittable { app.swipeUp() }
        check(imported)
        shot("p2-import-agent-roster")
    }

    func testHostedGroupRound() throws {
        try start(address: "http://127.0.0.1:4785", expectedAgent: "Engineer")
        app.staticTexts["Marble"].firstMatch.tap()
        button("chat.compose").tap()
        button("Group chat").tap()
        check(app.staticTexts["Crew presets"])
        button("Launch").tap()
        shot("p2-group-crew-presets")
        let engineer = app.switches["Engineer"]
        if !engineer.isHittable { app.swipeUp() }
        check(engineer)
        XCTAssertEqual(engineer.value as? String, "1")
        shot("p2-group-member-picker")
        app.swipeDown()
        let title = app.textFields["Title"]
        title.tap()
        title.typeText("Launch checklist")
        let goal = app.descendants(matching: .any)["group.goal"].firstMatch
        for _ in 0..<5 where !goal.isHittable { app.swipeUp() }
        goal.tap()
        goal.typeText("Plan the launch")
        let doneWhen = app.descendants(matching: .any)["group.doneWhen"].firstMatch
        doneWhen.tap()
        doneWhen.typeText("Checklist is ready")
        button("Create").tap()
        let field = app.descendants(matching: .any)["composer.field"].firstMatch
        check(field)
        button("Thread info").tap()
        check(app.staticTexts["Lead · Required"])
        shot("p2-group-thread-info")
        let designer = app.switches["Designer"]
        check(designer)
        designer.coordinate(withNormalizedOffset: CGVector(dx: 0.91, dy: 0.5)).tap()
        XCTAssertEqual(designer.value as? String, "0")
        button("Done").tap()
        button("Thread info").tap()
        check(designer)
        XCTAssertEqual(designer.value as? String, "0")
        button("Cancel").tap()
        check(app.staticTexts["Done when, Checklist is ready"])
        shot("p2-group-task-header")
        field.tap()
        field.typeText("@Lead @Engineer @Reviewer Verify the handoff")
        button("Send").tap()
        let tutorial = button("Continue")
        if tutorial.exists { tutorial.tap() }
        let handoff = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "checklist from Lead")).firstMatch
        check(handoff, timeout: 15)
        check(app.staticTexts["I verified Engineer’s checklist."], timeout: 15)
        check(app.staticTexts["Lead suggests adding Researcher"])
        app.swipeDown()
        shot("p2-group-suggestion")
        button("Add").tap()
        XCTAssertTrue(app.staticTexts["Lead suggests adding Researcher"].waitForNonExistence(timeout: 12))
        button("Thread info").tap()
        let researcher = app.switches["Researcher"]
        check(researcher)
        XCTAssertEqual(researcher.value as? String, "1")
        button("Cancel").tap()
        XCTAssertFalse(app.staticTexts["[[PASS]]"].exists)
        shot("p2-group-ordered-round")
        field.tap()
        field.typeText("Close the task")
        button("Send").tap()
        check(app.staticTexts["Task completed"])
        check(app.staticTexts["The launch checklist is ready for review."])
        shot("p2-group-closing-summary")
        back()
        check(app.staticTexts["Launch checklist"])
        shot("p2-group-chats-list")
    }

    func testEveryoneThreads() throws {
        try start(address: "http://127.0.0.1:4785", expectedAgent: "Engineer")
        tab("Everyone").tap()
        let newThread = button("New Everyone thread")
        check(newThread)
        shot("p0-everyone-threads")
        newThread.tap()
        let title = app.alerts.textFields["Thread title"]
        check(title)
        shot("p0-new-thread")
        title.tap()
        let name = "Friday plans \(Int(Date().timeIntervalSince1970))"
        title.typeText(name)
        button("Create").tap()
        let field = app.textFields["Reply in thread"]
        check(field)
        field.tap()
        field.typeText("Verify the handoff")
        button("Send").tap()
        let reviewer = app.staticTexts["I verified Engineer’s checklist."]
        check(reviewer, timeout: 15)
        XCTAssertFalse(app.staticTexts["Dietrich is working…"].exists)
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH %@", "The user is asking")).firstMatch.exists)
        let engineer = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "@reviewer, please verify.")).firstMatch
        let transcript = app.scrollViews.firstMatch
        for _ in 0..<4 where !engineer.isHittable || !reviewer.isHittable {
            transcript.swipeUp(velocity: .slow)
        }
        XCTAssertTrue(engineer.isHittable)
        XCTAssertTrue(reviewer.isHittable)
        shot("p4-everyone-handoff")
        button("Thread options").tap()
        button("Archive").tap()
        check(newThread)
        app.staticTexts["Archived"].tap()
        check(app.staticTexts[name])
        shot("p0-archived")
        button("Restore").tap()
        back()
        check(app.staticTexts[name])
        shot("p0-restored")
        app.staticTexts[name].tap()
        button("Thread options").tap()
        button("Delete Chat").tap()
        button("Delete thread").tap()
        check(newThread)
        XCTAssertFalse(app.staticTexts[name].exists)
        shot("p0-deleted")
    }

    private func openNewAgentChat(_ name: String = "Engineer") {
        let monitor = addUIInterruptionMonitor(withDescription: "Save Password") { alert in
            let dismiss = alert.buttons["Not Now"]
            guard dismiss.exists else { return false }
            dismiss.tap()
            return true
        }
        defer { removeUIInterruptionMonitor(monitor) }
        tab("Chats").tap()
        button("New chat").tap()
        let agents = app.staticTexts.matching(identifier: name)
        func visibleAgent() -> XCUIElement? {
            agents.allElementsBoundByIndex.first(where: \.isHittable)
        }
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        for _ in 0..<6 where visibleAgent() == nil {
            if let notNow = [app, springboard].map({ $0.buttons["Not Now"].firstMatch })
                .first(where: { $0.exists && $0.isHittable }) {
                notNow.tap()
                continue
            }
            app.swipeUp(velocity: .slow)
        }
        guard let agent = visibleAgent() else {
            return XCTFail("Missing visible agent named \(name)")
        }
        agent.tap()
        check(app.textFields["composer.field"])
    }

    private func startHostedChatEvidence() throws {
        let address = try XCTUnwrap(
            ProcessInfo.processInfo.environment["MARBLE_PRIVATE_CHAT_EVIDENCE_URL"],
            "Requires a local named-chat fixture"
        )
        try start(address: address, expectedAgent: "Everyone")
    }

    private func sendEvidencePrompt(_ prompt: String) {
        let composer = app.textFields["composer.field"]
        composer.tap()
        composer.typeText(prompt)
        button("composer.send").tap()
        check(app.staticTexts[prompt])
    }

    func testR9BusyQueuedFollowUp() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_REAL_ATTACHMENTS_URL"] else {
            throw XCTSkip("Requires a real-model host")
        }
        try start(address: address, expectedAgent: "Everyone")
        openNewAgentChat("Engineer")
        let marker = "Lighthouse checklist finished."
        let prompt = "Write 500 words about lighthouses. Finish with a line: \(marker)"
        sendEvidencePrompt(prompt)
        let composer = app.textFields["composer.field"]
        XCTAssertTrue((composer.placeholderValue ?? "").contains("Add a follow-up"))
        let followUp = "Reply with just FOLLOWUP-641."
        composer.typeText(followUp)
        button("composer.send").tap()
        let queued = app.descendants(matching: .any)["transcript.queuedFollowUp"].firstMatch
        check(queued, timeout: 12)
        XCTAssertGreaterThanOrEqual(queued.frame.minY, app.navigationBars.firstMatch.frame.maxY)
        XCTAssertLessThanOrEqual(queued.frame.maxY, composer.frame.minY)
        let sent = app.staticTexts.matching(NSPredicate(format: "label == %@", followUp))
        XCTAssertEqual(sent.count, 1)
        shot("queued-with-clock-during-first-turn")
        let firstReply = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@ AND label != %@", marker, prompt))
        check(firstReply.firstMatch, timeout: 120)
        checkReplyAboveKeyboard(app.staticTexts["FOLLOWUP-641"].firstMatch)
        XCTAssertFalse(queued.exists)
        XCTAssertEqual(sent.count, 1)
        shot("queued-follow-up-answered")
    }

    func testRealModelFirstDefaultReply() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_REAL_FIRST_URL"] else {
            throw XCTSkip("Requires a fresh host configured for a real model")
        }
        try start(address: address, expectedAgent: "Everyone")
        openNewAgentChat("Marble")
        check(app.staticTexts["No messages yet"])
        shot("default-first-empty-chat")
        sendEvidencePrompt("Which planet has the Great Red Spot?")
        checkReplyAboveKeyboard(app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", "Jupiter")).firstMatch)
        shot("default-first-real-model-reply")
    }

    func testRealModelLongTextReplyAboveKeyboard() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_REAL_FIRST_URL"] else {
            throw XCTSkip("Requires a host configured for a real model")
        }
        try start(address: address, expectedAgent: "Everyone")
        openNewAgentChat("Marble")
        sendEvidencePrompt("Write eight two-sentence paragraphs on lighthouse history. End with a new paragraph: End of lighthouse report.")
        let ending = app.staticTexts["End of lighthouse report."].firstMatch
        checkReplyAboveKeyboard(ending)
        shot("long-text-reply-keyboard")
    }

    @MainActor
    func testTwoRealChatsShareOneLiveActivity() async throws {
        try await captureRealChatActivity(agents: ["marble", "engineer"])
    }

    @MainActor
    func testSingleRealChatLiveActivity() async throws {
        try await captureRealChatActivity(agents: ["marble"])
    }

    @MainActor
    func testTwoRealChatsShowMinimalNextToTimer() async throws {
        let environment = ProcessInfo.processInfo.environment
        guard let bundle = environment["MARBLE_OTHER_ACTIVITY_BUNDLE"] else {
            throw XCTSkip("Requires a separate timer app")
        }
        let timer = XCUIApplication(bundleIdentifier: bundle)
        timer.launch()
        check(timer.staticTexts["Proof Timer"])
        defer { timer.terminate() }
        try await captureRealChatActivity(agents: ["marble", "engineer"], minimal: true)
    }

    @MainActor
    private func captureRealChatActivity(agents: [String], minimal: Bool = false) async throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_AGGREGATE_EVIDENCE_URL"] else {
            throw XCTSkip("Requires a host configured for concurrent real turns")
        }
        try start(address: address, expectedAgent: "Everyone")
        func request(_ path: String, _ body: [String: Any]? = nil) async throws -> [String: Any] {
            var request = URLRequest(url: try XCTUnwrap(URL(string: address + path)))
            request.timeoutInterval = 8
            request.setValue("Bearer marble-local-test", forHTTPHeaderField: "Authorization")
            if let body {
                request.httpMethod = "POST"
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                request.httpBody = try JSONSerialization.data(withJSONObject: body)
            }
            let (data, response) = try await URLSession.shared.data(for: request)
            let status = try XCTUnwrap(response as? HTTPURLResponse).statusCode
            XCTAssertTrue((200..<300).contains(status), "\(path): HTTP \(status)")
            return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        }
        var chats: [String] = []
        for agent in agents {
            let result = try await request("/api/conversations", ["marbleId": agent])
            chats.append(try XCTUnwrap((result["conversation"] as? [String: Any])?["id"] as? String))
        }
        for chat in chats {
            _ = try await request("/api/turns", [
                "conversationId": chat,
                "text": "Write a detailed 2,000-word history of the many different kinds of lighthouses, with examples."
            ])
        }
        var conversations: Set<String> = []
        for _ in 0..<12 {
            let state = try await request("/api/state?lean=1")
            let tasks = try XCTUnwrap(state["tasks"] as? [[String: Any]])
            let running = tasks.filter { $0["status"] as? String == "running" }
            conversations = Set(running.compactMap { $0["conversationId"] as? String })
            if Set(chats).isSubset(of: conversations) { break }
            try await Task.sleep(for: .milliseconds(500))
        }
        XCTAssertEqual(Set(chats), conversations, "Only the proof chats must be running")
        print("Running Marble conversations: \(chats.joined(separator: ", "))")
        try await Task.sleep(for: .seconds(2))

        captureLiveActivityScreens(variant: agents.count == 1 ? "Single" : "Multi", minimal: minimal)
        let state = try await request("/api/state?lean=1")
        for task in state["tasks"] as? [[String: Any]] ?? []
            where task["status"] as? String == "running" && chats.contains(task["conversationId"] as? String ?? "") {
            if let id = task["id"] as? String {
                _ = try? await request("/api/tasks/\(id)/cancel", [:])
            }
        }
    }

    private func captureLiveActivityScreens(variant: String, minimal: Bool) {
        XCUIDevice.shared.press(.home)
        if minimal {
            Thread.sleep(forTimeInterval: 5)
            shot("live-\(variant)-minimal")
            app.activate()
            return
        }
        Thread.sleep(forTimeInterval: 2)
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        shot("live-\(variant)-compact")
        springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.035)).press(forDuration: 1)
        shot("live-\(variant)-expanded")
        _ = XCUIDevice.shared.perform(NSSelectorFromString("pressLockButton"))
        Thread.sleep(forTimeInterval: 1)
        _ = XCUIDevice.shared.perform(NSSelectorFromString("pressLockButton"))
        Thread.sleep(forTimeInterval: 1)
        for label in ["Always Allow", "Allow"] {
            let allow = springboard.buttons[label].firstMatch
            if allow.exists { allow.tap() }
        }
        shot("live-\(variant)-lock-screen")
        XCUIDevice.shared.press(.home)
        app.activate()
    }

    private func checkReplyAboveKeyboard(_ reply: XCUIElement) {
        let deadline = Date().addingTimeInterval(90)
        let allow = button("Allow")
        while Date() < deadline && !reply.waitForExistence(timeout: 1) {
            if allow.exists && allow.isHittable { allow.tap() }
        }
        XCTAssertTrue(reply.exists, "Missing final reply text")
        let visible = XCTNSPredicateExpectation(predicate: NSPredicate(format: "isHittable == true"), object: reply)
        XCTAssertEqual(XCTWaiter.wait(for: [visible], timeout: 5), .completed)
        let keyboard = app.keyboards.firstMatch
        let composer = app.textFields["composer.field"]
        XCTAssertTrue(keyboard.isHittable)
        XCTAssertGreaterThanOrEqual(reply.frame.minY, app.navigationBars.firstMatch.frame.maxY)
        XCTAssertLessThanOrEqual(reply.frame.maxY, min(composer.frame.minY, keyboard.frame.minY))
    }

    func testRealModelReadsPhotoAndPDF() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_REAL_ATTACHMENTS_URL"] else {
            throw XCTSkip("Requires a real-model host and photo and PDF fixtures")
        }
        let environment = ProcessInfo.processInfo.environment
        let agent = environment["MARBLE_REAL_ATTACHMENTS_AGENT"] ?? "Engineer"
        let verifyToolReads = environment["MARBLE_VERIFY_ATTACHMENT_TOOL_READS"] == "1"
        try start(address: address, expectedAgent: "Everyone")
        openNewAgentChat(agent)
        button("composer.attach").tap()
        for label in ["Photo Library", "Camera", "Choose File", "Paste Text"] {
            check(button(label))
        }
        shot("attachments-menu")
        button("Photo Library").tap()
        let photo = app.images.matching(NSPredicate(format: "identifier == %@", "PXGGridLayout-Info")).firstMatch
        check(photo)
        photo.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        button("Add").tap()
        let chips = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Remove "))
        check(chips.firstMatch)
        button("composer.attach").tap()
        button("Choose File").tap()
        let file = app.staticTexts["Field Note"].firstMatch
        if !file.exists {
            let browse = app.buttons["Browse"].firstMatch
            if browse.exists { browse.tap() }
            let backToBrowse = app.navigationBars.buttons["Browse"].firstMatch
            if backToBrowse.exists { backToBrowse.tap() }
            let onMyPhone = app.staticTexts["On My iPhone"].firstMatch
            if onMyPhone.exists { onMyPhone.tap() }
        }
        check(file)
        file.tap()
        button("Open").tap()
        check(chips.element(boundBy: 1))
        shot("photo-and-pdf-removable-chips")
        let prompt = verifyToolReads
            ? "Use view_image; read Field_Note.pdf in Python. Two short sentences: photo, crate code and time. End: Review complete."
            : "Photo, crate code, and time? End with: Review complete."
        sendEvidencePrompt(prompt)
        let image = app.images["transcript.attachment-image"].firstMatch
        check(image, timeout: 15)
        XCTAssertGreaterThanOrEqual(image.frame.minY, app.navigationBars.firstMatch.frame.maxY)
        check(app.staticTexts["Field_Note.pdf"])
        shot("photo-and-pdf-sent")
        checkReplyAboveKeyboard(app.staticTexts["Review complete."].firstMatch)
        let photoAnswer = app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@ OR label CONTAINS[c] %@", "deer", "elk")).firstMatch
        check(photoAnswer, timeout: 90)
        if verifyToolReads {
            XCTAssertGreaterThanOrEqual(photoAnswer.frame.minY, app.navigationBars.firstMatch.frame.maxY)
            XCTAssertLessThanOrEqual(photoAnswer.frame.maxY, app.textFields["composer.field"].frame.minY)
        }
        for answer in ["AMBER-731", "06:45"] {
            check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", answer)).firstMatch)
        }
        XCTAssertTrue(app.keyboards.firstMatch.isHittable)
        shot("photo-and-pdf-real-model-reply-keyboard")
        if verifyToolReads {
            let tools = app.buttons.containing(NSPredicate(format: "label BEGINSWITH %@", "Used ")).firstMatch
            check(tools)
            for _ in 0..<4 where tools.frame.minY < app.navigationBars.firstMatch.frame.maxY || !tools.isHittable {
                app.swipeDown(velocity: .slow)
            }
            tools.tap()
            let lastTool = app.buttons.matching(identifier: "transcript.tool.shell")
                .matching(NSPredicate(format: "label CONTAINS %@", "Done")).firstMatch
            let composer = app.textFields["composer.field"]
            check(lastTool)
            if lastTool.frame.maxY > composer.frame.minY {
                app.coordinate(withNormalizedOffset: CGVector(dx: 0.47, dy: 0.47))
                    .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.47, dy: 0.36)))
            }
            let imageTool = app.buttons.containing(NSPredicate(format: "label BEGINSWITH %@", "View image")).firstMatch
            check(imageTool)
            for tool in [imageTool, lastTool] {
                XCTAssertGreaterThanOrEqual(tool.frame.minY, app.navigationBars.firstMatch.frame.maxY)
                XCTAssertLessThanOrEqual(tool.frame.maxY, composer.frame.minY)
            }
            shot("photo-and-pdf-tool-rows")
        }
    }

    func testSentPhotosFitPortraitAndLandscape() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_REAL_ATTACHMENTS_URL"] else {
            throw XCTSkip("Requires a local host and portrait and landscape photo fixtures")
        }
        try start(address: address, expectedAgent: "Everyone")
        openNewAgentChat()
        button("composer.attach").tap()
        button("Photo Library").tap()
        let photos = app.images.matching(NSPredicate(format: "identifier == %@", "PXGGridLayout-Info"))
        for index in 0..<2 {
            let photo = photos.element(boundBy: index)
            check(photo)
            photo.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        }
        button("Add").tap()
        let chips = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Remove "))
        check(chips.element(boundBy: 1))
        button("composer.send").tap()
        let images = app.images.matching(identifier: "transcript.attachment-image")
        check(images.element(boundBy: 1), timeout: 15)
        let frames = (0..<2).map { images.element(boundBy: $0).frame }
        let portrait = frames.min { $0.width / $0.height < $1.width / $1.height }!
        let landscape = frames.max { $0.width / $0.height < $1.width / $1.height }!
        XCTAssertLessThan(portrait.width, portrait.height)
        XCTAssertGreaterThan(landscape.width, landscape.height)
        XCTAssertEqual(portrait.maxX, landscape.maxX, accuracy: 1)
        for frame in frames {
            XCTAssertLessThanOrEqual(max(frame.width, frame.height), 221)
            XCTAssertGreaterThanOrEqual(frame.minY, app.navigationBars.firstMatch.frame.maxY)
        }
        shot("portrait-and-landscape-sent")
    }

    func testComposerCameraAndPaste() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_CLIPBOARD_URL"] else {
            throw XCTSkip("Requires a local host for testing pasted attachments")
        }
        app.launchArguments.append("-MarbleUITestClipboard")
        try start(address: address, expectedAgent: "Everyone")
        openNewAgentChat()
        let add = button("composer.attach")
        add.tap()
        button("Camera").tap()
        let notice = app.staticTexts["Camera is unavailable on this device."]
        check(notice)
        XCTAssertTrue(notice.isHittable)
        shot("camera-unavailable")

        let chip = button("Remove pasted-image.png")
        func pasteImage() {
            add.tap()
            button("Paste Image").tap()
            allowPasteIfPrompted()
            check(chip)
        }
        pasteImage()
        shot("paste-image-chip")
        chip.tap()
        XCTAssertFalse(chip.exists)
        pasteImage()
        let text = "Clipboard proof: Indigo Lantern"
        add.tap()
        button("Paste Text").tap()
        allowPasteIfPrompted()
        let composer = app.textFields["composer.field"]
        XCTAssertEqual(composer.value as? String, text)
        shot("paste-text-composer")
        button("composer.send").tap()
        check(app.staticTexts[text])
        check(app.images["transcript.attachment-image"])
        shot("pasted-image-sent")
    }

    private func allowPasteIfPrompted() {
        let prompt = XCUIApplication(bundleIdentifier: "com.apple.springboard").buttons["Allow Paste"]
        if prompt.waitForExistence(timeout: 3) { prompt.tap() }
    }

    func testHostedNamedChatImage() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_EVIDENCE"] == "1")
        try startHostedChatEvidence()
        openNewAgentChat()
        button("composer.attach").tap()
        check(button("Photo Library"))
        check(button("Choose File"))
        check(button("Paste Text"))
        shot("named-attachment-menu")
        button("Photo Library").tap()
        let photo = app.images.matching(NSPredicate(format: "identifier == %@", "PXGGridLayout-Info")).firstMatch
        check(photo)
        photo.tap()
        button("Add").tap()
        let chip = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Remove ")).firstMatch
        check(chip)
        shot("named-photo-chip")
        let prompt = "Named image proof \(Int(Date().timeIntervalSince1970))"
        sendEvidencePrompt(prompt)
        let image = app.images["transcript.attachment-image"].firstMatch
        check(image, timeout: 15)
        shot("named-image-sent")
        back()
        let chat = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", prompt)).firstMatch
        for _ in 0..<6 where !chat.isHittable { app.swipeUp(velocity: .slow) }
        XCTAssertTrue(chat.isHittable)
        chat.tap()
        check(image, timeout: 15)
        shot("named-image-reopened")
    }

    func testHostedNamedChatSwipeDeletionAndSearch() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_EVIDENCE"] == "1")
        try startHostedChatEvidence()
        openNewAgentChat()
        let prompt = "Named deletion proof \(Int(Date().timeIntervalSince1970))"
        sendEvidencePrompt(prompt)
        if button("Allow").waitForExistence(timeout: 3) { button("Allow").tap() }
        back()
        let chat = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", prompt)).firstMatch
        for _ in 0..<6 where !chat.isHittable { app.swipeUp(velocity: .slow) }
        XCTAssertTrue(chat.isHittable)
        chat.swipeLeft(velocity: .slow)
        check(button("Delete"))
        shot("named-chat-swipe-delete")
        button("Delete").tap()
        let confirmation = app.alerts["Delete chat?"]
        check(confirmation)
        shot("named-chat-confirm-delete")
        confirmation.buttons["Delete"].tap()
        XCTAssertTrue(chat.waitForNonExistence(timeout: 15))
        app.terminate()
        app.launch()
        check(button("Search chats"), timeout: 18)
        button("Search chats").tap()
        let search = app.searchFields["Search all chats"]
        check(search)
        search.tap()
        search.typeText(prompt)
        check(app.staticTexts["No messages found."])
        shot("named-chat-deleted-search-after-relaunch")
    }

    func testHostedNewMarbleChatSeparatesArchivedHistory() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_EVIDENCE"] == "1")
        try startHostedChatEvidence()
        openNewAgentChat("Marble")
        let archivePrompt = "Archived Marble history \(Int(Date().timeIntervalSince1970))"
        sendEvidencePrompt(archivePrompt)
        if button("Allow").waitForExistence(timeout: 3) { button("Allow").tap() }
        button("Chat actions").tap()
        button("Archive").tap()
        back()
        openNewAgentChat("Marble")
        check(app.staticTexts["No messages yet"])
        XCTAssertFalse(app.staticTexts[archivePrompt].exists)
        shot("marble-new-after-archive")
        back()
        tab("Agents").tap()
        let marble = app.staticTexts["Marble"].firstMatch
        check(marble)
        marble.press(forDuration: 1)
        button("Open chat").tap()
        if button("Archived").exists == false {
            app.swipeUp(velocity: .slow)
        }
        check(button("Archived"))
        button("Archived").tap()
        let archived = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", archivePrompt)).firstMatch
        check(archived)
        archived.tap()
        check(app.staticTexts[archivePrompt])
        shot("marble-original-archived-history")
    }

    func testHostedPrivateChatLifecycle() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_PRIVATE_CHAT_EVIDENCE_URL"] else {
            throw XCTSkip("Requires a local private-chat fixture")
        }
        try start(address: address, expectedAgent: "Engineer")
        let prompt = "Private trip notes \(Int(Date().timeIntervalSince1970))"
        app.staticTexts["Engineer"].firstMatch.tap()
        let chats = app.navigationBars.buttons["Chats"]
        check(chats)
        chats.tap()
        button("New chat").tap()
        let composer = app.textFields["composer.field"]
        check(composer)
        composer.tap()
        composer.typeText(prompt)
        button("Send").tap()
        check(app.staticTexts[prompt])
        check(app.staticTexts["Memory not available."].firstMatch, timeout: 15)
        let more = app.navigationBars.buttons["Chat actions"]
        check(more)
        more.tap()
        button("Archive").tap()
        back()
        back()
        app.staticTexts["Marble"].firstMatch.tap()
        button("Archived").tap()
        check(button("Restore"))
        shot("p4-private-archived")
        let archived = app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", prompt)).firstMatch
        check(archived)
        archived.tap()
        check(composer)
        more.tap()
        button("Delete").tap()
        app.buttons.matching(NSPredicate(format: "label == %@", "Delete")).firstMatch.tap()
        check(app.navigationBars["Archived"])
        back()
        button("Recently Deleted").tap()
        let deleted = app.staticTexts.containing(NSPredicate(format: "label CONTAINS[c] %@", prompt)).firstMatch
        check(deleted)
        shot("p4-chat-recently-deleted")
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@ AND label CONTAINS %@", "Restore ", prompt))
            .firstMatch.tap()
        XCTAssertTrue(deleted.waitForNonExistence(timeout: 15))
    }

    func testHostedActivityAndSettings() throws {
        try start()
        tab("Settings").tap()
        check(button("settings.connection"))
        shot("settings")
        button("settings.activity").tap()
        check(app.staticTexts["Needs you"])
        shot("activity")
        button("Review").tap()
        check(app.staticTexts["Review suggestion"].firstMatch)
        shot("confirm-memory")
    }

    func testPairingError() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_PAIRING_EVIDENCE_URL"] else {
            throw XCTSkip("Requires a deliberately delayed local Marble host")
        }
        continueAfterFailure = false
        app.launch()
        let connect = button("Connect to host")
        check(connect)
        connect.tap()
        let host = app.textFields.firstMatch
        check(host)
        check(app.navigationBars["Pair your host"])
        check(app.staticTexts["Host"])
        check(app.staticTexts["Access token"])
        shot("pairing")
        host.tap()
        host.typeText(address)
        let token = app.secureTextFields.firstMatch
        token.tap()
        token.typeText("invalid-test-token")
        if app.keyboards.buttons["Done"].exists { app.keyboards.buttons["Done"].tap() }
        button("Connect").tap()
        check(app.staticTexts["Connecting to your host…"])
        shot("connecting")
        check(app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH %@", "The host rejected that token")).firstMatch)
        check(app.descendants(matching: .any)["pairing.tokenError"].firstMatch)
        XCTAssertFalse(app.descendants(matching: .any)["pairing.hostError"].firstMatch.exists)
        shot("error")
    }

    func testHostedPickerBottom() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_PICKER_INSET_EVIDENCE"] == "1",
                          "Requires a seeded roster that fills the picker")
        try start()
        let newMarble = button("New agent")
        let tab = button("Agents")
        check(tab)
        for _ in 0..<5 {
            app.swipeUp()
            if newMarble.isHittable, newMarble.frame.maxY < tab.frame.minY { break }
        }
        XCTAssertTrue(newMarble.isHittable)
        XCTAssertLessThan(newMarble.frame.maxY, tab.frame.minY)
        shot("picker-bottom")
    }

    func testHostedTablet() throws {
        try start()
        check(app.staticTexts["Choose an agent to start a conversation."])
        shot("ipad-home")
        app.staticTexts["Ada"].firstMatch.tap()
        check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "packing list")).firstMatch)
        XCTAssertTrue(app.staticTexts["Cleo"].firstMatch.isHittable)
        shot("ipad-chat")
    }

    func testHostedAgentCopy() throws {
        try start(expectedAgent: "Marble")
        try XCTSkipUnless(app.frame.width >= 600, "Requires the split-view layout")
        check(app.staticTexts["Start a chat"])
        check(app.staticTexts["Choose an agent to start a conversation."])
        shot("p4-agent-empty")
        let newAgent = button("New agent")
        for _ in 0..<4 where !newAgent.isHittable {
            app.collectionViews.firstMatch.swipeUp()
        }
        check(newAgent)
        shot("p4-new-agent-button")
        newAgent.tap()
        check(app.textFields["Name"])
        shot("p4-new-agent")
    }

    func testHostedXL() throws {
        try start()
        app.swipeUp()
        let create = button("New agent")
        check(create)
        XCTAssertTrue(create.isHittable)
        create.tap()
        check(app.textFields["Name"])
        shot("new-marble-xl")
        app.swipeUp()
        check(app.staticTexts["Avatar"])
        shot("new-marble-xl-scrolled")
    }

    func testHostedRecovery() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_RECOVERY_EVIDENCE_URL"],
              let url = URL(string: address) else {
            throw XCTSkip("Requires the local recovery relay")
        }
        func select(_ mode: String) {
            let changed = expectation(description: "Relay set to \(mode)")
            URLSession.shared.dataTask(with: url.appending(path: "__evidence/\(mode)")) { _, response, _ in
                XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 204)
                changed.fulfill()
            }.resume()
            wait(for: [changed], timeout: 5)
        }

        select("live")
        defer { select("live") }
        try start(address: address)
        app.terminate()
        select("offline")
        app.launch()
        check(app.staticTexts["Marble is offline"], timeout: 15)
        shot("offline")
        app.terminate()
        select("expired")
        app.launch()
        check(button("Replace token"), timeout: 15)
        shot("expired-token")
        button("Replace token").tap()
        check(app.staticTexts["Your host is still saved. Enter a new token to reconnect."])
        shot("replace-token")
    }

    func testHostedTurnPresentation() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE"] == "1",
                          "Requires the local turn presentation fixture")
        let address = try XCTUnwrap(ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE_URL"])
        try start(address: address, expectedAgent: "Marble")
        shot("p4-agents-tab")
        app.staticTexts["Marble"].firstMatch.tap()
        check(button("chat.compose"))
        shot("p4-new-chat-button")
        button("chat.compose").tap()
        check(app.staticTexts["New chat"])
        shot("p4-new-chat-picker")
        button("Private chat").tap()
        let field = app.textFields["composer.field"]
        check(field)
        shot("p4-new-chat-empty")
        field.tap()
        field.typeText("Please check the report.")
        button("Send").tap()
        check(app.staticTexts["Checking the report…"])
        shot("p1-working-line")
        let collapsed = button("Used 2 tools")
        check(collapsed, timeout: 15)
        collapsed.tap()
        let listing = app.buttons.containing(NSPredicate(format: "label CONTAINS %@", "Couldn’t run ls")).firstMatch
        let search = app.buttons.containing(NSPredicate(format: "label CONTAINS %@", "Searched the web")).firstMatch
        check(listing)
        check(search)
        check(app.staticTexts["Running"].firstMatch)
        shot("p4-tools-running")
        let reply = app.staticTexts["The report is ready to review."]
        check(reply, timeout: 20)
        XCTAssertFalse(app.tabBars.firstMatch.exists)
        check(listing)
        check(search)
        shot("p4-tools-settled")
        collapsed.tap()
        shot("p1-tools-collapsed")
        collapsed.tap()
        let failed = listing
        check(failed)
        XCTAssertTrue(app.buttons.containing(NSPredicate(format: "label CONTAINS %@", "Done")).firstMatch.exists)
        shot("p1-tools-expanded")
        failed.tap()
        check(app.staticTexts["ls -l appendix.pdf"])
        check(app.staticTexts["No such file: appendix.pdf"])
        shot("p1-tool-detail")
        button("Done").tap()
        field.tap()
        field.typeText("Check the report failure.")
        button("Send").tap()
        XCTAssertFalse(app.staticTexts["Marble couldn’t finish this reply."].exists)
        check(app.staticTexts["Marble couldn’t finish this reply."], timeout: 20)
        XCTAssertEqual(app.staticTexts.matching(identifier: "Marble couldn’t finish this reply.").count, 1)
        checkCapsule("Retry")
        let continueButton = button("Continue")
        if continueButton.exists { continueButton.tap() }
        shot("p1-named-failure")
    }

    func testHostedInlineApproval() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local turn presentation fixture")
        }
        try start(address: address)
        app.staticTexts["Marble"].firstMatch.tap()
        button("chat.compose").tap()
        button("Private chat").tap()
        let field = app.textFields["composer.field"]
        check(field)
        field.tap()
        field.typeText("Approve the report draft")
        button("Send").tap()
        let approval = app.staticTexts["Write to workspace"]
        check(approval)
        let transcript = app.scrollViews.firstMatch
        let message = transcript.staticTexts["Approve the report draft"]
        let visibleTranscript = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in
            message.isHittable || approval.isHittable
        }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [visibleTranscript], timeout: 5), .completed)
        let approve = button("Allow")
        let decline = button("Deny")
        for _ in 0..<3 where !approve.isHittable { transcript.swipeUp(velocity: .slow) }
        XCTAssertTrue(approve.isHittable)
        XCTAssertGreaterThanOrEqual(decline.frame.minX, app.frame.minX + 16)
        XCTAssertLessThanOrEqual(approve.frame.maxX, app.frame.maxX - 16)
        shot("p4-inline-approval")
        decline.tap()
    }

    func testHostedP5CodeAndComposer() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local turn presentation fixture")
        }
        try start(address: address, expectedAgent: "Marble")
        app.staticTexts["Marble"].firstMatch.tap()
        button("chat.compose").tap()
        button("Private chat").tap()
        let field = app.textFields["composer.field"]
        check(field)
        field.tap()
        field.typeText("Show a wide code sample.")
        button("Send").tap()
        let code = app.scrollViews["chat.code"].firstMatch
        let copy = button("Copy code")
        check(code)
        check(copy)
        XCTAssertEqual(copy.frame.height, 44, accuracy: 1)
        XCTAssertTrue(copy.isHittable)
        shot("p5-code-start")
        code.swipeLeft(velocity: .slow)
        XCTAssertTrue(copy.isHittable)
        shot("p5-code-scrolled")
        copy.tap()
        check(button("Copied"))
        field.tap()
        check(app.keyboards.firstMatch)
        let latest = app.staticTexts["End of code example."].firstMatch
        check(latest)
        XCTAssertTrue(latest.isHittable)
        XCTAssertLessThanOrEqual(latest.frame.maxY, field.frame.minY)
        shot("p5-code-keyboard")
    }

    func testHostedP5EveryoneRouting() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local turn presentation fixture")
        }
        try start(address: address, expectedAgent: "Marble")
        tab("Everyone").tap()
        app.staticTexts["Earlier messages"].tap()
        let field = app.textFields["composer.field"]
        check(field)
        field.tap()
        field.typeText("Which Rust function has a bug?")
        button("Send").tap()
        check(app.staticTexts["Routed to Engineer"].firstMatch)
        shot("p5-everyone-routed")

        let askEveryone = button("Ask everyone")
        check(askEveryone)
        askEveryone.tap()
        XCTAssertTrue((field.value as? String)?.hasPrefix("@everyone") == true)
        field.tap()
        field.typeText("What is one thing to check?")
        button("Send").tap()
        let all = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Asked everyone:")).firstMatch
        check(all)
        shot("p5-everyone-ask-all")
    }

    func testHostedP5AvatarRosterAndHeader() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local turn presentation fixture")
        }
        try start(address: address, expectedAgent: "Engineer")
        let engineer = app.staticTexts["Engineer"].firstMatch
        shot("p5-avatar-roster-idle")
        Thread.sleep(forTimeInterval: 2)
        engineer.tap()
        let field = app.textFields["composer.field"]
        check(field)
        shot("p5-avatar-header-idle")
        field.tap()
        field.typeText("Show the avatar motion in this chat")
        button("Send").tap()
        check(app.descendants(matching: .any)["Engineer is working"].firstMatch)
        shot("p5-avatar-header-working")
        Thread.sleep(forTimeInterval: 2)
        if app.windows.firstMatch.frame.width < 700 {
            back()
            check(app.staticTexts["Working"].firstMatch)
            shot("p5-avatar-roster-working")
            Thread.sleep(forTimeInterval: 1)
            engineer.tap()
        } else {
            shot("p5-avatar-roster-working")
        }
        check(app.staticTexts["The avatar can settle now."].firstMatch, timeout: 18)
        shot("p5-avatar-header-settled")
        Thread.sleep(forTimeInterval: 2)
    }

    func testHostedP5AvatarEveryone() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local turn presentation fixture")
        }
        if ProcessInfo.processInfo.environment["MARBLE_AVATAR_REDUCE_MOTION"] == "1" {
            XCTAssertTrue(UIAccessibility.isReduceMotionEnabled)
        }
        try start(address: address, expectedAgent: "Engineer")
        tab("Everyone").tap()
        app.staticTexts["Earlier messages"].tap()
        let field = app.textFields["composer.field"]
        check(field)
        field.tap()
        field.typeText("@Engineer Show the avatar motion in Everyone")
        button("Send").tap()
        check(app.descendants(matching: .any)["Engineer is working"].firstMatch)
        shot("p5-avatar-everyone-working")
        check(app.staticTexts["The avatar can settle now."].firstMatch, timeout: 18)
        shot("p5-avatar-everyone-settled")
        Thread.sleep(forTimeInterval: 2)
    }

    func testHostedP5PauseAcrossTabs() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_TURN_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local turn presentation fixture")
        }
        try start(address: address, expectedAgent: "Marble")
        tab("Settings").tap()
        let stop = button("settings.stopEverything")
        for _ in 0..<5 where !stop.isHittable { app.swipeUp() }
        XCTAssertTrue(stop.isHittable)
        stop.tap()
        check(app.staticTexts["This cancels every running turn and pauses the host. New messages wait until you resume."])
        shot("p5-stop-confirmation")
        app.buttons.matching(NSPredicate(format: "label == %@ AND identifier != %@",
                                         "Stop everything", "settings.stopEverything")).firstMatch.tap()
        let resume = button("host.resume")
        check(resume)
        shot("p5-settings-paused")
        tab("Everyone").tap()
        check(resume)
        XCTAssertFalse(app.alerts["Couldn’t update threads"].exists)
        shot("p5-everyone-paused")
        resume.tap()
        XCTAssertTrue(resume.waitForNonExistence(timeout: 9))
    }

    func testHostedP5BuildMismatch() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_MISMATCH_EVIDENCE_URL"] else {
            throw XCTSkip("Requires a local host built at a different git commit")
        }
        try start(address: address, expectedAgent: "Marble")
        check(app.descendants(matching: .any)["host.versionMismatch"].firstMatch)
        shot("p5-host-version-mismatch")
    }

    func testHostedNamedStop() throws {
        guard let address = ProcessInfo.processInfo.environment["MARBLE_STREAM_EVIDENCE_URL"] else {
            throw XCTSkip("Requires the local streaming fixture")
        }
        try start(address: address)
        let marble = app.buttons.containing(.staticText, identifier: "Ada").firstMatch
        check(marble)
        marble.tap()
        let composer = app.descendants(matching: .any)["composer.field"].firstMatch
        check(composer)
        composer.tap()
        composer.typeText("Help me pick a shaded walking trail.")
        button("Send").tap()
        let stop = button("Stop")
        check(stop)
        check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "short list of trails")).firstMatch)
        check(app.textFields.containing(NSPredicate(format: "placeholderValue == %@", "Add a follow-up")).firstMatch)
        if button("Hide keyboard").exists { button("Hide keyboard").tap() }
        shot("named-streaming-stop")
        stop.tap()
        XCTAssertTrue(stop.waitForNonExistence(timeout: 15))
        shot("named-stopped")
    }

    func testHostedNamedSteer() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_STEER_EVIDENCE"] == "1",
                          "Requires the local streaming and steering fixture")
        try start()
        let marble = app.buttons.containing(.staticText, identifier: "Ada").firstMatch
        check(marble)
        marble.tap()
        let composer = app.descendants(matching: .any)["composer.field"].firstMatch
        check(composer)
        composer.tap()
        composer.typeText("Plan a walk for this afternoon.")
        button("Send").tap()
        let stop = button("Stop")
        let partial = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "trail by the river")).firstMatch
        check(stop)
        check(partial)
        shot("named-reply-streaming")
        composer.typeText("Choose a shaded trail instead.")
        let steer = button("Steer")
        check(steer)
        XCTAssertTrue(steer.isEnabled)
        XCTAssertTrue(stop.exists)
        shot("named-steer-and-stop")
        steer.tap()
        check(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@",
                                                    "With your correction in mind: Choose a shaded trail instead.")).firstMatch)
        XCTAssertTrue(stop.waitForNonExistence(timeout: 15))
        shot("named-reply-corrected")
    }

    func testEnableReduceMotion() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MARBLE_REDUCE_MOTION_EVIDENCE"] == "1",
                          "Opt-in simulator accessibility setup")
        let settings = XCUIApplication(bundleIdentifier: "com.apple.Preferences")
        settings.launch()
        let accessibility = settings.cells.containing(.staticText, identifier: "Accessibility").firstMatch
        if !accessibility.isHittable { settings.swipeUp() }
        check(accessibility)
        accessibility.tap()
        let motion = settings.cells.containing(.staticText, identifier: "Motion").firstMatch
        if !motion.isHittable { settings.swipeUp() }
        check(motion)
        motion.tap()
        let toggle = settings.switches["Reduce Motion"]
        check(toggle)
        if toggle.value as? String != "1" {
            toggle.coordinate(withNormalizedOffset: CGVector(dx: 0.92, dy: 0.5)).tap()
        }
        let enabled = XCTNSPredicateExpectation(predicate: NSPredicate(format: "value == '1'"), object: toggle)
        XCTAssertEqual(XCTWaiter.wait(for: [enabled], timeout: 5), .completed)
        shot("reduce-motion-enabled")
        settings.terminate()
    }
}
