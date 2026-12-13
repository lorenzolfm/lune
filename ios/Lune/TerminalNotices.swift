import SwiftUI

struct SizeNotice: View {
    let notice: String
    let fitPhone: () -> Void

    init(_ notice: String, fitPhone: @escaping () -> Void) {
        self.notice = notice
        self.fitPhone = fitPhone
    }

    var body: some View {
        StatusBanner(notice) {
            Button(action: fitPhone) {
                Text("Fit phone")
                    .font(.caption.bold())
                    .touchTarget()
            }
        }
    }
}

struct ReopeningNotice: View {
    var body: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.small)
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
        .announceStatus("Reconnecting to the terminal", priority: .default)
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
        HStack(spacing: 8) {
            Label(reason, systemImage: "exclamationmark.triangle")
                .font(.caption)
                .foregroundStyle(Palette.red)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Disconnected: \(reason)")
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
        .announceStatus("Disconnected: \(reason)", priority: .high)
    }
}
