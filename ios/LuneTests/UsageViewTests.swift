import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct UsageViewTests {
    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    @Test func progressClampsOverFullPermilleWhilePreservingRawFraction() {
        let zero = UsageProgress(permille: 0)
        #expect(zero.fraction == 0)
        #expect(zero.clampedFraction == 0)
        #expect(!zero.isAtLimit)

        let mid = UsageProgress(permille: 425)
        #expect(mid.fraction == 0.425)
        #expect(mid.clampedFraction == 0.425)
        #expect(!mid.isAtLimit)

        let belowLimit = UsageProgress(permille: 999)
        #expect(belowLimit.fraction == 0.999)
        #expect(belowLimit.clampedFraction == 0.999)
        #expect(!belowLimit.isAtLimit)

        let full = UsageProgress(permille: 1000)
        #expect(full.fraction == 1)
        #expect(full.clampedFraction == 1)
        #expect(full.isAtLimit)

        let over = UsageProgress(permille: 1250)
        #expect(over.fraction == 1.25)
        #expect(over.clampedFraction == 1)
        #expect(over.isAtLimit)

        let maxPermille = UsageProgress(permille: UInt16.max)
        #expect(maxPermille.fraction == Double(UInt16.max) / 1000)
        #expect(maxPermille.clampedFraction == 1)
        #expect(maxPermille.isAtLimit)
    }

    @Test func machineCoverageDistinguishesEmptyAllOnlinePartialOfflineAndAllOffline() {
        #expect(UsageMachineCoverage(machines: []) == .noMachines)
        #expect(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reached),
            ]) == .allOnline
        )
        #expect(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: offline),
            ]) == .partialOffline
        )
        #expect(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reaching),
            ]) == .partialOffline
        )
        #expect(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: offline),
                emptyMachine("linux", reached: .reaching),
            ]) == .allOffline
        )
    }

    @Test func subscriptionsEmptyStateDistinguishesZeroAllOnlinePartialOfflineAndAllOffline() {
        let zero = UsageEmptyState.subscriptions(UsageMachineCoverage(machines: []))
        let allOnline = UsageEmptyState.subscriptions(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reached),
            ])
        )
        let partialUnreached = UsageEmptyState.subscriptions(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: offline),
            ])
        )
        let partialReaching = UsageEmptyState.subscriptions(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reaching),
            ])
        )
        let allOffline = UsageEmptyState.subscriptions(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: offline),
                emptyMachine("linux", reached: .reaching),
            ])
        )

        #expect(zero == .subscriptions(.noMachines))
        #expect(allOnline == .subscriptions(.allOnline))
        for state in [zero, allOnline] {
            #expect(state.title == "No active usage windows")
            #expect(state.systemImage == "gauge.with.dots.needle.50percent")
            #expect(state.description == "Reported subscription usage windows will appear here.")
        }

        #expect(partialUnreached == .subscriptions(.partialOffline))
        #expect(partialReaching == .subscriptions(.partialOffline))
        #expect(partialUnreached.title == "Usage status incomplete")
        #expect(partialUnreached.systemImage == "wifi.exclamationmark")
        #expect(
            partialUnreached.description
                == "No active usage windows reported by online machines. Usage from offline machines will appear here when they reconnect."
        )

        #expect(allOffline == .subscriptions(.allOffline))
        #expect(allOffline.title == "Usage windows unavailable")
        #expect(allOffline.systemImage == "wifi.exclamationmark")
        #expect(allOffline.description == "Usage windows will appear here when machines reconnect.")
    }

    @Test func sessionCostsEmptyStateDistinguishesZeroAllOnlinePartialOfflineAndAllOffline() {
        let zero = UsageEmptyState.sessionCosts(UsageMachineCoverage(machines: []))
        let allOnline = UsageEmptyState.sessionCosts(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reached),
            ])
        )
        let partialUnreached = UsageEmptyState.sessionCosts(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: offline),
            ])
        )
        let partialReaching = UsageEmptyState.sessionCosts(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reaching),
            ])
        )
        let allOffline = UsageEmptyState.sessionCosts(
            UsageMachineCoverage(machines: [
                emptyMachine("mac", reached: offline),
                emptyMachine("linux", reached: .reaching),
            ])
        )

        #expect(zero == .sessionCosts(.noMachines))
        #expect(allOnline == .sessionCosts(.allOnline))
        for state in [zero, allOnline] {
            #expect(state.title == "No agents reported")
            #expect(state.systemImage == "bubble.left")
            #expect(state.description == "Reported session costs will appear here.")
        }

        #expect(partialUnreached == .sessionCosts(.partialOffline))
        #expect(partialReaching == .sessionCosts(.partialOffline))
        #expect(partialUnreached.title == "Session cost status incomplete")
        #expect(partialUnreached.systemImage == "wifi.exclamationmark")
        #expect(
            partialUnreached.description
                == "No agents reported by online machines. Session costs from offline machines will appear here when they reconnect."
        )

        #expect(allOffline == .sessionCosts(.allOffline))
        #expect(allOffline.title == "Session costs unavailable")
        #expect(allOffline.systemImage == "wifi.exclamationmark")
        #expect(allOffline.description == "Session costs will appear here when machines reconnect.")
    }

    @Test func costPresentationUsesFlowTitleWhenSetAndFallsBackToAgentName() {
        let titled = UsageCostPresentation(
            agent: sampleAgent(
                sessionCostMicroUsd: 1_250_000,
                name: "claude",
                flowTitle: "Ship usage view"
            )
        )
        #expect(titled.title == "Ship usage view")
        #expect(titled.subtitle == "Claude · lune › main · mac")
        #expect(titled.dollars == Decimal(1.25))

        let untitled = UsageCostPresentation(
            agent: sampleAgent(
                harness: nil,
                sessionCostMicroUsd: nil,
                name: "claude",
                flowTitle: nil,
                placed: nil
            )
        )
        #expect(untitled.title == "claude")
        #expect(untitled.subtitle == "mac")
    }

    @Test func costPresentationDistinguishesZeroFromUnreportedCost() {
        let free = UsageCostPresentation(agent: sampleAgent(sessionCostMicroUsd: 0))
        let unreported = UsageCostPresentation(agent: sampleAgent(sessionCostMicroUsd: nil))

        #expect(free.dollars == .zero)
        #expect(unreported.dollars == nil)
    }

    @Test func costPresentationDistinguishesParallelFlowAgentsWithSameName() {
        let first = UsageCostPresentation(
            agent: sampleAgent(pid: 42, name: "claude", flowTitle: "Fix usage typography")
        )
        let second = UsageCostPresentation(
            agent: sampleAgent(pid: 43, name: "claude", flowTitle: "Add flow title tests")
        )

        #expect(first.title == "Fix usage typography")
        #expect(second.title == "Add flow title tests")
        #expect(first != second)
    }
}
