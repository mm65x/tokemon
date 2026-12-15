import SwiftUI

struct PreferencesView: View {
    @ObservedObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @State private var draft: AppPreferences
    @State private var providerText: String
    @State private var budgetText: String

    init(model: AppModel) {
        self.model = model
        _draft = State(initialValue: model.preferences)
        _providerText = State(initialValue: model.preferences.providers.joined(separator: ", "))
        _budgetText = State(initialValue: Self.formatBudgetInput(model.preferences.budgetThresholdUSD))
    }

    var body: some View {
        Form {
            Section("Status executable") {
                TextField("Path", text: $draft.executablePath)
                    .textFieldStyle(.roundedBorder)
                HStack {
                    Button("Detect") {
                        if let url = AppModel.resolveExecutable(path: "") {
                            draft.executablePath = url.path
                        }
                    }
                    Text("Leave blank to search PATH for tokemon.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            Section("Menu bar & display") {
                Picker("Display style", selection: $draft.displayStyle) {
                    ForEach(MenuBarDisplayStyle.allCases) { style in
                        Text(style.label).tag(style)
                    }
                }

                Toggle("Monochrome", isOn: $draft.monochrome)

                Picker("Metric", selection: $draft.metric) {
                    ForEach(StatusMetric.allCases) { metric in
                        Text(metric.label).tag(metric)
                    }
                }

                Picker("Scope", selection: $draft.scope) {
                    ForEach(StatusScopeSelection.allCases) { scope in
                        Text(scope.label).tag(scope)
                    }
                }

                HStack {
                    Text("Preview")
                        .foregroundStyle(.secondary)
                    Spacer()
                    MenuBarLabelView(content: previewLabelContent)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .fill(Color.primary.opacity(0.06))
                        )
                }
            }

            Section("Budget") {
                TextField("Budget threshold ($)", text: $budgetText)
                    .textFieldStyle(.roundedBorder)
                Text("Optional spend threshold in USD (e.g. 50). Highlights warning at 75% and critical at 100%. Leave blank to disable.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section("Providers") {
                TextField("Providers", text: $providerText)
                    .textFieldStyle(.roundedBorder)
                Text("Comma-separated provider names. Leave blank to include all providers.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section("Refresh") {
                HStack {
                    Slider(
                        value: $draft.refreshInterval,
                        in: AppPreferences.minimumRefreshInterval...600,
                        step: 5
                    )
                    Text("\(Int(draft.refreshInterval)) sec")
                        .monospacedDigit()
                        .frame(width: 72, alignment: .trailing)
                }
                Text("Refresh runs locally and uses the offline status command.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            HStack {
                Spacer()
                Button("Cancel") {
                    dismiss()
                }
                Button("Save") {
                    draft.providers = AppPreferences.normalizedProviders(
                        providerText.split(separator: ",", omittingEmptySubsequences: false).map(String.init)
                    )
                    draft.budgetThresholdUSD = AppPreferences.parseBudgetThreshold(budgetText)
                    model.apply(draft)
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .formStyle(.grouped)
        .padding()
        .frame(width: 480)
    }

    private var previewLabelContent: MenuBarLabelContent {
        var previewPrefs = draft
        previewPrefs.budgetThresholdUSD = AppPreferences.parseBudgetThreshold(budgetText)
        let previewReport = model.report ?? StatusReport(
            schemaVersion: 1,
            generatedAt: "",
            state: "populated",
            scope: StatusScope(frequency: "daily"),
            providers: ["anthropic"],
            summaries: [],
            totalCost: 42.17,
            totalTokens: 1_200_000,
            totalRequests: 48,
            capabilities: StatusCapabilities(cost: true)
        )
        return MenuBarLabelFormatter.format(
            report: previewReport,
            state: .loaded,
            preferences: previewPrefs
        )
    }

    private static func formatBudgetInput(_ threshold: Double?) -> String {
        guard let threshold = AppPreferences.sanitizedBudgetThreshold(threshold) else {
            return ""
        }
        if threshold.rounded() == threshold {
            return String(format: "%.0f", locale: Locale(identifier: "en_US_POSIX"), threshold)
        }
        return String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), threshold)
    }
}
