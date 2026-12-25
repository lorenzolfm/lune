import LunePhone
import SwiftUI

enum RetryStatus {
    case ready
    case blocked
    case retrying
}

struct ErrorNotice: View {
    let message: String
    let retry: (() -> Void)?
    let retryStatus: RetryStatus
    let dismiss: (() -> Void)?

    init(
        _ message: String,
        retry: (() -> Void)? = nil,
        retryStatus: RetryStatus = .ready,
        dismiss: (() -> Void)? = nil
    ) {
        self.message = message
        self.retry = retry
        self.retryStatus = retryStatus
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
                            switch retryStatus {
                            case .retrying:
                                HStack(spacing: 6) {
                                    ProgressView()
                                        .controlSize(.small)
                                        .accessibilityHidden(true)
                                    Text("Retrying…")
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(Palette.mute)
                                }
                                .touchTarget()
                            case .ready, .blocked:
                                Label("Retry", systemImage: "arrow.clockwise")
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(
                                        retryStatus == .ready ? Palette.accent : Palette.mute
                                    )
                                    .touchTarget()
                            }
                        }
                        .buttonStyle(.borderless)
                        .disabled(retryStatus != .ready)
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

    static func indicatorSymbol(for reached: Reached) -> String {
        AwayReach(reached)?.indicatorSymbol ?? "wifi.exclamationmark"
    }

    var body: some View {
        let away = reaches.filter { !$0.isReached }
        if !away.isEmpty {
            Section {
                ForEach(away, id: \.name) { reach in
                    VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                        Label(
                            reach.name,
                            systemImage: Self.indicatorSymbol(for: reach.reached)
                        )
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
