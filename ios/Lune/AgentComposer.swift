import SwiftUI

struct AgentComposer: View {
    @Bindable var outbox: Outbox
    let dictation: VoiceDictation
    let typing: FocusState<Bool>.Binding
    let disabled: Bool
    let onSend: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            OutboxNote(outbox: outbox, enabled: !disabled, retry: onSend)
            if let notice = dictation.notice {
                dictationNotice(notice)
            }
            composerRow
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

    private func dictationNotice(_ notice: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Label(notice, systemImage: "mic.slash")
                .font(.footnote)
                .foregroundStyle(Palette.mute)
            Spacer()
            Button {
                dictation.clearNotice()
            } label: {
                Label("Dismiss notice", systemImage: "xmark")
                    .labelStyle(.iconOnly)
                    .font(.footnote)
                    .foregroundStyle(Palette.mute)
                    .touchTarget()
            }
        }
    }

    private var composerRow: some View {
        HStack(alignment: .bottom) {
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
            Button {
                if !dictation.isListening {
                    typing.wrappedValue = false
                }
                dictation.toggle(into: outbox)
            } label: {
                Label(
                    dictation.isListening ? "Stop dictation" : "Dictate",
                    systemImage: dictation.isListening ? "stop.circle.fill" : "mic"
                )
                .labelStyle(.iconOnly)
                .font(.title3)
                .foregroundStyle(dictation.isListening ? Palette.red : Palette.accent)
                .touchTarget()
            }
            .disabled(disabled || outbox.locked)
            TextField("Your words", text: $outbox.typed, axis: .vertical)
                .focused(typing)
                .lineLimit(1...6)
                .textFieldStyle(.roundedBorder)
                .typed(into: outbox)
            SendButton(
                title: "Send", systemImage: "arrow.up.circle.fill", outbox: outbox,
                enabled: !disabled, touchTarget: true, action: onSend
            )
            .labelStyle(.iconOnly)
            .font(.title2)
        }
    }
}
