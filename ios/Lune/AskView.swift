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
    var machineSelection: Binding<String?>?
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var turns: [Turn] = []
    @State private var brief: TalkBrief?
    @State private var briefError: String?
    @State private var loadingBrief = false
    @State private var outbox = Outbox()
    @State private var conversation: Conversation?
    @State private var asking: Asking?
    @State private var listener = Listener()
    @FocusState private var typing: Bool

    var body: some View {
        MoonList {
            briefContent
            if showEmptyHint {
                Text(emptyHintText).foregroundStyle(Palette.mute)
            }
            ForEach(turns) { turn in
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
            toolbarContent
        }
        .safeAreaInset(edge: .bottom) {
            VStack(alignment: .leading) {
                OutboxNote(outbox: outbox, enabled: asking == nil, retry: send)
                box
            }
            .padding()
            .background {
                Color.clear
                    .contentShape(Rectangle())
                    .gesture(TapGesture())
                    .accessibilityHidden(true)
            }
            .background(Palette.surface)
        }
        .onDisappear { typing = false }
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
            tackleOpening()
        }
    }

    @ViewBuilder
    private var briefContent: some View {
        if place.isTalk {
            if let text = preparedBrief {
                Section {
                    Text(LocalizedStringKey(text)).textSelection(.enabled)
                } header: {
                    briefHeader
                }
            }
            if isPreparingBrief {
                LabeledProgressView("Preparing brief…")
                    .foregroundStyle(Palette.mute)
            }
            if let error = displayedBriefError {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        ErrorNotice(error)
                        Button("Retry", systemImage: "arrow.clockwise") {
                            Task { await loadBriefUntilReady() }
                        }
                        .disabled(loadingBrief)
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var toolbarContent: some View {
        if let machineSelection, let machines = selectableMachines {
            machinePicker(machines: machines, selection: machineSelection)
        }
        if !place.isTalk || opening != nil {
            Button("Done") { dismiss() }
        }
    }

    private var selectableMachines: [Machine]? {
        guard place.isTalk, opening == nil, let machines = luned.model?.machines, machines.count > 1
        else { return nil }
        return machines
    }

    private var emptyHintText: String {
        place.isTalk
            ? "Talk to lune"
            : (place.cwd.map { "Claude answers in \($0)" } ?? "Claude answers in your home folder")
    }

    private func tackleOpening() {
        guard !place.isTalk, case .tackle(let marked, let asked)? = opening, turns.isEmpty else {
            return
        }
        do {
            let talk = try conversed().tackle(marked: marked)
            listen(to: talk, asked: asked)
        } catch {
            turns.append(Turn(words: asked, failed: reason(error)))
        }
    }

    private var briefHeader: some View {
        AdaptiveRowHeader {
            Text("Brief").textCase(nil).font(.body.bold()).foregroundStyle(.primary)
        } trailing: {
            if let briefedAt = brief?.briefedAt {
                Text(briefedAt, style: .relative)
                    .textCase(nil)
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
                    .monospacedDigit()
            }
        }
    }

    private func machinePicker(machines: [Machine], selection: Binding<String?>) -> some View {
        let active = place.machine ?? machines.first?.name ?? ""
        let picked = Binding(get: { active }, set: { selection.wrappedValue = $0 })
        return Menu {
            Picker("Machine", selection: picked) {
                ForEach(machines, id: \.name) { machine in
                    Text(machine.name).tag(machine.name)
                }
            }
        } label: {
            Label(active, systemImage: "desktopcomputer").labelStyle(.titleAndIcon)
        }
        .accessibilityLabel("Machine")
        .accessibilityValue(Text(verbatim: active))
    }

    private var preparedBrief: String? {
        guard let text = brief?.brief, !text.isEmpty else { return nil }
        return text
    }

    private var isPreparingBrief: Bool {
        brief?.preparing == true
    }

    private var displayedBriefError: String? {
        if let briefError { return briefError }
        guard !isPreparingBrief, let daemonError = brief?.error, !daemonError.isEmpty else {
            return nil
        }
        return daemonError
    }

    private var showEmptyHint: Bool {
        turns.isEmpty
            && (!place.isTalk
                || (preparedBrief == nil && !isPreparingBrief && displayedBriefError == nil))
    }

    private var box: some View {
        HStack(alignment: .bottom) {
            if typing {
                Button {
                    typing = false
                } label: {
                    Label("Hide the keyboard", systemImage: "keyboard.chevron.compact.down")
                        .labelStyle(.iconOnly)
                        .font(.title3)
                        .touchTarget()
                }
            }
            TextField(
                conversation?.resumes() == true ? "Answer" : "Ask", text: $outbox.typed,
                axis: .vertical
            )
            .focused($typing)
            .lineLimit(1...6)
            .textFieldStyle(.roundedBorder)
            .typed(into: outbox)
            SendButton(
                title: "Send", systemImage: "arrow.up.circle.fill", outbox: outbox,
                enabled: asking == nil, touchTarget: true, action: send
            )
            .labelStyle(.iconOnly)
            .font(.title2)
        }
    }

    private var talkPollKey: String {
        guard place.isTalk else { return "" }
        let host = place.machine ?? luned.hosts.first ?? ""
        let reached = luned.model?.machines.first { $0.name == host }?.reached.isReached == true
        return "\(host)-\(scenePhase == .active)-\(reached)"
    }

    private func loadBrief() async {
        loadingBrief = true
        defer { loadingBrief = false }
        do {
            let loaded = try await luned.talkBrief(on: place.machine)
            if loaded.brief != nil || brief == nil {
                brief = loaded
            } else {
                brief = TalkBrief(
                    session: loaded.session ?? brief?.session,
                    briefedAt: loaded.briefedAt ?? brief?.briefedAt,
                    brief: brief?.brief,
                    preparing: loaded.preparing,
                    error: loaded.error
                )
            }
            briefError = nil
        } catch {
            if !Task.isCancelled {
                briefError = reason(error)
            }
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
                try luned.talk(on: place.machine)
            case .folder(let cwd):
                try luned.converse(on: place.machine, in: cwd)
            }
        self.conversation = started
        return started
    }

    private func send() {
        guard asking == nil else { return }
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
                    outbox.movedOn()
                    turns[index].steps.append(step)
                }
            } catch {
                turns[index].failed = reason(error)
            }
            outbox.movedOn()
            precondition(asking === talk)
            asking = nil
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
