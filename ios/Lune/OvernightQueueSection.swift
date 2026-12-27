import Foundation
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

    var needsYouCount: Int { queue.orders.filter(\.needsYou).count }

    var needsYou: Bool { queue.orders.contains(where: \.needsYou) }
}

struct OvernightQueueFailure: Hashable {
    let machine: String
    let message: String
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

    var canRemove: Bool { state != .starting }

    var issueURL: URL? {
        guard let url = URL(string: issueUrl), url.scheme == "https", url.host != nil else {
            return nil
        }
        return url
    }

    func isRemoveEnabled(reached: Bool, busy: Bool) -> Bool {
        canRemove && MachineReachability.canMutate(reached: reached, busy: busy)
    }

    func hasEnabledMenuActions(reached: Bool, busy: Bool) -> Bool {
        issueURL != nil || isRemoveEnabled(reached: reached, busy: busy)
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
    let failures: [OvernightQueueFailure]
    let reachedMachines: Set<String>
    let loadingMachines: Set<String>
    let busyOrders: Set<OvernightOrderKey>
    let pruningMachines: Set<String>
    let onRemove: (String, OvernightOrder) -> Void
    let onPrune: (String, Int) -> Void
    let onRetry: (String) -> Void

    private var failuresByMachine: [String: String] {
        let byMachine = Dictionary(
            failures.map { ($0.machine, $0.message) },
            uniquingKeysWith: { _, latest in latest }
        )
        assert(byMachine.count == failures.count)
        return byMachine
    }

    static func retryStatus(reached: Bool, loading: Bool) -> RetryStatus {
        if loading { return .retrying }
        return reached ? .ready : .blocked
    }

    var body: some View {
        let failuresByMachine = self.failuresByMachine
        let entryMachines = Set(entries.map(\.machine))
        let standaloneFailures = failures.filter { !entryMachines.contains($0.machine) }
        ForEach(entries, id: \.machine) { entry in
            Section {
                let reached = reachedMachines.contains(entry.machine)
                if let failure = failuresByMachine[entry.machine] {
                    ErrorNotice(
                        "Couldn’t refresh overnight queue: \(failure)",
                        retry: { onRetry(entry.machine) },
                        retryStatus: Self.retryStatus(
                            reached: reached,
                            loading: loadingMachines.contains(entry.machine)
                        )
                    )
                }
                OvernightSummaryRow(entry: entry)
                ForEach(entry.queue.orders, id: \.issueUrl) { order in
                    OvernightOrderRow(
                        order: order,
                        reached: reached,
                        busy: busyOrders.contains(
                            OvernightOrderKey(machine: entry.machine, issueUrl: order.issueUrl))
                    ) {
                        onRemove(entry.machine, order)
                    }
                }
                let needsYouCount = entry.needsYouCount
                if needsYouCount > 0 {
                    let pruning = pruningMachines.contains(entry.machine)
                    Button(role: .destructive) {
                        onPrune(entry.machine, needsYouCount)
                    } label: {
                        if pruning {
                            InlineBusyLabel("Clearing orders…", announces: false)
                        } else {
                            Label("Clear orders that need you", systemImage: "trash")
                                .font(Palette.Typography.rowSubtitle)
                        }
                    }
                    .disabled(!MachineReachability.canMutate(reached: reached, busy: pruning))
                }
            } header: {
                InboxSectionHeader(
                    title: "Overnight queue · \(entry.machine)",
                    count: entry.queue.orders.count,
                    hue: entry.needsYou ? .accent : .mute)
            }
        }
        ForEach(standaloneFailures, id: \.machine) { failure in
            Section {
                ErrorNotice(
                    "Couldn’t load overnight queue: \(failure.message)",
                    retry: { onRetry(failure.machine) },
                    retryStatus: Self.retryStatus(
                        reached: reachedMachines.contains(failure.machine),
                        loading: loadingMachines.contains(failure.machine)
                    )
                )
            } header: {
                Text("Overnight queue · \(failure.machine)")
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
    let reached: Bool
    let busy: Bool
    let onRemove: () -> Void
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @Environment(\.openURL) private var openURL

    private var issueURL: URL? { order.issueURL }

    private var hasActions: Bool { issueURL != nil || order.canRemove }

    private var removeEnabled: Bool {
        order.isRemoveEnabled(reached: reached, busy: busy)
    }

    private var hasEnabledMenuActions: Bool {
        order.hasEnabledMenuActions(reached: reached, busy: busy)
    }

    var body: some View {
        HStack {
            if let url = issueURL {
                Button {
                    openURL(url)
                } label: {
                    row
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityHint("Opens the GitHub issue in the browser.")
            } else {
                row
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            if hasActions {
                Menu {
                    actions
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .accessibilityLabel(
                            "Overnight actions for #\(order.issueNumber) \(order.repository)"
                        )
                        .touchTarget()
                }
                .buttonStyle(.borderless)
                .disabled(!hasEnabledMenuActions)
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            if removeEnabled {
                remove
            }
        }
        .contextMenu {
            if hasEnabledMenuActions {
                actions
            }
        }
    }

    @ViewBuilder private var actions: some View {
        if let url = issueURL {
            Button("Open issue", systemImage: "safari") {
                openURL(url)
            }
        }
        remove
    }

    @ViewBuilder private var remove: some View {
        if order.canRemove {
            Button("Remove", systemImage: "trash", role: .destructive, action: onRemove)
                .disabled(!removeEnabled)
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
                if busy {
                    InlineBusyLabel("Updating…", announces: false)
                } else {
                    Text(order.night)
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.mute)
                }
            }
            HStack(spacing: 7) {
                StatusDot(tint: status.tint)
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
