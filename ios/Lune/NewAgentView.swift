import LunePhone
import SwiftUI

struct NewAgentView: View {
    let machine: String
    let project: Project
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @State private var harness = Harness.claudeCode
    @State private var model = ""
    @State private var effort = ""
    @State private var permissionMode = PermissionMode.supervised
    @State private var branch = ""
    @State private var outbox = Outbox()
    @State private var landed: Landed?

    var body: some View {
        MoonList {
            Section {
                HarnessPicker(selection: $harness)
                    .pickerStyle(.menu)
            }
            launchOptionsSection
            Section("Branch") {
                PromptedTextField("Branch name", text: $branch, prompt: "fix-the-thing")
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
            }
            Section("What the agent does") {
                TextField("Message \(harness.title)", text: $outbox.typed, axis: .vertical)
                    .lineLimit(3...10)
                    .typed(into: outbox)
                OutboxNote(outbox: outbox, enabled: ready, retry: start)
            }
            if let landed {
                Section {
                    Text(landed.words)
                }
            }
        }
        .navigationTitle("New agent in \(project.tag.name)")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button(landed == nil ? "Cancel" : "Done") { dismiss() }
            }
            ToolbarItem(placement: .confirmationAction) {
                SendButton(
                    title: "Start", systemImage: "play", outbox: outbox, enabled: ready,
                    action: start
                )
                .labelStyle(.titleOnly)
            }
        }
        .disabled(outbox.locked)
        .onChange(of: harness) { _, nextHarness in
            if !effort.isEmpty && !effortLevels(harness: nextHarness).contains(effort) {
                effort = ""
            }
        }
    }

    private var launchOptionsSection: some View {
        Section("Launch options") {
            PromptedTextField("Model", text: $model, prompt: "default")
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            Picker("Reasoning effort", selection: $effort) {
                Text("Default").tag("")
                ForEach(effortLevels(harness: harness), id: \.self) { level in
                    Text(level).tag(level)
                }
            }
            Picker("Permission mode", selection: $permissionMode) {
                Text("Supervised").tag(PermissionMode.supervised)
                Text("Auto-accept edits").tag(PermissionMode.autoAcceptEdits)
                Text("Auto").tag(PermissionMode.auto)
                Text("Full access").tag(PermissionMode.fullAccess)
            }
            if harness == .pi && permissionMode != .supervised {
                Text("Pi manages its own permissions; permission mode is ignored.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var ready: Bool {
        landed == nil && !branch.trimmingCharacters(in: .whitespaces).isEmpty
    }

    private var selectedLaunchOptions: LaunchOptions? {
        let trimmedModel = model.trimmingCharacters(in: .whitespaces)
        let selectedModel = trimmedModel.isEmpty ? nil : trimmedModel
        let selectedEffort = effort.isEmpty ? nil : effort
        let selectedMode: PermissionMode? =
            permissionMode == .supervised ? nil : permissionMode
        if selectedModel == nil && selectedEffort == nil && selectedMode == nil {
            return nil
        }
        return LaunchOptions(
            model: selectedModel,
            effort: selectedEffort,
            permissionMode: selectedMode
        )
    }

    private func start() {
        let branch = branch.trimmingCharacters(in: .whitespaces)
        let options = selectedLaunchOptions
        let going: (String) async throws -> Void = { words in
            landed = try await luned.newAgent(
                on: machine, project: project.tag.id, branch: branch, harness: harness,
                words: words, launchOptions: options
            )
        }
        Task { await outbox.send(going) }
    }
}
