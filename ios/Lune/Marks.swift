import LunePhone
import SwiftUI

struct StatusDot: View {
    let tint: Color
    let status: String

    var body: some View {
        Circle().fill(tint).frame(width: 9, height: 9).accessibilityLabel(status)
    }
}

struct NewDot: View {
    var body: some View {
        Circle()
            .fill(Palette.accent)
            .frame(width: 8, height: 8)
            .accessibilityLabel("new")
    }
}

struct FlowBadge: View {
    let flow: Flow
    @ScaledMetric(relativeTo: .caption) private var iconSize: CGFloat = 14

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 4) {
            if let harness = flow.harness {
                Image("harness-\(harness.program)")
                    .resizable()
                    .scaledToFit()
                    .frame(width: iconSize, height: iconSize)
                    .foregroundStyle(Palette.text)
                    .accessibilityLabel(harness.program)
            }
            Text(flow.badge)
                .font(.caption.weight(.semibold))
                .textCase(nil)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .foregroundStyle(Palette.flow(flow.state))
                .background(Palette.flow(flow.state).opacity(0.16), in: Capsule())
        }
        .accessibilityElement(children: .combine)
    }
}

struct BadgeMark: View {
    let badge: Badge

    var body: some View {
        switch badge {
        case .waiting(let count):
            Text("●\(count)")
                .monospacedDigit()
                .fontWeight(.bold)
                .foregroundStyle(Palette.accent)
                .textCase(nil)
                .accessibilityLabel("\(count) waiting")
        case .new:
            NewDot()
        case .busy:
            StatusDot(tint: Palette.yellow, status: "busy")
        }
    }
}

struct ErrorNotice: View {
    let message: String

    init(_ message: String) {
        self.message = message
    }

    var body: some View {
        Label(message, systemImage: "exclamationmark.triangle")
            .foregroundStyle(Palette.red)
            .accessibilityElement(children: .combine)
            .accessibilityLabel("Error: \(message)")
    }
}

extension Mark {
    var isNews: Bool { markIsNews(mark: self) }

    var tint: Color {
        switch self {
        case .waiting: Palette.accent
        case .finished, .passed: Palette.green
        case .error, .failed, .broke: Palette.red
        case .busy, .other: Palette.yellow
        case .idle, .shell, .unreported: Palette.mute
        case .ran: Palette.text
        }
    }

    var words: String {
        switch self {
        case .waiting: "waiting"
        case .idle: "idle"
        case .finished: "finished"
        case .busy: "busy"
        case .error: "failed"
        case .failed, .broke: "failed"
        case .shell: "at its shell"
        case .other(let letter): letter
        case .unreported: "says nothing of itself"
        case .passed: "passed"
        case .ran: "ran"
        }
    }
}
