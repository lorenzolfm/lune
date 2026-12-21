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
    static let label = "New"
    static let hue: MoonlightHue = .accent

    var body: some View {
        StatusPill(Self.label, hue: Self.hue)
    }
}

struct StatusPill: View {
    let text: String
    let hue: MoonlightHue

    init(_ text: String, hue: MoonlightHue) {
        precondition(!text.isEmpty, "status pill text must not be empty")
        self.text = text
        self.hue = hue
    }

    var body: some View {
        let tint = Palette.hue(hue)
        let foreground = hue == .mute ? Palette.text : tint
        Text(text)
            .font(Palette.Typography.badge)
            .monospacedDigit()
            .textCase(nil)
            .padding(.horizontal, Palette.Spacing.chipHorizontal)
            .padding(.vertical, Palette.Spacing.chipVertical)
            .foregroundStyle(foreground)
            .background(tint.opacity(0.16), in: Capsule())
    }
}

struct FlowBadge: View {
    let flow: Flow
    @ScaledMetric(relativeTo: .caption) private var iconSize: CGFloat = 14

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: Palette.Spacing.detailStack) {
            if let harness = flow.harness {
                Image("harness-\(harness.program)")
                    .resizable()
                    .scaledToFit()
                    .frame(width: iconSize, height: iconSize)
                    .foregroundStyle(Palette.text)
                    .accessibilityLabel(harness.program)
            }
            if let next = flow.harnessNext {
                Text("→")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
                    .accessibilityLabel("switching to")
                Image("harness-\(next.program)")
                    .resizable()
                    .scaledToFit()
                    .frame(width: iconSize, height: iconSize)
                    .foregroundStyle(Palette.text)
                    .accessibilityLabel(next.program)
            }
            StatusPill(flow.badge, hue: flowHue(state: flow.state))
        }
        .accessibilityElement(children: .combine)
    }
}

struct BadgeMark: View {
    enum Presentation: Equatable {
        case waiting(text: String, accessibilityLabel: String)
        case new
        case pill(text: String, hue: MoonlightHue)

        var text: String {
            switch self {
            case .waiting(let text, _): text
            case .new: NewDot.label
            case .pill(let text, _): text
            }
        }

        var accessibilityLabel: String {
            switch self {
            case .waiting(_, let label): label
            case .new: NewDot.label
            case .pill(let text, _): text
            }
        }
    }

    let badge: Badge

    static func presentation(for badge: Badge) -> Presentation {
        switch badge {
        case .waiting(let count):
            .waiting(text: "●\(count)", accessibilityLabel: "\(count) waiting")
        case .new:
            .new
        case .busy:
            .pill(text: "Busy", hue: .yellow)
        }
    }

    var body: some View {
        switch Self.presentation(for: badge) {
        case .waiting(let text, let accessibilityLabel):
            Text(text)
                .monospacedDigit()
                .fontWeight(.bold)
                .foregroundStyle(Palette.accent)
                .textCase(nil)
                .accessibilityLabel(accessibilityLabel)
        case .new:
            NewDot()
        case .pill(let text, let hue):
            StatusPill(text, hue: hue)
        }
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
