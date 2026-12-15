import Foundation
import XCTest
@testable import TokemonMenuBar

final class MenuBarLabelFormatterTests: XCTestCase {
    func testFormatsAllFiveDisplayStylesWithPopulatedReport() {
        let report = makeReport(cost: 42.17, tokens: 1_200_000, costAvailable: true)

        let textContent = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .combined, displayStyle: .text)
        )
        XCTAssertEqual(textContent.text, "$42.17 · 1.2M")
        XCTAssertNil(textContent.systemImage)
        XCTAssertFalse(textContent.showsTrafficLight)
        XCTAssertFalse(textContent.showsBadgeStyle)

        let iconAndTextContent = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .combined, displayStyle: .iconAndText)
        )
        XCTAssertEqual(iconAndTextContent.text, "$42.17 · 1.2M")
        XCTAssertEqual(iconAndTextContent.systemImage, MenuBarLabelFormatter.defaultSymbolName)
        XCTAssertFalse(iconAndTextContent.showsTrafficLight)
        XCTAssertFalse(iconAndTextContent.showsBadgeStyle)

        let compactContent = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .combined, displayStyle: .compact)
        )
        XCTAssertEqual(compactContent.text, "$42")
        XCTAssertNil(compactContent.systemImage)
        XCTAssertFalse(compactContent.showsTrafficLight)
        XCTAssertFalse(compactContent.showsBadgeStyle)

        let badgeContent = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .combined, displayStyle: .badge)
        )
        XCTAssertEqual(badgeContent.text, "$42")
        XCTAssertEqual(badgeContent.systemImage, MenuBarLabelFormatter.defaultSymbolName)
        XCTAssertFalse(badgeContent.showsTrafficLight)
        XCTAssertTrue(badgeContent.showsBadgeStyle)

        let trafficLightContent = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .combined, displayStyle: .trafficLight)
        )
        XCTAssertEqual(trafficLightContent.text, "$42.17 · 1.2M")
        XCTAssertNil(trafficLightContent.systemImage)
        XCTAssertTrue(trafficLightContent.showsTrafficLight)
        XCTAssertFalse(trafficLightContent.showsBadgeStyle)
        XCTAssertEqual(trafficLightContent.indicatorTone, .normal)
    }

    func testFormatsMetricsAcrossHeadlineAndCompactModes() {
        let report = makeReport(cost: 42.17, tokens: 1_200_000, costAvailable: true)

        XCTAssertEqual(MenuBarLabelFormatter.headlineText(for: report, metric: .cost), "$42.17")
        XCTAssertEqual(MenuBarLabelFormatter.headlineText(for: report, metric: .tokens), "1.2M")
        XCTAssertEqual(MenuBarLabelFormatter.headlineText(for: report, metric: .combined), "$42.17 · 1.2M")

        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: report, metric: .cost), "$42")
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: report, metric: .tokens), "1.2M")
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: report, metric: .combined), "$42")

        let smallCostReport = makeReport(cost: 0.25, tokens: 850, costAvailable: true)
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: smallCostReport, metric: .cost), "$0.25")
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: smallCostReport, metric: .tokens), "850")

        let zeroCostReport = makeReport(cost: 0, tokens: 2_500_000_000, costAvailable: true)
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: zeroCostReport, metric: .cost), "$0")
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: zeroCostReport, metric: .tokens), "2.5B")

        let largeCostReport = makeReport(cost: 1_250, tokens: 12_400, costAvailable: true)
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: largeCostReport, metric: .cost), "$1.2K")
        XCTAssertEqual(MenuBarLabelFormatter.compactText(for: largeCostReport, metric: .tokens), "12.4K")
    }

    func testHandlesUnavailableCostCapabilityCleanly() {
        let report = makeReport(cost: 0, tokens: 1_200_000, costAvailable: false)

        let costHeadline = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .cost, displayStyle: .text, dailyBudgetUSD: 50)
        )
        XCTAssertEqual(costHeadline.text, "Cost unavailable")
        XCTAssertNil(costHeadline.severity)

        let combinedHeadline = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .combined, displayStyle: .iconAndText, dailyBudgetUSD: 50)
        )
        XCTAssertEqual(combinedHeadline.text, "1.2M · Cost N/A")
        XCTAssertNil(combinedHeadline.severity)

        let compactCost = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .cost, displayStyle: .compact)
        )
        XCTAssertEqual(compactCost.text, "N/A")

        let compactCombined = MenuBarLabelFormatter.format(
            report: report,
            state: .loaded,
            preferences: AppPreferences(metric: .combined, displayStyle: .compact)
        )
        XCTAssertEqual(compactCombined.text, "1.2M")
    }

    func testEvaluatesBudgetSeverityBoundaries() {
        let belowWarning = MenuBarLabelFormatter.format(
            report: makeReport(cost: 74.99, tokens: 1000, costAvailable: true),
            state: .loaded,
            preferences: AppPreferences(displayStyle: .trafficLight, dailyBudgetUSD: 100)
        )
        XCTAssertEqual(belowWarning.severity, .normal)
        XCTAssertEqual(belowWarning.indicatorTone, .normal)

        let atWarning = MenuBarLabelFormatter.format(
            report: makeReport(cost: 75.0, tokens: 1000, costAvailable: true),
            state: .loaded,
            preferences: AppPreferences(displayStyle: .trafficLight, dailyBudgetUSD: 100)
        )
        XCTAssertEqual(atWarning.severity, .warning)
        XCTAssertEqual(atWarning.indicatorTone, .warning)

        let atCritical = MenuBarLabelFormatter.format(
            report: makeReport(cost: 100.0, tokens: 1000, costAvailable: true),
            state: .loaded,
            preferences: AppPreferences(displayStyle: .trafficLight, dailyBudgetUSD: 100)
        )
        XCTAssertEqual(atCritical.severity, .critical)
        XCTAssertEqual(atCritical.indicatorTone, .critical)

        let overCritical = MenuBarLabelFormatter.format(
            report: makeReport(cost: 140.0, tokens: 1000, costAvailable: true),
            state: .loaded,
            preferences: AppPreferences(displayStyle: .trafficLight, dailyBudgetUSD: 100)
        )
        XCTAssertEqual(overCritical.severity, .critical)
        XCTAssertEqual(overCritical.indicatorTone, .critical)
    }

    func testAppliesPerScopeBudgetsAndSuppressesSeverityOnAllTime() {
        let report = makeReport(cost: 80.0, tokens: 1000, costAvailable: true)
        let basePrefs = AppPreferences(
            displayStyle: .trafficLight,
            dailyBudgetUSD: 50,
            weeklyBudgetUSD: 100,
            monthlyBudgetUSD: 500
        )

        var todayPrefs = basePrefs
        todayPrefs.scope = .today
        let todayLabel = MenuBarLabelFormatter.format(report: report, state: .loaded, preferences: todayPrefs)
        XCTAssertEqual(todayLabel.severity, .critical)
        XCTAssertEqual(todayLabel.indicatorTone, .critical)

        var weekPrefs = basePrefs
        weekPrefs.scope = .week
        let weekLabel = MenuBarLabelFormatter.format(report: report, state: .loaded, preferences: weekPrefs)
        XCTAssertEqual(weekLabel.severity, .warning)
        XCTAssertEqual(weekLabel.indicatorTone, .warning)

        var monthPrefs = basePrefs
        monthPrefs.scope = .month
        let monthLabel = MenuBarLabelFormatter.format(report: report, state: .loaded, preferences: monthPrefs)
        XCTAssertEqual(monthLabel.severity, .normal)
        XCTAssertEqual(monthLabel.indicatorTone, .normal)

        var allTimePrefs = basePrefs
        allTimePrefs.scope = .allTime
        let allTimeLabel = MenuBarLabelFormatter.format(report: report, state: .loaded, preferences: allTimePrefs)
        XCTAssertNil(allTimeLabel.severity)
        XCTAssertEqual(allTimeLabel.indicatorTone, .normal)
    }

    func testMonochromeModeOverridesIndicatorTone() {
        let content = MenuBarLabelFormatter.format(
            report: makeReport(cost: 120.0, tokens: 50_000, costAvailable: true),
            state: .loaded,
            preferences: AppPreferences(
                displayStyle: .trafficLight,
                monochrome: true,
                dailyBudgetUSD: 100
            )
        )

        XCTAssertTrue(content.isMonochrome)
        XCTAssertEqual(content.severity, .critical)
        XCTAssertEqual(content.indicatorTone, .monochrome)
    }

    func testRendererProducesRetinaImagesAndSetsIsTemplateAcrossAllStylesAndMonochromeModes() {
        let report = makeReport(cost: 120.0, tokens: 1_200_000, costAvailable: true)

        for monochrome in [false, true] {
            for style in MenuBarDisplayStyle.allCases {
                let prefs = AppPreferences(
                    metric: .combined,
                    scope: .today,
                    displayStyle: style,
                    monochrome: monochrome,
                    dailyBudgetUSD: 100
                )
                let content = MenuBarLabelFormatter.format(report: report, state: .loaded, preferences: prefs)
                let image = MenuBarLabelRenderer.renderedImage(for: content)

                switch style {
                case .text, .compact:
                    XCTAssertNil(image, "Style \(style) should not render an image")
                    XCTAssertNil(MenuBarLabelRenderer.renderIndicatorImage(for: content))
                    XCTAssertNil(MenuBarLabelRenderer.renderBadgeImage(for: content))
                case .iconAndText, .trafficLight:
                    let indicator = MenuBarLabelRenderer.renderIndicatorImage(for: content)
                    XCTAssertNotNil(indicator, "Style \(style) should render an indicator image")
                    XCTAssertNil(MenuBarLabelRenderer.renderBadgeImage(for: content))
                    XCTAssertEqual(indicator?.isTemplate, monochrome, "Style \(style) isTemplate mismatch")
                    XCTAssertGreaterThan(indicator?.size.width ?? 0, 0)
                    XCTAssertGreaterThan(indicator?.size.height ?? 0, 0)
                    XCTAssertNotNil(indicator?.cgImage(forProposedRect: nil, context: nil, hints: nil))
                case .badge:
                    let badge = MenuBarLabelRenderer.renderBadgeImage(for: content)
                    XCTAssertNotNil(badge, "Badge style should render a capsule NSImage")
                    XCTAssertNil(MenuBarLabelRenderer.renderIndicatorImage(for: content))
                    XCTAssertEqual(badge?.isTemplate, monochrome, "Badge isTemplate mismatch")
                    XCTAssertGreaterThan(badge?.size.width ?? 0, 20)
                    XCTAssertLessThanOrEqual(badge?.size.height ?? 99, 20)
                    XCTAssertNotNil(badge?.cgImage(forProposedRect: nil, context: nil, hints: nil))
                }
            }
        }
    }

    func testHandlesLoadingAndIdleStatesWithoutReport() {
        let loadingDefault = MenuBarLabelFormatter.format(
            report: nil,
            state: .loading,
            preferences: AppPreferences(displayStyle: .iconAndText)
        )
        XCTAssertEqual(loadingDefault.text, "Loading…")
        XCTAssertEqual(loadingDefault.systemImage, MenuBarLabelFormatter.defaultSymbolName)
        XCTAssertEqual(loadingDefault.indicatorTone, .neutral)

        let loadingCompact = MenuBarLabelFormatter.format(
            report: nil,
            state: .loading,
            preferences: AppPreferences(displayStyle: .compact)
        )
        XCTAssertEqual(loadingCompact.text, "…")

        let idleBadge = MenuBarLabelFormatter.format(
            report: nil,
            state: .idle,
            preferences: AppPreferences(displayStyle: .badge)
        )
        XCTAssertEqual(idleBadge.text, "Tokemon")
        XCTAssertTrue(idleBadge.showsBadgeStyle)
        XCTAssertEqual(idleBadge.indicatorTone, .neutral)
    }

    private func makeReport(
        cost: Double,
        tokens: UInt64,
        costAvailable: Bool,
        state: String = "populated"
    ) -> StatusReport {
        StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-12T15:30:00Z",
            state: state,
            scope: StatusScope(frequency: "daily", since: "2026-08-12", until: "2026-08-12"),
            providers: ["anthropic"],
            summaries: [],
            totalCost: cost,
            totalTokens: tokens,
            totalRequests: 10,
            capabilities: StatusCapabilities(cost: costAvailable)
        )
    }
}
