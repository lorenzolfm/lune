import LunePhone
import SwiftUI

struct ProjectDot: View {
    let colour: Rgb

    var body: some View {
        Image(systemName: "circle.fill")
            .imageScale(.small)
            .foregroundStyle(Color(colour))
            .accessibilityHidden(true)
    }
}

struct ProjectLabel: View {
    let name: String
    let colour: Rgb

    var body: some View {
        Label {
            Text(name)
        } icon: {
            ProjectDot(colour: colour)
        }
    }
}
