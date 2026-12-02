import AppKit
import CRemotersDesktop
import Foundation

public enum ClipboardPayload: Equatable, Sendable {
    case text(String)
    case image(format: UInt8, data: Data)
    case files([String])
    case largeFiles(paths: [String], count: Int, totalBytes: UInt64)
}

@MainActor
public final class ClipboardSyncManager {
    public static let maxTextBytes = 256 * 1024
    public static let maxImageBytes = 8 * 1024 * 1024
    public static let maxFilesCount = 50
    public static let maxFilesTotalBytes: UInt64 = 50 * 1024 * 1024

    private let pasteboard: NSPasteboard
    private var lastSyncedChangeCount: Int

    public init(pasteboard: NSPasteboard = .general) {
        self.pasteboard = pasteboard
        self.lastSyncedChangeCount = pasteboard.changeCount
    }

    public func pollLocalChange() -> ClipboardPayload? {
        let current = pasteboard.changeCount
        guard current != lastSyncedChangeCount else { return nil }
        lastSyncedChangeCount = current

        let fileOptions: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        if let urls = pasteboard.readObjects(forClasses: [NSURL.self], options: fileOptions) as? [URL] {
            let paths = urls
                .filter(\.isFileURL)
                .map(\.path)
                .filter { FileManager.default.fileExists(atPath: $0) }
            if !paths.isEmpty {
                let totalBytes = Self.computeTotalFileBytes(paths)
                if paths.count > Self.maxFilesCount || totalBytes > Self.maxFilesTotalBytes {
                    return .largeFiles(paths: paths, count: paths.count, totalBytes: totalBytes)
                }
                return .files(paths)
            }
        }

        let supportedImageTypes: [(NSPasteboard.PasteboardType, UInt8)] = [
            (.png, UInt8(REMOTERS_CLIPBOARD_IMAGE_PNG)),
            (NSPasteboard.PasteboardType("public.jpeg"), UInt8(REMOTERS_CLIPBOARD_IMAGE_JPEG)),
            (NSPasteboard.PasteboardType("org.webmproject.webp"), UInt8(REMOTERS_CLIPBOARD_IMAGE_WEBP)),
            (NSPasteboard.PasteboardType("com.compuserve.gif"), UInt8(REMOTERS_CLIPBOARD_IMAGE_GIF)),
            (NSPasteboard.PasteboardType("com.microsoft.bmp"), UInt8(REMOTERS_CLIPBOARD_IMAGE_BMP)),
        ]
        for (pbType, format) in supportedImageTypes {
            if let data = pasteboard.data(forType: pbType),
               !data.isEmpty,
               data.count <= Self.maxImageBytes {
                return .image(format: format, data: data)
            }
        }

        if let tiff = pasteboard.data(forType: .tiff),
           let rep = NSBitmapImageRep(data: tiff),
           let pngData = rep.representation(using: .png, properties: [:]),
           !pngData.isEmpty,
           pngData.count <= Self.maxImageBytes {
            return .image(format: UInt8(REMOTERS_CLIPBOARD_IMAGE_PNG), data: pngData)
        }

        if pasteboard.types?.contains(where: { $0.rawValue.contains("image") || $0 == .tiff }) == true,
           let nsImage = NSImage(pasteboard: pasteboard),
           let tiff = nsImage.tiffRepresentation,
           let rep = NSBitmapImageRep(data: tiff),
           let pngData = rep.representation(using: .png, properties: [:]),
           !pngData.isEmpty,
           pngData.count <= Self.maxImageBytes {
            return .image(format: UInt8(REMOTERS_CLIPBOARD_IMAGE_PNG), data: pngData)
        }

        if let text = pasteboard.string(forType: .string),
           !text.isEmpty,
           text.utf8.count <= Self.maxTextBytes {
            return .text(text)
        }

        return nil
    }

    public func writeRemoteText(_ text: String) {
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
        lastSyncedChangeCount = pasteboard.changeCount
    }

    public func writeRemoteImage(format: UInt8, data: Data) {
        guard !data.isEmpty else { return }
        let primaryType = Self.pasteboardType(for: format)
        let item = NSPasteboardItem()
        item.setData(data, forType: primaryType)
        if primaryType != .tiff,
           let image = NSImage(data: data),
           let tiff = image.tiffRepresentation {
            item.setData(tiff, forType: .tiff)
        }
        pasteboard.clearContents()
        pasteboard.writeObjects([item])
        lastSyncedChangeCount = pasteboard.changeCount
    }

    public func writeRemoteFiles(_ paths: [String]) {
        let urls: [NSURL] = paths.compactMap { path in
            let url = URL(fileURLWithPath: path)
            return FileManager.default.fileExists(atPath: url.path) ? (url as NSURL) : nil
        }
        guard !urls.isEmpty else { return }
        pasteboard.clearContents()
        pasteboard.writeObjects(urls)
        lastSyncedChangeCount = pasteboard.changeCount
    }

    public static func pasteboardType(for format: UInt8) -> NSPasteboard.PasteboardType {
        switch Int(format) {
        case Int(REMOTERS_CLIPBOARD_IMAGE_PNG):
            return .png
        case Int(REMOTERS_CLIPBOARD_IMAGE_JPEG):
            return NSPasteboard.PasteboardType("public.jpeg")
        case Int(REMOTERS_CLIPBOARD_IMAGE_WEBP):
            return NSPasteboard.PasteboardType("org.webmproject.webp")
        case Int(REMOTERS_CLIPBOARD_IMAGE_GIF):
            return NSPasteboard.PasteboardType("com.compuserve.gif")
        case Int(REMOTERS_CLIPBOARD_IMAGE_BMP):
            return NSPasteboard.PasteboardType("com.microsoft.bmp")
        case Int(REMOTERS_CLIPBOARD_IMAGE_TIFF):
            return .tiff
        default:
            return .png
        }
    }

    public static func computeTotalFileBytes(_ paths: [String]) -> UInt64 {
        var total: UInt64 = 0
        let fm = FileManager.default
        for path in paths {
            var isDir: ObjCBool = false
            guard fm.fileExists(atPath: path, isDirectory: &isDir) else { continue }
            if !isDir.boolValue {
                if let attrs = try? fm.attributesOfItem(atPath: path),
                   let size = attrs[.size] as? NSNumber {
                    total = total.addingReportingOverflow(size.uint64Value).partialValue
                }
            } else if let enumerator = fm.enumerator(atPath: path) {
                for case let rel as String in enumerator {
                    let child = (path as NSString).appendingPathComponent(rel)
                    if let attrs = try? fm.attributesOfItem(atPath: child),
                       (attrs[.type] as? FileAttributeType) == .typeRegular,
                       let size = attrs[.size] as? NSNumber {
                        total = total.addingReportingOverflow(size.uint64Value).partialValue
                    }
                }
            }
        }
        return total
    }
}
