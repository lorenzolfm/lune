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

    var failure: String? {
        if case .failed(_, let message, _) = self { message } else { nil }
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

struct TalkHostMenu: View {
    let machines: [Machine]
    let current: String
    let select: (String) -> Void

    init(machines: [Machine], current: String, select: @escaping (String) -> Void) {
        precondition(machines.count > 1, "talk host menu requires multiple machines")
        precondition(
            machines.contains { $0.name == current },
            "current machine must be among available machines")
        self.machines = machines
        self.current = current
        self.select = select
    }

    private var currentMachine: Machine? {
        machines.first { $0.name == current }
    }

    var body: some View {
        let reached = currentMachine?.reached
        let hostColor = reached?.hostLabelColor(online: Palette.text) ?? Palette.text
        Menu {
            MachineReachabilityPicker(
                machines: machines,
                selection: Binding(
                    get: { current },
                    set: { select($0) }
                )
            )
        } label: {
            HStack(spacing: 4) {
                if let reached, !reached.isReached {
                    Image(systemName: reached.toolbarIndicatorSymbol)
                        .font(.caption2)
                        .foregroundStyle(reached.toolbarIndicatorColor)
                        .accessibilityHidden(true)
                }
                Text(current)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .foregroundStyle(hostColor)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2)
                    .accessibilityHidden(true)
            }
            .font(.subheadline.weight(.medium))
            .touchTarget()
        }
        .accessibilityLabel("Machine")
        .accessibilityValue(
            Text(
                verbatim: MachineReachability.selectorAccessibilityValue(
                    host: current,
                    reached: reached
                )
            )
        )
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
            DictationStatus(dictation: dictation)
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
                DictationButton(
                    dictation: dictation, outbox: outbox, enabled: enabled, start: toggleDictation)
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
            .controlBorder(cornerRadius: 26, selected: typing.wrappedValue)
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
}
