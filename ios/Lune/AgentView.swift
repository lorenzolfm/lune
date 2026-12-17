import GameController
import LunePhone
import SwiftUI

struct AgentView: View {
    let terminal: TerminalKey
    @Environment(Luned.self) private var luned
    @State private var waiting: Waiting?
    @State private var unread: String?
    @State private var unanswered: String?
    @State private var loads: UInt64 = 0
    @State private var outbox = Outbox()
    @State private var sentOn: UInt64?
    @State private var answering = false
    @State private var asking: AskPlace?
    @State private var screenExpanded = false
    @State private var screenDisclosureTouched = false
    @State private var wrapScreen = true
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool

    var body: some View {
        let agent = luned.agent(at: terminal)
        MoonList {
            AgentStatusHeader(agent: agent)
            if let unanswered {
                Section { ErrorNotice(unanswered) }
            }
            if let unread {
                Section { ErrorNotice(unread) }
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
                AgentComposer(
                    outbox: outbox,
                    dictation: dictation,
                    typing: $typing,
                    disabled: answering,
                    onSend: { send(on: waiting.at) }
                )
            }
        }
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .onAppear { luned.saw(terminal) }
        .onDisappear {
            typing = false
            dictation.stop()
            luned.saw(terminal)
        }
        .refreshable { await load() }
        .task(id: agent) { await load() }
    }

    @ViewBuilder
    private var waitingSections: some View {
        if let waiting {
            if let said = lastMessage(of: waiting) {
                Section("Last message") {
                    Text(LocalizedStringKey(said))
                        .textSelection(.enabled)
                }
            }
            Section {
                AgentScreenCard(
                    screen: waiting.screen,
                    isExpanded: screenExpansionBinding,
                    wrapScreen: $wrapScreen
                )
            }
            answers(to: waiting)
            if !acceptsWords(waiting), hasOutboxNote {
                Section {
                    OutboxNote(outbox: outbox, enabled: !answering) {
                        send(on: waiting.at)
                    }
                }
            }
            Section("Actions") {
                Button("Escape", systemImage: "escape", role: .destructive) {
                    answer(.escape, on: waiting.at)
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
                    answer(.choice(index: UInt32(index), label: label), on: waiting.at)
                }
            }
            .disabled(answering || outbox.locked)
        case .words:
            EmptyView()
        case .unread(let why):
            Section("Answer") {
                Text(why).foregroundStyle(Palette.mute)
            }
        }
    }

    private var screenExpansionBinding: Binding<Bool> {
        Binding(
            get: { screenExpanded },
            set: { expanded in
                screenDisclosureTouched = true
                screenExpanded = expanded
            }
        )
    }

    private func lastMessage(of waiting: Waiting) -> String? {
        guard let said = waiting.said, !said.isEmpty else { return nil }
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

    private func load() async {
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
                dictation.stop()
            }
            if !screenDisclosureTouched {
                screenExpanded = lastMessage(of: read) == nil
            }
            waiting = read
            unread = nil
        case .failure(let error):
            unread = reason(error)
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
            if keyboard {
                typing = true
            }
        }
    }

    private func answer(_ answer: Answer, on screen: Screen) {
        precondition(!answering && !outbox.locked)
        dictation.stop()
        typing = false
        answering = true
        Task {
            do {
                try await luned.answer(answer, on: screen)
                unanswered = nil
            } catch {
                unanswered = reason(error)
            }
            await load()
            answering = false
        }
    }
}

private struct AgentStatusHeader: View {
    let agent: Agent?

    var body: some View {
        if let agent {
            Section {
                VStack(alignment: .leading, spacing: 6) {
                    AdaptiveRowHeader {
                        HStack(spacing: 6) {
                            MarkGlyph(mark: agent.mark)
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
                            .font(.footnote)
                            .foregroundStyle(Palette.mute)
                    }
                }
            }
        } else {
            Section {
                Text("luned no longer shows this agent").foregroundStyle(Palette.mute)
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
    let onChoose: (Int, String) -> Void

    var body: some View {
        ForEach(Array(choices.enumerated()), id: \.offset) { index, label in
            Button {
                onChoose(index, label)
            } label: {
                HStack(spacing: 12) {
                    Text("\(index + 1). \(label)")
                        .multilineTextAlignment(.leading)
                        .fontWeight(index == chosen ? .semibold : .regular)
                        .foregroundStyle(index == chosen ? Palette.accent : Palette.text)
                    Spacer()
                    Image(
                        systemName: index == chosen ? "checkmark.circle.fill" : "circle"
                    )
                    .foregroundStyle(index == chosen ? Palette.accent : Palette.mute)
                    .accessibilityHidden(true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .touchTarget()
            }
            .accessibilitySelected(index == chosen)
        }
    }
}
