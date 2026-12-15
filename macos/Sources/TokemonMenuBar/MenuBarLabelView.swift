import SwiftUI

public enum MenuBarIndicatorTone: String, Equatable, Sendable {
    case neutral
    case normal
    case warning
    case critical
    case monochrome
}

public struct MenuBarLabelContent: Equatable, Sendable {
    public let style: MenuBarDisplayStyle
    public let text: String
    public let systemImage: String?
    public let showsTrafficLight: Bool
    public let showsBadgeStyle: Bool
    public let severity: BudgetSeverity?
    public let indicatorTone: MenuBarIndicatorTone
    public let isMonochrome: Bool

    public init(
        style: MenuBarDisplayStyle,
        text: String,
        systemImage: String?,
        showsTrafficLight: Bool,
        showsBadgeStyle: Bool,
        severity: BudgetSeverity?,
        indicatorTone: MenuBarIndicatorTone,
        isMonochrome: Bool
    ) {
        self.style = style
        self.text = text
        self.systemImage = systemImage
        self.showsTrafficLight = showsTrafficLight
        self.showsBadgeStyle = showsBadgeStyle
        self.severity = severity
        self.indicatorTone = indicatorTone
        self.isMonochrome = isMonochrome
    }
}

public enum MenuBarLabelFormatter {
    public static let defaultSymbolName = "gauge"

    public static func format(
        report: StatusReport?,
        state: StatusLoadState,
        preferences: AppPreferences
    ) -> MenuBarLabelContent {
        let style = preferences.displayStyle
        let monochrome = preferences.monochrome

        let severity: BudgetSeverity?
        if let report,
           report.capabilities.cost,
           let limit = AppPreferences.sanitizedBudgetThreshold(preferences.budgetThresholdUSD)
        {
            severity = BudgetSeverity.evaluate(spent: report.totalCost, limit: limit)
        } else {
            severity = nil
        }

        let indicatorTone: MenuBarIndicatorTone
        if monochrome {
            indicatorTone = .monochrome
        } else if let severity {
            switch severity {
            case .normal: indicatorTone = .normal
            case .warning: indicatorTone = .warning
            case .critical: indicatorTone = .critical
            }
        } else if let report, report.state != "empty" {
            indicatorTone = .normal
        } else {
            indicatorTone = .neutral
        }

        let isCompactStyle = (style == .compact || style == .badge)
        let text: String
        if let report {
            text = isCompactStyle
                ? compactText(for: report, metric: preferences.metric)
                : headlineText(for: report, metric: preferences.metric)
        } else if state == .loading {
            text = isCompactStyle ? "…" : "Loading…"
        } else {
            text = "Tokemon"
        }

        let systemImage: String?
        switch style {
        case .iconAndText, .badge:
            systemImage = defaultSymbolName
        case .text, .compact, .trafficLight:
            systemImage = nil
        }

        return MenuBarLabelContent(
            style: style,
            text: text,
            systemImage: systemImage,
            showsTrafficLight: style == .trafficLight,
            showsBadgeStyle: style == .badge,
            severity: severity,
            indicatorTone: indicatorTone,
            isMonochrome: monochrome
        )
    }

    public static func headlineText(for report: StatusReport, metric: StatusMetric) -> String {
        switch metric {
        case .cost:
            return report.capabilities.cost
                ? UsageFormatting.formatCost(report.totalCost)
                : "Cost unavailable"
        case .tokens:
            return UsageFormatting.formatShortTokens(report.totalTokens)
        case .combined:
            let tokens = UsageFormatting.formatShortTokens(report.totalTokens)
            if report.capabilities.cost {
                return "\(UsageFormatting.formatCost(report.totalCost)) · \(tokens)"
            }
            return "\(tokens) · Cost N/A"
        }
    }

    public static func compactText(for report: StatusReport, metric: StatusMetric) -> String {
        switch metric {
        case .cost:
            return report.capabilities.cost
                ? UsageFormatting.formatCompactCost(report.totalCost)
                : "N/A"
        case .tokens:
            return UsageFormatting.formatShortTokens(report.totalTokens)
        case .combined:
            return report.capabilities.cost
                ? UsageFormatting.formatCompactCost(report.totalCost)
                : UsageFormatting.formatShortTokens(report.totalTokens)
        }
    }
}

struct MenuBarLabelView: View {
    let content: MenuBarLabelContent

    var body: some View {
        HStack(spacing: 4) {
            if content.showsTrafficLight {
                Image(systemName: "circle.fill")
                    .font(.system(size: 8))
                    .symbolRenderingMode(content.isMonochrome ? .monochrome : .palette)
                    .foregroundStyle(trafficLightColor)
            }

            if let systemImage = content.systemImage {
                Image(systemName: systemImage)
                    .symbolRenderingMode(.monochrome)
                    .foregroundStyle(iconColor)
            }

            if content.showsBadgeStyle {
                Text(content.text)
                    .font(.system(size: 11, weight: .medium).monospacedDigit())
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(
                        Capsule(style: .continuous)
                            .fill(badgeBackgroundColor)
                    )
                    .overlay(
                        Capsule(style: .continuous)
                            .strokeBorder(badgeBorderColor, lineWidth: 0.5)
                    )
            } else {
                Text(content.text)
                    .monospacedDigit()
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("Tokemon \(content.text)")
    }

    private var trafficLightColor: Color {
        switch content.indicatorTone {
        case .monochrome: .primary
        case .neutral: .secondary
        case .normal: .green
        case .warning: .orange
        case .critical: .red
        }
    }

    private var iconColor: Color {
        if content.isMonochrome {
            return .primary
        }
        switch content.severity {
        case .critical: return .red
        case .warning: return .orange
        case .normal, .none: return .primary
        }
    }

    private var badgeBackgroundColor: Color {
        if content.isMonochrome {
            return Color.primary.opacity(0.12)
        }
        switch content.severity {
        case .critical: return Color.red.opacity(0.22)
        case .warning: return Color.orange.opacity(0.22)
        case .normal, .none: return Color.primary.opacity(0.12)
        }
    }

    private var badgeBorderColor: Color {
        if content.isMonochrome {
            return Color.primary.opacity(0.25)
        }
        switch content.severity {
        case .critical: return Color.red.opacity(0.55)
        case .warning: return Color.orange.opacity(0.55)
        case .normal, .none: return Color.primary.opacity(0.22)
        }
    }
}
