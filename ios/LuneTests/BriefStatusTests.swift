import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct BriefStatusTests {
    private func sampleBrief() throws -> LoadedBrief {
        try #require(
            LoadedBrief(
                TalkBrief(
                    session: "s1", briefedAt: nil, brief: "All quiet", preparing: false, error: nil)
            ))
    }

    @Test func initialBriefStatusStartsLoadingOnlyWhenTalkPollKeyIsActive() {
        #expect(BriefStatus.initial(for: .inactive) == .empty)
        #expect(
            BriefStatus.initial(for: .active(machine: "mac", epoch: 1, retryCount: 0))
                == .loading(existing: nil, request: .fetch, machine: "mac")
        )
    }

    @Test func startingABriefFetchEntersLoadingOnlyFromEmptyOrStaleMachineLoading() throws {
        let brief = try sampleBrief()

        let fromEmpty = BriefStatus.empty.startingFetch(for: "mac")
        #expect(fromEmpty == .loading(existing: nil, request: .fetch, machine: "mac"))
        #expect(fromEmpty.disconnected == .empty)

        let staleFetch = BriefStatus.loading(existing: brief, request: .fetch, machine: "mac")
        #expect(
            staleFetch.startingFetch(for: "linux")
                == .loading(existing: nil, request: .fetch, machine: "linux")
        )

        let staleRetry = BriefStatus.loading(
            existing: brief, request: .retryFailed, machine: "mac")
        #expect(
            staleRetry.startingFetch(for: "linux")
                == .loading(existing: nil, request: .fetch, machine: "linux")
        )

        let stable: [BriefStatus] = [
            .loading(existing: nil, request: .fetch, machine: "mac"),
            .loading(existing: brief, request: .retryFailed, machine: "mac"),
            .preparing(existing: nil),
            .preparing(existing: brief),
            .ready(brief),
            .failed(existing: nil, message: "connection lost"),
            .failed(existing: brief, message: "timeout", retry: .retryFailed),
        ]
        for status in stable {
            #expect(status.startingFetch(for: "mac") == status)
        }
    }

    @Test func startingABriefPollConsumesMatchingRetryFailedOnly() throws {
        let brief = try sampleBrief()

        let matching = BriefStatus.loading(
            existing: brief, request: .retryFailed, machine: "mac"
        ).startingPoll(for: "mac")
        #expect(matching.status == .preparing(existing: brief))
        #expect(matching.request == .retryFailed)

        let mismatched = BriefStatus.loading(
            existing: brief, request: .retryFailed, machine: "mac"
        ).startingPoll(for: "linux")
        #expect(mismatched.status == .loading(existing: nil, request: .fetch, machine: "linux"))
        #expect(mismatched.request == .fetch)

        let fromEmpty = BriefStatus.empty.startingPoll(for: "mac")
        #expect(fromEmpty.status == .loading(existing: nil, request: .fetch, machine: "mac"))
        #expect(fromEmpty.request == .fetch)

        let fromFailed = BriefStatus.failed(
            existing: brief, message: "timeout", retry: .retryFailed
        ).startingPoll(for: "mac")
        #expect(
            fromFailed.status
                == .failed(existing: brief, message: "timeout", retry: .retryFailed)
        )
        #expect(fromFailed.request == .fetch)
    }

    @Test func retryingABriefTransitionsOnlyFailedStatusesAndPreservesRetryKind() throws {
        let brief = try sampleBrief()

        let failedFetch = BriefStatus.failed(existing: nil, message: "connection lost")
        #expect(
            failedFetch.retrying(for: "mac")
                == .loading(existing: nil, request: .fetch, machine: "mac")
        )

        let failedDaemon = BriefStatus.failed(
            existing: brief, message: "timeout", retry: .retryFailed)
        #expect(
            failedDaemon.retrying(for: "mac")
                == .loading(existing: brief, request: .retryFailed, machine: "mac")
        )
        #expect(failedDaemon.retrying(for: "mac")?.disconnected == .ready(brief))

        let nonFailed: [BriefStatus] = [
            .empty,
            .loading(existing: nil, request: .fetch, machine: "mac"),
            .preparing(existing: brief),
            .ready(brief),
        ]
        for status in nonFailed {
            #expect(status.retrying(for: "mac") == nil)
        }
    }
}
