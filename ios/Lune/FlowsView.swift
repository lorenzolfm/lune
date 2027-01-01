import Foundation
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

enum FlowsEmptyState: Equatable {
    case none
    case loadingOvernight
    case noRecentFlows
    case incomplete

    init(
        hasVisibleFlows: Bool,
        hasOvernight: Bool,
        hasOvernightFailures: Bool,
        isLoadingOvernight: Bool,
        hasAwayMachines: Bool
    ) {
        guard !hasVisibleFlows, !hasOvernight, !hasOvernightFailures else {
            self = .none
            return
        }
        if isLoadingOvernight {
            self = .loadingOvernight
        } else if hasAwayMachines {
            self = .incomplete
        } else {
            self = .noRecentFlows
        }
    }
}

struct FlowsSchedule {
    private static let doneVisibilityInterval: TimeInterval = 86_400

    let visibleFlows: [FlowEntry]
    let nextDeadline: Date?

    init(_ flows: [FlowEntry], at now: Date) {
        var earliestEnd: Date?
        visibleFlows = flows.filter { entry in
            guard entry.flow.state.group == .done, let since = entry.flow.since else {
                return true
            }
            let visibleThrough = since.addingTimeInterval(Self.doneVisibilityInterval)
            guard now <= visibleThrough else { return false }
            earliestEnd = min(earliestEnd ?? visibleThrough, visibleThrough)
            return true
        }
        nextDeadline = earliestEnd.map {
            Date(timeIntervalSinceReferenceDate: $0.timeIntervalSinceReferenceDate.nextUp)
        }
        if let nextDeadline {
            assert(nextDeadline > now)
            assert(!visibleFlows.isEmpty)
        }
    }
}

struct FlowsView: View {
    let slice: FlowsSlice
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.scenePhase) private var scenePhase
    @State private var flowCoordinator = FlowControlCoordinator()
    @State private var overnightCoordinator = OvernightQueueCoordinator()
    @State private var confirmation: DestructiveConfirmation?
    @State private var failed: ActionFailure?
    @State private var sensory = SensoryCue()
    @State private var surface = UUID()
    @State private var referenceDate = Date()

    var body: some View {
        let away = slice.machines.filter { !$0.reached.isReached }
        let schedule = FlowsSchedule(slice.flows, at: max(referenceDate, .now))
        let groups = Dictionary(grouping: schedule.visibleFlows, by: \.flow.state.group)
        let overnight = overnightCoordinator.entries(for: slice.machines)
        let overnightFailures = overnightCoordinator.failures(for: slice.machines)
        let awayNames = Set(away.map(\.name))
        let emptyState = FlowsEmptyState(
            hasVisibleFlows: !schedule.visibleFlows.isEmpty,
            hasOvernight: !overnight.isEmpty,
            hasOvernightFailures: !overnightFailures.isEmpty,
            isLoadingOvernight: overnightCoordinator.isLoading(for: slice.machines),
            hasAwayMachines: !away.isEmpty
        )
        MoonList {
            OfflineMachinesSection(
                machines: away,
                staleFooter: MachineReachability.flowsStaleFooter(
                    hasStaleFlows: schedule.visibleFlows.contains {
                        awayNames.contains($0.machine)
                    },
                    hasStaleOvernight: overnight.contains { awayNames.contains($0.machine) })
            )
            switch emptyState {
            case .none:
                EmptyView()
            case .loadingOvernight:
                Section {
                    LabeledProgressView("Loading overnight queue")
                }
            case .noRecentFlows:
                Section {
                    ContentUnavailableView {
                        Label("No recent flows", systemImage: "arrow.triangle.branch")
                    } description: {
                        Text("Start a flow from a worktree in Work.")
                    }
                }
            case .incomplete:
                Section {
                    ContentUnavailableView {
                        Label(
                            "Flow status incomplete",
                            systemImage: "wifi.exclamationmark")
                    } description: {
                        Text("Active flows will appear here when machines reconnect.")
                    }
                }
            }
            ForEach(FlowGroup.allCases, id: \.self) { group in
                if let rows = groups[group] {
                    Section {
                        ForEach(rows, id: \.seat) { entry in
                            FlowRow(
                                entry: entry,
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
                    guard
                        order.isRemoveEnabled(
                            reached: luned.isMachineReached(machine),
                            busy: overnightCoordinator.busyOrders.contains(key))
                    else { return }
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
                    overnightCoordinator.retry(
                        on: machine,
                        reached: luned.isMachineReached(machine),
                        in: luned,
                        announcements: announcements,
                        onSensory: { sensory.fire($0) }
                    )
                }
            )
        }
        .refreshable {
            referenceDate = Date()
            await luned.refresh()
            await loadOvernightQueues(on: reachedMachines)
        }
        .advancesReferenceDate($referenceDate, at: schedule.nextDeadline)
        .onAppear {
            overnightCoordinator.surface = surface
            overnightCoordinator.isVisible = true
        }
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
        .announceOfflineMachines(slice.machines, surface: surface)
    }
}

extension FlowsView {
    private func flowFeedback(failureTitle: String) -> FlowControlFeedback {
        FlowControlFeedback(
            announcements: announcements,
            onSensory: { sensory.fire($0) },
            onFailure: { failed = ActionFailure(failureTitle, detail: $0) }
        )
    }

    private var knownMachines: [String] {
        slice.machines.map(\.name)
    }

    private var reachedMachines: [String] {
        slice.machines.filter(\.reached.isReached).map(\.name)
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
