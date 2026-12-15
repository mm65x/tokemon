import Foundation

public enum MenuBarDisplayStyle: String, CaseIterable, Identifiable, Codable, Sendable {
    case text
    case iconAndText
    case compact
    case badge
    case trafficLight

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .text: "Text"
        case .iconAndText: "Icon & Text"
        case .compact: "Compact"
        case .badge: "Badge"
        case .trafficLight: "Traffic Light"
        }
    }
}

public struct AppPreferences: Equatable, Sendable {
    public static let minimumRefreshInterval: TimeInterval = 5
    public static let maximumRefreshInterval: TimeInterval = 86_400

    public var executablePath: String
    public var metric: StatusMetric
    public var scope: StatusScopeSelection
    public var refreshInterval: TimeInterval
    public var providers: [String]
    public var displayStyle: MenuBarDisplayStyle
    public var monochrome: Bool
    public var dailyBudgetUSD: Double?
    public var weeklyBudgetUSD: Double?
    public var monthlyBudgetUSD: Double?

    public init(
        executablePath: String = "",
        metric: StatusMetric = .combined,
        scope: StatusScopeSelection = .today,
        refreshInterval: TimeInterval = 60,
        providers: [String] = [],
        displayStyle: MenuBarDisplayStyle = .iconAndText,
        monochrome: Bool = false,
        dailyBudgetUSD: Double? = nil,
        weeklyBudgetUSD: Double? = nil,
        monthlyBudgetUSD: Double? = nil
    ) {
        self.executablePath = Self.trimmedExecutablePath(executablePath)
        self.metric = metric
        self.scope = scope
        self.refreshInterval = Self.clampedRefreshInterval(refreshInterval)
        self.providers = Self.normalizedProviders(providers)
        self.displayStyle = displayStyle
        self.monochrome = monochrome
        self.dailyBudgetUSD = Self.sanitizedBudgetThreshold(dailyBudgetUSD)
        self.weeklyBudgetUSD = Self.sanitizedBudgetThreshold(weeklyBudgetUSD)
        self.monthlyBudgetUSD = Self.sanitizedBudgetThreshold(monthlyBudgetUSD)
    }

    public func budgetThreshold(for scope: StatusScopeSelection) -> Double? {
        switch scope {
        case .today:
            Self.sanitizedBudgetThreshold(dailyBudgetUSD)
        case .week:
            Self.sanitizedBudgetThreshold(weeklyBudgetUSD)
        case .month:
            Self.sanitizedBudgetThreshold(monthlyBudgetUSD)
        case .allTime:
            nil
        }
    }

    public func sanitized() -> AppPreferences {
        AppPreferences(
            executablePath: executablePath,
            metric: metric,
            scope: scope,
            refreshInterval: refreshInterval,
            providers: providers,
            displayStyle: displayStyle,
            monochrome: monochrome,
            dailyBudgetUSD: dailyBudgetUSD,
            weeklyBudgetUSD: weeklyBudgetUSD,
            monthlyBudgetUSD: monthlyBudgetUSD
        )
    }

    public static func load(from defaults: UserDefaults = .standard) -> AppPreferences {
        let storedDaily = readDouble(from: defaults, key: Keys.dailyBudgetUSD)
        let storedWeekly = readDouble(from: defaults, key: Keys.weeklyBudgetUSD)
        let storedMonthly = readDouble(from: defaults, key: Keys.monthlyBudgetUSD)

        let hasScopedBudget = defaults.object(forKey: Keys.dailyBudgetUSD) != nil
            || defaults.object(forKey: Keys.weeklyBudgetUSD) != nil
            || defaults.object(forKey: Keys.monthlyBudgetUSD) != nil
        let resolvedDaily: Double? = hasScopedBudget
            ? storedDaily
            : readDouble(from: defaults, key: Keys.legacyBudgetThresholdUSD)

        return AppPreferences(
            executablePath: defaults.string(forKey: Keys.executablePath) ?? "",
            metric: StatusMetric(rawValue: defaults.string(forKey: Keys.metric) ?? "") ?? .combined,
            scope: StatusScopeSelection(rawValue: defaults.string(forKey: Keys.scope) ?? "") ?? .today,
            refreshInterval: defaults.double(forKey: Keys.refreshInterval).nonZeroOr(60),
            providers: defaults.stringArray(forKey: Keys.providers) ?? [],
            displayStyle: MenuBarDisplayStyle(
                rawValue: defaults.string(forKey: Keys.displayStyle) ?? ""
            ) ?? .iconAndText,
            monochrome: defaults.bool(forKey: Keys.monochrome),
            dailyBudgetUSD: resolvedDaily,
            weeklyBudgetUSD: storedWeekly,
            monthlyBudgetUSD: storedMonthly
        )
    }

    public func save(to defaults: UserDefaults = .standard) {
        defaults.set(Self.trimmedExecutablePath(executablePath), forKey: Keys.executablePath)
        defaults.set(metric.rawValue, forKey: Keys.metric)
        defaults.set(scope.rawValue, forKey: Keys.scope)
        defaults.set(Self.clampedRefreshInterval(refreshInterval), forKey: Keys.refreshInterval)
        defaults.set(Self.normalizedProviders(providers), forKey: Keys.providers)
        defaults.set(displayStyle.rawValue, forKey: Keys.displayStyle)
        defaults.set(monochrome, forKey: Keys.monochrome)
        Self.writeBudget(dailyBudgetUSD, to: defaults, key: Keys.dailyBudgetUSD)
        Self.writeBudget(weeklyBudgetUSD, to: defaults, key: Keys.weeklyBudgetUSD)
        Self.writeBudget(monthlyBudgetUSD, to: defaults, key: Keys.monthlyBudgetUSD)
        defaults.removeObject(forKey: Keys.legacyBudgetThresholdUSD)
    }

    public static func sanitizedBudgetThreshold(_ value: Double?) -> Double? {
        guard let value, value.isFinite, value > 0 else { return nil }
        return value
    }

    public static func parseBudgetThreshold(_ text: String) -> Double? {
        let trimmed = text
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "$", with: "")
            .replacingOccurrences(of: ",", with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let value = Double(trimmed) else { return nil }
        return sanitizedBudgetThreshold(value)
    }

    public static func isValidBudgetInput(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            return true
        }
        return parseBudgetThreshold(trimmed) != nil
    }

    public static func formatBudgetInput(_ threshold: Double?) -> String {
        guard let threshold = sanitizedBudgetThreshold(threshold) else {
            return ""
        }
        if threshold < 0.01 {
            let formatted = String(format: "%.6f", locale: posixLocale, threshold)
            let trimmed = stripTrailingDecimalZeros(formatted)
            return trimmed.isEmpty ? "0.000001" : trimmed
        }
        if threshold.rounded() == threshold, threshold < 1e15 {
            return String(format: "%.0f", locale: posixLocale, threshold)
        }
        let twoDecimal = String(format: "%.2f", locale: posixLocale, threshold)
        if let reparsed = Double(twoDecimal), abs(reparsed - threshold) < 1e-9 {
            return twoDecimal
        }
        return stripTrailingDecimalZeros(String(format: "%.4f", locale: posixLocale, threshold))
    }

    public static func normalizedProviders(_ providers: [String]) -> [String] {
        var seen = Set<String>()
        return providers.compactMap { provider in
            let trimmed = provider.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, seen.insert(trimmed.lowercased()).inserted else { return nil }
            return trimmed
        }
    }

    private static let posixLocale = Locale(identifier: "en_US_POSIX")

    private static func trimmedExecutablePath(_ path: String) -> String {
        path.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func readDouble(from defaults: UserDefaults, key: String) -> Double? {
        defaults.object(forKey: key) as? Double
            ?? (defaults.object(forKey: key) as? NSNumber)?.doubleValue
    }

    private static func writeBudget(_ value: Double?, to defaults: UserDefaults, key: String) {
        if let sanitized = sanitizedBudgetThreshold(value) {
            defaults.set(sanitized, forKey: key)
        } else {
            defaults.removeObject(forKey: key)
        }
    }

    private static func stripTrailingDecimalZeros(_ text: String) -> String {
        guard text.contains(".") else { return text }
        var result = text
        while result.last == "0" {
            result.removeLast()
        }
        if result.last == "." {
            result.removeLast()
        }
        return result
    }

    private static func clampedRefreshInterval(_ interval: TimeInterval) -> TimeInterval {
        min(max(interval, minimumRefreshInterval), maximumRefreshInterval)
    }

    private enum Keys {
        static let executablePath = "tokemonMenuBar.executablePath"
        static let metric = "tokemonMenuBar.metric"
        static let scope = "tokemonMenuBar.scope"
        static let refreshInterval = "tokemonMenuBar.refreshInterval"
        static let providers = "tokemonMenuBar.providers"
        static let displayStyle = "tokemonMenuBar.displayStyle"
        static let monochrome = "tokemonMenuBar.monochrome"
        static let legacyBudgetThresholdUSD = "tokemonMenuBar.budgetThresholdUSD"
        static let dailyBudgetUSD = "tokemonMenuBar.dailyBudgetUSD"
        static let weeklyBudgetUSD = "tokemonMenuBar.weeklyBudgetUSD"
        static let monthlyBudgetUSD = "tokemonMenuBar.monthlyBudgetUSD"
    }
}

private extension TimeInterval {
    func nonZeroOr(_ fallback: TimeInterval) -> TimeInterval {
        self > 0 ? self : fallback
    }
}
