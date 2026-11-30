import AppKit
import Foundation
import GhosttyVt

// MARK: - Terminal Color & Palette Types

public struct GhosttyRGB: Equatable, Hashable, Sendable {
    public let r: UInt8
    public let g: UInt8
    public let b: UInt8

    public init(r: UInt8, g: UInt8, b: UInt8) {
        self.r = r
        self.g = g
        self.b = b
    }

    public init(_ rgb: GhosttyColorRgb) {
        self.r = rgb.r
        self.g = rgb.g
        self.b = rgb.b
    }

    public var cValue: GhosttyColorRgb {
        GhosttyColorRgb(r: r, g: g, b: b)
    }

    public var nsColor: NSColor {
        NSColor(
            srgbRed: CGFloat(r) / 255.0,
            green: CGFloat(g) / 255.0,
            blue: CGFloat(b) / 255.0,
            alpha: 1.0
        )
    }

    public func cgColor(alpha: CGFloat = 1.0) -> CGColor {
        CGColor(
            srgbRed: CGFloat(r) / 255.0,
            green: CGFloat(g) / 255.0,
            blue: CGFloat(b) / 255.0,
            alpha: alpha
        )
    }
}

public struct GhosttyTerminalPalette: Equatable, Sendable {
    public let isDark: Bool
    public let foreground: GhosttyRGB
    public let background: GhosttyRGB
    public let cursor: GhosttyRGB
    public let selectionBackground: GhosttyRGB
    public let selectionAlpha: CGFloat
    public let ansi16: [GhosttyRGB]

    public init(
        isDark: Bool,
        foreground: GhosttyRGB,
        background: GhosttyRGB,
        cursor: GhosttyRGB,
        selectionBackground: GhosttyRGB,
        selectionAlpha: CGFloat = 0.34,
        ansi16: [GhosttyRGB]
    ) {
        self.isDark = isDark
        self.foreground = foreground
        self.background = background
        self.cursor = cursor
        self.selectionBackground = selectionBackground
        self.selectionAlpha = selectionAlpha
        self.ansi16 = ansi16
    }

    public static let dark = GhosttyTerminalPalette(
        isDark: true,
        foreground: GhosttyRGB(r: 0xE6, g: 0xED, b: 0xF3),
        background: GhosttyRGB(r: 0x0D, g: 0x11, b: 0x17),
        cursor: GhosttyRGB(r: 0x58, g: 0xA6, b: 0xFF),
        selectionBackground: GhosttyRGB(r: 0x38, g: 0x8B, b: 0xFD),
        selectionAlpha: 0.34,
        ansi16: [
            GhosttyRGB(r: 0x48, g: 0x4F, b: 0x58), // 0 black
            GhosttyRGB(r: 0xFF, g: 0x7B, b: 0x72), // 1 red
            GhosttyRGB(r: 0x3F, g: 0xB9, b: 0x50), // 2 green
            GhosttyRGB(r: 0xD2, g: 0x99, b: 0x22), // 3 yellow
            GhosttyRGB(r: 0x58, g: 0xA6, b: 0xFF), // 4 blue
            GhosttyRGB(r: 0xBC, g: 0x8C, b: 0xFF), // 5 magenta
            GhosttyRGB(r: 0x39, g: 0xC5, b: 0xCF), // 6 cyan
            GhosttyRGB(r: 0xB1, g: 0xBA, b: 0xC4), // 7 white
            GhosttyRGB(r: 0x6E, g: 0x76, b: 0x81), // 8 bright black
            GhosttyRGB(r: 0xFF, g: 0xA1, b: 0x98), // 9 bright red
            GhosttyRGB(r: 0x56, g: 0xD3, b: 0x64), // 10 bright green
            GhosttyRGB(r: 0xE3, g: 0xB3, b: 0x41), // 11 bright yellow
            GhosttyRGB(r: 0x79, g: 0xC0, b: 0xFF), // 12 bright blue
            GhosttyRGB(r: 0xD2, g: 0xA8, b: 0xFF), // 13 bright magenta
            GhosttyRGB(r: 0x56, g: 0xD4, b: 0xDD), // 14 bright cyan
            GhosttyRGB(r: 0xF0, g: 0xF6, b: 0xFC), // 15 bright white
        ]
    )

    public static let light = GhosttyTerminalPalette(
        isDark: false,
        foreground: GhosttyRGB(r: 0x1F, g: 0x23, b: 0x28),
        background: GhosttyRGB(r: 0xFA, g: 0xFB, b: 0xFC),
        cursor: GhosttyRGB(r: 0x1B, g: 0x4D, b: 0xFF),
        selectionBackground: GhosttyRGB(r: 0x1B, g: 0x4D, b: 0xFF),
        selectionAlpha: 0.22,
        ansi16: [
            GhosttyRGB(r: 0x24, g: 0x29, b: 0x2F), // 0 black
            GhosttyRGB(r: 0xCF, g: 0x22, b: 0x2E), // 1 red
            GhosttyRGB(r: 0x11, g: 0x63, b: 0x29), // 2 green
            GhosttyRGB(r: 0x9A, g: 0x67, b: 0x00), // 3 yellow
            GhosttyRGB(r: 0x09, g: 0x69, b: 0xDA), // 4 blue
            GhosttyRGB(r: 0x82, g: 0x50, b: 0xDF), // 5 magenta
            GhosttyRGB(r: 0x1B, g: 0x7C, b: 0x83), // 6 cyan
            GhosttyRGB(r: 0x6E, g: 0x77, b: 0x81), // 7 white
            GhosttyRGB(r: 0x57, g: 0x60, b: 0x6A), // 8 bright black
            GhosttyRGB(r: 0xA4, g: 0x0E, b: 0x26), // 9 bright red
            GhosttyRGB(r: 0x1A, g: 0x7F, b: 0x37), // 10 bright green
            GhosttyRGB(r: 0xBF, g: 0x87, b: 0x00), // 11 bright yellow
            GhosttyRGB(r: 0x21, g: 0x8B, b: 0xFF), // 12 bright blue
            GhosttyRGB(r: 0xA4, g: 0x75, b: 0xF9), // 13 bright magenta
            GhosttyRGB(r: 0x31, g: 0x92, b: 0xAA), // 14 bright cyan
            GhosttyRGB(r: 0x8C, g: 0x95, b: 0x9F), // 15 bright white
        ]
    )

    public func build256Palette() -> [GhosttyColorRgb] {
        var palette = [GhosttyColorRgb](repeating: GhosttyColorRgb(r: 0, g: 0, b: 0), count: 256)
        palette.withUnsafeMutableBufferPointer { buf in
            guard let base = buf.baseAddress else { return }
            ghostty_color_palette_default(base)
        }
        let overrideCount = min(ansi16.count, 16)
        for idx in 0..<overrideCount {
            palette[idx] = ansi16[idx].cValue
        }
        return palette
    }
}

// MARK: - Screen Snapshot Value Types

public enum GhosttyCursorShape: Equatable, Sendable {
    case bar
    case block
    case underline
    case blockHollow

    init(_ style: GhosttyCursorStyle) {
        switch style {
        case GHOSTTY_CURSOR_STYLE_BAR:
            self = .bar
        case GHOSTTY_CURSOR_STYLE_UNDERLINE:
            self = .underline
        case GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW:
            self = .blockHollow
        default:
            self = .block
        }
    }
}

public enum GhosttyUnderlineStyle: Equatable, Hashable, Sendable {
    case none
    case single
    case double
    case curly
    case dotted
    case dashed

    init(rawSgrUnderline: Int) {
        switch rawSgrUnderline {
        case Int(GHOSTTY_SGR_UNDERLINE_SINGLE.rawValue):
            self = .single
        case Int(GHOSTTY_SGR_UNDERLINE_DOUBLE.rawValue):
            self = .double
        case Int(GHOSTTY_SGR_UNDERLINE_CURLY.rawValue):
            self = .curly
        case Int(GHOSTTY_SGR_UNDERLINE_DOTTED.rawValue):
            self = .dotted
        case Int(GHOSTTY_SGR_UNDERLINE_DASHED.rawValue):
            self = .dashed
        default:
            self = .none
        }
    }
}

public enum GhosttyCellWidth: Equatable, Hashable, Sendable {
    case narrow
    case wide
    case spacerTail
    case spacerHead

    init(_ wide: GhosttyCellWide) {
        switch wide {
        case GHOSTTY_CELL_WIDE_WIDE:
            self = .wide
        case GHOSTTY_CELL_WIDE_SPACER_TAIL:
            self = .spacerTail
        case GHOSTTY_CELL_WIDE_SPACER_HEAD:
            self = .spacerHead
        default:
            self = .narrow
        }
    }
}

public struct GhosttyCellStyle: Equatable, Hashable, Sendable {
    public let isBold: Bool
    public let isItalic: Bool
    public let isFaint: Bool
    public let isBlink: Bool
    public let isInverse: Bool
    public let isInvisible: Bool
    public let isStrikethrough: Bool
    public let isOverline: Bool
    public let underline: GhosttyUnderlineStyle
    public let underlineColor: GhosttyRGB?

    public static let plain = GhosttyCellStyle(
        isBold: false,
        isItalic: false,
        isFaint: false,
        isBlink: false,
        isInverse: false,
        isInvisible: false,
        isStrikethrough: false,
        isOverline: false,
        underline: .none,
        underlineColor: nil
    )
}

public struct GhosttyTerminalCell: Equatable, Sendable {
    public let text: String
    public let width: GhosttyCellWidth
    /// Resolved cell foreground before inverse swap (defaults to terminal default foreground).
    public let foreground: GhosttyRGB
    /// Resolved cell background before inverse swap (defaults to terminal default background).
    public let background: GhosttyRGB
    /// Whether this cell has a non-default background color.
    public let hasExplicitBackground: Bool
    public let style: GhosttyCellStyle
    public let isSelected: Bool

    /// Effective foreground color after applying SGR inverse attribute.
    public var renderForeground: GhosttyRGB {
        style.isInverse ? background : foreground
    }

    /// Effective background color after applying SGR inverse attribute.
    public var renderBackground: GhosttyRGB {
        style.isInverse ? foreground : background
    }

    /// Whether a background rectangle must be painted for this cell.
    public var needsBackgroundFill: Bool {
        hasExplicitBackground || style.isInverse
    }
}

public struct GhosttyTerminalRow: Equatable, Sendable {
    public let y: Int
    public let isDirty: Bool
    public let cells: [GhosttyTerminalCell]
    public let selectionRange: ClosedRange<Int>?

    /// Convenience helper returning trimmed row text (skipping wide spacer tails).
    public var trimmedText: String {
        var out = ""
        out.reserveCapacity(cells.count)
        for cell in cells {
            if cell.width == .spacerTail || cell.width == .spacerHead {
                continue
            }
            if cell.text.isEmpty {
                out.append(" ")
            } else {
                out.append(cell.text)
            }
        }
        while out.last == " " {
            out.removeLast()
        }
        return out
    }
}

public struct GhosttyCursorSnapshot: Equatable, Sendable {
    public let col: Int
    public let row: Int
    public let isInViewport: Bool
    public let isVisible: Bool
    public let isBlinking: Bool
    public let isWideTail: Bool
    public let shape: GhosttyCursorShape
    public let color: GhosttyRGB?
}

public struct GhosttyScrollbarState: Equatable, Sendable {
    public let totalRows: Int
    public let viewportOffset: Int
    public let visibleRows: Int

    public var scrollbackRows: Int {
        max(0, totalRows - visibleRows)
    }

    public var isAtBottom: Bool {
        viewportOffset + visibleRows >= totalRows
    }

    public var linesAboveBottom: Int {
        max(0, (totalRows - visibleRows) - viewportOffset)
    }
}

public enum GhosttyDirtyLevel: Equatable, Sendable {
    case none
    case partial
    case full
}

public struct GhosttyScreenSnapshot: Equatable, Sendable {
    public let cols: Int
    public let rows: Int
    public let dirty: GhosttyDirtyLevel
    public let dirtyRowIndices: IndexSet
    public let lines: [GhosttyTerminalRow]
    public let cursor: GhosttyCursorSnapshot
    public let defaultForeground: GhosttyRGB
    public let defaultBackground: GhosttyRGB
    public let cursorColor: GhosttyRGB?
    public let scrollbar: GhosttyScrollbarState
    public let isAlternateScreen: Bool

    public func rowText(_ row: Int) -> String {
        guard row >= 0, row < lines.count else { return "" }
        return lines[row].trimmedText
    }
}

public enum GhosttySelectionCoordinateSpace: Sendable {
    case viewport
    case active
    case screen
    case history

    var cTag: GhosttyPointTag {
        switch self {
        case .viewport: return GHOSTTY_POINT_TAG_VIEWPORT
        case .active: return GHOSTTY_POINT_TAG_ACTIVE
        case .screen: return GHOSTTY_POINT_TAG_SCREEN
        case .history: return GHOSTTY_POINT_TAG_HISTORY
        }
    }
}

// MARK: - C Handle Ownership & Callback Bridge

/// Non-isolated box owning libghostty-vt C handles so Swift 6 `deinit` frees them safely.
private final class GhosttyCHandles: @unchecked Sendable {
    var terminal: GhosttyTerminal?
    var renderState: GhosttyRenderState?
    var rowIterator: GhosttyRenderStateRowIterator?
    var rowCells: GhosttyRenderStateRowCells?
    var keyEncoder: GhosttyKeyEncoder?
    var keyEvent: GhosttyKeyEvent?
    var formatter: GhosttyFormatter?

    deinit {
        if let terminal {
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_WRITE_PTY, nil)
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_BELL, nil)
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, nil)
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_PWD_CHANGED, nil)
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_USERDATA, nil)
        }
        // Formatter borrows `terminal`, so free it before freeing `terminal`.
        if let formatter { ghostty_formatter_free(formatter) }
        if let keyEvent { ghostty_key_event_free(keyEvent) }
        if let keyEncoder { ghostty_key_encoder_free(keyEncoder) }
        if let rowCells { ghostty_render_state_row_cells_free(rowCells) }
        if let rowIterator { ghostty_render_state_row_iterator_free(rowIterator) }
        if let renderState { ghostty_render_state_free(renderState) }
        if let terminal { ghostty_terminal_free(terminal) }
    }
}

private final class GhosttyCallbackRelay: @unchecked Sendable {
    weak var session: GhosttyTerminalSession?
}

private func ghosttyWritePtyCallback(
    _ terminal: GhosttyTerminal?,
    _ userdata: UnsafeMutableRawPointer?,
    _ data: UnsafePointer<UInt8>?,
    _ len: Int
) {
    guard let userdata, let data, len > 0 else { return }
    let relay = Unmanaged<GhosttyCallbackRelay>.fromOpaque(userdata).takeUnretainedValue()
    let payload = Data(bytes: data, count: len)
    MainActor.assumeIsolated {
        relay.session?.handlePtyReply(payload)
    }
}

private func ghosttyBellCallback(
    _ terminal: GhosttyTerminal?,
    _ userdata: UnsafeMutableRawPointer?
) {
    guard let userdata else { return }
    let relay = Unmanaged<GhosttyCallbackRelay>.fromOpaque(userdata).takeUnretainedValue()
    MainActor.assumeIsolated {
        relay.session?.handleBell()
    }
}

private func ghosttyTitleChangedCallback(
    _ terminal: GhosttyTerminal?,
    _ userdata: UnsafeMutableRawPointer?
) {
    guard let userdata else { return }
    let relay = Unmanaged<GhosttyCallbackRelay>.fromOpaque(userdata).takeUnretainedValue()
    MainActor.assumeIsolated {
        relay.session?.handleTitleChanged()
    }
}

private func ghosttyPwdChangedCallback(
    _ terminal: GhosttyTerminal?,
    _ userdata: UnsafeMutableRawPointer?
) {
    guard let userdata else { return }
    let relay = Unmanaged<GhosttyCallbackRelay>.fromOpaque(userdata).takeUnretainedValue()
    MainActor.assumeIsolated {
        relay.session?.handlePwdChanged()
    }
}

// MARK: - GhosttyTerminalSession

/// Main-actor-isolated Swift wrapper around the official `libghostty-vt` 1.0 C API.
@MainActor
public final class GhosttyTerminalSession {
    public static var libraryVersion: String {
        guard let ptr = ghostty_version() else { return "unknown" }
        return String(cString: ptr)
    }

    private let handles = GhosttyCHandles()
    private let callbackRelay = GhosttyCallbackRelay()

    public private(set) var cols: Int
    public private(set) var rows: Int
    public private(set) var palette: GhosttyTerminalPalette
    public private(set) var title: String = ""
    public private(set) var pwd: String = ""
    public private(set) var bellCount: Int = 0

    /// Called when the terminal emulator produces a VT query reply (e.g. DSR, DA1, OSC query).
    public var onPtyReply: ((Data) -> Void)?
    /// Called when the terminal receives BEL (0x07).
    public var onBell: (() -> Void)?
    /// Called when OSC 0 / OSC 2 updates the terminal title.
    public var onTitleChange: ((String) -> Void)?
    /// Called when OSC 7 updates the working directory.
    public var onPwdChange: ((String) -> Void)?
    /// Called whenever terminal state changes and a view should re-render.
    public var onDidUpdate: (() -> Void)?

    private var cachedRows: [GhosttyTerminalRow] = []
    private var cachedCols: Int = 0
    private var utf8Scratch = [UInt8](repeating: 0, count: 64)
    private var needsForceFullRender: Bool = true

    public init(
        cols: Int = 80,
        rows: Int = 24,
        palette: GhosttyTerminalPalette = .dark,
        scrollbackLines: Int = 10_000,
        scrollbackMaxBytes: Int = 10 * 1024 * 1024
    ) {
        let clampedCols = max(1, min(cols, Int(UInt16.max)))
        let clampedRows = max(1, min(rows, Int(UInt16.max)))
        self.cols = clampedCols
        self.rows = clampedRows
        self.palette = palette

        var term: GhosttyTerminal?
        let termResult = ghostty_terminal_new(nil, &term, UInt16(clampedCols), UInt16(clampedRows))
        precondition(termResult == GHOSTTY_SUCCESS && term != nil, "ghostty_terminal_new failed: \(termResult)")
        handles.terminal = term

        var rs: GhosttyRenderState?
        let rsResult = ghostty_render_state_new(nil, &rs)
        precondition(rsResult == GHOSTTY_SUCCESS && rs != nil, "ghostty_render_state_new failed: \(rsResult)")
        handles.renderState = rs

        var ri: GhosttyRenderStateRowIterator?
        let riResult = ghostty_render_state_row_iterator_new(nil, &ri)
        precondition(riResult == GHOSTTY_SUCCESS && ri != nil, "ghostty_render_state_row_iterator_new failed: \(riResult)")
        handles.rowIterator = ri

        var rc: GhosttyRenderStateRowCells?
        let rcResult = ghostty_render_state_row_cells_new(nil, &rc)
        precondition(rcResult == GHOSTTY_SUCCESS && rc != nil, "ghostty_render_state_row_cells_new failed: \(rcResult)")
        handles.rowCells = rc

        var ke: GhosttyKeyEncoder?
        let keResult = ghostty_key_encoder_new(nil, &ke)
        precondition(keResult == GHOSTTY_SUCCESS && ke != nil, "ghostty_key_encoder_new failed: \(keResult)")
        handles.keyEncoder = ke

        var ev: GhosttyKeyEvent?
        let evResult = ghostty_key_event_new(nil, &ev)
        precondition(evResult == GHOSTTY_SUCCESS && ev != nil, "ghostty_key_event_new failed: \(evResult)")
        handles.keyEvent = ev

        var fmt: GhosttyFormatter?
        let fmtResult = ghostty_formatter_terminal_new(nil, &fmt, term)
        precondition(fmtResult == GHOSTTY_SUCCESS && fmt != nil, "ghostty_formatter_terminal_new failed: \(fmtResult)")
        handles.formatter = fmt

        callbackRelay.session = self
        configureTerminalDefaults(
            scrollbackLines: scrollbackLines,
            scrollbackMaxBytes: scrollbackMaxBytes
        )
        applyPalette(palette)
    }

    private func configureTerminalDefaults(scrollbackLines: Int, scrollbackMaxBytes: Int) {
        guard let terminal = handles.terminal else { return }

        // Userdata & callbacks
        let userdata = Unmanaged.passUnretained(callbackRelay).toOpaque()
        ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_USERDATA, userdata)

        let writePtyFn: GhosttyTerminalWritePtyFn = ghosttyWritePtyCallback
        ghostty_terminal_set(
            terminal,
            GHOSTTY_TERMINAL_OPT_WRITE_PTY,
            unsafeBitCast(writePtyFn, to: UnsafeRawPointer.self)
        )

        let bellFn: GhosttyTerminalBellFn = ghosttyBellCallback
        ghostty_terminal_set(
            terminal,
            GHOSTTY_TERMINAL_OPT_BELL,
            unsafeBitCast(bellFn, to: UnsafeRawPointer.self)
        )

        let titleFn: GhosttyTerminalTitleChangedFn = ghosttyTitleChangedCallback
        ghostty_terminal_set(
            terminal,
            GHOSTTY_TERMINAL_OPT_TITLE_CHANGED,
            unsafeBitCast(titleFn, to: UnsafeRawPointer.self)
        )

        let pwdFn: GhosttyTerminalPwdChangedFn = ghosttyPwdChangedCallback
        ghostty_terminal_set(
            terminal,
            GHOSTTY_TERMINAL_OPT_PWD_CHANGED,
            unsafeBitCast(pwdFn, to: UnsafeRawPointer.self)
        )

        // Scrollback limits
        var maxBytes = max(0, scrollbackMaxBytes)
        ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &maxBytes)

        var maxLines = max(0, scrollbackLines)
        ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &maxLines)

        // Terminfo name
        let terminfo = "xterm-256color"
        terminfo.utf8CString.withUnsafeBufferPointer { buf in
            guard let base = buf.baseAddress else { return }
            let byteCount = max(0, buf.count - 1)
            base.withMemoryRebound(to: UInt8.self, capacity: byteCount) { ptr in
                var gs = GhosttyString(ptr: ptr, len: byteCount)
                ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_TERMINFO_NAME, &gs)
            }
        }
    }

    // MARK: - VT Output Ingestion & Lifecycle

    public func feedBytes(_ data: Data) {
        guard let terminal = handles.terminal, !data.isEmpty else { return }
        data.withUnsafeBytes { rawBuf in
            guard let base = rawBuf.bindMemory(to: UInt8.self).baseAddress else { return }
            ghostty_terminal_vt_write(terminal, base, rawBuf.count)
        }
        onDidUpdate?()
    }

    public func feedText(_ text: String) {
        guard !text.isEmpty else { return }
        feedBytes(Data(text.utf8))
    }

    public func reset() {
        guard let terminal = handles.terminal else { return }
        ghostty_terminal_reset(terminal)
        needsForceFullRender = true
        onDidUpdate?()
    }

    @discardableResult
    public func resize(
        cols: Int,
        rows: Int,
        cellWidthPx: Int = 8,
        cellHeightPx: Int = 16
    ) -> Bool {
        guard let terminal = handles.terminal else { return false }
        let clampedCols = max(1, min(cols, Int(UInt16.max)))
        let clampedRows = max(1, min(rows, Int(UInt16.max)))
        let cw = UInt32(max(1, cellWidthPx))
        let ch = UInt32(max(1, cellHeightPx))

        let result = ghostty_terminal_resize(
            terminal,
            UInt16(clampedCols),
            UInt16(clampedRows),
            cw,
            ch
        )
        guard result == GHOSTTY_SUCCESS else { return false }
        self.cols = clampedCols
        self.rows = clampedRows
        needsForceFullRender = true
        onDidUpdate?()
        return true
    }

    public func applyPalette(_ palette: GhosttyTerminalPalette) {
        guard let terminal = handles.terminal else { return }
        self.palette = palette

        var fg = palette.foreground.cValue
        ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &fg)

        var bg = palette.background.cValue
        ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &bg)

        var cursor = palette.cursor.cValue
        ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, &cursor)

        let palette256 = palette.build256Palette()
        palette256.withUnsafeBufferPointer { buf in
            guard let base = buf.baseAddress else { return }
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, base)
        }

        needsForceFullRender = true
        onDidUpdate?()
    }

    // MARK: - Terminal Queries & Scrollback

    public var activeCursorPosition: (col: Int, row: Int) {
        guard let terminal = handles.terminal else { return (0, 0) }
        var x: UInt16 = 0
        var y: UInt16 = 0
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_CURSOR_X, &x)
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_CURSOR_Y, &y)
        return (Int(x), Int(y))
    }

    public var isCursorVisible: Bool {
        guard let terminal = handles.terminal else { return true }
        var visible = true
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE, &visible)
        return visible
    }

    public var isAlternateScreen: Bool {
        guard let terminal = handles.terminal else { return false }
        var screen = GHOSTTY_TERMINAL_SCREEN_PRIMARY
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &screen)
        return screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    public var scrollbarState: GhosttyScrollbarState {
        guard let terminal = handles.terminal else {
            return GhosttyScrollbarState(totalRows: rows, viewportOffset: 0, visibleRows: rows)
        }
        var sb = GhosttyTerminalScrollbar(total: UInt64(rows), offset: 0, len: UInt64(rows))
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_SCROLLBAR, &sb)
        return GhosttyScrollbarState(
            totalRows: Int(sb.total),
            viewportOffset: Int(sb.offset),
            visibleRows: Int(sb.len)
        )
    }

    public var totalRowCount: Int {
        guard let terminal = handles.terminal else { return rows }
        var count: Int = 0
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_TOTAL_ROWS, &count)
        return count
    }

    public var scrollbackRowCount: Int {
        guard let terminal = handles.terminal else { return 0 }
        var count: Int = 0
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, &count)
        return count
    }

    public var isViewportAtBottom: Bool {
        guard let terminal = handles.terminal else { return true }
        var active = true
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE, &active)
        return active
    }

    public func scrollViewport(deltaRows: Int) {
        guard let terminal = handles.terminal, deltaRows != 0 else { return }
        var behavior = GhosttyTerminalScrollViewport()
        behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA
        behavior.value.delta = deltaRows
        if ghostty_terminal_scroll_viewport(terminal, behavior) == GHOSTTY_SUCCESS {
            onDidUpdate?()
        }
    }

    public func scrollViewportToTop() {
        guard let terminal = handles.terminal else { return }
        var behavior = GhosttyTerminalScrollViewport()
        behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_TOP
        if ghostty_terminal_scroll_viewport(terminal, behavior) == GHOSTTY_SUCCESS {
            onDidUpdate?()
        }
    }

    public func scrollViewportToBottom() {
        guard let terminal = handles.terminal else { return }
        var behavior = GhosttyTerminalScrollViewport()
        behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM
        if ghostty_terminal_scroll_viewport(terminal, behavior) == GHOSTTY_SUCCESS {
            onDidUpdate?()
        }
    }

    public func scrollViewport(toRow row: Int) {
        guard let terminal = handles.terminal else { return }
        var behavior = GhosttyTerminalScrollViewport()
        behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW
        behavior.value.row = max(0, row)
        if ghostty_terminal_scroll_viewport(terminal, behavior) == GHOSTTY_SUCCESS {
            onDidUpdate?()
        }
    }

    public func isModeEnabled(_ mode: GhosttyMode) -> Bool {
        guard let terminal = handles.terminal else { return false }
        var cfg = GhosttyTerminalModeConfig(mode: mode, value: false)
        guard ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_MODE, &cfg) == GHOSTTY_SUCCESS else {
            return false
        }
        return cfg.value
    }

    public var isBracketedPasteEnabled: Bool {
        isModeEnabled(ghostty_mode_new(2004, false))
    }

    public var isFocusReportingEnabled: Bool {
        isModeEnabled(ghostty_mode_new(1004, false))
    }

    public var isMouseTrackingEnabled: Bool {
        guard let terminal = handles.terminal else { return false }
        var tracking = false
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING, &tracking)
        return tracking
    }

    public var kittyKeyboardFlags: GhosttyKittyKeyFlags {
        guard let terminal = handles.terminal else { return 0 }
        var flags: GhosttyKittyKeyFlags = 0
        ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS, &flags)
        return flags
    }

    // MARK: - Selection & Text Extraction

    @discardableResult
    public func setSelection(
        startCol: Int,
        startRow: Int,
        endCol: Int,
        endRow: Int,
        coordinateSpace: GhosttySelectionCoordinateSpace = .viewport,
        rectangular: Bool = false
    ) -> Bool {
        guard let terminal = handles.terminal else { return false }

        var startPt = GhosttyPoint()
        startPt.tag = coordinateSpace.cTag
        startPt.value.coordinate = GhosttyPointCoordinate(
            x: UInt16(clamping: max(0, startCol)),
            y: UInt32(clamping: max(0, startRow))
        )

        var endPt = GhosttyPoint()
        endPt.tag = coordinateSpace.cTag
        endPt.value.coordinate = GhosttyPointCoordinate(
            x: UInt16(clamping: max(0, endCol)),
            y: UInt32(clamping: max(0, endRow))
        )

        var selection = GhosttySelection()
        selection.rectangle = rectangular
        guard ghostty_terminal_grid_ref(terminal, startPt, &selection.start) == GHOSTTY_SUCCESS,
              ghostty_terminal_grid_ref(terminal, endPt, &selection.end) == GHOSTTY_SUCCESS else {
            return false
        }

        let res = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &selection)
        if res == GHOSTTY_SUCCESS {
            onDidUpdate?()
            return true
        }
        return false
    }

    @discardableResult
    public func selectWord(atViewportCol col: Int, row: Int) -> Bool {
        guard let terminal = handles.terminal else { return false }
        var pt = GhosttyPoint()
        pt.tag = GHOSTTY_POINT_TAG_VIEWPORT
        pt.value.coordinate = GhosttyPointCoordinate(
            x: UInt16(clamping: max(0, col)),
            y: UInt32(clamping: max(0, row))
        )
        var ref = GhosttyGridRef()
        guard ghostty_terminal_grid_ref(terminal, pt, &ref) == GHOSTTY_SUCCESS else { return false }

        var opts = GhosttyTerminalSelectWordOptions()
        ghostty_sized_init(&opts, MemoryLayout<GhosttyTerminalSelectWordOptions>.size)
        opts.ref = ref

        var selection = GhosttySelection()
        guard ghostty_terminal_select_word(terminal, &opts, &selection) == GHOSTTY_SUCCESS else {
            return false
        }
        let res = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &selection)
        if res == GHOSTTY_SUCCESS {
            onDidUpdate?()
            return true
        }
        return false
    }

    @discardableResult
    public func selectLine(atViewportCol col: Int, row: Int) -> Bool {
        guard let terminal = handles.terminal else { return false }
        var pt = GhosttyPoint()
        pt.tag = GHOSTTY_POINT_TAG_VIEWPORT
        pt.value.coordinate = GhosttyPointCoordinate(
            x: UInt16(clamping: max(0, col)),
            y: UInt32(clamping: max(0, row))
        )
        var ref = GhosttyGridRef()
        guard ghostty_terminal_grid_ref(terminal, pt, &ref) == GHOSTTY_SUCCESS else { return false }

        var opts = GhosttyTerminalSelectLineOptions()
        ghostty_sized_init(&opts, MemoryLayout<GhosttyTerminalSelectLineOptions>.size)
        opts.ref = ref

        var selection = GhosttySelection()
        guard ghostty_terminal_select_line(terminal, &opts, &selection) == GHOSTTY_SUCCESS else {
            return false
        }
        let res = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &selection)
        if res == GHOSTTY_SUCCESS {
            onDidUpdate?()
            return true
        }
        return false
    }

    @discardableResult
    public func selectAll() -> Bool {
        guard let terminal = handles.terminal else { return false }
        var selection = GhosttySelection()
        guard ghostty_terminal_select_all(terminal, &selection) == GHOSTTY_SUCCESS else {
            return false
        }
        let res = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &selection)
        if res == GHOSTTY_SUCCESS {
            onDidUpdate?()
            return true
        }
        return false
    }

    public func clearSelection() {
        guard let terminal = handles.terminal else { return }
        ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SELECTION, nil)
        onDidUpdate?()
    }

    public var hasSelection: Bool {
        guard let terminal = handles.terminal else { return false }
        var selection = GhosttySelection()
        return ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_SELECTION, &selection) == GHOSTTY_SUCCESS
    }

    public func selectedText(unwrap: Bool = true, trim: Bool = true) -> String? {
        guard let terminal = handles.terminal, let formatter = handles.formatter else { return nil }
        var selection = GhosttySelection()
        guard ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_SELECTION, &selection) == GHOSTTY_SUCCESS else {
            return nil
        }

        var emit = GHOSTTY_FORMATTER_FORMAT_PLAIN
        var unwrapVal = unwrap
        var trimVal = trim
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_EMIT, &emit)
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrapVal)
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_TRIM, &trimVal)
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_SELECTION, &selection)
        defer {
            ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_SELECTION, nil)
        }

        var outPtr: UnsafeMutablePointer<UInt8>?
        var outLen: Int = 0
        guard ghostty_formatter_format_alloc(formatter, nil, &outPtr, &outLen) == GHOSTTY_SUCCESS else {
            return nil
        }
        defer {
            ghostty_free(nil, outPtr, outLen)
        }
        guard let outPtr, outLen > 0 else { return "" }
        let bytes = UnsafeBufferPointer(start: outPtr, count: outLen)
        return String(decoding: bytes, as: UTF8.self)
    }

    public func plainText(unwrap: Bool = false, trim: Bool = true) -> String {
        guard let formatter = handles.formatter else { return "" }
        var emit = GHOSTTY_FORMATTER_FORMAT_PLAIN
        var unwrapVal = unwrap
        var trimVal = trim
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_EMIT, &emit)
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrapVal)
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_TRIM, &trimVal)
        ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_SELECTION, nil)

        var outPtr: UnsafeMutablePointer<UInt8>?
        var outLen: Int = 0
        guard ghostty_formatter_format_alloc(formatter, nil, &outPtr, &outLen) == GHOSTTY_SUCCESS else {
            return ""
        }
        defer {
            ghostty_free(nil, outPtr, outLen)
        }
        guard let outPtr, outLen > 0 else { return "" }
        let bytes = UnsafeBufferPointer(start: outPtr, count: outLen)
        return String(decoding: bytes, as: UTF8.self)
    }

    // MARK: - Render State Snapshot & Dirty Tracking

    public func renderSnapshot(forceFull: Bool = false) -> GhosttyScreenSnapshot {
        guard let terminal = handles.terminal,
              let renderState = handles.renderState,
              var rowIterator = handles.rowIterator,
              var rowCells = handles.rowCells else {
            return GhosttyScreenSnapshot(
                cols: cols,
                rows: rows,
                dirty: .none,
                dirtyRowIndices: IndexSet(),
                lines: [],
                cursor: GhosttyCursorSnapshot(
                    col: 0,
                    row: 0,
                    isInViewport: false,
                    isVisible: false,
                    isBlinking: false,
                    isWideTail: false,
                    shape: .block,
                    color: nil
                ),
                defaultForeground: palette.foreground,
                defaultBackground: palette.background,
                cursorColor: palette.cursor,
                scrollbar: scrollbarState,
                isAlternateScreen: false
            )
        }

        _ = ghostty_render_state_update(renderState, terminal)

        var rsCols: UInt16 = 0
        var rsRows: UInt16 = 0
        var rsDirty = GHOSTTY_RENDER_STATE_DIRTY_FALSE
        ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_COLS, &rsCols)
        ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_ROWS, &rsRows)
        ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_DIRTY, &rsDirty)

        var rsColors = GhosttyRenderStateColors()
        ghostty_sized_init(&rsColors, MemoryLayout<GhosttyRenderStateColors>.size)
        ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_COLORS, &rsColors)

        var rsCursor = GhosttyRenderStateCursor()
        ghostty_sized_init(&rsCursor, MemoryLayout<GhosttyRenderStateCursor>.size)
        ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_CURSOR, &rsCursor)

        let intCols = Int(rsCols)
        let intRows = Int(rsRows)
        let defaultFg = GhosttyRGB(rsColors.foreground)
        let defaultBg = GhosttyRGB(rsColors.background)
        let cursorRgb: GhosttyRGB? = rsColors.cursor_has_value ? GhosttyRGB(rsColors.cursor) : nil

        let dimensionsChanged = (intCols != cachedCols) || (intRows != cachedRows.count)
        let effectiveForceFull = forceFull || needsForceFullRender || dimensionsChanged
        needsForceFullRender = false

        let dirtyLevel: GhosttyDirtyLevel
        if effectiveForceFull || rsDirty == GHOSTTY_RENDER_STATE_DIRTY_FULL {
            dirtyLevel = .full
        } else if rsDirty == GHOSTTY_RENDER_STATE_DIRTY_PARTIAL {
            dirtyLevel = .partial
        } else {
            dirtyLevel = .none
        }

        var dirtyRowIndices = IndexSet()

        if dirtyLevel != .none {
            if cachedRows.count != intRows || cachedCols != intCols {
                cachedRows = (0..<intRows).map { y in
                    GhosttyTerminalRow(y: y, isDirty: true, cells: [], selectionRange: nil)
                }
                cachedCols = intCols
            }

            if ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &rowIterator) == GHOSTTY_SUCCESS {
                var rowIndex = 0
                while ghostty_render_state_row_iterator_next(rowIterator) {
                    var rowDirty = false
                    ghostty_render_state_row_get(rowIterator, GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY, &rowDirty)

                    let shouldExtract = (dirtyLevel == .full) || rowDirty || cachedRows[rowIndex].cells.isEmpty
                    if shouldExtract {
                        dirtyRowIndices.insert(rowIndex)

                        var rowSel = GhosttyRenderStateRowSelection()
                        ghostty_sized_init(&rowSel, MemoryLayout<GhosttyRenderStateRowSelection>.size)
                        let hasRowSel = ghostty_render_state_row_get(
                            rowIterator,
                            GHOSTTY_RENDER_STATE_ROW_DATA_SELECTION,
                            &rowSel
                        ) == GHOSTTY_SUCCESS
                        let selRange: ClosedRange<Int>? = hasRowSel ? (Int(rowSel.start_x)...Int(rowSel.end_x)) : nil

                        var cells: [GhosttyTerminalCell] = []
                        cells.reserveCapacity(intCols)

                        if ghostty_render_state_row_get(rowIterator, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &rowCells) == GHOSTTY_SUCCESS {
                            var colIndex = 0
                            while ghostty_render_state_row_cells_next(rowCells) {
                                let cell = readCurrentCell(
                                    rowCells: rowCells,
                                    colIndex: colIndex,
                                    selectionRange: selRange,
                                    defaultFg: defaultFg,
                                    defaultBg: defaultBg,
                                    paletteColors: &rsColors
                                )
                                cells.append(cell)
                                colIndex += 1
                            }
                        }

                        cachedRows[rowIndex] = GhosttyTerminalRow(
                            y: rowIndex,
                            isDirty: true,
                            cells: cells,
                            selectionRange: selRange
                        )
                    } else if cachedRows[rowIndex].isDirty {
                        let prev = cachedRows[rowIndex]
                        cachedRows[rowIndex] = GhosttyTerminalRow(
                            y: prev.y,
                            isDirty: false,
                            cells: prev.cells,
                            selectionRange: prev.selectionRange
                        )
                    }
                    rowIndex += 1
                }
            }
        } else {
            for idx in cachedRows.indices where cachedRows[idx].isDirty {
                let prev = cachedRows[idx]
                cachedRows[idx] = GhosttyTerminalRow(
                    y: prev.y,
                    isDirty: false,
                    cells: prev.cells,
                    selectionRange: prev.selectionRange
                )
            }
        }

        _ = ghostty_render_state_clean(renderState)

        let cursorSnapshot = GhosttyCursorSnapshot(
            col: rsCursor.viewport_has_value ? Int(rsCursor.viewport_x) : 0,
            row: rsCursor.viewport_has_value ? Int(rsCursor.viewport_y) : 0,
            isInViewport: rsCursor.viewport_has_value,
            isVisible: rsCursor.visible,
            isBlinking: rsCursor.blinking,
            isWideTail: rsCursor.viewport_has_value ? rsCursor.wide_tail : false,
            shape: GhosttyCursorShape(rsCursor.visual_style),
            color: cursorRgb
        )

        return GhosttyScreenSnapshot(
            cols: intCols,
            rows: intRows,
            dirty: dirtyLevel,
            dirtyRowIndices: dirtyRowIndices,
            lines: cachedRows,
            cursor: cursorSnapshot,
            defaultForeground: defaultFg,
            defaultBackground: defaultBg,
            cursorColor: cursorRgb,
            scrollbar: scrollbarState,
            isAlternateScreen: isAlternateScreen
        )
    }

    private func readCurrentCell(
        rowCells: GhosttyRenderStateRowCells,
        colIndex: Int,
        selectionRange: ClosedRange<Int>?,
        defaultFg: GhosttyRGB,
        defaultBg: GhosttyRGB,
        paletteColors: inout GhosttyRenderStateColors
    ) -> GhosttyTerminalCell {
        var rawCell: GhosttyCell = 0
        ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, &rawCell)

        var wideRaw = GHOSTTY_CELL_WIDE_NARROW
        ghostty_cell_get(rawCell, GHOSTTY_CELL_DATA_WIDE, &wideRaw)
        let width = GhosttyCellWidth(wideRaw)

        var fgRaw = GhosttyColorRgb(r: 0, g: 0, b: 0)
        let hasFg = ghostty_render_state_row_cells_get(
            rowCells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
            &fgRaw
        ) == GHOSTTY_SUCCESS
        let fg = hasFg ? GhosttyRGB(fgRaw) : defaultFg

        var bgRaw = GhosttyColorRgb(r: 0, g: 0, b: 0)
        let hasBg = ghostty_render_state_row_cells_get(
            rowCells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
            &bgRaw
        ) == GHOSTTY_SUCCESS
        let bg = hasBg ? GhosttyRGB(bgRaw) : defaultBg

        var hasStyling = false
        ghostty_render_state_row_cells_get(
            rowCells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING,
            &hasStyling
        )

        let cellStyle: GhosttyCellStyle
        if hasStyling {
            var cStyle = GhosttyStyle()
            ghostty_style_default(&cStyle)
            ghostty_render_state_row_cells_get(
                rowCells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                &cStyle
            )
            let flags = cStyle.flags
            let underlineRaw = Int((flags & GhosttyStyleFlags(0x7 << 8)) >> 8)
            let underlineColor = resolveStyleColor(cStyle.underline_color, paletteColors: &paletteColors)
            cellStyle = GhosttyCellStyle(
                isBold: (flags & GhosttyStyleFlags(1 << 0)) != 0,
                isItalic: (flags & GhosttyStyleFlags(1 << 1)) != 0,
                isFaint: (flags & GhosttyStyleFlags(1 << 2)) != 0,
                isBlink: (flags & GhosttyStyleFlags(1 << 3)) != 0,
                isInverse: (flags & GhosttyStyleFlags(1 << 4)) != 0,
                isInvisible: (flags & GhosttyStyleFlags(1 << 5)) != 0,
                isStrikethrough: (flags & GhosttyStyleFlags(1 << 6)) != 0,
                isOverline: (flags & GhosttyStyleFlags(1 << 7)) != 0,
                underline: GhosttyUnderlineStyle(rawSgrUnderline: underlineRaw),
                underlineColor: underlineColor
            )
        } else {
            cellStyle = .plain
        }

        let text = readCellText(rowCells: rowCells)
        let isSelected = selectionRange?.contains(colIndex) ?? false

        return GhosttyTerminalCell(
            text: text,
            width: width,
            foreground: fg,
            background: bg,
            hasExplicitBackground: hasBg,
            style: cellStyle,
            isSelected: isSelected
        )
    }

    private func readCellText(rowCells: GhosttyRenderStateRowCells) -> String {
        let initialCap = utf8Scratch.count
        var result: GhosttyResult = GHOSTTY_SUCCESS
        var byteLen: Int = 0

        utf8Scratch.withUnsafeMutableBufferPointer { buf in
            var gbuf = GhosttyBuffer(ptr: buf.baseAddress, cap: initialCap, len: 0)
            result = ghostty_render_state_row_cells_get(
                rowCells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                &gbuf
            )
            byteLen = gbuf.len
        }

        if result == GHOSTTY_OUT_OF_SPACE, byteLen > 0 {
            utf8Scratch = [UInt8](repeating: 0, count: max(byteLen, utf8Scratch.count * 2))
            utf8Scratch.withUnsafeMutableBufferPointer { buf in
                var gbuf = GhosttyBuffer(ptr: buf.baseAddress, cap: buf.count, len: 0)
                result = ghostty_render_state_row_cells_get(
                    rowCells,
                    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                    &gbuf
                )
                byteLen = gbuf.len
            }
        }

        guard result == GHOSTTY_SUCCESS, byteLen > 0 else { return "" }
        return String(decoding: utf8Scratch.prefix(byteLen), as: UTF8.self)
    }

    private func resolveStyleColor(
        _ styleColor: GhosttyStyleColor,
        paletteColors: inout GhosttyRenderStateColors
    ) -> GhosttyRGB? {
        switch Int32(styleColor.tag) {
        case Int32(GHOSTTY_STYLE_COLOR_RGB.rawValue):
            return GhosttyRGB(styleColor.value.rgb)
        case Int32(GHOSTTY_STYLE_COLOR_PALETTE.rawValue):
            let index = Int(styleColor.value.palette)
            return withUnsafeBytes(of: &paletteColors.palette) { raw in
                let typed = raw.bindMemory(to: GhosttyColorRgb.self)
                guard index < typed.count else { return nil }
                return GhosttyRGB(typed[index])
            }
        default:
            return nil
        }
    }

    // MARK: - Key, Paste & Focus Encoding (libghostty-vt)

    public func encodeKey(
        key: GhosttyKey,
        modifiers: GhosttyMods = 0,
        consumedModifiers: GhosttyMods = 0,
        utf8Text: String? = nil,
        unshiftedCodepoint: UInt32 = 0,
        action: GhosttyKeyAction = GHOSTTY_KEY_ACTION_PRESS,
        composing: Bool = false,
        optionAsAlt: GhosttyOptionAsAlt = GHOSTTY_OPTION_AS_ALT_FALSE
    ) -> Data? {
        guard let terminal = handles.terminal,
              let encoder = handles.keyEncoder,
              let event = handles.keyEvent else {
            return nil
        }

        guard ghostty_key_encoder_set_from_terminal(encoder, terminal) == GHOSTTY_SUCCESS else {
            return nil
        }

        var optAlt = optionAsAlt
        ghostty_key_encoder_set(encoder, GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT, &optAlt)

        ghostty_key_event_set_action(event, action)
        ghostty_key_event_set_key(event, key)
        ghostty_key_event_set_mods(event, modifiers)
        ghostty_key_event_set_consumed_mods(event, consumedModifiers)
        ghostty_key_event_set_composing(event, composing)
        ghostty_key_event_set_unshifted_codepoint(event, unshiftedCodepoint)

        let sanitizedText = Self.sanitizeKeyUtf8(utf8Text)
        let utf8Bytes = Array(sanitizedText.utf8)

        return utf8Bytes.withUnsafeBufferPointer { textBuf -> Data? in
            let gStr = GhosttyString(ptr: textBuf.baseAddress, len: textBuf.count)
            ghostty_key_event_set_utf8(event, gStr)
            defer {
                ghostty_key_event_set_utf8(event, GhosttyString(ptr: nil, len: 0))
            }

            var outBuf = [UInt8](repeating: 0, count: 128)
            var written: Int = 0
            var res = outBuf.withUnsafeMutableBufferPointer { buf in
                ghostty_key_encoder_encode(encoder, event, buf.baseAddress, buf.count, &written)
            }

            if res == GHOSTTY_OUT_OF_SPACE, written > 0 {
                outBuf = [UInt8](repeating: 0, count: written)
                res = outBuf.withUnsafeMutableBufferPointer { buf in
                    ghostty_key_encoder_encode(encoder, event, buf.baseAddress, buf.count, &written)
                }
            }

            guard res == GHOSTTY_SUCCESS, written > 0 else { return nil }
            return Data(outBuf.prefix(written))
        }
    }

    public func encodeKeyEvent(
        _ event: NSEvent,
        optionAsAlt: GhosttyOptionAsAlt = GHOSTTY_OPTION_AS_ALT_LEFT
    ) -> Data? {
        let ghosttyKey = Self.mapMacKeyCode(event.keyCode)
        let mods = Self.mapModifiers(event.modifierFlags)
        let action: GhosttyKeyAction = {
            if event.type == .keyUp { return GHOSTTY_KEY_ACTION_RELEASE }
            return event.isARepeat ? GHOSTTY_KEY_ACTION_REPEAT : GHOSTTY_KEY_ACTION_PRESS
        }()

        let rawChars = event.characters ?? ""
        let unmodifiedChars = event.charactersIgnoringModifiers ?? ""
        let sanitized = Self.sanitizeKeyUtf8(rawChars)

        // Compute unshifted codepoint from charactersIgnoringModifiers (lowercased if Shift was held).
        var unshiftedScalar: UInt32 = 0
        if let first = unmodifiedChars.unicodeScalars.first, !Self.isFilteredKeyScalar(first) {
            if (mods & GhosttyMods(GHOSTTY_MODS_SHIFT)) != 0 {
                let lower = String(first).lowercased()
                unshiftedScalar = lower.unicodeScalars.first?.value ?? first.value
            } else {
                unshiftedScalar = first.value
            }
        }

        // Compute consumed modifiers (Shift/Option that contributed to printable text).
        var consumed: GhosttyMods = 0
        let hasCtrlOrSuper = (mods & GhosttyMods(GHOSTTY_MODS_CTRL | GHOSTTY_MODS_SUPER)) != 0
        if !sanitized.isEmpty && !hasCtrlOrSuper {
            if (mods & GhosttyMods(GHOSTTY_MODS_SHIFT)) != 0 {
                consumed |= GhosttyMods(GHOSTTY_MODS_SHIFT)
            }
            if (mods & GhosttyMods(GHOSTTY_MODS_ALT)) != 0 {
                let isRightAlt = (mods & GhosttyMods(GHOSTTY_MODS_ALT_SIDE)) != 0
                let altActsAsMeta: Bool
                switch optionAsAlt {
                case GHOSTTY_OPTION_AS_ALT_TRUE: altActsAsMeta = true
                case GHOSTTY_OPTION_AS_ALT_LEFT: altActsAsMeta = !isRightAlt
                case GHOSTTY_OPTION_AS_ALT_RIGHT: altActsAsMeta = isRightAlt
                default: altActsAsMeta = false
                }
                if !altActsAsMeta {
                    consumed |= GhosttyMods(GHOSTTY_MODS_ALT)
                }
            }
        }

        return encodeKey(
            key: ghosttyKey,
            modifiers: mods,
            consumedModifiers: consumed,
            utf8Text: sanitized,
            unshiftedCodepoint: unshiftedScalar,
            action: action,
            composing: false,
            optionAsAlt: optionAsAlt
        )
    }

    public func encodePaste(_ text: String, forceBracketed: Bool? = nil) -> Data {
        let bracketed = forceBracketed ?? isBracketedPasteEnabled
        var inputBytes = Array(text.utf8).map { CChar(bitPattern: $0) }
        var needed: Int = 0

        let firstResult = inputBytes.withUnsafeMutableBufferPointer { inBuf in
            ghostty_paste_encode(inBuf.baseAddress, inBuf.count, bracketed, nil, 0, &needed)
        }
        if firstResult == GHOSTTY_SUCCESS && needed == 0 {
            return Data()
        }
        guard (firstResult == GHOSTTY_OUT_OF_SPACE || firstResult == GHOSTTY_SUCCESS), needed > 0 else {
            return Data()
        }

        var outBuf = [UInt8](repeating: 0, count: needed)
        var written: Int = 0
        let secondResult = inputBytes.withUnsafeMutableBufferPointer { inBuf in
            outBuf.withUnsafeMutableBufferPointer { outPtr in
                ghostty_paste_encode(
                    inBuf.baseAddress,
                    inBuf.count,
                    bracketed,
                    outPtr.baseAddress,
                    outPtr.count,
                    &written
                )
            }
        }
        guard secondResult == GHOSTTY_SUCCESS, written > 0 else { return Data() }
        return Data(outBuf.prefix(written))
    }

    public static func isPasteSafe(_ text: String) -> Bool {
        let bytes = Array(text.utf8).map { CChar(bitPattern: $0) }
        return bytes.withUnsafeBufferPointer { buf in
            ghostty_paste_is_safe(buf.baseAddress, buf.count)
        }
    }

    public func encodeFocus(gained: Bool) -> Data? {
        guard isFocusReportingEnabled else { return nil }
        return Self.encodeFocusUnconditional(gained: gained)
    }

    public static func encodeFocusUnconditional(gained: Bool) -> Data? {
        var buf = [UInt8](repeating: 0, count: 16)
        var written: Int = 0
        let event = gained ? GHOSTTY_FOCUS_GAINED : GHOSTTY_FOCUS_LOST
        let res = buf.withUnsafeMutableBufferPointer { ptr in
            ghostty_focus_encode(event, ptr.baseAddress, ptr.count, &written)
        }
        guard res == GHOSTTY_SUCCESS, written > 0 else { return nil }
        return Data(buf.prefix(written))
    }

    // MARK: - macOS Key & Modifier Mapping Helpers

    private static func isFilteredKeyScalar(_ scalar: Unicode.Scalar) -> Bool {
        let v = scalar.value
        return v <= 0x1F || v == 0x7F || (v >= 0xF700 && v <= 0xF8FF)
    }

    private static func sanitizeKeyUtf8(_ text: String?) -> String {
        guard let text, !text.isEmpty else { return "" }
        if text.unicodeScalars.allSatisfy({ !isFilteredKeyScalar($0) }) {
            return text
        }
        var filtered = String.UnicodeScalarView()
        for scalar in text.unicodeScalars where !isFilteredKeyScalar(scalar) {
            filtered.append(scalar)
        }
        return String(filtered)
    }

    public static func mapModifiers(_ flags: NSEvent.ModifierFlags) -> GhosttyMods {
        var mods: GhosttyMods = 0
        if flags.contains(.shift) { mods |= GhosttyMods(GHOSTTY_MODS_SHIFT) }
        if flags.contains(.control) { mods |= GhosttyMods(GHOSTTY_MODS_CTRL) }
        if flags.contains(.option) { mods |= GhosttyMods(GHOSTTY_MODS_ALT) }
        if flags.contains(.command) { mods |= GhosttyMods(GHOSTTY_MODS_SUPER) }
        if flags.contains(.capsLock) { mods |= GhosttyMods(GHOSTTY_MODS_CAPS_LOCK) }

        // Preserve right-side modifier hints when present in macOS device-dependent flags.
        let raw = flags.rawValue
        let nxDeviceRShiftKeyMask: UInt = 0x00000004
        let nxDeviceRCmdKeyMask: UInt = 0x00000010
        let nxDeviceRAlternateKeyMask: UInt = 0x00000040
        let nxDeviceRCtlKeyMask: UInt = 0x00002000
        if (raw & nxDeviceRShiftKeyMask) != 0 { mods |= GhosttyMods(GHOSTTY_MODS_SHIFT_SIDE) }
        if (raw & nxDeviceRCtlKeyMask) != 0 { mods |= GhosttyMods(GHOSTTY_MODS_CTRL_SIDE) }
        if (raw & nxDeviceRAlternateKeyMask) != 0 { mods |= GhosttyMods(GHOSTTY_MODS_ALT_SIDE) }
        if (raw & nxDeviceRCmdKeyMask) != 0 { mods |= GhosttyMods(GHOSTTY_MODS_SUPER_SIDE) }

        return mods
    }

    /// Maps macOS ANSI virtual keyCode (`NSEvent.keyCode`) to `GhosttyKey` (W3C physical code).
    public static func mapMacKeyCode(_ keyCode: UInt16) -> GhosttyKey {
        switch keyCode {
        // Letters
        case 0: return GHOSTTY_KEY_A
        case 11: return GHOSTTY_KEY_B
        case 8: return GHOSTTY_KEY_C
        case 2: return GHOSTTY_KEY_D
        case 14: return GHOSTTY_KEY_E
        case 3: return GHOSTTY_KEY_F
        case 5: return GHOSTTY_KEY_G
        case 4: return GHOSTTY_KEY_H
        case 34: return GHOSTTY_KEY_I
        case 38: return GHOSTTY_KEY_J
        case 40: return GHOSTTY_KEY_K
        case 37: return GHOSTTY_KEY_L
        case 46: return GHOSTTY_KEY_M
        case 45: return GHOSTTY_KEY_N
        case 31: return GHOSTTY_KEY_O
        case 35: return GHOSTTY_KEY_P
        case 12: return GHOSTTY_KEY_Q
        case 15: return GHOSTTY_KEY_R
        case 1: return GHOSTTY_KEY_S
        case 17: return GHOSTTY_KEY_T
        case 32: return GHOSTTY_KEY_U
        case 9: return GHOSTTY_KEY_V
        case 13: return GHOSTTY_KEY_W
        case 7: return GHOSTTY_KEY_X
        case 16: return GHOSTTY_KEY_Y
        case 6: return GHOSTTY_KEY_Z

        // Digits
        case 29: return GHOSTTY_KEY_DIGIT_0
        case 18: return GHOSTTY_KEY_DIGIT_1
        case 19: return GHOSTTY_KEY_DIGIT_2
        case 20: return GHOSTTY_KEY_DIGIT_3
        case 21: return GHOSTTY_KEY_DIGIT_4
        case 23: return GHOSTTY_KEY_DIGIT_5
        case 22: return GHOSTTY_KEY_DIGIT_6
        case 26: return GHOSTTY_KEY_DIGIT_7
        case 28: return GHOSTTY_KEY_DIGIT_8
        case 25: return GHOSTTY_KEY_DIGIT_9

        // Punctuation
        case 50: return GHOSTTY_KEY_BACKQUOTE
        case 27: return GHOSTTY_KEY_MINUS
        case 24: return GHOSTTY_KEY_EQUAL
        case 33: return GHOSTTY_KEY_BRACKET_LEFT
        case 30: return GHOSTTY_KEY_BRACKET_RIGHT
        case 42: return GHOSTTY_KEY_BACKSLASH
        case 41: return GHOSTTY_KEY_SEMICOLON
        case 39: return GHOSTTY_KEY_QUOTE
        case 43: return GHOSTTY_KEY_COMMA
        case 47: return GHOSTTY_KEY_PERIOD
        case 44: return GHOSTTY_KEY_SLASH
        case 10: return GHOSTTY_KEY_INTL_BACKSLASH

        // Functional & Editing
        case 36: return GHOSTTY_KEY_ENTER
        case 48: return GHOSTTY_KEY_TAB
        case 49: return GHOSTTY_KEY_SPACE
        case 51: return GHOSTTY_KEY_BACKSPACE
        case 53: return GHOSTTY_KEY_ESCAPE
        case 117: return GHOSTTY_KEY_DELETE
        case 115: return GHOSTTY_KEY_HOME
        case 119: return GHOSTTY_KEY_END
        case 116: return GHOSTTY_KEY_PAGE_UP
        case 121: return GHOSTTY_KEY_PAGE_DOWN
        case 114: return GHOSTTY_KEY_INSERT

        // Arrows
        case 123: return GHOSTTY_KEY_ARROW_LEFT
        case 124: return GHOSTTY_KEY_ARROW_RIGHT
        case 125: return GHOSTTY_KEY_ARROW_DOWN
        case 126: return GHOSTTY_KEY_ARROW_UP

        // Function keys F1-F20
        case 122: return GHOSTTY_KEY_F1
        case 120: return GHOSTTY_KEY_F2
        case 99: return GHOSTTY_KEY_F3
        case 118: return GHOSTTY_KEY_F4
        case 96: return GHOSTTY_KEY_F5
        case 97: return GHOSTTY_KEY_F6
        case 98: return GHOSTTY_KEY_F7
        case 100: return GHOSTTY_KEY_F8
        case 101: return GHOSTTY_KEY_F9
        case 109: return GHOSTTY_KEY_F10
        case 103: return GHOSTTY_KEY_F11
        case 111: return GHOSTTY_KEY_F12
        case 105: return GHOSTTY_KEY_F13
        case 107: return GHOSTTY_KEY_F14
        case 113: return GHOSTTY_KEY_F15
        case 106: return GHOSTTY_KEY_F16
        case 64: return GHOSTTY_KEY_F17
        case 79: return GHOSTTY_KEY_F18
        case 80: return GHOSTTY_KEY_F19
        case 90: return GHOSTTY_KEY_F20

        // Numpad
        case 82: return GHOSTTY_KEY_NUMPAD_0
        case 83: return GHOSTTY_KEY_NUMPAD_1
        case 84: return GHOSTTY_KEY_NUMPAD_2
        case 85: return GHOSTTY_KEY_NUMPAD_3
        case 86: return GHOSTTY_KEY_NUMPAD_4
        case 87: return GHOSTTY_KEY_NUMPAD_5
        case 88: return GHOSTTY_KEY_NUMPAD_6
        case 89: return GHOSTTY_KEY_NUMPAD_7
        case 91: return GHOSTTY_KEY_NUMPAD_8
        case 92: return GHOSTTY_KEY_NUMPAD_9
        case 65: return GHOSTTY_KEY_NUMPAD_DECIMAL
        case 67: return GHOSTTY_KEY_NUMPAD_MULTIPLY
        case 69: return GHOSTTY_KEY_NUMPAD_ADD
        case 71: return GHOSTTY_KEY_NUMPAD_CLEAR
        case 75: return GHOSTTY_KEY_NUMPAD_DIVIDE
        case 76: return GHOSTTY_KEY_NUMPAD_ENTER
        case 78: return GHOSTTY_KEY_NUMPAD_SUBTRACT
        case 81: return GHOSTTY_KEY_NUMPAD_EQUAL

        // Modifiers
        case 56: return GHOSTTY_KEY_SHIFT_LEFT
        case 60: return GHOSTTY_KEY_SHIFT_RIGHT
        case 59: return GHOSTTY_KEY_CONTROL_LEFT
        case 62: return GHOSTTY_KEY_CONTROL_RIGHT
        case 58: return GHOSTTY_KEY_ALT_LEFT
        case 61: return GHOSTTY_KEY_ALT_RIGHT
        case 55: return GHOSTTY_KEY_META_LEFT
        case 54: return GHOSTTY_KEY_META_RIGHT
        case 57: return GHOSTTY_KEY_CAPS_LOCK
        case 63: return GHOSTTY_KEY_FN

        default:
            return GHOSTTY_KEY_UNIDENTIFIED
        }
    }

    // MARK: - Internal Effect Handlers

    fileprivate func handlePtyReply(_ data: Data) {
        onPtyReply?(data)
    }

    fileprivate func handleBell() {
        bellCount += 1
        onBell?()
    }

    fileprivate func handleTitleChanged() {
        guard let terminal = handles.terminal else { return }
        var gs = GhosttyString(ptr: nil, len: 0)
        if ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_TITLE, &gs) == GHOSTTY_SUCCESS {
            if let ptr = gs.ptr, gs.len > 0 {
                title = String(decoding: UnsafeBufferPointer(start: ptr, count: gs.len), as: UTF8.self)
            } else {
                title = ""
            }
            onTitleChange?(title)
        }
    }

    fileprivate func handlePwdChanged() {
        guard let terminal = handles.terminal else { return }
        var gs = GhosttyString(ptr: nil, len: 0)
        if ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_PWD, &gs) == GHOSTTY_SUCCESS {
            if let ptr = gs.ptr, gs.len > 0 {
                pwd = String(decoding: UnsafeBufferPointer(start: ptr, count: gs.len), as: UTF8.self)
            } else {
                pwd = ""
            }
            onPwdChange?(pwd)
        }
    }
}
