import LunePhone
import SwiftUI

private struct WorktreeSeat: Hashable {
    let machine: String
    let worktree: UInt64
}

extension FlowAlert {
    fileprivate var seat: WorktreeSeat {
        WorktreeSeat(machine: machine, worktree: worktree)
    }
}

private enum FlowOutcome: Equatable {
    case succeeded(UInt64)
    case failed(UInt64)

    var sequence: UInt64 {
        switch self {
        case .succeeded(let sequence), .failed(let sequence): sequence
        }
    }
}

struct InboxView: View {
    let model: Model
    @Environment(Luned.self) private var luned
    @State private var path = NavigationPath()
    @State private var naming = false
    @State private var only: String?
    @State private var asking: AskPlace?
    @State private var flowBusy: Set<WorktreeSeat> = []
    @State private var aborting: FlowAlert?
    @State private var flowFailed: String?
    @State private var triageTriggers: UInt64 = 0
    @State private var flowOutcome: FlowOutcome?

    var body: some View {
        NavigationStack(path: $path) {
            InboxList(
                model: model,
                only: shown(in: model),
                clearFilter: { only = nil },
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
                "Abort flow on \(aborting?.worktreeName ?? "this worktree")?",
                isPresented: abortingShown,
                titleVisibility: .visible,
                presenting: aborting
            ) { alert in
                Button(FlowControl.abort.title, role: .destructive) {
                    runFlowControl(.abort, on: alert)
                }
            } message: { alert in
                Text("This stops the active flow on \(alert.worktreeName).")
            }
            .alert(
                "luned did not do it", isPresented: flowFailedShown, presenting: flowFailed
            ) { _ in
                Button("OK") {}
            } message: { why in
                Text(why)
            }
            .sensoryFeedback(.impact(weight: .light), trigger: triageTriggers)
            .sensoryFeedback(trigger: flowOutcome) { _, outcome in
                switch outcome {
                case .succeeded: .success
                case .failed: .error
                case nil: nil
                }
            }
        }
    }

    private var abortingShown: Binding<Bool> {
        Binding(get: { aborting != nil }, set: { if !$0 { aborting = nil } })
    }

    private var flowFailedShown: Binding<Bool> {
        Binding(get: { flowFailed != nil }, set: { if !$0 { flowFailed = nil } })
    }

    private func shown(in model: Model) -> String? {
        model.machines.contains { $0.name == only } ? only : nil
    }

    private func triggerFlowControl(_ control: FlowControl, on alert: FlowAlert) {
        precondition(!alert.machine.isEmpty, "flow alert machine must not be empty")
        precondition(
            alert.flow.controls.contains(control),
            "flow control must be offered by the alert")
        guard !flowBusy.contains(alert.seat) else { return }
        triageTriggers &+= 1
        switch control {
        case .abort:
            assert(control.isDestructive, "abort must be marked destructive")
            aborting = alert
        case .advance, .autoRest, .pause, .resume, .retryStep, .skipStep, .takeOver,
            .dismissNotice:
            assert(!control.isDestructive, "non-abort control must not be marked destructive")
            runFlowControl(control, on: alert)
        }
    }

    private func runFlowControl(_ control: FlowControl, on alert: FlowAlert) {
        precondition(!alert.machine.isEmpty, "flow alert machine must not be empty")
        precondition(
            alert.flow.controls.contains(control),
            "flow control must be offered by the alert")
        let seat = alert.seat
        let (inserted, _) = flowBusy.insert(seat)
        guard inserted else { return }
        Task {
            defer {
                let removed = flowBusy.remove(seat)
                assert(
                    removed != nil,
                    "in-flight flow seat must remain tracked until control finishes")
            }
            do {
                try await luned.controlFlow(
                    on: alert.machine, worktree: alert.worktree, control: control)
                recordFlowOutcome(succeeded: true)
            } catch {
                flowFailed = reason(error)
                recordFlowOutcome(succeeded: false)
            }
        }
    }

    private func recordFlowOutcome(succeeded: Bool) {
        let next = (flowOutcome?.sequence ?? 0) &+ 1
        let updated: FlowOutcome = succeeded ? .succeeded(next) : .failed(next)
        assert(updated != flowOutcome, "new flow outcome must differ from previous for feedback")
        flowOutcome = updated
    }

    private func openTerminal(_ place: TerminalPlace) {
        guard path.isEmpty else { return }
        triageTriggers &+= 1
        path.append(place)
    }

    private func openAsk(_ place: AskPlace) {
        guard asking == nil else { return }
        triageTriggers &+= 1
        asking = place
    }
}

private struct InboxList: View {
    let model: Model
    let only: String?
    let clearFilter: () -> Void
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
                            ReachWords(reached: machine.reached) {
                                luned.reconnect(machine.at.via)
                            }
                            .font(.subheadline)
                        }
                    }
                }
            }
            if !flows.isEmpty {
                Section {
                    ForEach(flows, id: \.seat) { alert in
                        FlowRow(
                            alert: alert,
                            isBusy: flowBusy.contains(alert.seat),
                            onControl: { control in onFlowControl(control, alert) }
                        )
                    }
                } header: {
                    InboxSectionHeader(title: "Flows", count: flows.count, tint: Palette.accent)
                }
            }
            Section {
                if waiting.isEmpty {
                    ContentUnavailableView {
                        Label("No agents waiting", systemImage: "tray")
                    } description: {
                        if let only {
                            Text("No agents on \(only) need your attention right now.")
                        } else {
                            Text("All watched agents are running or idle.")
                        }
                    } actions: {
                        if only != nil {
                            Button("Show every machine", action: clearFilter)
                                .touchTarget()
                        }
                    }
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
        .refreshable { await luned.refresh() }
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
