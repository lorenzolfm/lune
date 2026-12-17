import LunePhone
import SwiftUI

struct ErrorNotice: View {
    let message: String
    let retry: (() -> Void)?
    let dismiss: (() -> Void)?

    init(
        _ message: String,
        retry: (() -> Void)? = nil,
        dismiss: (() -> Void)? = nil
    ) {
        self.message = message
        self.retry = retry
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
                                .foregroundStyle(Palette.accent)
                                .touchTarget()
                        }
                        .buttonStyle(.borderless)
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
    }
}

extension Luned {
    func refresh() async {
        let away = reaches.filter { !$0.reached.isReached }.map(\.host)
        if away.isEmpty {
            watch()
        } else {
            for host in away {
                reconnect(host)
            }
        }
    }
}
