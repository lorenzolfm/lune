import GameController
import LunePhone
import SwiftUI

struct AskView: View {
    let place: AskPlace
    let opening: Opening?
    var onDismissSheet: (() -> Void)?
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var turns: [AskTurn] = []
    @State private var briefStatus: BriefStatus = .empty
    @State private var briefAnnouncement = BriefAnnouncementGate.live
    @State private var briefRetryCount: UInt64 = 0
    @State private var selectedHost: String?
    @State private var hostEpoch: UInt64 = 0
    @State private var outbox = Outbox()
    @State private var dictation = VoiceDictation()
    @State private var conversation: Conversation?
    @State private var asking: Asking?
    @State private var resending = false
    @State private var pendingEdit: String?
    @State private var confirmation: AskConfirmation?
    @State private var listener = AskListener()
    @State private var surface = UUID()
    @FocusState private var typing: Bool

    var body: some View {
        let follow = ScrollFollow(lastTurn: turns.last, waiting: waiting)
        MoonList {
            if place.isTalk {
                TalkBriefContent(status: briefStatus, retry: retryBrief)
            }
            if showEmptyHint {
                Text(place.emptyHint).foregroundStyle(Palette.mute)
            }
            ForEach(turns) { turn in
                TurnSection(
                    turn: turn,
                    canRetry: access.canSend,
                    canEdit: !busy && turn.tackles == nil
                )
                .equatable()
            }
            if waiting {
                LabeledProgressView("Waiting for Claude")
            }
            if follow.hasTurn {
                TranscriptScroll.endAnchor
                    .listRowBackground(Color.clear)
                    .listRowSeparator(.hidden)
                    .listRowInsets(EdgeInsets())
            }
        }
        .environment(\.defaultMinListRowHeight, 0)
        .transcriptScroll(follow: follow, isTalk: place.isTalk)
        .id(hostEpoch)
        .announceTalkBrief(
            briefStatus, gate: briefAnnouncement, isTalk: place.isTalk,
            isReached: activeMachineIsReached, surface: surface
        )
        .environment(
            \.turnActions,
            TurnActions(
                retry: { retry($0) },
                edit: { edit($0) }
            )
        )
        .announce(Self.waitingAnnouncement(isWaiting: waiting), surface: surface)
        .announceReachability(of: activeMachineReach, surface: surface)
        .announceNews(of: turns.last, surface: surface)
        .outboxFeedback(outbox, surface: surface)
        .simultaneousGesture(
            TapGesture().onEnded { _ in typing = false },
            including: typing ? .all : .subviews
        )
        .navigationTitle(place.title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if place.isTalk, machines.count > 1, let current = activeMachine {
                ToolbarItem(placement: .topBarTrailing) {
                    TalkHostMenu(machines: machines, current: current, select: requestHostSwitch)
                }
            }
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") {
                    confirmation = AskConfirmation.closing(busy: busy, dismiss: performDismiss)
                }
            }
        }
        .interactiveDismissDisabled(busy)
        .navigationBarBackButtonHidden(busy)
        .destructiveConfirmation($confirmation) {
            $0.confirmation(
                cancel: { listener.cancelAll() }, dismiss: performDismiss,
                switchHost: commitHostSwitch)
        }
        .offlineHostBannerInset(
            away: activeMachineReach?.away,
            switchAction: talkSwitchAction,
            retry: { luned.refresh(via: $0) },
            refresh: {
                if !activeMachineIsReached { await luned.refresh() }
                if place.isTalk, activeMachineIsReached {
                    await loadBrief()
                    if briefStatus.isPreparing { briefRetryCount &+= 1 }
                }
            }
        )
        .safeAreaInset(edge: .bottom) {
            AskComposer(
                outbox: outbox, dictation: dictation,
                prompt: conversation?.resumes() == true ? "Answer" : "Ask",
                access: access, typing: $typing, send: send, toggleDictation: toggleDictation,
                stop: busy ? { cancelTurn() } : nil
            )
        }
        .draftReplaceAlert(pending: $pendingEdit, outbox: outbox, typing: $typing)
        .onDisappear {
            typing = false
            dictation.stop()
        }
        .onChange(of: typing) { _, focused in if focused { dictation.stop() } }
        .onChange(of: scenePhase) { _, now in
            if now == .background || (now == .inactive && dictation.isListening) {
                dictation.stop()
            }
        }
        .onChange(of: busy) { _, active in
            if active { dictation.stop() } else { confirmation = nil }
        }
        .onChange(of: machines, initial: true) { _, _ in latchTalkHost() }
        .onChange(of: activeMachine) { _, _ in resetForHostChange() }
        .onChange(of: activeMachineIsReached) { _, reached in
            if !reached { briefStatus = briefAnnouncement.disconnect(from: briefStatus) }
        }
        .task(id: talkPollKey) {
            guard case .active(let machine, let epoch, _) = talkPollKey else { return }
            await loadBriefUntilReady(for: machine, epoch: epoch)
        }
        .task { tackle() }
    }
}

extension AskView {
    private var machines: [MachineReach] { luned.machineReaches }

    private var activeMachine: String? {
        guard place.isTalk else { return place.machine }
        return MachineReachability.preferredHost(
            in: machines, selected: selectedHost, fallback: place.machine
        )
    }

    private var activeMachineReach: MachineReach? {
        guard let name = activeMachine else { return nil }
        return machines.first { $0.name == name }
    }

    private var activeMachineIsReached: Bool { activeMachineReach?.isReached ?? false }

    private var talkSwitchAction: HostSwitchAction? {
        guard place.isTalk, let name = activeMachine,
            let target = MachineReachability.alternateOnlineHost(in: machines, excluding: name)
        else { return nil }
        return HostSwitchAction(target: target) { requestHostSwitch(to: target) }
    }

    private var waiting: Bool { asking != nil || resending }
    private var busy: Bool { waiting || outbox.locked }
    private var access: ComposerAccess { ComposerAccess(busy: busy, reach: activeMachineReach) }

    private var showEmptyHint: Bool { turns.isEmpty && (!place.isTalk || briefStatus.isEmpty) }

    private var talkPollKey: TalkPollKey {
        TalkPollKey.resolve(
            isTalk: place.isTalk, sceneActive: scenePhase == .active, reach: activeMachineReach,
            epoch: hostEpoch, retryCount: briefRetryCount)
    }

    private func latchTalkHost() {
        guard place.isTalk else { return }
        let resolved = activeMachine
        if selectedHost != resolved { selectedHost = resolved }
        confirmation = confirmation?.valid(for: resolved, in: machines)
    }

    private func retryBrief() {
        precondition(place.isTalk, "brief retry only applies to talk")
        guard case .active(let machine, _, _) = talkPollKey,
            let next = briefStatus.retrying(for: machine)
        else { return }
        briefStatus = next
        briefRetryCount &+= 1
    }

    private func resetForHostChange() {
        guard place.isTalk else { return }
        hostEpoch &+= 1
        if selectedHost != activeMachine { selectedHost = activeMachine }
        dictation.stop()
        dictation.clearNotice()
        listener.cancelAll()
        asking = nil
        resending = false
        pendingEdit = nil
        confirmation = nil
        briefAnnouncement = .live
        let draft = outbox.typed
        let nextOutbox = Outbox()
        nextOutbox.typed = draft
        outbox = nextOutbox
        briefStatus = BriefStatus.initial(for: talkPollKey)
        conversation = nil
        turns = []
        assert(turns.isEmpty, "turns must be cleared on host change")
        assert(asking == nil, "asking must be cleared on host change")
        assert(confirmation == nil, "confirmation must be cleared on host change")
        assert(!outbox.locked, "new outbox must start unlocked")
    }

    private func toggleDictation() {
        if dictation.isActive {
            dictation.stop()
            return
        }
        guard !busy else { return }
        typing = false
        dictation.toggle(into: outbox, announcements: announcements, surface: surface)
    }

    private func cancelTurn() {
        listener.sending?.cancel()
        listener.listening?.cancel()
    }

    private func requestHostSwitch(to target: String) {
        guard place.isTalk, let next = TalkHostSwitch(to: target, from: activeMachine, in: machines)
        else { return }
        confirmation = AskConfirmation.switching(next, busy: busy) { selectedHost = next.target }
    }

    private func commitHostSwitch(_ next: TalkHostSwitch) {
        if let valid = next.valid(from: activeMachine, in: machines) { selectedHost = valid.target }
    }

    private func performDismiss() {
        if let onDismissSheet { onDismissSheet() } else { dismiss() }
    }

    private func tackle() {
        guard !place.isTalk, case .tackle(let marked, let asked)? = opening, turns.isEmpty
        else { return }
        turns.append(AskTurn(words: asked, tackles: marked))
        do {
            let talk = try conversed().tackle(marked: marked)
            listen(to: talk, into: 0, epoch: hostEpoch, outbox: outbox)
        } catch {
            turns[0].stopped = .current(error)
        }
    }

    private func edit(_ words: String) {
        guard !busy else { return }
        dictation.stop()
        dictation.clearNotice()
        if outbox.loadDraft(words) { typing = true } else { pendingEdit = words }
    }

    private func loadBrief(_ request: BriefRequest = .fetch) async {
        let asked = talkPollKey
        do {
            let loaded = try await luned.talkBrief(on: activeMachine, request: request)
            guard !Task.isCancelled, talkPollKey == asked else { return }
            briefStatus = briefAnnouncement.applyLoaded(
                BriefStatus.loaded(from: loaded, existing: briefStatus.loaded))
        } catch {
            guard !Task.isCancelled, !(error is CancellationError), talkPollKey == asked
            else { return }
            briefStatus = briefAnnouncement.applyLoaded(
                .failed(existing: briefStatus.loaded, message: reason(error)))
        }
    }

    private func loadBriefUntilReady(for target: String, epoch: UInt64) async {
        precondition(place.isTalk, "brief polling only applies to talk")
        precondition(!target.isEmpty, "brief target machine must not be empty")
        let briefPollInterval = Duration.seconds(2)
        let briefPollAttemptsMax = 180
        guard !Task.isCancelled else { return }
        let (next, request) = briefStatus.startingPoll(for: target)
        briefStatus = next
        await loadBrief(request)
        for _ in 0..<briefPollAttemptsMax {
            guard !Task.isCancelled, hostEpoch == epoch, activeMachine == target,
                briefStatus.isPreparing
            else { return }
            guard (try? await Task.sleep(for: briefPollInterval)) != nil else { return }
            await loadBrief()
        }
        if !Task.isCancelled, hostEpoch == epoch, activeMachine == target, briefStatus.isPreparing {
            briefStatus = .failed(
                existing: briefStatus.loaded,
                message: "Brief is still preparing. Pull to refresh or retry."
            )
        }
    }

    private func conversed() throws -> Conversation {
        if let conversation { return conversation }
        let started = try place.openConversation(in: luned, activeMachine: activeMachine)
        self.conversation = started
        return started
    }

    private func send() {
        guard access.canSend, listener.sending == nil else { return }
        dictation.stop()
        dictation.clearNotice()
        let keyboard = GCKeyboard.coalesced != nil
        let epoch = hostEpoch
        let currentOutbox = outbox
        let going: (String) async throws -> Void = { asked in
            let talk = try conversed().ask(words: asked)
            if !keyboard { typing = false }
            try await talk.arrivedUnlessCancelled()
            guard hostEpoch == epoch else { return }
            turns.append(AskTurn(words: asked))
            listen(to: talk, into: turns.count - 1, epoch: epoch, outbox: currentOutbox)
        }
        listener.sending = Task {
            defer { if hostEpoch == epoch { listener.sending = nil } }
            let outcome = await currentOutbox.send(going)
            guard hostEpoch == epoch else { return }
            if outcome == .cancelled {
                announcements.post(.cancelled, on: surface)
            } else if !Task.isCancelled, keyboard {
                typing = true
            }
        }
    }

    private func retry(_ turn: AskTurn) {
        guard access.canSend, listener.sending == nil, let index = turns.restart(turn)
        else { return }
        dictation.stop()
        dictation.clearNotice()
        if GCKeyboard.coalesced == nil { typing = false }
        let epoch = hostEpoch
        let currentOutbox = outbox
        resending = true
        listener.sending = Task {
            defer {
                if hostEpoch == epoch {
                    resending = false
                    listener.sending = nil
                }
            }
            do {
                let talk =
                    if let marked = turn.tackles {
                        try conversed().tackle(marked: marked)
                    } else {
                        try conversed().ask(words: turn.words)
                    }
                try await talk.arrivedUnlessCancelled()
                guard hostEpoch == epoch else { return }
                listen(to: talk, into: index, epoch: epoch, outbox: currentOutbox)
            } catch {
                if hostEpoch == epoch { turns[index].stopped = .current(error) }
            }
        }
    }

    private func listen(
        to talk: Asking, into index: Int, epoch: UInt64, outbox currentOutbox: Outbox
    ) {
        precondition(asking == nil, "cannot listen to two turns at once")
        dictation.stop()
        assert(!dictation.isActive, "dictation must stop when listening begins")
        asking = talk
        listener.listening = Task {
            do {
                while let step = try await talk.nextUnlessCancelled() {
                    guard hostEpoch == epoch, turns.indices.contains(index) else { break }
                    currentOutbox.movedOn()
                    turns[index].append(step)
                }
            } catch {
                if hostEpoch == epoch { turns[index].stopped = .current(error) }
            }
            if hostEpoch == epoch {
                currentOutbox.movedOn()
                if asking === talk { asking = nil }
                listener.listening = nil
            }
        }
    }
}
