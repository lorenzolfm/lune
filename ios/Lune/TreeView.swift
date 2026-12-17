import LunePhone
import SwiftUI

struct TreeView: View {
    let model: Model
    @Environment(Luned.self) private var luned
    @State private var failed: String?

    var body: some View {
        NavigationStack {
            MoonList {
                ForEach(model.machines, id: \.name) {
                    MachineSection(machine: $0, failed: $failed)
                }
            }
            .refreshable { await luned.refresh() }
            .moonlit()
            .navigationTitle("Tree")
            .navigationDestination(for: ProjectSeat.self) { ProjectView(seat: $0) }
            .navigationDestination(for: TerminalKey.self) { AgentView(terminal: $0) }
            .navigationDestination(for: TerminalPlace.self) { TerminalPage(place: $0) }
            .toolbar {
                NavigationLink {
                    MachineView()
                } label: {
                    Label("Machines", systemImage: "desktopcomputer")
                }
            }
            .alert("luned did not do it", isPresented: failedShown, presenting: failed) { _ in
                Button("OK") {}
            } message: { why in
                Text(why)
            }
        }
    }

    private var failedShown: Binding<Bool> {
        Binding(get: { failed != nil }, set: { if !$0 { failed = nil } })
    }
}

private struct MachineSection: View {
    let machine: Machine
    @Binding var failed: String?
    @Environment(Luned.self) private var luned

    var body: some View {
        Section {
            if !machine.reached.isReached {
                ReachWords(reached: machine.reached) {
                    luned.reconnect(machine.at.via)
                }
            }
            if let orchestrator = machine.mainOrchestrator {
                ViewRow(view: orchestrator.view, failed: $failed)
            }
            switch machine.held {
            case .kept(let projects):
                if projects.isEmpty {
                    ContentUnavailableView(
                        "No projects yet",
                        systemImage: "folder",
                        description: Text(
                            "Open a project in Lune on \(machine.name) to see it here.")
                    )
                } else {
                    ForEach(projects, id: \.tag.id) { project in
                        NavigationLink(
                            value: ProjectSeat(machine: machine.name, project: project.tag.id)
                        ) {
                            AdaptiveRowHeader(alignment: .center) {
                                Label {
                                    VStack(alignment: .leading) {
                                        Text(project.tag.name)
                                        Text(project.missing ? "missing" : project.dir)
                                            .font(.caption)
                                            .foregroundStyle(Palette.mute)
                                    }
                                } icon: {
                                    ProjectDot(colour: project.tag.colour)
                                }
                            } trailing: {
                                if let badge = badgeOf(tally: project.tally, folded: true) {
                                    BadgeMark(badge: badge)
                                }
                            }
                        }
                    }
                }
            case .unkept(let why):
                Text(why).foregroundStyle(Palette.mute)
            case .untold:
                if machine.reached.isReached {
                    ContentUnavailableView(
                        "No projects yet",
                        systemImage: "folder",
                        description: Text(
                            "Open a project in Lune on \(machine.name) to see it here.")
                    )
                }
            }
        } header: {
            AdaptiveRowHeader(alignment: .center) {
                Label(machine.name, systemImage: "desktopcomputer")
            } trailing: {
                if let badge = badgeOf(tally: machine.tally, folded: false) {
                    BadgeMark(badge: badge)
                }
            }
        } footer: {
            if machine.at.on != nil {
                Text("Through \(machine.at.via)")
            }
        }
    }
}
