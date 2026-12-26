import LunePhone
import Testing

@testable import Lune

@MainActor
struct NewAgentDismissGuardTests {
    @Test func treatsEmptyAndWhitespaceOnlyInputsAsClean() {
        let empty = NewAgentDismissGuard()
        #expect(empty == .clean)
        #expect(!empty.blocksInteractiveDismiss)

        let whitespaceOnly = NewAgentDismissGuard(
            branch: "  \n",
            prompt: "\t  ",
            model: "   ",
            effort: " "
        )
        #expect(whitespaceOnly == .clean)
        #expect(!whitespaceOnly.blocksInteractiveDismiss)
    }

    @Test func detectsEveryDirtyFieldAndActiveDictationAsDraft() {
        let drafts: [NewAgentDismissGuard] = [
            NewAgentDismissGuard(branch: "fix-bug"),
            NewAgentDismissGuard(prompt: "Run tests"),
            NewAgentDismissGuard(model: "claude-sonnet-4-6"),
            NewAgentDismissGuard(effort: "high"),
            NewAgentDismissGuard(permissionMode: .supervised),
            NewAgentDismissGuard(isDictating: true),
        ]

        for state in drafts {
            #expect(state == .draft)
            #expect(state.blocksInteractiveDismiss)
        }
    }

    @Test func prioritizesLandedOverLaunchingOverDraft() {
        let launching = NewAgentDismissGuard(
            branch: "fix-bug",
            prompt: "Run tests",
            model: "claude-sonnet-4-6",
            effort: "high",
            permissionMode: .auto,
            isLocked: true
        )
        #expect(launching == .launching)
        #expect(launching.blocksInteractiveDismiss)

        let landed = NewAgentDismissGuard(
            branch: "fix-bug",
            prompt: "Run tests",
            model: "claude-sonnet-4-6",
            effort: "high",
            permissionMode: .auto,
            isDictating: true,
            isLocked: true,
            isLanded: true
        )
        #expect(landed == .landed)
        #expect(!landed.blocksInteractiveDismiss)
    }
}
