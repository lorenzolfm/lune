import LunePhone
import SwiftUI
import UIKit

@main
struct LuneApp: App {
    @State private var luned = Luned()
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
                        Tab("Work", systemImage: "folder") {
                            TreeView(model: model)
                        }
                        Tab("Chat", systemImage: "bubble.left.and.bubble.right") {
                            NavigationStack {
                                ChatView(machines: model.machines.map(\.name))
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
}
