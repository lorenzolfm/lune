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
                    MainTabs(model: model)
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
    let model: Model
    @State private var asking = false
    @State private var machines = false
    @State private var chats = ChatHistory()

    var body: some View {
        TabView {
            Tab("Inbox", systemImage: "tray") {
                root("Inbox") { InboxView(model: model) }
            }
            .badge(model.needs.count + model.inbox.count { $0.waits })
            Tab("Work", systemImage: "folder") {
                root("Work") { TreeView(model: model) }
            }
            Tab("Flows", systemImage: "arrow.triangle.branch") {
                root("Flows") { FlowsView(model: model) }
            }
            .badge(model.flows.count { $0.flow.state.waits() })
            Tab("Usage", systemImage: "chart.bar") {
                root("Usage") { UsageView(model: model) }
            }
        }
        .sheet(isPresented: $asking) {
            NavigationStack {
                ChatView(machines: model.machines.map(\.name), chats: $chats)
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) {
                            Button("Done") { asking = false }
                        }
                    }
            }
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
                .navigationDestination(for: TerminalKey.self) { AgentView(terminal: $0) }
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
