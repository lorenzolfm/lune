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
    @Environment(Luned.self) private var luned
    @Environment(\.scenePhase) private var scenePhase
    @State private var waiting: Waiting?
    @State private var unread: String?
    @State private var unanswered: String?
    @State private var loads: UInt64 = 0
    @State private var outbox = Outbox()
    @State private var sentOn: UInt64?
    @State private var answering = false
    @State private var asking: AskPlace?
    @State private var screenDisclosure = ScreenDisclosure.automatic
    @State private var wrapScreen = true
    @State private var isVisible = false
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool
    @State private var confirmation: DestructiveConfirmation?
    @State private var sensory = SensoryCue()

    var body: some View {
        let agent = luned.agent(at: terminal)
        MoonList {
            AgentStatusHeader(agent: agent, machine: terminal.machine())
            if let unanswered {
                Section { ErrorNotice(unanswered, dismiss: { self.unanswered = nil }) }
            }
            if let unread {
                Section {
                    ErrorNotice(
                        unread,
                        retry: {
                            self.unread = nil
                            Task { await load(hapticOnError: true) }
                        })
                }
            }
            waitingSections
        }
        .scrollDismissesKeyboard(.immediately)
        .simultaneousGesture(
            TapGesture().onEnded { _ in typing = false },
            including: typing ? .all : .subviews
        )
        .navigationTitle(agent?.name ?? "Agent")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { toolbarItems(for: agent) }
        .safeAreaInset(edge: .bottom) {
            if let waiting, acceptsWords(waiting) {
                AskComposer(
                    outbox: outbox, dictation: dictation, prompt: "Reply",
                    enabled: !answering, typing: $typing,
                    send: { send(on: waiting.at) },
                    toggleDictation: {
                        typing = false
                        dictation.toggle(into: outbox)
                    }
                )
            }
        }
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .onAppear {
            isVisible = true
            luned.saw(terminal)
        }
        .onDisappear {
            isVisible = false
            typing = false
            dictation.stop()
            luned.saw(terminal)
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
        .refreshable { await load(hapticOnError: true) }
        .task(id: agent.map(AgentScreenRequest.init)) { await load() }
        .destructiveConfirmation($confirmation)
        .sensoryCue(sensory)
    }

    @ViewBuilder
    private var waitingSections: some View {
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
            answers(to: waiting)
            if !acceptsWords(waiting), hasOutboxNote {
                Section { OutboxNote(outbox: outbox, enabled: !answering) { send(on: waiting.at) } }
            }
            Section("Actions") {
                Button("Escape", systemImage: "escape", role: .destructive) {
                    let target = luned.agent(at: terminal)?.name ?? "this agent"
                    confirmation = DestructiveConfirmation.sendEscape(to: target) {
                        guard !answering, !outbox.locked else { return }
                        answer(.escape, on: waiting.at)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .touchTarget()
            }
            .disabled(answering || outbox.locked)
        } else if unread == nil {
            LabeledProgressView("Loading agent screen")
        }
    }

    @ToolbarContentBuilder
    private func toolbarItems(for agent: Agent?) -> some ToolbarContent {
        ToolbarItemGroup {
            NavigationLink(
                value: TerminalPlace(terminal: terminal, title: agent?.name ?? "Agent")
            ) {
                Label("Terminal", systemImage: "terminal")
            }
            if let agent, let placed = agent.placed,
                let worktree = luned.worktree(placed.worktree, on: agent.machine)
            {
                Button("Ask here", systemImage: "bubble.left") {
                    asking = AskPlace(
                        machine: agent.machine, target: .folder(worktree.folder),
                        title: worktree.name)
                }
            }
        }
    }

    @ViewBuilder
    private func answers(to waiting: Waiting) -> some View {
        switch waiting.asks {
        case .menu(let choices, let chosen):
            Section("Answer") {
                AgentMenuChoices(choices: choices, chosen: chosen) { index, label in
                    answer(.choice(index: index, label: label), on: waiting.at)
                }
            }
            .disabled(answering || outbox.locked)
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
    private func load(hapticOnError: Bool = false) async {
        loads += 1
        let load = loads
        let read: Result<Waiting, Error>
        do {
            read = .success(try await luned.waiting(at: terminal))
        } catch {
            read = .failure(error)
        }
        guard load == loads else { return }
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
            await load()
            if outbox.outgoing.clears() {
                sentOn = waiting?.at.shown
            }
            if keyboard, isVisible, !answering, let waiting, acceptsWords(waiting) {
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
        Task {
            do {
                try await luned.answer(answer, on: screen)
                unanswered = nil
            } catch {
                unanswered = reason(error)
                sensory.fire(.error)
            }
            await load()
            answering = false
        }
    }
}

private struct AgentStatusHeader: View {
    let agent: Agent?
    let machine: String

    var body: some View {
        if let agent {
            Section {
                VStack(alignment: .leading, spacing: 6) {
                    AdaptiveRowHeader {
                        HStack(spacing: 6) {
                            StatusDot(tint: agent.mark.tint, status: agent.mark.words)
                                .accessibilityHidden(agent.mark.words == agent.status.words)
                            Text(agent.status.words)
                                .foregroundStyle(Palette.status(waits: agent.waits))
                        }
                    } trailing: {
                        Label(agent.machine, systemImage: "desktopcomputer")
                            .font(.footnote)
                            .foregroundStyle(Palette.mute)
                    }
                    if let placed = agent.placed {
                        ProjectLabel(project: placed.project, worktree: placed.worktreeName)
                            .font(.footnote).foregroundStyle(Palette.mute)
                    }
                }
            }
        } else {
            Section {
                ContentUnavailableView(
                    "Agent unavailable",
                    systemImage: "person.crop.circle.badge.questionmark",
                    description: Text("Lune can’t find this agent on \(machine).")
                )
            }
        }
    }
}

private struct AgentScreenCard: View {
    let screen: String
    @Binding var isExpanded: Bool
    @Binding var wrapScreen: Bool

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded) {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Spacer()
                    Toggle("Wrap", isOn: $wrapScreen)
                        .toggleStyle(.button)
                        .controlSize(.small)
                }
                if wrapScreen {
                    Text(screen)
                        .font(.system(.footnote, design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                } else {
                    ScrollView(.horizontal) {
                        Text(screen)
                            .font(.system(.footnote, design: .monospaced))
                            .textSelection(.enabled)
                            .fixedSize()
                    }
                    .defaultScrollAnchor(.bottomLeading)
                }
            }
        } label: {
            Text("Screen")
        }
    }
}

private struct AgentMenuChoices: View {
    let choices: [String]
    let chosen: UInt32
    let onChoose: (UInt32, String) -> Void

    var body: some View {
        ForEach(Array(choices.enumerated()), id: \.offset) { index, label in
            let isChosen = index == chosen
            Button {
                guard let choiceIndex = UInt32(exactly: index) else {
                    preconditionFailure("menu choice index exceeds UInt32")
                }
                onChoose(choiceIndex, label)
            } label: {
                HStack(spacing: 12) {
                    Text("\(index + 1). \(label)")
                        .multilineTextAlignment(.leading)
                        .fontWeight(isChosen ? .semibold : .regular)
                        .foregroundStyle(isChosen ? Palette.accent : Palette.text)
                    Spacer()
                    Image(systemName: isChosen ? "checkmark.circle.fill" : "circle")
                        .foregroundStyle(isChosen ? Palette.accent : Palette.mute)
                        .accessibilityHidden(true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .touchTarget()
            }
            .accessibilitySelected(isChosen)
        }
    }
}
