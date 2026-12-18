import Foundation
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

struct LoadedBrief: Equatable {
    let session: String?
    let text: String
    let briefedAt: Date?

    init?(_ brief: TalkBrief) {
        guard let text = brief.brief, !text.isEmpty else { return nil }
        session = brief.session
        self.text = text
        briefedAt = brief.briefedAt
    }
}

enum BriefRequest: Equatable {
    case fetch
    case retryFailed
}

enum BriefStatus: Equatable {
    case empty
    case loading(existing: LoadedBrief?, request: BriefRequest, machine: String?)
    case preparing(existing: LoadedBrief?)
    case ready(LoadedBrief)
    case failed(existing: LoadedBrief?, message: String, retry: BriefRequest = .fetch)

    var loaded: LoadedBrief? {
        switch self {
        case .empty: nil
        case .loading(let existing, _, _), .preparing(let existing), .failed(let existing, _, _):
            existing
        case .ready(let loaded): loaded
        }
    }

    var isPreparing: Bool {
        if case .preparing = self { return true }
        return false
    }

    var isEmpty: Bool {
        self == .empty
    }

    static func loaded(from brief: TalkBrief, existing: LoadedBrief?) -> BriefStatus {
        let fresh = LoadedBrief(brief)
        let retained = fresh ?? (existing?.session == brief.session ? existing : nil)
        if brief.preparing {
            return .preparing(existing: retained)
        }
        if let error = brief.error {
            return .failed(existing: retained, message: error, retry: .retryFailed)
        }
        return fresh.map(BriefStatus.ready) ?? .empty
    }
}

struct TalkBriefContent: View {
    let status: BriefStatus
    let retry: () -> Void

    var body: some View {
        if let loaded = status.loaded {
            Section {
                Text(LocalizedStringKey(loaded.text)).textSelection(.enabled)
            } header: {
                AdaptiveRowHeader {
                    Text("Brief").textCase(nil).font(.body.bold()).foregroundStyle(.primary)
                } trailing: {
                    if let briefedAt = loaded.briefedAt {
                        Text(briefedAt, style: .relative)
                            .textCase(nil)
                            .font(.caption)
                            .foregroundStyle(Palette.mute)
                            .monospacedDigit()
                    }
                }
            }
        }
        switch status {
        case .empty:
            EmptyView()
        case .loading:
            LabeledProgressView("Loading brief…")
                .foregroundStyle(Palette.mute)
        case .preparing:
            LabeledProgressView("Preparing brief…")
                .foregroundStyle(Palette.mute)
        case .ready:
            EmptyView()
        case .failed(_, let message, _):
            Section {
                VStack(alignment: .leading, spacing: 8) {
                    ErrorNotice(message)
                    Button("Retry", systemImage: "arrow.clockwise", action: retry)
                        .touchTarget()
                }
            }
        }
    }
}

struct AskTurn: Identifiable {
    let id = UUID()
    let words: String
    var steps: [Step] = []
    var failed: String?
    var cancelled = false
}

extension Array where Element == AskTurn {
    mutating func prepareRetry(of turn: AskTurn) -> Int? {
        guard let existing = firstIndex(where: { $0.id == turn.id }) else { return nil }
        if existing == count - 1 {
            self[existing].steps = []
            self[existing].failed = nil
            self[existing].cancelled = false
            return existing
        }
        self[existing].failed = nil
        append(AskTurn(words: turn.words))
        return count - 1
    }

    mutating func recordStop(at index: Int, error: Error? = nil) {
        guard indices.contains(index) else { return }
        if let error, !Task.isCancelled, !(error is CancellationError) {
            self[index].failed = reason(error)
        } else {
            self[index].cancelled = true
        }
    }
}

struct TurnFailureNotice: View {
    let message: String
    let retry: (() -> Void)?
    let edit: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ErrorNotice(message)
            if retry != nil || edit != nil {
                HStack(spacing: 12) {
                    if let retry {
                        Button(action: retry) {
                            Label("Retry", systemImage: "arrow.clockwise")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(Palette.accent)
                                .touchTarget()
                        }
                        .buttonStyle(.borderless)
                    }
                    if let edit {
                        Button(action: edit) {
                            Label("Edit", systemImage: "pencil")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(Palette.text)
                                .touchTarget()
                        }
                        .buttonStyle(.borderless)
                    }
                }
            }
        }
    }
}

struct TurnSection: View {
    let turn: AskTurn
    var retry: (() -> Void)?
    var edit: (() -> Void)?

    var body: some View {
        Section {
            ForEach(Array(turn.steps.enumerated()), id: \.offset) { _, step in
                StepRow(step: step)
            }
            if let failed = turn.failed {
                TurnFailureNotice(message: failed, retry: retry, edit: edit)
            } else if turn.cancelled {
                Label("Cancelled", systemImage: "stop.circle")
                    .font(.footnote)
                    .foregroundStyle(Palette.mute)
            }
        } header: {
            Text(turn.words).textCase(nil).font(.body.bold()).foregroundStyle(.primary)
        }
    }
}

struct StepRow: View {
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

struct TalkHostMenu: View {
    let machines: [String]
    let current: String
    let select: (String) -> Void

    init(machines: [String], current: String, select: @escaping (String) -> Void) {
        precondition(machines.count > 1, "talk host menu requires multiple machines")
        precondition(
            machines.contains(current), "current machine must be among available machines")
        self.machines = machines
        self.current = current
        self.select = select
    }

    var body: some View {
        Menu {
            Picker(
                "Machine",
                selection: Binding(
                    get: { current },
                    set: { select($0) }
                )
            ) {
                ForEach(machines, id: \.self) { machine in
                    Text(machine).tag(machine)
                }
            }
        } label: {
            HStack(spacing: 4) {
                Text(current)
                    .lineLimit(1)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2)
                    .accessibilityHidden(true)
            }
            .font(.subheadline.weight(.medium))
            .touchTarget()
        }
        .accessibilityLabel("Machine")
        .accessibilityValue(Text(verbatim: current))
    }
}

struct AskComposer: View {
    @Bindable var outbox: Outbox
    let dictation: VoiceDictation
    let prompt: String
    let enabled: Bool
    let typing: FocusState<Bool>.Binding
    let send: () -> Void
    let toggleDictation: () -> Void
    var stop: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            OutboxNote(outbox: outbox, enabled: enabled, retry: send)
            if let notice = dictation.notice {
                dictationNotice(notice)
            }
            HStack(alignment: .bottom, spacing: 8) {
                if typing.wrappedValue {
                    Button {
                        typing.wrappedValue = false
                    } label: {
                        Label("Hide the keyboard", systemImage: "keyboard.chevron.compact.down")
                            .labelStyle(.iconOnly)
                            .font(.title3)
                            .touchTarget()
                    }
                }
                TextField(
                    prompt,
                    text: $outbox.typed,
                    axis: .vertical
                )
                .focused(typing)
                .lineLimit(1...6)
                .textFieldStyle(.plain)
                .foregroundStyle(Palette.textOnLifted)
                .padding(.leading, 12)
                .padding(.vertical, 10)
                .typed(into: outbox)
                Button(action: toggleDictation) {
                    Label(
                        dictation.isActive ? "Stop dictation" : "Dictate",
                        systemImage: dictation.isActive ? "stop.circle.fill" : "mic.fill"
                    )
                    .labelStyle(.iconOnly)
                    .font(.title3)
                    .foregroundStyle(dictation.isActive ? Palette.red : Palette.accent)
                    .touchTarget()
                }
                .disabled(!dictation.isActive && (outbox.locked || !enabled))
                .sensoryFeedback(.impact(weight: .light), trigger: dictation.isActive)
                if let stop {
                    Button(action: stop) {
                        Label("Stop", systemImage: "stop.circle.fill")
                            .labelStyle(.iconOnly)
                            .font(.title)
                            .foregroundStyle(Palette.red)
                            .touchTarget()
                    }
                } else {
                    SendButton(
                        title: "Send", systemImage: "arrow.up.circle.fill", outbox: outbox,
                        enabled: enabled, touchTarget: true, action: send
                    )
                    .labelStyle(.iconOnly)
                    .font(.title)
                }
            }
            .padding(.horizontal, 5)
            .padding(.vertical, 4)
            .background(Palette.lifted, in: RoundedRectangle(cornerRadius: 26))
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background {
            Color.clear
                .contentShape(Rectangle())
                .gesture(TapGesture())
                .accessibilityHidden(true)
        }
        .background(Palette.ink)
    }

    private func dictationNotice(_ notice: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Label(notice, systemImage: "mic.slash")
                .font(.caption)
                .foregroundStyle(Palette.mute)
            Spacer()
            Button {
                dictation.clearNotice()
            } label: {
                Label("Dismiss notice", systemImage: "xmark")
                    .labelStyle(.iconOnly)
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
                    .touchTarget()
            }
        }
    }
}
