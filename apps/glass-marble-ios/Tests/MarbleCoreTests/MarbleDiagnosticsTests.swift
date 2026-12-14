import Foundation
import XCTest
@testable import MarbleCore

final class MarbleDiagnosticsTests: XCTestCase {
    func testFreeformDiagnosticCopyBecomesMetadataBeforeDisk() {
        let text = "typed-secret-東京🙂"
        let redacted = MarbleDiagnostics.redactedDiagnosticFields([
            "title": "Private conversation \(text)",
            "body": "Reply preview \(text)",
            "needsYouReason": "type \(text) in Terminal",
            "record": ["fields": ["body": "uploaded preview \(text)"]],
            "status": "posted",
        ])

        let encoded = String(describing: redacted)
        XCTAssertFalse(encoded.contains("typed-secret"), encoded)
        for key in ["title", "body", "needsYouReason"] {
            let metadata = redacted[key] as? [String: Any]
            XCTAssertEqual(metadata?["redacted"] as? Bool, true, "\(key): \(redacted)")
            XCTAssertEqual(metadata?["kind"] as? String, "freeformContent", "\(key): \(redacted)")
            XCTAssertNotNil(metadata?["lengthBytes"] as? Int, "\(key): \(redacted)")
        }
        let nestedRecord = redacted["record"] as? [String: Any]
        let nestedFields = nestedRecord?["fields"] as? [String: Any]
        let nestedBody = nestedFields?["body"] as? [String: Any]
        XCTAssertEqual(nestedBody?["kind"] as? String, "freeformContent")
        XCTAssertEqual(redacted["status"] as? String, "posted")

        let twice = MarbleDiagnostics.redactedDiagnosticFields([
            "body": redacted["body"] ?? [:],
        ])
        XCTAssertEqual(
            String(describing: twice["body"]),
            String(describing: redacted["body"])
        )
    }

    func testCredentialPatternsAndURLUserinfoAreStillRedacted() {
        let redacted = MarbleDiagnostics.redactedDiagnosticFields([
            "error": "curl failed for https://user:webhook-secret@example.com/hook?token=abc12345",
            "token": "device-token",
        ])

        let encoded = String(describing: redacted)
        XCTAssertFalse(encoded.contains("webhook-secret"), encoded)
        XCTAssertFalse(encoded.contains("abc12345"), encoded)
        XCTAssertFalse(encoded.contains("device-token"), encoded)
        XCTAssertTrue(encoded.contains("[redacted-auth]@example.com"), encoded)
    }

    func testOutboxScrubbingCarriesAcknowledgedRowsAcrossChangedByteLengths() {
        let first = #"{"kind":"approval","fields":{"body":"secret body","status":"posted"}}"#
        let second = #"{"kind":"state","fields":{"status":"ready"}}"#
        let original = Data((first + "\n" + second + "\n").utf8)
        let acknowledgedEnd = first.utf8.count + 1

        let scrubbed = MarbleDiagnostics.scrubbedOutbox(
            data: original,
            uploadedOffset: acknowledgedEnd
        )

        let firstScrubbedEnd = scrubbed.data.firstIndex(of: UInt8(ascii: "\n")).map { $0 + 1 }
        XCTAssertEqual(scrubbed.uploadedOffset, firstScrubbedEnd)
        let pending = scrubbed.data.subdata(in: scrubbed.uploadedOffset..<scrubbed.data.count)
        let pendingText = String(decoding: pending, as: UTF8.self)
        XCTAssertTrue(pendingText.contains("\"kind\":\"state\""), pendingText)
        XCTAssertFalse(pendingText.contains("\"kind\":\"approval\""), pendingText)
        XCTAssertFalse(String(decoding: scrubbed.data, as: UTF8.self).contains("secret body"))

        let partialCursor = MarbleDiagnostics.scrubbedOutbox(data: original, uploadedOffset: 5)
        XCTAssertEqual(partialCursor.uploadedOffset, firstScrubbedEnd)
        let unuploaded = MarbleDiagnostics.scrubbedOutbox(data: original, uploadedOffset: 0)
        XCTAssertEqual(unuploaded.uploadedOffset, 0)
        let staleCursor = MarbleDiagnostics.scrubbedOutbox(
            data: original,
            uploadedOffset: original.count + 1
        )
        XCTAssertEqual(staleCursor.uploadedOffset, 0)
    }

    func testFailedOutboxRewriteDoesNotProduceACursorCommit() {
        let original = Data(#"{"kind":"approval","fields":{"body":"secret body","status":"posted"}}"#.utf8)
            + Data("\n".utf8)
        let fileURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("marble-diagnostics-test-\(UUID().uuidString)")
        var attemptedWrite = false

        let rewritten = MarbleDiagnostics.rewrittenOutboxIfPersisted(
            data: original,
            uploadedOffset: original.count,
            fileURL: fileURL,
            write: { _, _ in
                attemptedWrite = true
                throw NSError(domain: "MarbleDiagnosticsTests", code: 1)
            }
        )

        XCTAssertTrue(attemptedWrite)
        XCTAssertNil(rewritten)
    }
}
