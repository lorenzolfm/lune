import LunePhone
import SwiftUI

enum LandHoldKind: String, CaseIterable, Identifiable {
    case manual = "Manual hold"
    case landAfter = "Land after"

    var id: String { rawValue }
}

enum LandAfterResolution: Equatable {
    case empty
    case valid(LandAfterTarget)
    case invalid(String)

    var target: LandAfterTarget? {
        if case .valid(let target) = self { target } else { nil }
    }

    var error: String? {
        if case .invalid(let message) = self { message } else { nil }
    }
}

enum LandHoldSheetReach: Equatable {
    case reached
    case away(AwayMachine)
    case missing(String)

    init(machine: String, reach: MachineReach?) {
        precondition(!machine.isEmpty, "machine name must not be empty")
        if let reach {
            precondition(reach.name == machine, "machine reach must match target seat")
            if let away = reach.away {
                self = .away(away)
            } else {
                assert(reach.isReached, "a non-away machine reach must be reached")
                self = .reached
            }
        } else {
            let reason = MachineReachability.blockedReason(machine: machine, reached: nil)
            assert(reason != nil, "missing machine must produce a blocked reason")
            self = .missing(reason ?? "The phone no longer shows \(machine).")
        }
    }

    var isReached: Bool {
        if case .reached = self { true } else { false }
    }
}

enum LandAfterChoice: Equatable {
    case typed(String)
    case flow(worktree: UInt64)

    var typedText: String {
        get {
            if case .typed(let text) = self { text } else { "" }
        }
        set {
            if case .flow = self, newValue.isEmpty { return }
            self = .typed(newValue)
        }
    }

    func resolved(among flows: [FlowEntry]) -> LandAfterResolution {
        switch self {
        case .typed(let text):
            if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                return .empty
            }
            if let target = landAfterTyped(typed: text) {
                return .valid(target)
            }
            return .invalid("Enter a pull request like #42 or a GitHub pull request URL.")
        case .flow(let worktree):
            if flows.contains(where: { $0.worktree == worktree }) {
                return .valid(.worktree(id: worktree))
            }
            return .empty
        }
    }

    func target(among flows: [FlowEntry]) -> LandAfterTarget? {
        resolved(among: flows).target
    }

    var validationError: String? {
        resolved(among: []).error
    }

    static func footerText(hasActiveFlows: Bool) -> String {
        hasActiveFlows
            ? "Enter #N or a GitHub pull request URL, or pick an active flow below."
            : "Enter #N or a GitHub pull request URL."
    }
}

extension [FlowEntry] {
    func landingBefore(_ seat: WorktreeSeat) -> [FlowEntry] {
        filter { entry in
            entry.machine == seat.machine
                && entry.worktree != seat.worktree
                && entry.flow.lands()
                && !entry.flow.canStartNew
        }
    }
}

struct LandAfterFlowOptions: View {
    let flows: [FlowEntry]
    @Binding var after: LandAfterChoice

    var body: some View {
        ForEach(flows, id: \.seat) { entry in
            let choice = LandAfterChoice.flow(worktree: entry.worktree)
            let isSelected = after == choice
            Button {
                after = choice
            } label: {
                AdaptiveRowHeader(alignment: .center) {
                    VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                        Text(entry.headline)
                            .foregroundStyle(Palette.text)
                        Text(entry.placeLine)
                            .font(Palette.Typography.metadata)
                            .foregroundStyle(Palette.mute)
                    }
                    .multilineTextAlignment(.leading)
                } trailing: {
                    if isSelected {
                        Image(systemName: "checkmark")
                            .foregroundStyle(Palette.accent)
                            .accessibilityHidden(true)
                    }
                }
            }
            .accessibilitySelected(isSelected)
            .sensoryFeedback(.selection, trigger: isSelected) { _, selected in selected }
        }
    }
}

struct LandHoldSheet<Options: View>: View {
    let title: String
    let message: String
    let submitLabel: String
    let seat: WorktreeSeat
    let options: Options
    let onSubmit: (LandHold) -> Void
    let onCancel: () -> Void

    @Environment(Luned.self) private var luned
    @State private var kind: LandHoldKind
    @State private var reason: String
    @State private var after: LandAfterChoice

    init(
        title: String,
        message: String,
        submitLabel: String,
        seat: WorktreeSeat,
        initialKind: LandHoldKind = .manual,
        initialReason: String = "",
        initialAfter: LandAfterChoice = .typed(""),
        @ViewBuilder options: () -> Options,
        onSubmit: @escaping (LandHold) -> Void,
        onCancel: @escaping () -> Void
    ) {
        self.title = title
        self.message = message
        self.submitLabel = submitLabel
        self.seat = seat
        self.options = options()
        self.onSubmit = onSubmit
        self.onCancel = onCancel
        _kind = State(initialValue: initialKind)
        _reason = State(initialValue: initialReason)
        _after = State(initialValue: initialAfter)
    }

    private var targetReach: MachineReach? {
        luned.machineReaches.first { $0.name == seat.machine }
    }

    private var sheetReach: LandHoldSheetReach {
        let reach = LandHoldSheetReach(machine: seat.machine, reach: targetReach)
        assert(
            reach.isReached == luned.isMachineReached(seat.machine),
            "sheet reachability must match indexed machine reachability")
        return reach
    }

    private var activeFlows: [FlowEntry] {
        (luned.model?.flows ?? []).landingBefore(seat)
    }

    private func hold(for afterResolution: LandAfterResolution) -> LandHold? {
        switch kind {
        case .manual: .manual(reason: reason)
        case .landAfter: afterResolution.target.map { .landAfter(target: $0) }
        }
    }

    var body: some View {
        let reach = sheetReach
        let flows = activeFlows
        let afterResolution = after.resolved(among: flows)
        let submission = reach.isReached ? hold(for: afterResolution) : nil
        NavigationStack {
            MoonList {
                switch reach {
                case .reached:
                    EmptyView()
                case .away(let away):
                    OfflineMachinesSection(away: [away])
                case .missing(let blocked):
                    Section {
                        ErrorNotice(blocked)
                    }
                }
                Section {
                    Picker("Hold type", selection: $kind) {
                        ForEach(LandHoldKind.allCases) { option in
                            Text(option.rawValue).tag(option)
                        }
                    }
                    .pickerStyle(.segmented)
                    .sensoryFeedback(.selection, trigger: kind)
                } footer: {
                    Text(message)
                }

                options

                switch kind {
                case .manual: manualSection
                case .landAfter: landAfterSections(flows: flows, error: afterResolution.error)
                }
            }
            .scrollDismissesKeyboard(.immediately)
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(submitLabel) {
                        let liveResolution = after.resolved(among: activeFlows)
                        guard let liveHold = hold(for: liveResolution),
                            luned.isMachineReached(seat.machine)
                        else { return }
                        onSubmit(liveHold)
                    }
                    .disabled(submission == nil)
                }
            }
        }
    }

    private var manualSection: some View {
        Section("Manual hold") {
            PromptedTextField("Hold reason", text: $reason, prompt: "Optional hold reason")
        }
    }

    @ViewBuilder
    private func landAfterSections(flows: [FlowEntry], error: String?) -> some View {
        Section {
            PromptedTextField("Pull request", text: $after.typedText, prompt: "PR #N or URL")
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        } header: {
            Text("Pull request")
        } footer: {
            VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                if let error {
                    Label(error, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(Palette.red)
                        .accessibilityElement(children: .combine)
                        .accessibilityLabel("Error: \(error)")
                }
                Text(LandAfterChoice.footerText(hasActiveFlows: !flows.isEmpty))
            }
        }

        if !flows.isEmpty {
            Section("Active flows") {
                LandAfterFlowOptions(flows: flows, after: $after)
            }
        }
    }
}
