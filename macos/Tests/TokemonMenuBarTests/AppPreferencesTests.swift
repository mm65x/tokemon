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
        XCTAssertNil(loaded.dailyBudgetUSD)
        XCTAssertNil(loaded.weeklyBudgetUSD)
        XCTAssertNil(loaded.monthlyBudgetUSD)
    }

    func testRoundTripsDisplayStyleMonochromeAndScopedBudgetsThroughUserDefaults() {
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
                dailyBudgetUSD: 25.0,
                weeklyBudgetUSD: 75.5,
                monthlyBudgetUSD: 250.0
            )

            expected.save(to: defaults)

            let loaded = AppPreferences.load(from: defaults)
            XCTAssertEqual(loaded, expected)
            XCTAssertEqual(loaded.budgetThreshold(for: .today), 25.0)
            XCTAssertEqual(loaded.budgetThreshold(for: .week), 75.5)
            XCTAssertEqual(loaded.budgetThreshold(for: .month), 250.0)
            XCTAssertNil(loaded.budgetThreshold(for: .allTime))
        }
    }

    func testMigratesLegacyBudgetKeyToDailyBudgetAndClearsOnSave() {
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        defaults.set(40.0, forKey: "tokemonMenuBar.budgetThresholdUSD")

        let loaded = AppPreferences.load(from: defaults)
        XCTAssertEqual(loaded.dailyBudgetUSD, 40.0)
        XCTAssertNil(loaded.weeklyBudgetUSD)
        XCTAssertNil(loaded.monthlyBudgetUSD)

        var cleared = loaded
        cleared.dailyBudgetUSD = nil
        cleared.save(to: defaults)

        let reloaded = AppPreferences.load(from: defaults)
        XCTAssertNil(reloaded.dailyBudgetUSD)
    }

    func testSanitizesInvalidBudgetThresholds() {
        XCTAssertNil(AppPreferences(dailyBudgetUSD: nil).dailyBudgetUSD)
        XCTAssertNil(AppPreferences(dailyBudgetUSD: 0).dailyBudgetUSD)
        XCTAssertNil(AppPreferences(dailyBudgetUSD: -25).dailyBudgetUSD)
        XCTAssertNil(AppPreferences(dailyBudgetUSD: .nan).dailyBudgetUSD)
        XCTAssertNil(AppPreferences(dailyBudgetUSD: .infinity).dailyBudgetUSD)
        XCTAssertNil(AppPreferences(dailyBudgetUSD: -.infinity).dailyBudgetUSD)
        XCTAssertEqual(AppPreferences(dailyBudgetUSD: 12.5).dailyBudgetUSD, 12.5)
        XCTAssertEqual(AppPreferences(weeklyBudgetUSD: 50).weeklyBudgetUSD, 50)
        XCTAssertEqual(AppPreferences(monthlyBudgetUSD: 200).monthlyBudgetUSD, 200)

        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        var prefs = AppPreferences(dailyBudgetUSD: 50, weeklyBudgetUSD: 150, monthlyBudgetUSD: 500)
        prefs.save(to: defaults)
        XCTAssertEqual(AppPreferences.load(from: defaults).dailyBudgetUSD, 50)
        XCTAssertEqual(AppPreferences.load(from: defaults).weeklyBudgetUSD, 150)
        XCTAssertEqual(AppPreferences.load(from: defaults).monthlyBudgetUSD, 500)

        prefs.dailyBudgetUSD = -10
        prefs.weeklyBudgetUSD = 0
        prefs.monthlyBudgetUSD = .nan
        prefs.save(to: defaults)
        let reloaded = AppPreferences.load(from: defaults)
        XCTAssertNil(reloaded.dailyBudgetUSD)
        XCTAssertNil(reloaded.weeklyBudgetUSD)
        XCTAssertNil(reloaded.monthlyBudgetUSD)
    }

    func testParsesAndValidatesBudgetThresholdInputStrings() {
        XCTAssertEqual(AppPreferences.parseBudgetThreshold("50"), 50)
        XCTAssertEqual(AppPreferences.parseBudgetThreshold(" $42.75 "), 42.75)
        XCTAssertEqual(AppPreferences.parseBudgetThreshold("1,250.50"), 1250.5)
        XCTAssertNil(AppPreferences.parseBudgetThreshold(""))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("   "))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("0"))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("-5"))
        XCTAssertNil(AppPreferences.parseBudgetThreshold("not-a-number"))

        XCTAssertTrue(AppPreferences.isValidBudgetInput(""))
        XCTAssertTrue(AppPreferences.isValidBudgetInput("   "))
        XCTAssertTrue(AppPreferences.isValidBudgetInput("50"))
        XCTAssertTrue(AppPreferences.isValidBudgetInput("$12.50"))
        XCTAssertTrue(AppPreferences.isValidBudgetInput("0.001"))
        XCTAssertFalse(AppPreferences.isValidBudgetInput("0"))
        XCTAssertFalse(AppPreferences.isValidBudgetInput("-5"))
        XCTAssertFalse(AppPreferences.isValidBudgetInput("abc"))
    }

    func testFormatsBudgetInputsWithoutRoundingSubCentValuesToZero() {
        XCTAssertEqual(AppPreferences.formatBudgetInput(nil), "")
        XCTAssertEqual(AppPreferences.formatBudgetInput(0), "")
        XCTAssertEqual(AppPreferences.formatBudgetInput(-5), "")
        XCTAssertEqual(AppPreferences.formatBudgetInput(50), "50")
        XCTAssertEqual(AppPreferences.formatBudgetInput(75.5), "75.50")
        XCTAssertEqual(AppPreferences.formatBudgetInput(0.001), "0.001")
        XCTAssertEqual(AppPreferences.formatBudgetInput(0.0042), "0.0042")
        XCTAssertEqual(AppPreferences.formatBudgetInput(0.015), "0.015")
    }

    func testTrimsExecutablePathOnInitSanitizedAndSave() {
        let prefs = AppPreferences(executablePath: "  /usr/local/bin/tokemon \n")
        XCTAssertEqual(prefs.executablePath, "/usr/local/bin/tokemon")

        var mutated = prefs
        mutated.executablePath = "\t /opt/homebrew/bin/tokemon  "
        XCTAssertEqual(mutated.sanitized().executablePath, "/opt/homebrew/bin/tokemon")

        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        mutated.save(to: defaults)
        XCTAssertEqual(AppPreferences.load(from: defaults).executablePath, "/opt/homebrew/bin/tokemon")
    }

    func testUnknownStoredDisplayStyleFallsBackToIconAndText() {
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        defaults.set("unknown-style", forKey: "tokemonMenuBar.displayStyle")

        let loaded = AppPreferences.load(from: defaults)
        XCTAssertEqual(loaded.displayStyle, .iconAndText)
    }
}
