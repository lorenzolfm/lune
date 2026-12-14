import LunePhone
import SwiftUI
import UIKit

struct TerminalFont {
    static let readable: CGFloat = 11
    static let largest: CGFloat = 44
    static let smallest: CGFloat = 2
    static let step: CGFloat = 2
    static let sideMax: UInt16 = terminalSideMax()

    private static let measured: CGFloat = 100
    private static let measuring = UIFont.monospacedSystemFont(ofSize: measured, weight: .regular)
    static let advance = ("M" as NSString).size(withAttributes: [.font: measuring]).width / measured
    static let leading = measuring.lineHeight / measured

    static func readable(for dynamicTypeSize: DynamicTypeSize) -> CGFloat {
        let traits = UITraitCollection(
            preferredContentSizeCategory: UIContentSizeCategory(dynamicTypeSize))
        let scaled = UIFontMetrics(forTextStyle: .body).scaledValue(
            for: readable, compatibleWith: traits)
        return max(scaled, smallest)
    }

    static func largest(for baseline: CGFloat) -> CGFloat {
        max(largest, baseline * 2)
    }

    static func cell(_ size: CGFloat) -> CGSize {
        CGSize(width: size * advance, height: size * leading)
    }

    static func clamped(_ size: CGFloat, upTo limit: CGFloat = largest) -> CGFloat {
        min(max(size, smallest), limit)
    }

    static func zoomedIn(from size: CGFloat, upTo limit: CGFloat = largest) -> CGFloat {
        clamped(size + step, upTo: limit)
    }

    static func zoomedOut(from size: CGFloat, upTo limit: CGFloat = largest) -> CGFloat {
        clamped(size - step, upTo: limit)
    }

    static func fitting(
        _ columns: UInt16, in width: CGFloat, upTo limit: CGFloat = largest
    ) -> CGFloat {
        let fit = width / (CGFloat(max(columns, 1)) * advance)
        return clamped(fit, upTo: limit)
    }

    static func cells(in bounds: CGSize, fontSize: CGFloat) -> TerminalSize? {
        guard bounds.width.isFinite, bounds.height.isFinite, fontSize.isFinite,
            bounds.width > 0, bounds.height > 0, fontSize > 0
        else {
            return nil
        }
        let cell = cell(fontSize)
        guard cell.width.isFinite, cell.height.isFinite, cell.width > 0, cell.height > 0 else {
            return nil
        }
        let limit = CGFloat(sideMax)
        let rawColumns = floor(bounds.width / cell.width)
        let rawRows = floor(bounds.height / cell.height)
        guard rawColumns >= 1, rawRows >= 1 else { return nil }
        let columns = UInt16(min(rawColumns, limit))
        let rows = UInt16(min(rawRows, limit))
        return try? TerminalSize(columns: columns, rows: rows)
    }
}
