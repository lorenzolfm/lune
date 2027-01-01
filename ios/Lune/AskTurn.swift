import Foundation
import LunePhone
import SwiftUI

enum TurnStop: Equatable {
    case failed(String)
    case cancelled

    static func current(_ error: Error) -> TurnStop {
        Task.isCancelled ? .cancelled : .failed(reason(error))
    }
}

nonisolated enum StepMarkdown {
    static func parse(_ text: String) -> AttributedString {
        parse(text) { markdown, options in
            try AttributedString(markdown: markdown, options: options)
        }
    }

    static func parse(
        _ text: String,
        using parser: (String, AttributedString.MarkdownParsingOptions) throws -> AttributedString
    ) -> AttributedString {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        return (try? parser(text, options)) ?? AttributedString(text)
    }
}

struct TurnStep: Identifiable, Equatable {
    enum Content: Equatable {
        case said(text: String, rendered: AttributedString)
        case ran(id: String, command: String)
        case denied(id: String)
    }

    let id: Int
    let content: Content

    init(
        id: Int,
        step: Step,
        parseMarkdown: (String) -> AttributedString = StepMarkdown.parse
    ) {
        self.id = id
        switch step {
        case .said(let text):
            self.content = .said(text: text, rendered: parseMarkdown(text))
        case .ran(let stepID, let command):
            self.content = .ran(id: stepID, command: command)
        case .denied(let stepID):
            self.content = .denied(id: stepID)
        }
    }
}

struct AskTurn: Identifiable, Equatable {
    let id = UUID()
    let words: String
    let tackles: Marked?
    private(set) var steps: [TurnStep]
    var stopped: TurnStop?

    init(
        words: String,
        tackles: Marked? = nil,
        steps: [Step] = [],
        stopped: TurnStop? = nil
    ) {
        self.words = words
        self.tackles = tackles
        self.steps = steps.enumerated().map { TurnStep(id: $0.offset, step: $0.element) }
        self.stopped = stopped
    }

    var failed: String? {
        guard case .failed(let why)? = stopped else { return nil }
        return why
    }

    mutating func append(
        _ step: Step,
        parseMarkdown: (String) -> AttributedString = StepMarkdown.parse
    ) {
        precondition(stopped == nil, "a stopped turn must be restarted before it receives steps")
        let index = steps.count
        steps.append(TurnStep(id: index, step: step, parseMarkdown: parseMarkdown))
        assert(steps[index].id == index)
    }
}

nonisolated struct TurnActions: Sendable {
    let retry: (@MainActor (AskTurn) -> Void)?
    let edit: (@MainActor (String) -> Void)?
}

nonisolated private struct TurnActionsKey: EnvironmentKey {
    static let defaultValue = TurnActions(retry: nil, edit: nil)
}

extension EnvironmentValues {
    nonisolated var turnActions: TurnActions {
        get { self[TurnActionsKey.self] }
        set { self[TurnActionsKey.self] = newValue }
    }
}

extension [AskTurn] {
    mutating func restart(_ turn: AskTurn) -> Int? {
        guard let stale = firstIndex(where: { $0.id == turn.id }), self[stale].stopped != nil
        else { return nil }
        remove(at: stale)
        append(AskTurn(words: turn.words, tackles: turn.tackles))
        return count - 1
    }
}

extension Asking {
    func arrivedUnlessCancelled() async throws {
        try await withTaskCancellationHandler {
            try await arrived()
        } onCancel: {
            stop()
        }
        try Task.checkCancellation()
    }

    func nextUnlessCancelled() async throws -> Step? {
        try await withTaskCancellationHandler {
            try await next()
        } onCancel: {
            stop()
        }
    }
}

struct TurnStopNotice: View {
    let stopped: TurnStop
    let retry: (() -> Void)?
    let edit: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            switch stopped {
            case .failed(let why):
                ErrorNotice(why)
            case .cancelled:
                Label("Cancelled", systemImage: "stop.circle")
                    .font(.footnote)
                    .foregroundStyle(Palette.mute)
            }
            if retry != nil || edit != nil {
                AdaptiveStack(spacing: 12) {
                    if let retry {
                        button("Retry", "arrow.clockwise", Palette.accent, retry)
                    }
                    if let edit {
                        button("Edit", "pencil", Palette.text, edit)
                    }
                }
            }
        }
    }

    private func button(
        _ title: String, _ systemImage: String, _ color: Color, _ action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Label(title, systemImage: systemImage)
                .font(.subheadline.weight(.medium))
                .foregroundStyle(color)
                .touchTarget()
        }
        .buttonStyle(.borderless)
    }
}

struct TurnStopActionsNotice: View {
    private let stopped: TurnStop
    private let turn: AskTurn
    @Environment(\.turnActions) private var turnActions

    init?(turn: AskTurn) {
        guard let stopped = turn.stopped else { return nil }
        self.stopped = stopped
        self.turn = turn
    }

    var body: some View {
        notice(using: turnActions)
    }

    func notice(using actions: TurnActions) -> TurnStopNotice {
        let edit = turn.tackles == nil ? actions.edit : nil
        return TurnStopNotice(
            stopped: stopped,
            retry: actions.retry.map { retry in { retry(turn) } },
            edit: edit.map { edit in { edit(turn.words) } }
        )
    }
}

struct TurnSection: View, Equatable {
    let turn: AskTurn

    var body: some View {
        Section {
            ForEach(turn.steps) { step in
                StepRow(step: step).equatable()
            }
            TurnStopActionsNotice(turn: turn)
        } header: {
            Text(turn.words).textCase(nil).font(.body.bold()).foregroundStyle(.primary)
        }
    }
}

struct StepRow: View, Equatable {
    let step: TurnStep

    var body: some View {
        switch step.content {
        case .said(_, let rendered):
            Text(rendered).textSelection(.enabled)
        case .ran(_, let command):
            Text("$ \(command)")
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(Palette.mute)
        case .denied:
            ErrorNotice("A command was denied").font(.caption)
        }
    }
}
