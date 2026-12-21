import Testing

@testable import Lune

@MainActor
struct SupervisionGuardrailsTests {
    @Test func removeMachineSingleHostCopy() {
        let confirmation = DestructiveConfirmation.removeMachine(
            ["desktop"], removesLast: false, action: {})

        #expect(confirmation.title == "Remove desktop?")
        #expect(confirmation.actionTitle == "Remove machine")
        #expect(
            confirmation.message == "Lune will stop watching desktop. You can add it again later.")
    }

    @Test func removeMachineMultipleHostsCopy() {
        let confirmation = DestructiveConfirmation.removeMachine(
            ["desktop", "laptop"], removesLast: false, action: {})

        #expect(confirmation.title == "Remove 2 machines?")
        #expect(confirmation.actionTitle == "Remove 2 machines")
        #expect(
            confirmation.message
                == "Lune will stop watching desktop, laptop. You can add them again later.")
    }

    @Test func removeMachineLastHostWarnsAboutTabAndChatReset() {
        let confirmation = DestructiveConfirmation.removeMachine(
            ["desktop"], removesLast: true, action: {})

        #expect(confirmation.title == "Remove desktop?")
        #expect(confirmation.actionTitle == "Remove machine")
        #expect(
            confirmation.message
                == "Lune will stop watching desktop. Removing the last watched machine resets your tabs and clears chat history."
        )
    }

    @Test func removeMachineMultipleLastHostsWarnsAboutTabAndChatReset() {
        let confirmation = DestructiveConfirmation.removeMachine(
            ["desktop", "laptop"], removesLast: true, action: {})

        #expect(confirmation.title == "Remove 2 machines?")
        #expect(confirmation.actionTitle == "Remove 2 machines")
        #expect(
            confirmation.message
                == "Lune will stop watching desktop, laptop. Removing the last watched machine resets your tabs and clears chat history."
        )
    }

    @Test func removeMachineConfirmationInvokesAction() {
        var removed = false
        let confirmation = DestructiveConfirmation.removeMachine(
            ["desktop"], removesLast: false
        ) {
            removed = true
        }

        confirmation.action()
        #expect(removed)
    }

    @Test func worktreeBusyLabelPrioritizesClosingOverFlowBusy() {
        #expect(ProjectView.worktreeBusyLabel(closing: false, flowBusy: false) == nil)
        #expect(ProjectView.worktreeBusyLabel(closing: false, flowBusy: true) == "Updating…")
        #expect(ProjectView.worktreeBusyLabel(closing: true, flowBusy: false) == "Closing…")
        #expect(ProjectView.worktreeBusyLabel(closing: true, flowBusy: true) == "Closing…")
    }
}
