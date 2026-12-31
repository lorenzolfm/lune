import LunePhone
import SwiftUI

struct InboxMachineFilter: Equatable {
    private(set) var selection: String?

    init() {}

    static func canFilter(availableMachines: [String]) -> Bool {
        var first: String?
        for machine in availableMachines where !machine.isEmpty {
            if let seen = first {
                if seen != machine {
                    return true
                }
            } else {
                first = machine
            }
        }
        return false
    }

    static func reconciled(selection: String?, availableMachines: [String]) -> String? {
        guard canFilter(availableMachines: availableMachines),
            let selection,
            !selection.isEmpty,
            availableMachines.contains(selection)
        else {
            return nil
        }
        return selection
    }

    func shown(in availableMachines: [String]) -> String? {
        Self.reconciled(selection: selection, availableMachines: availableMachines)
    }

    mutating func reconcile(availableMachines: [String]) {
        let updated = shown(in: availableMachines)
        if selection != updated {
            selection = updated
        }
    }

    @discardableResult
    mutating func select(_ next: String?, availableMachines: [String]) -> Bool {
        let before = shown(in: availableMachines)
        selection = before
        guard let next else {
            selection = nil
            return before != nil
        }
        guard let validated = Self.reconciled(selection: next, availableMachines: availableMachines)
        else {
            return false
        }
        selection = validated
        return validated != before
    }
}

struct InboxActiveFilterBannerPresentation: Equatable {
    let machine: String
    let hiddenAttentionCount: Int

    init(machine: String, hiddenAttentionCount: Int) {
        precondition(!machine.isEmpty, "active filter machine must not be empty")
        precondition(hiddenAttentionCount >= 0, "hidden attention count must be non-negative")
        self.machine = machine
        self.hiddenAttentionCount = hiddenAttentionCount
    }

    var hiddenSummary: String? {
        guard hiddenAttentionCount > 0 else { return nil }
        return "\(hiddenAttentionCount) waiting on other machines"
    }

    var statusAccessibilityLabel: String {
        if let hiddenSummary {
            return "Filtered to \(machine), \(hiddenSummary)"
        }
        return "Filtered to \(machine)"
    }
}

struct InboxWaitingEmptyState: Equatable {
    let title: String
    let systemImage: String
    let description: String

    init(only: String?, hasAwayMachines: Bool) {
        if let only {
            precondition(!only.isEmpty, "filtered machine must not be empty")
        }
        if hasAwayMachines {
            title = "Waiting status incomplete"
            systemImage = "wifi.exclamationmark"
            if let only {
                description = "Waiting agents on \(only) will appear here when it reconnects."
            } else {
                description = "Waiting agents will appear here when machines reconnect."
            }
        } else {
            title = "No agents waiting"
            systemImage = "tray"
            if let only {
                description = "No agents on \(only) are waiting for a reply."
            } else {
                description = "Agents that need a reply will appear here."
            }
        }
    }
}

struct InboxActiveFilterBanner: View {
    let presentation: InboxActiveFilterBannerPresentation
    let clearFilter: () -> Void

    var body: some View {
        AdaptiveRowHeader(alignment: .center) {
            VStack(alignment: .leading, spacing: Palette.Spacing.detailStack) {
                AdaptiveStack(alignment: .center, spacing: Palette.Spacing.inline) {
                    Label("Filtered to", systemImage: "line.3.horizontal.decrease.circle.fill")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.accent)
                    MachineChip(name: presentation.machine)
                }
                if let hiddenSummary = presentation.hiddenSummary {
                    Text(hiddenSummary)
                        .font(Palette.Typography.rowSubtitle)
                        .foregroundStyle(Palette.text)
                        .monospacedDigit()
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel(presentation.statusAccessibilityLabel)
        } trailing: {
            Button(action: clearFilter) {
                Text("Show all")
                    .font(Palette.Typography.rowSubtitle.weight(.medium))
                    .foregroundStyle(Palette.accent)
                    .touchTarget()
            }
            .buttonStyle(.borderless)
            .accessibilityHint("Clears the machine filter")
        }
    }
}

struct InboxView: View {
    let slice: InboxSlice
    @Environment(PushRouter.self) private var pushRouter
    @State private var machineFilter = InboxMachineFilter()
    @State private var asking: AskPlace?
    @State private var failed: ActionFailure?
    @State private var sensory = SensoryCue()
    @State private var warningDismissals = LaunchWarningDismissals()

    private var availableMachineNames: [String] {
        slice.machines.map(\.name)
    }

    var body: some View {
        let names = availableMachineNames
        InboxList(
            slice: slice,
            only: machineFilter.shown(in: names),
            warningDismissals: warningDismissals,
            clearFilter: { updateFilter(nil) },
            onDismissWarning: { warningDismissals.dismiss($0) },
            failed: $failed,
            onOpenTerminal: openTerminal,
            onAsk: openAsk
        )
        .onChange(of: slice.launchWarnings) { _, _ in
            warningDismissals.reconcile(
                launchWarnings: slice.launchWarnings, machines: slice.machines)
        }
        .onChange(of: slice.machines.map(MachineReach.init)) { _, _ in
            warningDismissals.reconcile(
                launchWarnings: slice.launchWarnings, machines: slice.machines)
        }
        .toolbar {
            if InboxMachineFilter.canFilter(availableMachines: names) {
                machineFilterMenu
            }
        }
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .dismissOnPushRoute($asking)
        .actionFailureAlert($failed)
        .onChange(of: names) { _, updatedNames in
            machineFilter.reconcile(availableMachines: updatedNames)
        }
        .sensoryCue(sensory)
    }

    private var machineFilterMenu: some View {
        let reaches = slice.machines.map(MachineReach.init)
        let machine = machineFilter.shown(in: reaches.map(\.name))
        let selectedReach = machine.flatMap { name in
            reaches.first { $0.name == name }
        }
        assert((machine == nil) == (selectedReach == nil))
        return Menu {
            Picker("Machine", selection: filterSelection) {
                Text("Every machine").tag(String?.none)
                ForEach(reaches, id: \.name) { reach in
                    Label(reach.pickerTitle, systemImage: reach.reached.pickerSymbol)
                        .tag(String?.some(reach.name))
                }
            }
        } label: {
            Label(
                "Machine shown",
                systemImage: selectedReach == nil
                    ? "line.3.horizontal.decrease.circle"
                    : "line.3.horizontal.decrease.circle.fill")
        }
        .accessibilityValue(
            selectedReach.map {
                Text(
                    verbatim: MachineReachability.selectorAccessibilityValue(
                        host: $0.name, away: $0.away?.status))
            } ?? Text("Every machine")
        )
    }

    private var filterSelection: Binding<String?> {
        Binding(
            get: { machineFilter.shown(in: availableMachineNames) },
            set: { updateFilter($0) }
        )
    }

    private func updateFilter(_ next: String?) {
        if machineFilter.select(next, availableMachines: availableMachineNames) {
            sensory.fire(.selection)
        }
    }

    private func openTerminal(_ destination: InboxTerminalDestination) {
        guard pushRouter.openInboxTerminal(destination) else { return }
        sensory.fire(.impact(weight: .light))
    }

    private func openAsk(_ place: AskPlace) {
        guard asking == nil else { return }
        sensory.fire(.impact(weight: .light))
        asking = place
    }
}

struct LaunchWarningID: Hashable {
    let machine: String
    let pid: UInt32
    let number: UInt64
}

extension LaunchWarning {
    var identity: LaunchWarningID {
        LaunchWarningID(machine: machine, pid: pid, number: number)
    }
}

struct LaunchWarningDismissals: Equatable {
    private(set) var dismissed: Set<LaunchWarningID> = []

    mutating func dismiss(_ id: LaunchWarningID) {
        dismissed.insert(id)
    }

    func visible(in warnings: [LaunchWarning], machineFilter: String?) -> [LaunchWarning] {
        warnings.filter { warning in
            (machineFilter == nil || warning.machine == machineFilter)
                && !dismissed.contains(warning.identity)
        }
    }

    mutating func reconcile(model: Model) {
        reconcile(launchWarnings: model.launchWarnings, machines: model.machines)
    }

    mutating func reconcile(launchWarnings: [LaunchWarning], machines: [Machine]) {
        guard !dismissed.isEmpty else { return }
        let active = Set(launchWarnings.map(\.identity))
        let machinesByName = Dictionary(
            machines.map { ($0.name, $0.reached.isReached) },
            uniquingKeysWith: { first, _ in first }
        )
        dismissed = dismissed.filter { id in
            if active.contains(id) {
                return true
            }
            guard let isReached = machinesByName[id.machine] else {
                return false
            }
            return !isReached
        }
    }
}

private struct NeedID: Hashable {
    let machine: String
    let id: UInt32
}

extension Need {
    fileprivate var identity: NeedID { NeedID(machine: machine, id: id) }
}

private struct InboxList: View {
    let slice: InboxSlice
    let only: String?
    let warningDismissals: LaunchWarningDismissals
    let clearFilter: () -> Void
    let onDismissWarning: (LaunchWarningID) -> Void
    @Binding var failed: ActionFailure?
    let onOpenTerminal: (InboxTerminalDestination) -> Void
    let onAsk: (AskPlace) -> Void
    @Environment(Luned.self) private var luned
    @State private var surface = UUID()

    var body: some View {
        let partition = slice.layout.partition(only: only)
        let away = partition.away
        let warnings = warningDismissals.visible(in: slice.launchWarnings, machineFilter: only)
        let needs = partition.needs
        let waiting = partition.waiting
        let activeFilter = only.map { machine in
            InboxActiveFilterBannerPresentation(
                machine: machine,
                hiddenAttentionCount: slice.layout.hiddenAttentionCount(only: machine))
        }
        MoonList {
            if let activeFilter {
                Section {
                    InboxActiveFilterBanner(
                        presentation: activeFilter,
                        clearFilter: clearFilter)
                }
            }
            OfflineMachinesSection(
                machines: away,
                staleFooter: MachineReachability.inboxStaleFooter(
                    hasStaleNeeds: partition.hasStaleNeeds,
                    hasStaleAgents: partition.hasStaleAgents)
            )
            LaunchWarningsSection(warnings: warnings, onDismiss: onDismissWarning)
            if !needs.isEmpty {
                Section {
                    ForEach(needs, id: \.identity) { need in
                        NeedRow(
                            need: need,
                            hasSeatedAgent: need.terminal.map { slice.hasSeatedAgent(at: $0) }
                                ?? false,
                            isMachineReached: slice.isMachineReached(need.machine),
                            failed: $failed)
                    }
                } header: {
                    InboxSectionHeader(title: "Needs you", count: needs.count, hue: .accent)
                }
            }
            Section {
                if waiting.isEmpty {
                    let emptyState = InboxWaitingEmptyState(
                        only: only,
                        hasAwayMachines: !away.isEmpty)
                    ContentUnavailableView {
                        Label(emptyState.title, systemImage: emptyState.systemImage)
                    } description: {
                        Text(emptyState.description)
                    } actions: {
                        if only != nil {
                            TouchTargetButton("Show every machine", action: clearFilter)
                        }
                    }
                }
                ForEach(waiting, id: \.identity) { agent in
                    row(agent, showProject: true)
                }
            } header: {
                InboxSectionHeader(
                    title: "Waiting",
                    count: waiting.count,
                    hue: waiting.isEmpty ? .mute : .accent
                )
            }
            ProjectSections(sections: partition.projectSections) { agent in
                row(agent, showProject: false)
            }
        }
        .refreshable { await luned.refresh() }
        .announceOfflineMachines(slice.machines, only: only, surface: surface)
        .announceLaunchWarnings(
            slice.launchWarnings,
            only: only,
            dismissed: warningDismissals.dismissed,
            surface: .borrowed(surface))
    }

    private func row(_ agent: Agent, showProject: Bool) -> some View {
        AgentRow(
            agent: agent, showProject: showProject, askPlace: askPlace(for: agent),
            onOpenTerminal: onOpenTerminal, onAsk: onAsk)
    }

    private func askPlace(for agent: Agent) -> AskPlace? {
        guard let placed = agent.placed,
            let worktree = slice.worktree(placed.worktree, on: agent.machine)
        else { return nil }
        return AskPlace(
            machine: agent.machine,
            target: .folder(worktree.folder),
            title: worktree.name
        )
    }
}

private struct LaunchWarningsSection: View {
    let warnings: [LaunchWarning]
    let onDismiss: (LaunchWarningID) -> Void

    var body: some View {
        if !warnings.isEmpty {
            Section {
                ForEach(warnings, id: \.identity) { warning in
                    LaunchWarningRow(warning: warning) {
                        onDismiss(warning.identity)
                    }
                }
            } header: {
                InboxSectionHeader(
                    title: "Launch warnings",
                    count: warnings.count,
                    hue: .yellow
                )
            }
        }
    }
}

private struct LaunchWarningRow: View {
    let warning: LaunchWarning
    let onDismiss: () -> Void

    var body: some View {
        AdaptiveRowHeader(alignment: .top) {
            VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                MachineChip(name: warning.machine)
                    .font(Palette.Typography.metadata)
                    .foregroundStyle(Palette.mute)
                Label(warning.text, systemImage: "exclamationmark.triangle")
                    .font(Palette.Typography.rowSubtitle)
                    .foregroundStyle(Palette.yellow)
                    .fixedSize(horizontal: false, vertical: true)
            }
        } trailing: {
            Button(action: onDismiss) {
                Image(systemName: "xmark")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Palette.mute)
                    .accessibilityHidden(true)
                    .touchTarget()
            }
            .buttonStyle(.borderless)
            .accessibilityLabel("Dismiss launch warning: \(warning.text)")
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: true) {
            Button("Dismiss", systemImage: "xmark", action: onDismiss)
                .tint(Palette.fillMute)
        }
    }
}
