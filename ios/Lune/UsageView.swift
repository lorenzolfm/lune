import LunePhone
import SwiftUI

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
                    Section("Subscriptions") {
                        Text(
                            away.isEmpty
                                ? "No active usage windows reported"
                                : "Usage windows unavailable while machines are offline"
                        )
                        .foregroundStyle(Palette.mute)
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
                        Text(
                            away.isEmpty
                                ? "No agents reported"
                                : "Session costs unavailable while machines are offline"
                        )
                        .foregroundStyle(Palette.mute)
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
        let fraction = Double(window.usedPermille) / 1000
        VStack(alignment: .leading, spacing: 8) {
            AdaptiveRowHeader {
                Text(window.label).font(.headline)
            } trailing: {
                Text(fraction, format: .percent.precision(.fractionLength(0...1)))
                    .monospacedDigit()
            }
            ProgressView(value: fraction)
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
