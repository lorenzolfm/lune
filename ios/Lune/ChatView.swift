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

struct ChatView: View {
    let machines: [Machine]
    @Binding var chats: ChatHistory
    @State private var brief: AskPlace?

    private var machineStates: [MachineReachState] {
        machines.map { MachineReachState(name: $0.name, reached: $0.reached) }
    }

    var body: some View {
        Group {
            if let thread = chats.current {
                ChatTranscript(thread: thread, machines: machines, pick: pick)
                    .id(thread.id)
                    .toolbar { controls(thread) }
            } else {
                ContentUnavailableView("Connect a machine", systemImage: "desktopcomputer")
            }
        }
        .navigationTitle("Chat")
        .navigationBarTitleDisplayMode(.inline)
        .onChange(of: machineStates, initial: true) { _, _ in
            if let thread = chats.current, machines.contains(where: { $0.name == thread.machine }) {
                return
            }
            if let preferred = MachineReachability.defaultHost(in: machines) {
                pick(preferred, chats.current?.harness ?? .claudeCode)
            }
        }
        .alert("Recent chats are full", isPresented: $chats.full) {
            if let thread = chats.current, !thread.busy,
                let fallback = MachineReachability.defaultHost(in: machines)
            {
                Button("Discard current chat", role: .destructive) {
                    let machine =
                        machines.contains { $0.name == thread.machine } ? thread.machine : fallback
                    chats.discard(thread, on: machine)
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(
                "All recent chats have drafts or pending replies. Clear a draft or wait for a reply to make room."
            )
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
        let currentMachine = machines.first { $0.name == current.machine }
        let reached = currentMachine?.reached
        let hostColor = reached?.hostLabelColor(online: Palette.mute) ?? Palette.mute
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
                MachineReachabilityPicker(
                    machines: machines,
                    selection: Binding(
                        get: { current.machine },
                        set: { pick($0, current.harness) }
                    )
                )
            } label: {
                VStack(spacing: 1) {
                    HStack(spacing: 5) {
                        Text(current.harness.title).font(.headline)
                        Image(systemName: "chevron.down").font(.caption2).accessibilityHidden(true)
                    }
                    HStack(spacing: 4) {
                        if let reached, !reached.isReached {
                            Image(systemName: reached.toolbarIndicatorSymbol)
                                .font(.caption2)
                                .foregroundStyle(reached.toolbarIndicatorColor)
                                .accessibilityHidden(true)
                        }
                        Text(current.machine).font(.caption).foregroundStyle(hostColor)
                    }
                }
                .lineLimit(1)
                .truncationMode(.middle)
                .foregroundStyle(Palette.text)
                .touchTarget()
            }
            .accessibilityLabel("Choose agent and machine")
            .accessibilityValue(
                MachineReachability.selectorAccessibilityValue(
                    prefix: current.harness.title,
                    host: current.machine,
                    reached: reached
                )
            )
        }
        ToolbarItem(placement: .topBarTrailing) {
            Button("New chat", systemImage: "square.and.pencil") {
                chats.show(ChatThread(machine: current.machine, harness: current.harness))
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
                ForEach(chats.recent) { chat in
                    Button {
                        chats.show(chat)
                    } label: {
                        Text(
                            verbatim: String(
                                (chat.turns.first?.words ?? chat.outbox.typed).prefix(72)))
                        Text("\(chat.harness.title) · \(chat.machine)")
                    }
                    .disabled(!machines.contains { $0.name == chat.machine })
                }
            }
        } label: {
            Label("Recent chats and brief", systemImage: "clock.arrow.circlepath")
                .foregroundStyle(Palette.text)
        }
    }

    private func pick(_ machine: String, _ harness: Harness) {
        chats.pick(machine, harness)
    }
}

private struct ChatTranscript: View {
    let thread: ChatThread
    let machines: [Machine]
    let pick: (String, Harness) -> Void
    @Environment(Luned.self) private var luned
    @Environment(\.scenePhase) private var phase
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @ScaledMetric(relativeTo: .body) private var harnessIconSize: CGFloat = 20
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool
    @State private var awayFromEnd = false
    @State private var pendingEdit: String?

    var body: some View {
        ScrollViewReader { reader in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 26) {
                    if thread.trimmed {
                        Text("Showing the most recent messages")
                            .font(.footnote).foregroundStyle(Palette.mute)
                    }
                    ForEach(thread.turns) { turn in
                        ChatExchange(
                            turn: turn,
                            harness: thread.harness,
                            retry: thread.busy ? nil : { retry(turn) },
                            edit: thread.busy ? nil : { edit(turn.words) }
                        )
                    }
                    if waiting {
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
            .onChange(of: thread.turns.last?.id) { _, _ in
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
        .refreshable { await luned.refresh() }
        .background(Palette.ink.ignoresSafeArea())
        .safeAreaInset(edge: .top, spacing: 0) {
            if let machine = activeMachine, !machine.reached.isReached {
                OfflineHostBanner(
                    machine: machine,
                    switchTarget: alternateOnlineHost,
                    onSwitch: { pick($0, thread.harness) }
                )
                .padding(.horizontal, 14)
                .padding(.top, 8)
                .padding(.bottom, 4)
                .background(Palette.ink)
            }
        }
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
                },
                stop: thread.busy ? { thread.cancel() } : nil
            )
        }
        .draftReplaceAlert(pending: $pendingEdit, outbox: thread.outbox, typing: $typing)
        .announce(waiting ? Spoken("Waiting for \(thread.harness.title)", .low) : nil)
        .announceNews(of: thread.turns.last)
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

    private var activeMachine: Machine? {
        machines.first { $0.name == thread.machine }
    }

    private var alternateOnlineHost: String? {
        MachineReachability.alternateOnlineHost(in: machines, excluding: thread.machine)
    }

    private var waiting: Bool { thread.busy && !thread.outbox.locked }

    private var welcomeColumns: [GridItem] {
        if dynamicTypeSize.isAccessibilitySize {
            return [GridItem(.flexible(), spacing: 10)]
        }
        return [GridItem(.adaptive(minimum: 128), spacing: 10)]
    }

    private func retry(_ turn: AskTurn) {
        dictation.stop()
        dictation.clearNotice()
        if GCKeyboard.coalesced == nil { typing = false }
        thread.retry(turn, using: luned)
    }

    private func edit(_ words: String) {
        guard !thread.busy else { return }
        dictation.stop()
        dictation.clearNotice()
        if thread.outbox.loadDraft(words) {
            typing = true
        } else {
            pendingEdit = words
        }
    }

    private var welcome: some View {
        ScrollView {
            VStack(spacing: 18) {
                Text("Who would you like to chat with?")
                    .font(.title2.bold())
                    .multilineTextAlignment(.center)
                LazyVGrid(columns: welcomeColumns, spacing: 10) {
                    ForEach(Harness.choices, id: \.self) { agent in
                        let selected = agent == thread.harness
                        Button {
                            pick(thread.machine, agent)
                        } label: {
                            HStack(spacing: 8) {
                                Image("harness-\(agent.program)")
                                    .resizable()
                                    .scaledToFit()
                                    .frame(width: harnessIconSize, height: harnessIconSize)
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
                            .controlBorder(cornerRadius: 16, selected: selected)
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
    let retry: (() -> Void)?
    let edit: (() -> Void)?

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
            if let stopped = turn.stopped {
                TurnStopNotice(stopped: stopped, retry: retry, edit: edit)
            }
        }
    }
}
