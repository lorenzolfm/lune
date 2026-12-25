import Testing

@testable import Lune

@MainActor
struct SupervisionGuardrailsTests {
    @Test func machineRemovalRejectsEmptyAndUnwatchedHosts() {
        #expect(MachineRemoval(removing: [], from: ["desktop"]) == nil)
        #expect(MachineRemoval(removing: ["ghost"], from: ["desktop"]) == nil)
        #expect(MachineRemoval(removing: ["desktop"], from: []) == nil)
    }

    @Test func machineRemovalDeduplicatesAndFiltersAgainstWatchedHosts() throws {
        let removal = try #require(
            MachineRemoval(
                removing: ["ghost", "desktop", "desktop", "laptop"],
                from: ["desktop", "laptop", "server"]
            ))

        #expect(removal.targets == .multiple(first: "desktop", second: "laptop", rest: []))
        #expect(removal.targets.hosts == ["desktop", "laptop"])
        #expect(removal.targets.count == 2)
        #expect(!removal.removesLast)
    }

    @Test func machineRemovalCollapsesDuplicateSoleHostIntoSingleLastRemoval() throws {
        let removal = try #require(
            MachineRemoval(removing: ["desktop", "desktop"], from: ["desktop"]))

        #expect(removal.targets == .single("desktop"))
        #expect(removal.targets.hosts == ["desktop"])
        #expect(removal.targets.count == 1)
        #expect(removal.removesLast)
    }

    @Test func removeMachineSingleHostCopy() throws {
        let removal = try #require(
            MachineRemoval(removing: ["desktop"], from: ["desktop", "laptop"]))
        let confirmation = DestructiveConfirmation.removeMachine(removal, action: {})

        #expect(confirmation.title == "Remove desktop?")
        #expect(confirmation.actionTitle == "Remove machine")
        #expect(
            confirmation.message == "Lune will stop watching desktop. You can add it again later.")
    }

    @Test func removeMachineMultipleHostsCopy() throws {
        let removal = try #require(
            MachineRemoval(removing: ["desktop", "laptop"], from: ["desktop", "laptop", "server"]))
        let confirmation = DestructiveConfirmation.removeMachine(removal, action: {})

        #expect(confirmation.title == "Remove 2 machines?")
        #expect(confirmation.actionTitle == "Remove 2 machines")
        #expect(
            confirmation.message
                == "Lune will stop watching desktop, laptop. You can add them again later.")
    }

    @Test func removeMachineLastHostWarnsAboutTabAndChatReset() throws {
        let removal = try #require(MachineRemoval(removing: ["desktop"], from: ["desktop"]))
        let confirmation = DestructiveConfirmation.removeMachine(removal, action: {})

        #expect(confirmation.title == "Remove desktop?")
        #expect(confirmation.actionTitle == "Remove machine")
        #expect(
            confirmation.message
                == "Lune will stop watching desktop. Removing the last watched machine resets your tabs and clears chat history."
        )
    }

    @Test func removeMachineMultipleLastHostsWarnsAboutTabAndChatReset() throws {
        let removal = try #require(
            MachineRemoval(removing: ["desktop", "laptop"], from: ["desktop", "laptop"]))
        let confirmation = DestructiveConfirmation.removeMachine(removal, action: {})

        #expect(confirmation.title == "Remove 2 machines?")
        #expect(confirmation.actionTitle == "Remove 2 machines")
        #expect(
            confirmation.message
                == "Lune will stop watching desktop, laptop. Removing the last watched machine resets your tabs and clears chat history."
        )
    }

    @Test func removeMachineConfirmationInvokesAction() throws {
        let removal = try #require(
            MachineRemoval(removing: ["desktop"], from: ["desktop", "laptop"]))
        var removed = false
        let confirmation = DestructiveConfirmation.removeMachine(removal) {
            removed = true
        }

        confirmation.action()
        #expect(removed)
    }

    @Test func worktreeBusyPrioritizesClosingOverFlowBusy() {
        #expect(ProjectView.worktreeBusy(closing: false, flowBusy: false) == nil)
        #expect(ProjectView.worktreeBusy(closing: false, flowBusy: true) == .updatingFlow)
        #expect(ProjectView.worktreeBusy(closing: true, flowBusy: false) == .closing)
        #expect(ProjectView.worktreeBusy(closing: true, flowBusy: true) == .closing)
        #expect(WorktreeBusy.updatingFlow.label == "Updating…")
        #expect(WorktreeBusy.closing.label == "Closing…")
    }

    @Test func closingNewAgentDismissesCleanAndLandedImmediately() {
        for state in [NewAgentDismissGuard.clean, .landed] {
            var events: [String] = []
            let confirmation = DestructiveConfirmation.closingNewAgent(
                state,
                cancel: { events.append("cancel") },
                dismiss: { events.append("dismiss") }
            )

            #expect(confirmation == nil)
            #expect(events == ["dismiss"])
        }
    }

    @Test func closingNewAgentDraftRequiresDiscardConfirmationBeforeDismissing() throws {
        var events: [String] = []
        let pending = DestructiveConfirmation.closingNewAgent(
            .draft,
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") }
        )
        let confirmation = try #require(pending)
        let expected = DestructiveConfirmation.discardNewAgentDraft(action: {})

        #expect(events.isEmpty)
        #expect(confirmation.title == expected.title)
        #expect(confirmation.actionTitle == expected.actionTitle)
        #expect(confirmation.message == expected.message)

        confirmation.action()
        #expect(events == ["cancel", "dismiss"])
    }

    @Test func closingNewAgentLaunchingRequiresCloseConfirmationBeforeDismissing() throws {
        var events: [String] = []
        let pending = DestructiveConfirmation.closingNewAgent(
            .launching,
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") }
        )
        let confirmation = try #require(pending)
        let expected = DestructiveConfirmation.closeLaunchingAgent(action: {})

        #expect(events.isEmpty)
        #expect(confirmation.title == expected.title)
        #expect(confirmation.actionTitle == expected.actionTitle)
        #expect(confirmation.message == expected.message)
        #expect(confirmation.message.contains("handoff"))

        confirmation.action()
        #expect(events == ["cancel", "dismiss"])
    }
}
