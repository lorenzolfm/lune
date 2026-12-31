import SwiftUI

struct InboxActiveFilterBannerPresentation: Equatable {
    let machine: String
    let hiddenAttentionCount: Int

    init(machine: String, hiddenAttentionCount: Int) {
        precondition(!machine.isEmpty, "active filter machine must not be empty")
        precondition(hiddenAttentionCount >= 0, "hidden attention count must be non-negative")
        self.machine = machine
        self.hiddenAttentionCount = hiddenAttentionCount
    }

    var hiddenSummary: String? {
        guard hiddenAttentionCount > 0 else { return nil }
        return "\(hiddenAttentionCount) waiting on other machines"
    }

    var statusAccessibilityLabel: String {
        if let hiddenSummary {
            return "Filtered to \(machine), \(hiddenSummary)"
        }
        return "Filtered to \(machine)"
    }
}

struct InboxActiveFilterBanner: View {
    let presentation: InboxActiveFilterBannerPresentation
    let clearFilter: () -> Void

    var body: some View {
        AdaptiveRowHeader(alignment: .center) {
            VStack(alignment: .leading, spacing: Palette.Spacing.detailStack) {
                AdaptiveStack(alignment: .center, spacing: Palette.Spacing.inline) {
                    Label("Filtered to", systemImage: "line.3.horizontal.decrease.circle.fill")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.accent)
                    MachineChip(name: presentation.machine)
                }
                if let hiddenSummary = presentation.hiddenSummary {
                    Text(hiddenSummary)
                        .font(Palette.Typography.rowSubtitle)
                        .foregroundStyle(Palette.text)
                        .monospacedDigit()
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel(presentation.statusAccessibilityLabel)
        } trailing: {
            Button(action: clearFilter) {
                Text("Show all")
                    .font(Palette.Typography.rowSubtitle.weight(.medium))
                    .foregroundStyle(Palette.accent)
                    .touchTarget()
            }
            .buttonStyle(.borderless)
            .accessibilityHint("Clears the machine filter")
        }
    }
}
