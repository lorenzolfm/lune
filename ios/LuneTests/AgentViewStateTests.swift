import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated private func machineState(name: String = "vps", reached: Reached) -> Machine {
    Machine(
        name: name,
        at: At(via: name, on: nil),
        reached: reached,
        mainOrchestrator: nil,
        held: .untold,
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

@MainActor
struct AgentViewStateTests {
    @Test func screenReadingReloadsWhenRouteReturnsOrChanges() {
        let agent = sampleAgent(machine: "vps")
        let request = AgentScreenRequest(agent)
        let direct = At(via: "vps", on: nil)
        let bridged = At(via: "mac", on: "vps")

        let offline = AgentScreenReading(request: request, route: nil, active: true)
        let reconnected = AgentScreenReading(request: request, route: direct, active: true)
        let failedOver = AgentScreenReading(request: request, route: bridged, active: true)
        let inactive = AgentScreenReading(request: request, route: direct, active: false)
        let exited = AgentScreenReading(request: nil, route: direct, active: true)

        #expect(!offline.shouldLoad)
        #expect(reconnected.shouldLoad)
        #expect(failedOver.shouldLoad)
        #expect(!inactive.shouldLoad)
        #expect(!exited.shouldLoad)
        #expect(offline != reconnected)
        #expect(reconnected != failedOver)
        #expect(reconnected != exited)
    }

    @Test func availabilityDisablesControlsWhileOfflineOrReachingAndPreservesCachedContent() {
        let agent = sampleAgent(machine: "vps")
        let lost = machineState(reached: .unreached(why: Explained("offline"), since: nil))
        let reaching = machineState(reached: .reaching)
        let reached = machineState(reached: .reached)

        let offlineState = AgentAvailability(agent: agent, machine: lost)
        let reachingState = AgentAvailability(agent: agent, machine: reaching)
        let onlineState = AgentAvailability(agent: agent, machine: reached)
        let unknownMachine = AgentAvailability(agent: agent, machine: nil)

        #expect(offlineState.hasAgent)
        #expect(!offlineState.isReached)
        #expect(!offlineState.canInteract)
        #expect(offlineState.showsWaitingContent)
        #expect(offlineState.staleFooter != nil)
        #expect(!offlineState.canRefreshLoad(hasRoute: false))

        #expect(reachingState.hasAgent)
        #expect(!reachingState.isReached)
        #expect(!reachingState.canInteract)
        #expect(reachingState.showsWaitingContent)

        #expect(onlineState.hasAgent)
        #expect(onlineState.isReached)
        #expect(onlineState.canInteract)
        #expect(onlineState.showsWaitingContent)
        #expect(onlineState.canRefreshLoad(hasRoute: true))

        #expect(!unknownMachine.isReached)
        #expect(!unknownMachine.canInteract)
    }

    @Test func availabilityClearsStateWhenAgentExits() {
        let agent = sampleAgent(machine: "vps")
        let reached = machineState(reached: .reached)

        let present = AgentAvailability(agent: agent, machine: reached)
        let exited = AgentAvailability(agent: nil, machine: reached)

        #expect(exited.shouldClearScreenState(after: present))
        #expect(!present.shouldClearScreenState(after: present))
        #expect(!exited.shouldClearScreenState(after: exited))
        #expect(!exited.hasAgent)
        #expect(!exited.canInteract)
        #expect(!exited.showsWaitingContent)
        #expect(exited.staleFooter == nil)
        #expect(!exited.canRefreshLoad(hasRoute: true))
    }
}
