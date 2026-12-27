import LunePhone
import Testing

@testable import Lune

@MainActor
private func dismissGuard(
    branch: String = "",
    prompt: String = "",
    isDictating: Bool = false,
    isLocked: Bool = false,
    isLanded: Bool = false,
    choose: (inout NewAgentLaunchChoices) -> Void = { _ in }
) -> NewAgentDismissGuard {
    var choices = NewAgentLaunchChoices()
    choose(&choices)
    let launch = NewAgentLaunchState(
        machine: "vps",
        reach: .reached,
        branch: branch,
        prompt: prompt,
        isLocked: isLocked,
        isLanded: isLanded
    )
    return NewAgentDismissGuard(launch, choices: choices, isDictating: isDictating)
}

@MainActor
struct NewAgentDismissGuardTests {
    @Test func anEmptyOrBlankFormIsClean() {
        #expect(dismissGuard() == .clean)
        #expect(dismissGuard(branch: "  \n", prompt: "\t  ") { $0.model = "   " } == .clean)
    }

    @Test func eachFilledFieldAndActiveDictationIsADraft() {
        #expect(dismissGuard(branch: "fix-bug") == .draft)
        #expect(dismissGuard(prompt: "Run tests") == .draft)
        #expect(dismissGuard(isDictating: true) == .draft)
        #expect(dismissGuard { $0.model = "claude-sonnet-4-6" } == .draft)
        #expect(dismissGuard { $0.effort = "high" } == .draft)
        #expect(dismissGuard { $0.permissionMode = .supervised } == .draft)
    }

    @Test func landedOutranksLaunchingWhichOutranksADraft() {
        #expect(
            dismissGuard(branch: "fix-bug", prompt: "Run tests", isLocked: true) == .launching)
        #expect(
            dismissGuard(
                branch: "fix-bug", prompt: "Run tests", isDictating: true, isLocked: true,
                isLanded: true) == .landed)
    }

    @Test func aCleanOrLandedFormClosesAtOnceByButtonOrSwipe() {
        for state in [NewAgentDismissGuard.clean, .landed] {
            var dismissals = 0
            let confirmation = DestructiveConfirmation.closingNewAgent(
                state, dismiss: { dismissals += 1 })

            #expect(confirmation == nil)
            #expect(dismissals == 1)
            #expect(!state.blocksInteractiveDismiss)
        }
    }

    @Test func aDraftOrALaunchClosesOnlyOnceConfirmed() throws {
        let questions: [(NewAgentDismissGuard, String)] = [
            (.draft, "Discard new agent draft?"),
            (.launching, "Close while starting agent?"),
        ]
        for (state, title) in questions {
            var dismissals = 0
            let pending = DestructiveConfirmation.closingNewAgent(
                state, dismiss: { dismissals += 1 })
            let confirmation = try #require(pending)

            #expect(confirmation.title == title)
            #expect(state.blocksInteractiveDismiss)
            #expect(dismissals == 0)

            confirmation.action()
            #expect(dismissals == 1)
        }
    }

    @Test func onlyChosenOptionsAreLaunched() {
        var choices = NewAgentLaunchChoices()
        #expect(choices.launchOptions == nil)

        choices.model = "  "
        #expect(choices.launchOptions == nil)

        choices.model = " claude-sonnet-4-6 "
        #expect(
            choices.launchOptions
                == LaunchOptions(model: "claude-sonnet-4-6", effort: nil, permissionMode: nil))

        choices.model = ""
        choices.effort = "high"
        choices.permissionMode = .auto
        #expect(
            choices.launchOptions
                == LaunchOptions(model: nil, effort: "high", permissionMode: .auto))
    }
}
