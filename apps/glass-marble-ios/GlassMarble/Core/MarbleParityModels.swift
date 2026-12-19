import Foundation

/// Contract objects for the final Marble host API. Every decoder is tolerant
/// of omitted optional metadata so the same models keep working while older
/// hosts expose only part of the contract.
struct MarbleCredentialMetadata: Decodable, Equatable, Identifiable {
    var id: String
    var label: String
    var kind: String
    var ownerMarbleId: String?
    var connectorId: String?
    var createdAt: UInt64
    var updatedAt: UInt64
    var lastUsedAt: UInt64
    var expiresAt: UInt64
    var origins: [String]
    var secretRef: String?

    private enum CodingKeys: String, CodingKey {
        case id, label, kind, ownerMarbleId, connectorId, createdAt, updatedAt, lastUsedAt, expiresAt, origins, secretRef
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? "Credential"
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "token"
        ownerMarbleId = try c.decodeIfPresent(String.self, forKey: .ownerMarbleId)
        connectorId = try c.decodeIfPresent(String.self, forKey: .connectorId)
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        lastUsedAt = try c.decodeIfPresent(UInt64.self, forKey: .lastUsedAt) ?? 0
        expiresAt = try c.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
        origins = try c.decodeIfPresent([String].self, forKey: .origins) ?? []
        secretRef = try c.decodeIfPresent(String.self, forKey: .secretRef)
    }
}

struct MarblePageBlock: Codable, Equatable, Identifiable {
    var id: String
    var type: String
    var data: MarbleJSON

    private enum CodingKeys: String, CodingKey { case id, type, data }

    init(id: String, type: String, data: MarbleJSON = .object([:])) {
        self.id = id
        self.type = type
        self.data = data
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decodeIfPresent(String.self, forKey: .id) ?? UUID().uuidString.lowercased()
        type = try c.decodeIfPresent(String.self, forKey: .type) ?? "markdown"
        data = try c.decodeIfPresent(MarbleJSON.self, forKey: .data) ?? .object([:])
    }
}

struct MarblePage: Codable, Equatable, Identifiable {
    var id: String
    var marbleId: String
    var conversationId: String?
    var title: String
    var kind: String
    var blocks: [MarblePageBlock]
    var visibility: String
    var shareToken: String?
    var createdAt: UInt64
    var updatedAt: UInt64
    var revision: UInt64

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, conversationId, title, kind, blocks, visibility, shareToken, createdAt, updatedAt, revision
    }

    init(
        id: String, marbleId: String = "marble", conversationId: String? = nil,
        title: String = "Page", kind: String = "report", blocks: [MarblePageBlock] = [],
        visibility: String = "private", shareToken: String? = nil,
        createdAt: UInt64 = 0, updatedAt: UInt64 = 0, revision: UInt64 = 1
    ) {
        self.id = id
        self.marbleId = marbleId
        self.conversationId = conversationId
        self.title = title
        self.kind = kind
        self.blocks = blocks
        self.visibility = visibility
        self.shareToken = shareToken
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.revision = revision
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        marbleId = try c.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        conversationId = try c.decodeIfPresent(String.self, forKey: .conversationId)
        title = try c.decodeIfPresent(String.self, forKey: .title) ?? "Page"
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "report"
        blocks = try c.decodeIfPresent([MarblePageBlock].self, forKey: .blocks) ?? []
        visibility = try c.decodeIfPresent(String.self, forKey: .visibility) ?? "private"
        shareToken = try c.decodeIfPresent(String.self, forKey: .shareToken)
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        revision = try c.decodeIfPresent(UInt64.self, forKey: .revision) ?? 1
    }

    var isShared: Bool { visibility == "shared" || shareToken?.isEmpty == false }
}

struct MarbleChannelInbound: Codable, Equatable {
    var enabled: Bool
    var addressOrChannel: String
    var webhookPath: String?

    init(enabled: Bool = false, addressOrChannel: String = "", webhookPath: String? = nil) {
        self.enabled = enabled
        self.addressOrChannel = addressOrChannel
        self.webhookPath = webhookPath
    }

    private enum CodingKeys: String, CodingKey { case enabled, addressOrChannel, webhookPath }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        addressOrChannel = try c.decodeIfPresent(String.self, forKey: .addressOrChannel) ?? ""
        webhookPath = try c.decodeIfPresent(String.self, forKey: .webhookPath)
    }
}

struct MarbleChannelOutbound: Codable, Equatable {
    var defaultTarget: String
    var sendAsUser: Bool

    init(defaultTarget: String = "", sendAsUser: Bool = false) {
        self.defaultTarget = defaultTarget
        self.sendAsUser = sendAsUser
    }

    private enum CodingKeys: String, CodingKey { case defaultTarget, sendAsUser }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        defaultTarget = try c.decodeIfPresent(String.self, forKey: .defaultTarget) ?? ""
        sendAsUser = try c.decodeIfPresent(Bool.self, forKey: .sendAsUser) ?? false
    }
}

struct MarbleChannel: Codable, Equatable, Identifiable {
    var id: String
    var marbleId: String
    var kind: String
    var name: String
    var enabled: Bool
    var connectorId: String?
    var inbound: MarbleChannelInbound
    var outbound: MarbleChannelOutbound
    var createdAt: UInt64
    var updatedAt: UInt64
    var lastError: String

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, kind, name, enabled, connectorId, inbound, outbound, createdAt, updatedAt, lastError
    }

    init(
        id: String, marbleId: String = "marble", kind: String = "slack", name: String = "Channel",
        enabled: Bool = true, connectorId: String? = nil,
        inbound: MarbleChannelInbound = MarbleChannelInbound(),
        outbound: MarbleChannelOutbound = MarbleChannelOutbound(),
        createdAt: UInt64 = 0, updatedAt: UInt64 = 0, lastError: String = ""
    ) {
        self.id = id
        self.marbleId = marbleId
        self.kind = kind
        self.name = name
        self.enabled = enabled
        self.connectorId = connectorId
        self.inbound = inbound
        self.outbound = outbound
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.lastError = lastError
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        marbleId = try c.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "slack"
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? kind.capitalized
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        connectorId = try c.decodeIfPresent(String.self, forKey: .connectorId)
        inbound = try c.decodeIfPresent(MarbleChannelInbound.self, forKey: .inbound) ?? MarbleChannelInbound()
        outbound = try c.decodeIfPresent(MarbleChannelOutbound.self, forKey: .outbound) ?? MarbleChannelOutbound()
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        lastError = try c.decodeIfPresent(String.self, forKey: .lastError) ?? ""
    }

    var kindLabel: String { kind == "email" ? "Email" : "Slack" }
}

struct MarbleChannelDraft: Codable, Equatable, Identifiable {
    var id: String
    var channelId: String
    var marbleId: String
    var target: String
    var subject: String?
    var body: String
    var status: String
    var createdBy: String
    var createdAt: UInt64
    var updatedAt: UInt64
    var sentAt: UInt64
    var error: String

    private enum CodingKeys: String, CodingKey {
        case id, channelId, marbleId, target, subject, body, status, createdBy, createdAt, updatedAt, sentAt, error
    }

    init(
        id: String, channelId: String = "", marbleId: String = "marble", target: String = "",
        subject: String? = nil, body: String = "", status: String = "draft", createdBy: String = "agent",
        createdAt: UInt64 = 0, updatedAt: UInt64 = 0, sentAt: UInt64 = 0, error: String = ""
    ) {
        self.id = id
        self.channelId = channelId
        self.marbleId = marbleId
        self.target = target
        self.subject = subject
        self.body = body
        self.status = status
        self.createdBy = createdBy
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.sentAt = sentAt
        self.error = error
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        channelId = try c.decodeIfPresent(String.self, forKey: .channelId) ?? ""
        marbleId = try c.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        target = try c.decodeIfPresent(String.self, forKey: .target) ?? ""
        subject = try c.decodeIfPresent(String.self, forKey: .subject)
        body = try c.decodeIfPresent(String.self, forKey: .body) ?? ""
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "draft"
        createdBy = try c.decodeIfPresent(String.self, forKey: .createdBy) ?? "agent"
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        sentAt = try c.decodeIfPresent(UInt64.self, forKey: .sentAt) ?? 0
        error = try c.decodeIfPresent(String.self, forKey: .error) ?? ""
    }

    var isDraft: Bool { status == "draft" }
}

struct MarbleUsageQuota: Decodable, Equatable {
    var provider: String
    var limitTokens: UInt64
    var usedTokens: UInt64
    var remainingTokens: UInt64
    var resetAt: UInt64
    var status: String

    private enum CodingKeys: String, CodingKey { case provider, limitTokens, usedTokens, remainingTokens, resetAt, status }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        provider = try c.decodeIfPresent(String.self, forKey: .provider) ?? ""
        limitTokens = try c.decodeIfPresent(UInt64.self, forKey: .limitTokens) ?? 0
        usedTokens = try c.decodeIfPresent(UInt64.self, forKey: .usedTokens) ?? 0
        remainingTokens = try c.decodeIfPresent(UInt64.self, forKey: .remainingTokens) ?? 0
        resetAt = try c.decodeIfPresent(UInt64.self, forKey: .resetAt) ?? 0
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "unknown"
    }

    var fractionUsed: Double? {
        guard limitTokens > 0 else { return nil }
        return min(max(Double(usedTokens) / Double(limitTokens), 0), 1)
    }
}

struct MarbleUsageLimits: Decodable, Equatable {
    var maxTokensPerTurn: UInt64
    var maxTokensPerDay: UInt64

    private enum CodingKeys: String, CodingKey { case maxTokensPerTurn, maxTokensPerDay }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        maxTokensPerTurn = try c.decodeIfPresent(UInt64.self, forKey: .maxTokensPerTurn) ?? 0
        maxTokensPerDay = try c.decodeIfPresent(UInt64.self, forKey: .maxTokensPerDay) ?? 0
    }
}

struct MarbleUsageMarble: Decodable, Equatable, Identifiable {
    var id: String
    var usage: MarbleUsage
    var limits: MarbleUsageLimits
}

struct MarbleUsageTask: Decodable, Equatable, Identifiable {
    var taskId: String
    var usage: MarbleUsage
    var id: String { taskId }
}

struct MarbleUsageReport: Decodable, Equatable {
    var generatedAt: UInt64
    var host: MarbleUsage
    var quota: MarbleUsageQuota
    var marbles: [MarbleUsageMarble]
    var tasks: [MarbleUsageTask]

    private enum CodingKeys: String, CodingKey { case generatedAt, host, quota, marbles, tasks }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        generatedAt = try c.decodeIfPresent(UInt64.self, forKey: .generatedAt) ?? 0
        host = try c.decodeIfPresent(MarbleUsage.self, forKey: .host) ?? MarbleUsage()
        quota = try c.decodeIfPresent(MarbleUsageQuota.self, forKey: .quota) ?? MarbleUsageQuota.empty
        marbles = try c.decodeIfPresent([MarbleUsageMarble].self, forKey: .marbles) ?? []
        tasks = try c.decodeIfPresent([MarbleUsageTask].self, forKey: .tasks) ?? []
    }
}

extension MarbleUsageQuota {
    static let empty = MarbleUsageQuota(provider: "", limitTokens: 0, usedTokens: 0, remainingTokens: 0, resetAt: 0, status: "unknown")

    init(provider: String, limitTokens: UInt64, usedTokens: UInt64, remainingTokens: UInt64, resetAt: UInt64, status: String) {
        self.provider = provider
        self.limitTokens = limitTokens
        self.usedTokens = usedTokens
        self.remainingTokens = remainingTokens
        self.resetAt = resetAt
        self.status = status
    }
}

struct MarbleWebRTCVideoInfo: Codable, Equatable {
    var codec: String
    var width: Int
    var height: Int
    var fps: Int
    var clockRate: Int?

    private enum CodingKeys: String, CodingKey { case codec, width, height, fps, clockRate }

    init(codec: String = "h264", width: Int = 0, height: Int = 0, fps: Int = 0, clockRate: Int? = nil) {
        self.codec = codec
        self.width = width
        self.height = height
        self.fps = fps
        self.clockRate = clockRate
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        codec = try c.decodeIfPresent(String.self, forKey: .codec) ?? "h264"
        width = try c.decodeIfPresent(Int.self, forKey: .width) ?? 0
        height = try c.decodeIfPresent(Int.self, forKey: .height) ?? 0
        fps = try c.decodeIfPresent(Int.self, forKey: .fps) ?? 0
        clockRate = try c.decodeIfPresent(Int.self, forKey: .clockRate)
    }
}

struct MarbleWebRTCSignaling: Codable, Equatable {
    var offer: String
    var candidate: String
    var close: String

    private enum CodingKeys: String, CodingKey { case offer, candidate, close }

    init(offer: String = "/api/desktop/webrtc/offer", candidate: String = "/api/desktop/webrtc/candidate", close: String = "/api/desktop/webrtc/close") {
        self.offer = offer
        self.candidate = candidate
        self.close = close
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        offer = try c.decodeIfPresent(String.self, forKey: .offer) ?? "/api/desktop/webrtc/offer"
        candidate = try c.decodeIfPresent(String.self, forKey: .candidate) ?? "/api/desktop/webrtc/candidate"
        close = try c.decodeIfPresent(String.self, forKey: .close) ?? "/api/desktop/webrtc/close"
    }
}

struct MarbleWebRTCCapability: Codable, Equatable {
    var supported: Bool
    var codec: String
    var width: Int
    var height: Int
    var fps: Int
    var inputChannel: String
    var motionChannel: String?
    var inputFocus: Bool
    var signaling: MarbleWebRTCSignaling?

    private enum CodingKeys: String, CodingKey {
        case supported, codec, width, height, fps, inputChannel, motionChannel, inputFocus, signaling
    }

    init(
        supported: Bool = false, codec: String = "h264", width: Int = 0, height: Int = 0,
        fps: Int = 0, inputChannel: String = "input", motionChannel: String? = nil,
        inputFocus: Bool = false,
        signaling: MarbleWebRTCSignaling? = nil
    ) {
        self.supported = supported
        self.codec = codec
        self.width = width
        self.height = height
        self.fps = fps
        self.inputChannel = inputChannel
        self.motionChannel = motionChannel
        self.inputFocus = inputFocus
        self.signaling = signaling
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        supported = try c.decodeIfPresent(Bool.self, forKey: .supported) ?? false
        codec = try c.decodeIfPresent(String.self, forKey: .codec) ?? "h264"
        width = try c.decodeIfPresent(Int.self, forKey: .width) ?? 0
        height = try c.decodeIfPresent(Int.self, forKey: .height) ?? 0
        fps = try c.decodeIfPresent(Int.self, forKey: .fps) ?? 0
        inputChannel = try c.decodeIfPresent(String.self, forKey: .inputChannel) ?? "input"
        motionChannel = try c.decodeIfPresent(String.self, forKey: .motionChannel)
        inputFocus = try c.decodeIfPresent(Bool.self, forKey: .inputFocus) ?? false
        signaling = try c.decodeIfPresent(MarbleWebRTCSignaling.self, forKey: .signaling)
    }
}

struct MarbleWebRTCAnswer: Decodable, Equatable {
    var type: String
    var sdp: String
    var sessionId: String
    var inputChannel: String
    var video: MarbleWebRTCVideoInfo?

    private enum CodingKeys: String, CodingKey { case type, sdp, sessionId, inputChannel, video }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        type = try c.decodeIfPresent(String.self, forKey: .type) ?? "answer"
        sdp = try c.decode(String.self, forKey: .sdp)
        sessionId = try c.decode(String.self, forKey: .sessionId)
        inputChannel = try c.decodeIfPresent(String.self, forKey: .inputChannel) ?? "input"
        video = try c.decodeIfPresent(MarbleWebRTCVideoInfo.self, forKey: .video)
    }
}

struct MarbleDesktopControlState: Codable, Equatable {
    var holder: String
    var marble: String?
    var queue: Int
    var needsUser: Bool

    private enum CodingKeys: String, CodingKey { case holder, marble, queue, needsUser }

    init(holder: String = "none", marble: String? = nil, queue: Int = 0, needsUser: Bool = false) {
        self.holder = holder
        self.marble = marble
        self.queue = queue
        self.needsUser = needsUser
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        holder = try c.decodeIfPresent(String.self, forKey: .holder) ?? "none"
        marble = try c.decodeIfPresent(String.self, forKey: .marble)
        queue = try c.decodeIfPresent(Int.self, forKey: .queue) ?? 0
        needsUser = try c.decodeIfPresent(Bool.self, forKey: .needsUser) ?? false
    }
}

struct MarbleDesktopInputFocus: Codable, Equatable {
    var editable: Bool
    var secure: Bool
    var x: Double
    var y: Double
    var width: Double
    var height: Double

    // CodingKeys must mirror the stored properties exactly or the synthesized
    // Encodable conformance fails to build. The decode-only `protected` alias
    // the host actually sends therefore lives in a separate decoding enum.
    private enum CodingKeys: String, CodingKey { case editable, secure, x, y, width, height }
    private enum DecodingKeys: String, CodingKey { case editable, secure, protected, x, y, width, height }

    init(editable: Bool = false, secure: Bool = false, x: Double = 0, y: Double = 0, width: Double = 0, height: Double = 0) {
        self.editable = editable
        self.secure = secure
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: DecodingKeys.self)
        editable = try c.decodeIfPresent(Bool.self, forKey: .editable) ?? false
        // The host payload names this field `protected`; `secure` is the
        // older client-side alias kept so stale hosts still decode.
        secure = try c.decodeIfPresent(Bool.self, forKey: .protected)
            ?? c.decodeIfPresent(Bool.self, forKey: .secure)
            ?? false
        x = try c.decodeIfPresent(Double.self, forKey: .x) ?? 0
        y = try c.decodeIfPresent(Double.self, forKey: .y) ?? 0
        width = try c.decodeIfPresent(Double.self, forKey: .width) ?? 0
        height = try c.decodeIfPresent(Double.self, forKey: .height) ?? 0
    }
}

struct MarbleDesktopRealtimeState: Equatable {
    var video: MarbleWebRTCVideoInfo?
    var control: MarbleDesktopControlState
    var inputFocus: MarbleDesktopInputFocus

    init(
        video: MarbleWebRTCVideoInfo? = nil,
        control: MarbleDesktopControlState = MarbleDesktopControlState(),
        inputFocus: MarbleDesktopInputFocus = MarbleDesktopInputFocus()
    ) {
        self.video = video
        self.control = control
        self.inputFocus = inputFocus
    }
}

struct MarbleCliResult: Codable, Equatable {
    var branch: String?
    var pullRequestUrl: String?
    var summary: String

    private enum CodingKeys: String, CodingKey { case branch, pullRequestUrl, summary }

    init(branch: String? = nil, pullRequestUrl: String? = nil, summary: String = "") {
        self.branch = branch
        self.pullRequestUrl = pullRequestUrl
        self.summary = summary
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        branch = try c.decodeIfPresent(String.self, forKey: .branch)
        pullRequestUrl = try c.decodeIfPresent(String.self, forKey: .pullRequestUrl)
        summary = try c.decodeIfPresent(String.self, forKey: .summary) ?? ""
    }
}

struct MarbleCliQuota: Codable, Equatable {
    var status: String
    var message: String

    init(status: String = "unknown", message: String = "") {
        self.status = status
        self.message = message
    }

    private enum CodingKeys: String, CodingKey { case status, message }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "unknown"
        message = try c.decodeIfPresent(String.self, forKey: .message) ?? ""
    }
}

struct MarbleCliSession: Decodable, Equatable, Identifiable {
    var id: String
    var marbleId: String
    var conversationId: String?
    var taskId: String?
    var cli: String
    var model: String
    var profile: String?
    var workspace: String
    var paneId: String?
    var terminalId: String?
    var status: String
    var waitingReason: String
    var promptPreview: String
    var result: MarbleCliResult?
    var usage: MarbleUsage?
    var quota: MarbleCliQuota?
    var createdAt: UInt64
    var updatedAt: UInt64
    var finishedAt: UInt64

    private enum CodingKeys: String, CodingKey {
        case id, marbleId, conversationId, taskId, cli, model, profile, workspace, paneId, terminalId,
             status, waitingReason, promptPreview, result, usage, quota, createdAt, updatedAt, finishedAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        marbleId = try c.decodeIfPresent(String.self, forKey: .marbleId) ?? "marble"
        conversationId = try c.decodeIfPresent(String.self, forKey: .conversationId)
        taskId = try c.decodeIfPresent(String.self, forKey: .taskId)
        cli = try c.decodeIfPresent(String.self, forKey: .cli) ?? "shell"
        model = try c.decodeIfPresent(String.self, forKey: .model) ?? ""
        profile = try c.decodeIfPresent(String.self, forKey: .profile)
        workspace = try c.decodeIfPresent(String.self, forKey: .workspace) ?? ""
        paneId = try c.decodeIfPresent(String.self, forKey: .paneId)
        terminalId = try c.decodeIfPresent(String.self, forKey: .terminalId)
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "running"
        waitingReason = try c.decodeIfPresent(String.self, forKey: .waitingReason) ?? "none"
        promptPreview = try c.decodeIfPresent(String.self, forKey: .promptPreview) ?? ""
        result = try c.decodeIfPresent(MarbleCliResult.self, forKey: .result)
        usage = try c.decodeIfPresent(MarbleUsage.self, forKey: .usage)
        quota = try c.decodeIfPresent(MarbleCliQuota.self, forKey: .quota)
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        finishedAt = try c.decodeIfPresent(UInt64.self, forKey: .finishedAt) ?? 0
    }

    var isActive: Bool { ["starting", "running", "waitingForInput"].contains(status) }
    var displayCLI: String {
        switch cli {
        case "devin": return "Devin CLI"
        case "codex": return "Codex"
        case "claude": return "Claude Code"
        case "gh": return "GitHub CLI"
        case "git": return "Git"
        default: return cli.capitalized
        }
    }
}

struct MarbleCliQuotaEntry: Decodable, Equatable, Identifiable {
    var cli: String
    var available: Bool
    var status: String
    var message: String
    var free: Bool
    var id: String { cli }

    private enum CodingKeys: String, CodingKey { case cli, available, status, message, free }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        cli = try c.decodeIfPresent(String.self, forKey: .cli) ?? "shell"
        available = try c.decodeIfPresent(Bool.self, forKey: .available) ?? false
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "unknown"
        message = try c.decodeIfPresent(String.self, forKey: .message) ?? ""
        free = try c.decodeIfPresent(Bool.self, forKey: .free) ?? false
    }
}

struct MarbleTerminalSession: Codable, Equatable, Identifiable {
    var id: String
    var kind: String
    var cliSessionId: String?
    var marbleId: String?
    var title: String
    var workspace: String
    var cols: Int
    var rows: Int
    var running: Bool
    var active: Bool
    var createdAt: UInt64
    var updatedAt: UInt64

    private enum CodingKeys: String, CodingKey {
        case id, kind, cliSessionId, marbleId, title, workspace, cols, rows, running, active, createdAt, updatedAt
    }

    init(
        id: String, kind: String = "shell", cliSessionId: String? = nil, marbleId: String? = nil,
        title: String = "Terminal", workspace: String = "", cols: Int = 80, rows: Int = 24,
        running: Bool = true, active: Bool = false, createdAt: UInt64 = 0, updatedAt: UInt64 = 0
    ) {
        self.id = id
        self.kind = kind
        self.cliSessionId = cliSessionId
        self.marbleId = marbleId
        self.title = title
        self.workspace = workspace
        self.cols = cols
        self.rows = rows
        self.running = running
        self.active = active
        self.createdAt = createdAt
        self.updatedAt = updatedAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "shell"
        cliSessionId = try c.decodeIfPresent(String.self, forKey: .cliSessionId)
        marbleId = try c.decodeIfPresent(String.self, forKey: .marbleId)
        title = try c.decodeIfPresent(String.self, forKey: .title) ?? "Terminal"
        workspace = try c.decodeIfPresent(String.self, forKey: .workspace) ?? ""
        cols = try c.decodeIfPresent(Int.self, forKey: .cols) ?? 80
        rows = try c.decodeIfPresent(Int.self, forKey: .rows) ?? 24
        running = try c.decodeIfPresent(Bool.self, forKey: .running) ?? true
        active = try c.decodeIfPresent(Bool.self, forKey: .active) ?? false
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
    }
}

struct MarbleActivityFocusTarget: Codable, Equatable {
    var kind: String
    var terminalId: String?
    var cliSessionId: String?
    var desktopSessionId: String?
    var browserProfileId: String?
    var updatedAt: UInt64

    private enum CodingKeys: String, CodingKey {
        case kind, terminalId, cliSessionId, desktopSessionId, browserProfileId, updatedAt
    }

    init(
        kind: String = "none", terminalId: String? = nil, cliSessionId: String? = nil,
        desktopSessionId: String? = nil, browserProfileId: String? = nil, updatedAt: UInt64 = 0
    ) {
        self.kind = kind
        self.terminalId = terminalId
        self.cliSessionId = cliSessionId
        self.desktopSessionId = desktopSessionId
        self.browserProfileId = browserProfileId
        self.updatedAt = updatedAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "none"
        terminalId = try c.decodeIfPresent(String.self, forKey: .terminalId)
        cliSessionId = try c.decodeIfPresent(String.self, forKey: .cliSessionId)
        desktopSessionId = try c.decodeIfPresent(String.self, forKey: .desktopSessionId)
        browserProfileId = try c.decodeIfPresent(String.self, forKey: .browserProfileId)
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
    }
}

struct MarbleActivityPin: Codable, Equatable {
    var kind: String
    var terminalId: String?
    var by: String

    private enum CodingKeys: String, CodingKey { case kind, terminalId, by }

    init(kind: String = "none", terminalId: String? = nil, by: String = "owner") {
        self.kind = kind
        self.terminalId = terminalId
        self.by = by
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "none"
        terminalId = try c.decodeIfPresent(String.self, forKey: .terminalId)
        by = try c.decodeIfPresent(String.self, forKey: .by) ?? "owner"
    }

    var isPinned: Bool { kind != "none" && !kind.isEmpty }
}

struct MarbleActivityDesktopInfo: Codable, Equatable {
    var available: Bool
    var webrtc: MarbleWebRTCCapability?

    private enum CodingKeys: String, CodingKey { case available, webrtc }

    init(available: Bool = false, webrtc: MarbleWebRTCCapability? = nil) {
        self.available = available
        self.webrtc = webrtc
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        available = try c.decodeIfPresent(Bool.self, forKey: .available) ?? false
        webrtc = try c.decodeIfPresent(MarbleWebRTCCapability.self, forKey: .webrtc)
    }
}

struct MarbleActivityLive: Decodable, Equatable {
    var activeMarbleId: String?
    var focus: MarbleActivityFocusTarget
    var pinned: MarbleActivityPin
    var desktop: MarbleActivityDesktopInfo
    var terminals: [MarbleTerminalSession]

    private enum CodingKeys: String, CodingKey { case activeMarbleId, focus, pinned, desktop, terminals }

    init(
        activeMarbleId: String? = nil,
        focus: MarbleActivityFocusTarget = MarbleActivityFocusTarget(),
        pinned: MarbleActivityPin = MarbleActivityPin(),
        desktop: MarbleActivityDesktopInfo = MarbleActivityDesktopInfo(),
        terminals: [MarbleTerminalSession] = []
    ) {
        self.activeMarbleId = activeMarbleId
        self.focus = focus
        self.pinned = pinned
        self.desktop = desktop
        self.terminals = terminals
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        activeMarbleId = try c.decodeIfPresent(String.self, forKey: .activeMarbleId)
        focus = try c.decodeIfPresent(MarbleActivityFocusTarget.self, forKey: .focus) ?? MarbleActivityFocusTarget()
        pinned = try c.decodeIfPresent(MarbleActivityPin.self, forKey: .pinned) ?? MarbleActivityPin()
        desktop = try c.decodeIfPresent(MarbleActivityDesktopInfo.self, forKey: .desktop) ?? MarbleActivityDesktopInfo()
        terminals = try c.decodeIfPresent([MarbleTerminalSession].self, forKey: .terminals) ?? []
    }

    var pinnedTerminalId: String? { pinned.kind == "terminal" ? pinned.terminalId : nil }
    var followedTerminalId: String? { pinnedTerminalId ?? focus.terminalId }
}

struct MarbleTeamHandoffNote: Codable, Equatable {
    var done: String
    var next: String
    var files: [String]

    private enum CodingKeys: String, CodingKey { case done, next, files }

    init(done: String = "", next: String = "", files: [String] = []) {
        self.done = done
        self.next = next
        self.files = files
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        done = try c.decodeIfPresent(String.self, forKey: .done) ?? ""
        next = try c.decodeIfPresent(String.self, forKey: .next) ?? ""
        files = try c.decodeIfPresent([String].self, forKey: .files) ?? []
    }
}

struct MarbleTeamBoardItem: Codable, Equatable, Identifiable {
    var id: String
    var ownerMarbleId: String
    var title: String
    var status: String
    var blockedOn: String
    var handoffNote: MarbleTeamHandoffNote?

    private enum CodingKeys: String, CodingKey { case id, ownerMarbleId, title, status, blockedOn, handoffNote }

    init(
        id: String, ownerMarbleId: String = "marble", title: String = "Item", status: String = "queued",
        blockedOn: String = "", handoffNote: MarbleTeamHandoffNote? = nil
    ) {
        self.id = id
        self.ownerMarbleId = ownerMarbleId
        self.title = title
        self.status = status
        self.blockedOn = blockedOn
        self.handoffNote = handoffNote
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        ownerMarbleId = try c.decodeIfPresent(String.self, forKey: .ownerMarbleId) ?? "marble"
        title = try c.decodeIfPresent(String.self, forKey: .title) ?? "Item"
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "queued"
        blockedOn = try c.decodeIfPresent(String.self, forKey: .blockedOn) ?? ""
        handoffNote = try c.decodeIfPresent(MarbleTeamHandoffNote.self, forKey: .handoffNote)
    }
}

struct MarbleTeamBoard: Codable, Equatable {
    var taskId: String
    var items: [MarbleTeamBoardItem]
    var createdAt: UInt64
    var updatedAt: UInt64

    private enum CodingKeys: String, CodingKey { case taskId, items, createdAt, updatedAt }

    init(taskId: String, items: [MarbleTeamBoardItem] = [], createdAt: UInt64 = 0, updatedAt: UInt64 = 0) {
        self.taskId = taskId
        self.items = items
        self.createdAt = createdAt
        self.updatedAt = updatedAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        taskId = try c.decodeIfPresent(String.self, forKey: .taskId) ?? ""
        items = try c.decodeIfPresent([MarbleTeamBoardItem].self, forKey: .items) ?? []
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
    }
}

struct MarbleCouncilBudget: Codable, Equatable {
    var maxTurns: Int
    var maxTokens: UInt64
    var deadlineMs: UInt64
}

struct MarbleCouncilProposal: Codable, Equatable, Identifiable {
    var marble: String
    var text: String
    var evidenceRefs: [String]
    var id: String { marble + text }
}

struct MarbleCouncilCritique: Codable, Equatable, Identifiable {
    var marble: String
    var targetProposal: Int
    var text: String
    var severity: String
    var id: String { "\(marble)-\(targetProposal)-\(text)" }
}

struct MarbleCouncilVote: Codable, Equatable, Identifiable {
    var marble: String
    var option: Int
    var confidence: Double
    var rationale: String
    var id: String { marble }
}

struct MarbleCouncilDissent: Codable, Equatable, Identifiable {
    var marble: String
    var text: String
    var id: String { marble }
}

struct MarbleCouncilDecision: Codable, Equatable {
    var text: String
    var dissent: [MarbleCouncilDissent]

    private enum CodingKeys: String, CodingKey { case text, dissent }

    init(text: String = "", dissent: [MarbleCouncilDissent] = []) {
        self.text = text
        self.dissent = dissent
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        text = try c.decodeIfPresent(String.self, forKey: .text) ?? ""
        dissent = try c.decodeIfPresent([MarbleCouncilDissent].self, forKey: .dissent) ?? []
    }
}

struct MarbleCouncil: Decodable, Equatable, Identifiable {
    var id: String
    var threadId: String
    var taskId: String?
    var question: String
    var chair: String
    var members: [String]
    var phase: String
    var budget: MarbleCouncilBudget?
    var spent: MarbleUsage?
    var proposals: [MarbleCouncilProposal]
    var critiques: [MarbleCouncilCritique]
    var votes: [MarbleCouncilVote]
    var decision: MarbleCouncilDecision?
    var createdAt: UInt64
    var updatedAt: UInt64
    var finishedAt: UInt64

    private enum CodingKeys: String, CodingKey {
        case id, threadId, taskId, question, chair, members, phase, budget, spent,
             proposals, critiques, votes, decision, createdAt, updatedAt, finishedAt
    }

    init(
        id: String, threadId: String = "everyone", taskId: String? = nil, question: String = "",
        chair: String = "lead", members: [String] = [], phase: String = "propose",
        budget: MarbleCouncilBudget? = nil, spent: MarbleUsage? = nil,
        proposals: [MarbleCouncilProposal] = [], critiques: [MarbleCouncilCritique] = [],
        votes: [MarbleCouncilVote] = [], decision: MarbleCouncilDecision? = nil,
        createdAt: UInt64 = 0, updatedAt: UInt64 = 0, finishedAt: UInt64 = 0
    ) {
        self.id = id
        self.threadId = threadId
        self.taskId = taskId
        self.question = question
        self.chair = chair
        self.members = members
        self.phase = phase
        self.budget = budget
        self.spent = spent
        self.proposals = proposals
        self.critiques = critiques
        self.votes = votes
        self.decision = decision
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.finishedAt = finishedAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        threadId = try c.decodeIfPresent(String.self, forKey: .threadId) ?? "everyone"
        taskId = try c.decodeIfPresent(String.self, forKey: .taskId)
        question = try c.decodeIfPresent(String.self, forKey: .question) ?? ""
        chair = try c.decodeIfPresent(String.self, forKey: .chair) ?? "lead"
        members = try c.decodeIfPresent([String].self, forKey: .members) ?? []
        phase = try c.decodeIfPresent(String.self, forKey: .phase) ?? "propose"
        budget = try c.decodeIfPresent(MarbleCouncilBudget.self, forKey: .budget)
        spent = try c.decodeIfPresent(MarbleUsage.self, forKey: .spent)
        proposals = try c.decodeIfPresent([MarbleCouncilProposal].self, forKey: .proposals) ?? []
        critiques = try c.decodeIfPresent([MarbleCouncilCritique].self, forKey: .critiques) ?? []
        votes = try c.decodeIfPresent([MarbleCouncilVote].self, forKey: .votes) ?? []
        decision = try c.decodeIfPresent(MarbleCouncilDecision.self, forKey: .decision)
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        updatedAt = try c.decodeIfPresent(UInt64.self, forKey: .updatedAt) ?? 0
        finishedAt = try c.decodeIfPresent(UInt64.self, forKey: .finishedAt) ?? 0
    }

    var isOpen: Bool { !["done", "cancelled"].contains(phase) }
}

struct MarbleLearnedRuleProvenance: Codable, Equatable, Identifiable {
    var conversationId: String
    var entryId: String
    var quote: String
    var at: UInt64
    var id: String { "\(conversationId)-\(entryId)-\(at)" }
}

struct MarbleLearnedRule: Codable, Equatable, Identifiable {
    var id: String
    var kind: String
    var scope: String
    var text: String
    var provenance: [MarbleLearnedRuleProvenance]
    var source: String
    var confidence: Double
    var status: String
    var uses: UInt64
    var lastAppliedAt: UInt64
    var lastConfirmedAt: UInt64
    var contradictedBy: [String]

    private enum CodingKeys: String, CodingKey {
        case id, kind, scope, text, provenance, source, confidence, status, uses,
             lastAppliedAt, lastConfirmedAt, contradictedBy
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "behaviorRule"
        scope = try c.decodeIfPresent(String.self, forKey: .scope) ?? "owner"
        text = try c.decodeIfPresent(String.self, forKey: .text) ?? ""
        provenance = try c.decodeIfPresent([MarbleLearnedRuleProvenance].self, forKey: .provenance) ?? []
        source = try c.decodeIfPresent(String.self, forKey: .source) ?? "dream"
        confidence = try c.decodeIfPresent(Double.self, forKey: .confidence) ?? 0
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? "proposed"
        uses = try c.decodeIfPresent(UInt64.self, forKey: .uses) ?? 0
        lastAppliedAt = try c.decodeIfPresent(UInt64.self, forKey: .lastAppliedAt) ?? 0
        lastConfirmedAt = try c.decodeIfPresent(UInt64.self, forKey: .lastConfirmedAt) ?? 0
        contradictedBy = try c.decodeIfPresent([String].self, forKey: .contradictedBy) ?? []
    }
}

struct MarbleTaskOutcomeSignals: Codable, Equatable {
    var ownerFrustration: Double
    var redoRequested: Bool
    var approvalsDenied: Int
    var retries: Int
    var durationMs: UInt64
    var tokens: UInt64
}

struct MarbleTaskOutcome: Codable, Equatable, Identifiable {
    var taskId: String
    var marble: String
    var skillId: String?
    var result: String
    var signals: MarbleTaskOutcomeSignals?
    var createdAt: UInt64
    var id: String { taskId + marble + String(createdAt) }
}

struct MarbleLearningDigest: Decodable, Equatable {
    var generatedAt: UInt64
    var text: String
    var proposedRules: [MarbleLearnedRule]
    var skillDrafts: [MarbleSkill]

    private enum CodingKeys: String, CodingKey { case generatedAt, text, proposedRules, skillDrafts }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        generatedAt = try c.decodeIfPresent(UInt64.self, forKey: .generatedAt) ?? 0
        text = try c.decodeIfPresent(String.self, forKey: .text) ?? ""
        proposedRules = try c.decodeIfPresent([MarbleLearnedRule].self, forKey: .proposedRules) ?? []
        skillDrafts = try c.decodeIfPresent([MarbleSkill].self, forKey: .skillDrafts) ?? []
    }
}
