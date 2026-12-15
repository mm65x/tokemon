import Combine
import Foundation

public enum StatusLoadState: Equatable, Sendable {
    case idle
    case loading
    case loaded
    case failed(String)
}

private enum RefreshOutcome: Sendable {
    case success(StatusCommandResult)
    case failure(String)
}

private final class TaskBag: @unchecked Sendable {
    private let lock = NSLock()
    private var refreshTask: Task<Void, Never>?
    private var timerTask: Task<Void, Never>?

    var hasRefreshTask: Bool {
        lock.lock()
        defer { lock.unlock() }
        return refreshTask != nil
    }

    var hasTimerTask: Bool {
        lock.lock()
        defer { lock.unlock() }
        return timerTask != nil
    }

    func setRefreshTask(_ task: Task<Void, Never>?) {
        lock.lock()
        refreshTask = task
        lock.unlock()
    }

    func cancelRefreshTask() {
        lock.lock()
        let task = refreshTask
        refreshTask = nil
        lock.unlock()
        task?.cancel()
    }

    func setTimerTask(_ task: Task<Void, Never>?) {
        lock.lock()
        timerTask = task
        lock.unlock()
    }

    func cancelTimerTask() {
        lock.lock()
        let task = timerTask
        timerTask = nil
        lock.unlock()
        task?.cancel()
    }

    func cancelAll() {
        lock.lock()
        let refresh = refreshTask
        let timer = timerTask
        refreshTask = nil
        timerTask = nil
        lock.unlock()
        refresh?.cancel()
        timer?.cancel()
    }
}

@MainActor
public final class AppModel: ObservableObject {
    @Published public private(set) var report: StatusReport?
    @Published public private(set) var loadedScope: StatusScopeSelection?
    @Published public private(set) var state: StatusLoadState = .idle
    @Published public private(set) var lastRefresh: Date?
    @Published public private(set) var labelContent: MenuBarLabelContent
    @Published public private(set) var analytics: PopoverAnalytics?
    @Published public var preferences: AppPreferences {
        didSet {
            recomputeDerivedState()
        }
    }

    private let defaults: UserDefaults
    private let runnerOverride: (any StatusRunning)?
    private let clock: @Sendable () -> Date
    private let tasks = TaskBag()
    private var refreshGeneration: UInt64 = 0

    public init(
        preferences: AppPreferences = .load(),
        defaults: UserDefaults = .standard,
        runner: (any StatusRunning)? = nil,
        clock: @escaping @Sendable () -> Date = { Date() }
    ) {
        let sanitized = preferences.sanitized()
        self.preferences = sanitized
        self.defaults = defaults
        self.runnerOverride = runner
        self.clock = clock
        self.labelContent = MenuBarLabelFormatter.format(
            report: nil,
            state: .idle,
            preferences: sanitized,
            effectiveScope: sanitized.scope
        )
        self.analytics = nil
    }

    deinit {
        tasks.cancelAll()
    }

    public var displayScope: StatusScopeSelection {
        loadedScope ?? preferences.scope
    }

    public func start() {
        guard !tasks.hasTimerTask else { return }

        refresh()
        startTimerLoop()
    }

    public func stop() {
        refreshGeneration &+= 1
        tasks.cancelAll()
    }

    public func refresh(force: Bool = false) {
        if force {
            refreshGeneration &+= 1
            tasks.cancelRefreshTask()
        }
        guard !tasks.hasRefreshTask else { return }

        refreshGeneration &+= 1
        let generation = refreshGeneration
        let requestedScope = preferences.scope

        state = .loading
        recomputeDerivedState()

        let preferences = preferences
        let runnerOverride = runnerOverride
        let now = clock()
        let task = Task { [weak self] in
            let outcome = await Task.detached(priority: .utility) {
                Self.loadStatus(
                    preferences: preferences,
                    runnerOverride: runnerOverride,
                    now: now
                )
            }.value

            guard !Task.isCancelled else { return }
            self?.finishRefresh(
                outcome,
                refreshedAt: now,
                requestedScope: requestedScope,
                generation: generation
            )
        }
        tasks.setRefreshTask(task)
    }

    public func apply(_ preferences: AppPreferences) {
        let sanitized = preferences.sanitized()
        let previous = self.preferences
        self.preferences = sanitized
        sanitized.save(to: defaults)

        if sanitized.refreshInterval != previous.refreshInterval {
            restartTimer()
        }

        let queryChanged = sanitized.executablePath != previous.executablePath
            || sanitized.scope != previous.scope
            || sanitized.providers != previous.providers
        let shouldRecover: Bool
        if report == nil {
            shouldRecover = true
        } else if case .failed = state {
            shouldRecover = true
        } else {
            shouldRecover = false
        }

        if queryChanged {
            refresh(force: true)
        } else if shouldRecover {
            refresh()
        }
    }

    public var headlineValue: String {
        guard let report else {
            return state == .loading ? "Loading…" : "No usage data"
        }
        return MenuBarLabelFormatter.headlineText(for: report, metric: preferences.metric)
    }

    public var isEmpty: Bool {
        report?.state == "empty"
    }

    public var statusMessage: String? {
        if case let .failed(message) = state { return message }
        return nil
    }

    public var updatedLabel: String {
        guard let lastRefresh else { return "Not refreshed yet" }
        return Self.formatDate(lastRefresh)
    }

    public var providerLabel: String {
        guard let report else { return "No providers" }
        let count = report.providers.count
        return "\(count) provider\(count == 1 ? "" : "s")"
    }

    public func resolvedExecutableURL() -> URL? {
        Self.resolveExecutable(path: preferences.executablePath)
    }

    public func dashboardExecutableURL() -> URL? {
        resolvedExecutableURL()
    }

    nonisolated public static func resolveExecutable(
        path: String,
        fileManager: FileManager = .default,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> URL? {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        let expandedPath = trimmed.replacingOccurrences(of: "~", with: NSHomeDirectory(), options: [.anchored])
        if expandedPath.contains("/") {
            if let url = isExecutable(expandedPath, fileManager: fileManager) {
                return url
            }
        }

        let executableName: String
        if expandedPath.isEmpty {
            executableName = "tokemon"
        } else if expandedPath.contains("/") {
            executableName = URL(fileURLWithPath: expandedPath).lastPathComponent
        } else {
            executableName = expandedPath
        }
        let searchPath = environment["PATH"] ?? "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"
        for directory in searchPath.split(separator: ":") {
            let candidate = URL(fileURLWithPath: String(directory)).appendingPathComponent(executableName)
            if fileManager.isExecutableFile(atPath: candidate.path) {
                return candidate
            }
        }
        return nil
    }

    private func startTimerLoop() {
        let timer = Task { [weak self] in
            while !Task.isCancelled {
                let interval = self?.preferences.refreshInterval ?? AppPreferences.minimumRefreshInterval
                let nanoseconds = UInt64(max(interval, AppPreferences.minimumRefreshInterval) * 1_000_000_000)
                do {
                    try await Task.sleep(nanoseconds: nanoseconds)
                } catch {
                    return
                }
                guard !Task.isCancelled else { return }
                self?.refresh()
            }
        }
        tasks.setTimerTask(timer)
    }

    private func restartTimer() {
        guard tasks.hasTimerTask else { return }
        tasks.cancelTimerTask()
        startTimerLoop()
    }

    private func finishRefresh(
        _ outcome: RefreshOutcome,
        refreshedAt: Date,
        requestedScope: StatusScopeSelection,
        generation: UInt64
    ) {
        guard refreshGeneration == generation else { return }
        tasks.setRefreshTask(nil)
        switch outcome {
        case let .success(result):
            report = result.report
            loadedScope = requestedScope
            state = .loaded
            lastRefresh = refreshedAt
        case let .failure(message):
            state = .failed(message)
        }
        recomputeDerivedState()
    }

    private func recomputeDerivedState() {
        let effectiveScope = displayScope
        let nextLabel = MenuBarLabelFormatter.format(
            report: report,
            state: state,
            preferences: preferences,
            effectiveScope: effectiveScope
        )
        if labelContent != nextLabel {
            labelContent = nextLabel
        }

        let nextAnalytics = report.map {
            PopoverAnalytics.build(
                from: $0,
                scope: effectiveScope,
                metric: preferences.metric,
                budgetThresholdUSD: preferences.budgetThreshold(for: effectiveScope)
            )
        }
        if analytics != nextAnalytics {
            analytics = nextAnalytics
        }
    }

    nonisolated private static func loadStatus(
        preferences: AppPreferences,
        runnerOverride: (any StatusRunning)?,
        now: Date
    ) -> RefreshOutcome {
        do {
            let runner: any StatusRunning
            if let runnerOverride {
                runner = runnerOverride
            } else if let executableURL = resolveExecutable(path: preferences.executablePath) {
                runner = StatusRunner(executableURL: executableURL)
            } else {
                return .failure(executableError(path: preferences.executablePath))
            }

            let result = try runner.runOffline(
                arguments: StatusQuery(scope: preferences.scope, providers: preferences.providers).arguments(now: now)
            )
            return .success(result)
        } catch {
            return .failure(error.localizedDescription)
        }
    }

    nonisolated private static func isExecutable(_ path: String, fileManager: FileManager) -> URL? {
        guard !path.isEmpty, fileManager.isExecutableFile(atPath: path) else { return nil }
        return URL(fileURLWithPath: path)
    }

    nonisolated private static func executableError(path: String) -> String {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        let expandedPath = trimmed.replacingOccurrences(of: "~", with: NSHomeDirectory(), options: [.anchored])
        guard !expandedPath.isEmpty else {
            return "Could not find tokemon on PATH. Set its executable path in Preferences."
        }
        let fileManager = FileManager.default
        if !fileManager.fileExists(atPath: expandedPath) {
            return "The configured tokemon executable was not found. Update its path in Preferences."
        }
        return "The configured tokemon path is not executable. Update its path in Preferences."
    }

    private static let updatedDateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateStyle = .short
        formatter.timeStyle = .short
        return formatter
    }()

    private static func formatDate(_ date: Date) -> String {
        updatedDateFormatter.string(from: date)
    }
}
