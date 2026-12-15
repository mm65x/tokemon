import Foundation

public struct StatusReport: Codable, Equatable, Sendable {
    public let schemaVersion: UInt32
    public let version: String?
    public let generatedAt: String
    public let state: String
    public let scope: StatusScope
    public let providers: [String]
    public let summaries: [PeriodSummary]
    public let totalCost: Double
    public let totalTokens: UInt64
    public let totalRequests: UInt64
    public let capabilities: StatusCapabilities

    public init(
        schemaVersion: UInt32,
        version: String? = nil,
        generatedAt: String,
        state: String,
        scope: StatusScope,
        providers: [String],
        summaries: [PeriodSummary],
        totalCost: Double,
        totalTokens: UInt64,
        totalRequests: UInt64,
        capabilities: StatusCapabilities
    ) {
        self.schemaVersion = schemaVersion
        self.version = version
        self.generatedAt = generatedAt
        self.state = state
        self.scope = scope
        self.providers = providers
        self.summaries = summaries
        self.totalCost = totalCost
        self.totalTokens = totalTokens
        self.totalRequests = totalRequests
        self.capabilities = capabilities
    }

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case version
        case generatedAt = "generated_at"
        case state
        case scope
        case providers
        case summaries
        case totalCost = "total_cost"
        case totalTokens = "total_tokens"
        case totalRequests = "total_requests"
        case capabilities
    }
}

public struct StatusScope: Codable, Equatable, Sendable {
    public let frequency: String
    public let since: String?
    public let until: String?

    public init(frequency: String, since: String? = nil, until: String? = nil) {
        self.frequency = frequency
        self.since = since
        self.until = until
    }
}

public struct StatusCapabilities: Codable, Equatable, Sendable {
    public let cost: Bool
    public let dateFilters: Bool
    public let providerFilters: Bool
    public let periodicSummaries: Bool
    public let sessionView: Bool

    public init(
        cost: Bool,
        dateFilters: Bool = true,
        providerFilters: Bool = true,
        periodicSummaries: Bool = true,
        sessionView: Bool = true
    ) {
        self.cost = cost
        self.dateFilters = dateFilters
        self.providerFilters = providerFilters
        self.periodicSummaries = periodicSummaries
        self.sessionView = sessionView
    }

    enum CodingKeys: String, CodingKey {
        case cost
        case dateFilters = "date_filters"
        case providerFilters = "provider_filters"
        case periodicSummaries = "periodic_summaries"
        case sessionView = "session_view"
    }
}

public struct PeriodSummary: Codable, Equatable, Sendable {
    public let date: String
    public let label: String
    public let models: [ModelUsage]
    public let totalInput: UInt64
    public let totalOutput: UInt64
    public let totalThinking: UInt64
    public let totalCost: Double
    public let totalRequests: UInt64

    public init(
        date: String,
        label: String,
        models: [ModelUsage] = [],
        totalInput: UInt64 = 0,
        totalOutput: UInt64 = 0,
        totalThinking: UInt64 = 0,
        totalCost: Double = 0,
        totalRequests: UInt64 = 0
    ) {
        self.date = date
        self.label = label
        self.models = models
        self.totalInput = totalInput
        self.totalOutput = totalOutput
        self.totalThinking = totalThinking
        self.totalCost = totalCost
        self.totalRequests = totalRequests
    }

    public var effectiveTotalTokens: UInt64 {
        if !models.isEmpty {
            return models.reduce(0) { $0 &+ $1.totalTokens }
        }
        return totalInput &+ totalOutput &+ totalThinking
    }

    enum CodingKeys: String, CodingKey {
        case date
        case label
        case models
        case totalInput = "total_input"
        case totalOutput = "total_output"
        case totalThinking = "total_thinking"
        case totalCost = "total_cost"
        case totalRequests = "total_requests"
    }
}

public struct ModelUsage: Codable, Equatable, Sendable {
    public let model: String
    public let rawModel: String
    public let provider: String
    public let inputTokens: UInt64
    public let outputTokens: UInt64
    public let cacheReadTokens: UInt64
    public let cacheCreationTokens: UInt64
    public let thinkingTokens: UInt64
    public let costUSD: Double
    public let requestCount: UInt64

    public init(
        model: String,
        rawModel: String = "",
        provider: String,
        inputTokens: UInt64 = 0,
        outputTokens: UInt64 = 0,
        cacheReadTokens: UInt64 = 0,
        cacheCreationTokens: UInt64 = 0,
        thinkingTokens: UInt64 = 0,
        costUSD: Double = 0,
        requestCount: UInt64 = 0
    ) {
        self.model = model
        self.rawModel = rawModel
        self.provider = provider
        self.inputTokens = inputTokens
        self.outputTokens = outputTokens
        self.cacheReadTokens = cacheReadTokens
        self.cacheCreationTokens = cacheCreationTokens
        self.thinkingTokens = thinkingTokens
        self.costUSD = costUSD
        self.requestCount = requestCount
    }

    public var totalTokens: UInt64 {
        inputTokens &+ outputTokens &+ cacheReadTokens &+ cacheCreationTokens &+ thinkingTokens
    }

    enum CodingKeys: String, CodingKey {
        case model
        case rawModel = "raw_model"
        case provider
        case inputTokens = "input_tokens"
        case outputTokens = "output_tokens"
        case cacheReadTokens = "cache_read_tokens"
        case cacheCreationTokens = "cache_creation_tokens"
        case thinkingTokens = "thinking_tokens"
        case costUSD = "cost_usd"
        case requestCount = "request_count"
    }
}

public enum StatusMetric: String, CaseIterable, Identifiable, Codable, Sendable {
    case tokens
    case cost
    case combined

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .tokens: "Tokens"
        case .cost: "Cost"
        case .combined: "Combined"
        }
    }

    public var shortLabel: String {
        switch self {
        case .tokens: "Tokens"
        case .cost: "Cost"
        case .combined: "Both"
        }
    }
}

public enum StatusScopeSelection: String, CaseIterable, Identifiable, Codable, Sendable {
    case today
    case week
    case month
    case allTime

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .today: "Today"
        case .week: "This week"
        case .month: "This month"
        case .allTime: "All time"
        }
    }

    public var shortLabel: String {
        switch self {
        case .today: "Today"
        case .week: "Week"
        case .month: "Month"
        case .allTime: "All"
        }
    }

    public var budgetLabel: String? {
        switch self {
        case .today: "Daily budget"
        case .week: "Weekly budget"
        case .month: "Monthly budget"
        case .allTime: nil
        }
    }
}

public enum StatusDecoder {
    public static func decode(_ data: Data) throws -> StatusReport {
        let report = try JSONDecoder().decode(StatusReport.self, from: data)
        guard report.schemaVersion == 1 else {
            throw StatusDecoderError.unsupportedSchema(report.schemaVersion)
        }
        return report
    }
}

public enum StatusDecoderError: Error, Equatable, LocalizedError {
    case unsupportedSchema(UInt32)

    public var errorDescription: String? {
        switch self {
        case let .unsupportedSchema(version):
            "Unsupported status schema version \(version)"
        }
    }
}
