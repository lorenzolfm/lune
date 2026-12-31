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

enum UsageSchedule {
    static func activeSubscriptions(
        _ subscriptions: [Subscription], at now: Date
    ) -> [Subscription] {
        subscriptions.compactMap { subscription in
            let windows = subscription.windows.filter { window in
                guard let reset = window.resetsAt else { return true }
                return reset > now
            }
            return windows.isEmpty
                ? nil : Subscription(harness: subscription.harness, windows: windows)
        }
    }

    static func nextDeadline(for subscriptions: [Subscription], after now: Date) -> Date? {
        subscriptions.lazy.flatMap(\.windows).compactMap { window -> Date? in
            guard let reset = window.resetsAt, reset > now else { return nil }
            return reset
        }.min()
    }

    static func hasStaleCosts(inbox: [Agent], awayMachines: [Machine]) -> Bool {
        let awayNames = Set(awayMachines.map(\.name))
        return inbox.contains { awayNames.contains($0.machine) }
    }
}

struct UsageView: View {
    let slice: UsageSlice
    @Environment(Luned.self) private var luned
    @Environment(\.scenePhase) private var scenePhase
    @State private var referenceDate = Date()

    var body: some View {
        let away = slice.machines.filter { !$0.reached.isReached }
        let coverage = UsageMachineCoverage(machines: slice.machines)
        let subscriptions = UsageSchedule.activeSubscriptions(
            slice.subscriptions, at: referenceDate)
        let nextDeadline = UsageSchedule.nextDeadline(
            for: slice.subscriptions, after: referenceDate)
        let hasStaleCosts = UsageSchedule.hasStaleCosts(
            inbox: slice.inbox, awayMachines: away)
        MoonList {
            OfflineMachinesSection(
                machines: away,
                staleFooter: !subscriptions.isEmpty || hasStaleCosts
                    ? "Usage from offline machines may be out of date until they reconnect."
                    : nil
            )
            if subscriptions.isEmpty {
                let empty = UsageEmptyState.subscriptions(coverage)
                Section("Subscriptions") {
                    ContentUnavailableView {
                        Label(empty.title, systemImage: empty.systemImage)
                    } description: {
                        Text(empty.description)
                    }
                }
            }
            ForEach(subscriptions, id: \.harness) { subscription in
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
        .task(id: nextDeadline) {
            guard let deadline = nextDeadline else { return }
            let delay = max(0, deadline.timeIntervalSinceNow)
            if delay > 0 {
                try? await Task.sleep(for: .seconds(delay))
            }
            guard !Task.isCancelled else { return }
            referenceDate = max(Date(), deadline)
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active {
                referenceDate = Date()
            }
        }
        .announceOfflineMachines(slice.machines)
    }
}

private struct WindowRow: View {
    let window: UsageWindow

    var body: some View {
        let progress = UsageProgress(permille: window.usedPermille)
        VStack(alignment: .leading, spacing: 8) {
            AdaptiveRowHeader {
                Text(window.label).font(.headline)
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
            .font(.caption).foregroundStyle(Palette.mute)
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
        VStack(alignment: .leading, spacing: 7) {
            AdaptiveRowHeader {
                Label(agent.name, systemImage: "bubble.left").font(.headline)
            } trailing: {
                if let cost = agent.sessionCostMicroUsd {
                    let dollars = Decimal(cost) / 1_000_000
                    Text(dollars, format: .currency(code: "USD").precision(.fractionLength(2...6)))
                        .monospacedDigit()
                } else {
                    Text("Not reported").font(.subheadline).foregroundStyle(Palette.mute)
                }
            }
            let place = agent.placed.map { "\($0.project.name) › \($0.worktreeName)" }
            Text(
                [agent.harness?.title, place, agent.machine].compactMap { $0 }.joined(
                    separator: " · ")
            )
            .font(.caption).foregroundStyle(Palette.mute)
        }
    }
}
