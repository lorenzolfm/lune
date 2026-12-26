import Foundation
import LunePhone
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
        let offline = targetMachineState(
            reached: .unreached(why: Explained("offline"), since: nil))

        #expect(NewAgentReach(targetMachineState(reached: .reached)) == .reached)
        #expect(NewAgentReach(targetMachineState(reached: .reaching)) == .reaching)
        #expect(NewAgentReach(offline) == .offline)
        #expect(NewAgentReach(nil) == .offline)
    }

    @Test func launchStateBlocksStartAndRetryButAllowsDictationWhileReachingOrOffline() {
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
            #expect(state.canDictate)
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

        let landedOffline = NewAgentLaunchState(
            machine: "vps",
            reach: .offline,
            branch: "fix-bug",
            prompt: "Run tests",
            isLocked: false,
            isLanded: true
        )
        #expect(!landedOffline.ready)
        #expect(!landedOffline.canStart)
        #expect(!landedOffline.canDictate)
        #expect(landedOffline.bottomBarHint == nil)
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
}
