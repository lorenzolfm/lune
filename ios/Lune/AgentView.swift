import GameController
import LunePhone
import SwiftUI

private struct AgentViewState {
    let agent: Agent?
    let machine: Machine?
    let availability: AgentAvailability
}

extension Answer {
    fileprivate var sensoryFeedback: SensoryFeedback {
        switch self {
        case .choice: .impact(weight: .light)
        case .escape: .warning
        case .text: preconditionFailure("text answers go through send(on:)")
        }
    }
}

struct AgentView: View {
    let terminal: TerminalKey
    let isActive: Bool
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.scenePhase) private var scenePhase
    @State private var screenState = AgentScreen<Waiting>.empty
    @State private var unanswered: String?
    @State private var loads: UInt64 = 0
    @State private var retryCount: UInt64 = 0
    @State private var outbox = Outbox()
    @State private var sentOn: UInt64?
    @State private var answering = false
    @State private var screenDisclosure = ScreenDisclosure.automatic
    @State private var wrapScreen = true
    @State private var isVisible = false
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool
    @State private var confirmation: DestructiveConfirmation?
    @State private var sensory = SensoryCue()
    @State private var surface = UUID()

    var body: some View {
        let state = currentState()
        let availability = state.availability
        let host = terminal.terminalID.machine
        let reach = state.machine.map(MachineReach.init)
        let shows = isActive && availability.showsWaitingContent
        let reading = availability.screenReading(active: isActive && scenePhase == .active)
        let unread = screenState.visibleError(for: availability)
        let screenStatus = AgentScreenStatus(
            availability: availability, machine: host, hasWaiting: screenState.hasContent,
            hasUnreadError: unread != nil, isActive: isActive)
        MoonList {
            if let machine = state.machine {
                let footer = availability.staleFooter(hasScreen: screenState.hasContent)
                OfflineMachinesSection(machines: [machine], staleFooter: footer)
            }
            AgentStatusHeader(agent: state.agent, machine: host)
            if availability.showsWaitingContent {
                if let unanswered {
                    Section { ErrorNotice(unanswered, dismiss: { self.unanswered = nil }) }
                }
                if let unread {
                    Section {
                        ErrorNotice(
                            unread,
                            retry: {
                                guard currentState().availability.canInteract else { return }
                                screenState.beginLoad()
                                retryCount += 1
                            })
                    }
                }
                waitingSections(availability: availability)
            }
        }
        .announce(shows ? unanswered.map(Spoken.error) : nil, isActive: isActive, surface: surface)
        .announce(shows ? unread.map(Spoken.error) : nil, isActive: isActive, surface: surface)
        .announce(
            shows && answering ? Spoken("Sending response…", .low) : nil,
            settles: AnnouncementBus.busySettle,
            isActive: isActive,
            surface: surface
        )
        .announce(screenStatus?.settledSpoken, isActive: isActive, surface: surface)
        .announceReachability(of: reach, isActive: isActive, surface: surface)
        .outboxFeedback(outbox, isActive: isActive, surface: surface)
        .scrollDismissesKeyboard(.immediately)
        .simultaneousGesture(
            TapGesture().onEnded { _ in typing = false },
            including: typing ? .all : .subviews
        )
        .safeAreaInset(edge: .bottom) {
            if isActive, availability.showsWaitingContent, let waiting = screenState.content,
                acceptsWords(waiting)
            {
                AskComposer(
                    outbox: outbox, dictation: dictation, prompt: "Reply",
                    access: availability.composerAccess(busy: answering || outbox.locked),
                    typing: $typing,
                    send: { send(on: waiting.at) },
                    toggleDictation: {
                        typing = false
                        dictation.toggle(
                            into: outbox, announcements: announcements, surface: surface)
                    }
                )
            }
        }
        .onAppear {
            isVisible = isActive
            if !availability.hasAgent {
                clearAgentState(invalidateLoads: true)
            }
        }
        .onDisappear {
            isVisible = false
            typing = false
            dictation.stop()
        }
        .onChange(of: isActive) { _, active in
            isVisible = active
            if !active {
                typing = false
                dictation.stop()
            }
        }
        .onChange(of: availability) { previous, current in
            if current.clearsScreenState(after: previous) {
                clearAgentState(invalidateLoads: !current.hasAgent)
            } else if previous.isReached, !current.isReached {
                screenState = screenState.disconnected
                confirmation = nil
            }
        }
        .onChange(of: typing) { _, focused in
            if focused { dictation.stop() }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .inactive {
                if dictation.isListening {
                    dictation.stop()
                }
            } else if phase != .active {
                dictation.stop()
            }
        }
        .refreshable { await refreshAndLoad() }
        .task(id: retryCount) {
            guard retryCount > 0 else { return }
            await refreshAndLoad()
        }
        .task(id: reading) {
            guard reading.shouldLoad else { return }
            await load()
        }
        .destructiveConfirmation($confirmation)
        .sensoryCue(sensory)
    }

    @ViewBuilder
    private func waitingSections(availability: AgentAvailability) -> some View {
        let disabled = !availability.canInteract || answering || outbox.locked
        if let waiting = screenState.content {
            if let said = lastMessage(of: waiting) {
                Section("Last message") {
                    Text(LocalizedStringKey(said)).textSelection(.enabled)
                }
            }
            Section {
                AgentScreenCard(
                    screen: waiting.screen, isExpanded: screenExpansionBinding(for: waiting),
                    wrapScreen: $wrapScreen)
            }
            if answering {
                Section { LabeledProgressView("Sending response…") }
            }
            answers(to: waiting, disabled: disabled)
            if !acceptsWords(waiting), hasOutboxNote {
                Section {
                    OutboxNote(
                        outbox: outbox,
                        enabled: availability.composerAccess(busy: answering || outbox.locked)
                            .canSend
                    ) {
                        send(on: waiting.at)
                    }
                }
            }
            Section("Actions") {
                TouchTargetButton(
                    "Escape",
                    systemImage: "escape",
                    role: .destructive,
                    expandedAlignment: .leading
                ) {
                    let state = currentState()
                    guard let agent = state.agent, state.availability.canInteract else { return }
                    let targetID = agent.identity
                    let screen = waiting.at
                    confirmation = DestructiveConfirmation.sendEscape(to: agent.name) {
                        guard currentState().availability.agentID == targetID else { return }
                        answer(.escape, on: screen)
                    }
                }
            }
            .disabled(disabled)
        } else if let placeholder = screenState.placeholder(for: availability) {
            AgentScreenPlaceholderView(placeholder: placeholder)
        }
    }

    @ViewBuilder
    private func answers(to waiting: Waiting, disabled: Bool) -> some View {
        switch waiting.asks {
        case .menu(let choices, let chosen):
            Section("Answer") {
                AgentMenuChoices(choices: choices, chosen: chosen) { index, label in
                    answer(.choice(index: index, label: label), on: waiting.at)
                }
            }
            .disabled(disabled)
        case .words:
            EmptyView()
        case .unread(let why):
            Section("Answer") { Text(why).foregroundStyle(Palette.mute) }
        }
    }

    private func screenExpansionBinding(for waiting: Waiting) -> Binding<Bool> {
        Binding(
            get: { screenDisclosure.isExpanded(hasMessage: lastMessage(of: waiting) != nil) },
            set: { screenDisclosure = $0 ? .expanded : .collapsed }
        )
    }

    private func lastMessage(of waiting: Waiting) -> String? {
        guard let said = waiting.said, said.contains(where: { !$0.isWhitespace }) else {
            return nil
        }
        return said
    }

    private func acceptsWords(_ waiting: Waiting) -> Bool {
        if case .words = waiting.asks { true } else { false }
    }

    private var hasOutboxNote: Bool {
        switch outbox.outgoing {
        case .sent, .failed: true
        case .typing, .sending: false
        }
    }

    private var busy: Bool {
        if case .busy = luned.agent(at: terminal)?.status { true } else { false }
    }
}

extension AgentView {
    private func currentState() -> AgentViewState {
        let agent = luned.agent(at: terminal)
        let machineName = terminal.terminalID.machine
        let machine = luned.model?.machines.first { $0.name == machineName }
        return AgentViewState(
            agent: agent, machine: machine,
            availability: AgentAvailability(agent: agent, machine: machine))
    }

    private func clearAgentState(invalidateLoads: Bool) {
        if invalidateLoads {
            loads += 1
        }
        screenState = .empty
        unanswered = nil
        sentOn = nil
        confirmation = nil
        outbox = Outbox()
        screenDisclosure = .automatic
        typing = false
        dictation.stop()
        assert(screenState.content == nil)
        assert(screenState.error == nil)
        assert(unanswered == nil)
        assert(sentOn == nil)
        assert(confirmation == nil)
    }

    private func refreshAndLoad() async {
        await luned.refresh()
        guard !Task.isCancelled else { return }
        await luned.waitForGather()
        let availability = currentState().availability
        guard !Task.isCancelled, availability.canInteract else { return }
        await load(hapticOnError: true)
    }

    private func load(hapticOnError: Bool = false) async {
        let initial = currentState().availability
        guard initial.isReached, let targetAgent = initial.agentID else { return }
        screenState.beginLoad()
        loads += 1
        let load = loads
        let read: Result<Waiting, Error>
        do {
            read = .success(try await luned.waiting(at: terminal))
        } catch {
            read = .failure(error)
        }
        guard !Task.isCancelled, load == loads else { return }
        let availability = currentState().availability
        guard availability.agentID == targetAgent else { return }
        switch read {
        case .success(let read):
            if let sentOn, read.at.shown != sentOn, !busy {
                outbox.movedOn()
                self.sentOn = nil
            }
            if !acceptsWords(read) {
                typing = false
                dictation.stop()
            }
            screenState.finishLoad(read)
        case .failure(let error):
            if screenState.failLoad(reason(error), availability: availability),
                hapticOnError, isVisible
            {
                sensory.fire(.error)
            }
        }
    }

    private func send(on screen: Screen) {
        precondition(
            screen.terminal.terminalID == terminal.terminalID,
            "reply target must match this agent terminal")
        let availability = currentState().availability
        guard let targetAgent = availability.agentID,
            availability.canInteract, !answering, !outbox.locked
        else { return }
        dictation.stop()
        let activeOutbox = outbox
        let keyboard = GCKeyboard.coalesced != nil
        let going: (String) async throws -> Void = { words in
            if !keyboard {
                typing = false
            }
            try await luned.answer(.text(text: words), on: screen)
        }
        Task {
            await activeOutbox.send(going)
            guard activeOutbox === outbox else { return }
            sentOn = nil
            let afterSend = currentState().availability
            guard afterSend.agentID == targetAgent else { return }
            if afterSend.canInteract {
                await load()
            }
            guard activeOutbox === outbox else { return }
            let afterLoad = currentState().availability
            guard afterLoad.agentID == targetAgent else { return }
            if activeOutbox.outgoing.clears() {
                sentOn = screenState.content?.at.shown
            }
            if keyboard, isVisible, !answering, afterLoad.canInteract,
                let waiting = screenState.content, acceptsWords(waiting)
            {
                typing = true
            }
        }
    }

    private func answer(_ answer: Answer, on screen: Screen) {
        precondition(
            screen.terminal.terminalID == terminal.terminalID,
            "answer target must match this agent terminal")
        let availability = currentState().availability
        guard let targetAgent = availability.agentID,
            availability.canInteract, !answering, !outbox.locked
        else { return }
        sensory.fire(answer.sensoryFeedback)
        dictation.stop()
        typing = false
        answering = true
        unanswered = nil
        Task {
            defer { answering = false }
            do {
                try await luned.answer(answer, on: screen)
            } catch {
                if currentState().availability.agentID == targetAgent {
                    unanswered = reason(error)
                    if isVisible { sensory.fire(.error) }
                }
            }
            let afterAnswer = currentState().availability
            if afterAnswer.agentID == targetAgent, afterAnswer.canInteract {
                await load()
            }
        }
    }
}
