import Foundation
import XCTest
@testable import TokemonMenuBar

@MainActor
final class AppModelTests: XCTestCase {
    func testRefreshPublishesTheReportAndUsesSelectedScope() async throws {
        let runner = RecordingRunner(result: StatusCommandResult(report: report, stderr: ""))
        let fixedDate = ISO8601DateFormatter().date(from: "2026-08-12T15:30:00Z")!
        let model = AppModel(
            preferences: AppPreferences(metric: .combined, scope: .week, providers: [" codex ", "gemini"]),
            runner: runner,
            clock: { fixedDate }
        )

        model.refresh()
        try await waitUntil { model.state == .loaded }

        XCTAssertEqual(model.report, report)
        XCTAssertEqual(model.loadedScope, .week)
        XCTAssertEqual(model.displayScope, .week)
        XCTAssertEqual(model.labelContent.text, "$0.25 · 15")
        XCTAssertEqual(model.headlineValue, "$0.25 · 15")
        XCTAssertEqual(
            runner.arguments,
            [
                "--frequency", "daily", "--since", "2026-08-10", "--until", "2026-08-12",
                "--provider", "codex", "--provider", "gemini"
            ]
        )

        runner.fail(with: "temporary status failure")
        try await Task.sleep(nanoseconds: 20_000_000)
        model.refresh()
        try await waitUntil {
            if case .failed = model.state { return true }
            return false
        }
        XCTAssertEqual(model.report, report)
        XCTAssertEqual(model.statusMessage, "temporary status failure")
    }

    func testCostMetricExplainsWhenPricingIsUnavailable() async throws {
        let unavailableReport = StatusReport(
            schemaVersion: 1,
            generatedAt: report.generatedAt,
            state: "populated",
            scope: report.scope,
            providers: report.providers,
            summaries: report.summaries,
            totalCost: 0,
            totalTokens: report.totalTokens,
            totalRequests: report.totalRequests,
            capabilities: StatusCapabilities(
                cost: false,
                dateFilters: true,
                providerFilters: true,
                periodicSummaries: true,
                sessionView: true
            )
        )
        let runner = RecordingRunner(result: StatusCommandResult(report: unavailableReport, stderr: ""))
        let model = AppModel(
            preferences: AppPreferences(metric: .cost),
            runner: runner
        )

        model.refresh()
        try await waitUntil { model.state == .loaded }

        XCTAssertEqual(model.labelContent.text, "Cost unavailable")
        XCTAssertEqual(model.headlineValue, "Cost unavailable")
    }

    func testMissingExecutableProducesAnActionableError() async throws {
        let model = AppModel(preferences: AppPreferences(executablePath: "/does/not/exist"))

        model.refresh()
        try await waitUntil {
            if case .failed = model.state { return true }
            return false
        }

        XCTAssertEqual(
            model.statusMessage,
            "The configured tokemon executable was not found. Update its path in Preferences."
        )
    }

    func testNonExecutablePathGetsADistinctError() async throws {
        let model = AppModel(preferences: AppPreferences(executablePath: "/etc/hosts"))

        model.refresh()
        try await waitUntil {
            if case .failed = model.state { return true }
            return false
        }

        XCTAssertEqual(
            model.statusMessage,
            "The configured tokemon path is not executable. Update its path in Preferences."
        )
    }

    func testApplyPresentationOnlyChangesUpdatesCachedAnalyticsWithoutRedundantRefresh() async throws {
        let runner = RecordingRunner(result: StatusCommandResult(report: report, stderr: ""))
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        let fixedDate = ISO8601DateFormatter().date(from: "2026-08-12T15:30:00Z")!
        let model = AppModel(
            preferences: AppPreferences(metric: .combined, scope: .today),
            defaults: defaults,
            runner: runner,
            clock: { fixedDate }
        )

        model.refresh()
        try await waitUntil { model.state == .loaded }
        XCTAssertEqual(runner.invocationCount, 1)

        var updated = model.preferences
        updated.displayStyle = .trafficLight
        updated.monochrome = true
        updated.dailyBudgetUSD = 0.25
        updated.metric = .cost
        model.apply(updated)

        XCTAssertEqual(runner.invocationCount, 1)
        XCTAssertEqual(model.labelContent.style, .trafficLight)
        XCTAssertEqual(model.labelContent.severity, .critical)
        XCTAssertEqual(model.labelContent.indicatorTone, .monochrome)
        XCTAssertEqual(model.analytics?.budgetProgress?.severity, .critical)

        updated.scope = .month
        model.apply(updated)
        try await waitUntil { runner.invocationCount == 2 && model.state == .loaded }
        XCTAssertEqual(
            runner.arguments,
            ["--frequency", "daily", "--since", "2026-08-01", "--until", "2026-08-12"]
        )
        XCTAssertEqual(model.loadedScope, .month)
        XCTAssertEqual(model.displayScope, .month)
    }

    func testApplyChangingRefreshIntervalAndScopeDoesNotDoubleSpawnSubprocess() async throws {
        let runner = RecordingRunner(result: StatusCommandResult(report: report, stderr: ""))
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        let fixedDate = ISO8601DateFormatter().date(from: "2026-08-12T15:30:00Z")!
        let model = AppModel(
            preferences: AppPreferences(metric: .combined, scope: .today, refreshInterval: 60),
            defaults: defaults,
            runner: runner,
            clock: { fixedDate }
        )
        defer { model.stop() }

        model.start()
        try await waitUntil { model.state == .loaded }
        XCTAssertEqual(runner.invocationCount, 1)

        var intervalOnly = model.preferences
        intervalOnly.refreshInterval = 120
        model.apply(intervalOnly)
        try await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertEqual(runner.invocationCount, 1)

        var intervalAndScope = model.preferences
        intervalAndScope.refreshInterval = 180
        intervalAndScope.scope = .week
        model.apply(intervalAndScope)
        try await waitUntil { model.state == .loaded && model.loadedScope == .week }
        try await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertEqual(runner.invocationCount, 2)
    }

    func testFailedScopeSwitchPreservesLoadedScopeInAnalyticsAndCopySummary() async throws {
        let runner = RecordingRunner(result: StatusCommandResult(report: report, stderr: ""))
        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        let model = AppModel(
            preferences: AppPreferences(metric: .combined, scope: .today, dailyBudgetUSD: 1.0, monthlyBudgetUSD: 100.0),
            defaults: defaults,
            runner: runner
        )

        model.refresh()
        try await waitUntil { model.state == .loaded }
        XCTAssertEqual(model.loadedScope, .today)
        XCTAssertEqual(model.displayScope, .today)
        XCTAssertTrue(model.analytics?.copySummaryText.contains("Tokemon (Today)") == true)
        XCTAssertEqual(model.analytics?.budgetProgress?.limit, 1.0)

        runner.fail(with: "month fetch failed")
        var switched = model.preferences
        switched.scope = .month
        model.apply(switched)

        try await waitUntil {
            if case .failed = model.state { return true }
            return false
        }

        XCTAssertEqual(model.preferences.scope, .month)
        XCTAssertEqual(model.loadedScope, .today)
        XCTAssertEqual(model.displayScope, .today)
        XCTAssertTrue(model.analytics?.copySummaryText.contains("Tokemon (Today)") == true)
        XCTAssertFalse(model.analytics?.copySummaryText.contains("Tokemon (This month)") == true)
        XCTAssertEqual(model.analytics?.budgetProgress?.limit, 1.0)
    }

    func testStaleRefreshResultIsDiscardedWhenNewerForceRefreshCompletesFirst() async throws {
        let todayReport = StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-12T15:30:00Z",
            state: "populated",
            scope: StatusScope(frequency: "daily", since: "2026-08-12", until: "2026-08-12"),
            providers: ["anthropic"],
            summaries: [],
            totalCost: 1.0,
            totalTokens: 100,
            totalRequests: 1,
            capabilities: StatusCapabilities(cost: true)
        )
        let monthReport = StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-12T15:30:00Z",
            state: "populated",
            scope: StatusScope(frequency: "daily", since: "2026-08-01", until: "2026-08-12"),
            providers: ["anthropic"],
            summaries: [],
            totalCost: 99.0,
            totalTokens: 99_000,
            totalRequests: 99,
            capabilities: StatusCapabilities(cost: true)
        )

        let gate = DispatchSemaphore(value: 0)
        let runner = SequencedRunner { invocation, _ in
            if invocation == 1 {
                _ = gate.wait(timeout: .now() + 2)
                return StatusCommandResult(report: todayReport, stderr: "")
            }
            return StatusCommandResult(report: monthReport, stderr: "")
        }

        let defaults = UserDefaults(suiteName: "TokemonMenuBarTests-\(UUID().uuidString)")!
        let model = AppModel(
            preferences: AppPreferences(metric: .cost, scope: .today),
            defaults: defaults,
            runner: runner
        )

        model.refresh()
        try await waitUntil { runner.invocationCount == 1 }

        var switched = model.preferences
        switched.scope = .month
        model.apply(switched)

        try await waitUntil { model.state == .loaded && model.loadedScope == .month }
        XCTAssertEqual(model.report?.totalCost, 99.0)

        // Unblock the older Today refresh and confirm it does not overwrite Month.
        gate.signal()
        try await Task.sleep(nanoseconds: 80_000_000)

        XCTAssertEqual(model.loadedScope, .month)
        XCTAssertEqual(model.report?.totalCost, 99.0)
        XCTAssertEqual(model.labelContent.text, "$99.00")
    }

    private func waitUntil(
        timeout: TimeInterval = 2,
        condition: @escaping @MainActor () -> Bool
    ) async throws {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() { return }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTFail("Condition was not met before timeout")
    }

    private var report: StatusReport {
        StatusReport(
            schemaVersion: 1,
            generatedAt: "2026-08-12T15:30:00Z",
            state: "populated",
            scope: StatusScope(frequency: "weekly", since: "2026-08-10", until: "2026-08-12"),
            providers: ["local"],
            summaries: [],
            totalCost: 0.25,
            totalTokens: 15,
            totalRequests: 1,
            capabilities: StatusCapabilities(
                cost: true,
                dateFilters: true,
                providerFilters: true,
                periodicSummaries: true,
                sessionView: true
            )
        )
    }
}

private final class RecordingRunner: StatusRunning, @unchecked Sendable {
    private let lock = NSLock()
    private let result: StatusCommandResult
    private var recordedArguments: [String] = []
    private var count: Int = 0
    private var failureMessage: String?

    init(result: StatusCommandResult) {
        self.result = result
    }

    var arguments: [String] {
        lock.lock()
        defer { lock.unlock() }
        return recordedArguments
    }

    var invocationCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return count
    }

    func fail(with message: String) {
        lock.lock()
        failureMessage = message
        lock.unlock()
    }

    func runOffline(arguments: [String]) throws -> StatusCommandResult {
        lock.lock()
        recordedArguments = arguments
        count += 1
        let failure = failureMessage
        lock.unlock()
        if let failure {
            throw NSError(domain: "StatusRunnerTests", code: 1, userInfo: [NSLocalizedDescriptionKey: failure])
        }
        return result
    }
}

private final class SequencedRunner: StatusRunning, @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    private let handler: @Sendable (Int, [String]) throws -> StatusCommandResult

    init(handler: @escaping @Sendable (Int, [String]) throws -> StatusCommandResult) {
        self.handler = handler
    }

    var invocationCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return count
    }

    func runOffline(arguments: [String]) throws -> StatusCommandResult {
        lock.lock()
        count += 1
        let invocation = count
        lock.unlock()
        return try handler(invocation, arguments)
    }
}
