import Foundation

struct MarbleAcceptedReply: Decodable {
    var ok: Bool?
}

struct MarblePageReply: Decodable { var page: MarblePage }
struct MarblePagesReply: Decodable { var pages: [MarblePage] }
struct MarblePageCreatedReply: Decodable {
    var ok: Bool?
    var page: MarblePage
}
struct MarbleChannelReply: Decodable { var channel: MarbleChannel }
struct MarbleChannelsReply: Decodable { var channels: [MarbleChannel] }
struct MarbleChannelCreatedReply: Decodable {
    var ok: Bool?
    var channel: MarbleChannel
}
struct MarbleChannelDraftReply: Decodable { var draft: MarbleChannelDraft }
struct MarbleChannelDraftsReply: Decodable { var drafts: [MarbleChannelDraft] }
struct MarbleChannelTestReply: Decodable {
    var ok: Bool?
    var inbound: Bool?
    var outbound: Bool?
    var error: String?
}
struct MarbleUsageReply: Decodable { var usage: MarbleUsageReport }
struct MarbleCredentialsReply: Decodable { var credentials: [MarbleCredentialMetadata] }
struct MarbleCliSessionReply: Decodable { var session: MarbleCliSession }
struct MarbleCliSessionsReply: Decodable { var sessions: [MarbleCliSession] }
struct MarbleCliStartedReply: Decodable {
    var ok: Bool?
    var session: MarbleCliSession
}
struct MarbleCliQuotaReply: Decodable {
    var cli: [MarbleCliQuotaEntry]
}
struct MarbleTerminalsReply: Decodable { var terminals: [MarbleTerminalSession] }
struct MarbleActivityLiveReply: Decodable { var live: MarbleActivityLive }
struct MarbleConnectorTestReply: Decodable {
    var ok: Bool?
    var auth: MarbleJSON?
    var tools: [MarbleJSON]?
    var error: String?
}
struct MarbleTeamBoardReply: Decodable { var board: MarbleTeamBoard }
struct MarbleCouncilsReply: Decodable { var councils: [MarbleCouncil] }
struct MarbleCouncilReply: Decodable { var council: MarbleCouncil }
struct MarbleCouncilCreatedReply: Decodable {
    var ok: Bool?
    var council: MarbleCouncil
}
struct MarbleLearnedRulesReply: Decodable { var rules: [MarbleLearnedRule] }
struct MarbleLearnedRuleReply: Decodable { var rule: MarbleLearnedRule }
struct MarbleTaskOutcomesReply: Decodable { var outcomes: [MarbleTaskOutcome] }
struct MarbleLearningDigestReply: Decodable { var digest: MarbleLearningDigest }

extension MarbleClient {
    private func emptyRequest(
        _ path: String,
        method: String,
        body: Encodable? = nil
    ) async throws {
        let data = try body.map { try JSONEncoder().encode($0) }
        _ = try await fetchData(try makeRequest(path: path, method: method, body: data))
    }

    /// Contract mutations return bare objects, while older host builds sometimes
    /// wrap the same object in a named key. Decode both without weakening the
    /// camelCase object schema itself.
    private func decodeContractObject<T: Decodable>(_ type: T.Type, from data: Data, wrappedKey: String) throws -> T {
        var payload = data
        if let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let wrapped = object[wrappedKey],
           JSONSerialization.isValidJSONObject(wrapped),
           let wrappedData = try? JSONSerialization.data(withJSONObject: wrapped) {
            payload = wrappedData
        }
        return try decoder.decode(T.self, from: payload)
    }

    private func fetchContractObject<T: Decodable>(
        _ path: String,
        wrappedKey: String,
        query: [URLQueryItem] = []
    ) async throws -> T {
        let data = try await fetchData(try makeRequest(path: path, query: query))
        return try decodeContractObject(T.self, from: data, wrappedKey: wrappedKey)
    }

    private func postContractObject<T: Decodable>(
        _ path: String,
        wrappedKey: String,
        body: Encodable? = nil
    ) async throws -> T {
        let data = try body.map { try JSONEncoder().encode($0) }
        let responseData = try await fetchData(try makeRequest(path: path, method: "POST", body: data))
        return try decodeContractObject(T.self, from: responseData, wrappedKey: wrappedKey)
    }

    // MARK: - Credentials metadata

    func credentials() async throws -> [MarbleCredentialMetadata] {
        let reply: MarbleCredentialsReply = try await fetch(try makeRequest(path: "/api/credentials"))
        return reply.credentials
    }

    func createCredential(
        label: String,
        kind: String,
        secret: String,
        ownerMarbleId: String? = nil,
        connectorId: String? = nil,
        origins: [String]? = nil
    ) async throws -> MarbleCredentialMetadata {
        struct Body: Encodable {
            var label: String
            var kind: String
            var ownerMarbleId: String?
            var connectorId: String?
            var origins: [String]?
            var secret: String
        }
        return try await postContractObject(
            "/api/credentials",
            wrappedKey: "credential",
            body: Body(label: label, kind: kind, ownerMarbleId: ownerMarbleId, connectorId: connectorId, origins: origins, secret: secret)
        )
    }

    func updateCredential(
        id: String,
        label: String? = nil,
        secret: String? = nil,
        expiresAt: UInt64? = nil,
        origins: [String]? = nil
    ) async throws -> MarbleCredentialMetadata {
        struct Body: Encodable {
            var label: String?
            var secret: String?
            var expiresAt: UInt64?
            var origins: [String]?
        }
        return try await postContractObject(
            "/api/credentials/\(encoded(id))/update",
            wrappedKey: "credential",
            body: Body(label: label, secret: secret, expiresAt: expiresAt, origins: origins)
        )
    }

    func deleteCredential(id: String) async throws {
        try await emptyRequest("/api/credentials/\(encoded(id))/delete", method: "POST")
    }

    func rotateCredential(id: String) async throws -> MarbleCredentialMetadata {
        return try await postContractObject("/api/credentials/\(encoded(id))/rotate", wrappedKey: "credential", body: nil)
    }

    // MARK: - Connector management

    func createConnector(
        marbleId: String,
        kind: String,
        name: String,
        transport: MarbleJSON? = nil,
        url: String? = nil,
        scopes: [String] = [],
        credentialRef: String? = nil
    ) async throws -> MarbleConnector {
        struct Body: Encodable {
            var marbleId: String
            var kind: String
            var name: String
            var transport: MarbleJSON?
            var url: String?
            var scopes: [String]
            var credentialRef: String?
        }
        struct Reply: Decodable {
            var ok: Bool?
            var connector: MarbleConnector
        }
        let reply: Reply = try await postJSON(
            "/api/connectors",
            body: Body(
                marbleId: marbleId,
                kind: kind,
                name: name,
                transport: transport,
                url: url,
                scopes: scopes,
                credentialRef: credentialRef
            )
        )
        return reply.connector
    }

    func updateConnector(id: String, patch: MarbleJSON) async throws -> MarbleConnector {
        let data = try JSONEncoder().encode(patch)
        let responseData = try await fetchData(try makeRequest(
            path: "/api/connectors/\(encoded(id))/update",
            method: "POST",
            body: data
        ))
        return try decodeContractObject(MarbleConnector.self, from: responseData, wrappedKey: "connector")
    }

    func deleteConnector(id: String) async throws {
        try await emptyRequest("/api/connectors/\(encoded(id))/delete", method: "POST")
    }

    func testConnector(id: String) async throws -> MarbleConnectorTestReply {
        try await postJSON("/api/connectors/\(encoded(id))/test", body: nil)
    }

    // MARK: - Pages

    func pages(marbleId: String? = nil, conversationId: String? = nil) async throws -> [MarblePage] {
        var query: [URLQueryItem] = []
        if let marbleId, !marbleId.isEmpty { query.append(URLQueryItem(name: "marbleId", value: marbleId)) }
        if let conversationId, !conversationId.isEmpty { query.append(URLQueryItem(name: "conversationId", value: conversationId)) }
        let reply: MarblePagesReply = try await fetch(try makeRequest(path: "/api/pages", query: query))
        return reply.pages
    }

    func page(id: String) async throws -> MarblePage {
        let reply: MarblePageReply = try await fetch(try makeRequest(path: "/api/pages/\(encoded(id))"))
        return reply.page
    }

    func createPage(
        title: String,
        kind: String,
        blocks: [MarblePageBlock],
        visibility: String = "private"
    ) async throws -> MarblePage {
        struct Body: Encodable {
            var title: String
            var kind: String
            var blocks: [MarblePageBlock]
            var visibility: String
        }
        let reply: MarblePageCreatedReply = try await postJSON(
            "/api/pages",
            body: Body(title: title, kind: kind, blocks: blocks, visibility: visibility)
        )
        return reply.page
    }

    func updatePage(id: String, revision: UInt64? = nil, title: String? = nil, blocks: [MarblePageBlock]? = nil, visibility: String? = nil) async throws -> MarblePage {
        struct Body: Encodable {
            var revision: UInt64?
            var title: String?
            var blocks: [MarblePageBlock]?
            var visibility: String?
        }
        let data = try JSONEncoder().encode(Body(revision: revision, title: title, blocks: blocks, visibility: visibility))
        let responseData = try await fetchData(try makeRequest(
            path: "/api/pages/\(encoded(id))/update",
            method: "POST",
            body: data
        ))
        return try decodeContractObject(MarblePage.self, from: responseData, wrappedKey: "page")
    }

    func deletePage(id: String) async throws {
        try await emptyRequest("/api/pages/\(encoded(id))/delete", method: "POST")
    }

    func sharePage(id: String, revision: UInt64? = nil) async throws -> MarblePage {
        try await updatePage(id: id, revision: revision, visibility: "shared")
    }

    func unsharePage(id: String, revision: UInt64? = nil) async throws -> MarblePage {
        try await updatePage(id: id, revision: revision, visibility: "private")
    }

    // MARK: - Channels and drafts

    func channels(marbleId: String? = nil) async throws -> [MarbleChannel] {
        var query: [URLQueryItem] = []
        if let marbleId, !marbleId.isEmpty { query.append(URLQueryItem(name: "marbleId", value: marbleId)) }
        let reply: MarbleChannelsReply = try await fetch(try makeRequest(path: "/api/channels", query: query))
        return reply.channels
    }

    func createChannel(
        marbleId: String,
        kind: String,
        name: String,
        connectorId: String? = nil,
        inbound: MarbleChannelInbound? = nil,
        outbound: MarbleChannelOutbound? = nil
    ) async throws -> MarbleChannel {
        struct Body: Encodable {
            var marbleId: String
            var kind: String
            var name: String
            var connectorId: String?
            var inbound: MarbleChannelInbound?
            var outbound: MarbleChannelOutbound?
        }
        let reply: MarbleChannelCreatedReply = try await postJSON(
            "/api/channels",
            body: Body(
                marbleId: marbleId,
                kind: kind,
                name: name,
                connectorId: connectorId,
                inbound: inbound,
                outbound: outbound
            )
        )
        return reply.channel
    }

    func updateChannel(id: String, patch: MarbleJSON) async throws -> MarbleChannel {
        let data = try JSONEncoder().encode(patch)
        let responseData = try await fetchData(try makeRequest(
            path: "/api/channels/\(encoded(id))/update",
            method: "POST",
            body: data
        ))
        return try decodeContractObject(MarbleChannel.self, from: responseData, wrappedKey: "channel")
    }

    func deleteChannel(id: String) async throws {
        try await emptyRequest("/api/channels/\(encoded(id))/delete", method: "POST")
    }

    func testChannel(id: String) async throws -> MarbleChannelTestReply {
        try await postJSON("/api/channels/\(encoded(id))/test", body: nil)
    }

    func channelDrafts(channelId: String? = nil, status: String? = nil) async throws -> [MarbleChannelDraft] {
        var query: [URLQueryItem] = []
        if let channelId, !channelId.isEmpty { query.append(URLQueryItem(name: "channelId", value: channelId)) }
        if let status, !status.isEmpty { query.append(URLQueryItem(name: "status", value: status)) }
        let reply: MarbleChannelDraftsReply = try await fetch(try makeRequest(path: "/api/channels/drafts", query: query))
        return reply.drafts
    }

    func createChannelDraft(channelId: String, target: String, subject: String?, body: String) async throws -> MarbleChannelDraft {
        struct Body: Encodable {
            var channelId: String
            var target: String
            var subject: String?
            var body: String
        }
        return try await postContractObject(
            "/api/channels/drafts",
            wrappedKey: "draft",
            body: Body(channelId: channelId, target: target, subject: subject, body: body)
        )
    }

    func updateChannelDraft(id: String, target: String? = nil, subject: String? = nil, body: String? = nil) async throws -> MarbleChannelDraft {
        struct Body: Encodable {
            var target: String?
            var subject: String?
            var body: String?
        }
        let data = try JSONEncoder().encode(Body(target: target, subject: subject, body: body))
        let responseData = try await fetchData(try makeRequest(
            path: "/api/channels/drafts/\(encoded(id))/edit",
            method: "POST",
            body: data
        ))
        return try decodeContractObject(MarbleChannelDraft.self, from: responseData, wrappedKey: "draft")
    }

    // MARK: - Usage

    func usage() async throws -> MarbleUsageReport {
        try await fetchContractObject("/api/usage", wrappedKey: "usage")
    }

    func usage(marbleId: String) async throws -> MarbleUsageReport {
        try await fetchContractObject("/api/usage/marbles/\(encoded(marbleId))", wrappedKey: "usage")
    }

    // MARK: - Desktop WebRTC signaling

    func sendWebRTCOffer(sdp: String) async throws -> MarbleWebRTCAnswer {
        struct Body: Encodable {
            var type: String
            var sdp: String
        }
        return try await postJSON(
            "/api/desktop/webrtc/offer",
            body: Body(type: "offer", sdp: sdp)
        )
    }

    func sendWebRTCCandidate(sessionId: String, candidate: String?) async throws {
        struct Body: Encodable {
            var sessionId: String
            var candidate: String?

            func encode(to encoder: Encoder) throws {
                var container = encoder.container(keyedBy: CodingKeys.self)
                try container.encode(sessionId, forKey: .sessionId)
                if let candidate {
                    try container.encode(candidate, forKey: .candidate)
                } else {
                    try container.encodeNil(forKey: .candidate)
                }
            }

            enum CodingKeys: String, CodingKey {
                case sessionId
                case candidate
            }
        }
        try await emptyRequest(
            "/api/desktop/webrtc/candidate",
            method: "POST",
            body: Body(sessionId: sessionId, candidate: candidate)
        )
    }

    func closeWebRTC(sessionId: String) async throws {
        struct Body: Encodable { var sessionId: String }
        try await emptyRequest(
            "/api/desktop/webrtc/close",
            method: "POST",
            body: Body(sessionId: sessionId)
        )
    }

    // MARK: - Coding CLI orchestration

    func cliSessions(activeOnly: Bool = false, marbleId: String? = nil) async throws -> [MarbleCliSession] {
        var query: [URLQueryItem] = []
        if activeOnly { query.append(URLQueryItem(name: "active", value: "true")) }
        if let marbleId, !marbleId.isEmpty { query.append(URLQueryItem(name: "marbleId", value: marbleId)) }
        let reply: MarbleCliSessionsReply = try await fetch(try makeRequest(path: "/api/cli/sessions", query: query))
        return reply.sessions
    }

    func cliSession(id: String) async throws -> MarbleCliSession {
        let reply: MarbleCliSessionReply = try await fetch(try makeRequest(path: "/api/cli/sessions/\(encoded(id))"))
        return reply.session
    }

    func startCliSession(
        marbleId: String,
        cli: String,
        prompt: String,
        workspace: String,
        model: String? = nil,
        profile: String? = nil,
        conversationId: String? = nil,
        taskId: String? = nil
    ) async throws -> MarbleCliSession {
        struct Body: Encodable {
            var marbleId: String
            var cli: String
            var prompt: String
            var workspace: String
            var model: String?
            var profile: String?
            var conversationId: String?
            var taskId: String?
        }
        let reply: MarbleCliStartedReply = try await postJSON(
            "/api/cli/sessions",
            body: Body(
                marbleId: marbleId,
                cli: cli,
                prompt: prompt,
                workspace: workspace,
                model: model,
                profile: profile,
                conversationId: conversationId,
                taskId: taskId
            )
        )
        return reply.session
    }

    func sendCliSession(id: String, text: String) async throws -> MarbleCliSession {
        struct Body: Encodable { var text: String }
        return try await postContractObject(
            "/api/cli/sessions/\(encoded(id))/send",
            wrappedKey: "session",
            body: Body(text: text)
        )
    }

    func resumeCliSession(id: String) async throws -> MarbleCliSession {
        return try await postContractObject("/api/cli/sessions/\(encoded(id))/resume", wrappedKey: "session", body: nil)
    }

    func stopCliSession(id: String) async throws -> MarbleCliSession {
        return try await postContractObject("/api/cli/sessions/\(encoded(id))/stop", wrappedKey: "session", body: nil)
    }

    func cliQuota() async throws -> [MarbleCliQuotaEntry] {
        let reply: MarbleCliQuotaReply = try await fetch(try makeRequest(path: "/api/cli/quota"))
        return reply.cli
    }

    // MARK: - Live terminals and Activity focus

    func terminals(activeOnly: Bool = false) async throws -> [MarbleTerminalSession] {
        var query: [URLQueryItem] = []
        if activeOnly { query.append(URLQueryItem(name: "active", value: "true")) }
        let reply: MarbleTerminalsReply = try await fetch(try makeRequest(path: "/api/terminals", query: query))
        return reply.terminals
    }

    func createTerminal(
        cols: Int,
        rows: Int,
        title: String = "Terminal",
        workspace: String? = nil
    ) async throws -> MarbleTerminalSession {
        struct Body: Encodable {
            var title: String
            var cols: Int
            var rows: Int
            var workspace: String?
        }
        return try await postContractObject(
            "/api/terminals",
            wrappedKey: "terminal",
            body: Body(title: title, cols: cols, rows: rows, workspace: workspace)
        )
    }

    func stopTerminal(id: String) async throws -> MarbleTerminalSession {
        try await postContractObject(
            "/api/terminals/\(encoded(id))/stop",
            wrappedKey: "terminal",
            body: nil
        )
    }

    func dismissTerminal(id: String) async throws -> MarbleTerminalSession {
        try await postContractObject(
            "/api/terminals/\(encoded(id))/dismiss",
            wrappedKey: "terminal",
            body: nil
        )
    }

    func activityLive() async throws -> MarbleActivityLive {
        let reply: MarbleActivityLiveReply = try await fetch(try makeRequest(path: "/api/activity/live"))
        return reply.live
    }

    func pinActivity(kind: String, terminalId: String? = nil) async throws -> MarbleActivityLive {
        struct Body: Encodable {
            var kind: String
            var terminalId: String?
        }
        struct Reply: Decodable {
            var ok: Bool?
            var live: MarbleActivityLive?
        }
        let reply: Reply = try await postJSON(
            "/api/activity/live/pin",
            body: Body(kind: kind, terminalId: terminalId)
        )
        if let activity = reply.live { return activity }
        return MarbleActivityLive(pinned: MarbleActivityPin(kind: kind, terminalId: terminalId))
    }

    func unpinActivity() async throws -> MarbleActivityLive {
        struct Reply: Decodable {
            var ok: Bool?
            var live: MarbleActivityLive?
        }
        let reply: Reply = try await postJSON("/api/activity/live/unpin", body: nil)
        return reply.live ?? MarbleActivityLive()
    }

    // MARK: - Team boards and councils

    func teamBoard(taskId: String) async throws -> MarbleTeamBoard {
        let reply: MarbleTeamBoardReply = try await fetch(try makeRequest(path: "/api/tasks/\(encoded(taskId))/board"))
        return reply.board
    }

    func createTeamBoardItem(taskId: String, ownerMarbleId: String, title: String) async throws -> MarbleTeamBoard {
        struct Body: Encodable {
            var ownerMarbleId: String
            var title: String
        }
        return try await postContractObject(
            "/api/tasks/\(encoded(taskId))/board/items",
            wrappedKey: "board",
            body: Body(ownerMarbleId: ownerMarbleId, title: title)
        )
    }

    func updateTeamBoardItem(
        taskId: String,
        itemId: String,
        status: String? = nil,
        handoffNote: MarbleTeamHandoffNote? = nil
    ) async throws -> MarbleTeamBoard {
        struct Body: Encodable {
            var status: String?
            var handoffNote: MarbleTeamHandoffNote?
        }
        return try await postContractObject(
            "/api/tasks/\(encoded(taskId))/board/items/\(encoded(itemId))/update",
            wrappedKey: "board",
            body: Body(status: status, handoffNote: handoffNote)
        )
    }

    func councils(threadId: String? = nil) async throws -> [MarbleCouncil] {
        var query: [URLQueryItem] = []
        if let threadId, !threadId.isEmpty { query.append(URLQueryItem(name: "threadId", value: threadId)) }
        let reply: MarbleCouncilsReply = try await fetch(try makeRequest(path: "/api/councils", query: query))
        return reply.councils
    }

    func council(id: String) async throws -> MarbleCouncil {
        let reply: MarbleCouncilReply = try await fetch(try makeRequest(path: "/api/councils/\(encoded(id))"))
        return reply.council
    }

    func conveneCouncil(question: String, members: [String]? = nil, taskId: String? = nil, budget: MarbleCouncilBudget? = nil) async throws -> MarbleCouncil {
        struct Body: Encodable {
            var question: String
            var members: [String]?
            var taskId: String?
            var budget: MarbleCouncilBudget?
        }
        let reply: MarbleCouncilCreatedReply = try await postJSON(
            "/api/councils",
            body: Body(question: question, members: members, taskId: taskId, budget: budget)
        )
        return reply.council
    }

    func cancelCouncil(id: String) async throws -> MarbleCouncil {
        return try await postContractObject("/api/councils/\(encoded(id))/cancel", wrappedKey: "council", body: nil)
    }

    func overruleCouncil(id: String, decision: String) async throws -> MarbleCouncil {
        struct Body: Encodable { var decision: String }
        return try await postContractObject(
            "/api/councils/\(encoded(id))/overrule",
            wrappedKey: "council",
            body: Body(decision: decision)
        )
    }

    // MARK: - Learning

    func learnedRules(status: String? = nil, kind: String? = nil, scope: String? = nil) async throws -> [MarbleLearnedRule] {
        var query: [URLQueryItem] = []
        if let status, !status.isEmpty { query.append(URLQueryItem(name: "status", value: status)) }
        if let kind, !kind.isEmpty { query.append(URLQueryItem(name: "kind", value: kind)) }
        if let scope, !scope.isEmpty { query.append(URLQueryItem(name: "scope", value: scope)) }
        let reply: MarbleLearnedRulesReply = try await fetch(try makeRequest(path: "/api/learning/rules", query: query))
        return reply.rules
    }

    func setLearnedRuleStatus(id: String, status: String) async throws -> MarbleLearnedRule {
        struct Body: Encodable { var status: String }
        return try await postContractObject(
            "/api/learning/rules/\(encoded(id))/status",
            wrappedKey: "rule",
            body: Body(status: status)
        )
    }

    func undoLearnedRule(id: String) async throws -> MarbleLearnedRule {
        return try await postContractObject("/api/learning/rules/\(encoded(id))/undo", wrappedKey: "rule", body: nil)
    }

    func taskOutcomes(limit: Int = 50) async throws -> [MarbleTaskOutcome] {
        let reply: MarbleTaskOutcomesReply = try await fetch(try makeRequest(
            path: "/api/learning/outcomes",
            query: [URLQueryItem(name: "limit", value: String(limit))]
        ))
        return reply.outcomes
    }

    func runLearningDream() async throws -> String? {
        struct Reply: Decodable {
            var ok: Bool?
            var taskId: String?
        }
        let reply: Reply = try await postJSON("/api/learning/dream/run", body: nil)
        return reply.taskId
    }

    func learningDigest() async throws -> MarbleLearningDigest {
        let reply: MarbleLearningDigestReply = try await fetch(try makeRequest(path: "/api/learning/digest"))
        return reply.digest
    }

    // MARK: - Authenticated terminal WebSocket

    func terminalWebSocket(terminalId: String? = nil, cliSessionId: String? = nil) throws -> URLSessionWebSocketTask {
        var query: [URLQueryItem] = []
        if let terminalId, !terminalId.isEmpty {
            query.append(URLQueryItem(name: "terminalId", value: terminalId))
        } else if let cliSessionId, !cliSessionId.isEmpty {
            query.append(URLQueryItem(name: "cliSessionId", value: cliSessionId))
        }
        guard !query.isEmpty else { throw MarbleClientError.invalidURL }
        query.append(URLQueryItem(name: "binary", value: "1"))
        var request = try makeRequest(path: "/api/terminal/ws", query: query, method: "GET")
        guard let url = request.url, var components = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
            throw MarbleClientError.invalidURL
        }
        switch components.scheme?.lowercased() {
        case "https": components.scheme = "wss"
        case "http": components.scheme = "ws"
        default: throw MarbleClientError.invalidURL
        }
        guard let socketURL = components.url else { throw MarbleClientError.invalidURL }
        request.url = socketURL
        return session.webSocketTask(with: request)
    }
}
