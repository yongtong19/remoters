import AppKit
import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation
import Testing
@testable import RemotersApp

@Suite("Pairing QR Codec & Store Integration Tests")
struct PairingQrTests {
    @Test("Canonical URI encoding, trimming, and invalid input rejection")
    func encodeUriValidation() {
        let canonical = PairingQrCodec.encodeUri(address: " 198.51.100.14:47821 ", code: " FXTR-MASK-9410\n")
        #expect(canonical == "remoters://connect?address=198.51.100.14:47821&code=FXTR-MASK-9410")

        let ipv6 = PairingQrCodec.encodeUri(address: "[::1]:47821", code: "ABCD-1234")
        #expect(ipv6 != nil)
        if let ipv6 {
            let parsed = PairingQrCodec.parseUri(ipv6)
            #expect(parsed?.address == "[::1]:47821")
            #expect(parsed?.code == "ABCD-1234")
        }

        let hostname = PairingQrCodec.encodeUri(address: "studio-mac.local:47821", code: "CODE-99")
        #expect(hostname == "remoters://connect?address=studio-mac.local:47821&code=CODE-99")

        #expect(PairingQrCodec.encodeUri(address: "", code: "FXTR-MASK-9410") == nil)
        #expect(PairingQrCodec.encodeUri(address: "   ", code: "FXTR-MASK-9410") == nil)
        #expect(PairingQrCodec.encodeUri(address: "198.51.100.14", code: "FXTR-MASK-9410") == nil)
        #expect(PairingQrCodec.encodeUri(address: "198.51.100.14:0", code: "FXTR-MASK-9410") == nil)
        #expect(PairingQrCodec.encodeUri(address: "198.51.100.14:70000", code: "FXTR-MASK-9410") == nil)
        #expect(PairingQrCodec.encodeUri(address: "198.51.100.14:47821", code: "") == nil)
        #expect(PairingQrCodec.encodeUri(address: "198.51.100.14:47821", code: "   \t ") == nil)
    }

    @Test("URI parser accepts connect/pair, address/addr aliases, whitespace, and rejects invalid payloads")
    func parseUriVariantsAndInvalidPayloads() {
        let p1 = PairingQrCodec.parseUri("  remoters://connect?address=198.51.100.14:47821&code=FXTR-MASK-0001  \n")
        #expect(p1?.address == "198.51.100.14:47821")
        #expect(p1?.code == "FXTR-MASK-0001")

        let p2 = PairingQrCodec.parseUri("remoters://pair?addr=198.51.100.28:47821&code=PAIR-8899")
        #expect(p2?.address == "198.51.100.28:47821")
        #expect(p2?.code == "PAIR-8899")

        let p3 = PairingQrCodec.parseUri("REMOTERS://PAIR?ADDR=%20198.51.100.19%3A47821%20&CODE=KEY%2B1")
        #expect(p3?.address == "198.51.100.19:47821")
        #expect(p3?.code == "KEY+1")

        // Invalid schemes, actions, missing/malformed host:port or code
        #expect(PairingQrCodec.parseUri("") == nil)
        #expect(PairingQrCodec.parseUri("https://connect?address=198.51.100.14:47821&code=ABC") == nil)
        #expect(PairingQrCodec.parseUri("remoters://settings?address=198.51.100.14:47821&code=ABC") == nil)
        #expect(PairingQrCodec.parseUri("remoters://connect?address=198.51.100.14&code=ABC") == nil)
        #expect(PairingQrCodec.parseUri("remoters://connect?address=:47821&code=ABC") == nil)
        #expect(PairingQrCodec.parseUri("remoters://connect?address=198.51.100.14:abc&code=ABC") == nil)
        #expect(PairingQrCodec.parseUri("remoters://connect?address=198.51.100.14:47821&code=") == nil)
        #expect(PairingQrCodec.parseUri("remoters://connect?address=198.51.100.14:47821") == nil)
        #expect(PairingQrCodec.parseUri("remoters://connect?code=ABC") == nil)
    }

    @Test("CIQRCodeGenerator -> PNG / JPEG / BMP -> CIDetector round-trip and quiet zone verification")
    func qrCodeGenerationAndDecodeRoundTrip() throws {
        let addr = "198.51.100.14:47821"
        let code = "FXTR-MASK-9410"

        let pngData = try #require(PairingQrCodec.generateQrPngData(address: addr, code: code, scale: 10))
        // PNG signature check
        #expect(pngData.prefix(4) == Data([0x89, 0x50, 0x4E, 0x47]))

        // Verify white quiet zone at corner pixel (0, 0)
        let rep = try #require(NSBitmapImageRep(data: pngData))
        let corner = try #require(rep.colorAt(x: 0, y: 0))
        #expect(corner.redComponent > 0.99 && corner.greenComponent > 0.99 && corner.blueComponent > 0.99)

        // Round-trip from PNG Data
        let decodedFromPng = PairingQrCodec.decodeQrData(pngData)
        guard case .success(let pngResult) = decodedFromPng else {
            Issue.record("Expected PNG decode success, got \(decodedFromPng)")
            return
        }
        #expect(pngResult.address == addr)
        #expect(pngResult.code == code)

        // Round-trip from NSImage
        let nsImage = try #require(PairingQrCodec.generateQrImage(address: addr, code: code, scale: 8))
        let decodedFromImage = PairingQrCodec.decodeQrImage(nsImage)
        guard case .success(let imgResult) = decodedFromImage else {
            Issue.record("Expected NSImage decode success, got \(decodedFromImage)")
            return
        }
        #expect(imgResult.address == addr)
        #expect(imgResult.code == code)

        // Round-trip via JPEG & BMP bytes
        let jpegData = try #require(rep.representation(using: .jpeg, properties: [.compressionFactor: 0.95]))
        guard case .success(let jpegResult) = PairingQrCodec.decodeQrData(jpegData) else {
            Issue.record("Expected JPEG decode success")
            return
        }
        #expect(jpegResult.address == addr && jpegResult.code == code)

        let bmpData = try #require(rep.representation(using: .bmp, properties: [:]))
        guard case .success(let bmpResult) = PairingQrCodec.decodeQrData(bmpData) else {
            Issue.record("Expected BMP decode success")
            return
        }
        #expect(bmpResult.address == addr && bmpResult.code == code)
    }

    @Test("QR decoder reports structured errors for invalid images, missing QR, and non-remoters QR")
    func qrDecodeErrorCases() throws {
        func assertFailure(
            _ result: Result<(address: String, code: String), PairingQrError>,
            expected: PairingQrError
        ) {
            switch result {
            case .success(let val):
                Issue.record("Expected failure \(expected), got success \(val)")
            case .failure(let err):
                #expect(err == expected)
            }
        }

        assertFailure(PairingQrCodec.decodeQrData(Data()), expected: .invalidImage)
        assertFailure(PairingQrCodec.decodeQrData(Data("not-an-image".utf8)), expected: .invalidImage)

        // Blank white image -> noQrCodeFound
        let blankRep = try #require(NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: 120,
            pixelsHigh: 120,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .calibratedRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ))
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: blankRep)
        NSColor.white.setFill()
        NSRect(x: 0, y: 0, width: 120, height: 120).fill()
        NSGraphicsContext.restoreGraphicsState()
        let blankPng = try #require(blankRep.representation(using: .png, properties: [:]))
        assertFailure(PairingQrCodec.decodeQrData(blankPng), expected: .noQrCodeFound)

        // Valid QR containing non-remoters URL -> invalidUri
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data("https://example.invalid/not-remoters".utf8)
        let output = try #require(filter.outputImage)
        let scaled = output.transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        let padded = scaled.composited(over: CIImage(color: .white).cropped(to: scaled.extent.insetBy(dx: -32, dy: -32)))
        let ctx = CIContext()
        let cg = try #require(ctx.createCGImage(padded, from: padded.extent))
        let nonRemotersPng = try #require(NSBitmapImageRep(cgImage: cg).representation(using: .png, properties: [:]))
        assertFailure(PairingQrCodec.decodeQrData(nonRemotersPng), expected: .invalidUri)
    }

    @Test("AppStore copy/paste/file import only fills Connect fields and NEVER auto-connects")
    @MainActor
    func appStoreQrCopyPasteImportNeverAutoConnects() throws {
        let store = AppStore()
        store.share.isSharing = true
        store.share.invitationAddress = "198.51.100.14:47821"
        store.share.invitationCode = "FXTR-MASK-9410"

        let pb = NSPasteboard.withUniqueName()
        defer { pb.releaseGlobally() }

        // 1. Copy QR PNG to pasteboard & paste into Connect form
        store.copyPairingQrToClipboard(to: pb)
        #expect(store.statusBanner?.isError == false)
        #expect(store.statusBanner?.message == store.strings.qrCopied)
        #expect(pb.data(forType: .png) != nil)

        store.connectAddress = ""
        store.connectCode = ""
        store.pastePairingQrFromClipboard(from: pb)
        #expect(store.connectAddress == "198.51.100.14:47821")
        #expect(store.connectCode == "FXTR-MASK-9410")
        #expect(store.statusBanner?.isError == false)
        #expect(store.statusBanner?.message == store.strings.qrFilledFeedback)
        #expect(store.sessions.isEmpty)

        // 2. Paste remoters://pair?addr=... URI text from pasteboard
        store.connectAddress = ""
        store.connectCode = ""
        pb.clearContents()
        pb.setString("remoters://pair?addr=198.51.100.28:47821&code=FXTR-MASK-2222", forType: .string)
        store.pastePairingQrFromClipboard(from: pb)
        #expect(store.connectAddress == "198.51.100.28:47821")
        #expect(store.connectCode == "FXTR-MASK-2222")
        #expect(store.sessions.isEmpty)

        // 3. Paste image file URL from pasteboard & import directly from file URL
        let tmpFile = FileManager.default.temporaryDirectory
            .appendingPathComponent("remoters-qr-\(UUID().uuidString).png")
        let qrPng = try #require(PairingQrCodec.generateQrPngData(address: "198.51.100.42:47821", code: "FXTR-MASK-3333"))
        try qrPng.write(to: tmpFile)
        defer { try? FileManager.default.removeItem(at: tmpFile) }

        store.connectAddress = ""
        store.connectCode = ""
        pb.clearContents()
        pb.writeObjects([tmpFile as NSURL])
        store.pastePairingQrFromClipboard(from: pb)
        #expect(store.connectAddress == "198.51.100.42:47821")
        #expect(store.connectCode == "FXTR-MASK-3333")
        #expect(store.sessions.isEmpty)

        // 4. Direct file import (used by NSOpenPanel / .onDrop)
        store.connectAddress = ""
        store.connectCode = ""
        store.importPairingQr(from: tmpFile)
        #expect(store.connectAddress == "198.51.100.42:47821")
        #expect(store.connectCode == "FXTR-MASK-3333")
        #expect(store.sessions.isEmpty)

        // 5. Invalid clipboard text preserves existing fields and shows error banner
        pb.clearContents()
        pb.setString("not a qr uri", forType: .string)
        store.pastePairingQrFromClipboard(from: pb)
        #expect(store.connectAddress == "198.51.100.42:47821")
        #expect(store.connectCode == "FXTR-MASK-3333")
        #expect(store.statusBanner?.isError == true)
        #expect(store.statusBanner?.message == store.strings.qrPasteEmptyError)
        #expect(store.sessions.isEmpty)

        // 6. Rotating sharing code updates QR payload
        let beforeRotate = try #require(PairingQrCodec.generateQrPngData(
            address: store.share.invitationAddress,
            code: store.share.invitationCode
        ))
        store.rotateSharingPairingCode()
        let afterRotate = try #require(PairingQrCodec.generateQrPngData(
            address: store.share.invitationAddress,
            code: store.share.invitationCode
        ))
        #expect(beforeRotate != afterRotate)
    }

    @Test("QR localization strings exist and differ between en and zh-CN")
    func qrLocalizationParity() {
        let en = L10nStrings.forLocale(.en)
        let zh = L10nStrings.forLocale(.zhCN)

        #expect(!en.pairingQrTitle.isEmpty && en.pairingQrTitle != zh.pairingQrTitle)
        #expect(en.copyQr == "Copy QR")
        #expect(zh.copyQr == "复制二维码")
        #expect(en.pasteQr == "Paste QR")
        #expect(zh.pasteQr == "粘贴二维码")
        #expect(en.uploadQrImage == "Upload QR Image")
        #expect(zh.uploadQrImage == "上传二维码图片")
        #expect(!en.qrDropHint.isEmpty && en.qrDropHint != zh.qrDropHint)
        #expect(!en.qrFilledFeedback.isEmpty && en.qrFilledFeedback != zh.qrFilledFeedback)
        #expect(!en.qrPasteEmptyError.isEmpty && en.qrPasteEmptyError != zh.qrPasteEmptyError)
        #expect(!en.qrDecodeNotFoundError.isEmpty && en.qrDecodeNotFoundError != zh.qrDecodeNotFoundError)
        #expect(!en.qrDecodeInvalidUriError.isEmpty && en.qrDecodeInvalidUriError != zh.qrDecodeInvalidUriError)
        #expect(!en.qrDecodeInvalidImageError.isEmpty && en.qrDecodeInvalidImageError != zh.qrDecodeInvalidImageError)
    }
}
