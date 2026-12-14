import Foundation

/// Arbitrary JSON carried by tool arguments and structured memory metadata.
enum MarbleJSON: Codable, Hashable {
    case string(String)
    case number(Double)
    case bool(Bool)
    case object([String: MarbleJSON])
    case array([MarbleJSON])
    case null

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let value = try? container.decode(Bool.self) {
            self = .bool(value)
        } else if let value = try? container.decode(Double.self) {
            self = .number(value)
        } else if let value = try? container.decode(String.self) {
            self = .string(value)
        } else if let value = try? container.decode([String: MarbleJSON].self) {
            self = .object(value)
        } else if let value = try? container.decode([MarbleJSON].self) {
            self = .array(value)
        } else {
            throw DecodingError.dataCorruptedError(
                in: container,
                debugDescription: "Unsupported JSON value in tool arguments"
            )
        }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .string(let value): try container.encode(value)
        case .number(let value): try container.encode(value)
        case .bool(let value): try container.encode(value)
        case .object(let value): try container.encode(value)
        case .array(let value): try container.encode(value)
        case .null: try container.encodeNil()
        }
    }

    var stringValue: String? {
        if case .string(let value) = self { return value }
        return nil
    }

    func value(_ key: String) -> MarbleJSON? {
        guard case .object(let object) = self else { return nil }
        return object[key]
    }

    func string(_ keys: [String]) -> String? {
        guard case .object(let object) = self else { return nil }
        for key in keys {
            guard let value = object[key] else { continue }
            if let string = value.stringValue, !string.isEmpty { return string }
            if case .object(let nested) = value {
                for identifierKey in ["id", "oauthId", "handoffId", "signInHandoffId", "connectorId", "draftId", "requestId", "ticket", "consentId"] {
                    if let identifier = nested[identifierKey]?.stringValue, !identifier.isEmpty {
                        return identifier
                    }
                }
            }
        }
        return nil
    }

    /// Compact one-line rendering used by approval cards.
    var summary: String {
        switch self {
        case .string(let value):
            return value
        case .number(let value):
            return value.rounded() == value ? String(Int(value)) : String(value)
        case .bool(let value):
            return value ? "true" : "false"
        case .null:
            return "null"
        case .array(let values):
            return "[" + values.map(\.summary).joined(separator: ", ") + "]"
        case .object(let values):
            return values.keys.sorted()
                .map { key in "\(key): \(values[key]?.summary ?? "")" }
                .joined(separator: ", ")
        }
    }
}

struct MarbleConversation: Codable, Identifiable, Equatable {
    var id: String
    var title: String
    var taskIds: [String]
    var updatedAt: UInt64
    var archived: Bool? = nil
    var marbleId: String? = nil
    var projectId: String? = nil
    var projectName: String? = nil
    var groupId: String? = nil
    var groupName: String? = nil

    var displayTitle: String { title.isEmpty ? "New chat" : title }
    var isInternalSession: Bool { id == everyoneConversationId || id.hasPrefix("everyone-session-") || id.hasPrefix("ticket-session-") }
}

/// Contract token and cost accounting attached to one unit of work.
struct MarbleUsage: Decodable, Equatable {
    var inputTokens: UInt64
    var outputTokens: UInt64
    var cachedInputTokens: UInt64
    var reasoningTokens: UInt64
    var totalTokens: UInt64
    var costMicros: UInt64

    private enum CodingKeys: String, CodingKey {
        case inputTokens, outputTokens, cachedInputTokens, reasoningTokens, totalTokens, costMicros
    }

    init(
        inputTokens: UInt64 = 0, outputTokens: UInt64 = 0, cachedInputTokens: UInt64 = 0,
        reasoningTokens: UInt64 = 0, totalTokens: UInt64 = 0, costMicros: UInt64 = 0
    ) {
        self.inputTokens = inputTokens
        self.outputTokens = outputTokens
        self.cachedInputTokens = cachedInputTokens
        self.reasoningTokens = reasoningTokens
        self.totalTokens = totalTokens
        self.costMicros = costMicros
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        inputTokens = try container.decodeIfPresent(UInt64.self, forKey: .inputTokens) ?? 0
        outputTokens = try container.decodeIfPresent(UInt64.self, forKey: .outputTokens) ?? 0
        cachedInputTokens = try container.decodeIfPresent(UInt64.self, forKey: .cachedInputTokens) ?? 0
        reasoningTokens = try container.decodeIfPresent(UInt64.self, forKey: .reasoningTokens) ?? 0
        totalTokens = try container.decodeIfPresent(UInt64.self, forKey: .totalTokens) ?? 0
        costMicros = try container.decodeIfPresent(UInt64.self, forKey: .costMicros) ?? 0
    }
}

struct MarbleTaskProgress: Decodable, Equatable {
    var completed: UInt64
    var total: UInt64
    var message: String

    private enum CodingKeys: String, CodingKey { case completed, total, message }

    init(completed: UInt64 = 0, total: UInt64 = 0, message: String = "") {
        self.completed = completed
        self.total = total
        self.message = message
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        completed = try container.decodeIfPresent(UInt64.self, forKey: .completed) ?? 0
        total = try container.decodeIfPresent(UInt64.self, forKey: .total) ?? 0
        message = try container.decodeIfPresent(String.self, forKey: .message) ?? ""
    }
}

struct MarbleTaskItem: Decodable, Identifiable, Equatable {
    var id: String
    var title: String
    var status: String
    var message: String

    private enum CodingKeys: String, CodingKey { case id, title, status, message }

    init(id: String, title: String = "", status: String = "", message: String = "") {
        self.id = id
        self.title = title
        self.status = status
        self.message = message
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        title = try container.decodeIfPresent(String.self, forKey: .title) ?? ""
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? ""
        message = try container.decodeIfPresent(String.self, forKey: .message) ?? ""
    }
}

struct MarbleTask: Decodable, Identifiable, Equatable {
    var id: String
    var conversationId: String
    var status: String
    var owner: String
    var prompt: String
    var at: UInt64
    var marbleId: String? = nil
    var parentId: String? = nil
    var ownerMarbleId: String? = nil
    var workerId: String? = nil
    var kind: String = ""
    var title: String = ""
    var createdAt: UInt64 = 0
    var updatedAt: UInt64 = 0
    var startedAt: UInt64 = 0
    var finishedAt: UInt64 = 0
    var progress: MarbleTaskProgress? = nil
    var items: [MarbleTaskItem] = []
    var usage: MarbleUsage? = nil
    var error: String = ""

    private enum CodingKeys: String, CodingKey {
        case id, conversationId, status, owner, prompt, at, marbleId, parentId, ownerMarbleId,
             workerId, kind, title, createdAt, updatedAt, startedAt, finishedAt, progress,
             items, usage, error
    }

    init(
        id: String, conversationId: String, status: String, owner: String,
        prompt: String, at: UInt64, marbleId: String? = nil,
        parentId: String? = nil, ownerMarbleId: String? = nil, workerId: String? = nil,
        kind: String = "", title: String = "", createdAt: UInt64 = 0,
        updatedAt: UInt64 = 0, startedAt: UInt64 = 0, finishedAt: UInt64 = 0,
        progress: MarbleTaskProgress? = nil, items: [MarbleTaskItem] = [],
        usage: MarbleUsage? = nil, error: String = ""
    ) {
        self.id = id
        self.conversationId = conversationId
        self.status = status
        self.owner = owner
        self.prompt = prompt
        self.at = at
        self.marbleId = marbleId
        self.parentId = parentId
        self.ownerMarbleId = ownerMarbleId
        self.workerId = workerId
        self.kind = kind
        self.title = title
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.startedAt = startedAt
        self.finishedAt = finishedAt
        self.progress = progress
        self.items = items
        self.usage = usage
        self.error = error
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        conversationId = try container.decodeIfPresent(String.self, forKey: .conversationId) ?? ""
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? "queued"
        title = try container.decodeIfPresent(String.self, forKey: .title) ?? ""
        prompt = try container.decodeIfPresent(String.self, forKey: .prompt) ?? title
        ownerMarbleId = try container.decodeIfPresent(String.self, forKey: .ownerMarbleId)
        marbleId = try container.decodeIfPresent(String.self, forKey: .marbleId)
        owner = try container.decodeIfPresent(String.self, forKey: .owner)
            ?? ownerMarbleId ?? marbleId ?? ""
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        at = try container.decodeIfPresent(UInt64.self, forKey: .at) ?? createdAt
        parentId = try container.decodeIfPresent(String.self, forKey: .parentId)
        workerId = try container.decodeIfPresent(String.self, forKey: .workerId)
        kind = try container.decodeIfPresent(String.self, forKey: .kind) ?? ""
        updatedAt = try container.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        startedAt = try container.decodeIfPresent(UInt64.self, forKey: .startedAt) ?? 0
        finishedAt = try container.decodeIfPresent(UInt64.self, forKey: .finishedAt) ?? 0
        progress = try container.decodeIfPresent(MarbleTaskProgress.self, forKey: .progress)
        items = try container.decodeIfPresent([MarbleTaskItem].self, forKey: .items) ?? []
        usage = try container.decodeIfPresent(MarbleUsage.self, forKey: .usage)
        error = try container.decodeIfPresent(String.self, forKey: .error) ?? ""
    }

    var isRunning: Bool { status == "running" }
    var isFinished: Bool { ["succeeded", "failed", "cancelled", "completed", "interrupted", "stopped"].contains(status) }
    var isActive: Bool { ["queued", "running", "waiting", "blocked"].contains(status) }
    var ownerId: String {
        let explicit = ownerMarbleId ?? marbleId ?? ""
        if !explicit.isEmpty { return explicit }
        return ["agent", "prism", "human"].contains(owner) ? "marble" : owner
    }
    var displayTitle: String {
        if !title.isEmpty { return title }
        if !prompt.isEmpty { return prompt }
        if !kind.isEmpty { return kind.replacingOccurrences(of: "_", with: " ").capitalized }
        return "Task"
    }
    var sortDate: UInt64 { max(updatedAt, max(createdAt, at)) }
}

struct MarbleWorker: Decodable, Identifiable, Equatable {
    var id: String
    var marbleId: String
    var kind: String
    var status: String
    var taskIds: [String]
    var createdAt: UInt64
    var updatedAt: UInt64
    var lastError: String

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, kind, status, taskIds, createdAt, updatedAt, lastError
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        marbleId = try container.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        kind = try container.decodeIfPresent(String.self, forKey: .kind) ?? ""
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? "idle"
        taskIds = try container.decodeIfPresent([String].self, forKey: .taskIds) ?? []
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try container.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        lastError = try container.decodeIfPresent(String.self, forKey: .lastError) ?? ""
    }

    var isActive: Bool { status == "running" || status == "waiting" }
}

extension Array where Element == MarbleTask {
    /// Paused with nothing running in this chat, so its queued messages are only waiting.
    func heldByPause(_ paused: Bool, in conversationId: String?) -> Bool {
        paused && !contains { $0.isRunning && $0.conversationId == conversationId }
    }
}

struct MarbleApproval: Decodable, Identifiable, Equatable {
    var requestId: String
    var callId: String
    var tool: String
    var arguments: MarbleJSON
    /// Set when another chat also has work in this call's path.
    var conflict: String?
    /// The user-facing chat whose turn waits on this decision.
    var conversationId: String? = nil
    var taskId: String? = nil
    var threadId: String? = nil
    var agentId: String? = nil
    var agentName: String? = nil
    var engineConversationId: String? = nil
    var category: MarbleNeedsYouCategory? = nil
    var detail: String? = nil
    var notificationDetail: String? = nil
    var reason: String? = nil
    var signIn: MarbleApprovalSignIn? = nil
    var rememberable = true

    var id: String { requestId }

    private enum CodingKeys: String, CodingKey {
        case requestId, callId, tool, arguments, conflict, conversationId, taskId, threadId, agentId, agentName,
             engineConversationId, category, detail, notificationDetail, reason, signIn, rememberable
    }

    init(
        requestId: String,
        callId: String,
        tool: String,
        arguments: MarbleJSON,
        conflict: String? = nil,
        conversationId: String? = nil,
        category: MarbleNeedsYouCategory? = nil,
        detail: String? = nil,
        notificationDetail: String? = nil,
        reason: String? = nil,
        signIn: MarbleApprovalSignIn? = nil,
        taskId: String? = nil,
        threadId: String? = nil,
        agentId: String? = nil,
        agentName: String? = nil,
        engineConversationId: String? = nil,
        rememberable: Bool = true
    ) {
        self.requestId = requestId
        self.callId = callId
        self.tool = tool
        self.arguments = arguments
        self.conflict = conflict
        self.conversationId = conversationId
        self.category = category
        self.detail = detail
        self.notificationDetail = notificationDetail
        self.reason = reason
        self.signIn = signIn
        self.taskId = taskId
        self.threadId = threadId
        self.agentId = agentId
        self.agentName = agentName
        self.engineConversationId = engineConversationId
        self.rememberable = rememberable
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try container.decode(String.self, forKey: .requestId)
        callId = try container.decode(String.self, forKey: .callId)
        tool = try container.decode(String.self, forKey: .tool)
        arguments = try container.decode(MarbleJSON.self, forKey: .arguments)
        conflict = try container.decodeIfPresent(String.self, forKey: .conflict)
        conversationId = try container.decodeIfPresent(String.self, forKey: .conversationId)
        taskId = try container.decodeIfPresent(String.self, forKey: .taskId)
        threadId = try container.decodeIfPresent(String.self, forKey: .threadId)
        agentId = try container.decodeIfPresent(String.self, forKey: .agentId)
        agentName = try container.decodeIfPresent(String.self, forKey: .agentName)
        engineConversationId = try container.decodeIfPresent(String.self, forKey: .engineConversationId)
        category = try container.decodeIfPresent(MarbleNeedsYouCategory.self, forKey: .category)
        detail = try container.decodeIfPresent(String.self, forKey: .detail)
        notificationDetail = try container.decodeIfPresent(String.self, forKey: .notificationDetail)
        reason = try container.decodeIfPresent(String.self, forKey: .reason)
        signIn = try? container.decode(MarbleApprovalSignIn.self, forKey: .signIn)
        rememberable = try container.decodeIfPresent(Bool.self, forKey: .rememberable) ?? true
    }
}

struct MarbleApprovalSignIn: Decodable, Equatable {
    enum Mode: String, Decodable, Equatable {
        case credentials
        case approve
    }

    struct Field: Decodable, Equatable {
        var id: String
        var label: String
        var secret: Bool

        private enum CodingKeys: String, CodingKey { case id, label, secret }

        init(id: String, label: String, secret: Bool = false) {
            self.id = id
            self.label = label
            self.secret = secret
        }

        init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            id = (try? container.decode(String.self, forKey: .id)) ?? ""
            label = (try? container.decode(String.self, forKey: .label)) ?? id
            secret = (try? container.decode(Bool.self, forKey: .secret)) ?? false
        }
    }

    var kind: String
    var origin: String?
    var mode: Mode
    var fields: [Field]

    private enum CodingKeys: String, CodingKey { case kind, origin, mode, fields }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        kind = (try? container.decode(String.self, forKey: .kind)) ?? ""
        origin = try? container.decode(String.self, forKey: .origin)
        fields = (try? container.decode([Field].self, forKey: .fields)) ?? []
        mode = (try? container.decode(Mode.self, forKey: .mode))
            ?? (fields.isEmpty ? .approve : .credentials)
    }
}

enum MarbleApprovalGrantMode: String, Codable, Equatable {
    case once
    case session
    case always
}

struct MarbleApprovalDecisionBody: Encodable, Equatable {
    var grantMode: MarbleApprovalGrantMode
    var credentials: [String: String]?
    var sessionDurationMs: UInt64 = 2 * 60 * 60 * 1000

    init(grantMode: MarbleApprovalGrantMode = .once, credentials: [String: String]? = nil) {
        self.grantMode = grantMode
        self.credentials = credentials?.isEmpty == false ? credentials : nil
    }

    private enum CodingKeys: String, CodingKey { case remember, credentials, expiresInMs }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch grantMode {
        case .once:
            break
        case .session:
            try container.encode("session", forKey: .remember)
            try container.encode(sessionDurationMs, forKey: .expiresInMs)
        case .always:
            try container.encode(true, forKey: .remember)
        }
        try container.encodeIfPresent(credentials, forKey: .credentials)
    }

    var isEmpty: Bool { grantMode == .once && credentials == nil }
}

struct MarbleToolDetails: Codable, Equatable {
    var command: String
    var output: String
    var elapsedMs: UInt64?
    var pebbleTasks: [String]? = nil
    var exitCode: Int? = nil
    var status: String? = nil
    var callId: String? = nil
}

/// Usage for one chat, from `/api/conversations/{id}/stats`.
struct MarbleConversationStats: Decodable, Equatable {
    var model: String?
    var turns: Int?
    var messages: Int?
    var toolCalls: Int?
    var attachments: Int?
    var inputTokens: Int?
    var outputTokens: Int?
    var cacheReadTokens: Int?
}

/// Models Core reports for the configured provider, plus each marble's
/// selection from the parity contract.
struct MarbleModelList: Decodable, Equatable {
    struct Model: Decodable, Equatable, Identifiable {
        var id: String
        var active: Bool?
        var imageInput: Bool?
    }

    struct MarbleAssignment: Decodable, Equatable, Identifiable {
        var id: String
        var model: String
        var effectiveModel: String
        var inherits: Bool

        private enum CodingKeys: String, CodingKey { case id, model, effectiveModel, inherits }

        init(id: String, model: String, effectiveModel: String, inherits: Bool) {
            self.id = id
            self.model = model
            self.effectiveModel = effectiveModel
            self.inherits = inherits
        }

        init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            id = try container.decode(String.self, forKey: .id)
            model = try container.decodeIfPresent(String.self, forKey: .model) ?? ""
            effectiveModel = try container.decodeIfPresent(String.self, forKey: .effectiveModel) ?? model
            inherits = try container.decodeIfPresent(Bool.self, forKey: .inherits) ?? model.isEmpty
        }
    }

    var activeModel: String?
    var models: [Model] = []
    var core: Bool? = nil
    var marbles: [MarbleAssignment] = []
    /// Older hosts omit `marbles`; there the agent card remains the only
    /// local indication of a marble's selection. An explicit empty array is
    /// authoritative and means every marble inherits.
    var includesMarbleAssignments = false

    private enum CodingKeys: String, CodingKey { case activeModel, models, core, marbles }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        activeModel = try container.decodeIfPresent(String.self, forKey: .activeModel)
        models = try container.decodeIfPresent([Model].self, forKey: .models) ?? []
        core = try container.decodeIfPresent(Bool.self, forKey: .core)
        includesMarbleAssignments = container.contains(.marbles)
        marbles = try container.decodeIfPresent([MarbleAssignment].self, forKey: .marbles) ?? []
    }
}

/// The host's answer to a per-marble model selection.
struct MarbleModelUpdate: Decodable, Equatable {
    var ok: Bool
    var marbleId: String
    var model: String
    var effectiveModel: String
    var restartRequired: Bool

    private enum CodingKeys: String, CodingKey { case ok, marbleId, model, effectiveModel, restartRequired }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        ok = try container.decodeIfPresent(Bool.self, forKey: .ok) ?? false
        marbleId = try container.decode(String.self, forKey: .marbleId)
        model = try container.decodeIfPresent(String.self, forKey: .model) ?? ""
        effectiveModel = try container.decodeIfPresent(String.self, forKey: .effectiveModel) ?? model
        restartRequired = try container.decodeIfPresent(Bool.self, forKey: .restartRequired) ?? false
    }
}

/// Connector transport metadata. Values in `env` are secret references, never
/// secret material; the client keeps them out of the interface regardless.
struct MarbleConnectorTransport: Decodable, Equatable {
    var type: String
    var command: String?
    var args: [String]
    var env: [String: String]

    private enum CodingKeys: String, CodingKey { case type, command, args, env }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        type = try container.decodeIfPresent(String.self, forKey: .type) ?? "stdio"
        command = try container.decodeIfPresent(String.self, forKey: .command)
        args = try container.decodeIfPresent([String].self, forKey: .args) ?? []
        env = try container.decodeIfPresent([String: String].self, forKey: .env) ?? [:]
    }
}

struct MarbleConnectorAuth: Decodable, Equatable {
    var status: String
    var account: String
    var message: String

    private enum CodingKeys: String, CodingKey { case status, account, message }

    static let empty = MarbleConnectorAuth(status: "not_required", account: "", message: "")

    init(status: String, account: String, message: String) {
        self.status = status
        self.account = account
        self.message = message
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? "not_required"
        account = try container.decodeIfPresent(String.self, forKey: .account) ?? ""
        message = try container.decodeIfPresent(String.self, forKey: .message) ?? ""
    }

    var label: String {
        switch status {
        case "not_required": return "No sign-in needed"
        case "required": return "Sign-in needed"
        case "pending": return "Sign-in in progress"
        case "connected": return account.isEmpty ? "Connected" : "Connected as \(account)"
        case "expired": return "Sign-in expired"
        case "error": return message.isEmpty ? "Connection problem" : message
        default: return status.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }
}

struct MarbleConnectorGrant: Decodable, Equatable, Identifiable {
    var id: String
    var scope: String
    var createdAt: UInt64
    var uses: UInt64

    private enum CodingKeys: String, CodingKey { case id, scope, createdAt, uses }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        scope = try container.decode(String.self, forKey: .scope)
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        uses = try container.decodeIfPresent(UInt64.self, forKey: .uses) ?? 0
    }

    var scopeLabel: String {
        switch scope {
        case "write": return "Write"
        case "send": return "Send"
        case "delete": return "Delete"
        default: return scope.capitalized
        }
    }
}

struct MarbleConnectorTool: Decodable, Equatable, Identifiable {
    var name: String
    var description: String
    var inputSchema: MarbleJSON?

    var id: String { name }

    private enum CodingKeys: String, CodingKey { case name, description, inputSchema }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        name = try container.decode(String.self, forKey: .name)
        description = try container.decodeIfPresent(String.self, forKey: .description) ?? ""
        inputSchema = try container.decodeIfPresent(MarbleJSON.self, forKey: .inputSchema)
    }
}

/// One host-managed connector as served by `/api/connectors`.
struct MarbleConnector: Decodable, Equatable, Identifiable {
    var id: String
    var marbleId: String
    var kind: String
    var name: String
    var enabled: Bool
    var transport: MarbleConnectorTransport?
    var url: String?
    var scopes: [String]
    var credentialRef: String?
    var auth: MarbleConnectorAuth
    var grants: [MarbleConnectorGrant]
    var tools: [MarbleConnectorTool]
    var createdAt: UInt64
    var updatedAt: UInt64
    var lastError: String

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, kind, name, enabled, transport, url, scopes, credentialRef
        case auth, grants, tools, createdAt, updatedAt, lastError
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        marbleId = try container.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        kind = try container.decodeIfPresent(String.self, forKey: .kind) ?? "mcp"
        name = try container.decodeIfPresent(String.self, forKey: .name) ?? kind
        enabled = try container.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        transport = try container.decodeIfPresent(MarbleConnectorTransport.self, forKey: .transport)
        url = try container.decodeIfPresent(String.self, forKey: .url)
        scopes = try container.decodeIfPresent([String].self, forKey: .scopes) ?? []
        credentialRef = try container.decodeIfPresent(String.self, forKey: .credentialRef)
        auth = try container.decodeIfPresent(MarbleConnectorAuth.self, forKey: .auth)
            ?? MarbleConnectorAuth.empty
        grants = try container.decodeIfPresent([MarbleConnectorGrant].self, forKey: .grants) ?? []
        tools = try container.decodeIfPresent([MarbleConnectorTool].self, forKey: .tools) ?? []
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try container.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        lastError = try container.decodeIfPresent(String.self, forKey: .lastError) ?? ""
    }

    var kindLabel: String {
        switch kind {
        case "mcp": return "MCP"
        case "github": return "GitHub"
        case "googleDrive": return "Google Drive"
        case "gmail": return "Gmail"
        case "googleCalendar": return "Google Calendar"
        case "slack": return "Slack"
        case "email": return "Email"
        default: return kind.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }

    func hasGrant(_ scope: String) -> Bool {
        grants.contains { $0.scope == scope }
    }
}

/// One active connector OAuth flow started by the host. The authorization URL
/// is display-only; sign-in happens in the governed browser frame on the host.
struct MarbleConnectorOAuth: Decodable, Equatable, Identifiable {
    struct Display: Decodable, Equatable {
        var mode: String
        var desktopSessionId: String?
        var framePath: String

        private enum CodingKeys: String, CodingKey { case mode, desktopSessionId, framePath }

        init(mode: String = "browserFrame", desktopSessionId: String? = nil, framePath: String = "/api/desktop/stream") {
            self.mode = mode
            self.desktopSessionId = desktopSessionId
            self.framePath = framePath
        }

        init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            mode = try container.decodeIfPresent(String.self, forKey: .mode) ?? "browserFrame"
            desktopSessionId = try container.decodeIfPresent(String.self, forKey: .desktopSessionId)
            framePath = try container.decodeIfPresent(String.self, forKey: .framePath) ?? "/api/desktop/stream"
        }
    }

    var ok: Bool
    var oauthId: String
    var connectorId: String
    var authorizationUrl: String
    var display: Display?
    var expiresAt: UInt64

    var id: String { oauthId }

    private enum CodingKeys: String, CodingKey {
        case ok, oauthId, connectorId, authorizationUrl, display, expiresAt
    }

    init(
        oauthId: String, connectorId: String, authorizationUrl: String = "",
        display: Display? = nil, expiresAt: UInt64 = 0, ok: Bool = true
    ) {
        self.ok = ok
        self.oauthId = oauthId
        self.connectorId = connectorId
        self.authorizationUrl = authorizationUrl
        self.display = display
        self.expiresAt = expiresAt
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        ok = try container.decodeIfPresent(Bool.self, forKey: .ok) ?? true
        oauthId = try container.decode(String.self, forKey: .oauthId)
        connectorId = try container.decodeIfPresent(String.self, forKey: .connectorId) ?? ""
        authorizationUrl = try container.decodeIfPresent(String.self, forKey: .authorizationUrl) ?? ""
        display = try container.decodeIfPresent(Display.self, forKey: .display)
        expiresAt = try container.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
    }
}

struct MarbleBrowserProfile: Decodable, Equatable, Identifiable {
    var id: String
    var marbleId: String
    var name: String
    var pathSafeName: String
    var createdAt: UInt64
    var lastUsedAt: UInt64
    var persistent: Bool

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, name, pathSafeName, createdAt, lastUsedAt, persistent
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        marbleId = try container.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        name = try container.decodeIfPresent(String.self, forKey: .name) ?? ""
        pathSafeName = try container.decodeIfPresent(String.self, forKey: .pathSafeName) ?? name
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        lastUsedAt = try container.decodeIfPresent(UInt64.self, forKey: .lastUsedAt) ?? 0
        persistent = try container.decodeIfPresent(Bool.self, forKey: .persistent) ?? true
    }
}

/// A browser-login handoff whose browser frame stays on the host. Completing
/// or cancelling it resumes the task paused on the owner.
struct MarbleSignInHandoff: Decodable, Equatable, Identifiable {
    var id: String
    var marbleId: String
    var conversationId: String
    var taskId: String
    var profileId: String
    var origin: String
    var status: String
    var desktopSessionId: String?
    var framePath: String
    var createdAt: UInt64
    var expiresAt: UInt64
    var resolvedAt: UInt64

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, conversationId, taskId, profileId, origin, status,
             desktopSessionId, framePath, createdAt, expiresAt, resolvedAt
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        marbleId = try container.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        conversationId = try container.decodeIfPresent(String.self, forKey: .conversationId) ?? ""
        taskId = try container.decodeIfPresent(String.self, forKey: .taskId) ?? ""
        profileId = try container.decodeIfPresent(String.self, forKey: .profileId) ?? ""
        origin = try container.decodeIfPresent(String.self, forKey: .origin) ?? ""
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? "pending"
        desktopSessionId = try container.decodeIfPresent(String.self, forKey: .desktopSessionId)
        framePath = try container.decodeIfPresent(String.self, forKey: .framePath) ?? "/api/desktop/stream"
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        expiresAt = try container.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
        resolvedAt = try container.decodeIfPresent(UInt64.self, forKey: .resolvedAt) ?? 0
    }

    var isOpen: Bool { status == "pending" || status == "active" }
    var isCurrentlyOpen: Bool { isOpen && !isExpired }
    var isExpired: Bool {
        guard expiresAt > 0, isOpen else { return false }
        let milliseconds = expiresAt >= 100_000_000_000 ? expiresAt : expiresAt * 1_000
        return milliseconds <= UInt64(Date().timeIntervalSince1970 * 1000)
    }
    private var normalizedOriginComponents: URLComponents? {
        var value = origin.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else { return nil }
        if !value.contains("://") { value = "https://" + value }
        guard var components = URLComponents(string: value),
              components.host?.isEmpty == false else { return nil }
        components.user = nil
        components.password = nil
        components.path = ""
        components.query = nil
        components.fragment = nil
        return components
    }

    var displayOrigin: String {
        normalizedOriginComponents?.string ?? originHost
    }

    var originHost: String {
        normalizedOriginComponents?.host ?? (origin.isEmpty ? "" : "Site")
    }
}

/// A question or secret Core asks the person mid-turn. Secret answers are
/// write-only and are never persisted in transcripts or model context.
struct MarbleHumanInputRequest: Decodable, Identifiable, Equatable {
    var ticket: String
    var conversationId: String?
    var threadId: String?
    var kind: String?
    var purpose: String
    var destination: String
    var tool: String?
    var operation: String?
    var expiresAtMs: Double?
    var maxBytes: Int?
    var agentId: String?
    var agentName: String?
    var engineConversationId: String?
    var questions: [MarbleHumanQuestion]?
    var id: String { ticket }
    var host: String { URLComponents(string: destination)?.host ?? destination }
    var isQuestion: Bool { kind == "question" }
}

/// One question a Marble asks the person through Core's `ask_user_question`.
struct MarbleHumanQuestion: Decodable, Equatable {
    struct Option: Decodable, Equatable {
        var label: String
        var description: String?
        var recommended: Bool? = nil
    }
    var question: String
    var header: String?
    var multiSelect: Bool?
    var secret: Bool?
    var masked: Bool?
    var options: [Option]?

    /// Secret answers are write-only: the host acknowledges them without
    /// returning or persisting the value in transcripts or model context.
    var isSecret: Bool {
        secret == true
            || masked == true
            || Self.credentialPromptPresent(question: question, header: header ?? "")
    }

    private static var credentialTerm: String {
        #"(?:password|passphrase|passwd|passcode|secret|token|pin|key|api[-_ ]?key|credential|otp|2fa|(?:verification|authentication|auth|one[-_ ]?time)[-_ ]?code)"#
    }

    private static func credentialPromptPresent(question: String, header: String) -> Bool {
        asksForCredential(question)
            || (asksForCredential(header)
                && !(decisionQuestionOpening(question) && credentialLabelOnly(header)))
    }

    private static func credentialLabelOnly(_ text: String) -> Bool {
        let pattern = #"(?i)^\s*(?:(?:your|the|this|that|new|current)\s+){0,2}"#
            + credentialTerm
            + #"\s*[?.!,:]*\s*$"#
        return text.range(of: pattern, options: .regularExpression) != nil
    }

    private static func decisionQuestionOpening(_ text: String) -> Bool {
        text.range(
            of: #"(?i)^\s*(?:should\s+(?:i|we|the|this|it)\b|what\s+(?:should|do)\s+(?:i|we)\b|do\s+you\s+(?:want|prefer)\b|would\s+you\s+(?:like|prefer)\b|which\b)"#,
            options: .regularExpression
        ) != nil
    }

    private static func asksForCredential(_ text: String) -> Bool {
        let term = credentialTerm
        let requests = [
            #"(?i)\b(?:enter|type|provide|paste|input|supply|share|send|give|submit|confirm)\b[^?.!\n]{0,80}\b"# + term + #"\b"#,
            #"(?i)\bwhat(?:['’]s|s|\s+is)\s+(?:(?:your|the|this|that)\s+)?(?:[\w-]+\s+){0,2}\b"# + term + #"\b"#,
            #"(?i)\b(?:i|we)\s+(?:need|require)\s+(?:(?:your|the)\s+)?\b"# + term + #"\b"#,
            #"(?i)\b(?:choose|set|create)\s+(?:(?:a|your|the|new)\s+){0,2}(?:password|passphrase|pin)\b"#,
            #"(?i)\b"# + term + #"\s+(?:is\s+)?(?:required|needed)\b"#,
            #"(?i)^\s*(?:please\s+)?\b"# + term + #"\b[\s?.!,]*(?:please[\s?.!,]*)?$"#,
        ]
        let clauseText = text.replacingOccurrences(
            of: #"(?i)\b(?:then|if so)\b"#,
            with: "\n",
            options: .regularExpression
        )
        return clauseText.split(omittingEmptySubsequences: true) { ".?!\n;".contains($0) }.contains { clause in
            let clause = String(clause)
            return !decisionQuestionOpening(clause)
                && requests.contains { clause.range(of: $0, options: .regularExpression) != nil }
        }
    }

    /// The answers to send: chosen options, then any typed answer.
    func answers(chosen: Set<String>, typed: String) -> [String] {
        let text = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        var picked = (options ?? []).map(\.label).filter(chosen.contains)
        if !text.isEmpty { picked.append(text) }
        return multiSelect == true ? Array(picked.prefix(5)) : Array(picked.suffix(1))
    }
}

struct MarbleHumanInputError: LocalizedError {
    var reason: String
    var errorDescription: String? {
        switch reason {
        case "unknown_request": "This request already ended."
        case "invalid_secret": "That secret is empty or too long."
        default: reason.replacingOccurrences(of: "_", with: " ")
        }
    }
}

struct MarbleCommand: Decodable, Identifiable, Equatable {
    var name: String
    var description: String?
    var source: String?
    var id: String { name }

    /// The offered command a composer message is, such as `/stats`. Anything
    /// else, including an unknown `/foo`, stays ordinary text for the agent.
    static func typed(_ text: String, offered: [MarbleCommand]) -> MarbleCommand? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"), !trimmed.contains(where: \.isWhitespace) else { return nil }
        let name = trimmed.dropFirst()
        return offered.first { $0.name.caseInsensitiveCompare(name) == .orderedSame }
    }
}

enum MarbleComposerDispatch: Equatable {
    case prompt
    case action(String)

    static func resolve(_ text: String, offered: [MarbleCommand]) -> Self {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("/"), !trimmed.contains(where: \.isWhitespace),
           String(trimmed.dropFirst()).caseInsensitiveCompare("compact") == .orderedSame {
            return .action("compact")
        }
        if let command = MarbleCommand.typed(text, offered: offered) {
            return .action(command.name)
        }
        return .prompt
    }
}

/// A durable human-in-the-loop step embedded in the turn that created it.
/// `payload` may carry routing identifiers, but never secret material.
struct MarbleHumanAction: Codable, Identifiable, Equatable {
    var id: String
    var kind: String
    var status: String
    var title: String
    var body: String
    var createdAt: UInt64
    var resolvedAt: UInt64
    var turnId: String?
    var taskId: String?
    var payload: MarbleJSON?

    private enum CodingKeys: String, CodingKey {
        case id, kind, status, title, body, createdAt, resolvedAt, turnId, taskId, payload
    }

    init(
        id: String, kind: String, status: String, title: String = "", body: String = "",
        createdAt: UInt64 = 0, resolvedAt: UInt64 = 0, turnId: String? = nil,
        taskId: String? = nil, payload: MarbleJSON? = nil
    ) {
        self.id = id
        self.kind = kind
        self.status = status
        self.title = title
        self.body = body
        self.createdAt = createdAt
        self.resolvedAt = resolvedAt
        self.turnId = turnId
        self.taskId = taskId
        self.payload = payload
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        kind = try container.decodeIfPresent(String.self, forKey: .kind) ?? "question"
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? "pending"
        title = try container.decodeIfPresent(String.self, forKey: .title) ?? ""
        body = try container.decodeIfPresent(String.self, forKey: .body) ?? ""
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        resolvedAt = try container.decodeIfPresent(UInt64.self, forKey: .resolvedAt) ?? 0
        turnId = try container.decodeIfPresent(String.self, forKey: .turnId)
        taskId = try container.decodeIfPresent(String.self, forKey: .taskId)
        payload = try container.decodeIfPresent(MarbleJSON.self, forKey: .payload)
    }

    var isPending: Bool { status == "pending" || status == "active" }
    var isResolved: Bool { !isPending }

    static let transcriptKinds: Set<String> = [
        "question", "approval", "secret", "memoryConsent", "signInHandoff",
        "desktopControl", "connectorOAuth", "sendConfirmation",
    ]

    var displayTitle: String {
        if !title.isEmpty { return title }
        switch kind {
        case "question": return "Question"
        case "approval": return "Approval"
        case "secret": return "Secret request"
        case "memoryConsent": return "Memory permission"
        case "signInHandoff": return "Sign in"
        case "desktopControl": return "Desktop control"
        case "connectorOAuth": return "Connector sign-in"
        case "sendConfirmation": return "Send confirmation"
        default: return kind.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }
}

extension MarbleHumanAction {
    func payloadString(_ keys: [String]) -> String? {
        payload?.string(keys)
    }

    var signInHandoffId: String? {
        payloadString(["handoffId", "handoff", "signInHandoffId", "signInHandoff", "handoff_id", "id"])
    }

    var connectorOAuthId: String? {
        payloadString(["oauthId", "oauth", "oauthFlow", "oauth_id", "id"])
    }

    var connectorId: String? {
        payloadString(["connectorId", "connector", "connector_id"])
    }

    var channelDraftId: String? {
        payloadString(["draftId", "channelDraftId", "draft", "channelDraft", "draft_id"])
    }

    var connectorOAuthFlow: MarbleConnectorOAuth? {
        guard let payload, case .object(let object) = payload else { return nil }
        var candidates = [payload]
        for key in ["oauth", "oauthFlow", "flow"] {
            if let nested = object[key] { candidates.append(nested) }
        }
        for candidate in candidates {
            guard let data = try? JSONEncoder().encode(candidate),
                  var flow = try? JSONDecoder().decode(MarbleConnectorOAuth.self, from: data),
                  !flow.oauthId.isEmpty else { continue }
            if flow.connectorId.isEmpty, let connectorId {
                flow.connectorId = connectorId
            }
            return flow
        }
        guard let oauthId = connectorOAuthId, let connectorId else { return nil }
        return MarbleConnectorOAuth(oauthId: oauthId, connectorId: connectorId)
    }
}

extension Array where Element == MarbleEntry {
    /// Transcript and thread routes establish their scope in the URL. Inline
    /// human-action objects in the parity contract omit that routing metadata,
    /// so restore only missing scope before the rows enter client state.
    func scopedToConversation(_ conversationId: String, threadId: String? = nil) -> [MarbleEntry] {
        map { entry in
            var scoped = entry
            if scoped.conversationId.isEmpty { scoped.conversationId = conversationId }
            if scoped.threadId == nil { scoped.threadId = threadId }
            return scoped
        }
    }
}

struct MarbleAuthStatus: Decodable, Equatable {
    struct Core: Decodable, Equatable {
        var credentialReady: Bool?
        var provider: String?
        var model: String?
        var source: String?
    }
    var ready: Bool?
    var core: Core?
}

struct MarbleEntry: Codable, Identifiable, Equatable {
    var serverID: String? = nil
    var clientMessageID: String? = nil
    var presentationID: String? = nil
    var failedSendID: UUID? = nil
    var threadId: String? = nil
    var thread: MarbleThreadSummary? = nil
    var failure: MarbleFailureInfo? = nil
    var cancelled: Bool? = nil
    var toolDetails: MarbleToolDetails? = nil
    var conversationId: String
    var kind: String
    var text: String
    var taskId: String
    var at: UInt64
    /// Who said it: a marble id, "marble" for the default assistant, "user",
    /// or empty on hosts from before the shared plane.
    var speaker: String
    var speakerName: String
    /// One marble asking another for help, when this row records an ask.
    var handoff: MarbleHandoff?
    var routing: MarbleEveryoneRouting? = nil
    var attachments: [MarbleAttachment] = []
    var humanAction: MarbleHumanAction? = nil

    enum CodingKeys: String, CodingKey {
        case conversationId, kind, text, taskId, at, speaker, speakerName, handoff
        case serverID = "id"
        case clientMessageID = "client_message_id"
        case threadId, thread, failure, cancelled, toolDetails, routing, attachments, humanAction
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let threadFields = try decoder.container(keyedBy: MarbleThreadKey.self)
        let id = try container.decodeIfPresent(String.self, forKey: .serverID)
        serverID = id?.isEmpty == false ? id : nil
        clientMessageID = try threadFields.optional("client_message_id", "clientMessageId")
        let membership: String? = try threadFields.optional("thread_id", "threadId")
        threadId = membership?.isEmpty == false ? membership : nil
        thread = try container.decodeIfPresent(MarbleThreadSummary.self, forKey: .thread)
        failure = try container.decodeIfPresent(MarbleFailureInfo.self, forKey: .failure)
        cancelled = try container.decodeIfPresent(Bool.self, forKey: .cancelled)
        toolDetails = try container.decodeIfPresent(MarbleToolDetails.self, forKey: .toolDetails)
        let directCreatedAt: UInt64? = try threadFields.optional("createdAt", "created_at")
        let directBody: String? = try threadFields.optional("body")
        kind = try container.decode(String.self, forKey: .kind)
        let actionShaped = ["human_action", "humanAction"].contains(kind)
            || MarbleHumanAction.transcriptKinds.contains(kind)
        if actionShaped {
            conversationId = try container.decodeIfPresent(String.self, forKey: .conversationId) ?? ""
            text = try container.decodeIfPresent(String.self, forKey: .text) ?? directBody ?? ""
            at = try container.decodeIfPresent(UInt64.self, forKey: .at) ?? directCreatedAt ?? 0
        } else {
            conversationId = try container.decode(String.self, forKey: .conversationId)
            text = try container.decode(String.self, forKey: .text)
            at = try container.decode(UInt64.self, forKey: .at)
        }
        let decodedTaskId = try container.decodeIfPresent(String.self, forKey: .taskId) ?? ""
        if actionShaped {
            let actionTurnId: String? = try threadFields.optional("turnId", "turn_id")
            if let actionTurnId, !actionTurnId.isEmpty {
                taskId = actionTurnId
            } else {
                taskId = decodedTaskId
            }
        } else {
            taskId = decodedTaskId
        }
        speaker = try container.decodeIfPresent(String.self, forKey: .speaker) ?? ""
        speakerName = try container.decodeIfPresent(String.self, forKey: .speakerName) ?? ""
        handoff = try container.decodeIfPresent(MarbleHandoff.self, forKey: .handoff)
        routing = try container.decodeIfPresent(MarbleEveryoneRouting.self, forKey: .routing)
        attachments = try container.decodeIfPresent([MarbleAttachment].self, forKey: .attachments) ?? []
        let nestedAction: MarbleHumanAction? = try threadFields.optional("human_action", "humanAction")
        if let nestedAction {
            humanAction = nestedAction
        } else {
            let flattenedStatus: String? = try threadFields.optional("status")
            let isActionEntry = ["human_action", "humanAction"].contains(kind)
                || MarbleHumanAction.transcriptKinds.contains(kind)
            if let flattenedStatus, isActionEntry {
                let explicitKind: String? = try threadFields.optional("actionKind", "action_kind")
                let candidateKind = explicitKind
                    ?? (MarbleHumanAction.transcriptKinds.contains(kind) ? kind : "question")
                if MarbleHumanAction.transcriptKinds.contains(candidateKind) {
                    let flattenedCreatedAt: UInt64? = try threadFields.optional("createdAt", "created_at")
                    let flattenedResolvedAt: UInt64? = try threadFields.optional("resolvedAt", "resolved_at")
                    let flattenedTurnId: String? = try threadFields.optional("turnId", "turn_id")
                    let flattenedTaskId: String? = try threadFields.optional("humanActionTaskId", "human_action_task_id")
                    let flattenedTitle: String? = try threadFields.optional("title")
                    let flattenedBody: String? = try threadFields.optional("body")
                    let flattenedPayload: MarbleJSON? = try threadFields.optional("payload")
                    humanAction = MarbleHumanAction(
                        id: serverID ?? "human-\(at)-\(taskId)",
                        kind: candidateKind,
                        status: flattenedStatus,
                        title: flattenedTitle ?? "",
                        body: flattenedBody ?? text,
                        createdAt: flattenedCreatedAt ?? at,
                        resolvedAt: flattenedResolvedAt ?? 0,
                        turnId: flattenedTurnId,
                        taskId: flattenedTaskId ?? (decodedTaskId.isEmpty ? nil : decodedTaskId),
                        payload: flattenedPayload
                    )
                } else {
                    humanAction = nil
                }
            } else {
                humanAction = nil
            }
        }
    }

    init(
        conversationId: String, kind: String, text: String, taskId: String,
        at: UInt64, speaker: String = "", speakerName: String = "",
        handoff: MarbleHandoff? = nil
    ) {
        self.conversationId = conversationId
        self.kind = kind
        self.text = text
        self.taskId = taskId
        self.at = at
        self.speaker = speaker
        self.speakerName = speakerName
        self.handoff = handoff
    }

    var id: String { serverID ?? presentationID ?? "\(conversationId)|\(taskId)|\(kind)|\(at)|\(text.count)|\(text.hashValue)" }
    var rowID: String { presentationID ?? clientMessageID.map { "outgoing-\($0.lowercased())" } ?? id }

    /// A streamed entry that has not reached the durable transcript yet.
    static func preview(
        kind: String,
        text: String,
        conversationId: String = "live",
        taskId: String = "",
        speakerName: String = ""
    ) -> MarbleEntry {
        MarbleEntry(
            conversationId: conversationId,
            kind: kind,
            text: text,
            taskId: taskId,
            at: 0,
            speakerName: speakerName
        )
    }
}

/// One selectable posture offered by the host's control layer.
struct MarbleProfileOption: Decodable, Identifiable, Equatable {
    var id: String
    var label: String
    var description: String
    var allowsWrites: Bool
    var prompts: Bool
}

/// A standing answer the host remembers until it is revoked.
struct MarbleGrant: Decodable, Identifiable, Equatable {
    var id: String
    var tool: String
    var pathPrefix: String
    var createdAt: UInt64
    var uses: UInt64
    var scopeKind: String = "path"
    var scopeValue: String = ""
    var expiresAt: UInt64? = nil

    var scopeLabel: String {
        let base: String
        switch scopeKind {
        case "app", "origin":
            base = scopeValue.isEmpty ? (pathPrefix.isEmpty ? "everywhere" : pathPrefix) : scopeValue
        default:
            base = scopeValue.isEmpty
                ? (pathPrefix.isEmpty ? "whole workspace" : pathPrefix)
                : scopeValue
        }
        return expiresAt == nil ? base : "\(base) · this session"
    }
}

/// One journalled control decision.
struct MarbleControlEntry: Decodable, Identifiable, Equatable {
    var at: UInt64
    var conversationId: String
    var taskId: String
    var tool: String
    var path: String
    var decision: String
    var reason: String

    var id: String { "\(at)|\(tool)|\(path)|\(decision)|\(reason)" }
}

/// A message the host is holding while admission is paused or an agent is busy.
struct MarbleQueuedTurn: Decodable, Identifiable, Equatable {
    struct ClientMessage: Decodable, Equatable {
        var id: String
        var entry_id: String
    }

    var id: String
    var marbleId: String? = nil
    var conversationId: String?
    var threadId: String? = nil
    var text: String
    var at: UInt64
    var clientMessage: ClientMessage? = nil
    var attachments: [MarbleAttachment]? = nil
}

/// Display model for a follow-up waiting to run once the active turn finishes.
struct MarbleQueuedFollowUp: Identifiable, Equatable {
    var id: String
    var text: String
    var position: Int?
}

struct MarbleFollowUpPresentation {
    var entries: [MarbleEntry]
    var queuedRowIDs: Set<String> = []
    var unmatched: [MarbleQueuedFollowUp] = []

    init(entries: [MarbleEntry], queue: [MarbleQueuedTurn], conversationId: String?) {
        self.entries = entries
        for (index, item) in queue.enumerated() {
            guard let client = item.clientMessage else {
                unmatched.append(.init(id: item.id, text: item.text, position: index + 1))
                continue
            }
            if let match = self.entries.firstIndex(where: {
                $0.kind == "user" && ($0.serverID == client.entry_id || $0.clientMessageID == client.id)
            }) {
                self.entries[match].clientMessageID = client.id
                if self.entries[match].attachments.isEmpty {
                    self.entries[match].attachments = item.attachments ?? []
                }
                queuedRowIDs.insert(self.entries[match].rowID)
            } else {
                var entry = MarbleEntry(conversationId: item.conversationId ?? conversationId ?? "",
                                        kind: "user", text: item.text, taskId: "", at: item.at)
                entry.serverID = client.entry_id
                entry.clientMessageID = client.id
                entry.attachments = item.attachments ?? []
                let insertion = self.entries.firstIndex { $0.at > item.at } ?? self.entries.endIndex
                self.entries.insert(entry, at: insertion)
                queuedRowIDs.insert(entry.rowID)
            }
        }
    }

    /// A follow-up to the default Marble waits as a `queued` task rather than a
    /// control-queue entry. Label the row the person sent; a task with no row
    /// yet is listed on its own.
    mutating func markQueued(_ tasks: [MarbleTask]) {
        for task in tasks where task.status == "queued" {
            let prompt = task.prompt.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !prompt.isEmpty else { continue }
            let row = entries.lastIndex { $0.kind == "user" && $0.taskId == task.id }
                ?? entries.lastIndex {
                    $0.kind == "user" && $0.taskId.isEmpty
                        && $0.text.trimmingCharacters(in: .whitespacesAndNewlines) == prompt
                        && !queuedRowIDs.contains($0.rowID)
                }
            if let row {
                queuedRowIDs.insert(entries[row].rowID)
            } else if !unmatched.contains(where: { $0.id == task.id }) {
                unmatched.append(.init(id: task.id, text: task.prompt, position: nil))
            }
        }
    }
}

/// One executable a crate ships, and whether the host can run it.
struct MarbleCrateBinary: Decodable, Identifiable, Equatable {
    var name: String
    var onPath: String?

    var id: String { name }
}

/// One crate in the workspace the host was started inside.
struct MarbleWorkspaceCrate: Decodable, Identifiable, Equatable {
    var name: String
    var crateName: String
    var version: String
    var description: String
    var path: String
    var binaries: [MarbleCrateBinary]
    var dependsOn: [String]
    /// `library` when the host links the crate, `binary` when it ships an
    /// executable on `PATH`. Empty means another crate owns the route.
    var reach: [String]

    var id: String { name }

    var reachLabel: String {
        reach.isEmpty ? "no direct reach" : reach.joined(separator: " · ")
    }
}

/// The workspace crate map, served with the control document.
struct MarbleCrateMap: Decodable, Equatable {
    struct Workspace: Decodable, Equatable {
        var version: String
        var members: Int
        var marble: String?
    }

    var workspace: Workspace
    var crates: [MarbleWorkspaceCrate]
    var truncated: Bool

    static let empty = MarbleCrateMap(
        workspace: Workspace(version: "", members: 0, marble: nil),
        crates: [],
        truncated: false
    )
}

/// Marble's own layer of control as served by the host.
struct MarbleControl: Decodable, Equatable {
    var profile: String
    var paused: Bool
    var grants: [MarbleGrant]
    var deniedPaths: [String]
    var ledger: [MarbleControlEntry]
    var queue: [MarbleQueuedTurn]
    var profiles: [MarbleProfileOption]
    // The crate map is fetched from `/api/crates` when the sheet that shows it
    // opens: it is a workspace scan, not a fact every state poll should carry.

    enum CodingKeys: String, CodingKey {
        case profile, paused, grants, deniedPaths, ledger, queue, profiles
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        profile = try container.decode(String.self, forKey: .profile)
        paused = try container.decode(Bool.self, forKey: .paused)
        grants = try container.decodeIfPresent([MarbleGrant].self, forKey: .grants) ?? []
        deniedPaths = try container.decodeIfPresent([String].self, forKey: .deniedPaths) ?? []
        ledger = try container.decodeIfPresent([MarbleControlEntry].self, forKey: .ledger) ?? []
        queue = try container.decodeIfPresent([MarbleQueuedTurn].self, forKey: .queue) ?? []
        profiles = try container.decodeIfPresent([MarbleProfileOption].self, forKey: .profiles) ?? []
    }

    init(
        profile: String, paused: Bool, grants: [MarbleGrant], deniedPaths: [String],
        ledger: [MarbleControlEntry], queue: [MarbleQueuedTurn], profiles: [MarbleProfileOption]
    ) {
        self.profile = profile
        self.paused = paused
        self.grants = grants
        self.deniedPaths = deniedPaths
        self.ledger = ledger
        self.queue = queue
        self.profiles = profiles
    }

    static let empty = MarbleControl(
        profile: "workspace",
        paused: false,
        grants: [],
        deniedPaths: [],
        ledger: [],
        queue: [],
        profiles: []
    )

    func label(for profile: String) -> String {
        profiles.first { $0.id == profile }?.label ?? profile
    }
}

/// One named marble in the roster.
///
/// Identity is a shape, a hue, and a name; state lives on the same object so a
/// roster can be read at a glance instead of by reading every name.
struct MarbleAgentCard: Codable, Equatable {
    enum Speaking: String, Codable, CaseIterable {
        case mentioned, relevant, always

        var label: String {
            switch self {
            case .mentioned: "Mentioned only"
            case .relevant: "Relevant"
            case .always: "Always"
            }
        }
    }

    struct Tools: Codable, Equatable {
        /// Core tools provided independently of the allowed-tool list.
        var native: [String] = []
        var allowed: [String] = []
        var nativeConfigured = false
        /// Pebbles this agent may run at once; nil uses the host default.
        var pebbles: Int?

        static let defaultPebbles = 3
        static let maxPebbles = 4

        private enum CodingKeys: String, CodingKey { case native, allowed, pebbles }

        init(native: [String] = [], allowed: [String] = [], pebbles: Int? = nil) {
            self.native = MarbleAgentTools.filteredNativeTools(native)
            self.allowed = MarbleAgentTools.filteredAllowedTools(allowed)
            self.pebbles = pebbles
            nativeConfigured = !native.isEmpty
        }

        init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            if let list = try? container.decode([String].self, forKey: .native) {
                native = MarbleAgentTools.filteredNativeTools(list)
            } else if let all = try? container.decode(Bool.self, forKey: .native) {
                // Cards saved before per-tool access stored one switch.
                native = all ? MarbleAgentTools.nativeChoices.map(\.1) : []
            } else {
                native = []
            }
            nativeConfigured = container.contains(.native)
            allowed = MarbleAgentTools.filteredAllowedTools(
                try container.decodeIfPresent([String].self, forKey: .allowed) ?? []
            )
            pebbles = try container.decodeIfPresent(Int.self, forKey: .pebbles)
        }

        func encode(to encoder: Encoder) throws {
            var container = encoder.container(keyedBy: CodingKeys.self)
            try container.encode(MarbleAgentTools.filteredNativeTools(native), forKey: .native)
            try container.encode(MarbleAgentTools.filteredAllowedTools(allowed), forKey: .allowed)
            try container.encodeIfPresent(pebbles, forKey: .pebbles)
        }

        var pebbleLimit: Int {
            native.contains("subagent") ? min(pebbles ?? Self.defaultPebbles, Self.maxPebbles) : 0
        }
    }

    var voice = ""
    var model = ""
    var whenToSpeak = Speaking.relevant
    var tools = Tools()
    var autonomy: MarbleAutonomy? = nil
    var inEveryone = false

    var autonomySettings: MarbleAutonomy { autonomy ?? MarbleAutonomy() }
}

struct MarblePrismMarble: Codable, Identifiable, Equatable {
    var id: String
    var name: String
    var role: String
    var displayRole: String { role.prefix(1).uppercased() + role.dropFirst() }
    var glyph: String
    var hue: Int
    var workspace: String
    var state: String
    var conversationId: String
    var taskId: String
    var lastAt: UInt64
    var runs: UInt64
    var lastError: String
    /// Who the marble is, in its own words — editable from its info screen.
    var persona: String
    /// The built-in assistant: fixed shape, its chats are the chats list.
    var isDefault: Bool
    var card: MarbleAgentCard?
    var reportedWorking: Bool? = nil
    var reportedActiveTaskIds: [String]? = nil

    enum CodingKeys: String, CodingKey {
        case id, name, role, glyph, hue, workspace, state, conversationId
        case taskId, lastAt, runs, lastError, persona, isDefault, card
        case reportedWorking = "isWorking"
        case reportedActiveTaskIds = "activeTaskIds"
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        name = try container.decode(String.self, forKey: .name)
        role = try container.decodeIfPresent(String.self, forKey: .role) ?? ""
        glyph = try container.decodeIfPresent(String.self, forKey: .glyph) ?? "circle"
        hue = try container.decodeIfPresent(Int.self, forKey: .hue) ?? 0
        workspace = try container.decodeIfPresent(String.self, forKey: .workspace) ?? ""
        state = try container.decodeIfPresent(String.self, forKey: .state) ?? "idle"
        conversationId = try container.decodeIfPresent(String.self, forKey: .conversationId) ?? ""
        taskId = try container.decodeIfPresent(String.self, forKey: .taskId) ?? ""
        lastAt = try container.decodeIfPresent(UInt64.self, forKey: .lastAt) ?? 0
        runs = try container.decodeIfPresent(UInt64.self, forKey: .runs) ?? 0
        lastError = try container.decodeIfPresent(String.self, forKey: .lastError) ?? ""
        persona = try container.decodeIfPresent(String.self, forKey: .persona) ?? ""
        isDefault = try container.decodeIfPresent(Bool.self, forKey: .isDefault) ?? false
        card = try container.decodeIfPresent(MarbleAgentCard.self, forKey: .card)
        reportedWorking = try container.decodeIfPresent(Bool.self, forKey: .reportedWorking)
        reportedActiveTaskIds = try container.decodeIfPresent([String].self, forKey: .reportedActiveTaskIds)
    }

    init(
        id: String, name: String, role: String, glyph: String, hue: Int,
        workspace: String, state: String, conversationId: String, taskId: String,
        lastAt: UInt64, runs: UInt64, lastError: String,
        persona: String = "", isDefault: Bool = false
    ) {
        self.id = id
        self.name = name
        self.role = role
        self.glyph = glyph
        self.hue = hue
        self.workspace = workspace
        self.state = state
        self.conversationId = conversationId
        self.taskId = taskId
        self.lastAt = lastAt
        self.runs = runs
        self.lastError = lastError
        self.persona = persona
        self.isDefault = isDefault
    }

    func isWorking(presence: MarbleAgentPresence? = nil) -> Bool {
        if let reportedWorking { return reportedWorking }
        if let reportedActiveTaskIds { return !reportedActiveTaskIds.isEmpty }
        if let presence { return presence.status == "working" || !presence.activeTaskIds.isEmpty }
        return state == "working"
    }

    func activeTaskIds(presence: MarbleAgentPresence?) -> [String] {
        if let reportedActiveTaskIds { return reportedActiveTaskIds }
        if let presence { return presence.activeTaskIds }
        return taskId.isEmpty ? [] : [taskId]
    }

    /// A person-facing state word: what the row should say under the name.
    func displayState(presence: MarbleAgentPresence?) -> String {
        if isWorking(presence: presence) { return "Working…" }
        switch state {
        case "blocked": return "Needs you"
        case "done": return "Finished"
        default: return "Idle"
        }
    }
    /// The one-line personality shown under the name: its persona, else its
    /// original role, else nothing.
    var tagline: String { persona.isEmpty ? role : persona }
    var isEveryoneMember: Bool { isDefault || (card?.inEveryone ?? true) }
}

/// The Prism roster as the host serves it.
struct MarblePrism: Codable, Equatable {
    var marbles: [MarblePrismMarble]
    var limit: Int?
    var swarms: UInt64?
    var dispatched: UInt64?
    var working: Int?
    var engine: Bool?
    /// Lessons each agent saved about using its tools, by agent id.
    var toolTips: [String: [MarbleToolTip]]? = nil

    static let empty = MarblePrism(
        marbles: [],
        limit: nil,
        swarms: nil,
        dispatched: nil,
        working: nil,
        engine: nil
    )
}

struct MarbleHostSettings: Codable, Equatable {
    var autonomy: MarbleAutonomy?
    var autonomySettings: MarbleAutonomy { autonomy ?? MarbleAutonomy() }
}

/// One lesson an agent saved about using a tool, fed into its later chats.
struct MarbleToolTip: Codable, Equatable, Hashable {
    var tool: String
    var tip: String
    var at: UInt64?
}

/// A Core-native tool the host has seen the engine use.
struct MarbleObservedTool: Decodable, Identifiable, Equatable {
    var name: String
    var runs: UInt64
    var errors: UInt64
    var lastAt: UInt64

    var id: String { name }
}

/// A `glass.*` integration Marble classifies and executes itself.
struct MarbleGovernedTool: Decodable, Identifiable, Equatable {
    var name: String
    var description: String
    var owner: String
    var effect: String

    var id: String { name }
}

/// Everything this marble can reach for, split by who owns the call.
struct MarbleToolInventory: Decodable, Equatable {
    var profile: String?
    var core: MarbleCoreTools?
    var governed: [MarbleGovernedTool]

    static let empty = MarbleToolInventory(profile: nil, core: nil, governed: [])

    var observed: [MarbleObservedTool] {
        (core?.observed ?? []).sorted { $0.lastAt > $1.lastAt }
    }
}

struct MarbleCoreTools: Decodable, Equatable {
    var nativeTools: Bool
    var observed: [MarbleObservedTool]
    var note: String?
}

struct MarbleState: Decodable, Equatable {
    var revision: Int
    var conversations: [MarbleConversation]
    var deletedChats: [MarbleDeletedChat]? = nil
    var tasks: [MarbleTask]
    var approvals: [MarbleApproval]
    var transcript: [MarbleEntry]
    var threads: [MarbleThread]? = nil
    var taskThreads: [String: String]? = nil
    var control: MarbleControl?
    var presence: MarblePresence?
    var memory: MarbleMemory?
    var routines: MarbleRoutines?
    var voice: MarbleVoice?
    var transcriptCount: Int?
    var prism: MarblePrism?
    var model: String?

    static let empty = MarbleState(
        revision: 0,
        conversations: [],
        tasks: [],
        approvals: [],
        transcript: [],
        control: nil,
        presence: nil,
        memory: nil,
        routines: nil,
        voice: nil,
        transcriptCount: 0,
        prism: nil,
        model: nil
    )

    /// Hosts from before the control layer answer without one.
    var controlState: MarbleControl { control ?? .empty }
    /// What the assistant is doing, when the host reports it.
    var presenceInfo: MarblePresence { presence ?? .empty }
    var memoryState: MarbleMemory { memory ?? .empty }
    var routineState: MarbleRoutines { routines ?? .empty }
    var voiceSettings: MarbleVoice { voice ?? .empty }
    var prismState: MarblePrism { prism ?? .empty }

    func conversation(_ id: String?) -> MarbleConversation? {
        guard let id else { return nil }
        return conversations.first { $0.id == id }
    }

    func reconcileDeletedConversations(_ local: inout Set<String>) {
        local.subtract(conversations.map(\.id))
    }

    func transcript(for id: String?) -> [MarbleEntry] {
        guard let id else { return transcript }
        return transcript.filter { $0.conversationId == id }
    }

    /// Inline human actions in the contract are scoped by turn rather than by
    /// repeating the transcript route's conversation id. Recover that missing
    /// routing metadata from the task and thread maps carried in the same state
    /// snapshot; thread-scoped engine session ids are implementation details.
    mutating func scopeInlineActionsUsingTasks() {
        let conversationsByTask = Dictionary(tasks.map { ($0.id, $0.conversationId) }, uniquingKeysWith: { first, _ in first })
        for index in transcript.indices where transcript[index].conversationId.isEmpty {
            let entry = transcript[index]
            let candidates = [
                entry.humanAction?.turnId,
                entry.humanAction?.taskId,
                entry.taskId.isEmpty ? nil : entry.taskId,
            ]
            guard let taskId = candidates.compactMap({ $0 }).first(where: { conversationsByTask[$0]?.isEmpty == false }),
                  let taskConversationId = conversationsByTask[taskId], !taskConversationId.isEmpty else { continue }
            let threadId = taskThreads?[taskId] ?? Self.scopedThreadId(in: taskConversationId)
            let parentConversationId = threadId.flatMap { id in
                threads?.first(where: { $0.id == id })?.conversationId
            }
            if let parentConversationId, !parentConversationId.isEmpty {
                transcript[index].conversationId = parentConversationId
            } else if threadId?.hasPrefix("group-thread-") == true {
                transcript[index].conversationId = marbleGroupConversationId
            } else if taskConversationId == everyoneConversationId || taskConversationId.hasPrefix("everyone-session-") {
                transcript[index].conversationId = everyoneConversationId
            } else {
                transcript[index].conversationId = taskConversationId
            }
            if transcript[index].threadId == nil { transcript[index].threadId = threadId }
        }
    }

    static func scopedThreadId(in conversationId: String) -> String? {
        for prefix in ["everyone-session-", "ticket-session-"] {
            guard conversationId.hasPrefix(prefix) else { continue }
            let rest = conversationId.dropFirst(prefix.count)
            guard let separator = rest.range(of: "__") else { continue }
            let threadId = String(rest[..<separator.lowerBound])
            if !threadId.isEmpty && threadId != "lobby" { return threadId }
        }
        return nil
    }

    var runningTask: MarbleTask? { tasks.first(where: \.isRunning) }

    /// The running turn in one conversation. Several chats run at once, so a
    /// surface showing one chat asks about that chat rather than about the host.
    func runningTask(for conversationId: String?) -> MarbleTask? {
        guard let conversationId else { return runningTask }
        return tasks.first { $0.isRunning && $0.conversationId == conversationId }
    }
}

struct MarbleDeletedChat: Decodable, Identifiable, Equatable {
    let id: String
    let title: String
    let deletedAt: UInt64
}

struct MarbleEventTimestamp: Decodable, Equatable {
    var iso8601: String?
    var milliseconds: UInt64?

    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if let string = try? value.decode(String.self) {
            iso8601 = string
        } else if let number = try? value.decode(Double.self) {
            milliseconds = UInt64(max(0, number))
        } else {
            throw DecodingError.typeMismatch(
                String.self,
                .init(codingPath: decoder.codingPath, debugDescription: "Expected an ISO-8601 string or number")
            )
        }
    }
}

struct MarbleEvent: Decodable, Equatable {
    var sequence: UInt64
    var conversationId: String
    var taskId: String
    var kind: String
    var data: MarbleEventData
    var at: MarbleEventTimestamp? = nil
    var entryUpdate: MarbleEntry? = nil
    var userEntry: MarbleEntry? {
        guard entryUpdate?.kind == "user", entryUpdate?.clientMessageID != nil else { return nil }
        return entryUpdate
    }
}

extension MarbleEvent {
    private enum CodingKeys: String, CodingKey { case sequence, conversationId, taskId, kind, data, at }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        sequence = try fields.decodeIfPresent(UInt64.self, forKey: .sequence) ?? 0
        conversationId = try fields.decodeIfPresent(String.self, forKey: .conversationId) ?? ""
        taskId = try fields.decodeIfPresent(String.self, forKey: .taskId) ?? ""
        kind = try fields.decode(String.self, forKey: .kind)
        data = try fields.decodeIfPresent(MarbleEventData.self, forKey: .data) ?? MarbleEventData()
        at = try fields.decodeIfPresent(MarbleEventTimestamp.self, forKey: .at)
        if kind == "entry", var entry = try? fields.decode(MarbleEntry.self, forKey: .data),
           entry.serverID != nil {
            if !conversationId.isEmpty { entry.conversationId = conversationId }
            if entry.threadId == nil { entry.threadId = data.threadId }
            entryUpdate = entry
        }
    }
}

struct MarbleEventData: Decodable, Equatable {
    var thread: MarbleThread? = nil
    var threadId: String? = nil
    var entryId: String? = nil
    var toolEntryId: String? = nil
    var sender: String? = nil
    var entryKind: String? = nil
    var text: String?
    var delta: String? = nil
    var output: String? = nil
    var tool: String?
    var name: String? = nil
    var title: String? = nil
    var callId: String? = nil
    var arguments: MarbleJSON? = nil
    var isError: Bool?
    var elapsedMs: UInt64? = nil
    var durationMs: UInt64? = nil
    var exitCode: Int? = nil
    var message: String?
    var status: String?
    var revision: Int?
    var taskId: String?
    var reason: String?
    var cancelled: Bool?
    var requestId: String?
    var approved: Bool?
    /// A stop request or budget ended the call; it was not denied.
    var stopped: Bool? = nil
    /// A Marble guard turned the call down, such as an ask that would loop.
    var refused: Bool? = nil
    var failure: MarbleFailureInfo? = nil
    /// On an `everyone` event, how many entries a clear removed.
    var cleared: Int? = nil
    /// Conversation ID on a successful deletion event.
    var deleted: String? = nil
    var restored: String? = nil
    var marble: String? = nil
    var origin: String? = nil
    var app: String? = nil
    var summary: String? = nil
    var taskPrompt: String? = nil
    var thumbnailAttachmentId: String? = nil
    var at: MarbleEventTimestamp? = nil
    var holder: MarbleDesktopHolder? = nil
    var queue: [MarbleDesktopQueueItem]? = nil
    var needsUser: MarbleDesktopNeedsUser? = nil

    private enum CodingKeys: String, CodingKey {
        case thread, text, delta, output, tool, name, title, callId, arguments, isError, elapsedMs, durationMs, exitCode, message, status, revision
        case taskId, reason, cancelled, requestId, approved, stopped, refused, cleared, deleted, restored, sender, failure
        case marble, origin, app, summary, holder, queue, needsUser
        case taskPrompt = "task_prompt"
        case thumbnailAttachmentId
        case at
        case threadId = "thread_id"
        case entryId = "id"
        case toolEntryId = "entry_id"
        case entryKind = "kind"
    }
}

/// One marble-to-marble ask, kept on the transcript row that tells it.
struct MarbleHandoff: Codable, Equatable {
    var from: String
    var fromName: String
    var to: String
    var toName: String
    var instruction: String
    /// `asked`, `finished`, `refused`, or `failed`.
    var status: String
    var summary: String
    /// `ask`, `handoff`, `delegate` or `followUp`; empty on older rows.
    var mode: String = ""
    /// The host's plain sentence for the route, such as "Lead handed this to Researcher."
    var note: String = ""
    var threadId: String? = nil
    var workerTaskId: String? = nil
    var batchId: String? = nil

    enum CodingKeys: String, CodingKey {
        case from, fromName, to, toName, instruction, status, summary, mode, note
        case threadId, workerTaskId, batchId
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        from = try container.decodeIfPresent(String.self, forKey: .from) ?? ""
        fromName = try container.decodeIfPresent(String.self, forKey: .fromName) ?? ""
        to = try container.decodeIfPresent(String.self, forKey: .to) ?? ""
        toName = try container.decodeIfPresent(String.self, forKey: .toName) ?? ""
        instruction = try container.decodeIfPresent(String.self, forKey: .instruction) ?? ""
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? ""
        summary = try container.decodeIfPresent(String.self, forKey: .summary) ?? ""
        mode = try container.decodeIfPresent(String.self, forKey: .mode) ?? ""
        note = try container.decodeIfPresent(String.self, forKey: .note) ?? ""
        threadId = try container.decodeIfPresent(String.self, forKey: .threadId).flatMap { $0.isEmpty ? nil : $0 }
        workerTaskId = try container.decodeIfPresent(String.self, forKey: .workerTaskId).flatMap { $0.isEmpty ? nil : $0 }
        batchId = try container.decodeIfPresent(String.self, forKey: .batchId).flatMap { $0.isEmpty ? nil : $0 }
    }

    init(
        from: String, fromName: String, to: String, toName: String,
        instruction: String, status: String, summary: String, mode: String = "", note: String = "",
        threadId: String? = nil, workerTaskId: String? = nil, batchId: String? = nil
    ) {
        self.from = from
        self.fromName = fromName
        self.to = to
        self.toName = toName
        self.instruction = instruction
        self.status = status
        self.summary = summary
        self.mode = mode
        self.note = note
        self.threadId = threadId
        self.workerTaskId = workerTaskId
        self.batchId = batchId
    }
}

/// What `POST /api/everyone` answers: who is answering and who is busy when
/// marbles were named, or the default turn's task when none were.
struct MarbleEveryoneReply: Decodable, Equatable {
    var ok: Bool
    var answering: [String]
    var busy: [String]
    /// Set when the default Marble took the message as an ordinary turn.
    var taskId: String?
    var entryId: String? = nil
    var clientMessageID: String? = nil

    enum CodingKeys: String, CodingKey {
        case ok, answering, busy, taskId, accepted
    }

    init(ok: Bool, answering: [String], busy: [String], taskId: String? = nil) {
        self.ok = ok
        self.answering = answering
        self.busy = busy
        self.taskId = taskId
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let accepted = try container.decodeIfPresent(Bool.self, forKey: .accepted)
        ok = try container.decodeIfPresent(Bool.self, forKey: .ok) ?? accepted ?? true
        answering = try container.decodeIfPresent([String].self, forKey: .answering) ?? []
        busy = try container.decodeIfPresent([String].self, forKey: .busy) ?? []
        taskId = try container.decodeIfPresent(String.self, forKey: .taskId)
        let fields = try decoder.container(keyedBy: MarbleThreadKey.self)
        entryId = try fields.optional("entry_id", "entryId")
        clientMessageID = try fields.optional("client_message_id", "clientMessageId")
    }
}

/// One transcript-search hit, newest first.
struct MarbleSearchHit: Decodable, Identifiable, Equatable {
    var conversationId: String
    var title: String
    var kind: String
    var text: String
    var at: UInt64
    var taskId: String

    var id: String { "\(conversationId)|\(taskId)|\(at)" }
}

/// One bounded page of durable history for a conversation.
struct MarbleTranscriptPage: Decodable, Equatable {
    var conversationId: String
    var entries: [MarbleEntry]
    var cursor: UInt64
    var omitted: Int?
    var revision: Int?
    var hasMore: Bool?
    var nextBefore: String?
}

struct MarbleEveryonePage: Decodable {
    var entries: [MarbleEntry]
    var hasMore: Bool?
    var nextBefore: String?
}

struct MarbleAccepted: Decodable, Equatable {
    var accepted: Bool
    var queued: Bool? = nil
    var queueId: String? = nil
    var position: Int? = nil
    var requestId: String
    var conversationId: String
    var taskId: String
    /// Set when a marble's own engine took the turn instead of the chat engine.
    var marbleName: String?
    var entry_id: String? = nil
    var client_message_id: String? = nil

    enum CodingKeys: String, CodingKey {
        case accepted, queued, queueId, id, position, requestId, conversationId, taskId, marbleName, entry_id, client_message_id
    }

    init(
        accepted: Bool,
        queued: Bool? = nil,
        queueId: String? = nil,
        position: Int? = nil,
        requestId: String = "",
        conversationId: String = "",
        taskId: String = "",
        marbleName: String? = nil,
        entry_id: String? = nil,
        client_message_id: String? = nil
    ) {
        self.accepted = accepted
        self.queued = queued
        self.queueId = queueId
        self.position = position
        self.requestId = requestId
        self.conversationId = conversationId
        self.taskId = taskId
        self.marbleName = marbleName
        self.entry_id = entry_id
        self.client_message_id = client_message_id
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        queued = try c.decodeIfPresent(Bool.self, forKey: .queued)
        accepted = try c.decodeIfPresent(Bool.self, forKey: .accepted) ?? (queued == true)
        queueId = try c.decodeIfPresent(String.self, forKey: .queueId)
            ?? (try c.decodeIfPresent(String.self, forKey: .id))
        position = try c.decodeIfPresent(Int.self, forKey: .position)
        requestId = try c.decodeIfPresent(String.self, forKey: .requestId) ?? ""
        conversationId = try c.decodeIfPresent(String.self, forKey: .conversationId) ?? ""
        taskId = try c.decodeIfPresent(String.self, forKey: .taskId) ?? ""
        marbleName = try c.decodeIfPresent(String.self, forKey: .marbleName)
        entry_id = try c.decodeIfPresent(String.self, forKey: .entry_id)
        client_message_id = try c.decodeIfPresent(String.self, forKey: .client_message_id)
    }
}

struct MarbleHealth: Decodable, Equatable {
    var ok: Bool
    var version: String?
    var revision: Int
    var sequence: UInt64
    var authRequired: Bool
    var status: String?
    var runtime: RuntimeHealth?
    var pid: Int? = nil
    var build: Build? = nil

    struct Build: Decodable, Equatable {
        var version: String
        var gitCommit: String
        var gitCommitShort: String
        var equivalentGitCommit: String? = nil
        var sourceTree: String? = nil

        private func fullCommit(_ value: String?) -> String? {
            guard let value = value?.lowercased(), [40, 64].contains(value.utf8.count),
                  value.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
            else { return nil }
            return value
        }

        var commitID: String? { fullCommit(gitCommit) }
        var sourceTreeID: String? { fullCommit(sourceTree) }

        func differs(from appCommit: String?, appSourceTree: String? = nil) -> Bool {
            if let appTree = fullCommit(appSourceTree), let hostTree = sourceTreeID {
                return appTree != hostTree
            }
            guard let app = fullCommit(appCommit), let host = commitID else { return false }
            return app != host && app != fullCommit(equivalentGitCommit)
        }
    }

    struct RuntimeHealth: Decodable, Equatable {
        var health: String
        var lastError: String?
    }
}

/// What the always-on assistant is doing right now.
struct MarblePresence: Decodable, Equatable {
    var status: String
    var summary: String
    var instance: String
    var uptimeSeconds: UInt64
    var lastTurnAt: UInt64
    var turnsStarted: UInt64
    var turnsCompleted: UInt64
    var recoveredTasks: UInt64
    var activeTaskId: String?
    var activePrompt: String?
    var approvalsWaiting: Int
    var queued: Int
    var routinesEnabled: Int
    var memories: Int
    var agents: [String: MarbleAgentPresence]? = nil

    static let empty = MarblePresence(
        status: "offline",
        summary: "",
        instance: "",
        uptimeSeconds: 0,
        lastTurnAt: 0,
        turnsStarted: 0,
        turnsCompleted: 0,
        recoveredTasks: 0,
        activeTaskId: nil,
        activePrompt: nil,
        approvalsWaiting: 0,
        queued: 0,
        routinesEnabled: 0,
        memories: 0
    )

    var uptimeLabel: String {
        if uptimeSeconds >= 86_400 {
            return "\(uptimeSeconds / 86_400)d \((uptimeSeconds % 86_400) / 3_600)h"
        }
        if uptimeSeconds >= 3_600 {
            return "\(uptimeSeconds / 3_600)h \((uptimeSeconds % 3_600) / 60)m"
        }
        if uptimeSeconds >= 60 { return "\(uptimeSeconds / 60)m" }
        return "\(max(1, uptimeSeconds))s"
    }
}

struct MarbleAgentPresence: Decodable, Equatable {
    let status: String
    let activeTaskIds: [String]
}

/// One durable statement Marble carries between conversations.
struct MarbleMemoryFact: Decodable, Identifiable, Equatable {
    var id: String
    var text: String
    var kind: String
    var createdAt: UInt64
    var updatedAt: UInt64
    var uses: UInt64
    var explicit: Bool
    /// Empty means shared with every marble; otherwise the owning marble's id.
    var owner: String
    var conversationId: String?
    var threadId: String?
    var sourceEntryId: String?
    var permittedThreads: [String]
    var shared: Bool
    var confidence: String
    var metadata: MarbleJSON?

    enum CodingKeys: String, CodingKey {
        case id, text, kind, createdAt, updatedAt, uses, explicit, owner, conversationId,
             threadId, sourceEntryId, permittedThreads, shared, confidence, metadata
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        text = try container.decode(String.self, forKey: .text)
        kind = try container.decodeIfPresent(String.self, forKey: .kind) ?? "fact"
        createdAt = try container.decode(UInt64.self, forKey: .createdAt)
        updatedAt = try container.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? createdAt
        uses = try container.decodeIfPresent(UInt64.self, forKey: .uses) ?? 0
        explicit = try container.decodeIfPresent(Bool.self, forKey: .explicit) ?? true
        owner = try container.decodeIfPresent(String.self, forKey: .owner) ?? ""
        conversationId = try container.decodeIfPresent(String.self, forKey: .conversationId)
        threadId = try container.decodeIfPresent(String.self, forKey: .threadId)
        sourceEntryId = try container.decodeIfPresent(String.self, forKey: .sourceEntryId)
        permittedThreads = try container.decodeIfPresent([String].self, forKey: .permittedThreads) ?? []
        shared = try container.decodeIfPresent(Bool.self, forKey: .shared) ?? false
        confidence = try container.decodeIfPresent(String.self, forKey: .confidence) ?? ""
        metadata = try container.decodeIfPresent(MarbleJSON.self, forKey: .metadata)
    }

    init(
        id: String, text: String, kind: String, createdAt: UInt64,
        uses: UInt64, owner: String = "", updatedAt: UInt64? = nil,
        explicit: Bool = true, permittedThreads: [String] = [], shared: Bool = false,
        confidence: String = "", metadata: MarbleJSON? = nil
    ) {
        self.id = id
        self.text = text
        self.kind = kind
        self.createdAt = createdAt
        self.updatedAt = updatedAt ?? createdAt
        self.uses = uses
        self.explicit = explicit
        self.owner = owner
        self.permittedThreads = permittedThreads
        self.shared = shared
        self.confidence = confidence
        self.metadata = metadata
    }

    var kindLabel: String {
        switch kind {
        case "behaviorRule": return "Rule"
        case "workstream": return "Workstream"
        case "person": return "Person"
        case "preference": return "Preference"
        case "role": return "Role"
        case "fact": return "Fact"
        default: return kind.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }
}

struct MarbleSkill: Decodable, Identifiable, Equatable {
    var id: String
    var owner: String
    var name: String
    var whenToUse: String
    var steps: [String]
    var createdAt: UInt64
    var conversationId: String
    var threadId: String?
    var sourceEntryId: String?
    var sharedWith: [String]
    var learnedFrom: String?
}

enum MarbleSavedItem: Decodable, Identifiable, Equatable {
    case memory(MarbleMemoryFact)
    case skill(MarbleSkill)

    private enum CodingKeys: String, CodingKey { case kind, item }
    private enum Kind: String, Decodable { case memory, skill }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(Kind.self, forKey: .kind) {
        case .memory: self = .memory(try container.decode(MarbleMemoryFact.self, forKey: .item))
        case .skill: self = .skill(try container.decode(MarbleSkill.self, forKey: .item))
        }
    }

    var id: String {
        switch self { case let .memory(fact): fact.id; case let .skill(skill): skill.id }
    }

    var owner: String {
        switch self { case let .memory(fact): fact.owner; case let .skill(skill): skill.owner }
    }

    var title: String {
        switch self { case let .memory(fact): fact.text; case let .skill(skill): skill.name }
    }
}

struct MarbleRecentlyDeleted: Decodable, Identifiable, Equatable {
    var saved: MarbleSavedItem
    var deletedAt: UInt64
    var id: String { saved.id }
}

struct MarblePruningProposal: Decodable, Identifiable, Equatable {
    var id: String
    var owner: String
    var taskId: String
    var itemIds: [String]
    var conversationId: String?
    var threadId: String?
    var agentId: String?
    var agentName: String?
}

struct MarbleMemoryConsent: Decodable, Identifiable, Equatable {
    var id: String
    var owner: String
    var threadId: String
    var taskId: String
    var conversationId: String?
    var agentId: String?
    var agentName: String?
}

/// Something Marble noticed and wants permission to keep.
struct MarbleMemorySuggestion: Decodable, Identifiable, Equatable {
    var id: String
    var text: String
    var kind: String
    var reason: String
    var conversationId: String? = nil
    var threadId: String? = nil
    var agentId: String? = nil
    var agentName: String? = nil
}

struct MarbleMemoryLimits: Decodable, Equatable {
    var facts: Int
    var factChars: Int

    private enum CodingKeys: String, CodingKey { case facts, factChars }

    init(facts: Int = 0, factChars: Int = 0) {
        self.facts = facts
        self.factChars = factChars
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        facts = try container.decodeIfPresent(Int.self, forKey: .facts) ?? 0
        factChars = try container.decodeIfPresent(Int.self, forKey: .factChars) ?? 0
    }
}

struct MarbleMemorySearchHit: Decodable, Identifiable, Equatable {
    var memory: MarbleMemoryFact
    var score: Double
    var snippet: String

    var id: String { memory.id }

    private enum CodingKeys: String, CodingKey { case memory, score, snippet }

    init(memory: MarbleMemoryFact, score: Double = 0, snippet: String? = nil) {
        self.memory = memory
        self.score = score
        self.snippet = snippet ?? memory.text
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        memory = try container.decode(MarbleMemoryFact.self, forKey: .memory)
        score = try container.decodeIfPresent(Double.self, forKey: .score) ?? 0
        snippet = try container.decodeIfPresent(String.self, forKey: .snippet) ?? memory.text
    }
}

struct MarbleMemory: Decodable, Equatable {
    var facts: [MarbleMemoryFact]
    var suggestions: [MarbleMemorySuggestion]
    var count: Int?
    var limit: Int?
    var kinds: [String]?
    var limits: MarbleMemoryLimits?
    var skills: [MarbleSkill]?
    var recentlyDeleted: [MarbleRecentlyDeleted]?
    var pruningProposals: [MarblePruningProposal]?
    var consentRequests: [MarbleMemoryConsent]?

    var savedItems: [MarbleSavedItem] {
        facts.map { .memory($0) } + (skills ?? []).map { .skill($0) }
    }

    static let empty = MarbleMemory(facts: [], suggestions: [], count: 0, limit: nil)
}

/// How a routine decides whether a finished run belongs in chat.
struct MarbleRoutineDelivery: Codable, Equatable {
    var mode: String
    var messageWhenNoResult: Bool

    static let onResult = MarbleRoutineDelivery(mode: "on_result", messageWhenNoResult: false)
    static let always = MarbleRoutineDelivery(mode: "always", messageWhenNoResult: true)

    private enum CodingKeys: String, CodingKey { case mode, messageWhenNoResult }

    init(mode: String, messageWhenNoResult: Bool) {
        self.mode = mode
        self.messageWhenNoResult = messageWhenNoResult
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        mode = try container.decodeIfPresent(String.self, forKey: .mode) ?? "always"
        messageWhenNoResult = try container.decodeIfPresent(Bool.self, forKey: .messageWhenNoResult)
            ?? (mode == "always")
    }

    var label: String {
        switch mode {
        case "on_result": return "Only when there is a result"
        case "always": return "After every run"
        default: return mode.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }
}

/// Object-shaped trigger metadata kept for the trigger wave. Wave 1 routine
/// objects omit triggers entirely and do not expose this type in their surface.
struct MarbleTrigger: Decodable, Equatable, Identifiable {
    var id: String
    var routineId: String
    var type: String
    var enabled: Bool
    var config: MarbleJSON?
    var secretRef: String?
    var createdAt: UInt64
    var lastEventAt: UInt64
    var lastStatus: String

    private enum CodingKeys: String, CodingKey {
        case id, routineId, type, enabled, config, secretRef, createdAt, lastEventAt, lastStatus
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        routineId = try container.decodeIfPresent(String.self, forKey: .routineId) ?? ""
        type = try container.decodeIfPresent(String.self, forKey: .type) ?? ""
        enabled = try container.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        config = try container.decodeIfPresent(MarbleJSON.self, forKey: .config)
        secretRef = try container.decodeIfPresent(String.self, forKey: .secretRef)
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        lastEventAt = try container.decodeIfPresent(UInt64.self, forKey: .lastEventAt) ?? 0
        lastStatus = try container.decodeIfPresent(String.self, forKey: .lastStatus) ?? ""
    }
}

/// One saved prompt on a schedule.
struct MarbleRoutine: Decodable, Identifiable, Equatable {
    var id: String
    var marbleId: String
    var title: String
    var prompt: String
    var schedule: MarbleRoutineSchedule
    var conversationId: String?
    var enabled: Bool
    var delivery: MarbleRoutineDelivery
    var createdAt: UInt64
    var updatedAt: UInt64
    var lastRunAt: UInt64
    var nextRunAt: UInt64
    var expiresAt: UInt64
    var runs: UInt64
    var lastTaskId: String
    var lastStatus: String
    var missedRuns: UInt64?
    var missedLastGap: UInt64?
    var lastMissedAt: UInt64?
    var catchUp: Bool?

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, title, prompt, schedule, conversationId, enabled, delivery
        case createdAt, updatedAt, lastRunAt, nextRunAt, expiresAt, runs, lastTaskId, lastStatus
        case missedRuns, missedLastGap, lastMissedAt, catchUp
    }

    init(
        id: String,
        marbleId: String = "marble",
        title: String,
        prompt: String,
        schedule: MarbleRoutineSchedule,
        conversationId: String?,
        enabled: Bool,
        delivery: MarbleRoutineDelivery = .always,
        createdAt: UInt64,
        updatedAt: UInt64 = 0,
        lastRunAt: UInt64,
        nextRunAt: UInt64,
        expiresAt: UInt64 = 0,
        runs: UInt64,
        lastTaskId: String,
        lastStatus: String,
        missedRuns: UInt64?,
        missedLastGap: UInt64?,
        lastMissedAt: UInt64? = nil,
        catchUp: Bool?
    ) {
        self.id = id
        self.marbleId = marbleId
        self.title = title
        self.prompt = prompt
        self.schedule = schedule
        self.conversationId = conversationId
        self.enabled = enabled
        self.delivery = delivery
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.lastRunAt = lastRunAt
        self.nextRunAt = nextRunAt
        self.expiresAt = expiresAt
        self.runs = runs
        self.lastTaskId = lastTaskId
        self.lastStatus = lastStatus
        self.missedRuns = missedRuns
        self.missedLastGap = missedLastGap
        self.lastMissedAt = lastMissedAt
        self.catchUp = catchUp
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        marbleId = try container.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        title = try container.decodeIfPresent(String.self, forKey: .title) ?? ""
        prompt = try container.decode(String.self, forKey: .prompt)
        schedule = try container.decode(MarbleRoutineSchedule.self, forKey: .schedule)
        conversationId = try container.decodeIfPresent(String.self, forKey: .conversationId)
        enabled = try container.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        delivery = try container.decodeIfPresent(MarbleRoutineDelivery.self, forKey: .delivery) ?? .always
        createdAt = try container.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try container.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        lastRunAt = try container.decodeIfPresent(UInt64.self, forKey: .lastRunAt) ?? 0
        nextRunAt = try container.decodeIfPresent(UInt64.self, forKey: .nextRunAt) ?? 0
        expiresAt = try container.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
        runs = try container.decodeIfPresent(UInt64.self, forKey: .runs) ?? 0
        lastTaskId = try container.decodeIfPresent(String.self, forKey: .lastTaskId) ?? ""
        lastStatus = try container.decodeIfPresent(String.self, forKey: .lastStatus) ?? ""
        missedRuns = try container.decodeIfPresent(UInt64.self, forKey: .missedRuns)
        missedLastGap = try container.decodeIfPresent(UInt64.self, forKey: .missedLastGap)
        lastMissedAt = try container.decodeIfPresent(UInt64.self, forKey: .lastMissedAt)
        catchUp = try container.decodeIfPresent(Bool.self, forKey: .catchUp)
    }

    var nextRunLabel: String? {
        guard nextRunAt > 0 else { return nil }
        return "next " + MarbleRoutineSchedule.dateTimeLabel(nextRunAt)
    }
}

/// A quiet-hours window, in host minutes past midnight with an offset to the
/// client's timezone.
struct MarbleQuietHours: Codable, Equatable {
    var enabled: Bool
    var startMinute: Int
    var endMinute: Int
    var offsetMinutes: Int

    static let off = MarbleQuietHours(enabled: false, startMinute: 1320, endMinute: 420, offsetMinutes: 0)

    private enum CodingKeys: String, CodingKey { case enabled, startMinute, endMinute, offsetMinutes }

    init(enabled: Bool, startMinute: Int, endMinute: Int, offsetMinutes: Int) {
        self.enabled = enabled
        self.startMinute = startMinute
        self.endMinute = endMinute
        self.offsetMinutes = offsetMinutes
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try container.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        startMinute = try container.decodeIfPresent(Int.self, forKey: .startMinute) ?? Self.off.startMinute
        endMinute = try container.decodeIfPresent(Int.self, forKey: .endMinute) ?? Self.off.endMinute
        offsetMinutes = try container.decodeIfPresent(Int.self, forKey: .offsetMinutes) ?? 0
    }

    private func clock(_ minute: Int) -> String {
        String(format: "%02d:%02d", minute / 60 % 24, minute % 60)
    }

    var label: String {
        enabled ? "\(clock(startMinute))–\(clock(endMinute))" : "off"
    }
}

struct MarbleRoutines: Decodable, Equatable {
    var routines: [MarbleRoutine]
    var count: Int?
    var limit: Int?
    var enabled: Int?
    var offsetMinutes: Int?
    var quietHours: MarbleQuietHours?

    static let empty = MarbleRoutines(routines: [], count: 0, limit: nil, enabled: 0, offsetMinutes: nil, quietHours: nil)
}

/// Local-only voice preferences.
struct MarbleVoice: Decodable, Equatable {
    var enabled: Bool
    var rate: Double
    var voice: String
    var provider: String?

    static let empty = MarbleVoice(enabled: false, rate: 0.5, voice: "", provider: "on-device")
}

public struct MarbleAttachment: Codable, Identifiable, Equatable, Sendable {
    public var id: String
    public var scopeId: String
    public var name: String
    public var mediaType: String
    public var sizeBytes: UInt64
    public var isImage: Bool
    public var workspacePath: String?
    public var createdAt: UInt64
    public var isVideo: Bool {
        mediaType.lowercased().hasPrefix("video/")
            || ["mov", "mp4", "m4v", "webm"].contains((name as NSString).pathExtension.lowercased())
    }

    public init(id: String, scopeId: String, name: String, mediaType: String,
                sizeBytes: UInt64, isImage: Bool, workspacePath: String? = nil, createdAt: UInt64 = 0) {
        self.id = id
        self.scopeId = scopeId
        self.name = name
        self.mediaType = mediaType
        self.sizeBytes = sizeBytes
        self.isImage = isImage
        self.workspacePath = workspacePath
        self.createdAt = createdAt
    }
}

public enum MarbleActivityFilter: String, CaseIterable, Identifiable, Sendable {
    case all = "all"
    case approvals = "approvals"
    case deniedCancelled = "denied_cancelled"

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .all: return "All"
        case .approvals: return "Approvals"
        case .deniedCancelled: return "Denied"
        }
    }
}

struct MarbleActivityToolCall: Decodable, Identifiable, Equatable {
    var id: String { "\(tool)-\(at)-\(path)" }
    var tool: String
    var path: String
    var decision: String
    var reason: String
    var at: UInt64
}

struct MarbleActivityRun: Decodable, Identifiable, Equatable {
    var id: String
    var conversationId: String
    var threadId: String?
    var agentId: String
    var agentName: String
    var prompt: String
    var status: String
    var startedAt: UInt64
    var toolCount: Int
    var deniedCount: Int
    var approvedCount: Int
    var tools: [MarbleActivityToolCall]

    var isDeniedOrCancelled: Bool {
        deniedCount > 0 || ["cancelled", "interrupted", "failed", "error", "denied"].contains(status.lowercased())
    }
}

struct MarbleActivityCounts: Decodable, Equatable {
    var all: Int = 0
    var approvals: Int = 0
    var deniedCancelled: Int = 0
}

struct MarbleActivitySnapshot: Decodable, Equatable {
    var pendingApprovals: [MarbleApproval]
    var runs: [MarbleActivityRun]
    var counts: MarbleActivityCounts

    var totalRuns: Int { counts.all }
    var totalPending: Int { pendingApprovals.count }

    enum CodingKeys: String, CodingKey {
        case pendingApprovals, runs, counts, totalRuns, totalPending
    }

    init(
        pendingApprovals: [MarbleApproval],
        runs: [MarbleActivityRun],
        counts: MarbleActivityCounts = .init()
    ) {
        self.pendingApprovals = pendingApprovals
        self.runs = runs
        self.counts = counts
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        pendingApprovals = try c.decodeIfPresent([MarbleApproval].self, forKey: .pendingApprovals) ?? []
        runs = try c.decodeIfPresent([MarbleActivityRun].self, forKey: .runs) ?? []
        if let decodedCounts = try c.decodeIfPresent(MarbleActivityCounts.self, forKey: .counts) {
            counts = decodedCounts
        } else {
            let legacyTotal = try c.decodeIfPresent(Int.self, forKey: .totalRuns) ?? runs.count
            counts = MarbleActivityCounts(
                all: legacyTotal,
                approvals: runs.filter { $0.approvedCount > 0 }.count,
                deniedCancelled: runs.filter(\.isDeniedOrCancelled).count
            )
        }
    }

    static let empty = MarbleActivitySnapshot(pendingApprovals: [], runs: [], counts: .init())
}

/// The /api/turns request body: exactly the composer text and the conversation
/// the person is looking at — nothing else, so a stale prompt can never ride
/// along inside a later send.
public struct MarbleTurnBody: Encodable, Equatable, Sendable {
    public var text: String
    public var conversationId: String?
    public var threadId: String?
    public var clientMessageId: UUID?
    public var attachmentIds: [String]?

    enum CodingKeys: String, CodingKey {
        case text, conversationId, attachmentIds
        case threadId = "thread_id"
        case clientMessageId = "client_message_id"
    }

    public init(text: String, conversationId: String?, threadId: String? = nil,
                clientMessageId: UUID? = nil, attachmentIds: [String]? = nil) {
        self.text = text
        self.conversationId = conversationId
        self.threadId = threadId
        self.clientMessageId = clientMessageId
        self.attachmentIds = attachmentIds?.isEmpty == false ? attachmentIds : nil
    }
}

enum MarbleAgentTools {
    struct AccessGroup: Identifiable, Equatable {
        var id: String
        var title: String
        var switchID: String
        var legacySwitchID: String? = nil
        var defaultsOnForLead = false
    }

    static let accessGroups = [
        AccessGroup(id: "computer", title: "Use the computer", switchID: "desktop_control", defaultsOnForLead: true),
        AccessGroup(id: "browse", title: "Browse the web", switchID: "browser_read", legacySwitchID: "browser"),
        AccessGroup(id: "website-actions", title: "Act on websites", switchID: "browser_act", legacySwitchID: "browser"),
    ]

    static let accessSwitchIDs = Set(accessGroups.map(\.switchID))
    static let retiredNativeToolIDs: Set<String> = [
        "desktop_status", "desktop_screenshot", "desktop_observe", "desktop_act", "desktop_input",
        "desktop_launch_app", "desktop_clipboard", "desktop_windows", "desktop_files", "desktop_wait",
        "desktop_record", "desktop",
    ]

    static let choices = [
        ("List workspace", "glass.workspace.list"),
        ("Read files", "glass.workspace.read"),
        ("Search files", "glass.workspace.search"),
        ("Write files", "glass.workspace.write"),
        ("Ask another agent", "glass.marble.ask"),
        ("Hand off to an agent", "glass.marble.handoff"),
        ("Send work to agents", "glass.marble.delegate"),
        ("Make charts", "glass.chart.create"),
        ("Capture the screen", "glass.screen.capture"),
        ("List repository crates", "glass.crates.list"),
    ]

    static let nativeChoices = [
        ("Search the web", "web_search"),
        ("Read web pages", "web_fetch"),
        ("Run shell commands", "bash"),
        ("Keep notes", "state"),
        ("Run Pebbles", "subagent"),
        ("Save checkpoints", "checkpoint"),
        ("Rewind to a checkpoint", "rewind"),
        ("Wait", "wait"),
    ]

    static func filteredNativeTools(_ native: [String]) -> [String] {
        native.filter { !retiredNativeToolIDs.contains($0) }
    }

    static func filteredAllowedTools(_ allowed: [String]) -> [String] {
        allowed.filter { !$0.hasPrefix("glass.browser.") && !$0.hasPrefix("glass.desktop.") }
    }

    static func accessGroupEnabled(_ group: AccessGroup, native: [String]) -> Bool {
        native.contains(group.switchID) || group.legacySwitchID.map { native.contains($0) } == true
    }

    static func nativeWithDefaults(_ native: [String], configured: Bool, marbleId: String) -> [String] {
        guard !configured, marbleId == "lead",
              let group = accessGroups.first(where: \.defaultsOnForLead) else { return filteredNativeTools(native) }
        return nativeTools(native, group: group, enabled: true)
    }

    static func nativeTools(_ native: [String], group: AccessGroup, enabled: Bool) -> [String] {
        var result = filteredNativeTools(native)
        if group.legacySwitchID != nil {
            let legacyBrowserEnabled = result.contains("browser")
            let readEnabled = group.id == "browse"
                ? enabled
                : result.contains("browser_read") || legacyBrowserEnabled
            let actEnabled = group.id == "website-actions"
                ? enabled
                : result.contains("browser_act") || legacyBrowserEnabled
            result.removeAll { ["browser", "browser_read", "browser_act"].contains($0) }
            if readEnabled { result.append("browser_read") }
            if actEnabled { result.append("browser_act") }
        } else {
            result.removeAll { $0 == group.switchID }
            if enabled { result.append(group.switchID) }
        }
        return result
    }

    static func applyingAccessGroup(
        _ group: AccessGroup, enabled: Bool, to card: MarbleAgentCard
    ) -> MarbleAgentCard {
        var updated = card
        updated.tools.native = nativeTools(card.tools.native, group: group, enabled: enabled)
        updated.tools.nativeConfigured = true
        return updated
    }

    /// Tools every agent holds: finding its tools and attaching results.
    static let alwaysHeld = [
        ("List my tools", "glass.tools.list"),
        ("Describe a tool", "glass.tools.describe"),
        ("Save a tool tip", "glass.tools.tip"),
        ("List agents", "glass.marble.list"),
        ("Attach to reply", "glass.reply.attach"),
    ]

    /// A readable name for any tool id; raw ids never reach the screen.
    static func label(for tool: String) -> String {
        if let group = accessGroups.first(where: { $0.switchID == tool }) { return group.title }
        if tool.hasPrefix("glass.browser.") || tool.hasPrefix("glass.desktop.") {
            return MarbleDecisionWords.action(tool: tool)
        }
        if let match = (choices + nativeChoices + alwaysHeld).first(where: { $0.1 == tool }) {
            return match.0
        }
        if tool.hasPrefix("browser_") || tool.hasPrefix("browser.") {
            return "Browser: " + tool.dropFirst(8).replacingOccurrences(of: "_", with: " ")
        }
        let words = tool.split(whereSeparator: { $0 == "." || $0 == "_" })
            .filter { $0 != "glass" }
            .joined(separator: " ")
        return words.prefix(1).uppercased() + words.dropFirst()
    }
}
