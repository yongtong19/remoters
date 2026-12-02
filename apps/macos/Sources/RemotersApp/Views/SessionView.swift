import SwiftUI

public enum StatsHudLayout {
    public static let margin: CGFloat = 12
    public static let defaultWidth: CGFloat = 274

    public static func clampedOffset(
        proposed: CGSize,
        containerSize: CGSize,
        cardSize: CGSize,
        margin: CGFloat = Self.margin
    ) -> CGSize {
        guard containerSize.width > 0, containerSize.height > 0 else {
            return CGSize(width: max(0, proposed.width), height: max(0, proposed.height))
        }
        let maxX = max(0, containerSize.width - cardSize.width - margin * 2)
        let maxY = max(0, containerSize.height - cardSize.height - margin * 2)
        return CGSize(
            width: min(max(0, proposed.width), maxX),
            height: min(max(0, proposed.height), maxY)
        )
    }
}

public struct SessionView: View {
    @Bindable public var store: AppStore
    public let sessionId: UInt64
    public let palette: AppPalette

    @State private var sessionCanvasSize: CGSize = .zero
    @State private var statsHudSize: CGSize = CGSize(width: StatsHudLayout.defaultWidth, height: 290)
    @State private var statsHudDragDelta: CGSize = .zero
    @State private var isDraggingStatsHud: Bool = false

    private var s: L10nStrings { store.strings }

    @ViewBuilder
    public var body: some View {
        if let tab = store.session(for: sessionId) {
            let p = palette
            let coherenceManager = store.coherenceManager(for: tab.id)

            ZStack {
            // Keep NativeVideoLayerRepresentable mounted for the entire live session (even while
            // Coherence Mode is active!) so OffMainVideoPresenter never detaches and continues
            // zero-copy CVPixelBuffer fan-out to borderless Coherence NSWindows on the video queue.
            if !tab.syntheticBackdrop {
                NativeVideoLayerRepresentable(
                    bridge: store.bridge,
                    sessionId: tab.id,
                    rewindMode: tab.rewind != nil,
                    primaryLayerHidden: tab.coherence != nil,
                    framePacing: tab.framePacing,
                    probeEnabled: tab.statsHudPinned,
                    cadenceResetToken: tab.cadenceResetToken,
                    onPresentedPixelBuffer: { buffer, _, _, isHdr in
                        coherenceManager.broadcastFrame(buffer, isHdr: isHdr)
                    },
                    onCadenceSnapshot: { stats in
                        store.updateSessionCadence(sessionId: tab.id, stats: stats)
                    }
                )
            }

            // Layer 0: Coherence workspace OR Full-Desktop backdrop + input responder
            if let coherence = tab.coherence {
                CoherenceWorkspaceView(
                    store: store,
                    sessionId: tab.id,
                    coherence: coherence,
                    palette: p
                )
            } else {
                ZStack {
                    if tab.syntheticBackdrop {
                        Color.black
                        SyntheticDesktopView(
                            hostTitle: tab.title,
                            hostAddress: tab.hostAddress,
                            isDark: p.isDark
                        )
                    }

                    // Transparent native AppKit input + IME + drag-and-drop overlay (paused during Replay so
                    // clicks and Space/Arrow keys control playback instead of touching the remote desktop)
                    if tab.status == .live && !tab.syntheticBackdrop {
                        if tab.rewind == nil {
                            RemoteInputRepresentable(
                                bridge: store.bridge,
                                sessionId: tab.id,
                                hostOs: tab.hostOs,
                                frameSize: CGSize(width: tab.telemetry.width, height: tab.telemetry.height),
                                canControl: tab.canControl,
                                controlling: tab.controlling,
                                swapCmdCtrl: store.swapCmdCtrlForNonMac,
                                remoteCursor: tab.remoteCursor,
                                onBeforePasteShortcut: { store.flushLocalClipboardForPaste(sessionId: tab.id) },
                                onLocalHotkey: { handleHotkey($0) }
                            )
                        } else {
                            Color.clear
                                .contentShape(Rectangle())
                                .onTapGesture {
                                    store.toggleRewindPlaying()
                                }
                        }
                    }
                }
            }

            // Connecting / Closed / Reconnecting overlays
            if !tab.syntheticBackdrop && tab.status == .connecting {
                connectingOverlay(tab: tab, p: p)
            } else if !tab.syntheticBackdrop && tab.status == .closed {
                closedOverlay(tab: tab, p: p)
            } else if let reconn = tab.reconnecting {
                reconnectingOverlay(tab: tab, reconn: reconn, p: p)
            }

            // Pinned Stats HUD (top-left default, freely draggable within viewport)
            if tab.statsHudPinned && tab.coherence == nil && tab.reconnecting == nil {
                let liveOffset = StatsHudLayout.clampedOffset(
                    proposed: CGSize(
                        width: tab.statsHudOffsetX + statsHudDragDelta.width,
                        height: tab.statsHudOffsetY + statsHudDragDelta.height
                    ),
                    containerSize: sessionCanvasSize,
                    cardSize: statsHudSize
                )
                VStack {
                    HStack {
                        StatsHudCard(
                            telemetry: tab.telemetry,
                            palette: p,
                            strings: s,
                            isDragging: isDraggingStatsHud,
                            onResetProbe: { store.resetSessionCadence(sessionId: tab.id) },
                            onCopyDiagnosis: { store.copySessionDiagnostics(sessionId: tab.id) },
                            onResetPosition: {
                                statsHudDragDelta = .zero
                                isDraggingStatsHud = false
                                store.updateSession(tab.id) {
                                    $0.statsHudOffsetX = 0
                                    $0.statsHudOffsetY = 0
                                }
                            }
                        )
                        .background(
                            GeometryReader { geo in
                                Color.clear
                                    .onAppear { statsHudSize = geo.size }
                                    .onChange(of: geo.size) { _, next in statsHudSize = next }
                            }
                        )
                        .padding(.top, StatsHudLayout.margin)
                        .padding(.leading, StatsHudLayout.margin)
                        .offset(x: liveOffset.width, y: liveOffset.height)
                        .gesture(
                            DragGesture(minimumDistance: 3, coordinateSpace: .named("sessionCanvas"))
                                .onChanged { value in
                                    isDraggingStatsHud = true
                                    statsHudDragDelta = value.translation
                                }
                                .onEnded { value in
                                    let finalOffset = StatsHudLayout.clampedOffset(
                                        proposed: CGSize(
                                            width: tab.statsHudOffsetX + value.translation.width,
                                            height: tab.statsHudOffsetY + value.translation.height
                                        ),
                                        containerSize: sessionCanvasSize,
                                        cardSize: statsHudSize
                                    )
                                    statsHudDragDelta = .zero
                                    isDraggingStatsHud = false
                                    store.updateSession(tab.id) {
                                        $0.statsHudOffsetX = finalOffset.width
                                        $0.statsHudOffsetY = finalOffset.height
                                    }
                                }
                        )
                        Spacer()
                    }
                    Spacer()
                }
            }

            // Top-right floating Control Pill & Control Center Popover
            if tab.coherence == nil {
                VStack {
                    HStack(alignment: .top) {
                        Spacer()
                        VStack(alignment: .trailing, spacing: 6) {
                            controlPillBar(tab: tab, p: p)
                            if tab.controlMenuOpen && !tab.controlBarHidden {
                                ControlCenterPopover(
                                    store: store,
                                    sessionId: tab.id,
                                    palette: p
                                )
                            }
                        }
                        .padding(.top, 10)
                        .padding(.trailing, 10)
                    }
                    Spacer()
                }
            }

            // Bottom-left Transfer Progress Toast & Saved Replay Clip Toast
            VStack {
                Spacer()
                HStack(alignment: .bottom) {
                    VStack(alignment: .leading, spacing: 8) {
                        if let saved = tab.savedClipToast {
                            SavedReplayToastView(
                                toast: saved,
                                palette: p,
                                strings: s,
                                onDismiss: {
                                    store.updateActiveSession { $0.savedClipToast = nil }
                                }
                            )
                        }
                        if let transfer = tab.transferProgress {
                            TransferProgressToastView(
                                progress: transfer,
                                palette: p,
                                strings: s,
                                onCancel: {
                                    store.updateActiveSession { $0.transferProgress = nil }
                                }
                            )
                        }
                    }
                    .padding(.leading, 14)
                    .padding(.bottom, tab.rewind != nil ? 104 : (tab.largeClipboardPrompt != nil ? 58 : 14))
                    Spacer()
                }
            }

            // Bottom-center Large Clipboard Prompt & Replay DVR Scrubber
            VStack(spacing: 8) {
                Spacer()
                if let prompt = tab.largeClipboardPrompt {
                    LargeClipboardPromptPill(
                        prompt: prompt,
                        palette: p,
                        strings: s,
                        onSendAnyway: {
                            store.confirmLargeClipboardSend(sessionId: tab.id)
                        },
                        onDismiss: {
                            store.dismissLargeClipboardPrompt(sessionId: tab.id)
                        }
                    )
                }
                if let rewind = tab.rewind {
                    RewindScrubberOverlay(
                        rewind: rewind,
                        palette: p,
                        strings: s,
                        onStep: { delta in store.stepRewind(seconds: delta) },
                        onTogglePlay: { store.toggleRewindPlaying() },
                        onSeekFraction: { frac, commit in store.seekRewind(fraction: frac, commit: commit) },
                        onSaveClip: { store.saveActiveReplayClip() },
                        onReturnLive: { store.toggleActiveRewind() }
                    )
                }
            }
            .padding(.bottom, 14)
        }
        .coordinateSpace(name: "sessionCanvas")
        .background(
            GeometryReader { geo in
                Color.clear
                    .onAppear { sessionCanvasSize = geo.size }
                    .onChange(of: geo.size) { _, next in sessionCanvasSize = next }
            }
        )
        .onAppear {
            configureCoherenceManager(tab: tab, coherenceManager: coherenceManager)
            coherenceManager.updateRemoteCursor(tab.remoteCursor)
            coherenceManager.syncSnapshot(tab.coherence)
        }
        .onChange(of: tab.remoteCursor) { _, nextCursor in
            coherenceManager.updateRemoteCursor(nextCursor)
        }
        .onChange(of: tab.coherence) { _, next in
            configureCoherenceManager(tab: tab, coherenceManager: coherenceManager)
            coherenceManager.syncSnapshot(next)
        }
        .onChange(of: tab.status) { _, nextStatus in
            if nextStatus == .closed || nextStatus == .reconnecting {
                if let idx = store.sessions.firstIndex(where: { $0.id == tab.id }),
                   store.sessions[idx].coherence != nil {
                    store.sessions[idx].coherence = nil
                }
                coherenceManager.teardownAll()
            }
        }
        .onChange(of: tab.canControl) { _, _ in
            configureCoherenceManager(tab: tab, coherenceManager: coherenceManager)
        }
        .onChange(of: tab.controlling) { _, _ in
            configureCoherenceManager(tab: tab, coherenceManager: coherenceManager)
        }
        .onChange(of: store.swapCmdCtrlForNonMac) { _, _ in
            configureCoherenceManager(tab: tab, coherenceManager: coherenceManager)
        }
        .onDisappear {
            // Do not tear down live Coherence Mode if onDisappear fired solely because
            // CoherenceWindowManager hid the main Remote.rs window via orderOut(nil).
            let hiddenForActiveLiveCoherence: Bool = {
                guard case .session(let activeSid) = store.activeTab,
                      activeSid == tab.id,
                      let current = store.sessions.first(where: { $0.id == tab.id }),
                      current.status == .live,
                      let coh = current.coherence,
                      !coh.isFixtureStage else {
                    return false
                }
                return coherenceManager.hasHiddenMainWindow
            }()
            if !hiddenForActiveLiveCoherence {
                coherenceManager.teardownAll()
            }
        }
        }
    }

    private func configureCoherenceManager(tab: SessionTabState, coherenceManager: CoherenceWindowManager) {
        let sid = tab.id
        coherenceManager.configure(
            bridge: store.bridge,
            sessionId: sid,
            hostOs: tab.hostOs,
            canControl: tab.canControl && tab.controlling,
            swapCmdCtrl: store.swapCmdCtrlForNonMac,
            store: store,
            onExitCoherence: {
                if let idx = store.sessions.firstIndex(where: { $0.id == sid }) {
                    guard store.sessions[idx].coherence != nil else { return }
                    store.sessions[idx].coherence = nil
                    store.bridge.setCoherenceEnabled(sessionId: sid, enabled: false)
                }
            }
        )
    }

    private func handleHotkey(_ hotkey: LocalSessionHotkey) {
        switch hotkey {
        case .toggleControlRelease:
            store.updateActiveSession { $0.controlling.toggle() }
        case .toggleHideControlBar:
            store.updateActiveSession {
                $0.controlBarHidden.toggle()
                if $0.controlBarHidden { $0.controlMenuOpen = false }
            }
        case .toggleCoherence:
            store.toggleActiveCoherence()
        case .toggleRewind:
            store.toggleActiveRewind()
        case .saveReplayClip:
            store.saveActiveReplayClip()
        }
    }

    @ViewBuilder
    private func controlPillBar(tab: SessionTabState, p: AppPalette) -> some View {
        if tab.controlBarHidden {
            Button {
                store.updateActiveSession { $0.controlBarHidden = false }
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: "slider.horizontal.3")
                        .font(.system(size: 11.5))
                    Text(s.showControlBar)
                        .font(.system(size: 11, weight: .medium))
                }
                .foregroundStyle(p.ink)
                .padding(.horizontal, 10)
                .frame(height: 26)
                .background(p.hudBg, in: Capsule())
                .overlay(Capsule().stroke(p.hudBorder, lineWidth: 1))
                .shadow(color: .black.opacity(0.25), radius: 8, y: 2)
            }
            .buttonStyle(.hoverSurface(shape: .capsule))
        } else {
            HStack(spacing: 6) {
                // Quick Mic Pill
                Button {
                    store.toggleActiveMic()
                } label: {
                    ZStack(alignment: .topTrailing) {
                        Image(systemName: tab.micEnabled ? "mic.fill" : "mic.slash")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(tab.micEnabled ? p.online : p.ink)
                            .frame(width: 30, height: 30)
                            .background(p.hudBg, in: Circle())
                            .overlay(
                                Circle().stroke(tab.micEnabled ? p.online : p.hudBorder, lineWidth: 1)
                            )
                        if tab.micEnabled {
                            Circle().fill(p.online).frame(width: 6, height: 6).offset(x: -2, y: 2)
                        }
                    }
                    .shadow(color: .black.opacity(0.28), radius: 8, y: 2)
                }
                .buttonStyle(.hoverSurface(shape: .circle))
                .opacity(tab.canControl ? 1.0 : 0.45)

                // Control Center Toggle Pill
                Button {
                    store.updateActiveSession { $0.controlMenuOpen.toggle() }
                } label: {
                    Image(systemName: "slider.horizontal.3")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(p.ink)
                        .frame(width: 30, height: 30)
                        .background(p.hudBg, in: Circle())
                        .overlay(Circle().stroke(p.hudBorder, lineWidth: 1))
                        .shadow(color: .black.opacity(0.28), radius: 8, y: 2)
                }
                .buttonStyle(.hoverSurface(shape: .circle))
                .help(s.sessionControls)
            }
        }
    }

    private func connectingOverlay(tab: SessionTabState, p: AppPalette) -> some View {
        ZStack {
            Color.black.opacity(0.86)
            VStack(spacing: 12) {
                ProgressView()
                    .controlSize(.regular)
                    .tint(.white)
                Text(tab.title)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.white)
                Text(s.waitingForRemoteDisplay)
                    .font(.system(size: 12.5))
                    .foregroundStyle(.white.opacity(0.72))
            }
            .padding(28)
        }
    }

    private func closedOverlay(tab: SessionTabState, p: AppPalette) -> some View {
        ZStack {
            Color.black.opacity(0.86)
            VStack(spacing: 12) {
                Image(systemName: "bolt.slash")
                    .font(.system(size: 28, weight: .medium))
                    .foregroundStyle(p.danger)
                Text(tab.title)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.white)
                if let err = tab.errorMessage, !err.isEmpty {
                    Text(err)
                        .font(.system(size: 12))
                        .foregroundStyle(.white.opacity(0.76))
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 420)
                }
                HStack(spacing: 10) {
                    Button {
                        store.bridge.reconnectSession(tab.id)
                    } label: {
                        Text(s.retryNow)
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(.black)
                            .padding(.horizontal, 14)
                            .frame(height: 30)
                            .background(.white, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))

                    Button {
                        store.closeSession(tab.id)
                    } label: {
                        Text(s.closeTab)
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.85))
                            .padding(.horizontal, 14)
                            .frame(height: 30)
                            .background(.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
                }
                .padding(.top, 4)
            }
            .padding(28)
        }
    }

    private func reconnectingOverlay(tab: SessionTabState, reconn: ReconnectingState, p: AppPalette) -> some View {
        ZStack {
            Color.black.opacity(0.84)
            VStack(spacing: 12) {
                Image(systemName: "wifi.exclamationmark")
                    .font(.system(size: 28, weight: .medium))
                    .foregroundStyle(p.amber)
                Text(tab.title)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.white)
                Text(s.fmtReconnecting(reconn.attempt, reconn.maxAttempts))
                    .font(.system(size: 13, weight: .medium, design: .monospaced))
                    .foregroundStyle(p.amber)
                Text(reconn.lastError)
                    .font(.system(size: 12))
                    .foregroundStyle(.white.opacity(0.72))
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 380)
                HStack(spacing: 10) {
                    Button {
                        store.bridge.reconnectSession(tab.id)
                    } label: {
                        Text(s.retryNow)
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(.black)
                            .padding(.horizontal, 14)
                            .frame(height: 30)
                            .background(.white, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.hoverPrimary(shape: .roundedRect(7)))

                    Button {
                        store.closeSession(tab.id)
                    } label: {
                        Text(s.cancel)
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.85))
                            .padding(.horizontal, 14)
                            .frame(height: 30)
                            .background(.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
                }
                .padding(.top, 4)
            }
            .padding(28)
        }
    }
}

public struct StatsHudCard: View {
    public let telemetry: SessionTelemetry
    public let palette: AppPalette
    public let strings: L10nStrings
    public var isDragging: Bool = false
    public var onResetProbe: (() -> Void)? = nil
    public var onCopyDiagnosis: (() -> Void)? = nil
    public var onResetPosition: (() -> Void)? = nil

    @State private var copiedRecently = false
    @State private var isHovered = false

    public var body: some View {
        let p = palette
        let s = strings
        let c = telemetry.cadence
        let raised = isHovered || isDragging
        let dividerColor = p.isDark ? Color.white.opacity(0.14) : Color(hex: 0x18181B, alpha: 0.12)
        let badgeFill = p.isDark ? Color.white.opacity(0.11) : Color(hex: 0x18181B, alpha: 0.08)
        let labelColor = p.isDark ? Color.white.opacity(0.76) : Color(hex: 0x27272A, alpha: 0.84)
        let borderColor = p.isDark
            ? Color.white.opacity(isDragging ? 0.30 : 0.16)
            : Color(hex: 0x18181B, alpha: isDragging ? 0.24 : 0.14)

        let displayHzText: String = {
            guard c.displayMaxHz > 0 else { return "—" }
            if c.displayHz > 0 {
                return String(format: "%.1f / %d Hz", c.displayHz, c.displayMaxHz)
            }
            return "— / \(c.displayMaxHz) Hz"
        }()
        let displayHzColor: Color = {
            if c.displayMaxHz > 0 && c.displayHz > 0 && c.displayHz < Double(c.displayMaxHz) - 10.0 {
                return p.amber
            }
            return p.ink
        }()
        let presentCadenceText: String = {
            if c.sampleCount > 0 {
                return String(format: "%.1f / %.1f / %.1f ms", c.p50Ms, c.p95Ms, c.maxMs)
            }
            if telemetry.presentIntervalP95Ms > 0 || telemetry.presentIntervalMaxMs > 0 {
                return String(format: "— / %.1f / %.1f ms", telemetry.presentIntervalP95Ms, telemetry.presentIntervalMaxMs)
            }
            return "—"
        }()
        let hitchText = ">14ms \(c.stutter14Ms) · >22ms \(c.stutter22Ms) · skip \(c.mailboxSkips)"
        let hitchColor: Color = {
            if c.stutter22Ms > 0 { return p.danger }
            if c.stutter14Ms > 0 || c.mailboxSkips > 0 { return p.amber }
            return p.ink
        }()

        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Circle().fill(p.online).frame(width: 6, height: 6)
                Text(s.liveStats)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(p.ink)
                Image(systemName: "line.3.horizontal")
                    .font(.system(size: 9, weight: .medium))
                    .foregroundStyle(p.isDark ? Color.white.opacity(0.45) : Color(hex: 0x18181B, alpha: 0.38))
                Spacer()
                Text("\(telemetry.width)×\(telemetry.height)")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(labelColor)
            }
            .contentShape(Rectangle())
            .onTapGesture(count: 2) {
                onResetPosition?()
            }
            Divider().overlay(dividerColor)
            row(s.codec, "\(telemetry.codec)\(telemetry.hdr ? " HDR10" : " SDR")", p, labelColor: labelColor)
            row(s.frameRate, String(format: "%.1f fps", telemetry.fps), p, labelColor: labelColor)
            row(s.bitrate, Formatters.bitrate(telemetry.videoBps), p, labelColor: labelColor)
            row(s.network, "↓ \(Formatters.byteRate(telemetry.netRxBytesPerSec)) · ↑ \(Formatters.byteRate(telemetry.netTxBytesPerSec))", p, labelColor: labelColor)
            row(s.e2eLatency, String(format: "%.1f · p95 %.1f ms", telemetry.e2eMs, telemetry.e2eP95Ms), p, labelColor: labelColor)
            row(s.encodeDecode, "\(Formatters.latency(telemetry.encodeMs)) / \(Formatters.latency(telemetry.decodeMs))", p, labelColor: labelColor)
            row(s.queueJitter, "\(Formatters.latency(telemetry.queueMs)) · ±\(String(format: "%.1f", telemetry.jitterMs)) ms", p, labelColor: labelColor)
            row(s.rttLoss, "\(Formatters.latency(telemetry.rttMs)) · \(telemetry.lostPackets) loss", p, labelColor: labelColor)
            row(s.frameDrops, "\(telemetry.droppedFrames)", p, labelColor: labelColor)
            Divider().overlay(dividerColor)
            row(s.displayRefresh, displayHzText, p, labelColor: labelColor, valueColor: displayHzColor)
            row(s.presentCadence, presentCadenceText, p, labelColor: labelColor)
            row(s.hitchesLabel, hitchText, p, labelColor: labelColor, valueColor: hitchColor)
            if onResetProbe != nil || onCopyDiagnosis != nil {
                HStack(spacing: 6) {
                    if let onResetProbe {
                        Button {
                            onResetProbe()
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "arrow.counterclockwise")
                                    .font(.system(size: 9.5, weight: .medium))
                                Text(s.resetProbe)
                                    .font(.system(size: 10.5, weight: .medium))
                            }
                            .foregroundStyle(labelColor)
                            .padding(.horizontal, 8)
                            .frame(height: 22)
                            .background(badgeFill, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                    }
                    Spacer()
                    if let onCopyDiagnosis {
                        Button {
                            onCopyDiagnosis()
                            copiedRecently = true
                            Task { @MainActor in
                                try? await Task.sleep(for: .seconds(1.5))
                                copiedRecently = false
                            }
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: copiedRecently ? "checkmark" : "doc.on.doc")
                                    .font(.system(size: 9.5, weight: .medium))
                                Text(copiedRecently ? s.diagnosisCopied : s.copyDiagnosis)
                                    .font(.system(size: 10.5, weight: .medium))
                            }
                            .foregroundStyle(copiedRecently ? p.online : p.ink)
                            .padding(.horizontal, 8)
                            .frame(height: 22)
                            .background(
                                (copiedRecently ? p.hudBadgeActiveBg : badgeFill),
                                in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                            )
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.hoverSurface(shape: .roundedRect(6)))
                    }
                }
                .padding(.top, 2)
            }
        }
        .padding(10)
        .frame(width: StatsHudLayout.defaultWidth)
        .background {
            ZStack {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(.ultraThinMaterial.opacity(p.isDark ? (raised ? 0.56 : 0.42) : (raised ? 0.62 : 0.46)))
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(
                        p.isDark
                            ? Color(hex: 0x0C0D12, alpha: raised ? 0.52 : 0.40)
                            : Color(hex: 0xFFFFFF, alpha: raised ? 0.58 : 0.46)
                    )
            }
        }
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .stroke(borderColor, lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(p.isDark ? 0.18 : 0.10), radius: 10, y: 3)
        .animation(.easeOut(duration: 0.14), value: raised)
        .onHover { hovering in
            isHovered = hovering
        }
    }

    private func row(_ label: String, _ value: String, _ p: AppPalette, labelColor: Color, valueColor: Color? = nil) -> some View {
        HStack {
            Text(label)
                .font(.system(size: 10.5))
                .foregroundStyle(labelColor)
            Spacer(minLength: 8)
            Text(value)
                .font(.system(size: 10.5, weight: .medium, design: .monospaced).monospacedDigit())
                .foregroundStyle(valueColor ?? p.ink)
                .shadow(color: p.isDark ? .black.opacity(0.35) : .clear, radius: 1, y: 0.5)
                .lineLimit(1)
        }
    }
}
