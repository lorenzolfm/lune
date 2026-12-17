import SwiftUI

struct AdaptiveRowHeader<Title: View, Trailing: View>: View {
    let alignment: VerticalAlignment
    let title: Title
    let trailing: Trailing

    init(
        alignment: VerticalAlignment = .firstTextBaseline,
        @ViewBuilder title: () -> Title,
        @ViewBuilder trailing: () -> Trailing
    ) {
        self.alignment = alignment
        self.title = title()
        self.trailing = trailing()
    }

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: alignment) {
                title
                Spacer()
                trailing
            }
            VStack(alignment: .leading, spacing: 2) {
                title
                trailing
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}
