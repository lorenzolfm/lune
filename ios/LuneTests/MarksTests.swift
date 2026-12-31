import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct MarksTests {
    @Test func statusDotDefaultsToDecorativeAndKeepsSpokenStatus() {
        let tint = Palette.accent
        let decorative = StatusDot(tint: tint)
        #expect(decorative.tint == tint)
        #expect(decorative.status == nil)

        let spoken = StatusDot(tint: tint, status: "waiting")
        #expect(spoken.tint == tint)
        #expect(spoken.status == "waiting")
    }

    @Test func newBadgeUsesAccentPill() {
        guard case .pill(let pill) = BadgeMark(badge: .new) else {
            Issue.record("Expected a New pill")
            return
        }
        #expect(pill.text == "New")
        #expect(pill.hue == .accent)
    }

    @Test func busyBadgeUsesYellowPill() {
        guard case .pill(let pill) = BadgeMark(badge: .busy) else {
            Issue.record("Expected a Busy pill")
            return
        }
        #expect(pill.text == "Busy")
        #expect(pill.hue == .yellow)
    }

    @Test func waitingBadgeUsesOneCountForTextAndSpokenLabel() {
        guard case .waiting(let badge) = BadgeMark(badge: .waiting(count: 3)) else {
            Issue.record("Expected a waiting count")
            return
        }
        #expect(badge.text == "●3")
        #expect(badge.accessibilityLabel == "3 waiting")
    }

    @Test func pillShapeSquaresOffOnlyAtAccessibilitySizes() {
        let standard: [DynamicTypeSize] = [
            .xSmall, .small, .medium, .large, .xLarge, .xxLarge, .xxxLarge,
        ]
        let accessible: [DynamicTypeSize] = [
            .accessibility1, .accessibility2, .accessibility3, .accessibility4, .accessibility5,
        ]
        for size in standard {
            #expect(PillShape(for: size) == .capsule)
        }
        for size in accessible {
            #expect(PillShape(for: size) == .roundedRectangle)
        }
    }

    @Test func wrappedWorkBadgeChipFillsItsCornerOnlyAtAccessibilitySizes() throws {
        let standard = try wrappedChipCornerAlpha(at: .large)
        let accessible = try wrappedChipCornerAlpha(at: .accessibility5)
        #expect(standard == 0)
        #expect(accessible == 255)
    }

    private func wrappedChipCornerAlpha(at typeSize: DynamicTypeSize) throws -> UInt8 {
        let badge = WorkBadge(id: "label-0", text: "Waiting for GitHub review", tone: .label)
        let renderer = ImageRenderer(
            content: WorkBadgeChip(badge: badge).dynamicTypeSize(typeSize))
        renderer.proposedSize = ProposedViewSize(width: 100, height: nil)
        renderer.scale = 1
        let image = try #require(renderer.cgImage)
        let cornerInset = 3
        let bounds = CGRect(
            x: -cornerInset, y: -cornerInset, width: image.width, height: image.height)
        var alpha: UInt8 = 0
        try withUnsafeMutableBytes(of: &alpha) { pixel in
            let context = try #require(
                CGContext(
                    data: pixel.baseAddress, width: 1, height: 1, bitsPerComponent: 8,
                    bytesPerRow: 1, space: CGColorSpaceCreateDeviceGray(),
                    bitmapInfo: CGImageAlphaInfo.alphaOnly.rawValue))
            context.draw(image, in: bounds)
        }
        return alpha
    }
}
