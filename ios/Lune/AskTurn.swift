import Foundation
import LunePhone
import SwiftUI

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
