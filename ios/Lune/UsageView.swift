import Foundation
import LunePhone
import SwiftUI

struct UsageProgress: Equatable {
    static let fullPermille: UInt16 = 1000

    let usedPermille: UInt16

    init(permille usedPermille: UInt16) {
        self.usedPermille = usedPermille
    }

    var fraction: Double {
        Double(usedPermille) / Double(Self.fullPermille)
    }

    var clampedFraction: Double {
        Double(min(usedPermille, Self.fullPermille)) / Double(Self.fullPermille)
    }

    var isAtLimit: Bool {
        usedPermille >= Self.fullPermille
    }
}

enum UsageMachineCoverage: Equatable {
    case noMachines
    case allOnline
    case partialOffline
    case allOffline

    init(machines: [Machine]) {
        let hasOnline = machines.contains { $0.reached.isReached }
        let hasOffline = machines.contains { !$0.reached.isReached }
        switch (hasOnline, hasOffline) {
        case (false, false):
            self = .noMachines
        case (true, false):
            self = .allOnline
        case (true, true):
            self = .partialOffline
        case (false, true):
            self = .allOffline
        }
    }
}

enum UsageEmptyState: Equatable {
    case subscriptions(UsageMachineCoverage)
    case sessionCosts(UsageMachineCoverage)

    var title: String {
        switch self {
        case .subscriptions(.noMachines), .subscriptions(.allOnline):
            "No active usage windows"
        case .subscriptions(.partialOffline):
            "Usage status incomplete"
        case .subscriptions(.allOffline):
            "Usage windows unavailable"
        case .sessionCosts(.noMachines), .sessionCosts(.allOnline):
            "No agents reported"
        case .sessionCosts(.partialOffline):
            "Session cost status incomplete"
        case .sessionCosts(.allOffline):
            "Session costs unavailable"
        }
    }

    var systemImage: String {
        switch self {
        case .subscriptions(.noMachines), .subscriptions(.allOnline):
            "gauge.with.dots.needle.50percent"
        case .sessionCosts(.noMachines), .sessionCosts(.allOnline):
            "bubble.left"
        case .subscriptions(.partialOffline), .subscriptions(.allOffline),
            .sessionCosts(.partialOffline), .sessionCosts(.allOffline):
            "wifi.exclamationmark"
        }
    }

    var description: String {
        switch self {
        case .subscriptions(.noMachines), .subscriptions(.allOnline):
            "Reported subscription usage windows will appear here."
        case .subscriptions(.partialOffline):
            "No active usage windows reported by online machines. Usage from offline machines will appear here when they reconnect."
        case .subscriptions(.allOffline):
            "Usage windows will appear here when machines reconnect."
        case .sessionCosts(.noMachines), .sessionCosts(.allOnline):
            "Reported session costs will appear here."
        case .sessionCosts(.partialOffline):
            "No agents reported by online machines. Session costs from offline machines will appear here when they reconnect."
        case .sessionCosts(.allOffline):
            "Session costs will appear here when machines reconnect."
        }
    }
}

struct UsageSchedule {
    let activeSubscriptions: [Subscription]
    let nextDeadline: Date?

    init(_ subscriptions: [Subscription], at now: Date) {
        var earliestReset: Date?
        activeSubscriptions = subscriptions.compactMap { subscription in
            let windows = subscription.windows.filter { window in
                guard let reset = window.resetsAt else { return true }
                guard reset > now else { return false }
                earliestReset = min(earliestReset ?? reset, reset)
                return true
            }
            return windows.isEmpty
                ? nil : Subscription(harness: subscription.harness, windows: windows)
        }
        nextDeadline = earliestReset
        if let nextDeadline {
            assert(nextDeadline > now)
            assert(!activeSubscriptions.isEmpty)
        }
    }
}

struct UsageCostPresentation: Equatable {
    let title: String
    let subtitle: String
    let dollars: Decimal?

    init(agent: Agent) {
        title = agent.headline
        let place = agent.placed.map { "\($0.project.name) › \($0.worktreeName)" }
        let parts = [agent.harness?.title, place, agent.machine].compactMap { $0 }
        subtitle = parts.joined(separator: " · ")
        dollars = agent.sessionCostMicroUsd.map { Decimal($0) / 1_000_000 }
    }
}

struct UsageView: View {
    let slice: UsageSlice
    @Environment(Luned.self) private var luned
    @State private var referenceDate = Date()

    var body: some View {
        let away = slice.machines.filter { !$0.reached.isReached }
        let coverage = UsageMachineCoverage(machines: slice.machines)
        let schedule = UsageSchedule(slice.subscriptions, at: max(referenceDate, .now))
        let awayNames = Set(away.map(\.name))
        let hasStaleCosts = slice.inbox.contains { awayNames.contains($0.machine) }
        MoonList {
            OfflineMachinesSection(
                machines: away,
                staleFooter: !schedule.activeSubscriptions.isEmpty || hasStaleCosts
                    ? "Usage from offline machines may be out of date until they reconnect."
                    : nil
            )
            if schedule.activeSubscriptions.isEmpty {
                let empty = UsageEmptyState.subscriptions(coverage)
                Section("Subscriptions") {
                    ContentUnavailableView {
                        Label(empty.title, systemImage: empty.systemImage)
                    } description: {
                        Text(empty.description)
                    }
                }
            }
            ForEach(schedule.activeSubscriptions, id: \.harness) { subscription in
                Section {
                    ForEach(subscription.windows, id: \.label) { window in
                        WindowRow(window: window)
                    }
                } header: {
                    Label(
                        subscription.harness.title,
                        systemImage: "gauge.with.dots.needle.50percent"
                    )
                    .textCase(nil)
                }
            }
            Section("Session cost · USD") {
                if slice.inbox.isEmpty {
                    let empty = UsageEmptyState.sessionCosts(coverage)
                    ContentUnavailableView {
                        Label(empty.title, systemImage: empty.systemImage)
                    } description: {
                        Text(empty.description)
                    }
                } else {
                    ForEach(slice.inbox, id: \.identity) { agent in
                        CostRow(agent: agent)
                    }
                }
            }
        }
        .refreshable {
            referenceDate = Date()
            await luned.refresh()
        }
        .advancesReferenceDate($referenceDate, at: schedule.nextDeadline)
        .announceOfflineMachines(slice.machines)
    }
}

private struct WindowRow: View {
    let window: UsageWindow

    var body: some View {
        let progress = UsageProgress(permille: window.usedPermille)
        VStack(alignment: .leading, spacing: 8) {
            AdaptiveRowHeader {
                Text(window.label).font(Palette.Typography.rowTitle)
            } trailing: {
                Text(progress.fraction, format: .percent.precision(.fractionLength(0...1)))
                    .monospacedDigit()
            }
            ProgressView(value: progress.clampedFraction)
                .tint(progress.isAtLimit ? Palette.red : Palette.accent)
                .accessibilityHidden(true)
            Group {
                if let reset = window.resetsAt {
                    Text("Resets \(reset.formatted(date: .abbreviated, time: .shortened))")
                } else {
                    Text("Reset time not reported")
                }
            }
            .font(Palette.Typography.metadata)
            .foregroundStyle(Palette.mute)
        }
        .accessibilityElement(children: .combine)
    }
}

private struct CostRow: View {
    let agent: Agent

    var body: some View {
        AgentRowLink(agent: agent) {
            row
                .accessibilityElement(children: .combine)
        }
    }

    private var row: some View {
        let presentation = UsageCostPresentation(agent: agent)
        return VStack(alignment: .leading, spacing: 7) {
            AdaptiveRowHeader {
                Label(presentation.title, systemImage: "bubble.left")
                    .font(Palette.Typography.rowTitle)
            } trailing: {
                if let dollars = presentation.dollars {
                    Text(dollars, format: .currency(code: "USD").precision(.fractionLength(2...6)))
                        .monospacedDigit()
                } else {
                    Text("Not reported")
                        .font(Palette.Typography.rowSubtitle)
                        .foregroundStyle(Palette.mute)
                }
            }
            Text(presentation.subtitle)
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
        }
    }
}
