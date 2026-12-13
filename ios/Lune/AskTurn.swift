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

struct AskTurn: Identifiable {
    let id = UUID()
    let words: String
    var tackles: Marked?
    var steps: [Step] = []
    var stopped: TurnStop?

    var failed: String? {
        guard case .failed(let why)? = stopped else { return nil }
        return why
    }
}

extension [AskTurn] {
    mutating func restart(_ turn: AskTurn) -> Int? {
        guard let stale = firstIndex(where: { $0.id == turn.id }), self[stale].failed != nil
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
        switch stopped {
        case .failed(let why):
            VStack(alignment: .leading, spacing: 6) {
                ErrorRow(why)
                if retry != nil || edit != nil {
                    HStack(spacing: 12) {
                        if let retry {
                            button("Retry", "arrow.clockwise", Palette.accent, retry)
                        }
                        if let edit {
                            button("Edit", "pencil", Palette.text, edit)
                        }
                    }
                }
            }
        case .cancelled:
            Label("Cancelled", systemImage: "stop.circle")
                .font(.footnote)
                .foregroundStyle(Palette.mute)
                .announceStatus("Cancelled", priority: .default)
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

struct TurnSection: View {
    let turn: AskTurn
    var retry: (() -> Void)?
    var edit: (() -> Void)?

    var body: some View {
        Section {
            ForEach(Array(turn.steps.enumerated()), id: \.offset) { _, step in
                StepRow(step: step)
            }
            if let stopped = turn.stopped {
                TurnStopNotice(stopped: stopped, retry: retry, edit: edit)
            }
        } header: {
            Text(turn.words).textCase(nil).font(.body.bold()).foregroundStyle(.primary)
        }
    }
}

struct StepRow: View {
    let step: Step

    private static let summaryLimit = 200

    var body: some View {
        switch step {
        case .said(let text):
            Text(LocalizedStringKey(text))
                .textSelection(.enabled)
                .announceStatus(StepRow.summary(text), priority: .low)
        case .ran(_, let command):
            Text("$ \(command)")
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(Palette.mute)
                .announceStatus("Ran \(command)", priority: .low)
        case .denied:
            ErrorRow("A command was denied")
                .font(.caption)
        }
    }

    private static func summary(_ text: String) -> String {
        let collapsed = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard collapsed.count > summaryLimit else { return collapsed }
        return "\(collapsed.prefix(summaryLimit))…"
    }
}
