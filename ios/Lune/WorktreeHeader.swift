import LunePhone
import SwiftUI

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

struct StartHeldFlowAlert: ViewModifier {
    @Binding var worktree: Worktree?
    let start: (Worktree, Bool, String) -> Void
    @State private var reason = ""

    func body(content: Content) -> some View {
        content
            .alert(
                "Start held PR flow",
                isPresented: Binding(
                    get: { worktree != nil },
                    set: {
                        if !$0 {
                            worktree = nil
                            reason = ""
                        }
                    }
                ),
                presenting: worktree
            ) { target in
                TextField("Optional hold reason", text: $reason)
                Button("Start (auto)") {
                    let entered = reason
                    worktree = nil
                    reason = ""
                    start(target, false, entered)
                }
                Button("Start (interactive)") {
                    let entered = reason
                    worktree = nil
                    reason = ""
                    start(target, true, entered)
                }
                Button("Cancel", role: .cancel) {
                    worktree = nil
                    reason = ""
                }
            } message: { target in
                Text("Start a PR flow on \(target.name) that pauses before landing.")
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
        HStack {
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
                    InlineBusyLabel(waiting, announces: false)
                        .textCase(nil)
                }
            }
            Spacer()
            if let busy {
                InlineBusyLabel(busy.label, announces: false)
                    .textCase(nil)
            }
            let actionsDisabled = !MachineReachability.canMutate(
                reached: reached, busy: busy != nil)
            Menu {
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
                        Button("Start PR flow (auto)", systemImage: "bolt") {
                            performFlow(.start(interactive: false))
                        }
                        .disabled(actionsDisabled)
                        Button("Start PR flow (interactive)", systemImage: "play.circle") {
                            performFlow(.start(interactive: true))
                        }
                        .disabled(actionsDisabled)
                        Button("Start PR flow (held)…", systemImage: "hand.raised") {
                            performFlow(.startHeld)
                        }
                        .disabled(actionsDisabled)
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
    }

    static func menuAccessibilityLabel(for name: String) -> String {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "Worktree actions" : "Worktree actions for \(trimmed)"
    }
}
