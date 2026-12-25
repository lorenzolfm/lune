import LunePhone
import SwiftUI

enum FlowGroup: String, CaseIterable {
    case needsYou = "Needs you"
    case running = "Running"
    case landing = "Landing"
    case waiting = "Waiting"
    case upNext = "Up next"
    case paused = "Paused"
    case done = "Done today"
}

extension FlowState {
    var group: FlowGroup {
        switch self {
        case .paused(let noticeDismissed), .held(let noticeDismissed):
            noticeDismissed ? .paused : .needsYou
        case .waitingInteractive, .confirmMerge:
            .needsYou
        case .waitingForGithub, .waitingForAgentQuota:
            .waiting
        case .running: .running
        case .landing: .landing
        case .queued: .upNext
        case .merged, .readyToMerge, .reviewed: .done
        }
    }
}

enum OvernightQueueRefresh: Equatable {
    case idle
    case load([String])

    init(visible: Bool, active: Bool, reached: [String]) {
        guard visible, active, !reached.isEmpty else {
            self = .idle
            return
        }
        self = .load(reached)
    }
}

struct FlowsView: View {
    let model: Model
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.scenePhase) private var scenePhase
    @State private var flowCoordinator = FlowControlCoordinator()
    @State private var overnightCoordinator = OvernightQueueCoordinator()
    @State private var confirmation: DestructiveConfirmation?
    @State private var failed: ActionFailure?
    @State private var sensory = SensoryCue()

    var body: some View {
        TimelineView(.everyMinute) { clock in
            let away = model.machines.filter { !$0.reached.isReached }
            let visible = model.flows.filter { entry in
                guard entry.flow.state.group == .done, let since = entry.flow.since else {
                    return true
                }
                return clock.date.timeIntervalSince(since) <= 86_400
            }
            let groups = Dictionary(grouping: visible, by: \.flow.state.group)
            let overnight = overnightCoordinator.entries(for: model.machines)
            let overnightFailures = overnightCoordinator.failures(for: model.machines)
            let hasStaleFlows = visible.contains { entry in
                away.contains { $0.name == entry.machine }
            }
            let hasStaleOvernight = overnight.contains { entry in
                away.contains { $0.name == entry.machine }
            }
            MoonList {
                OfflineMachinesSection(
                    machines: away,
                    staleFooter: MachineReachability.flowsStaleFooter(
                        hasStaleFlows: hasStaleFlows,
                        hasStaleOvernight: hasStaleOvernight)
                )
                if visible.isEmpty && overnight.isEmpty && overnightFailures.isEmpty {
                    Section {
                        ContentUnavailableView {
                            if away.isEmpty {
                                Label("No recent flows", systemImage: "arrow.triangle.branch")
                            } else {
                                Label(
                                    "Flow status incomplete",
                                    systemImage: "wifi.exclamationmark")
                            }
                        } description: {
                            if away.isEmpty {
                                Text("Start a flow from a worktree in Work.")
                            } else {
                                Text("Active flows will appear here when machines reconnect.")
                            }
                        }
                    }
                }
                ForEach(FlowGroup.allCases, id: \.self) { group in
                    if let rows = groups[group] {
                        Section {
                            ForEach(rows, id: \.seat) { entry in
                                FlowRow(
                                    entry: entry, now: clock.date,
                                    busy: flowCoordinator.isBusy(entry.seat),
                                    perform: { control, harness in
                                        flowCoordinator.request(
                                            control,
                                            harness: harness,
                                            on: FlowControlTarget(entry: entry),
                                            in: luned,
                                            feedback: flowFeedback(
                                                failureTitle: FlowControlFeedback
                                                    .updateFailureTitle)
                                        )
                                    },
                                    onEditHold: {
                                        flowCoordinator.beginHoldEdit(
                                            on: FlowControlTarget(entry: entry))
                                    },
                                    onClearHold: {
                                        flowCoordinator.clearHold(
                                            of: FlowControlTarget(entry: entry),
                                            in: luned,
                                            feedback: flowFeedback(
                                                failureTitle: FlowControlFeedback
                                                    .updateFailureTitle)
                                        )
                                    },
                                    onMoveFlow: { target in
                                        flowCoordinator.moveFlow(
                                            FlowControlTarget(entry: entry),
                                            to: target,
                                            in: luned,
                                            feedback: flowFeedback(
                                                failureTitle: FlowControlFeedback
                                                    .updateFailureTitle)
                                        )
                                    },
                                    onClearStartAfter: {
                                        flowCoordinator.clearStartAfter(
                                            of: FlowControlTarget(entry: entry),
                                            in: luned,
                                            feedback: flowFeedback(
                                                failureTitle: FlowControlFeedback
                                                    .updateFailureTitle)
                                        )
                                    }
                                )
                            }
                        } header: {
                            InboxSectionHeader(
                                title: group.rawValue, count: rows.count,
                                hue: group == .needsYou ? .accent : .mute)
                        }
                    }
                }
                OvernightQueueSection(
                    entries: overnight,
                    failures: overnightFailures,
                    reachedMachines: Set(reachedMachines),
                    loadingMachines: overnightCoordinator.loading,
                    busyOrders: overnightCoordinator.busyOrders,
                    pruningMachines: overnightCoordinator.pruningMachines,
                    onRemove: { machine, order in
                        let key = OvernightOrderKey(machine: machine, issueUrl: order.issueUrl)
                        guard order.canRemove,
                            MachineReachability.canMutate(
                                reached: luned.isMachineReached(machine),
                                busy: overnightCoordinator.busyOrders.contains(key))
                        else {
                            return
                        }
                        confirmation = .removeOvernightOrder(
                            "#\(order.issueNumber) · \(order.repository)",
                            on: machine
                        ) {
                            overnightCoordinator.remove(
                                order,
                                on: machine,
                                in: luned,
                                feedback: flowFeedback(
                                    failureTitle: "Couldn’t update overnight queue")
                            )
                        }
                    },
                    onPrune: { machine, count in
                        guard count > 0,
                            MachineReachability.canMutate(
                                reached: luned.isMachineReached(machine),
                                busy: overnightCoordinator.pruningMachines.contains(machine))
                        else { return }
                        confirmation = .clearOvernightOrders(count: count, on: machine) {
                            overnightCoordinator.prune(
                                on: machine,
                                in: luned,
                                feedback: flowFeedback(
                                    failureTitle: "Couldn’t update overnight queue")
                            )
                        }
                    },
                    onRetry: { machine in
                        Task {
                            await overnightCoordinator.load(
                                on: machine,
                                in: luned,
                                announcements: announcements
                            )
                        }
                    }
                )
            }
            .refreshable {
                await luned.refresh()
                await loadOvernightQueues(on: reachedMachines)
            }
        }
        .onAppear { overnightCoordinator.isVisible = true }
        .onDisappear { overnightCoordinator.isVisible = false }
        .task(id: overnightRefresh) { [overnightRefresh] in
            guard case .load(let machines) = overnightRefresh else { return }
            await loadOvernightQueues(on: machines)
        }
        .onChange(of: knownMachines) {
            overnightCoordinator.pruneRemoved(keeping: knownMachines)
        }
        .destructiveConfirmation($confirmation)
        .flowAbortConfirmation(
            flowCoordinator,
            feedback: flowFeedback(failureTitle: FlowControlFeedback.updateFailureTitle)
        )
        .actionFailureAlert($failed)
        .sensoryCue(sensory)
        .announceOfflineMachines(model.machines)
    }

    private func flowFeedback(failureTitle: String) -> FlowControlFeedback {
        FlowControlFeedback(
            announcements: announcements,
            onSensory: { sensory.fire($0) },
            onFailure: { failed = ActionFailure(failureTitle, detail: $0) }
        )
    }

    private var knownMachines: [String] {
        model.machines.map(\.name)
    }

    private var reachedMachines: [String] {
        model.machines.filter(\.reached.isReached).map(\.name)
    }

    private var overnightRefresh: OvernightQueueRefresh {
        OvernightQueueRefresh(
            visible: overnightCoordinator.isVisible,
            active: scenePhase == .active,
            reached: reachedMachines
        )
    }

    private func loadOvernightQueues(on machines: [String]) async {
        await overnightCoordinator.loadAll(
            on: machines,
            keeping: knownMachines,
            in: luned,
            announcements: announcements
        )
    }
}

private struct FlowRow: View {
    let entry: FlowEntry
    let now: Date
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
            ForEach(entry.flow.swipeControls, id: \.self) { control in
                Button(
                    control.title(for: entry.flow.state),
                    systemImage: control.systemImage(for: entry.flow.state)
                ) { perform(control, nil) }
                .tint(control == .takeOver ? Palette.fillBlue : Palette.fillAccent)
                .disabled(actionsDisabled)
            }
        }
        .contextMenu {
            FlowControlButtons(
                flow: entry.flow,
                disabled: actionsDisabled,
                perform: perform,
                onEditHold: onEditHold,
                onClearHold: onClearHold,
                onMoveFlow: onMoveFlow,
                onClearStartAfter: onClearStartAfter
            )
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
                    InlineBusyLabel("Updating…", announces: false)
                } else if let since = flow.since {
                    let age = Duration.seconds(max(0, now.timeIntervalSince(since)))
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
            HStack(spacing: 7) {
                StatusDot(tint: Palette.flow(flow.state), status: flow.state.group.rawValue)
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
                InlineBusyLabel(waiting, announces: false)
            }
            Text(entry.placeLine)
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
        }
    }
}
