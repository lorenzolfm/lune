import LunePhone
import SwiftUI
import UIKit

@main
struct LuneApp: App {
    @State private var luned = Luned()
    @State private var askHost: String?
    @State private var sensory = SensoryBus()
    @Environment(\.scenePhase) private var phase

    init() {
        let titled: [NSAttributedString.Key: Any] = [.foregroundColor: UIColor(Palette.text)]
        UINavigationBar.appearance().titleTextAttributes = titled
        UINavigationBar.appearance().largeTitleTextAttributes = titled
    }

    var body: some Scene {
        WindowGroup {
            ZStack {
                if let model = luned.model {
                    TabView {
                        Tab("Inbox", systemImage: "tray") {
                            InboxView(model: model)
                        }
                        .badge(model.inbox.filter(\.waits).count + model.flows.count)
                        Tab("Tree", systemImage: "list.bullet.indent") {
                            TreeView(model: model)
                        }
                        Tab("Ask", systemImage: "bubble.left.and.text.bubble.right") {
                            let host = selectedAskHost(in: model)
                            NavigationStack {
                                AskView(
                                    place: AskPlace(machine: host, target: .talk, title: "Ask"),
                                    opening: nil,
                                    machineSelection: $askHost
                                )
                                .id(host)
                            }
                        }
                    }
                } else {
                    NavigationStack {
                        MachineView()
                    }
                }
            }
            .environment(luned)
            .environment(sensory)
            .background(SensoryBusHost(bus: sensory))
            .tint(Palette.accent)
            .foregroundStyle(Palette.text, Palette.mute)
        }
        .onChange(of: phase, initial: true) { _, now in
            if now == .active {
                luned.watch()
            } else {
                luned.unwatch()
            }
        }
    }

    private func selectedAskHost(in model: Model) -> String? {
        if let askHost, model.machines.contains(where: { $0.name == askHost }) {
            return askHost
        }
        return model.machines.first?.name ?? luned.reaches.first?.host
    }
}
