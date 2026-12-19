import LunePhone
import SwiftUI

struct ViewRow: View {
    let view: LuneView
    @Binding var failed: String?
    @Environment(Luned.self) private var luned
    @State private var closing = false
    @State private var sensory = SensoryCue()

    var body: some View {
        let agent = view.key.flatMap { luned.agent(at: $0) }
        HStack {
            Group {
                if let agent, let terminal = agent.terminal {
                    NavigationLink(value: terminal) {
                        row(status: agent.status.words, symbol: "bubble.left")
                    }
                } else if let terminal = view.key {
                    NavigationLink(value: TerminalPlace(terminal: terminal, title: view.title)) {
                        row(status: view.found.words ?? view.command)
                    }
                } else {
                    row(status: view.found.words ?? view.command)
                }
            }
            if let terminal = view.key {
                Menu {
                    Button("Close", systemImage: "xmark", role: .destructive) {
                        close(terminal)
                    }
                    .disabled(closing)
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .accessibilityLabel("Actions for \(view.title)")
                        .touchTarget()
                }
                .buttonStyle(.borderless)
            }
        }
        .swipeActions {
            if let terminal = view.key {
                Button("Close", role: .destructive) {
                    close(terminal)
                }
                .disabled(closing)
            }
        }
        .sensoryCue(sensory)
    }

    private func close(_ terminal: TerminalKey) {
        guard !closing else { return }
        sensory.fire(.warning)
        closing = true
        Task {
            do {
                try await luned.close(terminal)
            } catch {
                failed = reason(error)
            }
            closing = false
        }
    }

    private func row(status: String?, symbol: String = "terminal") -> some View {
        let mark = view.stamp?.mark
        let waits = mark == .waiting
        return HStack(alignment: .firstTextBaseline) {
            Image(systemName: view.orchestrator != nil ? "safari" : symbol)
                .foregroundStyle(Palette.mute)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
                AdaptiveRowHeader {
                    HStack(alignment: .firstTextBaseline, spacing: Palette.Spacing.inline) {
                        if mark?.isNews == true { NewDot() }
                        Text(view.title)
                            .font(Palette.Typography.rowTitle)
                            .fontWeight(waits ? .bold : .regular)
                            .foregroundStyle(waits ? Palette.accent : Palette.text)
                    }
                } trailing: {
                    if let lastPass = view.orchestrator?.lastPass {
                        Text(lastPass, style: .relative)
                            .font(Palette.Typography.metadata)
                            .foregroundStyle(Palette.mute)
                            .monospacedDigit()
                    }
                }
                HStack(spacing: 7) {
                    if let mark {
                        StatusDot(tint: mark.tint, status: mark.words)
                            .accessibilityHidden(status == nil || status == mark.words)
                    }
                    if let label = status ?? mark?.words {
                        Text(label)
                            .font(Palette.Typography.rowSubtitle)
                            .foregroundStyle(Palette.status(waits: waits))
                    }
                }
            }
        }
    }
}
