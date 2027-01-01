import LunePhone
import SwiftUI
import UIKit

struct TerminalTextSize: Equatable {
    private enum Kind: Equatable {
        case automatic
        case manual(CGFloat)
    }

    private let kind: Kind

    static let automatic = TerminalTextSize(kind: .automatic)

    var isAutomatic: Bool {
        if case .automatic = kind { true } else { false }
    }

    fileprivate var manualPoints: CGFloat? {
        if case .manual(let points) = kind { points } else { nil }
    }

    fileprivate static func manual(_ points: CGFloat) -> TerminalTextSize {
        precondition(points.isFinite, "manual terminal font size must be finite")
        precondition(points >= TerminalFont.smallest, "manual terminal font size below minimum")
        return TerminalTextSize(kind: .manual(points))
    }
}

struct TerminalFont: Equatable {
    static let readableBase: CGFloat = 11
    static let largestMin: CGFloat = 44
    static let smallest: CGFloat = 2
    static let step: CGFloat = 2
    static let sideMax: UInt16 = terminalSideMax()

    private static let measured: CGFloat = 100
    private static let measuring = UIFont.monospacedSystemFont(ofSize: measured, weight: .regular)
    private static let snapTolerance: CGFloat = 0.001
    private static let fitTolerance: CGFloat = 0.5
    static let advance = ("M" as NSString).size(withAttributes: [.font: measuring]).width / measured
    static let leading = measuring.lineHeight / measured

    let readable: CGFloat
    let largest: CGFloat

    init(dynamicTypeSize: DynamicTypeSize) {
        let traits = UITraitCollection(
            preferredContentSizeCategory: UIContentSizeCategory(dynamicTypeSize))
        let scaled = UIFontMetrics(forTextStyle: .body).scaledValue(
            for: TerminalFont.readableBase, compatibleWith: traits)
        precondition(scaled.isFinite, "scaled readable terminal font size must be finite")
        let baseline = max(scaled, TerminalFont.smallest)
        let upper = max(TerminalFont.largestMin, baseline * 2)
        precondition(baseline >= TerminalFont.smallest, "readable terminal font size below minimum")
        precondition(upper >= baseline, "largest terminal font size below readable baseline")
        self.readable = baseline
        self.largest = upper
    }

    func points(for textSize: TerminalTextSize) -> CGFloat {
        clamped(textSize.manualPoints ?? readable)
    }

    func shownPoints(for textSize: TerminalTextSize, magnification: CGFloat) -> CGFloat {
        let base = points(for: textSize)
        guard magnification.isFinite, magnification > 0 else { return base }
        return clamped(base * magnification)
    }

    func pinchLayout(
        for textSize: TerminalTextSize, magnification: CGFloat
    ) -> (scale: CGFloat, cell: CGSize) {
        let shown = shownPoints(for: textSize, magnification: magnification)
        let scale = shown / points(for: textSize)
        assert(scale.isFinite)
        assert(scale > 0)
        return (scale, TerminalFont.cell(shown))
    }

    func canZoomIn(from textSize: TerminalTextSize) -> Bool {
        points(for: textSize) < largest
    }

    func canZoomOut(from textSize: TerminalTextSize) -> Bool {
        points(for: textSize) > TerminalFont.smallest
    }

    func zoomedIn(from textSize: TerminalTextSize) -> TerminalTextSize {
        let target = clamped(points(for: textSize) + TerminalFont.step)
        return stepped(to: target)
    }

    func zoomedOut(from textSize: TerminalTextSize) -> TerminalTextSize {
        let target = clamped(points(for: textSize) - TerminalFont.step)
        return stepped(to: target)
    }

    func pinched(from textSize: TerminalTextSize, by magnification: CGFloat) -> TerminalTextSize {
        guard magnification.isFinite, magnification > 0 else { return textSize }
        let target = clamped(points(for: textSize) * magnification)
        return stepped(to: target)
    }

    func toggledFit(
        from textSize: TerminalTextSize,
        columns: UInt16,
        in width: CGFloat,
        holdingSize: Bool
    ) -> TerminalTextSize {
        if holdingSize {
            return .automatic
        }
        guard let fit = fitting(columns, in: width) else {
            return textSize
        }
        if abs(points(for: textSize) - fit) < TerminalFont.fitTolerance {
            return .automatic
        }
        return stepped(to: fit)
    }

    func fitting(_ columns: UInt16, in width: CGFloat) -> CGFloat? {
        guard width.isFinite, width > 0 else { return nil }
        precondition(TerminalFont.advance.isFinite, "font advance must be finite")
        precondition(TerminalFont.advance > 0, "font advance must be positive")
        let fit = width / (CGFloat(max(columns, 1)) * TerminalFont.advance)
        return clamped(fit)
    }

    private func stepped(to target: CGFloat) -> TerminalTextSize {
        if abs(target - readable) < TerminalFont.snapTolerance {
            return .automatic
        }
        return .manual(target)
    }

    private func clamped(_ size: CGFloat) -> CGFloat {
        precondition(largest.isFinite, "font size limit must be finite")
        precondition(largest >= TerminalFont.smallest, "font size limit below minimum")
        guard !size.isNaN else { return readable }
        let result = min(max(size, TerminalFont.smallest), largest)
        assert(result.isFinite, "clamped font size must be finite")
        assert(result >= TerminalFont.smallest, "clamped font size below minimum")
        assert(result <= largest, "clamped font size above maximum")
        return result
    }

    static func cell(_ size: CGFloat) -> CGSize {
        precondition(size.isFinite, "cell font size must be finite")
        precondition(size > 0, "cell font size must be positive")
        precondition(advance.isFinite, "font advance must be finite")
        precondition(advance > 0, "font advance must be positive")
        precondition(leading.isFinite, "font leading must be finite")
        precondition(leading > 0, "font leading must be positive")
        return CGSize(width: size * advance, height: size * leading)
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
        precondition(sideMax >= 1, "terminal sideMax must be at least 1")
        let limit = CGFloat(sideMax)
        let rawColumns = floor(bounds.width / cell.width)
        let rawRows = floor(bounds.height / cell.height)
        guard rawColumns >= 1, rawRows >= 1 else { return nil }
        let columns = UInt16(min(rawColumns, limit))
        let rows = UInt16(min(rawRows, limit))
        assert(columns >= 1, "terminal columns must be at least 1")
        assert(columns <= sideMax, "terminal columns exceed sideMax")
        assert(rows >= 1, "terminal rows must be at least 1")
        assert(rows <= sideMax, "terminal rows exceed sideMax")
        let size = try? TerminalSize(columns: columns, rows: rows)
        assert(size != nil, "bounded terminal size should construct")
        return size
    }
}
