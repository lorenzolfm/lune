import LunePhone
import SwiftUI

struct InboxView: View {
    @Environment(Luned.self) private var luned
    @State private var naming = false
    @State private var only: String?

    var body: some View {
        NavigationStack {
            Group {
                if let model = luned.model {
                    InboxList(model: model, only: shown(in: model))
                } else {
                    MachineView()
                }
            }
            .moonlit()
            .navigationTitle("Inbox")
            .navigationDestination(for: ProjectSeat.self) { ProjectView(seat: $0) }
            .navigationDestination(for: TerminalKey.self) { AgentView(terminal: $0) }
            .navigationDestination(for: TerminalPlace.self) { TerminalPage(place: $0) }
            .toolbar {
                if let model = luned.model {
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
        }
    }

    private func shown(in model: Model) -> String? {
        model.machines.contains { $0.name == only } ? only : nil
    }
}

private struct InboxList: View {
    let model: Model
    let only: String?

    var body: some View {
        let away = model.machines.filter { !$0.reached.isReached && shows($0.name) }
        let flows = model.flows.filter { shows($0.machine) }
        let waiting = model.inbox.filter { $0.waits && shows($0.machine) }
        let others = model.inbox.filter { !$0.waits && shows($0.machine) }
        MoonList {
            if !away.isEmpty {
                Section {
                    ForEach(away, id: \.name) { machine in
                        VStack(alignment: .leading, spacing: 2) {
                            Label(machine.name, systemImage: "wifi.exclamationmark")
                            ReachWords(reached: machine.reached).font(.subheadline)
                        }
                    }
                }
            }
            if !flows.isEmpty {
                Section("Flows") {
                    ForEach(flows, id: \.self) { FlowRow(alert: $0) }
                }
            }
            Section("Waiting") {
                if waiting.isEmpty {
                    Text("No agent waits for you").foregroundStyle(Palette.mute)
                }
                ForEach(waiting, id: \.self) { AgentRow(agent: $0) }
            }
            if !others.isEmpty {
                Section("The rest") {
                    ForEach(others, id: \.self) { AgentRow(agent: $0) }
                }
            }
        }
    }

    private func shows(_ machine: String) -> Bool {
        only == nil || only == machine
    }
}

private struct OnMachine<Place: View>: View {
    let machine: String
    @ViewBuilder let place: Place

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 6) {
                MachineChip(name: machine)
                place
            }
            VStack(alignment: .leading, spacing: 2) {
                MachineChip(name: machine)
                place
            }
        }
    }
}

private struct FlowRow: View {
    let alert: FlowAlert

    var body: some View {
        NavigationLink(value: ProjectSeat(machine: alert.machine, project: alert.project.id)) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline) {
                    Text(alert.worktreeName).font(.headline).lineLimit(1)
                    Spacer()
                    Text(alert.flow.badge)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Palette.flow(alert.flow.state))
                }
                OnMachine(machine: alert.machine) {
                    ProjectLabel(project: alert.project)
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                        .lineLimit(1)
                }
                if let detail = alert.flow.detail {
                    Text(detail)
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                        .lineLimit(2)
                }
            }
        }
    }
}

private struct AgentRow: View {
    let agent: Agent

    var body: some View {
        if let terminal = agent.terminal {
            NavigationLink(value: terminal) { row }
        } else {
            row
        }
    }

    private var row: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline) {
                MarkColumns(mark: agent.mark)
                Text(agent.name)
                    .font(.headline)
                    .foregroundStyle(agent.waits ? Palette.accent : Palette.text)
                    .lineLimit(1)
                Spacer()
                if let since = agent.since {
                    Text(since, style: .relative)
                        .font(.caption)
                        .foregroundStyle(Palette.mute)
                        .monospacedDigit()
                }
            }
            OnMachine(machine: agent.machine) {
                if let placed = agent.placed {
                    ProjectLabel(project: placed.project, worktree: placed.worktreeName)
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                        .lineLimit(1)
                }
            }
            Text(agent.status.words)
                .font(.subheadline)
                .foregroundStyle(Palette.status(waits: agent.waits))
        }
    }
}
