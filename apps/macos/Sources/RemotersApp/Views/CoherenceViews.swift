import SwiftUI

public struct CoherenceWorkspaceView: View {
    @Bindable public var store: AppStore
    public let sessionId: UInt64
    public let coherence: CoherenceState
    public let palette: AppPalette

    private var s: L10nStrings { store.strings }

    @ViewBuilder
    public var body: some View {
        if let tab = store.session(for: sessionId) {
            let p = palette
            let topLevelWindows = coherence.windows.filter { !$0.isPopup }

            ZStack {
            VStack(spacing: 0) {
                // Top Coherence banner
                HStack(spacing: 10) {
                    HStack(spacing: 6) {
                        Circle().fill(p.online).frame(width: 7, height: 7)
                        Text(s.coherenceMode)
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(p.ink)
                        Text("· \(tab.title)")
                            .font(.system(size: 12))
                            .foregroundStyle(p.muted)
                    }
                    Spacer()
                    Text("\(tab.hostAddress) · \(topLevelWindows.count) windows")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(p.subtle)
                    Button {
                        store.toggleActiveCoherence()
                    } label: {
                        Text(s.coherenceFullDesktop)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(p.ink)
                            .padding(.horizontal, 10)
                            .frame(height: 25)
                            .background(p.surface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 6).stroke(p.border, lineWidth: 1))
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                }
                .padding(.horizontal, 16)
                .frame(height: 38)
                .background(p.sidebar)

                Divider().overlay(p.border)

                // Stage: either multi-window fixture preview stage OR live window cards
                if coherence.isFixtureStage {
                    coherenceFixtureStage(p: p)
                } else {
                    liveWindowCards(windows: topLevelWindows, tab: tab, p: p)
                }
            }
            .background(p.canvas)

            // Bottom-center floating Remote App Launcher Popover + Coherence Bar
            VStack(spacing: 10) {
                Spacer()
                if coherence.launcherOpen {
                    launcherPopover(apps: coherence.apps, tabId: tab.id, p: p)
                }
                floatingCoherenceBar(windows: topLevelWindows, tab: tab, p: p)
            }
            .padding(.bottom, 16)
        }
        }
    }

    private func coherenceFixtureStage(p: AppPalette) -> some View {
        let backdrop = p.isDark ? Color(hex: 0x0C1018) : Color(hex: 0xEFF2F7)
        let editorBg = p.isDark ? Color(hex: 0x151B27) : Color(hex: 0xFFFFFF)
        let editorSidebar = p.isDark ? Color(hex: 0x111621) : Color(hex: 0xF5F7FA)
        let termBg = p.isDark ? Color(hex: 0x10141C) : Color(hex: 0x181C24)
        let popupBg = p.isDark ? Color(hex: 0x1E2535) : Color(hex: 0xFFFFFF)

        let editorWin = coherence.windows.first { $0.windowId == 1001 }
        let popupWin = coherence.windows.first { $0.windowId == 1002 }
        let termWin = coherence.windows.first { $0.windowId == 1003 }

        return ZStack(alignment: .topLeading) {
            backdrop

            // Top-right badge
            HStack {
                Spacer()
                Text("198.51.100.14:47821 · Atlas Multi-Window Projection")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(p.subtle)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4)
                    .background(p.surface, in: Capsule())
                    .overlay(Capsule().stroke(p.border, lineWidth: 1))
                    .padding(.top, 12)
                    .padding(.trailing, 20)
            }

            // Projected Window #1: Visual Studio Code (focused, single native titlebar + hover drag pill)
            if let win = editorWin {
                ZStack(alignment: .top) {
                    VStack(spacing: 0) {
                        // Native Windows app titlebar (no redundant macOS chrome strip)
                        HStack(spacing: 8) {
                            HStack(spacing: 6) {
                                Image(systemName: "chevron.left.forwardslash.chevron.right")
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundStyle(p.accent)
                                Text(win.title)
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(p.ink)
                                    .lineLimit(1)
                            }
                            Spacer()
                            HStack(spacing: 12) {
                                Image(systemName: "minus").font(.system(size: 9))
                                Image(systemName: "square").font(.system(size: 8.5))
                                Image(systemName: "xmark").font(.system(size: 9))
                            }
                            .foregroundStyle(p.muted)
                        }
                        .padding(.horizontal, 10)
                        .frame(height: 28)
                        .background(p.surface)
                        Divider().overlay(p.border)

                        HStack(spacing: 0) {
                            VStack(alignment: .leading, spacing: 6) {
                                Text("EXPLORER")
                                    .font(.system(size: 9.5, weight: .semibold))
                                    .foregroundStyle(p.subtle)
                                Text("coherence.rs").font(.system(size: 11.5)).foregroundStyle(p.ink)
                                Text("atlas_capture.rs").font(.system(size: 11.5)).foregroundStyle(p.muted)
                                Text("macos.rs").font(.system(size: 11.5)).foregroundStyle(p.muted)
                                Text("windows.rs").font(.system(size: 11.5)).foregroundStyle(p.muted)
                                Spacer()
                            }
                            .padding(10)
                            .frame(width: 130, alignment: .leading)
                            .background(editorSidebar)

                            Divider().overlay(p.border)

                            VStack(alignment: .leading, spacing: 6) {
                                Text("pub enum CoherenceHostEvent {")
                                    .foregroundStyle(p.accent)
                                Text("    Snapshot { atlas_width, windows },")
                                    .foregroundStyle(p.ink)
                                Text("    AppsList { apps },")
                                    .foregroundStyle(p.ink)
                                Text("    ModeChanged { enabled },")
                                    .foregroundStyle(p.ink)
                                Text("}")
                                    .foregroundStyle(p.accent)
                                Text("// Zero-copy Atlas CVPixelBuffer crop per NSWindow")
                                    .font(.system(size: 10.5, design: .monospaced))
                                    .foregroundStyle(p.subtle)
                                    .padding(.top, 6)
                                Spacer()
                            }
                            .font(.system(size: 11.5, design: .monospaced))
                            .padding(14)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(editorBg)
                        }
                    }

                    // Hover-only micro drag pill preview at top-center edge
                    Capsule()
                        .fill(Color.black.opacity(p.isDark ? 0.65 : 0.45))
                        .overlay(Capsule().stroke(Color.white.opacity(0.45), lineWidth: 0.75))
                        .frame(width: 36, height: 4.5)
                        .padding(.top, 3)
                }
                .frame(width: 540, height: 320)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(p.accent.opacity(0.75), lineWidth: 1))
                .shadow(color: .black.opacity(p.isDark ? 0.45 : 0.16), radius: 18, y: 8)
                .offset(x: 28, y: 24)
            }

            // Projected Child Popup #1002 (owner = 1001)
            if let popup = popupWin {
                VStack(alignment: .leading, spacing: 4) {
                    Text(popup.title)
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(p.subtle)
                        .padding(.horizontal, 8)
                        .padding(.top, 6)
                    ForEach(["Rename Symbol", "Extract Function", "Go to Definition", "Format Document"], id: \.self) { item in
                        Text(item)
                            .font(.system(size: 11.5))
                            .foregroundStyle(p.ink)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(
                                item == "Extract Function"
                                    ? RoundedRectangle(cornerRadius: 5).fill(p.accent.opacity(0.16))
                                    : RoundedRectangle(cornerRadius: 5).fill(Color.clear)
                            )
                    }
                }
                .padding(.bottom, 6)
                .frame(width: 196)
                .background(popupBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(p.border, lineWidth: 1))
                .shadow(color: .black.opacity(0.24), radius: 12, y: 5)
                .offset(x: 290, y: 120)
            }

            // Projected Window #2: Windows Terminal (native integrated tab strip, no double titlebar)
            if let term = termWin {
                VStack(spacing: 0) {
                    HStack(spacing: 8) {
                        HStack(spacing: 6) {
                            Image(systemName: "terminal")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(Color(hex: 0x34D399))
                            Text(term.title)
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(Color.white.opacity(0.88))
                                .lineLimit(1)
                        }
                        .padding(.horizontal, 8)
                        .frame(height: 22)
                        .background(termBg, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                        Spacer()
                        HStack(spacing: 12) {
                            Image(systemName: "minus").font(.system(size: 8.5))
                            Image(systemName: "square").font(.system(size: 8))
                            Image(systemName: "xmark").font(.system(size: 8.5))
                        }
                        .foregroundStyle(Color.white.opacity(0.55))
                    }
                    .padding(.horizontal, 8)
                    .frame(height: 28)
                    .background(Color(hex: 0x1A202C))

                    VStack(alignment: .leading, spacing: 5) {
                        Text("PS C:\\remoters> cargo test -p remoters-desktop-engine")
                            .foregroundStyle(Color(hex: 0x34D399))
                        Text("running 28 tests")
                            .foregroundStyle(Color.white.opacity(0.75))
                        Text("test coherence::atlas_window_crop ... ok")
                            .foregroundStyle(Color.white.opacity(0.85))
                        Text("test video::srgb_sdr_and_pq_hdr ... ok")
                            .foregroundStyle(Color.white.opacity(0.85))
                        Text("test result: ok. 28 passed; 0 failed")
                            .foregroundStyle(Color(hex: 0x60A5FA))
                        Spacer()
                    }
                    .font(.system(size: 11, design: .monospaced))
                    .padding(12)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
                    .background(termBg)
                }
                .frame(width: 460, height: 228)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10).stroke(p.border, lineWidth: 1))
                .shadow(color: .black.opacity(p.isDark ? 0.42 : 0.14), radius: 16, y: 6)
                .offset(x: 684, y: 58)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func liveWindowCards(windows: [CoherenceWindowDescriptor], tab: SessionTabState, p: AppPalette) -> some View {
        ScrollView {
            if windows.isEmpty {
                VStack(spacing: 10) {
                    Image(systemName: "macwindow.on.rectangle")
                        .font(.system(size: 28))
                        .foregroundStyle(p.subtle)
                    Text(s.coherenceNoWindows)
                        .font(.system(size: 14, weight: .medium))
                        .foregroundStyle(p.ink)
                    Text(s.coherenceNoWindowsHint)
                        .font(.system(size: 12))
                        .foregroundStyle(p.muted)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 400)
                }
                .padding(.top, 120)
            } else {
                VStack(spacing: 8) {
                    ForEach(windows) { win in
                        HStack(spacing: 12) {
                            Circle()
                                .fill(win.isFocused ? p.online : p.muted)
                                .frame(width: 8, height: 8)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(win.title.isEmpty ? win.appName : win.title)
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .foregroundStyle(p.ink)
                                    .lineLimit(1)
                                Text("\(win.appName) · \(win.bounds.width) × \(win.bounds.height)")
                                    .font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(p.subtle)
                            }
                            Spacer()
                            Button {
                                store.focusCoherenceWindow(sessionId: tab.id, windowId: win.windowId)
                            } label: {
                                Text(win.state == .minimized ? s.coherenceRestore : s.coherenceFocus)
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(p.ink)
                                    .padding(.horizontal, 10)
                                    .frame(height: 26)
                                    .background(p.surfaceHover, in: RoundedRectangle(cornerRadius: 6))
                            }
                            .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                        }
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                        .background(p.surface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .stroke(win.isFocused ? p.accent : p.border, lineWidth: 1)
                        )
                    }
                }
                .frame(maxWidth: 720)
                .padding(24)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func launcherPopover(apps: [CoherenceAppEntry], tabId: UInt64, p: AppPalette) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(s.coherenceRemoteApps)
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(p.ink)
                Spacer()
                Text("\(apps.count)")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.subtle)
            }
            .padding(.horizontal, 8)
            .padding(.top, 4)

            Divider().overlay(p.hudDivider)

            LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 6) {
                ForEach(apps) { app in
                    Button {
                        store.bridge.sendCoherenceCommand(
                            sessionId: tabId,
                            command: ["type": "launch_app", "app_id": app.id]
                        )
                        store.updateActiveSession { $0.coherence?.launcherOpen = false }
                    } label: {
                        HStack(spacing: 7) {
                            Image(systemName: "app.dashed")
                                .font(.system(size: 13))
                                .foregroundStyle(p.accent)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(app.name)
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(p.ink)
                                    .lineLimit(1)
                                Text(app.execHint)
                                    .font(.system(size: 9.5, design: .monospaced))
                                    .foregroundStyle(p.subtle)
                                    .lineLimit(1)
                            }
                            Spacer(minLength: 2)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 6)
                        .background(p.hudCardBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
                }
            }
        }
        .padding(8)
        .frame(width: 380)
        .background(p.hudBg, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12).stroke(p.hudBorder, lineWidth: 1))
        .shadow(color: .black.opacity(0.32), radius: 18, y: 6)
    }

    private func floatingCoherenceBar(windows: [CoherenceWindowDescriptor], tab: SessionTabState, p: AppPalette) -> some View {
        HStack(spacing: 8) {
            Button {
                store.updateActiveSession { $0.coherence?.launcherOpen.toggle() }
            } label: {
                Label(s.coherenceApps, systemImage: "square.grid.2x2")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(p.ctaText)
                    .padding(.horizontal, 11)
                    .frame(height: 28)
                    .background(p.ctaBg, in: Capsule())
            }
            .buttonStyle(.hoverPrimary(shape: .capsule))

            Divider().frame(height: 16).overlay(p.hudDivider)

            ForEach(windows.prefix(5)) { win in
                let isMinimized = win.state == .minimized
                Button {
                    if isMinimized {
                        store.bridge.sendCoherenceCommand(
                            sessionId: tab.id,
                            command: ["type": "set_window_state", "window_id": win.windowId, "state": "normal"]
                        )
                    }
                    store.focusCoherenceWindow(sessionId: tab.id, windowId: win.windowId)
                } label: {
                    CoherenceDockWindowPillContent(window: win, palette: p)
                }
                .buttonStyle(.hoverSurface(shape: .capsule))
            }

            Divider().frame(height: 16).overlay(p.hudDivider)

            Button {
                store.toggleActiveCoherence()
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: "macwindow")
                        .font(.system(size: 11, weight: .medium))
                    Text(s.coherenceFullDesktop)
                        .font(.system(size: 11.5, weight: .medium))
                }
                .foregroundStyle(p.ink)
                .padding(.horizontal, 10)
                .frame(height: 26)
                .background(
                    Capsule().fill(p.isDark ? Color.white.opacity(0.12) : Color(hex: 0x18181B, alpha: 0.075))
                )
                .overlay(Capsule().stroke(p.hudBorder, lineWidth: 1))
            }
            .buttonStyle(.hoverSurface(shape: .capsule))
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(p.hudBg, in: Capsule())
        .overlay(Capsule().stroke(p.hudBorder, lineWidth: 1))
        .shadow(color: .black.opacity(0.30), radius: 16, y: 6)
    }
}

/// Shared high-contrast pill body used in both the live floating `CoherenceDockBarView`
/// and the fixture preview bar in `CoherenceWorkspaceView`.
struct CoherenceDockWindowPillContent: View {
    let window: CoherenceWindowDescriptor
    let palette: AppPalette

    var body: some View {
        let p = palette
        let isMinimized = window.state == .minimized
        let isFocused = window.isFocused && !isMinimized
        let label = window.appName.isEmpty
            ? (window.title.isEmpty ? "Window" : window.title)
            : window.appName

        HStack(spacing: 5) {
            if isMinimized {
                Circle()
                    .strokeBorder(p.muted, lineWidth: 1.3)
                    .frame(width: 6, height: 6)
            } else {
                let dotColor = isFocused
                    ? p.online
                    : (p.isDark ? Color(hex: 0x94A3B8) : Color(hex: 0x64748B))
                Circle()
                    .fill(dotColor)
                    .frame(width: 6, height: 6)
            }
            Text(label)
                .font(.system(size: 11.5, weight: isFocused ? .semibold : (isMinimized ? .regular : .medium)))
                .foregroundStyle(
                    isMinimized
                        ? (p.isDark ? Color(hex: 0xD4D4D8) : Color(hex: 0x3F3F46))
                        : p.ink
                )
                .lineLimit(1)
                .frame(maxWidth: 128, alignment: .leading)
                .fixedSize(horizontal: true, vertical: false)
        }
        .padding(.horizontal, 9)
        .frame(height: 26)
        .background {
            if isMinimized {
                Capsule().fill(p.isDark ? Color.white.opacity(0.06) : Color(hex: 0x18181B, alpha: 0.04))
            } else if isFocused {
                Capsule().fill(p.isDark ? Color(hex: 0x2563EB, alpha: 0.34) : Color(hex: 0xDBEAFE))
            } else {
                Capsule().fill(p.isDark ? Color.white.opacity(0.11) : Color(hex: 0x18181B, alpha: 0.065))
            }
        }
        .overlay {
            if isMinimized {
                let dashColor = p.isDark ? Color.white.opacity(0.38) : Color(hex: 0x18181B, alpha: 0.30)
                Capsule().stroke(dashColor, style: StrokeStyle(lineWidth: 1, dash: [3, 2]))
            } else if isFocused {
                Capsule().stroke(p.accent.opacity(p.isDark ? 0.85 : 0.70), lineWidth: 1.2)
            } else {
                let idleBorder = p.isDark ? Color.white.opacity(0.14) : Color(hex: 0x18181B, alpha: 0.11)
                Capsule().stroke(idleBorder, lineWidth: 0.75)
            }
        }
        .contentShape(Capsule())
    }
}
