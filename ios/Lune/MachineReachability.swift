import Foundation
import LunePhone
import SwiftUI

enum AwayReach: Equatable {
    case reaching
    case unreached(why: Explained, since: Date?)

    init?(_ reached: Reached) {
        switch reached {
        case .reached:
            return nil
        case .reaching:
            self = .reaching
        case .unreached(let why, let since):
            self = .unreached(why: why, since: since)
        }
    }

    var reached: Reached {
        switch self {
        case .reaching: .reaching
        case .unreached(let why, let since): .unreached(why: why, since: since)
        }
    }

    var indicatorSymbol: String {
        switch self {
        case .reaching: "arrow.clockwise"
        case .unreached: "wifi.exclamationmark"
        }
    }

    var indicatorColor: Color {
        switch self {
        case .reaching: Palette.mute
        case .unreached: Palette.red
        }
    }

    var accessibilityStatus: String {
        switch self {
        case .reaching: "reaching"
        case .unreached: "offline"
        }
    }
}

struct AwayMachine: Equatable {
    let name: String
    let via: String
    let status: AwayReach
}

struct MachineReach: Equatable {
    let name: String
    let via: String
    let reached: Reached

    init(name: String, via: String, reached: Reached) {
        precondition(!name.isEmpty, "machine name must not be empty")
        precondition(!via.isEmpty, "machine route host must not be empty")
        self.name = name
        self.via = via
        self.reached = reached
    }

    init(_ machine: Machine) {
        self.init(name: machine.name, via: machine.at.via, reached: machine.reached)
    }

    init(_ reach: Reach) {
        self.init(name: reach.host, via: reach.host, reached: reach.reached)
    }

    var isReached: Bool { reached.isReached }

    var away: AwayMachine? {
        AwayReach(reached).map { AwayMachine(name: name, via: via, status: $0) }
    }

    var pickerTitle: String {
        "\(name) · \(reached.pickerStatusText)"
    }
}

struct HostSwitchAction {
    let target: String
    let perform: () -> Void

    init(target: String, perform: @escaping () -> Void) {
        precondition(!target.isEmpty, "switch target host must not be empty")
        self.target = target
        self.perform = perform
    }
}

enum MachineReachability {
    static func defaultMachine(in machines: [MachineReach]) -> MachineReach? {
        let picked = machines.first(where: \.isReached) ?? machines.first
        if let picked {
            assert(machines.contains { $0.name == picked.name })
            if machines.contains(where: \.isReached) {
                assert(picked.isReached)
            }
        } else {
            assert(machines.isEmpty)
        }
        return picked
    }

    static func defaultHost(in machines: [MachineReach]) -> String? {
        defaultMachine(in: machines)?.name
    }

    static func preferredHost(
        in machines: [MachineReach],
        selected: String?,
        fallback: String? = nil
    ) -> String? {
        let chosen: String?
        if let selected, machines.contains(where: { $0.name == selected }) {
            chosen = selected
        } else if let fallback,
            machines.contains(where: { $0.name == fallback && $0.isReached })
        {
            chosen = fallback
        } else if let online = machines.first(where: \.isReached) {
            chosen = online.name
        } else if let fallback, machines.contains(where: { $0.name == fallback }) {
            chosen = fallback
        } else {
            chosen = machines.first?.name
        }
        if let chosen {
            assert(machines.contains { $0.name == chosen })
        } else {
            assert(machines.isEmpty)
        }
        return chosen
    }

    static func alternateOnlineHost(in machines: [MachineReach], excluding current: String)
        -> String?
    {
        precondition(!current.isEmpty, "current host must not be empty")
        let alternate = machines.first { $0.name != current && $0.isReached }?.name
        if let alternate {
            assert(alternate != current)
            assert(machines.contains { $0.name == alternate && $0.isReached })
        }
        return alternate
    }

    static func selectorAccessibilityValue(
        prefix: String? = nil,
        host: String,
        away: AwayReach?
    ) -> String {
        precondition(!host.isEmpty, "host must not be empty")
        if let prefix {
            precondition(!prefix.isEmpty, "prefix must not be empty")
        }
        var parts: [String] = []
        if let prefix {
            parts.append(prefix)
        }
        parts.append(host)
        if let status = away?.accessibilityStatus {
            parts.append(status)
        }
        return parts.joined(separator: ", ")
    }

    static func canMutate(reached: Bool, busy: Bool = false) -> Bool {
        reached && !busy
    }

    static func canReconnect(_ reached: Reached, directReach: Reached?) -> Bool {
        guard case .unreached = reached, case .unreached? = directReach else { return false }
        return true
    }

    static func blockedReason(machine: String, reached: Reached?) -> String? {
        switch reached {
        case .reached: nil
        case .reaching: "Still reaching \(machine). Try again when it connects."
        case .unreached: "\(machine) is offline. Try again when it reconnects."
        case nil: "The phone no longer shows \(machine)."
        }
    }

    static func flowsStaleFooter(hasStaleFlows: Bool, hasStaleOvernight: Bool) -> String? {
        switch (hasStaleFlows, hasStaleOvernight) {
        case (true, true):
            "Flows and overnight queues from offline machines may be out of date until they reconnect."
        case (true, false):
            "Flows from offline machines may be out of date until they reconnect."
        case (false, true):
            "Overnight queues from offline machines may be out of date until they reconnect."
        case (false, false):
            nil
        }
    }

    static func projectStaleFooter(hasCachedContent: Bool) -> String? {
        hasCachedContent
            ? "Worktrees and views shown here may be out of date until this machine reconnects."
            : nil
    }

    static func treeStaleFooter(hasCachedContent: Bool) -> String? {
        hasCachedContent
            ? "Projects and counts shown here may be out of date until this machine reconnects."
            : nil
    }

    static func canRetryListing(reached: Reached?, retrying: Bool) -> Bool {
        guard !retrying else { return false }
        if case .reaching? = reached { return false }
        return true
    }

    static func inboxStaleFooter(hasStaleNeeds: Bool, hasStaleAgents: Bool) -> String? {
        switch (hasStaleNeeds, hasStaleAgents) {
        case (true, true):
            "Needs and agents from offline machines may be out of date until they reconnect."
        case (true, false):
            "Needs from offline machines may be out of date until they reconnect."
        case (false, true):
            "Agents from offline machines may be out of date until they reconnect."
        case (false, false):
            nil
        }
    }
}

extension Reached {
    var pickerStatusText: String {
        switch self {
        case .reached: "Online"
        case .reaching: "Reaching…"
        case .unreached: "Offline"
        }
    }

    var pickerSymbol: String {
        switch self {
        case .reached: "checkmark.circle"
        case .reaching: "arrow.clockwise"
        case .unreached: "wifi.exclamationmark"
        }
    }
}

struct AwayIndicatorIcon: View {
    let status: AwayReach

    var body: some View {
        Image(systemName: status.indicatorSymbol)
            .font(.caption2)
            .foregroundStyle(status.indicatorColor)
            .accessibilityHidden(true)
    }
}

struct MachineReachabilityPicker: View {
    let machines: [MachineReach]
    @Binding var selection: String

    var body: some View {
        Picker("Machine", selection: $selection) {
            ForEach(machines, id: \.name) { machine in
                Label(machine.pickerTitle, systemImage: machine.reached.pickerSymbol)
                    .tag(machine.name)
            }
        }
    }
}

struct ChatHostMenu: View {
    let current: ChatThread
    let machines: [MachineReach]
    let pick: (String, Harness) -> Void

    var body: some View {
        let away = machines.first { $0.name == current.machine }?.away?.status
        Menu {
            HarnessPicker(
                selection: Binding(
                    get: { current.harness },
                    set: { pick(current.machine, $0) }
                ))
            MachineReachabilityPicker(
                machines: machines,
                selection: Binding(
                    get: { current.machine },
                    set: { pick($0, current.harness) }
                )
            )
        } label: {
            VStack(spacing: 1) {
                HStack(spacing: 5) {
                    Text(current.harness.title).font(.headline)
                    Image(systemName: "chevron.down").font(.caption2).accessibilityHidden(true)
                }
                HStack(spacing: 4) {
                    if let away {
                        AwayIndicatorIcon(status: away)
                    }
                    Text(current.machine)
                        .font(.caption)
                        .foregroundStyle(away?.indicatorColor ?? Palette.mute)
                }
            }
            .lineLimit(1)
            .truncationMode(.middle)
            .foregroundStyle(Palette.text)
            .touchTarget()
        }
        .accessibilityLabel("Choose agent and machine")
        .accessibilityValue(
            MachineReachability.selectorAccessibilityValue(
                prefix: current.harness.title,
                host: current.machine,
                away: away
            )
        )
    }
}

struct OfflineHostBanner: View {
    let away: AwayMachine
    let switchAction: HostSwitchAction?
    let retry: (String) -> Void
    @Environment(Luned.self) private var luned

    func showsRetry(directReach: Reached?) -> Bool {
        switchAction == nil
            && MachineReachability.canReconnect(away.status.reached, directReach: directReach)
    }

    var reachWords: ReachWords {
        ReachWords(reached: away.status.reached, via: away.via, showsRetry: false)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
            Label(away.name, systemImage: away.status.indicatorSymbol)
                .font(Palette.Typography.rowTitle)
                .foregroundStyle(Palette.text)
            reachWords
                .font(Palette.Typography.rowSubtitle)
            if let switchAction {
                let buttonTitle = "Switch to \(switchAction.target)"
                Button(action: switchAction.perform) {
                    Label(buttonTitle, systemImage: "arrow.left.arrow.right")
                        .font(Palette.Typography.rowSubtitle.weight(.medium))
                        .foregroundStyle(Palette.accent)
                        .touchTarget()
                }
                .buttonStyle(.borderless)
            } else if showsRetry(directReach: luned.directReach(via: away.via)) {
                Button {
                    retry(away.via)
                } label: {
                    Label("Retry", systemImage: "arrow.clockwise")
                        .font(Palette.Typography.rowSubtitle.weight(.medium))
                        .foregroundStyle(Palette.accent)
                        .touchTarget()
                }
                .buttonStyle(.borderless)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .background(Palette.surface, in: RoundedRectangle(cornerRadius: 14))
    }
}

extension View {
    func offlineHostBannerInset(
        away: AwayMachine?,
        switchAction: HostSwitchAction?,
        retry: @escaping (String) -> Void
    ) -> some View {
        safeAreaInset(edge: .top, spacing: 0) {
            if let away {
                OfflineHostBanner(away: away, switchAction: switchAction, retry: retry)
                    .padding(.horizontal, 14)
                    .padding(.top, 8)
                    .padding(.bottom, 4)
                    .background(Palette.ink)
            }
        }
    }
}
