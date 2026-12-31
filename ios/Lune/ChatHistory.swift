import LunePhone

struct ChatHistory {
    private enum ActiveSlot {
        case empty(parked: ChatThread?)
        case active(ChatThread)
    }

    static let recentMax = 24
    private var slot: ActiveSlot = .empty(parked: nil)
    private(set) var recent: [ChatThread] = []
    private(set) var lastHarness: Harness = .claudeCode
    var full = false

    var current: ChatThread? {
        if case .active(let thread) = slot { thread } else { nil }
    }

    var parked: ChatThread? {
        if case .empty(let thread) = slot { thread } else { nil }
    }

    mutating func reconcile(machines: [MachineReach]) {
        if machines.isEmpty {
            clearForEmptyMachines()
            assertReconcileInvariants(machines: machines)
            return
        }
        switch slot {
        case .empty(let parked):
            reconcileEmpty(parked: parked, machines: machines)
        case .active(let active):
            if !machines.contains(where: { $0.name == active.machine }) {
                lastHarness = active.harness
                if let preferred = MachineReachability.defaultHost(in: machines) {
                    pick(preferred, active.harness)
                }
            }
        }
        assertReconcileInvariants(machines: machines)
    }

    private mutating func reconcileEmpty(parked: ChatThread?, machines: [MachineReach]) {
        precondition(!machines.isEmpty, "machines must not be empty")
        if let thread = parked {
            if machines.contains(where: { $0.name == thread.machine }) {
                slot = .active(thread)
                lastHarness = thread.harness
                full = false
                return
            }
            if thread.empty || insertIntoRecent(thread) {
                slot = .empty(parked: nil)
                if let preferred = MachineReachability.defaultHost(in: machines) {
                    pick(preferred, lastHarness)
                }
                return
            }
            slot = .active(thread)
            lastHarness = thread.harness
            if let preferred = MachineReachability.defaultHost(in: machines) {
                pick(preferred, thread.harness)
            }
            return
        }
        if let preferred = MachineReachability.defaultHost(in: machines) {
            pick(preferred, lastHarness)
        }
    }

    private mutating func clearForEmptyMachines() {
        switch slot {
        case .active(let active):
            lastHarness = active.harness
            if active.empty || insertIntoRecent(active) {
                slot = .empty(parked: nil)
            } else {
                slot = .empty(parked: active)
            }
        case .empty(let parked):
            if let parked, parked.empty || insertIntoRecent(parked) {
                slot = .empty(parked: nil)
            }
        }
        full = false
        assert(current == nil)
        assert(!full)
        assertSlotInvariants()
    }

    mutating func pick(_ machine: String, _ harness: Harness, carryDraft: Bool = false) {
        precondition(!machine.isEmpty, "machine must not be empty")
        if current?.machine == machine && current?.harness == harness { return }
        let next = targetThread(for: machine, harness: harness)
        guard carryDraft, let source = current, !source.busy, next.outbox.typed.isEmpty,
            let draft = source.outbox.takeDraft()
        else {
            show(next)
            return
        }
        show(next)
        let holder = current === next ? next : source
        holder.outbox.typed = draft
    }

    private func targetThread(for machine: String, harness: Harness) -> ChatThread {
        precondition(!machine.isEmpty, "machine must not be empty")
        if let parked, parked.machine == machine && parked.harness == harness {
            return parked
        }
        let freshOnly = current?.turns.isEmpty == true
        let existing = recent.first {
            $0.machine == machine && $0.harness == harness && (!freshOnly || $0.unsent)
        }
        return existing ?? ChatThread(machine: machine, harness: harness)
    }

    mutating func show(_ next: ChatThread) {
        if case .active(let active) = slot, active === next { return }
        if case .empty(let parked?) = slot, parked === next {
            slot = .active(next)
            lastHarness = next.harness
            full = false
            assertSlotInvariants()
            return
        }
        let displaced = current ?? parked
        recent.removeAll { $0 === next }
        if let displaced, !displaced.empty {
            guard insertIntoRecent(displaced) else {
                full = true
                assert(recent.count == Self.recentMax)
                assert(!recent.contains { $0.canDiscard })
                assertSlotInvariants()
                return
            }
        }
        slot = .active(next)
        lastHarness = next.harness
        full = false
        assertSlotInvariants()
        assert(current === next)
        assert(!full)
    }

    mutating func discard(_ thread: ChatThread, on machine: String) {
        precondition(!machine.isEmpty, "machine must not be empty")
        guard case .active(let active) = slot, active === thread, !active.busy else { return }
        slot = .active(ChatThread(machine: machine, harness: active.harness))
        lastHarness = active.harness
        full = false
        assertSlotInvariants()
        assert(current?.machine == machine)
        assert(!full)
    }

    private mutating func insertIntoRecent(_ thread: ChatThread) -> Bool {
        precondition(!thread.empty, "only non-empty threads enter recent")
        precondition(recent.count <= Self.recentMax, "recent count must stay bounded")
        precondition(!recent.contains { $0 === thread }, "thread must not duplicate in recent")
        if recent.count == Self.recentMax {
            guard let index = recent.lastIndex(where: { $0.canDiscard }) else {
                return false
            }
            recent.remove(at: index)
        }
        recent.insert(thread, at: 0)
        assert(recent.count <= Self.recentMax)
        assert(recent.first === thread)
        return true
    }

    private func assertSlotInvariants() {
        assert(recent.count <= Self.recentMax)
        switch slot {
        case .active(let active):
            assert(!recent.contains { $0 === active })
        case .empty(let parked):
            if let parked {
                assert(!recent.contains { $0 === parked })
            }
        }
    }

    private func assertReconcileInvariants(machines: [MachineReach]) {
        assertSlotInvariants()
        if machines.isEmpty {
            assert(current == nil)
            assert(!full)
        } else {
            assert(current != nil)
            assert(parked == nil)
            if let active = current, !machines.contains(where: { $0.name == active.machine }) {
                assert(full)
            }
        }
    }
}
