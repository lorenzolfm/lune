import LunePhone
import SwiftUI

struct NewAgentView: View {
    let machine: String
    let project: Project
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @State private var harness = Harness.claudeCode
    @State private var branch = ""
    @State private var outbox = Outbox()
    @State private var landed: Landed?

    var body: some View {
        MoonList {
            Section {
                HarnessPicker(selection: $harness)
                    .pickerStyle(.menu)
            }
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
    }

    private var ready: Bool {
        landed == nil && !branch.trimmingCharacters(in: .whitespaces).isEmpty
    }

    private func start() {
        let branch = branch.trimmingCharacters(in: .whitespaces)
        let going: (String) async throws -> Void = { words in
            landed = try await luned.newAgent(
                on: machine, project: project.tag.id, branch: branch, harness: harness, words: words
            )
        }
        Task { await outbox.send(going) }
    }
}
