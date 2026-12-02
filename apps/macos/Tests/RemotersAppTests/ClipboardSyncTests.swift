import AppKit
import CRemotersDesktop
import Foundation
import Testing
@testable import RemotersApp

@Suite("Clipboard Sync & Register Invite Code Tests")
@MainActor
struct ClipboardSyncTests {
    private func makeIsolatedPasteboard(name: String) -> NSPasteboard {
        NSPasteboard(name: NSPasteboard.Name("com.remoters.tests.\(name).\(UUID().uuidString)"))
    }

    private func makePngData(width: Int = 8, height: Int = 8) throws -> Data {
        let rep = try #require(
            NSBitmapImageRep(
                bitmapDataPlanes: nil,
                pixelsWide: width,
                pixelsHigh: height,
                bitsPerSample: 8,
                samplesPerPixel: 4,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: .deviceRGB,
                bytesPerRow: 0,
                bitsPerPixel: 0
            )
        )
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        NSColor.systemBlue.setFill()
        NSRect(x: 0, y: 0, width: width, height: height).fill()
        NSGraphicsContext.restoreGraphicsState()
        return try #require(rep.representation(using: .png, properties: [:]))
    }

    @Test("ClipboardSyncManager round-trips text and suppresses echo")
    func clipboardTextAndEchoSuppression() {
        let pb = makeIsolatedPasteboard(name: "text")
        pb.clearContents()
        let mgr = ClipboardSyncManager(pasteboard: pb)

        #expect(mgr.pollLocalChange() == nil)

        pb.clearContents()
        pb.setString("hello remote.rs", forType: .string)
        #expect(mgr.pollLocalChange() == .text("hello remote.rs"))
        #expect(mgr.pollLocalChange() == nil)

        // Writing remote text must not echo back on the next poll.
        mgr.writeRemoteText("from windows host")
        #expect(pb.string(forType: .string) == "from windows host")
        #expect(mgr.pollLocalChange() == nil)
    }

    @Test("ClipboardSyncManager round-trips PNG images and converts TIFF to PNG")
    func clipboardImagePngAndTiffConversion() throws {
        let pb = makeIsolatedPasteboard(name: "image")
        let mgr = ClipboardSyncManager(pasteboard: pb)
        let png = try makePngData()

        pb.clearContents()
        pb.setData(png, forType: .png)
        if case .image(let fmt, let data) = mgr.pollLocalChange() {
            #expect(fmt == UInt8(REMOTERS_CLIPBOARD_IMAGE_PNG))
            #expect(data == png)
        } else {
            Issue.record("Expected PNG clipboard image payload")
        }

        // TIFF-only pasteboard entry should normalize to PNG.
        let image = try #require(NSImage(data: png))
        let tiff = try #require(image.tiffRepresentation)
        pb.clearContents()
        pb.setData(tiff, forType: .tiff)
        if case .image(let fmt, let data) = mgr.pollLocalChange() {
            #expect(fmt == UInt8(REMOTERS_CLIPBOARD_IMAGE_PNG))
            #expect(!data.isEmpty)
        } else {
            Issue.record("Expected TIFF->PNG clipboard image payload")
        }

        // Writing remote image preserves format and suppresses echo.
        mgr.writeRemoteImage(format: UInt8(REMOTERS_CLIPBOARD_IMAGE_PNG), data: png)
        #expect(pb.data(forType: .png) == png)
        #expect(mgr.pollLocalChange() == nil)
    }

    @Test("ClipboardSyncManager prioritizes file URLs and flags large selections")
    func clipboardFilesPriorityAndThreshold() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("remoters-clip-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        var urls: [NSURL] = []
        for idx in 0..<2 {
            let file = tmpDir.appendingPathComponent("sample-\(idx).txt")
            try Data("hello \(idx)".utf8).write(to: file)
            urls.append(file as NSURL)
        }

        let pb = makeIsolatedPasteboard(name: "files")
        let mgr = ClipboardSyncManager(pasteboard: pb)
        pb.clearContents()
        pb.writeObjects(urls)
        // Even if text is also present, file URLs win.
        if case .files(let paths) = mgr.pollLocalChange() {
            #expect(paths.count == 2)
        } else {
            Issue.record("Expected file URLs clipboard payload")
        }

        // Exceeding maxFilesCount (50) triggers `.largeFiles`.
        var manyUrls: [NSURL] = []
        for idx in 0...(ClipboardSyncManager.maxFilesCount) {
            let file = tmpDir.appendingPathComponent("many-\(idx).txt")
            try Data("x".utf8).write(to: file)
            manyUrls.append(file as NSURL)
        }
        pb.clearContents()
        pb.writeObjects(manyUrls)
        if case .largeFiles(let paths, let count, _) = mgr.pollLocalChange() {
            #expect(paths.count == ClipboardSyncManager.maxFilesCount + 1)
            #expect(count == ClipboardSyncManager.maxFilesCount + 1)
        } else {
            Issue.record("Expected largeFiles clipboard payload when exceeding maxFilesCount")
        }

        // Writing remote files writes URLs back without echo.
        mgr.writeRemoteFiles([tmpDir.appendingPathComponent("sample-0.txt").path])
        #expect(mgr.pollLocalChange() == nil)
    }

    @Test("AppStore writes incoming clipboard events to pasteboard and ignores non-controllable sessions")
    func appStoreHandlesIncomingClipboardEvents() throws {
        let pb = makeIsolatedPasteboard(name: "incoming")
        let mgr = ClipboardSyncManager(pasteboard: pb)
        let store = AppStore(bridge: EngineBridge(), clipboardSync: mgr)
        FixtureFactory.apply(scene: "session", to: store)
        let sessionId = try #require(store.sessions.first?.id)

        let textJSON = "{\"kind\":\"text\",\"text\":\"copied-from-win11\"}"
        store.handleEngineEvent(
            EngineEventPacket(
                seq: 1,
                kind: UInt32(REMOTERS_EVENT_SESSION_CLIPBOARD_RECEIVED),
                sessionId: sessionId,
                payloadJSON: textJSON
            )
        )
        #expect(pb.string(forType: .string) == "copied-from-win11")

        let png = try makePngData()
        let imgJSON = "{\"kind\":\"image\",\"format\":0,\"byte_len\":\(png.count),\"data_b64\":\"\(png.base64EncodedString())\"}"
        store.handleEngineEvent(
            EngineEventPacket(
                seq: 2,
                kind: UInt32(REMOTERS_EVENT_SESSION_CLIPBOARD_RECEIVED),
                sessionId: sessionId,
                payloadJSON: imgJSON
            )
        )
        #expect(pb.data(forType: .png) == png)

        // View-only session must not overwrite local pasteboard.
        store.sessions[0].canControl = false
        store.handleEngineEvent(
            EngineEventPacket(
                seq: 3,
                kind: UInt32(REMOTERS_EVENT_SESSION_CLIPBOARD_RECEIVED),
                sessionId: sessionId,
                payloadJSON: "{\"kind\":\"text\",\"text\":\"blocked-view-only\"}"
            )
        )
        #expect(pb.string(forType: .string) != "blocked-view-only")
    }

    @Test("Register invite code clears on sign-in and renders localized labels")
    func registerInviteCodeLifecycleAndLocalization() {
        let store = AppStore(bridge: EngineBridge(), clipboardSync: ClipboardSyncManager(pasteboard: makeIsolatedPasteboard(name: "auth")))
        store.locale = .zhCN
        #expect(!store.strings.inviteCode.isEmpty)
        #expect(!store.strings.inviteCodePlaceholder.isEmpty)

        store.authRegisterMode = true
        store.authInviteCode = "INV-TEST-1234"
        store.handleEngineEvent(
            EngineEventPacket(
                seq: 4,
                kind: UInt32(REMOTERS_EVENT_ACCOUNT_SIGNED_IN),
                sessionId: 0,
                payloadJSON: "{\"server_url\":\"https://tower.example.invalid\",\"user\":{\"id\":\"u1\",\"username\":\"alex\",\"role\":\"member\",\"totp_enabled\":false}}"
            )
        )
        #expect(store.authInviteCode.isEmpty)
    }
}
