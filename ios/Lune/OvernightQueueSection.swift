import LunePhone
import SwiftUI

struct OvernightQueueEntry: Hashable {
    let machine: String?
    let queue: OvernightQueue

    var key: String { machine ?? "" }

    var hasContent: Bool {
        !queue.orders.isEmpty || queue.limits != nil || queue.stopped != nil
            || !queue.notices.isEmpty
    }

    var hasExpired: Bool {
        queue.orders.contains { $0.state == .left }
    }
}

struct OvernightOrderKey: Hashable {
    let machine: String?
    let issueUrl: String
}

struct OvernightQueueSection: View {
    let entries: [OvernightQueueEntry]
    let busyOrders: Set<OvernightOrderKey>
    let pruningMachines: Set<String>
    let onRemove: (String?, OvernightOrder) -> Void
    let onPrune: (String?) -> Void

    var body: some View {
        let visible = entries.filter(\.hasContent)
        ForEach(visible, id: \.key) { entry in
            Section {
                if hasSummary(entry.queue) {
                    OvernightSummaryRow(queue: entry.queue)
                }
                ForEach(entry.queue.orders, id: \.issueUrl) { order in
                    let orderKey = OvernightOrderKey(
                        machine: entry.machine, issueUrl: order.issueUrl)
                    OvernightOrderRow(
                        machine: entry.machine,
                        order: order,
                        busy: busyOrders.contains(orderKey)
                    ) {
                        onRemove(entry.machine, order)
                    }
                }
                if entry.hasExpired {
                    Button(role: .destructive) {
                        onPrune(entry.machine)
                    } label: {
                        Label(
                            pruningMachines.contains(entry.key)
                                ? "Clearing expired…" : "Clear expired",
                            systemImage: "trash"
                        )
                        .font(.subheadline)
                    }
                    .disabled(pruningMachines.contains(entry.key))
                }
            } header: {
                InboxSectionHeader(
                    title: sectionTitle(for: entry, multiMachine: visible.count > 1),
                    count: entry.queue.orders.count,
                    tint: headerTint(for: entry.queue))
            }
        }
    }

    private func hasSummary(_ queue: OvernightQueue) -> Bool {
        queue.limits != nil || queue.stopped != nil || !queue.notices.isEmpty
    }

    private func sectionTitle(for entry: OvernightQueueEntry, multiMachine: Bool) -> String {
        if multiMachine, let machine = entry.machine, !machine.isEmpty {
            return "Overnight queue · \(machine)"
        }
        return "Overnight queue"
    }

    private func headerTint(for queue: OvernightQueue) -> Color {
        if queue.stopped != nil { return Palette.red }
        if queue.orders.contains(where: { $0.state == .held || $0.state == .left }) {
            return Palette.accent
        }
        return Palette.mute
    }
}

private struct OvernightSummaryRow: View {
    let queue: OvernightQueue

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let limits = queue.limits {
                Text(limitsText(limits))
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
            }
            if let stopped = queue.stopped {
                Label("Stopped: \(stopped)", systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(Palette.red)
            }
            ForEach(queue.notices, id: \.self) { notice in
                Text("Notice: \(notice)")
                    .font(.caption)
                    .foregroundStyle(Palette.yellow)
            }
        }
    }

    private func limitsText(_ limits: OvernightQueueLimits) -> String {
        "\(limits.from)–\(limits.until) · \(limits.freeGib) GiB floor "
            + "(+\(limits.perBuildGib) GiB/build) · \(limits.minPercent)% min"
    }
}

private struct OvernightOrderRow: View {
    let machine: String?
    let order: OvernightOrder
    let busy: Bool
    let onRemove: () -> Void

    var body: some View {
        row
            .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                if canRemove {
                    Button("Remove", systemImage: "trash", role: .destructive) {
                        onRemove()
                    }
                    .disabled(busy)
                }
            }
            .contextMenu {
                if canRemove {
                    Button("Remove", systemImage: "trash", role: .destructive) {
                        onRemove()
                    }
                    .disabled(busy)
                }
            }
    }

    private var canRemove: Bool {
        order.state != .starting
    }

    private var titleText: String {
        if order.repository.isEmpty {
            return order.issueUrl
        }
        return "#\(order.issueNumber) · \(order.repository)"
    }

    private var stateLabel: String {
        switch order.state {
        case .queued: "Queued"
        case .held: "Held"
        case .starting: "Starting"
        case .left: "Expired"
        }
    }

    private var stateTint: Color {
        switch order.state {
        case .queued: Palette.blue
        case .held: Palette.yellow
        case .starting: Palette.green
        case .left: Palette.red
        }
    }

    private var row: some View {
        VStack(alignment: .leading, spacing: 7) {
            AdaptiveRowHeader {
                Label(titleText, systemImage: "moon.stars")
                    .font(.headline)
            } trailing: {
                if busy {
                    Text("Updating…").font(.caption).foregroundStyle(Palette.mute)
                } else if !order.night.isEmpty {
                    Text(order.night).font(.caption).foregroundStyle(Palette.mute)
                }
            }
            HStack(spacing: 7) {
                StatusDot(tint: stateTint, status: stateLabel)
                Text(stateLabel).font(.subheadline)
            }
            if let detail = order.detail, !detail.isEmpty {
                Text(detail)
                    .font(.subheadline)
                    .foregroundStyle(Palette.mute)
                    .lineLimit(3)
            }
            if let machine, !machine.isEmpty {
                Text(machine).font(.caption).foregroundStyle(Palette.mute)
            }
        }
    }
}
