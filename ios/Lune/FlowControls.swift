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

    var headline: String { flow.title ?? worktreeName }

    var spokenHeadline: String {
        guard let number = flow.upNext else { return headline }
        return "\(number), \(headline)"
    }

    var placeLine: String {
        headline == worktreeName
            ? "\(project.name) · \(machine)"
            : "\(project.name) · \(worktreeName) · \(machine)"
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

    var canManageQueue: Bool {
        isQueued
    }

    var canClearStartAfter: Bool {
        isQueued && startAfter != nil
    }

    var hasMenuActions: Bool {
        !controls.isEmpty || canSwitchHarness || landHoldEditable || canManageQueue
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
    static let updateFailureTitle = "Couldn’t update flow"

    let announcements: AnnouncementBus
    let onSensory: (SensoryFeedback) -> Void
    let onFailure: (String) -> Void

    func confirmReached(_ machine: String, in luned: Luned) -> Bool {
        guard let blocked = luned.blockedReason(on: machine) else { return true }
        onFailure(blocked)
        onSensory(.error)
        return false
    }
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
        guard feedback.confirmReached(target.seat.machine, in: luned) else { return }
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
        guard !busy.contains(target.seat), target.flow.landHoldEditable else { return }
        pendingHoldEdit = target
    }

    func dismissHoldEdit() {
        pendingHoldEdit = nil
    }

    func submitHoldEdit(
        of target: FlowControlTarget,
        reason: String,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        pendingHoldEdit = nil
        guard feedback.confirmReached(target.seat.machine, in: luned) else { return }
        runBusy(
            on: target.seat,
            sensory: .impact(weight: .light),
            busyAnnouncement: Spoken("Updating land hold on \(target.worktreeName)…", .low),
            feedback: feedback,
            operation: {
                _ = try await luned.setFlowHold(
                    on: target.seat.machine,
                    worktree: target.seat.worktree,
                    landHold: .manual(reason: reason)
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
        guard feedback.confirmReached(target.seat.machine, in: luned) else { return }
        runBusy(
            on: target.seat,
            sensory: .impact(weight: .light),
            busyAnnouncement: Spoken("Clearing land hold on \(target.worktreeName)…", .low),
            feedback: feedback,
            operation: {
                _ = try await luned.setFlowHold(
                    on: target.seat.machine,
                    worktree: target.seat.worktree,
                    landHold: .unheld
                )
                return Spoken("Cleared land hold on \(target.worktreeName)")
            }
        )
    }

    func moveFlow(
        _ target: FlowControlTarget,
        to destination: MoveFlowTarget,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        guard !busy.contains(target.seat) else { return }
        guard feedback.confirmReached(target.seat.machine, in: luned) else { return }
        let busyText: String
        let doneText: String
        switch destination {
        case .first:
            busyText = "Moving \(target.worktreeName) to first…"
            doneText = "Moved \(target.worktreeName) to first"
        case .last:
            busyText = "Moving \(target.worktreeName) to last…"
            doneText = "Moved \(target.worktreeName) to last"
        case .before, .after:
            busyText = "Moving \(target.worktreeName)…"
            doneText = "Moved \(target.worktreeName)"
        }
        runBusy(
            on: target.seat,
            sensory: .impact(weight: .light),
            busyAnnouncement: Spoken(busyText, .low),
            feedback: feedback,
            operation: {
                _ = try await luned.moveFlow(
                    on: target.seat.machine,
                    worktree: target.seat.worktree,
                    target: destination
                )
                return Spoken(doneText)
            }
        )
    }

    func clearStartAfter(
        of target: FlowControlTarget,
        in luned: Luned,
        feedback: FlowControlFeedback
    ) {
        guard !busy.contains(target.seat) else { return }
        guard feedback.confirmReached(target.seat.machine, in: luned) else { return }
        runBusy(
            on: target.seat,
            sensory: .impact(weight: .light),
            busyAnnouncement: Spoken(
                "Clearing start dependency on \(target.worktreeName)…", .low),
            feedback: feedback,
            operation: {
                _ = try await luned.clearStartAfter(
                    on: target.seat.machine,
                    worktree: target.seat.worktree
                )
                return Spoken("Cleared start dependency on \(target.worktreeName)")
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
        guard feedback.confirmReached(target.seat.machine, in: luned) else { return }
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
