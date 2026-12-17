import GameController
import LunePhone
import SwiftUI

enum AskTarget: Hashable {
    case talk
    case folder(String)
}

struct AskPlace: Identifiable, Hashable {
    let machine: String?
    let target: AskTarget
    let title: String

    var id: Self { self }

    var isTalk: Bool { target == .talk }

    var cwd: String? {
        switch target {
        case .talk: nil
        case .folder(let path): path
        }
    }
}

enum Opening {
    case tackle(marked: Marked, asked: String)
}

nonisolated private final class Listener {
    var listening: Task<Void, Never>?

    deinit {
        listening?.cancel()
    }
}

private struct Turn: Identifiable {
    let id = UUID()
    let words: String
    var steps: [Step] = []
    var failed: String?
}

struct AskView: View {
    let place: AskPlace
    let opening: Opening?
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var turns: [Turn] = []
    @State private var brief: TalkBrief?
    @State private var briefError: String?
    @State private var selectedHost: String?
    @State private var outbox = Outbox()
    @State private var dictation = VoiceDictation()
    @State private var conversation: Conversation?
    @State private var asking: Asking?
    @State private var listener = Listener()
    @FocusState private var typing: Bool

    var body: some View {
        MoonList {
            if place.isTalk {
                TalkBriefContent(
                    preparedBrief: preparedBrief,
                    briefError: briefError,
                    isPreparingBrief: isPreparingBrief,
                    retry: { Task { await loadBriefUntilReady() } }
                )
            }
            if showEmptyHint {
                Text(
                    place.isTalk
                        ? "Talk to lune"
                        : (place.cwd.map { "Claude answers in \($0)" }
                            ?? "Claude answers in your home folder")
                )
                .foregroundStyle(Palette.mute)
            }
            ForEach(turns) { turn in
                TurnSection(turn: turn)
            }
            if asking != nil {
                LabeledProgressView("Waiting for Claude")
            }
        }
        .defaultScrollAnchor(.bottom)
        .scrollDismissesKeyboard(.immediately)
        .simultaneousGesture(
            TapGesture().onEnded { _ in typing = false },
            including: typing ? .all : .subviews
        )
        .navigationTitle(place.title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if place.isTalk, luned.hosts.count > 1 {
                ToolbarItem(placement: .topBarTrailing) {
                    TalkHostMenu(
                        hosts: luned.hosts,
                        current: activeMachine,
                        select: { selectedHost = $0 }
                    )
                }
            }
            if !place.isTalk || opening != nil {
                Button("Done") { dismiss() }
            }
        }
        .safeAreaInset(edge: .bottom) {
            AskComposer(
                outbox: outbox,
                dictation: dictation,
                resumes: conversation?.resumes() == true,
                enabled: asking == nil,
                typing: $typing,
                send: send,
                toggleDictation: toggleDictation
            )
        }
        .onDisappear {
            typing = false
            dictation.stop()
        }
        .onChange(of: typing) { _, focused in
            if focused {
                dictation.stop()
            }
        }
        .onChange(of: scenePhase) { _, now in
            if now == .inactive ? dictation.isListening : now != .active {
                dictation.stop()
            }
        }
        .onChange(of: outbox.locked) { _, locked in
            if locked {
                dictation.stop()
            }
        }
        .onChange(of: activeMachine) { _, _ in
            resetForHostChange()
        }
        .refreshable {
            if place.isTalk {
                await loadBrief()
            }
        }
        .task(id: talkPollKey) {
            guard place.isTalk, scenePhase == .active else {
                return
            }
            await loadBriefUntilReady()
        }
        .task {
            guard !place.isTalk, case .tackle(let marked, let asked)? = opening, turns.isEmpty
            else {
                return
            }
            do {
                let talk = try conversed().tackle(marked: marked)
                listen(to: talk, asked: asked)
            } catch {
                turns.append(Turn(words: asked, failed: reason(error)))
            }
        }
    }

    private var activeMachine: String? {
        guard place.isTalk else { return place.machine }
        if let selectedHost, luned.hosts.contains(selectedHost) {
            return selectedHost
        }
        return place.machine ?? luned.hosts.first
    }

    private var preparedBrief: String? {
        guard let text = brief?.brief, !text.isEmpty else { return nil }
        return text
    }

    private var isPreparingBrief: Bool {
        brief?.preparing == true
    }

    private var showEmptyHint: Bool {
        turns.isEmpty
            && (!place.isTalk || (preparedBrief == nil && !isPreparingBrief && briefError == nil))
    }

    private var talkPollKey: String {
        guard place.isTalk else { return "" }
        let host = activeMachine ?? ""
        let reached = luned.model?.machines.first { $0.name == host }?.reached.isReached == true
        return "\(host)-\(scenePhase == .active)-\(reached)"
    }

    private func resetForHostChange() {
        guard place.isTalk else { return }
        dictation.stop()
        listener.listening?.cancel()
        listener.listening = nil
        asking = nil
        outbox.movedOn()
        brief = nil
        briefError = nil
        conversation = nil
        turns = []
    }

    private func toggleDictation() {
        guard !outbox.locked, asking == nil else { return }
        if !dictation.isActive {
            typing = false
        }
        dictation.toggle(into: outbox)
    }

    private func loadBrief() async {
        let target = activeMachine
        do {
            let loaded = try await luned.talkBrief(on: target)
            guard !Task.isCancelled, activeMachine == target else { return }
            brief = loaded
            briefError = nil
        } catch {
            guard !Task.isCancelled, !(error is CancellationError), activeMachine == target else {
                return
            }
            briefError = reason(error)
        }
    }

    private func loadBriefUntilReady() async {
        let briefPollInterval = Duration.seconds(2)
        let briefPollAttemptsMax = 180
        await loadBrief()
        for _ in 0..<briefPollAttemptsMax {
            guard !Task.isCancelled, isPreparingBrief else { return }
            do {
                try await Task.sleep(for: briefPollInterval)
            } catch {
                return
            }
            await loadBrief()
        }
    }

    private func conversed() throws -> Conversation {
        if let conversation {
            return conversation
        }
        let started: Conversation =
            switch place.target {
            case .talk:
                try luned.talk(on: activeMachine)
            case .folder(let cwd):
                try luned.converse(on: place.machine, in: cwd)
            }
        self.conversation = started
        return started
    }

    private func send() {
        guard asking == nil else { return }
        dictation.stop()
        dictation.clearNotice()
        let keyboard = GCKeyboard.coalesced != nil
        let going: (String) async throws -> Void = { asked in
            let talk = try conversed().ask(words: asked)
            if !keyboard {
                typing = false
            }
            try await talk.arrived()
            listen(to: talk, asked: asked)
        }
        Task {
            await outbox.send(going)
            if keyboard {
                typing = true
            }
        }
    }

    private func listen(to talk: Asking, asked: String) {
        precondition(asking == nil)
        turns.append(Turn(words: asked))
        let index = turns.count - 1
        asking = talk
        listener.listening = Task {
            do {
                while !Task.isCancelled, let step = try await talk.next() {
                    guard turns.indices.contains(index) else { break }
                    outbox.movedOn()
                    turns[index].steps.append(step)
                }
            } catch {
                if !Task.isCancelled, turns.indices.contains(index) {
                    turns[index].failed = reason(error)
                }
            }
            outbox.movedOn()
            if asking === talk {
                asking = nil
            }
        }
    }
}

private struct TalkBriefContent: View {
    let preparedBrief: String?
    let briefError: String?
    let isPreparingBrief: Bool
    let retry: () -> Void

    var body: some View {
        if let text = preparedBrief {
            Section {
                Text(LocalizedStringKey(text)).textSelection(.enabled)
            } header: {
                Text("Brief").textCase(nil).font(.body.bold()).foregroundStyle(.primary)
            }
        }
        if let briefError {
            Section {
                VStack(alignment: .leading, spacing: 8) {
                    ErrorNotice(briefError)
                    Button("Retry", systemImage: "arrow.clockwise", action: retry)
                        .touchTarget()
                }
            }
        }
        if isPreparingBrief {
            LabeledProgressView("Preparing brief…")
                .foregroundStyle(Palette.mute)
        }
    }
}

private struct TurnSection: View {
    let turn: Turn

    var body: some View {
        Section {
            ForEach(Array(turn.steps.enumerated()), id: \.offset) { _, step in
                StepRow(step: step)
            }
            if let failed = turn.failed {
                ErrorNotice(failed)
            }
        } header: {
            Text(turn.words).textCase(nil).font(.body.bold()).foregroundStyle(.primary)
        }
    }
}

private struct StepRow: View {
    let step: Step

    var body: some View {
        switch step {
        case .said(let text):
            Text(LocalizedStringKey(text)).textSelection(.enabled)
        case .ran(_, let command):
            Text("$ \(command)")
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(Palette.mute)
        case .denied:
            ErrorNotice("A command was denied").font(.caption)
        }
    }
}
