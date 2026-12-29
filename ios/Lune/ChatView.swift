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
    let machines: [MachineReach]
    @Binding var chats: ChatHistory
    @State private var brief: AskPlace?

    var body: some View {
        Group {
            if let thread = chats.current {
                ChatTranscript(
                    thread: thread,
                    machines: machines,
                    pick: { pick($0, $1) },
                    switchOfflineHost: { pick($0, $1, carryDraft: true) }
                )
                .id(thread.id)
                .toolbar { controls(thread) }
            } else {
                ContentUnavailableView("Connect a machine", systemImage: "desktopcomputer")
            }
        }
        .navigationTitle("Chat")
        .navigationBarTitleDisplayMode(.inline)
        .onChange(of: machines, initial: true) { _, _ in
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
            }
        }
        .dismissOnPushRoute($brief)
    }

    @ToolbarContentBuilder
    private func controls(_ current: ChatThread) -> some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            history(current)
        }
        ToolbarItem(placement: .principal) {
            ChatHostMenu(current: current, machines: machines) { pick($0, $1) }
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

    private func pick(_ machine: String, _ harness: Harness, carryDraft: Bool = false) {
        chats.pick(machine, harness, carryDraft: carryDraft)
    }
}

struct ScrollFollow: Equatable {
    private let turnID: AskTurn.ID?
    private let stepCount: Int
    private let stopped: TurnStop?
    private let waiting: Bool

    init(lastTurn: AskTurn?, waiting: Bool) {
        turnID = lastTurn?.id
        stepCount = lastTurn?.steps.count ?? 0
        stopped = lastTurn?.stopped
        self.waiting = waiting
    }

    func shouldScroll(from previous: Self, awayFromEnd: Bool) -> Bool {
        if turnID != previous.turnID { return true }
        return !awayFromEnd && self != previous
    }
}

private struct ChatTranscript: View {
    let thread: ChatThread
    let machines: [MachineReach]
    let pick: (String, Harness) -> Void
    let switchOfflineHost: (String, Harness) -> Void
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.scenePhase) private var phase
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @ScaledMetric(relativeTo: .body) private var harnessIconSize: CGFloat = 20
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool
    @State private var awayFromEnd = false
    @State private var pendingEdit: String?
    @State private var surface = UUID()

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
                            retry: access.canSend ? { retry(turn) } : nil,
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
            .simultaneousGesture(
                TapGesture().onEnded { _ in typing = false },
                including: typing ? .all : .subviews
            )
            .onChange(of: ScrollFollow(lastTurn: thread.turns.last, waiting: waiting)) { old, new in
                if new.shouldScroll(from: old, awayFromEnd: awayFromEnd) {
                    reader.scrollTo("end", anchor: .bottom)
                }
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
        .offlineHostBannerInset(
            away: activeMachine?.away,
            switchAction: switchAction,
            retry: { luned.refresh(via: $0) }
        )
        .safeAreaInset(edge: .bottom) {
            AskComposer(
                outbox: thread.outbox, dictation: dictation,
                prompt: "Message \(thread.harness.title)",
                access: access, typing: $typing,
                send: {
                    guard access.canSend else { return }
                    dictation.stop()
                    dictation.clearNotice()
                    if GCKeyboard.coalesced == nil { typing = false }
                    thread.send(using: luned, announcements: announcements, surface: surface)
                },
                toggleDictation: {
                    typing = false
                    dictation.toggle(
                        into: thread.outbox, announcements: announcements, surface: surface)
                },
                stop: thread.busy ? { thread.cancel() } : nil
            )
        }
        .draftReplaceAlert(pending: $pendingEdit, outbox: thread.outbox, typing: $typing)
        .announce(
            waiting ? Spoken("Waiting for \(thread.harness.title)", .low) : nil,
            settles: AnnouncementBus.busySettle,
            surface: surface
        )
        .announceReachability(of: activeMachine, surface: surface)
        .announceNews(of: thread.turns.last, surface: surface)
        .outboxFeedback(thread.outbox, surface: surface)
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

    private var activeMachine: MachineReach? { machines.first { $0.name == thread.machine } }

    private var access: ComposerAccess {
        ComposerAccess(busy: thread.busy, reach: activeMachine)
    }

    private var switchAction: HostSwitchAction? {
        guard
            let target = MachineReachability.alternateOnlineHost(
                in: machines, excluding: thread.machine)
        else { return nil }
        return HostSwitchAction(target: target) {
            dictation.stop()
            switchOfflineHost(target, thread.harness)
        }
    }

    private var waiting: Bool { thread.busy && !thread.outbox.locked }

    private var welcomeColumns: [GridItem] {
        if dynamicTypeSize.isAccessibilitySize {
            return [GridItem(.flexible(), spacing: 10)]
        }
        return [GridItem(.adaptive(minimum: 128), spacing: 10)]
    }

    private func retry(_ turn: AskTurn) {
        guard access.canSend else { return }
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
        .simultaneousGesture(
            TapGesture().onEnded { _ in typing = false },
            including: typing ? .all : .subviews
        )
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
