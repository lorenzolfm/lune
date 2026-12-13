import LunePhone
import SwiftUI

enum Palette {
    private static let moon = moonlight()
    static let ink = Color(moon.ink)
    static let text = Color(moon.text)
    static let surface = Color(moon.surface)
    static let lifted = Color(moon.lifted)
    static let red = Color(moon.red)
    static let green = Color(moon.green)
    static let yellow = Color(moon.yellow)
    static let mute = Color(moon.mute)
    static let accent = Color(moon.accent)

    static func flow(_ state: FlowState) -> Color {
        Color(flowHue(state: state))
    }

    static func status(waits: Bool) -> Color {
        waits ? accent : mute
    }
}

struct MoonList<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        List {
            Group { content }.listRowBackground(Palette.surface)
        }
        .moonlit()
    }
}

struct RowAction: Identifiable {
    let id: String
    let title: String
    let systemImage: String
    let role: ButtonRole?
    let disabled: Bool
    let perform: () -> Void

    init(
        _ title: String,
        systemImage: String,
        role: ButtonRole? = nil,
        disabled: Bool = false,
        perform: @escaping () -> Void
    ) {
        self.id = title
        self.title = title
        self.systemImage = systemImage
        self.role = role
        self.disabled = disabled
        self.perform = perform
    }
}

struct RowActionMenu: ViewModifier {
    let label: String
    let actions: [RowAction]

    func body(content: Content) -> some View {
        if actions.isEmpty {
            content
        } else {
            HStack(spacing: 8) {
                content
                Spacer(minLength: 0)
                Menu {
                    menuItems
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .accessibilityLabel(label)
                }
                .buttonStyle(.borderless)
            }
            .contextMenu {
                menuItems
            }
            .accessibilityActions {
                ForEach(actions) { action in
                    if !action.disabled {
                        Button(action.title, role: action.role, action: action.perform)
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var menuItems: some View {
        ForEach(actions) { action in
            Button(
                action.title,
                systemImage: action.systemImage,
                role: action.role,
                action: action.perform)
                .disabled(action.disabled)
        }
    }
}

extension View {
    func moonlit() -> some View {
        frame(maxWidth: .infinity, maxHeight: .infinity)
            .scrollContentBackground(.hidden)
            .background(Palette.ink.ignoresSafeArea())
    }

    func rowActionMenu(label: String, actions: [RowAction]) -> some View {
        modifier(RowActionMenu(label: label, actions: actions))
    }
}

extension Color {
    init(_ rgb: Rgb) {
        self.init(
            red: Double(rgb.red) / 255, green: Double(rgb.green) / 255,
            blue: Double(rgb.blue) / 255)
    }
}
