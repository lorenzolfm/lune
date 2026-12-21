import LunePhone
import Observation
import SwiftUI

struct WorktreeSeat: Hashable {
    let machine: String
    let worktree: UInt64
}

extension FlowEntry {
    var seat: WorktreeSeat {
        WorktreeSeat(machine: machine, worktree: worktree)
    }
}

enum ExpectedTerminal: Equatable {
    case any
    case exact(TerminalKey?)

    func matches(_ terminal: TerminalKey?) -> Bool {
        switch self {
        case .any: true
        case .exact(let expected): terminal == expected
        }
    }
}

struct FlowControlTarget: Equatable {
    let seat: WorktreeSeat
    let project: UInt64
    let worktreeName: String
    let flow: Flow
    let expectedTerminal: ExpectedTerminal

    init(entry: FlowEntry) {
        seat = entry.seat
        project = entry.project.id
        worktreeName = entry.worktreeName
        flow = entry.flow
        expectedTerminal = .exact(entry.terminal)
    }

    init(seat: ProjectSeat, worktree: Worktree, flow: Flow) {
        self.seat = WorktreeSeat(machine: seat.machine, worktree: worktree.id)
        project = seat.project
        worktreeName = worktree.name
        self.flow = flow
        expectedTerminal = .any
    }

    func matchesCurrent(in luned: Luned, offering control: FlowControl) -> Bool {
        guard let current = luned.model?.flows.first(where: { $0.seat == seat }) else {
            return false
        }
        return current.project.id == project
            && current.flow == flow
            && current.flow.controls.contains(control)
            && expectedTerminal.matches(current.terminal)
    }
}

@Observable
final class FlowControlCoordinator {
    private(set) var busy: Set<WorktreeSeat> = []
    private(set) var pendingAbort: FlowControlTarget?

    func isBusy(_ seat: WorktreeSeat) -> Bool {
        busy.contains(seat)
    }

    func request(
        _ control: FlowControl,
        harness: Harness? = nil,
        on target: FlowControlTarget,
        in luned: Luned,
        onSensory: @escaping (SensoryFeedback) -> Void,
        onAnnounce: @escaping (Spoken) -> Void,
        onFailure: @escaping (String) -> Void
    ) {
        guard !busy.contains(target.seat) else { return }
        onSensory(.impact(weight: .light))
        if control == .abort {
            pendingAbort = target
        } else {
            execute(
                control, harness: harness, on: target, in: luned,
                onSensory: onSensory, onAnnounce: onAnnounce, onFailure: onFailure)
        }
    }

    func dismissAbort() {
        pendingAbort = nil
    }

    func confirmAbort(
        of target: FlowControlTarget,
        in luned: Luned,
        onSensory: @escaping (SensoryFeedback) -> Void,
        onAnnounce: @escaping (Spoken) -> Void,
        onFailure: @escaping (String) -> Void
    ) {
        execute(
            .abort, on: target, in: luned,
            onSensory: onSensory, onAnnounce: onAnnounce, onFailure: onFailure)
    }

    private func execute(
        _ control: FlowControl,
        harness: Harness? = nil,
        on target: FlowControlTarget,
        in luned: Luned,
        onSensory: @escaping (SensoryFeedback) -> Void,
        onAnnounce: @escaping (Spoken) -> Void,
        onFailure: @escaping (String) -> Void
    ) {
        precondition(target.flow.controls.contains(control))
        precondition(harness == nil || control.supportsHarnessSwitch)
        guard busy.insert(target.seat).inserted else { return }
        if control.isDestructive {
            onSensory(.warning)
        }
        onAnnounce(control.busySpoken(worktree: target.worktreeName))
        Task {
            defer {
                let removed = busy.remove(target.seat)
                assert(
                    removed != nil,
                    "the worktree must stay busy until the flow request finishes")
            }
            guard target.matchesCurrent(in: luned, offering: control) else {
                onFailure("The flow changed. Check its current state and try again.")
                onSensory(.error)
                return
            }
            do {
                try await luned.controlFlow(
                    on: target.seat.machine, worktree: target.seat.worktree, control: control,
                    harness: harness)
                onAnnounce(control.completedSpoken(worktree: target.worktreeName, harness: harness))
                onSensory(.success)
            } catch {
                onFailure(reason(error))
                onSensory(.error)
            }
        }
    }

    func runBusy(
        on seat: WorktreeSeat,
        sensory: SensoryFeedback,
        busyAnnouncement: Spoken,
        onSensory: @escaping (SensoryFeedback) -> Void,
        onAnnounce: @escaping (Spoken) -> Void,
        onFailure: @escaping (String) -> Void,
        operation: @escaping () async throws -> Spoken?
    ) {
        guard busy.insert(seat).inserted else { return }
        onSensory(sensory)
        onAnnounce(busyAnnouncement)
        Task {
            defer {
                let removed = busy.remove(seat)
                assert(
                    removed != nil,
                    "the worktree must stay busy until the flow request finishes")
            }
            do {
                if let completion = try await operation() {
                    onAnnounce(completion)
                }
                onSensory(.success)
            } catch {
                onFailure(reason(error))
                onSensory(.error)
            }
        }
    }
}

struct FlowControlButtons: View {
    let controls: [FlowControl]
    let disabled: Bool
    let perform: (FlowControl, Harness?) -> Void

    var body: some View {
        ForEach(controls, id: \.self) { control in
            Button(
                control.title,
                systemImage: control.systemImage,
                role: control.isDestructive ? .destructive : nil
            ) {
                perform(control, nil)
            }
            .disabled(disabled)
            if control.supportsHarnessSwitch {
                Menu("\(control.title) with harness", systemImage: control.systemImage) {
                    ForEach(Harness.choices, id: \.self) { harness in
                        Button {
                            perform(control, harness)
                        } label: {
                            Label(harness.title, image: "harness-\(harness.program)")
                        }
                        .disabled(disabled)
                    }
                }
                .disabled(disabled)
            }
        }
    }
}

struct FlowControlMenu: View {
    let controls: [FlowControl]
    let label: String
    let disabled: Bool
    let perform: (FlowControl, Harness?) -> Void

    var body: some View {
        Menu {
            FlowControlButtons(controls: controls, disabled: disabled, perform: perform)
        } label: {
            Image(systemName: "ellipsis.circle")
                .accessibilityLabel(label)
                .touchTarget()
        }
        .buttonStyle(.borderless)
    }
}

private struct FlowAbortConfirmationModifier: ViewModifier {
    let coordinator: FlowControlCoordinator
    let onSensory: (SensoryFeedback) -> Void
    let onAnnounce: (Spoken) -> Void
    let onFailure: (String) -> Void
    @Environment(Luned.self) private var luned

    func body(content: Content) -> some View {
        content.confirmationDialog(
            "Abort flow on \(coordinator.pendingAbort?.worktreeName ?? "this worktree")?",
            isPresented: Binding(
                get: { coordinator.pendingAbort != nil },
                set: { if !$0 { coordinator.dismissAbort() } }
            ),
            titleVisibility: .visible,
            presenting: coordinator.pendingAbort
        ) { target in
            Button(FlowControl.abort.title, role: .destructive) {
                coordinator.confirmAbort(
                    of: target, in: luned,
                    onSensory: onSensory, onAnnounce: onAnnounce, onFailure: onFailure)
            }
        } message: { target in
            Text("This stops the active flow on \(target.worktreeName).")
        }
    }
}

extension View {
    func flowAbortConfirmation(
        _ coordinator: FlowControlCoordinator,
        onSensory: @escaping (SensoryFeedback) -> Void,
        onAnnounce: @escaping (Spoken) -> Void,
        onFailure: @escaping (String) -> Void
    ) -> some View {
        modifier(
            FlowAbortConfirmationModifier(
                coordinator: coordinator,
                onSensory: onSensory,
                onAnnounce: onAnnounce,
                onFailure: onFailure))
    }
}
