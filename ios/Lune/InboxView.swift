import LunePhone
import SwiftUI

struct InboxView: View {
    let model: Model
    @State private var terminal: TerminalPlace?
    @State private var naming = false
    @State private var only: String?
    @State private var asking: AskPlace?
    @State private var failed: String?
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
        .navigationDestination(item: $terminal) { TerminalPage(place: $0) }
        .toolbar {
            if model.machines.count > 1 {
                let machine = shown(in: model)
                Menu {
                    Picker("Machine", selection: $only) {
                        Text("Every machine").tag(String?.none)
                        ForEach(model.machines, id: \.name) { machine in
                            Text(machine.name).tag(String?.some(machine.name))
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
                    machine.map { Text(verbatim: $0) } ?? Text("Every machine"))
            }
            Button("Machines", systemImage: "desktopcomputer") { naming = true }
        }
        .sheet(isPresented: $naming) {
            NavigationStack {
                MachineView()
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) {
                            Button("Done") { naming = false }
                        }
                    }
            }
        }
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .alert("luned did not do it", isPresented: failedShown, presenting: failed) { _ in
            Button("OK") {}
        } message: { why in
            Text(why)
        }
        .sensoryFeedback(.impact(weight: .light), trigger: triageTriggers)
    }

    private var failedShown: Binding<Bool> {
        Binding(get: { failed != nil }, set: { if !$0 { failed = nil } })
    }

    private func shown(in model: Model) -> String? {
        model.machines.contains { $0.name == only } ? only : nil
    }

    private func openTerminal(_ place: TerminalPlace) {
        guard terminal == nil else { return }
        triageTriggers &+= 1
        terminal = place
    }

    private func openAsk(_ place: AskPlace) {
        guard asking == nil else { return }
        triageTriggers &+= 1
        asking = place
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
    @Binding var failed: String?
    let onOpenTerminal: (TerminalPlace) -> Void
    let onAsk: (AskPlace) -> Void
    @Environment(Luned.self) private var luned

    var body: some View {
        let away = model.machines.filter { !$0.reached.isReached && shows($0.name) }
        let needs = model.needs.filter { shows($0.machine) }
        let waiting = model.inbox.filter { $0.waits && shows($0.machine) }
        let others = model.inbox.filter { !$0.waits && shows($0.machine) }
        MoonList {
            if !away.isEmpty {
                Section {
                    ForEach(away, id: \.name) { machine in
                        VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                            Label(machine.name, systemImage: "wifi.exclamationmark")
                                .font(Palette.Typography.rowTitle)
                            ReachWords(reached: machine.reached, via: machine.at.via)
                                .font(Palette.Typography.rowSubtitle)
                        }
                    }
                }
            }
            if !needs.isEmpty {
                Section {
                    ForEach(needs, id: \.identity) { need in
                        NeedRow(need: need, failed: $failed)
                    }
                } header: {
                    InboxSectionHeader(title: "Needs you", count: needs.count, tint: Palette.accent)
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
                    tint: waiting.isEmpty ? Palette.mute : Palette.accent
                )
            }
            ProjectSections(agents: others) { agent in
                row(agent, showProject: false)
            }
        }
        .refreshable { await luned.refresh() }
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
