import AppKit
import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation

public enum PairingQrError: Error, LocalizedError, Equatable, Sendable {
    case invalidUri
    case invalidImage
    case noQrCodeFound

    public var errorDescription: String? {
        switch self {
        case .invalidUri:
            return "QR code does not contain a valid remoters:// pairing URI."
        case .invalidImage:
            return "Could not decode image data."
        case .noQrCodeFound:
            return "No QR code found in the image."
        }
    }
}

public enum PairingQrCodec {
    private static let ciContext = CIContext(options: nil)
    private static let quietZoneModules = 4

    /// Validates a non-empty `<host:port>` string (IPv4, hostname, or bracketed IPv6).
    public static func isValidHostPort(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              trimmed.rangeOfCharacter(from: .whitespacesAndNewlines) == nil else {
            return false
        }

        let host: String
        let portStr: String

        if trimmed.hasPrefix("[") {
            guard let closeBracket = trimmed.firstIndex(of: "]") else {
                return false
            }
            let afterBracket = trimmed.index(after: closeBracket)
            guard afterBracket < trimmed.endIndex, trimmed[afterBracket] == ":" else {
                return false
            }
            host = String(trimmed[trimmed.index(after: trimmed.startIndex)..<closeBracket])
            portStr = String(trimmed[trimmed.index(after: afterBracket)...])
            guard !host.isEmpty, !host.contains("[") else {
                return false
            }
        } else {
            guard let colon = trimmed.firstIndex(of: ":"),
                  colon == trimmed.lastIndex(of: ":") else {
                return false
            }
            host = String(trimmed[..<colon])
            portStr = String(trimmed[trimmed.index(after: colon)...])
            guard !host.isEmpty,
                  !host.contains("/"),
                  !host.contains("?"),
                  !host.contains("#"),
                  !host.contains("@") else {
                return false
            }
        }

        guard !portStr.isEmpty,
              portStr.allSatisfy({ $0.isASCII && $0.isNumber }),
              let port = UInt16(portStr),
              port > 0 else {
            return false
        }
        return true
    }

    /// Encodes a canonical `remoters://connect?address=<host:port>&code=<pairing_code>` URI.
    public static func encodeUri(address: String, code: String) -> String? {
        let trimmedAddr = address.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedCode = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard isValidHostPort(trimmedAddr), !trimmedCode.isEmpty else {
            return nil
        }

        var comps = URLComponents()
        comps.scheme = "remoters"
        comps.host = "connect"
        comps.queryItems = [
            URLQueryItem(name: "address", value: trimmedAddr),
            URLQueryItem(name: "code", value: trimmedCode),
        ]
        return comps.string
    }

    /// Parses `remoters://connect?...` or `remoters://pair?...` (with `address=` or `addr=`).
    public static func parseUri(_ raw: String) -> (address: String, code: String)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let comps = URLComponents(string: trimmed),
              comps.scheme?.lowercased() == "remoters" else {
            return nil
        }

        let hostAction = (comps.host ?? "").lowercased()
        let pathAction = comps.path.trimmingCharacters(in: CharacterSet(charactersIn: "/")).lowercased()
        let isValidAction = hostAction == "connect"
            || hostAction == "pair"
            || (hostAction.isEmpty && (pathAction == "connect" || pathAction == "pair"))
        guard isValidAction else {
            return nil
        }

        var primaryAddress: String?
        var aliasAddress: String?
        var pairingCode: String?

        for item in comps.queryItems ?? [] {
            let key = item.name.lowercased()
            let val = item.value?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            switch key {
            case "address":
                if primaryAddress == nil, !val.isEmpty {
                    primaryAddress = val
                }
            case "addr":
                if aliasAddress == nil, !val.isEmpty {
                    aliasAddress = val
                }
            case "code":
                if pairingCode == nil, !val.isEmpty {
                    pairingCode = val
                }
            default:
                break
            }
        }

        guard let resolvedAddress = primaryAddress ?? aliasAddress,
              isValidHostPort(resolvedAddress),
              let resolvedCode = pairingCode,
              !resolvedCode.isEmpty else {
            return nil
        }

        return (address: resolvedAddress, code: resolvedCode)
    }

    /// Generates a crisp nearest-neighbor QR `NSImage` with a white quiet zone.
    public static func generateQrImage(address: String, code: String, scale: CGFloat = 10) -> NSImage? {
        guard let cgImage = generateQrCgImage(address: address, code: code, scale: scale) else {
            return nil
        }
        return NSImage(
            cgImage: cgImage,
            size: NSSize(width: cgImage.width, height: cgImage.height)
        )
    }

    /// Generates crisp PNG bytes for the pairing QR code with a white quiet zone.
    public static func generateQrPngData(address: String, code: String, scale: CGFloat = 10) -> Data? {
        guard let cgImage = generateQrCgImage(address: address, code: code, scale: scale) else {
            return nil
        }
        let rep = NSBitmapImageRep(cgImage: cgImage)
        return rep.representation(using: .png, properties: [:])
    }

    /// Decodes a pairing QR code from an `NSImage`.
    public static func decodeQrImage(_ image: NSImage) -> Result<(address: String, code: String), PairingQrError> {
        if let cgImage = image.cgImage(forProposedRect: nil, context: nil, hints: nil) {
            return decodeQrCIImage(CIImage(cgImage: cgImage))
        }
        if let tiff = image.tiffRepresentation,
           let ciImage = CIImage(data: tiff, options: [.applyOrientationProperty: true]) {
            return decodeQrCIImage(ciImage)
        }
        return .failure(.invalidImage)
    }

    /// Decodes a pairing QR code from encoded image bytes (PNG, JPEG, WebP, BMP, TIFF, etc.).
    public static func decodeQrData(_ data: Data) -> Result<(address: String, code: String), PairingQrError> {
        guard !data.isEmpty else {
            return .failure(.invalidImage)
        }
        if let ciImage = CIImage(data: data, options: [.applyOrientationProperty: true]) {
            return decodeQrCIImage(ciImage)
        }
        if let nsImage = NSImage(data: data) {
            return decodeQrImage(nsImage)
        }
        return .failure(.invalidImage)
    }

    private static func generateQrCgImage(address: String, code: String, scale: CGFloat) -> CGImage? {
        guard let uri = encodeUri(address: address, code: code),
              let payload = uri.data(using: .utf8) else {
            return nil
        }

        let filter = CIFilter.qrCodeGenerator()
        filter.message = payload
        filter.correctionLevel = "M"

        guard let output = filter.outputImage else {
            return nil
        }

        let extent = output.extent.integral
        let moduleWidth = Int(extent.width)
        let moduleHeight = Int(extent.height)
        guard moduleWidth > 0, moduleHeight > 0,
              let rawQrCgImage = ciContext.createCGImage(output, from: extent) else {
            return nil
        }

        let scaleInt = max(1, Int(scale.rounded()))
        let quiet = quietZoneModules * scaleInt
        let totalWidth = moduleWidth * scaleInt + quiet * 2
        let totalHeight = moduleHeight * scaleInt + quiet * 2
        let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()

        guard let ctx = CGContext(
            data: nil,
            width: totalWidth,
            height: totalHeight,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            return nil
        }

        ctx.setFillColor(CGColor(red: 1, green: 1, blue: 1, alpha: 1))
        ctx.fill(CGRect(x: 0, y: 0, width: totalWidth, height: totalHeight))
        ctx.interpolationQuality = .none
        ctx.draw(
            rawQrCgImage,
            in: CGRect(
                x: quiet,
                y: quiet,
                width: moduleWidth * scaleInt,
                height: moduleHeight * scaleInt
            )
        )
        return ctx.makeImage()
    }

    private static func decodeQrCIImage(_ ciImage: CIImage) -> Result<(address: String, code: String), PairingQrError> {
        let extent = ciImage.extent
        guard extent.width > 0, extent.height > 0 else {
            return .failure(.invalidImage)
        }

        guard let detector = CIDetector(
            ofType: CIDetectorTypeQRCode,
            context: ciContext,
            options: [CIDetectorAccuracy: CIDetectorAccuracyHigh]
        ) else {
            return .failure(.noQrCodeFound)
        }

        var features = detector.features(in: ciImage)
        if features.isEmpty {
            // Retry with a synthetic white quiet zone in case the input image was tightly cropped.
            let margin: CGFloat = max(16, min(extent.width, extent.height) * 0.1)
            let paddedRect = extent.insetBy(dx: -margin, dy: -margin)
            let whiteBg = CIImage(color: .white).cropped(to: paddedRect)
            let padded = ciImage.composited(over: whiteBg)
            features = detector.features(in: padded)
        }

        var sawQrFeature = false
        for feature in features {
            guard let qrFeature = feature as? CIQRCodeFeature,
                  let msg = qrFeature.messageString else {
                continue
            }
            sawQrFeature = true
            if let parsed = parseUri(msg) {
                return .success(parsed)
            }
        }

        return sawQrFeature ? .failure(.invalidUri) : .failure(.noQrCodeFound)
    }
}
