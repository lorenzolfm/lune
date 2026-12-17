import LunePhone
import SwiftUI

struct MachineView: View {
    @Environment(Luned.self) private var luned
    @State private var typed = ""
    @State private var refused: String?
    @State private var addedHaptic = 0
    @State private var errorHaptic = 0
    @State private var removedHaptic = 0

    var body: some View {
        MoonList {
            if !luned.reaches.isEmpty {
                Section("Watched") {
                    ForEach(luned.reaches) { reach in
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(reach.host)
                                ReachWords(reached: reach.reached)
                                    .font(.caption)
                            }
                            Spacer()
                            Menu {
                                Button("Move up", systemImage: "arrow.up") {
                                    move(reach.host, .upward)
                                }
                                .disabled(luned.reaches.first?.id == reach.id)
                                Button("Move down", systemImage: "arrow.down") {
                                    move(reach.host, .downward)
                                }
                                .disabled(luned.reaches.last?.id == reach.id)
                                Button("Remove", systemImage: "trash", role: .destructive) {
                                    removedHaptic += 1
                                    luned.remove(reach.host)
                                }
                            } label: {
                                Image(systemName: "ellipsis.circle")
                                    .accessibilityLabel("Actions for \(reach.host)")
                                    .touchTarget()
                            }
                        }
                    }
                    .onDelete { offsets in
                        if !offsets.isEmpty {
                            removedHaptic += 1
                        }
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
                    ErrorNotice(refused)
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
            if !luned.reaches.isEmpty {
                EditButton()
            }
        }
        .sensoryFeedback(.success, trigger: addedHaptic)
        .sensoryFeedback(.error, trigger: errorHaptic)
        .sensoryFeedback(.warning, trigger: removedHaptic)
    }

    private enum MoveDirection: Int {
        case upward = -1
        case downward = 1
    }

    private func move(_ host: String, _ direction: MoveDirection) {
        var hosts = luned.hosts
        guard let index = hosts.firstIndex(of: host) else { return }
        let target = index + direction.rawValue
        guard hosts.indices.contains(target) else { return }
        assert(hosts[index] != hosts[target])
        hosts.swapAt(index, target)
        luned.order(hosts)
        assert(luned.hosts == hosts)
    }

    private func add() {
        guard !typed.trimmingCharacters(in: .whitespaces).isEmpty else { return }
        do {
            try luned.add(typed)
            typed = ""
            refused = nil
            addedHaptic += 1
        } catch {
            refused = reason(error)
            errorHaptic += 1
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
        case .unreached(let explained, let since):
            VStack(alignment: .leading, spacing: 4) {
                if let since {
                    Text("Last reached \(Text(since, style: .relative)) ago")
                        .foregroundStyle(Palette.mute)
                }
                ErrorNotice(explained.summary)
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
            .foregroundStyle(Palette.textOnLifted)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Palette.lifted, in: RoundedRectangle(cornerRadius: 8))
            .fixedSize(horizontal: false, vertical: true)
    }
}
