import AppKit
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
        preferences: AppPreferences,
        effectiveScope: StatusScopeSelection? = nil
    ) -> MenuBarLabelContent {
        let style = preferences.displayStyle
        let monochrome = preferences.monochrome
        let scope = effectiveScope ?? preferences.scope

        let severity: BudgetSeverity?
        if let report,
           report.capabilities.cost,
           let limit = preferences.budgetThreshold(for: scope)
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

public enum MenuBarLabelRenderer {
    public static func renderedImage(for content: MenuBarLabelContent) -> NSImage? {
        if content.showsBadgeStyle {
            return renderBadgeImage(for: content)
        }
        return renderIndicatorImage(for: content)
    }

    public static func renderIndicatorImage(for content: MenuBarLabelContent) -> NSImage? {
        if content.showsTrafficLight {
            return renderTrafficLightImage(for: content)
        }
        guard !content.showsBadgeStyle, let symbolName = content.systemImage else {
            return nil
        }
        return renderSymbolImage(symbolName: symbolName, content: content)
    }

    public static func renderBadgeImage(for content: MenuBarLabelContent) -> NSImage? {
        guard content.showsBadgeStyle else { return nil }

        let font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .medium)
        let textAttributes: [NSAttributedString.Key: Any] = [.font: font]
        let measuredText = (content.text as NSString).size(withAttributes: textAttributes)

        let iconConfig = NSImage.SymbolConfiguration(pointSize: 10.5, weight: .medium)
        let baseSymbol = content.systemImage.flatMap {
            NSImage(systemSymbolName: $0, accessibilityDescription: nil)?
                .withSymbolConfiguration(iconConfig)
        }

        let horizontalPadding: CGFloat = 6
        let iconSpacing: CGFloat = 3.5
        let iconSize = baseSymbol?.size ?? .zero
        let iconTotalWidth: CGFloat = iconSize.width > 0 ? iconSize.width + iconSpacing : 0
        let width = max(24, ceil(horizontalPadding * 2 + iconTotalWidth + measuredText.width))
        let height: CGFloat = 17
        let imageSize = NSSize(width: width, height: height)

        let image = NSImage(size: imageSize, flipped: false) { rect in
            let pillRect = rect.insetBy(dx: 0.5, dy: 0.5)
            let radius = pillRect.height / 2
            let capsule = NSBezierPath(roundedRect: pillRect, xRadius: radius, yRadius: radius)

            badgeBackgroundColor(for: content).setFill()
            capsule.fill()

            badgeBorderColor(for: content).setStroke()
            capsule.lineWidth = 0.75
            capsule.stroke()

            var cursorX = horizontalPadding
            if let symbolName = content.systemImage {
                let tintedConfig = iconConfig.applying(
                    NSImage.SymbolConfiguration(paletteColors: [iconColor(for: content)])
                )
                if let symbol = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
                    .withSymbolConfiguration(tintedConfig)
                {
                    let drawSize = symbol.size
                    let symbolRect = NSRect(
                        x: cursorX,
                        y: (rect.height - drawSize.height) / 2,
                        width: drawSize.width,
                        height: drawSize.height
                    )
                    symbol.draw(in: symbolRect, from: .zero, operation: .sourceOver, fraction: 1.0)
                    cursorX += drawSize.width + iconSpacing
                }
            }

            let drawAttributes: [NSAttributedString.Key: Any] = [
                .font: font,
                .foregroundColor: badgeTextColor(for: content),
            ]
            let textRect = NSRect(
                x: cursorX,
                y: (rect.height - measuredText.height) / 2,
                width: ceil(measuredText.width),
                height: ceil(measuredText.height)
            )
            (content.text as NSString).draw(in: textRect, withAttributes: drawAttributes)
            return true
        }
        image.isTemplate = content.isMonochrome
        return image
    }

    private static func renderTrafficLightImage(for content: MenuBarLabelContent) -> NSImage {
        let size = NSSize(width: 10, height: 14)
        let dotDiameter: CGFloat = 8
        let image = NSImage(size: size, flipped: false) { rect in
            let dotRect = NSRect(
                x: (rect.width - dotDiameter) / 2,
                y: (rect.height - dotDiameter) / 2,
                width: dotDiameter,
                height: dotDiameter
            )
            trafficLightColor(for: content).setFill()
            NSBezierPath(ovalIn: dotRect).fill()
            return true
        }
        image.isTemplate = content.isMonochrome
        return image
    }

    private static func renderSymbolImage(symbolName: String, content: MenuBarLabelContent) -> NSImage? {
        let pointConfig = NSImage.SymbolConfiguration(pointSize: 13, weight: .regular)
        guard let measuredSymbol = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(pointConfig)
        else {
            return nil
        }

        let symbolSize = measuredSymbol.size
        let canvasSize = NSSize(
            width: max(14, ceil(symbolSize.width)),
            height: max(14, ceil(symbolSize.height))
        )

        let image = NSImage(size: canvasSize, flipped: false) { rect in
            let tintedConfig = pointConfig.applying(
                NSImage.SymbolConfiguration(paletteColors: [iconColor(for: content)])
            )
            guard let symbol = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
                .withSymbolConfiguration(tintedConfig)
            else {
                return false
            }
            let drawSize = symbol.size
            let drawRect = NSRect(
                x: (rect.width - drawSize.width) / 2,
                y: (rect.height - drawSize.height) / 2,
                width: drawSize.width,
                height: drawSize.height
            )
            symbol.draw(in: drawRect, from: .zero, operation: .sourceOver, fraction: 1.0)
            return true
        }
        image.isTemplate = content.isMonochrome
        return image
    }

    private static func trafficLightColor(for content: MenuBarLabelContent) -> NSColor {
        switch content.indicatorTone {
        case .monochrome: .black
        case .neutral: .secondaryLabelColor
        case .normal: .systemGreen
        case .warning: .systemOrange
        case .critical: .systemRed
        }
    }

    private static func iconColor(for content: MenuBarLabelContent) -> NSColor {
        if content.isMonochrome {
            return .black
        }
        switch content.severity {
        case .critical: return .systemRed
        case .warning: return .systemOrange
        case .normal, .none: return .labelColor
        }
    }

    private static func badgeTextColor(for content: MenuBarLabelContent) -> NSColor {
        content.isMonochrome ? .black : .labelColor
    }

    private static func badgeBackgroundColor(for content: MenuBarLabelContent) -> NSColor {
        if content.isMonochrome {
            return NSColor.black.withAlphaComponent(0.14)
        }
        switch content.severity {
        case .critical: return NSColor.systemRed.withAlphaComponent(0.24)
        case .warning: return NSColor.systemOrange.withAlphaComponent(0.24)
        case .normal, .none: return NSColor.labelColor.withAlphaComponent(0.13)
        }
    }

    private static func badgeBorderColor(for content: MenuBarLabelContent) -> NSColor {
        if content.isMonochrome {
            return NSColor.black.withAlphaComponent(0.32)
        }
        switch content.severity {
        case .critical: return NSColor.systemRed.withAlphaComponent(0.65)
        case .warning: return NSColor.systemOrange.withAlphaComponent(0.65)
        case .normal, .none: return NSColor.labelColor.withAlphaComponent(0.26)
        }
    }
}

struct MenuBarLabelView: View {
    let content: MenuBarLabelContent

    var body: some View {
        Group {
            if content.showsBadgeStyle, let badgeImage = MenuBarLabelRenderer.renderBadgeImage(for: content) {
                Image(nsImage: badgeImage)
                    .renderingMode(badgeImage.isTemplate ? .template : .original)
            } else {
                HStack(spacing: 4) {
                    if let indicatorImage = MenuBarLabelRenderer.renderIndicatorImage(for: content) {
                        Image(nsImage: indicatorImage)
                            .renderingMode(indicatorImage.isTemplate ? .template : .original)
                    }

                    Text(content.text)
                        .monospacedDigit()
                }
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("Tokemon \(content.text)")
    }
}
