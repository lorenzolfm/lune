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
                TextField("desktop", text: $typed)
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
                    "The tailnet name of a machine whose luned the phone watches. Each machine lets the phone in through its own devices file."
                )
            }
        }
        .navigationTitle("Machines")
        .toolbar {
            if !luned.reaches.isEmpty {
                EditButton()
            }
        }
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
        } catch {
            refused = reason(error)
        }
    }
}

struct ReachWords: View {
    let reached: Reached

    var body: some View {
        switch reached {
        case .reached:
            Text("Reached").foregroundStyle(Palette.mute)
        case .reaching:
            Text("Reaching…").foregroundStyle(Palette.mute)
        case .unreached(let why, let since):
            VStack(alignment: .leading, spacing: 2) {
                if let since {
                    Text("Last reached \(Text(since, style: .relative)) ago")
                        .foregroundStyle(Palette.mute)
                }
                Text(why).foregroundStyle(Palette.red)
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
