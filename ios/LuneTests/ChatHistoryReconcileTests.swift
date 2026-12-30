import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct ChatHistoryReconcileTests {
    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    private var offlineAway: AwayReach {
        .unreached(why: Explained("offline"), since: nil)
    }

    private func reach(_ name: String, via: String? = nil, reached: Reached = .reached)
        -> MachineReach
    {
        MachineReach(name: name, via: via ?? name, reached: reached)
    }

    private func fullHistory(_ machine: String, _ harness: Harness, draft: String) -> ChatHistory {
        var chats = ChatHistory()
        for index in 0..<ChatHistory.recentMax {
            let thread = ChatThread(machine: "host-\(index)", harness: .claudeCode)
            thread.outbox.typed = "draft-\(index)"
            chats.show(thread)
        }
        let active = ChatThread(machine: machine, harness: harness)
        active.outbox.typed = draft
        chats.show(active)
        return chats
    }

    @Test func clearsAndRestoresDraftWhenMachinesEmptyAndReturn() throws {
        var chats = ChatHistory()
        chats.reconcile(machines: [reach("mac")])
        chats.pick("mac", .codex)
        let active = try #require(chats.current)
        active.outbox.typed = "keep this draft"
        chats.reconcile(machines: [])
        #expect(chats.current == nil && chats.lastHarness == .codex && !chats.full)
        #expect(chats.recent.contains { $0 === active })

        chats.reconcile(machines: [reach("mac")])
        let restored = try #require(chats.current)
        #expect(restored === active && restored.outbox.typed == "keep this draft")
        #expect(chats.recent.isEmpty)

        chats.pick("mac", .pi)
        chats.reconcile(machines: [])
        #expect(chats.current == nil && chats.lastHarness == .pi && chats.parked == nil)
        #expect(chats.recent.count == 1)
    }

    @Test func parksDraftWhenRecentIsFullAndRestoresOnReconnect() throws {
        var chats = fullHistory("mac", .codex, draft: "mac draft")
        let active = try #require(chats.current)
        chats.reconcile(machines: [])
        #expect(chats.current == nil && !chats.full && chats.lastHarness == .codex)
        #expect(chats.parked === active && active.outbox.typed == "mac draft")
        #expect(chats.recent.count == ChatHistory.recentMax)

        chats.reconcile(machines: [])
        #expect(chats.parked === active && chats.current == nil && !chats.full)

        chats.reconcile(machines: [reach("mac")])
        let restored = try #require(chats.current)
        #expect(restored === active && restored.outbox.typed == "mac draft")
        #expect(chats.parked == nil && chats.recent.count == ChatHistory.recentMax && !chats.full)
    }

    @Test func unparksStrandedDraftInsteadOfHidingWhenDifferentMachineReconnectsAndFull() throws {
        var chats = fullHistory("mac", .antigravity, draft: "mac draft")
        let parked = try #require(chats.current)
        chats.reconcile(machines: [])
        #expect(chats.parked === parked && chats.current == nil)

        chats.reconcile(machines: [reach("box", reached: offline), reach("linux")])
        #expect(chats.current === parked)
        #expect(chats.parked == nil)
        #expect(chats.full)
        #expect(chats.lastHarness == .antigravity)
        #expect(parked.outbox.typed == "mac draft")

        chats.reconcile(machines: [])
        #expect(chats.current == nil && chats.parked === parked && !chats.full)

        chats.reconcile(machines: [reach("linux")])
        chats.pick("linux", .antigravity, carryDraft: true)
        let carried = try #require(chats.current)
        #expect(carried.machine == "linux" && carried.harness == .antigravity)
        #expect(carried.outbox.typed == "mac draft")
        #expect(chats.parked == nil && !chats.full)
    }

    @Test func flushesParkedDraftToRecentWhenRoomOpensOnDifferentMachineReconnect() throws {
        var chats = fullHistory("mac", .antigravity, draft: "mac draft")
        let parked = try #require(chats.current)
        chats.reconcile(machines: [])
        let discardable = try #require(chats.recent.last)
        discardable.outbox.typed = ""

        chats.reconcile(machines: [reach("box", reached: offline), reach("linux")])
        let switched = try #require(chats.current)
        #expect(switched.machine == "linux" && switched.harness == .antigravity)
        #expect(chats.parked == nil && !chats.full)
        #expect(chats.recent.contains { $0 === parked })
        #expect(!chats.recent.contains { $0 === discardable })
    }

    @Test func switchesToFallbackOrFlagsFullWhenActiveMachineIsRemoved() throws {
        var chats = ChatHistory()
        chats.reconcile(machines: [reach("mac"), reach("linux")])
        chats.pick("mac", .pi)
        let active = try #require(chats.current)
        active.outbox.typed = "draft on mac"
        chats.reconcile(machines: [reach("linux")])
        let fallback = try #require(chats.current)
        #expect(fallback.machine == "linux" && fallback.harness == .pi)
        #expect(chats.recent.contains { $0 === active })

        var fullChats = fullHistory("mac", .codex, draft: "keep me")
        let stranded = try #require(fullChats.current)
        fullChats.reconcile(machines: [reach("linux")])
        #expect(fullChats.current === stranded && fullChats.full)
        #expect(stranded.outbox.typed == "keep me")

        fullChats.discard(stranded, on: "linux")
        let replaced = try #require(fullChats.current)
        #expect(replaced.machine == "linux" && replaced.harness == .codex && !fullChats.full)
    }

    @Test func hostMenuStatusDisablesHarnessSwitchAndMarksUnavailableWhenRemoved() {
        let machines = [
            reach("mac", reached: .reached),
            reach("linux", reached: .reaching),
            reach("box", reached: offline),
        ]

        let online = ChatHostMenuStatus(machine: "mac", in: machines)
        #expect(online == .online)
        #expect(online.allowsHarnessSwitch)
        #expect(online.indicatorSymbol == nil)
        #expect(online.accessibilityValue(harness: "Claude", host: "mac") == "Claude, mac")

        let reaching = ChatHostMenuStatus(machine: "linux", in: machines)
        #expect(reaching == .away(.reaching))
        #expect(reaching.allowsHarnessSwitch)
        #expect(reaching.indicatorSymbol == "arrow.clockwise")
        #expect(
            reaching.accessibilityValue(harness: "Codex", host: "linux")
                == "Codex, linux, reaching")

        let away = ChatHostMenuStatus(machine: "box", in: machines)
        #expect(away == .away(offlineAway))
        #expect(away.allowsHarnessSwitch)
        #expect(away.indicatorSymbol == "wifi.exclamationmark")
        #expect(away.accessibilityValue(harness: "Pi", host: "box") == "Pi, box, offline")

        let removed = ChatHostMenuStatus(machine: "vanished", in: machines)
        #expect(removed == .removed)
        #expect(!removed.allowsHarnessSwitch)
        #expect(removed.indicatorSymbol == "desktopcomputer.trianglebadge.exclamationmark")
        #expect(
            removed.accessibilityValue(harness: "Codex", host: "vanished")
                == "Codex, vanished, unavailable")
    }

    @Test func hostBannerSelectsMutuallyExclusiveAwayOrRemovedState() {
        let online = [reach("mac", reached: .reached), reach("linux", reached: offline)]
        #expect(ChatHostBanner(machine: "mac", in: online) == nil)
        #expect(
            ChatHostBanner(machine: "linux", in: online)
                == .away(AwayMachine(name: "linux", via: "linux", status: offlineAway))
        )
        #expect(
            ChatHostBanner(machine: "vanished", in: online)
                == .removed(machine: "vanished", reason: "The phone no longer shows vanished.")
        )
        #expect(ChatHostBanner(machine: "vanished", in: []) == nil)
    }
}
