import LunePhone
import SwiftUI

struct Spinner: View {
    private static let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
    private static let spin: TimeInterval = 0.1
    @Environment(\.accessibilityReduceMotion) private var still

    var body: some View {
        TimelineView(.periodic(from: .now, by: Spinner.spin)) { context in
            Text(still ? Spinner.frames[0] : Spinner.frame(at: context.date))
                .monospaced()
        }
        .foregroundStyle(Palette.yellow)
        .accessibilityLabel("busy")
    }

    private static func frame(at date: Date) -> String {
        let turns = (date.timeIntervalSince1970 / spin).rounded(.down)
        let index = Int(turns.truncatingRemainder(dividingBy: Double(frames.count)))
        return frames[max(0, index)]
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

struct MarkGlyph: View {
    let mark: Mark

    var body: some View {
        Group {
            if case .busy = mark {
                Spinner()
            } else {
                Text(mark.glyph)
                    .monospaced()
                    .fontWeight(mark.bold ? .bold : .regular)
                    .foregroundStyle(mark.tint)
                    .accessibilityLabel(mark.words)
            }
        }
        .frame(minWidth: 14)
    }
}

struct MarkColumns: View {
    let mark: Mark?

    var body: some View {
        HStack(spacing: 4) {
            NewDot().opacity(mark?.isNews == true ? 1 : 0)
                .accessibilityHidden(mark?.isNews != true)
            if let mark {
                MarkGlyph(mark: mark)
            } else {
                Text(" ").monospaced().frame(minWidth: 14).accessibilityHidden(true)
            }
        }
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
            Spinner()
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

    var glyph: String {
        switch self {
        case .waiting: "●"
        case .idle, .finished, .passed: "✓"
        case .busy: "⠋"
        case .error, .failed, .broke: "✗"
        case .shell, .ran: "$"
        case .other(let letter): letter
        case .unreported: "?"
        }
    }

    var bold: Bool {
        switch self {
        case .waiting, .finished, .passed, .error, .failed, .broke: true
        case .idle, .busy, .shell, .other, .unreported, .ran: false
        }
    }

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
