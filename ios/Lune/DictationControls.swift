import SwiftUI
import UIKit

extension DictationSensoryCue.Kind {
    var sensoryFeedback: SensoryFeedback {
        switch self {
        case .listening, .stopped: .impact(weight: .light)
        case .error: .error
        }
    }
}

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
        .sensoryFeedback(trigger: dictation.sensoryCue) { _, now in
            now.kind?.sensoryFeedback
        }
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
            dictation.finish()
        }
    }
}

struct DictationStatus: View {
    let dictation: VoiceDictation

    var body: some View {
        if let notice = dictation.notice {
            DictationNoticeRow(notice: notice, dismiss: dictation.clearNotice)
        }
        if let activity = DictationStatusStrip.Activity(dictation.state) {
            DictationStatusStrip(activity: activity)
        }
    }
}

struct DictationNoticeRow: View {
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
                    TouchTargetButton("Open Settings") {
                        openURL(settingsURL)
                    }
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Palette.accent)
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

struct DictationListeningDot: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @ScaledMetric(relativeTo: .caption) private var size: CGFloat = 8

    var body: some View {
        Image(systemName: "circle.fill")
            .resizable()
            .scaledToFit()
            .frame(width: size, height: size)
            .foregroundStyle(Palette.red)
            .symbolEffect(.pulse, isActive: !reduceMotion)
            .accessibilityHidden(true)
    }
}

struct DictationStatusStrip: View {
    enum Activity: Equatable {
        case starting, listening, finishing

        init?(_ state: DictationState) {
            switch state {
            case .idle: return nil
            case .starting: self = .starting
            case .listening: self = .listening
            case .finishing: self = .finishing
            }
        }
    }

    let activity: Activity

    var body: some View {
        HStack(spacing: 6) {
            switch activity {
            case .starting:
                DecorativeSpinner(controlSize: .mini, tint: Palette.mute)
                Text("Starting dictation…")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
            case .listening:
                DictationListeningDot()
                Text("Listening…")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Palette.red)
            case .finishing:
                DecorativeSpinner(controlSize: .mini, tint: Palette.mute)
                Text("Finishing dictation…")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
            }
        }
        .accessibilityElement(children: .combine)
    }
}
