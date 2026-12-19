import LunePhone
import SwiftUI

enum NewAgentDestination: Hashable {
    case agent(TerminalKey)
    case terminal(TerminalPlace)

    var buttonTitle: String {
        switch self {
        case .agent: "Open agent"
        case .terminal: "Open terminal"
        }
    }

    var systemImage: String {
        switch self {
        case .agent: "bubble.left"
        case .terminal: "terminal"
        }
    }
}

struct NewAgentDestinationView: View {
    let destination: NewAgentDestination

    var body: some View {
        switch destination {
        case .agent(let terminal):
            AgentSessionView(terminal: terminal)
        case .terminal(let place):
            TerminalPage(place: place)
        }
    }
}

struct NewAgentView: View {
    private enum Field: Hashable {
        case branch
        case prompt
    }

    let machine: String
    let project: Project
    let onOpen: (NewAgentDestination) -> Void
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var harness = Harness.claudeCode
    @State private var model = ""
    @State private var effort = ""
    @State private var permissionMode: PermissionMode?
    @State private var branch = ""
    @State private var outbox = Outbox()
    @State private var dictation = VoiceDictation()
    @State private var landed: Landed?
    @FocusState private var focusedField: Field?

    var body: some View {
        MoonList {
            if let landed {
                confirmationSections(for: landed)
            } else {
                formSections
            }
        }
        .announce(landed.map { Spoken($0.words) })
        .scrollDismissesKeyboard(.immediately)
        .navigationTitle("New agent in \(project.tag.name)")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button(dismissTitle) { dismiss() }
            }
        }
        .safeAreaInset(edge: .bottom) {
            bottomBar
        }
        .onDisappear {
            focusedField = nil
            dictation.stop()
        }
        .onChange(of: focusedField) { _, focused in
            if focused != nil {
                dictation.stop()
            }
        }
        .onChange(of: outbox.locked) { _, locked in
            if locked {
                dictation.stop()
            }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active:
                break
            case .inactive:
                if dictation.isListening {
                    dictation.stop()
                }
            case .background:
                dictation.stop()
            @unknown default:
                dictation.stop()
            }
        }
        .onChange(of: outbox.outgoing) { _, now in
            if let told = now.told() {
                AccessibilityNotification.Announcement(told).post()
            }
        }
        .sensoryFeedback(trigger: outbox.outgoing) { _, now in
            switch now {
            case .sent: .impact(weight: .light)
            case .failed: .error
            case .typing, .sending: nil
            }
        }
    }

    @ViewBuilder
    private var formSections: some View {
        Group {
            Section {
                HarnessPicker(selection: $harness)
                    .pickerStyle(.menu)
            }
            launchOptionsSection
            Section("Branch") {
                PromptedTextField("Branch name", text: $branch, prompt: "fix-the-thing")
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($focusedField, equals: .branch)
            }
            Section("What the agent does") {
                HStack(alignment: .bottom, spacing: 8) {
                    TextField("Message \(harness.title)", text: $outbox.typed, axis: .vertical)
                        .lineLimit(3...10)
                        .focused($focusedField, equals: .prompt)
                        .opacity(outbox.locked ? 0.5 : 1)
                    DictationButton(
                        dictation: dictation, outbox: outbox, enabled: landed == nil,
                        start: startDictation)
                }
                DictationStatus(dictation: dictation)
                OutboxNote(outbox: outbox, enabled: ready, retry: start)
            }
        }
        .disabled(outbox.locked)
        .onChange(of: harness) { _, nextHarness in
            model = ""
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
                Text("Default").tag(PermissionMode?.none)
                Text("Supervised").tag(PermissionMode?.some(.supervised))
                Text("Auto-accept edits").tag(PermissionMode?.some(.autoAcceptEdits))
                Text("Auto").tag(PermissionMode?.some(.auto))
                Text("Full access").tag(PermissionMode?.some(.fullAccess))
            }
            if let permissionMode,
                let notice = permissionNotice(harness: harness, mode: permissionMode)
            {
                Text(notice)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private func confirmationSections(for landed: Landed) -> some View {
        Section {
            Label {
                VStack(alignment: .leading, spacing: 4) {
                    Text(landed.words)
                        .foregroundStyle(Palette.text)
                    if !trimmedBranch.isEmpty {
                        Text(trimmedBranch)
                            .font(.subheadline.monospaced())
                            .foregroundStyle(Palette.mute)
                    }
                }
            } icon: {
                Image(
                    systemName: landed.startedAgent
                        ? "checkmark.circle.fill" : "exclamationmark.triangle.fill"
                )
                .foregroundStyle(landed.startedAgent ? Palette.green : Palette.yellow)
                .accessibilityHidden(true)
            }
        }
        Section("Details") {
            if landed.startedAgent {
                LabeledContent("Agent", value: harness.title)
            }
            if let prompt = sentPrompt {
                VStack(alignment: .leading, spacing: 4) {
                    Text(landed.startedAgent ? "Prompt" : "Prompt not sent")
                        .font(.caption)
                        .foregroundStyle(Palette.mute)
                    Text(prompt)
                        .textSelection(.enabled)
                }
            }
        }
        if handoffDestination(for: landed) == nil {
            Section {
                LabeledProgressView("Waiting for the terminal to appear…")
            }
        }
    }
}

extension NewAgentView {
    @ViewBuilder
    private var bottomBar: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let landed {
                if let destination = handoffDestination(for: landed) {
                    Button {
                        onOpen(destination)
                    } label: {
                        Label(destination.buttonTitle, systemImage: destination.systemImage)
                            .font(.headline)
                            .frame(maxWidth: .infinity)
                            .touchTarget()
                    }
                    .buttonStyle(.borderedProminent)
                }
                Button {
                    dismiss()
                } label: {
                    Text("Done")
                        .font(.headline)
                        .frame(maxWidth: .infinity)
                        .touchTarget()
                }
                .buttonStyle(.bordered)
            } else {
                if let hint = missingFieldHint {
                    Text(hint)
                        .font(.caption)
                        .foregroundStyle(Palette.mute)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                HStack(spacing: 8) {
                    if focusedField != nil {
                        Button {
                            focusedField = nil
                        } label: {
                            Label(
                                "Hide the keyboard",
                                systemImage: "keyboard.chevron.compact.down"
                            )
                            .labelStyle(.iconOnly)
                            .font(.title3)
                            .touchTarget()
                        }
                    }
                    Button(action: start) {
                        Group {
                            if outbox.locked {
                                HStack(spacing: 8) {
                                    ProgressView()
                                    Text("Starting…")
                                }
                            } else {
                                Label("Start", systemImage: "play.fill")
                            }
                        }
                        .font(.headline)
                        .frame(maxWidth: .infinity)
                        .touchTarget()
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(!canStart)
                }
            }
        }
        .padding()
        .background(Palette.surface)
    }

    private var dismissTitle: String {
        if landed != nil { return "Done" }
        return outbox.locked ? "Close" : "Cancel"
    }

    private var trimmedBranch: String {
        branch.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var hasBranch: Bool {
        !trimmedBranch.isEmpty
    }

    private var hasPrompt: Bool {
        !outbox.typed.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var ready: Bool {
        landed == nil && hasBranch
    }

    private var canStart: Bool {
        ready && outbox.ready
    }

    private var sentPrompt: String? {
        if case .sent(let words) = outbox.outgoing { words } else { nil }
    }

    private var missingFieldHint: String? {
        guard landed == nil, !outbox.locked else { return nil }
        switch (hasBranch, hasPrompt) {
        case (false, false):
            return "Enter a branch name and prompt to start."
        case (false, true):
            return "Enter a branch name to start."
        case (true, false):
            return "Enter or dictate a prompt to start."
        case (true, true):
            return nil
        }
    }

    private func handoffDestination(for landed: Landed) -> NewAgentDestination? {
        guard let worktree = luned.worktree(landed.worktreeID, on: machine) else {
            return nil
        }
        for view in worktree.views {
            if let key = view.key, let agent = luned.agent(at: key),
                let terminal = agent.seatedTerminal
            {
                return .agent(terminal)
            }
        }
        for view in worktree.views {
            if let key = view.key {
                return .terminal(TerminalPlace(terminal: key, title: view.title))
            }
        }
        return nil
    }

    private func startDictation() {
        guard landed == nil, !outbox.locked else { return }
        focusedField = nil
        dictation.toggle(into: outbox)
    }

    private var selectedLaunchOptions: LaunchOptions? {
        let trimmedModel = model.trimmingCharacters(in: .whitespaces)
        let selectedModel = trimmedModel.isEmpty ? nil : trimmedModel
        let selectedEffort = effort.isEmpty ? nil : effort
        if selectedModel == nil && selectedEffort == nil && permissionMode == nil {
            return nil
        }
        return LaunchOptions(
            model: selectedModel,
            effort: selectedEffort,
            permissionMode: permissionMode
        )
    }

    private func start() {
        guard canStart else { return }
        dictation.stop()
        dictation.clearNotice()
        focusedField = nil
        let branch = trimmedBranch
        let options = selectedLaunchOptions
        let going: (String) async throws -> Void = { words in
            let made = try await luned.newAgent(
                on: machine, project: project.tag.id, branch: branch, harness: harness,
                words: words, launchOptions: options
            )
            if case .found = made {
                throw Unanswered.Refused(why: Explained(made.words))
            }
            landed = made
        }
        Task { await outbox.send(going) }
    }
}
