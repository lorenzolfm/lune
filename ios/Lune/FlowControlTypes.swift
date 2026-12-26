import LunePhone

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
