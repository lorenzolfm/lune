import GameController
import LunePhone
import SwiftUI

extension Harness {
    static var choices: [Harness] { [.claudeCode, .antigravity, .codex, .pi] }

    var title: String {
        switch self {
        case .claudeCode: "Claude"
        case .antigravity: "agy"
        case .codex: "Codex"
        case .pi: "Pi"
        }
    }
}

struct HarnessPicker: View {
    @Binding var selection: Harness

    var body: some View {
        Picker("Agent", selection: $selection) {
            ForEach(Harness.choices, id: \.self) { harness in
                Label(harness.title, image: "harness-\(harness.program)").tag(harness)
            }
        }
    }
}

@Observable
private final class ChatThread: Identifiable {
    let id = UUID()
    let machine: String
    let harness: Harness
    let outbox = Outbox()
    private var conversation: Conversation?
    private(set) var turns: [AskTurn] = []
    private(set) var busy = false

    init(machine: String, harness: Harness) {
        self.machine = machine
        self.harness = harness
    }

    var empty: Bool { turns.isEmpty && outbox.typed.isEmpty && !busy }

    func send(using luned: Luned) {
        guard !busy, outbox.ready else { return }
        busy = true
        Task { await deliver(using: luned) }
    }

    private func deliver(using luned: Luned) async {
        defer { busy = false }
        var accepted: Asking?
        await outbox.send { [self] words in
            let thread = try conversation ?? luned.chat(on: machine, with: harness)
            let turn = try thread.ask(words: words)
            try await turn.arrived()
            conversation = thread
            turns.append(AskTurn(words: words))
            accepted = turn
        }
        guard let accepted else { return }
        outbox.movedOn()
        let index = turns.count - 1
        do {
            while let step = try await accepted.next() {
                turns[index].steps.append(step)
            }
        } catch {
            turns[index].failed = reason(error)
        }
    }
}

struct ChatView: View {
    let machines: [String]
    @State private var thread: ChatThread?
    @State private var recent: [ChatThread] = []
    @State private var brief: AskPlace?

    var body: some View {
        Group {
            if let thread {
                ChatTranscript(thread: thread, pick: pick)
                    .id(thread.id)
                    .toolbar { controls(thread) }
            } else {
                ContentUnavailableView("Connect a machine", systemImage: "desktopcomputer")
            }
        }
        .navigationTitle("Chat")
        .navigationBarTitleDisplayMode(.inline)
        .onChange(of: machines, initial: true) { _, names in
            if let thread, names.contains(thread.machine) { return }
            if let first = names.first {
                pick(first, thread?.harness ?? .claudeCode)
            } else if let old = thread {
                remember(old)
                thread = nil
            }
        }
        .sheet(item: $brief) { place in
            NavigationStack {
                AskView(place: place, opening: nil)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("Done") { brief = nil }
                        }
                    }
            }
        }
    }

    @ToolbarContentBuilder
    private func controls(_ current: ChatThread) -> some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            history(current)
        }
        ToolbarItem(placement: .principal) {
            Menu {
                HarnessPicker(
                    selection: Binding(
                        get: { current.harness },
                        set: { pick(current.machine, $0) }
                    ))
                if machines.count > 1 {
                    Picker(
                        "Machine",
                        selection: Binding(
                            get: { current.machine },
                            set: { pick($0, current.harness) }
                        )
                    ) {
                        ForEach(machines, id: \.self) { name in Text(name).tag(name) }
                    }
                }
            } label: {
                VStack(spacing: 1) {
                    HStack(spacing: 5) {
                        Text(current.harness.title).font(.headline)
                        Image(systemName: "chevron.down").font(.caption2).accessibilityHidden(true)
                    }
                    Text(current.machine).font(.caption).foregroundStyle(Palette.mute)
                }
                .lineLimit(1)
                .foregroundStyle(Palette.text)
                .touchTarget()
            }
            .accessibilityLabel("Choose agent and machine")
            .accessibilityValue("\(current.harness.title), \(current.machine)")
        }
        ToolbarItem(placement: .topBarTrailing) {
            Button("New chat", systemImage: "square.and.pencil") {
                show(ChatThread(machine: current.machine, harness: current.harness))
            }
            .disabled(current.empty)
        }
    }

    private func history(_ current: ChatThread) -> some View {
        Menu {
            Button("Talk brief · Claude", systemImage: "text.page") {
                brief = AskPlace(machine: current.machine, target: .talk, title: "Talk")
            }
            Section("Recent chats") {
                ForEach(recent) { chat in
                    Button {
                        show(chat)
                    } label: {
                        Text(String((chat.turns.first?.words ?? "Draft").prefix(72)))
                        Text("\(chat.harness.title) · \(chat.machine)")
                    }
                    .disabled(!machines.contains(chat.machine))
                }
            }
        } label: {
            Label("Recent chats and brief", systemImage: "clock.arrow.circlepath")
                .foregroundStyle(Palette.text)
        }
    }

    private func pick(_ machine: String, _ harness: Harness) {
        if thread?.machine == machine && thread?.harness == harness { return }
        let existing = recent.first { $0.machine == machine && $0.harness == harness }
        show(existing ?? ChatThread(machine: machine, harness: harness))
    }

    private func show(_ next: ChatThread) {
        recent.removeAll { $0 === next }
        if let thread { remember(thread) }
        thread = next
    }

    private func remember(_ old: ChatThread) {
        guard !old.empty else { return }
        recent.insert(old, at: 0)
        if recent.count > 24,
            let index = recent.lastIndex(where: { !$0.busy && $0.outbox.typed.isEmpty })
        {
            recent.remove(at: index)
        }
    }
}

private struct ChatTranscript: View {
    let thread: ChatThread
    let pick: (String, Harness) -> Void
    @Environment(Luned.self) private var luned
    @Environment(\.scenePhase) private var phase
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool
    @State private var awayFromEnd = false

    var body: some View {
        ScrollViewReader { reader in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 26) {
                    ForEach(thread.turns) { turn in
                        ChatExchange(turn: turn, harness: thread.harness)
                    }
                    if thread.busy && !thread.outbox.locked {
                        LabeledProgressView("Waiting for \(thread.harness.title)")
                            .foregroundStyle(Palette.mute)
                    }
                    Color.clear.frame(height: 1).id("end")
                }
                .padding(.horizontal, 18)
                .padding(.top, 16)
            }
            .defaultScrollAnchor(.bottom, for: .initialOffset)
            .scrollDismissesKeyboard(.interactively)
            .onChange(of: thread.turns.count) { _, _ in
                reader.scrollTo("end", anchor: .bottom)
            }
            .onScrollGeometryChange(for: Bool.self) { geometry in
                geometry.contentSize.height - geometry.visibleRect.maxY > 100
            } action: { _, far in
                awayFromEnd = far
            }
            .overlay(alignment: .bottom) {
                if awayFromEnd {
                    Button {
                        reader.scrollTo("end", anchor: .bottom)
                    } label: {
                        Label("Latest message", systemImage: "arrow.down")
                            .labelStyle(.iconOnly)
                            .touchTarget()
                            .background(.regularMaterial, in: Circle())
                    }
                    .padding(.bottom, 6)
                }
            }
            .overlay {
                if thread.turns.isEmpty && !thread.busy {
                    welcome
                }
            }
        }
        .background(Palette.ink.ignoresSafeArea())
        .safeAreaInset(edge: .bottom) {
            AskComposer(
                outbox: thread.outbox, dictation: dictation,
                prompt: "Message \(thread.harness.title)", enabled: !thread.busy, typing: $typing,
                send: {
                    dictation.stop()
                    dictation.clearNotice()
                    if GCKeyboard.coalesced == nil { typing = false }
                    thread.send(using: luned)
                },
                toggleDictation: {
                    typing = false
                    dictation.toggle(into: thread.outbox)
                }
            )
        }
        .onDisappear {
            typing = false
            dictation.stop()
        }
        .onChange(of: typing) { _, focused in
            if focused { dictation.stop() }
        }
        .onChange(of: phase) { _, now in
            if now == .background || (now == .inactive && dictation.isListening) {
                dictation.stop()
            }
        }
    }

    private var welcome: some View {
        ScrollView {
            VStack(spacing: 18) {
                Text("Who would you like to chat with?")
                    .font(.title2.bold())
                    .multilineTextAlignment(.center)
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 128), spacing: 10)], spacing: 10) {
                    ForEach(Harness.choices, id: \.self) { agent in
                        let selected = agent == thread.harness
                        Button {
                            pick(thread.machine, agent)
                        } label: {
                            HStack(spacing: 8) {
                                Image("harness-\(agent.program)")
                                    .resizable().scaledToFit().frame(width: 20, height: 20)
                                    .accessibilityHidden(true)
                                Text(agent.title).font(.body.weight(.medium))
                                Spacer(minLength: 0)
                                if selected {
                                    Image(systemName: "checkmark").font(.caption.bold())
                                        .foregroundStyle(Palette.accent).accessibilityHidden(true)
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .touchTarget()
                            .background(Palette.surface, in: RoundedRectangle(cornerRadius: 16))
                            .overlay {
                                if selected {
                                    RoundedRectangle(cornerRadius: 16).stroke(Palette.accent)
                                }
                            }
                        }
                        .buttonStyle(.plain)
                        .accessibilitySelected(selected)
                    }
                }
                Text("Chat uses messages only. Start an agent in Work to edit files.")
                    .font(.footnote).foregroundStyle(Palette.mute)
                    .multilineTextAlignment(.center)
            }
            .padding(24)
        }
        .defaultScrollAnchor(.center, for: .alignment)
        .scrollDismissesKeyboard(.interactively)
    }
}

private struct ChatExchange: View {
    let turn: AskTurn
    let harness: Harness

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(verbatim: turn.words)
                .textSelection(.enabled)
                .padding(.horizontal, 16)
                .padding(.vertical, 11)
                .background(Palette.lifted, in: RoundedRectangle(cornerRadius: 20))
                .padding(.leading, 38)
                .frame(maxWidth: .infinity, alignment: .trailing)
                .accessibilityLabel("You, \(turn.words)")
            if !turn.steps.isEmpty {
                Label(harness.title, image: "harness-\(harness.program)")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Palette.mute)
                ForEach(Array(turn.steps.enumerated()), id: \.offset) { _, step in
                    StepRow(step: step).lineSpacing(4)
                }
            }
            if let failed = turn.failed {
                ErrorNotice(failed)
            }
        }
    }
}
