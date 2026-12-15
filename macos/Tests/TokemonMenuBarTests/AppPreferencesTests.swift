import Foundation
import XCTest
@testable import TokemonMenuBar

final class AppPreferencesTests: XCTestCase {
    func testRoundTripsPreferencesThroughUserDefaults() {
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        let expected = AppPreferences(
            executablePath: "/usr/local/bin/tokemon",
            metric: .cost,
            scope: .month,
            refreshInterval: 30,
            providers: ["codex", "gemini"]
        )

        expected.save(to: defaults)

        XCTAssertEqual(AppPreferences.load(from: defaults), expected)
    }

    func testClampsRefreshIntervalToSafeBounds() {
        XCTAssertEqual(
            AppPreferences(refreshInterval: 1).refreshInterval,
            AppPreferences.minimumRefreshInterval
        )
        XCTAssertEqual(
            AppPreferences(refreshInterval: .greatestFiniteMagnitude).refreshInterval,
            AppPreferences.maximumRefreshInterval
        )
    }

    func testNormalizesProviderNamesWithoutChangingStableOrder() {
        XCTAssertEqual(
            AppPreferences.normalizedProviders([" codex ", "GEMINI", "codex", "", " gemini "]),
            ["codex", "GEMINI"]
        )
    }

    func testSaveNormalizesMutatedProviderNames() {
        var preferences = AppPreferences()
        preferences.providers = [" codex ", "", "CODEX", " gemini "]
        let defaults = UserDefaults(suiteName: #function)!

        preferences.save(to: defaults)

        XCTAssertEqual(AppPreferences.load(from: defaults).providers, ["codex", "gemini"])
    }

    func testDefaultsForDisplayStyleMonochromeAndBudget() {
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        let loaded = AppPreferences.load(from: defaults)

        XCTAssertEqual(loaded.displayStyle, .iconAndText)
        XCTAssertFalse(loaded.monochrome)
        XCTAssertNil(loaded.budgetThresholdUSD)
    }

    func testRoundTripsDisplayStyleMonochromeAndBudgetThroughUserDefaults() {
        for style in MenuBarDisplayStyle.allCases {
            let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
            let expected = AppPreferences(
                executablePath: "/usr/local/bin/tokemon",
                metric: .combined,
                scope: .week,
                refreshInterval: 45,
                providers: ["anthropic"],
                displayStyle: style,
                monochrome: true,
                budgetThresholdUSD: 75.5
            )

            expected.save(to: defaults)

            XCTAssertEqual(AppPreferences.load(from: defaults), expected)
        }
    }

    func testSanitizesInvalidBudgetThresholds() {
        XCTAssertNil(AppPreferences(budgetThresholdUSD: nil).budgetThresholdUSD)
        XCTAssertNil(AppPreferences(budgetThresholdUSD: 0).budgetThresholdUSD)
        XCTAssertNil(AppPreferences(budgetThresholdUSD: -25).budgetThresholdUSD)
        XCTAssertNil(AppPreferences(budgetThresholdUSD: .nan).budgetThresholdUSD)
        XCTAssertNil(AppPreferences(budgetThresholdUSD: .infinity).budgetThresholdUSD)
        XCTAssertNil(AppPreferences(budgetThresholdUSD: -.infinity).budgetThresholdUSD)
        XCTAssertEqual(AppPreferences(budgetThresholdUSD: 12.5).budgetThresholdUSD, 12.5)

        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        var prefs = AppPreferences(budgetThresholdUSD: 50)
        prefs.save(to: defaults)
        XCTAssertEqual(AppPreferences.load(from: defaults).budgetThresholdUSD, 50)

        prefs.budgetThresholdUSD = -10
        prefs.save(to: defaults)
        XCTAssertNil(AppPreferences.load(from: defaults).budgetThresholdUSD)
    }

    func testParsesBudgetThresholdInputStrings() {
        XCTAssertEqual(AppPreferences.parseBudgetThreshold("50"), 50)
        XCTAssertEqual(AppPreferences.parseBudgetThreshold(" $42.75 "), 42.75)
        XCTAssertEqual(AppPreferences.parseBudgetThreshold("1,250.50"), 1250.5)
        XCTAssertNil(AppPreferences.parseBudgetThreshold(""))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("   "))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("0"))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("-5"))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("not-a-number"))
    }

    func testUnknownStoredDisplayStyleFallsBackToIconAndText() {
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        defaults.set("unknown-style", forKey: "tokemonMenuBar.displayStyle")

        let loaded = AppPreferences.load(from: defaults)
        XCTAssertEqual(loaded.displayStyle, .iconAndText)
    }
}
