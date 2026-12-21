import GameController
import LunePhone
import SwiftUI

private enum ScreenDisclosure {
    case automatic
    case expanded
    case collapsed

    func isExpanded(hasMessage: Bool) -> Bool {
        switch self {
        case .automatic: !hasMessage
        case .expanded: true
        case .collapsed: false
        }
    }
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
    @Environment(\.scenePhase) private var scenePhase
    @State private var waiting: Waiting?
    @State private var unread: String?
    @State private var unanswered: String?
    @State private var loads: UInt64 = 0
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

    var body: some View {
        let agent = luned.agent(at: terminal)
        let machine = luned.model?.machines.first { $0.name == terminal.machine() }
        let route = luned.reachedRoute(to: terminal)
        let availability = AgentAvailability(agent: agent, machine: machine)
        let reading = AgentScreenReading(
            request: agent.map(AgentScreenRequest.init),
            route: route,
            active: isActive && scenePhase == .active)
        MoonList {
            if let machine {
                OfflineMachinesSection(machines: [machine], staleFooter: availability.staleFooter)
            }
            AgentStatusHeader(agent: agent, machine: terminal.machine())
            if availability.showsWaitingContent {
                if let unanswered {
                    Section { ErrorNotice(unanswered, dismiss: { self.unanswered = nil }) }
                }
                if let unread {
                    Section {
                        ErrorNotice(
                            unread,
                            retry: {
                                self.unread = nil
                                Task { await refreshAndLoad() }
                            })
                    }
                }
                waitingSections(availability: availability)
            }
        }
        .announce(
            isActive && availability.showsWaitingContent ? unanswered.map(Spoken.error) : nil
        )
        .announce(isActive && availability.showsWaitingContent ? unread.map(Spoken.error) : nil)
        .announce(
            isActive && availability.showsWaitingContent && answering
                ? Spoken("Sending response…", .low) : nil,
            settles: AnnouncementBus.busySettle
        )
        .scrollDismissesKeyboard(.immediately)
        .simultaneousGesture(
            TapGesture().onEnded { _ in typing = false },
            including: typing ? .all : .subviews
        )
        .safeAreaInset(edge: .bottom) {
            if isActive, availability.showsWaitingContent, let waiting, acceptsWords(waiting) {
                AskComposer(
                    outbox: outbox, dictation: dictation, prompt: "Reply",
                    enabled: availability.canInteract && !answering, typing: $typing,
                    send: { send(on: waiting.at) },
                    toggleDictation: {
                        typing = false
                        dictation.toggle(into: outbox)
                    }
                )
                .disabled(!availability.canInteract)
            }
        }
        .onAppear {
            isVisible = isActive
            if !availability.hasAgent {
                clearExitedState()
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
        .onChange(of: availability.hasAgent) { _, present in
            if !present {
                clearExitedState()
            }
        }
        .onChange(of: availability.isReached) { _, reached in
            if !reached {
                typing = false
                dictation.stop()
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
        if let waiting {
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
                    OutboxNote(outbox: outbox, enabled: availability.canInteract && !answering) {
                        send(on: waiting.at)
                    }
                }
            }
            Section("Actions") {
                Button("Escape", systemImage: "escape", role: .destructive) {
                    let target = luned.agent(at: terminal)?.name ?? "this agent"
                    confirmation = DestructiveConfirmation.sendEscape(to: target) {
                        guard luned.agent(at: terminal) != nil,
                            luned.reachedRoute(to: terminal) != nil,
                            !answering, !outbox.locked
                        else { return }
                        answer(.escape, on: waiting.at)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .touchTarget()
            }
            .disabled(disabled)
        } else if availability.isReached, unread == nil {
            LabeledProgressView("Loading agent screen")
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
    private func clearExitedState() {
        loads += 1
        waiting = nil
        unread = nil
        unanswered = nil
        sentOn = nil
        confirmation = nil
        typing = false
        dictation.stop()
    }

    private func refreshAndLoad() async {
        await luned.refresh()
        guard !Task.isCancelled else { return }
        await luned.waitForGather()
        let availability = AgentAvailability(
            agent: luned.agent(at: terminal),
            machine: luned.model?.machines.first { $0.name == terminal.machine() })
        guard !Task.isCancelled,
            availability.canRefreshLoad(hasRoute: luned.reachedRoute(to: terminal) != nil)
        else { return }
        await load(hapticOnError: true)
    }

    private func load(hapticOnError: Bool = false) async {
        loads += 1
        let load = loads
        let read: Result<Waiting, Error>
        do {
            read = .success(try await luned.waiting(at: terminal))
        } catch {
            read = .failure(error)
        }
        guard load == loads, luned.agent(at: terminal) != nil else { return }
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
            waiting = read
            unread = nil
        case .failure(let error):
            unread = reason(error)
            if hapticOnError, !Task.isCancelled { sensory.fire(.error) }
        }
    }

    private func send(on screen: Screen) {
        precondition(!answering)
        dictation.stop()
        let keyboard = GCKeyboard.coalesced != nil
        let going: (String) async throws -> Void = { words in
            if !keyboard {
                typing = false
            }
            try await luned.answer(.text(text: words), on: screen)
        }
        Task {
            await outbox.send(going)
            sentOn = nil
            guard luned.agent(at: terminal) != nil else { return }
            if luned.reachedRoute(to: terminal) != nil {
                await load()
            }
            if outbox.outgoing.clears() {
                sentOn = waiting?.at.shown
            }
            if keyboard, isVisible, !answering, luned.agent(at: terminal) != nil,
                luned.reachedRoute(to: terminal) != nil, let waiting, acceptsWords(waiting)
            {
                typing = true
            }
        }
    }

    private func answer(_ answer: Answer, on screen: Screen) {
        precondition(!answering)
        precondition(!outbox.locked)
        sensory.fire(answer.sensoryFeedback)
        dictation.stop()
        typing = false
        answering = true
        unanswered = nil
        Task {
            do {
                try await luned.answer(answer, on: screen)
            } catch {
                if luned.agent(at: terminal) != nil {
                    unanswered = reason(error)
                    sensory.fire(.error)
                }
            }
            if luned.agent(at: terminal) != nil, luned.reachedRoute(to: terminal) != nil {
                await load()
            }
            answering = false
        }
    }
}
