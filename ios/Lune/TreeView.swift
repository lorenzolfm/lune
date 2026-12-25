import LunePhone
import SwiftUI

struct TreeView: View {
    let model: Model
    @Environment(Luned.self) private var luned
    @State private var failed: ActionFailure?
    @State private var sensory = SensoryCue()

    var body: some View {
        MoonList {
            ForEach(model.machines, id: \.name) {
                MachineSection(machine: $0, failed: $failed, sensory: $sensory)
            }
        }
        .refreshable { await luned.refresh() }
        .actionFailureAlert($failed)
        .sensoryCue(sensory)
        .announceOfflineMachines(model.machines)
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
    @Binding var sensory: SensoryCue
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @State private var retrying = false
    @State private var retryTask: Task<Void, Never>?
    @State private var pendingRetry: PendingAnnouncement?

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
                ErrorNotice(
                    why,
                    retry: startRetry,
                    retryEnabled: MachineReachability.canRetryListing(
                        reached: machine.reached, retrying: retrying),
                    retrying: retrying
                )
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
            AdaptiveRowHeader(alignment: .center) {
                Label(machine.name, systemImage: "desktopcomputer")
            } trailing: {
                if let badge = badgeOf(tally: machine.tally, folded: false) {
                    BadgeMark(badge: badge)
                }
            }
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
        .onDisappear(perform: cancelRetry)
    }

    private func startRetry() {
        guard MachineReachability.canRetryListing(reached: machine.reached, retrying: retrying)
        else { return }
        retrying = true
        sensory.fire(.impact(weight: .light))
        let pending = announcements.post(
            Spoken.retryingProjects(on: machine.name), settles: AnnouncementBus.busySettle)
        pendingRetry = pending
        let host = machine.at.via
        retryTask = Task {
            defer {
                announcements.cancel(pending)
                if pendingRetry == pending {
                    pendingRetry = nil
                    retrying = false
                    retryTask = nil
                }
            }
            await luned.refreshHost(via: host)
        }
    }

    private func cancelRetry() {
        retryTask?.cancel()
        retryTask = nil
        if let pending = pendingRetry {
            announcements.cancel(pending)
            pendingRetry = nil
        }
        retrying = false
    }
}
