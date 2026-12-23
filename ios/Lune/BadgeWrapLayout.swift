import LunePhone
import SwiftUI

enum WorkBadgeTone {
    case conflict
    case draft
    case label

    var foreground: Color {
        switch self {
        case .conflict: Palette.red
        case .draft: Palette.yellow
        case .label: Palette.textOnLifted
        }
    }

    var background: Color {
        switch self {
        case .conflict: Palette.red.opacity(0.16)
        case .draft: Palette.yellow.opacity(0.16)
        case .label: Palette.lifted
        }
    }
}

struct WorkBadge: Identifiable {
    let id: String
    let text: String
    let tone: WorkBadgeTone
}

extension Issue {
    var badges: [WorkBadge] {
        labels.enumerated().map { index, label in
            WorkBadge(id: "label-\(index)-\(label)", text: label, tone: .label)
        }
    }
}

extension LunePhone.Pull {
    var badges: [WorkBadge] {
        var result: [WorkBadge] = []
        if mergeability == .conflicting {
            result.append(WorkBadge(id: "conflict", text: "conflicts", tone: .conflict))
        }
        if draft {
            result.append(WorkBadge(id: "draft", text: "draft", tone: .draft))
        }
        return result
    }
}

struct BadgeWrapLayout: Layout {
    struct Cache {
        var proposedWidth: CGFloat?
        var frames: [CGRect] = []
        var size: CGSize = .zero
        var valid = false
    }

    let spacing: CGFloat

    init(spacing: CGFloat) {
        precondition(spacing >= 0, "badge wrap spacing must be non-negative")
        self.spacing = spacing
    }

    func makeCache(subviews: Subviews) -> Cache {
        Cache()
    }

    func updateCache(_ cache: inout Cache, subviews: Subviews) {
        cache = Cache()
    }

    func sizeThatFits(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout Cache
    ) -> CGSize {
        let arranged = arranged(
            count: subviews.count,
            proposedWidth: proposal.width,
            cache: &cache
        ) { index, itemProposal in
            subviews[index].sizeThatFits(itemProposal)
        }
        assert(arranged.size.width >= 0, "badge wrap width must be non-negative")
        assert(arranged.size.height >= 0, "badge wrap height must be non-negative")
        return arranged.size
    }

    func placeSubviews(
        in bounds: CGRect,
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout Cache
    ) {
        let arranged = arranged(
            count: subviews.count,
            proposedWidth: bounds.width,
            cache: &cache
        ) { index, itemProposal in
            subviews[index].sizeThatFits(itemProposal)
        }
        assert(arranged.frames.count == subviews.count, "every badge must receive a frame")
        for (subview, frame) in zip(subviews, arranged.frames) {
            subview.place(
                at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                proposal: ProposedViewSize(frame.size)
            )
        }
    }

    func arranged(
        count: Int,
        proposedWidth: CGFloat?,
        cache: inout Cache,
        measure: (Int, ProposedViewSize) -> CGSize
    ) -> (frames: [CGRect], size: CGSize) {
        let widthMatches =
            cache.proposedWidth == proposedWidth
            || (proposedWidth != nil && cache.size.width == proposedWidth)
        if cache.valid, cache.frames.count == count, widthMatches {
            return (cache.frames, cache.size)
        }
        let result = arrange(count: count, proposedWidth: proposedWidth, measure: measure)
        cache.proposedWidth = proposedWidth
        cache.frames = result.frames
        cache.size = result.size
        cache.valid = true
        return result
    }

    private func arrange(
        count: Int,
        proposedWidth: CGFloat?,
        measure: (Int, ProposedViewSize) -> CGSize
    ) -> (frames: [CGRect], size: CGSize) {
        let maxWidth = proposedWidth ?? .infinity
        let itemProposal = ProposedViewSize(width: proposedWidth, height: nil)
        var frames: [CGRect] = []
        frames.reserveCapacity(count)
        var lineWidth: CGFloat = 0
        var lineHeight: CGFloat = 0
        var totalHeight: CGFloat = 0
        var maxLineWidth: CGFloat = 0

        for index in 0..<count {
            let size = measure(index, itemProposal)
            if lineWidth > 0, lineWidth + spacing + size.width > maxWidth {
                totalHeight += lineHeight + spacing
                maxLineWidth = max(maxLineWidth, lineWidth)
                lineWidth = 0
                lineHeight = 0
            }
            let originX = lineWidth == 0 ? 0 : lineWidth + spacing
            frames.append(CGRect(origin: CGPoint(x: originX, y: totalHeight), size: size))
            lineWidth = originX + size.width
            lineHeight = max(lineHeight, size.height)
        }
        maxLineWidth = max(maxLineWidth, lineWidth)
        totalHeight += lineHeight
        let width = proposedWidth.map { min(maxLineWidth, $0) } ?? maxLineWidth
        return (frames, CGSize(width: max(0, width), height: max(0, totalHeight)))
    }
}
