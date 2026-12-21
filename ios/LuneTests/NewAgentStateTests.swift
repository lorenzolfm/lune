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
    @Test func launchStateBlocksStartRetryAndDictationWhileOfflineOrMissing() {
        let offline = targetMachineState(
            reached: .unreached(why: Explained("offline"), since: nil))
        let reaching = targetMachineState(reached: .reaching)

        for machine in [offline, reaching, nil] as [Machine?] {
            let state = NewAgentLaunchState(
                machine: "vps",
                targetMachine: machine,
                branch: "fix-bug",
                prompt: "Investigate the crash",
                isLocked: false,
                isLanded: false
            )

            #expect(state.isMachineOffline)
            #expect(!state.ready)
            #expect(!state.canStart)
            #expect(!state.canDictate)
            #expect(state.bottomBarHint == "vps is offline. Reconnect to start.")
        }
    }

    @Test func launchStateShowsMissingFieldHintsWhenOnlineAndAllowsLaunchWhenReady() {
        let online = targetMachineState(reached: .reached)

        let empty = NewAgentLaunchState(
            machine: "vps",
            targetMachine: online,
            branch: "   ",
            prompt: "\n",
            isLocked: false,
            isLanded: false
        )
        #expect(!empty.isMachineOffline)
        #expect(!empty.ready)
        #expect(!empty.canStart)
        #expect(empty.canDictate)
        #expect(empty.bottomBarHint == "Enter a branch name and prompt to start.")

        let promptOnly = NewAgentLaunchState(
            machine: "vps",
            targetMachine: online,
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
            targetMachine: online,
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
            targetMachine: online,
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
        let online = targetMachineState(reached: .reached)
        let offline = targetMachineState(
            reached: .unreached(why: Explained("offline"), since: nil))

        let lockedOnline = NewAgentLaunchState(
            machine: "vps",
            targetMachine: online,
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
            targetMachine: offline,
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
            targetMachine: online,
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

    @Test func handoffStatusDistinguishesWaitingOfflineAndReadyDestinations() {
        let waiting = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            isMachineOffline: false
        )
        #expect(waiting == .waiting)
        #expect(waiting.destination == nil)
        #expect(waiting.showsPendingSection)
        #expect(waiting.showsProgress)
        #expect(waiting.statusMessage == "Waiting for the terminal to appear…")

        let offline = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            isMachineOffline: true
        )
        #expect(offline == .offline(machine: "vps"))
        #expect(offline.destination == nil)
        #expect(offline.showsPendingSection)
        #expect(!offline.showsProgress)
        #expect(
            offline.statusMessage
                == "vps is offline. Refresh once it reconnects to open the terminal.")

        let key = FakeTerminalKey(machine: "vps", visitKey: "1-100")
        let agentDestination = NewAgentDestination.agent(key)
        let readyAgent = NewAgentHandoffStatus(
            destination: agentDestination,
            machine: "vps",
            isMachineOffline: false
        )
        #expect(readyAgent == .ready(agentDestination))
        #expect(readyAgent.destination == agentDestination)
        #expect(!readyAgent.showsPendingSection)
        #expect(!readyAgent.showsProgress)
        #expect(readyAgent.statusMessage == nil)

        let terminalDestination = NewAgentDestination.terminal(
            TerminalPlace(terminal: key, title: "shell"))
        let readyWhileOffline = NewAgentHandoffStatus(
            destination: terminalDestination,
            machine: "vps",
            isMachineOffline: true
        )
        #expect(readyWhileOffline == .ready(terminalDestination))
        #expect(readyWhileOffline.destination == terminalDestination)
        #expect(!readyWhileOffline.showsPendingSection)
        #expect(!readyWhileOffline.showsProgress)
        #expect(readyWhileOffline.statusMessage == nil)
    }
}
