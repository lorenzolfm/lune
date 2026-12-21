import LunePhone
import SwiftUI

struct MachineReachState: Equatable {
    let name: String
    let reached: Reached
}

enum MachineReachability {
    static func defaultMachine(in machines: [Machine]) -> Machine? {
        machines.first { $0.reached.isReached } ?? machines.first
    }

    static func defaultHost(in machines: [Machine]) -> String? {
        defaultMachine(in: machines)?.name
    }

    static func preferredHost(
        in machines: [Machine],
        selected: String?,
        fallback: String? = nil
    ) -> String? {
        if let selected, machines.contains(where: { $0.name == selected }) {
            return selected
        }
        if let fallback,
            machines.contains(where: { $0.name == fallback && $0.reached.isReached })
        {
            return fallback
        }
        return defaultHost(in: machines)
    }

    static func alternateOnlineHost(in machines: [Machine], excluding current: String) -> String? {
        machines.first { $0.name != current && $0.reached.isReached }?.name
    }

    static func selectorAccessibilityValue(
        prefix: String? = nil,
        host: String,
        reached: Reached?
    ) -> String {
        var parts: [String] = []
        if let prefix {
            parts.append(prefix)
        }
        parts.append(host)
        if let status = reached?.accessibilityStatus {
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

    var toolbarIndicatorSymbol: String {
        switch self {
        case .reached: "checkmark.circle"
        case .reaching: "arrow.clockwise"
        case .unreached: "wifi.exclamationmark"
        }
    }

    var toolbarIndicatorColor: Color {
        switch self {
        case .reached: Palette.mute
        case .reaching: Palette.mute
        case .unreached: Palette.red
        }
    }

    func hostLabelColor(online: Color) -> Color {
        isReached ? online : toolbarIndicatorColor
    }

    var accessibilityStatus: String? {
        switch self {
        case .reached: nil
        case .reaching: "reaching"
        case .unreached: "offline"
        }
    }
}

struct MachineReachabilityPicker: View {
    let machines: [Machine]
    @Binding var selection: String

    var body: some View {
        Picker("Machine", selection: $selection) {
            ForEach(machines, id: \.name) { machine in
                Label(
                    "\(machine.name) · \(machine.reached.pickerStatusText)",
                    systemImage: machine.reached.pickerSymbol
                )
                .tag(machine.name)
            }
        }
    }
}

struct OfflineHostBanner: View {
    let machine: Machine
    let switchTarget: String?
    let onSwitch: ((String) -> Void)?
    let framed: Bool

    init(
        machine: Machine,
        switchTarget: String? = nil,
        onSwitch: ((String) -> Void)? = nil,
        framed: Bool = true
    ) {
        self.machine = machine
        self.switchTarget = switchTarget
        self.onSwitch = onSwitch
        self.framed = framed
    }

    var body: some View {
        if !machine.reached.isReached {
            if framed {
                content
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                    .background(Palette.surface, in: RoundedRectangle(cornerRadius: 14))
            } else {
                content
            }
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
            Label(machine.name, systemImage: "wifi.exclamationmark")
                .font(Palette.Typography.rowTitle)
                .foregroundStyle(Palette.text)
            ReachWords(reached: machine.reached, via: machine.at.via)
                .font(Palette.Typography.rowSubtitle)
            if let switchTarget, let onSwitch {
                Button {
                    onSwitch(switchTarget)
                } label: {
                    Label("Switch to \(switchTarget)", systemImage: "arrow.left.arrow.right")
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
