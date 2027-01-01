import Testing

@MainActor
struct BrokenOnPurposeTests {
    @Test func thisTestFailsSoTheCheckTurnsRed() {
        let sum = 1 + 1
        #expect(sum == 3)
    }
}
