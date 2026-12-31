import SwiftUI

struct QueuedPromptsTray: View {
    enum State {
        case sending
        case full
        case paused

        var suffix: String {
            switch self {
            case .sending: ""
            case .full: " · Full"
            case .paused: " · Paused"
            }
        }
    }

    let items: [QueuedPrompt]
    let state: State
    let canSendNow: Bool
    let edit: (QueuedPrompt) -> Void
    let sendNow: (QueuedPrompt) -> Void
    let remove: (QueuedPrompt) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Queued (\(items.count))\(state.suffix)")
                .font(.caption.weight(.semibold))
                .foregroundStyle(Palette.mute)
            if items.count > 3 {
                ScrollView {
                    rows
                }
                .frame(maxHeight: 168)
            } else {
                rows
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 8)
        .padding(.bottom, 4)
        .background(Palette.ink)
    }

    private var rows: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                HStack(spacing: 8) {
                    Text("\(index + 1).")
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(Palette.mute)
                    Text(item.words)
                        .font(.subheadline)
                        .foregroundStyle(Palette.text)
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Button {
                        edit(item)
                    } label: {
                        Label("Edit", systemImage: "pencil")
                            .labelStyle(.iconOnly)
                            .font(.subheadline)
                            .touchTarget()
                    }
                    Button {
                        sendNow(item)
                    } label: {
                        Label("Send now", systemImage: "arrow.up.circle")
                            .labelStyle(.iconOnly)
                            .font(.subheadline)
                            .touchTarget()
                    }
                    .disabled(!canSendNow)
                    Button {
                        remove(item)
                    } label: {
                        Label("Remove", systemImage: "xmark.circle")
                            .labelStyle(.iconOnly)
                            .font(.subheadline)
                            .foregroundStyle(Palette.mute)
                            .touchTarget()
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .background(Palette.surface, in: RoundedRectangle(cornerRadius: 12))
            }
        }
    }
}
