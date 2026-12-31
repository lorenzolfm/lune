import LunePhone
import SwiftUI

struct StatusDot: View {
    let tint: Color
    let status: String?
    @ScaledMetric(relativeTo: .subheadline) private var diameter: CGFloat = 9

    init(tint: Color, status: String? = nil) {
        if let status {
            precondition(!status.isEmpty, "status dot label must not be empty")
        }
        self.tint = tint
        self.status = status
    }

    var body: some View {
        Circle()
            .fill(tint)
            .frame(width: diameter, height: diameter)
            .accessibilityLabel(status ?? "")
            .accessibilityHidden(status == nil)
    }
}

enum PillShape: Equatable {
    case capsule
    case roundedRectangle(cornerRadius: CGFloat)

    init(for dynamicTypeSize: DynamicTypeSize) {
        self =
            dynamicTypeSize.isAccessibilitySize
            ? .roundedRectangle(cornerRadius: Palette.Spacing.chipCornerRadius)
            : .capsule
    }

    var anyShape: AnyShape {
        switch self {
        case .capsule:
            AnyShape(Capsule())
        case .roundedRectangle(let cornerRadius):
            AnyShape(RoundedRectangle(cornerRadius: cornerRadius))
        }
    }
}

struct StatusPill: View {
    static let new = StatusPill("New", hue: .accent)

    let text: String
    let hue: MoonlightHue
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    init(_ text: String, hue: MoonlightHue) {
        precondition(!text.isEmpty, "status pill text must not be empty")
        self.text = text
        self.hue = hue
    }

    var body: some View {
        let tint = Palette.hue(hue)
        let foreground = hue == .mute ? Palette.text : tint
        let shape = PillShape(for: dynamicTypeSize).anyShape
        Text(text)
            .font(Palette.Typography.badge)
            .monospacedDigit()
            .textCase(nil)
            .padding(.horizontal, Palette.Spacing.chipHorizontal)
            .padding(.vertical, Palette.Spacing.chipVertical)
            .foregroundStyle(foreground)
            .background(tint.opacity(0.16), in: shape)
            .fixedSize(horizontal: false, vertical: true)
    }
}

struct WorkBadgeChip: View {
    let badge: WorkBadge
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    static func pillShape(for dynamicTypeSize: DynamicTypeSize) -> PillShape {
        PillShape(for: dynamicTypeSize)
    }

    var body: some View {
        Text(badge.text)
            .font(.caption2.weight(.semibold))
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .foregroundStyle(badge.tone.foreground)
            .background(badge.tone.background, in: Self.pillShape(for: dynamicTypeSize).anyShape)
            .fixedSize(horizontal: false, vertical: true)
    }
}

struct FlowBadge: View {
    let flow: Flow
    @ScaledMetric(relativeTo: .caption) private var iconSize: CGFloat = 14

    var body: some View {
        AdaptiveStack(alignment: .center, spacing: Palette.Spacing.detailStack) {
            if flow.harness != nil || flow.harnessNext != nil {
                HStack(alignment: .center, spacing: Palette.Spacing.detailStack) {
                    if let harness = flow.harness {
                        Image("harness-\(harness.program)")
                            .resizable()
                            .scaledToFit()
                            .frame(width: iconSize, height: iconSize)
                            .foregroundStyle(Palette.text)
                            .accessibilityLabel(harness.title)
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
                            .accessibilityLabel(next.title)
                    }
                }
            }
            StatusPill(flow.badge, hue: flowHue(state: flow.state))
        }
        .accessibilityElement(children: .combine)
    }
}

struct WaitingBadge: View {
    let count: UInt32

    var text: String { "●\(count)" }
    var accessibilityLabel: String { "\(count) waiting" }

    var body: some View {
        Text(text)
            .monospacedDigit()
            .fontWeight(.bold)
            .foregroundStyle(Palette.accent)
            .textCase(nil)
            .accessibilityLabel(accessibilityLabel)
    }
}

enum BadgeMark: View {
    case waiting(WaitingBadge)
    case pill(StatusPill)

    init(badge: Badge) {
        switch badge {
        case .waiting(let count):
            self = .waiting(WaitingBadge(count: count))
        case .new:
            self = .pill(.new)
        case .busy:
            self = .pill(StatusPill("Busy", hue: .yellow))
        }
    }

    var body: some View {
        switch self {
        case .waiting(let badge): badge
        case .pill(let pill): pill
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
