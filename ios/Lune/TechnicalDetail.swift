import SwiftUI

struct TechnicalDetail: View {
    let detail: String
    let maxHeight: CGFloat?

    init(_ detail: String, maxHeight: CGFloat?) {
        if let maxHeight {
            precondition(maxHeight > 0, "maxHeight must be positive")
            precondition(maxHeight.isFinite, "maxHeight must be finite")
        }
        self.detail = detail
        self.maxHeight = maxHeight
    }

    var body: some View {
        if let maxHeight {
            ScrollView(.vertical) {
                text
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(maxHeight: maxHeight)
            .fixedSize(horizontal: false, vertical: true)
        } else {
            text
        }
    }

    private var text: some View {
        Text(detail)
            .font(Palette.Typography.monoLog)
            .foregroundStyle(Palette.mute)
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}
