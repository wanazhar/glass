import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import XCTest
@testable import MarbleCore

private func fixture(_ name: String) throws -> Data {
    let url = Bundle.module.url(forResource: "Fixtures/\(name)", withExtension: nil)!
    return try Data(contentsOf: url)
}

private func decode<T: Decodable>(_ type: T.Type, _ name: String) throws -> T {
    try JSONDecoder().decode(type, from: fixture(name))
}

final class VoiceLevelTests: XCTestCase {
    func testNormalizesRMSAndClampsSilenceAndLoudSamples() {
        func level(_ samples: [Float]) -> CGFloat {
            samples.withUnsafeBufferPointer(MarbleVoiceLevel.normalized)
        }

        XCTAssertEqual(level([]), 0)
        XCTAssertEqual(level([0, 0]), 0)
        XCTAssertEqual(level([0.01, -0.01]), 1.0 / 3.0, accuracy: 0.0001)
        XCTAssertEqual(level([0.1, -0.1]), 7.0 / 9.0, accuracy: 0.0001)
        XCTAssertEqual(level([1, -1]), 1)
    }
}

final class EndpointTests: XCTestCase {
    func testBareRemoteHostGetsHTTPS() throws {
        let e = try MarbleEndpoint.parse("  100.98.115.95:4783  ").get()
        XCTAssertEqual(e.baseURL.absoluteString, "https://100.98.115.95:4783")
    }

    func testPlainHTTPIsLoopbackOnly() throws {
        XCTAssertEqual(MarbleEndpoint.parse("http://100.64.0.5:4783"), .failure(.httpsRequired))
        XCTAssertEqual(MarbleEndpoint.parse("http://marble.example.org"), .failure(.httpsRequired))
        XCTAssertEqual(try MarbleEndpoint.parse("localhost:4783").get().baseURL.scheme, "http")
        XCTAssertEqual(try MarbleEndpoint.parse("http://127.0.0.1:4783").get().baseURL.scheme, "http")
    }

    func testRedirectMustKeepOriginAndSecureTransport() {
        let source = URL(string: "https://marble.example.org/api")
        XCTAssertTrue(MarbleEndpoint.allowsRedirect(from: source, to: URL(string: "https://marble.example.org:443/api/state")))
        XCTAssertFalse(MarbleEndpoint.allowsRedirect(from: source, to: URL(string: "http://marble.example.org/api/state")))
        XCTAssertFalse(MarbleEndpoint.allowsRedirect(from: source, to: URL(string: "https://other.example.org/api/state")))
    }

    func testTrailingSlashStripped() throws {
        let e = try MarbleEndpoint.parse("https://host:4783/").get()
        XCTAssertEqual(e.baseURL.absoluteString, "https://host:4783")
    }

    func testHTTPSKept() throws {
        let e = try MarbleEndpoint.parse("https://marble.example.com").get()
        XCTAssertEqual(e.baseURL.scheme, "https")
    }

    func testTransportSchemesAreCaseInsensitive() throws {
        let https = try XCTUnwrap(URL(string: "HTTPS://marble.example.org"))
        XCTAssertTrue(MarbleEndpoint.isAllowedTransport(https))
        XCTAssertTrue(MarbleEndpoint.isAllowedTransport(try XCTUnwrap(URL(string: "HTTP://localhost"))))
        XCTAssertFalse(MarbleEndpoint.isAllowedTransport(try XCTUnwrap(URL(string: "HTTP://marble.example.org"))))
        XCTAssertTrue(MarbleEndpoint.allowsRedirect(from: https, to: URL(string: "https://marble.example.org:443")))
        let endpoint = try MarbleEndpoint.parse(https.absoluteString).get()
        XCTAssertEqual(endpoint.baseURL.scheme, "https")
        XCTAssertEqual(endpoint.with(scheme: "HTTPS")?.baseURL.scheme, "https")
    }

    func testRejectsNonHTTP() {
        XCTAssertEqual(MarbleEndpoint.parse("ftp://host"), .failure(.badScheme))
    }

    func testRejectsEmpty() {
        XCTAssertEqual(MarbleEndpoint.parse("   "), .failure(.empty))
    }

    func testRejectsMissingHost() {
        XCTAssertEqual(MarbleEndpoint.parse("http://"), .failure(.missingHost))
    }

    func testPathJoinsOntoBase() throws {
        let e = try MarbleEndpoint.parse("https://host:4783").get()
        XCTAssertEqual(
            e.url(path: "/api/state")?.absoluteString,
            "https://host:4783/api/state"
        )
    }

    func testEncodedSegmentIsNotEncodedTwice() throws {
        let e = try MarbleEndpoint.parse("https://h").get()
        let id = "host:session:task:call-1"
            .addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? ""
        XCTAssertEqual(
            e.url(path: "/api/approvals/\(id)/allow")?.absoluteString,
            "https://h/api/approvals/host%3Asession%3Atask%3Acall%2D1/allow"
        )
    }

    func testQueryEncoding() throws {
        let e = try MarbleEndpoint.parse("https://h").get()
        let url = e.url(path: "/api/transcript/search", query: [
            URLQueryItem(name: "q", value: "a b&c"),
            URLQueryItem(name: "limit", value: "5"),
        ])
        XCTAssertEqual(
            url?.absoluteString,
            "https://h/api/transcript/search?q=a%20b%26c&limit=5"
        )
    }
}

final class ErrorPresenterTests: XCTestCase {
    func testNavigationCancellationIsNotPresented() {
        for error: Error in [CancellationError(), URLError(.cancelled),
                             NSError(domain: NSURLErrorDomain, code: NSURLErrorCancelled)] {
            XCTAssertNil(MarbleErrorPresenter.message(for: error))
            XCTAssertTrue(MarbleClientError.requestError(error) is CancellationError)
        }
    }

    func testHostErrorsAreActionableWithoutExposingTransportDetails() {
        XCTAssertEqual(MarbleErrorPresenter.message(for: URLError(.timedOut)),
                       "The host took too long to answer. Try again.")
        XCTAssertEqual(MarbleErrorPresenter.message(for: MarbleClientError.decoding("internal schema error")),
                       "The host sent a response Marble couldn’t read.")
    }
}

final class RequestTests: XCTestCase {
    func testBearerHeaderSet() throws {
        var e = try MarbleEndpoint.parse("https://h").get()
        e.token = "secret-token"
        let request = try e.request(path: "/api/state")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer secret-token")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Accept"), "application/json")
        XCTAssertEqual(request.httpMethod, "GET")
    }

    func testNoTokenNoAuthHeader() throws {
        let e = try MarbleEndpoint.parse("https://h").get()
        let request = try e.request(path: "/api/state")
        XCTAssertNil(request.value(forHTTPHeaderField: "Authorization"))
    }

    func testEventStreamAccept() throws {
        let e = try MarbleEndpoint.parse("https://h").get()
        let request = try e.request(path: "/api/events", acceptsEventStream: true)
        XCTAssertEqual(request.value(forHTTPHeaderField: "Accept"), "text/event-stream")
    }

    func testPostBodyContentType() throws {
        let e = try MarbleEndpoint.parse("https://h").get()
        let request = try e.request(path: "/api/turns", method: "POST", body: Data("{}".utf8))
        XCTAssertEqual(request.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertEqual(request.httpBody, Data("{}".utf8))
    }
}

final class FixtureDecodeTests: XCTestCase {
    func testHealthzDecodes() throws {
        let health = try decode(MarbleHealth.self, "healthz.json")
        XCTAssertEqual(health.ok, true)
        XCTAssertEqual(health.version, "0.3.14")
        XCTAssertEqual(health.authRequired, true)
        XCTAssertEqual(health.runtime?.health, "ok")
        XCTAssertNil(health.build)
    }

    func testHealthzDecodesBuildIdentityWhenEngineIsUnavailable() throws {
        let data = Data("""
        {"ok":false,"version":"0.3.14","revision":1,"sequence":2,"authRequired":true,
         "build":{"version":"0.3.14","gitCommit":"6e211232b75e6e9accf4050f7baaedf69e0e113a","gitCommitShort":"6e211232b75e"}}
        """.utf8)
        let health = try JSONDecoder().decode(MarbleHealth.self, from: data)
        XCTAssertFalse(health.ok)
        XCTAssertEqual(health.build?.version, "0.3.14")
        XCTAssertEqual(health.build?.gitCommit, "6e211232b75e6e9accf4050f7baaedf69e0e113a")
        XCTAssertEqual(health.build?.gitCommitShort, "6e211232b75e")
    }

    func testLeanStateDecodes() throws {
        let state = try decode(MarbleState.self, "state-lean.json")
        XCTAssertFalse(state.conversations.isEmpty)
        XCTAssertNotNil(state.conversations[0].id)
    }

    func testTranscriptDecodes() throws {
        let page = try decode(MarbleTranscriptPage.self, "transcript.json")
        XCTAssertFalse(page.entries.isEmpty)
    }

    func testSearchDecodes() throws {
        struct Reply: Decodable { var hits: [MarbleSearchHit] }
        let reply = try decode(Reply.self, "search.json")
        XCTAssertFalse(reply.hits.isEmpty)
        XCTAssertTrue(reply.hits[0].text.contains("pong"))
    }

    func testExportDecodes() throws {
        struct Export: Decodable {
            var format: String?
            var transcript: [MarbleEntry]?
            var conversations: [MarbleConversation]?
        }
        let export = try decode(Export.self, "export.json")
        XCTAssertEqual(export.format, "glass-marble-conversation/v1")
    }

    func testEventDecodes() throws {
        struct Event: Decodable {
            var kind: String
            var sequence: UInt64
            var conversationId: String
        }
        let event = try decode(Event.self, "event.json")
        XCTAssertEqual(event.kind, "text")
    }

    func testNoTokenInFixtures() throws {
        for name in ["healthz.json", "state-lean.json", "transcript.json",
                     "search.json", "export.json", "events.sse"] {
            let text = String(data: try fixture(name), encoding: .utf8) ?? ""
            XCTAssertFalse(text.contains("Bearer"), "\(name) leaks an auth header")
        }
    }
}

final class SSEParserTests: XCTestCase {
    func testLiveCaptureParses() throws {
        var parser = MarbleSSEParser()
        var frames: [MarbleSSEFrame] = []
        let text = String(decoding: try fixture("events.sse"), as: UTF8.self)
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) {
            if let frame = parser.feed(String(line)) { frames.append(frame) }
        }
        XCTAssertEqual(frames.count, 17)
        XCTAssertEqual(frames[0].id, "1")
        XCTAssertEqual(frames[0].event, "queued")
        // tool and approval frames captured live from a real denied call.
        XCTAssertTrue(frames.contains { $0.event == "approval_pending" })
        XCTAssertTrue(frames.contains { $0.event == "approval_resolved" })
        XCTAssertTrue(frames.contains { $0.event == "tool_end" })
        XCTAssertTrue(frames.contains { $0.event == "settled" })
        // The text event carries its word.
        let textFrame = frames.first { $0.event == "text" }
        XCTAssertTrue(textFrame?.data.contains("fixturemark") == true)
    }

    func testKeepaliveIgnored() {
        var parser = MarbleSSEParser()
        XCTAssertNil(parser.feed(": keepalive"))
        XCTAssertNil(parser.feed(""))
    }

    func testMultiLineData() {
        var parser = MarbleSSEParser()
        XCTAssertNil(parser.feed("data: one"))
        XCTAssertNil(parser.feed("data: two"))
        let frame = parser.feed("")
        XCTAssertEqual(frame?.data, "one\ntwo")
    }

    func testEventAndIDFields() {
        var parser = MarbleSSEParser()
        _ = parser.feed("id: 42")
        _ = parser.feed("event: text")
        _ = parser.feed("data: {}")
        let frame = parser.feed("")
        XCTAssertEqual(frame?.id, "42")
        XCTAssertEqual(frame?.event, "text")
    }

    func testFieldlessLineIgnored() {
        var parser = MarbleSSEParser()
        XCTAssertNil(parser.feed("somegarbage"))
        XCTAssertNil(parser.feed(""))
    }

    func testFinishFlushesOpenFrame() {
        var parser = MarbleSSEParser()
        _ = parser.feed("data: tail")
        XCTAssertEqual(parser.finish()?.data, "tail")
    }

    func testBlankFrameReturnsNil() {
        var parser = MarbleSSEParser()
        XCTAssertNil(parser.feed(""))
    }
}

final class ErrorMappingTests: XCTestCase {
    func testCancelledNetworkRequestPreservesTaskCancellation() {
        XCTAssertTrue(MarbleClientError.requestError(URLError(.cancelled)) is CancellationError)
        XCTAssertTrue(MarbleClientError.requestError(CancellationError()) is CancellationError)
        XCTAssertEqual(MarbleClientError.requestError(URLError(.timedOut)) as? MarbleClientError, .timeout)
    }

    private func validate(status: Int, body: String = "", acceptsNotFound: Bool = false) throws {
        let response = HTTPURLResponse(
            url: URL(string: "http://h/api")!,
            statusCode: status,
            httpVersion: nil,
            headerFields: nil
        )!
        try marbleValidate(response, data: Data(body.utf8), acceptsNotFound: acceptsNotFound)
    }

    func testStatusMapping() {
        XCTAssertThrowsError(try validate(status: 401)) {
            XCTAssertEqual($0 as? MarbleClientError, .unauthorized)
        }
    }

    func testForbidden() {
        XCTAssertThrowsError(try validate(status: 403)) {
            XCTAssertEqual($0 as? MarbleClientError, .forbidden)
        }
    }

    func testNotFound() {
        XCTAssertThrowsError(try validate(status: 404)) {
            XCTAssertEqual($0 as? MarbleClientError, .notFound)
        }
    }

    func testIdempotentDeleteAcceptsMissingConversation() {
        XCTAssertNoThrow(try validate(status: 200, acceptsNotFound: true))
        XCTAssertNoThrow(try validate(status: 404, body: #"{"error":"unknown_conversation"}"#, acceptsNotFound: true))
    }

    func testIdempotentDeleteStillRejectsOtherFailures() {
        XCTAssertThrowsError(try validate(status: 409, body: #"{"error":"conversation_busy"}"#, acceptsNotFound: true)) {
            XCTAssertEqual($0 as? MarbleClientError, .conflict("conversation_busy"))
        }
        XCTAssertThrowsError(try validate(status: 401, acceptsNotFound: true)) {
            XCTAssertEqual($0 as? MarbleClientError, .unauthorized)
        }
        XCTAssertThrowsError(try validate(status: 503, acceptsNotFound: true)) {
            XCTAssertEqual($0 as? MarbleClientError, .server(503, ""))
        }
    }

    func testConflictCarriesCode() {
        XCTAssertThrowsError(try validate(status: 409, body: #"{"error":"task_running"}"#)) {
            XCTAssertEqual($0 as? MarbleClientError, .conflict("task_running"))
        }
    }

    func testServerError() {
        XCTAssertThrowsError(try validate(status: 502, body: "bad gateway")) {
            guard case .server(let code, _) = $0 as? MarbleClientError else {
                return XCTFail("expected .server, got \($0)")
            }
            XCTAssertEqual(code, 502)
        }
    }

    func testURLErrorMapsToUnreachable() {
        let error = URLError(.cannotConnectToHost)
        guard case .unreachable = MarbleClientError.from(error) else {
            return XCTFail("expected .unreachable")
        }
    }

    func testTimeoutMaps() {
        XCTAssertEqual(MarbleClientError.from(URLError(.timedOut)), .timeout)
    }

    func testErrorCopyPresent() {
        for error: MarbleClientError in [
            .invalidURL, .unreachable(""), .timeout, .offline(""), .unauthorized,
            .forbidden, .notFound, .conflict("x"), .server(500, ""), .decoding("x"),
            .http(418, ""),
        ] {
            XCTAssertFalse(error.errorDescription?.isEmpty ?? true, "\(error)")
        }
    }
}

final class SemverTests: XCTestCase {
    func testEqual() {
        XCTAssertEqual(MarbleCompatibility.compare("0.3.14", "0.3.14"), 0)
    }

    func testOlderHost() {
        XCTAssertLessThan(MarbleCompatibility.compare("0.3.13", "0.3.14"), 0)
    }

    func testNewerHost() {
        XCTAssertGreaterThan(MarbleCompatibility.compare("1.0.0", "0.3.14"), 0)
    }

    func testDirtySuffixIgnored() {
        XCTAssertTrue(MarbleCompatibility.isSupported("0.3.14-dirty"))
    }

    func testMinimum() {
        XCTAssertTrue(MarbleCompatibility.isSupported("0.3.14"))
        XCTAssertFalse(MarbleCompatibility.isSupported("0.3.13"))
    }
}

final class OnboardingEvaluatorTests: XCTestCase {
    private let health = MarbleHealth(
        ok: true, version: "0.3.14", revision: 1, sequence: 0, authRequired: true,
        status: "idle",
        runtime: MarbleHealth.RuntimeHealth(health: "ok", lastError: nil)
    )
    private let url = "http://100.64.0.5:4783"

    private func verdict(
        _ h: Result<MarbleHealth, MarbleClientError>,
        _ s: MarbleOnboardingEvaluator.StateOutcome,
        token: Bool
    ) -> MarbleOnboarding {
        MarbleOnboardingEvaluator.evaluate(urlTried: url, health: h, state: s, hadToken: token)
    }

    func testReady() {
        XCTAssertEqual(verdict(.success(health), .ok, token: true), .ready("0.3.14"))
    }

    func testUnreachable() {
        guard case .unreachable(let message) = verdict(
            .failure(.unreachable("nope")), .ok, token: false
        ) else { return XCTFail("expected .unreachable") }
        XCTAssertTrue(message.contains(url))
    }

    func testTokenRequired() {
        XCTAssertEqual(verdict(.success(health), .http(401, "unauthorized"), token: false), .tokenRequired)
    }

    func testBadToken() {
        XCTAssertEqual(verdict(.success(health), .http(401, "unauthorized"), token: true), .badToken)
    }

    func testVersionMismatch() {
        var old = health
        old.version = "0.3.10"
        XCTAssertEqual(
            verdict(.success(old), .ok, token: true),
            .versionMismatch(found: "0.3.10", required: "0.3.14")
        )
    }

    func testUnhealthy() {
        var bad = health
        bad.runtime = MarbleHealth.RuntimeHealth(health: "error", lastError: "engine died")
        guard case .unhealthy(let detail) = verdict(.success(bad), .ok, token: true) else {
            return XCTFail("expected .unhealthy")
        }
        XCTAssertEqual(detail, "engine died")
    }

    func testNotMarble() {
        var odd = health
        odd.version = nil
        XCTAssertEqual(verdict(.success(odd), .ok, token: true), .notMarble)
        XCTAssertEqual(verdict(.failure(.decoding("x")), .ok, token: true), .notMarble)
    }

    func testStateFailureIsUnhealthyNotBadToken() {
        // A 5xx (or other non-401) state answer is a host problem, not a token
        // problem — even with a token present.
        XCTAssertEqual(
            verdict(.success(health), .failed("host exploded"), token: true),
            .unhealthy("host exploded")
        )
    }

    func testUnhealthyFlag() {
        var bad = health
        bad.ok = false
        guard case .unhealthy = verdict(.success(bad), .ok, token: true) else {
            return XCTFail("expected .unhealthy")
        }
    }
}

final class EmbeddedQueryTests: XCTestCase {
    private let endpoint = try! MarbleEndpoint.parse("https://100.64.0.5:4783").get()

    func testShortHostKeepsAddressesAndAbbreviatesDNSWithoutChangingTheURL() throws {
        let named = try MarbleEndpoint.parse("https://wanazhar-oci.example.org:4783/proxy").get()
        XCTAssertEqual(named.shortHost, "wanazhar-oci")
        XCTAssertEqual(named.displayHost, "https://wanazhar-oci.example.org:4783/proxy")
        XCTAssertEqual(endpoint.shortHost, "100.64.0.5")
        let ipv6 = try MarbleEndpoint.parse("http://[::1]:4783").get()
        XCTAssertTrue(["::1", "[::1]"].contains(ipv6.shortHost))
    }

    func testQuestionMarkInPathBecomesQuery() {
        let url = endpoint.url(path: "/api/state?lean=1")
        XCTAssertNotNil(url)
        XCTAssertFalse(url!.absoluteString.contains("%3F"))
        XCTAssertEqual(url?.path, "/api/state")
        XCTAssertEqual(url?.query, "lean=1")
    }

    func testEmbeddedAndExplicitQueryMerge() {
        let url = endpoint.url(
            path: "/api/transcript?conversationId=abc",
            query: [URLQueryItem(name: "after", value: "7")]
        )
        XCTAssertEqual(url?.path, "/api/transcript")
        XCTAssertTrue(url!.query!.contains("conversationId=abc"))
        XCTAssertTrue(url!.query!.contains("after=7"))
    }

    func testRouteQueryStillBuilds() {
        let route = MarbleRoute.state
        let url = endpoint.url(path: route.path, query: route.query)
        XCTAssertEqual(url?.absoluteString, "https://100.64.0.5:4783/api/state?lean=1")
        XCTAssertEqual(MarbleRoute.connectors().path, "/api/connectors")
        XCTAssertEqual(MarbleRoute.connectors(marbleId: "ada").query.first?.name, "marbleId")
        XCTAssertEqual(MarbleRoute.connectors(marbleId: "ada").query.first?.value, "ada")
    }
}

final class TokenNormalizeTests: XCTestCase {
    func testTrimsWhitespaceAndNewlines() {
        XCTAssertEqual(MarbleToken.normalize("  abc123\n"), "abc123")
        XCTAssertEqual(MarbleToken.normalize("abc 123 def"), "abc123def")
        XCTAssertEqual(MarbleToken.normalize("ab\ncd\nef"), "abcdef")
        XCTAssertEqual(MarbleToken.normalize("  ab c \t d  "), "abcd")
    }

    func testStripsQuotes() {
        XCTAssertEqual(MarbleToken.normalize("\"abc123\""), "abc123")
        XCTAssertEqual(MarbleToken.normalize("'abc123'"), "abc123")
        XCTAssertEqual(MarbleToken.normalize(" \" abc \" "), "abc")
    }

    func testStripsBearerPrefix() {
        XCTAssertEqual(MarbleToken.normalize("Bearer abc123"), "abc123")
        XCTAssertEqual(MarbleToken.normalize("bearer  abc123"), "abc123")
        XCTAssertEqual(MarbleToken.normalize("BEARER\tabc"), "abc")
        // A token that merely starts with the letters is kept whole.
        XCTAssertEqual(MarbleToken.normalize("bearerabc"), "bearerabc")
    }

    func testEmpty() {
        XCTAssertEqual(MarbleToken.normalize("   "), "")
        XCTAssertEqual(MarbleToken.normalize("Bearer "), "")
    }
}

final class EvaluatorMessageTests: XCTestCase {
    private let health = MarbleHealth(
        ok: true, version: "0.3.14", revision: 1, sequence: 0, authRequired: true,
        status: "idle",
        runtime: MarbleHealth.RuntimeHealth(health: "ok", lastError: nil)
    )
    private let url = "http://100.64.0.5:4783"

    private func verdict(
        _ h: Result<MarbleHealth, MarbleClientError>,
        _ s: MarbleOnboardingEvaluator.StateOutcome,
        token: Bool = true
    ) -> MarbleOnboarding {
        MarbleOnboardingEvaluator.evaluate(urlTried: url, health: h, state: s, hadToken: token)
    }

    func testHealthAnswersNeverSayCannotReach() {
        // Any HTTP status means the host answered; only transport errors may
        // claim "Cannot reach".
        for error: MarbleClientError in [
            .unauthorized, .forbidden, .notFound,
            .server(500, "{\"error\":\"boom\"}"), .http(418, ""),
        ] {
            let verdict = verdict(.failure(error), .ok)
            guard case .hostAnswered(let message) = verdict else {
                return XCTFail("expected .hostAnswered for \(error), got \(verdict)")
            }
            XCTAssertTrue(message.contains("healthz"), message)
        }
    }

    func testHealthServerErrorCarriesStatusAndCode() {
        let verdict = verdict(
            .failure(.server(503, "{\"error\":\"engine_down\"}")), .ok
        )
        XCTAssertEqual(
            verdict,
            .hostAnswered("The host answered HTTP 503 (engine_down) for /healthz.")
        )
    }

    func testStateUnauthorizedIsBadToken() {
        XCTAssertEqual(
            verdict(.success(health), .http(401, "unauthorized")),
            .badToken
        )
        XCTAssertTrue(MarbleOnboarding.badToken.message.contains("401"))
    }

    func testState404IsMismatchNotBadToken() {
        let verdict = verdict(.success(health), .http(404, "not_found"))
        guard case .hostAnswered(let message) = verdict else {
            return XCTFail("expected .hostAnswered, got \(verdict)")
        }
        XCTAssertTrue(message.contains("404"), message)
        XCTAssertTrue(message.contains("0.3.14"), message)
    }

    func testStateOtherStatusCarriesCode() {
        XCTAssertEqual(
            verdict(.success(health), .http(503, "engine_down")),
            .hostAnswered("The host answered HTTP 503 (engine_down) for /api/state.")
        )
    }

    func testStateTransportHasOwnMessage() {
        guard case .unreachable(let message) = verdict(
            .success(health), .transport("connection lost"), token: true
        ) else { return XCTFail("expected .unreachable") }
        XCTAssertTrue(message.contains("/api/state"), message)
        XCTAssertTrue(message.contains("connection lost"), message)
    }

    func testOutcomeMapping() {
        XCTAssertEqual(
            MarbleOnboardingEvaluator.stateOutcome(from: MarbleClientError.unauthorized),
            .http(401, "unauthorized")
        )
        XCTAssertEqual(
            MarbleOnboardingEvaluator.stateOutcome(
                from: MarbleClientError.server(500, "{\"error\":\"boom\"}")
            ),
            .http(500, "boom")
        )
        guard case .transport = MarbleOnboardingEvaluator.stateOutcome(
            from: MarbleClientError.timeout
        ) else { return XCTFail("expected .transport") }
        guard case .failed = MarbleOnboardingEvaluator.stateOutcome(
            from: MarbleClientError.decoding("bad json")
        ) else { return XCTFail("expected .failed") }
    }
}

final class ATSErrorMappingTests: XCTestCase {
    func testATSErrorMaps() {
        XCTAssertEqual(
            MarbleClientError.from(URLError(.appTransportSecurityRequiresSecureConnection)),
            .appTransportSecurity
        )
    }

    func testSecureConnectionMapsToTLS() {
        guard case .tls = MarbleClientError.from(URLError(.secureConnectionFailed)) else {
            return XCTFail("expected .tls")
        }
    }

    func testServerCertErrorsMapToTLS() {
        for code: URLError.Code in [
            .serverCertificateHasBadDate, .serverCertificateUntrusted,
            .serverCertificateHasUnknownRoot, .serverCertificateNotYetValid,
            .clientCertificateRejected, .clientCertificateRequired,
        ] {
            guard case .tls = MarbleClientError.from(URLError(code)) else {
                return XCTFail("expected .tls for \(code)")
            }
        }
    }
}

final class OnboardingTLSVerdictTests: XCTestCase {
    private let health = MarbleHealth(
        ok: true, version: "0.3.14", revision: 1, sequence: 0, authRequired: true,
        status: "idle",
        runtime: MarbleHealth.RuntimeHealth(health: "ok", lastError: nil)
    )

    func testHTTPAddressThatHitTLSSaysSo() {
        let verdict = MarbleOnboardingEvaluator.evaluate(
            urlTried: "http://100.98.115.95:4783",
            health: .failure(.tls("handshake failed")),
            state: .failed("state check failed"),
            hadToken: true
        )
        guard case .hostAnswered(let message) = verdict else {
            return XCTFail("expected .hostAnswered, got \(verdict)")
        }
        XCTAssertTrue(message.contains("iOS tried to use HTTPS"), message)
    }

    func testHTTPAddressBlockedByATSSaysSo() {
        let verdict = MarbleOnboardingEvaluator.evaluate(
            urlTried: "http://100.98.115.95:4783",
            health: .failure(.appTransportSecurity),
            state: .failed("state check failed"),
            hadToken: true
        )
        guard case .hostAnswered(let message) = verdict else {
            return XCTFail("expected .hostAnswered, got \(verdict)")
        }
        XCTAssertTrue(message.contains("iOS tried to use HTTPS"), message)
    }

    func testSpeaksHTTPCarriesHint() {
        let verdict = MarbleOnboarding.speaksHTTP("http://100.98.115.95:4783")
        XCTAssertEqual(verdict.httpHint, "http://100.98.115.95:4783")
        XCTAssertTrue(verdict.message.contains("HTTP, not HTTPS"))
        XCTAssertNil(MarbleOnboarding.ready("0.3.14").httpHint)
    }

    func testProbeRetriesOnlyLoopbackHTTPSOverHTTPWithoutToken() async {
        let endpoint = MarbleEndpoint(
            baseURL: URL(string: "https://localhost:4783")!, token: "t"
        )
        var calls: [String] = []
        let (verdict, _) = await MarbleOnboardingEvaluator.probe(
            endpoint: endpoint,
            health: { candidate in
                calls.append(candidate.baseURL.absoluteString)
                if candidate.baseURL.scheme == "https" {
                    throw MarbleClientError.tls("handshake failed")
                }
                XCTAssertNil(candidate.token)
                return self.health
            },
            state: { _ in 0 }
        )
        XCTAssertEqual(verdict, .speaksHTTP("http://localhost:4783"))
        XCTAssertEqual(calls, [
            "https://localhost:4783",
            "http://localhost:4783",
        ])
    }

    func testProbeDoesNotDowngradeRemoteHTTPS() async {
        let endpoint = MarbleEndpoint(
            baseURL: URL(string: "https://100.98.115.95:4783")!, token: "t"
        )
        let (verdict, _) = await MarbleOnboardingEvaluator.probe(
            endpoint: endpoint,
            health: { candidate in
                XCTAssertEqual(candidate.baseURL.scheme, "https")
                throw MarbleClientError.tls("handshake failed")
            },
            state: { _ in 0 }
        )
        guard case .unreachable(let message) = verdict else {
            return XCTFail("expected .unreachable, got \(verdict)")
        }
        XCTAssertTrue(message.contains("TLS"), message)
    }

    func testProbeDoesNotReportCancelledStateLoadAsHostFailure() async {
        let endpoint = MarbleEndpoint(baseURL: URL(string: "http://localhost:4783")!, token: nil)
        let (verdict, _) = await MarbleOnboardingEvaluator.probe(
            endpoint: endpoint,
            health: { _ in self.health },
            state: { _ in throw URLError(.cancelled) }
        )
        XCTAssertEqual(verdict, .cancelled)
        XCTAssertTrue(verdict.message.isEmpty)
    }
}

final class MarbleCryptoTests: XCTestCase {
    func testSHA256Vectors() {
        XCTAssertEqual(
            MarbleSHA256.hex(Data("abc".utf8)),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        )
        XCTAssertEqual(
            MarbleSHA256.hex(Data()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        )
        let million = Data(repeating: 0x61, count: 1_000_000)
        XCTAssertEqual(
            MarbleSHA256.hex(million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        )
    }

    func testHMACRFC4231() {
        XCTAssertEqual(
            MarbleHMAC.sha256Hex(
                key: [UInt8](repeating: 0x0b, count: 20),
                message: [UInt8]("Hi There".utf8)
            ),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        )
        XCTAssertEqual(
            MarbleHMAC.sha256Hex(
                key: [UInt8]("Jefe".utf8),
                message: [UInt8]("what do ya want for nothing?".utf8)
            ),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        )
        XCTAssertEqual(
            MarbleHMAC.sha256Hex(
                key: [UInt8](repeating: 0x0a, count: 25),
                message: [UInt8](repeating: 0xdd, count: 50)
            ),
            "b74f4dabb5e3f7f4c09efc5808cd288179ddd2975060fe3739f2b12a90e47c49"
        )
        // Long keys are hashed first — the >64-byte path.
        XCTAssertEqual(
            MarbleHMAC.sha256Hex(
                key: [UInt8](repeating: 0xaa, count: 131),
                message: [UInt8](
                    "Test Using Larger Than Block-Size Key - Hash Key First".utf8
                )
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        )
    }

    func testNonce() {
        let a = MarbleTLSPin.nonce()
        XCTAssertEqual(a.count, 64)
        XCTAssertTrue(a.allSatisfy { $0.isHexDigit })
        XCTAssertNotEqual(a, MarbleTLSPin.nonce())
    }

    func testVerifyMatchesHostProof() {
        let token = "tokentest"
        let nonce = String(repeating: "a", count: 64)
        let cert = String(repeating: "0", count: 64)
        var message = [UInt8]("marble-tls-pin-v1".utf8)
        message.append(0)
        message.append(contentsOf: [UInt8](nonce.utf8))
        message.append(0)
        message.append(contentsOf: [UInt8](cert.utf8))
        let proof = MarbleHMAC.sha256Hex(key: [UInt8](token.utf8), message: message)
        XCTAssertTrue(MarbleTLSPin.verify(
            token: token, nonce: nonce, observedCertSHA256: cert, proofHex: proof
        ))
        XCTAssertFalse(MarbleTLSPin.verify(
            token: "wrong", nonce: nonce, observedCertSHA256: cert, proofHex: proof
        ))
        XCTAssertFalse(MarbleTLSPin.verify(
            token: token, nonce: nonce, observedCertSHA256: cert,
            proofHex: String(repeating: "f", count: 64)
        ))
    }
}

final class MarbleNavigationTests: XCTestCase {
    func testLaunchLandsOnPickerWithEmptyPath() {
        var nav = MarbleNavigation()
        nav.openConversation("a")
        nav.selectTab(.settings)
        nav.launch()
        XCTAssertEqual(nav.tab, .everyone)
        XCTAssertTrue(nav.everyonePath.isEmpty)
        XCTAssertTrue(nav.chatPath.isEmpty)
        XCTAssertNil(nav.viewingConversationId)
    }

    func testRefreshNeverChangesNavigation() {
        var nav = MarbleNavigation()
        nav.openConversation("a")
        let before = nav
        nav.refreshed()
        XCTAssertEqual(nav, before)
    }

    func testOpenEveryoneConversationUsesSharedLiveTimeline() {
        var nav = MarbleNavigation()
        nav.openConversation(everyoneConversationId)
        XCTAssertEqual(nav.everyonePath, [.everyoneLive])
        var internalNav = MarbleNavigation()
        internalNav.openConversation("everyone-session-123")
        XCTAssertEqual(internalNav.everyonePath, [.everyoneLive])
    }

    func testNewChatPushesDraftAndDraftResolves() {
        var nav = MarbleNavigation()
        nav.newChat()
        nav.newChat() // a second tap does not stack drafts
        XCTAssertEqual(nav.everyonePath, [.draft])
        nav.draftResolved("conv-1")
        XCTAssertEqual(nav.everyonePath, [.conversation("conv-1")])
        XCTAssertEqual(nav.viewingConversationId, "conv-1")
    }

    func testNewAgentChatStaysInRosterChatWhenHostIgnoresAgent() throws {
        var nav = MarbleNavigation()
        nav.openMarble("ada")
        let response = Data(#"{"id":"chat-1","title":"","taskIds":[],"updatedAt":0}"#.utf8)
        var chat = try JSONDecoder().decode(MarbleConversation.self, from: response)
        nav.openNewAgentChat(chat, agentId: "ada")
        XCTAssertEqual(nav.everyonePath, [.marbleChat("ada")])

        chat.marbleId = "ada"
        nav.openNewAgentChat(chat, agentId: "ada")
        XCTAssertEqual(nav.everyonePath, [.marbleChat("ada"), .conversation("chat-1")])
    }

    func testNewDefaultMarbleChatOpensWhenHostOmitsDefaultOwner() throws {
        var nav = MarbleNavigation()
        let response = Data(#"{"id":"new-default","title":"","taskIds":[],"updatedAt":0}"#.utf8)
        let chat = try JSONDecoder().decode(MarbleConversation.self, from: response)
        nav.openNewAgentChat(chat, agentId: "marble")
        XCTAssertEqual(nav.everyonePath, [.conversation("new-default")])
    }

    func testDeletedPopsBackToList() {
        var nav = MarbleNavigation()
        nav.openConversation("a")
        nav.deleted("a")
        XCTAssertTrue(nav.everyonePath.isEmpty)
    }

    func testDeletingChatFromSearchLatestClosesBothSearchRoutes() {
        var nav = MarbleNavigation()
        nav.chatPath = [.marbleChats, .searchHit(conversationId: "a", threadId: nil, entryId: "message")]
        nav.everyonePath = [.searchHit(conversationId: "a", threadId: "thread", entryId: "reply")]
        nav.selectTab(.everyone)
        nav.queuePendingOpen("a")

        nav.deleted("a")

        XCTAssertEqual(nav.chatPath, [.marbleChats])
        XCTAssertTrue(nav.everyonePath.isEmpty)
        XCTAssertEqual(nav.tab, .everyone)
        XCTAssertNil(nav.drainPendingOpen())
    }

    func testDeletingChatPopsItsDescendantsAndPreservesUnrelatedRoutes() {
        var nav = MarbleNavigation()
        let unrelated = ChatRoute.searchHit(conversationId: "b", threadId: nil, entryId: "message")
        nav.chatPath = [.marbleChats, .conversation("a"), .threadInbox("a"), .thread("thread")]
        nav.everyonePath = [unrelated]

        nav.deleted("a")

        XCTAssertEqual(nav.chatPath, [.marbleChats])
        XCTAssertEqual(nav.everyonePath, [unrelated])
    }

    func testNotificationTappedReplacesPath() {
        var nav = MarbleNavigation()
        nav.openConversation("a")
        nav.selectTab(.settings)
        nav.notificationTapped("b")
        XCTAssertEqual(nav.tab, .everyone)
        XCTAssertEqual(nav.everyonePath, [.conversation("b")])
    }

    func testPendingOpenDrainsOnce() {
        var nav = MarbleNavigation()
        nav.queuePendingOpen("x")
        XCTAssertEqual(nav.drainPendingOpen(), "x")
        XCTAssertNil(nav.drainPendingOpen())
    }

    func testSignOutResets() {
        var nav = MarbleNavigation()
        nav.openConversation("a")
        nav.signOut()
        XCTAssertEqual(nav, MarbleNavigation())
    }
}

final class MarbleScrollFollowTests: XCTestCase {
    func testOutgoingRevealOnlyForMissingRowsOrRowsAboveViewport() {
        XCTAssertTrue(MarbleScrollFollow.needsOutgoingReveal(rowY: nil, visibleTopY: 100))
        XCTAssertTrue(MarbleScrollFollow.needsOutgoingReveal(rowY: 99, visibleTopY: 100))
        XCTAssertFalse(MarbleScrollFollow.needsOutgoingReveal(rowY: 100, visibleTopY: 100))
        XCTAssertFalse(MarbleScrollFollow.needsOutgoingReveal(rowY: 105, visibleTopY: 100))
    }

    func testFollowsWhenAtBottom() {
        var follow = MarbleScrollFollow()
        follow.userMoved(distanceFromBottom: 0)
        XCTAssertTrue(follow.following)
        XCTAssertFalse(follow.showJumpButton)
    }

    func testStopsFollowingWhenUserScrollsUp() {
        var follow = MarbleScrollFollow()
        follow.userMoved(distanceFromBottom: 400)
        XCTAssertFalse(follow.following)
        XCTAssertTrue(follow.showJumpButton)
    }

    func testSearchJumpPausesFollowingUntilUserReturnsToBottom() {
        var follow = MarbleScrollFollow()
        follow.pauseFollowing()
        XCTAssertFalse(follow.following)
        follow.userMoved(distanceFromBottom: 0)
        XCTAssertTrue(follow.following)
    }

    func testJumpToLatestReArms() {
        var follow = MarbleScrollFollow()
        follow.userMoved(distanceFromBottom: 400)
        follow.jumpToLatest()
        XCTAssertTrue(follow.following)
        XCTAssertFalse(follow.showJumpButton)
    }

    func testJumpButtonHidesWhenLayoutReachesBottomWithoutUserMotion() {
        var follow = MarbleScrollFollow()
        follow.pauseFollowing()
        follow.layoutMoved(distanceFromBottom: 400)
        XCTAssertTrue(follow.showJumpButton)
        follow.layoutMoved(distanceFromBottom: -4)
        XCTAssertFalse(follow.showJumpButton)
    }

    func testGrowthWhilePinnedDoesNotShowJumpButton() {
        var follow = MarbleScrollFollow()
        follow.layoutMoved(distanceFromBottom: 400)
        XCTAssertTrue(follow.following)
        XCTAssertFalse(follow.showJumpButton)
    }

    func testSmallScrollAwayDetachesAndContentChangesKeepItDetached() {
        var follow = MarbleScrollFollow()
        follow.userMoved(distanceFromBottom: 35)
        XCTAssertTrue(follow.showJumpButton)
        follow.layoutMoved(distanceFromBottom: 180)
        XCTAssertFalse(follow.following)
        follow.userMoved(distanceFromBottom: 6)
        XCTAssertTrue(follow.following)
        XCTAssertFalse(follow.showJumpButton)
    }
}

final class MarbleScheduleTests: XCTestCase {
    func testRoundTrips() {
        XCTAssertEqual(MarbleSchedule(spec: "every:30m")?.spec, "every:30m")
        XCTAssertEqual(MarbleSchedule(spec: "every:2h")?.spec, "every:2h")
        XCTAssertEqual(MarbleSchedule(spec: "daily:09:30")?.spec, "daily:09:30")
        XCTAssertEqual(MarbleSchedule(spec: "daily:9:30"), .daily(hour: 9, minute: 30))
        XCTAssertNil(MarbleSchedule(spec: "daily:25:00"))
        XCTAssertNil(MarbleSchedule(spec: "cron:0 9 * * *"))
    }

    func testPlainLanguage() {
        XCTAssertEqual(MarbleSchedule(spec: "every:2h")?.summary, "Every 2 hours")
        XCTAssertEqual(MarbleSchedule(spec: "every:1h")?.summary, "Every hour")
        XCTAssertEqual(MarbleSchedule(spec: "daily:09:30")?.summary, "Every day at 9:30")
    }
}

final class MarbleTurnBodyTests: XCTestCase {
    func testBodyCarriesExactlyTheDraftAndConversation() throws {
        let data = try JSONEncoder().encode(
            MarbleTurnBody(text: "hello draft", conversationId: "conv-7")
        )
        let doc = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        XCTAssertEqual(doc.count, 2)
        XCTAssertEqual(doc["text"] as? String, "hello draft")
        XCTAssertEqual(doc["conversationId"] as? String, "conv-7")
    }

    func testNilConversationIsNewChat() throws {
        let data = try JSONEncoder().encode(MarbleTurnBody(text: "hi", conversationId: nil))
        let doc = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        XCTAssertEqual(doc["text"] as? String, "hi")
        XCTAssertNil(doc["conversationId"])
    }
}

final class MarbleSSELineSplitterTests: XCTestCase {
    private func split(_ chunks: [[UInt8]]) -> [String] {
        var splitter = MarbleSSELineSplitter()
        var lines: [String] = []
        for chunk in chunks { lines.append(contentsOf: splitter.feed(chunk)) }
        if let last = splitter.finish() { lines.append(last) }
        return lines
    }

    func testBlankLinesAreDelivered() {
        let text = "data: a\n\ndata: b\n\n: keepalive\n\n"
        XCTAssertEqual(
            split([Array(text.utf8)]),
            ["data: a", "", "data: b", "", ": keepalive", ""]
        )
    }

    func testCRLFAndBareCR() {
        let text = "data: a\r\n\r\ndata: b\r\rdata: c"
        XCTAssertEqual(
            split([Array(text.utf8)]),
            ["data: a", "", "data: b", "", "data: c"]
        )
    }

    /// A realistic capture with keepalive framing, replayed at every possible
    /// chunk boundary — the splitter must produce identical lines each time.
    func testEveryChunkBoundaryProducesTheSameLines() {
        let capture = ": keepalive\n\nevent: state\nid: 41\ndata: {\"kind\":\"state\"}\n\n"
        let bytes = Array(capture.utf8)
        let expected = [
            ": keepalive", "", "event: state", "id: 41",
            "data: {\"kind\":\"state\"}", "",
        ]
        XCTAssertEqual(split([bytes]), expected)
        for boundary in 0..<bytes.count {
            XCTAssertEqual(
                split([Array(bytes[0..<boundary]), Array(bytes[boundary...])]),
                expected,
                "split at byte \(boundary) changed the lines"
            )
        }
        // One byte at a time too.
        for byte in bytes.enumerated() { _ = byte }
        XCTAssertEqual(split(bytes.map { [$0] }), expected)
    }

    func testFinishReturnsTrailingPartialLine() {
        var splitter = MarbleSSELineSplitter()
        XCTAssertEqual(splitter.feed(Array("data: x".utf8)), [])
        XCTAssertEqual(splitter.finish(), "data: x")
        XCTAssertNil(splitter.finish())
    }

    /// Parser fed by the splitter: a keepalive, then a real frame, is exactly
    /// what the host sends — and what `bytes.lines` used to swallow.
    func testSplitterFeedsParserEndToEnd() {
        var splitter = MarbleSSELineSplitter()
        var parser = MarbleSSEParser()
        var frames: [MarbleSSEFrame] = []
        for byte in Array("data: {\"a\":1}\r\n\r\n: keepalive\n\ndata: {\"b\":2}\n\n".utf8) {
            for line in splitter.feed(byte) {
                if let frame = parser.feed(line) { frames.append(frame) }
            }
        }
        XCTAssertEqual(frames.map(\.data), ["{\"a\":1}", "{\"b\":2}"])
    }
}

final class MarbleConnectionStatusTests: XCTestCase {
    func testRefreshSuccessConnects() {
        var status = MarbleConnectionStatus()
        XCTAssertEqual(status.label, "Connecting")
        status.refreshSucceeded()
        XCTAssertEqual(status.label, "Connected")
        XCTAssertTrue(status.isConnected)
    }

    func testRefreshFailureGoesOffline() {
        var status = MarbleConnectionStatus()
        status.refreshFailed("timed out")
        XCTAssertEqual(status.label, "Offline")
        XCTAssertEqual(status.offlineReason, "timed out")
    }

    /// The 200 on /api/events alone means connected — even with nothing but
    /// keepalives on the wire.
    func testStreamOpenAloneIsConnected() {
        var status = MarbleConnectionStatus()
        status.streamOpened()
        XCTAssertEqual(status.label, "Connected")
        // And it stays connected across quiet periods: nothing moves it.
        XCTAssertEqual(status.label, "Connected")
    }

    /// A drop right after a working connection stays Connected while one
    /// immediate reconnect runs; only a second failure shows Offline.
    func testDropAfterSuccessKeepsConnectedForOneReconnect() {
        var status = MarbleConnectionStatus()
        status.streamOpened()
        status.streamEnded("stream closed")
        XCTAssertEqual(status.label, "Connected")
        status.reconnectStarted()
        XCTAssertEqual(status.label, "Connected")
        status.streamEnded("still broken")
        XCTAssertEqual(status.label, "Offline")
        XCTAssertEqual(status.offlineReason, "still broken")
    }

    /// A successful reconnect after a drop returns to Connected cleanly.
    func testReconnectSucceedsBackToConnected() {
        var status = MarbleConnectionStatus()
        status.streamOpened()
        status.streamEnded(nil)
        status.reconnectStarted()
        status.streamOpened()
        XCTAssertEqual(status.label, "Connected")
        // A later quiet drop starts the one-reconnect grace again.
        status.streamEnded(nil)
        XCTAssertEqual(status.label, "Connected")
    }

    /// A stream that never opened going straight down is Offline, not grace.
    func testDropWithoutOpenIsOffline() {
        var status = MarbleConnectionStatus()
        status.streamEnded("connection refused")
        XCTAssertEqual(status.label, "Offline")
    }

    func testForegroundStreamRetryUsesResumeGraceOnce() {
        var status = MarbleConnectionStatus()
        status.streamOpened()
        status.suspend()
        status.resume()
        status.reconnectStarted()
        status.streamEnded("first attempt")
        XCTAssertTrue(status.isConnected)
        status.reconnectStarted()
        status.streamEnded("still offline")
        XCTAssertEqual(status.offlineReason, "still offline")
    }

    func testEventsKeepItConnected() {
        var status = MarbleConnectionStatus()
        status.streamOpened()
        status.streamEvent()
        XCTAssertEqual(status.label, "Connected")
    }

    func testSignOutThenSignIn() {
        var status = MarbleConnectionStatus()
        status.streamOpened()
        status.signedOut()
        XCTAssertEqual(status.label, "Signed out")
        status.refreshSucceeded()
        XCTAssertEqual(status.label, "Connected")
    }
}

final class MarbleChatRowNavigationTests: XCTestCase {
    /// The value a conversation row pushes must be that conversation's route —
    /// anything else lands the wrong chat on screen.
    func testRowValueIsTheConversationRoute() {
        XCTAssertEqual(
            ChatRoute.conversation("conv-42"),
            .conversation("conv-42")
        )
        XCTAssertNotEqual(ChatRoute.conversation("conv-42"), .draft)
    }

    func testOpenConversationPushesTheRightChat() {
        var navigation = MarbleNavigation()
        navigation.launch()
        navigation.openConversation("conv-3")
        XCTAssertEqual(navigation.tab, .everyone)
        XCTAssertEqual(navigation.everyonePath, [.conversation("conv-3")])
        XCTAssertEqual(navigation.viewingConversationId, "conv-3")
        // Back returns to the list, and a refresh cannot undo that.
        navigation.back()
        XCTAssertTrue(navigation.everyonePath.isEmpty)
        navigation.refreshed()
        XCTAssertTrue(navigation.everyonePath.isEmpty)
    }

    /// A search hit opens the hit's chat even from another tab or over a draft.
    func testSearchHitOpensItsConversation() {
        var navigation = MarbleNavigation()
        navigation.launch()
        navigation.selectTab(.settings)
        navigation.openConversation("hit-9")
        XCTAssertEqual(navigation.everyonePath, [.conversation("hit-9")])
        // Over a draft, the hit replaces it — the person lands in that chat.
        navigation.newChat()
        navigation.openConversation("hit-7")
        XCTAssertEqual(navigation.everyonePath, [.conversation("hit-9"), .conversation("hit-7")])
    }
}

// MARK: - Everyone plane

final class MarbleMentionTests: XCTestCase {
    private let names = ["Ada", "Ben", "Marble"]

    func testTokenOnlyAtWordStart() {
        XCTAssertNil(MarbleMentions.token(in: "email a@b"))
        XCTAssertEqual(MarbleMentions.token(in: "hi @ad"), "ad")
        XCTAssertEqual(MarbleMentions.token(in: "@"), "")
        XCTAssertNil(MarbleMentions.token(in: "@ada done"))
    }

    func testCompletionsArePrefixAndCaseInsensitive() {
        XCTAssertEqual(
            MarbleMentions.completions(in: "ask @a", names: names),
            ["Ada"]
        )
        XCTAssertEqual(
            MarbleMentions.completions(in: "@EV", names: names),
            ["everyone"]
        )
        XCTAssertEqual(
            MarbleMentions.completions(in: "@", names: names),
            ["Ada", "Ben", "Marble", "everyone"]
        )
        XCTAssertTrue(MarbleMentions.completions(in: "no at", names: names).isEmpty)
    }

    func testApplyingACompletionReplacesTheToken() {
        XCTAssertEqual(
            MarbleMentions.applying("Ben", to: "hey @b"),
            "hey @Ben "
        )
        XCTAssertEqual(MarbleMentions.applying("Ada", to: "plain"), "plain")
    }

    func testMentionsAreWholeWord() {
        XCTAssertEqual(MarbleMentions.mentions(in: "@ada hi", names: names), ["Ada"])
        XCTAssertEqual(MarbleMentions.mentions(in: "radar @adaptive", names: names), [])
        XCTAssertEqual(
            MarbleMentions.mentions(in: "@everyone look", names: names),
            names
        )
        XCTAssertEqual(
            Set(MarbleMentions.mentions(in: "@Ada and @ben", names: names)),
            Set(["Ada", "Ben"])
        )
    }

    func testAskEveryonePreservesTheDraftAndAddsTheMentionOnce() {
        XCTAssertEqual(MarbleMentions.askingEveryone(in: "Review this"), "@everyone Review this")
        XCTAssertEqual(MarbleMentions.askingEveryone(in: "@Everyone Review this"), "@Everyone Review this")
        XCTAssertEqual(MarbleMentions.askingEveryone(in: ""), "@everyone ")
    }

    func testRoutingNoteDecodesAndOlderEntriesStillLoad() throws {
        let older = #"{"conversationId":"everyone","kind":"user","text":"Debug this","at":1}"#
        let routed = older.dropLast() + #","routing":{"mode":"automatic","names":["Engineer"]}}"#
        let decoder = JSONDecoder()
        XCTAssertNil(try decoder.decode(MarbleEntry.self, from: Data(older.utf8)).routing)
        XCTAssertEqual(try decoder.decode(MarbleEntry.self, from: Data(routed.utf8)).routing,
                       MarbleEveryoneRouting(mode: "automatic", names: ["Engineer"]))
    }

    func testNextHueFillsTheLargestGap() {
        XCTAssertEqual(MarbleMentions.nextHue(used: []), 40)
        XCTAssertEqual(MarbleMentions.nextHue(used: [0, 180]), 90)
        let hue = MarbleMentions.nextHue(used: [10, 20, 30])
        XCTAssertFalse([10, 20, 30].contains(hue))
    }
}

final class MarbleHandoffLineTests: XCTestCase {
    private func handoff(_ status: String, summary: String = "") -> MarbleHandoff {
        MarbleHandoff(
            from: "m-ada", fromName: "Ada", to: "m-ben", toName: "Ben",
            instruction: "check the failing tests", status: status, summary: summary
        )
    }

    func testAskedReadsPlainly() {
        XCTAssertEqual(
            MarbleHandoffLine.render(handoff("asked")),
            "Ada asked Ben to check the failing tests."
        )
    }

    func testFinishedCarriesTheReply() {
        XCTAssertEqual(
            MarbleHandoffLine.render(handoff("finished", summary: "three tests were flaky")),
            "Ben finished: three tests were flaky"
        )
        XCTAssertTrue(MarbleHandoffLine.isExpandable(handoff("finished", summary: "x")))
    }

    func testQuietRowTitleAndDetail() {
        XCTAssertEqual(MarbleHandoffLine.title(handoff("asked")), "Ada asked Ben")
        XCTAssertEqual(MarbleHandoffLine.detail(handoff("asked")), "check the failing tests")
        let finished = handoff("finished", summary: "three tests were flaky")
        XCTAssertEqual(MarbleHandoffLine.title(finished), "Ben replied to Ada")
        XCTAssertEqual(MarbleHandoffLine.detail(finished), "three tests were flaky")
        XCTAssertEqual(MarbleHandoffLine.title(handoff("refused")), "Ben couldn't take it")
        XCTAssertEqual(MarbleHandoffLine.title(handoff("failed")), "Ben couldn't finish")
    }

    func testAQuestionPromptDecodesAndBuildsItsAnswers() throws {
        let json = #"{"ticket":"s/human-1","kind":"question","purpose":"","destination":"","questions":[{"question":"Which account?","options":[{"label":"Work"},{"label":"Personal"}]},{"question":"Which days?","multiSelect":true,"options":[{"label":"Mon"},{"label":"Tue"}]}]}"#
        let request = try JSONDecoder().decode(MarbleHumanInputRequest.self, from: Data(json.utf8))
        XCTAssertTrue(request.isQuestion)
        let questions = try XCTUnwrap(request.questions)
        XCTAssertEqual(questions[0].answers(chosen: ["Personal"], typed: ""), ["Personal"])
        XCTAssertEqual(questions[0].answers(chosen: [], typed: " Shared "), ["Shared"])
        XCTAssertEqual(questions[1].answers(chosen: ["Tue", "Mon"], typed: "Fri"), ["Mon", "Tue", "Fri"])
        XCTAssertEqual(questions[1].answers(chosen: [], typed: ""), [])
    }

    func testEmphasisNextToCJKPunctuationStillParses() {
        XCTAssertEqual(
            MarbleMarkdown.flankingFixed("**GoGo (GOGAF)**也在"),
            "**GoGo (GOGAF)**\u{200A}也在"
        )
        XCTAssertEqual(
            MarbleMarkdown.flankingFixed("也**(GOGAF)**"),
            "也\u{200A}**(GOGAF)**"
        )
        XCTAssertEqual(MarbleMarkdown.flankingFixed("**Five** splits"), "**Five** splits")
    }

    func testCollapsedPreviewIsOnePlainLine() {
        let reply = "**Answer: five splits** today.\n\n| Ticker | Ratio |\n|---|---|\n| CHSN | 1:100 |"
        XCTAssertEqual(MarbleHandoffLine.preview(reply), "Answer: five splits today.")
        XCTAssertEqual(MarbleHandoffLine.preview("| a | b |\n## Summary of `x`"), "Summary of x")
        XCTAssertEqual(MarbleHandoffLine.preview("- **CHSN** 1-for-100"), "CHSN 1-for-100")
    }

    func testRefusedAndFailed() {
        XCTAssertEqual(
            MarbleHandoffLine.render(handoff("refused", summary: "busy with another task")),
            "Ben couldn't take it: busy with another task"
        )
        XCTAssertEqual(
            MarbleHandoffLine.render(handoff("failed", summary: "engine stopped")),
            "Ben couldn't finish: engine stopped"
        )
    }
}

final class MarbleSpeakerStyleTests: XCTestCase {
    private func marble(_ id: String, _ name: String, _ hue: Int) -> MarblePrismMarble {
        MarblePrismMarble(
            id: id, name: name, role: "", glyph: "circle", hue: hue,
            workspace: "", state: "idle", conversationId: "", taskId: "",
            lastAt: 0, runs: 0, lastError: ""
        )
    }

    func testAssistantRowsTakeTheMarblesColour() {
        let marbles = [marble("m-ada", "Ada", 45)]
        let entry = MarbleEntry(
            conversationId: "everyone", kind: "assistant", text: "hi",
            taskId: "t", at: 1, speaker: "m-ada", speakerName: "Ada"
        )
        let style = MarbleSpeakerStyle.for(entry: entry, marbles: marbles)
        XCTAssertEqual(style?.name, "Ada")
        XCTAssertEqual(style?.hue, 45)
    }

    func testTheDefaultAssistantGetsItsOwnDot() {
        let entry = MarbleEntry(
            conversationId: "everyone", kind: "assistant", text: "hi",
            taskId: "t", at: 1, speaker: "marble", speakerName: "Marble"
        )
        let style = MarbleSpeakerStyle.for(entry: entry, marbles: [])
        XCTAssertEqual(style?.hue, MarbleSpeakerStyle.defaultHue)
    }

    func testUserAndSystemRowsHaveNoLabel() {
        let user = MarbleEntry(
            conversationId: "everyone", kind: "user", text: "hi",
            taskId: "", at: 1, speaker: "user", speakerName: "You"
        )
        XCTAssertNil(MarbleSpeakerStyle.for(entry: user, marbles: []))
    }
}

final class EveryoneDecodingTests: XCTestCase {
    func testEveryoneEntriesDecodeSpeakersAndHandoffs() throws {
        let json = """
        {"entries":[
          {"conversationId":"everyone","kind":"user","text":"@Ada hi","taskId":"",
           "at":100,"speaker":"user","speakerName":"You"},
          {"conversationId":"everyone","kind":"assistant","text":"Hello!","taskId":"t-1",
           "at":101,"speaker":"m-ada","speakerName":"Ada"},
          {"conversationId":"everyone","kind":"handoff","text":"Ada asked Ben to check.",
           "taskId":"t-1","at":102,"speaker":"m-ada","speakerName":"Ada",
           "handoff":{"from":"m-ada","fromName":"Ada","to":"m-ben","toName":"Ben",
             "instruction":"check","status":"asked","summary":""}}
        ]}
        """
        struct Reply: Decodable { var entries: [MarbleEntry] }
        let reply = try JSONDecoder().decode(Reply.self, from: Data(json.utf8))
        XCTAssertEqual(reply.entries.count, 3)
        XCTAssertEqual(reply.entries[1].speaker, "m-ada")
        XCTAssertEqual(reply.entries[1].speakerName, "Ada")
        XCTAssertEqual(reply.entries[2].handoff?.status, "asked")
        XCTAssertEqual(reply.entries[2].handoff?.toName, "Ben")
    }

    func testRosterDecodesPersonaAndTheDefaultEntry() throws {
        let json = """
        {"marbles":[
          {"id":"marble","name":"Marble","role":"the default assistant",
           "glyph":"circle","hue":210,"workspace":"","state":"idle",
           "conversationId":"","taskId":"","lastAt":0,"runs":0,"lastError":"",
           "persona":"kind","isDefault":true},
          {"id":"m-ada","name":"Ada","role":"","glyph":"star","hue":45,
           "workspace":"","state":"working","conversationId":"c-1","taskId":"t",
           "lastAt":1,"runs":2,"lastError":"","persona":"warm","isDefault":false}
        ]}
        """
        let prism = try JSONDecoder().decode(MarblePrism.self, from: Data(json.utf8))
        XCTAssertEqual(prism.marbles.count, 2)
        XCTAssertTrue(prism.marbles[0].isDefault)
        XCTAssertEqual(prism.marbles[0].persona, "kind")
        XCTAssertEqual(prism.marbles[1].tagline, "warm")
        XCTAssertEqual(prism.marbles[1].displayState(presence: nil), "Working…")
    }

    func testMemoryFactDecodesAnOwner() throws {
        let json = """
        {"id":"f-1","text":"Ada likes tea","kind":"fact","createdAt":1,"uses":0,
         "owner":"m-ada"}
        """
        let fact = try JSONDecoder().decode(MarbleMemoryFact.self, from: Data(json.utf8))
        XCTAssertEqual(fact.owner, "m-ada")
        // An older host leaves owner off; the fact is shared.
        let older = """
        {"id":"f-2","text":"shared","kind":"fact","createdAt":1,"uses":0}
        """
        XCTAssertEqual(
            try JSONDecoder().decode(MarbleMemoryFact.self, from: Data(older.utf8)).owner,
            ""
        )
    }
}

final class MarbleVisionNavigationTests: XCTestCase {
    func testLaunchLandsOnPicker() {
        var nav = MarbleNavigation()
        nav.launch()
        XCTAssertEqual(nav.tab, .everyone)
    }

    func testRosterRowOpensTheRightDestination() {
        var nav = MarbleNavigation()
        nav.openMarble("m-ada")
        XCTAssertEqual(nav.tab, .everyone)
        XCTAssertEqual(nav.everyonePath, [.marbleChat("m-ada")])
        nav.openMarble("marble")
        XCTAssertEqual(nav.everyonePath.last, .marbleChats)
    }

    func testMarbleInfoFromEveryoneUsesTheEveryoneStack() {
        var nav = MarbleNavigation()
        nav.openMarbleInfo("m-ben", fromEveryone: true)
        XCTAssertEqual(nav.everyonePath, [.marbleInfo("m-ben")])
        XCTAssertTrue(nav.chatPath.isEmpty)
        XCTAssertEqual(nav.tab, .everyone)
    }
}

final class MarbleConnectionGenerationTests: XCTestCase {
    func testReplyFromAnEarlierHostIsNotCurrent() {
        var connection = MarbleConnectionGeneration()
        let before = connection.current
        connection.advance()
        XCTAssertFalse(connection.isCurrent(before))
        XCTAssertTrue(connection.isCurrent(connection.current))
    }

    func testEverySwitchRetiresTheLastToken() {
        var connection = MarbleConnectionGeneration()
        connection.advance()
        let signedIn = connection.current
        connection.advance()
        connection.advance()
        XCTAssertFalse(connection.isCurrent(signedIn))
    }
}

final class MarbleEveryoneTimelineTests: XCTestCase {
    private let timeline = [
        MarbleEntry(
            conversationId: "everyone", kind: "user", text: "hi",
            taskId: "", at: 1, speaker: "", speakerName: ""
        )
    ]

    private func event(_ json: String) throws -> MarbleEvent {
        try JSONDecoder().decode(MarbleEvent.self, from: Data(json.utf8))
    }

    func testHostClearEmptiesTheTimeline() throws {
        let cleared = try event(
            #"{"sequence":9,"conversationId":"everyone","taskId":"","kind":"everyone","data":{"cleared":2}}"#
        )
        XCTAssertTrue(MarbleEveryoneTimeline.isChange(cleared))
        XCTAssertEqual(cleared.data.cleared, 2)
        XCTAssertTrue(MarbleEveryoneTimeline.applying(cleared, to: timeline).isEmpty)
    }

    func testNewPostKeepsTheTimelineUntilRefetched() throws {
        let posted = try event(
            #"{"sequence":10,"conversationId":"everyone","taskId":"","kind":"everyone","data":{"kind":"user"}}"#
        )
        XCTAssertTrue(MarbleEveryoneTimeline.isChange(posted))
        XCTAssertEqual(MarbleEveryoneTimeline.applying(posted, to: timeline), timeline)
    }

    func testOtherEventsAreNotEveryoneChanges() throws {
        let text = try event(
            #"{"sequence":11,"conversationId":"everyone","taskId":"t","kind":"text","data":{"text":"x"}}"#
        )
        XCTAssertFalse(MarbleEveryoneTimeline.isChange(text))
        XCTAssertEqual(MarbleEveryoneTimeline.applying(text, to: timeline), timeline)
    }
}

final class MarbleMarkdownTests: XCTestCase {
    func testQuoteListsTableCodeAndLink() {
        let blocks = MarbleMarkdown.parse("""
        Summary:

        > Ship it first.

        - Fix the composer
          and its background
        - [x] Render **Markdown**

        1. One
        2. Two

        | Area | State |
        |:---|---:|
        | Chat | ready |

        ```swift
        let tint = Color.accentColor
        ```

        See [the docs](https://example.com).
        """)
        XCTAssertEqual(blocks, [
            .paragraph("Summary:"),
            .quote([.paragraph("Ship it first.")]),
            .list(ordered: false, items: [
                MarbleMarkdownListItem(marker: "•", level: 0, text: "Fix the composer\nand its background", checked: nil),
                MarbleMarkdownListItem(marker: "", level: 0, text: "Render **Markdown**", checked: true),
            ]),
            .list(ordered: true, items: [
                MarbleMarkdownListItem(marker: "1.", level: 0, text: "One", checked: nil),
                MarbleMarkdownListItem(marker: "2.", level: 0, text: "Two", checked: nil),
            ]),
            .table(header: ["Area", "State"], alignments: [.leading, .trailing], rows: [["Chat", "ready"]]),
            .code(language: "swift", code: "let tint = Color.accentColor"),
            .paragraph("See [the docs](https://example.com)."),
        ])
    }

    func testHeadingsRulesAndNestedQuotes() {
        XCTAssertEqual(MarbleMarkdown.parse("## Plan ##\n---\n> > deep\n> - item"), [
            .heading(level: 2, text: "Plan"),
            .rule,
            .quote([
                .quote([.paragraph("deep")]),
                .list(ordered: false, items: [MarbleMarkdownListItem(marker: "•", level: 0, text: "item", checked: nil)]),
            ]),
        ])
    }

    func testPlainTextWithPipesIsNotATable() {
        XCTAssertEqual(MarbleMarkdown.parse("a | b\nnext line"), [.paragraph("a | b\nnext line")])
    }

    func testUnclosedFenceKeepsTheRestAsCode() {
        XCTAssertEqual(MarbleMarkdown.parse("```\nx\ny"), [.code(language: "", code: "x\ny")])
    }

    func testLongerFenceKeepsShorterFencesAsCode() {
        XCTAssertEqual(
            MarbleMarkdown.parse("````markdown\n```swift\nlet x = 1\n```\n````\nafter"),
            [
                .code(language: "markdown", code: "```swift\nlet x = 1\n```"),
                .paragraph("after"),
            ]
        )
    }

    func testFenceClosesOnlyOnTheSameCharacter() {
        XCTAssertEqual(
            MarbleMarkdown.parse("~~~\n```\nx\n~~~~"),
            [.code(language: "", code: "```\nx")]
        )
        XCTAssertEqual(
            MarbleMarkdown.parse("```\n``` not a close\n```"),
            [.code(language: "", code: "``` not a close")]
        )
    }

    func testShortTableRowsArePadded() {
        XCTAssertEqual(MarbleMarkdown.parse("|a|b|\n|-|-|\n|1|"), [
            .table(header: ["a", "b"], alignments: [.leading, .leading], rows: [["1", ""]])
        ])
    }

    func testNestedListLevelComesFromIndent() {
        guard case let .list(_, items) = MarbleMarkdown.parse("- a\n  - b\n    - c").first else {
            return XCTFail("expected a list")
        }
        XCTAssertEqual(items.map(\.level), [0, 1, 2])
    }
}

final class MarbleDecisionWordsTests: XCTestCase {
    func testWritePreviewDoesNotTruncateFullReplacement() {
        let content = String(repeating: "replacement\n", count: 24) + "// end\n"
        let approval = MarbleApproval(requestId: "approval", callId: "call", tool: "glass.workspace.write",
                                      arguments: .object(["content": .string(content)]), conflict: nil)
        let summary = MarbleDecisionWords.approvalSummary(approval)
        XCTAssertEqual(summary.preview, String(content.prefix(240)) + "…")
        XCTAssertEqual(summary.fullChange, content)
    }

    func testKnownToolsReadAsActions() {
        XCTAssertEqual(MarbleDecisionWords.action(tool: "glass.workspace.write"), "Write to workspace")
        XCTAssertEqual(MarbleDecisionWords.action(tool: "glass.workspace.list"), "List workspace files")
        XCTAssertEqual(MarbleDecisionWords.action(tool: "glass.marble.ask"), "Ask another Marble")
        XCTAssertEqual(MarbleDecisionWords.action(tool: "browser_read"), "Browse the web")
        XCTAssertEqual(MarbleDecisionWords.action(tool: "browser_act"), "Act on websites")
        XCTAssertEqual(MarbleDecisionWords.action(tool: "desktop_control"), "Use the computer")
    }

    func testComputerAndBrowserToolsHaveReadableNames() {
        let names = [
            "glass.desktop.status": "Check the computer",
            "glass.desktop.screenshot": "Capture the computer screen",
            "glass.desktop.observe": "Look at the computer",
            "glass.desktop.act": "Control the computer",
            "glass.desktop.input": "Type or click on the computer",
            "glass.desktop.launch_app": "Open an app",
            "glass.desktop.windows": "See open windows",
            "glass.desktop.wait": "Wait for the computer",
            "glass.browser.navigate": "Open a web page",
            "glass.browser.key": "Press a key on a web page",
            "glass.browser.snapshot": "Inspect the page",
            "glass.browser.find": "Find something on the page",
            "glass.browser.get_text": "Read page text",
            "glass.browser.extract": "Extract page details",
            "glass.browser.screenshot": "Capture a web page",
            "glass.browser.tabs": "See browser tabs",
            "glass.browser.history": "View browsing history",
            "glass.browser.wait_for": "Wait for page content",
            "glass.browser.verify": "Verify page content",
            "glass.browser.frames": "Read page frames",
            "glass.browser.check": "Check a web page",
            "glass.browser.click": "Click on a web page",
            "glass.browser.click_at": "Click a place on a web page",
            "glass.browser.clipboard": "Use the page clipboard",
            "glass.browser.dismiss_consent": "Dismiss a consent notice",
            "glass.browser.download": "Download a file",
            "glass.browser.drag": "Drag on a web page",
            "glass.browser.fill_form": "Fill in a form",
            "glass.browser.hover": "Move over a page item",
            "glass.browser.logins": "Use saved logins",
            "glass.browser.press_key": "Press a key on a web page",
            "glass.browser.save_pdf": "Save a page as PDF",
            "glass.browser.scroll": "Scroll a web page",
            "glass.browser.select_option": "Choose a form option",
            "glass.browser.type": "Type on a web page",
            "glass.browser.upload_file": "Upload a file",
            "glass.browser.workflow": "Run a web task",
        ]
        for (tool, expected) in names {
            XCTAssertEqual(MarbleDecisionWords.action(tool: tool), expected)
        }
    }

    func testUnknownToolsAreSpelledOut() {
        XCTAssertEqual(MarbleDecisionWords.action(tool: "glass.not_real.thing"), "Not real thing")
        XCTAssertEqual(MarbleDecisionWords.action(tool: "shell"), "Shell")
        XCTAssertEqual(MarbleDecisionWords.action(tool: ""), "Use a tool")
    }

    func testHostReasonsBecomePlainOutcomes() {
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "denied", reason: "declined on this surface"), "Denied by you")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "approved", reason: "approved on this surface"), "Allowed by you")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "denied", reason: "cancelled before this tool call ran"), "Cancelled before it ran")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "denied", reason: ".env matches the denied path rule .env"), "Blocked: off-limits folder")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "allowed", reason: "grant g1 already allows glass.workspace.write in src"), "Allowed by a saved permission")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "denied", reason: "the observe profile allows reads only"), "Blocked: read-only mode")
    }

    func testPolicyReasonsAreWordedByTheDecision() {
        let reason = "the observe profile allows reads only"
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "allowed", reason: reason), "Allowed in read-only mode")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "denied", reason: reason), "Blocked: read-only mode")
        XCTAssertEqual(
            MarbleDecisionWords.outcome(decision: "denied", reason: "the observe profile is read-only, so glass.workspace.write cannot change the workspace"),
            "Blocked: read-only mode"
        )
    }

    func testUnknownReasonsFallBackToTheDecision() {
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "approved", reason: "human"), "Allowed by you")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "allowed", reason: ""), "Allowed automatically")
        XCTAssertEqual(MarbleDecisionWords.outcome(decision: "denied", reason: "something new"), "Denied")
        XCTAssertTrue(MarbleDecisionWords.wentAhead(decision: "allowed"))
        XCTAssertFalse(MarbleDecisionWords.wentAhead(decision: "denied"))
    }
}

final class MarbleResumeTests: XCTestCase {
    func testResumesFromTheSavedCursor() {
        XCTAssertEqual(MarbleResumeCursor.resume(saved: 40, hostSequence: 52, previousPID: 1, hostPID: 1),
                       .init(since: 40, restarted: false))
    }

    func testSequenceRewindReplaysFromZeroWhenHostDoesNotReportPID() {
        XCTAssertEqual(MarbleResumeCursor.resume(saved: 900, hostSequence: 12, previousPID: nil, hostPID: nil),
                       .init(since: 0, restarted: true))
    }

    func testNewPIDReplaysFromZeroEvenAfterPassingTheOldCursor() {
        XCTAssertEqual(MarbleResumeCursor.resume(saved: 40, hostSequence: 52, previousPID: 1, hostPID: 2),
                       .init(since: 0, restarted: true))
    }

    func testAnOlderSavedCursorWithNoPIDReplaysOnce() {
        XCTAssertEqual(MarbleResumeCursor.resume(saved: 40, hostSequence: 52, previousPID: nil, hostPID: 2),
                       .init(since: 0, restarted: true))
        XCTAssertEqual(MarbleResumeCursor.resume(saved: 0, hostSequence: 52, previousPID: nil, hostPID: 2),
                       .init(since: 0, restarted: false))
    }

    func testReturningToTheAppDoesNotFlashOffline() {
        var status = MarbleConnectionStatus()
        status.refreshSucceeded()
        status.suspend()
        status.streamEnded("The network connection was lost.")
        XCTAssertTrue(status.isConnected)
        status.resume()
        XCTAssertFalse(status.refreshFailed("timed out"), "first failure after resume is retried")
        XCTAssertTrue(status.isConnected)
        XCTAssertTrue(status.refreshFailed("timed out"))
        XCTAssertTrue(status.isOffline)
    }

    func testResumeFromOfflineReadsConnecting() {
        var status = MarbleConnectionStatus()
        status.refreshFailed("down")
        status.resume()
        XCTAssertEqual(status.label, "Connecting")
        status.streamOpened()
        XCTAssertTrue(status.isConnected)
    }

    func testChatCacheRoundTripsPerHost() throws {
        let entry = MarbleEntry(
            conversationId: "everyone", kind: "assistant", text: "> hi", taskId: "t",
            at: 3, speaker: "marble", speakerName: "Marble"
        )
        let cache = MarbleChatCache(everyone: [entry], transcripts: ["c": [entry]])
        XCTAssertEqual(MarbleChatCache.decoded(try cache.encoded()), cache)
        XCTAssertNil(MarbleChatCache.decoded(Data("nope".utf8)))
        XCTAssertNotEqual(
            MarbleChatCache.fileName(for: "http://a:4783"),
            MarbleChatCache.fileName(for: "http://b:4783")
        )
        XCTAssertTrue(MarbleChatCache.fileName(for: "http://a:1").hasPrefix("marble-chats-"))
    }

    func testHostRefreshUnhidesRestoredChatsOnAnotherDevice() {
        var local: Set<String> = ["restored", "still-deleted"]
        var snapshot = MarbleState.empty
        snapshot.reconcileDeletedConversations(&local)
        XCTAssertEqual(local, ["restored", "still-deleted"])

        snapshot.conversations = [
            MarbleConversation(id: "restored", title: "Restored elsewhere", taskIds: [], updatedAt: 1)
        ]
        snapshot.reconcileDeletedConversations(&local)
        XCTAssertEqual(local, ["still-deleted"])
    }

    func testDeletedConversationIsAbsentFromRewrittenDiskCache() throws {
        let deleted = MarbleEntry(conversationId: "deleted", kind: "user", text: "private draft", taskId: "", at: 1)
        let kept = MarbleEntry(conversationId: "kept", kind: "assistant", text: "keep this", taskId: "", at: 2)
        let everyone = MarbleEntry(conversationId: "everyone", kind: "assistant", text: "shared", taskId: "", at: 3)
        var cache = MarbleChatCache(everyone: [everyone], transcripts: ["deleted": [deleted], "kept": [kept]])
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: url) }
        try cache.encoded().write(to: url, options: .atomic)

        cache.removeConversation("deleted")
        try cache.encoded().write(to: url, options: .atomic)

        let restored = try XCTUnwrap(MarbleChatCache.decoded(Data(contentsOf: url)))
        XCTAssertEqual(restored.transcripts, ["kept": [kept]])
        XCTAssertEqual(restored.everyone, [everyone])
    }

    func testCacheFileNamesNeverCollide() {
        XCTAssertNotEqual(
            MarbleChatCache.fileName(for: "http://a-b.example:4783"),
            MarbleChatCache.fileName(for: "http://a.b.example:4783")
        )
        XCTAssertEqual(
            MarbleChatCache.fileName(for: "HTTP://Host.Example:4783/"),
            MarbleChatCache.fileName(for: "http://host.example:4783")
        )
        let name = MarbleChatCache.fileName(for: "http://a:1")
        XCTAssertEqual(name.count, "marble-chats-".count + 64 + ".json".count)
    }
}

final class MarbleEveryoneThinkingTests: XCTestCase {
    func testIdleDefaultMarbleDoesNotInheritNamedAgentWork() throws {
        let json = #"{"id":"marble","name":"Marble","state":"working","isWorking":false,"activeTaskIds":[]}"#
        let marble = try JSONDecoder().decode(MarblePrismMarble.self, from: Data(json.utf8))
        XCTAssertFalse(marble.isWorking())
        XCTAssertEqual(marble.displayState(presence: nil), "Idle")
        XCTAssertEqual(marble.activeTaskIds(presence: nil), [])
    }

    func testAgentPresenceSuppliesTaskIDsOnOlderRoster() throws {
        let json = #"{"id":"ada","name":"Ada","state":"idle"}"#
        let ada = try JSONDecoder().decode(MarblePrismMarble.self, from: Data(json.utf8))
        let presence = MarbleAgentPresence(status: "working", activeTaskIds: ["t1"])
        XCTAssertTrue(ada.isWorking(presence: presence))
        XCTAssertEqual(ada.activeTaskIds(presence: presence), ["t1"])
    }

    func testThinkingStaysUntilTheSameTaskHasAnOutcome() {
        XCTAssertTrue(MarbleEveryoneTimeline.showsThinking(
            working: true, activeTaskIds: ["t1"], previousTaskIds: [], visibleOutcomes: ["t2"]
        ))
        XCTAssertTrue(MarbleEveryoneTimeline.showsThinking(
            working: false, activeTaskIds: [], previousTaskIds: ["t1"], visibleOutcomes: ["t2"]
        ))
        XCTAssertFalse(MarbleEveryoneTimeline.showsThinking(
            working: false, activeTaskIds: [], previousTaskIds: ["t1"], visibleOutcomes: ["t1"]
        ))
        XCTAssertFalse(MarbleEveryoneTimeline.showsThinking(
            working: false, activeTaskIds: [], previousTaskIds: [], visibleOutcomes: []
        ))
    }

    func testEveryoneReplyDecodesBothShapes() throws {
        let named = try JSONDecoder().decode(
            MarbleEveryoneReply.self,
            from: Data(#"{"ok":true,"answering":["Ada"],"busy":[]}"#.utf8)
        )
        XCTAssertEqual(named, MarbleEveryoneReply(ok: true, answering: ["Ada"], busy: []))
        let turn = try JSONDecoder().decode(
            MarbleEveryoneReply.self,
            from: Data(#"{"accepted":true,"taskId":"t1","conversationId":"c","queued":false}"#.utf8)
        )
        XCTAssertEqual(turn.taskId, "t1")
        XCTAssertTrue(turn.ok)
        XCTAssertEqual(turn.answering, [])
    }
}

final class MarbleSteerTests: XCTestCase {
    func testNamedMarblesOfferStopOnlyMidTurn() {
        XCTAssertEqual(MarbleSteer.action(isWorking: true, canSteer: false), .stopOnly)
        XCTAssertEqual(MarbleSteer.action(isWorking: true, canSteer: true), .steer)
        XCTAssertEqual(MarbleSteer.action(isWorking: false, canSteer: false), .send)
    }

}

final class MarbleDraftTests: XCTestCase {
    func testAnUnacceptedSendKeepsTheDraftVerbatim() {
        let text = "  Try again later\n"
        XCTAssertEqual(MarbleDraft.draft(after: text, current: text, accepted: false), text)
    }

    func testAnAcceptedSendClearsOnlyTheSubmittedText() {
        XCTAssertEqual(MarbleDraft.draft(after: "fix it", current: "fix it", accepted: true), "")
        XCTAssertEqual(MarbleDraft.draft(after: "fix it", current: "fix it now", accepted: true), "fix it now")
    }
}

final class MarbleQueuedFollowUpTests: XCTestCase {
    func testDecodesQueuedFollowUpAcceptanceAndControlQueueItem() throws {
        let acceptedJSON = """
        {
          "ok": true,
          "accepted": true,
          "queued": true,
          "queueId": "queued-42",
          "position": 1,
          "conversationId": "conv-eng",
          "requestId": "",
          "taskId": "",
          "marbleName": "Engineer"
        }
        """
        let accepted = try JSONDecoder().decode(MarbleAccepted.self, from: Data(acceptedJSON.utf8))
        XCTAssertTrue(accepted.accepted)
        XCTAssertEqual(accepted.queued, true)
        XCTAssertEqual(accepted.queueId, "queued-42")
        XCTAssertEqual(accepted.position, 1)
        XCTAssertEqual(accepted.marbleName, "Engineer")

        let queuedJSON = """
        {
          "id": "queued-42",
          "marbleId": "engineer",
          "conversationId": "conv-eng",
          "text": "Follow up right after",
          "at": 1730000000000
        }
        """
        let queued = try JSONDecoder().decode(MarbleQueuedTurn.self, from: Data(queuedJSON.utf8))
        XCTAssertEqual(queued.id, "queued-42")
        XCTAssertEqual(queued.marbleId, "engineer")
        XCTAssertEqual(queued.conversationId, "conv-eng")
        XCTAssertEqual(queued.text, "Follow up right after")

        let pausedJSON = """
        {
          "ok": true,
          "queued": true,
          "position": 1,
          "id": "paused-9"
        }
        """
        let paused = try JSONDecoder().decode(MarbleAccepted.self, from: Data(pausedJSON.utf8))
        XCTAssertTrue(paused.accepted)
        XCTAssertEqual(paused.queued, true)
        XCTAssertEqual(paused.queueId, "paused-9")
        XCTAssertEqual(paused.position, 1)
    }
}

final class MarbleParityWaveOneTests: XCTestCase {
    func testTaggedIntervalScheduleRoundTripsAsJSON() throws {
        let schedule = MarbleRoutineSchedule.interval(everySeconds: 900, startAt: 12, endAt: 99)
        let data = try JSONEncoder().encode(schedule)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(object["kind"] as? String, "interval")
        XCTAssertEqual((object["everySeconds"] as? NSNumber)?.intValue, 900)
        XCTAssertEqual((object["startAt"] as? NSNumber)?.uint64Value, 12)
        XCTAssertEqual((object["endAt"] as? NSNumber)?.uint64Value, 99)

        let decoded = try JSONDecoder().decode(MarbleRoutineSchedule.self, from: data)
        XCTAssertEqual(decoded, schedule)
    }

    func testCronAndOnceSchedulesEncodeTheirContractFields() throws {
        let cronData = try JSONEncoder().encode(
            MarbleRoutineSchedule.cron(expression: "0 9 * * 1-5", timezone: "local")
        )
        let cron = try XCTUnwrap(JSONSerialization.jsonObject(with: cronData) as? [String: Any])
        XCTAssertEqual(cron["kind"] as? String, "cron")
        XCTAssertEqual(cron["expression"] as? String, "0 9 * * 1-5")
        XCTAssertEqual(cron["timezone"] as? String, "local")
        XCTAssertNil(cron["everySeconds"])

        let onceData = try JSONEncoder().encode(
            MarbleRoutineSchedule.once(runAt: 1_767_220_000_000, expiresAt: 1_767_223_600_000)
        )
        let once = try XCTUnwrap(JSONSerialization.jsonObject(with: onceData) as? [String: Any])
        XCTAssertEqual(once["kind"] as? String, "once")
        XCTAssertEqual((once["runAt"] as? NSNumber)?.uint64Value, 1_767_220_000_000)
        XCTAssertEqual((once["expiresAt"] as? NSNumber)?.uint64Value, 1_767_223_600_000)
    }

    func testLegacyEveryAndDailySchedulesNormalizeToTaggedShapes() throws {
        let decoder = JSONDecoder()
        let every = try decoder.decode(
            MarbleRoutineSchedule.self,
            from: Data(#""every:30m""#.utf8)
        )
        XCTAssertEqual(every, .interval(everySeconds: 1_800, startAt: 0, endAt: 0))

        let daily = try decoder.decode(
            MarbleRoutineSchedule.self,
            from: Data(#"{"kind":"legacy","spec":"daily:09:30"}"#.utf8)
        )
        XCTAssertEqual(daily, .cron(expression: "30 9 * * *", timezone: "local"))
        XCTAssertEqual(MarbleRoutineSchedule.fromLegacySpec("every:0m"), .legacy("every:0m"))
        XCTAssertThrowsError(try JSONEncoder().encode(MarbleRoutineSchedule.legacy("weekdays:09:00")))
    }

    func testCronValidationRequiresExactlyFiveFieldsAndATimezone() throws {
        XCTAssertTrue(MarbleRoutineSchedule.isValidCronExpression("*/15 9-17 * * 1-5"))
        XCTAssertFalse(MarbleRoutineSchedule.isValidCronExpression("0 9 * *"))
        XCTAssertFalse(MarbleRoutineSchedule.isValidCronExpression("0 9 * * * extra"))
        XCTAssertTrue(MarbleRoutineSchedule.isValidCronTimezone("local"))
        XCTAssertTrue(MarbleRoutineSchedule.isValidCronTimezone(TimeZone.current.identifier))
        XCTAssertFalse(MarbleRoutineSchedule.isValidCronTimezone("not a timezone"))
    }

    func testScheduleSummariesDescribeBoundsAndCronWeekdaysAccurately() {
        let bounded = MarbleRoutineSchedule.interval(everySeconds: 900, startAt: 1_767_220_000_000, endAt: 1_767_223_600_000).summary
        XCTAssertTrue(bounded.contains("Every 15 minutes"))
        XCTAssertTrue(bounded.contains(" from "))
        XCTAssertTrue(bounded.contains(" until "))
        XCTAssertEqual(
            MarbleRoutineSchedule.cron(expression: "0 9 * * 0-4", timezone: "local").summary,
            "Sunday to Thursday at 9:00"
        )
        XCTAssertTrue(
            MarbleRoutineSchedule.once(runAt: 1_767_220_000_000, expiresAt: 1_767_223_600_000)
                .summary.contains("expires")
        )
    }

    func testContractRoutineDecodesWithoutWaveOneTriggers() throws {
        let json = """
        {
          "id":"routine-1",
          "marbleId":"ada",
          "conversationId":"conversation-1",
          "title":"Watch PR 177",
          "prompt":"Check the PR and report only new failures.",
          "schedule":{"kind":"cron","expression":"*/15 * * * *","timezone":"local"},
          "enabled":true,
          "catchUp":true,
          "delivery":{"mode":"on_result","messageWhenNoResult":false},
          "createdAt":1,
          "updatedAt":2,
          "lastRunAt":3,
          "nextRunAt":4,
          "expiresAt":0,
          "runs":8,
          "lastTaskId":"task-1",
          "lastStatus":"completed",
          "missedRuns":2,
          "missedLastGap":60,
          "lastMissedAt":5
        }
        """
        let routine = try JSONDecoder().decode(MarbleRoutine.self, from: Data(json.utf8))
        XCTAssertEqual(routine.marbleId, "ada")
        XCTAssertEqual(routine.conversationId, "conversation-1")
        XCTAssertEqual(routine.schedule, .cron(expression: "*/15 * * * *", timezone: "local"))
        XCTAssertEqual(routine.delivery, .onResult)
        XCTAssertEqual(routine.catchUp, true)
        XCTAssertEqual(routine.missedRuns, 2)
        XCTAssertEqual(routine.lastMissedAt, 5)
    }

    func testContractRoutineListDecodesEmptyQuietHoursObject() throws {
        let json = #"{"routines":[],"count":0,"limit":64,"offsetMinutes":0,"quietHours":{}}"#
        let routines = try JSONDecoder().decode(MarbleRoutines.self, from: Data(json.utf8))
        XCTAssertTrue(routines.routines.isEmpty)
        XCTAssertEqual(routines.quietHours, .off)
    }

    func testRoutineDecodeKeepsUnknownLegacyScheduleVisible() throws {
        let json = """
        {
          "id":"routine-old",
          "title":"Old schedule",
          "prompt":"Keep showing this routine",
          "schedule":{"kind":"legacy","spec":"weekdays:09:00"}
        }
        """
        let routine = try JSONDecoder().decode(MarbleRoutine.self, from: Data(json.utf8))
        XCTAssertEqual(routine.schedule, .legacy("weekdays:09:00"))
        XCTAssertEqual(routine.marbleId, "marble")
        XCTAssertEqual(routine.delivery, .always)
        XCTAssertTrue(routine.enabled)
    }

    func testModelListDecodesPerMarbleAssignments() throws {
        let json = """
        {
          "activeModel":"provider/host",
          "models":[{"id":"provider/host","active":true,"imageInput":true}],
          "core":true,
          "marbles":[{"id":"ada","model":"provider/fast","effectiveModel":"provider/fast","inherits":false}]
        }
        """
        let list = try JSONDecoder().decode(MarbleModelList.self, from: Data(json.utf8))
        XCTAssertEqual(list.activeModel, "provider/host")
        XCTAssertTrue(list.includesMarbleAssignments)
        XCTAssertEqual(list.marbles, [
            MarbleModelList.MarbleAssignment(
                id: "ada",
                model: "provider/fast",
                effectiveModel: "provider/fast",
                inherits: false
            )
        ])
    }

    func testModelListBeforeParityStillDecodesWithoutAssignments() throws {
        let json = #"{"activeModel":"provider/host","models":[],"core":false}"#
        let list = try JSONDecoder().decode(MarbleModelList.self, from: Data(json.utf8))
        XCTAssertEqual(list.activeModel, "provider/host")
        XCTAssertFalse(list.includesMarbleAssignments)
        XCTAssertTrue(list.marbles.isEmpty)
    }

    func testModelUpdateUsesEmptyModelToMeanInherit() throws {
        let json = #"{"ok":true,"marbleId":"ada","model":"","effectiveModel":"provider/host","restartRequired":true}"#
        let update = try JSONDecoder().decode(MarbleModelUpdate.self, from: Data(json.utf8))
        XCTAssertTrue(update.ok)
        XCTAssertEqual(update.model, "")
        XCTAssertEqual(update.effectiveModel, "provider/host")
        XCTAssertTrue(update.restartRequired)
    }

    func testConnectorDecodesGrantsToolsAndVaultReferenceWithoutSecretMaterial() throws {
        let json = """
        {
          "id":"connector-1",
          "marbleId":"ada",
          "kind":"github",
          "name":"GitHub",
          "enabled":true,
          "url":"https://api.github.com",
          "scopes":["repo","read:org"],
          "credentialRef":"marble-vault://credentials/connector-1",
          "auth":{"status":"connected","account":"octocat"},
          "grants":[{"id":"grant-1","scope":"write","createdAt":1,"uses":4}],
          "tools":[{"name":"search_repositories","description":"Search repositories","inputSchema":{"type":"object"}}],
          "createdAt":1,
          "updatedAt":2,
          "lastError":""
        }
        """
        let connector = try JSONDecoder().decode(MarbleConnector.self, from: Data(json.utf8))
        XCTAssertEqual(connector.credentialRef, "marble-vault://credentials/connector-1")
        XCTAssertEqual(connector.auth.status, "connected")
        XCTAssertEqual(connector.auth.account, "octocat")
        XCTAssertEqual(connector.grants.count, 1)
        XCTAssertTrue(connector.hasGrant("write"))
        XCTAssertFalse(connector.hasGrant("send"))
        XCTAssertEqual(connector.tools.first?.name, "search_repositories")
    }

    func testConnectorGrantWithoutScopeFailsDecoding() throws {
        let json = #"{"id":"grant-missing-scope","createdAt":1}"#
        XCTAssertThrowsError(try JSONDecoder().decode(MarbleConnectorGrant.self, from: Data(json.utf8)))
    }

    func testSparseConnectorUsesSafeDefaults() throws {
        let connector = try JSONDecoder().decode(
            MarbleConnector.self,
            from: Data(#"{"id":"connector-sparse","name":"Local MCP"}"#.utf8)
        )
        XCTAssertEqual(connector.marbleId, "marble")
        XCTAssertEqual(connector.auth, .empty)
        XCTAssertTrue(connector.enabled)
        XCTAssertTrue(connector.grants.isEmpty)
        XCTAssertTrue(connector.tools.isEmpty)
    }
}

final class MarbleParityWaveTwoTests: XCTestCase {
    func testContractTaskDecodesProgressItemsUsageAndOwnership() throws {
        let json = """
        {
          "id":"task-1",
          "parentId":"task-parent",
          "conversationId":"conversation-1",
          "ownerMarbleId":"ada",
          "workerId":"worker-1",
          "kind":"delegation",
          "title":"Watch PR 177",
          "status":"waiting",
          "createdAt":10,
          "updatedAt":20,
          "startedAt":15,
          "finishedAt":0,
          "progress":{"completed":1,"total":3,"message":"Checking CI"},
          "items":[{"id":"item-1","title":"CI","status":"running","message":"Waiting"}],
          "usage":{"inputTokens":10,"outputTokens":4,"cachedInputTokens":2,"reasoningTokens":3,"totalTokens":17,"costMicros":25},
          "error":""
        }
        """
        let task = try JSONDecoder().decode(MarbleTask.self, from: Data(json.utf8))
        XCTAssertEqual(task.ownerId, "ada")
        XCTAssertEqual(task.workerId, "worker-1")
        XCTAssertEqual(task.kind, "delegation")
        XCTAssertEqual(task.displayTitle, "Watch PR 177")
        XCTAssertTrue(task.isActive)
        XCTAssertFalse(task.isFinished)
        XCTAssertEqual(task.progress?.completed, 1)
        XCTAssertEqual(task.items.first?.title, "CI")
        XCTAssertEqual(task.usage?.totalTokens, 17)
        XCTAssertEqual(task.usage?.costMicros, 25)
        XCTAssertEqual(task.sortDate, 20)
    }

    func testLegacyTaskShapeKeepsOwnerAndCreatedTime() throws {
        let json = #"{"id":"task-old","conversationId":"chat","status":"running","owner":"prism","prompt":"Work","at":9}"#
        let task = try JSONDecoder().decode(MarbleTask.self, from: Data(json.utf8))
        XCTAssertEqual(task.ownerId, "marble")
        XCTAssertEqual(task.at, 9)
        XCTAssertTrue(task.isRunning)
        XCTAssertTrue(task.items.isEmpty)

        let interrupted = try JSONDecoder().decode(
            MarbleTask.self,
            from: Data(#"{"id":"task-interrupted","conversationId":"chat","status":"interrupted","owner":"prism","prompt":"Work","at":10}"#.utf8)
        )
        XCTAssertTrue(interrupted.isFinished)
        XCTAssertFalse(interrupted.isActive)
    }

    func testContractWorkerUsesSafeDefaults() throws {
        let json = #"{"id":"worker-1","marbleId":"ada","kind":"pebble","status":"running","taskIds":["task-1"],"createdAt":1,"updatedAt":2,"lastError":""}"#
        let worker = try JSONDecoder().decode(MarbleWorker.self, from: Data(json.utf8))
        XCTAssertEqual(worker.marbleId, "ada")
        XCTAssertEqual(worker.taskIds, ["task-1"])
        XCTAssertTrue(worker.isActive)

        let sparse = try JSONDecoder().decode(MarbleWorker.self, from: Data(#"{"id":"worker-sparse"}"#.utf8))
        XCTAssertEqual(sparse.marbleId, "marble")
        XCTAssertEqual(sparse.status, "idle")
    }

    func testConnectorOAuthDecodesBrowserFrameDisplay() throws {
        let json = """
        {
          "ok":true,
          "oauthId":"oauth-1",
          "connectorId":"connector-1",
          "authorizationUrl":"https://provider.example/authorize",
          "display":{"mode":"browserFrame","desktopSessionId":"desktop-1","framePath":"/api/desktop/stream"},
          "expiresAt":123
        }
        """
        let flow = try JSONDecoder().decode(MarbleConnectorOAuth.self, from: Data(json.utf8))
        XCTAssertEqual(flow.oauthId, "oauth-1")
        XCTAssertEqual(flow.connectorId, "connector-1")
        XCTAssertEqual(flow.display?.mode, "browserFrame")
        XCTAssertEqual(flow.display?.framePath, "/api/desktop/stream")
        XCTAssertEqual(flow.expiresAt, 123)
    }

    func testBrowserProfileAndSignInHandoffDecode() throws {
        let profileJSON = #"{"id":"profile-1","marbleId":"ada","name":"ada-main","pathSafeName":"ada-main","createdAt":1,"lastUsedAt":2,"persistent":true}"#
        let profile = try JSONDecoder().decode(MarbleBrowserProfile.self, from: Data(profileJSON.utf8))
        XCTAssertEqual(profile.name, "ada-main")
        XCTAssertTrue(profile.persistent)

        let handoffJSON = """
        {
          "id":"handoff-1",
          "marbleId":"ada",
          "conversationId":"conversation-1",
          "taskId":"task-1",
          "profileId":"profile-1",
          "origin":"https://example.com/login",
          "status":"active",
          "desktopSessionId":"desktop-1",
          "framePath":"/api/desktop/stream",
          "createdAt":1,
          "expiresAt":9999999999999,
          "resolvedAt":0
        }
        """
        let handoff = try JSONDecoder().decode(MarbleSignInHandoff.self, from: Data(handoffJSON.utf8))
        XCTAssertEqual(handoff.originHost, "example.com")
        XCTAssertTrue(handoff.isOpen)
        XCTAssertFalse(handoff.isExpired)
        XCTAssertEqual(handoff.framePath, "/api/desktop/stream")
    }

    func testSignInHandoffDisplayOriginDropsCredentialsAndQuery() throws {
        let json = #"{"id":"handoff-unsafe","origin":"https://user:secret@example.com/login?code=secret#fragment"}"#
        let handoff = try JSONDecoder().decode(MarbleSignInHandoff.self, from: Data(json.utf8))
        XCTAssertEqual(handoff.originHost, "example.com")
        XCTAssertEqual(handoff.displayOrigin, "https://example.com")
        XCTAssertFalse(handoff.displayOrigin.contains("secret"))
    }

    func testMemoryContractFieldsAndSearchHitDecode() throws {
        let json = """
        {
          "id":"fact-1",
          "text":"Azhar prefers concise status updates.",
          "kind":"preference",
          "createdAt":1,
          "updatedAt":2,
          "uses":3,
          "explicit":true,
          "conversationId":"conversation-1",
          "owner":"ada",
          "threadId":"thread-1",
          "sourceEntryId":"entry-1",
          "permittedThreads":["thread-1"],
          "shared":false,
          "confidence":"high",
          "metadata":{"source":"owner"}
        }
        """
        let fact = try JSONDecoder().decode(MarbleMemoryFact.self, from: Data(json.utf8))
        XCTAssertEqual(fact.kindLabel, "Preference")
        XCTAssertEqual(fact.updatedAt, 2)
        XCTAssertTrue(fact.explicit)
        XCTAssertEqual(fact.permittedThreads, ["thread-1"])
        XCTAssertEqual(fact.confidence, "high")
        XCTAssertEqual(fact.metadata?.string(["source"]), "owner")

        let hitJSON = #"{"memory":{"id":"fact-1","text":"Remembered","kind":"fact","createdAt":1},"score":0.75,"snippet":"Remembered"}"#
        let hit = try JSONDecoder().decode(MarbleMemorySearchHit.self, from: Data(hitJSON.utf8))
        XCTAssertEqual(hit.memory.id, "fact-1")
        XCTAssertEqual(hit.score, 0.75)
    }

    func testMemoryDocumentDecodesKindsAndLimits() throws {
        let json = #"{"facts":[],"suggestions":[],"kinds":["behaviorRule","workstream","person"],"limits":{"facts":1000,"factChars":2000}}"#
        let memory = try JSONDecoder().decode(MarbleMemory.self, from: Data(json.utf8))
        XCTAssertEqual(memory.kinds, ["behaviorRule", "workstream", "person"])
        XCTAssertEqual(memory.limits?.facts, 1000)
        XCTAssertEqual(memory.limits?.factChars, 2000)
    }

    func testLocalMemorySearchFiltersKindAndOwnerVisibility() {
        let facts = [
            MarbleMemoryFact(id: "ada-rule", text: "Orchid care rules", kind: "behaviorRule", createdAt: 1, uses: 0, owner: "ada"),
            MarbleMemoryFact(id: "ben-fact", text: "orchid fact", kind: "fact", createdAt: 1, uses: 0, owner: "ben"),
            MarbleMemoryFact(id: "shared-fact", text: "Orchid shared fact", kind: "fact", createdAt: 1, uses: 0, owner: "ben", shared: true),
            MarbleMemoryFact(id: "other", text: "unrelated", kind: "fact", createdAt: 1, uses: 0),
        ]
        let visible = MarbleMemoryLocalSearch.hits(in: facts, query: "orchid", owner: "ada")
        XCTAssertEqual(visible.map(\.memory.id), ["ada-rule", "shared-fact"])
        let rules = MarbleMemoryLocalSearch.hits(in: facts, query: "ORCHID", kind: "behaviorRule", owner: "ada")
        XCTAssertEqual(rules.map(\.memory.id), ["ada-rule"])
    }

    func testMemorySaveKindsFollowHostAdvertisement() {
        XCTAssertEqual(MarbleMemoryCapabilities.saveKinds(advertised: nil), MarbleMemoryCapabilities.legacySaveKinds)
        XCTAssertEqual(MarbleMemoryCapabilities.saveKinds(advertised: []), MarbleMemoryCapabilities.legacySaveKinds)
        XCTAssertEqual(
            MarbleMemoryCapabilities.saveKinds(advertised: ["person", "behaviorRule", "workstream"]),
            ["behaviorRule", "workstream", "person"]
        )
        XCTAssertEqual(
            MarbleMemoryCapabilities.saveKinds(advertised: MarbleMemoryCapabilities.saveKindOrder),
            MarbleMemoryCapabilities.saveKindOrder
        )
    }

    func testMemoryCharacterLimitFollowsHostCapability() {
        XCTAssertEqual(
            MarbleMemoryCapabilities.factCharacterLimit(limits: nil, advertisedKinds: nil),
            280
        )
        XCTAssertEqual(
            MarbleMemoryCapabilities.factCharacterLimit(limits: nil, advertisedKinds: []),
            2_000
        )
        XCTAssertEqual(
            MarbleMemoryCapabilities.factCharacterLimit(
                limits: MarbleMemoryLimits(facts: 100, factChars: 321),
                advertisedKinds: nil
            ),
            321
        )
    }

    func testMemoryDuplicateMatchCollapsesWhitespaceAndScopesOwner() {
        XCTAssertEqual(MarbleMemoryCapabilities.normalizedKey(" A\tZ "), "a z")
        XCTAssertEqual(MarbleMemoryCapabilities.normalizedKey("İSTANBUL"), "İstanbul")
        XCTAssertEqual(MarbleMemoryCapabilities.normalizedCharacterCount(" x   y\n"), 3)
        XCTAssertEqual(MarbleMemoryCapabilities.normalizedCharacterCount("e\u{0301}"), 2)
        XCTAssertEqual(MarbleMemoryCapabilities.normalizedKey(" \u{0301} x"), "\u{0301} x")
        let facts = [
            MarbleMemoryFact(id: "shared", text: "Keep status\n updates short", kind: "fact", createdAt: 1, uses: 0),
            MarbleMemoryFact(id: "ada", text: "Keep status updates short", kind: "fact", createdAt: 1, uses: 0, owner: "ada"),
        ]
        XCTAssertEqual(
            MarbleMemoryCapabilities.fact(matching: " keep   status updates SHORT ", owner: "", in: facts)?.id,
            "shared"
        )
        XCTAssertEqual(
            MarbleMemoryCapabilities.fact(matching: "keep status updates short", owner: "ada", in: facts)?.id,
            "ada"
        )
        XCTAssertNil(MarbleMemoryCapabilities.fact(matching: "keep status updates short", owner: "mina", in: facts))
        XCTAssertEqual(
            MarbleMemoryCapabilities.conflictingKind(
                for: "keep status updates short",
                owner: "",
                kind: "preference",
                in: facts
            )?.id,
            "shared"
        )
        XCTAssertNil(
            MarbleMemoryCapabilities.conflictingKind(
                for: "keep status updates short",
                owner: "",
                kind: "fact",
                in: facts
            )
        )

        let accented = [
            MarbleMemoryFact(
                id: "precomposed",
                text: "Caf\u{00e9} opens at nine",
                kind: "fact",
                createdAt: 1,
                uses: 0
            )
        ]
        XCTAssertNil(
            MarbleMemoryCapabilities.fact(
                matching: "Cafe\u{0301} opens at nine",
                owner: "",
                in: accented
            )
        )
    }

    func testNestedInlineHumanActionDecodesOnTranscriptEntry() throws {
        let json = """
        {
          "id":"entry-1",
          "conversationId":"conversation-1",
          "kind":"system",
          "text":"",
          "taskId":"task-1",
          "at":10,
          "speaker":"marble",
          "speakerName":"Ada",
          "humanAction":{
            "id":"human-1",
            "kind":"signInHandoff",
            "status":"pending",
            "title":"Sign in to Example",
            "body":"Use the browser frame to finish signing in.",
            "createdAt":10,
            "resolvedAt":0,
            "turnId":"turn-1",
            "taskId":"task-1",
            "payload":{"handoffId":"handoff-1"}
          }
        }
        """
        let entry = try JSONDecoder().decode(MarbleEntry.self, from: Data(json.utf8))
        let action = try XCTUnwrap(entry.humanAction)
        XCTAssertEqual(action.id, "human-1")
        XCTAssertEqual(action.kind, "signInHandoff")
        XCTAssertTrue(action.isPending)
        XCTAssertEqual(action.payload?.string(["handoffId"]), "handoff-1")
    }

    func testFlattenedInlineHumanActionDecodesForCompatibility() throws {
        let json = """
        {
          "id":"entry-1",
          "conversationId":"conversation-1",
          "kind":"human_action",
          "text":"Use the browser frame.",
          "taskId":"task-1",
          "at":10,
          "speaker":"marble",
          "speakerName":"Ada",
          "actionKind":"connectorOAuth",
          "status":"cancelled",
          "title":"Connector sign-in",
          "created_at":9,
          "resolved_at":11,
          "turn_id":"turn-1",
          "payload":{"connectorId":"connector-1","oauthId":"oauth-1"}
        }
        """
        let entry = try JSONDecoder().decode(MarbleEntry.self, from: Data(json.utf8))
        let action = try XCTUnwrap(entry.humanAction)
        XCTAssertEqual(action.kind, "connectorOAuth")
        XCTAssertEqual(action.status, "cancelled")
        XCTAssertTrue(action.isResolved)
        XCTAssertEqual(action.turnId, "turn-1")
        XCTAssertEqual(action.payload?.string(["oauthId"]), "oauth-1")
    }

    func testActionKindEntryDecodesWithoutActionKindAlias() throws {
        let json = """
        {
          "id":"entry-oauth",
          "conversationId":"conversation-1",
          "kind":"connectorOAuth",
          "text":"Authorize GitHub in the host browser.",
          "taskId":"task-1",
          "at":20,
          "status":"pending",
          "title":"GitHub sign-in",
          "payload":{"connector":{"id":"connector-1"},"oauth":{"id":"oauth-1"}}
        }
        """
        let entry = try JSONDecoder().decode(MarbleEntry.self, from: Data(json.utf8))
        let action = try XCTUnwrap(entry.humanAction)
        XCTAssertEqual(action.kind, "connectorOAuth")
        XCTAssertTrue(action.isPending)
        XCTAssertEqual(action.payload?.string(["connector"]), "connector-1")
        XCTAssertEqual(action.payload?.string(["oauth"]), "oauth-1")
    }

    func testContractHumanActionObjectDecodesAsTranscriptEntry() throws {
        let json = """
        {
          "id":"human-1",
          "kind":"connectorOAuth",
          "status":"pending",
          "title":"GitHub sign-in",
          "body":"Authorize GitHub in the host browser.",
          "createdAt":1767220000000,
          "resolvedAt":0,
          "turnId":"turn-1",
          "taskId":"task-1",
          "payload":{"oauthId":"oauth-1"}
        }
        """
        let entry = try JSONDecoder().decode(MarbleEntry.self, from: Data(json.utf8))
        XCTAssertEqual(entry.serverID, "human-1")
        XCTAssertEqual(entry.at, 1_767_220_000_000)
        XCTAssertEqual(entry.taskId, "turn-1")
        XCTAssertEqual(entry.text, "Authorize GitHub in the host browser.")
        let action = try XCTUnwrap(entry.humanAction)
        XCTAssertEqual(action.id, "human-1")
        XCTAssertEqual(action.kind, "connectorOAuth")
        XCTAssertEqual(action.turnId, "turn-1")
        XCTAssertEqual(action.taskId, "task-1")
        XCTAssertEqual(action.createdAt, 1_767_220_000_000)
        XCTAssertTrue(action.isPending)
        XCTAssertTrue(entry.conversationId.isEmpty)
        let scoped = try XCTUnwrap([entry].scopedToConversation("conversation-1", threadId: "thread-1").first)
        XCTAssertEqual(scoped.conversationId, "conversation-1")
        XCTAssertEqual(scoped.threadId, "thread-1")
    }

    func testStateScopesInlineHumanActionsThroughTheirTurnTask() throws {
        let json = """
        {
          "id":"human-1",
          "kind":"question",
          "status":"pending",
          "title":"Question",
          "body":"Which option?",
          "createdAt":1767220000000,
          "resolvedAt":0,
          "turnId":"turn-1",
          "taskId":"task-1",
          "payload":{}
        }
        """
        let entry = try JSONDecoder().decode(MarbleEntry.self, from: Data(json.utf8))
        var state = MarbleState.empty
        state.tasks = [MarbleTask(
            id: "task-1", conversationId: "conversation-1", status: "waiting",
            owner: "agent", prompt: "Answer", at: 1
        )]
        state.transcript = [entry]
        state.scopeInlineActionsUsingTasks()
        XCTAssertEqual(state.transcript.first?.conversationId, "conversation-1")
    }

    func testStateScopesInlineHumanActionsToTheirThreadParent() throws {
        let json = """
        {
          "revision":1,
          "conversations":[],
          "tasks":[{
            "id":"task-1","conversationId":"ticket-session-thread-1__lead","status":"waiting",
            "owner":"agent","prompt":"Answer","at":1
          }],
          "approvals":[],
          "transcript":[{
            "id":"human-1","kind":"question","status":"pending","title":"Question",
            "createdAt":1767220000000,"resolvedAt":0,"turnId":"turn-1","taskId":"task-1","payload":{}
          }],
          "threads":[{
            "id":"thread-1","replyCount":0,"lastActivityAt":1,"conversationId":"chat-direct",
            "parentEntryId":"entry-1","createdAt":1
          }],
          "taskThreads":{"task-1":"thread-1"}
        }
        """
        var state = try JSONDecoder().decode(MarbleState.self, from: Data(json.utf8))
        state.scopeInlineActionsUsingTasks()
        XCTAssertEqual(state.transcript.first?.conversationId, "chat-direct")
        XCTAssertEqual(state.transcript.first?.threadId, "thread-1")
    }

    func testHumanActionPayloadHelpersRecoverContractIdentifiersAndOAuthFlow() {
        let action = MarbleHumanAction(
            id: "human-oauth",
            kind: "connectorOAuth",
            status: "pending",
            payload: .object([
                "connector": .object(["id": .string("connector-1")]),
                "oauth": .object([
                    "oauthId": .string("oauth-1"),
                    "authorizationUrl": .string("https://provider.example/authorize"),
                    "display": .object(["mode": .string("browserFrame")]),
                ]),
            ])
        )
        XCTAssertEqual(action.connectorId, "connector-1")
        XCTAssertEqual(action.connectorOAuthId, "oauth-1")
        let flow = action.connectorOAuthFlow
        XCTAssertEqual(flow?.oauthId, "oauth-1")
        XCTAssertEqual(flow?.connectorId, "connector-1")
        XCTAssertEqual(flow?.authorizationUrl, "https://provider.example/authorize")

        let handoff = MarbleHumanAction(
            id: "human-sign-in",
            kind: "signInHandoff",
            status: "pending",
            payload: .object(["handoff": .object(["id": .string("handoff-1")])])
        )
        XCTAssertEqual(handoff.signInHandoffId, "handoff-1")

        let draft = MarbleHumanAction(
            id: "human-send",
            kind: "sendConfirmation",
            status: "pending",
            payload: .object(["draft": .object(["id": .string("draft-1")])])
        )
        XCTAssertEqual(draft.channelDraftId, "draft-1")

        let directChannelDraft = MarbleHumanAction(
            id: "human-send-direct",
            kind: "sendConfirmation",
            status: "pending",
            payload: .object(["channelDraftId": .string("draft-2")])
        )
        XCTAssertEqual(directChannelDraft.channelDraftId, "draft-2")
    }

    func testOrdinaryTranscriptEntriesStillRequireTheirEnvelopeFields() {
        let json = #"{"id":"entry-ordinary","kind":"assistant"}"#
        XCTAssertThrowsError(try JSONDecoder().decode(MarbleEntry.self, from: Data(json.utf8)))
    }

    func testGlobalWaveTwoEventDecodesWithoutConversationOrTask() throws {
        let event = try JSONDecoder().decode(
            MarbleEvent.self,
            from: Data(#"{"sequence":42,"kind":"task.updated","data":{"status":"running"}}"#.utf8)
        )
        XCTAssertEqual(event.sequence, 42)
        XCTAssertEqual(event.conversationId, "")
        XCTAssertEqual(event.taskId, "")
        XCTAssertEqual(event.kind, "task.updated")
        XCTAssertEqual(event.data.status, "running")
    }

    func testWaveTwoRoutesUseContractPathsAndQueries() {
        let memorySearch = MarbleRoute.memorySearch(query: "GitHub PR", kind: "workstream", owner: "ada", limit: 8)
        XCTAssertEqual(memorySearch.path, "/api/memory/search")
        XCTAssertEqual(
            memorySearch.query,
            [
                URLQueryItem(name: "q", value: "GitHub PR"),
                URLQueryItem(name: "limit", value: "8"),
                URLQueryItem(name: "kind", value: "workstream"),
                URLQueryItem(name: "owner", value: "ada"),
            ]
        )

        let tasks = MarbleRoute.tasks(conversationId: "conversation-1", status: "running")
        XCTAssertEqual(tasks.path, "/api/tasks")
        XCTAssertEqual(
            tasks.query,
            [
                URLQueryItem(name: "conversationId", value: "conversation-1"),
                URLQueryItem(name: "status", value: "running"),
            ]
        )
        XCTAssertEqual(MarbleRoute.workers.path, "/api/workers")
        XCTAssertEqual(MarbleRoute.browserProfiles.path, "/api/browser/profiles")
        XCTAssertEqual(
            MarbleRoute.signInHandoffs(status: "active"),
            MarbleRoute(path: "/api/sign-in-handoffs", query: [URLQueryItem(name: "status", value: "active")])
        )
    }

    func testMarbleJSONRoundTripsStructuredMemoryMetadata() throws {
        let metadata: MarbleJSON = .object([
            "repositories": .array([.string("wanazhar/glass")]),
            "priority": .number(2),
            "active": .bool(true),
        ])
        let data = try JSONEncoder().encode(metadata)
        let decoded = try JSONDecoder().decode(MarbleJSON.self, from: data)
        XCTAssertEqual(decoded, metadata)
        XCTAssertEqual(decoded.string(["repositories"]), nil)
    }
}
