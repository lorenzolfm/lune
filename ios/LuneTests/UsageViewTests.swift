import LunePhone
import Testing

@testable import Lune

@MainActor
struct UsageViewTests {
    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    @Test func progressClampsOverFullPermilleWhilePreservingRawFraction() {
        #expect(UsageProgress.fraction(forPermille: 0) == 0)
        #expect(UsageProgress.clampedFraction(forPermille: 0) == 0)

        #expect(UsageProgress.fraction(forPermille: 425) == 0.425)
        #expect(UsageProgress.clampedFraction(forPermille: 425) == 0.425)

        #expect(UsageProgress.fraction(forPermille: 1000) == 1)
        #expect(UsageProgress.clampedFraction(forPermille: 1000) == 1)

        #expect(UsageProgress.fraction(forPermille: 1250) == 1.25)
        #expect(UsageProgress.clampedFraction(forPermille: 1250) == 1)

        #expect(UsageProgress.fraction(forPermille: UInt16.max) == Double(UInt16.max) / 1000)
        #expect(UsageProgress.clampedFraction(forPermille: UInt16.max) == 1)
    }

    @Test func subscriptionsEmptyStateDistinguishesZeroAllOnlinePartialOfflineAndAllOffline() {
        let zero = UsageEmptyState.subscriptions(machines: [])
        let allOnline = UsageEmptyState.subscriptions(machines: [
            emptyMachine("mac", reached: .reached),
            emptyMachine("linux", reached: .reached),
        ])
        let partialUnreached = UsageEmptyState.subscriptions(machines: [
            emptyMachine("mac", reached: .reached),
            emptyMachine("linux", reached: offline),
        ])
        let partialReaching = UsageEmptyState.subscriptions(machines: [
            emptyMachine("mac", reached: .reached),
            emptyMachine("linux", reached: .reaching),
        ])
        let allOffline = UsageEmptyState.subscriptions(machines: [
            emptyMachine("mac", reached: offline),
            emptyMachine("linux", reached: .reaching),
        ])

        #expect(zero == allOnline)
        #expect(
            allOnline
                == UsageEmptyState(
                    title: "No active usage windows",
                    systemImage: "gauge.with.dots.needle.50percent",
                    description: "Reported subscription usage windows will appear here."
                )
        )
        #expect(partialUnreached == partialReaching)
        #expect(
            partialUnreached
                == UsageEmptyState(
                    title: "Usage status incomplete",
                    systemImage: "wifi.exclamationmark",
                    description:
                        "No active usage windows reported by online machines. Usage from offline machines will appear here when they reconnect."
                )
        )
        #expect(
            allOffline
                == UsageEmptyState(
                    title: "Usage windows unavailable",
                    systemImage: "wifi.exclamationmark",
                    description: "Usage windows will appear here when machines reconnect."
                )
        )
    }

    @Test func sessionCostsEmptyStateDistinguishesZeroAllOnlinePartialOfflineAndAllOffline() {
        let zero = UsageEmptyState.sessionCosts(machines: [])
        let allOnline = UsageEmptyState.sessionCosts(machines: [
            emptyMachine("mac", reached: .reached),
            emptyMachine("linux", reached: .reached),
        ])
        let partialUnreached = UsageEmptyState.sessionCosts(machines: [
            emptyMachine("mac", reached: .reached),
            emptyMachine("linux", reached: offline),
        ])
        let partialReaching = UsageEmptyState.sessionCosts(machines: [
            emptyMachine("mac", reached: .reached),
            emptyMachine("linux", reached: .reaching),
        ])
        let allOffline = UsageEmptyState.sessionCosts(machines: [
            emptyMachine("mac", reached: offline),
            emptyMachine("linux", reached: .reaching),
        ])

        #expect(zero == allOnline)
        #expect(
            allOnline
                == UsageEmptyState(
                    title: "No agents reported",
                    systemImage: "bubble.left",
                    description: "Reported session costs will appear here."
                )
        )
        #expect(partialUnreached == partialReaching)
        #expect(
            partialUnreached
                == UsageEmptyState(
                    title: "Session cost status incomplete",
                    systemImage: "wifi.exclamationmark",
                    description:
                        "No agents reported by online machines. Session costs from offline machines will appear here when they reconnect."
                )
        )
        #expect(
            allOffline
                == UsageEmptyState(
                    title: "Session costs unavailable",
                    systemImage: "wifi.exclamationmark",
                    description: "Session costs will appear here when machines reconnect."
                )
        )
    }
}
