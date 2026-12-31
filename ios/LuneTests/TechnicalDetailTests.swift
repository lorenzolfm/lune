import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct TechnicalDetailTests {
    private let maxHeight = OfflineHostBanner.detailMaxHeight

    @Test func shortDetailTakesOnlyItsOwnHeight() {
        let short = lines(1)
        let height = fittedHeight(short, maxHeight: maxHeight)

        #expect(height > 0)
        #expect(height < maxHeight)
        #expect(height == fittedHeight(short, maxHeight: nil))
    }

    @Test func longDetailStopsAtTheCapOnlyWhenOneIsSet() {
        let long = lines(60)

        #expect(fittedHeight(long, maxHeight: maxHeight) == maxHeight)
        #expect(fittedHeight(long, maxHeight: nil) > maxHeight)
    }

    private func lines(_ count: Int) -> String {
        (1...count).map { "line \($0)" }.joined(separator: "\n")
    }

    private func fittedHeight(_ detail: String, maxHeight: CGFloat?) -> CGFloat {
        UIHostingController(rootView: TechnicalDetail(detail, maxHeight: maxHeight))
            .sizeThatFits(in: CGSize(width: 320, height: 2_000)).height
    }
}
