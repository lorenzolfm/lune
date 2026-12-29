import LunePhone
import SwiftUI
import UIKit

@main
struct LuneApp: App {
    @UIApplicationDelegateAdaptor(LuneAppDelegate.self) private var appDelegate
    @State private var luned = Luned()
    @State private var pushRouter = PushRouter()
    @State private var pairing = PairingCoordinator()
    @State private var sensory = SensoryBus()
    @State private var announcements = AnnouncementBus()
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
            .environment(pushRouter)
            .environment(pairing)
            .environment(sensory)
            .environment(announcements)
            .background(SensoryBusHost(bus: sensory))
            .tint(Palette.accent)
            .foregroundStyle(Palette.text, Palette.mute)
            .symbolRenderingMode(.monochrome)
            .onAppear {
                pushRouter.setResolver { [luned] deepLink in
                    luned.resolveTerminal(for: deepLink)
                }
                appDelegate.attach(luned: luned, pushRouter: pushRouter)
                if luned.hasModel, phase == .active {
                    appDelegate.requestAuthorizationIfNeeded()
                }
            }
            .onOpenURL { url in
                guard PairingLink.isPairingURL(url) else { return }
                guard let link = PairingLink(url: url) else {
                    let why = "That link is not a valid Lune pairing link."
                    pairing.alertMessage = why
                    announcements.post(Spoken.error(why))
                    sensory.fire(.error)
                    return
                }
                Task {
                    _ = await pairing.pair(
                        link,
                        luned: luned,
                        sensory: sensory,
                        announcements: announcements,
                        presentAlertOnError: true
                    )
                }
            }
            .alert(
                "Couldn't pair machine",
                isPresented: Binding(
                    get: { pairing.alertMessage != nil },
                    set: { shown in
                        if !shown {
                            pairing.alertMessage = nil
                        }
                    }
                ),
                actions: {
                    Button("OK", role: .cancel) {
                        pairing.alertMessage = nil
                    }
                },
                message: {
                    Text(pairing.alertMessage ?? "")
                }
            )
            .onChange(of: luned.hasModel) { _, ready in
                if ready {
                    if phase == .active {
                        appDelegate.requestAuthorizationIfNeeded()
                    }
                    _ = pushRouter.consumePendingIfReady(hasModel: true)
                } else {
                    pushRouter.resetNavigation()
                }
            }
        }
        .onChange(of: phase, initial: true) { _, now in
            if now == .active {
                luned.watch()
                if luned.hasModel {
                    appDelegate.syncAuthorizationWhenActive()
                }
            } else {
                luned.unwatch()
            }
        }
    }
}

private struct MainTabs: View {
    @Environment(Luned.self) private var luned
    @Environment(PushRouter.self) private var pushRouter
    @Environment(PairingCoordinator.self) private var pairing
    @State private var asking = false
    @State private var machines = false
    @State private var chats = ChatHistory()

    var body: some View {
        @Bindable var router = pushRouter
        TabView(selection: $router.selectedTab) {
            Tab("Inbox", systemImage: "tray", value: MainTab.inbox) {
                inboxRoot("Inbox", path: $router.inboxPath) { InboxTab() }
            }
            .badge(luned.waitingBadgeCount)
            Tab("Work", systemImage: "folder", value: MainTab.work) {
                root("Work") { TreeTab() }
            }
            Tab("Flows", systemImage: "arrow.triangle.branch", value: MainTab.flows) {
                root("Flows", path: $router.flowsPath) { FlowsTab() }
            }
            .badge(luned.flowsBadgeCount)
            Tab("Usage", systemImage: "chart.bar", value: MainTab.usage) {
                root("Usage") { UsageTab() }
            }
        }
        .onAppear {
            _ = pushRouter.consumePendingIfReady(hasModel: luned.hasModel)
        }
        .onChange(of: pushRouter.pendingDeepLink) { _, _ in
            _ = pushRouter.consumePendingIfReady(hasModel: luned.hasModel)
        }
        .dismissOnPushRoute {
            asking = false
            machines = false
            chats.full = false
        }
        .overlay(alignment: .top) {
            if pairing.isPairing && !machines {
                PairingProgressOverlay()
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

    private func inboxRoot<Content: View>(
        _ title: String,
        path: Binding<[InboxRoute]>,
        @ViewBuilder content: () -> Content
    ) -> some View {
        NavigationStack(path: path) {
            content()
                .navigationTitle(title)
                .navigationDestination(for: InboxRoute.self) { $0.page }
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

    private func root<Content: View>(_ title: String, @ViewBuilder content: () -> Content)
        -> some View
    {
        NavigationStack {
            tabContent(title, content: content)
        }
    }

    private func root<Content: View>(
        _ title: String,
        path: Binding<NavigationPath>,
        @ViewBuilder content: () -> Content
    ) -> some View {
        NavigationStack(path: path) {
            tabContent(title, content: content)
        }
    }

    private func tabContent<Content: View>(_ title: String, @ViewBuilder content: () -> Content)
        -> some View
    {
        content()
            .navigationTitle(title)
            .navigationDestination(for: ProjectSeat.self) { ProjectView(seat: $0) }
            .navigationDestination(for: TerminalKey.self) { AgentSessionView(terminal: $0) }
            .navigationDestination(for: TerminalPlace.self) { TerminalPage(place: $0) }
            .navigationDestination(for: InboxRoute.self) { $0.page }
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

private struct PairingProgressOverlay: View {
    var body: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.small)
                .accessibilityHidden(true)
            Text("Pairing…")
                .font(Palette.Typography.rowSubtitle.weight(.medium))
                .foregroundStyle(Palette.text)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(Palette.surface, in: Capsule())
        .overlay {
            Capsule()
                .strokeBorder(Palette.border, lineWidth: 1)
        }
        .padding(.top, 8)
        .allowsHitTesting(false)
        .accessibilityElement(children: .combine)
    }
}

private struct AskSheet: View {
    @Environment(Luned.self) private var luned
    @Binding var asking: Bool
    @Binding var chats: ChatHistory

    var body: some View {
        NavigationStack {
            ChatView(machines: luned.machineReaches, chats: $chats)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { asking = false }
                    }
                }
        }
    }
}
