import LunePhone
import SwiftUI

struct MachineView: View {
    @Environment(Luned.self) private var luned
    @State private var typed = ""
    @State private var refused: String?

    var body: some View {
        MoonList {
            if !luned.reaches.isEmpty {
                Section("Watched") {
                    ForEach(luned.reaches) { reach in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(reach.host)
                            ReachWords(reached: reach.reached)
                                .font(.caption)
                        }
                    }
                    .onDelete { offsets in
                        for host in offsets.map({ luned.hosts[$0] }) {
                            luned.remove(host)
                        }
                    }
                    .onMove { moved, before in
                        var hosts = luned.hosts
                        hosts.move(fromOffsets: moved, toOffset: before)
                        luned.order(hosts)
                    }
                }
            }
            Section {
                PromptedTextField("Machine name", text: $typed, prompt: "desktop")
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .onSubmit(add)
                Button("Watch", action: add)
                    .disabled(typed.trimmingCharacters(in: .whitespaces).isEmpty)
                if let refused {
                    Text(refused).foregroundStyle(Palette.red)
                }
            } header: {
                Text("Add a machine")
            } footer: {
                Text(
                    "Enter a Tailscale hostname or IP address, such as desktop, desktop.tailnet.ts.net, 100.101.2.3, or fd7a:115c:a1e0::1. Leave out http:// and port numbers — Lune adds the port automatically. Each machine lets the phone in through its own devices file."
                )
            }
        }
        .navigationTitle("Machines")
        .toolbar {
            if luned.reaches.count > 1 {
                EditButton()
            }
        }
    }

    private func add() {
        guard !typed.trimmingCharacters(in: .whitespaces).isEmpty else { return }
        do {
            try luned.add(typed)
            typed = ""
            refused = nil
        } catch {
            refused = reason(error)
        }
    }
}

struct ReachWords: View {
    let reached: Reached
    @State private var showingDetails = false

    var body: some View {
        switch reached {
        case .reached:
            Text("Reached").foregroundStyle(Palette.mute)
        case .reaching:
            Text("Reaching…").foregroundStyle(Palette.mute)
        case .unreached(let why, let since):
            let explained = explain(why: why)
            VStack(alignment: .leading, spacing: 4) {
                if let since {
                    Text("Last reached \(Text(since, style: .relative)) ago")
                        .foregroundStyle(Palette.mute)
                }
                Text(explained.summary).foregroundStyle(Palette.red)
                if let detail = explained.detail {
                    DisclosureGroup("Technical details", isExpanded: $showingDetails) {
                        Text(detail)
                            .font(.system(.caption2, design: .monospaced))
                            .foregroundStyle(Palette.mute)
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
                }
            }
        }
    }
}

struct MachineChip: View {
    let name: String

    var body: some View {
        Label(name, systemImage: "desktopcomputer")
            .labelStyle(.titleAndIcon)
            .font(.caption)
            .foregroundStyle(Palette.mute)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Palette.lifted, in: Capsule())
            .fixedSize()
    }
}
