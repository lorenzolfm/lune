import Foundation
import LunePhone
import Observation
import Testing

@testable import Lune

nonisolated private func targetMachineState(
    name: String = "vps",
    reached: Reached
) -> Machine {
    Machine(
        name: name,
        at: At(via: name, on: nil),
        reached: reached,
        mainOrchestrator: nil,
        held: .untold,
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

@MainActor
struct NewAgentStateTests {
    @Test func reachTellsReachingFromOfflineAndCountsAMissingMachineAsOffline() {
        func reach(_ reached: Reached) -> NewAgentReach {
            NewAgentReach(MachineReach(targetMachineState(reached: reached)))
        }
        #expect(reach(.reached) == .reached)
        #expect(reach(.reaching) == .reaching)
        #expect(reach(.unreached(why: Explained("offline"), since: nil)) == .offline)
        #expect(NewAgentReach(nil) == .offline)
    }

    @Test func launchStateBlocksStartRetryAndDictationWhileReachingOrOffline() {
        let hints: [(NewAgentReach, String)] = [
            (.reaching, "Reaching vps…"),
            (.offline, "vps is offline. Reconnect to start."),
        ]

        for (reach, hint) in hints {
            let state = NewAgentLaunchState(
                machine: "vps",
                reach: reach,
                branch: "fix-bug",
                prompt: "Investigate the crash",
                isLocked: false,
                isLanded: false
            )

            #expect(!state.ready)
            #expect(!state.canStart)
            #expect(!state.canDictate)
            #expect(state.bottomBarHint == hint)
        }
    }

    @Test func launchStateShowsMissingFieldHintsWhenOnlineAndAllowsLaunchWhenReady() {
        let empty = NewAgentLaunchState(
            machine: "vps",
            reach: .reached,
            branch: "   ",
            prompt: "\n",
            isLocked: false,
            isLanded: false
        )
        #expect(!empty.ready)
        #expect(!empty.canStart)
        #expect(empty.canDictate)
        #expect(empty.bottomBarHint == "Enter a branch name and prompt to start.")

        let promptOnly = NewAgentLaunchState(
            machine: "vps",
            reach: .reached,
            branch: "",
            prompt: "Run tests",
            isLocked: false,
            isLanded: false
        )
        #expect(!promptOnly.ready)
        #expect(!promptOnly.canStart)
        #expect(promptOnly.canDictate)
        #expect(promptOnly.bottomBarHint == "Enter a branch name to start.")

        let branchOnly = NewAgentLaunchState(
            machine: "vps",
            reach: .reached,
            branch: "fix-bug",
            prompt: "",
            isLocked: false,
            isLanded: false
        )
        #expect(branchOnly.ready)
        #expect(!branchOnly.canStart)
        #expect(branchOnly.canDictate)
        #expect(branchOnly.bottomBarHint == "Enter or dictate a prompt to start.")

        let ready = NewAgentLaunchState(
            machine: "vps",
            reach: .reached,
            branch: "fix-bug",
            prompt: "Run tests",
            isLocked: false,
            isLanded: false
        )
        #expect(ready.ready)
        #expect(ready.canStart)
        #expect(ready.canDictate)
        #expect(ready.bottomBarHint == nil)
    }

    @Test func launchStateGatesDictationAndHidesHintsWhileLockedOrLanded() {
        let lockedOnline = NewAgentLaunchState(
            machine: "vps",
            reach: .reached,
            branch: "fix-bug",
            prompt: "Run tests",
            isLocked: true,
            isLanded: false
        )
        #expect(lockedOnline.ready)
        #expect(!lockedOnline.canStart)
        #expect(!lockedOnline.canDictate)
        #expect(lockedOnline.bottomBarHint == nil)

        let lockedOffline = NewAgentLaunchState(
            machine: "vps",
            reach: .offline,
            branch: "fix-bug",
            prompt: "Run tests",
            isLocked: true,
            isLanded: false
        )
        #expect(!lockedOffline.ready)
        #expect(!lockedOffline.canStart)
        #expect(!lockedOffline.canDictate)
        #expect(lockedOffline.bottomBarHint == nil)

        let landedOnline = NewAgentLaunchState(
            machine: "vps",
            reach: .reached,
            branch: "fix-bug",
            prompt: "Run tests",
            isLocked: false,
            isLanded: true
        )
        #expect(!landedOnline.ready)
        #expect(!landedOnline.canStart)
        #expect(!landedOnline.canDictate)
        #expect(landedOnline.bottomBarHint == nil)
    }

    @Test func handoffStatusDistinguishesWaitingReachingAndOffline() {
        let waiting = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            reach: .reached
        )
        #expect(waiting == .waiting)
        #expect(waiting.destination == nil)
        #expect(waiting.showsProgress)
        #expect(waiting.statusMessage == "Waiting for the terminal to appear…")

        let offline = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            reach: .offline
        )
        #expect(offline == .offline(machine: "vps"))
        #expect(offline.destination == nil)
        #expect(!offline.showsProgress)
        #expect(
            offline.statusMessage == "vps is offline. Refresh to try reaching it again.")

        let reaching = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            reach: .reaching
        )
        #expect(reaching == .reaching(machine: "vps"))
        #expect(reaching.destination == nil)
        #expect(reaching.showsProgress)
        #expect(reaching.statusMessage == "Reaching vps…")
    }

    @Test func handoffStatusIsReadyWithItsDestinationAlsoWhileOffline() {
        let key = FakeTerminalKey(machine: "vps", visitKey: "1-100")
        let readyAgent = NewAgentHandoffStatus(
            destination: .agent(key),
            machine: "vps",
            reach: .reached
        )
        if case .agent(let terminal) = readyAgent.destination {
            #expect(terminal === key)
        } else {
            Issue.record("expected the agent, not \(readyAgent)")
        }
        #expect(!readyAgent.showsProgress)
        #expect(readyAgent.statusMessage == nil)

        let readyWhileOffline = NewAgentHandoffStatus(
            destination: .terminal(TerminalPlace(terminal: key, title: "shell")),
            machine: "vps",
            reach: .offline
        )
        if case .terminal(let place) = readyWhileOffline.destination {
            #expect(place.terminal === key)
            #expect(place.title == "shell")
        } else {
            Issue.record("expected the terminal, not \(readyWhileOffline)")
        }
        #expect(!readyWhileOffline.showsProgress)
        #expect(readyWhileOffline.statusMessage == nil)
    }

    @Test func handoffStatusSpeaksWaitingRefreshAndReadyWithoutDuplicatingReachability() {
        let key = FakeTerminalKey(machine: "vps", visitKey: "1-200")
        let agent = NewAgentHandoffStatus.ready(.agent(key))
        let terminal = NewAgentHandoffStatus.ready(
            .terminal(TerminalPlace(terminal: key, title: "shell")))
        let waiting = NewAgentHandoffStatus.waiting
        let reaching = NewAgentHandoffStatus.reaching(machine: "vps")
        let offline = NewAgentHandoffStatus.offline(machine: "vps")
        let refreshing = SettledSpoken(
            Spoken("Refreshing…", .low), settles: AnnouncementBus.busySettle)

        #expect(
            waiting.settledSpoken(isRefreshing: false)
                == SettledSpoken(
                    Spoken("Waiting for the terminal to appear…", .low),
                    settles: AnnouncementBus.busySettle))
        #expect(waiting.settledSpoken(isRefreshing: true) == refreshing)
        #expect(reaching.settledSpoken(isRefreshing: false) == nil)
        #expect(reaching.settledSpoken(isRefreshing: true) == refreshing)
        #expect(offline.settledSpoken(isRefreshing: false) == nil)
        #expect(offline.settledSpoken(isRefreshing: true) == refreshing)
        #expect(agent.settledSpoken(isRefreshing: false) == SettledSpoken(Spoken("Agent ready")))
        #expect(agent.settledSpoken(isRefreshing: true) == SettledSpoken(Spoken("Agent ready")))
        #expect(
            terminal.settledSpoken(isRefreshing: false) == SettledSpoken(Spoken("Terminal ready")))
    }
}

@MainActor
struct NewAgentLaunchOptionAndObservationTests {
    @Test func changingTheHarnessClearsTheModelAndOnlyAnEffortItDoesNotSupport() {
        var choices = NewAgentLaunchChoices()
        #expect(choices.effortLevels == effortLevels(harness: .claudeCode))

        choices.harness = .codex
        #expect(choices.effortLevels == effortLevels(harness: .codex))
        choices.model = "some-model"
        choices.effort = "ultra"

        choices.harness = .codex
        #expect(choices.model == "some-model")
        #expect(choices.effort == "ultra")

        choices.harness = .claudeCode
        #expect(choices.effortLevels == effortLevels(harness: .claudeCode))
        #expect(choices.model.isEmpty)
        #expect(choices.effort.isEmpty)

        choices.effort = "high"
        choices.harness = .pi
        #expect(choices.effort == "high")
    }

    @Test func thePermissionNoticeFollowsTheHarnessAndTheMode() throws {
        let supervisedPi = try #require(permissionNotice(harness: .pi, mode: .supervised))
        let supervisedAgy = try #require(permissionNotice(harness: .antigravity, mode: .supervised))
        #expect(supervisedPi != supervisedAgy)

        var choices = NewAgentLaunchChoices()
        #expect(choices.permissionNotice == nil)

        choices.permissionMode = .supervised
        #expect(choices.permissionNotice == nil)
        choices.harness = .pi
        #expect(choices.permissionNotice == supervisedPi)
        choices.harness = .antigravity
        #expect(choices.permissionNotice == supervisedAgy)
        choices.permissionMode = .fullAccess
        #expect(choices.permissionNotice == nil)
        choices.permissionMode = .supervised
        #expect(choices.permissionNotice == supervisedAgy)
        choices.permissionMode = nil
        #expect(choices.permissionNotice == nil)
    }

    @Test func machineReachesDoesNotWakeOnUnrelatedModelUpdates() async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let terminal = FakeTerminalKey(machine: "vps", visitKey: "4-999")
        let reachState = LockedBox<Reached>(.reached)
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(20),
            initialVisits: FakeVisits(),
            gatherCompute: { input in
                let seen = !input.visits.listed().isEmpty
                let agent = sampleAgent(
                    machine: "vps",
                    sessionCostMicroUsd: seen ? 500 : 100,
                    terminal: terminal,
                    status: .waiting(why: .permission, message: "Run?"),
                    mark: seen ? .idle : .finished,
                    since: Date(timeIntervalSince1970: 100))
                let reached = reachState.withLock { $0 }
                return Model(
                    machines: [targetMachineState(name: "vps", reached: reached)],
                    inbox: [agent],
                    flows: [],
                    needs: [],
                    subscriptions: [])
            })

        try luned.add("vps")
        await luned.waitForGather()

        let wakes = LockedBox<Int>(0)
        withObservationTracking {
            #expect(luned.machineReaches.first { $0.name == "vps" }?.isReached == true)
        } onChange: {
            wakes.withLock { $0 += 1 }
        }

        luned.saw(terminal)
        await luned.waitForGather()
        #expect(luned.agent(at: terminal)?.mark == .idle)
        #expect(wakes.withLock { $0 } == 0)

        reachState.withLock { $0 = .unreached(why: Explained("offline"), since: nil) }
        luned.saw(FakeTerminalKey(machine: "vps", visitKey: "4-1000"))
        await luned.waitForGather()
        #expect(wakes.withLock { $0 } == 1)
        #expect(luned.machineReaches.first { $0.name == "vps" }?.isReached == false)
    }
}
