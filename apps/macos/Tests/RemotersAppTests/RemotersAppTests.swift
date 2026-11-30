import AppKit
import CoreMedia
import CoreVideo
import CRemotersDesktop
import Foundation
import SwiftUI
import Testing
@testable import RemotersApp

@Suite("Remote.rs Native macOS Shell Tests")
struct RemotersAppTests {
    @Test("8-bit SDR pixel formats vs 10-bit HDR P010 formats")
    func sdr8BitPixelFormatDetection() {
        #expect(VideoColorAndGeometry.isSdr8BitPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange))
        #expect(VideoColorAndGeometry.isSdr8BitPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange))
        // 10-bit HDR P010 formats must NOT be tagged as 8-bit sRGB SDR
        #expect(!VideoColorAndGeometry.isSdr8BitPixelFormat(kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange))
        #expect(!VideoColorAndGeometry.isSdr8BitPixelFormat(kCVPixelFormatType_420YpCbCr10BiPlanarFullRange))
    }

    @Test("Aspect-fit geometry letterbox and pillarbox")
    func aspectFitRectLetterboxAndPillarbox() {
        let viewport = CGRect(x: 0, y: 0, width: 1200, height: 800)
        let fitted16x9 = VideoColorAndGeometry.aspectFitRect(in: viewport, frameWidth: 2560, frameHeight: 1440)
        #expect(abs(fitted16x9.width - 1200) < 0.1)
        #expect(abs(fitted16x9.height - 675) < 0.1)
        #expect(abs(fitted16x9.origin.x - 0) < 0.1)
        #expect(abs(fitted16x9.origin.y - 62.5) < 0.1)

        let narrowViewport = CGRect(x: 0, y: 0, width: 1000, height: 1000)
        let fittedTall = VideoColorAndGeometry.aspectFitRect(in: narrowViewport, frameWidth: 1000, frameHeight: 2000)
        #expect(abs(fittedTall.width - 500) < 0.1)
        #expect(abs(fittedTall.height - 1000) < 0.1)
        #expect(abs(fittedTall.origin.x - 250) < 0.1)
    }

    @Test("Coherence window crop placement math")
    func coherenceCropPlacementMath() {
        let win = CoherenceWindowRect(x: 640, y: 360, width: 1280, height: 720)
        let crop = CoherenceCropPlacement.compute(
            windowRect: win,
            screenWidth: 2560,
            screenHeight: 1440,
            canvasWidth: 640,
            canvasHeight: 360
        )
        #expect(crop != nil)
        if let crop {
            #expect(abs(crop.drawWidth - 1280) < 0.1)
            #expect(abs(crop.drawHeight - 720) < 0.1)
            #expect(abs(crop.offsetX - (-320)) < 0.1)
            #expect(abs(crop.offsetY - (-180)) < 0.1)
        }
    }

    @Test("Cmd <-> Win default mapping and opt-in swap for Windows/Linux vs macOS hosts and local hotkeys")
    @MainActor
    func cmdCtrlRemappingAndHotkeys() {
        let store = AppStore()
        #expect(store.swapCmdCtrlForNonMac == false)

        // Default (swapCmdCtrl: false): Cmd -> Win (VK_LWIN) and Ctrl -> Ctrl on Windows/Linux
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(55, hostOs: .windows, swapCmdCtrl: false) == RemoteKeyMapper.vkLWin)
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(59, hostOs: .windows, swapCmdCtrl: false) == RemoteKeyMapper.vkControl)
        // Opt-in swap (swapCmdCtrl: true): Cmd <-> Ctrl on Windows/Linux
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(55, hostOs: .windows, swapCmdCtrl: true) == RemoteKeyMapper.vkControl)
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(59, hostOs: .windows, swapCmdCtrl: true) == RemoteKeyMapper.vkLWin)
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(55, hostOs: .macos, swapCmdCtrl: true) == RemoteKeyMapper.vkLWin)
        // Punctuation keys supported for chords (e.g. Win + .)
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(47, hostOs: .windows, swapCmdCtrl: false) == 0xBE)

        #expect(RemoteKeyMapper.detectLocalHotkey(keyCode: 8, modifiers: [.command, .shift]) == .toggleCoherence)
        #expect(RemoteKeyMapper.detectLocalHotkey(keyCode: 15, modifiers: [.command, .shift]) == .toggleRewind)
        #expect(RemoteKeyMapper.detectLocalHotkey(keyCode: 1, modifiers: [.command, .shift]) == .saveReplayClip)
        #expect(RemoteKeyMapper.detectLocalHotkey(keyCode: 53, modifiers: [.control, .option]) == .toggleControlRelease)
        #expect(RemoteKeyMapper.detectLocalHotkey(keyCode: 4, modifiers: [.control, .option]) == .toggleHideControlBar)
    }

    @Test("Localization parity between English and Simplified Chinese")
    func localizationParityEnAndZhCN() {
        let en = L10nStrings.forLocale(.en)
        let zh = L10nStrings.forLocale(.zhCN)
        #expect(!en.isChinese)
        #expect(zh.isChinese)
        #expect(en.appName == "Remote.rs")
        #expect(zh.appName == "Remote.rs")
        #expect(en.coherenceMode != zh.coherenceMode)
        #expect(en.instantReplay != zh.instantReplay)
        #expect(en.agentsTab == "Agents")
        #expect(zh.agentsTab == "智能体")
        #expect(en.openAgentConsole == "Agent Console")
        #expect(zh.openAgentConsole == "终端控制台")
        #expect(en.fmtSaveReplay(60) == "Save last 60s clip")
        #expect(zh.fmtSaveReplay(60) == "保存最近 60 秒片段")
    }

    @Test("CLI launch options parsing")
    func cliLaunchOptionsParsing() {
        let opts = CliLaunchOptions.parse([
            "RemotersApp",
            "--ui-fixture=session-replay",
            "--theme", "dark",
            "--lang=zh-CN",
            "--screenshot-out", "/tmp/out.png",
        ])
        #expect(opts.uiFixture == "session-replay")
        #expect(opts.theme == .dark)
        #expect(opts.locale == .zhCN)
        #expect(opts.screenshotOut == "/tmp/out.png")

        let shortOpts = CliLaunchOptions.parse([
            "RemotersApp",
            "--fixture", "agents",
        ])
        #expect(shortOpts.uiFixture == "agents")
    }

    @Test("EngineBridge C-ABI version, concurrent teardown safety, and clean lifecycle")
    func engineBridgeAbiVersionAndLifecycle() {
        let bridge = EngineBridge()
        #expect(bridge.abiVersion == REMOTERS_DESKTOP_ABI_VERSION)
        #expect(bridge.drainEvents().isEmpty)

        // Verify rwlock prevents UAF when off-main-thread frame acquisition races with shutdown()
        let group = DispatchGroup()
        let q = DispatchQueue.global(qos: .userInteractive)
        for _ in 0..<4 {
            group.enter()
            q.async {
                for seq in UInt64(1)...200 {
                    _ = bridge.acquireVideoFrame(sessionId: 1, lastSeenSeq: seq)
                }
                group.leave()
            }
        }
        bridge.shutdown()
        group.wait()
        // Post-shutdown calls must safely return nil / empty without crashing
        #expect(bridge.acquireVideoFrame(sessionId: 1, lastSeenSeq: 0) == nil)
        #expect(bridge.drainEvents().isEmpty)
    }

    @Test("Live and rewind frame sequence numbers never collide on mode switch")
    func frameSequenceTrackerLiveRewindIsolation() {
        var tracker = FrameSequenceTracker()
        tracker.recordPresented(seq: 42, isRewind: false)
        #expect(tracker.currentLastSeq == 42)

        // Entering rewind resets rewind seq to 0 so rewind frame seq 42 is NOT skipped
        tracker.setRewindMode(true)
        #expect(tracker.currentLastSeq == 0)
        tracker.recordPresented(seq: 42, isRewind: true)
        #expect(tracker.currentLastSeq == 42)

        // Exiting rewind back to live resets live seq to 0 so live frame seq 42 is NOT skipped
        tracker.setRewindMode(false)
        #expect(tracker.currentLastSeq == 0)
    }

    @Test("CVPixelBuffer sRGB 1-13-1 SDR tagging preserves 10-bit HDR untouched")
    func cvPixelBufferSdrColorAttachmentNormalization() {
        var pb: CVPixelBuffer?
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            64,
            64,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            nil,
            &pb
        )
        #expect(status == kCVReturnSuccess)
        guard let pixelBuffer = pb else { return }

        VideoColorAndGeometry.normalizeColorAttachments(on: pixelBuffer, isHdr: false)
        let transfer = CVBufferCopyAttachment(pixelBuffer, kCVImageBufferTransferFunctionKey, nil)
        #expect(transfer != nil)
        if let transfer {
            #expect(CFEqual(transfer, kCVImageBufferTransferFunction_sRGB))
        }

        // Verify cached format description reuse across consecutive frames
        var cachedKey: FormatDescCacheKey?
        var cachedDesc: CMVideoFormatDescription?
        let s1 = VideoColorAndGeometry.makeImmediateSampleBuffer(
            pixelBuffer: pixelBuffer,
            sampleSeq: 1,
            isHdr: false,
            cachedKey: &cachedKey,
            cachedFormatDesc: &cachedDesc
        )
        let desc1 = cachedDesc
        let s2 = VideoColorAndGeometry.makeImmediateSampleBuffer(
            pixelBuffer: pixelBuffer,
            sampleSeq: 2,
            isHdr: false,
            cachedKey: &cachedKey,
            cachedFormatDesc: &cachedDesc
        )
        #expect(s1 != nil)
        #expect(s2 != nil)
        #expect(desc1 != nil && cachedDesc != nil && desc1 === cachedDesc)
    }

    @Test("Live bootstrap loads persisted settings and account.json from Rust EngineBridge")
    @MainActor
    func liveBootstrapLoadsAccountAndSettingsFromEngine() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("remoters-swift-bootstrap-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let accountJSON = """
        {
          "server_url": "https://tower.example.invalid",
          "device_id": "dev-local-fixture",
          "session": {
            "token": "tok-fixture",
            "user": {
              "id": "u-fixture",
              "username": "fixture_user",
              "display_name": "Fixture User",
              "created_at_unix_ms": 0,
              "role": "member",
              "totp_enabled": false
            }
          }
        }
        """
        try accountJSON.write(to: tmpDir.appendingPathComponent("account.json"), atomically: true, encoding: .utf8)
        try "zh-CN".write(to: tmpDir.appendingPathComponent("locale"), atomically: true, encoding: .utf8)
        try "dark".write(to: tmpDir.appendingPathComponent("theme"), atomically: true, encoding: .utf8)

        let bridge = EngineBridge(configDir: tmpDir.path)
        let store = AppStore(bridge: bridge)
        store.bootstrapLiveEngine()
        defer {
            store.stopLiveTimers()
            bridge.shutdown()
        }

        #expect(store.locale == .zhCN)
        #expect(store.themePreference == .dark)
        #expect(store.user?.username == "fixture_user")
        #expect(store.user?.label == "Fixture User")
        #expect(store.authServerUrl == "https://tower.example.invalid")
        #expect(store.localDeviceId == "dev-local-fixture")

        // Verify disk preview cache loading matches GPUI sanitized key scheme
        #expect(AppStore.sanitizePreviewKey("198.51.100.14:47821") == "198.51.100.14_47821")
        let previewsDir = tmpDir.appendingPathComponent("previews")
        try FileManager.default.createDirectory(at: previewsDir, withIntermediateDirectories: true)
        let img = NSImage(size: NSSize(width: 16, height: 12))
        img.lockFocus()
        NSColor.systemBlue.setFill()
        NSRect(x: 0, y: 0, width: 16, height: 12).fill()
        img.unlockFocus()
        if let tiff = img.tiffRepresentation,
           let rep = NSBitmapImageRep(data: tiff),
           let pngData = rep.representation(using: .png, properties: [:]) {
            try pngData.write(to: previewsDir.appendingPathComponent("198.51.100.14_47821_MASK.png"))
        }
        let loaded = store.loadCachedPreviewFromDisk(key: "dev-studio", hostAddress: "198.51.100.14:47821")
        #expect(loaded != nil)
        #expect(store.previewImage(forDeviceId: "dev-studio", hostAddress: "198.51.100.14:47821") != nil)
    }

    @Test("All fixture scenes use RFC 5737 addresses and masked pairing codes")
    @MainActor
    func fixtureScenesHygiene() {
        let store = AppStore()
        for scene in ["home", "agents", "connect", "share", "kvm-sidecar", "session-transfer", "session-replay", "session-coherence", "approval-modal", "wol-offline"] {
            store.applyFixture(scene: scene)
            for dev in store.devices {
                if let addr = dev.hostAddress {
                    #expect(addr.hasPrefix("198.51.100."))
                }
                if let code = dev.pairingCode {
                    #expect(code.hasPrefix("FXTR-MASK-"))
                }
            }
        }
    }

    @Test("PresenterCadenceProbe tracks percentiles, idle gap exclusion, hitch buckets, skips, and ProMotion vsync")
    @MainActor
    func presenterCadenceProbeAccuracy() {
        var probe = PresenterCadenceProbe()
        var t = 100.0
        probe.recordFrame(atSeconds: t, frameSeq: 1, enqueueDurationUs: 42)
        // 10 steady ~120 Hz frames (8.3 ms step)
        for seq in UInt64(2)...11 {
            t += 0.0083
            probe.recordFrame(atSeconds: t, frameSeq: seq, enqueueDurationUs: 55)
        }
        // Static-desktop idle gap (> 100 ms) must NOT pollute stutters or percentiles
        t += 0.350
        probe.recordFrame(atSeconds: t, frameSeq: 12, enqueueDurationUs: 48)
        // Mailbox skip (seq jumps from 12 to 15 -> 2 missed frames) + 12.0 ms frame (10..14ms bucket)
        t += 0.012
        probe.recordFrame(atSeconds: t, frameSeq: 15, enqueueDurationUs: 70)
        // 16.5 ms hitch (>14ms bucket & stutter14Ms)
        t += 0.0165
        probe.recordFrame(atSeconds: t, frameSeq: 16, enqueueDurationUs: 90)
        // 25.0 ms hitch (>22ms bucket, increments both stutter14Ms and stutter22Ms)
        t += 0.025
        probe.recordFrame(atSeconds: t, frameSeq: 17, enqueueDurationUs: 110)

        // ProMotion vsync ticks @ ~120 Hz
        var vt = 200.0
        probe.recordVsync(atSeconds: vt, maxHz: 120)
        for _ in 0..<10 {
            vt += 0.00833
            probe.recordVsync(atSeconds: vt, maxHz: 120)
        }

        let snap = probe.snapshot()
        #expect(snap.sampleCount == 13)
        #expect(snap.bucketUnder10 == 10)
        #expect(snap.bucket10to14 == 1)
        #expect(snap.bucket14to22 == 1)
        #expect(snap.bucketOver22 == 1)
        #expect(snap.stutter14Ms == 2)
        #expect(snap.stutter22Ms == 1)
        #expect(snap.mailboxSkips == 2)
        #expect(abs(snap.p50Ms - 8.3) < 0.2)
        #expect(abs(snap.maxMs - 25.0) < 0.1)
        #expect(snap.enqueueCostP95Us >= 90)
        #expect(snap.displayMaxHz == 120)
        #expect(abs(snap.displayHz - 120.0) < 2.0)
        #expect(abs(snap.vsyncP95Ms - 8.33) < 0.2)

        // Verify diagnostic formatting includes all key probe sections without crashing
        let store = AppStore()
        store.applyFixture(scene: "session-transfer")
        let report = store.formatDiagnosticsReport(for: store.sessions[0])
        #expect(report.contains("AVSB Enqueue"))
        #expect(report.contains("ProMotion CADisplayLink"))
        #expect(report.contains("119.9 / 120 Hz"))

        probe.reset()
        let resetSnap = probe.snapshot()
        #expect(resetSnap.sampleCount == 0)
        #expect(resetSnap.stutter14Ms == 0)
        #expect(resetSnap.mailboxSkips == 0)
        #expect(resetSnap.displayMaxHz == 120)
    }

    @Test("AdaptiveVsyncPacer avoids idle stalls, smooths Wi-Fi bursts off-main-thread, and trims excess")
    func adaptiveVsyncPacerBehavior() {
        // 1. Clean LAN arrivals (~8.33 ms): targetDepth stays 1 and every tick presents cleanly.
        var lanPacer = AdaptiveVsyncPacer(mode: .balanced)
        lanPacer.updateDisplayHz(120)
        var t = 10.0
        for _ in 0..<20 {
            t += 0.00833
            _ = lanPacer.observeArrival(atSeconds: t, queueDepthAfterPush: 1, hasPacerTimer: true)
        }
        #expect(lanPacer.targetDepth == 1)
        let lanTick = lanPacer.onPacerTick(atSeconds: t + 0.002, queueDepth: 1)
        #expect(lanTick.shouldPresent == true)
        #expect(lanTick.dropOldestBeforePresent == 0)

        // 2. First frame after an idle gap (click/keystroke/start-of-drag) presents immediately (0 ms lag).
        var idlePacer = AdaptiveVsyncPacer(mode: .balanced)
        idlePacer.updateDisplayHz(120)
        let firstClick = idlePacer.observeArrival(atSeconds: 100.0, queueDepthAfterPush: 1, hasPacerTimer: true)
        #expect(firstClick.presentImmediately == true)
        #expect(firstClick.dropOldestCount == 0)

        // 3. Noisy Wi-Fi bursts (alternating 14.5 ms gap + 0.2 ms burst): targetDepth rises to 2
        // and emits 1 frame per consecutive pacer tick without stalling when depth == 1.
        var wifiPacer = AdaptiveVsyncPacer(mode: .balanced)
        wifiPacer.updateDisplayHz(120)
        var wt = 20.0
        for i in 0..<24 {
            wt += (i % 2 == 0) ? 0.0145 : 0.0002
            _ = wifiPacer.observeArrival(atSeconds: wt, queueDepthAfterPush: 1, hasPacerTimer: true)
        }
        #expect(wifiPacer.targetDepth == 2)
        let singleDepthTick = wifiPacer.onPacerTick(atSeconds: wt + 0.004, queueDepth: 1)
        #expect(singleDepthTick.shouldPresent == true)
        let releaseTick = wifiPacer.onPacerTick(atSeconds: wt + 0.00833, queueDepth: 2)
        #expect(releaseTick.shouldPresent == true)
        #expect(releaseTick.dropOldestBeforePresent == 0)

        // 4. LowestLatency mode always presents immediately on arrival.
        var llPacer = AdaptiveVsyncPacer(mode: .lowestLatency)
        llPacer.updateDisplayHz(120)
        let first = llPacer.observeArrival(atSeconds: 30.0, queueDepthAfterPush: 1, hasPacerTimer: true)
        #expect(first.presentImmediately == true)
        #expect(first.dropOldestCount == 0)
        let second = llPacer.observeArrival(atSeconds: 30.0002, queueDepthAfterPush: 2, hasPacerTimer: true)
        #expect(second.presentImmediately == true)
        #expect(second.dropOldestCount == 1)

        // 5. Balanced drift trim hysteresis: sustained depth == target + 1 trims gently after 12 ticks.
        var trimCount = 0
        for step in 1...15 {
            let tick = lanPacer.onPacerTick(atSeconds: t + 0.01 + Double(step) * 0.00833, queueDepth: 2)
            #expect(tick.shouldPresent == true)
            trimCount += tick.dropOldestBeforePresent
        }
        #expect(trimCount == 1)
    }

    @Test("Coherence input coordinate mapping, HiDPI projection scale, and key-window capability")
    @MainActor
    func coherenceInteractionAndProjectionMath() {
        let winRect = CoherenceWindowRect(x: 500, y: 200, width: 1000, height: 600)
        let canvas = CGSize(width: 500, height: 300)
        // AppKit origin (0, 300) is top-left of canvas -> Host (500, 200) on 2000x1000 screen
        let topLeft = CoherenceCropPlacement.mapLocalPointToHostNormalized(
            localPoint: CGPoint(x: 0, y: 300),
            canvasSize: canvas,
            windowRect: winRect,
            screenWidth: 2000,
            screenHeight: 1000,
            clamp: false
        )
        #expect(topLeft != nil)
        if let topLeft {
            #expect(abs(Int(topLeft.0) - Int((0.25 * 65535.0).rounded())) <= 2)
            #expect(abs(Int(topLeft.1) - Int((0.20 * 65535.0).rounded())) <= 2)
        }

        // AppKit center (250, 150) -> Host (1000, 500) -> (0.5, 0.5)
        let center = CoherenceCropPlacement.mapLocalPointToHostNormalized(
            localPoint: CGPoint(x: 250, y: 150),
            canvasSize: canvas,
            windowRect: winRect,
            screenWidth: 2000,
            screenHeight: 1000,
            clamp: false
        )
        #expect(center != nil)
        if let center {
            #expect(abs(Int(center.0) - 32768) <= 2)
            #expect(abs(Int(center.1) - 32768) <= 2)
        }

        // View-local out-of-bounds rejected when clamp == false, clamped when clamp == true;
        // edge-overflowing host bounds (e.g. maximized window on Windows) always clamp instead of dropping clicks.
        #expect(
            CoherenceCropPlacement.mapLocalPointToHostNormalized(
                localPoint: CGPoint(x: -10, y: 150),
                canvasSize: canvas,
                windowRect: winRect,
                screenWidth: 2000,
                screenHeight: 1000,
                clamp: false
            ) == nil
        )
        #expect(
            CoherenceCropPlacement.mapLocalPointToHostNormalized(
                localPoint: CGPoint(x: -10, y: 150),
                canvasSize: canvas,
                windowRect: winRect,
                screenWidth: 2000,
                screenHeight: 1000,
                clamp: true
            ) != nil
        )
        let overflowRect = CoherenceWindowRect(x: 1500, y: -4, width: 520, height: 1010)
        let edgeCloseClick = CoherenceCropPlacement.mapLocalPointToHostNormalized(
            localPoint: CGPoint(x: 499, y: 299),
            canvasSize: canvas,
            windowRect: overflowRect,
            screenWidth: 2000,
            screenHeight: 1000,
            clamp: false
        )
        #expect(edgeCloseClick != nil)
        #expect(edgeCloseClick?.0 == 65535)
        #expect(edgeCloseClick?.1 == 0)

        // Retina 2x projection scale preserves 0.5 (1:1 Retina points) when desktop fits 0.85 * visibleFrame
        let scale = CoherenceCropPlacement.computeProjectionScale(
            screenWidth: 2560,
            screenHeight: 1440,
            visibleFrame: CGRect(x: 0, y: 0, width: 1728, height: 1080),
            backingScale: 2.0
        )
        #expect(abs(scale - 0.5) < 0.01)

        // Borderless CoherenceProjectedWindow must allow becoming key for clicks and typing
        let topWin = CoherenceProjectedWindow(
            contentRect: NSRect(x: 0, y: 0, width: 400, height: 300),
            styleMask: [.borderless, .resizable],
            isPopupWindow: false
        )
        let popupWin = CoherenceProjectedWindow(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 120),
            styleMask: [.borderless],
            isPopupWindow: true
        )
        #expect(topWin.canBecomeKey == true)
        #expect(topWin.canBecomeMain == true)
        #expect(popupWin.canBecomeKey == true)
        #expect(popupWin.canBecomeMain == false)
    }

    @Test("Coherence window filter drops full-screen and orphan popups")
    func testCoherenceShouldProjectWindowFiltersFullscreenAndOrphanPopups() {
        let screenW = 2560
        let screenH = 1440

        let terminal = CoherenceWindowDescriptor(
            windowId: 101,
            ownerId: nil,
            pid: 1001,
            title: "WindowsTerminal",
            appName: "WindowsTerminal",
            bounds: CoherenceWindowRect(x: 320, y: 180, width: 1156, height: 618),
            zOrder: 0,
            state: .normal,
            isPopup: false,
            isFocused: true
        )
        let minimized = CoherenceWindowDescriptor(
            windowId: 102,
            ownerId: nil,
            pid: 1002,
            title: "Explorer",
            appName: "explorer",
            bounds: CoherenceWindowRect(x: 0, y: 0, width: 800, height: 600),
            zOrder: 1,
            state: .minimized,
            isPopup: false,
            isFocused: false
        )
        let fullscreenPopup = CoherenceWindowDescriptor(
            windowId: 201,
            ownerId: 101,
            pid: 1001,
            title: "Overlay",
            appName: "WindowsTerminal",
            bounds: CoherenceWindowRect(x: 0, y: 0, width: 2560, height: 1440),
            zOrder: 2,
            state: .normal,
            isPopup: true,
            isFocused: false
        )
        let orphanPopup = CoherenceWindowDescriptor(
            windowId: 202,
            ownerId: nil,
            pid: 9999,
            title: "TextInputHost",
            appName: "TextInputHost",
            bounds: CoherenceWindowRect(x: 400, y: 200, width: 600, height: 400),
            zOrder: 3,
            state: .normal,
            isPopup: true,
            isFocused: false
        )
        let ownedDropdown = CoherenceWindowDescriptor(
            windowId: 203,
            ownerId: 101,
            pid: 1001,
            title: "Dropdown",
            appName: "WindowsTerminal",
            bounds: CoherenceWindowRect(x: 420, y: 240, width: 240, height: 180),
            zOrder: 4,
            state: .normal,
            isPopup: true,
            isFocused: false
        )
        let compactMenu = CoherenceWindowDescriptor(
            windowId: 204,
            ownerId: nil,
            pid: 8888,
            title: "Menu",
            appName: "explorer",
            bounds: CoherenceWindowRect(x: 500, y: 300, width: 200, height: 260),
            zOrder: 5,
            state: .normal,
            isPopup: true,
            isFocused: false
        )

        let visibleIds: Set<UInt64> = [terminal.windowId]
        let visiblePids: Set<UInt32> = [terminal.pid]

        #expect(CoherenceCropPlacement.shouldProjectWindow(terminal, screenWidth: screenW, screenHeight: screenH, visibleTopLevelIds: visibleIds, visibleTopLevelPids: visiblePids))
        #expect(!CoherenceCropPlacement.shouldProjectWindow(minimized, screenWidth: screenW, screenHeight: screenH, visibleTopLevelIds: visibleIds, visibleTopLevelPids: visiblePids))
        #expect(!CoherenceCropPlacement.shouldProjectWindow(fullscreenPopup, screenWidth: screenW, screenHeight: screenH, visibleTopLevelIds: visibleIds, visibleTopLevelPids: visiblePids))
        #expect(!CoherenceCropPlacement.shouldProjectWindow(orphanPopup, screenWidth: screenW, screenHeight: screenH, visibleTopLevelIds: visibleIds, visibleTopLevelPids: visiblePids))
        #expect(CoherenceCropPlacement.shouldProjectWindow(ownedDropdown, screenWidth: screenW, screenHeight: screenH, visibleTopLevelIds: visibleIds, visibleTopLevelPids: visiblePids))
        #expect(CoherenceCropPlacement.shouldProjectWindow(compactMenu, screenWidth: screenW, screenHeight: screenH, visibleTopLevelIds: visibleIds, visibleTopLevelPids: visiblePids))
    }

    @Test("Atlas-aware video crop uses atlasRect while pointer mapping strictly uses desktop bounds")
    func coherenceAtlasCropVsDesktopPointerMapping() {
        // Window sits at (1000, 400, 800x600) on a 2560x1440 desktop,
        // but is packed in the GPU Atlas at (0, 0, 800x600) inside a 1920x1080 Atlas texture.
        let desc = CoherenceWindowDescriptor(
            windowId: 501,
            ownerId: nil,
            pid: 4242,
            title: "Edge",
            appName: "msedge",
            bounds: CoherenceWindowRect(x: 1000, y: 400, width: 800, height: 600),
            atlasRect: CoherenceWindowRect(x: 0, y: 0, width: 800, height: 600),
            zOrder: 0,
            state: .normal,
            isPopup: false,
            isFocused: true
        )

        // 1. Video display crop MUST use atlasRect inside (1920, 1080)
        let atlasCrop = CoherenceCropPlacement.computeVideoCrop(
            descriptor: desc,
            screenWidth: 2560,
            screenHeight: 1440,
            atlasWidth: 1920,
            atlasHeight: 1080,
            canvasWidth: 400,
            canvasHeight: 300
        )
        #expect(atlasCrop != nil)
        if let atlasCrop {
            // scaleX = 400 / 800 = 0.5, scaleY = 300 / 600 = 0.5
            // drawW = 1920 * 0.5 = 960, drawH = 1080 * 0.5 = 540
            // offsetX = 0, hostBottom = 600 -> offsetY = -(1080 - 600) * 0.5 = -240
            #expect(abs(atlasCrop.drawWidth - 960) < 0.1)
            #expect(abs(atlasCrop.drawHeight - 540) < 0.1)
            #expect(abs(atlasCrop.offsetX - 0) < 0.1)
            #expect(abs(atlasCrop.offsetY - (-240)) < 0.1)
        }

        // 2. Fallback when atlasWidth/atlasHeight is nil or 0 MUST use descriptor.bounds inside (2560, 1440)
        let fallbackCrop = CoherenceCropPlacement.computeVideoCrop(
            descriptor: desc,
            screenWidth: 2560,
            screenHeight: 1440,
            atlasWidth: nil,
            atlasHeight: nil,
            canvasWidth: 400,
            canvasHeight: 300
        )
        #expect(fallbackCrop != nil)
        if let fallbackCrop {
            #expect(abs(fallbackCrop.drawWidth - 1280) < 0.1)
            #expect(abs(fallbackCrop.drawHeight - 720) < 0.1)
            #expect(abs(fallbackCrop.offsetX - (-500)) < 0.1)
            // hostBottom = 400 + 600 = 1000 -> -(1440 - 1000) * 0.5 = -220
            #expect(abs(fallbackCrop.offsetY - (-220)) < 0.1)
        }

        // 3. Pointer mapping MUST ALWAYS use descriptor.bounds inside (2560, 1440), NOT atlasRect!
        // Local top-left (0, 300) maps to host desktop (1000, 400) on 2560x1440 -> (1000/2560, 400/1440)
        let pointerTopLeft = CoherenceCropPlacement.mapLocalPointToHostNormalized(
            localPoint: CGPoint(x: 0, y: 300),
            canvasSize: CGSize(width: 400, height: 300),
            windowRect: desc.bounds,
            screenWidth: 2560,
            screenHeight: 1440,
            clamp: false
        )
        #expect(pointerTopLeft != nil)
        if let pointerTopLeft {
            let expectedX = Int(((1000.0 / 2560.0) * 65535.0).rounded())
            let expectedY = Int(((400.0 / 1440.0) * 65535.0).rounded())
            #expect(abs(Int(pointerTopLeft.0) - expectedX) <= 2)
            #expect(abs(Int(pointerTopLeft.1) - expectedY) <= 2)
        }
    }

    @Test("Single-titlebar Coherence windows have zero chrome height and accurate frame/resize math")
    @MainActor
    func coherenceSingleTitlebarFrameAndResizeMath() {
        #expect(CoherenceWindowManager.chromeHeight == 0)

        let visibleFrame = CGRect(x: 0, y: 40, width: 1728, height: 1040)
        let hostBounds = CoherenceWindowRect(x: 200, y: 120, width: 1200, height: 800)
        let frame = CoherenceCropPlacement.computeTopLevelWindowFrame(
            bounds: hostBounds,
            scale: 0.5,
            visibleFrame: visibleFrame,
            chromeHeight: CoherenceWindowManager.chromeHeight
        )
        // 1200 * 0.5 = 600, 800 * 0.5 = 400 (0 extra titlebar height)
        #expect(abs(frame.width - 600) < 0.1)
        #expect(abs(frame.height - 400) < 0.1)
        #expect(abs(frame.origin.x - 100) < 0.1)
        // topOffset = 120 * 0.5 = 60 -> y = 1080 - 60 - 400 = 620
        #expect(abs(frame.origin.y - 620) < 0.1)

        // Resizing local frame to 700x450 at 0.5 scale maps cleanly back to 1400x900 on host
        let resized = CoherenceCropPlacement.computeResizedHostBounds(
            localFrameSize: CGSize(width: 700, height: 450),
            scale: 0.5,
            originX: hostBounds.x,
            originY: hostBounds.y,
            chromeHeight: CoherenceWindowManager.chromeHeight
        )
        #expect(resized == CoherenceWindowRect(x: 200, y: 120, width: 1400, height: 900))

        // Floating CoherenceDockPanel is borderless, non-activating, floating, and stays visible on deactivate
        let dock = CoherenceDockPanel(contentRect: NSRect(x: 0, y: 0, width: 320, height: 42))
        #expect(dock.styleMask.contains(.borderless))
        #expect(dock.styleMask.contains(.nonactivatingPanel))
        #expect(dock.level == .floating)
        #expect(dock.hidesOnDeactivate == false)
        #expect(dock.canBecomeMain == false)
    }

    @Test("CoherenceState and CoherenceWindowDescriptor JSON decoding with and without Atlas fields")
    func coherenceJsonDecodingWithAndWithoutAtlasFields() throws {
        // 1. Payload WITH atlas_width, atlas_height, and per-window atlas_rect
        let atlasJSON = """
        {
          "enabled": true,
          "generation": 7,
          "screen_width": 2560,
          "screen_height": 1440,
          "atlas_width": 1920,
          "atlas_height": 1080,
          "windows": [
            {
              "window_id": 1001,
              "owner_id": null,
              "pid": 4120,
              "title": "Visual Studio Code",
              "app_name": "Code",
              "bounds": { "x": 120, "y": 80, "width": 1120, "height": 700 },
              "atlas_rect": { "x": 0, "y": 0, "width": 1120, "height": 700 },
              "z_order": 0,
              "state": "normal",
              "is_popup": false,
              "is_focused": true
            }
          ],
          "apps": [
            { "id": "vscode", "name": "Visual Studio Code", "exec_hint": "code" }
          ]
        }
        """
        let atlasData = Data(atlasJSON.utf8)
        let decodedAtlas = try JSONDecoder().decode(CoherenceState.self, from: atlasData)
        #expect(decodedAtlas.screenWidth == 2560)
        #expect(decodedAtlas.screenHeight == 1440)
        #expect(decodedAtlas.atlasWidth == 1920)
        #expect(decodedAtlas.atlasHeight == 1080)
        #expect(decodedAtlas.windows.count == 1)
        #expect(decodedAtlas.windows[0].atlasRect == CoherenceWindowRect(x: 0, y: 0, width: 1120, height: 700))
        #expect(decodedAtlas.windows[0].bounds == CoherenceWindowRect(x: 120, y: 80, width: 1120, height: 700))
        #expect(decodedAtlas.apps.count == 1)
        #expect(decodedAtlas.apps[0].execHint == "code")

        // Verify fromSnapshotDict matches JSONDecoder
        let atlasDict = try #require(try JSONSerialization.jsonObject(with: atlasData) as? [String: Any])
        let fromDictAtlas = try #require(
            CoherenceState.fromSnapshotDict(atlasDict, fallbackWidth: 1920, fallbackHeight: 1080, existing: nil)
        )
        #expect(fromDictAtlas.atlasWidth == 1920)
        #expect(fromDictAtlas.atlasHeight == 1080)
        #expect(fromDictAtlas.windows[0].atlasRect == CoherenceWindowRect(x: 0, y: 0, width: 1120, height: 700))

        // 2. Legacy payload WITHOUT atlas_width, atlas_height, or atlas_rect (backwards-compatible)
        let legacyJSON = """
        {
          "enabled": true,
          "generation": 8,
          "screen_width": 2560,
          "screen_height": 1440,
          "windows": [
            {
              "window_id": 1002,
              "pid": 5192,
              "title": "Windows Terminal",
              "app_name": "WindowsTerminal",
              "bounds": { "x": 300, "y": 150, "width": 900, "height": 500 },
              "z_order": 1,
              "state": "normal",
              "is_popup": false,
              "is_focused": false
            }
          ],
          "apps": []
        }
        """
        let legacyData = Data(legacyJSON.utf8)
        let decodedLegacy = try JSONDecoder().decode(CoherenceState.self, from: legacyData)
        #expect(decodedLegacy.screenWidth == 2560)
        #expect(decodedLegacy.screenHeight == 1440)
        #expect(decodedLegacy.atlasWidth == nil)
        #expect(decodedLegacy.atlasHeight == nil)
        #expect(decodedLegacy.windows.count == 1)
        #expect(decodedLegacy.windows[0].atlasRect == nil)

        // Transition from Atlas snapshot -> non-Atlas snapshot clears atlasWidth/atlasHeight cleanly
        let legacyDict = try #require(try JSONSerialization.jsonObject(with: legacyData) as? [String: Any])
        let fromDictLegacy = try #require(
            CoherenceState.fromSnapshotDict(legacyDict, fallbackWidth: 1920, fallbackHeight: 1080, existing: fromDictAtlas)
        )
        #expect(fromDictLegacy.atlasWidth == nil)
        #expect(fromDictLegacy.atlasHeight == nil)
        #expect(fromDictLegacy.windows[0].atlasRect == nil)
    }

    @Test("Authentic tray template icon, fullscreen titlebar hiding, and ref-counted hover cursor")
    @MainActor
    func trayIconFullscreenTitlebarAndHoverCursor() {
        let idleIcon = RemotersBrandIcon.makeTrayTemplateImage(sharing: false)
        let sharingIcon = RemotersBrandIcon.makeTrayTemplateImage(sharing: true)
        #expect(idleIcon.size == NSSize(width: 18, height: 18))
        #expect(sharingIcon.size == NSSize(width: 18, height: 18))
        #expect(idleIcon.isTemplate == true)
        #expect(sharingIcon.isTemplate == true)

        // Fullscreen titlebar hiding: hidden ONLY in fullscreen during an active non-Coherence session
        let store = AppStore()
        FixtureFactory.apply(scene: "session-transfer", to: store)
        #expect(store.isFullScreen == false)
        #expect(store.shouldHideTitleBar == false)

        store.setFullScreen(true)
        #expect(store.isFullScreen == true)
        #expect(store.shouldHideTitleBar == true)

        // Switching to Home tab in fullscreen keeps top bar visible
        let activeSessionTab = store.activeTab
        store.activeTab = .home
        #expect(store.shouldHideTitleBar == false)
        store.activeTab = activeSessionTab
        #expect(store.shouldHideTitleBar == true)

        // Coherence fixture tab keeps top bar visible even in fullscreen
        let cohStore = AppStore()
        FixtureFactory.apply(scene: "session-coherence", to: cohStore)
        cohStore.setFullScreen(true)
        #expect(cohStore.shouldHideTitleBar == false)

        // Ref-counted hover cursor coordinator never leaks or underflows
        let t1 = UUID()
        let t2 = UUID()
        let coord = HoverCursorCoordinator.shared
        #expect(coord.activeHoverCount == 0)
        coord.setHovering(true, token: t1)
        coord.setHovering(true, token: t2)
        #expect(coord.activeHoverCount == 2)
        coord.setHovering(false, token: t1)
        #expect(coord.activeHoverCount == 1)
        coord.setHovering(false, token: t2)
        coord.setHovering(false, token: t2) // idempotent double-pop guard
        #expect(coord.activeHoverCount == 0)
    }

    @Test("App stays alive when main window hides for live Coherence Mode")
    @MainActor
    func appStaysAliveDuringLiveCoherenceHide() {
        #expect(
            RemotersAppDelegate.shouldTerminateAfterLastWindowClosed(
                isFixtureMode: false,
                isSharing: false,
                hasActiveLiveCoherence: true
            ) == false
        )
        #expect(
            RemotersAppDelegate.shouldTerminateAfterLastWindowClosed(
                isFixtureMode: false,
                isSharing: true,
                hasActiveLiveCoherence: false
            ) == false
        )
        #expect(
            RemotersAppDelegate.shouldTerminateAfterLastWindowClosed(
                isFixtureMode: false,
                isSharing: false,
                hasActiveLiveCoherence: false
            ) == true
        )
        #expect(
            RemotersAppDelegate.shouldTerminateAfterLastWindowClosed(
                isFixtureMode: true,
                isSharing: false,
                hasActiveLiveCoherence: true
            ) == true
        )

        let liveStore = AppStore()
        FixtureFactory.apply(scene: "session-coherence", to: liveStore)
        liveStore.sessions[0].coherence?.isFixtureStage = false
        #expect(liveStore.hasActiveLiveCoherence == true)

        let fixtureStore = AppStore()
        FixtureFactory.apply(scene: "session-coherence", to: fixtureStore)
        #expect(fixtureStore.hasActiveLiveCoherence == false)
    }

    @Test("Coherence host drag delta translates local NSWindow cleanly across screens")
    func coherenceHostDragDeltaTranslatesLocalFrame() {
        let desktop = CGRect(x: 0, y: 0, width: 1728, height: 1080)
        let current = NSRect(x: 200, y: 400, width: 600, height: 400) // top edge y = 800
        let prev = CoherenceWindowRect(x: 100, y: 120, width: 1200, height: 800)

        // 1. Pure host titlebar move: (+160, +80) at 0.5 scale -> (+80, -40) in AppKit Y-up
        let moved = CoherenceCropPlacement.applyHostDeltaToLocalFrame(
            currentFrame: current,
            prevBounds: prev,
            nextBounds: CoherenceWindowRect(x: 260, y: 200, width: 1200, height: 800),
            scale: 0.5,
            desktopBounds: desktop
        )
        #expect(moved == NSRect(x: 280, y: 360, width: 600, height: 400))

        // 2. Pure resize: (+200, +100) host size -> (+100, +50) local size, top edge stays at y = 800
        let resized = CoherenceCropPlacement.applyHostDeltaToLocalFrame(
            currentFrame: current,
            prevBounds: prev,
            nextBounds: CoherenceWindowRect(x: 100, y: 120, width: 1400, height: 900),
            scale: 0.5,
            desktopBounds: desktop
        )
        #expect(resized == NSRect(x: 200, y: 350, width: 700, height: 450))

        // 3. Combined move + resize: (+100, -40) pos, (-200, +100) size -> (+50, +20) top-left, 500x450 size
        let combined = CoherenceCropPlacement.applyHostDeltaToLocalFrame(
            currentFrame: current,
            prevBounds: prev,
            nextBounds: CoherenceWindowRect(x: 200, y: 80, width: 1000, height: 900),
            scale: 0.5,
            desktopBounds: desktop
        )
        #expect(combined == NSRect(x: 250, y: 370, width: 500, height: 450))

        // 4. Far off-screen host move still keeps grab handle reachable inside desktopBounds
        let clamped = CoherenceCropPlacement.applyHostDeltaToLocalFrame(
            currentFrame: current,
            prevBounds: prev,
            nextBounds: CoherenceWindowRect(x: 5000, y: -2000, width: 1200, height: 800),
            scale: 0.5,
            desktopBounds: desktop
        )
        #expect(clamped.minX <= desktop.maxX - 80)
        #expect(clamped.maxY <= desktop.maxY)
    }

    @Test("Native titlebar drag zone excludes right caption buttons and maximize frame clears dock")
    func coherenceTitlebarDragZoneAndMaximizeFrame() {
        let size = CGSize(width: 900, height: 600)
        // Top-left & top-center inside titlebar -> drag zone
        #expect(CoherenceCropPlacement.isInNativeTitlebarDragZone(localPoint: CGPoint(x: 60, y: 585), canvasSize: size))
        #expect(CoherenceCropPlacement.isInNativeTitlebarDragZone(localPoint: CGPoint(x: 450, y: 575), canvasSize: size))
        // Top-right (− □ ✕) caption button area -> NOT drag zone
        #expect(!CoherenceCropPlacement.isInNativeTitlebarDragZone(localPoint: CGPoint(x: 880, y: 585), canvasSize: size))
        #expect(!CoherenceCropPlacement.isInNativeTitlebarDragZone(localPoint: CGPoint(x: 780, y: 585), canvasSize: size))
        // Client body below titlebar -> NOT drag zone
        #expect(!CoherenceCropPlacement.isInNativeTitlebarDragZone(localPoint: CGPoint(x: 300, y: 400), canvasSize: size))

        // Maximize clears bottom floating Coherence Dock
        let visible = CGRect(x: 0, y: 40, width: 1728, height: 1040)
        let maxFrame = CoherenceCropPlacement.computeMaximizedLocalFrame(visibleFrame: visible)
        #expect(maxFrame.minX == 6)
        #expect(maxFrame.minY >= visible.minY + 68)
        #expect(maxFrame.maxX == visible.maxX - 6)
        #expect(maxFrame.maxY == visible.maxY - 6)
    }

    @Test("Replay status parser decodes rewind_duration_us, buffered_ms fallback, and keyframe ticks")
    @MainActor
    func replayStatusParserDecodesDurationPositionAndKeyframes() {
        let store = AppStore()
        FixtureFactory.apply(scene: "session-replay", to: store)
        #expect(store.sessions.count == 1)

        store.applyReplayStatus([
            "preset_secs": 30,
            "buffered_ms": 12_500,
            "rewind_active": true,
            "rewind_playing": true,
            "rewind_position_us": 7_500_000,
            "rewind_duration_us": 12_500_000,
            "keyframe_fractions": [0.0, 0.25, 0.5, 0.75],
        ], at: 0)

        let rw = store.sessions[0].rewind
        #expect(rw != nil)
        if let rw {
            #expect(abs(rw.durationSecs - 12.5) < 0.01)
            #expect(abs(rw.behindLiveSecs - 5.0) < 0.01)
            #expect(abs(rw.progressFraction - 0.6) < 0.01)
            #expect(rw.playing == true)
            #expect(rw.keyframeFractions == [0.0, 0.25, 0.5, 0.75])
        }

        // Exit clears rewind cleanly
        store.applyReplayStatus([
            "preset_secs": 30,
            "rewind_active": false,
        ], at: 0)
        #expect(store.sessions[0].rewind == nil)
    }

    @Test("Direct VK routing for ABC/US keylayouts, IME routing for CJK/marked text, and numpad mapping")
    @MainActor
    func keyboardRoutingAndNumpadMapping() {
        // Standard keyboard layouts bypass NSTextInputContext so letters/digits reach Windows/games directly.
        #expect(!RemoteKeyboardForwarder.shouldRouteThroughInputContext(
            selectedInputSource: "com.apple.keylayout.ABC",
            hasMarkedText: false
        ))
        #expect(!RemoteKeyboardForwarder.shouldRouteThroughInputContext(
            selectedInputSource: "com.apple.keylayout.US",
            hasMarkedText: false
        ))
        #expect(!RemoteKeyboardForwarder.shouldRouteThroughInputContext(
            selectedInputSource: nil,
            hasMarkedText: false
        ))

        // CJK / third-party IMEs and active composition route through NSTextInputContext.
        #expect(RemoteKeyboardForwarder.shouldRouteThroughInputContext(
            selectedInputSource: "com.apple.inputmethod.SCIM.ITABC",
            hasMarkedText: false
        ))
        #expect(RemoteKeyboardForwarder.shouldRouteThroughInputContext(
            selectedInputSource: "com.apple.keylayout.ABC",
            hasMarkedText: true
        ))

        // Letters, top-row digits, and numpad digits/operators map cleanly to Windows VK codes.
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(0, hostOs: .windows, swapCmdCtrl: false) == 0x41)   // A
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(6, hostOs: .windows, swapCmdCtrl: false) == 0x5A)   // Z
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(29, hostOs: .windows, swapCmdCtrl: false) == 0x30)  // 0
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(25, hostOs: .windows, swapCmdCtrl: false) == 0x39)  // 9
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(82, hostOs: .windows, swapCmdCtrl: false) == 0x60)  // Numpad 0
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(92, hostOs: .windows, swapCmdCtrl: false) == 0x69)  // Numpad 9
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(69, hostOs: .windows, swapCmdCtrl: false) == 0x6B)  // Numpad +
        #expect(RemoteKeyMapper.mapMacKeyCodeToVK(78, hostOs: .windows, swapCmdCtrl: false) == 0x6D)  // Numpad -
    }

    @Test("Closing active session safely tears down SessionView without array out-of-range trap")
    @MainActor
    func closeSessionDoesNotTrapSwiftUIViews() {
        let store = AppStore()
        FixtureFactory.apply(scene: "session", to: store)
        #expect(store.sessions.count == 1)
        let sid = store.sessions[0].id
        let palette = AppPalette.resolved(for: .dark)

        let mainHost = NSHostingView(rootView: MainWindowView(store: store))
        mainHost.frame = NSRect(x: 0, y: 0, width: 1200, height: 800)
        mainHost.layoutSubtreeIfNeeded()

        let sessionHost = NSHostingView(rootView: SessionView(store: store, sessionId: sid, palette: palette))
        sessionHost.frame = NSRect(x: 0, y: 0, width: 1200, height: 800)
        sessionHost.layoutSubtreeIfNeeded()

        let popoverHost = NSHostingView(rootView: ControlCenterPopover(store: store, sessionId: sid, palette: palette))
        popoverHost.frame = NSRect(x: 0, y: 0, width: 320, height: 540)
        popoverHost.layoutSubtreeIfNeeded()

        let coherenceHost = NSHostingView(
            rootView: CoherenceWorkspaceView(
                store: store,
                sessionId: sid,
                coherence: FixtureFactory.makeCoherenceState(isFixtureStage: true),
                palette: palette
            )
        )
        coherenceHost.frame = NSRect(x: 0, y: 0, width: 1200, height: 800)
        coherenceHost.layoutSubtreeIfNeeded()

        // Disconnecting removes the session; all mounted views must handle the missing session cleanly.
        store.closeSession(sid)
        #expect(store.sessions.isEmpty)
        #expect(store.activeTab == .home)

        mainHost.layoutSubtreeIfNeeded()
        sessionHost.layoutSubtreeIfNeeded()
        popoverHost.layoutSubtreeIfNeeded()
        coherenceHost.layoutSubtreeIfNeeded()
    }

    @Test("StatsHudLayout clamps dragged offset within container bounds")
    func statsHudLayoutClampedOffset() {
        let container = CGSize(width: 1200, height: 800)
        let card = CGSize(width: 274, height: 300)

        // Negative proposed offsets clamp cleanly to (0, 0).
        let clampedNeg = StatsHudLayout.clampedOffset(
            proposed: CGSize(width: -40, height: -25),
            containerSize: container,
            cardSize: card
        )
        #expect(clampedNeg == .zero)

        // Excessively large offsets clamp to (container - card - 2 * margin).
        let clampedMax = StatsHudLayout.clampedOffset(
            proposed: CGSize(width: 2000, height: 1500),
            containerSize: container,
            cardSize: card
        )
        #expect(clampedMax == CGSize(width: 1200 - 274 - 24, height: 800 - 300 - 24))

        // Mid-range offset stays unchanged.
        let valid = CGSize(width: 320, height: 180)
        #expect(StatsHudLayout.clampedOffset(proposed: valid, containerSize: container, cardSize: card) == valid)

        // Smaller container never yields negative coordinates.
        let tiny = StatsHudLayout.clampedOffset(
            proposed: CGSize(width: 50, height: 50),
            containerSize: CGSize(width: 200, height: 200),
            cardSize: card
        )
        #expect(tiny == .zero)

        // Zero container size gracefully preserves non-negative proposed offsets.
        let unmeasured = StatsHudLayout.clampedOffset(
            proposed: CGSize(width: 120, height: -10),
            containerSize: .zero,
            cardSize: card
        )
        #expect(unmeasured == CGSize(width: 120, height: 0))
    }

    @Test("Coherence corner/edge resize hit-testing, anchored frame math, and host bounds clamping")
    func coherenceCornerEdgeResizeAndClamping() {
        let size = CGSize(width: 900, height: 600)

        // All 4 corners
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 4, y: 4), canvasSize: size) == [.left, .bottom])
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 892, y: 8), canvasSize: size) == [.right, .bottom])
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 6, y: 592), canvasSize: size) == [.left, .top])
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 897, y: 597), canvasSize: size) == [.right, .top])

        // All 4 edges
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 3, y: 300), canvasSize: size) == .left)
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 897, y: 300), canvasSize: size) == .right)
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 450, y: 3), canvasSize: size) == .bottom)
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 120, y: 597), canvasSize: size) == .top)

        // Top-center drag pill, top-right caption buttons (close X), and interior return []
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 450, y: 597), canvasSize: size) == [])
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 882, y: 584), canvasSize: size) == [])
        #expect(CoherenceCropPlacement.hitTestResizeEdge(localPoint: CGPoint(x: 450, y: 300), canvasSize: size) == [])

        // Anchored frame resize for all 4 corners + minSize clamp without anchor drift
        let start = NSRect(x: 200, y: 150, width: 600, height: 400)
        let br = CoherenceCropPlacement.computeLocalResizedFrame(
            startFrame: start,
            edge: [.right, .bottom],
            deltaScreen: CGSize(width: 80, height: -40)
        )
        #expect(br == NSRect(x: 200, y: 110, width: 680, height: 440))

        let tl = CoherenceCropPlacement.computeLocalResizedFrame(
            startFrame: start,
            edge: [.left, .top],
            deltaScreen: CGSize(width: -50, height: 60)
        )
        #expect(tl == NSRect(x: 150, y: 150, width: 650, height: 460))

        let tr = CoherenceCropPlacement.computeLocalResizedFrame(
            startFrame: start,
            edge: [.right, .top],
            deltaScreen: CGSize(width: 40, height: 30)
        )
        #expect(tr == NSRect(x: 200, y: 150, width: 640, height: 430))

        let blClamp = CoherenceCropPlacement.computeLocalResizedFrame(
            startFrame: start,
            edge: [.left, .bottom],
            deltaScreen: CGSize(width: 900, height: 900),
            minSize: CGSize(width: 260, height: 180)
        )
        #expect(blClamp.width == 260)
        #expect(blClamp.height == 180)
        #expect(blClamp.maxX == start.maxX)
        #expect(blClamp.maxY == start.maxY)

        // Enlarging near right/bottom edge of desktop shifts origin inward instead of clipping width/height
        let hostBounds = CoherenceCropPlacement.computeResizedHostBounds(
            localFrameSize: CGSize(width: 1000, height: 600),
            scale: 0.5,
            originX: 2500,
            originY: 1400,
            chromeHeight: 0,
            screenWidth: 3840,
            screenHeight: 2160
        )
        #expect(hostBounds == CoherenceWindowRect(x: 1840, y: 960, width: 2000, height: 1200))
    }

    @Test("RemoteCursorMapper maps wire cursor shapes to native NSCursor instances")
    @MainActor
    func remoteCursorMapperCoversShapes() {
        _ = NSApplication.shared
        let pairs: [(String, NSCursor)] = [
            ("arrow", .arrow),
            ("ibeam", .iBeam),
            ("ibeam_vertical", .iBeamCursorForVerticalLayout),
            ("pointing_hand", .pointingHand),
            ("crosshair", .crosshair),
            ("open_hand", .openHand),
            ("closed_hand", .closedHand),
            ("not_allowed", .operationNotAllowed),
            ("resize_ew", .resizeLeftRight),
            ("resize_ns", .resizeUpDown),
            ("hidden", RemoteCursorMapper.hiddenCursor),
            ("unknown_future_shape", .arrow),
        ]
        for (shape, expected) in pairs {
            let matches = (RemoteCursorMapper.cursor(for: shape) === expected)
            #expect(matches)
        }

        let nwseNotArrow = (RemoteCursorMapper.cursor(for: "resize_nwse") !== NSCursor.arrow)
        let neswNotArrow = (RemoteCursorMapper.cursor(for: "resize_nesw") !== NSCursor.arrow)
        #expect(nwseNotArrow)
        #expect(neswNotArrow)

        for shape in ["arrow", "ibeam", "pointing_hand", "crosshair", "resize_ew", "resize_ns", "resize_nwse", "resize_nesw", "hidden"] {
            #expect(RemoteCursorMapper.isKnownShape(shape))
        }
        #expect(!RemoteCursorMapper.isKnownShape("unknown_future_shape"))

        // Custom RGBA bitmap cursor decoding, scaling, hotspot, caching, and fallback
        let scale4kTo1728 = RemoteCursorMapper.computeCustomCursorDrawScale(
            viewportSize: CGSize(width: 1728, height: 972),
            frameSize: CGSize(width: 3456, height: 1944),
            customWidth: 64,
            customHeight: 64
        )
        #expect(abs(scale4kTo1728 - 0.5) < 0.001)

        let clampLow = RemoteCursorMapper.computeCustomCursorDrawScale(
            viewportSize: CGSize(width: 400, height: 225),
            frameSize: CGSize(width: 3840, height: 2160),
            customWidth: 32,
            customHeight: 32
        )
        #expect(clampLow == 0.5)

        let pixels = Data([
            255, 0, 0, 255,     0, 255, 0, 128,
            0, 0, 255, 255,     255, 255, 255, 0,
            255, 0, 0, 255,     0, 255, 0, 128,
            0, 0, 255, 255,     255, 255, 255, 0,
            255, 0, 0, 255,     0, 255, 0, 128,
            0, 0, 255, 255,     255, 255, 255, 0,
            255, 0, 0, 255,     0, 255, 0, 128,
            0, 0, 255, 255,     255, 255, 255, 0,
        ])
        let payload = RemoteCursorPayload(
            shape: "arrow",
            customWidth: 4,
            customHeight: 4,
            hotspotX: 2,
            hotspotY: 2,
            customRgbaBase64: pixels.base64EncodedString()
        )
        let custom1 = RemoteCursorMapper.cursor(for: payload, drawScale: 0.5)
        let custom2 = RemoteCursorMapper.cursor(for: payload, drawScale: 0.5)
        let notArrow = (custom1 !== NSCursor.arrow)
        let sameCached = (custom1 === custom2)
        #expect(notArrow)
        #expect(sameCached)
        #expect(custom1.image.size == NSSize(width: 2, height: 2))
        #expect(custom1.hotSpot == NSPoint(x: 1, y: 1))

        let badPayload = RemoteCursorPayload(
            shape: "crosshair",
            customWidth: 32,
            customHeight: 32,
            hotspotX: 0,
            hotspotY: 0,
            customRgbaBase64: "AAAA"
        )
        let fallbackMatches = (RemoteCursorMapper.cursor(for: badPayload, drawScale: 1.0) === NSCursor.crosshair)
        #expect(fallbackMatches)
    }
}
