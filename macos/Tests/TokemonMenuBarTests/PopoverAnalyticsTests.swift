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
}
