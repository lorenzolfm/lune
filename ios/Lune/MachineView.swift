import Foundation
import LunePhone
import SwiftUI

struct MachineView: View {
    @Environment(Luned.self) private var luned
    @Environment(PairingCoordinator.self) private var pairing
    @Environment(SensoryBus.self) private var sensory
    @Environment(AnnouncementBus.self) private var announcements
    @State private var typed = ""
    @State private var refused: String?
    @State private var confirmation: DestructiveConfirmation?
    @State private var scanning = false
    @State private var isVisible = false

    var body: some View {
        MoonList {
            if luned.reaches.isEmpty {
                Section {
                    VStack(spacing: 12) {
                        Image(systemName: "desktopcomputer")
                            .font(.largeTitle)
                            .foregroundStyle(Palette.accent)
                            .accessibilityHidden(true)
                        Text("Connect to your desktop")
                            .font(.headline)
                            .multilineTextAlignment(.center)
                            .accessibilityAddTraits(.isHeader)
                        Text(
                            "Watch agents and terminals running on your computer over Tailscale. Make sure Tailscale is active on both devices, then scan a pairing QR code or add your machine's name below."
                        )
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                        .multilineTextAlignment(.center)
                        .fixedSize(horizontal: false, vertical: true)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 12)
                }
            } else {
                Section("Watched") {
                    ForEach(luned.reaches) { reach in
                        VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                            AdaptiveRowHeader(alignment: .center) {
                                Text(reach.host)
                                    .font(Palette.Typography.rowTitle)
                                    .fixedSize(horizontal: false, vertical: true)
                            } trailing: {
                                Menu {
                                    Button("Move up", systemImage: "arrow.up") {
                                        move(reach.host, .upward)
                                    }
                                    .disabled(luned.reaches.first?.id == reach.id)
                                    Button("Move down", systemImage: "arrow.down") {
                                        move(reach.host, .downward)
                                    }
                                    .disabled(luned.reaches.last?.id == reach.id)
                                    Button("Remove", systemImage: "trash", role: .destructive) {
                                        confirmRemove([reach.host])
                                    }
                                } label: {
                                    Image(systemName: "ellipsis.circle")
                                        .accessibilityLabel("Actions for \(reach.host)")
                                        .touchTarget()
                                }
                                .buttonStyle(.borderless)
                            }
                            ReachWords(reached: reach.reached, via: reach.host)
                                .font(Palette.Typography.rowSubtitle)
                        }
                    }
                    .onDelete { offsets in
                        let reaches = luned.reaches
                        let hosts = offsets.compactMap {
                            reaches.indices.contains($0) ? reaches[$0].host : nil
                        }
                        confirmRemove(hosts)
                    }
                    .onMove { moved, before in
                        reorder.move(fromOffsets: moved, toOffset: before)
                    }
                }
            }
            Section {
                Button("Scan QR code", systemImage: "qrcode.viewfinder") {
                    refused = nil
                    scanning = true
                }
                .disabled(pairing.isPairing)
                if pairing.isPairing {
                    HStack(spacing: 8) {
                        DecorativeSpinner(controlSize: .small)
                        Text("Pairing…")
                            .foregroundStyle(Palette.mute)
                    }
                    .accessibilityElement(children: .combine)
                }
                PromptedTextField("Machine name", text: $typed, prompt: "desktop")
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .onSubmit(add)
                Button("Watch", action: add)
                    .disabled(typed.trimmingCharacters(in: .whitespaces).isEmpty)
                if let refused {
                    ErrorNotice(refused, dismiss: { self.refused = nil })
                }
            } header: {
                Text("Add a machine")
            } footer: {
                Text(
                    "Scan the QR code from `lune devices pair`, or enter your machine's Tailscale name or IP address (for example, desktop or 100.101.2.3). Leave out http:// and port numbers."
                )
            }
        }
        .scrollDismissesKeyboard(.immediately)
        .onChange(of: typed) { _, _ in
            if refused != nil {
                refused = nil
            }
        }
        .refreshable { await luned.refresh() }
        .announceOfflineMachines(luned.reaches.map(MachineReach.init))
        .navigationTitle("Machines")
        .toolbar {
            if !luned.reaches.isEmpty {
                EditButton()
            }
        }
        .destructiveConfirmation($confirmation)
        .onAppear { isVisible = true }
        .onDisappear { isVisible = false }
        .sheet(isPresented: $scanning) {
            QRScannerSheet { link in
                pairScanned(link)
            }
        }
    }

    private func confirmRemove(_ hosts: [String]) {
        guard let removal = MachineRemoval(removing: hosts, from: luned.hosts) else { return }
        confirmation = DestructiveConfirmation.removeMachine(removal) {
            removeHosts(removal.targets.hosts)
        }
    }

    private func removeHosts(_ hosts: [String]) {
        guard let removal = MachineRemoval(removing: hosts, from: luned.hosts) else { return }
        let beforeCount = luned.hosts.count
        for host in removal.targets.hosts {
            luned.remove(host)
        }
        assert(luned.hosts.count == beforeCount - removal.targets.count)
        assert(Set(luned.hosts).isDisjoint(with: removal.targets.hosts))
        announcements.post(Spoken.removedMachines(removal))
        sensory.fire(.warning)
    }

    private var reorder: MachineReorder {
        MachineReorder(luned: luned, sensory: sensory, announcements: announcements)
    }

    private func move(_ host: String, _ direction: MachineMoveDirection) {
        reorder.step(host, direction)
    }

    private func add() {
        guard !typed.trimmingCharacters(in: .whitespaces).isEmpty else { return }
        do {
            let added = try luned.add(typed)
            typed = ""
            refused = nil
            announcements.post(Spoken.addedMachine(added))
            sensory.fire(.success)
        } catch {
            let why = reason(error)
            refused = why
            announcements.post(Spoken.error(why))
            sensory.fire(.error)
        }
    }

    private func pairScanned(_ link: PairingLink) {
        refused = nil
        Task {
            let result = await pairing.pair(
                link,
                luned: luned,
                sensory: sensory,
                announcements: announcements
            )
            if case .failure(let failure) = result {
                if isVisible {
                    refused = failure.message
                } else {
                    pairing.alertMessage = failure.message
                }
            }
        }
    }
}

enum MachineMoveDirection: Int {
    case upward = -1
    case downward = 1
}

@MainActor
struct MachineReorder {
    let luned: Luned
    let sensory: SensoryBus
    let announcements: AnnouncementBus

    @discardableResult
    func move(fromOffsets moved: IndexSet, toOffset before: Int) -> Bool {
        let previous = luned.hosts
        guard !moved.isEmpty,
            moved.allSatisfy({ previous.indices.contains($0) }),
            (0...previous.count).contains(before)
        else { return false }
        var hosts = previous
        hosts.move(fromOffsets: moved, toOffset: before)
        guard hosts != previous else { return false }
        luned.order(hosts)
        assert(luned.hosts == hosts)
        sensory.fire(.selection)
        if let spoken = Spoken.reorderedMachines(
            from: previous, to: hosts, moved: moved)
        {
            announcements.post(spoken)
        }
        return true
    }

    @discardableResult
    func step(_ host: String, _ direction: MachineMoveDirection) -> Bool {
        var hosts = luned.hosts
        guard let index = hosts.firstIndex(of: host) else { return false }
        let target = index + direction.rawValue
        guard hosts.indices.contains(target) else { return false }
        assert(hosts[index] != hosts[target])
        hosts.swapAt(index, target)
        luned.order(hosts)
        assert(luned.hosts == hosts)
        sensory.fire(.selection)
        announcements.post(Spoken.movedMachine(host, to: target + 1, of: hosts.count))
        return true
    }
}

struct ReachWords: View {
    enum UnreachedPresentation: Equatable {
        case retryable
        case retrying
        case relayManaged
        case errorOnly
    }

    let reached: Reached
    let via: String
    let showsRetry: Bool
    let detailMaxHeight: CGFloat?
    @Environment(Luned.self) private var luned
    @Environment(SensoryBus.self) private var sensory
    @State private var showingDetails = false

    init(
        reached: Reached,
        via: String,
        showsRetry: Bool = true,
        detailMaxHeight: CGFloat? = nil
    ) {
        if let detailMaxHeight {
            precondition(
                detailMaxHeight > 0 && detailMaxHeight.isFinite,
                "detailMaxHeight must be positive and finite"
            )
        }
        self.reached = reached
        self.via = via
        self.showsRetry = showsRetry
        self.detailMaxHeight = detailMaxHeight
    }

    func showsInlineRetry(directReach: Reached?) -> Bool {
        showsRetry && MachineReachability.canReconnect(reached, directReach: directReach)
    }

    func unreachedPresentation(directReach: Reached?) -> UnreachedPresentation {
        switch directReach {
        case .unreached:
            showsRetry ? .retryable : .errorOnly
        case .reaching:
            .retrying
        case .reached:
            .relayManaged
        case nil:
            .errorOnly
        }
    }

    @discardableResult
    func triggerInlineRetry(using luned: Luned, sensory: SensoryBus) -> Bool {
        guard showsInlineRetry(directReach: luned.directReach(via: via)),
            luned.reconnect(via)
        else { return false }
        sensory.fire(.impact(weight: .light))
        return true
    }

    var body: some View {
        switch reached {
        case .reached:
            Text("Reached").foregroundStyle(Palette.mute)
        case .reaching:
            HStack(spacing: 6) {
                DecorativeSpinner(controlSize: .small)
                Text("Reaching…")
                    .foregroundStyle(Palette.mute)
            }
            .accessibilityElement(children: .combine)
        case .unreached(let explained, let since):
            VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
                if let since {
                    Text("Last reached \(Text(since, style: .relative)) ago")
                        .foregroundStyle(Palette.mute)
                }
                switch unreachedPresentation(directReach: luned.directReach(via: via)) {
                case .retryable:
                    ErrorNotice(
                        explained.summary,
                        retry: {
                            triggerInlineRetry(using: luned, sensory: sensory)
                        }
                    )
                case .retrying:
                    ErrorNotice(explained.summary, retry: {}, retryStatus: .retrying)
                case .relayManaged:
                    ErrorNotice(explained.summary)
                    Text("\(via) manages this connection and retries automatically.")
                        .foregroundStyle(Palette.mute)
                case .errorOnly:
                    ErrorNotice(explained.summary)
                }
                if let detail = explained.detail {
                    DisclosureGroup(isExpanded: $showingDetails) {
                        detailContent(detail)
                    } label: {
                        Text("Technical details")
                            .frame(
                                minWidth: Palette.Spacing.touchTarget,
                                minHeight: Palette.Spacing.touchTarget,
                                alignment: .leading
                            )
                            .contentShape(Rectangle())
                    }
                    .font(Palette.Typography.metadata)
                    .foregroundStyle(Palette.mute)
                }
            }
        }
    }

    @ViewBuilder
    private func detailContent(_ detail: String) -> some View {
        let text = Text(detail)
            .font(Palette.Typography.monoLog)
            .foregroundStyle(Palette.mute)
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
        if let detailMaxHeight {
            ViewThatFits(in: .vertical) {
                text.fixedSize(horizontal: false, vertical: true)
                ScrollView(.vertical) {
                    text
                }
            }
            .frame(maxHeight: detailMaxHeight)
        } else {
            text
        }
    }
}

struct MachineChip: View {
    let name: String

    var body: some View {
        Label(name, systemImage: "desktopcomputer")
            .labelStyle(.titleAndIcon)
            .font(Palette.Typography.badge)
            .foregroundStyle(Palette.textOnLifted)
            .padding(.horizontal, Palette.Spacing.chipHorizontal)
            .padding(.vertical, Palette.Spacing.chipVertical)
            .background(
                Palette.lifted,
                in: RoundedRectangle(cornerRadius: Palette.Spacing.chipCornerRadius)
            )
            .fixedSize(horizontal: false, vertical: true)
    }
}
