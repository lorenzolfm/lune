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
                if luned.hasModel {
                    MainTabs()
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
            .symbolRenderingMode(.monochrome)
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

private struct MainTabs: View {
    @Environment(Luned.self) private var luned
    @State private var asking = false
    @State private var machines = false
    @State private var chats = ChatHistory()

    var body: some View {
        TabView {
            Tab("Inbox", systemImage: "tray") {
                root("Inbox") { InboxTab() }
            }
            .badge(luned.waitingBadgeCount)
            Tab("Work", systemImage: "folder") {
                root("Work") { TreeTab() }
            }
            Tab("Flows", systemImage: "arrow.triangle.branch") {
                root("Flows") { FlowsTab() }
            }
            .badge(luned.flowsBadgeCount)
            Tab("Usage", systemImage: "chart.bar") {
                root("Usage") { UsageTab() }
            }
        }
        .sheet(isPresented: $asking) {
            AskSheet(asking: $asking, chats: $chats)
        }
        .sheet(isPresented: $machines) {
            NavigationStack {
                MachineView()
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) {
                            Button("Done") { machines = false }
                        }
                    }
            }
        }
    }

    private func root<Content: View>(_ title: String, @ViewBuilder content: () -> Content)
        -> some View
    {
        NavigationStack {
            content()
                .navigationTitle(title)
                .navigationDestination(for: ProjectSeat.self) { ProjectView(seat: $0) }
                .navigationDestination(for: TerminalKey.self) { AgentSessionView(terminal: $0) }
                .navigationDestination(for: AgentSessionRoute.self) {
                    AgentSessionView(terminal: $0.terminal, initialMode: $0.initialMode)
                }
                .navigationDestination(for: TerminalPlace.self) { TerminalPage(place: $0) }
                .toolbar {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("Machines", systemImage: "desktopcomputer") { machines = true }
                    }
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("Ask", systemImage: "square.and.pencil") { asking = true }
                    }
                }
        }
    }
}

private struct InboxTab: View {
    @Environment(Luned.self) private var luned

    var body: some View {
        if let model = luned.model {
            InboxView(model: model)
        }
    }
}

private struct TreeTab: View {
    @Environment(Luned.self) private var luned

    var body: some View {
        if let model = luned.model {
            TreeView(model: model)
        }
    }
}

private struct FlowsTab: View {
    @Environment(Luned.self) private var luned

    var body: some View {
        if let model = luned.model {
            FlowsView(model: model)
        }
    }
}

private struct UsageTab: View {
    @Environment(Luned.self) private var luned

    var body: some View {
        if let model = luned.model {
            UsageView(model: model)
        }
    }
}

private struct AskSheet: View {
    @Environment(Luned.self) private var luned
    @Binding var asking: Bool
    @Binding var chats: ChatHistory

    var body: some View {
        NavigationStack {
            ChatView(machines: luned.machineNames, chats: $chats)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { asking = false }
                    }
                }
        }
    }
}
