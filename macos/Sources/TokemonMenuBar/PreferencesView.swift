import SwiftUI

struct PreferencesView: View {
    @ObservedObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @State private var draft: AppPreferences
    @State private var providerText: String
    @State private var dailyBudgetText: String
    @State private var weeklyBudgetText: String
    @State private var monthlyBudgetText: String

    init(model: AppModel) {
        self.model = model
        _draft = State(initialValue: model.preferences)
        _providerText = State(initialValue: model.preferences.providers.joined(separator: ", "))
        _dailyBudgetText = State(initialValue: AppPreferences.formatBudgetInput(model.preferences.dailyBudgetUSD))
        _weeklyBudgetText = State(initialValue: AppPreferences.formatBudgetInput(model.preferences.weeklyBudgetUSD))
        _monthlyBudgetText = State(initialValue: AppPreferences.formatBudgetInput(model.preferences.monthlyBudgetUSD))
    }

    private var isDailyBudgetValid: Bool {
        AppPreferences.isValidBudgetInput(dailyBudgetText)
    }

    private var isWeeklyBudgetValid: Bool {
        AppPreferences.isValidBudgetInput(weeklyBudgetText)
    }

    private var isMonthlyBudgetValid: Bool {
        AppPreferences.isValidBudgetInput(monthlyBudgetText)
    }

    private var isBudgetValid: Bool {
        isDailyBudgetValid && isWeeklyBudgetValid && isMonthlyBudgetValid
    }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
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

                    Section("Scope budgets ($)") {
                        TextField("Daily budget ($)", text: $dailyBudgetText)
                            .textFieldStyle(.roundedBorder)
                        TextField("Weekly budget ($)", text: $weeklyBudgetText)
                            .textFieldStyle(.roundedBorder)
                        TextField("Monthly budget ($)", text: $monthlyBudgetText)
                            .textFieldStyle(.roundedBorder)

                        if !isBudgetValid {
                            Text("Enter a positive USD amount (e.g. 25 or 12.50), or leave blank to disable.")
                                .font(.caption)
                                .foregroundStyle(.red)
                                .fixedSize(horizontal: false, vertical: true)
                        } else {
                            Text("Optional USD limits per scope (All time has no budget limit). Highlights warning at 75% and critical at 100%.")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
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
                }
                .formStyle(.grouped)
            }

            Divider()

            HStack {
                Spacer()
                Button("Cancel") {
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)

                Button("Save") {
                    guard isBudgetValid else { return }
                    draft.providers = AppPreferences.normalizedProviders(
                        providerText.split(separator: ",", omittingEmptySubsequences: false).map(String.init)
                    )
                    draft.dailyBudgetUSD = AppPreferences.parseBudgetThreshold(dailyBudgetText)
                    draft.weeklyBudgetUSD = AppPreferences.parseBudgetThreshold(weeklyBudgetText)
                    draft.monthlyBudgetUSD = AppPreferences.parseBudgetThreshold(monthlyBudgetText)
                    model.apply(draft)
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(!isBudgetValid)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
        }
        .frame(minWidth: 460, idealWidth: 480, minHeight: 420, idealHeight: 540)
        .onAppear {
            syncDraftFromModel()
        }
    }

    private func syncDraftFromModel() {
        draft = model.preferences
        providerText = model.preferences.providers.joined(separator: ", ")
        dailyBudgetText = AppPreferences.formatBudgetInput(model.preferences.dailyBudgetUSD)
        weeklyBudgetText = AppPreferences.formatBudgetInput(model.preferences.weeklyBudgetUSD)
        monthlyBudgetText = AppPreferences.formatBudgetInput(model.preferences.monthlyBudgetUSD)
    }

    private var previewLabelContent: MenuBarLabelContent {
        var previewPrefs = draft
        previewPrefs.dailyBudgetUSD = AppPreferences.parseBudgetThreshold(dailyBudgetText)
        previewPrefs.weeklyBudgetUSD = AppPreferences.parseBudgetThreshold(weeklyBudgetText)
        previewPrefs.monthlyBudgetUSD = AppPreferences.parseBudgetThreshold(monthlyBudgetText)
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
            preferences: previewPrefs,
            effectiveScope: previewPrefs.scope
        )
    }
}
