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
    @State private var refresh = NewAgentRefresh()
    @State private var sensory = SensoryCue()
    @State private var surface = UUID()
    @FocusState private var focusedField: Field?

    var body: some View {
        let targetReach = self.targetReach
        let reach = NewAgentReach(targetReach)
        let launchState = self.launchState(for: reach)
        let handoff = landed.map { handoffStatus(for: $0, reach: reach) }
        MoonList {
            if let targetReach {
                OfflineMachinesSection(reaches: [targetReach])
            }
            if let landed, let handoff {
                NewAgentConfirmationSections(
                    landed: landed,
                    branch: trimmedBranch,
                    harnessTitle: launchChoices.harness.title,
                    sentPrompt: sentPrompt,
                    handoff: handoff,
                    isRefreshing: refresh.isRefreshing,
                    onRefresh: refreshHandoff
                )
            } else {
                formSections(launchState: launchState)
            }
        }
        .refreshable { await refreshFromPull() }
        .sensoryCue(sensory)
        .announce(landed.map { Spoken($0.words) }, surface: surface)
        .announce(handoff?.settledSpoken(isRefreshing: refresh.isRefreshing), surface: surface)
        .announceReachability(of: targetReach, surface: surface)
        .scrollDismissesKeyboard(.immediately)
        .navigationTitle("New agent in \(project.tag.name)")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button(dismissTitle, action: requestDismiss)
            }
        }
        .interactiveDismissDisabled(dismissGuard(for: launchState).blocksInteractiveDismiss)
        .destructiveConfirmation($confirmation)
        .safeAreaInset(edge: .bottom) {
            bottomBar(launchState: launchState, handoff: handoff)
        }
        .onDisappear {
            focusedField = nil
            dictation.stop()
            refresh.cancel()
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
        .outboxFeedback(outbox, surface: surface)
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
                NewAgentPromptRow(
                    prompt: "Message \(launchChoices.harness.title)",
                    outbox: outbox,
                    dictation: dictation,
                    canDictate: launchState.canDictate,
                    focusedField: $focusedField,
                    field: .prompt,
                    startDictation: startDictation
                )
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
            if let notice = launchChoices.permissionNotice.flatMap(NewAgentPermissionNotice.init) {
                notice
            }
        }
    }
}

extension NewAgentView {
    @ViewBuilder
    private func bottomBar(launchState: NewAgentLaunchState, handoff: NewAgentHandoffStatus?)
        -> some View
    {
        VStack(alignment: .leading, spacing: 8) {
            if let handoff {
                NewAgentConfirmationBottomBar(
                    destination: handoff.destination,
                    onOpen: onOpen,
                    onDone: { dismiss() }
                )
            } else {
                formBottomBar(launchState: launchState)
            }
        }
        .padding()
        .background(Palette.surface)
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
                NewAgentStartButtonLabel(isLocked: launchState.isLocked)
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

    private var targetRouteHost: String {
        NewAgentReach.routeHost(for: machine, reach: targetReach)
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

    private func dismissGuard(for launchState: NewAgentLaunchState) -> NewAgentDismissGuard {
        NewAgentDismissGuard(
            launchState, choices: launchChoices, isDictating: dictation.isActive)
    }

    private func requestDismiss() {
        let launchState = self.launchState(for: NewAgentReach(targetReach))
        confirmation = DestructiveConfirmation.closingNewAgent(
            dismissGuard(for: launchState), dismiss: { dismiss() })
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

    private func refreshFromPull() async {
        let host = targetRouteHost
        await refresh.refresh {
            _ = await luned.refreshHost(via: host)
        }
    }

    private func refreshHandoff() {
        let host = targetRouteHost
        let started = refresh.start {
            _ = await luned.refreshHost(via: host)
        }
        if started {
            sensory.fire(.impact(weight: .light))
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
        dictation.toggle(into: outbox, announcements: announcements, surface: surface)
    }

    private func start() {
        guard launchState(for: NewAgentReach(targetReach)).canStart else { return }
        dictation.stop()
        dictation.clearNotice()
        focusedField = nil
        let branch = trimmedBranch
        let options = launchChoices.launchOptions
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
        }
        Task { await outbox.send(going) }
    }
}

struct NewAgentPromptRow<Field: Hashable>: View {
    static var promptGround: TextFieldPromptGround { .surface }

    let prompt: String
    @Bindable var outbox: Outbox
    let dictation: VoiceDictation
    let canDictate: Bool
    let focusedField: FocusState<Field?>.Binding
    let field: Field
    let startDictation: () -> Void
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        let layout =
            dynamicTypeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .trailing, spacing: 8))
            : AnyLayout(HStackLayout(alignment: .bottom, spacing: 8))
        layout {
            TextField(
                prompt, text: $outbox.typed,
                prompt: TextFieldPrompt.styled(verbatim: prompt, on: Self.promptGround),
                axis: .vertical
            )
            .lineLimit(3...10)
            .focused(focusedField, equals: field)
            .opacity(outbox.locked ? 0.5 : 1)
            .frame(maxWidth: .infinity, alignment: .leading)
            DictationButton(
                dictation: dictation,
                outbox: outbox,
                enabled: canDictate,
                start: startDictation
            )
        }
    }
}

struct NewAgentPermissionNotice: View {
    static let foregroundColor = Palette.mute

    let notice: String

    init?(_ notice: String) {
        let trimmed = notice.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        self.notice = trimmed
    }

    var body: some View {
        Text(notice)
            .font(.caption)
            .foregroundStyle(Self.foregroundColor)
    }
}

struct NewAgentStartButtonLabel: View {
    let isLocked: Bool

    var body: some View {
        Group {
            if isLocked {
                HStack(spacing: 8) {
                    DecorativeSpinner()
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
}
