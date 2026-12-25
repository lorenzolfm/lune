import Foundation
import LunePhone
import SwiftUI

enum LandAfterInput {
    static func parse(_ raw: String) -> LandAfterTarget? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        if trimmed.hasPrefix("#") {
            let digits = String(trimmed.dropFirst())
            guard !digits.isEmpty,
                digits.allSatisfy({ $0.isASCII && $0.isNumber }),
                let number = UInt32(digits),
                number > 0
            else {
                return nil
            }
            return .prNumber(number: number)
        }
        guard let url = URL(string: trimmed),
            let scheme = url.scheme?.lowercased(),
            scheme == "https" || scheme == "http",
            let host = url.host(),
            !host.isEmpty
        else {
            return nil
        }
        let parts = url.pathComponents
        guard let pullIndex = parts.firstIndex(of: "pull"),
            parts.indices.contains(pullIndex + 1),
            let number = UInt32(parts[pullIndex + 1]),
            number > 0
        else {
            return nil
        }
        return .prUrl(url: trimmed)
    }
}

enum LandHoldKind: String, CaseIterable, Identifiable {
    case manual = "Manual hold"
    case landAfter = "Land after"

    var id: String { rawValue }
}

struct LandHoldSheet: View {
    let title: String
    let message: String
    let submitLabel: String
    let machine: String
    let currentWorktree: UInt64
    let showsModePicker: Bool
    let onSubmit: (Bool, LandHold) -> Void
    let onCancel: () -> Void

    @Environment(Luned.self) private var luned
    @State private var kind: LandHoldKind = .manual
    @State private var reason = ""
    @State private var targetInput = ""
    @State private var selectedWorktree: UInt64?
    @State private var interactive = false

    private var activeFlows: [FlowEntry] {
        (luned.model?.flows ?? []).filter { entry in
            entry.machine == machine
                && entry.worktree != currentWorktree
                && !entry.flow.canStartNew
        }
    }

    private var resolvedHold: LandHold? {
        switch kind {
        case .manual:
            let trimmed = reason.trimmingCharacters(in: .whitespacesAndNewlines)
            return .manual(reason: trimmed.isEmpty ? nil : trimmed)
        case .landAfter:
            if let worktree = selectedWorktree {
                return .landAfter(target: .worktree(id: worktree))
            }
            if let parsed = LandAfterInput.parse(targetInput) {
                return .landAfter(target: parsed)
            }
            return nil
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

                if showsModePicker {
                    Section("Mode") {
                        Picker("Flow mode", selection: $interactive) {
                            Text("Auto").tag(false)
                            Text("Interactive").tag(true)
                        }
                        .pickerStyle(.segmented)
                    }
                }

                if kind == .manual {
                    manualSection
                } else {
                    landAfterSection
                }
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(submitLabel) {
                        guard let hold = resolvedHold else { return }
                        onSubmit(interactive, hold)
                    }
                    .disabled(resolvedHold == nil)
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
    private var landAfterSection: some View {
        Section {
            TextField("PR #N or URL", text: $targetInput)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .onChange(of: targetInput) { _, updated in
                    if !updated.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        selectedWorktree = nil
                    }
                }
        } header: {
            Text("Pull request")
        } footer: {
            Text("Enter #N or a GitHub pull request URL, or pick an active flow below.")
        }

        if !activeFlows.isEmpty {
            Section("Active flows") {
                ForEach(activeFlows, id: \.seat) { entry in
                    Button {
                        selectedWorktree = entry.worktree
                        targetInput = ""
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
                            if selectedWorktree == entry.worktree {
                                Image(systemName: "checkmark")
                                    .foregroundStyle(.tint)
                                    .accessibilityLabel("Selected")
                            }
                        }
                    }
                }
            }
        }
    }
}
