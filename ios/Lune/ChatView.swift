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
        .onChange(of: machines, initial: true) { _, updated in
            chats.reconcile(machines: updated)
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
                "All recent chats have drafts, queued prompts or pending replies. Clear a draft or a queue, or wait for a reply, to make room."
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
        let hostAvailable = machines.contains { $0.name == current.machine }
        ToolbarItem(placement: .topBarLeading) {
            history(current, hostAvailable: hostAvailable)
        }
        ToolbarItem(placement: .principal) {
            ChatHostMenu(current: current, machines: machines) { pick($0, $1) }
        }
        ToolbarItem(placement: .topBarTrailing) {
            Button("New chat", systemImage: "square.and.pencil") {
                chats.show(ChatThread(machine: current.machine, harness: current.harness))
            }
            .disabled(current.empty || !hostAvailable)
        }
    }

    private func history(_ current: ChatThread, hostAvailable: Bool) -> some View {
        Menu {
            Button("Talk brief · Claude", systemImage: "text.page") {
                brief = AskPlace(machine: current.machine, target: .talk, title: "Talk")
            }
            .disabled(!hostAvailable)
            Section("Recent chats") {
                ForEach(chats.recent) { chat in
                    Button {
                        chats.show(chat)
                    } label: {
                        Text(
                            verbatim: String(
                                (chat.turns.first?.words ?? chat.queued.first?.words
                                    ?? chat.outbox.typed).prefix(72)))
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
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool
    @State private var awayFromEnd = false
    @State private var pendingEdit: String?
    @State private var pendingQueuedEdit: QueuedPrompt?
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
                    if thread.waiting {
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
            .onChange(
                of: ScrollFollow(lastTurn: thread.turns.last, waiting: thread.waiting)
            ) { old, new in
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
                    ChatWelcome(harness: thread.harness, reachable: activeMachine != nil) {
                        pick(thread.machine, $0)
                    }
                    .simultaneousGesture(
                        TapGesture().onEnded { _ in typing = false },
                        including: typing ? .all : .subviews
                    )
                }
            }
        }
        .refreshable { await luned.refresh() }
        .background(Palette.ink.ignoresSafeArea())
        .safeAreaInset(edge: .top, spacing: 0) {
            if let hostBanner {
                Group {
                    switch hostBanner {
                    case .away(let away):
                        OfflineHostBanner(
                            away: away,
                            switchAction: switchAction,
                            retry: { luned.refresh(via: $0) }
                        )
                    case .removed(let machine, let reason):
                        RemovedHostBanner(
                            machine: machine,
                            reason: reason,
                            switchAction: switchAction
                        )
                    }
                }
                .padding(.horizontal, 14)
                .padding(.top, 8)
                .padding(.bottom, 4)
                .background(Palette.ink)
            }
        }
        .safeAreaInset(edge: .bottom) {
            VStack(spacing: 0) {
                if !thread.queued.isEmpty {
                    QueuedPromptsTray(
                        items: thread.queued,
                        state: trayState,
                        canSendNow: activeMachine?.isReached == true,
                        edit: editQueued,
                        sendNow: { item in
                            leaveComposer()
                            thread.sendNow(
                                item.id, using: luned, announcements: announcements,
                                surface: surface
                            )
                        },
                        remove: { item in thread.removeQueued(item.id) }
                    )
                }
                AskComposer(
                    outbox: thread.outbox, dictation: dictation,
                    prompt: "Message \(thread.harness.title)",
                    access: access, typing: $typing,
                    send: {
                        guard access.canSubmit else { return }
                        leaveComposer()
                        thread.send(using: luned, announcements: announcements, surface: surface)
                    },
                    toggleDictation: {
                        typing = false
                        dictation.toggle(
                            into: thread.outbox, announcements: announcements, surface: surface)
                    },
                    stop: thread.busy ? { thread.cancel(on: surface) } : nil
                )
            }
        }
        .draftReplaceAlert(pending: $pendingEdit, outbox: thread.outbox, typing: $typing)
        .draftReplaceAlert(pending: $pendingQueuedEdit, typing: $typing) { item in
            thread.editQueued(item.id, replacingDraft: true)
        }
        .announce(
            thread.waitingAnnouncement,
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

    private var hostBanner: ChatHostBanner? {
        ChatHostBanner(machine: thread.machine, in: machines)
    }

    private var access: ComposerAccess {
        ComposerAccess(busy: thread.busy, reach: activeMachine, queue: thread.composerQueue)
    }

    private var trayState: QueuedPromptsTray.State {
        guard thread.busy else { return .paused }
        return thread.canQueue ? .sending : .full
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

    private func leaveComposer() {
        dictation.stop()
        dictation.clearNotice()
        if GCKeyboard.coalesced == nil { typing = false }
    }

    private func retry(_ turn: AskTurn) {
        guard access.canSend else { return }
        leaveComposer()
        thread.retry(turn, using: luned, announcements: announcements, surface: surface)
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

    private func editQueued(_ item: QueuedPrompt) {
        guard !thread.outbox.locked else { return }
        dictation.stop()
        dictation.clearNotice()
        if thread.editQueued(item.id) {
            typing = true
        } else {
            pendingQueuedEdit = item
        }
    }
}
