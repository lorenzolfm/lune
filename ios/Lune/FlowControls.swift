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

enum HarnessSwitchMode: Equatable {
    case active
    case paused(FlowControl)

    var control: FlowControl {
        switch self {
        case .active: .resume
        case .paused(let control): control
        }
    }
}

extension Flow {
    var harnessSwitchMode: HarnessSwitchMode? {
        switch state {
        case .merged, .readyToMerge, .reviewed:
            nil
        case .paused, .waitingForGithub, .waitingForAgentQuota:
            if controls.contains(.resume) {
                .paused(.resume)
            } else if controls.contains(.retryStep) {
                .paused(.retryStep)
            } else {
                nil
            }
        case .queued, .running, .landing, .waitingInteractive, .held, .confirmMerge:
            .active
        }
    }

    var canSwitchHarness: Bool {
        harnessSwitchMode != nil
    }

    var hasMenuActions: Bool {
        !controls.isEmpty || canSwitchHarness || canEditLandHold
            || awaitingIdleMenuText != nil
    }

    var switchHarnessControl: FlowControl? {
        harnessSwitchMode?.control
    }

    func allowsHarness(_ candidate: Harness) -> Bool {
        !overnight || candidate.allowedForOvernight()
    }

    func acceptsHarnessSwitch(control: FlowControl, harness: Harness) -> Bool {
        guard let mode = harnessSwitchMode, allowsHarness(harness) else { return false }
        switch mode {
        case .active:
            return control == .resume
        case .paused:
            return control.supportsHarnessSwitch && controls.contains(control)
        }
    }

    func busySpoken(control: FlowControl, harness: Harness?, worktree: String) -> Spoken {
        if harness != nil, harnessSwitchMode == .active {
            return Spoken("Switching harness on \(worktree)…", .low)
        }
        return control.busySpoken(worktree: worktree)
    }

    func completedSpoken(control: FlowControl, harness: Harness?, worktree: String) -> Spoken {
        if let harness, harnessSwitchMode == .active {
            return Spoken("Switched harness on \(worktree) to \(harness.title)")
        }
        return control.completedSpoken(worktree: worktree, harness: harness)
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
            offered = current.flow.acceptsHarnessSwitch(control: control, harness: harness)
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
    private(set) var pendingReleaseHold: FlowControlTarget?
    private(set) var pendingHoldEdit: FlowControlTarget?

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
        } else if control == .advance, target.flow.isHeld {
            pendingReleaseHold = target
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

    func dismissReleaseHold() {
        pendingReleaseHold = nil
    }

    func confirmReleaseHold(
        of target: FlowControlTarget,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        pendingReleaseHold = nil
        execute(.advance, on: target, in: luned, feedback: feedback)
    }

    func beginHoldEdit(on target: FlowControlTarget) {
        guard !busy.contains(target.seat), target.flow.canEditLandHold else { return }
        pendingHoldEdit = target
    }

    func dismissHoldEdit() {
        pendingHoldEdit = nil
    }

    func submitHoldEdit(
        of target: FlowControlTarget,
        reason: String?,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        pendingHoldEdit = nil
        let trimmed = reason?.trimmingCharacters(in: .whitespacesAndNewlines)
        let normalized = trimmed?.isEmpty == false ? trimmed : nil
        runBusy(
            on: target.seat,
            sensory: .impact(weight: .light),
            busyAnnouncement: Spoken("Updating land hold on \(target.worktreeName)…", .low),
            feedback: feedback,
            operation: {
                _ = try await luned.setFlowHold(
                    on: target.seat.machine,
                    worktree: target.seat.worktree,
                    holdBeforeLand: true,
                    reason: normalized
                )
                return Spoken("Updated land hold on \(target.worktreeName)")
            }
        )
    }

    func clearHold(
        of target: FlowControlTarget,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        runBusy(
            on: target.seat,
            sensory: .impact(weight: .light),
            busyAnnouncement: Spoken("Clearing land hold on \(target.worktreeName)…", .low),
            feedback: feedback,
            operation: {
                _ = try await luned.setFlowHold(
                    on: target.seat.machine,
                    worktree: target.seat.worktree,
                    holdBeforeLand: false,
                    reason: nil
                )
                return Spoken("Cleared land hold on \(target.worktreeName)")
            }
        )
    }

    private func execute(
        _ control: FlowControl,
        harness: Harness? = nil,
        on target: FlowControlTarget,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        if let harness {
            precondition(
                target.flow.acceptsHarnessSwitch(control: control, harness: harness),
                "harness switch must match the flow's switch mode and overnight eligibility")
        } else {
            precondition(target.flow.controls.contains(control))
        }
        guard busy.insert(target.seat).inserted else { return }
        if control.isDestructive {
            feedback.onSensory(.warning)
        }
        let pending = feedback.announcements.post(
            target.flow.busySpoken(
                control: control, harness: harness, worktree: target.worktreeName),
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
                    target.flow.completedSpoken(
                        control: control, harness: harness, worktree: target.worktreeName))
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
    var onEditHold: (() -> Void)? = nil
    var onClearHold: (() -> Void)? = nil

    var body: some View {
        if let waiting = flow.awaitingIdleMenuText {
            Button(waiting, systemImage: "clock") {}
                .disabled(true)
        }
        ForEach(flow.controls, id: \.self) { control in
            let title = control.title(for: flow.state)
            Button(
                title,
                systemImage: control.systemImage(for: flow.state),
                role: control.isDestructive ? .destructive : nil
            ) {
                perform(control, nil)
            }
            .disabled(disabled)
        }
        if flow.canEditLandHold, let onEditHold {
            Button(
                flow.hasLandHold ? "Edit land hold…" : "Hold before land…",
                systemImage: "hand.raised",
                action: onEditHold
            )
            .disabled(disabled)
        }
        if flow.canEditLandHold, flow.pendingLandHold != nil, let onClearHold {
            Button(
                "Clear land hold",
                systemImage: "hand.raised.slash",
                action: onClearHold
            )
            .disabled(disabled)
        }
        if let switchControl = flow.switchHarnessControl {
            Menu("Switch harness", systemImage: "arrow.triangle.2.circlepath") {
                ForEach(flow.harnessOptions, id: \.harness) { option in
                    Button {
                        perform(switchControl, option.harness)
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
    var onEditHold: (() -> Void)? = nil
    var onClearHold: (() -> Void)? = nil

    var body: some View {
        Menu {
            FlowControlButtons(
                flow: flow,
                disabled: disabled,
                perform: perform,
                onEditHold: onEditHold,
                onClearHold: onClearHold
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
    @State private var holdReason = ""

    func body(content: Content) -> some View {
        content
            .confirmationDialog(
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
            .confirmationDialog(
                "Release hold & land \(coordinator.pendingReleaseHold?.worktreeName ?? "this worktree")?",
                isPresented: Binding(
                    get: { coordinator.pendingReleaseHold != nil },
                    set: { if !$0 { coordinator.dismissReleaseHold() } }
                ),
                titleVisibility: .visible,
                presenting: coordinator.pendingReleaseHold
            ) { target in
                Button("Release hold & land") {
                    coordinator.confirmReleaseHold(of: target, in: luned, feedback: feedback)
                }
            } message: { target in
                Text(target.flow.releaseHoldConfirmationDetail)
            }
            .alert(
                "Hold before land",
                isPresented: Binding(
                    get: { coordinator.pendingHoldEdit != nil },
                    set: {
                        if !$0 {
                            coordinator.dismissHoldEdit()
                            holdReason = ""
                        }
                    }
                ),
                presenting: coordinator.pendingHoldEdit
            ) { target in
                TextField("Optional hold reason", text: $holdReason)
                Button("Save hold") {
                    let entered = holdReason
                    holdReason = ""
                    coordinator.submitHoldEdit(
                        of: target, reason: entered, in: luned, feedback: feedback)
                }
                Button("Cancel", role: .cancel) {
                    holdReason = ""
                    coordinator.dismissHoldEdit()
                }
            } message: { target in
                Text("Pause \(target.worktreeName) before landing until released.")
            }
            .onChange(of: coordinator.pendingHoldEdit) { _, target in
                if let target {
                    holdReason = target.flow.pendingLandHold ?? target.flow.detail ?? ""
                }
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
