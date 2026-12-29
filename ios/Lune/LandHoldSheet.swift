import LunePhone
import SwiftUI

enum LandHoldKind: String, CaseIterable, Identifiable {
    case manual = "Manual hold"
    case landAfter = "Land after"

    var id: String { rawValue }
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

    func target(among flows: [FlowEntry]) -> LandAfterTarget? {
        switch self {
        case .typed(let text): landAfterTyped(typed: text)
        case .flow(let worktree):
            flows.contains { $0.worktree == worktree } ? .worktree(id: worktree) : nil
        }
    }

    func validationError(among flows: [FlowEntry] = []) -> String? {
        guard case .typed(let text) = self,
            !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
            target(among: flows) == nil
        else {
            return nil
        }
        return "Enter a pull request like #42 or a GitHub pull request URL."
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
    @State private var reason = ""
    @State private var after: LandAfterChoice = .typed("")

    init(
        title: String,
        message: String,
        submitLabel: String,
        seat: WorktreeSeat,
        initialKind: LandHoldKind = .manual,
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
    }

    private var targetReach: MachineReach? {
        luned.machineReaches.first { $0.name == seat.machine }
    }

    private var activeFlows: [FlowEntry] {
        (luned.model?.flows ?? []).landingBefore(seat)
    }

    private var hold: LandHold? {
        switch kind {
        case .manual: .manual(reason: reason)
        case .landAfter: after.target(among: activeFlows).map { .landAfter(target: $0) }
        }
    }

    var body: some View {
        let targetReach = self.targetReach
        let reached = luned.isMachineReached(seat.machine)
        NavigationStack {
            MoonList {
                if let targetReach {
                    OfflineMachinesSection(reaches: [targetReach])
                } else if let blocked = luned.blockedReason(on: seat.machine) {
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
                case .landAfter: landAfterSections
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
                    let hold = hold
                    Button(submitLabel) {
                        guard let hold, luned.isMachineReached(seat.machine) else { return }
                        onSubmit(hold)
                    }
                    .disabled(hold == nil || !reached)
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
    private var landAfterSections: some View {
        let flows = activeFlows
        Section {
            PromptedTextField("Pull request", text: $after.typedText, prompt: "PR #N or URL")
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        } header: {
            Text("Pull request")
        } footer: {
            VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                if let error = after.validationError(among: flows) {
                    Text(error)
                        .foregroundStyle(Palette.red)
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
