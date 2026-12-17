import Foundation
import LunePhone
import SwiftUI

struct LoadedBrief: Equatable {
    let text: String
    let briefedAt: Date?
}

enum BriefStatus: Equatable {
    case empty
    case loading(existing: LoadedBrief?)
    case preparing
    case ready(LoadedBrief, preparing: Bool)
    case failed(existing: LoadedBrief?, message: String)

    var loaded: LoadedBrief? {
        switch self {
        case .empty, .preparing: nil
        case .loading(let existing), .failed(let existing, _): existing
        case .ready(let loaded, _): loaded
        }
    }

    var isPreparing: Bool {
        switch self {
        case .preparing: true
        case .ready(_, let preparing): preparing
        case .empty, .loading, .failed: false
        }
    }

    var isEmpty: Bool {
        self == .empty
    }

    static func loaded(from brief: TalkBrief, existing: LoadedBrief?) -> BriefStatus {
        let fresh: LoadedBrief? =
            if let text = brief.brief, !text.isEmpty {
                LoadedBrief(text: text, briefedAt: brief.briefedAt)
            } else {
                nil
            }
        if !brief.preparing, let error = brief.error, !error.isEmpty {
            return .failed(existing: fresh ?? existing, message: error)
        }
        if let fresh {
            return .ready(fresh, preparing: brief.preparing)
        }
        return brief.preparing ? .preparing : .empty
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
        case .preparing, .ready(_, preparing: true):
            LabeledProgressView("Preparing brief…")
                .foregroundStyle(Palette.mute)
        case .ready(_, preparing: false):
            EmptyView()
        case .failed(_, let message):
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
}

struct TurnSection: View {
    let turn: AskTurn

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
    let resumes: Bool
    let enabled: Bool
    let typing: FocusState<Bool>.Binding
    let send: () -> Void
    let toggleDictation: () -> Void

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
                    resumes ? "Answer" : "Ask",
                    text: $outbox.typed,
                    axis: .vertical
                )
                .focused(typing)
                .lineLimit(1...6)
                .textFieldStyle(.plain)
                .foregroundStyle(Palette.textOnLifted)
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .background(
                    Palette.lifted,
                    in: RoundedRectangle(cornerRadius: 14, style: .continuous)
                )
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
                SendButton(
                    title: "Send", systemImage: "arrow.up.circle.fill", outbox: outbox,
                    enabled: enabled, touchTarget: true, action: send
                )
                .labelStyle(.iconOnly)
                .font(.title2)
            }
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
