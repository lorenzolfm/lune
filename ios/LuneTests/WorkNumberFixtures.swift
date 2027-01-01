import LunePhone

nonisolated func sampleIssueNumber(_ raw: UInt32) -> IssueNumber {
    guard let number = issueNumberFromRaw(raw: raw) else {
        preconditionFailure("an issue number is never zero")
    }
    return number
}

nonisolated func samplePullNumber(_ raw: UInt32) -> PullNumber {
    guard let number = pullNumberFromRaw(raw: raw) else {
        preconditionFailure("a pull request number is never zero")
    }
    return number
}
