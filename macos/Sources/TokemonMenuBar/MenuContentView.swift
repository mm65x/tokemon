import AppKit
import SwiftUI

struct MenuContentView: View {
    @ObservedObject var model: AppModel
    @Environment(\.openWindow) private var openWindow
    @State private var dashboardError: String?
    @State private var copiedFeedback = false
    @State private var copiedResetTask: Task<Void, Never>?

    var body: some View {
        let analytics = model.analytics

        VStack(alignment: .leading, spacing: 12) {
            heroCard(analytics: analytics)

            if model.isEmpty {
                Label("No usage data found", systemImage: "chart.bar.xaxis")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if let message = model.statusMessage {
                Label(message, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if case .failed = model.state, model.report != nil {
                Label("Showing the last successful result", systemImage: "clock.arrow.circlepath")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            segmentedControls

            if let budget = analytics?.budgetProgress {
                budgetSection(budget)
            }

            if let models = analytics?.topModels, !models.isEmpty {
                topModelsSection(models, usesCostPrimary: analytics?.usesCostPrimary ?? false)
            }

            if let trendPoints = analytics?.trendPoints, trendPoints.count > 1 {
                trendSection(trendPoints)
            }

            if let providers = model.report?.providers, !providers.isEmpty {
                providerChips(providers)
            }

            Divider()

            actionRow(analytics: analytics)

            if let dashboardError {
                Text(dashboardError)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
            }

            Divider()

            footerRow
        }
        .padding(14)
        .frame(minWidth: 320, idealWidth: 344)
        .onDisappear {
            copiedResetTask?.cancel()
            copiedResetTask = nil
            copiedFeedback = false
        }
    }

    private func heroCard(analytics: PopoverAnalytics?) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(model.headlineValue)
                        .font(.title3.weight(.semibold))
                        .monospacedDigit()
                        .lineLimit(1)
                        .minimumScaleFactor(0.8)

                    Text("\(model.displayScope.label) · \(model.providerLabel) · \(model.updatedLabel)")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }

                Spacer(minLength: 4)

                if model.state == .loading {
                    ProgressView()
                        .controlSize(.small)
                }
            }

            if let report = model.report {
                HStack(spacing: 6) {
                    statPill(
                        text: "\(UsageFormatting.formatCount(report.totalRequests)) \(report.totalRequests == 1 ? "req" : "reqs")"
                    )

                    if let cacheLabel = analytics?.formattedCacheHitRate {
                        statPill(text: "\(cacheLabel) cache")
                    }

                    if model.preferences.metric == .cost, report.capabilities.cost {
                        statPill(text: UsageFormatting.formatShortTokens(report.totalTokens))
                    } else if model.preferences.metric == .tokens, report.capabilities.cost {
                        statPill(text: UsageFormatting.formatCost(report.totalCost))
                    }

                    Spacer(minLength: 0)
                }
            }
        }
        .padding(10)
        .background(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(Color.primary.opacity(0.05))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
        )
    }

    private func statPill(text: String) -> some View {
        Text(text)
            .font(.caption2.weight(.medium))
            .monospacedDigit()
            .foregroundStyle(.secondary)
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(
                Capsule(style: .continuous)
                    .fill(Color.primary.opacity(0.07))
            )
    }

    private var segmentedControls: some View {
        VStack(spacing: 6) {
            Picker("Scope", selection: scopeBinding) {
                ForEach(StatusScopeSelection.allCases) { scope in
                    Text(scope.shortLabel).tag(scope)
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()

            Picker("Metric", selection: metricBinding) {
                Text(StatusMetric.cost.shortLabel).tag(StatusMetric.cost)
                Text(StatusMetric.tokens.shortLabel).tag(StatusMetric.tokens)
                Text(StatusMetric.combined.shortLabel).tag(StatusMetric.combined)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
        }
    }

    private func budgetSection(_ budget: BudgetProgressSummary) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text(model.displayScope.budgetLabel ?? "Budget")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                Spacer()
                Text(budget.formattedLabel)
                    .font(.caption)
                    .monospacedDigit()
                    .foregroundStyle(budgetLabelColor(for: budget.severity))
            }

            GeometryReader { proxy in
                ZStack(alignment: .leading) {
                    Capsule(style: .continuous)
                        .fill(Color.primary.opacity(0.1))
                    Capsule(style: .continuous)
                        .fill(budgetBarColor(for: budget.severity))
                        .frame(
                            width: budget.fraction > 0
                                ? min(proxy.size.width, max(5, proxy.size.width * CGFloat(budget.fraction)))
                                : 0
                        )
                }
            }
            .frame(height: 6)
        }
    }

    private func topModelsSection(_ models: [ModelShareItem], usesCostPrimary: Bool) -> some View {
        let duplicateNames = Set(
            Dictionary(grouping: models, by: \.displayName)
                .filter { $0.value.count > 1 }
                .keys
        )
        let hasMultipleProviders = Set(models.map(\.provider).filter { !$0.isEmpty }).count > 1

        return VStack(alignment: .leading, spacing: 6) {
            Text("Top models")
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)

            VStack(spacing: 7) {
                ForEach(models) { item in
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            Text(item.displayName)
                                .font(.caption)
                                .lineLimit(1)
                                .truncationMode(.middle)

                            if !item.provider.isEmpty,
                               duplicateNames.contains(item.displayName) || hasMultipleProviders
                            {
                                Text(item.provider)
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }

                            Spacer(minLength: 4)

                            Text(item.formattedSharePercent)
                                .font(.caption2)
                                .monospacedDigit()
                                .foregroundStyle(.secondary)

                            Text(modelPrimaryMetric(item, usesCostPrimary: usesCostPrimary))
                                .font(.caption.weight(.medium))
                                .monospacedDigit()
                        }

                        GeometryReader { proxy in
                            ZStack(alignment: .leading) {
                                Capsule(style: .continuous)
                                    .fill(Color.primary.opacity(0.08))
                                Capsule(style: .continuous)
                                    .fill(accentFillColor)
                                    .frame(
                                        width: item.share > 0
                                            ? min(proxy.size.width, max(4, proxy.size.width * CGFloat(item.share)))
                                            : 0
                                    )
                            }
                        }
                        .frame(height: 4)
                    }
                }
            }
        }
    }

    private func trendSection(_ trendPoints: [TrendBarPoint]) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text("Trend")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                Spacer()
                if let first = trendPoints.first?.label, let last = trendPoints.last?.label {
                    Text("\(first) – \(last)")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            HStack(alignment: .bottom, spacing: 3) {
                ForEach(trendPoints) { point in
                    let barHeight: CGFloat = point.value > 0
                        ? max(3, CGFloat(point.normalizedHeight) * 26)
                        : 1.5
                    RoundedRectangle(cornerRadius: 2, style: .continuous)
                        .fill(point.value > 0 ? accentFillColor : Color.primary.opacity(0.14))
                        .frame(maxWidth: .infinity)
                        .frame(height: barHeight)
                        .help("\(point.label): \(point.formattedValue)")
                }
            }
            .frame(height: 28, alignment: .bottom)
        }
    }

    private func providerChips(_ providers: [String]) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 5) {
                ForEach(providers, id: \.self) { provider in
                    Text(provider)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(
                            Capsule(style: .continuous)
                                .fill(Color.primary.opacity(0.06))
                        )
                        .overlay(
                            Capsule(style: .continuous)
                                .strokeBorder(Color.primary.opacity(0.1), lineWidth: 0.5)
                        )
                }
            }
        }
    }

    private func actionRow(analytics: PopoverAnalytics?) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Button {
                    if let summary = analytics?.copySummaryText {
                        copySummary(summary)
                    }
                } label: {
                    Label(
                        copiedFeedback ? "Copied" : "Copy Summary",
                        systemImage: copiedFeedback ? "checkmark" : "doc.on.doc"
                    )
                    .frame(maxWidth: .infinity)
                }
                .controlSize(.small)
                .disabled(analytics == nil)
                .keyboardShortcut("c", modifiers: .command)

                Button {
                    model.refresh()
                } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                        .frame(maxWidth: .infinity)
                }
                .controlSize(.small)
                .keyboardShortcut("r", modifiers: .command)
            }

            HStack(spacing: 8) {
                Button {
                    dashboardError = launchDashboard()
                } label: {
                    Label("Open Dashboard", systemImage: "terminal")
                        .frame(maxWidth: .infinity)
                }
                .controlSize(.small)

                Button {
                    openWindow(id: PreferencesWindow.id)
                    NSApp.activate(ignoringOtherApps: true)
                } label: {
                    Label("Preferences…", systemImage: "gearshape")
                        .frame(maxWidth: .infinity)
                }
                .controlSize(.small)
            }
        }
    }

    private var footerRow: some View {
        HStack {
            Button("Quit Tokemon") {
                NSApplication.shared.terminate(nil)
            }
            .buttonStyle(.plain)
            .font(.caption)
            .foregroundStyle(.secondary)
            .keyboardShortcut("q", modifiers: .command)

            Spacer()

            if let version = model.report?.version {
                Text("v\(version)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var accentFillColor: Color {
        model.preferences.monochrome ? Color.primary.opacity(0.65) : Color.accentColor
    }

    private func budgetBarColor(for severity: BudgetSeverity) -> Color {
        if model.preferences.monochrome {
            return .primary
        }
        switch severity {
        case .normal: return .green
        case .warning: return .orange
        case .critical: return .red
        }
    }

    private func budgetLabelColor(for severity: BudgetSeverity) -> Color {
        if model.preferences.monochrome {
            return .secondary
        }
        switch severity {
        case .normal: return .secondary
        case .warning: return .orange
        case .critical: return .red
        }
    }

    private func modelPrimaryMetric(_ item: ModelShareItem, usesCostPrimary: Bool) -> String {
        usesCostPrimary ? item.formattedCost : item.formattedTokens
    }

    private var metricBinding: Binding<StatusMetric> {
        Binding(
            get: { model.preferences.metric },
            set: { value in
                var preferences = model.preferences
                preferences.metric = value
                model.apply(preferences)
            }
        )
    }

    private var scopeBinding: Binding<StatusScopeSelection> {
        Binding(
            get: { model.preferences.scope },
            set: { value in
                var preferences = model.preferences
                preferences.scope = value
                model.apply(preferences)
            }
        )
    }

    private func copySummary(_ text: String) {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)

        copiedResetTask?.cancel()
        copiedFeedback = true
        copiedResetTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard !Task.isCancelled else { return }
            copiedFeedback = false
            copiedResetTask = nil
        }
    }

    private func launchDashboard() -> String? {
        guard let executableURL = model.dashboardExecutableURL() else {
            return DashboardLauncherError.invalidExecutable.localizedDescription
        }
        do {
            try DashboardLauncher.launch(executableURL: executableURL)
            return nil
        } catch {
            return error.localizedDescription
        }
    }
}
