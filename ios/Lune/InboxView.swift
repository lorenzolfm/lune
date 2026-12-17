import LunePhone
import SwiftUI

private struct WorktreeSeat: Hashable {
    let machine: String
    let worktree: UInt64
}

private struct PendingFlowAbort {
    let alert: FlowAlert
    let control: FlowControl
}

private struct FlowOutcome: Equatable {
    let id: Int
    let succeeded: Bool
}

struct InboxView: View {
    let model: Model
    @Environment(Luned.self) private var luned
    @State private var path = NavigationPath()
    @State private var naming = false
    @State private var only: String?
    @State private var asking: AskPlace?
    @State private var flowBusy: Set<WorktreeSeat> = []
    @State private var pendingAbort: PendingFlowAbort?
    @State private var flowFailed: String?
    @State private var triageTriggers = 0
    @State private var flowOutcome = FlowOutcome(id: 0, succeeded: true)

    var body: some View {
        NavigationStack(path: $path) {
            InboxList(
                model: model,
                only: shown(in: model),
                flowBusy: flowBusy,
                onFlowControl: triggerFlowControl,
                onOpenTerminal: openTerminal,
                onAsk: openAsk
            )
            .moonlit()
            .navigationTitle("Inbox")
            .navigationDestination(for: ProjectSeat.self) { ProjectView(seat: $0) }
            .navigationDestination(for: TerminalKey.self) { AgentView(terminal: $0) }
            .navigationDestination(for: TerminalPlace.self) { TerminalPage(place: $0) }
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
            .confirmationDialog(
                "Abort flow on \(pendingAbort?.alert.worktreeName ?? "this worktree")?",
                isPresented: pendingAbortShown,
                titleVisibility: .visible,
                presenting: pendingAbort
            ) { pending in
                Button(pending.control.title, role: .destructive) {
                    runFlowControl(pending.control, on: pending.alert)
                }
            } message: { pending in
                Text("This stops the active flow on \(pending.alert.worktreeName).")
            }
            .alert("luned did not do it", isPresented: flowFailedShown, presenting: flowFailed) { _ in
                Button("OK") {}
            } message: { why in
                Text(why)
            }
            .sensoryFeedback(.impact(weight: .light), trigger: triageTriggers)
            .sensoryFeedback(trigger: flowOutcome) { _, outcome in
                outcome.succeeded ? .success : .error
            }
        }
    }

    private var pendingAbortShown: Binding<Bool> {
        Binding(get: { pendingAbort != nil }, set: { if !$0 { pendingAbort = nil } })
    }

    private var flowFailedShown: Binding<Bool> {
        Binding(get: { flowFailed != nil }, set: { if !$0 { flowFailed = nil } })
    }

    private func shown(in model: Model) -> String? {
        model.machines.contains { $0.name == only } ? only : nil
    }

    private func triggerFlowControl(_ control: FlowControl, on alert: FlowAlert) {
        let seat = WorktreeSeat(machine: alert.machine, worktree: alert.worktree)
        guard !flowBusy.contains(seat) else { return }
        triageTriggers += 1
        if control.isDestructive {
            pendingAbort = PendingFlowAbort(alert: alert, control: control)
        } else {
            runFlowControl(control, on: alert)
        }
    }

    private func runFlowControl(_ control: FlowControl, on alert: FlowAlert) {
        let seat = WorktreeSeat(machine: alert.machine, worktree: alert.worktree)
        let (inserted, _) = flowBusy.insert(seat)
        guard inserted else { return }
        Task {
            do {
                try await luned.controlFlow(
                    on: alert.machine, worktree: alert.worktree, control: control)
                flowOutcome = FlowOutcome(id: flowOutcome.id + 1, succeeded: true)
            } catch {
                flowFailed = reason(error)
                flowOutcome = FlowOutcome(id: flowOutcome.id + 1, succeeded: false)
            }
            flowBusy.remove(seat)
        }
    }

    private func openTerminal(_ place: TerminalPlace) {
        triageTriggers += 1
        path.append(place)
    }

    private func openAsk(_ place: AskPlace) {
        triageTriggers += 1
        asking = place
    }
}

private struct InboxList: View {
    let model: Model
    let only: String?
    let flowBusy: Set<WorktreeSeat>
    let onFlowControl: (FlowControl, FlowAlert) -> Void
    let onOpenTerminal: (TerminalPlace) -> Void
    let onAsk: (AskPlace) -> Void
    @Environment(Luned.self) private var luned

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
                Section {
                    ForEach(flows, id: \.self) { alert in
                        let seat = WorktreeSeat(machine: alert.machine, worktree: alert.worktree)
                        FlowRow(
                            alert: alert,
                            isBusy: flowBusy.contains(seat),
                            onControl: { control in onFlowControl(control, alert) }
                        )
                    }
                } header: {
                    InboxSectionHeader(title: "Flows", count: flows.count, tint: Palette.accent)
                }
            }
            Section {
                if waiting.isEmpty {
                    Text("No agent waits for you").foregroundStyle(Palette.mute)
                }
                ForEach(waiting, id: \.self) { agent in
                    AgentRow(
                        agent: agent,
                        askPlace: askPlace(for: agent),
                        onOpenTerminal: onOpenTerminal,
                        onAsk: onAsk
                    )
                }
            } header: {
                InboxSectionHeader(
                    title: "Waiting",
                    count: waiting.count,
                    tint: waiting.isEmpty ? Palette.mute : Palette.accent
                )
            }
            if !others.isEmpty {
                Section("The rest") {
                    ForEach(others, id: \.self) { agent in
                        AgentRow(
                            agent: agent,
                            askPlace: askPlace(for: agent),
                            onOpenTerminal: onOpenTerminal,
                            onAsk: onAsk
                        )
                    }
                }
            }
        }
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
