import SwiftUI

struct MachineRemoval: Equatable {
    enum Targets: Equatable {
        case single(String)
        case multiple(first: String, second: String, rest: [String])

        var hosts: [String] {
            switch self {
            case .single(let host):
                [host]
            case .multiple(let first, let second, let rest):
                [first, second] + rest
            }
        }

        var count: Int {
            switch self {
            case .single:
                1
            case .multiple(_, _, let rest):
                2 + rest.count
            }
        }
    }

    let targets: Targets
    let removesLast: Bool

    init?(removing requested: [String], from watched: [String]) {
        var remaining = Set(watched)
        var matched: [String] = []
        matched.reserveCapacity(min(requested.count, watched.count))
        for host in requested where remaining.remove(host) != nil {
            assert(!host.isEmpty)
            matched.append(host)
            if remaining.isEmpty {
                break
            }
        }
        guard let first = matched.first else { return nil }
        if matched.count == 1 {
            targets = .single(first)
        } else {
            assert(matched.count >= 2)
            targets = .multiple(
                first: first,
                second: matched[1],
                rest: Array(matched.dropFirst(2))
            )
        }
        removesLast = remaining.isEmpty
        assert(targets.hosts == matched)
        assert(targets.count == matched.count)
        assert(Set(targets.hosts).count == targets.count)
        assert(removesLast == Set(watched).subtracting(targets.hosts).isEmpty)
    }
}

struct TalkHostSwitch: Equatable {
    let target: String

    init?(to target: String, from current: String?, in machines: [MachineReach]) {
        guard let current, !current.isEmpty, !target.isEmpty, target != current,
            machines.contains(where: { $0.name == current }),
            machines.contains(where: { $0.name == target })
        else { return nil }
        self.target = target
    }

    func valid(from current: String?, in machines: [MachineReach]) -> Self? {
        Self(to: target, from: current, in: machines)
    }
}

enum AskConfirmation: Equatable {
    case close
    case switchHost(TalkHostSwitch)

    static func closing(busy: Bool, dismiss: () -> Void) -> Self? {
        guard busy else {
            dismiss()
            return nil
        }
        return .close
    }

    static func switching(
        _ hostSwitch: TalkHostSwitch,
        busy: Bool,
        switchHost: () -> Void
    ) -> Self? {
        guard busy else {
            switchHost()
            return nil
        }
        return .switchHost(hostSwitch)
    }

    func valid(for activeMachine: String?, in machines: [MachineReach]) -> Self? {
        switch self {
        case .close:
            Self.close
        case .switchHost(let hostSwitch):
            hostSwitch.valid(from: activeMachine, in: machines).map(Self.switchHost)
        }
    }

    func confirmation(
        cancel: @escaping () -> Void,
        dismiss: @escaping () -> Void,
        switchHost: @escaping (TalkHostSwitch) -> Void
    ) -> DestructiveConfirmation {
        switch self {
        case .close:
            .cancelActiveTurn {
                cancel()
                dismiss()
            }
        case .switchHost(let hostSwitch):
            .switchTalkHost(hostSwitch) {
                switchHost(hostSwitch)
            }
        }
    }
}

struct DestructiveConfirmation {
    let title: String
    let actionTitle: String
    let message: String
    let action: () -> Void

    static func sendEscape(to target: String, action: @escaping () -> Void) -> Self {
        Self(
            title: "Send Escape to \(target)?",
            actionTitle: "Send Escape",
            message: "This interrupts the current prompt or action for \(target).",
            action: action
        )
    }

    static func closeView(_ title: String, action: @escaping () -> Void) -> Self {
        Self(
            title: "Close \(title)?",
            actionTitle: "Close view",
            message: "This closes \(title) and ends its running session.",
            action: action
        )
    }

    static func closeWorktree(_ name: String, action: @escaping () -> Void) -> Self {
        Self(
            title: "Close \(name)?",
            actionTitle: "Close the worktree and its views",
            message: "This closes \(name) and ends every session running in it.",
            action: action
        )
    }

    static func removeMachine(
        _ removal: MachineRemoval,
        action: @escaping () -> Void
    ) -> Self {
        let title: String
        let actionTitle: String
        let stopWatching: String
        let pronoun: String
        switch removal.targets {
        case .single(let host):
            title = "Remove \(host)?"
            actionTitle = "Remove machine"
            stopWatching = "Lune will stop watching \(host)."
            pronoun = "it"
        case .multiple(let first, let second, let rest):
            let hosts = [first, second] + rest
            let count = hosts.count
            title = "Remove \(count) machines?"
            actionTitle = "Remove \(count) machines"
            stopWatching = "Lune will stop watching \(hosts.joined(separator: ", "))."
            pronoun = "them"
        }
        let consequence =
            removal.removesLast
            ? "Removing the last watched machine resets your tabs and clears chat history."
            : "You can add \(pronoun) again later."
        assert(!title.isEmpty)
        assert(!actionTitle.isEmpty)
        return Self(
            title: title,
            actionTitle: actionTitle,
            message: "\(stopWatching) \(consequence)",
            action: action
        )
    }

    static func cancelActiveTurn(action: @escaping () -> Void) -> Self {
        Self(
            title: "Cancel active turn?",
            actionTitle: "Cancel turn and close",
            message: "Closing now will cancel the response Claude is still working on.",
            action: action
        )
    }

    static func switchTalkHost(
        _ hostSwitch: TalkHostSwitch,
        action: @escaping () -> Void
    ) -> Self {
        let target = hostSwitch.target
        assert(!target.isEmpty)
        return Self(
            title: "Switch to \(target)?",
            actionTitle: "Cancel turn and switch",
            message:
                "Switching to \(target) cancels the active turn and clears the current transcript.",
            action: action
        )
    }

    static func discardNewAgentDraft(action: @escaping () -> Void) -> Self {
        Self(
            title: "Discard new agent draft?",
            actionTitle: "Discard draft",
            message: "Closing now will discard your unsaved agent settings and prompt.",
            action: action
        )
    }

    static func closeLaunchingAgent(action: @escaping () -> Void) -> Self {
        Self(
            title: "Close while starting agent?",
            actionTitle: "Close anyway",
            message:
                "Closing hides the handoff view; the machine may still finish starting the agent.",
            action: action
        )
    }

    static func closingNewAgent(
        _ dismissGuard: NewAgentDismissGuard,
        dismiss: @escaping () -> Void
    ) -> Self? {
        switch dismissGuard {
        case .clean, .landed:
            dismiss()
            return nil
        case .draft:
            return discardNewAgentDraft(action: dismiss)
        case .launching:
            return closeLaunchingAgent(action: dismiss)
        }
    }

    static func removeOvernightOrder(
        _ label: String, on machine: String, action: @escaping () -> Void
    ) -> Self {
        assert(!label.isEmpty)
        assert(!machine.isEmpty)
        let title = "Remove \(label)?"
        let actionTitle = "Remove order"
        assert(!title.isEmpty)
        assert(!actionTitle.isEmpty)
        return Self(
            title: title,
            actionTitle: actionTitle,
            message: "This removes \(label) from the overnight queue on \(machine).",
            action: action
        )
    }

    static func clearOvernightOrders(
        count: Int, on machine: String, action: @escaping () -> Void
    ) -> Self {
        assert(count > 0)
        assert(!machine.isEmpty)
        let noun = count == 1 ? "order" : "orders"
        let title = "Clear \(count) \(noun) on \(machine)?"
        let actionTitle = "Clear orders that need you"
        assert(!title.isEmpty)
        assert(!actionTitle.isEmpty)
        return Self(
            title: title,
            actionTitle: actionTitle,
            message:
                "This removes \(count) overnight \(noun) that need you from \(machine).",
            action: action
        )
    }
}

struct ActionFailure: Equatable {
    let title: String
    let detail: String

    init(_ title: String, detail: String) {
        self.title = title
        self.detail = detail
    }
}

struct InlineBusyLabel: View {
    let title: String
    let announces: Bool

    init(_ title: String, announces: Bool = true) {
        self.title = title
        self.announces = announces
    }

    var body: some View {
        let label = HStack(spacing: Palette.Spacing.inline) {
            ProgressView()
                .controlSize(.mini)
                .tint(Palette.mute)
            Text(title)
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
        }
        .accessibilityElement(children: .combine)
        if announces {
            label.announce(Spoken(title, .low), settles: AnnouncementBus.busySettle)
        } else {
            label
        }
    }
}

extension View {
    func destructiveConfirmation(_ confirmation: Binding<DestructiveConfirmation?>) -> some View {
        confirmationDialog(
            confirmation.wrappedValue?.title ?? "",
            isPresented: Binding(
                get: { confirmation.wrappedValue != nil },
                set: { if !$0 { confirmation.wrappedValue = nil } }
            ),
            titleVisibility: .visible,
            presenting: confirmation.wrappedValue
        ) { item in
            Button(item.actionTitle, role: .destructive, action: item.action)
        } message: { item in
            Text(item.message)
        }
        .dismissOnPushRoute(confirmation)
    }

    func destructiveConfirmation<Item>(
        _ item: Binding<Item?>,
        presenting make: @escaping (Item) -> DestructiveConfirmation
    ) -> some View {
        destructiveConfirmation(
            Binding(
                get: { item.wrappedValue.map(make) },
                set: { if $0 == nil { item.wrappedValue = nil } }
            )
        )
    }

    func actionFailureAlert(_ failure: Binding<ActionFailure?>) -> some View {
        alert(
            failure.wrappedValue?.title ?? "",
            isPresented: Binding(
                get: { failure.wrappedValue != nil },
                set: { if !$0 { failure.wrappedValue = nil } }
            ),
            presenting: failure.wrappedValue
        ) { _ in
            Button("OK") {}
        } message: { shown in
            Text(shown.detail)
        }
        .dismissOnPushRoute(failure)
    }
}
