import Foundation
import XCTest
@testable import TokemonMenuBar

final class PopoverAnalyticsTests: XCTestCase {
    func testTopModelsAggregatesAcrossSummariesSortsByCostAndCapsAtFive() {
        let day1 = PeriodSummary(
            date: "2026-08-10",
            label: "Aug 10",
            models: [
                ModelUsage(model: "model-a", provider: "anthropic", inputTokens: 1000, outputTokens: 500, costUSD: 20.0, requestCount: 5),
                ModelUsage(model: "model-b", provider: "openai", inputTokens: 2000, outputTokens: 500, costUSD: 15.0, requestCount: 4),
                ModelUsage(model: "model-c", provider: "gemini", inputTokens: 1000, outputTokens: 1000, costUSD: 10.0, requestCount: 3),
                ModelUsage(model: "model-d", provider: "openai", inputTokens: 500, outputTokens: 500, costUSD: 5.0, requestCount: 2),
                ModelUsage(model: "model-e", provider: "anthropic", inputTokens: 300, outputTokens: 200, costUSD: 3.0, requestCount: 1),
                ModelUsage(model: "model-f", provider: "gemini", inputTokens: 100, outputTokens: 100, costUSD: 1.0, requestCount: 1),
            ],
            totalInput: 4900,
            totalOutput: 2800,
            totalCost: 54.0,
            totalRequests: 16
        )
        let day2 = PeriodSummary(
            date: "2026-08-11",
            label: "Aug 11",
            models: [
                ModelUsage(model: "model-b", provider: "openai", inputTokens: 3000, outputTokens: 1000, costUSD: 25.0, requestCount: 6),
                ModelUsage(model: "model-a", provider: "anthropic", inputTokens: 500, outputTokens: 500, costUSD: 10.0, requestCount: 2),
            ],
            totalInput: 3500,
            totalOutput: 1500,
            totalCost: 35.0,
            totalRequests: 8
        )

        let top = PopoverAnalytics.computeTopModels(from: [day1, day2], costAvailable: true)

        XCTAssertEqual(top.count, 5)
        XCTAssertEqual(top.map(\.displayName), ["model-b", "model-a", "model-c", "model-d", "model-e"])
        XCTAssertEqual(top[0].cost, 40.0, accuracy: 0.0001)
        XCTAssertEqual(top[0].tokens, 6500)
        XCTAssertEqual(top[0].formattedCost, "$40.00")
        XCTAssertEqual(top[0].formattedTokens, "6.5K")
        XCTAssertEqual(top[0].share, 40.0 / 89.0, accuracy: 0.0001)
        XCTAssertEqual(top[1].cost, 30.0, accuracy: 0.0001)
        XCTAssertEqual(top[1].tokens, 2500)
    }

    func testTopModelsFallsBackToTokensWhenCostIsUnavailable() {
        let summary = PeriodSummary(
            date: "2026-08-11",
            label: "Aug 11",
            models: [
                ModelUsage(model: "small-tokens", provider: "openai", inputTokens: 100, outputTokens: 100, costUSD: 50.0),
                ModelUsage(
                    model: "large-tokens",
                    provider: "anthropic",
                    inputTokens: 400,
                    outputTokens: 200,
                    cacheReadTokens: 300,
                    cacheCreationTokens: 50,
                    thinkingTokens: 50,
                    costUSD: 1.0
                ),
            ]
        )

        let top = PopoverAnalytics.computeTopModels(from: [summary], costAvailable: false)

        XCTAssertEqual(top.map(\.displayName), ["large-tokens", "small-tokens"])
        XCTAssertEqual(top[0].tokens, 1000)
        XCTAssertEqual(top[0].share, 1000.0 / 1200.0, accuracy: 0.0001)
        XCTAssertEqual(top[1].tokens, 200)
        XCTAssertEqual(top[1].share, 200.0 / 1200.0, accuracy: 0.0001)
    }

    func testTopModelsFallsBackToRawModelWhenDisplayNameIsEmpty() {
        let summary = PeriodSummary(
            date: "2026-08-11",
            label: "Aug 11",
            models: [
                ModelUsage(model: "  ", rawModel: "vertexai.gemini-2.5-pro", provider: "gemini", inputTokens: 500, costUSD: 2.0),
            ]
        )

        let top = PopoverAnalytics.computeTopModels(from: [summary], costAvailable: true)

        XCTAssertEqual(top.first?.displayName, "vertexai.gemini-2.5-pro")
    }

    func testCacheHitRateComputesFormulaAcrossSummariesAndReturnsNilForZeroDenominator() {
        let empty = PeriodSummary(date: "2026-08-10", label: "Aug 10", models: [], totalInput: 0)
        XCTAssertNil(PopoverAnalytics.computeCacheHitRate(from: [empty]))
        XCTAssertNil(PopoverAnalytics.computeCacheHitRate(from: []))

        let s1 = PeriodSummary(
            date: "2026-08-10",
            label: "Aug 10",
            models: [
                ModelUsage(
                    model: "m1",
                    provider: "anthropic",
                    inputTokens: 200,
                    outputTokens: 999,
                    cacheReadTokens: 600,
                    cacheCreationTokens: 200
                ),
            ]
        )
        let s2 = PeriodSummary(
            date: "2026-08-11",
            label: "Aug 11",
            models: [
                ModelUsage(
                    model: "m2",
                    provider: "anthropic",
                    inputTokens: 100,
                    outputTokens: 500,
                    cacheReadTokens: 900,
                    cacheCreationTokens: 0
                ),
            ]
        )

        // cacheRead = 1500, denominator = (200 + 100) + 1500 + 200 = 2000 => 0.75
        let rate = PopoverAnalytics.computeCacheHitRate(from: [s1, s2])
        XCTAssertNotNil(rate)
        XCTAssertEqual(rate ?? -1, 0.75, accuracy: 0.0001)
    }

    func testTrendPointsNormalizesHeightsAndCapsAtLastFourteenBuckets() {
        let summaries = (1...20).map { day in
            PeriodSummary(
                date: String(format: "2026-08-%02d", day),
                label: "Aug \(day)",
                models: [],
                totalInput: UInt64(day * 100),
                totalOutput: 0,
                totalThinking: 0,
                totalCost: Double(day) * 2.0,
                totalRequests: UInt64(day)
            )
        }

        let points = PopoverAnalytics.computeTrendPoints(from: summaries, costAvailable: true)

        XCTAssertEqual(points.count, 14)
        XCTAssertEqual(points.first?.date, "2026-08-07")
        XCTAssertEqual(points.last?.date, "2026-08-20")
        XCTAssertEqual(points.last?.normalizedHeight ?? -1, 1.0, accuracy: 0.0001)
        XCTAssertEqual(points.first?.normalizedHeight ?? -1, 14.0 / 40.0, accuracy: 0.0001)
        XCTAssertEqual(points.last?.formattedValue, "$40.00")

        let tokenPoints = PopoverAnalytics.computeTrendPoints(from: summaries, costAvailable: false)
        XCTAssertEqual(tokenPoints.count, 14)
        XCTAssertEqual(tokenPoints.last?.normalizedHeight ?? -1, 1.0, accuracy: 0.0001)
        XCTAssertEqual(tokenPoints.last?.formattedValue, "2.0K")

        let zeroSummaries = [
            PeriodSummary(date: "2026-08-01", label: "Aug 1", totalCost: 0),
            PeriodSummary(date: "2026-08-02", label: "Aug 2", totalCost: 0),
        ]
        let zeroPoints = PopoverAnalytics.computeTrendPoints(from: zeroSummaries, costAvailable: true)
        XCTAssertEqual(zeroPoints.map(\.normalizedHeight), [0.0, 0.0])
    }

    func testBudgetProgressEvaluatesClampedFractionActualPercentAndSeverity() {
        let normal = PopoverAnalytics.computeBudgetProgress(
            spent: 30,
            budgetThresholdUSD: 100,
            costAvailable: true
        )
        XCTAssertEqual(normal?.fraction ?? -1, 0.3, accuracy: 0.0001)
        XCTAssertEqual(normal?.actualPercent ?? -1, 30.0, accuracy: 0.0001)
        XCTAssertEqual(normal?.severity, .normal)
        XCTAssertEqual(normal?.formattedLabel, "$30.00 / $100.00 (30%)")

        let warning = PopoverAnalytics.computeBudgetProgress(
            spent: 75,
            budgetThresholdUSD: 100,
            costAvailable: true
        )
        XCTAssertEqual(warning?.fraction ?? -1, 0.75, accuracy: 0.0001)
        XCTAssertEqual(warning?.severity, .warning)

        let overBudget = PopoverAnalytics.computeBudgetProgress(
            spent: 125,
            budgetThresholdUSD: 100,
            costAvailable: true
        )
        XCTAssertEqual(overBudget?.fraction ?? -1, 1.0, accuracy: 0.0001)
        XCTAssertEqual(overBudget?.actualPercent ?? -1, 125.0, accuracy: 0.0001)
        XCTAssertEqual(overBudget?.severity, .critical)
        XCTAssertEqual(overBudget?.formattedLabel, "$125.00 / $100.00 (125%)")

        XCTAssertNil(PopoverAnalytics.computeBudgetProgress(spent: 10, budgetThresholdUSD: nil, costAvailable: true))
        XCTAssertNil(PopoverAnalytics.computeBudgetProgress(spent: 10, budgetThresholdUSD: 0, costAvailable: true))
        XCTAssertNil(PopoverAnalytics.computeBudgetProgress(spent: 10, budgetThresholdUSD: 50, costAvailable: false))
    }

    func testCopySummaryTextIncludesScopeMetricsCacheHitAndTopThreeModels() {
        let summary = PeriodSummary(
            date: "2026-08-12",
            label: "Aug 12",
            models: [
                ModelUsage(model: "claude-sonnet-4", provider: "anthropic", inputTokens: 200_000, outputTokens: 100_000, cacheReadTokens: 600_000, cacheCreationTokens: 0, costUSD: 30.0, requestCount: 40),
                ModelUsage(model: "gpt-4.1", provider: "openai", inputTokens: 100_000, outputTokens: 50_000, cacheReadTokens: 100_000, cacheCreationTokens: 0, costUSD: 10.0, requestCount: 30),
                ModelUsage(model: "gemini-2.5-pro", provider: "gemini", inputTokens: 50_000, outputTokens: 25_000, cacheReadTokens: 0, cacheCreationTokens: 0, costUSD: 2.0, requestCount: 10),
                ModelUsage(model: "extra-model", provider: "local", inputTokens: 10_000, outputTokens: 5_000, cacheReadTokens: 0, cacheCreationTokens: 0, costUSD: 0.17, requestCount: 4),
            ],
            totalInput: 360_000,
            totalOutput: 180_000,
            totalCost: 42.17,
            totalRequests: 84
        )
        let report = StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-12T15:30:00Z",
            state: "populated",
            scope: StatusScope(frequency: "daily", since: "2026-08-12", until: "2026-08-12"),
            providers: ["anthropic", "openai", "gemini", "local"],
            summaries: [summary],
            totalCost: 42.17,
            totalTokens: 1_240_000,
            totalRequests: 84,
            capabilities: StatusCapabilities(cost: true)
        )

        let analytics = PopoverAnalytics.build(
            from: report,
            scope: .today,
            budgetThresholdUSD: 50
        )

        XCTAssertTrue(analytics.copySummaryText.contains("Tokemon (Today)"))
        XCTAssertTrue(analytics.copySummaryText.contains("Cost: $42.17"))
        XCTAssertTrue(analytics.copySummaryText.contains("Tokens: 1.2M"))
        XCTAssertTrue(analytics.copySummaryText.contains("Requests: 84"))
        XCTAssertTrue(analytics.copySummaryText.contains("Cache hit: 66%"))
        XCTAssertTrue(analytics.copySummaryText.contains("claude-sonnet-4 (anthropic)"))
        XCTAssertTrue(analytics.copySummaryText.contains("gpt-4.1 (openai)"))
        XCTAssertTrue(analytics.copySummaryText.contains("gemini-2.5-pro (gemini)"))
        XCTAssertFalse(analytics.copySummaryText.contains("extra-model"))
        XCTAssertEqual(analytics.budgetProgress?.severity, .warning)
    }

    func testCopySummaryTextHandlesUnavailableCostAndEmptySummaries() {
        let report = StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-12T15:30:00Z",
            state: "empty",
            scope: StatusScope(frequency: "monthly"),
            providers: [],
            summaries: [],
            totalCost: 0,
            totalTokens: 0,
            totalRequests: 0,
            capabilities: StatusCapabilities(cost: false)
        )

        let analytics = PopoverAnalytics.build(
            from: report,
            scope: .allTime,
            budgetThresholdUSD: 50
        )

        XCTAssertNil(analytics.cacheHitRate)
        XCTAssertNil(analytics.budgetProgress)
        XCTAssertTrue(analytics.topModels.isEmpty)
        XCTAssertTrue(analytics.trendPoints.isEmpty)
        XCTAssertTrue(analytics.copySummaryText.contains("Tokemon (All time)"))
        XCTAssertTrue(analytics.copySummaryText.contains("Cost: unavailable"))
        XCTAssertFalse(analytics.copySummaryText.contains("Cache hit:"))
        XCTAssertFalse(analytics.copySummaryText.contains("Top models:"))
    }

    func testTopModelsComparatorMaintainsStrictWeakOrderingOnCaseCollidingNames() {
        let collidingPairs: [(String, String)] = [
            ("a", "z"),
            ("A", "a"),
            ("a", "b"),
            ("A", "Z"),
            ("a", "A"),
        ]
        let permutations: [[(String, String)]] = [
            collidingPairs,
            collidingPairs.reversed(),
            [("a", "b"), ("a", "z"), ("A", "Z"), ("A", "a"), ("a", "A")],
            [("A", "Z"), ("a", "A"), ("a", "z"), ("a", "b"), ("A", "a")],
        ]

        let expectedIds = permutations.map { pairs -> [String] in
            let models = pairs.map { name, provider in
                ModelUsage(model: name, provider: provider, inputTokens: 100, costUSD: 1.0)
            }
            let summary = PeriodSummary(date: "2026-08-12", label: "Aug 12", models: models)
            return PopoverAnalytics.computeTopModels(from: [summary], costAvailable: true, limit: 10).map(\.id)
        }

        XCTAssertEqual(expectedIds[0], ["a::A", "Z::A", "A::a", "b::a", "z::a"])
        for ids in expectedIds.dropFirst() {
            XCTAssertEqual(ids, expectedIds[0])
        }
    }

    func testTokensMetricRanksModelsComputesSharesAndPlotsTrendByTokensEvenWhenCostIsAvailable() {
        let day1 = PeriodSummary(
            date: "2026-08-10",
            label: "Aug 10",
            models: [
                ModelUsage(model: "expensive-small", provider: "anthropic", inputTokens: 100, outputTokens: 100, costUSD: 50.0),
                ModelUsage(model: "cheap-huge", provider: "openai", inputTokens: 800, outputTokens: 200, costUSD: 1.0),
            ],
            totalInput: 900,
            totalOutput: 300,
            totalCost: 51.0,
            totalRequests: 10
        )
        let day2 = PeriodSummary(
            date: "2026-08-11",
            label: "Aug 11",
            models: [
                ModelUsage(model: "cheap-huge", provider: "openai", inputTokens: 2000, outputTokens: 1000, costUSD: 2.0),
            ],
            totalInput: 2000,
            totalOutput: 1000,
            totalCost: 2.0,
            totalRequests: 5
        )
        let report = StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-11T15:00:00Z",
            state: "populated",
            scope: StatusScope(frequency: "daily", since: "2026-08-10", until: "2026-08-11"),
            providers: ["anthropic", "openai"],
            summaries: [day1, day2],
            totalCost: 53.0,
            totalTokens: 4_200,
            totalRequests: 15,
            capabilities: StatusCapabilities(cost: true)
        )

        let tokenAnalytics = PopoverAnalytics.build(
            from: report,
            scope: .week,
            metric: .tokens,
            budgetThresholdUSD: 100
        )
        XCTAssertTrue(tokenAnalytics.costAvailable)
        XCTAssertFalse(tokenAnalytics.usesCostPrimary)
        XCTAssertEqual(tokenAnalytics.topModels.map(\.displayName), ["cheap-huge", "expensive-small"])
        XCTAssertEqual(tokenAnalytics.topModels[0].share, 4000.0 / 4200.0, accuracy: 0.0001)
        XCTAssertEqual(tokenAnalytics.topModels[1].share, 200.0 / 4200.0, accuracy: 0.0001)

        // Day 2 has 3000 tokens vs Day 1's 1200 tokens, even though Day 1 cost $51 vs $2.
        XCTAssertEqual(tokenAnalytics.trendPoints.count, 2)
        XCTAssertEqual(tokenAnalytics.trendPoints[0].normalizedHeight, 1200.0 / 3000.0, accuracy: 0.0001)
        XCTAssertEqual(tokenAnalytics.trendPoints[0].formattedValue, "1.2K")
        XCTAssertEqual(tokenAnalytics.trendPoints[1].normalizedHeight, 1.0, accuracy: 0.0001)
        XCTAssertEqual(tokenAnalytics.trendPoints[1].formattedValue, "3.0K")

        let costAnalytics = PopoverAnalytics.build(
            from: report,
            scope: .week,
            metric: .cost,
            budgetThresholdUSD: 100
        )
        XCTAssertTrue(costAnalytics.usesCostPrimary)
        XCTAssertEqual(costAnalytics.topModels.map(\.displayName), ["expensive-small", "cheap-huge"])
        XCTAssertEqual(costAnalytics.trendPoints[0].normalizedHeight, 1.0, accuracy: 0.0001)
        XCTAssertEqual(costAnalytics.trendPoints[0].formattedValue, "$51.00")
    }

    func testUsageFormattingHandlesNegativesSubCentValuesAndCompactBoundaries() {
        XCTAssertEqual(UsageFormatting.formatCost(-5.0), "$0.00")
        XCTAssertEqual(UsageFormatting.formatCost(.nan), "$0.00")
        XCTAssertEqual(UsageFormatting.formatCost(.infinity), "$0.00")
        XCTAssertEqual(UsageFormatting.formatCost(0.0), "$0.00")
        XCTAssertEqual(UsageFormatting.formatCost(0.0042), "$0.0042")
        XCTAssertEqual(UsageFormatting.formatCost(0.00999), "$0.01")
        XCTAssertEqual(UsageFormatting.formatCost(9.999), "$10.00")
        XCTAssertEqual(UsageFormatting.formatCost(999.6), "$999.60")

        XCTAssertEqual(UsageFormatting.formatCompactCost(-5.0), "$0")
        XCTAssertEqual(UsageFormatting.formatCompactCost(0.0), "$0")
        XCTAssertEqual(UsageFormatting.formatCompactCost(0.0042), "$0.0042")
        XCTAssertEqual(UsageFormatting.formatCompactCost(9.999), "$10")
        XCTAssertEqual(UsageFormatting.formatCompactCost(999.6), "$1.0K")
    }

    func testTrendPointsSortSummariesByDateAndFormatCompactLabels() {
        let unsorted = [
            PeriodSummary(date: "2026-08-12", label: "2026-08-12 to 2026-08-18", totalCost: 30),
            PeriodSummary(date: "2026-08-10", label: "2026-08-10 to 2026-08-16", totalCost: 10),
            PeriodSummary(date: "2026-08-11", label: "2026-08-11", totalCost: 20),
        ]
        let dailyPoints = PopoverAnalytics.computeTrendPoints(from: unsorted, costAvailable: true)
        XCTAssertEqual(dailyPoints.map(\.date), ["2026-08-10", "2026-08-11", "2026-08-12"])
        XCTAssertEqual(dailyPoints.map(\.label), ["Aug 10", "Aug 11", "Aug 12"])

        let monthly = [
            PeriodSummary(date: "2026-08", label: "2026-08", totalCost: 120),
            PeriodSummary(date: "2026-01", label: "2026-01", totalCost: 40),
        ]
        let monthlyPoints = PopoverAnalytics.computeTrendPoints(from: monthly, costAvailable: true)
        XCTAssertEqual(monthlyPoints.map(\.date), ["2026-01", "2026-08"])
        XCTAssertEqual(monthlyPoints.map(\.label), ["Jan '26", "Aug '26"])
    }

    func testAllTimeScopeSuppressesBudgetProgressEvenWhenCostAndThresholdArePresent() {
        let report = StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-12T15:30:00Z",
            state: "populated",
            scope: StatusScope(frequency: "monthly"),
            providers: ["anthropic"],
            summaries: [],
            totalCost: 842.0,
            totalTokens: 10_000_000,
            totalRequests: 500,
            capabilities: StatusCapabilities(cost: true)
        )

        let analytics = PopoverAnalytics.build(
            from: report,
            scope: .allTime,
            budgetThresholdUSD: 50
        )
        XCTAssertNil(analytics.budgetProgress)
    }

    func testBudgetProgressLabelGuardsNonFiniteActualPercent() {
        let infinite = BudgetProgressSummary(
            spent: 10,
            limit: 50,
            fraction: 1.0,
            actualPercent: .infinity,
            severity: .critical
        )
        XCTAssertEqual(infinite.formattedLabel, "$10.00 / $50.00 (0%)")

        let nanSummary = BudgetProgressSummary(
            spent: 10,
            limit: 50,
            fraction: 0.0,
            actualPercent: .nan,
            severity: .normal
        )
        XCTAssertEqual(nanSummary.formattedLabel, "$10.00 / $50.00 (0%)")
    }
}
