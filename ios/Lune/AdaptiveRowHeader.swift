import SwiftUI

struct AdaptiveRowHeader<Title: View, Trailing: View>: View {
    enum TrailingWidth {
        case compact
        case flexible
    }

    let alignment: VerticalAlignment
    let trailingWidth: TrailingWidth
    let title: Title
    let trailing: Trailing
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    init(
        alignment: VerticalAlignment = .firstTextBaseline,
        trailingWidth: TrailingWidth = .compact,
        @ViewBuilder title: () -> Title,
        @ViewBuilder trailing: () -> Trailing
    ) {
        self.alignment = alignment
        self.trailingWidth = trailingWidth
        self.title = title()
        self.trailing = trailing()
    }

    var body: some View {
        if dynamicTypeSize.isAccessibilitySize {
            stacked
        } else {
            HStack(alignment: alignment, spacing: Palette.Spacing.inline) {
                title
                    .frame(maxWidth: .infinity, alignment: .leading)
                trailing
                    .layoutPriority(trailingWidth == .compact ? 1 : 0)
            }
        }
    }

    private var stacked: some View {
        VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
            title
            trailing
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct AdaptiveStack<Content: View>: View {
    let alignment: VerticalAlignment
    let spacing: CGFloat?
    let content: Content
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    init(
        alignment: VerticalAlignment = .center,
        spacing: CGFloat? = nil,
        @ViewBuilder content: () -> Content
    ) {
        self.alignment = alignment
        self.spacing = spacing
        self.content = content()
    }

    var body: some View {
        let layout =
            dynamicTypeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: Palette.Spacing.rowStack))
            : AnyLayout(HStackLayout(alignment: alignment, spacing: spacing))
        layout { content }
    }
}
