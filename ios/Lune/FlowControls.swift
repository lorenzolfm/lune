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

struct HarnessOption: Equatable {
    let harness: Harness
    let title: String
    let isEnabled: Bool
}

extension Flow {
    var isPaused: Bool {
        if case .paused = state { true } else { false }
    }

    var canSwitchHarness: Bool {
        !canStartNew && (!isPaused || controls.contains(where: \.supportsHarnessSwitch))
    }

    var hasMenuActions: Bool {
        !controls.isEmpty || canSwitchHarness
    }

    var switchHarnessControl: FlowControl {
        if controls.contains(.resume) {
            .resume
        } else if controls.contains(.retryStep) {
            .retryStep
        } else {
            .resume
        }
    }

    func allowsHarness(_ candidate: Harness) -> Bool {
        !overnight || candidate.allowedForOvernight
    }

    var harnessOptions: [HarnessOption] {
        Harness.choices.map { candidate in
            let allowed = allowsHarness(candidate)
            let suffix = harnessSuffix(for: candidate, allowed: allowed)
            return HarnessOption(
                harness: candidate,
                title: "\(candidate.title)\(suffix)",
                isEnabled: allowed)
        }
    }

    private func harnessSuffix(for candidate: Harness, allowed: Bool) -> String {
        if !allowed {
            return " · unavailable overnight"
        }
        let isCurrent = harness == candidate
        if isCurrent && harnessNext != nil {
            return " · current (clears next)"
        }
        if isCurrent {
            return " · current"
        }
        if harnessNext == candidate {
            return " · next"
        }
        return ""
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

    func matchesCurrent(
        in luned: Luned, offering control: FlowControl, harness: Harness? = nil
    ) -> Bool {
        guard let current = luned.model?.flows.first(where: { $0.seat == seat }) else {
            return false
        }
        let offered: Bool
        if let harness {
            offered =
                control.supportsHarnessSwitch
                && current.flow.canSwitchHarness
                && current.flow.allowsHarness(harness)
                && (!current.flow.isPaused || current.flow.controls.contains(control))
        } else {
            offered = current.flow.controls.contains(control)
        }
        return current.project.id == project
            && current.flow == flow
            && offered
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
        if let harness {
            precondition(control.supportsHarnessSwitch)
            precondition(target.flow.canSwitchHarness)
            precondition(target.flow.allowsHarness(harness))
            precondition(!target.flow.isPaused || target.flow.controls.contains(control))
        } else {
            precondition(target.flow.controls.contains(control))
        }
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
            guard target.matchesCurrent(in: luned, offering: control, harness: harness) else {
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
    let flow: Flow
    let disabled: Bool
    let perform: (FlowControl, Harness?) -> Void

    var body: some View {
        ForEach(flow.controls, id: \.self) { control in
            let title = control.title(for: flow.state)
            Button(
                title,
                systemImage: control.systemImage,
                role: control.isDestructive ? .destructive : nil
            ) {
                perform(control, nil)
            }
            .disabled(disabled)
        }
        if flow.canSwitchHarness {
            Menu("Switch harness", systemImage: "arrow.triangle.2.circlepath") {
                ForEach(flow.harnessOptions, id: \.harness) { option in
                    Button {
                        perform(flow.switchHarnessControl, option.harness)
                    } label: {
                        Label(option.title, image: "harness-\(option.harness.program)")
                    }
                    .disabled(disabled || !option.isEnabled)
                }
            }
            .disabled(disabled)
        }
    }
}

struct FlowControlMenu: View {
    let flow: Flow
    let label: String
    let disabled: Bool
    let perform: (FlowControl, Harness?) -> Void

    var body: some View {
        Menu {
            FlowControlButtons(flow: flow, disabled: disabled, perform: perform)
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
