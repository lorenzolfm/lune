import LunePhone
import SwiftUI

struct TreeView: View {
    let slice: TreeSlice
    @Environment(Luned.self) private var luned
    @State private var failed: ActionFailure?
    @State private var surface = UUID()

    var body: some View {
        MoonList {
            ForEach(slice.machines, id: \.name) {
                MachineSection(machine: $0, failed: $failed)
            }
        }
        .refreshable { await luned.refresh() }
        .actionFailureAlert($failed)
        .announceOfflineMachines(slice.machines, surface: surface)
        .announceProjectErrors(of: slice.machines, surface: surface)
    }
}

extension Machine {
    var hasTreeCachedContent: Bool {
        if mainOrchestrator != nil {
            return true
        }
        if case .kept(let projects) = held {
            return !projects.isEmpty
        }
        return false
    }
}

private struct MachineSection: View {
    let machine: Machine
    @Binding var failed: ActionFailure?

    private var staleFooter: String? {
        machine.reached.isReached
            ? nil
            : MachineReachability.treeStaleFooter(hasCachedContent: machine.hasTreeCachedContent)
    }

    var body: some View {
        Section {
            if !machine.reached.isReached {
                ReachWords(reached: machine.reached, via: machine.at.via)
                    .font(Palette.Typography.rowSubtitle)
            }
            if let orchestrator = machine.mainOrchestrator {
                ViewRow(view: orchestrator.view, failed: $failed)
            }
            switch machine.held {
            case .kept(let projects):
                if projects.isEmpty && machine.reached.isReached {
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
                                    VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
                                        Text(project.tag.name)
                                            .font(Palette.Typography.rowTitle)
                                        Text(project.missing ? "missing" : project.dir)
                                            .font(Palette.Typography.metadata)
                                            .foregroundStyle(Palette.mute)
                                    }
                                } icon: {
                                    Image(
                                        systemName: project.missing
                                            ? "folder.badge.questionmark" : "folder.fill"
                                    )
                                    .foregroundStyle(Palette.hue(project.tag.colour))
                                    .accessibilityHidden(true)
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
                ListingRetryNotice(why: why, machine: machine, kind: .projects)
            case .untold:
                if machine.reached.isReached {
                    ContentUnavailableView(
                        "Project list unavailable",
                        systemImage: "folder.badge.questionmark",
                        description: Text("\(machine.name) didn’t send a project list.")
                    )
                }
            }
        } header: {
            MachineSectionHeader(machine: machine)
        } footer: {
            if let staleFooter, machine.at.on != nil {
                VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
                    Text(staleFooter)
                    Text("Through \(machine.at.via)")
                }
            } else if let staleFooter {
                Text(staleFooter)
            } else if machine.at.on != nil {
                Text("Through \(machine.at.via)")
            }
        }
    }
}

struct MachineSectionHeader: View {
    let machine: Machine

    var body: some View {
        AdaptiveRowHeader(alignment: .center) {
            Label(machine.name, systemImage: "desktopcomputer")
        } trailing: {
            if let badge = badgeOf(tally: machine.tally, folded: false) {
                BadgeMark(badge: badge)
            }
        }
        .textCase(nil)
    }
}
