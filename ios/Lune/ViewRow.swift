import LunePhone
import SwiftUI

struct ViewRow: View {
    let view: LuneView
    @Binding var failed: ActionFailure?
    @Environment(Luned.self) private var luned
    @Environment(SensoryBus.self) private var sensory
    @Environment(AnnouncementBus.self) private var announcements
    @State private var closing = false
    @State private var confirmation: DestructiveConfirmation?

    var body: some View {
        let agent = view.key.flatMap { luned.agent(at: $0) }
        let closeDisabled =
            view.key.map {
                !MachineReachability.canMutate(
                    reached: luned.isMachineReached($0.machine()), busy: closing)
            } ?? true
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
                        confirmClose(terminal)
                    }
                    .disabled(closeDisabled)
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .accessibilityLabel("Actions for \(view.title)")
                        .touchTarget()
                }
                .buttonStyle(.borderless)
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            if let terminal = view.key {
                Button("Close", systemImage: "xmark") {
                    confirmClose(terminal)
                }
                .tint(Palette.fillRed)
                .disabled(closeDisabled)
            }
        }
        .contextMenu {
            if let terminal = view.key {
                Button("Close", systemImage: "xmark", role: .destructive) {
                    confirmClose(terminal)
                }
                .disabled(closeDisabled)
            }
        }
        .destructiveConfirmation($confirmation)
    }

    private func confirmClose(_ terminal: TerminalKey) {
        guard
            MachineReachability.canMutate(
                reached: luned.isMachineReached(terminal.machine()), busy: closing)
        else { return }
        confirmation = DestructiveConfirmation.closeView(view.title) {
            close(terminal)
        }
    }

    private func close(_ terminal: TerminalKey) {
        guard !closing else { return }
        let machine = terminal.machine()
        guard luned.isMachineReached(machine) else {
            failed = ActionFailure(
                "Couldn’t close \(view.title)",
                detail: MachineReachability.offlineActionReason(machine: machine))
            sensory.fire(.error)
            return
        }
        let title = view.title
        sensory.fire(.warning)
        closing = true
        let pending = announcements.post(
            Spoken.closingView(title), settles: AnnouncementBus.busySettle)
        Task {
            do {
                try await luned.close(terminal)
                announcements.post(Spoken.closedView(title))
                sensory.fire(.success)
            } catch {
                announcements.cancel(pending)
                failed = ActionFailure("Couldn’t close \(title)", detail: reason(error))
                sensory.fire(.error)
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
                    AdaptiveStack(alignment: .firstTextBaseline, spacing: Palette.Spacing.inline) {
                        if mark?.isNews == true { StatusPill.new }
                        Text(view.title)
                            .font(Palette.Typography.rowTitle)
                            .fontWeight(waits ? .bold : .regular)
                            .foregroundStyle(waits ? Palette.accent : Palette.text)
                    }
                } trailing: {
                    if closing {
                        InlineBusyLabel("Closing…", announces: false)
                    } else if let lastPass = view.orchestrator?.lastPass {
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
