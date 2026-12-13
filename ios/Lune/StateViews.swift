import LunePhone
import SwiftUI

struct ErrorNotice: View {
    let message: String
    let retry: (() -> Void)?
    let retryEnabled: Bool
    let dismiss: (() -> Void)?

    init(
        _ message: String,
        retry: (() -> Void)? = nil,
        retryEnabled: Bool = true,
        dismiss: (() -> Void)? = nil
    ) {
        self.message = message
        self.retry = retry
        self.retryEnabled = retryEnabled
        self.dismiss = dismiss
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label(message, systemImage: "exclamationmark.triangle")
                .foregroundStyle(Palette.red)
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Error: \(message)")
            if retry != nil || dismiss != nil {
                HStack(spacing: 12) {
                    if let retry {
                        Button(action: retry) {
                            Label("Retry", systemImage: "arrow.clockwise")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(retryEnabled ? Palette.accent : Palette.mute)
                                .touchTarget()
                        }
                        .buttonStyle(.borderless)
                        .disabled(!retryEnabled)
                    }
                    if let dismiss {
                        Button(action: dismiss) {
                            Text("Dismiss")
                                .font(.subheadline)
                                .foregroundStyle(Palette.mute)
                                .touchTarget()
                        }
                        .buttonStyle(.borderless)
                    }
                }
            }
        }
    }
}

struct ErrorBanner: View {
    let message: String
    let dismiss: () -> Void

    init(_ message: String, dismiss: @escaping () -> Void) {
        self.message = message
        self.dismiss = dismiss
    }

    var body: some View {
        HStack(alignment: .center, spacing: 8) {
            ErrorNotice(message)
                .font(.caption)
                .frame(maxWidth: .infinity, alignment: .leading)
            Button(action: dismiss) {
                Image(systemName: "xmark")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Palette.mute)
                    .accessibilityLabel("Dismiss error")
                    .touchTarget()
            }
            .buttonStyle(.borderless)
        }
        .padding(.horizontal)
        .padding(.vertical, 4)
        .background(Palette.surface)
        .announceStatus(message, priority: .high)
    }
}

struct OfflineMachinesSection: View {
    let machines: [Machine]
    let staleFooter: String?

    init(machines: [Machine], staleFooter: String? = nil) {
        self.machines = machines
        self.staleFooter = staleFooter
    }

    var body: some View {
        let away = machines.filter { !$0.reached.isReached }
        if !away.isEmpty {
            Section {
                ForEach(away, id: \.name) { machine in
                    VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                        Label(machine.name, systemImage: "wifi.exclamationmark")
                            .font(Palette.Typography.rowTitle)
                        ReachWords(reached: machine.reached, via: machine.at.via)
                            .font(Palette.Typography.rowSubtitle)
                    }
                }
            } footer: {
                if let staleFooter {
                    Text(staleFooter)
                }
            }
        }
    }
}
