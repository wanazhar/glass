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
}
