import Foundation
import Security

/// HTTP and server-sent-event access to a Marble host.
final class MarbleClient: @unchecked Sendable {
    let endpoint: MarbleEndpoint
    let session: URLSession
    /// Answers to the person's prompts, including secrets, never touch a disk cache.
    private let answerSession: URLSession
    let decoder = JSONDecoder()

    init(endpoint: MarbleEndpoint) {
        self.endpoint = endpoint
        let configuration = URLSessionConfiguration.default
        configuration.timeoutIntervalForRequest = 60
        configuration.timeoutIntervalForResource = 60 * 60 * 4
        configuration.httpShouldSetCookies = true
        configuration.httpCookieAcceptPolicy = .always
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.urlCache = nil
        let delegate: URLSessionDelegate? =
            endpoint.baseURL.scheme == "https"
                ? MarblePinnedSessionDelegate() : nil
        session = URLSession(
            configuration: configuration,
            delegate: delegate,
            delegateQueue: nil
        )
        let ephemeral = URLSessionConfiguration.ephemeral
        ephemeral.timeoutIntervalForRequest = 60
        ephemeral.urlCache = nil
        ephemeral.requestCachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        ephemeral.httpShouldSetCookies = false
        answerSession = URLSession(
            configuration: ephemeral,
            delegate: endpoint.baseURL.scheme == "https" ? MarblePinnedSessionDelegate() : nil,
            delegateQueue: nil
        )
    }

    // MARK: - Requests

    func makeRequest(
        path: String,
        query: [URLQueryItem] = [],
        method: String = "GET",
        body: Data? = nil,
        acceptsEventStream: Bool = false
    ) throws -> URLRequest {
        var request = try endpoint.request(
            path: path,
            query: query,
            method: method,
            body: body,
            acceptsEventStream: acceptsEventStream
        )
        if method == "POST" && ["/api/turns", "/api/turns/retry", "/api/turns/follow-up", "/api/turns/steer", "/api/everyone", "/api/prism/dispatch"].contains(path) {
            request.setValue(TimeZone.autoupdatingCurrent.identifier, forHTTPHeaderField: "X-Marble-Time-Zone")
        }
        return request
    }

    func makeRequest(
        route: MarbleRoute,
        method: String = "GET",
        body: Data? = nil,
        acceptsEventStream: Bool = false
    ) throws -> URLRequest {
        try makeRequest(
            path: route.path,
            query: route.query,
            method: method,
            body: body,
            acceptsEventStream: acceptsEventStream
        )
    }

    /// A renewed certificate fails the pin check once; re-pair against the
    /// token and retry the request before giving up.
    private func withRepin<T>(_ work: () async throws -> T) async throws -> T {
        do {
            return try await work()
        } catch let error as MarbleClientError {
            guard case .tls = error, endpoint.baseURL.scheme == "https",
                  endpoint.token != nil
            else { throw error }
            _ = try await MarblePinning.pin(endpoint)
            return try await work()
        }
    }

    func fetch<T: Decodable>(_ request: URLRequest) async throws -> T {
        try await withRepin {
            do {
                let (data, response) = try await session.data(for: request)
                try marbleValidate(response, data: data)
                return try decoder.decode(T.self, from: data)
            } catch let error as MarbleClientError {
                throw error
            } catch {
                throw MarbleClientError.requestError(error)
            }
        }
    }

    /// Raw bytes for endpoints that return a whole document (export).
    func fetchData(_ request: URLRequest) async throws -> Data {
        try await withRepin {
            do {
                let (data, response) = try await session.data(for: request)
                try marbleValidate(response, data: data)
                return data
            } catch let error as MarbleClientError {
                throw error
            } catch {
                throw MarbleClientError.requestError(error)
            }
        }
    }

    private func post(_ path: String, body: Encodable? = nil, acceptsNotFound: Bool = false, timeout: TimeInterval? = nil) async throws {
        let data = try body.map { try JSONEncoder().encode($0) }
        var request = try makeRequest(path: path, method: "POST", body: data)
        if let timeout { request.timeoutInterval = timeout }
        do {
            let (responseData, response) = try await session.data(for: request)
            try marbleValidate(response, data: responseData, acceptsNotFound: acceptsNotFound)
        } catch let error as MarbleClientError {
            throw error
        } catch {
            throw MarbleClientError.requestError(error)
        }
    }

    // MARK: - Product API

    func health(timeout: TimeInterval? = nil) async throws -> MarbleHealth {
        // healthz answers 503 with the same JSON body when the engine is down;
        // onboarding needs that body to say so instead of "unreachable". Every
        // failure maps through MarbleClientError so the evaluator can tell a
        // refused request from a silent one.
        try await withRepin {
            do {
                var request = try makeRequest(route: .health)
                if let timeout { request.timeoutInterval = timeout }
                let (data, response) = try await session.data(for: request)
                let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                if status != 503 { try marbleValidate(response, data: data) }
                return try decoder.decode(MarbleHealth.self, from: data)
            } catch let error as MarbleClientError {
                throw error
            } catch {
                throw MarbleClientError.requestError(error)
            }
        }
    }

    /// Lean state: control, presence, and counts without every transcript.
    func state() async throws -> MarbleState {
        try await fetch(try makeRequest(route: .state))
    }

    func transcript(conversationId: String, around: String? = nil,
                    before: String? = nil) async throws -> MarbleTranscriptPage {
        let limit = around == nil ? MarbleHistoryWindow.pageSize : nil
        let route = MarbleRoute.transcript(conversationId: conversationId, main: true, around: around)
        func scoped(_ page: MarbleTranscriptPage) -> MarbleTranscriptPage {
            var page = page
            page.entries = page.entries.scopedToConversation(conversationId)
            return page
        }
        let page: MarbleTranscriptPage = try await fetch(try makeRequest(route: route.history(before: before, limit: limit)))
        // Older hosts already honored limit without advertising a back cursor.
        if around == nil, before == nil, page.hasMore == nil, page.entries.count == limit {
            let unpaged: MarbleTranscriptPage = try await fetch(try makeRequest(route: route))
            return scoped(unpaged)
        }
        return scoped(page)
    }

    func send(text: String, conversationId: String?, threadId: String? = nil,
              clientMessageId: UUID? = nil, attachmentIds: [String]? = nil) async throws -> MarbleAccepted {
        let data = try JSONEncoder().encode(
            MarbleTurnBody(
                text: text,
                conversationId: conversationId,
                threadId: threadId,
                clientMessageId: clientMessageId,
                attachmentIds: attachmentIds
            )
        )
        return try await fetch(
            try makeRequest(path: "/api/turns", method: "POST", body: data)
        )
    }

    func uploadAttachment(scopeId: String, name: String, mediaType: String, data: Data) async throws -> MarbleAttachment {
        struct Body: Encodable {
            let scopeId: String
            let name: String
            let mediaType: String
            let dataBase64: String
        }
        struct Reply: Decodable {
            let attachment: MarbleAttachment
        }
        let reply: Reply = try await postJSON(
            "/api/attachments",
            body: Body(
                scopeId: scopeId,
                name: name,
                mediaType: mediaType,
                dataBase64: data.base64EncodedString()
            )
        )
        return reply.attachment
    }

    /// Ship redacted on-device diagnostics to the host's private journal.
    @discardableResult
    func uploadDiagnostics(deviceId: String, records: [[String: Any]]) async throws -> Int {
        struct Reply: Decodable { let accepted: Int }
        let body = try JSONSerialization.data(withJSONObject: [
            "deviceId": deviceId,
            "records": records,
        ])
        let request = try makeRequest(path: "/api/diagnostics/ios", method: "POST", body: body)
        let reply: Reply = try await withRepin {
            do {
                let (data, response) = try await session.data(for: request)
                try marbleValidate(response, data: data)
                return try decoder.decode(Reply.self, from: data)
            } catch let error as MarbleClientError {
                throw error
            } catch {
                throw MarbleClientError.requestError(error)
            }
        }
        return reply.accepted
    }

    func deleteAttachment(scopeId: String, id: String) async throws {
        try await post("/api/attachments/\(encoded(scopeId))/\(encoded(id))/delete")
    }

    func fetchAttachment(scopeId: String, id: String) async throws -> Data {
        try await fetchData(makeRequest(path: "/api/attachments/\(encoded(scopeId))/\(encoded(id))"))
    }

    func linkPreview(url: String) async throws -> MarbleLinkPreview {
        try await fetch(makeRequest(
            path: "/api/link-preview",
            query: [URLQueryItem(name: "url", value: url)]
        ))
    }

    func fetchActivity(filter: MarbleActivityFilter = .all) async throws -> MarbleActivitySnapshot {
        let query = [URLQueryItem(name: "filter", value: filter.rawValue)]
        return try await fetch(try makeRequest(path: "/api/activity", query: query))
    }

    /// Queue a follow-up message that runs immediately after the active turn finishes.
    func sendFollowUp(
        text: String,
        conversationId: String?,
        marbleId: String? = nil,
        threadId: String? = nil,
        clientMessageId: UUID? = nil,
        attachmentIds: [String]? = nil
    ) async throws -> MarbleAccepted {
        struct Body: Encodable {
            var text: String
            var conversationId: String?
            var marbleId: String?
            var threadId: String?
            var clientMessageId: String?
            var attachmentIds: [String]?
        }
        let data = try JSONEncoder().encode(
            Body(
                text: text,
                conversationId: conversationId,
                marbleId: marbleId,
                threadId: threadId,
                clientMessageId: clientMessageId?.uuidString.lowercased(),
                attachmentIds: attachmentIds?.isEmpty == false ? attachmentIds : nil
            )
        )
        var request = try makeRequest(path: "/api/turns/follow-up", method: "POST", body: data)
        request.timeoutInterval = 15
        return try await fetch(request)
    }

    /// Correct the running turn without stopping and restarting it.
    func steer(text: String, conversationId: String?, taskId: String?) async throws {
        struct Body: Encodable {
            var text: String
            var conversationId: String?
            var taskId: String?
        }
        try await post(
            "/api/turns/steer",
            body: Body(text: text, conversationId: conversationId, taskId: taskId),
            timeout: 15
        )
    }

    func createConversation(marbleId: String? = nil) async throws -> MarbleConversation {
        struct Body: Encodable { let marbleId: String }
        struct Reply: Decodable { let conversation: MarbleConversation }
        let reply: Reply = try await postJSON("/api/conversations", body: marbleId.map { Body(marbleId: $0) })
        return reply.conversation
    }

    func renameConversation(id: String, title: String) async throws {
        struct Body: Encodable { var title: String }
        try await post("/api/conversations/\(encoded(id))/rename", body: Body(title: title))
    }

    func conversationStats(id: String) async throws -> MarbleConversationStats {
        try await fetch(try makeRequest(path: "/api/conversations/\(encoded(id))/stats", method: "GET", body: nil))
    }

    /// Fork a chat, optionally from one message; Core forks the context.
    func forkConversation(id: String, entryId: String?) async throws -> MarbleConversation {
        struct Body: Encodable { let entryId: String? }
        struct Reply: Decodable { let conversation: MarbleConversation }
        let reply: Reply = try await postJSON("/api/conversations/\(encoded(id))/fork", body: Body(entryId: entryId))
        return reply.conversation
    }

    /// Rewind the chat's context to a message; later rows stay visible.
    func rewindConversation(id: String, entryId: String) async throws {
        struct Body: Encodable { let entryId: String }
        try await post("/api/conversations/\(encoded(id))/rewind", body: Body(entryId: entryId))
    }

    func models() async throws -> MarbleModelList {
        try await fetch(try makeRequest(path: "/api/models", method: "GET", body: nil))
    }

    func commands() async throws -> [MarbleCommand] {
        struct Reply: Decodable { let commands: [MarbleCommand] }
        let reply: Reply = try await fetch(try makeRequest(path: "/api/commands", method: "GET", body: nil))
        return reply.commands
    }

    func humanInputRequests() async throws -> [MarbleHumanInputRequest] {
        struct Reply: Decodable { let requests: [MarbleHumanInputRequest] }
        let reply: Reply = try await fetch(try makeRequest(path: "/api/human-input", method: "GET", body: nil))
        return reply.requests
    }

    /// Send the person's secret or answers, or decline when both are nil.
    func answerHumanInput(ticket: String, secret: String?, answers: [[String]]? = nil) async throws {
        var object: [String: Any] = ["ticket": ticket]
        if let answers {
            object["answers"] = answers
        } else if let secret {
            object["secret"] = secret
        } else {
            object["cancel"] = true
        }
        var request = try makeRequest(
            path: "/api/human-input", method: "POST",
            body: try JSONSerialization.data(withJSONObject: object))
        request.timeoutInterval = 15
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.cachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        let (data, response) = try await answerSession.data(for: request)
        if let status = (response as? HTTPURLResponse)?.statusCode, status >= 400 {
            let reply = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
            throw MarbleHumanInputError(reason: reply?["error"] as? String ?? "status \(status)")
        }
    }

    /// Run a command in a chat and return its outcome as plain text.
    func runCommand(name: String, conversationId: String) async throws -> String {
        let body = try JSONSerialization.data(withJSONObject: ["name": name, "conversationId": conversationId])
        var request = try makeRequest(path: "/api/commands/execute", method: "POST", body: body)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let (data, response) = try await session.data(for: request)
        let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
        let result = object["result"] as? [String: Any] ?? object
        for key in ["text", "output", "message", "summary"] {
            if let text = result[key] as? String, !text.isEmpty { return text }
        }
        if let status = (response as? HTTPURLResponse)?.statusCode, status >= 400 {
            return (object["error"] as? String).map { "Couldn't run /\(name): \($0.replacingOccurrences(of: "_", with: " "))." }
                ?? "Couldn't run /\(name)."
        }
        return "/\(name) finished."
    }

    func authStatus() async throws -> MarbleAuthStatus {
        try await fetch(try makeRequest(path: "/api/auth/status", method: "GET", body: nil))
    }

    func deleteConversation(id: String) async throws {
        try await post("/api/conversations/\(encoded(id))/delete", acceptsNotFound: false)
    }

    func archiveConversation(id: String, archived: Bool) async throws {
        try await post("/api/conversations/\(encoded(id))/\(archived ? "archive" : "unarchive")")
    }

    func restoreDeletedChat(id: String) async throws {
        try await post("/api/conversations/\(encoded(id))/restore")
    }

    func cancel(taskId: String) async throws {
        try await post("/api/tasks/\(encoded(taskId))/cancel")
    }

    /// Repeat the last failed, cancelled, or interrupted turn.
    func retry(taskId: String) async throws {
        struct Body: Encodable { var taskId: String }
        try await post("/api/turns/retry", body: Body(taskId: taskId))
    }

    /// Newest transcript matches across all history.
    func search(query: String, limit: Int = 30) async throws -> [MarbleSearchHit] {
        struct Reply: Decodable { var hits: [MarbleSearchHit] }
        let reply: Reply = try await fetch(
            try makeRequest(route: .search(query, limit: limit))
        )
        return reply.hits
    }

    func messageSearch(query: String, threadId: String?, limit: Int = 30) async throws -> [MarbleSearchResult] {
        struct Reply: Decodable { var hits: [MarbleSearchResult] }
        do {
            let reply: Reply = try await fetch(
                try makeRequest(route: .messageSearch(query, threadId: threadId, limit: limit))
            )
            return reply.hits
        } catch MarbleClientError.notFound where threadId == nil {
            return try await search(query: query, limit: limit).map(MarbleSearchResult.init(legacy:))
        }
    }

    func threads(conversationId: String) async throws -> [MarbleThread] {
        struct Reply: Decodable {
            let threads: [MarbleThread]

            init(from decoder: Decoder) throws {
                if var list = try? decoder.unkeyedContainer() {
                    var threads: [MarbleThread] = []
                    while !list.isAtEnd { threads.append(try list.decode(MarbleThread.self)) }
                    self.threads = threads
                } else {
                    self.threads = try decoder.container(keyedBy: MarbleThreadKey.self).required("threads")
                }
            }
        }
        let reply: Reply = try await fetch(try makeRequest(route: .threads(conversationId: conversationId)))
        return reply.threads
    }

    func thread(id: String, before: String? = nil) async throws -> MarbleThreadPage {
        let route = MarbleRoute(path: "/api/threads/\(encoded(id))")
            .history(before: before, limit: MarbleHistoryWindow.pageSize)
        var page: MarbleThreadPage = try await fetch(try makeRequest(route: route))
        page.entries = page.entries.scopedToConversation(page.thread.conversationId, threadId: id)
        return page
    }

    func createThread(conversationId: String, parentEntryId: String? = nil, title: String? = nil,
                      group: MarbleGroupThread? = nil) async throws -> MarbleThread {
        struct Body: Encodable {
            var conversation_id: String
            var parent_entry_id: String?
            var title: String?
            var group: MarbleGroupThread?
        }
        struct Reply: Decodable {
            let thread: MarbleThread
            init(from decoder: Decoder) throws {
                let values = try decoder.container(keyedBy: MarbleThreadKey.self)
                thread = try values.optional("thread") ?? MarbleThread(from: decoder)
            }
        }
        let reply: Reply = try await postJSON(
            "/api/threads",
            body: Body(conversation_id: conversationId, parent_entry_id: parentEntryId, title: title, group: group)
        )
        return reply.thread
    }

    func updateEveryoneThread(_ id: String, action: String) async throws {
        struct Reply: Decodable { let ok: Bool }
        let _: Reply = try await postJSON("/api/threads/\(encoded(id))/\(action)", body: nil)
    }

    func updateGroupMembers(_ id: String, members: [String]) async throws {
        struct Reply: Decodable { let ok: Bool }
        let _: Reply = try await postJSON("/api/threads/\(encoded(id))/members", body: members)
    }

    func respondToGroupSuggestion(_ id: String, agentId: String, add: Bool) async throws {
        struct Body: Encodable { let agentId: String; let add: Bool }
        struct Reply: Decodable { let ok: Bool }
        let _: Reply = try await postJSON("/api/threads/\(encoded(id))/suggestion", body: Body(agentId: agentId, add: add))
    }

    /// `GET /api/export` — the whole document, or one conversation's slice.
    func export(conversationId: String? = nil) async throws -> Data {
        try await fetchData(
            try makeRequest(route: .export(conversationId: conversationId))
        )
    }

    /// Choose the host-wide fallback model; empty means the engine default.
    func setModel(_ model: String) async throws {
        struct Body: Encodable { var model: String }
        try await post("/api/model", body: Body(model: model))
    }

    /// Choose one marble's model through the parity route. Empty means the
    /// marble inherits the host-wide fallback.
    func setMarbleModel(marbleId: String, model: String) async throws -> MarbleModelUpdate {
        struct Body: Encodable { var model: String }
        return try await postJSON(
            "/api/prism/marbles/\(encoded(marbleId))/model",
            body: Body(model: model)
        )
    }

    /// Routines quiet-hours window, in host minutes past midnight.
    func setRoutineQuiet(_ quiet: MarbleQuietHours) async throws {
        try await post("/api/routines/quiet", body: quiet)
    }

    /// Approves or denies one approval. Returns whether the host recorded the
    /// requested grant — at the grant cap it approves the single action only,
    /// and the phone must not confirm a session grant that does not exist.
    func decide(
        requestId: String,
        allow: Bool,
        grantMode: MarbleApprovalGrantMode = .once,
        credentials: [String: String]? = nil
    ) async throws -> Bool {
        let encoded = self.encoded(requestId)
        guard allow else {
            try await post("/api/approvals/\(encoded)/deny")
            return false
        }
        let body = MarbleApprovalDecisionBody(grantMode: grantMode, credentials: credentials)
        let encodedBody = body.isEmpty ? nil : try JSONEncoder().encode(body)
        let request = try makeRequest(path: "/api/approvals/\(encoded)/allow", method: "POST", body: encodedBody)
        let data = try await fetchData(request)
        guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return false }
        return object["grant"] is [String: Any]
    }

    // MARK: - Control layer

    func setProfile(_ profile: String) async throws {
        struct Body: Encodable { var profile: String }
        try await post("/api/control/profile", body: Body(profile: profile))
    }

    func setPaused(_ paused: Bool) async throws -> MarbleControl {
        try await changeControl(at: paused ? "/api/control/pause" : "/api/control/resume")
    }

    func stopEverything() async throws -> MarbleControl {
        try await changeControl(at: "/api/control/stop")
    }

    private func changeControl(at path: String) async throws -> MarbleControl {
        struct Response: Decodable { let control: MarbleControl }
        let response: Response = try await fetch(try makeRequest(path: path, method: "POST"))
        return response.control
    }

    func revokeGrant(_ grantId: String) async throws {
        let encoded = self.encoded(grantId)
        try await post("/api/control/grants/\(encoded)/revoke")
    }

    func login(token: String) async throws {
        struct Body: Encodable { var token: String }
        try await post("/api/login", body: Body(token: token))
    }

    // MARK: - Presence, memory, routines

    func presence() async throws -> MarblePresence {
        try await fetch(try makeRequest(route: .presence))
    }

    func memory() async throws -> MarbleMemory {
        try await fetch(try makeRequest(route: .memory))
    }

    private struct MemorySearchReply: Decodable {
        var hits: [MarbleMemorySearchHit]
    }

    func searchMemory(query: String, kind: String? = nil, owner: String? = nil, limit: Int = 20) async throws -> [MarbleMemorySearchHit] {
        let reply: MemorySearchReply = try await fetch(
            try makeRequest(route: .memorySearch(query: query, kind: kind, owner: owner, limit: limit))
        )
        return reply.hits
    }

    private struct MemoryReply: Decodable { var memory: MarbleMemory }
    struct MemoryRememberResult: Decodable {
        var memory: MarbleMemory
        var remembered: MarbleMemoryFact?
    }
    enum KnowledgeAction: String {
        case delete, restore
        case shareMemory = "share-memory"
        case editSkill = "edit-skill"
        case shareSkill = "share-skill"
        case confirmPruning = "confirm-pruning"
        case resolveConsent = "resolve-consent"
    }

    struct KnowledgeInput: Encodable {
        var shared: Bool?
        var name: String?
        var whenToUse: String?
        var steps: [String]?
        var agents: [String]?
        var selected: [String]?
        var factId: String?
    }

    func updateKnowledge(id: String, _ action: KnowledgeAction, _ input: KnowledgeInput) async throws -> MarbleMemory {
        let reply: MemoryReply = try await postJSON("/api/knowledge/\(encoded(id))/\(action.rawValue)", body: input)
        return reply.memory
    }
    private struct OkReply: Decodable { var ok: Bool }

    func encoded(_ value: String) -> String {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/")
        return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
    }

    func remember(
        text: String,
        owner: String = "",
        kind: String? = nil,
        metadata: MarbleJSON? = nil
    ) async throws -> MemoryRememberResult {
        struct Body: Encodable {
            var text: String
            var owner: String
            var kind: String?
            var metadata: MarbleJSON?
        }
        let reply: MemoryRememberResult = try await postJSON(
            "/api/memory",
            body: Body(text: text, owner: owner, kind: kind, metadata: metadata)
        )
        return reply
    }

    func updateMemory(id: String, text: String, kind: String? = nil) async throws -> MarbleMemory {
        struct Body: Encodable {
            var text: String
            var kind: String?
        }
        let reply: MemoryReply = try await postJSON(
            "/api/memory/\(encoded(id))/update",
            body: Body(text: text, kind: kind)
        )
        return reply.memory
    }

    func forgetMemory(id: String) async throws -> MarbleMemory {
        let reply: MemoryReply = try await postJSON(
            "/api/memory/\(encoded(id))/forget",
            body: Optional<String>.none
        )
        return reply.memory
    }

    func acceptSuggestion(id: String) async throws -> MarbleMemory {
        let reply: MemoryReply = try await postJSON(
            "/api/memory/\(encoded(id))/accept",
            body: Optional<String>.none
        )
        return reply.memory
    }

    func dismissSuggestion(id: String) async throws -> MarbleMemory {
        let reply: MemoryReply = try await postJSON(
            "/api/memory/\(encoded(id))/dismiss",
            body: Optional<String>.none
        )
        return reply.memory
    }

    func routines() async throws -> MarbleRoutines {
        try await fetch(try makeRequest(route: .routines))
    }

    private struct RoutineReply: Decodable {
        var ok: Bool?
        var routine: MarbleRoutine
    }

    private struct RoutineBody: Encodable {
        var marbleId: String
        var conversationId: String?
        var title: String
        var prompt: String
        var schedule: MarbleRoutineSchedule
        var delivery: MarbleRoutineDelivery
        var catchUp: Bool
    }

    func addRoutine(
        marbleId: String,
        title: String,
        prompt: String,
        schedule: MarbleRoutineSchedule,
        delivery: MarbleRoutineDelivery,
        catchUp: Bool,
        conversationId: String?
    ) async throws -> MarbleRoutine {
        let reply: RoutineReply = try await postJSON(
            "/api/routines",
            body: RoutineBody(
                marbleId: marbleId,
                conversationId: conversationId,
                title: title,
                prompt: prompt,
                schedule: schedule,
                delivery: delivery,
                catchUp: catchUp
            )
        )
        return reply.routine
    }

    func updateRoutine(
        id: String,
        marbleId: String,
        title: String,
        prompt: String,
        schedule: MarbleRoutineSchedule,
        delivery: MarbleRoutineDelivery,
        catchUp: Bool,
        conversationId: String?
    ) async throws -> MarbleRoutine {
        let reply: RoutineReply = try await postJSON(
            "/api/routines/\(encoded(id))/update",
            body: RoutineBody(
                marbleId: marbleId,
                conversationId: conversationId,
                title: title,
                prompt: prompt,
                schedule: schedule,
                delivery: delivery,
                catchUp: catchUp
            )
        )
        return reply.routine
    }

    /// Tell the host which timezone legacy `daily:HH:MM` routines mean to this phone.
    func setRoutineOffset(minutes: Int) async throws {
        struct Body: Encodable { var offsetMinutes: Int }
        try await post("/api/routines/offset", body: Body(offsetMinutes: minutes))
    }

    func runRoutine(id: String) async throws {
        try await post("/api/routines/\(encoded(id))/run")
    }

    func setRoutine(id: String, enabled: Bool) async throws {
        try await post("/api/routines/\(encoded(id))/\(enabled ? "enable" : "disable")")
    }

    /// Whether a routine runs the schedules it missed while the host was down.
    func setRoutineCatchUp(id: String, enabled: Bool) async throws {
        struct Body: Encodable { let catchUp: Bool }
        try await post("/api/routines/\(encoded(id))/update", body: Body(catchUp: enabled))
    }

    func removeRoutine(id: String) async throws {
        try await post("/api/routines/\(encoded(id))/delete")
    }

    // MARK: - Connectors

    private struct ConnectorsReply: Decodable {
        var connectors: [MarbleConnector]
    }

    private struct ConnectorReply: Decodable {
        var connector: MarbleConnector

        private enum CodingKeys: String, CodingKey { case connector }

        init(from decoder: Decoder) throws {
            if let container = try? decoder.container(keyedBy: CodingKeys.self),
               let connector = try? container.decode(MarbleConnector.self, forKey: .connector) {
                self.connector = connector
            } else {
                // Grant mutations are documented as returning the connector
                // itself; creation-style replies wrap it in `connector`.
                connector = try MarbleConnector(from: decoder)
            }
        }
    }

    func connectors(marbleId: String? = nil) async throws -> [MarbleConnector] {
        let reply: ConnectorsReply = try await fetch(
            try makeRequest(route: .connectors(marbleId: marbleId))
        )
        return reply.connectors
    }

    func grantConnector(id: String, scope: String) async throws -> MarbleConnector {
        struct Body: Encodable { var scope: String }
        let reply: ConnectorReply = try await postJSON(
            "/api/connectors/\(encoded(id))/grants",
            body: Body(scope: scope)
        )
        return reply.connector
    }

    func revokeConnectorGrant(id: String, grantId: String) async throws -> MarbleConnector {
        let reply: ConnectorReply = try await postJSON(
            "/api/connectors/\(encoded(id))/grants/\(encoded(grantId))/revoke",
            body: nil
        )
        return reply.connector
    }

    private struct OAuthStartBody: Encodable {
        var redirectPreference: String
    }

    func startConnectorOAuth(id: String) async throws -> MarbleConnectorOAuth {
        try await postJSON(
            "/api/connectors/\(encoded(id))/oauth/start",
            body: OAuthStartBody(redirectPreference: "inline")
        )
    }

    private struct OAuthCompleteBody: Encodable {
        var oauthId: String
        var code: String?
        var state: String?
        var error: String?
    }

    func completeConnectorOAuth(
        id: String,
        oauthId: String,
        code: String? = nil,
        state: String? = nil,
        error: String? = nil
    ) async throws -> MarbleConnector {
        let reply: ConnectorReply = try await postJSON(
            "/api/connectors/\(encoded(id))/oauth/complete",
            body: OAuthCompleteBody(oauthId: oauthId, code: code, state: state, error: error)
        )
        return reply.connector
    }

    private struct OAuthCancelBody: Encodable {
        var oauthId: String
    }

    func cancelConnectorOAuth(id: String, oauthId: String) async throws -> MarbleConnector {
        let reply: ConnectorReply = try await postJSON(
            "/api/connectors/\(encoded(id))/oauth/cancel",
            body: OAuthCancelBody(oauthId: oauthId)
        )
        return reply.connector
    }

    func approveChannelDraft(id: String) async throws {
        try await post("/api/channels/drafts/\(encoded(id))/approve")
    }

    func discardChannelDraft(id: String) async throws {
        try await post("/api/channels/drafts/\(encoded(id))/discard")
    }

    // MARK: - Browser profiles and sign-in handoffs

    private struct BrowserProfilesReply: Decodable {
        var profiles: [MarbleBrowserProfile]
    }

    private struct BrowserProfileReply: Decodable {
        var profile: MarbleBrowserProfile

        private enum CodingKeys: String, CodingKey { case profile }

        init(from decoder: Decoder) throws {
            if let container = try? decoder.container(keyedBy: CodingKeys.self),
               let profile = try? container.decode(MarbleBrowserProfile.self, forKey: .profile) {
                self.profile = profile
            } else {
                profile = try MarbleBrowserProfile(from: decoder)
            }
        }
    }

    func browserProfiles() async throws -> [MarbleBrowserProfile] {
        let reply: BrowserProfilesReply = try await fetch(try makeRequest(route: .browserProfiles))
        return reply.profiles
    }

    func createBrowserProfile(marbleId: String, name: String) async throws -> MarbleBrowserProfile {
        struct Body: Encodable { var marbleId: String; var name: String }
        let reply: BrowserProfileReply = try await postJSON(
            "/api/browser/profiles",
            body: Body(marbleId: marbleId, name: name)
        )
        return reply.profile
    }

    func deleteBrowserProfile(id: String) async throws {
        try await post("/api/browser/profiles/\(encoded(id))/delete")
    }

    private struct SignInHandoffsReply: Decodable {
        var handoffs: [MarbleSignInHandoff]
    }

    private struct SignInHandoffReply: Decodable {
        var handoff: MarbleSignInHandoff

        private enum CodingKeys: String, CodingKey { case handoff }

        init(from decoder: Decoder) throws {
            if let container = try? decoder.container(keyedBy: CodingKeys.self),
               let handoff = try? container.decode(MarbleSignInHandoff.self, forKey: .handoff) {
                self.handoff = handoff
            } else {
                handoff = try MarbleSignInHandoff(from: decoder)
            }
        }
    }

    func signInHandoffs(status: String? = nil) async throws -> [MarbleSignInHandoff] {
        let reply: SignInHandoffsReply = try await fetch(
            try makeRequest(route: .signInHandoffs(status: status))
        )
        return reply.handoffs
    }

    func createSignInHandoff(
        marbleId: String,
        profileId: String,
        origin: String,
        conversationId: String? = nil,
        taskId: String? = nil
    ) async throws -> MarbleSignInHandoff {
        struct Body: Encodable {
            var marbleId: String
            var profileId: String
            var origin: String
            var conversationId: String?
            var taskId: String?
        }
        let reply: SignInHandoffReply = try await postJSON(
            "/api/sign-in-handoffs",
            body: Body(
                marbleId: marbleId,
                profileId: profileId,
                origin: origin,
                conversationId: conversationId,
                taskId: taskId
            )
        )
        return reply.handoff
    }

    func completeSignInHandoff(id: String) async throws -> MarbleSignInHandoff {
        let reply: SignInHandoffReply = try await postJSON(
            "/api/sign-in-handoffs/\(encoded(id))/complete",
            body: nil
        )
        return reply.handoff
    }

    func cancelSignInHandoff(id: String) async throws -> MarbleSignInHandoff {
        let reply: SignInHandoffReply = try await postJSON(
            "/api/sign-in-handoffs/\(encoded(id))/cancel",
            body: nil
        )
        return reply.handoff
    }

    // MARK: - Task board

    private struct TasksReply: Decodable {
        var tasks: [MarbleTask]
    }

    private struct TaskReply: Decodable {
        var task: MarbleTask

        private enum CodingKeys: String, CodingKey { case task }

        init(from decoder: Decoder) throws {
            if let container = try? decoder.container(keyedBy: CodingKeys.self),
               let task = try? container.decode(MarbleTask.self, forKey: .task) {
                self.task = task
            } else {
                task = try MarbleTask(from: decoder)
            }
        }
    }

    func tasks(conversationId: String? = nil, status: String? = nil) async throws -> [MarbleTask] {
        let reply: TasksReply = try await fetch(
            try makeRequest(route: .tasks(conversationId: conversationId, status: status))
        )
        return reply.tasks
    }

    func task(id: String) async throws -> MarbleTask {
        let reply: TaskReply = try await fetch(
            try makeRequest(path: "/api/tasks/\(encoded(id))")
        )
        return reply.task
    }

    func createTask(
        marbleId: String,
        conversationId: String,
        title: String,
        prompt: String,
        kind: String? = nil
    ) async throws -> MarbleTask {
        struct Body: Encodable {
            var marbleId: String
            var conversationId: String
            var title: String
            var prompt: String
            var kind: String?
        }
        let reply: TaskReply = try await postJSON(
            "/api/tasks",
            body: Body(
                marbleId: marbleId,
                conversationId: conversationId,
                title: title,
                prompt: prompt,
                kind: kind
            )
        )
        return reply.task
    }

    private struct TaskCancelReply: Decodable {
        var task: MarbleTask?

        private enum CodingKeys: String, CodingKey { case task, taskId, cancelled, cancelRequested }

        init(from decoder: Decoder) throws {
            if let container = try? decoder.container(keyedBy: CodingKeys.self),
               let task = try? container.decode(MarbleTask.self, forKey: .task) {
                self.task = task
                return
            }
            if let task = try? MarbleTask(from: decoder) {
                self.task = task
                return
            }
            guard let container = try? decoder.container(keyedBy: CodingKeys.self),
                  container.contains(.taskId),
                  container.contains(.cancelled) || container.contains(.cancelRequested)
            else {
                throw DecodingError.dataCorrupted(.init(codingPath: [], debugDescription: "Expected a task or cancellation acknowledgement"))
            }
            task = nil
        }
    }

    func cancelBoardTask(id: String) async throws -> MarbleTask? {
        let reply: TaskCancelReply = try await postJSON(
            "/api/tasks/\(encoded(id))/cancel",
            body: nil
        )
        return reply.task
    }

    func retryBoardTask(id: String) async throws -> MarbleTask {
        let reply: TaskReply = try await postJSON(
            "/api/tasks/\(encoded(id))/retry",
            body: nil
        )
        return reply.task
    }

    func steerBoardTask(id: String, message: String) async throws -> MarbleTask {
        struct Body: Encodable { var message: String }
        let reply: TaskReply = try await postJSON(
            "/api/tasks/\(encoded(id))/steer",
            body: Body(message: message)
        )
        return reply.task
    }

    private struct WorkersReply: Decodable {
        var workers: [MarbleWorker]
    }

    private struct WorkerReply: Decodable {
        var worker: MarbleWorker

        private enum CodingKeys: String, CodingKey { case worker }

        init(from decoder: Decoder) throws {
            if let container = try? decoder.container(keyedBy: CodingKeys.self),
               let worker = try? container.decode(MarbleWorker.self, forKey: .worker) {
                self.worker = worker
            } else {
                worker = try MarbleWorker(from: decoder)
            }
        }
    }

    func workers() async throws -> [MarbleWorker] {
        let reply: WorkersReply = try await fetch(try makeRequest(route: .workers))
        return reply.workers
    }

    func steerWorker(id: String, message: String) async throws -> MarbleWorker {
        struct Body: Encodable { var message: String }
        let reply: WorkerReply = try await postJSON(
            "/api/workers/\(encoded(id))/steer",
            body: Body(message: message)
        )
        return reply.worker
    }

    func stopWorker(id: String) async throws -> MarbleWorker {
        let reply: WorkerReply = try await postJSON(
            "/api/workers/\(encoded(id))/stop",
            body: nil
        )
        return reply.worker
    }

    // MARK: - Prism and tooling

    func prism() async throws -> MarblePrism {
        try await fetch(try makeRequest(route: .prism))
    }

    func settings() async throws -> MarbleHostSettings {
        try await fetch(try makeRequest(path: "/api/settings"))
    }

    func updateAutonomy(_ autonomy: MarbleAutonomy) async throws {
        struct Body: Encodable { var autonomy: MarbleAutonomy }
        try await post("/api/settings", body: Body(autonomy: autonomy))
    }

    func desktopStatus() async throws -> MarbleDesktopStatus {
        try await fetch(try makeRequest(path: "/api/desktop/status"))
    }

    func setDesktopControl(_ action: MarbleDesktopControlAction) async throws {
        struct Body: Encodable { var action: MarbleDesktopControlAction }
        try await post("/api/desktop/control", body: Body(action: action))
    }

    func desktopFrame() async throws -> MarbleDesktopFrame? {
        let data = try await fetchData(makeRequest(path: "/api/desktop/frame"))
        guard !data.isEmpty else { return nil }
        return MarbleDesktopFrame(jpeg: data, sequence: 0)
    }

    func desktopStream() async throws -> AsyncThrowingStream<MarbleDesktopFrame, any Error> {
        var request = try makeRequest(path: "/api/desktop/stream")
        request.timeoutInterval = 6
        return try await withRepin {
            let pinningDelegate = endpoint.baseURL.scheme == "https"
                ? MarblePinnedSessionDelegate() : nil
            let reader = MarbleDesktopStreamReader(
                configuration: session.configuration,
                authenticationChallengeHandler: { session, challenge, completionHandler in
                    guard let pinningDelegate else {
                        completionHandler(.performDefaultHandling, nil)
                        return
                    }
                    pinningDelegate.urlSession(
                        session,
                        didReceive: challenge,
                        completionHandler: completionHandler
                    )
                }
            )
            return try await reader.open(request)
        }
    }

    func sendDesktopInput(_ input: MarbleDesktopInput) async throws {
        let request = try makeRequest(
            path: "/api/desktop/input",
            method: "POST",
            body: input.encoded()
        )
        let data = try await fetchData(request)
        // The host reports a refused injection as a successful response with
        // sent=false — a keyboard tap into an unfocused desktop otherwise
        // vanishes without the phone ever saying why.
        if let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           object["sent"] as? Bool == false
        {
            let reason = object["reason"] as? String ?? "the desktop did not accept the input"
            throw MarbleClientError.conflict(reason)
        }
    }

    struct MarbleDraft: Codable {
        var name: String
        var role: String
        var glyph: String
        var hue: Int
        var workspace: String
        var persona: String
        var card: MarbleAgentCard? = nil
        var duplicateId: String? = nil
    }

    /// A marble edit; nil fields keep their current value on the host.
    struct MarbleUpdate: Encodable {
        var name: String?
        var role: String?
        var glyph: String?
        var hue: Int?
        var workspace: String?
        var persona: String?
        var card: MarbleAgentCard?
    }

    private struct PrismReply: Decodable { var prism: MarblePrism }

    struct DispatchReply: Decodable {
        var dispatched: [String]
        var marbles: [String]
        var swarm: Bool
        var entry_id: String?
        var client_message_id: String?
        var taskId: String?
    }

    @discardableResult
    func addMarble(_ draft: MarbleDraft) async throws -> MarblePrism {
        let reply: PrismReply = try await postJSON("/api/prism/marbles", body: draft)
        return reply.prism
    }

    /// Edit a marble — name, look, workspace, or its personality. A persona
    /// change restarts the marble's conversation on the host.
    @discardableResult
    func updateMarble(id: String, _ update: MarbleUpdate) async throws -> MarblePrism {
        let reply: PrismReply = try await postJSON(
            "/api/prism/marbles/\(encoded(id))/update",
            body: update
        )
        return reply.prism
    }

    /// The shared chat's timeline, newest entries after `after`.
    func everyone(before: String? = nil) async throws -> MarbleEveryonePage {
        var page: MarbleEveryonePage = try await fetch(try makeRequest(route: .everyone(
            after: nil, main: true, before: before, limit: MarbleHistoryWindow.pageSize
        )))
        page.entries = page.entries.scopedToConversation(everyoneConversationId)
        return page
    }

    /// Empty the shared Everyone timeline; other chats are untouched.
    func clearEveryone() async throws {
        let _: OkReply = try await postJSON("/api/everyone/clear", body: Optional<String>.none)
    }

    /// One message on the shared plane; the marbles it names answer.
    @discardableResult
    func sendEveryone(
        text: String,
        threadId: String? = nil,
        clientMessageId: UUID? = nil,
        attachmentIds: [String]? = nil
    ) async throws -> MarbleEveryoneReply {
        try await postJSON("/api/everyone", body: MarbleTurnBody(
            text: text,
            conversationId: nil,
            threadId: threadId,
            clientMessageId: clientMessageId,
            attachmentIds: attachmentIds?.isEmpty == true ? nil : attachmentIds
        ))
    }

    func clearToolTips(id: String) async throws {
        let _: OkReply = try await postJSON(
            "/api/prism/marbles/\(encoded(id))/tips/clear",
            body: Optional<String>.none
        )
    }

    func removeMarble(id: String) async throws {
        let _: OkReply = try await postJSON(
            "/api/prism/marbles/\(encoded(id))/remove",
            body: Optional<String>.none
        )
    }

    /// Hand one prompt to several marbles at once. Empty `marbles` means all.
    func dispatchSwarm(
        text: String,
        marbles: [String],
        clientMessageId: UUID? = nil,
        attachmentIds: [String]? = nil
    ) async throws -> DispatchReply {
        struct Body: Encodable {
            var text: String
            var marbles: [String]?
            var client_message_id: UUID?
            var attachmentIds: [String]?
        }
        return try await postJSON(
            "/api/prism/dispatch",
            body: Body(
                text: text,
                marbles: marbles.isEmpty ? nil : marbles,
                client_message_id: clientMessageId,
                attachmentIds: attachmentIds?.isEmpty == true ? nil : attachmentIds
            )
        )
    }

    func tools() async throws -> MarbleToolInventory {
        try await fetch(try makeRequest(route: .tools))
    }

    /// The workspace crate map, read when the sheet that shows it opens.
    func crates() async throws -> MarbleCrateMap {
        try await fetch(try makeRequest(route: .crates))
    }

    func voice() async throws -> MarbleVoice {
        try await fetch(try makeRequest(route: .voice))
    }

    func setVoice(enabled: Bool) async throws -> MarbleVoice {
        struct Body: Encodable { var enabled: Bool }
        return try await postJSON("/api/voice", body: Body(enabled: enabled))
    }

    func speak(text: String) async throws -> String {
        struct Body: Encodable { var text: String }
        struct Reply: Decodable { var spoken: String }
        let reply: Reply = try await postJSON("/api/voice/speak", body: Body(text: text))
        return reply.spoken
    }

    /// POST one JSON body and decode the reply.
    func postJSON<T: Decodable>(_ path: String, body: Encodable?) async throws -> T {
        let data = try body.map { try JSONEncoder().encode($0) }
        return try await fetch(try makeRequest(path: path, method: "POST", body: data))
    }

    // MARK: - Events

    /// Long-lived server-sent events starting after `since`. The caller owns
    /// reconnection; the stream ends when the host closes it.
    ///
    /// Raw bytes — never `bytes.lines`: `AsyncLineSequence` silently drops the
    /// empty lines that complete SSE frames, so keepalive-only streams and
    /// every event would be invisible.
    enum StreamUpdate {
        case opened
        case activity
        case baseline(UInt64)
        case event(MarbleEvent)

        init?(frame: MarbleSSEFrame, decoder: JSONDecoder) {
            if frame.event == "hello" {
                guard let cursor = frame.replayCursor else { return nil }
                self = .baseline(cursor)
            } else {
                guard let event = try? decoder.decode(MarbleEvent.self, from: Data(frame.data.utf8)) else { return nil }
                self = .event(event)
            }
        }
    }

    func events(since: UInt64) -> AsyncThrowingStream<StreamUpdate, Error> {
        AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let request = try makeRequest(
                        route: .events(since: since),
                        acceptsEventStream: true
                    )
                    let (bytes, response) = try await session.bytes(for: request)
                    try marbleValidateStatus(response)
                    continuation.yield(.opened)
                    var splitter = MarbleSSELineSplitter()
                    var parser = MarbleSSEParser()
                    for try await byte in bytes {
                        for line in splitter.feed(byte) {
                            if line.hasPrefix(":") { continuation.yield(.activity) }
                            guard let frame = parser.feed(line),
                                  let update = StreamUpdate(frame: frame, decoder: decoder)
                            else { continue }
                            continuation.yield(update)
                        }
                    }
                    if let last = splitter.finish() {
                        _ = parser.feed(last)
                    }
                    if let frame = parser.finish(),
                       let update = StreamUpdate(frame: frame, decoder: decoder) {
                        continuation.yield(update)
                    }
                    continuation.finish()
                } catch {
                    if Task.isCancelled {
                        continuation.finish()
                    } else {
                        continuation.finish(throwing: error)
                    }
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}

extension MarbleClient: MarbleDiagnosticsUploading {}

/// Product preferences: host address in defaults, token in the keychain.
enum MarblePreferences {
    private static let baseURLKey = "marble.baseURL"
    private static let tokenAccount = "marble.token"
    private static let keychainService = "com.wanazhar.glassmarble"

    /// Nothing is saved until onboarding succeeds; there is no default host.
    static var baseURLString: String? {
        get { UserDefaults.standard.string(forKey: baseURLKey) }
        set { UserDefaults.standard.set(newValue, forKey: baseURLKey) }
    }

    static var baseURL: URL? {
        baseURLString.flatMap { URL(string: $0) }
    }

    static var hasHost: Bool { baseURL != nil }

    static func signOut() {
        if let baseURL {
            MarblePinStore.clear(
                for: MarblePinStore.authority(
                    for: MarbleEndpoint(baseURL: baseURL, token: nil)
                )
            )
        }
        baseURLString = nil
        token = nil
    }

    static var token: String? {
        get { readKeychain(account: tokenAccount) }
        set {
            if let newValue, !newValue.isEmpty {
                writeKeychain(newValue, account: tokenAccount)
            } else {
                deleteKeychain(account: tokenAccount)
            }
        }
    }

    /// Saved host addresses from older builds may carry `?token=`. Parse them
    /// through the same migration path as a fresh paste so the credential moves
    /// into the keychain before any request is made.
    static var endpoint: MarbleEndpoint? {
        guard let raw = baseURLString,
              case .success(var endpoint) = MarbleEndpoint.parse(raw)
        else { return nil }
        let storedToken = token
        if let storedToken, !storedToken.isEmpty {
            endpoint.token = storedToken
        }
        if endpoint.baseURL.absoluteString != raw || endpoint.token != storedToken {
            save(endpoint)
        }
        return endpoint
    }

    static func save(_ endpoint: MarbleEndpoint) {
        baseURLString = endpoint.baseURL.absoluteString
        token = endpoint.token
    }

    static func readKeychain(account: String) -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: keychainService,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        guard
            SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
            let data = item as? Data
        else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func writeKeychain(_ value: String, account: String) {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: keychainService,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
        var attributes = query
        attributes[kSecValueData as String] = Data(value.utf8)
        attributes[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlock
        SecItemAdd(attributes as CFDictionary, nil)
    }

    static func deleteKeychain(account: String) {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: keychainService,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
    }
}
