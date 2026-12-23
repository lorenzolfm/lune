import LunePhone
import SwiftUI

struct InboxView: View {
    let model: Model
    @State private var openedTerminal: InboxTerminalDestination?
    @State private var only: String?
    @State private var asking: AskPlace?
    @State private var failed: ActionFailure?
    @State private var triageTriggers: UInt64 = 0

    var body: some View {
        InboxList(
            model: model,
            only: shown(in: model),
            clearFilter: { only = nil },
            failed: $failed,
            onOpenTerminal: openTerminal,
            onAsk: openAsk
        )
        .navigationDestination(for: InboxTerminalDestination.self) { $0.page }
        .navigationDestination(item: $openedTerminal) { $0.page }
        .toolbar {
            if model.machines.count > 1 {
                let machine = shown(in: model)
                let reaches = model.machines.map(MachineReach.init)
                let selectedReach = machine.flatMap { name in
                    reaches.first { $0.name == name }
                }
                Menu {
                    Picker("Machine", selection: $only) {
                        Text("Every machine").tag(String?.none)
                        ForEach(reaches, id: \.name) { reach in
                            Label(reach.pickerTitle, systemImage: reach.reached.pickerSymbol)
                                .tag(String?.some(reach.name))
                        }
                    }
                } label: {
                    Label(
                        "Machine shown",
                        systemImage: machine == nil
                            ? "line.3.horizontal.decrease.circle"
                            : "line.3.horizontal.decrease.circle.fill")
                }
                .accessibilityValue(
                    selectedReach.map {
                        Text(
                            verbatim: MachineReachability.selectorAccessibilityValue(
                                host: $0.name, away: $0.away?.status))
                    } ?? Text("Every machine")
                )
            }
        }
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .actionFailureAlert($failed)
        .sensoryFeedback(.impact(weight: .light), trigger: triageTriggers)
    }

    private func shown(in model: Model) -> String? {
        model.machines.contains { $0.name == only } ? only : nil
    }

    private func openTerminal(_ destination: InboxTerminalDestination) {
        guard openedTerminal == nil else { return }
        triageTriggers &+= 1
        openedTerminal = destination
    }

    private func openAsk(_ place: AskPlace) {
        guard asking == nil else { return }
        triageTriggers &+= 1
        asking = place
    }
}

extension InboxTerminalDestination {
    @ViewBuilder fileprivate var page: some View {
        switch self {
        case .session(let terminal):
            AgentSessionView(terminal: terminal, initialMode: .terminal)
        case .terminal(let place):
            TerminalPage(place: place)
        }
    }
}

private struct NeedID: Hashable {
    let machine: String
    let id: UInt32
}

extension Need {
    fileprivate var identity: NeedID { NeedID(machine: machine, id: id) }
}

private struct InboxList: View {
    let model: Model
    let only: String?
    let clearFilter: () -> Void
    @Binding var failed: ActionFailure?
    let onOpenTerminal: (InboxTerminalDestination) -> Void
    let onAsk: (AskPlace) -> Void
    @Environment(Luned.self) private var luned

    var body: some View {
        let shownMachines = model.machines.filter { shows($0.name) }
        let away = shownMachines.filter { !$0.reached.isReached }
        let needs = model.needs.filter { shows($0.machine) }
        let waiting = model.inbox.filter { $0.waits && shows($0.machine) }
        let others = model.inbox.filter { !$0.waits && shows($0.machine) }
        let awayNames = Set(away.map(\.name))
        let hasStaleNeeds = needs.contains { awayNames.contains($0.machine) }
        let hasStaleAgents =
            waiting.contains { awayNames.contains($0.machine) }
            || others.contains { awayNames.contains($0.machine) }
        MoonList {
            OfflineMachinesSection(
                machines: away,
                staleFooter: MachineReachability.inboxStaleFooter(
                    hasStaleNeeds: hasStaleNeeds,
                    hasStaleAgents: hasStaleAgents)
            )
            if !needs.isEmpty {
                Section {
                    ForEach(needs, id: \.identity) { need in
                        NeedRow(need: need, failed: $failed)
                    }
                } header: {
                    InboxSectionHeader(title: "Needs you", count: needs.count, hue: .accent)
                }
            }
            Section {
                if waiting.isEmpty {
                    ContentUnavailableView {
                        if away.isEmpty {
                            Label("No agents waiting", systemImage: "tray")
                        } else {
                            Label("Waiting status incomplete", systemImage: "wifi.exclamationmark")
                        }
                    } description: {
                        if !away.isEmpty {
                            Text("Waiting agents will appear here when machines reconnect.")
                        } else if let only {
                            Text("No agents on \(only) are waiting for a reply.")
                        } else {
                            Text("Agents that need a reply will appear here.")
                        }
                    } actions: {
                        if only != nil {
                            Button("Show every machine", action: clearFilter)
                                .touchTarget()
                        }
                    }
                }
                ForEach(waiting, id: \.identity) { agent in
                    row(agent, showProject: true)
                }
            } header: {
                InboxSectionHeader(
                    title: "Waiting",
                    count: waiting.count,
                    hue: waiting.isEmpty ? .mute : .accent
                )
            }
            ProjectSections(agents: others) { agent in
                row(agent, showProject: false)
            }
        }
        .refreshable { await luned.refresh() }
        .announceOfflineMachines(model.machines, only: only)
    }

    private func row(_ agent: Agent, showProject: Bool) -> some View {
        AgentRow(
            agent: agent, showProject: showProject, askPlace: askPlace(for: agent),
            onOpenTerminal: onOpenTerminal, onAsk: onAsk)
    }

    private func shows(_ machine: String) -> Bool {
        only == nil || only == machine
    }

    private func askPlace(for agent: Agent) -> AskPlace? {
        guard let placed = agent.placed,
            let worktree = luned.worktree(placed.worktree, on: agent.machine)
        else { return nil }
        return AskPlace(
            machine: agent.machine,
            target: .folder(worktree.folder),
            title: worktree.name
        )
    }
}
