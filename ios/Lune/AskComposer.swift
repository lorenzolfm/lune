import Foundation
import LunePhone
import SwiftUI
import UIKit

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
                ErrorNotice(message, retry: retry)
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
    @Environment(\.openURL) private var openURL
    @Bindable var outbox: Outbox
    let dictation: VoiceDictation
    let prompt: String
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
            if dictation.state != .idle {
                DictationStatusStrip(state: dictation.state)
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
                dictationButton
                SendButton(
                    title: "Send", systemImage: "arrow.up.circle.fill", outbox: outbox,
                    enabled: enabled, touchTarget: true, action: send
                )
                .labelStyle(.iconOnly)
                .font(.title)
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

    private var dictationButton: some View {
        Button(action: handleDictationTap) {
            Label(dictationButtonLabel, systemImage: dictationButtonIcon)
                .labelStyle(.iconOnly)
                .font(.title3)
                .foregroundStyle(dictationButtonColor)
                .touchTarget()
        }
        .accessibilityHint(dictationButtonHint)
        .disabled(!dictation.isActive && (outbox.locked || !enabled))
        .sensoryFeedback(.impact(weight: .light), trigger: dictation.isActive)
    }

    private var dictationButtonLabel: String {
        switch dictation.state {
        case .idle: "Dictate"
        case .starting: "Cancel starting dictation"
        case .listening: "Stop dictation"
        case .finishing: "Finishing dictation"
        }
    }

    private var dictationButtonIcon: String {
        dictation.isActive ? "stop.circle.fill" : "mic.fill"
    }

    private var dictationButtonColor: Color {
        switch dictation.state {
        case .idle: Palette.accent
        case .starting, .finishing: Palette.mute
        case .listening: Palette.red
        }
    }

    private var dictationButtonHint: String {
        switch dictation.state {
        case .idle: "Starts voice dictation"
        case .starting: "Cancels starting dictation"
        case .listening: "Stops dictation and finishes transcribing"
        case .finishing: "Stops dictation immediately"
        }
    }

    private func handleDictationTap() {
        switch dictation.state {
        case .idle:
            toggleDictation()
        case .starting, .listening, .finishing:
            dictation.toggle(into: outbox)
        }
    }

    private func dictationNotice(_ notice: DictationNotice) -> some View {
        HStack(alignment: .center, spacing: 8) {
            Label(notice.message, systemImage: "mic.slash")
                .font(.caption)
                .foregroundStyle(Palette.mute)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 4)
            if notice.opensSettings,
                let settingsURL = URL(string: UIApplication.openSettingsURLString)
            {
                Button("Open Settings") {
                    openURL(settingsURL)
                }
                .font(.caption.weight(.semibold))
                .foregroundStyle(Palette.accent)
                .touchTarget()
            }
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

private struct DictationStatusStrip: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let state: DictationState

    var body: some View {
        HStack(spacing: 6) {
            switch state {
            case .idle:
                EmptyView()
            case .starting:
                ProgressView()
                    .controlSize(.mini)
                    .tint(Palette.mute)
                Text("Starting dictation…")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
            case .listening:
                Image(systemName: "circle.fill")
                    .font(.system(size: 8))
                    .foregroundStyle(Palette.red)
                    .symbolEffect(.pulse, isActive: !reduceMotion)
                    .accessibilityHidden(true)
                Text("Listening…")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Palette.red)
            case .finishing:
                ProgressView()
                    .controlSize(.mini)
                    .tint(Palette.mute)
                Text("Finishing dictation…")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
            }
        }
        .accessibilityElement(children: .combine)
    }
}
