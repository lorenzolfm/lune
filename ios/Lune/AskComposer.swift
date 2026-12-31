import Foundation
import LunePhone
import SwiftUI

nonisolated final class AskListener {
    var listening: Task<Void, Never>?
    var sending: Task<Void, Never>?

    func cancelAll() {
        listening?.cancel()
        listening = nil
        sending?.cancel()
        sending = nil
    }

    deinit {
        cancelAll()
    }
}

enum TalkPollKey: Equatable {
    case inactive
    case active(machine: String, epoch: UInt64, retryCount: UInt64)

    static func resolve(
        isTalk: Bool,
        sceneActive: Bool,
        reach: MachineReach?,
        epoch: UInt64,
        retryCount: UInt64
    ) -> TalkPollKey {
        guard isTalk, sceneActive, let reach, reach.isReached else { return .inactive }
        return .active(machine: reach.name, epoch: epoch, retryCount: retryCount)
    }
}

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

    var emptyHint: String {
        switch target {
        case .talk: "Talk to lune"
        case .folder(let path): "Claude answers in \(path)"
        }
    }

    func openConversation(in luned: Luned, activeMachine: String?) throws -> Conversation {
        switch target {
        case .talk: try luned.talk(on: activeMachine)
        case .folder(let cwd): try luned.converse(on: machine, in: cwd)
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
    case loading(existing: LoadedBrief?, request: BriefRequest, machine: String)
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

    var disconnected: BriefStatus {
        loaded.map(BriefStatus.ready) ?? .empty
    }

    static func initial(for key: TalkPollKey) -> BriefStatus {
        switch key {
        case .inactive:
            .empty
        case .active(let machine, _, _):
            BriefStatus.empty.startingFetch(for: machine)
        }
    }

    func startingFetch(for machine: String) -> BriefStatus {
        precondition(!machine.isEmpty, "brief machine must not be empty")
        switch self {
        case .empty:
            return .loading(existing: nil, request: .fetch, machine: machine)
        case .loading(_, _, let current) where current != machine:
            return .loading(existing: nil, request: .fetch, machine: machine)
        case .loading, .preparing, .ready, .failed:
            return self
        }
    }

    func startingPoll(for machine: String) -> (status: BriefStatus, request: BriefRequest) {
        precondition(!machine.isEmpty, "brief machine must not be empty")
        if case .loading(let existing, .retryFailed, let current) = self, current == machine {
            return (.preparing(existing: existing), .retryFailed)
        }
        return (startingFetch(for: machine), .fetch)
    }

    func retrying(for machine: String) -> BriefStatus? {
        precondition(!machine.isEmpty, "brief machine must not be empty")
        guard case .failed(let existing, _, let retry) = self else { return nil }
        return .loading(existing: existing, request: retry, machine: machine)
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
    let machines: [MachineReach]
    let current: MachineReach
    let select: (String) -> Void

    init(machines: [MachineReach], current: String, select: @escaping (String) -> Void) {
        precondition(machines.count > 1, "talk host menu requires multiple machines")
        guard let found = machines.first(where: { $0.name == current }) else {
            preconditionFailure("current machine must be among available machines")
        }
        self.machines = machines
        self.current = found
        self.select = select
    }

    var body: some View {
        let away = current.away?.status
        Menu {
            MachineReachabilityPicker(
                machines: machines,
                selection: Binding(
                    get: { current.name },
                    set: { select($0) }
                )
            )
        } label: {
            HStack(spacing: 4) {
                if let away {
                    AwayIndicatorIcon(status: away)
                }
                Text(current.name)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .foregroundStyle(away?.indicatorColor ?? Palette.text)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2)
                    .accessibilityHidden(true)
            }
            .font(.subheadline.weight(.medium))
            .touchTarget()
        }
        .accessibilityLabel("Machine")
        .accessibilityValue(
            MachineReachability.selectorAccessibilityValue(
                host: current.name,
                away: away
            )
        )
    }
}

enum ComposerAccess: Equatable {
    case locked
    case draftOnly
    case queueOnly
    case full

    init(busy: Bool, reach: MachineReach?, allowsQueue: Bool = false) {
        if busy {
            if allowsQueue {
                self = reach?.isReached == true ? .queueOnly : .draftOnly
            } else {
                self = .locked
            }
        } else if let reach, reach.isReached {
            self = .full
        } else {
            self = .draftOnly
        }
    }

    var canSend: Bool { self == .full }
    var canQueue: Bool { self == .queueOnly }
    var canSubmit: Bool { canSend || canQueue }
    var canDictate: Bool { self != .locked }
}

struct AskComposer: View {
    static let promptGround: TextFieldPromptGround = .lifted

    @Bindable var outbox: Outbox
    let dictation: VoiceDictation
    let prompt: String
    let access: ComposerAccess
    let typing: FocusState<Bool>.Binding
    let send: () -> Void
    let toggleDictation: () -> Void
    var stop: (() -> Void)?
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            OutboxNote(outbox: outbox, enabled: access.canSubmit, retry: send)
            DictationStatus(dictation: dictation)
            composerContainer
                .padding(.horizontal, 5)
                .padding(.vertical, 4)
                .background(
                    Self.promptGround.backgroundColor, in: RoundedRectangle(cornerRadius: 26)
                )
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

    @ViewBuilder
    private var composerContainer: some View {
        if dynamicTypeSize.isAccessibilitySize {
            VStack(alignment: .leading, spacing: 4) {
                composerField
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                HStack(spacing: 8) {
                    if typing.wrappedValue {
                        hideKeyboardButton
                    }
                    Spacer(minLength: 0)
                    dictationButton
                    primaryActionButton
                }
            }
        } else {
            HStack(alignment: .bottom, spacing: 8) {
                if typing.wrappedValue {
                    hideKeyboardButton
                }
                composerField
                    .padding(.leading, 12)
                    .padding(.vertical, 10)
                dictationButton
                primaryActionButton
            }
        }
    }

    private var composerField: some View {
        TextField(
            prompt, text: $outbox.typed,
            prompt: TextFieldPrompt.styled(verbatim: prompt, on: Self.promptGround),
            axis: .vertical
        )
        .focused(typing)
        .lineLimit(1...6)
        .textFieldStyle(.plain)
        .foregroundStyle(Palette.textOnLifted)
        .typed(into: outbox)
    }

    private var hideKeyboardButton: some View {
        Button {
            typing.wrappedValue = false
        } label: {
            Label("Hide the keyboard", systemImage: "keyboard.chevron.compact.down")
                .labelStyle(.iconOnly)
                .font(.title3)
                .touchTarget()
        }
    }

    private var dictationButton: some View {
        DictationButton(
            dictation: dictation, outbox: outbox, enabled: access.canDictate, start: toggleDictation
        )
    }

    @ViewBuilder
    private var primaryActionButton: some View {
        if let stop {
            if access.canQueue {
                HStack(spacing: 4) {
                    stopButton(stop)
                    SendButton(
                        title: "Queue", systemImage: "arrow.up.circle.fill", outbox: outbox,
                        enabled: true, touchTarget: true, action: send
                    )
                    .labelStyle(.iconOnly)
                    .font(.title)
                }
            } else {
                stopButton(stop)
            }
        } else {
            SendButton(
                title: "Send", systemImage: "arrow.up.circle.fill", outbox: outbox,
                enabled: access.canSend, touchTarget: true, action: send
            )
            .labelStyle(.iconOnly)
            .font(.title)
        }
    }

    private func stopButton(_ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label("Stop", systemImage: "stop.circle.fill")
                .labelStyle(.iconOnly)
                .font(.title)
                .foregroundStyle(Palette.red)
                .touchTarget()
        }
    }
}
