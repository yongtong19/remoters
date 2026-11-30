import AppKit
import Foundation
import GhosttyVt
import Testing
@testable import RemotersApp

@Suite("Ghostty VT 1.0 Native Terminal Tests")
@MainActor
struct GhosttyTerminalTests {
    @Test("libghostty-vt 1.0.x version and session lifecycle")
    func libraryVersionAndLifecycle() {
        let version = GhosttyTerminalSession.libraryVersion
        #expect(version.hasPrefix("1.0."))

        let session = GhosttyTerminalSession(cols: 80, rows: 24)
        #expect(session.cols == 80)
        #expect(session.rows == 24)

        let snap = session.renderSnapshot()
        #expect(snap.cols == 80)
        #expect(snap.rows == 24)
        #expect(snap.lines.count == 24)
        #expect(snap.cursor.col == 0)
        #expect(snap.cursor.row == 0)
    }

    @Test("ANSI 16-color, 256-color, TrueColor RGB, SGR styles, and dark/light palettes")
    func ansiColorsStylesAndPalettes() {
        let session = GhosttyTerminalSession(cols: 80, rows: 10, palette: .dark)
        // Row 0: bold red fg (SGR 1;31), italic green (3;32), underline blue (4;34),
        // dim/faint (2), inverse (7), strikethrough (9), curly underline (4:3),
        // 24-bit TrueColor fg (38;2;12;34;56) & bg (48;2;200;150;100)
        let seq =
            "\u{1B}[1;31mR\u{1B}[0m" +
            "\u{1B}[3;32mI\u{1B}[0m" +
            "\u{1B}[4;34mU\u{1B}[0m" +
            "\u{1B}[2mD\u{1B}[0m" +
            "\u{1B}[7mV\u{1B}[0m" +
            "\u{1B}[9mS\u{1B}[0m" +
            "\u{1B}[4:3mC\u{1B}[0m" +
            "\u{1B}[38;2;12;34;56;48;2;200;150;100mT\u{1B}[0m" +
            "\u{1B}[38;5;196mP\u{1B}[0m"
        session.feedText(seq)

        let snap = session.renderSnapshot()
        let cells = snap.lines[0].cells

        // 'R': bold + palette red (index 1)
        #expect(cells[0].text == "R")
        #expect(cells[0].style.isBold)
        #expect(cells[0].foreground == GhosttyTerminalPalette.dark.ansi16[1])

        // 'I': italic + palette green (index 2)
        #expect(cells[1].text == "I")
        #expect(cells[1].style.isItalic)
        #expect(cells[1].foreground == GhosttyTerminalPalette.dark.ansi16[2])

        // 'U': single underline + palette blue (index 4)
        #expect(cells[2].text == "U")
        #expect(cells[2].style.underline == .single)
        #expect(cells[2].foreground == GhosttyTerminalPalette.dark.ansi16[4])

        // 'D': faint/dim
        #expect(cells[3].text == "D")
        #expect(cells[3].style.isFaint)

        // 'V': inverse swaps renderForeground and renderBackground
        #expect(cells[4].text == "V")
        #expect(cells[4].style.isInverse)
        #expect(cells[4].renderForeground == snap.defaultBackground)
        #expect(cells[4].renderBackground == snap.defaultForeground)
        #expect(cells[4].needsBackgroundFill)

        // 'S': strikethrough
        #expect(cells[5].text == "S")
        #expect(cells[5].style.isStrikethrough)

        // 'C': curly underline
        #expect(cells[6].text == "C")
        #expect(cells[6].style.underline == .curly)

        // 'T': 24-bit TrueColor RGB fg & bg
        #expect(cells[7].text == "T")
        #expect(cells[7].foreground == GhosttyRGB(r: 12, g: 34, b: 56))
        #expect(cells[7].background == GhosttyRGB(r: 200, g: 150, b: 100))
        #expect(cells[7].hasExplicitBackground)

        // 'P': 256-color index 196 (xterm bright red: 255, 0, 0)
        #expect(cells[8].text == "P")
        #expect(cells[8].foreground == GhosttyRGB(r: 255, g: 0, b: 0))

        // Switching to light palette updates default foreground/background & ANSI palette
        session.applyPalette(.light)
        let lightSnap = session.renderSnapshot()
        #expect(lightSnap.defaultBackground == GhosttyTerminalPalette.light.background)
        #expect(lightSnap.defaultForeground == GhosttyTerminalPalette.light.foreground)
        #expect(lightSnap.lines[0].cells[0].foreground == GhosttyTerminalPalette.light.ansi16[1])
    }

    @Test("Cursor movement, visibility, shapes, and incremental dirty tracking")
    func cursorMovementVisibilityShapesAndDirtyTracking() {
        let session = GhosttyTerminalSession(cols: 40, rows: 10)
        _ = session.renderSnapshot() // clear initial dirty state

        let cleanSnap = session.renderSnapshot()
        #expect(cleanSnap.dirty == .none)
        #expect(cleanSnap.dirtyRowIndices.isEmpty)

        // Move cursor to row 4, col 6 (1-indexed CSI 4;6H -> 0-indexed row 3, col 5) and write "hi"
        session.feedText("\u{1B}[4;6Hhi")
        let movedSnap = session.renderSnapshot()
        #expect(movedSnap.dirty == .partial || movedSnap.dirty == .full)
        #expect(movedSnap.dirtyRowIndices.contains(3))
        #expect(movedSnap.cursor.row == 3)
        #expect(movedSnap.cursor.col == 7)
        #expect(movedSnap.cursor.isVisible)
        #expect(movedSnap.cursor.isInViewport)
        #expect(movedSnap.lines[3].cells[5].text == "h")
        #expect(movedSnap.lines[3].cells[6].text == "i")

        // Relative movement: up 2, left 3 -> row 1, col 4
        session.feedText("\u{1B}[2A\u{1B}[3D")
        let relSnap = session.renderSnapshot()
        #expect(relSnap.cursor.row == 1)
        #expect(relSnap.cursor.col == 4)

        // DECSCUSR shapes: 5 = blinking bar, 4 = steady underline, 2 = steady block
        session.feedText("\u{1B}[5 q")
        let barSnap = session.renderSnapshot()
        #expect(barSnap.cursor.shape == .bar)
        #expect(barSnap.cursor.isBlinking)

        session.feedText("\u{1B}[4 q")
        let ulSnap = session.renderSnapshot()
        #expect(ulSnap.cursor.shape == .underline)
        #expect(!ulSnap.cursor.isBlinking)

        // DECTCEM hide/show cursor
        session.feedText("\u{1B}[?25l")
        #expect(!session.isCursorVisible)
        #expect(!session.renderSnapshot().cursor.isVisible)

        session.feedText("\u{1B}[?25h")
        #expect(session.isCursorVisible)
        #expect(session.renderSnapshot().cursor.isVisible)
    }

    @Test("UTF-8, CJK wide characters, and combining graphemes")
    func utf8AndCjkWideCharacters() {
        let session = GhosttyTerminalSession(cols: 40, rows: 6)
        // Mixed ASCII + Simplified Chinese + Japanese + Korean + emoji
        session.feedText("A你好B\r\n東京한글\r\ne\u{0301}🚀")

        let snap = session.renderSnapshot()
        let row0 = snap.lines[0].cells
        #expect(row0[0].text == "A")
        #expect(row0[0].width == .narrow)

        #expect(row0[1].text == "你")
        #expect(row0[1].width == .wide)
        #expect(row0[2].width == .spacerTail)

        #expect(row0[3].text == "好")
        #expect(row0[3].width == .wide)
        #expect(row0[4].width == .spacerTail)

        #expect(row0[5].text == "B")
        #expect(row0[5].width == .narrow)
        #expect(snap.rowText(0) == "A你好B")

        let row1 = snap.lines[1].cells
        #expect(row1[0].text == "東")
        #expect(row1[0].width == .wide)
        #expect(row1[2].text == "京")
        #expect(row1[4].text == "한")
        #expect(row1[6].text == "글")
        #expect(snap.rowText(1) == "東京한글")

        // Combining acute accent + wide rocket emoji
        let row2 = snap.lines[2].cells
        #expect(row2[0].text == "e\u{0301}")
        #expect(row2[1].text == "🚀")
        #expect(row2[1].width == .wide)
        #expect(row2[2].width == .spacerTail)
        #expect(snap.cursor.row == 2)
        #expect(snap.cursor.col == 3)
    }

    @Test("Resize reflow wraps when narrowed and unwraps when widened")
    func resizeReflow() {
        let session = GhosttyTerminalSession(cols: 20, rows: 6)
        session.feedText("0123456789abcdefghij") // exactly 20 chars on 1 row
        let initial = session.renderSnapshot()
        #expect(initial.rowText(0) == "0123456789abcdefghij")
        #expect(initial.rowText(1) == "")

        // Narrow to 10 cols -> reflows into 2 rows
        #expect(session.resize(cols: 10, rows: 6))
        let narrow = session.renderSnapshot()
        #expect(narrow.cols == 10)
        #expect(narrow.rowText(0) == "0123456789")
        #expect(narrow.rowText(1) == "abcdefghij")

        // Widen back to 24 cols -> unwraps back into 1 row
        #expect(session.resize(cols: 24, rows: 6))
        let wide = session.renderSnapshot()
        #expect(wide.cols == 24)
        #expect(wide.rowText(0) == "0123456789abcdefghij")
        #expect(wide.rowText(1) == "")
    }

    @Test("Scrollback history retention and viewport scrolling")
    func scrollbackAndViewportOffset() {
        let session = GhosttyTerminalSession(cols: 40, rows: 5, scrollbackLines: 500)
        for i in 1...30 {
            let suffix = (i < 30) ? "\r\n" : ""
            session.feedText("line-\(String(format: "%02d", i))\(suffix)")
        }

        let bottomSnap = session.renderSnapshot()
        #expect(session.isViewportAtBottom)
        #expect(session.scrollbackRowCount == 25)
        #expect(bottomSnap.scrollbar.totalRows == 30)
        #expect(bottomSnap.scrollbar.visibleRows == 5)
        #expect(bottomSnap.scrollbar.viewportOffset == 25)
        #expect(bottomSnap.rowText(0) == "line-26")
        #expect(bottomSnap.rowText(4) == "line-30")

        // Scroll up 10 rows
        session.scrollViewport(deltaRows: -10)
        let midSnap = session.renderSnapshot()
        #expect(!session.isViewportAtBottom)
        #expect(midSnap.scrollbar.viewportOffset == 15)
        #expect(midSnap.scrollbar.linesAboveBottom == 10)
        #expect(midSnap.rowText(0) == "line-16")
        #expect(midSnap.rowText(4) == "line-20")

        // Scroll to top
        session.scrollViewportToTop()
        let topSnap = session.renderSnapshot()
        #expect(topSnap.scrollbar.viewportOffset == 0)
        #expect(topSnap.rowText(0) == "line-01")

        // Scroll back to bottom
        session.scrollViewportToBottom()
        let backSnap = session.renderSnapshot()
        #expect(session.isViewportAtBottom)
        #expect(backSnap.rowText(4) == "line-30")
    }

    @Test("Selection ranges, word/line/block selection, and text extraction")
    func selectionAndTextExtraction() {
        let session = GhosttyTerminalSession(cols: 30, rows: 6)
        session.feedText("alpha beta gamma\r\n12345 67890 xyz\r\nhello world")

        // Linear single-line selection ("beta")
        #expect(session.setSelection(startCol: 6, startRow: 0, endCol: 9, endRow: 0))
        #expect(session.hasSelection)
        #expect(session.selectedText() == "beta")

        let snap = session.renderSnapshot()
        #expect(snap.lines[0].selectionRange == 6...9)
        #expect(snap.lines[0].cells[6].isSelected)
        #expect(snap.lines[0].cells[9].isSelected)
        #expect(!snap.lines[0].cells[5].isSelected)

        // Word selection on "gamma"
        #expect(session.selectWord(atViewportCol: 12, row: 0))
        #expect(session.selectedText() == "gamma")

        // Line selection on row 1
        #expect(session.selectLine(atViewportCol: 2, row: 1))
        #expect(session.selectedText() == "12345 67890 xyz")

        // Rectangular block selection across rows 0..1, cols 0..4
        #expect(session.setSelection(startCol: 0, startRow: 0, endCol: 4, endRow: 1, rectangular: true))
        #expect(session.selectedText() == "alpha\n12345")

        // Select all & clear
        #expect(session.selectAll())
        let allText = session.selectedText() ?? ""
        #expect(allText.contains("alpha beta gamma"))
        #expect(allText.contains("hello world"))

        session.clearSelection()
        #expect(!session.hasSelection)
        #expect(session.selectedText() == nil)
    }

    @Test("Key encoding: arrows, Ctrl chords, Fn keys, Kitty protocol, bracketed paste, and focus")
    func keyPasteAndFocusEncoding() {
        let session = GhosttyTerminalSession(cols: 80, rows: 24)

        // Normal cursor arrows
        #expect(session.encodeKey(key: GHOSTTY_KEY_ARROW_UP) == Data("\u{1B}[A".utf8))
        #expect(session.encodeKey(key: GHOSTTY_KEY_ARROW_DOWN) == Data("\u{1B}[B".utf8))
        #expect(session.encodeKey(key: GHOSTTY_KEY_ARROW_RIGHT) == Data("\u{1B}[C".utf8))
        #expect(session.encodeKey(key: GHOSTTY_KEY_ARROW_LEFT) == Data("\u{1B}[D".utf8))

        // DECCKM application cursor mode (\x1b[?1h)
        session.feedText("\u{1B}[?1h")
        #expect(session.encodeKey(key: GHOSTTY_KEY_ARROW_UP) == Data("\u{1B}OA".utf8))
        #expect(session.encodeKey(key: GHOSTTY_KEY_ARROW_DOWN) == Data("\u{1B}OB".utf8))
        session.feedText("\u{1B}[?1l")

        // Ctrl+C, Ctrl+D, Ctrl+Z
        #expect(
            session.encodeKey(
                key: GHOSTTY_KEY_C,
                modifiers: GhosttyMods(GHOSTTY_MODS_CTRL),
                unshiftedCodepoint: UInt32(UnicodeScalar("c").value)
            ) == Data([0x03])
        )
        #expect(
            session.encodeKey(
                key: GHOSTTY_KEY_D,
                modifiers: GhosttyMods(GHOSTTY_MODS_CTRL),
                unshiftedCodepoint: UInt32(UnicodeScalar("d").value)
            ) == Data([0x04])
        )
        #expect(
            session.encodeKey(
                key: GHOSTTY_KEY_Z,
                modifiers: GhosttyMods(GHOSTTY_MODS_CTRL),
                unshiftedCodepoint: UInt32(UnicodeScalar("z").value)
            ) == Data([0x1A])
        )

        // Enter, Backspace, Tab, Shift+Tab, Escape, F1, F5
        #expect(session.encodeKey(key: GHOSTTY_KEY_ENTER) == Data([0x0D]))
        #expect(session.encodeKey(key: GHOSTTY_KEY_BACKSPACE) == Data([0x7F]))
        #expect(session.encodeKey(key: GHOSTTY_KEY_TAB) == Data([0x09]))
        #expect(
            session.encodeKey(key: GHOSTTY_KEY_TAB, modifiers: GhosttyMods(GHOSTTY_MODS_SHIFT))
                == Data("\u{1B}[Z".utf8)
        )
        #expect(session.encodeKey(key: GHOSTTY_KEY_ESCAPE) == Data([0x1B]))
        #expect(session.encodeKey(key: GHOSTTY_KEY_F1) == Data("\u{1B}OP".utf8))
        #expect(session.encodeKey(key: GHOSTTY_KEY_F5) == Data("\u{1B}[15~".utf8))

        // Option-as-Alt emits ESC prefix
        #expect(
            session.encodeKey(
                key: GHOSTTY_KEY_B,
                modifiers: GhosttyMods(GHOSTTY_MODS_ALT),
                utf8Text: "b",
                unshiftedCodepoint: UInt32(UnicodeScalar("b").value),
                optionAsAlt: GHOSTTY_OPTION_AS_ALT_TRUE
            ) == Data("\u{1B}b".utf8)
        )

        // Kitty keyboard protocol disambiguate mode (CSI > 1 u)
        session.feedText("\u{1B}[>1u")
        #expect((session.kittyKeyboardFlags & GhosttyKittyKeyFlags(GHOSTTY_KITTY_KEY_DISAMBIGUATE)) != 0)
        #expect(
            session.encodeKey(
                key: GHOSTTY_KEY_C,
                modifiers: GhosttyMods(GHOSTTY_MODS_CTRL),
                unshiftedCodepoint: UInt32(UnicodeScalar("c").value)
            ) == Data("\u{1B}[99;5u".utf8)
        )
        session.feedText("\u{1B}[<u")

        // Bracketed paste mode 2004
        #expect(!session.isBracketedPasteEnabled)
        #expect(session.encodePaste("a\nb") == Data("a\rb".utf8))
        #expect(GhosttyTerminalSession.isPasteSafe("hello world"))
        #expect(!GhosttyTerminalSession.isPasteSafe("rm -rf /\n"))

        session.feedText("\u{1B}[?2004h")
        #expect(session.isBracketedPasteEnabled)
        #expect(session.encodePaste("hello\nworld") == Data("\u{1B}[200~hello\nworld\u{1B}[201~".utf8))

        // Focus reporting mode 1004
        #expect(!session.isFocusReportingEnabled)
        #expect(session.encodeFocus(gained: true) == nil)
        session.feedText("\u{1B}[?1004h")
        #expect(session.isFocusReportingEnabled)
        #expect(session.encodeFocus(gained: true) == Data("\u{1B}[I".utf8))
        #expect(session.encodeFocus(gained: false) == Data("\u{1B}[O".utf8))
    }

    @Test("Terminal effects: OSC title, BEL, and DSR PTY reply")
    func terminalEffectsCallbacks() {
        let session = GhosttyTerminalSession(cols: 80, rows: 24)
        var capturedTitles: [String] = []
        var capturedReplies: [Data] = []
        var bellFired = 0

        session.onTitleChange = { capturedTitles.append($0) }
        session.onPtyReply = { capturedReplies.append($0) }
        session.onBell = { bellFired += 1 }

        // OSC 2 window title + BEL + CUP(3,5) + DSR(6n) cursor position query
        session.feedText("\u{1B}]2;Remote Agent PTY\u{07}\u{07}\u{1B}[3;5H\u{1B}[6n")

        #expect(session.title == "Remote Agent PTY")
        #expect(capturedTitles.last == "Remote Agent PTY")
        #expect(bellFired == 1)
        #expect(session.bellCount == 1)
        #expect(capturedReplies.contains(Data("\u{1B}[3;5R".utf8)))
    }

    @Test("GhosttyTerminalNSView resize, IME composition, paste, and offscreen rendering")
    func terminalViewResizeImePasteAndDraw() {
        _ = NSApplication.shared
        let session = GhosttyTerminalSession(cols: 40, rows: 12, palette: .dark)
        let view = GhosttyTerminalNSView(session: session, palette: .dark)

        var sentInputs: [(Data, Bool)] = []
        var resizeEvents: [(UInt16, UInt16)] = []
        view.onSendBytes = { data, isPaste in
            sentInputs.append((data, isPaste))
        }
        view.onResize = { cols, rows in
            resizeEvents.append((cols, rows))
        }

        // Dynamic resize computes (cols, rows) from CoreText cell metrics
        view.setFrameSize(NSSize(width: 640, height: 360))
        #expect(!resizeEvents.isEmpty)
        let lastSize = resizeEvents.last!
        #expect(Int(lastSize.0) == session.cols)
        #expect(Int(lastSize.1) == session.rows)
        #expect(lastSize.0 >= 40)
        #expect(lastSize.1 >= 12)

        // macOS CJK IME marked text lifecycle
        #expect(!view.hasMarkedText())
        view.setMarkedText("nihao", selectedRange: NSRange(location: 5, length: 0), replacementRange: NSRange(location: NSNotFound, length: 0))
        #expect(view.hasMarkedText())
        #expect(view.markedRange() == NSRange(location: 0, length: 5))
        let imeRect = view.firstRect(forCharacterRange: NSRange(location: 0, length: 5), actualRange: nil)
        #expect(imeRect.width > 0 && imeRect.height > 0)

        view.insertText("你好", replacementRange: NSRange(location: NSNotFound, length: 0))
        #expect(!view.hasMarkedText())
        #expect(sentInputs.last?.0 == Data("你好".utf8))
        #expect(sentInputs.last?.1 == false)

        // Bracketed paste through view helper sets isPaste = true
        session.feedText("\u{1B}[?2004h")
        view.pasteText("echo ok")
        #expect(sentInputs.last?.0 == Data("\u{1B}[200~echo ok\u{1B}[201~".utf8))
        #expect(sentInputs.last?.1 == true)

        // Feed rich content (ANSI colors, CJK, selection) & render offscreen in both dark & light themes
        session.feedText(
            "\u{1B}[1;36mRemote.rs\u{1B}[0m \u{1B}[32m●\u{1B}[0m \u{1B}[4:3;33m你好世界\u{1B}[0m \u{1B}[7mINV\u{1B}[0m \u{1B}[3;35mitalic\u{1B}[0m \u{1B}[9mstrike\u{1B}[0m\r\n" +
            "\u{1B}[38;2;88;166;255magent@studio-01\u{1B}[0m:\u{1B}[34m~/repo\u{1B}[0m$ cargo test --locked\r\n" +
            "\u{1B}[2mRunning 42 tests...東京한글\u{1B}[0m\r\n" +
            "$ "
        )
        _ = session.setSelection(startCol: 0, startRow: 1, endCol: 14, endRow: 1)
        view.syncRenderSnapshotAndInvalidate(forceFull: true)

        if let darkRep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
            view.cacheDisplay(in: view.bounds, to: darkRep)
            #expect(darkRep.pixelsWide > 0 && darkRep.pixelsHigh > 0)
        } else {
            Issue.record("Failed to allocate dark bitmap rep")
        }

        view.palette = .light
        if let lightRep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
            view.cacheDisplay(in: view.bounds, to: lightRep)
            #expect(lightRep.pixelsWide > 0 && lightRep.pixelsHigh > 0)
        } else {
            Issue.record("Failed to allocate light bitmap rep")
        }
    }
}
