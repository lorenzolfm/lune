import SwiftUI

struct SizeNotice: View {
    let notice: String
    let fitPhone: () -> Void
    let dismiss: () -> Void

    init(_ notice: String, fitPhone: @escaping () -> Void, dismiss: @escaping () -> Void) {
        self.notice = notice
        self.fitPhone = fitPhone
        self.dismiss = dismiss
    }

    var body: some View {
        AdaptiveRowHeader(alignment: .center) {
            Text(notice)
                .font(.caption)
                .foregroundStyle(Palette.mute)
                .fixedSize(horizontal: false, vertical: true)
        } trailing: {
            AdaptiveStack(alignment: .center, spacing: 8) {
                Button(action: fitPhone) {
                    Text("Fit phone")
                        .font(.caption.bold())
                        .touchTarget()
                }
                Button(action: dismiss) {
                    Image(systemName: "xmark")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Palette.mute)
                        .accessibilityLabel("Dismiss notice")
                        .touchTarget()
                }
            }
            .buttonStyle(.borderless)
        }
        .padding(.horizontal)
        .padding(.vertical, 4)
        .background(Palette.surface)
    }
}

struct ReopeningNotice: View {
    var body: some View {
        HStack(spacing: 8) {
            DecorativeSpinner(controlSize: .small)
            Text("Reconnecting to the terminal")
                .font(.caption)
                .foregroundStyle(Palette.mute)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .accessibilityElement(children: .combine)
        .frame(minHeight: Palette.Spacing.touchTarget)
        .padding(.horizontal)
        .padding(.vertical, 4)
        .background(Palette.surface)
    }
}

struct PendingInputNotice: View {
    let count: UInt32

    private var label: String {
        count == 1
            ? "1 input waiting for delivery"
            : "\(count) inputs waiting for delivery"
    }

    var body: some View {
        HStack(spacing: 8) {
            DecorativeSpinner(controlSize: .small)
            Text(label)
                .font(.caption)
                .foregroundStyle(Palette.mute)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .accessibilityElement(children: .combine)
        .frame(minHeight: Palette.Spacing.touchTarget)
        .padding(.horizontal)
        .padding(.vertical, 4)
        .background(Palette.surface)
    }
}

struct ReconnectNotice: View {
    let reason: String
    let retry: () -> Void

    init(_ reason: String, retry: @escaping () -> Void) {
        self.reason = reason
        self.retry = retry
    }

    var body: some View {
        AdaptiveRowHeader(alignment: .center) {
            Label(reason, systemImage: "exclamationmark.triangle")
                .font(.caption)
                .foregroundStyle(Palette.red)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Disconnected: \(reason)")
        } trailing: {
            Button(action: retry) {
                Text("Retry")
                    .font(.caption.bold())
                    .touchTarget()
            }
            .buttonStyle(.borderless)
        }
        .padding(.horizontal)
        .padding(.vertical, 4)
        .background(Palette.surface)
    }
}

struct TerminalRetryButton: View {
    let retry: () -> Void

    var body: some View {
        Button(action: retry) {
            Text("Retry")
                .touchTarget()
        }
    }
}
