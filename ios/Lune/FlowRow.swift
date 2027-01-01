import Foundation
import LunePhone
import SwiftUI

struct FlowRow: View {
    let entry: FlowEntry
    let busy: Bool
    let perform: (FlowControl, Harness?) -> Void
    let onEditHold: () -> Void
    let onClearHold: () -> Void
    let onMoveFlow: (MoveFlowTarget) -> Void
    let onClearStartAfter: () -> Void
    @Environment(Luned.self) private var luned

    var body: some View {
        let actionsDisabled = !MachineReachability.canMutate(
            reached: luned.isMachineReached(entry.machine), busy: busy)
        HStack {
            Group {
                if let target = entry.terminal {
                    let terminal = target.key
                    if luned.agent(at: terminal) != nil {
                        NavigationLink(value: terminal) { row }
                    } else {
                        NavigationLink(
                            value: TerminalPlace(
                                terminal: terminal,
                                title: target.title)
                        ) {
                            row
                        }
                    }
                } else {
                    NavigationLink(
                        value: ProjectSeat(machine: entry.machine, project: entry.project.id)
                    ) {
                        row
                    }
                    .accessibilityHint("Opens the project. This flow has no active terminal.")
                }
            }
            if entry.flow.hasMenuActions {
                FlowControlMenu(
                    flow: entry.flow,
                    label: "Flow actions for \(entry.headline)",
                    disabled: actionsDisabled,
                    perform: perform,
                    onEditHold: onEditHold,
                    onClearHold: onClearHold,
                    onMoveFlow: onMoveFlow,
                    onClearStartAfter: onClearStartAfter
                )
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            if !actionsDisabled {
                ForEach(entry.flow.swipeControls, id: \.self) { control in
                    Button(
                        control.title(for: entry.flow.state),
                        systemImage: control.systemImage(for: entry.flow.state)
                    ) { perform(control, nil) }
                    .tint(control == .takeOver ? Palette.fillBlue : Palette.fillAccent)
                }
            }
        }
        .contextMenu {
            if !actionsDisabled {
                FlowControlButtons(
                    flow: entry.flow,
                    disabled: false,
                    perform: perform,
                    onEditHold: onEditHold,
                    onClearHold: onClearHold,
                    onMoveFlow: onMoveFlow,
                    onClearStartAfter: onClearStartAfter
                )
            }
        }
    }

    private var row: some View {
        let flow = entry.flow
        return VStack(alignment: .leading, spacing: 7) {
            AdaptiveRowHeader {
                Label {
                    Text(entry.headline)
                } icon: {
                    if let number = flow.upNext {
                        Text("\(number)").monospacedDigit()
                    } else {
                        Image(systemName: "arrow.triangle.branch")
                    }
                }
                .font(Palette.Typography.rowTitle)
                .accessibilityLabel(entry.spokenHeadline)
            } trailing: {
                if busy {
                    InlineBusyLabel("Updating…")
                } else if let since = flow.since {
                    FlowAgeLabel(since: since)
                }
            }
            HStack(spacing: 7) {
                StatusDot(tint: Palette.flow(flow.state))
                AdaptiveStack(spacing: 7) {
                    Text(flow.progress).font(Palette.Typography.rowSubtitle)
                    if let harnesses = flow.harnessWords {
                        Text(harnesses.shown)
                            .font(Palette.Typography.metadata)
                            .foregroundStyle(Palette.mute)
                            .accessibilityLabel(harnesses.spoken)
                    }
                }
            }
            if !flow.state.isNoticeDismissed, let detail = flow.displayDetail {
                Text(detail)
                    .font(Palette.Typography.rowSubtitle)
                    .foregroundStyle(Palette.mute)
                    .adaptiveLineLimit(2)
            }
            if let startAfterLine = flow.startAfterLine {
                Label(startAfterLine, systemImage: "clock")
                    .font(Palette.Typography.metadata)
                    .foregroundStyle(Palette.flow(.queued))
                    .adaptiveLineLimit(2)
            }
            if let holdLine = flow.pendingLandHoldLine {
                Label(holdLine, systemImage: "hand.raised")
                    .font(Palette.Typography.metadata)
                    .foregroundStyle(Palette.flow(.held(noticeDismissed: false)))
                    .adaptiveLineLimit(2)
            }
            if let waiting = flow.awaitingIdleText {
                InlineBusyLabel(waiting)
            }
            Text(entry.placeLine)
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
        }
    }
}

private struct FlowAgeLabel: View {
    let since: Date

    var body: some View {
        TimelineView(.everyMinute) { clock in
            let age = Duration.seconds(max(0, clock.date.timeIntervalSince(since)))
            Text(
                age,
                format: .units(
                    allowed: [.days, .hours, .minutes], width: .abbreviated,
                    maximumUnitCount: 2, fractionalPart: .hide(rounded: .down))
            )
            .font(Palette.Typography.metadata)
            .foregroundStyle(Palette.mute)
            .monospacedDigit()
        }
    }
}
