import LunePhone
import SwiftUI

struct NewAgentView: View {
    private enum Field: Hashable {
        case model
        case branch
        case prompt
    }

    let machine: String
    let project: Project
    let onOpen: (NewAgentDestination) -> Void
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var launchChoices = NewAgentLaunchChoices()
    @State private var branch = ""
    @State private var outbox = Outbox()
    @State private var dictation = VoiceDictation()
    @State private var landed: Landed?
    @State private var confirmation: DestructiveConfirmation?
    @State private var refreshTask: Task<Void, Never>?
    @State private var launchTask: Task<Void, Never>?
    @FocusState private var focusedField: Field?

    var body: some View {
        let targetReach = self.targetReach
        let reach = NewAgentReach(targetReach)
        let launchState = self.launchState(for: reach)
        MoonList {
            if let targetReach {
                OfflineMachinesSection(reaches: [targetReach])
            }
            if let landed {
                confirmationSections(for: landed, reach: reach)
            } else {
                formSections(launchState: launchState)
            }
        }
        .refreshable { await luned.refresh() }
        .announce(landed.map { Spoken($0.words) })
        .announceReachability(of: targetReach)
        .scrollDismissesKeyboard(.immediately)
        .navigationTitle("New agent in \(project.tag.name)")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button(dismissTitle) { requestDismiss() }
            }
        }
        .interactiveDismissDisabled(dismissGuard.blocksInteractiveDismiss)
        .destructiveConfirmation($confirmation)
        .safeAreaInset(edge: .bottom) {
            bottomBar(launchState: launchState, reach: reach)
        }
        .onDisappear {
            focusedField = nil
            dictation.stop()
            refreshTask?.cancel()
            refreshTask = nil
            launchTask?.cancel()
            launchTask = nil
        }
        .onChange(of: focusedField) { _, focused in
            if focused != nil {
                dictation.stop()
            }
        }
        .onChange(of: outbox.locked) { _, locked in
            if locked {
                dictation.stop()
            } else {
                confirmation = nil
            }
        }
        .onChange(of: landed != nil) { _, isLanded in
            if isLanded {
                confirmation = nil
            }
        }
        .onChange(of: reach) { _, now in
            if now != .reached {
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
            if let spoken = now.spoken {
                announcements.post(spoken)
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
    private func formSections(launchState: NewAgentLaunchState) -> some View {
        Group {
            Section {
                HarnessPicker(selection: $launchChoices.harness)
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
                    TextField(
                        "Message \(launchChoices.harness.title)", text: $outbox.typed,
                        axis: .vertical
                    )
                    .lineLimit(3...10)
                    .focused($focusedField, equals: .prompt)
                    .opacity(outbox.locked ? 0.5 : 1)
                    DictationButton(
                        dictation: dictation, outbox: outbox, enabled: launchState.canDictate,
                        start: startDictation)
                }
                DictationStatus(dictation: dictation)
                OutboxNote(outbox: outbox, enabled: launchState.ready, retry: start)
            }
        }
        .disabled(outbox.locked)
    }

    private var launchOptionsSection: some View {
        Section("Launch options") {
            PromptedTextField("Model", text: $launchChoices.model, prompt: "default")
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .focused($focusedField, equals: .model)
            Picker("Reasoning effort", selection: $launchChoices.effort) {
                Text("Default").tag("")
                ForEach(launchChoices.effortLevels, id: \.self) { level in
                    Text(level).tag(level)
                }
            }
            Picker("Permission mode", selection: $launchChoices.permissionMode) {
                Text("Default").tag(PermissionMode?.none)
                Text("Supervised").tag(PermissionMode?.some(.supervised))
                Text("Auto-accept edits").tag(PermissionMode?.some(.autoAcceptEdits))
                Text("Auto").tag(PermissionMode?.some(.auto))
                Text("Full access").tag(PermissionMode?.some(.fullAccess))
            }
            if let notice = launchChoices.permissionNotice {
                Text(notice)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private func confirmationSections(for landed: Landed, reach: NewAgentReach) -> some View {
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
                LabeledContent("Agent", value: launchChoices.harness.title)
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
        NewAgentHandoffSection(
            handoff: handoffStatus(for: landed, reach: reach),
            isRefreshing: refreshTask != nil,
            onRefresh: refreshHandoff
        )
    }
}

extension NewAgentView {
    @ViewBuilder
    private func bottomBar(launchState: NewAgentLaunchState, reach: NewAgentReach) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if let landed {
                confirmationBottomBar(for: landed, reach: reach)
            } else {
                formBottomBar(launchState: launchState)
            }
        }
        .padding()
        .background(Palette.surface)
    }

    @ViewBuilder
    private func confirmationBottomBar(for landed: Landed, reach: NewAgentReach) -> some View {
        if let destination = handoffStatus(for: landed, reach: reach).destination {
            Button {
                onOpen(destination)
            } label: {
                Label(destination.buttonTitle, systemImage: destination.systemImage)
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .touchTarget()
            }
            .prominentAction()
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
    }

    @ViewBuilder
    private func formBottomBar(launchState: NewAgentLaunchState) -> some View {
        if let hint = launchState.bottomBarHint {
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
                    Label("Hide the keyboard", systemImage: "keyboard.chevron.compact.down")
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
            .prominentAction()
            .disabled(!launchState.canStart)
        }
    }

    private var dismissTitle: String {
        if landed != nil { return "Done" }
        return outbox.locked ? "Close" : "Cancel"
    }

    private var targetReach: MachineReach? {
        luned.machineReaches.first { $0.name == machine }
    }

    private func launchState(for reach: NewAgentReach) -> NewAgentLaunchState {
        NewAgentLaunchState(
            machine: machine,
            reach: reach,
            branch: branch,
            prompt: outbox.typed,
            isLocked: outbox.locked,
            isLanded: landed != nil
        )
    }

    private var dismissGuard: NewAgentDismissGuard {
        NewAgentDismissGuard(
            branch: branch,
            prompt: outbox.typed,
            model: launchChoices.model,
            effort: launchChoices.effort,
            permissionMode: launchChoices.permissionMode,
            isDictating: dictation.isActive,
            isLocked: outbox.locked,
            isLanded: landed != nil
        )
    }

    private func requestDismiss() {
        confirmation = DestructiveConfirmation.closingNewAgent(
            dismissGuard,
            cancel: { cancelLaunchAndDictation() },
            dismiss: { dismiss() }
        )
    }

    private func cancelLaunchAndDictation() {
        focusedField = nil
        dictation.stop()
        launchTask?.cancel()
        launchTask = nil
    }

    private var trimmedBranch: String {
        branch.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var sentPrompt: String? {
        if case .sent(let words) = outbox.outgoing { words } else { nil }
    }

    private func handoffStatus(for landed: Landed, reach: NewAgentReach) -> NewAgentHandoffStatus {
        NewAgentHandoffStatus(
            destination: handoffDestination(for: landed),
            machine: machine,
            reach: reach
        )
    }

    private func refreshHandoff() {
        guard refreshTask == nil else { return }
        refreshTask = Task {
            await luned.refresh()
            guard !Task.isCancelled else { return }
            refreshTask = nil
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
        guard launchState(for: NewAgentReach(targetReach)).canDictate else { return }
        focusedField = nil
        dictation.toggle(into: outbox)
    }

    private var selectedLaunchOptions: LaunchOptions? {
        let trimmedModel = launchChoices.model.trimmingCharacters(in: .whitespaces)
        let selectedModel = trimmedModel.isEmpty ? nil : trimmedModel
        let selectedEffort = launchChoices.effort.isEmpty ? nil : launchChoices.effort
        let permissionMode = launchChoices.permissionMode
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
        guard launchState(for: NewAgentReach(targetReach)).canStart, launchTask == nil else {
            return
        }
        dictation.stop()
        dictation.clearNotice()
        focusedField = nil
        let branch = trimmedBranch
        let options = selectedLaunchOptions
        let going: (String) async throws -> Void = { words in
            let made = try await luned.newAgent(
                on: machine, project: project.tag.id, branch: branch,
                harness: launchChoices.harness,
                words: words, launchOptions: options
            )
            if case .found = made {
                throw Unanswered.Refused(why: Explained(made.words))
            }
            landed = made
            confirmation = nil
        }
        launchTask = Task {
            defer {
                if !Task.isCancelled {
                    launchTask = nil
                }
            }
            await outbox.send(going)
        }
    }
}
