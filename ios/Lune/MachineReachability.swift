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

    var isUnreached: Bool {
        if case .unreached = self { return true }
        return false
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
    enum Style {
        case card
        case inline
    }

    let away: AwayMachine
    let switchAction: HostSwitchAction?
    let retry: (() -> Void)?
    let style: Style

    init(
        away: AwayMachine,
        switchAction: HostSwitchAction? = nil,
        retry: (() -> Void)? = nil,
        style: Style = .card
    ) {
        self.away = away
        self.switchAction = switchAction
        self.retry = retry
        self.style = style
    }

    var showsRetry: Bool {
        switchAction == nil && retry != nil && away.status.isUnreached
    }

    var body: some View {
        switch style {
        case .card:
            content
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                .background(Palette.surface, in: RoundedRectangle(cornerRadius: 14))
        case .inline:
            content
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
            Label(away.name, systemImage: away.status.indicatorSymbol)
                .font(Palette.Typography.rowTitle)
                .foregroundStyle(Palette.text)
            ReachWords(reached: away.status.reached, via: away.via)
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
            } else if showsRetry, let retry {
                Button(action: retry) {
                    Label("Retry", systemImage: "arrow.clockwise")
                        .font(Palette.Typography.rowSubtitle.weight(.medium))
                        .foregroundStyle(Palette.accent)
                        .touchTarget()
                }
                .buttonStyle(.borderless)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

extension View {
    func offlineHostBannerInset(
        away: AwayMachine?,
        switchAction: HostSwitchAction? = nil,
        retry: (() -> Void)? = nil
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
