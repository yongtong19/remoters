import SwiftUI

public struct ControlCenterPopover: View {
    @Bindable public var store: AppStore
    public let sessionId: UInt64
    public let palette: AppPalette

    private var s: L10nStrings { store.strings }

    @ViewBuilder
    public var body: some View {
        if let tab = store.session(for: sessionId) {
            let p = palette

            ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                // Header card: session title + switch session + telemetry summary + gamepad + pin stats
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 7) {
                        Circle()
                            .fill(tab.status == .live ? p.online : p.amber)
                            .frame(width: 7, height: 7)
                        Text(tab.title)
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(p.ink)
                            .lineLimit(1)
                        Spacer()
                        if store.sessions.count > 1 || store.isFullScreen {
                            Button {
                                toggleInset(.sessions)
                            } label: {
                                HStack(spacing: 3) {
                                    Text(s.switchSession)
                                        .font(.system(size: 10.5, weight: .medium))
                                    Image(systemName: tab.activeInset == .sessions ? "chevron.down" : "chevron.right")
                                        .font(.system(size: 9))
                                }
                                .foregroundStyle(p.muted)
                                .padding(.horizontal, 6)
                                .frame(height: 20)
                                .background(p.hudBadgeBg, in: RoundedRectangle(cornerRadius: 5))
                            }
                            .buttonStyle(.hoverSurface(shape: .roundedRect(5)))
                        }
                    }

                    HStack(spacing: 6) {
                        Button {
                            toggleInset(.stats)
                        } label: {
                            HStack(spacing: 4) {
                                Text(String(format: "%.0f fps · %@ · %@", tab.telemetry.fps, Formatters.latency(tab.telemetry.e2eMs), tab.telemetry.codec))
                                    .font(.system(size: 11, design: .monospaced).monospacedDigit())
                                    .foregroundStyle(p.muted)
                                    .lineLimit(1)
                                Image(systemName: tab.activeInset == .stats ? "chevron.down" : "chevron.right")
                                    .font(.system(size: 9))
                                    .foregroundStyle(p.subtle)
                            }
                            .padding(.horizontal, 2)
                            .padding(.vertical, 1)
                        }
                        .buttonStyle(.hoverGhost(shape: .roundedRect(5)))

                        Spacer()

                        if tab.telemetry.connectedGamepads > 0 {
                            HStack(spacing: 4) {
                                Circle().fill(p.online).frame(width: 5, height: 5)
                                Text(s.fmtGamepads(tab.telemetry.connectedGamepads))
                                    .font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(p.ink)
                            }
                            .padding(.horizontal, 5)
                            .frame(height: 20)
                            .background(p.hudBadgeActiveBg, in: RoundedRectangle(cornerRadius: 5))
                        }

                        Button {
                            store.updateActiveSession { $0.statsHudPinned.toggle() }
                        } label: {
                            Image(systemName: "gauge.with.dots.needle.67percent")
                                .font(.system(size: 11))
                                .foregroundStyle(tab.statsHudPinned ? p.online : p.ink)
                                .frame(width: 22, height: 22)
                                .background(
                                    RoundedRectangle(cornerRadius: 5)
                                        .fill(tab.statsHudPinned ? p.hudBadgeActiveBg : p.hudBadgeBg)
                                )
                        }
                        .buttonStyle(.hoverSurface(shape: .roundedRect(5)))
                        .help(tab.statsHudPinned ? s.hideStatsOverlay : s.pinStatsOverlay)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.top, 5)
                .padding(.bottom, 4)

                Divider().overlay(p.hudDivider).padding(.vertical, 2)

                if tab.activeInset == .sessions {
                    sessionsInset(tab, p: p)
                }

                if tab.activeInset == .stats {
                    statsInset(tab.telemetry, p: p)
                    Divider().overlay(p.hudDivider).padding(.vertical, 2)
                }

                // 4 Quick Toggle Tiles: Sound, Mic, Privacy, Fullscreen
                HStack(spacing: 5) {
                    quickTile(
                        icon: tab.audioMuted ? "speaker.slash.fill" : "speaker.wave.2.fill",
                        label: s.menuTileAudio,
                        active: !tab.audioMuted,
                        accentTint: nil,
                        p: p
                    ) {
                        store.toggleActiveAudioMute()
                    }
                    quickTile(
                        icon: tab.micEnabled ? "mic.fill" : "mic.slash",
                        label: s.menuTileMic,
                        active: tab.micEnabled,
                        accentTint: tab.micEnabled ? p.online : nil,
                        p: p
                    ) {
                        store.toggleActiveMic()
                    }
                    quickTile(
                        icon: tab.remotePrivacyScreen ? "eye.slash.fill" : "eye",
                        label: s.menuTilePrivacy,
                        active: tab.remotePrivacyScreen,
                        accentTint: tab.remotePrivacyScreen ? p.online : nil,
                        p: p
                    ) {
                        store.toggleActivePrivacy()
                    }
                    quickTile(
                        icon: store.isFullScreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                        label: s.menuTileFullscreen,
                        active: store.isFullScreen,
                        accentTint: nil,
                        p: p
                    ) {
                        store.toggleFullScreen()
                    }
                }
                .padding(.top, 2)

                // Actions Section
                sectionHeader(s.menuSectionActions, p: p)

                menuRow(
                    icon: "keyboard",
                    label: tab.controlling ? s.releaseInput : s.takeControl,
                    tint: p.ink,
                    trailing: Text("⌃⌥⎋").font(.system(size: 10.5, design: .monospaced)).foregroundStyle(p.subtle),
                    p: p
                ) {
                    store.updateActiveSession { $0.controlling.toggle() }
                }

                if tab.hostDisplays.count >= 2 {
                    let activeName = tab.hostDisplays.first { $0.id == tab.activeDisplayId }?.label ?? ""
                    menuRow(
                        icon: "display.2",
                        label: s.switchDisplay,
                        tint: p.ink,
                        trailing: HStack(spacing: 4) {
                            Text(activeName).font(.system(size: 11)).foregroundStyle(p.subtle).lineLimit(1)
                            Image(systemName: tab.activeInset == .displays ? "chevron.down" : "chevron.right")
                                .font(.system(size: 10))
                                .foregroundStyle(p.subtle)
                        },
                        p: p
                    ) {
                        toggleInset(.displays)
                    }
                    if tab.activeInset == .displays {
                        displayInset(tab, p: p)
                    }
                }

                menuRow(
                    icon: "macwindow.on.rectangle",
                    label: tab.coherence != nil ? s.coherenceFullDesktop : s.coherenceMode,
                    tint: tab.coherence != nil ? p.online : p.ink,
                    trailing: Group {
                        if tab.coherence != nil {
                            HStack(spacing: 4) {
                                Circle().fill(p.online).frame(width: 6, height: 6)
                                Text(s.coherenceOn).font(.system(size: 10.5, weight: .medium)).foregroundStyle(p.online)
                            }
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(p.hudBadgeActiveBg, in: RoundedRectangle(cornerRadius: 4))
                        } else {
                            Text("⌘⇧C").font(.system(size: 10.5, design: .monospaced)).foregroundStyle(p.subtle)
                        }
                    },
                    p: p
                ) {
                    store.toggleActiveCoherence()
                }

                menuRow(
                    icon: "clock.arrow.circlepath",
                    label: s.instantReplay,
                    tint: tab.rewind != nil ? p.accent : p.ink,
                    trailing: HStack(spacing: 4) {
                        if tab.rewind != nil {
                            Text(s.replayActive)
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(p.accent)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(p.accent.opacity(0.14), in: RoundedRectangle(cornerRadius: 4))
                        } else if tab.replayPreset.isEnabled {
                            Text("\(tab.replayPreset.rawValue)s")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(p.ink)
                        } else {
                            Text(s.replayOff)
                                .font(.system(size: 11))
                                .foregroundStyle(p.subtle)
                        }
                        Image(systemName: tab.activeInset == .replay ? "chevron.down" : "chevron.right")
                            .font(.system(size: 10))
                            .foregroundStyle(p.subtle)
                    },
                    p: p
                ) {
                    toggleInset(.replay)
                }

                if tab.activeInset == .replay {
                    replayInset(tab, p: p)
                }

                // Settings Section
                sectionHeader(s.menuSectionSettings, p: p)

                let qualitySummary = "\(tab.telemetry.codec)\(tab.telemetry.hdr ? " HDR" : "") · \(tab.bitrateMbps.map { "\($0)M" } ?? s.optAuto)"
                menuRow(
                    icon: "slider.horizontal.3",
                    label: s.qualityAndDisplay,
                    tint: p.ink,
                    trailing: HStack(spacing: 4) {
                        Text(qualitySummary).font(.system(size: 11)).foregroundStyle(p.subtle).lineLimit(1)
                        Image(systemName: tab.activeInset == .quality ? "chevron.down" : "chevron.right")
                            .font(.system(size: 10))
                            .foregroundStyle(p.subtle)
                    },
                    p: p
                ) {
                    toggleInset(.quality)
                }

                if tab.activeInset == .quality {
                    qualityInset(tab, p: p)
                }

                menuRow(
                    icon: "eye.slash",
                    label: s.hideControlBar,
                    tint: p.ink,
                    trailing: Text("⌃⌥H").font(.system(size: 10.5, design: .monospaced)).foregroundStyle(p.subtle),
                    p: p
                ) {
                    store.updateActiveSession {
                        $0.controlBarHidden = true
                        $0.controlMenuOpen = false
                    }
                }

                Divider().overlay(p.hudDivider).padding(.vertical, 2)

                menuRow(
                    icon: "rectangle.portrait.and.arrow.right",
                    label: s.disconnect,
                    tint: p.danger,
                    trailing: EmptyView(),
                    isDanger: true,
                    p: p
                ) {
                    store.closeSession(tab.id)
                }
            }
            .padding(7)
        }
        .frame(width: 304)
        .frame(maxHeight: 540)
        .fixedSize(horizontal: false, vertical: true)
        .background(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .fill(p.hudBg)
                .shadow(color: .black.opacity(p.isDark ? 0.26 : 0.12), radius: 14, y: 4)
        )
        .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).stroke(p.hudBorder, lineWidth: 1))
        }
    }

    private func toggleInset(_ inset: MenuInset) {
        store.updateActiveSession { s in
            s.activeInset = (s.activeInset == inset) ? .none : inset
        }
    }

    private func sectionHeader(_ text: String, p: AppPalette) -> some View {
        Text(text)
            .font(.system(size: 10.5, weight: .medium))
            .foregroundStyle(p.subtle)
            .padding(.horizontal, 8)
            .padding(.top, 4)
    }

    private func quickTile(
        icon: String,
        label: String,
        active: Bool,
        accentTint: Color?,
        p: AppPalette,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            ZStack(alignment: .topTrailing) {
                VStack(spacing: 3) {
                    Image(systemName: icon)
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(accentTint ?? (active ? p.ink : p.muted))
                    Text(label)
                        .font(.system(size: 10.5, weight: active ? .medium : .regular))
                        .foregroundStyle(active ? p.ink : p.muted)
                        .lineLimit(1)
                }
                .frame(maxWidth: .infinity)
                .frame(height: 46)
                .background(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(active ? p.hudBadgeActiveBg : p.hudBadgeBg)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .stroke(accentTint ?? (active ? p.hudBorder : p.hudDivider), lineWidth: 1)
                )
                if let accentTint {
                    Circle().fill(accentTint).frame(width: 5, height: 5).padding(5)
                }
            }
        }
        .buttonStyle(.hoverSurface(shape: .roundedRect(8)))
    }

    @ViewBuilder
    private func menuRow<Trailing: View>(
        icon: String,
        label: String,
        tint: Color,
        trailing: Trailing,
        isDanger: Bool = false,
        p: AppPalette,
        action: @escaping () -> Void
    ) -> some View {
        let button = Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .font(.system(size: 12.5))
                    .foregroundStyle(tint)
                    .frame(width: 15)
                Text(label)
                    .font(.system(size: 12))
                    .foregroundStyle(tint)
                    .lineLimit(1)
                Spacer(minLength: 6)
                trailing
            }
            .padding(.horizontal, 8)
            .frame(height: 28)
            .contentShape(Rectangle())
        }
        if isDanger {
            button.buttonStyle(.hoverDanger(shape: .roundedRect(6), showBorder: false))
        } else {
            button.buttonStyle(.hoverGhost(shape: .roundedRect(6)))
        }
    }

    private func sessionsInset(_ currentTab: SessionTabState, p: AppPalette) -> some View {
        insetBox(p: p) {
            Button {
                store.updateActiveSession { $0.controlMenuOpen = false }
                store.activeTab = .home
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "house")
                        .font(.system(size: 11))
                        .foregroundStyle(p.muted)
                        .frame(width: 14)
                    Text(s.homeTab)
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(p.ink)
                    Spacer()
                }
                .padding(.horizontal, 6)
                .padding(.vertical, 4)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.hoverGhost(shape: .roundedRect(5)))

            ForEach(store.sessions) { item in
                let isCurrent = item.id == currentTab.id
                let dotColor: Color = switch item.status {
                case .live: p.online
                case .connecting, .reconnecting: p.amber
                case .closed: p.danger
                }
                Button {
                    store.updateActiveSession { $0.controlMenuOpen = false }
                    store.activeTab = .session(item.id)
                } label: {
                    HStack(spacing: 6) {
                        Circle().fill(dotColor).frame(width: 6, height: 6)
                            .frame(width: 14)
                        Text(item.title)
                            .font(.system(size: 11.5, weight: isCurrent ? .semibold : .regular))
                            .foregroundStyle(p.ink)
                            .lineLimit(1)
                        Spacer()
                        if isCurrent {
                            Image(systemName: "checkmark")
                                .font(.system(size: 10.5))
                                .foregroundStyle(p.ink)
                        }
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
            }
        }
    }

    private func insetBox<Content: View>(p: AppPalette, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            content()
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(p.hudCardBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(p.hudDivider, lineWidth: 1))
    }

    private func statsInset(_ t: SessionTelemetry, p: AppPalette) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            statLine(s.codec, "\(t.codec)\(t.hdr ? " HDR10" : " SDR")", p)
            statLine(s.frameRate, String(format: "%.1f fps", t.fps), p)
            statLine(s.bitrate, Formatters.bitrate(t.videoBps), p)
            statLine(s.e2eLatency, String(format: "%.1f · p95 %.1f ms", t.e2eMs, t.e2eP95Ms), p)
            statLine(s.encodeDecode, "\(Formatters.latency(t.encodeMs)) / \(Formatters.latency(t.decodeMs))", p)
            statLine(s.rttLoss, "\(Formatters.latency(t.rttMs)) · \(t.lostPackets) loss", p)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func statLine(_ k: String, _ v: String, _ p: AppPalette) -> some View {
        HStack {
            Text(k).font(.system(size: 11)).foregroundStyle(p.muted)
            Spacer()
            Text(v).font(.system(size: 11, weight: .medium, design: .monospaced)).foregroundStyle(p.ink)
        }
    }

    private func displayInset(_ tab: SessionTabState, p: AppPalette) -> some View {
        insetBox(p: p) {
            ForEach(tab.hostDisplays) { disp in
                let isActive = tab.activeDisplayId == disp.id
                Button {
                    store.updateActiveSession { $0.activeDisplayId = disp.id }
                    store.bridge.switchDisplay(sessionId: tab.id, displayId: disp.id)
                } label: {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(isActive ? p.online : p.subtle.opacity(0.4))
                            .frame(width: 6, height: 6)
                        Text(disp.label)
                            .font(.system(size: 11.5, weight: isActive ? .semibold : .regular))
                            .foregroundStyle(p.ink)
                        Text("· \(disp.width)×\(disp.height)")
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(p.subtle)
                        if disp.isVirtual {
                            Text(s.displayVirtualBadge)
                                .font(.system(size: 9.5, weight: .medium))
                                .foregroundStyle(p.muted)
                                .padding(.horizontal, 4)
                                .padding(.vertical, 1)
                                .background(p.hudBadgeBg, in: RoundedRectangle(cornerRadius: 3))
                        }
                        Spacer()
                        if isActive {
                            Image(systemName: "checkmark").font(.system(size: 10.5)).foregroundStyle(p.ink)
                        }
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
            }
        }
    }

    private func replayInset(_ tab: SessionTabState, p: AppPalette) -> some View {
        insetBox(p: p) {
            HStack {
                Text(s.replayBuffer).font(.system(size: 11)).foregroundStyle(p.muted)
                Spacer()
                Text(tab.replayPreset.isEnabled ? "\(tab.replayPreset.rawValue)s" : s.replayOff)
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundStyle(p.ink)
            }
            HStack(spacing: 4) {
                ForEach(ReplayDurationPreset.allCases) { preset in
                    let label = preset == .off ? s.replayOff : "\(preset.rawValue)s"
                    let selected = tab.replayPreset == preset
                    Button {
                        store.setActiveReplayPreset(preset)
                    } label: {
                        Text(label)
                            .font(.system(size: 11, weight: selected ? .semibold : .regular))
                            .foregroundStyle(selected ? p.ink : p.muted)
                            .frame(maxWidth: .infinity)
                            .frame(height: 24)
                            .background(
                                RoundedRectangle(cornerRadius: 5)
                                    .fill(selected ? p.hudBadgeActiveBg : p.hudBadgeBg)
                            )
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(5)))
                }
            }

            menuRow(
                icon: "film",
                label: s.fmtSaveReplay(max(30, tab.replayPreset.rawValue)),
                tint: p.ink,
                trailing: Text("⌘⇧S").font(.system(size: 10.5, design: .monospaced)).foregroundStyle(p.subtle),
                p: p
            ) {
                store.saveActiveReplayClip()
            }

            menuRow(
                icon: "clock.arrow.circlepath",
                label: s.replayInstantRewind,
                tint: tab.rewind != nil ? p.accent : p.ink,
                trailing: Text(tab.rewind != nil ? s.replayActive : "⌘⇧R")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(tab.rewind != nil ? p.accent : p.subtle),
                p: p
            ) {
                store.toggleActiveRewind()
            }
        }
    }

    private func qualityInset(_ tab: SessionTabState, p: AppPalette) -> some View {
        insetBox(p: p) {
            statLine(s.stream, "\(tab.telemetry.codec) · \(tab.telemetry.width)×\(tab.telemetry.height)", p)

            HStack {
                Text(s.maxFps).font(.system(size: 11)).foregroundStyle(p.muted)
                Spacer()
                Text(tab.maxFps.map { "\($0) fps" } ?? s.optAuto)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(p.ink)
            }
            HStack(spacing: 4) {
                ForEach([(s.optAuto, nil as Int?), ("60", 60), ("120", 120), ("240", 240), ("360", 360)], id: \.0) { label, val in
                    let sel = tab.maxFps == val
                    Button {
                        store.updateActiveSession { $0.maxFps = val }
                    } label: {
                        Text(label)
                            .font(.system(size: 10.5, weight: sel ? .semibold : .regular))
                            .foregroundStyle(sel ? p.ink : p.muted)
                            .frame(maxWidth: .infinity)
                            .frame(height: 22)
                            .background(RoundedRectangle(cornerRadius: 5).fill(sel ? p.hudBadgeActiveBg : p.hudBadgeBg))
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(5)))
                }
            }

            HStack {
                Text(s.framePacing).font(.system(size: 11)).foregroundStyle(p.muted)
                Spacer()
                Text(tab.framePacing == .balanced ? s.balanced : s.lowLatency)
                    .font(.system(size: 11))
                    .foregroundStyle(p.ink)
            }
            HStack(spacing: 4) {
                ForEach(
                    [(s.lowLatency, FramePacingMode.lowestLatency), (s.balanced, FramePacingMode.balanced)],
                    id: \.1
                ) { label, mode in
                    let sel = tab.framePacing == mode
                    Button {
                        store.setActiveFramePacing(mode)
                    } label: {
                        Text(label)
                            .font(.system(size: 10.5, weight: sel ? .semibold : .regular))
                            .foregroundStyle(sel ? p.ink : p.muted)
                            .frame(maxWidth: .infinity)
                            .frame(height: 22)
                            .background(RoundedRectangle(cornerRadius: 5).fill(sel ? p.hudBadgeActiveBg : p.hudBadgeBg))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(5)))
                }
            }

            Toggle(isOn: Binding(
                get: { tab.staticFullColorEnabled },
                set: { next in
                    store.updateActiveSession { $0.staticFullColorEnabled = next }
                    store.bridge.setStaticRgbEnabled(sessionId: tab.id, enabled: next)
                }
            )) {
                Text(s.staticFullColor)
                    .font(.system(size: 11.5))
                    .foregroundStyle(p.ink)
            }
            .toggleStyle(.switch)
            .controlSize(.mini)
        }
    }
}
