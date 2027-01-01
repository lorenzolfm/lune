import LunePhone
import SwiftUI

struct FlowControlButtons: View {
    let flow: Flow
    let disabled: Bool
    let perform: (FlowControl, Harness?) -> Void
    var onEditHold: (() -> Void)?
    var onClearHold: (() -> Void)?
    var onMoveFlow: ((MoveFlowTarget) -> Void)?
    var onClearStartAfter: (() -> Void)?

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
        if flow.canManageQueue, let onMoveFlow {
            Button("Move to first", systemImage: "arrow.up.to.line") {
                onMoveFlow(.first)
            }
            .disabled(disabled)
            Button("Move to last", systemImage: "arrow.down.to.line") {
                onMoveFlow(.last)
            }
            .disabled(disabled)
        }
        if flow.startAfter != nil, let onClearStartAfter {
            Button(
                "Clear start dependency",
                systemImage: "clock.badge.xmark",
                action: onClearStartAfter
            )
            .disabled(disabled)
        }
        if flow.landHoldEditable, let onEditHold {
            Button(
                flow.hasLandHold ? "Edit land hold…" : "Hold before land…",
                systemImage: "hand.raised",
                action: onEditHold
            )
            .disabled(disabled)
        }
        if flow.landHoldEditable, flow.pendingLandHold != nil, let onClearHold {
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
    var onEditHold: (() -> Void)?
    var onClearHold: (() -> Void)?
    var onMoveFlow: ((MoveFlowTarget) -> Void)?
    var onClearStartAfter: (() -> Void)?

    var body: some View {
        Menu {
            FlowControlButtons(
                flow: flow,
                disabled: disabled,
                perform: perform,
                onEditHold: onEditHold,
                onClearHold: onClearHold,
                onMoveFlow: onMoveFlow,
                onClearStartAfter: onClearStartAfter
            )
        } label: {
            Image(systemName: "ellipsis.circle")
                .accessibilityLabel(label)
                .touchTarget()
        }
        .buttonStyle(.borderless)
        .disabledWithoutOpeningRow(disabled)
    }
}

private struct FlowAbortConfirmationModifier: ViewModifier {
    let coordinator: FlowControlCoordinator
    let feedback: FlowControlFeedback
    @Environment(Luned.self) private var luned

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
            .modifier(FlowReleaseHoldModifier(coordinator: coordinator, feedback: feedback))
            .modifier(FlowHoldEditModifier(coordinator: coordinator, feedback: feedback))
            .dismissOnPushRoute {
                coordinator.dismissAbort()
                coordinator.dismissReleaseHold()
                coordinator.dismissHoldEdit()
            }
    }
}

private struct FlowReleaseHoldModifier: ViewModifier {
    let coordinator: FlowControlCoordinator
    let feedback: FlowControlFeedback
    @Environment(Luned.self) private var luned

    func body(content: Content) -> some View {
        content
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
    }
}

private struct FlowHoldEditModifier: ViewModifier {
    let coordinator: FlowControlCoordinator
    let feedback: FlowControlFeedback
    @Environment(Luned.self) private var luned

    func body(content: Content) -> some View {
        content
            .sheet(
                item: Binding(
                    get: { coordinator.pendingHoldEdit },
                    set: { if $0 == nil { coordinator.dismissHoldEdit() } }
                )
            ) { target in
                let draft = target.flow.landHoldDraft(
                    for: target.seat, flows: luned.model?.flows ?? [])
                LandHoldSheet(
                    title: target.flow.holdEditTitle,
                    message: target.flow.holdEditMessage(worktree: target.worktreeName),
                    submitLabel: "Save hold",
                    seat: target.seat,
                    initialKind: draft.kind,
                    initialReason: draft.reason,
                    initialAfter: draft.after,
                    options: { EmptyView() },
                    onSubmit: { landHold in
                        coordinator.submitHoldEdit(
                            of: target, landHold: landHold, in: luned, feedback: feedback)
                    },
                    onCancel: { coordinator.dismissHoldEdit() }
                )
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
