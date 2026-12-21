import LunePhone
import SwiftUI

private enum FlowGroup: String, CaseIterable {
    case needsYou = "Needs you"
    case running = "Running"
    case landing = "Landing"
    case waiting = "Waiting"
    case queued = "Queued"
    case paused = "Paused"
    case done = "Done today"
}

extension FlowEntry {
    fileprivate var group: FlowGroup {
        switch flow.state {
        case .paused(let noticeDismissed):
            noticeDismissed ? .paused : .needsYou
        case .waitingInteractive, .held, .confirmMerge:
            .needsYou
        case .waitingForGithub, .waitingForAgentQuota:
            .waiting
        case .running: .running
        case .landing: .landing
        case .queued: .queued
        case .merged, .readyToMerge, .reviewed: .done
        }
    }
}

func staleOfflineFooter(hasStaleFlows: Bool, hasStaleOvernight: Bool) -> String? {
    switch (hasStaleFlows, hasStaleOvernight) {
    case (true, true):
        "Flows and overnight queues from offline machines may be out of date until they reconnect."
    case (true, false):
        "Flows from offline machines may be out of date until they reconnect."
    case (false, true):
        "Overnight queues from offline machines may be out of date until they reconnect."
    case (false, false):
        nil
    }
}

struct FlowsView: View {
    let model: Model
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @State private var flowCoordinator = FlowControlCoordinator()
    @State private var confirmation: DestructiveConfirmation?
    @State private var failed: ActionFailure?
    @State private var sensory = SensoryCue()
    @State private var overnightQueues: [String: OvernightQueue] = [:]
    @State private var overnightErrors: [String: String] = [:]
    @State private var loadingOvernight: Set<String> = []
    @State private var overnightChanges: [String: Int] = [:]
    @State private var busyOvernight: Set<OvernightOrderKey> = []
    @State private var pruningOvernight: Set<String> = []
    @State private var isVisible = false

    var body: some View {
        TimelineView(.everyMinute) { clock in
            let away = model.machines.filter { !$0.reached.isReached }
            let visible = model.flows.filter { entry in
                guard entry.group == .done, let since = entry.flow.since else { return true }
                return clock.date.timeIntervalSince(since) <= 86_400
            }
            let groups = Dictionary(grouping: visible, by: \.group)
            let overnight = model.machines.compactMap { machine in
                overnightQueues[machine.name].map {
                    OvernightQueueEntry(machine: machine.name, queue: $0)
                }
            }.filter(\.hasContent)
            let overnightFailures = model.machines
                .filter(\.reached.isReached)
                .compactMap { machine in
                    overnightErrors[machine.name].map {
                        OvernightQueueFailure(machine: machine.name, message: $0)
                    }
                }
            let hasStaleFlows = visible.contains { entry in
                away.contains { $0.name == entry.machine }
            }
            let hasStaleOvernight = overnight.contains { entry in
                away.contains { $0.name == entry.machine }
            }
            MoonList {
                OfflineMachinesSection(
                    machines: away,
                    staleFooter: staleOfflineFooter(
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
                                    busy: flowCoordinator.isBusy(entry.seat)
                                ) { control, harness in
                                    flowCoordinator.request(
                                        control,
                                        harness: harness,
                                        on: FlowControlTarget(entry: entry),
                                        in: luned,
                                        feedback: flowFeedback(failureTitle: "Couldn’t update flow")
                                    )
                                }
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
                    loadingMachines: loadingOvernight,
                    busyOrders: busyOvernight,
                    pruningMachines: pruningOvernight,
                    onRemove: { machine, order in
                        guard order.state != .starting else { return }
                        confirmation = .removeOvernightOrder(
                            "#\(order.issueNumber) · \(order.repository)",
                            on: machine
                        ) {
                            removeOvernight(order, on: machine)
                        }
                    },
                    onPrune: { machine, count in
                        confirmation = .clearOvernightOrders(count: count, on: machine) {
                            pruneOvernight(on: machine)
                        }
                    },
                    onRetry: { machine in
                        Task { await loadOvernightQueue(on: machine) }
                    }
                )
            }
            .refreshable {
                await luned.refresh()
                await loadOvernightQueues()
            }
        }
        .onAppear { isVisible = true }
        .onDisappear { isVisible = false }
        .task(id: reachedMachines) {
            await loadOvernightQueues()
        }
        .destructiveConfirmation($confirmation)
        .flowAbortConfirmation(
            flowCoordinator,
            feedback: flowFeedback(failureTitle: "Couldn’t abort flow")
        )
        .actionFailureAlert($failed)
        .sensoryCue(sensory)
    }

    private func flowFeedback(failureTitle: String) -> FlowControlFeedback {
        FlowControlFeedback(
            announcements: announcements,
            onSensory: { sensory.fire($0) },
            onFailure: { failed = ActionFailure(failureTitle, detail: $0) }
        )
    }

    private var reachedMachines: [String] {
        model.machines.filter(\.reached.isReached).map(\.name)
    }

    private func loadOvernightQueues() async {
        await withTaskGroup(of: Void.self) { group in
            for machine in reachedMachines {
                group.addTask { await loadOvernightQueue(on: machine) }
            }
        }
    }

    private func loadOvernightQueue(on machine: String) async {
        guard loadingOvernight.insert(machine).inserted else { return }
        defer { loadingOvernight.remove(machine) }
        let changes = overnightChanges[machine]
        do {
            let queue = try await luned.overnightQueue(on: machine)
            guard !Task.isCancelled, overnightChanges[machine] == changes else { return }
            overnightErrors.removeValue(forKey: machine)
            if let queue {
                let previous = overnightQueues[machine]
                overnightQueues[machine] = queue
                announceOvernightChanges(on: machine, from: previous, to: queue)
            } else {
                overnightQueues.removeValue(forKey: machine)
            }
        } catch {
            guard !Task.isCancelled, overnightChanges[machine] == changes else { return }
            overnightErrors[machine] = reason(error)
        }
    }

    private func changeOvernightQueue(
        on machine: String, _ change: OvernightChange, busy: Spoken, completed: Spoken
    ) async {
        sensory.fire(.impact(weight: .light))
        let pending = announcements.post(busy, settles: AnnouncementBus.busySettle)
        do {
            let queue = try await luned.changeOvernightQueue(on: machine, change)
            let previous = overnightQueues[machine]
            overnightChanges[machine, default: 0] += 1
            overnightErrors.removeValue(forKey: machine)
            overnightQueues[machine] = queue
            announcements.post(completed)
            announceOvernightChanges(on: machine, from: previous, to: queue)
            sensory.fire(.success)
        } catch {
            announcements.cancel(pending)
            failed = ActionFailure("Couldn’t update overnight queue", detail: reason(error))
            sensory.fire(.error)
            await loadOvernightQueue(on: machine)
        }
    }

    private func announceOvernightChanges(
        on machine: String, from previous: OvernightQueue?, to current: OvernightQueue
    ) {
        guard isVisible else { return }
        let before = previous.map { OvernightQueueEntry(machine: machine, queue: $0) }
        let after = OvernightQueueEntry(machine: machine, queue: current)
        for spoken in after.spoken(since: before) {
            announcements.post(spoken)
        }
    }

    private func removeOvernight(_ order: OvernightOrder, on machine: String) {
        guard order.state != .starting else { return }
        let key = OvernightOrderKey(machine: machine, issueUrl: order.issueUrl)
        guard busyOvernight.insert(key).inserted else { return }
        Task {
            await changeOvernightQueue(
                on: machine,
                .remove(issueUrl: order.issueUrl),
                busy: Spoken.removingOvernightOrder(order),
                completed: Spoken.removedOvernightOrder(order)
            )
            busyOvernight.remove(key)
        }
    }

    private func pruneOvernight(on machine: String) {
        guard pruningOvernight.insert(machine).inserted else { return }
        Task {
            await changeOvernightQueue(
                on: machine,
                .clearNeedingYou,
                busy: Spoken.clearingOvernightOrders(on: machine),
                completed: Spoken.clearedOvernightOrders(on: machine)
            )
            pruningOvernight.remove(machine)
        }
    }
}

private struct FlowRow: View {
    let entry: FlowEntry
    let now: Date
    let busy: Bool
    let perform: (FlowControl, Harness?) -> Void
    @Environment(Luned.self) private var luned

    var body: some View {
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
                    label: "Flow actions for \(entry.worktreeName)",
                    disabled: busy,
                    perform: perform
                )
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            ForEach(swipeControls, id: \.self) { control in
                Button(
                    control.title(for: entry.flow.state),
                    systemImage: control.systemImage
                ) { perform(control, nil) }
                .tint(control == .takeOver ? Palette.fillBlue : Palette.fillAccent)
                .disabled(busy)
            }
        }
        .contextMenu {
            FlowControlButtons(flow: entry.flow, disabled: busy, perform: perform)
        }
    }

    private var swipeControls: [FlowControl] {
        let priority: [FlowControl] = [.pause, .resume, .takeOver]
        let offered = entry.flow.controls
        let others = offered.filter { !priority.contains($0) && !$0.isDestructive }
        let swipe = Array((priority.filter(offered.contains) + others).prefix(3))
        assert(Set(swipe).count == swipe.count)
        assert(swipe.allSatisfy { !$0.isDestructive && offered.contains($0) })
        return swipe
    }

    private var row: some View {
        let flow = entry.flow
        return VStack(alignment: .leading, spacing: 7) {
            AdaptiveRowHeader {
                Label(entry.worktreeName, systemImage: "arrow.triangle.branch")
                    .font(Palette.Typography.rowTitle)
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
                StatusDot(tint: Palette.flow(flow.state), status: entry.group.rawValue)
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
            if flow.state != .paused(noticeDismissed: true), let detail = flow.displayDetail {
                Text(detail)
                    .font(Palette.Typography.rowSubtitle)
                    .foregroundStyle(Palette.mute)
                    .adaptiveLineLimit(2)
            }
            Text("\(entry.project.name) · \(entry.machine)")
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
        }
    }
}
