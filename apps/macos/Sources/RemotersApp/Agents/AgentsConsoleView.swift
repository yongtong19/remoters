import AppKit
import SwiftUI

// MARK: - Sidebar Filter

public enum AgentsSidebarFilter: String, CaseIterable, Identifiable, Sendable {
    case all
    case attention
    case live

    public var id: String { rawValue }

    public func label(isChinese: Bool) -> String {
        if isChinese {
            switch self {
            case .all: return "全部"
            case .attention: return "待处理"
            case .live: return "运行中"
            }
        }
        switch self {
        case .all: return "All"
        case .attention: return "Attention"
        case .live: return "Live"
        }
    }
}

// MARK: - Top-Level Multi-Machine Agents Console View

/// Decoupled multi-machine Coding Agent Console view.
/// Hosts a collapsible 260pt fleet sidebar, a recursive binary-tree `SplitPaneContainerView`,
/// a `"New Terminal / Agent"` launcher sheet, and an inline `terminal.put` file-drop banner.
public struct AgentsConsoleView<TerminalContent: View, DesktopContent: View>: View {
    public let machines: [AgentMachineDTO]
    @Binding public var layout: SplitPaneLayout
    public let palette: AppPalette
    public let isChinese: Bool
    public let recentFilePut: AgentFilePutResultDTO?
    public let onDismissFilePut: (() -> Void)?
    public let onCreateTerminal: ((NewAgentTerminalRequest) -> Void)?
    public let onOpenDesktop: ((AgentMachineDTO, Bool) -> Void)?
    public let onInterruptTerminal: ((String, String) -> Void)?
    public let onKillTerminal: ((String, String) -> Void)?
    public let onRemoveTerminal: ((String, String) -> Void)?
    public let onRefreshMachine: ((String) -> Void)?

    private let terminalContent: (PaneID, String, String, Bool) -> TerminalContent
    private let desktopContent: (PaneID, String, UInt64?, Bool) -> DesktopContent

    @State private var sidebarVisible: Bool = true
    @State private var sidebarFilter: AgentsSidebarFilter = .all
    @State private var collapsedMachineIds: Set<String> = []
    @State private var newTerminalSheetPresented: Bool = false
    @State private var preselectedMachineId: String?
    @State private var preselectedTemplateName: String?
    @State private var copiedLandedPath: Bool = false

    public init(
        machines: [AgentMachineDTO],
        layout: Binding<SplitPaneLayout>,
        palette: AppPalette,
        isChinese: Bool = false,
        recentFilePut: AgentFilePutResultDTO? = nil,
        onDismissFilePut: (() -> Void)? = nil,
        onCreateTerminal: ((NewAgentTerminalRequest) -> Void)? = nil,
        onOpenDesktop: ((AgentMachineDTO, Bool) -> Void)? = nil,
        onInterruptTerminal: ((String, String) -> Void)? = nil,
        onKillTerminal: ((String, String) -> Void)? = nil,
        onRemoveTerminal: ((String, String) -> Void)? = nil,
        onRefreshMachine: ((String) -> Void)? = nil,
        @ViewBuilder terminalContent: @escaping (PaneID, String, String, Bool) -> TerminalContent,
        @ViewBuilder desktopContent: @escaping (PaneID, String, UInt64?, Bool) -> DesktopContent
    ) {
        self.machines = machines
        self._layout = layout
        self.palette = palette
        self.isChinese = isChinese
        self.recentFilePut = recentFilePut
        self.onDismissFilePut = onDismissFilePut
        self.onCreateTerminal = onCreateTerminal
        self.onOpenDesktop = onOpenDesktop
        self.onInterruptTerminal = onInterruptTerminal
        self.onKillTerminal = onKillTerminal
        self.onRemoveTerminal = onRemoveTerminal
        self.onRefreshMachine = onRefreshMachine
        self.terminalContent = terminalContent
        self.desktopContent = desktopContent
    }

    private var totalLiveCount: Int {
        machines.reduce(0) { $0 + $1.liveCount }
    }

    private var totalBlockedCount: Int {
        machines.reduce(0) { $0 + $1.blockedCount }
    }

    private var totalAttentionCount: Int {
        machines.reduce(0) { $0 + $1.attentionCount }
    }

    private var focusedContent: PaneContent? {
        guard let id = layout.focusedPaneId else { return nil }
        return layout.content(for: id)
    }

    public var body: some View {
        let p = palette
        HStack(spacing: 0) {
            if sidebarVisible {
                consoleSidebar(p: p)
                    .frame(width: 260)
                    .background(p.sidebar)
                Divider().overlay(p.border)
            }

            VStack(spacing: 0) {
                consoleUtilityBar(p: p)
                Divider().overlay(p.border)

                ZStack(alignment: .bottom) {
                    if layout.isEmpty {
                        emptyWorkspaceView(p: p)
                    } else {
                        SplitPaneContainerView(
                            layout: $layout,
                            palette: p,
                            isChinese: isChinese,
                            headerDescriptor: { _, content in
                                makeHeaderDescriptor(for: content)
                            },
                            onSplitPane: { paneId, axis in
                                splitPaneWithNextCandidate(from: paneId, axis: axis)
                            },
                            onClosePane: { paneId in
                                layout.closePane(id: paneId)
                            },
                            onSwitchToDesktop: { paneId, content in
                                switchPaneToDesktop(paneId: paneId, content: content)
                            },
                            onInterruptPane: { _, content in
                                if case .agentTerminal(let machineId, let address) = content {
                                    onInterruptTerminal?(machineId, address)
                                }
                            },
                            terminalContent: terminalContent,
                            desktopContent: desktopContent,
                            emptyContent: { paneId, isFocused in
                                EmptySplitPaneView(
                                    paneId: paneId,
                                    isFocused: isFocused,
                                    palette: p,
                                    isChinese: isChinese,
                                    onLaunchNew: { openNewTerminalSheet() }
                                )
                            }
                        )
                    }

                    if let filePut = recentFilePut {
                        AgentFilePutBannerView(
                            result: filePut,
                            palette: p,
                            isChinese: isChinese,
                            copied: copiedLandedPath,
                            onCopyPath: { path in
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(path, forType: .string)
                                copiedLandedPath = true
                            },
                            onDismiss: {
                                copiedLandedPath = false
                                onDismissFilePut?()
                            }
                        )
                        .padding(.horizontal, 16)
                        .padding(.bottom, 14)
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(p.canvas)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(p.canvas)
        .sheet(isPresented: $newTerminalSheetPresented) {
            NewAgentTerminalSheet(
                machines: machines,
                initialMachineId: preselectedMachineId,
                initialTemplateName: preselectedTemplateName,
                palette: p,
                isChinese: isChinese,
                onCancel: {
                    newTerminalSheetPresented = false
                },
                onSubmit: { request in
                    newTerminalSheetPresented = false
                    onCreateTerminal?(request)
                }
            )
        }
        .onChange(of: recentFilePut?.requestId) { _, _ in
            copiedLandedPath = false
        }
    }

    // MARK: - Sidebar

    private func consoleSidebar(p: AppPalette) -> some View {
        VStack(spacing: 0) {
            // Sidebar header
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 6) {
                    Image(systemName: "terminal.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(p.ink)
                    Text(isChinese ? "智能体控制台" : "Agents")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(p.ink)
                        .lineLimit(1)

                    // Live count badge
                    Text(isChinese ? "\(totalLiveCount) 运行" : "\(totalLiveCount) live")
                        .font(.system(size: 10, weight: .medium, design: .monospaced))
                        .foregroundStyle(p.muted)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(p.surface, in: Capsule())
                        .overlay(Capsule().stroke(p.border, lineWidth: 0.75))

                    if totalAttentionCount > 0 {
                        Button {
                            focusNextAttentionTerminal()
                        } label: {
                            HStack(spacing: 3) {
                                Circle()
                                    .fill(totalBlockedCount > 0 ? p.amber : p.danger)
                                    .frame(width: 6, height: 6)
                                Text("\(totalAttentionCount)")
                                    .font(.system(size: 10, weight: .bold, design: .monospaced))
                                    .foregroundStyle(totalBlockedCount > 0 ? p.amber : p.danger)
                            }
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(
                                (totalBlockedCount > 0 ? p.amberBg : p.dangerBg),
                                in: Capsule()
                            )
                            .overlay(
                                Capsule().stroke(
                                    totalBlockedCount > 0 ? p.amberBorder : p.dangerBorder,
                                    lineWidth: 0.75
                                )
                            )
                        }
                        .buttonStyle(.hoverGhost(shape: .capsule))
                        .help(isChinese ? "跳转到下一个待确认终端" : "Jump to next blocked terminal")
                    }

                    Spacer(minLength: 2)

                    Button {
                        withAnimation(.easeOut(duration: 0.16)) {
                            sidebarVisible = false
                        }
                    } label: {
                        Image(systemName: "sidebar.left")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(p.muted)
                            .frame(width: 24, height: 24)
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(6)))
                    .help(isChinese ? "收起侧边栏" : "Collapse Sidebar")
                }

                // Primary "+ New Terminal / Agent" CTA
                Button {
                    openNewTerminalSheet()
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "plus")
                            .font(.system(size: 11, weight: .bold))
                        Text(isChinese ? "新建终端 / 智能体" : "New Terminal / Agent")
                            .font(.system(size: 12, weight: .semibold))
                        Spacer(minLength: 0)
                    }
                    .foregroundStyle(p.ctaText)
                    .padding(.horizontal, 10)
                    .frame(height: 30)
                    .frame(maxWidth: .infinity)
                    .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))

                // Filter strip
                HStack(spacing: 4) {
                    ForEach(AgentsSidebarFilter.allCases) { filter in
                        let selected = sidebarFilter == filter
                        Button {
                            sidebarFilter = filter
                        } label: {
                            Text(filter.label(isChinese: isChinese))
                                .font(.system(size: 10.5, weight: selected ? .semibold : .medium))
                                .foregroundStyle(selected ? p.ink : p.subtle)
                                .padding(.horizontal, 8)
                                .frame(height: 22)
                                .background(
                                    selected ? p.surfaceActive : Color.clear,
                                    in: RoundedRectangle(cornerRadius: 5, style: .continuous)
                                )
                        }
                        .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                    }
                    Spacer(minLength: 0)
                }
            }
            .padding(.horizontal, 10)
            .padding(.top, 10)
            .padding(.bottom, 8)

            Divider().overlay(p.border)

            // Machine groups list
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if machines.isEmpty {
                        VStack(spacing: 8) {
                            Image(systemName: "server.rack")
                                .font(.system(size: 20))
                                .foregroundStyle(p.subtle)
                            Text(isChinese ? "暂无可用主机" : "No machines available")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(p.muted)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 32)
                    } else {
                        ForEach(machines) { machine in
                            machineGroupSection(machine, p: p)
                        }
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 10)
            }
        }
    }

    private func machineGroupSection(_ machine: AgentMachineDTO, p: AppPalette) -> some View {
        let collapsed = collapsedMachineIds.contains(machine.machineId)
        let filteredTerminals = filteredTerminals(for: machine)

        return VStack(alignment: .leading, spacing: 4) {
            // Machine group header
            HStack(spacing: 5) {
                Button {
                    if collapsed {
                        collapsedMachineIds.remove(machine.machineId)
                    } else {
                        collapsedMachineIds.insert(machine.machineId)
                    }
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: collapsed ? "chevron.right" : "chevron.down")
                            .font(.system(size: 9, weight: .semibold))
                            .foregroundStyle(p.subtle)
                            .frame(width: 10)

                        Image(systemName: machine.isLocal ? "laptopcomputer" : "server.rack")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(machine.isConnected ? p.ink : p.subtle)

                        Text(machine.displayName)
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(p.ink)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)

                if machine.isLocal {
                    Text(isChinese ? "本机" : "LOCAL")
                        .font(.system(size: 8.5, weight: .bold, design: .monospaced))
                        .foregroundStyle(p.subtle)
                        .padding(.horizontal, 4)
                        .padding(.vertical, 1)
                        .background(p.surface, in: RoundedRectangle(cornerRadius: 3.5, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 3.5, style: .continuous).stroke(p.border, lineWidth: 0.75))
                }

                Spacer(minLength: 2)

                // Connection state pill
                connectionStatePill(for: machine, p: p)

                // One-click "Open Desktop / 分屏打开桌面" action for remote machines
                if !machine.isLocal {
                    Button {
                        openDesktopInSplit(for: machine)
                    } label: {
                        Image(systemName: "display")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(p.muted)
                            .frame(width: 22, height: 22)
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                    .help(isChinese ? "分屏打开桌面" : "Open Desktop in Split Pane")
                }

                // Quick add terminal on this machine
                Button {
                    openNewTerminalSheet(machineId: machine.machineId)
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(p.muted)
                        .frame(width: 20, height: 20)
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                .help(isChinese ? "在此主机新建终端" : "New Terminal on \(machine.displayName)")
            }
            .padding(.horizontal, 4)

            if let errorMsg = machine.error, !errorMsg.isEmpty, !collapsed {
                HStack(spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 10))
                        .foregroundStyle(p.amber)
                    Text(errorMsg)
                        .font(.system(size: 10.5))
                        .foregroundStyle(p.muted)
                        .lineLimit(2)
                    Spacer(minLength: 2)
                    if let onRefreshMachine {
                        Button {
                            onRefreshMachine(machine.machineId)
                        } label: {
                            Image(systemName: "arrow.clockwise")
                                .font(.system(size: 10))
                                .foregroundStyle(p.muted)
                                .frame(width: 18, height: 18)
                        }
                        .buttonStyle(.hoverGhost(shape: .roundedRect(4)))
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .background(p.amberBg, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).stroke(p.amberBorder, lineWidth: 0.75))
                .padding(.horizontal, 4)
            }

            if !collapsed {
                if filteredTerminals.isEmpty {
                    Text(emptyMachineLabel(for: machine))
                        .font(.system(size: 11))
                        .foregroundStyle(p.subtle)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 4)
                } else {
                    ForEach(filteredTerminals) { term in
                        AgentSidebarTerminalRow(
                            machine: machine,
                            terminal: term,
                            isActiveInFocusedPane: isFocused(machineId: machine.machineId, address: term.address),
                            isOpenInAnyPane: layout.containsTerminal(machineId: machine.machineId, address: term.address),
                            palette: p,
                            isChinese: isChinese,
                            onSelect: { openInSplit in
                                openTerminal(machineId: machine.machineId, address: term.address, inSplit: openInSplit, axis: .horizontal)
                            },
                            onSplit: { axis in
                                openTerminal(machineId: machine.machineId, address: term.address, inSplit: true, axis: axis)
                            },
                            onInterrupt: {
                                onInterruptTerminal?(machine.machineId, term.address)
                            },
                            onKill: {
                                onKillTerminal?(machine.machineId, term.address)
                            },
                            onRemove: {
                                onRemoveTerminal?(machine.machineId, term.address)
                            }
                        )
                    }
                }
            }
        }
    }

    private func connectionStatePill(for machine: AgentMachineDTO, p: AppPalette) -> some View {
        let dotColor: Color = {
            if machine.isConnected { return p.online }
            if machine.isConnecting { return p.amber }
            if machine.connectionState.lowercased() == "unavailable" { return p.danger }
            return p.subtle
        }()
        return Circle()
            .fill(dotColor)
            .frame(width: 6.5, height: 6.5)
            .help(machine.connectionState)
    }

    private func filteredTerminals(for machine: AgentMachineDTO) -> [AgentTerminalDTO] {
        let sorted = machine.sortedTerminals
        switch sidebarFilter {
        case .all:
            return sorted
        case .attention:
            return sorted.filter { $0.effectiveWorkState.needsAttention }
        case .live:
            return sorted.filter(\.isLive)
        }
    }

    private func emptyMachineLabel(for machine: AgentMachineDTO) -> String {
        if sidebarFilter == .attention {
            return isChinese ? "无待处理终端" : "No terminals need attention"
        }
        if !machine.isConnected {
            return isChinese ? "状态：\(machine.connectionState)" : "Status: \(machine.connectionState)"
        }
        return isChinese ? "暂无活跃终端" : "No active terminals"
    }

    // MARK: - Top Utility Bar

    private func consoleUtilityBar(p: AppPalette) -> some View {
        HStack(spacing: 8) {
            if !sidebarVisible {
                Button {
                    withAnimation(.easeOut(duration: 0.16)) {
                        sidebarVisible = true
                    }
                } label: {
                    Image(systemName: "sidebar.left")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(p.muted)
                        .frame(width: 24, height: 24)
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(6)))
                .help(isChinese ? "展开侧边栏" : "Show Sidebar")

                if totalAttentionCount > 0 {
                    Button {
                        focusNextAttentionTerminal()
                    } label: {
                        HStack(spacing: 4) {
                            Circle()
                                .fill(totalBlockedCount > 0 ? p.amber : p.danger)
                                .frame(width: 6, height: 6)
                            Text(
                                isChinese
                                    ? "\(totalAttentionCount) 个待处理"
                                    : "\(totalAttentionCount) blocked"
                            )
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(totalBlockedCount > 0 ? p.amber : p.danger)
                        }
                        .padding(.horizontal, 8)
                        .frame(height: 22)
                        .background(
                            (totalBlockedCount > 0 ? p.amberBg : p.dangerBg),
                            in: Capsule()
                        )
                        .overlay(
                            Capsule().stroke(
                                totalBlockedCount > 0 ? p.amberBorder : p.dangerBorder,
                                lineWidth: 0.75
                            )
                        )
                    }
                    .buttonStyle(.hoverGhost(shape: .capsule))
                }
            }

            // Active pane summary
            let paneCount = layout.allLeaves().count
            HStack(spacing: 6) {
                Text(isChinese ? "工作区" : "Workspace")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(p.ink)
                Text(isChinese ? "\(paneCount) 窗格" : "\(paneCount) \(paneCount == 1 ? "pane" : "panes")")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.subtle)
            }

            Spacer(minLength: 4)

            if !layout.isEmpty {
                HStack(spacing: 3) {
                    Button {
                        layout.focusPrevious()
                    } label: {
                        Image(systemName: "chevron.left")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(p.muted)
                            .frame(width: 22, height: 22)
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                    .help(isChinese ? "上一个窗格" : "Previous Pane")

                    Button {
                        layout.focusNext()
                    } label: {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(p.muted)
                            .frame(width: 22, height: 22)
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                    .help(isChinese ? "下一个窗格" : "Next Pane")

                    Divider()
                        .frame(height: 14)
                        .overlay(p.border)
                        .padding(.horizontal, 2)

                    Button {
                        if let focused = layout.focusedPaneId {
                            splitPaneWithNextCandidate(from: focused, axis: .horizontal)
                        }
                    } label: {
                        Image(systemName: "rectangle.split.2x1")
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(p.muted)
                            .frame(width: 24, height: 22)
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                    .help(isChinese ? "左右分屏" : "Split Horizontally")

                    Button {
                        if let focused = layout.focusedPaneId {
                            splitPaneWithNextCandidate(from: focused, axis: .vertical)
                        }
                    } label: {
                        Image(systemName: "rectangle.split.1x2")
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(p.muted)
                            .frame(width: 24, height: 22)
                    }
                    .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                    .help(isChinese ? "上下分屏" : "Split Vertically")
                }
            }

            if !sidebarVisible {
                Button {
                    openNewTerminalSheet()
                } label: {
                    Label(isChinese ? "新建" : "New", systemImage: "plus")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(p.ink)
                        .padding(.horizontal, 8)
                        .frame(height: 22)
                        .background(p.surface, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).stroke(p.border, lineWidth: 0.75))
                }
                .buttonStyle(.hoverSurface(shape: .roundedRect(5)))
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 32)
        .background(p.canvas)
    }

    // MARK: - Empty Workspace State

    private func emptyWorkspaceView(p: AppPalette) -> some View {
        let attentionTerminals: [(AgentMachineDTO, AgentTerminalDTO)] = machines.flatMap { machine in
            machine.sortedTerminals.filter { $0.isLive }.map { (machine, $0) }
        }
        .sorted { lhs, rhs in lhs.1.severityRank < rhs.1.severityRank }

        let quickTemplates: [(AgentMachineDTO, AgentTemplateDTO)] = machines
            .filter(\.isConnected)
            .flatMap { machine in
                machine.templates.prefix(2).map { (machine, $0) }
            }

        return ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 10) {
                        Image(systemName: "rectangle.split.2x2")
                            .font(.system(size: 20, weight: .medium))
                            .foregroundStyle(p.accent)
                            .frame(width: 38, height: 38)
                            .background(p.surface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).stroke(p.border, lineWidth: 1))
                        VStack(alignment: .leading, spacing: 2) {
                            Text(isChinese ? "多机编程智能体工作台" : "Multi-Machine Coding Agent Console")
                                .font(.system(size: 18, weight: .semibold))
                                .foregroundStyle(p.ink)
                            Text(
                                isChinese
                                    ? "自由分屏并排管理本机与远程主机上的 Claude、Codex、Shell 与远程桌面。"
                                    : "Tile local & remote coding agents, shells, and live desktops in arbitrary split trees."
                            )
                            .font(.system(size: 12.5))
                            .foregroundStyle(p.muted)
                        }
                    }

                    HStack(spacing: 10) {
                        Button {
                            openNewTerminalSheet()
                        } label: {
                            Label(
                                isChinese ? "新建终端 / 智能体" : "New Terminal / Agent",
                                systemImage: "plus"
                            )
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(p.ctaText)
                            .padding(.horizontal, 14)
                            .frame(height: 32)
                            .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        }
                        .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))

                        if let firstRemote = machines.first(where: { !$0.isLocal }) {
                            Button {
                                openDesktopInSplit(for: firstRemote)
                            } label: {
                                Label(
                                    isChinese ? "分屏打开 \(firstRemote.displayName) 桌面" : "Open \(firstRemote.displayName) Desktop",
                                    systemImage: "display"
                                )
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(p.ink)
                                .padding(.horizontal, 12)
                                .frame(height: 32)
                                .background(p.surface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).stroke(p.border, lineWidth: 1))
                            }
                            .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
                        }
                    }
                    .padding(.top, 4)
                }

                if !attentionTerminals.isEmpty {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(isChinese ? "快速接入运行中终端" : "Resume Live Terminals")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(p.subtle)

                        LazyVGrid(
                            columns: [GridItem(.adaptive(minimum: 220, maximum: 320), spacing: 10)],
                            spacing: 10
                        ) {
                            ForEach(Array(attentionTerminals.prefix(6).enumerated()), id: \.offset) { _, pair in
                                let (machine, term) = pair
                                Button {
                                    openTerminal(machineId: machine.machineId, address: term.address, inSplit: false, axis: .horizontal)
                                } label: {
                                    VStack(alignment: .leading, spacing: 6) {
                                        HStack(spacing: 6) {
                                            AgentWorkStateDot(state: term.effectiveWorkState, palette: p, size: 7)
                                            Text(term.displayTitle)
                                                .font(.system(size: 12.5, weight: .semibold))
                                                .foregroundStyle(p.ink)
                                                .lineLimit(1)
                                            Spacer(minLength: 4)
                                            Text(machine.isLocal ? (isChinese ? "本机" : "Local") : machine.displayName)
                                                .font(.system(size: 10, weight: .medium))
                                                .foregroundStyle(p.subtle)
                                                .lineLimit(1)
                                        }
                                        Text(term.subtitle)
                                            .font(.system(size: 11, design: .monospaced))
                                            .foregroundStyle(p.muted)
                                            .lineLimit(2)
                                            .multilineTextAlignment(.leading)
                                        Spacer(minLength: 0)
                                    }
                                    .padding(12)
                                    .frame(maxWidth: .infinity, minHeight: 74, maxHeight: .infinity, alignment: .topLeading)
                                    .background(p.surface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                                            .stroke(
                                                term.effectiveWorkState == .blocked ? p.amberBorder : p.border,
                                                lineWidth: 1
                                            )
                                    )
                                }
                                .buttonStyle(.hoverSurface(shape: .roundedRect(9)))
                            }
                        }
                    }
                }

                if !quickTemplates.isEmpty {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(isChinese ? "快速启动模板" : "Quick Launch Templates")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(p.subtle)

                        LazyVGrid(
                            columns: [GridItem(.adaptive(minimum: 185, maximum: 260), spacing: 10)],
                            spacing: 10
                        ) {
                            ForEach(Array(quickTemplates.prefix(6).enumerated()), id: \.offset) { _, pair in
                                let (machine, tmpl) = pair
                                Button {
                                    openNewTerminalSheet(machineId: machine.machineId, templateName: tmpl.name)
                                } label: {
                                    VStack(alignment: .leading, spacing: 4) {
                                        HStack(spacing: 6) {
                                            Image(systemName: "sparkles")
                                                .font(.system(size: 11))
                                                .foregroundStyle(p.accent)
                                            Text(tmpl.name)
                                                .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                                .foregroundStyle(p.ink)
                                            Spacer(minLength: 2)
                                            Text(machine.isLocal ? (isChinese ? "本机" : "Local") : machine.displayName)
                                                .font(.system(size: 9.5))
                                                .foregroundStyle(p.subtle)
                                                .lineLimit(1)
                                        }
                                        Text(tmpl.description.isEmpty ? tmpl.command : tmpl.description)
                                            .font(.system(size: 11))
                                            .foregroundStyle(p.muted)
                                            .lineLimit(2)
                                            .multilineTextAlignment(.leading)
                                        Spacer(minLength: 0)
                                    }
                                    .padding(11)
                                    .frame(maxWidth: .infinity, minHeight: 68, maxHeight: .infinity, alignment: .topLeading)
                                    .background(p.surface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).stroke(p.border, lineWidth: 1))
                                }
                                .buttonStyle(.hoverSurface(shape: .roundedRect(8)))
                            }
                        }
                    }
                }
            }
            .padding(28)
            .frame(maxWidth: 880, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .center)
        }
    }

    // MARK: - Helpers & Navigation

    private func isFocused(machineId: String, address: String) -> Bool {
        guard case .agentTerminal(let mId, let addr) = focusedContent else { return false }
        return mId == machineId && addr == address
    }

    private func openNewTerminalSheet(machineId: String? = nil, templateName: String? = nil) {
        preselectedMachineId = machineId ?? machines.first(where: \.isConnected)?.machineId ?? machines.first?.machineId
        preselectedTemplateName = templateName
        newTerminalSheetPresented = true
    }

    private func openTerminal(machineId: String, address: String, inSplit: Bool, axis: SplitAxis) {
        let content = PaneContent.agentTerminal(machineId: machineId, terminalAddress: address)
        if inSplit {
            if let existing = layout.paneId(forTerminalMachineId: machineId, address: address) {
                layout.focusedPaneId = existing
            } else {
                layout.splitFocused(axis: axis, newContent: content)
            }
        } else {
            layout.focusOrOpen(content: content)
        }
    }

    private func openDesktopInSplit(for machine: AgentMachineDTO) {
        let content = PaneContent.remoteDesktop(deviceId: machine.machineId, sessionId: nil)
        if let existing = layout.paneId(forRemoteDesktopDeviceId: machine.machineId) {
            layout.focusedPaneId = existing
        } else if layout.isEmpty {
            layout.focusOrOpen(content: content)
        } else {
            layout.splitFocused(axis: .horizontal, newContent: content)
        }
        onOpenDesktop?(machine, true)
    }

    private func switchPaneToDesktop(paneId: PaneID, content: PaneContent) {
        let targetMachineId: String? = switch content {
        case .agentTerminal(let machineId, _): machineId
        case .remoteDesktop(let deviceId, _): deviceId
        case .empty: nil
        }
        guard let targetMachineId,
              let machine = machines.first(where: { $0.machineId == targetMachineId }),
              !machine.isLocal else {
            return
        }
        layout.replaceContent(paneId: paneId, content: .remoteDesktop(deviceId: machine.machineId, sessionId: nil))
        layout.focusedPaneId = paneId
        onOpenDesktop?(machine, false)
    }

    private func splitPaneWithNextCandidate(from paneId: PaneID, axis: SplitAxis) {
        // Pick the highest-priority live terminal not yet visible in the split tree, or `.empty`.
        let nextTerminal: PaneContent? = machines
            .flatMap { machine in
                machine.sortedTerminals.filter(\.isLive).map { (machine.machineId, $0) }
            }
            .sorted { $0.1.severityRank < $1.1.severityRank }
            .first { !layout.containsTerminal(machineId: $0.0, address: $0.1.address) }
            .map { .agentTerminal(machineId: $0.0, terminalAddress: $0.1.address) }

        layout.splitPane(id: paneId, axis: axis, newContent: nextTerminal ?? .empty)
    }

    private func focusNextAttentionTerminal() {
        let candidates: [(String, String)] = machines.flatMap { machine in
            machine.sortedTerminals
                .filter { $0.effectiveWorkState.needsAttention }
                .map { (machine.machineId, $0.address) }
        }
        guard !candidates.isEmpty else { return }
        if case .agentTerminal(let curM, let curA) = focusedContent,
           let idx = candidates.firstIndex(where: { $0.0 == curM && $0.1 == curA }) {
            let next = candidates[(idx + 1) % candidates.count]
            layout.focusOrOpen(content: .agentTerminal(machineId: next.0, terminalAddress: next.1))
        } else {
            let first = candidates[0]
            layout.focusOrOpen(content: .agentTerminal(machineId: first.0, terminalAddress: first.1))
        }
    }

    private func makeHeaderDescriptor(for content: PaneContent) -> SplitPaneHeaderDescriptor {
        switch content {
        case .agentTerminal(let machineId, let address):
            let machine = machines.first { $0.machineId == machineId }
            let term = machine?.terminal(address: address)
            let machineLabel = machine.map { $0.isLocal ? (isChinese ? "本机" : "Local") : $0.displayName } ?? machineId
            return SplitPaneHeaderDescriptor(
                machineLabel: machineLabel,
                title: term?.displayTitle ?? address,
                subtitle: term?.shortCwd,
                workState: term?.effectiveWorkState ?? .idle,
                isDesktop: false,
                canSwitchToDesktop: machine.map { !$0.isLocal } ?? false,
                canInterrupt: term?.isLive ?? true
            )

        case .remoteDesktop(let deviceId, _):
            let machine = machines.first { $0.machineId == deviceId }
            return SplitPaneHeaderDescriptor(
                machineLabel: machine?.displayName ?? deviceId,
                title: isChinese ? "远程桌面" : "Remote Desktop",
                subtitle: nil,
                workState: nil,
                isDesktop: true,
                canSwitchToDesktop: false,
                canInterrupt: false
            )

        case .empty:
            return SplitPaneHeaderDescriptor(
                machineLabel: isChinese ? "空闲" : "Empty",
                title: isChinese ? "未绑定终端" : "Unassigned Pane",
                subtitle: nil,
                workState: nil,
                isDesktop: false,
                canSwitchToDesktop: false,
                canInterrupt: false
            )
        }
    }
}

// MARK: - Default Standalone Convenience Initializer

public extension AgentsConsoleView where TerminalContent == AgentTerminalPlaceholderView, DesktopContent == AgentDesktopPlaceholderView {
    /// Standalone initializer with built-in preview/fixture pane renderers for tests and visual snapshots.
    init(
        machines: [AgentMachineDTO],
        layout: Binding<SplitPaneLayout>,
        palette: AppPalette,
        isChinese: Bool = false,
        recentFilePut: AgentFilePutResultDTO? = nil,
        onDismissFilePut: (() -> Void)? = nil,
        onCreateTerminal: ((NewAgentTerminalRequest) -> Void)? = nil,
        onOpenDesktop: ((AgentMachineDTO, Bool) -> Void)? = nil,
        onInterruptTerminal: ((String, String) -> Void)? = nil,
        onKillTerminal: ((String, String) -> Void)? = nil,
        onRemoveTerminal: ((String, String) -> Void)? = nil,
        onRefreshMachine: ((String) -> Void)? = nil
    ) {
        self.init(
            machines: machines,
            layout: layout,
            palette: palette,
            isChinese: isChinese,
            recentFilePut: recentFilePut,
            onDismissFilePut: onDismissFilePut,
            onCreateTerminal: onCreateTerminal,
            onOpenDesktop: onOpenDesktop,
            onInterruptTerminal: onInterruptTerminal,
            onKillTerminal: onKillTerminal,
            onRemoveTerminal: onRemoveTerminal,
            onRefreshMachine: onRefreshMachine,
            terminalContent: { _, machineId, address, isFocused in
                let machine = machines.first { $0.machineId == machineId }
                let terminal = machine?.terminal(address: address)
                AgentTerminalPlaceholderView(
                    machineName: machine?.displayName ?? machineId,
                    terminal: terminal,
                    terminalAddress: address,
                    isFocused: isFocused,
                    palette: palette
                )
            },
            desktopContent: { _, deviceId, _, isFocused in
                let machine = machines.first { $0.machineId == deviceId }
                AgentDesktopPlaceholderView(
                    machineName: machine?.displayName ?? deviceId,
                    isFocused: isFocused,
                    palette: palette,
                    isChinese: isChinese
                )
            }
        )
    }
}

// MARK: - Sidebar Terminal Row

private struct AgentSidebarTerminalRow: View {
    let machine: AgentMachineDTO
    let terminal: AgentTerminalDTO
    let isActiveInFocusedPane: Bool
    let isOpenInAnyPane: Bool
    let palette: AppPalette
    let isChinese: Bool
    let onSelect: (Bool) -> Void
    let onSplit: (SplitAxis) -> Void
    let onInterrupt: () -> Void
    let onKill: () -> Void
    let onRemove: () -> Void

    @State private var isHovered = false

    var body: some View {
        let p = palette
        let state = terminal.effectiveWorkState

        HStack(spacing: 7) {
            AgentWorkStateDot(state: state, palette: p, size: 7)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 5) {
                    Text(terminal.displayTitle)
                        .font(.system(size: 12, weight: isActiveInFocusedPane ? .semibold : .medium))
                        .foregroundStyle(state == .finished ? p.subtle : (isActiveInFocusedPane ? p.ink : p.ink.opacity(0.88)))
                        .lineLimit(1)
                        .truncationMode(.tail)

                    Spacer(minLength: 2)

                    if let progress = terminal.status?.progress, state == .working {
                        Text("\(progress)%")
                            .font(.system(size: 9.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(p.accent)
                    } else if state == .blocked || state == .error {
                        Text(state.label(isChinese: isChinese))
                            .font(.system(size: 9, weight: .bold))
                            .foregroundStyle(state == .blocked ? p.amber : p.danger)
                            .padding(.horizontal, 4.5)
                            .padding(.vertical, 1)
                            .background(
                                (state == .blocked ? p.amberBg : p.dangerBg),
                                in: Capsule()
                            )
                            .overlay(
                                Capsule().stroke(
                                    state == .blocked ? p.amberBorder : p.dangerBorder,
                                    lineWidth: 0.75
                                )
                            )
                    } else if state == .finished, let code = terminal.exitCode {
                        Text("exit \(code)")
                            .font(.system(size: 9.5, design: .monospaced))
                            .foregroundStyle(code == 0 ? p.subtle : p.danger)
                    } else if isOpenInAnyPane && !isHovered {
                        Image(systemName: "rectangle.inset.filled")
                            .font(.system(size: 9))
                            .foregroundStyle(isActiveInFocusedPane ? p.accent : p.subtle)
                    }
                }

                Text(terminal.subtitle)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(state == .blocked ? p.ink.opacity(0.75) : p.subtle)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }

            if isHovered {
                Button {
                    onSplit(.horizontal)
                } label: {
                    Image(systemName: "rectangle.split.2x1")
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(p.muted)
                        .frame(width: 22, height: 22)
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
                .help(isChinese ? "在新分屏中打开 (⌘+点击)" : "Open in Split Pane (⌘+Click)")
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(rowBackground(p: p, state: state))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .stroke(rowBorder(p: p, state: state), lineWidth: 1)
        )
        .contentShape(Rectangle())
        .onTapGesture {
            let cmdHeld = NSEvent.modifierFlags.contains(.command)
            onSelect(cmdHeld)
        }
        .onHover { hovering in
            isHovered = hovering
        }
        .contextMenu {
            Button(isChinese ? "在当前窗格打开" : "Open in Active Pane") {
                onSelect(false)
            }
            Button(isChinese ? "左右分屏打开" : "Open in Split Right") {
                onSplit(.horizontal)
            }
            Button(isChinese ? "上下分屏打开" : "Open in Split Down") {
                onSplit(.vertical)
            }
            Divider()
            if terminal.isLive {
                Button(isChinese ? "发送中断 (Ctrl+C)" : "Interrupt (Ctrl+C)") {
                    onInterrupt()
                }
                Button(isChinese ? "终止终端" : "Kill Terminal", role: .destructive) {
                    onKill()
                }
            } else {
                Button(isChinese ? "移除记录" : "Remove Finished Terminal", role: .destructive) {
                    onRemove()
                }
            }
        }
    }

    private func rowBackground(p: AppPalette, state: AgentWorkState) -> Color {
        if isActiveInFocusedPane {
            return p.surfaceActive
        }
        if isHovered {
            return p.surfaceHover
        }
        if state == .blocked {
            return p.amberBg.opacity(p.isDark ? 0.55 : 0.45)
        }
        return .clear
    }

    private func rowBorder(p: AppPalette, state: AgentWorkState) -> Color {
        if isActiveInFocusedPane {
            return p.accent.opacity(0.45)
        }
        if state == .blocked {
            return p.amberBorder.opacity(0.8)
        }
        return .clear
    }
}

// MARK: - New Terminal / Agent Sheet

public enum NewTerminalLaunchMode: String, CaseIterable, Identifiable, Sendable {
    case template
    case customCommand

    public var id: String { rawValue }
}

/// Modal sheet to launch a new `hc` template or custom shell/command on any connected machine.
public struct NewAgentTerminalSheet: View {
    public let machines: [AgentMachineDTO]
    public let palette: AppPalette
    public let isChinese: Bool
    public let onCancel: () -> Void
    public let onSubmit: (NewAgentTerminalRequest) -> Void

    @State private var selectedMachineId: String
    @State private var launchMode: NewTerminalLaunchMode
    @State private var selectedTemplateName: String
    @State private var customCommand: String
    @State private var workingDirectory: String
    @State private var sessionName: String
    @State private var initialPrompt: String

    public init(
        machines: [AgentMachineDTO],
        initialMachineId: String? = nil,
        initialTemplateName: String? = nil,
        palette: AppPalette,
        isChinese: Bool = false,
        onCancel: @escaping () -> Void,
        onSubmit: @escaping (NewAgentTerminalRequest) -> Void
    ) {
        self.machines = machines
        self.palette = palette
        self.isChinese = isChinese
        self.onCancel = onCancel
        self.onSubmit = onSubmit

        let defaultMachine = machines.first(where: { $0.machineId == initialMachineId })
            ?? machines.first(where: \.isConnected)
            ?? machines.first
        let defaultMachineId = defaultMachine?.machineId ?? "local"
        let availableTemplates = defaultMachine?.templates ?? []
        let resolvedTemplate = availableTemplates.first(where: { $0.name == initialTemplateName })?.name
            ?? availableTemplates.first?.name
            ?? ""

        self._selectedMachineId = State(initialValue: defaultMachineId)
        self._launchMode = State(initialValue: availableTemplates.isEmpty ? .customCommand : .template)
        self._selectedTemplateName = State(initialValue: resolvedTemplate)
        self._customCommand = State(initialValue: "")
        self._workingDirectory = State(initialValue: "")
        self._sessionName = State(initialValue: "")
        self._initialPrompt = State(initialValue: "")
    }

    private var selectedMachine: AgentMachineDTO? {
        machines.first { $0.machineId == selectedMachineId }
    }

    private var canSubmit: Bool {
        guard !selectedMachineId.isEmpty else { return false }
        if launchMode == .template {
            return !selectedTemplateName.isEmpty
        }
        return true
    }

    public var body: some View {
        let p = palette
        VStack(alignment: .leading, spacing: 16) {
            // Sheet header
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(isChinese ? "新建终端 / 智能体" : "New Terminal / Agent")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(p.ink)
                    Text(
                        isChinese
                            ? "选择目标主机、模板或自定义命令启动新的交互会话。"
                            : "Choose a target machine and launch a template or custom command."
                    )
                    .font(.system(size: 12))
                    .foregroundStyle(p.muted)
                }
                Spacer()
                Button(action: onCancel) {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(p.muted)
                        .frame(width: 24, height: 24)
                }
                .buttonStyle(.hoverGhost(shape: .circle))
            }

            Divider().overlay(p.border)

            // Target machine picker
            VStack(alignment: .leading, spacing: 6) {
                Text(isChinese ? "目标主机" : "Target Machine")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(p.muted)

                Picker("", selection: $selectedMachineId) {
                    ForEach(machines) { machine in
                        HStack {
                            Text(machine.isLocal ? "\(machine.displayName) (\(isChinese ? "本机" : "Local"))" : machine.displayName)
                        }
                        .tag(machine.machineId)
                    }
                }
                .labelsHidden()
                .pickerStyle(.menu)
                .onChange(of: selectedMachineId) { _, _ in
                    let templates = selectedMachine?.templates ?? []
                    if templates.isEmpty {
                        launchMode = .customCommand
                        selectedTemplateName = ""
                    } else if !templates.contains(where: { $0.name == selectedTemplateName }) {
                        selectedTemplateName = templates[0].name
                    }
                }
            }

            // Mode switch: Template vs Custom Command
            HStack(spacing: 6) {
                modeTabButton(
                    title: isChinese ? "hc 模板" : "hc Template",
                    mode: .template,
                    disabled: (selectedMachine?.templates.isEmpty ?? true),
                    p: p
                )
                modeTabButton(
                    title: isChinese ? "自定义命令 / Shell" : "Custom Command / Shell",
                    mode: .customCommand,
                    disabled: false,
                    p: p
                )
                Spacer()
            }

            if launchMode == .template, let templates = selectedMachine?.templates, !templates.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    Text(isChinese ? "选择模板" : "Template")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(p.muted)

                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                        ForEach(templates) { tmpl in
                            let chosen = selectedTemplateName == tmpl.name
                            Button {
                                selectedTemplateName = tmpl.name
                            } label: {
                                VStack(alignment: .leading, spacing: 3) {
                                    HStack(spacing: 5) {
                                        Text(tmpl.name)
                                            .font(.system(size: 12, weight: .semibold, design: .monospaced))
                                            .foregroundStyle(p.ink)
                                        Spacer()
                                        if chosen {
                                            Image(systemName: "checkmark.circle.fill")
                                                .font(.system(size: 12))
                                                .foregroundStyle(p.accent)
                                        }
                                    }
                                    Text(tmpl.description.isEmpty ? tmpl.command : tmpl.description)
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(p.muted)
                                        .lineLimit(2)
                                        .multilineTextAlignment(.leading)
                                }
                                .padding(9)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .background(
                                    chosen ? p.surfaceActive : p.surface,
                                    in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                                )
                                .overlay(
                                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                                        .stroke(chosen ? p.accent : p.border, lineWidth: chosen ? 1.25 : 1)
                                )
                            }
                            .buttonStyle(.hoverSurface(shape: .roundedRect(7), showHoverBorder: false))
                        }
                    }
                }
            } else {
                formField(
                    label: isChinese ? "命令（留空使用默认 Shell）" : "Command (leave empty for default shell)",
                    placeholder: isChinese ? "例如：claude --model sonnet 或 /bin/zsh -l" : "e.g. claude --model sonnet or /bin/zsh -l",
                    text: $customCommand,
                    monospaced: true,
                    p: p
                )
            }

            // Working directory + optional name
            HStack(spacing: 10) {
                formField(
                    label: isChinese ? "工作目录（可选）" : "Working Directory (optional)",
                    placeholder: "~/code/project",
                    text: $workingDirectory,
                    monospaced: true,
                    p: p
                )
                formField(
                    label: isChinese ? "会话名称（可选）" : "Session Name (optional)",
                    placeholder: "fix-auth-race",
                    text: $sessionName,
                    monospaced: false,
                    p: p
                )
            }

            formField(
                label: isChinese ? "初始提示词（可选）" : "Initial Prompt (optional)",
                placeholder: isChinese ? "输入要交给智能体的初始任务说明…" : "Describe the initial task for the coding agent...",
                text: $initialPrompt,
                monospaced: false,
                p: p
            )

            Divider().overlay(p.border)

            // Footer buttons
            HStack {
                Spacer()
                Button(action: onCancel) {
                    Text(isChinese ? "取消" : "Cancel")
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(p.muted)
                        .padding(.horizontal, 14)
                        .frame(height: 30)
                        .background(p.surface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).stroke(p.border, lineWidth: 1))
                }
                .buttonStyle(.hoverSurface(shape: .roundedRect(7)))

                Button {
                    let req = NewAgentTerminalRequest(
                        machineId: selectedMachineId,
                        template: launchMode == .template ? selectedTemplateName : nil,
                        command: launchMode == .customCommand ? (customCommand.isEmpty ? nil : customCommand) : nil,
                        cwd: workingDirectory.isEmpty ? nil : workingDirectory,
                        name: sessionName.isEmpty ? nil : sessionName,
                        initialPrompt: initialPrompt.isEmpty ? nil : initialPrompt
                    )
                    onSubmit(req)
                } label: {
                    Label(isChinese ? "启动终端" : "Launch Terminal", systemImage: "play.fill")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(p.ctaText)
                        .padding(.horizontal, 16)
                        .frame(height: 30)
                        .background(p.ctaBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))
                .disabled(!canSubmit)
            }
        }
        .padding(20)
        .frame(width: 500)
        .background(p.canvas)
    }

    private func modeTabButton(title: String, mode: NewTerminalLaunchMode, disabled: Bool, p: AppPalette) -> some View {
        let active = launchMode == mode
        return Button {
            launchMode = mode
        } label: {
            Text(title)
                .font(.system(size: 11.5, weight: active ? .semibold : .medium))
                .foregroundStyle(active ? p.ink : p.muted)
                .padding(.horizontal, 10)
                .frame(height: 26)
                .background(
                    active ? p.surfaceActive : p.surface,
                    in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .stroke(active ? p.accent.opacity(0.6) : p.border, lineWidth: 1)
                )
        }
        .buttonStyle(.hoverSurface(shape: .roundedRect(6), showHoverBorder: false))
        .disabled(disabled)
    }

    private func formField(
        label: String,
        placeholder: String,
        text: Binding<String>,
        monospaced: Bool,
        p: AppPalette
    ) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(label)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(p.muted)
            TextField(placeholder, text: text)
                .textFieldStyle(.plain)
                .font(.system(size: 12, design: monospaced ? .monospaced : .default))
                .foregroundStyle(p.ink)
                .padding(.horizontal, 9)
                .frame(height: 30)
                .background(p.inputBg, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).stroke(p.border, lineWidth: 1))
        }
    }
}

// MARK: - File-Drop Landed-Path Toast Banner

/// Inline toast banner shown when `terminal.put` finishes transferring a dropped file onto a target host.
public struct AgentFilePutBannerView: View {
    public let result: AgentFilePutResultDTO
    public let palette: AppPalette
    public let isChinese: Bool
    public let copied: Bool
    public let onCopyPath: (String) -> Void
    public let onDismiss: () -> Void

    public init(
        result: AgentFilePutResultDTO,
        palette: AppPalette,
        isChinese: Bool = false,
        copied: Bool = false,
        onCopyPath: @escaping (String) -> Void,
        onDismiss: @escaping () -> Void
    ) {
        self.result = result
        self.palette = palette
        self.isChinese = isChinese
        self.copied = copied
        self.onCopyPath = onCopyPath
        self.onDismiss = onDismiss
    }

    public var body: some View {
        let p = palette
        let isOk = result.isSuccess

        HStack(spacing: 10) {
            Image(systemName: isOk ? "arrow.down.doc.fill" : "exclamationmark.triangle.fill")
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(isOk ? p.online : p.danger)

            VStack(alignment: .leading, spacing: 2) {
                if let path = result.path, isOk {
                    HStack(spacing: 6) {
                        Text(isChinese ? "文件已送达目标主机" : "File landed on remote host")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(p.ink)
                        if !result.formattedByteCount.isEmpty {
                            Text(result.formattedByteCount)
                                .font(.system(size: 10.5, design: .monospaced))
                                .foregroundStyle(p.subtle)
                        }
                    }
                    Text(path)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(p.muted)
                        .lineLimit(1)
                        .truncationMode(.middle)
                } else {
                    Text(isChinese ? "文件传输失败" : "File upload failed")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(p.danger)
                    Text(result.error ?? (isChinese ? "未知错误" : "Unknown error"))
                        .font(.system(size: 11))
                        .foregroundStyle(p.muted)
                        .lineLimit(2)
                }
            }

            if let path = result.path, isOk {
                Button {
                    onCopyPath(path)
                } label: {
                    Label(
                        copied ? (isChinese ? "已复制" : "Copied") : (isChinese ? "复制路径" : "Copy Path"),
                        systemImage: copied ? "checkmark" : "doc.on.doc"
                    )
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(copied ? p.online : p.ink)
                    .padding(.horizontal, 8)
                    .frame(height: 24)
                    .background(p.surface, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).stroke(p.border, lineWidth: 0.75))
                }
                .buttonStyle(.hoverSurface(shape: .roundedRect(5)))
            }

            Button(action: onDismiss) {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(p.subtle)
                    .frame(width: 22, height: 22)
            }
            .buttonStyle(.hoverGhost(shape: .circle))
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(p.hudBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .stroke(isOk ? p.hudBorder : p.dangerBorder, lineWidth: 1)
        )
        .shadow(color: .black.opacity(p.isDark ? 0.34 : 0.14), radius: 14, y: 5)
    }
}

// MARK: - Empty Split Leaf & Built-In Placeholder Views

private struct EmptySplitPaneView: View {
    let paneId: PaneID
    let isFocused: Bool
    let palette: AppPalette
    let isChinese: Bool
    let onLaunchNew: () -> Void

    var body: some View {
        let p = palette
        VStack(spacing: 10) {
            Image(systemName: "terminal")
                .font(.system(size: 22))
                .foregroundStyle(p.subtle)
            Text(isChinese ? "从左侧选择终端，或在此新建会话" : "Pick a terminal from the sidebar or start a new one")
                .font(.system(size: 12))
                .foregroundStyle(p.muted)
                .multilineTextAlignment(.center)
            Button(action: onLaunchNew) {
                Label(isChinese ? "新建终端 / 智能体" : "New Terminal / Agent", systemImage: "plus")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(p.ink)
                    .padding(.horizontal, 12)
                    .frame(height: 28)
                    .background(p.surface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).stroke(p.border, lineWidth: 1))
            }
            .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(p.canvas)
    }
}

/// Self-contained synthetic terminal preview view used when `AgentsConsoleView` is rendered
/// without an external `GhosttyTerminalView` (e.g., fixtures, previews, and unit tests).
public struct AgentTerminalPlaceholderView: View {
    public let machineName: String
    public let terminal: AgentTerminalDTO?
    public let terminalAddress: String
    public let isFocused: Bool
    public let palette: AppPalette

    public init(
        machineName: String,
        terminal: AgentTerminalDTO?,
        terminalAddress: String,
        isFocused: Bool,
        palette: AppPalette
    ) {
        self.machineName = machineName
        self.terminal = terminal
        self.terminalAddress = terminalAddress
        self.isFocused = isFocused
        self.palette = palette
    }

    public var body: some View {
        let bg = palette.isDark ? Color(hex: 0x0E0F12) : Color(hex: 0xFAFAFB)
        let fg = palette.isDark ? Color(hex: 0xE4E4E7) : Color(hex: 0x18181B)
        let dim = palette.isDark ? Color(hex: 0x71717A) : Color(hex: 0x6B7280)

        VStack(alignment: .leading, spacing: 6) {
            Text("$ \(terminal?.foreground?.argv.joined(separator: " ") ?? terminal?.argv.joined(separator: " ") ?? "hc attach \(terminalAddress)")")
                .font(.system(size: 12, weight: .medium, design: .monospaced))
                .foregroundStyle(palette.online)
            if let cwd = terminal?.shortCwd, !cwd.isEmpty {
                Text("cwd: \(cwd) · \(machineName)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(dim)
            }
            if let msg = terminal?.status?.msg, !msg.isEmpty {
                Text("[\(terminal?.effectiveWorkState.rawValue ?? "live")] \(msg)")
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(terminal?.effectiveWorkState == .blocked ? palette.amber : fg)
                    .padding(.top, 4)
            }
            Spacer(minLength: 0)
        }
        .padding(12)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(bg)
    }
}

/// Self-contained synthetic remote desktop placeholder view for standalone previews/fixtures.
public struct AgentDesktopPlaceholderView: View {
    public let machineName: String
    public let isFocused: Bool
    public let palette: AppPalette
    public let isChinese: Bool

    public init(
        machineName: String,
        isFocused: Bool,
        palette: AppPalette,
        isChinese: Bool = false
    ) {
        self.machineName = machineName
        self.isFocused = isFocused
        self.palette = palette
        self.isChinese = isChinese
    }

    public var body: some View {
        SyntheticDesktopView(
            hostTitle: machineName,
            hostAddress: "198.51.100.28:47821",
            isDark: palette.isDark,
            compactPreview: true
        )
    }
}
