import LunePhone
import SwiftUI

enum StartFlowChoice: Equatable {
    case auto
    case interactive
    case held

    var action: ProjectFlowAction {
        switch self {
        case .auto: .start(interactive: false)
        case .interactive: .start(interactive: true)
        case .held: .startHeld
        }
    }
}

struct StartFlowMenuButtons: View {
    let isEnabled: Bool
    let start: (StartFlowChoice) -> Void

    var body: some View {
        Button("Start PR flow (auto)", systemImage: "bolt") {
            start(.auto)
        }
        .disabled(!isEnabled)
        Button("Start PR flow (interactive)", systemImage: "play.circle") {
            start(.interactive)
        }
        .disabled(!isEnabled)
        Button("Start PR flow (held)…", systemImage: "hand.raised") {
            start(.held)
        }
        .disabled(!isEnabled)
    }
}

enum ProjectFlowAction {
    case start(interactive: Bool, landHold: LandHold = .unheld)
    case startHeld
    case control(FlowControl, harness: Harness?, flow: Flow)
    case editHold(flow: Flow)
    case clearHold(flow: Flow)
    case moveFlow(target: MoveFlowTarget, flow: Flow)
    case clearStartAfter(flow: Flow)

    var failureTitle: String {
        switch self {
        case .start, .startHeld: "Couldn’t start flow"
        case .control, .editHold, .clearHold, .moveFlow, .clearStartAfter:
            FlowControlFeedback.updateFailureTitle
        }
    }
}

struct HeldStart: Identifiable {
    let worktree: Worktree

    var id: UInt64 { worktree.id }
}

struct HeldStartSheet: View {
    let machine: String
    let worktree: Worktree
    let start: (_ interactive: Bool, _ landHold: LandHold) -> Void
    let onCancel: () -> Void
    @State private var interactive = false

    var body: some View {
        LandHoldSheet(
            title: "Start held PR flow",
            message: "Start a PR flow on \(worktree.name) that pauses before landing.",
            submitLabel: "Start",
            seat: WorktreeSeat(machine: machine, worktree: worktree.id),
            options: {
                Section("Mode") {
                    Picker("Flow mode", selection: $interactive) {
                        Text("Auto").tag(false)
                        Text("Interactive").tag(true)
                    }
                    .pickerStyle(.segmented)
                    .sensoryFeedback(.selection, trigger: interactive)
                }
            },
            onSubmit: { start(interactive, $0) },
            onCancel: onCancel
        )
    }
}

enum WorktreeBusy: Equatable {
    case closing
    case updatingFlow

    var label: String {
        switch self {
        case .closing: "Closing…"
        case .updatingFlow: "Updating…"
        }
    }
}

struct WorktreeHeader: View {
    let worktree: Worktree
    let ask: () -> Void
    let busy: WorktreeBusy?
    let reached: Bool
    let performFlow: (ProjectFlowAction) -> Void
    let close: () -> Void

    var body: some View {
        AdaptiveRowHeader(alignment: .center) {
            VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                AdaptiveStack(spacing: Palette.Spacing.inline) {
                    Text(worktree.name)
                        .font(Palette.Typography.rowTitle)
                        .textCase(nil)
                    if let badge = badgeOf(tally: worktree.tally, folded: false) {
                        BadgeMark(badge: badge)
                    }
                }
                if let flow = worktree.flow.active {
                    FlowBadge(flow: flow)
                }
                let caption = [worktree.checkout?.words, worktree.seen.words].compactMap { $0 }
                if !caption.isEmpty {
                    Text(caption.joined(separator: " · "))
                        .font(Palette.Typography.metadata)
                        .textCase(nil)
                }
                if let flow = worktree.flow.active, let startLine = flow.startAfterLine {
                    Label(startLine, systemImage: "clock")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.flow(.queued))
                        .textCase(nil)
                        .adaptiveLineLimit(2)
                }
                if let flow = worktree.flow.active, let holdLine = flow.pendingLandHoldLine {
                    Label(holdLine, systemImage: "hand.raised")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.flow(.held(noticeDismissed: false)))
                        .textCase(nil)
                        .adaptiveLineLimit(2)
                }
                if let flow = worktree.flow.active, flow.showsDetail,
                    let detail = flow.displayDetail
                {
                    Text(detail)
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.flow(flow.state))
                        .textCase(nil)
                        .adaptiveLineLimit(2)
                } else if let why = worktree.flow.unread {
                    Label(why, systemImage: "exclamationmark.triangle")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.mute)
                        .textCase(nil)
                        .adaptiveLineLimit(2)
                }
                if let waiting = worktree.flow.active?.awaitingIdleText {
                    InlineBusyLabel(waiting)
                        .textCase(nil)
                }
            }
        } trailing: {
            AdaptiveStack(spacing: Palette.Spacing.inline) {
                if let busy {
                    InlineBusyLabel(busy.label)
                        .textCase(nil)
                }
                actionsMenu
            }
        }
    }

    private var actionsMenu: some View {
        let actionsDisabled = !MachineReachability.canMutate(
            reached: reached, busy: busy != nil)
        return Menu {
            if let flow = worktree.flow.active, flow.hasMenuActions {
                Section("Flow") {
                    FlowControlButtons(
                        flow: flow,
                        disabled: actionsDisabled,
                        perform: { control, harness in
                            performFlow(.control(control, harness: harness, flow: flow))
                        },
                        onEditHold: {
                            performFlow(.editHold(flow: flow))
                        },
                        onClearHold: {
                            performFlow(.clearHold(flow: flow))
                        },
                        onMoveFlow: { target in
                            performFlow(.moveFlow(target: target, flow: flow))
                        },
                        onClearStartAfter: {
                            performFlow(.clearStartAfter(flow: flow))
                        }
                    )
                }
            }
            if worktree.flow.canStartNew {
                Section("Flow") {
                    StartFlowMenuButtons(isEnabled: !actionsDisabled) {
                        performFlow($0.action)
                    }
                }
            }
            Button("Ask here", systemImage: "bubble.left", action: ask)
                .disabled(busy == .closing)
            Button("Close worktree", systemImage: "xmark", role: .destructive, action: close)
                .disabled(actionsDisabled)
        } label: {
            Image(systemName: "ellipsis.circle")
                .accessibilityLabel(Self.menuAccessibilityLabel(for: worktree.name))
                .touchTarget()
        }
    }

    static func menuAccessibilityLabel(for name: String) -> String {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "Worktree actions" : "Worktree actions for \(trimmed)"
    }
}
