import SwiftUI

/// Host token use, quota pressure, and the marbles/tasks responsible for it.
struct MarbleUsageView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var report: MarbleUsageReport?
    @State private var loading = false
    @State private var errorMessage: String?

    var body: some View {
        List {
            if let report {
                Section("Host") {
                    MarbleUsageAmountRow(usage: report.host)
                    if report.generatedAt > 0 {
                        MarbleValueRow("Updated", value: Date(timeIntervalSince1970: TimeInterval(report.generatedAt) / 1000).formatted(date: .abbreviated, time: .shortened))
                    }
                }
                .marbleRowBackground()

                Section("Quota") {
                    MarbleValueRow("Provider", value: report.quota.provider.isEmpty ? "Unknown" : report.quota.provider)
                    MarbleValueRow("Status", value: report.quota.status.capitalized)
                    if let fraction = report.quota.fractionUsed {
                        VStack(alignment: .leading, spacing: 6) {
                            ProgressView(value: fraction)
                                .tint(report.quota.status == "exceeded" ? MarbleTheme.problem : (report.quota.status == "warning" ? .orange : MarbleTheme.tint))
                            Text("\(Self.tokens(report.quota.usedTokens)) of \(Self.tokens(report.quota.limitTokens)) tokens used")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        .padding(.vertical, 3)
                    } else {
                        MarbleValueRow("Used", value: Self.tokens(report.quota.usedTokens))
                        MarbleValueRow("Remaining", value: report.quota.limitTokens == 0 ? "Unlimited or unknown" : Self.tokens(report.quota.remainingTokens))
                    }
                    if report.quota.resetAt > 0 {
                        MarbleValueRow("Resets", value: Date(timeIntervalSince1970: TimeInterval(report.quota.resetAt) / 1000).formatted(date: .abbreviated, time: .shortened))
                    }
                }
                .marbleRowBackground()

                Section("Agents") {
                    if report.marbles.isEmpty {
                        Text("No per-agent usage reported.")
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(report.marbles.sorted { $0.usage.totalTokens > $1.usage.totalTokens }) { item in
                            VStack(alignment: .leading, spacing: 5) {
                                HStack {
                                    Text(marbleName(item.id))
                                        .font(MarbleFont.body)
                                    Spacer()
                                    Text(Self.tokens(item.usage.totalTokens))
                                        .font(.footnote.monospacedDigit())
                                        .foregroundStyle(.secondary)
                                }
                                HStack(spacing: 10) {
                                    Text("in \(Self.tokens(item.usage.inputTokens))")
                                    Text("out \(Self.tokens(item.usage.outputTokens))")
                                    if item.usage.cachedInputTokens > 0 {
                                        Text("cached \(Self.tokens(item.usage.cachedInputTokens))")
                                    }
                                }
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                if item.limits.maxTokensPerTurn > 0 || item.limits.maxTokensPerDay > 0 {
                                    Text(limitLabel(item.limits))
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .padding(.vertical, 3)
                        }
                    }
                }
                .marbleRowBackground()

                Section("Tasks") {
                    if report.tasks.isEmpty {
                        Text("No per-task usage reported.")
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(Array(report.tasks.sorted { $0.usage.totalTokens > $1.usage.totalTokens }.prefix(20))) { item in
                            VStack(alignment: .leading, spacing: 4) {
                                HStack {
                                    Text(taskTitle(item.taskId))
                                        .font(MarbleFont.body)
                                        .lineLimit(1)
                                    Spacer(minLength: 8)
                                    Text(Self.tokens(item.usage.totalTokens))
                                        .font(.footnote.monospacedDigit())
                                        .foregroundStyle(.secondary)
                                }
                                Text(item.taskId)
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(.tertiary)
                                    .lineLimit(1)
                            }
                            .padding(.vertical, 2)
                        }
                    }
                }
                .marbleRowBackground()
            } else if loading {
                Section {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading usage…").foregroundStyle(.secondary)
                    }
                }
                .marbleRowBackground()
            } else {
                Section {
                    Text(errorMessage ?? "Usage is unavailable on this host.")
                        .foregroundStyle(.secondary)
                    Button("Retry") { Task { await load() } }
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Usage")
        .navigationBarTitleDisplayMode(.inline)
        .refreshable { await load() }
        .task { await load() }
    }

    private func load() async {
        guard let api = store.api else {
            errorMessage = "Connect to the host to see usage."
            return
        }
        loading = true
        errorMessage = nil
        defer { loading = false }
        do {
            report = try await api.usage()
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "Usage could not be loaded."
        }
    }

    private func marbleName(_ id: String) -> String {
        store.prism.marbles.first { $0.id == id }?.name ?? (id == "marble" ? "Marble" : id.capitalized)
    }

    private func taskTitle(_ id: String) -> String {
        store.state.tasks.first { $0.id == id }?.displayTitle
            ?? store.boardTasks.first { $0.id == id }?.displayTitle
            ?? "Task"
    }

    private func limitLabel(_ limits: MarbleUsageLimits) -> String {
        var parts: [String] = []
        if limits.maxTokensPerTurn > 0 { parts.append("\(Self.tokens(limits.maxTokensPerTurn)) per turn") }
        if limits.maxTokensPerDay > 0 { parts.append("\(Self.tokens(limits.maxTokensPerDay)) per day") }
        return "Limit: " + parts.joined(separator: " · ")
    }

    static func tokens(_ value: UInt64) -> String {
        if value >= 1_000_000 {
            return String(format: "%.1fM", Double(value) / 1_000_000)
        }
        if value >= 1_000 {
            return String(format: "%.1fk", Double(value) / 1_000)
        }
        return String(value)
    }

    static func cost(_ micros: UInt64) -> String {
        let dollars = Double(micros) / 1_000_000
        if dollars >= 1 { return String(format: "$%.2f", dollars) }
        if dollars >= 0.01 { return String(format: "$%.3f", dollars) }
        return micros == 0 ? "$0" : "<$0.01"
    }
}

private struct MarbleUsageAmountRow: View {
    let usage: MarbleUsage

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Total tokens")
                Spacer()
                Text(MarbleUsageView.tokens(usage.totalTokens))
                    .font(.body.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            HStack {
                Text("Cost")
                Spacer()
                Text(MarbleUsageView.cost(usage.costMicros))
                    .font(.body.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            HStack(spacing: 12) {
                Text("in \(MarbleUsageView.tokens(usage.inputTokens))")
                Text("out \(MarbleUsageView.tokens(usage.outputTokens))")
                if usage.reasoningTokens > 0 {
                    Text("reasoning \(MarbleUsageView.tokens(usage.reasoningTokens))")
                }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .padding(.vertical, 3)
    }
}
