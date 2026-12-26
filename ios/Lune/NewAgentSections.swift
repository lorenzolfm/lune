import LunePhone
import SwiftUI

struct NewAgentConfirmationSections: View {
    let landed: Landed
    let branch: String
    let harnessTitle: String
    let sentPrompt: String?
    let handoff: NewAgentHandoffStatus
    let isRefreshing: Bool
    let onRefresh: () -> Void

    var body: some View {
        Section {
            Label {
                VStack(alignment: .leading, spacing: 4) {
                    Text(landed.words)
                        .foregroundStyle(Palette.text)
                    if !branch.isEmpty {
                        Text(branch)
                            .font(.subheadline.monospaced())
                            .foregroundStyle(Palette.mute)
                    }
                }
            } icon: {
                Image(
                    systemName: landed.startedAgent
                        ? "checkmark.circle.fill" : "exclamationmark.triangle.fill"
                )
                .foregroundStyle(landed.startedAgent ? Palette.green : Palette.yellow)
                .accessibilityHidden(true)
            }
        }
        Section("Details") {
            if landed.startedAgent {
                LabeledContent("Agent", value: harnessTitle)
            }
            if let prompt = sentPrompt {
                VStack(alignment: .leading, spacing: 4) {
                    Text(landed.startedAgent ? "Prompt" : "Prompt not sent")
                        .font(.caption)
                        .foregroundStyle(Palette.mute)
                    Text(prompt)
                        .textSelection(.enabled)
                }
            }
        }
        NewAgentHandoffSection(
            handoff: handoff,
            isRefreshing: isRefreshing,
            onRefresh: onRefresh
        )
    }
}

struct NewAgentConfirmationBottomBar: View {
    let destination: NewAgentDestination?
    let onOpen: (NewAgentDestination) -> Void
    let onDone: () -> Void

    var body: some View {
        if let destination {
            Button {
                onOpen(destination)
            } label: {
                Label(destination.buttonTitle, systemImage: destination.systemImage)
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .touchTarget()
            }
            .prominentAction()
        }
        Button(action: onDone) {
            Text("Done")
                .font(.headline)
                .frame(maxWidth: .infinity)
                .touchTarget()
        }
        .buttonStyle(.bordered)
    }
}
