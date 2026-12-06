import XCTest
@testable import MarbleCore

final class MarbleChatPolishTests: XCTestCase {
    func testAttachmentGridAndFileChipFormatting() {
        XCTAssertEqual(MarbleAttachmentPresentation.gridColumnCount(1), 1)
        XCTAssertEqual(MarbleAttachmentPresentation.gridColumnCount(4), 2)
        XCTAssertEqual(MarbleAttachmentPresentation.fileType(name: "notes.pdf", mediaType: "application/pdf"), "PDF")
        XCTAssertEqual(MarbleAttachmentPresentation.fileType(name: "clip.mov", mediaType: "video/quicktime"), "Video")
        XCTAssertTrue(MarbleAttachment(
            id: "clip", scopeId: "chat", name: "clip.MOV", mediaType: "application/octet-stream",
            sizeBytes: 2_048, isImage: false
        ).isVideo)
        XCTAssertEqual(MarbleAttachmentPresentation.fileSize(2_048), "2.0 KB")
        XCTAssertEqual(
            MarbleAttachmentPresentation.chipText(name: "notes.pdf", mediaType: "application/pdf", sizeBytes: 2_048),
            "notes.pdf, PDF, 2.0 KB"
        )
    }

    func testLinkDetectionHandlesMarkdownAndTrailingPunctuation() {
        XCTAssertEqual(
            MarbleOutputPresentation.links(in: "[Guide](https://example.com/guide) and https://example.org/page."),
            [
                MarbleDetectedLink(title: "Guide", url: "https://example.com/guide"),
                MarbleDetectedLink(title: nil, url: "https://example.org/page")
            ]
        )
    }

    func testLinkDetectionPreservesBalancedParenthesesInExplicitAndBareURLs() {
        XCTAssertEqual(
            MarbleOutputPresentation.links(
                in: "[Mercury](https://en.wikipedia.org/wiki/Mercury_(planet)) and https://en.wikipedia.org/wiki/Mercury_(planet)"
            ),
            [
                MarbleDetectedLink(title: "Mercury", url: "https://en.wikipedia.org/wiki/Mercury_(planet)"),
                MarbleDetectedLink(title: nil, url: "https://en.wikipedia.org/wiki/Mercury_(planet)")
            ]
        )
        XCTAssertEqual(
            MarbleOutputPresentation.links(
                in: "https://en.wikipedia.org/wiki/Mercury_(planet) then [Mercury](https://en.wikipedia.org/wiki/Mercury_(planet))"
            ).map(\.title),
            [nil, "Mercury"]
        )
    }

    func testLongOutputHasBoundedPreviewAndShowMoreState() {
        let output = String(repeating: "x", count: 9)
        XCTAssertFalse(MarbleOutputPresentation.isCapped(output, limit: 10))
        XCTAssertTrue(MarbleOutputPresentation.isCapped(output, limit: 8))
        XCTAssertEqual(MarbleOutputPresentation.preview(output, limit: 4), "xxxx")
    }

    func testReasoningIsDeduplicatedAndDurationLabelIsCompact() {
        XCTAssertEqual(
            MarbleReasoningPresentation.combine(["First thought.\n\nSecond thought.", "first thought."]),
            "First thought.\n\nSecond thought."
        )
        XCTAssertEqual(MarbleReasoningPresentation.title(duration: nil), "Thought")
        XCTAssertEqual(MarbleReasoningPresentation.title(duration: 42), "Thought for 42s")
        XCTAssertEqual(MarbleReasoningPresentation.title(duration: 72), "Thought for 1m 12s")
    }

    func testSwitcherFiltersGroupAndFilterChatsByProjectOrGroup() {
        let design = MarbleConversation(
            id: "design-chat", title: "Design", taskIds: [], updatedAt: 3,
            projectId: "project-design", projectName: "Design"
        )
        let research = MarbleConversation(
            id: "research-chat", title: "Research", taskIds: [], updatedAt: 2,
            groupId: "group-research", groupName: "Research team"
        )
        let teamProject = MarbleConversation(
            id: "team-chat", title: "Team", taskIds: [], updatedAt: 1,
            projectId: "project-design", projectName: "Design",
            groupId: "group-design-team", groupName: "Design team"
        )
        let filters = MarbleChatSwitcher.filters(for: [design, research, teamProject], ownerNames: [:])
        XCTAssertEqual(filters, [
            MarbleChatSwitcherFilter(id: "all", title: "All"),
            MarbleChatSwitcherFilter(id: "project:project-design", title: "Design"),
            MarbleChatSwitcherFilter(id: "group:group-design-team", title: "Design team"),
            MarbleChatSwitcherFilter(id: "group:group-research", title: "Research team")
        ])
        XCTAssertEqual(MarbleChatSwitcher.filtered([design, research, teamProject],
                                                   by: "project:project-design", ownerNames: [:]),
                       [design, teamProject])
        XCTAssertEqual(MarbleChatSwitcher.filtered([design, research, teamProject],
                                                   by: "group:group-design-team", ownerNames: [:]),
                       [teamProject])
        XCTAssertEqual(MarbleChatSwitcher.filtered([design, research, teamProject], by: "all", ownerNames: [:]),
                       [design, research, teamProject])
    }

    func testSwitcherFallsBackToOwnerWhenProjectAndGroupAreUnavailable() {
        let conversation = MarbleConversation(
            id: "research-chat", title: "Research", taskIds: [], updatedAt: 2, marbleId: "researcher"
        )
        XCTAssertEqual(
            MarbleChatSwitcher.filters(for: [conversation], ownerNames: ["researcher": "Researcher"]),
            [
                MarbleChatSwitcherFilter(id: "all", title: "All"),
                MarbleChatSwitcherFilter(id: "owner:researcher", title: "Researcher")
            ]
        )
    }

    func testOpenChatsFallbackOrderReopenAndClose() {
        let oldest = MarbleConversation(id: "oldest", title: "Oldest", taskIds: [], updatedAt: 1)
        let newest = MarbleConversation(id: "newest", title: "Newest", taskIds: [], updatedAt: 3)
        let middle = MarbleConversation(id: "middle", title: "Middle", taskIds: [], updatedAt: 2)
        let conversations = [oldest, newest, middle]

        XCTAssertEqual(MarbleOpenChats.orderedIDs(stored: nil, conversations: conversations),
                       ["newest", "middle", "oldest"])
        XCTAssertEqual(MarbleOpenChats.orderedIDs(stored: [], conversations: conversations), [])
        XCTAssertEqual(MarbleOpenChats.orderedIDs(
            stored: ["oldest", "missing", "oldest", "newest"], conversations: conversations
        ), ["oldest", "newest"])
        XCTAssertEqual(MarbleOpenChats.opened("middle", among: ["newest", "middle"]), ["middle", "newest"])
        XCTAssertEqual(MarbleOpenChats.closed("middle", from: ["middle", "newest"]), ["newest"])
    }

    func testOpenChatStorageDistinguishesUninitializedFromExplicitlyEmpty() {
        XCTAssertNil(MarbleOpenChats.decode(""))
        XCTAssertEqual(MarbleOpenChats.decode(MarbleOpenChats.encode([])), [])
        XCTAssertEqual(MarbleOpenChats.decode(MarbleOpenChats.encode(["newest", "older"])),
                       ["newest", "older"])
    }

    func testCodeHighlightRecognizesKeywordsStringsNumbersAndComments() {
        let tokens = MarbleCodeHighlight.tokens(in: "let count = 42 // done")
        XCTAssertTrue(tokens.contains(.init(text: "let", kind: .keyword)))
        XCTAssertTrue(tokens.contains(.init(text: "42", kind: .number)))
        XCTAssertTrue(tokens.contains(.init(text: "// done", kind: .comment)))
        XCTAssertEqual(MarbleCodeHighlight.tokens(in: #"print("hi")"#)
            .first(where: { $0.kind == .string })?.text, #""hi""#)
    }
}
