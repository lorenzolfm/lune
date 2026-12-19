import LunePhone
import SwiftUI

private enum FlowGroup: String, CaseIterable {
    case needsYou = "Needs you"
    case running = "Running"
    case landing = "Landing"
    case queued = "Queued"
    case done = "Done today"
}

extension FlowEntry {
    fileprivate var group: FlowGroup {
        switch flow.state {
        case .paused, .waitingForGithub, .waitingInteractive, .confirmMerge: .needsYou
        case .running: .running
        case .landing: .landing
        case .queued: .queued
        case .merged, .readyToMerge, .reviewed: .done
        }
    }
}

struct FlowsView: View {
    let model: Model
    @Environment(Luned.self) private var luned
    @State private var flowCoordinator = FlowControlCoordinator()
    @State private var failed: String?
    @State private var sensory = SensoryCue()
    @State private var overnightQueues: [OvernightQueueEntry] = []
    @State private var busyOvernight: Set<OvernightOrderKey> = []
    @State private var pruningOvernight: Set<String> = []

    var body: some View {
        TimelineView(.everyMinute) { clock in
            let away = model.machines.filter { !$0.reached.isReached }
            let visible = model.flows.filter { entry in
                guard entry.group == .done, let since = entry.flow.since else { return true }
                return clock.date.timeIntervalSince(since) <= 86_400
            }
            let hasStaleFlows = visible.contains { entry in
                away.contains { $0.name == entry.machine }
            }
            let groups = Dictionary(grouping: visible, by: \.group)
            let hasOvernight = overnightQueues.contains(where: \.hasContent)
            MoonList {
                OfflineMachinesSection(
                    machines: away,
                    staleFooter: hasStaleFlows
                        ? "Flows from offline machines may be out of date until they reconnect."
                        : nil
                )
                if visible.isEmpty && !hasOvernight {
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
                                ) { control in
                                    flowCoordinator.request(
                                        control,
                                        on: FlowControlTarget(entry: entry),
                                        in: luned,
                                        onSensory: { sensory.fire($0) },
                                        onFailure: { failed = $0 }
                                    )
                                }
                            }
                        } header: {
                            InboxSectionHeader(
                                title: group.rawValue, count: rows.count,
                                tint: group == .needsYou ? Palette.accent : Palette.mute)
                        }
                    }
                }
                OvernightQueueSection(
                    entries: overnightQueues,
                    busyOrders: busyOvernight,
                    pruningMachines: pruningOvernight,
                    onRemove: { machine, order in removeOvernight(order, on: machine) },
                    onPrune: { machine in pruneOvernight(on: machine) }
                )
            }
            .refreshable {
                await luned.refresh()
                await loadOvernightQueues()
            }
        }
        .task(id: luned.machineNames) {
            await loadOvernightQueues()
        }
        .flowAbortConfirmation(
            flowCoordinator,
            onSensory: { sensory.fire($0) },
            onFailure: { failed = $0 }
        )
        .alert(
            "luned did not do it",
            isPresented: Binding(get: { failed != nil }, set: { if !$0 { failed = nil } }),
            presenting: failed
        ) { _ in
            Button("OK") {}
        } message: { why in
            Text(why)
        }
        .sensoryCue(sensory)
    }

    private func loadOvernightQueues() async {
        let targets: [String?] = luned.machineNames.isEmpty ? [nil] : luned.machineNames
        var loaded: [OvernightQueueEntry] = []
        for target in targets {
            do {
                let queue = try await luned.overnightQueue(on: target)
                guard !Task.isCancelled else { return }
                loaded.append(OvernightQueueEntry(machine: target, queue: queue))
            } catch {
                if Task.isCancelled || error is CancellationError { return }
            }
        }
        guard !Task.isCancelled else { return }
        overnightQueues = loaded
    }

    private func updateOvernightQueue(_ queue: OvernightQueue, for machine: String?) {
        let entry = OvernightQueueEntry(machine: machine, queue: queue)
        if let index = overnightQueues.firstIndex(where: { $0.machine == machine }) {
            overnightQueues[index] = entry
        } else {
            overnightQueues.append(entry)
        }
    }

    private func removeOvernight(_ order: OvernightOrder, on machine: String?) {
        guard order.state != .starting else { return }
        let key = OvernightOrderKey(machine: machine, issueUrl: order.issueUrl)
        guard busyOvernight.insert(key).inserted else { return }
        sensory.fire(.impact(weight: .light))
        Task {
            defer { _ = busyOvernight.remove(key) }
            do {
                let updated = try await luned.removeOvernightOrder(
                    on: machine, issueUrl: order.issueUrl)
                updateOvernightQueue(updated, for: machine)
                sensory.fire(.success)
            } catch {
                failed = reason(error)
                sensory.fire(.error)
            }
        }
    }

    private func pruneOvernight(on machine: String?) {
        let key = machine ?? ""
        guard pruningOvernight.insert(key).inserted else { return }
        sensory.fire(.impact(weight: .light))
        Task {
            defer { _ = pruningOvernight.remove(key) }
            do {
                let result = try await luned.pruneOvernightQueue(on: machine)
                updateOvernightQueue(result.queue, for: machine)
                sensory.fire(.success)
            } catch {
                failed = reason(error)
                sensory.fire(.error)
            }
        }
    }
}

private struct FlowRow: View {
    let entry: FlowEntry
    let now: Date
    let busy: Bool
    let perform: (FlowControl) -> Void
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        HStack {
            Group {
                if let terminal = entry.terminal {
                    NavigationLink(value: terminal) { row }
                } else {
                    NavigationLink(
                        value: ProjectSeat(machine: entry.machine, project: entry.project.id)
                    ) {
                        row
                    }
                    .accessibilityHint("Opens the project. This flow has no active terminal.")
                }
            }
            if !entry.flow.controls.isEmpty {
                FlowControlMenu(
                    controls: entry.flow.controls,
                    label: "Flow actions for \(entry.worktreeName)",
                    disabled: busy,
                    perform: perform
                )
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            ForEach(swipeControls, id: \.self) { control in
                Button(control.title, systemImage: control.systemImage) { perform(control) }
                    .tint(control == .takeOver ? Palette.blue : Palette.accent)
                    .disabled(busy)
            }
        }
        .contextMenu {
            FlowControlButtons(controls: entry.flow.controls, disabled: busy, perform: perform)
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
                    Text("Updating…")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.mute)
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
                    if let harness = flow.harness {
                        Text(harness.title)
                            .font(Palette.Typography.metadata)
                            .foregroundStyle(Palette.mute)
                    }
                }
            }
            if flow.state != .paused(noticeDismissed: true), let detail = flow.detail {
                Text(detail)
                    .font(Palette.Typography.rowSubtitle)
                    .foregroundStyle(Palette.mute)
                    .lineLimit(dynamicTypeSize.isAccessibilitySize ? nil : 2)
            }
            Text("\(entry.project.name) · \(entry.machine)")
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
        }
    }
}
