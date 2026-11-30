import AppKit
import SwiftUI

public struct MainWindowView: View {
    @Bindable public var store: AppStore
    @Environment(\.colorScheme) private var colorScheme

    public init(store: AppStore) {
        self.store = store
    }

    private var palette: AppPalette {
        AppPalette.resolved(for: colorScheme)
    }

    private var s: L10nStrings { store.strings }

    public var body: some View {
        let p = palette
        let hideTitleBar = store.shouldHideTitleBar
        ZStack {
            VStack(spacing: 0) {
                if !hideTitleBar {
                    titleBar(p: p)
                    Divider().overlay(p.border)
                }

                Group {
                    switch store.activeTab {
                    case .home:
                        homeWorkspace(p: p)
                    case .agents:
                        agentsWorkspace(p: p)
                    case .session(let sid):
                        if store.session(for: sid) != nil {
                            SessionView(store: store, sessionId: sid, palette: p)
                                .id(sid)
                        } else {
                            homeWorkspace(p: p)
                        }
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .background(p.canvas)

            // Update popover overlay (top-right anchored below titlebar)
            if store.updatePopoverOpen {
                Color.black.opacity(0.001)
                    .ignoresSafeArea()
                    .onTapGesture { store.updatePopoverOpen = false }
                VStack {
                    HStack {
                        Spacer()
                        UpdatePopoverView(store: store, palette: p)
                            .padding(.top, hideTitleBar ? 12 : 42)
                            .padding(.trailing, 14)
                    }
                    Spacer()
                }
            }

            // Host interactive approval modal
            if let approval = store.pendingApprovals.first {
                ApprovalModalView(
                    request: approval,
                    totalPending: store.pendingApprovals.count,
                    palette: p,
                    strings: s,
                    onRespond: { approved, viewOnly in
                        store.respondToApproval(
                            requestId: approval.requestId,
                            approved: approved,
                            viewOnly: viewOnly
                        )
                    }
                )
            }

            // Global status / error banner toast
            if let banner = store.statusBanner {
                VStack {
                    Spacer()
                    HStack(spacing: 8) {
                        Image(systemName: banner.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                            .foregroundStyle(banner.isError ? p.danger : p.online)
                        Text(banner.message)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(p.ink)
                            .lineLimit(2)
                        Button {
                            store.statusBanner = nil
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(p.subtle)
                                .frame(width: 20, height: 20)
                        }
                        .buttonStyle(.hoverGhost(shape: .circle))
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(p.hudBg, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).stroke(banner.isError ? p.dangerBorder : p.hudBorder, lineWidth: 1))
                    .shadow(color: .black.opacity(0.2), radius: 12, y: 4)
                    .padding(.bottom, 16)
                }
            }
        }
        .ignoresSafeArea(.container, edges: .top)
        .preferredColorScheme(store.themePreference.preferredColorScheme)
    }

    private func titleBar(p: AppPalette) -> some View {
        let hasSidebar = store.activeTab == .home
        let leadingSpacer: CGFloat = store.isFullScreen ? 14 : 74
        let brandSlotWidth: CGFloat = hasSidebar ? 248 : (store.isFullScreen ? 136 : 196)
        return HStack(spacing: 0) {
            // Left brand slot aligned with sidebar (leaving 74pt for macOS traffic lights when windowed)
            HStack(spacing: 7) {
                Spacer().frame(width: leadingSpacer)
                Image(nsImage: RemotersBrandIcon.makeTrayTemplateImage(sharing: false))
                    .renderingMode(.template)
                    .resizable()
                    .interpolation(.high)
                    .frame(width: 16, height: 16)
                    .foregroundStyle(p.ink)
                Text(s.appName)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(p.ink)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                TitleBarDragArea()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .frame(width: brandSlotWidth, height: 36)
            .background(hasSidebar ? p.sidebar : p.canvas)
            .overlay(alignment: .trailing) {
                if hasSidebar {
                    Rectangle().fill(p.border).frame(width: 1)
                }
            }

            // Tab strip
            HStack(spacing: 4) {
                tabPill(
                    title: s.homeTab,
                    dotColor: nil,
                    badgeCount: 0,
                    active: store.activeTab == .home,
                    p: p,
                    onSelect: { store.activeTab = .home },
                    onClose: nil
                )

                tabPill(
                    title: s.agentsTab,
                    dotColor: nil,
                    badgeCount: store.totalBlockedAgentsCount,
                    active: store.activeTab == .agents,
                    p: p,
                    onSelect: { store.activeTab = .agents },
                    onClose: nil
                )

                ForEach(store.sessions) { tab in
                    let dotColor: Color = switch tab.status {
                    case .live: p.online
                    case .connecting, .reconnecting: p.amber
                    case .closed: p.danger
                    }
                    tabPill(
                        title: tab.title,
                        dotColor: dotColor,
                        badgeCount: 0,
                        active: store.activeTab == .session(tab.id),
                        p: p,
                        onSelect: { store.activeTab = .session(tab.id) },
                        onClose: { store.closeSession(tab.id) }
                    )
                }

                Button {
                    store.activeTab = .home
                    store.homeSection = .connect
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(p.muted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(6)))
                .help(s.newSession)

                TitleBarDragArea()
                    .frame(minWidth: 16, maxWidth: .infinity, maxHeight: .infinity)

                // Update pill when available
                if case .available(let version, _, _, _) = store.updatePhase {
                    Button {
                        store.updatePopoverOpen.toggle()
                    } label: {
                        HStack(spacing: 5) {
                            Circle().fill(p.accent).frame(width: 6, height: 6)
                            Text("v\(version)")
                                .font(.system(size: 11, weight: .medium, design: .monospaced))
                                .foregroundStyle(p.ink)
                        }
                        .padding(.horizontal, 8)
                        .frame(height: 24)
                        .background(p.surface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .stroke(p.border, lineWidth: 1)
                        )
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                }

                // Theme toggle button
                Button {
                    store.toggleLightDark(currentIsDark: p.isDark)
                } label: {
                    Image(systemName: p.isDark ? "sun.max" : "moon")
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(p.muted)
                        .frame(width: 26, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(6)))
                .help(p.isDark ? s.switchToLight : s.switchToDark)

                // Locale menu
                Menu {
                    ForEach(AppLocale.allCases) { loc in
                        Button {
                            store.setLocale(loc)
                        } label: {
                            HStack {
                                Text(loc.nativeName)
                                if loc == store.locale {
                                    Image(systemName: "checkmark")
                                }
                            }
                        }
                    }
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: "globe")
                            .font(.system(size: 11.5))
                        Text(store.locale.shortLabel)
                            .font(.system(size: 11, weight: .medium))
                    }
                    .foregroundStyle(p.muted)
                    .padding(.horizontal, 7)
                    .frame(height: 24)
                    .background(p.surface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .menuStyle(.borderlessButton)
                .fixedSize()
                .hoverHighlight(shape: .roundedRect(6))
            }
            .padding(.horizontal, 10)
            .frame(maxWidth: .infinity, maxHeight: 36)
            .background(p.canvas)
        }
        .frame(height: 36)
    }

    private func tabPill(
        title: String,
        dotColor: Color?,
        badgeCount: Int,
        active: Bool,
        p: AppPalette,
        onSelect: @escaping () -> Void,
        onClose: (() -> Void)?
    ) -> some View {
        HStack(spacing: 6) {
            if let dotColor {
                Circle().fill(dotColor).frame(width: 6, height: 6)
            }
            Text(title)
                .font(.system(size: 12, weight: active ? .semibold : .medium))
                .foregroundStyle(active ? p.ink : p.muted)
                .lineLimit(1)
            if badgeCount > 0 {
                Text("\(badgeCount)")
                    .font(.system(size: 10, weight: .bold, design: .monospaced))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 5)
                    .frame(minWidth: 16, minHeight: 15)
                    .background(p.amber, in: Capsule())
            }
            if let onClose {
                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(p.subtle)
                        .frame(width: 16, height: 16)
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(4)))
                .help(s.closeTab)
            }
        }
        .padding(.leading, 10)
        .padding(.trailing, onClose == nil ? 10 : 5)
        .frame(height: 24)
        .background(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(active ? p.surface : Color.clear)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .stroke(active ? p.border : Color.clear, lineWidth: 1)
        )
        .hoverHighlight(shape: .roundedRect(6), active: active)
        .contentShape(Rectangle())
        .onTapGesture(perform: onSelect)
    }

    private func agentsWorkspace(p: AppPalette) -> some View {
        let termPalette: GhosttyTerminalPalette = p.isDark ? .dark : .light
        return AgentsConsoleView(
            machines: store.agentMachines,
            layout: Binding(
                get: { store.agentSplitLayout },
                set: { store.updateAgentSplitLayout($0) }
            ),
            palette: p,
            isChinese: s.isChinese,
            recentFilePut: store.agentFilePutBanner,
            onDismissFilePut: { store.dismissAgentFilePut() },
            onCreateTerminal: { req in store.createAgentTerminal(req) },
            onOpenDesktop: { machine, splitInAgents in
                store.openDesktopFromAgents(machine: machine, splitInAgents: splitInAgents)
            },
            onInterruptTerminal: { machineId, address in
                store.interruptAgentTerminal(machineId: machineId, terminalAddress: address)
            },
            onKillTerminal: { machineId, address in
                store.killAgentTerminal(machineId: machineId, terminalAddress: address)
            },
            onRemoveTerminal: { machineId, address in
                store.removeAgentTerminal(machineId: machineId, terminalAddress: address)
            },
            onRefreshMachine: { machineId in
                store.refreshAgentMachine(machineId: machineId)
            },
            terminalContent: { paneId, machineId, terminalAddress, isFocused in
                let session = store.ensureAgentTerminalSession(
                    paneId: paneId,
                    machineId: machineId,
                    terminalAddress: terminalAddress,
                    palette: termPalette
                )
                GhosttyTerminalRepresentable(
                    session: session,
                    palette: termPalette,
                    isFocused: isFocused,
                    onSendBytes: { data, isPaste in
                        store.sendAgentTerminalBytes(paneId: paneId, data: data, isPaste: isPaste)
                    },
                    onResize: { cols, rows in
                        store.resizeAgentTerminal(paneId: paneId, cols: cols, rows: rows)
                    },
                    onFocusChange: { focused in
                        store.setAgentTerminalFocus(paneId: paneId, focused: focused)
                    },
                    onDropFiles: { urls in
                        store.dropFilesOnAgentTerminal(
                            paneId: paneId,
                            machineId: machineId,
                            terminalAddress: terminalAddress,
                            urls: urls
                        )
                    }
                )
            },
            desktopContent: { _, deviceId, sessionId, isFocused in
                if let resolvedSid = store.resolvedDesktopSessionId(deviceId: deviceId, sessionId: sessionId) {
                    SessionView(store: store, sessionId: resolvedSid, palette: p)
                        .id(resolvedSid)
                } else {
                    let machine = store.agentMachines.first { $0.machineId == deviceId }
                    AgentDesktopPlaceholderView(
                        machineName: machine?.displayName ?? deviceId,
                        isFocused: isFocused,
                        palette: p,
                        isChinese: s.isChinese
                    )
                    .contentShape(Rectangle())
                    .onTapGesture {
                        if let machine {
                            store.openDesktopFromAgents(machine: machine, splitInAgents: true)
                        }
                    }
                }
            }
        )
    }

    private func homeWorkspace(p: AppPalette) -> some View {
        HStack(spacing: 0) {
            SidebarView(store: store, palette: p)
                .frame(width: 248)
            Divider().overlay(p.border)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    switch store.homeSection {
                    case .device(let deviceId):
                        if let dev = store.devices.first(where: { $0.deviceId == deviceId }) {
                            DeviceDetailView(store: store, device: dev, palette: p)
                        } else {
                            ConnectView(store: store, palette: p)
                        }
                    case .nearby(let addr):
                        ConnectView(store: store, palette: p, selectedNearbyAddress: addr)
                    case .connect:
                        ConnectView(store: store, palette: p)
                    case .share:
                        ShareView(store: store, palette: p)
                    case .kvmSidecar:
                        KvmSidecarView(store: store, palette: p)
                    case .auth:
                        AuthView(store: store, palette: p)
                    case .settings:
                        SettingsView(store: store, palette: p)
                    }
                }
                .padding(.horizontal, 28)
                .padding(.vertical, 24)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .background(p.canvas)
        }
    }
}

private final class TitleBarDragNSView: NSView {
    override var mouseDownCanMoveWindow: Bool { true }

    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2 {
            window?.zoom(nil)
            return
        }
        window?.performDrag(with: event)
    }
}

private struct TitleBarDragArea: NSViewRepresentable {
    func makeNSView(context: Context) -> TitleBarDragNSView {
        TitleBarDragNSView(frame: .zero)
    }

    func updateNSView(_ nsView: TitleBarDragNSView, context: Context) {}
}
