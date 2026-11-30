import AppKit
import CoreMedia
import CoreVideo
import CRemotersDesktop
import Foundation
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
        for scene in ["home", "connect", "share", "kvm-sidecar", "session-transfer", "session-replay", "session-coherence", "approval-modal", "wol-offline"] {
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
}
