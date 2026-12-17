import SwiftUI

struct TalkHostMenu: View {
    let hosts: [String]
    let current: String?
    let select: (String) -> Void

    var body: some View {
        Menu {
            Picker(
                "Machine",
                selection: Binding(
                    get: { current ?? "" },
                    set: { select($0) }
                )
            ) {
                ForEach(hosts, id: \.self) { host in
                    Text(host).tag(host)
                }
            }
        } label: {
            HStack(spacing: 4) {
                Text(current ?? "Machine")
                    .lineLimit(1)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2)
                    .accessibilityHidden(true)
            }
            .font(.subheadline.weight(.medium))
            .touchTarget()
        }
        .accessibilityLabel("Select machine, current \(current ?? "none")")
    }
}

struct AskComposer: View {
    @Bindable var outbox: Outbox
    let dictation: VoiceDictation
    let resumes: Bool
    let enabled: Bool
    let typing: FocusState<Bool>.Binding
    let send: () -> Void
    let toggleDictation: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            OutboxNote(outbox: outbox, enabled: enabled, retry: send)
            if let notice = dictation.notice {
                Label(notice, systemImage: "mic.slash")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
                    .accessibilityElement(children: .combine)
            }
            HStack(alignment: .bottom, spacing: 8) {
                if typing.wrappedValue {
                    Button {
                        typing.wrappedValue = false
                    } label: {
                        Label("Hide the keyboard", systemImage: "keyboard.chevron.compact.down")
                            .labelStyle(.iconOnly)
                            .font(.title3)
                            .touchTarget()
                    }
                }
                TextField(
                    resumes ? "Answer" : "Ask",
                    text: $outbox.typed,
                    axis: .vertical
                )
                .focused(typing)
                .lineLimit(1...6)
                .textFieldStyle(.plain)
                .foregroundStyle(Palette.textOnLifted)
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .background(
                    Palette.lifted,
                    in: RoundedRectangle(cornerRadius: 14, style: .continuous)
                )
                .typed(into: outbox)
                Button(action: toggleDictation) {
                    Label(
                        dictation.isActive ? "Stop dictation" : "Dictate",
                        systemImage: dictation.isActive ? "stop.circle.fill" : "mic.fill"
                    )
                    .labelStyle(.iconOnly)
                    .font(.title3)
                    .foregroundStyle(dictation.isActive ? Palette.red : Palette.accent)
                    .touchTarget()
                }
                .disabled(outbox.locked || !enabled)
                .sensoryFeedback(.impact(weight: .light), trigger: dictation.isActive)
                SendButton(
                    title: "Send", systemImage: "arrow.up.circle.fill", outbox: outbox,
                    enabled: enabled, touchTarget: true, action: send
                )
                .labelStyle(.iconOnly)
                .font(.title2)
            }
        }
        .padding()
        .background {
            Color.clear
                .contentShape(Rectangle())
                .gesture(TapGesture())
                .accessibilityHidden(true)
        }
        .background(Palette.surface)
    }
}
