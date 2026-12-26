import LunePhone
import SwiftUI

enum UsageProgress {
    static func fraction(forPermille usedPermille: UInt16) -> Double {
        Double(usedPermille) / 1000
    }

    static func clampedFraction(forPermille usedPermille: UInt16) -> Double {
        min(max(fraction(forPermille: usedPermille), 0), 1)
    }
}

enum UsageMachineCoverage: Equatable {
    case allOnline
    case partialOffline
    case allOffline

    init(machines: [Machine]) {
        let hasOffline = machines.contains { !$0.reached.isReached }
        let hasOnline = machines.contains { $0.reached.isReached }
        if !hasOffline {
            self = .allOnline
        } else if hasOnline {
            self = .partialOffline
        } else {
            self = .allOffline
        }
    }
}

struct UsageEmptyState: Equatable {
    let title: String
    let systemImage: String
    let description: String

    static func subscriptions(machines: [Machine]) -> Self {
        switch UsageMachineCoverage(machines: machines) {
        case .allOnline:
            Self(
                title: "No active usage windows",
                systemImage: "gauge.with.dots.needle.50percent",
                description: "Reported subscription usage windows will appear here."
            )
        case .partialOffline:
            Self(
                title: "Usage status incomplete",
                systemImage: "wifi.exclamationmark",
                description:
                    "No active usage windows reported by online machines. Usage from offline machines will appear here when they reconnect."
            )
        case .allOffline:
            Self(
                title: "Usage windows unavailable",
                systemImage: "wifi.exclamationmark",
                description: "Usage windows will appear here when machines reconnect."
            )
        }
    }

    static func sessionCosts(machines: [Machine]) -> Self {
        switch UsageMachineCoverage(machines: machines) {
        case .allOnline:
            Self(
                title: "No agents reported",
                systemImage: "bubble.left",
                description: "Reported session costs will appear here."
            )
        case .partialOffline:
            Self(
                title: "Session cost status incomplete",
                systemImage: "wifi.exclamationmark",
                description:
                    "No agents reported by online machines. Session costs from offline machines will appear here when they reconnect."
            )
        case .allOffline:
            Self(
                title: "Session costs unavailable",
                systemImage: "wifi.exclamationmark",
                description: "Session costs will appear here when machines reconnect."
            )
        }
    }
}

struct UsageView: View {
    let model: Model
    @Environment(Luned.self) private var luned

    var body: some View {
        TimelineView(.everyMinute) { clock in
            let away = model.machines.filter { !$0.reached.isReached }
            let subscriptions = model.subscriptions.compactMap { subscription in
                let windows = subscription.windows.filter { window in
                    guard let reset = window.resetsAt else { return true }
                    return reset > clock.date
                }
                return windows.isEmpty
                    ? nil : Subscription(harness: subscription.harness, windows: windows)
            }
            let hasStaleCosts = model.inbox.contains { agent in
                away.contains { $0.name == agent.machine }
            }
            MoonList {
                OfflineMachinesSection(
                    machines: away,
                    staleFooter: !subscriptions.isEmpty || hasStaleCosts
                        ? "Usage from offline machines may be out of date until they reconnect."
                        : nil
                )
                if subscriptions.isEmpty {
                    let empty = UsageEmptyState.subscriptions(machines: model.machines)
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
                    if model.inbox.isEmpty {
                        let empty = UsageEmptyState.sessionCosts(machines: model.machines)
                        ContentUnavailableView {
                            Label(empty.title, systemImage: empty.systemImage)
                        } description: {
                            Text(empty.description)
                        }
                    } else {
                        ForEach(model.inbox, id: \.identity) { agent in
                            CostRow(agent: agent)
                        }
                    }
                }
            }
            .refreshable { await luned.refresh() }
        }
        .announceOfflineMachines(model.machines)
    }
}

private struct WindowRow: View {
    let window: UsageWindow

    var body: some View {
        let fraction = UsageProgress.fraction(forPermille: window.usedPermille)
        let progress = UsageProgress.clampedFraction(forPermille: window.usedPermille)
        VStack(alignment: .leading, spacing: 8) {
            AdaptiveRowHeader {
                Text(window.label).font(.headline)
            } trailing: {
                Text(fraction, format: .percent.precision(.fractionLength(0...1)))
                    .monospacedDigit()
            }
            ProgressView(value: progress)
                .tint(fraction >= 1 ? Palette.red : Palette.accent)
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
        if let terminal = agent.seatedTerminal {
            NavigationLink(value: terminal) { row }
        } else {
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
