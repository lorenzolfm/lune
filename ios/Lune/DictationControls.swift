import SwiftUI
import UIKit

struct DictationButton: View {
    let dictation: VoiceDictation
    let outbox: Outbox
    let enabled: Bool
    let start: () -> Void

    var body: some View {
        Button(action: tap) {
            Label(title, systemImage: dictation.isActive ? "stop.circle.fill" : "mic.fill")
                .labelStyle(.iconOnly)
                .font(.title3)
                .foregroundStyle(color)
                .touchTarget()
        }
        .buttonStyle(.borderless)
        .accessibilityHint(hint)
        .disabled(!dictation.isActive && (outbox.locked || !enabled))
        .sensoryFeedback(.impact(weight: .light), trigger: dictation.isActive)
    }

    private var title: String {
        switch dictation.state {
        case .idle: "Dictate"
        case .starting: "Cancel starting dictation"
        case .listening: "Stop dictation"
        case .finishing: "Finishing dictation"
        }
    }

    private var color: Color {
        switch dictation.state {
        case .idle: Palette.accent
        case .starting, .finishing: Palette.mute
        case .listening: Palette.red
        }
    }

    private var hint: String {
        switch dictation.state {
        case .idle: "Starts voice dictation"
        case .starting: "Cancels starting dictation"
        case .listening: "Stops dictation and finishes transcribing"
        case .finishing: "Stops dictation immediately"
        }
    }

    private func tap() {
        switch dictation.state {
        case .idle:
            start()
        case .starting, .listening, .finishing:
            dictation.toggle(into: outbox)
        }
    }
}

struct DictationStatus: View {
    let dictation: VoiceDictation

    var body: some View {
        if let notice = dictation.notice {
            DictationNoticeRow(notice: notice, dismiss: dictation.clearNotice)
        }
        if dictation.state != .idle {
            DictationStatusStrip(state: dictation.state)
        }
    }
}

private struct DictationNoticeRow: View {
    @Environment(\.openURL) private var openURL
    let notice: DictationNotice
    let dismiss: () -> Void

    var body: some View {
        AdaptiveRowHeader(alignment: .center) {
            Label(notice.message, systemImage: "mic.slash")
                .font(.caption)
                .foregroundStyle(Palette.mute)
                .fixedSize(horizontal: false, vertical: true)
        } trailing: {
            AdaptiveStack(alignment: .center, spacing: 8) {
                if notice.opensSettings,
                    let settingsURL = URL(string: UIApplication.openSettingsURLString)
                {
                    Button("Open Settings") {
                        openURL(settingsURL)
                    }
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Palette.accent)
                    .touchTarget()
                }
                Button(action: dismiss) {
                    Label("Dismiss notice", systemImage: "xmark")
                        .labelStyle(.iconOnly)
                        .font(.caption)
                        .foregroundStyle(Palette.mute)
                        .touchTarget()
                }
            }
        }
        .buttonStyle(.borderless)
    }
}

struct DictationStatusStrip: View {
    static let listeningDotBaseSize: CGFloat = 8

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @ScaledMetric(relativeTo: .caption) private var listeningDotSize =
        DictationStatusStrip.listeningDotBaseSize
    let state: DictationState

    var body: some View {
        HStack(spacing: 6) {
            switch state {
            case .idle:
                EmptyView()
            case .starting:
                ProgressView()
                    .controlSize(.mini)
                    .tint(Palette.mute)
                Text("Starting dictation…")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
            case .listening:
                Image(systemName: "circle.fill")
                    .resizable()
                    .scaledToFit()
                    .frame(width: listeningDotSize, height: listeningDotSize)
                    .foregroundStyle(Palette.red)
                    .symbolEffect(.pulse, isActive: !reduceMotion)
                    .accessibilityHidden(true)
                Text("Listening…")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Palette.red)
            case .finishing:
                ProgressView()
                    .controlSize(.mini)
                    .tint(Palette.mute)
                Text("Finishing dictation…")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
            }
        }
        .accessibilityElement(children: .combine)
    }
}
