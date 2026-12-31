import LunePhone
import SwiftUI

struct ChatWelcome: View {
    let harness: Harness
    let reachable: Bool
    let pick: (Harness) -> Void
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @ScaledMetric(relativeTo: .body) private var harnessIconSize: CGFloat = 20

    var body: some View {
        ScrollView {
            VStack(spacing: 18) {
                Text("Who would you like to chat with?")
                    .font(.title2.bold())
                    .multilineTextAlignment(.center)
                    .accessibilityAddTraits(.isHeader)
                LazyVGrid(columns: columns, spacing: 10) {
                    ForEach(Harness.choices, id: \.self) { agent in
                        choice(agent, selected: agent == harness)
                    }
                }
                Text("Chat uses messages only. Start an agent in Work to edit files.")
                    .font(.footnote).foregroundStyle(Palette.mute)
                    .multilineTextAlignment(.center)
            }
            .padding(24)
        }
        .defaultScrollAnchor(.center, for: .alignment)
        .scrollDismissesKeyboard(.interactively)
    }

    private var columns: [GridItem] {
        if dynamicTypeSize.isAccessibilitySize {
            return [GridItem(.flexible(), spacing: 10)]
        }
        return [GridItem(.adaptive(minimum: 128), spacing: 10)]
    }

    private func choice(_ agent: Harness, selected: Bool) -> some View {
        Button {
            pick(agent)
        } label: {
            HStack(spacing: 8) {
                Image("harness-\(agent.program)")
                    .resizable()
                    .scaledToFit()
                    .frame(width: harnessIconSize, height: harnessIconSize)
                    .accessibilityHidden(true)
                Text(agent.title).font(.body.weight(.medium))
                Spacer(minLength: 0)
                if selected {
                    Image(systemName: "checkmark").font(.caption.bold())
                        .foregroundStyle(Palette.accent).accessibilityHidden(true)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .touchTarget()
            .background(Palette.surface, in: RoundedRectangle(cornerRadius: 16))
            .controlBorder(cornerRadius: 16, selected: selected)
        }
        .buttonStyle(.plain)
        .disabled(!reachable)
        .accessibilitySelected(selected)
    }
}
