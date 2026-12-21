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
        expectedTerminal = .exact(entry.terminal?.key)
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
            && expectedTerminal.matches(current.terminal?.key)
    }
}

struct FlowControlFeedback {
    let announcements: AnnouncementBus
    let onSensory: (SensoryFeedback) -> Void
    let onFailure: (String) -> Void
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
        feedback: FlowControlFeedback
    ) {
        precondition(
            harness == nil || control.supportsHarnessSwitch,
            "only resume and retryStep accept a harness override")
        guard !busy.contains(target.seat) else { return }
        feedback.onSensory(.impact(weight: .light))
        if control == .abort {
            pendingAbort = target
        } else {
            execute(control, harness: harness, on: target, in: luned, feedback: feedback)
        }
    }

    func dismissAbort() {
        pendingAbort = nil
    }

    func confirmAbort(
        of target: FlowControlTarget,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        execute(.abort, on: target, in: luned, feedback: feedback)
    }

    private func execute(
        _ control: FlowControl,
        harness: Harness? = nil,
        on target: FlowControlTarget,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        precondition(target.flow.controls.contains(control))
        precondition(harness == nil || control.supportsHarnessSwitch)
        guard busy.insert(target.seat).inserted else { return }
        if control.isDestructive {
            feedback.onSensory(.warning)
        }
        let pending = feedback.announcements.post(
            control.busySpoken(worktree: target.worktreeName),
            settles: AnnouncementBus.busySettle)
        Task {
            defer {
                let removed = busy.remove(target.seat)
                assert(
                    removed != nil,
                    "the worktree must stay busy until the flow request finishes")
            }
            guard target.matchesCurrent(in: luned, offering: control) else {
                feedback.announcements.cancel(pending)
                feedback.onFailure("The flow changed. Check its current state and try again.")
                feedback.onSensory(.error)
                return
            }
            do {
                try await luned.controlFlow(
                    on: target.seat.machine, worktree: target.seat.worktree, control: control,
                    harness: harness)
                feedback.announcements.post(
                    control.completedSpoken(worktree: target.worktreeName, harness: harness))
                feedback.onSensory(.success)
            } catch {
                feedback.announcements.cancel(pending)
                feedback.onFailure(reason(error))
                feedback.onSensory(.error)
            }
        }
    }

    func runBusy(
        on seat: WorktreeSeat,
        sensory: SensoryFeedback,
        busyAnnouncement: Spoken,
        feedback: FlowControlFeedback,
        operation: @escaping () async throws -> Spoken?
    ) {
        guard busy.insert(seat).inserted else { return }
        feedback.onSensory(sensory)
        let pending = feedback.announcements.post(
            busyAnnouncement, settles: AnnouncementBus.busySettle)
        Task {
            defer {
                let removed = busy.remove(seat)
                assert(
                    removed != nil,
                    "the worktree must stay busy until the flow request finishes")
            }
            do {
                if let completion = try await operation() {
                    feedback.announcements.post(completion)
                } else {
                    feedback.announcements.cancel(pending)
                }
                feedback.onSensory(.success)
            } catch {
                feedback.announcements.cancel(pending)
                feedback.onFailure(reason(error))
                feedback.onSensory(.error)
            }
        }
    }
}

struct FlowControlButtons: View {
    let controls: [FlowControl]
    let state: FlowState
    let disabled: Bool
    let perform: (FlowControl, Harness?) -> Void

    var body: some View {
        ForEach(controls, id: \.self) { control in
            let title = control.title(for: state)
            Button(
                title,
                systemImage: control.systemImage,
                role: control.isDestructive ? .destructive : nil
            ) {
                perform(control, nil)
            }
            .disabled(disabled)
            if control.supportsHarnessSwitch {
                Menu("\(title) with harness", systemImage: control.systemImage) {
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
    let state: FlowState
    let label: String
    let disabled: Bool
    let perform: (FlowControl, Harness?) -> Void

    var body: some View {
        Menu {
            FlowControlButtons(
                controls: controls,
                state: state,
                disabled: disabled,
                perform: perform
            )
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
    let feedback: FlowControlFeedback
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
                coordinator.confirmAbort(of: target, in: luned, feedback: feedback)
            }
        } message: { target in
            Text("This stops the active flow on \(target.worktreeName).")
        }
    }
}

extension View {
    func flowAbortConfirmation(
        _ coordinator: FlowControlCoordinator,
        feedback: FlowControlFeedback
    ) -> some View {
        modifier(FlowAbortConfirmationModifier(coordinator: coordinator, feedback: feedback))
    }
}
