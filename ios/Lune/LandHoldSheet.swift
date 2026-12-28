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
                HStack {
                    VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                        Text(entry.headline)
                            .foregroundStyle(.primary)
                        Text(entry.placeLine)
                            .font(Palette.Typography.metadata)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if isSelected {
                        Image(systemName: "checkmark")
                            .foregroundStyle(.tint)
                            .accessibilityHidden(true)
                    }
                }
            }
            .accessibilitySelected(isSelected)
        }
    }
}

struct LandHoldSheet<Options: View>: View {
    let title: String
    let message: String
    let submitLabel: String
    let seat: WorktreeSeat
    @ViewBuilder let options: Options
    let onSubmit: (LandHold) -> Void
    let onCancel: () -> Void

    @Environment(Luned.self) private var luned
    @State private var kind: LandHoldKind = .manual
    @State private var reason = ""
    @State private var after: LandAfterChoice = .typed("")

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
        NavigationStack {
            Form {
                Section {
                    Picker("Hold type", selection: $kind) {
                        ForEach(LandHoldKind.allCases) { option in
                            Text(option.rawValue).tag(option)
                        }
                    }
                    .pickerStyle(.segmented)
                } footer: {
                    Text(message)
                }

                options

                switch kind {
                case .manual: manualSection
                case .landAfter: landAfterSections
                }
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    let hold = hold
                    Button(submitLabel) {
                        if let hold { onSubmit(hold) }
                    }
                    .disabled(hold == nil)
                }
            }
        }
    }

    private var manualSection: some View {
        Section("Manual hold") {
            TextField("Optional hold reason", text: $reason)
        }
    }

    @ViewBuilder
    private var landAfterSections: some View {
        Section {
            TextField("PR #N or URL", text: $after.typedText)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        } header: {
            Text("Pull request")
        } footer: {
            Text("Enter #N or a GitHub pull request URL, or pick an active flow below.")
        }

        let flows = activeFlows
        if !flows.isEmpty {
            Section("Active flows") {
                LandAfterFlowOptions(flows: flows, after: $after)
            }
        }
    }
}
