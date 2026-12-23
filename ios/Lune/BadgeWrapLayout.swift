import SwiftUI

struct BadgeWrapLayout: Layout {
    let spacing: CGFloat

    init(spacing: CGFloat) {
        precondition(spacing >= 0, "badge wrap spacing must be non-negative")
        self.spacing = spacing
    }

    func sizeThatFits(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout ()
    ) -> CGSize {
        let arranged = arrange(subviews: subviews, proposedWidth: proposal.width)
        assert(arranged.size.width >= 0, "badge wrap width must be non-negative")
        assert(arranged.size.height >= 0, "badge wrap height must be non-negative")
        return arranged.size
    }

    func placeSubviews(
        in bounds: CGRect,
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout ()
    ) {
        let arranged = arrange(subviews: subviews, proposedWidth: bounds.width)
        assert(arranged.frames.count == subviews.count, "every badge must receive a frame")
        for (subview, frame) in zip(subviews, arranged.frames) {
            subview.place(
                at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                proposal: ProposedViewSize(frame.size)
            )
        }
    }

    private func arrange(
        subviews: Subviews,
        proposedWidth: CGFloat?
    ) -> (frames: [CGRect], size: CGSize) {
        let maxWidth = proposedWidth ?? .infinity
        let itemProposal = ProposedViewSize(width: proposedWidth, height: nil)
        var frames: [CGRect] = []
        frames.reserveCapacity(subviews.count)
        var lineWidth: CGFloat = 0
        var lineHeight: CGFloat = 0
        var totalHeight: CGFloat = 0
        var maxLineWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(itemProposal)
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
