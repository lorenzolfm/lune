import LunePhone
import SwiftUI

private struct WorktreeSeat: Hashable {
    let machine: String
    let worktree: UInt64
}

private enum FlowGroup: String, CaseIterable {
    case needsYou = "Needs you"
    case running = "Running"
    case landing = "Landing"
    case queued = "Queued"
    case done = "Done today"
}

extension FlowEntry {
    fileprivate var seat: WorktreeSeat {
        WorktreeSeat(machine: machine, worktree: worktree)
    }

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
    let entries: [FlowEntry]
    @Environment(Luned.self) private var luned
    @State private var busy: Set<WorktreeSeat> = []
    @State private var aborting: FlowEntry?
    @State private var failed: String?
    @State private var sensory = SensoryCue()

    var body: some View {
        TimelineView(.everyMinute) { clock in
            let visible = entries.filter { entry in
                guard entry.group == .done, let since = entry.flow.since else { return true }
                return clock.date.timeIntervalSince(since) <= 86_400
            }
            let groups = Dictionary(grouping: visible, by: \.group)
            MoonList {
                ForEach(FlowGroup.allCases, id: \.self) { group in
                    if let rows = groups[group] {
                        Section {
                            ForEach(rows, id: \.seat) { entry in
                                FlowRow(
                                    entry: entry, now: clock.date, busy: busy.contains(entry.seat)
                                ) { control, harness in
                                    perform(control, harness: harness, on: entry)
                                }
                            }
                        } header: {
                            InboxSectionHeader(
                                title: group.rawValue, count: rows.count,
                                tint: group == .needsYou ? Palette.accent : Palette.mute)
                        }
                    }
                }
            }
            .overlay {
                if visible.isEmpty {
                    ContentUnavailableView(
                        "No recent flows", systemImage: "arrow.triangle.branch",
                        description: Text("Start a flow from a worktree in Work."))
                }
            }
        }
        .confirmationDialog(
            "Abort flow on \(aborting?.worktreeName ?? "this worktree")?",
            isPresented: Binding(get: { aborting != nil }, set: { if !$0 { aborting = nil } }),
            titleVisibility: .visible, presenting: aborting
        ) { entry in
            Button(FlowControl.abort.title, role: .destructive) { run(.abort, on: entry) }
        } message: { entry in
            Text("This stops the active flow on \(entry.worktreeName).")
        }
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

    private func perform(_ control: FlowControl, harness: Harness? = nil, on entry: FlowEntry) {
        guard !busy.contains(entry.seat) else { return }
        sensory.fire(.impact(weight: .light))
        if control.isDestructive {
            aborting = entry
        } else {
            run(control, harness: harness, on: entry)
        }
    }

    private func run(_ control: FlowControl, harness: Harness? = nil, on entry: FlowEntry) {
        precondition(entry.flow.controls.contains(control))
        guard busy.insert(entry.seat).inserted else { return }
        Task {
            defer {
                let removed = busy.remove(entry.seat)
                assert(removed != nil)
            }
            guard let current = luned.model?.flows.first(where: { $0.seat == entry.seat }),
                current.project.id == entry.project.id, current.flow == entry.flow,
                current.terminal == entry.terminal
            else {
                failed = "The flow changed. Check its current state and try again."
                sensory.fire(.error)
                return
            }
            do {
                try await luned.controlFlow(
                    on: entry.machine, worktree: entry.worktree, control: control,
                    harness: harness)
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
    let perform: (FlowControl, Harness?) -> Void

    var body: some View {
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
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            ForEach(swipeControls, id: \.self) { control in
                Button(control.title, systemImage: control.systemImage) { perform(control, nil) }
                    .tint(control == .takeOver ? Palette.blue : Palette.accent)
                    .disabled(busy)
            }
        }
        .contextMenu {
            ForEach(entry.flow.controls, id: \.self) { control in
                Button(
                    control.title, systemImage: control.systemImage,
                    role: control.isDestructive ? .destructive : nil
                ) { perform(control, nil) }
                .disabled(busy)
                if control.supportsHarnessSwitch {
                    Menu("\(control.title) with harness", systemImage: control.systemImage) {
                        ForEach(Harness.choices, id: \.self) { harness in
                            Button {
                                perform(control, harness)
                            } label: {
                                Label(harness.title, image: "harness-\(harness.program)")
                            }
                            .disabled(busy)
                        }
                    }
                    .disabled(busy)
                }
            }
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
                    .font(.headline)
            } trailing: {
                if busy {
                    Text("Updating…").font(.caption).foregroundStyle(Palette.mute)
                } else if let since = flow.since {
                    let age = Duration.seconds(max(0, now.timeIntervalSince(since)))
                    Text(
                        age,
                        format: .units(
                            allowed: [.days, .hours, .minutes], width: .abbreviated,
                            maximumUnitCount: 2, fractionalPart: .hide(rounded: .down))
                    )
                    .font(.caption).foregroundStyle(Palette.mute).monospacedDigit()
                }
            }
            HStack(spacing: 7) {
                StatusDot(tint: Palette.flow(flow.state), status: entry.group.rawValue)
                Text(flow.progress).font(.subheadline)
                if let harness = flow.harness {
                    if let next = flow.harnessNext {
                        Text("\(harness.title) → \(next.title)")
                            .font(.caption)
                            .foregroundStyle(Palette.mute)
                    } else {
                        Text(harness.title).font(.caption).foregroundStyle(Palette.mute)
                    }
                } else if let next = flow.harnessNext {
                    Text("→ \(next.title)").font(.caption).foregroundStyle(Palette.mute)
                }
            }
            if flow.state != .paused(noticeDismissed: true), let detail = flow.detail {
                Text(detail).font(.subheadline).foregroundStyle(Palette.mute).lineLimit(2)
            }
            Text("\(entry.project.name) · \(entry.machine)")
                .font(.caption).foregroundStyle(Palette.mute)
        }
    }
}
