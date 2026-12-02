import AppKit
import CRemotersDesktop
import SwiftUI

public enum LocalSessionHotkey: Equatable, Sendable {
    case toggleControlRelease // Ctrl+Opt+Esc
    case toggleHideControlBar // Ctrl+Opt+H
    case toggleCoherence      // Cmd+Shift+C
    case toggleRewind         // Cmd+Shift+R
    case saveReplayClip       // Cmd+Shift+S
}

/// Pure keycode & modifier mapping helper with Windows/Linux `Cmd ↔ Ctrl` remapping.
public enum RemoteKeyMapper {
    public static let vkControl: UInt16 = 0x11
    public static let vkShift: UInt16 = 0x10
    public static let vkMenu: UInt16 = 0x12 // Alt / Option
    public static let vkLWin: UInt16 = 0x5B // Super / Command

    public static func detectLocalHotkey(
        keyCode: UInt16,
        modifiers: NSEvent.ModifierFlags
    ) -> LocalSessionHotkey? {
        let mods = modifiers.intersection([.command, .control, .option, .shift])
        if mods == [.control, .option] {
            if keyCode == 53 { return .toggleControlRelease } // Esc
            if keyCode == 4 { return .toggleHideControlBar }  // H
        }
        if mods == [.command, .shift] {
            if keyCode == 8 { return .toggleCoherence }       // C
            if keyCode == 15 { return .toggleRewind }         // R
            if keyCode == 1 { return .saveReplayClip }        // S
        }
        return nil
    }

    /// Maps macOS virtual keyCode (`NSEvent.keyCode`) to standard Windows/HID VK code,
    /// swapping Command ↔ Control when targeting Windows or Linux hosts if enabled.
    public static func mapMacKeyCodeToVK(
        _ keyCode: UInt16,
        hostOs: HostOS,
        swapCmdCtrl: Bool
    ) -> UInt16? {
        let shouldSwap = swapCmdCtrl && (hostOs == .windows || hostOs == .linux)
        switch keyCode {
        case 55, 54: // Left/Right Command
            return shouldSwap ? vkControl : vkLWin
        case 59, 62: // Left/Right Control
            return shouldSwap ? vkLWin : vkControl
        case 56, 60: return vkShift
        case 58, 61: return vkMenu
        case 36, 76: return 0x0D // Return
        case 48: return 0x09     // Tab
        case 49: return 0x20     // Space
        case 51: return 0x08     // Backspace
        case 117: return 0x2E    // Forward Delete
        case 53: return 0x1B     // Escape
        case 123: return 0x25    // Left
        case 124: return 0x27    // Right
        case 125: return 0x28    // Down
        case 126: return 0x26    // Up
        case 115: return 0x24    // Home
        case 119: return 0x23    // End
        case 116: return 0x21    // Page Up
        case 121: return 0x22    // Page Down
        // Letters A-Z (macOS ANSI virtual keycodes)
        case 0: return 0x41; case 11: return 0x42; case 8: return 0x43; case 2: return 0x44
        case 14: return 0x45; case 3: return 0x46; case 5: return 0x47; case 4: return 0x48
        case 34: return 0x49; case 38: return 0x4A; case 40: return 0x4B; case 37: return 0x4C
        case 46: return 0x4D; case 45: return 0x4E; case 31: return 0x4F; case 35: return 0x50
        case 12: return 0x51; case 15: return 0x52; case 1: return 0x53; case 17: return 0x54
        case 32: return 0x55; case 9: return 0x56; case 13: return 0x57; case 7: return 0x58
        case 16: return 0x59; case 6: return 0x5A
        // Digits 0-9
        case 29: return 0x30; case 18: return 0x31; case 19: return 0x32; case 20: return 0x33
        case 21: return 0x34; case 23: return 0x35; case 22: return 0x36; case 26: return 0x37
        case 28: return 0x38; case 25: return 0x39
        // Numpad 0-9 & operators
        case 82: return 0x60; case 83: return 0x61; case 84: return 0x62; case 85: return 0x63
        case 86: return 0x64; case 87: return 0x65; case 88: return 0x66; case 89: return 0x67
        case 91: return 0x68; case 92: return 0x69
        case 65: return 0x6E // Decimal
        case 67: return 0x6A // Multiply
        case 69: return 0x6B // Add
        case 75: return 0x6F // Divide
        case 78: return 0x6D // Subtract
        // Function keys F1-F12
        case 122: return 0x70; case 120: return 0x71; case 99: return 0x72; case 118: return 0x73
        case 96: return 0x74; case 97: return 0x75; case 98: return 0x76; case 100: return 0x77
        case 101: return 0x78; case 109: return 0x79; case 103: return 0x7A; case 111: return 0x7B
        // Punctuation / OEM keys
        case 27: return 0xBD  // - (VK_OEM_MINUS)
        case 24: return 0xBB  // = (VK_OEM_PLUS)
        case 33: return 0xDB  // [ (VK_OEM_4)
        case 30: return 0xDD  // ] (VK_OEM_6)
        case 42: return 0xDC  // \ (VK_OEM_5)
        case 41: return 0xBA  // ; (VK_OEM_1)
        case 39: return 0xDE  // ' (VK_OEM_7)
        case 43: return 0xBC  // , (VK_OEM_COMMA)
        case 47: return 0xBE  // . (VK_OEM_PERIOD)
        case 44: return 0xBF  // / (VK_OEM_2)
        case 50: return 0xC0  // ` (VK_OEM_3)
        default:
            return nil
        }
    }

    public static func normalizePoint(_ point: NSPoint, in rect: CGRect) -> (UInt16, UInt16)? {
        guard rect.width > 0, rect.height > 0 else { return nil }
        let nx = max(0.0, min(1.0, (point.x - rect.origin.x) / rect.width))
        // AppKit origin is bottom-left; remote protocol origin is top-left.
        let ny = max(0.0, min(1.0, 1.0 - (point.y - rect.origin.y) / rect.height))
        return (UInt16((nx * 65535.0).rounded()), UInt16((ny * 65535.0).rounded()))
    }
}

/// Shared keyboard, chord, modifier, and IME forwarding helper used by both full-desktop
/// `RemoteInputNSView` and per-window projected `CoherenceCropSurfaceView`.
@MainActor
public final class RemoteKeyboardForwarder {
    public var lastModifiers: NSEvent.ModifierFlags = []
    public var platformChordKeys: Set<UInt16> = []
    public var markedTextStorage = NSMutableAttributedString()
    private var imeConsumedKeyCodes: Set<UInt16> = []
    private var activeImeKeyEvent: NSEvent?
    private var activeImeHostOs: HostOS = .macos
    private var activeImeSwapCmdCtrl: Bool = true
    private var hadMarkedTextBeforeKeyDown: Bool = false
    private var imeForwardedDirectVK: Bool = false

    public init() {}

    public static func shouldRouteThroughInputContext(
        selectedInputSource: String?,
        hasMarkedText: Bool
    ) -> Bool {
        if hasMarkedText { return true }
        guard let source = selectedInputSource, !source.isEmpty else { return false }
        // Standard keyboard layouts (ABC, US, British, etc.) forward physical VKs directly
        // so letters, digits, hold-to-repeat, games, and remote host IMEs work natively.
        // Input methods (Pinyin, Japanese, Korean, Rime, Sogou, etc.) go through NSTextInputContext.
        return !source.hasPrefix("com.apple.keylayout.")
    }

    public func resetState(bridge: EngineBridge?, sessionId: UInt64) {
        if !platformChordKeys.isEmpty || !lastModifiers.isEmpty {
            for vk in platformChordKeys {
                bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: false)
            }
            bridge?.sendReleaseAll(sessionId: sessionId)
        }
        platformChordKeys.removeAll()
        imeConsumedKeyCodes.removeAll()
        lastModifiers = []
    }

    public func syncModifiers(
        _ current: NSEvent.ModifierFlags,
        bridge: EngineBridge?,
        sessionId: UInt64,
        hostOs: HostOS,
        swapCmdCtrl: Bool
    ) {
        let shouldSwap = swapCmdCtrl && (hostOs == .windows || hostOs == .linux)
        let wasCommand = lastModifiers.contains(.command)
        let isCommand = current.contains(.command)
        if wasCommand && !isCommand && !platformChordKeys.isEmpty {
            for vk in platformChordKeys {
                bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: false)
            }
            platformChordKeys.removeAll()
        }

        let mappings: [(NSEvent.ModifierFlags, UInt16)] = [
            (.command, shouldSwap ? RemoteKeyMapper.vkControl : RemoteKeyMapper.vkLWin),
            (.control, shouldSwap ? RemoteKeyMapper.vkLWin : RemoteKeyMapper.vkControl),
            (.shift, RemoteKeyMapper.vkShift),
            (.option, RemoteKeyMapper.vkMenu),
        ]
        for (flag, vk) in mappings {
            let wasDown = lastModifiers.contains(flag)
            let isDown = current.contains(flag)
            if wasDown != isDown {
                bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: isDown)
            }
        }
        lastModifiers = current
    }

    public func handlePerformKeyEquivalent(
        with event: NSEvent,
        bridge: EngineBridge?,
        sessionId: UInt64,
        hostOs: HostOS,
        swapCmdCtrl: Bool,
        canSend: Bool,
        onBeforePasteShortcut: (() -> Void)? = nil,
        onLocalHotkey: ((LocalSessionHotkey) -> Void)?
    ) -> Bool {
        if let hotkey = RemoteKeyMapper.detectLocalHotkey(keyCode: event.keyCode, modifiers: event.modifierFlags) {
            onLocalHotkey?(hotkey)
            return true
        }
        let mods = event.modifierFlags.intersection([.command, .control, .option, .shift])
        if mods == [.command] && event.keyCode == 12 {
            return false
        }
        guard canSend, !mods.intersection([.command, .control, .option]).isEmpty else {
            return false
        }
        if event.keyCode == 9 && (mods.contains(.command) || mods.contains(.control)) {
            onBeforePasteShortcut?()
        }
        syncModifiers(event.modifierFlags, bridge: bridge, sessionId: sessionId, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl)
        if let vk = RemoteKeyMapper.mapMacKeyCodeToVK(event.keyCode, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl) {
            if mods.contains(.command) {
                if platformChordKeys.contains(vk) {
                    bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: false)
                }
                platformChordKeys.insert(vk)
            }
            bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: true)
            return true
        }
        return false
    }

    public func handleKeyDown(
        with event: NSEvent,
        inputContext: NSTextInputContext?,
        bridge: EngineBridge?,
        sessionId: UInt64,
        hostOs: HostOS,
        swapCmdCtrl: Bool,
        canSend: Bool,
        onBeforePasteShortcut: (() -> Void)? = nil,
        onLocalHotkey: ((LocalSessionHotkey) -> Void)?
    ) {
        if let hotkey = RemoteKeyMapper.detectLocalHotkey(keyCode: event.keyCode, modifiers: event.modifierFlags) {
            onLocalHotkey?(hotkey)
            return
        }
        guard canSend else { return }
        syncModifiers(event.modifierFlags, bridge: bridge, sessionId: sessionId, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl)

        let shortcutMods = event.modifierFlags.intersection([.command, .control, .option])
        if shortcutMods.isEmpty,
           let ctx = inputContext,
           Self.shouldRouteThroughInputContext(
               selectedInputSource: ctx.selectedKeyboardInputSource,
               hasMarkedText: markedTextStorage.length > 0
           ) {
            activeImeKeyEvent = event
            activeImeHostOs = hostOs
            activeImeSwapCmdCtrl = swapCmdCtrl
            hadMarkedTextBeforeKeyDown = markedTextStorage.length > 0
            imeForwardedDirectVK = false
            defer {
                activeImeKeyEvent = nil
                hadMarkedTextBeforeKeyDown = false
                imeForwardedDirectVK = false
            }
            if ctx.handleEvent(event) {
                if !imeForwardedDirectVK {
                    imeConsumedKeyCodes.insert(event.keyCode)
                }
                return
            }
        }

        if let vk = RemoteKeyMapper.mapMacKeyCodeToVK(event.keyCode, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl) {
            if event.keyCode == 9 && (shortcutMods.contains(.command) || shortcutMods.contains(.control)) {
                onBeforePasteShortcut?()
            }
            if event.modifierFlags.contains(.command) {
                if platformChordKeys.contains(vk) {
                    bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: false)
                }
                platformChordKeys.insert(vk)
            }
            bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: true)
        }
    }

    public func handleKeyUp(
        with event: NSEvent,
        bridge: EngineBridge?,
        sessionId: UInt64,
        hostOs: HostOS,
        swapCmdCtrl: Bool,
        canSend: Bool
    ) {
        guard canSend else { return }
        syncModifiers(event.modifierFlags, bridge: bridge, sessionId: sessionId, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl)
        if imeConsumedKeyCodes.remove(event.keyCode) != nil {
            return
        }
        if let vk = RemoteKeyMapper.mapMacKeyCodeToVK(event.keyCode, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl) {
            platformChordKeys.remove(vk)
            bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: false)
        }
    }

    public func handleInsertText(_ string: Any, bridge: EngineBridge?, sessionId: UInt64, canSend: Bool) {
        markedTextStorage = NSMutableAttributedString()
        let text: String
        if let attr = string as? NSAttributedString {
            text = attr.string
        } else if let str = string as? String {
            text = str
        } else {
            return
        }
        guard !text.isEmpty, canSend else { return }
        if !hadMarkedTextBeforeKeyDown,
           let ev = activeImeKeyEvent,
           text.count == 1,
           text.unicodeScalars.first?.isASCII == true,
           let vk = RemoteKeyMapper.mapMacKeyCodeToVK(
               ev.keyCode,
               hostOs: activeImeHostOs,
               swapCmdCtrl: activeImeSwapCmdCtrl
           ) {
            bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: true)
            imeForwardedDirectVK = true
            return
        }
        bridge?.sendTextInput(sessionId: sessionId, text: text)
    }

    public func handleSetMarkedText(_ string: Any) {
        if let attr = string as? NSAttributedString {
            markedTextStorage = NSMutableAttributedString(attributedString: attr)
        } else if let str = string as? String {
            markedTextStorage = NSMutableAttributedString(string: str)
        }
    }

    public func handleDoCommand(bridge: EngineBridge?, sessionId: UInt64, hostOs: HostOS, swapCmdCtrl: Bool) {
        if let currentEvent = NSApp.currentEvent,
           let vk = RemoteKeyMapper.mapMacKeyCodeToVK(currentEvent.keyCode, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl) {
            bridge?.sendKey(sessionId: sessionId, vkCode: vk, down: true)
            imeForwardedDirectVK = true
        }
    }
}

/// Maps wire cursor shape identifiers from `remoters_desktop` (`SessionCursorUpdated`)
/// to native `NSCursor` instances, keeping diagonal and hidden cursors safe on macOS 14+.
@MainActor
public enum RemoteCursorMapper {
    public static let knownShapes: Set<String> = [
        "arrow", "ibeam", "ibeam_vertical", "pointing_hand", "crosshair",
        "open_hand", "closed_hand", "not_allowed", "drag_link", "drag_copy",
        "context_menu", "resize_w", "resize_e", "resize_ew", "resize_col",
        "resize_n", "resize_s", "resize_ns", "resize_row", "resize_nwse",
        "resize_nesw", "hidden",
    ]
    public static let diagonalNwseCursor = makeDiagonalResizeCursor(nwse: true)
    public static let diagonalNeswCursor = makeDiagonalResizeCursor(nwse: false)
    public static let hiddenCursor: NSCursor = {
        let img = NSImage(size: NSSize(width: 1, height: 1))
        return NSCursor(image: img, hotSpot: .zero)
    }()

    public static func isKnownShape(_ shape: String) -> Bool {
        knownShapes.contains(shape)
    }

    public static func diagonalResizeCursor(nwse: Bool) -> NSCursor {
        if #available(macOS 15.0, *) {
            return NSCursor.frameResize(
                position: nwse ? .topLeft : .topRight,
                directions: .all
            )
        }
        return nwse ? diagonalNwseCursor : diagonalNeswCursor
    }

    private struct CustomCursorCacheKey: Hashable {
        let base64: String
        let width: Int
        let height: Int
        let hotspotX: Int
        let hotspotY: Int
        let quantizedScalePct: Int
    }

    private static var customCursorCache: [CustomCursorCacheKey: NSCursor] = [:]
    private static var customCursorCacheOrder: [CustomCursorCacheKey] = []
    private static let maxCustomCursorCacheEntries = 32

    public static func computeCustomCursorDrawScale(
        viewportSize: CGSize,
        frameSize: CGSize,
        customWidth: Int,
        customHeight: Int
    ) -> CGFloat {
        if viewportSize.width > 0, viewportSize.height > 0,
           frameSize.width > 0, frameSize.height > 0 {
            let scale = min(viewportSize.width / frameSize.width, viewportSize.height / frameSize.height)
            if scale.isFinite && scale > 0 {
                return min(2.0, max(0.5, scale))
            }
        }
        return (customWidth > 48 || customHeight > 48) ? 0.5 : 1.0
    }

    public static func cursor(for payload: RemoteCursorPayload, drawScale: CGFloat? = nil) -> NSCursor {
        if let w = payload.customWidth,
           let h = payload.customHeight,
           (1...128).contains(w),
           (1...128).contains(h),
           let b64 = payload.customRgbaBase64,
           !b64.isEmpty {
            let hx = payload.hotspotX ?? 0
            let hy = payload.hotspotY ?? 0
            let resolvedScale = min(2.0, max(0.5, drawScale ?? ((w > 48 || h > 48) ? 0.5 : 1.0)))
            let key = CustomCursorCacheKey(
                base64: b64,
                width: w,
                height: h,
                hotspotX: hx,
                hotspotY: hy,
                quantizedScalePct: Int((resolvedScale * 100.0).rounded())
            )
            if let cached = customCursorCache[key] {
                return cached
            }
            if let custom = buildCustomCursor(
                width: w,
                height: h,
                hotspotX: hx,
                hotspotY: hy,
                base64: b64,
                drawScale: resolvedScale
            ) {
                cacheCustomCursor(custom, for: key)
                return custom
            }
        }
        return cursor(for: payload.shape)
    }

    private static func cacheCustomCursor(_ cursor: NSCursor, for key: CustomCursorCacheKey) {
        if customCursorCache.count >= maxCustomCursorCacheEntries,
           let oldest = customCursorCacheOrder.first {
            customCursorCacheOrder.removeFirst()
            customCursorCache.removeValue(forKey: oldest)
        }
        customCursorCache[key] = cursor
        customCursorCacheOrder.append(key)
    }

    private static func buildCustomCursor(
        width: Int,
        height: Int,
        hotspotX: Int,
        hotspotY: Int,
        base64: String,
        drawScale: CGFloat
    ) -> NSCursor? {
        guard let rgba = Data(base64Encoded: base64),
              rgba.count == width * height * 4,
              let rep = NSBitmapImageRep(
                  bitmapDataPlanes: nil,
                  pixelsWide: width,
                  pixelsHigh: height,
                  bitsPerSample: 8,
                  samplesPerPixel: 4,
                  hasAlpha: true,
                  isPlanar: false,
                  colorSpaceName: .deviceRGB,
                  bytesPerRow: width * 4,
                  bitsPerPixel: 32
              ),
              let dst = rep.bitmapData else {
            return nil
        }

        rgba.withUnsafeBytes { rawBuf in
            guard let src = rawBuf.bindMemory(to: UInt8.self).baseAddress else { return }
            let pixelCount = width * height
            for idx in 0..<pixelCount {
                let off = idx * 4
                let a = Int(src[off + 3])
                if a == 255 {
                    dst[off] = src[off]
                    dst[off + 1] = src[off + 1]
                    dst[off + 2] = src[off + 2]
                    dst[off + 3] = 255
                } else if a == 0 {
                    dst[off] = 0
                    dst[off + 1] = 0
                    dst[off + 2] = 0
                    dst[off + 3] = 0
                } else {
                    dst[off] = UInt8((Int(src[off]) * a + 127) / 255)
                    dst[off + 1] = UInt8((Int(src[off + 1]) * a + 127) / 255)
                    dst[off + 2] = UInt8((Int(src[off + 2]) * a + 127) / 255)
                    dst[off + 3] = UInt8(a)
                }
            }
        }

        let pointSize = NSSize(
            width: max(1, min(128, CGFloat(width) * drawScale)),
            height: max(1, min(128, CGFloat(height) * drawScale))
        )
        let image = NSImage(size: pointSize)
        image.addRepresentation(rep)

        let clampedHotspotX = max(0, min(pointSize.width - 1, CGFloat(hotspotX) * drawScale))
        let clampedHotspotY = max(0, min(pointSize.height - 1, CGFloat(hotspotY) * drawScale))
        return NSCursor(image: image, hotSpot: NSPoint(x: clampedHotspotX, y: clampedHotspotY))
    }

    public static func cursor(for shape: String) -> NSCursor {
        switch shape {
        case "ibeam": return .iBeam
        case "ibeam_vertical": return .iBeamCursorForVerticalLayout
        case "pointing_hand": return .pointingHand
        case "crosshair": return .crosshair
        case "open_hand": return .openHand
        case "closed_hand": return .closedHand
        case "not_allowed": return .operationNotAllowed
        case "drag_link": return .dragLink
        case "drag_copy": return .dragCopy
        case "context_menu": return .contextualMenu
        case "resize_w": return .resizeLeft
        case "resize_e": return .resizeRight
        case "resize_ew", "resize_col": return .resizeLeftRight
        case "resize_n": return .resizeUp
        case "resize_s": return .resizeDown
        case "resize_ns", "resize_row": return .resizeUpDown
        case "resize_nwse": return diagonalResizeCursor(nwse: true)
        case "resize_nesw": return diagonalResizeCursor(nwse: false)
        case "hidden": return hiddenCursor
        default: return .arrow
        }
    }

    private static func makeDiagonalResizeCursor(nwse: Bool) -> NSCursor {
        let size = NSSize(width: 18, height: 18)
        let image = NSImage(size: size, flipped: false) { _ in
            let ctx = NSGraphicsContext.current?.cgContext
            ctx?.saveGState()
            let (p1, p2) = nwse
                ? (CGPoint(x: 4.5, y: 13.5), CGPoint(x: 13.5, y: 4.5))
                : (CGPoint(x: 4.5, y: 4.5), CGPoint(x: 13.5, y: 13.5))
            let a: CGFloat = nwse ? (3 * CGFloat.pi / 4) : (-3 * CGFloat.pi / 4)
            let b: CGFloat = nwse ? (-CGFloat.pi / 4) : (CGFloat.pi / 4)

            func arrowPath() -> NSBezierPath {
                let path = NSBezierPath()
                path.move(to: p1)
                path.line(to: p2)
                let head: CGFloat = 4.6
                for (tip, ang) in [(p1, a), (p2, b)] {
                    path.move(to: CGPoint(x: tip.x - cos(ang - 0.55) * head, y: tip.y - sin(ang - 0.55) * head))
                    path.line(to: tip)
                    path.line(to: CGPoint(x: tip.x - cos(ang + 0.55) * head, y: tip.y - sin(ang + 0.55) * head))
                }
                path.lineCapStyle = .round
                path.lineJoinStyle = .round
                return path
            }

            let outline = arrowPath()
            outline.lineWidth = 3.2
            NSColor.white.withAlphaComponent(0.92).setStroke()
            outline.stroke()

            let inner = arrowPath()
            inner.lineWidth = 1.6
            NSColor.black.setStroke()
            inner.stroke()
            ctx?.restoreGState()
            return true
        }
        return NSCursor(image: image, hotSpot: NSPoint(x: 9, y: 9))
    }
}

/// Transparent AppKit input capture & IME (`NSTextInputClient`) overlay placed above
/// `VideoSurfaceNSView` to forward pointer, scroll, keyboard, IME text, and file drops directly
/// to `EngineBridge` without SwiftUI round-trips.
public final class RemoteInputNSView: NSView, @preconcurrency NSTextInputClient {
    public weak var bridge: EngineBridge?
    public var sessionId: UInt64 = 0
    public var hostOs: HostOS = .macos
    public var frameSize: CGSize = CGSize(width: 2560, height: 1440)
    public var canControl: Bool = true
    public var controlling: Bool = true
    public var swapCmdCtrl: Bool = true
    public var remoteCursor: RemoteCursorPayload = .arrow {
        didSet {
            guard oldValue != remoteCursor else { return }
            applyRemoteCursorIfActive()
        }
    }
    public var onLocalHotkey: ((LocalSessionHotkey) -> Void)?
    public var onBeforePasteShortcut: (() -> Void)?

    private let keyForwarder = RemoteKeyboardForwarder()
    private var trackingAreaRef: NSTrackingArea?
    private var pointerInside: Bool = false

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        registerForDraggedTypes([.fileURL])
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        registerForDraggedTypes([.fileURL])
    }

    public override var acceptsFirstResponder: Bool { true }

    public override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingAreaRef {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .mouseEnteredAndExited, .cursorUpdate, .activeInKeyWindow, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingAreaRef = area
    }

    private func currentRemoteCursor() -> NSCursor {
        let scale = RemoteCursorMapper.computeCustomCursorDrawScale(
            viewportSize: activeVideoRect().size,
            frameSize: frameSize,
            customWidth: remoteCursor.customWidth ?? 32,
            customHeight: remoteCursor.customHeight ?? 32
        )
        return RemoteCursorMapper.cursor(for: remoteCursor, drawScale: scale)
    }

    private func applyRemoteCursorIfActive() {
        guard pointerInside,
              canControl,
              controlling,
              window?.isKeyWindow == true,
              HoverCursorCoordinator.shared.activeHoverCount == 0 else {
            return
        }
        currentRemoteCursor().set()
    }

    public override func cursorUpdate(with event: NSEvent) {
        if pointerInside && canControl && controlling && HoverCursorCoordinator.shared.activeHoverCount == 0 {
            currentRemoteCursor().set()
        } else {
            super.cursorUpdate(with: event)
        }
    }

    public override func mouseEntered(with event: NSEvent) {
        super.mouseEntered(with: event)
        pointerInside = true
        applyRemoteCursorIfActive()
    }

    public override func mouseExited(with event: NSEvent) {
        super.mouseExited(with: event)
        pointerInside = false
        if HoverCursorCoordinator.shared.activeHoverCount == 0 {
            NSCursor.arrow.set()
        }
    }

    private func activeVideoRect() -> CGRect {
        VideoColorAndGeometry.aspectFitRect(
            in: bounds,
            frameWidth: Int(frameSize.width),
            frameHeight: Int(frameSize.height)
        )
    }

    private func normalizedPoint(for event: NSEvent) -> (UInt16, UInt16)? {
        let local = convert(event.locationInWindow, from: nil)
        return RemoteKeyMapper.normalizePoint(local, in: activeVideoRect())
    }

    public override func mouseMoved(with event: NSEvent) {
        pointerInside = true
        applyRemoteCursorIfActive()
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        bridge?.sendPointerMove(sessionId: sessionId, x: x, y: y)
    }

    public override func mouseDragged(with event: NSEvent) { mouseMoved(with: event) }
    public override func rightMouseDragged(with event: NSEvent) { mouseMoved(with: event) }
    public override func otherMouseDragged(with event: NSEvent) { mouseMoved(with: event) }

    public override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok && canControl && controlling {
            NSEvent.isMouseCoalescingEnabled = false
        }
        return ok
    }

    public override func resignFirstResponder() -> Bool {
        NSEvent.isMouseCoalescingEnabled = true
        return super.resignFirstResponder()
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window == nil {
            pointerInside = false
            resetModifierState()
            NSEvent.isMouseCoalescingEnabled = true
            if HoverCursorCoordinator.shared.activeHoverCount == 0 {
                NSCursor.arrow.set()
            }
        } else if canControl && controlling {
            DispatchQueue.main.async { [weak self] in
                guard let self, let win = self.window, self.canControl, self.controlling else { return }
                win.makeFirstResponder(self)
            }
        }
    }

    public func resetModifierState() {
        keyForwarder.resetState(bridge: bridge, sessionId: sessionId)
    }

    public override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        NSEvent.isMouseCoalescingEnabled = false
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_LEFT), down: true)
    }

    public override func mouseUp(with event: NSEvent) {
        if !(canControl && controlling) {
            NSEvent.isMouseCoalescingEnabled = true
        }
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_LEFT), down: false)
    }

    public override func rightMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_RIGHT), down: true)
    }

    public override func rightMouseUp(with event: NSEvent) {
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_RIGHT), down: false)
    }

    public override func otherMouseDown(with event: NSEvent) {
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_MIDDLE), down: true)
    }

    public override func otherMouseUp(with event: NSEvent) {
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_MIDDLE), down: false)
    }

    public override func scrollWheel(with event: NSEvent) {
        guard canControl, controlling, let (x, y) = normalizedPoint(for: event) else { return }
        let scale: CGFloat = event.hasPreciseScrollingDeltas ? 4.0 : 120.0
        let v = Int16(max(-32000, min(32000, Int((event.scrollingDeltaY * scale).rounded()))))
        let h = Int16(max(-32000, min(32000, Int((-event.scrollingDeltaX * scale).rounded()))))
        bridge?.sendScroll(sessionId: sessionId, x: x, y: y, vertical: v, horizontal: h)
    }

    public override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard window?.firstResponder === self else {
            return super.performKeyEquivalent(with: event)
        }
        return keyForwarder.handlePerformKeyEquivalent(
            with: event,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl,
            canSend: canControl && controlling,
            onBeforePasteShortcut: onBeforePasteShortcut,
            onLocalHotkey: onLocalHotkey
        )
    }

    public override func keyDown(with event: NSEvent) {
        keyForwarder.handleKeyDown(
            with: event,
            inputContext: inputContext,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl,
            canSend: canControl && controlling,
            onBeforePasteShortcut: onBeforePasteShortcut,
            onLocalHotkey: onLocalHotkey
        )
    }

    public override func keyUp(with event: NSEvent) {
        keyForwarder.handleKeyUp(
            with: event,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl,
            canSend: canControl && controlling
        )
    }

    public override func flagsChanged(with event: NSEvent) {
        guard canControl, controlling else { return }
        keyForwarder.syncModifiers(
            event.modifierFlags,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl
        )
    }

    // MARK: - NSTextInputClient (Native macOS IME Support)

    public func insertText(_ string: Any, replacementRange: NSRange) {
        keyForwarder.handleInsertText(string, bridge: bridge, sessionId: sessionId, canSend: canControl && controlling)
    }

    public func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        keyForwarder.handleSetMarkedText(string)
    }

    public func unmarkText() {
        keyForwarder.markedTextStorage = NSMutableAttributedString()
    }

    public func selectedRange() -> NSRange { NSRange(location: NSNotFound, length: 0) }
    public func markedRange() -> NSRange {
        keyForwarder.markedTextStorage.length > 0
            ? NSRange(location: 0, length: keyForwarder.markedTextStorage.length)
            : NSRange(location: NSNotFound, length: 0)
    }
    public func hasMarkedText() -> Bool { keyForwarder.markedTextStorage.length > 0 }
    public func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? { nil }
    public func validAttributesForMarkedText() -> [NSAttributedString.Key] { [] }
    public func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        window?.convertToScreen(convert(NSRect(x: bounds.midX, y: bounds.midY, width: 1, height: 18), to: nil)) ?? .zero
    }
    public func characterIndex(for point: NSPoint) -> Int { 0 }

    public override func doCommand(by selector: Selector) {
        keyForwarder.handleDoCommand(bridge: bridge, sessionId: sessionId, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl)
    }

    // MARK: - NSDraggingDestination (Drag-and-Drop File Transfer)

    public override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        canControl ? .copy : []
    }

    public override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard canControl else { return false }
        let urls = sender.draggingPasteboard.readObjects(forClasses: [NSURL.self]) as? [URL] ?? []
        let paths = urls.filter(\.isFileURL).map(\.path)
        guard !paths.isEmpty else { return false }
        let local = convert(sender.draggingLocation, from: nil)
        let videoRect = activeVideoRect()
        let dropPt: CGPoint?
        if videoRect.width > 0 && videoRect.height > 0 {
            let nx = max(0, min(1, (local.x - videoRect.origin.x) / videoRect.width))
            let ny = max(0, min(1, 1.0 - (local.y - videoRect.origin.y) / videoRect.height))
            dropPt = CGPoint(x: nx, y: ny)
        } else {
            dropPt = nil
        }
        bridge?.sendFiles(sessionId: sessionId, paths: paths, dropPoint: dropPt)
        return true
    }
}

public struct RemoteInputRepresentable: NSViewRepresentable {
    public let bridge: EngineBridge
    public let sessionId: UInt64
    public let hostOs: HostOS
    public let frameSize: CGSize
    public let canControl: Bool
    public let controlling: Bool
    public let swapCmdCtrl: Bool
    public var remoteCursor: RemoteCursorPayload = .arrow
    public var onBeforePasteShortcut: (() -> Void)? = nil
    public let onLocalHotkey: (LocalSessionHotkey) -> Void

    public func makeNSView(context: Context) -> RemoteInputNSView {
        let view = RemoteInputNSView(frame: .zero)
        updateNSView(view, context: context)
        return view
    }

    public func updateNSView(_ nsView: RemoteInputNSView, context: Context) {
        if nsView.sessionId != 0 && nsView.sessionId != sessionId {
            nsView.resetModifierState()
        }
        nsView.bridge = bridge
        nsView.sessionId = sessionId
        nsView.hostOs = hostOs
        nsView.frameSize = frameSize
        nsView.canControl = canControl
        nsView.controlling = controlling
        nsView.swapCmdCtrl = swapCmdCtrl
        nsView.remoteCursor = remoteCursor
        nsView.onBeforePasteShortcut = onBeforePasteShortcut
        nsView.onLocalHotkey = onLocalHotkey
    }
}
