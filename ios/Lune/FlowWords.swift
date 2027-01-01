import Foundation
import LunePhone

struct LandHoldDraft: Equatable {
    let kind: LandHoldKind
    let reason: String
    let after: LandAfterChoice
}

extension WorktreeFlow {
    var active: Flow? {
        if case .active(let flow) = self { flow } else { nil }
    }

    var unread: String? {
        if case .unread(let why) = self { why } else { nil }
    }

    var canStartNew: Bool {
        switch self {
        case .none: true
        case .active(let flow): flow.canStartNew
        case .unread: false
        }
    }
}

extension FlowState {
    var isNoticeDismissed: Bool {
        switch self {
        case .paused(let noticeDismissed), .held(let noticeDismissed):
            noticeDismissed
        case .queued, .running, .landing, .waitingForGithub, .waitingForAgentQuota,
            .waitingInteractive, .confirmMerge, .merged, .readyToMerge, .reviewed:
            false
        }
    }
}

extension Flow {
    var harnessWords: (shown: String, spoken: String)? {
        switch (harness, harnessNext) {
        case (nil, nil): nil
        case (let now?, nil): (now.title, now.title)
        case (nil, let next?): ("→ \(next.title)", "switching to \(next.title)")
        case (let now?, let next?):
            ("\(now.title) → \(next.title)", "\(now.title), switching to \(next.title)")
        }
    }

    var canStartNew: Bool {
        switch state {
        case .merged, .readyToMerge, .reviewed: true
        case .queued, .running, .landing, .waitingForGithub, .waitingForAgentQuota,
            .waitingInteractive, .held, .confirmMerge, .paused:
            false
        }
    }

    var isHeld: Bool {
        if case .held = state { true } else { false }
    }

    var hasLandHold: Bool {
        isHeld || pendingLandHold != nil
    }

    var startAfterLine: String? {
        startAfter.map { "Starts after \($0)" }
    }

    var pendingLandHoldLine: String? {
        guard !isHeld, let hold = pendingLandHold else { return nil }
        if let landAfter {
            return "Lands after \(landAfter)"
        }
        return "Hold before land: \(hold)"
    }

    var holdEditTitle: String {
        hasLandHold ? "Edit land hold" : "Hold before land"
    }

    func landHoldDraft(for seat: WorktreeSeat, flows: [FlowEntry]) -> LandHoldDraft {
        if let landAfter {
            let activeFlows = flows.landingBefore(seat)
            let after: LandAfterChoice
            if let match = activeFlows.first(where: { $0.worktreeName == landAfter }) {
                after = .flow(worktree: match.worktree)
            } else {
                after = .typed(landAfter)
            }
            return LandHoldDraft(kind: .landAfter, reason: "", after: after)
        }
        if hasLandHold {
            let reason = isHeld ? (detail ?? "") : (pendingLandHold ?? "")
            return LandHoldDraft(kind: .manual, reason: reason, after: .typed(""))
        }
        return LandHoldDraft(kind: .manual, reason: "", after: .typed(""))
    }

    func holdEditMessage(worktree: String) -> String {
        let pause = "Pause \(worktree) before landing until released."
        guard let current = isHeld ? detail : pendingLandHold else { return pause }
        return "\(pause) This replaces the current hold: \(current)"
    }

    var releaseHoldConfirmationDetail: String {
        if let detail, !detail.isEmpty {
            return detail
        }
        return "Manual hold before land."
    }

    var swipeControls: [FlowControl] {
        let priority: [FlowControl] = [.pause, .resume, .takeOver]
        let offered = controls.filter { !($0 == .advance && isHeld) }
        let others = offered.filter { !priority.contains($0) && !$0.isDestructive }
        let swipe = Array((priority.filter(offered.contains) + others).prefix(3))
        assert(Set(swipe).count == swipe.count)
        assert(swipe.allSatisfy { !$0.isDestructive && offered.contains($0) })
        assert(!isHeld || !swipe.contains(.advance))
        return swipe
    }

    var showsDetail: Bool {
        switch state {
        case .paused(let noticeDismissed), .held(let noticeDismissed): !noticeDismissed
        case .confirmMerge, .queued, .waitingForGithub, .waitingForAgentQuota: true
        case .running, .landing, .waitingInteractive, .merged, .readyToMerge, .reviewed: false
        }
    }

    var awaitingIdleText: String? {
        awaitingIdle.map { "Waiting: \($0)" }
    }

    var awaitingIdleMenuText: String? {
        awaitingIdle.map { "Recovery unavailable: \($0)" }
    }

    var displayDetail: String? {
        guard let resetsAt = limitResetsAt else { return detail }
        switch state {
        case .waitingForAgentQuota:
            let formatted = resetsAt.formatted(date: .abbreviated, time: .shortened)
            return "Waiting for agent quota · Resets \(formatted)"
        case .waitingForGithub:
            let formatted = resetsAt.formatted(date: .abbreviated, time: .shortened)
            return "Waiting for GitHub rate limit · Resets \(formatted)"
        case .queued, .running, .landing, .waitingInteractive, .held, .confirmMerge, .paused,
            .merged, .readyToMerge, .reviewed:
            return detail
        }
    }
}

extension FlowControl {
    var title: String {
        switch self {
        case .advance: "Advance"
        case .autoRest: "Auto the rest"
        case .pause: "Pause"
        case .resume: "Resume"
        case .retryStep: "Retry step"
        case .skipStep: "Skip step"
        case .takeOver: "Take over"
        case .dismissNotice: "Dismiss notice"
        case .abort: "Abort flow"
        }
    }

    func title(for state: FlowState) -> String {
        if self == .pause, state == .waitingForAgentQuota {
            return "Cancel auto-resume"
        }
        if self == .advance, case .held = state {
            return "Release hold & land"
        }
        return title
    }

    func systemImage(for state: FlowState) -> String {
        if self == .advance, case .held = state {
            return "hand.raised.slash"
        }
        return systemImage
    }

    var systemImage: String {
        switch self {
        case .advance: "forward.frame"
        case .autoRest: "bolt"
        case .pause: "pause"
        case .resume: "play"
        case .retryStep: "arrow.clockwise"
        case .skipStep: "forward.end"
        case .takeOver: "person.fill"
        case .dismissNotice: "bell.slash"
        case .abort: "xmark.octagon"
        }
    }

    var isDestructive: Bool {
        self == .abort
    }

    var supportsHarnessSwitch: Bool {
        self == .resume || self == .retryStep
    }
}
