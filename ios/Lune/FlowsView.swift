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

struct FlowsStaleStatus: Equatable {
    let flows: Bool
    let overnight: Bool
}

enum FlowsSchedule {
    static let doneVisibilityInterval: TimeInterval = 86_400

    static func isVisible(_ entry: FlowEntry, at now: Date) -> Bool {
        guard entry.flow.state.group == .done, let since = entry.flow.since else {
            return true
        }
        return now.timeIntervalSince(since) <= doneVisibilityInterval
    }

    static func visibleFlows(_ flows: [FlowEntry], at now: Date) -> [FlowEntry] {
        flows.filter { isVisible($0, at: now) }
    }

    static func nextDeadline(for flows: [FlowEntry], after now: Date) -> Date? {
        flows.lazy.compactMap { entry -> Date? in
            guard entry.flow.state.group == .done,
                let since = entry.flow.since,
                now.timeIntervalSince(since) <= doneVisibilityInterval
            else {
                return nil
            }
            return since.addingTimeInterval(doneVisibilityInterval)
        }.min()
    }

    static func staleStatus(
        visibleFlows: [FlowEntry],
        overnightEntries: [OvernightQueueEntry],
        awayMachines: [Machine]
    ) -> FlowsStaleStatus {
        let awayNames = Set(awayMachines.map(\.name))
        return FlowsStaleStatus(
            flows: visibleFlows.contains { awayNames.contains($0.machine) },
            overnight: overnightEntries.contains { awayNames.contains($0.machine) }
        )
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
        let visible = FlowsSchedule.visibleFlows(slice.flows, at: referenceDate)
        let nextDeadline = FlowsSchedule.nextDeadline(for: slice.flows, after: referenceDate)
        let groups = Dictionary(grouping: visible, by: \.flow.state.group)
        let overnight = overnightCoordinator.entries(for: slice.machines)
        let overnightFailures = overnightCoordinator.failures(for: slice.machines)
        let stale = FlowsSchedule.staleStatus(
            visibleFlows: visible,
            overnightEntries: overnight,
            awayMachines: away
        )
        let emptyState = FlowsEmptyState(
            hasVisibleFlows: !visible.isEmpty,
            hasOvernight: !overnight.isEmpty,
            hasOvernightFailures: !overnightFailures.isEmpty,
            isLoadingOvernight: overnightCoordinator.isLoading(for: slice.machines),
            hasAwayMachines: !away.isEmpty
        )
        MoonList {
            OfflineMachinesSection(
                machines: away,
                staleFooter: MachineReachability.flowsStaleFooter(
                    hasStaleFlows: stale.flows,
                    hasStaleOvernight: stale.overnight)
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
        .task(id: nextDeadline) {
            guard let deadline = nextDeadline else { return }
            let delay = max(0, deadline.timeIntervalSinceNow)
            if delay > 0 {
                try? await Task.sleep(for: .seconds(delay))
            }
            guard !Task.isCancelled else { return }
            referenceDate = max(Date(), deadline.addingTimeInterval(0.001))
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active {
                referenceDate = Date()
            }
        }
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
