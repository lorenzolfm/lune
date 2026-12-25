import LunePhone
import SwiftUI

struct ErrorNotice: View {
    let message: String
    let retry: (() -> Void)?
    let retryEnabled: Bool
    let retrying: Bool
    let dismiss: (() -> Void)?

    init(
        _ message: String,
        retry: (() -> Void)? = nil,
        retryEnabled: Bool = true,
        retrying: Bool = false,
        dismiss: (() -> Void)? = nil
    ) {
        self.message = message
        self.retry = retry
        self.retryEnabled = retryEnabled
        self.retrying = retrying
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
                        let enabled = retryEnabled && !retrying
                        Button(action: retry) {
                            if retrying {
                                HStack(spacing: 6) {
                                    ProgressView()
                                        .controlSize(.small)
                                        .accessibilityHidden(true)
                                    Text("Retrying…")
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(Palette.mute)
                                }
                                .touchTarget()
                            } else {
                                Label("Retry", systemImage: "arrow.clockwise")
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(enabled ? Palette.accent : Palette.mute)
                                    .touchTarget()
                            }
                        }
                        .buttonStyle(.borderless)
                        .disabled(!enabled)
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
        AdaptiveRowHeader(alignment: .center) {
            ErrorNotice(message)
                .font(.caption)
                .fixedSize(horizontal: false, vertical: true)
        } trailing: {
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
    }
}

struct OfflineMachinesSection: View {
    let reaches: [MachineReach]
    let staleFooter: String?

    init(reaches: [MachineReach], staleFooter: String? = nil) {
        self.reaches = reaches
        self.staleFooter = staleFooter
    }

    init(machines: [Machine], staleFooter: String? = nil) {
        self.init(reaches: machines.map(MachineReach.init), staleFooter: staleFooter)
    }

    var body: some View {
        let away = reaches.filter { !$0.isReached }
        if !away.isEmpty {
            Section {
                ForEach(away, id: \.name) { reach in
                    VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                        Label(reach.name, systemImage: "wifi.exclamationmark")
                            .font(Palette.Typography.rowTitle)
                        ReachWords(reached: reach.reached, via: reach.via)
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
