import LunePhone
import SwiftUI

struct OvernightQueueEntry: Hashable {
    let machine: String
    let queue: OvernightQueue

    var hasContent: Bool {
        !queue.orders.isEmpty || !queue.notices.isEmpty || stopped != nil
    }

    var stopped: String? {
        guard case .stopped(let why) = queue.admission else { return nil }
        return why
    }

    var limits: OvernightQueueLimits? {
        guard case .open(let limits) = queue.admission, !queue.orders.isEmpty else { return nil }
        return limits
    }

    var needsYou: Bool { queue.orders.contains(where: \.needsYou) }
}

enum OvernightChange {
    case remove(issueUrl: String)
    case clearNeedingYou
}

struct OvernightOrderKey: Hashable {
    let machine: String
    let issueUrl: String
}

private struct OvernightOrderStatus {
    let label: String
    let tint: Color
    var detail: String?
}

extension OvernightOrder {
    var needsYou: Bool {
        if case .left = state { true } else { false }
    }

    fileprivate var status: OvernightOrderStatus {
        switch state {
        case .queued: OvernightOrderStatus(label: "Queued", tint: Palette.blue)
        case .held(let why):
            OvernightOrderStatus(label: "Held", tint: Palette.yellow, detail: why)
        case .starting: OvernightOrderStatus(label: "Starting", tint: Palette.green)
        case .left(let why):
            OvernightOrderStatus(label: "Needs you", tint: Palette.accent, detail: why)
        }
    }
}

struct OvernightQueueSection: View {
    let entries: [OvernightQueueEntry]
    let busyOrders: Set<OvernightOrderKey>
    let pruningMachines: Set<String>
    let onRemove: (String, OvernightOrder) -> Void
    let onPrune: (String) -> Void

    var body: some View {
        ForEach(entries, id: \.machine) { entry in
            Section {
                OvernightSummaryRow(entry: entry)
                ForEach(entry.queue.orders, id: \.issueUrl) { order in
                    OvernightOrderRow(
                        order: order,
                        busy: busyOrders.contains(
                            OvernightOrderKey(machine: entry.machine, issueUrl: order.issueUrl))
                    ) {
                        onRemove(entry.machine, order)
                    }
                }
                if entry.needsYou {
                    let pruning = pruningMachines.contains(entry.machine)
                    Button(role: .destructive) {
                        onPrune(entry.machine)
                    } label: {
                        Label(
                            pruning ? "Clearing orders…" : "Clear orders that need you",
                            systemImage: "trash"
                        )
                        .font(Palette.Typography.rowSubtitle)
                    }
                    .disabled(pruning)
                }
            } header: {
                InboxSectionHeader(
                    title: "Overnight queue · \(entry.machine)",
                    count: entry.queue.orders.count,
                    tint: entry.needsYou ? Palette.accent : Palette.mute)
            }
        }
    }
}

private struct OvernightSummaryRow: View {
    let entry: OvernightQueueEntry

    var body: some View {
        VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
            if let limits = entry.limits {
                Text(
                    "\(limits.from)–\(limits.until) · \(limits.freeGib) GiB floor (+\(limits.perBuildGib) GiB/build) · \(limits.minPercent)% min"
                )
                .foregroundStyle(Palette.mute)
            }
            if let stopped = entry.stopped {
                Label("Stopped: \(stopped)", systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(Palette.red)
            }
            ForEach(Array(entry.queue.notices.enumerated()), id: \.offset) { _, notice in
                Text("Notice: \(notice)")
                    .foregroundStyle(Palette.yellow)
            }
        }
        .font(Palette.Typography.metadata)
    }
}

private struct OvernightOrderRow: View {
    let order: OvernightOrder
    let busy: Bool
    let onRemove: () -> Void
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        row
            .swipeActions(edge: .trailing, allowsFullSwipe: false) { remove }
            .contextMenu { remove }
    }

    @ViewBuilder private var remove: some View {
        if order.state != .starting {
            Button("Remove", systemImage: "trash", role: .destructive, action: onRemove)
                .disabled(busy)
        }
    }

    private var row: some View {
        let status = order.status
        return VStack(alignment: .leading, spacing: 7) {
            AdaptiveRowHeader {
                Label(
                    "#\(String(order.issueNumber)) · \(order.repository)",
                    systemImage: "moon.stars"
                )
                .font(Palette.Typography.rowTitle)
            } trailing: {
                Text(busy ? "Updating…" : order.night)
                    .font(Palette.Typography.metadata)
                    .foregroundStyle(Palette.mute)
            }
            HStack(spacing: 7) {
                StatusDot(tint: status.tint, status: status.label)
                Text(status.label).font(Palette.Typography.rowSubtitle)
            }
            if let detail = status.detail, !detail.isEmpty {
                Text(detail)
                    .font(Palette.Typography.rowSubtitle)
                    .foregroundStyle(Palette.mute)
                    .lineLimit(dynamicTypeSize.isAccessibilitySize ? nil : 3)
            }
        }
    }
}
