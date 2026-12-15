import Foundation

public enum UsageFormatting {
    public static func formatCost(_ cost: Double) -> String {
        let safe = cost.isFinite ? max(0, cost) : 0
        let rounded4 = (safe * 10_000).rounded() / 10_000
        if rounded4 == 0 {
            return "$0.00"
        }
        if rounded4 < 0.01 {
            return String(format: "$%.4f", locale: posixLocale, rounded4)
        }
        return String(format: "$%.2f", locale: posixLocale, safe)
    }

    public static func formatCompactCost(_ cost: Double) -> String {
        let safe = cost.isFinite ? max(0, cost) : 0
        let rounded4 = (safe * 10_000).rounded() / 10_000
        if rounded4 == 0 {
            return "$0"
        }
        if rounded4 < 0.01 {
            return String(format: "$%.4f", locale: posixLocale, rounded4)
        }
        if safe < 9.995 {
            return String(format: "$%.2f", locale: posixLocale, safe)
        }
        if safe < 999.5 {
            return String(format: "$%.0f", locale: posixLocale, safe)
        }
        return String(format: "$%.1fK", locale: posixLocale, safe / 1_000)
    }

    public static func formatShortTokens(_ tokens: UInt64) -> String {
        switch tokens {
        case 1_000_000_000...:
            return String(format: "%.1fB", locale: posixLocale, Double(tokens) / 1_000_000_000)
        case 1_000_000...:
            return String(format: "%.1fM", locale: posixLocale, Double(tokens) / 1_000_000)
        case 1_000...:
            return String(format: "%.1fK", locale: posixLocale, Double(tokens) / 1_000)
        default:
            return "\(tokens)"
        }
    }

    public static func formatTokensWithUnit(_ tokens: UInt64) -> String {
        "\(formatShortTokens(tokens)) tok"
    }

    public static func formatPercent(_ fraction: Double) -> String {
        let safe = fraction.isFinite ? max(0, fraction) : 0
        return String(format: "%.0f%%", locale: posixLocale, (safe * 100).rounded())
    }

    public static func formatCount(_ count: UInt64) -> String {
        let digits = String(count)
        guard digits.count > 3 else { return digits }
        var result = ""
        let chars = Array(digits)
        for (index, char) in chars.enumerated() {
            let remaining = chars.count - index
            if index > 0 && remaining % 3 == 0 {
                result.append(",")
            }
            result.append(char)
        }
        return result
    }

    public static func formatCompactDateLabel(date: String, fallbackLabel: String) -> String {
        let parts = date.split(separator: "-")
        if parts.count == 3,
           parts[0].count == 4,
           let month = Int(parts[1]),
           (1...12).contains(month),
           let day = Int(parts[2]),
           (1...31).contains(day)
        {
            return "\(shortMonthNames[month - 1]) \(day)"
        }
        if parts.count == 2,
           parts[0].count == 4,
           let year = Int(parts[0]),
           let month = Int(parts[1]),
           (1...12).contains(month)
        {
            return String(format: "%@ '%02d", locale: posixLocale, shortMonthNames[month - 1], year % 100)
        }
        let trimmedFallback = fallbackLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmedFallback.isEmpty ? date : trimmedFallback
    }

    static let posixLocale = Locale(identifier: "en_US_POSIX")

    private static let shortMonthNames = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun",
        "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
}

public enum BudgetSeverity: String, Equatable, Sendable {
    case normal
    case warning
    case critical

    public static func evaluate(spent: Double, limit: Double) -> BudgetSeverity {
        guard limit.isFinite, limit > 0, spent.isFinite, spent >= 0 else { return .normal }
        let ratio = spent / limit
        if ratio >= 1.0 {
            return .critical
        }
        if ratio >= 0.75 {
            return .warning
        }
        return .normal
    }
}

public struct ModelShareItem: Identifiable, Equatable, Sendable {
    public let id: String
    public let displayName: String
    public let provider: String
    public let cost: Double
    public let tokens: UInt64
    public let share: Double
    public let formattedCost: String
    public let formattedTokens: String

    public init(
        id: String,
        displayName: String,
        provider: String,
        cost: Double,
        tokens: UInt64,
        share: Double,
        formattedCost: String,
        formattedTokens: String
    ) {
        self.id = id
        self.displayName = displayName
        self.provider = provider
        self.cost = cost
        self.tokens = tokens
        self.share = share
        self.formattedCost = formattedCost
        self.formattedTokens = formattedTokens
    }

    public var formattedSharePercent: String {
        UsageFormatting.formatPercent(share)
    }
}

public struct TrendBarPoint: Identifiable, Equatable, Sendable {
    public let id: String
    public let date: String
    public let label: String
    public let value: Double
    public let normalizedHeight: Double
    public let formattedValue: String

    public init(
        id: String,
        date: String,
        label: String,
        value: Double,
        normalizedHeight: Double,
        formattedValue: String
    ) {
        self.id = id
        self.date = date
        self.label = label
        self.value = value
        self.normalizedHeight = normalizedHeight
        self.formattedValue = formattedValue
    }
}

public struct BudgetProgressSummary: Equatable, Sendable {
    public let spent: Double
    public let limit: Double
    public let fraction: Double
    public let actualPercent: Double
    public let severity: BudgetSeverity

    public init(
        spent: Double,
        limit: Double,
        fraction: Double,
        actualPercent: Double,
        severity: BudgetSeverity
    ) {
        self.spent = spent
        self.limit = limit
        self.fraction = fraction
        self.actualPercent = actualPercent
        self.severity = severity
    }

    public var formattedLabel: String {
        let safePercent = actualPercent.isFinite ? max(0, actualPercent) : 0
        let pct = String(format: "%.0f%%", locale: UsageFormatting.posixLocale, safePercent.rounded())
        return "\(UsageFormatting.formatCost(spent)) / \(UsageFormatting.formatCost(limit)) (\(pct))"
    }
}

public struct PopoverAnalytics: Equatable, Sendable {
    public static let maxTopModels = 5
    public static let maxTrendBuckets = 14

    public let topModels: [ModelShareItem]
    public let cacheHitRate: Double?
    public let trendPoints: [TrendBarPoint]
    public let budgetProgress: BudgetProgressSummary?
    public let copySummaryText: String
    public let costAvailable: Bool
    public let usesCostPrimary: Bool

    public init(
        topModels: [ModelShareItem],
        cacheHitRate: Double?,
        trendPoints: [TrendBarPoint],
        budgetProgress: BudgetProgressSummary?,
        copySummaryText: String,
        costAvailable: Bool,
        usesCostPrimary: Bool? = nil
    ) {
        self.topModels = topModels
        self.cacheHitRate = cacheHitRate
        self.trendPoints = trendPoints
        self.budgetProgress = budgetProgress
        self.copySummaryText = copySummaryText
        self.costAvailable = costAvailable
        self.usesCostPrimary = usesCostPrimary ?? costAvailable
    }

    public var formattedCacheHitRate: String? {
        cacheHitRate.map(UsageFormatting.formatPercent)
    }

    public static func build(
        from report: StatusReport,
        scope: StatusScopeSelection,
        metric: StatusMetric = .combined,
        budgetThresholdUSD: Double?
    ) -> PopoverAnalytics {
        let costAvailable = report.capabilities.cost
        let useCost = costAvailable && metric != .tokens
        let topModels = computeTopModels(from: report.summaries, costAvailable: costAvailable, metric: metric)
        let cacheHitRate = computeCacheHitRate(from: report.summaries)
        let trendPoints = computeTrendPoints(from: report.summaries, costAvailable: costAvailable, metric: metric)
        let scopedBudget = scope == .allTime ? nil : budgetThresholdUSD
        let budgetProgress = computeBudgetProgress(
            spent: report.totalCost,
            budgetThresholdUSD: scopedBudget,
            costAvailable: costAvailable
        )
        let copySummaryText = buildCopySummary(
            report: report,
            scope: scope,
            metric: metric,
            cacheHitRate: cacheHitRate,
            topModels: topModels
        )

        return PopoverAnalytics(
            topModels: topModels,
            cacheHitRate: cacheHitRate,
            trendPoints: trendPoints,
            budgetProgress: budgetProgress,
            copySummaryText: copySummaryText,
            costAvailable: costAvailable,
            usesCostPrimary: useCost
        )
    }

    public static func computeTopModels(
        from summaries: [PeriodSummary],
        costAvailable: Bool,
        metric: StatusMetric = .combined,
        limit: Int = maxTopModels
    ) -> [ModelShareItem] {
        struct ModelKey: Hashable {
            let displayName: String
            let provider: String
        }

        struct Aggregate {
            var cost: Double = 0
            var tokens: UInt64 = 0
        }

        var aggregates: [ModelKey: Aggregate] = [:]
        for summary in summaries {
            for usage in summary.models {
                let trimmedModel = usage.model.trimmingCharacters(in: .whitespacesAndNewlines)
                let fallbackModel = usage.rawModel.trimmingCharacters(in: .whitespacesAndNewlines)
                let name = !trimmedModel.isEmpty ? trimmedModel : (!fallbackModel.isEmpty ? fallbackModel : "unknown")
                let provider = usage.provider.trimmingCharacters(in: .whitespacesAndNewlines)
                let key = ModelKey(displayName: name, provider: provider)

                var entry = aggregates[key] ?? Aggregate()
                if usage.costUSD.isFinite, usage.costUSD > 0 {
                    entry.cost += usage.costUSD
                }
                entry.tokens &+= usage.totalTokens
                aggregates[key] = entry
            }
        }

        guard !aggregates.isEmpty else { return [] }

        let useCost = costAvailable && metric != .tokens
        let totalCost = aggregates.values.reduce(0.0) { $0 + $1.cost }
        let totalTokens = aggregates.values.reduce(UInt64(0)) { $0 &+ $1.tokens }

        let sorted = aggregates.sorted { lhs, rhs in
            if useCost {
                if lhs.value.cost != rhs.value.cost {
                    return lhs.value.cost > rhs.value.cost
                }
                if lhs.value.tokens != rhs.value.tokens {
                    return lhs.value.tokens > rhs.value.tokens
                }
            } else {
                if lhs.value.tokens != rhs.value.tokens {
                    return lhs.value.tokens > rhs.value.tokens
                }
                if costAvailable, lhs.value.cost != rhs.value.cost {
                    return lhs.value.cost > rhs.value.cost
                }
            }
            let nameOrder = lhs.key.displayName.localizedCaseInsensitiveCompare(rhs.key.displayName)
            if nameOrder != .orderedSame {
                return nameOrder == .orderedAscending
            }
            if lhs.key.displayName != rhs.key.displayName {
                return lhs.key.displayName < rhs.key.displayName
            }
            let providerOrder = lhs.key.provider.localizedCaseInsensitiveCompare(rhs.key.provider)
            if providerOrder != .orderedSame {
                return providerOrder == .orderedAscending
            }
            return lhs.key.provider < rhs.key.provider
        }

        return sorted.prefix(max(0, limit)).map { key, aggregate in
            let rawShare: Double
            if useCost, totalCost > 0 {
                rawShare = aggregate.cost / totalCost
            } else if totalTokens > 0 {
                rawShare = Double(aggregate.tokens) / Double(totalTokens)
            } else {
                rawShare = 0
            }
            let clampedShare = min(max(rawShare, 0.0), 1.0)
            return ModelShareItem(
                id: "\(key.provider)::\(key.displayName)",
                displayName: key.displayName,
                provider: key.provider,
                cost: aggregate.cost,
                tokens: aggregate.tokens,
                share: clampedShare,
                formattedCost: UsageFormatting.formatCost(aggregate.cost),
                formattedTokens: UsageFormatting.formatShortTokens(aggregate.tokens)
            )
        }
    }

    public static func computeCacheHitRate(from summaries: [PeriodSummary]) -> Double? {
        var input: UInt64 = 0
        var cacheRead: UInt64 = 0
        var cacheCreation: UInt64 = 0

        for summary in summaries {
            if summary.models.isEmpty {
                input &+= summary.totalInput
            } else {
                for usage in summary.models {
                    input &+= usage.inputTokens
                    cacheRead &+= usage.cacheReadTokens
                    cacheCreation &+= usage.cacheCreationTokens
                }
            }
        }

        let denominator = input &+ cacheRead &+ cacheCreation
        guard denominator > 0 else { return nil }
        return min(max(Double(cacheRead) / Double(denominator), 0.0), 1.0)
    }

    public static func computeTrendPoints(
        from summaries: [PeriodSummary],
        costAvailable: Bool,
        metric: StatusMetric = .combined,
        maxBuckets: Int = maxTrendBuckets
    ) -> [TrendBarPoint] {
        guard !summaries.isEmpty, maxBuckets > 0 else { return [] }
        let useCost = costAvailable && metric != .tokens
        let ordered = summaries.sorted { $0.date < $1.date }
        let slice = Array(ordered.suffix(maxBuckets))
        let rawValues: [Double] = slice.map { summary in
            if useCost {
                return summary.totalCost.isFinite ? max(0, summary.totalCost) : 0
            }
            return Double(summary.effectiveTotalTokens)
        }

        let maxValue = rawValues.max() ?? 0
        return zip(slice.enumerated(), rawValues).map { indexed, value in
            let (offset, summary) = indexed
            let normalized = maxValue > 0 ? min(max(value / maxValue, 0.0), 1.0) : 0.0
            let formattedValue = useCost
                ? UsageFormatting.formatCost(value)
                : UsageFormatting.formatShortTokens(summary.effectiveTotalTokens)
            let compactLabel = UsageFormatting.formatCompactDateLabel(
                date: summary.date,
                fallbackLabel: summary.label
            )
            return TrendBarPoint(
                id: "\(offset)-\(summary.date)",
                date: summary.date,
                label: compactLabel,
                value: value,
                normalizedHeight: normalized,
                formattedValue: formattedValue
            )
        }
    }

    public static func computeBudgetProgress(
        spent: Double,
        budgetThresholdUSD: Double?,
        costAvailable: Bool
    ) -> BudgetProgressSummary? {
        guard costAvailable,
              let limit = AppPreferences.sanitizedBudgetThreshold(budgetThresholdUSD)
        else {
            return nil
        }

        let safeSpent = spent.isFinite ? max(0, spent) : 0
        let rawRatio = safeSpent / limit
        let safeRatio = rawRatio.isFinite ? max(0, rawRatio) : 0
        let clampedFraction = min(safeRatio, 1.0)
        let rawPercent = safeRatio * 100.0
        let actualPercent = rawPercent.isFinite ? rawPercent : 0
        let severity = BudgetSeverity.evaluate(spent: safeSpent, limit: limit)

        return BudgetProgressSummary(
            spent: safeSpent,
            limit: limit,
            fraction: clampedFraction,
            actualPercent: actualPercent,
            severity: severity
        )
    }

    public static func buildCopySummary(
        report: StatusReport,
        scope: StatusScopeSelection,
        metric: StatusMetric = .combined,
        cacheHitRate: Double?,
        topModels: [ModelShareItem]
    ) -> String {
        var lines: [String] = []
        lines.append("Tokemon (\(scope.label))")

        let costSegment = report.capabilities.cost
            ? "Cost: \(UsageFormatting.formatCost(report.totalCost))"
            : "Cost: unavailable"
        let tokensSegment = "Tokens: \(UsageFormatting.formatShortTokens(report.totalTokens))"
        let requestsSegment = "Requests: \(UsageFormatting.formatCount(report.totalRequests))"

        var metricSegments = [costSegment, tokensSegment, requestsSegment]
        if let cacheHitRate {
            metricSegments.append("Cache hit: \(UsageFormatting.formatPercent(cacheHitRate))")
        }
        lines.append(metricSegments.joined(separator: " · "))

        let useCost = report.capabilities.cost && metric != .tokens
        let previewModels = Array(topModels.prefix(3))
        if !previewModels.isEmpty {
            lines.append("Top models:")
            for item in previewModels {
                let providerSuffix = item.provider.isEmpty ? "" : " (\(item.provider))"
                if useCost {
                    lines.append(
                        "- \(item.displayName)\(providerSuffix): \(item.formattedCost) (\(item.formattedSharePercent), \(item.formattedTokens))"
                    )
                } else if report.capabilities.cost {
                    lines.append(
                        "- \(item.displayName)\(providerSuffix): \(item.formattedTokens) (\(item.formattedSharePercent), \(item.formattedCost))"
                    )
                } else {
                    lines.append(
                        "- \(item.displayName)\(providerSuffix): \(item.formattedTokens) (\(item.formattedSharePercent))"
                    )
                }
            }
        }

        return lines.joined(separator: "\n")
    }
}
