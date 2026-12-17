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

    var body: some View {
        let agent = luned.agent(at: terminal)
        MoonList {
            if let agent {
                Section {
                    Label(agent.machine, systemImage: "desktopcomputer")
                        .foregroundStyle(Palette.mute)
                    if let placed = agent.placed {
                        ProjectLabel(project: placed.project, worktree: placed.worktreeName)
                            .foregroundStyle(Palette.mute)
                    }
                    HStack {
                        MarkGlyph(mark: agent.mark)
                        Text(agent.status.words)
                            .foregroundStyle(Palette.status(waits: agent.waits))
                    }
                }
            } else {
                Section {
                    ContentUnavailableView(
                        "Agent unavailable",
                        systemImage: "person.crop.circle.badge.questionmark",
                        description: Text(
                            "This agent is no longer active on \(terminal.machine()).")
                    )
                }
            }
            if let unanswered {
                Section {
                    ErrorNotice(
                        unanswered,
                        retry: { Task { await load() } },
                        dismiss: { self.unanswered = nil })
                }
            }
            if let unread {
                Section {
                    ErrorNotice(unread) {
                        Task { await load() }
                    }
                }
            }
            if let waiting {
                Section("Screen") {
                    ScrollView(.horizontal) {
                        Text(waiting.screen)
                            .font(.system(.caption2, design: .monospaced))
                            .textSelection(.enabled)
                            .fixedSize()
                    }
                    .defaultScrollAnchor(.bottomLeading)
                }
                if let said = waiting.said {
                    Section("Last message") {
                        Text(said).textSelection(.enabled)
                    }
                }
                Section("Answer") {
                    answers(to: waiting)
                    OutboxNote(outbox: outbox) { send(on: waiting.at) }
                    Button("Escape", role: .destructive) { answer(.escape, on: waiting.at) }
                }
                .disabled(answering || outbox.locked)
            } else if unread == nil {
                LabeledProgressView("Loading agent screen")
            }
        }
        .navigationTitle(agent?.name ?? "Agent")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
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
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .onAppear { luned.saw(terminal) }
        .onDisappear { luned.saw(terminal) }
        .refreshable { await load() }
        .task(id: agent) { await load() }
    }

    @ViewBuilder
    private func answers(to waiting: Waiting) -> some View {
        switch waiting.asks {
        case .menu(let choices, let chosen):
            ForEach(Array(choices.enumerated()), id: \.offset) { index, label in
                Button {
                    answer(.choice(index: UInt32(index), label: label), on: waiting.at)
                } label: {
                    HStack {
                        Text("\(index + 1). \(label)")
                        Spacer()
                        if index == chosen {
                            Image(systemName: "arrowtriangle.left.fill")
                                .accessibilityHidden(true)
                        }
                    }
                }
                .accessibilitySelected(index == chosen)
            }
        case .words:
            TextField("Your words", text: $outbox.typed, axis: .vertical)
                .lineLimit(1...8)
                .typed(into: outbox)
            SendButton(title: "Send", systemImage: "paperplane", outbox: outbox) {
                send(on: waiting.at)
            }
        case .unread(let why):
            Text(why).foregroundStyle(Palette.mute)
        }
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
            waiting = read
            unread = nil
        case .failure(let error):
            unread = reason(error)
        }
    }

    private var busy: Bool {
        if case .busy = luned.agent(at: terminal)?.status { true } else { false }
    }

    private func send(on screen: Screen) {
        precondition(!answering)
        let going: (String) async throws -> Void = { words in
            try await luned.answer(.text(text: words), on: screen)
        }
        Task {
            await outbox.send(going)
            sentOn = nil
            await load()
            if outbox.outgoing.clears() {
                sentOn = waiting?.at.shown
            }
        }
    }

    private func answer(_ answer: Answer, on screen: Screen) {
        precondition(!answering && !outbox.locked)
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
