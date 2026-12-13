import LunePhone
import SwiftUI

struct TreeView: View {
    @Environment(Luned.self) private var luned
    @State private var failed: String?
    @State private var naming = false

    var body: some View {
        NavigationStack {
            Group {
                if let model = luned.model {
                    MoonList {
                        ForEach(model.machines, id: \.name) {
                            MachineSection(machine: $0, failed: $failed)
                        }
                    }
                } else {
                    ContentUnavailableView {
                        Label("No tree yet", systemImage: "folder")
                    } description: {
                        Text("The phone watches no machine yet")
                    } actions: {
                        Button("Add machine") { naming = true }
                            .buttonStyle(.borderedProminent)
                    }
                }
            }
            .moonlit()
            .navigationTitle("Tree")
            .navigationDestination(for: ProjectSeat.self) { ProjectView(seat: $0) }
            .navigationDestination(for: TerminalKey.self) { AgentView(terminal: $0) }
            .navigationDestination(for: TerminalPlace.self) { TerminalPage(place: $0) }
            .alert("luned did not do it", isPresented: failedShown, presenting: failed) { _ in
                Button("OK") {}
            } message: { why in
                Text(why)
            }
            .sheet(isPresented: $naming) {
                NavigationStack {
                    MachineView()
                        .toolbar {
                            ToolbarItem(placement: .confirmationAction) {
                                Button("Done") { naming = false }
                            }
                        }
                }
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

    var body: some View {
        Section {
            if !machine.reached.isReached {
                ReachWords(reached: machine.reached)
            }
            if let orchestrator = machine.mainOrchestrator {
                ViewRow(view: orchestrator.view, failed: $failed)
            }
            switch machine.held {
            case .kept(let projects):
                ForEach(projects, id: \.tag.id) { project in
                    NavigationLink(
                        value: ProjectSeat(machine: machine.name, project: project.tag.id)
                    ) {
                        HStack {
                            Label {
                                VStack(alignment: .leading) {
                                    Text(project.tag.name)
                                    Text(project.missing ? "missing" : project.dir)
                                        .font(.caption)
                                        .foregroundStyle(Palette.mute)
                                        .lineLimit(1)
                                        .truncationMode(.head)
                                }
                            } icon: {
                                ProjectDot(colour: project.tag.colour)
                            }
                            Spacer()
                            if let badge = badgeOf(tally: project.tally, folded: true) {
                                BadgeMark(badge: badge)
                            }
                        }
                    }
                }
            case .unkept(let why):
                Text(why).foregroundStyle(Palette.mute)
            case .untold:
                if machine.reached.isReached {
                    Text("No projects told").foregroundStyle(Palette.mute)
                }
            }
        } header: {
            HStack {
                Label(machine.name, systemImage: "desktopcomputer")
                Spacer()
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
