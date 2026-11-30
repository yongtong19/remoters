import AppKit
import CoreGraphics
import CoreText
import Foundation
import GhosttyVt
import QuartzCore
import SwiftUI

// MARK: - Cell Metrics

public struct GhosttyCellMetrics: Equatable, Sendable {
    public let cellWidth: CGFloat
    public let cellHeight: CGFloat
    public let ascent: CGFloat
    public let descent: CGFloat
    public let leading: CGFloat
    public let baselineOffset: CGFloat

    public static func measure(font: NSFont) -> GhosttyCellMetrics {
        let ctFont = font as CTFont
        let ascent = CTFontGetAscent(ctFont)
        let descent = CTFontGetDescent(ctFont)
        let leading = max(CTFontGetLeading(ctFont), 2.0)

        var glyph: CGGlyph = 0
        var unichar: UniChar = 0x004D // 'M'
        CTFontGetGlyphsForCharacters(ctFont, &unichar, &glyph, 1)
        var advance = CGSize.zero
        CTFontGetAdvancesForGlyphs(ctFont, .horizontal, &glyph, &advance, 1)

        let width = max(4.0, ceil(advance.width))
        let height = max(8.0, ceil(ascent + descent + leading))
        let baseline = ceil(ascent + leading * 0.5)

        return GhosttyCellMetrics(
            cellWidth: width,
            cellHeight: height,
            ascent: ascent,
            descent: descent,
            leading: leading,
            baselineOffset: baseline
        )
    }

    public func gridSize(for boundsSize: CGSize, insets: NSEdgeInsets) -> (cols: Int, rows: Int) {
        let usableWidth = max(0, boundsSize.width - insets.left - insets.right)
        let usableHeight = max(0, boundsSize.height - insets.top - insets.bottom)
        let cols = max(2, Int(floor(usableWidth / max(cellWidth, 1))))
        let rows = max(1, Int(floor(usableHeight / max(cellHeight, 1))))
        return (cols, rows)
    }
}

// MARK: - Native AppKit Terminal View

/// Production native macOS terminal view rendered with CoreText/CoreGraphics and backed by `libghostty-vt`.
@MainActor
public final class GhosttyTerminalNSView: NSView, @preconcurrency NSTextInputClient {
    public var session: GhosttyTerminalSession {
        didSet {
            guard session !== oldValue else { return }
            oldValue.onDidUpdate = nil
            if ownsSessionPtyReply {
                oldValue.onPtyReply = nil
                ownsSessionPtyReply = false
            }
            bindSessionCallbacks()
            snapshot = session.renderSnapshot(forceFull: true)
            needsDisplay = true
        }
    }

    public var terminalFont: NSFont {
        didSet {
            guard terminalFont != oldValue else { return }
            rebuildFontsAndMetrics()
            recomputeGridSizeIfNeeded()
            needsDisplay = true
        }
    }

    public var palette: GhosttyTerminalPalette {
        didSet {
            guard palette != oldValue else { return }
            session.applyPalette(palette)
            snapshot = session.renderSnapshot(forceFull: true)
            needsDisplay = true
        }
    }

    public var optionAsAlt: GhosttyOptionAsAlt = GHOSTTY_OPTION_AS_ALT_LEFT

    public var contentInsets = NSEdgeInsets(top: 8, left: 10, bottom: 8, right: 10) {
        didSet {
            recomputeGridSizeIfNeeded()
            needsDisplay = true
        }
    }

    // MARK: - Zero-coupling Callbacks

    /// Emits terminal input bytes (`data`) and whether they originated from a clipboard paste (`isPaste`).
    public var onSendBytes: ((Data, Bool) -> Void)?
    /// Emits computed `(cols, rows)` whenever the view geometry or font metrics change the grid size.
    public var onResize: ((UInt16, UInt16) -> Void)?
    /// Emits focus gain/loss when first-responder or key-window state changes.
    public var onFocusChange: ((Bool) -> Void)?
    /// Emits dropped local file URLs from drag-and-drop.
    public var onDropFiles: (([URL]) -> Void)?

    // MARK: - Font & Rendering State

    public private(set) var metrics: GhosttyCellMetrics
    private var regularFont: NSFont
    private var boldFont: NSFont
    private var italicFont: NSFont
    private var boldItalicFont: NSFont

    private var snapshot: GhosttyScreenSnapshot
    private var lastReportedGrid: (cols: Int, rows: Int)
    private var previousCursor: GhosttyCursorSnapshot?

    private var displayLink: CADisplayLink?
    private var pendingRenderUpdate: Bool = false
    private var ownsSessionPtyReply: Bool = false

    // MARK: - Focus & Cursor Blink State

    public private(set) var isTerminalFocused: Bool = false
    private var cursorBlinkVisible: Bool = true
    private var cursorBlinkTimer: Timer?
    private var windowObservers: [NSObjectProtocol] = []

    // MARK: - Mouse Selection & Scroll State

    private var selectionAnchor: (col: Int, row: Int)?
    private var scrollDeltaAccumulator: CGFloat = 0

    // MARK: - Drag & Drop State

    private var isDropTargeted: Bool = false

    // MARK: - IME (`NSTextInputClient`) State

    private var markedTextStorage = NSMutableAttributedString()
    private var markedSelectedRange = NSRange(location: 0, length: 0)
    private var imeInsertedTextDuringKeyDown: Bool = false
    private var imeUpdatedMarkedTextDuringKeyDown: Bool = false

    // MARK: - Lifecycle

    public init(
        session: GhosttyTerminalSession,
        font: NSFont = .monospacedSystemFont(ofSize: 13, weight: .regular),
        palette: GhosttyTerminalPalette = .dark
    ) {
        self.session = session
        self.terminalFont = font
        self.palette = palette
        self.regularFont = font
        self.boldFont = Self.deriveFont(font, traits: .boldFontMask)
        self.italicFont = Self.deriveFont(font, traits: .italicFontMask)
        self.boldItalicFont = Self.deriveFont(font, traits: [.boldFontMask, .italicFontMask])
        self.metrics = GhosttyCellMetrics.measure(font: font)
        self.lastReportedGrid = (session.cols, session.rows)
        self.snapshot = session.renderSnapshot(forceFull: true)

        super.init(frame: .zero)

        wantsLayer = true
        layerContentsRedrawPolicy = .duringViewResize
        registerForDraggedTypes([.fileURL])

        session.applyPalette(palette)
        self.snapshot = session.renderSnapshot(forceFull: true)
        bindSessionCallbacks()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not supported")
    }

    deinit {
        // Timers/displayLinks/observers are cleaned up in viewWillMove(toWindow: nil).
    }

    private func bindSessionCallbacks() {
        session.onDidUpdate = { [weak self] in
            self?.scheduleFrameSync()
        }
        // Only install the `onSendBytes` fallback when the session does not already have an
        // externally wired `onPtyReply` handler (e.g. `AppStore` routing VT replies over
        // `FRAME_AUTOMATIC_INPUT` with `automaticInput: true`).
        if session.onPtyReply == nil {
            ownsSessionPtyReply = true
            session.onPtyReply = { [weak self] replyData in
                self?.onSendBytes?(replyData, false)
            }
        } else {
            ownsSessionPtyReply = false
        }
    }

    public override var isFlipped: Bool { true }
    public override var isOpaque: Bool { true }
    public override var acceptsFirstResponder: Bool { true }

    public override func viewWillMove(toWindow newWindow: NSWindow?) {
        super.viewWillMove(toWindow: newWindow)
        if newWindow == nil {
            stopDisplayLink()
            stopCursorBlinkTimer()
            removeWindowObservers()
        }
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        removeWindowObservers()
        if let window {
            installWindowObservers(for: window)
            startDisplayLinkIfNeeded()
            updateFocusState(window.isKeyWindow && window.firstResponder === self)
            recomputeGridSizeIfNeeded()
        } else {
            updateFocusState(false)
        }
    }

    public override func resetCursorRects() {
        addCursorRect(bounds, cursor: .iBeam)
    }

    public override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        recomputeGridSizeIfNeeded()
    }

    public override func layout() {
        super.layout()
        recomputeGridSizeIfNeeded()
    }

    // MARK: - 60–120Hz Coalesced Display Sync

    private func startDisplayLinkIfNeeded() {
        guard displayLink == nil, window != nil else { return }
        let link = self.displayLink(target: self, selector: #selector(handleDisplayLink(_:)))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
        link.isPaused = !pendingRenderUpdate
        link.add(to: .main, forMode: .common)
        displayLink = link
    }

    private func stopDisplayLink() {
        displayLink?.invalidate()
        displayLink = nil
    }

    private func scheduleFrameSync() {
        pendingRenderUpdate = true
        if let displayLink {
            displayLink.isPaused = false
        } else {
            // Headless / offscreen fallback: sync snapshot immediately so tests & snapshot captures stay current.
            syncRenderSnapshotAndInvalidate()
        }
    }

    @objc private func handleDisplayLink(_ sender: CADisplayLink) {
        guard pendingRenderUpdate else {
            sender.isPaused = true
            return
        }
        syncRenderSnapshotAndInvalidate()
        if !pendingRenderUpdate {
            sender.isPaused = true
        }
    }

    /// Synchronizes the latest `libghostty-vt` render snapshot and invalidates only dirty row rects.
    public func syncRenderSnapshotAndInvalidate(forceFull: Bool = false) {
        pendingRenderUpdate = false
        let oldCursor = previousCursor
        let next = session.renderSnapshot(forceFull: forceFull)
        snapshot = next
        previousCursor = next.cursor

        if forceFull || next.dirty == .full {
            needsDisplay = true
        } else if next.dirty == .partial {
            var dirtyRows = next.dirtyRowIndices
            if let oldCursor, oldCursor.isInViewport {
                dirtyRows.insert(oldCursor.row)
            }
            if next.cursor.isInViewport {
                dirtyRows.insert(next.cursor.row)
            }
            invalidateRowIndices(dirtyRows)
        } else if oldCursor != next.cursor {
            var cursorRows = IndexSet()
            if let oldCursor, oldCursor.isInViewport { cursorRows.insert(oldCursor.row) }
            if next.cursor.isInViewport { cursorRows.insert(next.cursor.row) }
            invalidateRowIndices(cursorRows)
        }
    }

    private func invalidateRowIndices(_ rowIndices: IndexSet) {
        guard !rowIndices.isEmpty else { return }
        for row in rowIndices where row >= 0 && row < snapshot.rows {
            let y = contentInsets.top + CGFloat(row) * metrics.cellHeight
            let rect = NSRect(x: 0, y: y, width: bounds.width, height: metrics.cellHeight)
            setNeedsDisplay(rect)
        }
    }

    // MARK: - Resize Observation

    private func recomputeGridSizeIfNeeded() {
        guard bounds.width > 0, bounds.height > 0 else { return }
        let computed = metrics.gridSize(for: bounds.size, insets: contentInsets)
        guard computed.cols != lastReportedGrid.cols || computed.rows != lastReportedGrid.rows else {
            return
        }
        lastReportedGrid = computed
        let scale = window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2.0
        let cellW = max(1, Int((metrics.cellWidth * scale).rounded()))
        let cellH = max(1, Int((metrics.cellHeight * scale).rounded()))
        session.resize(cols: computed.cols, rows: computed.rows, cellWidthPx: cellW, cellHeightPx: cellH)
        onResize?(UInt16(clamping: computed.cols), UInt16(clamping: computed.rows))
        syncRenderSnapshotAndInvalidate(forceFull: true)
    }

    // MARK: - Focus & Cursor Blinking

    public override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted {
            updateFocusState(true)
        }
        return accepted
    }

    public override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned {
            updateFocusState(false)
        }
        return resigned
    }

    private func installWindowObservers(for window: NSWindow) {
        let center = NotificationCenter.default
        let becomeObs = center.addObserver(
            forName: NSWindow.didBecomeKeyNotification,
            object: window,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.updateFocusState(self.window?.firstResponder === self)
            }
        }
        let resignObs = center.addObserver(
            forName: NSWindow.didResignKeyNotification,
            object: window,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.updateFocusState(false)
            }
        }
        windowObservers = [becomeObs, resignObs]
    }

    private func removeWindowObservers() {
        let center = NotificationCenter.default
        for observer in windowObservers {
            center.removeObserver(observer)
        }
        windowObservers.removeAll()
    }

    private func updateFocusState(_ focused: Bool) {
        guard isTerminalFocused != focused else { return }
        isTerminalFocused = focused
        cursorBlinkVisible = true

        if focused {
            startCursorBlinkTimer()
        } else {
            stopCursorBlinkTimer()
        }

        if let focusBytes = session.encodeFocus(gained: focused) {
            onSendBytes?(focusBytes, false)
        }
        onFocusChange?(focused)
        invalidateCursorRow()
    }

    private func startCursorBlinkTimer() {
        stopCursorBlinkTimer()
        cursorBlinkTimer = Timer.scheduledTimer(withTimeInterval: 0.53, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.isTerminalFocused else { return }
                if self.snapshot.cursor.isBlinking {
                    self.cursorBlinkVisible.toggle()
                    self.invalidateCursorRow()
                } else if !self.cursorBlinkVisible {
                    self.cursorBlinkVisible = true
                    self.invalidateCursorRow()
                }
            }
        }
    }

    private func stopCursorBlinkTimer() {
        cursorBlinkTimer?.invalidate()
        cursorBlinkTimer = nil
    }

    private func resetCursorBlink() {
        cursorBlinkVisible = true
        if isTerminalFocused {
            startCursorBlinkTimer()
        }
        invalidateCursorRow()
    }

    private func invalidateCursorRow() {
        guard snapshot.cursor.isInViewport else { return }
        invalidateRowIndices(IndexSet(integer: snapshot.cursor.row))
    }

    // MARK: - CoreGraphics / CoreText Drawing

    public override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        let clipRect = dirtyRect.isInfinite ? bounds : dirtyRect.intersection(bounds)
        guard !clipRect.isNull, !clipRect.isEmpty else { return }

        ctx.saveGState()
        defer { ctx.restoreGState() }

        // 1. Base terminal background
        ctx.setFillColor(snapshot.defaultBackground.cgColor())
        ctx.fill(clipRect)

        let rowCount = snapshot.lines.count
        guard rowCount > 0, metrics.cellHeight > 0 else {
            drawDropHighlightIfNeeded(in: ctx)
            return
        }

        let rawMinRow = floor((clipRect.minY - contentInsets.top) / metrics.cellHeight)
        let rawMaxRow = ceil((clipRect.maxY - contentInsets.top) / metrics.cellHeight)
        let minRow = rawMinRow.isFinite ? max(0, min(rowCount - 1, Int(rawMinRow))) : 0
        let maxRow = rawMaxRow.isFinite ? max(0, min(rowCount - 1, Int(rawMaxRow))) : (rowCount - 1)

        if minRow <= maxRow {
            // 2. Cell background spans + selection highlight
            for rowIndex in minRow...maxRow {
                let row = snapshot.lines[rowIndex]
                drawRowBackgrounds(row, rowIndex: rowIndex, in: ctx)
            }

            // 3. Text glyphs & text decorations
            ctx.setAllowsAntialiasing(true)
            ctx.setShouldAntialias(true)
            ctx.setAllowsFontSmoothing(true)
            ctx.setShouldSmoothFonts(true)
            ctx.setAllowsFontSubpixelPositioning(true)
            ctx.setShouldSubpixelPositionFonts(true)
            ctx.textMatrix = CGAffineTransform(scaleX: 1.0, y: -1.0)

            for rowIndex in minRow...maxRow {
                let row = snapshot.lines[rowIndex]
                drawRowTextAndDecorations(row, rowIndex: rowIndex, in: ctx)
            }
        }

        // 4. Cursor
        drawCursor(in: ctx, dirtyRect: clipRect)

        // 5. Active IME marked text preedit overlay
        if markedTextStorage.length > 0 {
            drawMarkedTextOverlay(in: ctx)
        }

        // 6. Scrollback position indicator when scrolled into history
        drawScrollbackIndicatorIfNeeded(in: ctx)

        // 7. File drag-and-drop highlight ring
        drawDropHighlightIfNeeded(in: ctx)
    }

    private func drawRowBackgrounds(_ row: GhosttyTerminalRow, rowIndex: Int, in ctx: CGContext) {
        let y = contentInsets.top + CGFloat(rowIndex) * metrics.cellHeight
        let cells = row.cells
        let count = cells.count
        var col = 0

        while col < count {
            let cell = cells[col]
            guard cell.needsBackgroundFill else {
                col += 1
                continue
            }
            let bgColor = cell.renderBackground
            let startCol = col
            col += 1
            while col < count && cells[col].needsBackgroundFill && cells[col].renderBackground == bgColor {
                col += 1
            }
            let x = contentInsets.left + CGFloat(startCol) * metrics.cellWidth
            let w = CGFloat(col - startCol) * metrics.cellWidth
            ctx.setFillColor(bgColor.cgColor())
            ctx.fill(CGRect(x: x, y: y, width: w, height: metrics.cellHeight))
        }

        if let sel = row.selectionRange {
            let clampedStart = max(0, sel.lowerBound)
            let clampedEnd = min(max(0, count - 1), sel.upperBound)
            if clampedStart <= clampedEnd {
                let x = contentInsets.left + CGFloat(clampedStart) * metrics.cellWidth
                let w = CGFloat(clampedEnd - clampedStart + 1) * metrics.cellWidth
                ctx.setFillColor(palette.selectionBackground.cgColor(alpha: palette.selectionAlpha))
                ctx.fill(CGRect(x: x, y: y, width: w, height: metrics.cellHeight))
            }
        }
    }

    private func drawRowTextAndDecorations(_ row: GhosttyTerminalRow, rowIndex: Int, in ctx: CGContext) {
        let rowTop = contentInsets.top + CGFloat(rowIndex) * metrics.cellHeight
        let baselineY = rowTop + metrics.baselineOffset

        for (colIndex, cell) in row.cells.enumerated() {
            if cell.width == .spacerTail || cell.width == .spacerHead {
                continue
            }

            let cellX = contentInsets.left + CGFloat(colIndex) * metrics.cellWidth
            let spanWidth = (cell.width == .wide ? 2.0 : 1.0) * metrics.cellWidth
            let fgAlpha: CGFloat = cell.style.isFaint ? 0.62 : 1.0
            let fgColor = cell.renderForeground

            if !cell.text.isEmpty && !cell.style.isInvisible {
                let font = fontForStyle(cell.style)
                drawGlyphRun(
                    cell.text,
                    font: font,
                    color: fgColor.cgColor(alpha: fgAlpha),
                    x: cellX,
                    baselineY: baselineY,
                    in: ctx
                )
            }

            if cell.style.underline != .none {
                let lineColor = (cell.style.underlineColor ?? fgColor).cgColor(alpha: fgAlpha)
                drawUnderline(
                    cell.style.underline,
                    x: cellX,
                    width: spanWidth,
                    baselineY: baselineY,
                    color: lineColor,
                    in: ctx
                )
            }

            if cell.style.isStrikethrough {
                let strikeY = floor(rowTop + metrics.cellHeight * 0.5) + 0.5
                ctx.setStrokeColor(fgColor.cgColor(alpha: fgAlpha))
                ctx.setLineWidth(1.0)
                ctx.move(to: CGPoint(x: cellX, y: strikeY))
                ctx.addLine(to: CGPoint(x: cellX + spanWidth, y: strikeY))
                ctx.strokePath()
            }

            if cell.style.isOverline {
                let overY = floor(rowTop) + 1.0
                ctx.setStrokeColor(fgColor.cgColor(alpha: fgAlpha))
                ctx.setLineWidth(1.0)
                ctx.move(to: CGPoint(x: cellX, y: overY))
                ctx.addLine(to: CGPoint(x: cellX + spanWidth, y: overY))
                ctx.strokePath()
            }
        }
    }

    private func drawGlyphRun(
        _ text: String,
        font: NSFont,
        color: CGColor,
        x: CGFloat,
        baselineY: CGFloat,
        in ctx: CGContext
    ) {
        let attrs: [NSAttributedString.Key: Any] = [
            .font: font,
            .foregroundColor: NSColor(cgColor: color) ?? NSColor.white,
        ]
        let attrStr = NSAttributedString(string: text, attributes: attrs)
        let line = CTLineCreateWithAttributedString(attrStr)
        ctx.textPosition = CGPoint(x: x, y: baselineY)
        CTLineDraw(line, ctx)
    }

    private func drawUnderline(
        _ style: GhosttyUnderlineStyle,
        x: CGFloat,
        width: CGFloat,
        baselineY: CGFloat,
        color: CGColor,
        in ctx: CGContext
    ) {
        let underlineY = floor(baselineY + max(1.5, metrics.descent * 0.55)) + 0.5
        ctx.saveGState()
        defer { ctx.restoreGState() }
        ctx.setStrokeColor(color)
        ctx.setLineWidth(1.0)

        switch style {
        case .none:
            return
        case .single:
            ctx.move(to: CGPoint(x: x, y: underlineY))
            ctx.addLine(to: CGPoint(x: x + width, y: underlineY))
            ctx.strokePath()
        case .double:
            ctx.move(to: CGPoint(x: x, y: underlineY - 1.0))
            ctx.addLine(to: CGPoint(x: x + width, y: underlineY - 1.0))
            ctx.move(to: CGPoint(x: x, y: underlineY + 1.0))
            ctx.addLine(to: CGPoint(x: x + width, y: underlineY + 1.0))
            ctx.strokePath()
        case .dotted:
            ctx.setLineDash(phase: 0, lengths: [1.5, 1.5])
            ctx.move(to: CGPoint(x: x, y: underlineY))
            ctx.addLine(to: CGPoint(x: x + width, y: underlineY))
            ctx.strokePath()
        case .dashed:
            ctx.setLineDash(phase: 0, lengths: [3.0, 2.0])
            ctx.move(to: CGPoint(x: x, y: underlineY))
            ctx.addLine(to: CGPoint(x: x + width, y: underlineY))
            ctx.strokePath()
        case .curly:
            let amplitude: CGFloat = 1.4
            let halfWave: CGFloat = max(2.5, width / 4.0)
            ctx.move(to: CGPoint(x: x, y: underlineY))
            var curX = x
            var dir: CGFloat = 1.0
            while curX < x + width {
                let nextX = min(x + width, curX + halfWave)
                let midX = (curX + nextX) * 0.5
                ctx.addQuadCurve(
                    to: CGPoint(x: nextX, y: underlineY),
                    control: CGPoint(x: midX, y: underlineY + amplitude * dir)
                )
                curX = nextX
                dir = -dir
            }
            ctx.strokePath()
        }
    }

    private func drawCursor(in ctx: CGContext, dirtyRect: NSRect) {
        let cursor = snapshot.cursor
        guard cursor.isInViewport, cursor.isVisible else { return }
        if isTerminalFocused && cursor.isBlinking && !cursorBlinkVisible {
            return
        }

        let cellUnderCursor: GhosttyTerminalCell? = {
            guard cursor.row >= 0, cursor.row < snapshot.lines.count else { return nil }
            let row = snapshot.lines[cursor.row]
            guard cursor.col >= 0, cursor.col < row.cells.count else { return nil }
            return row.cells[cursor.col]
        }()

        let spanCols: CGFloat = (cellUnderCursor?.width == .wide) ? 2.0 : 1.0
        let cellRect = CGRect(
            x: contentInsets.left + CGFloat(cursor.col) * metrics.cellWidth,
            y: contentInsets.top + CGFloat(cursor.row) * metrics.cellHeight,
            width: spanCols * metrics.cellWidth,
            height: metrics.cellHeight
        )
        guard cellRect.intersects(dirtyRect) else { return }

        let cursorColor = cursor.color ?? snapshot.cursorColor ?? palette.cursor
        let effectiveShape: GhosttyCursorShape = isTerminalFocused ? cursor.shape : .blockHollow

        switch effectiveShape {
        case .block:
            ctx.setFillColor(cursorColor.cgColor())
            ctx.fill(cellRect)
            if let cell = cellUnderCursor, !cell.text.isEmpty, !cell.style.isInvisible {
                ctx.textMatrix = CGAffineTransform(scaleX: 1.0, y: -1.0)
                let contrastColor = snapshot.defaultBackground.cgColor()
                drawGlyphRun(
                    cell.text,
                    font: fontForStyle(cell.style),
                    color: contrastColor,
                    x: cellRect.minX,
                    baselineY: cellRect.minY + metrics.baselineOffset,
                    in: ctx
                )
            }
        case .blockHollow:
            ctx.setStrokeColor(cursorColor.cgColor(alpha: isTerminalFocused ? 0.95 : 0.65))
            ctx.setLineWidth(1.5)
            ctx.stroke(cellRect.insetBy(dx: 0.75, dy: 0.75))
        case .bar:
            let barRect = CGRect(x: cellRect.minX, y: cellRect.minY, width: 2.0, height: cellRect.height)
            ctx.setFillColor(cursorColor.cgColor())
            ctx.fill(barRect)
        case .underline:
            let barRect = CGRect(x: cellRect.minX, y: cellRect.maxY - 2.0, width: cellRect.width, height: 2.0)
            ctx.setFillColor(cursorColor.cgColor())
            ctx.fill(barRect)
        }
    }

    private func drawMarkedTextOverlay(in ctx: CGContext) {
        let text = markedTextStorage.string
        guard !text.isEmpty else { return }

        let cursor = snapshot.cursor
        let originX = contentInsets.left + CGFloat(cursor.col) * metrics.cellWidth
        let originY = contentInsets.top + CGFloat(cursor.row) * metrics.cellHeight

        let attrs: [NSAttributedString.Key: Any] = [
            .font: regularFont,
            .foregroundColor: palette.foreground.nsColor,
            .underlineStyle: NSUnderlineStyle.single.rawValue,
        ]
        let attrStr = NSAttributedString(string: text, attributes: attrs)
        let ctLine = CTLineCreateWithAttributedString(attrStr)
        let width = max(metrics.cellWidth, CGFloat(CTLineGetTypographicBounds(ctLine, nil, nil, nil)))

        let overlayRect = CGRect(
            x: min(originX, max(contentInsets.left, bounds.width - width - contentInsets.right)),
            y: originY,
            width: width + 4,
            height: metrics.cellHeight
        )

        ctx.saveGState()
        defer { ctx.restoreGState() }

        let pillColor = palette.isDark
            ? CGColor(srgbRed: 0.16, green: 0.21, blue: 0.30, alpha: 0.96)
            : CGColor(srgbRed: 0.89, green: 0.93, blue: 1.00, alpha: 0.98)
        ctx.setFillColor(pillColor)
        let path = CGPath(roundedRect: overlayRect, cornerWidth: 3, cornerHeight: 3, transform: nil)
        ctx.addPath(path)
        ctx.fillPath()

        ctx.textMatrix = CGAffineTransform(scaleX: 1.0, y: -1.0)
        ctx.textPosition = CGPoint(x: overlayRect.minX + 2, y: overlayRect.minY + metrics.baselineOffset)
        CTLineDraw(ctLine, ctx)

        ctx.setStrokeColor(palette.cursor.cgColor(alpha: 0.9))
        ctx.setLineWidth(1.5)
        ctx.move(to: CGPoint(x: overlayRect.minX + 2, y: overlayRect.maxY - 1.5))
        ctx.addLine(to: CGPoint(x: overlayRect.maxX - 2, y: overlayRect.maxY - 1.5))
        ctx.strokePath()
    }

    private func drawScrollbackIndicatorIfNeeded(in ctx: CGContext) {
        let sb = snapshot.scrollbar
        guard sb.totalRows > sb.visibleRows, !sb.isAtBottom else { return }

        let trackHeight = max(20, bounds.height - 16)
        let ratio = CGFloat(sb.visibleRows) / CGFloat(max(1, sb.totalRows))
        let thumbHeight = max(24, trackHeight * ratio)
        let maxOffset = max(1, sb.totalRows - sb.visibleRows)
        let progress = CGFloat(sb.viewportOffset) / CGFloat(maxOffset)
        let thumbY = 8 + progress * (trackHeight - thumbHeight)

        let thumbRect = CGRect(x: bounds.width - 7, y: thumbY, width: 4, height: thumbHeight)
        let thumbColor = palette.isDark
            ? CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 0.28)
            : CGColor(srgbRed: 0, green: 0, blue: 0, alpha: 0.24)
        ctx.setFillColor(thumbColor)
        ctx.addPath(CGPath(roundedRect: thumbRect, cornerWidth: 2, cornerHeight: 2, transform: nil))
        ctx.fillPath()
    }

    private func drawDropHighlightIfNeeded(in ctx: CGContext) {
        guard isDropTargeted else { return }
        let ringRect = bounds.insetBy(dx: 3, dy: 3)
        let accent = palette.cursor
        ctx.saveGState()
        defer { ctx.restoreGState() }

        ctx.setFillColor(accent.cgColor(alpha: 0.08))
        let bgPath = CGPath(roundedRect: ringRect, cornerWidth: 8, cornerHeight: 8, transform: nil)
        ctx.addPath(bgPath)
        ctx.fillPath()

        ctx.setStrokeColor(accent.cgColor(alpha: 0.92))
        ctx.setLineWidth(2.5)
        ctx.addPath(bgPath)
        ctx.strokePath()
    }

    // MARK: - Font Helpers

    private func rebuildFontsAndMetrics() {
        regularFont = terminalFont
        boldFont = Self.deriveFont(terminalFont, traits: .boldFontMask)
        italicFont = Self.deriveFont(terminalFont, traits: .italicFontMask)
        boldItalicFont = Self.deriveFont(terminalFont, traits: [.boldFontMask, .italicFontMask])
        metrics = GhosttyCellMetrics.measure(font: regularFont)
    }

    private func fontForStyle(_ style: GhosttyCellStyle) -> NSFont {
        switch (style.isBold, style.isItalic) {
        case (false, false): return regularFont
        case (true, false): return boldFont
        case (false, true): return italicFont
        case (true, true): return boldItalicFont
        }
    }

    private static func deriveFont(_ base: NSFont, traits: NSFontTraitMask) -> NSFont {
        NSFontManager.shared.convert(base, toHaveTrait: traits)
    }

    // MARK: - Keyboard Input & Clipboard Actions

    public override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard window?.firstResponder === self else {
            return super.performKeyEquivalent(with: event)
        }
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if mods == .command {
            let key = event.charactersIgnoringModifiers?.lowercased() ?? ""
            switch key {
            case "c":
                if session.hasSelection {
                    copy(self)
                    return true
                }
                return false
            case "v":
                paste(self)
                return true
            case "a":
                selectAll(self)
                return true
            default:
                break
            }
        }
        return super.performKeyEquivalent(with: event)
    }

    public override func keyDown(with event: NSEvent) {
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)

        // Handle standard macOS Cmd clipboard / selection shortcuts.
        if mods == .command {
            let key = event.charactersIgnoringModifiers?.lowercased() ?? ""
            if key == "c", session.hasSelection {
                copy(self)
                return
            }
            if key == "v" {
                paste(self)
                return
            }
            if key == "a" {
                selectAll(self)
                return
            }
            super.keyDown(with: event)
            return
        }

        resetCursorBlink()
        if !session.isViewportAtBottom {
            session.scrollViewportToBottom()
        }

        // If no IME preedit is active, encode control/special/option-as-alt keys directly with libghostty-vt.
        if markedTextStorage.length == 0 && shouldEncodeDirectlyWithGhostty(event: event, mods: mods) {
            if let encoded = session.encodeKeyEvent(event, optionAsAlt: optionAsAlt), !encoded.isEmpty {
                onSendBytes?(encoded, false)
            }
            return
        }

        // Route printable & composing keys through AppKit NSTextInputClient (CJK IME, dead keys, accents).
        imeInsertedTextDuringKeyDown = false
        imeUpdatedMarkedTextDuringKeyDown = false
        interpretKeyEvents([event])

        // If IME did not consume the key (e.g. Escape/Return/Arrow during or after composition), fall back to libghostty-vt.
        if !imeInsertedTextDuringKeyDown && !imeUpdatedMarkedTextDuringKeyDown && markedTextStorage.length == 0 {
            if let encoded = session.encodeKeyEvent(event, optionAsAlt: optionAsAlt), !encoded.isEmpty {
                onSendBytes?(encoded, false)
            }
        }
    }

    private func shouldEncodeDirectlyWithGhostty(event: NSEvent, mods: NSEvent.ModifierFlags) -> Bool {
        if mods.contains(.control) || mods.contains(.command) {
            return true
        }
        if mods.contains(.option) {
            let ghosttyMods = GhosttyTerminalSession.mapModifiers(event.modifierFlags)
            let isRightAlt = (ghosttyMods & GhosttyMods(GHOSTTY_MODS_ALT_SIDE)) != 0
            switch optionAsAlt {
            case GHOSTTY_OPTION_AS_ALT_TRUE:
                return true
            case GHOSTTY_OPTION_AS_ALT_LEFT where !isRightAlt:
                return true
            case GHOSTTY_OPTION_AS_ALT_RIGHT where isRightAlt:
                return true
            default:
                break
            }
        }
        // Special / non-textual keys (arrows, Enter, Tab, Backspace, Escape, Delete, Home/End, PgUp/PgDn, F1-F20).
        switch event.keyCode {
        case 36, 48, 51, 53, 76,
             96, 97, 98, 99, 100, 101, 103, 105, 106, 107, 109, 111, 113, 114,
             115, 116, 117, 118, 119, 120, 121, 122, 123, 124, 125, 126,
             64, 79, 80, 90:
            return true
        default:
            return false
        }
    }

    @objc public func copy(_ sender: Any?) {
        guard let text = session.selectedText(unwrap: true, trim: true), !text.isEmpty else {
            return
        }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
    }

    @objc public func paste(_ sender: Any?) {
        guard let text = NSPasteboard.general.string(forType: .string), !text.isEmpty else {
            return
        }
        pasteText(text)
    }

    /// Encodes and emits paste text (honoring bracketed paste mode 2004 via `libghostty-vt`).
    public func pasteText(_ text: String) {
        guard !text.isEmpty else { return }
        resetCursorBlink()
        if !session.isViewportAtBottom {
            session.scrollViewportToBottom()
        }
        let encoded = session.encodePaste(text)
        guard !encoded.isEmpty else { return }
        onSendBytes?(encoded, true)
    }

    @objc public override func selectAll(_ sender: Any?) {
        if session.selectAll() {
            syncRenderSnapshotAndInvalidate(forceFull: true)
        }
    }

    // MARK: - NSTextInputClient (macOS CJK IME)

    public func insertText(_ string: Any, replacementRange: NSRange) {
        let committed: String
        if let attr = string as? NSAttributedString {
            committed = attr.string
        } else if let str = string as? String {
            committed = str
        } else {
            return
        }

        let hadMarkedText = markedTextStorage.length > 0
        markedTextStorage = NSMutableAttributedString()
        markedSelectedRange = NSRange(location: 0, length: 0)
        imeInsertedTextDuringKeyDown = true

        if hadMarkedText {
            invalidateCursorRow()
        }
        guard !committed.isEmpty else { return }
        onSendBytes?(Data(committed.utf8), false)
    }

    public func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        if let attr = string as? NSAttributedString {
            markedTextStorage = NSMutableAttributedString(attributedString: attr)
        } else if let str = string as? String {
            markedTextStorage = NSMutableAttributedString(string: str)
        } else {
            markedTextStorage = NSMutableAttributedString()
        }
        markedSelectedRange = selectedRange
        imeUpdatedMarkedTextDuringKeyDown = true
        invalidateCursorRow()
    }

    public func unmarkText() {
        guard markedTextStorage.length > 0 else { return }
        markedTextStorage = NSMutableAttributedString()
        markedSelectedRange = NSRange(location: 0, length: 0)
        invalidateCursorRow()
    }

    public func selectedRange() -> NSRange {
        markedSelectedRange
    }

    public func markedRange() -> NSRange {
        guard markedTextStorage.length > 0 else {
            return NSRange(location: NSNotFound, length: 0)
        }
        return NSRange(location: 0, length: markedTextStorage.length)
    }

    public func hasMarkedText() -> Bool {
        markedTextStorage.length > 0
    }

    public func attributedSubstring(
        forProposedRange range: NSRange,
        actualRange: NSRangePointer?
    ) -> NSAttributedString? {
        guard markedTextStorage.length > 0 else { return nil }
        let clampedLocation = min(range.location, markedTextStorage.length)
        let clampedLength = min(range.length, markedTextStorage.length - clampedLocation)
        let effective = NSRange(location: clampedLocation, length: clampedLength)
        actualRange?.pointee = effective
        return markedTextStorage.attributedSubstring(from: effective)
    }

    public func validAttributesForMarkedText() -> [NSAttributedString.Key] {
        [.underlineStyle, .underlineColor, .backgroundColor, .foregroundColor]
    }

    public func firstRect(
        forCharacterRange range: NSRange,
        actualRange: NSRangePointer?
    ) -> NSRect {
        let cursor = snapshot.cursor
        let localRect = NSRect(
            x: contentInsets.left + CGFloat(cursor.col) * metrics.cellWidth,
            y: contentInsets.top + CGFloat(cursor.row) * metrics.cellHeight,
            width: metrics.cellWidth,
            height: metrics.cellHeight
        )
        let windowRect = convert(localRect, to: nil)
        return window?.convertToScreen(windowRect) ?? localRect
    }

    public func characterIndex(for point: NSPoint) -> Int {
        0
    }

    public override func doCommand(by selector: Selector) {
        // Swallow default AppKit command beeps so unhandled terminal keys fall through cleanly.
    }

    // MARK: - Mouse Selection & Scrollback

    private func viewportCell(for windowPoint: NSPoint) -> (col: Int, row: Int) {
        let local = convert(windowPoint, from: nil)
        let col = Int(floor((local.x - contentInsets.left) / max(metrics.cellWidth, 1)))
        let row = Int(floor((local.y - contentInsets.top) / max(metrics.cellHeight, 1)))
        let clampedCol = max(0, min(max(0, session.cols - 1), col))
        let clampedRow = max(0, min(max(0, session.rows - 1), row))
        return (clampedCol, clampedRow)
    }

    public override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let cell = viewportCell(for: event.locationInWindow)

        switch event.clickCount {
        case 2:
            selectionAnchor = nil
            _ = session.selectWord(atViewportCol: cell.col, row: cell.row)
            syncRenderSnapshotAndInvalidate()
        case 3...:
            selectionAnchor = nil
            _ = session.selectLine(atViewportCol: cell.col, row: cell.row)
            syncRenderSnapshotAndInvalidate()
        default:
            selectionAnchor = cell
            if session.hasSelection {
                session.clearSelection()
                syncRenderSnapshotAndInvalidate()
            }
        }
    }

    public override func mouseDragged(with event: NSEvent) {
        guard let anchor = selectionAnchor else { return }
        let current = viewportCell(for: event.locationInWindow)
        let rectangular = event.modifierFlags.contains(.option)
        if session.setSelection(
            startCol: anchor.col,
            startRow: anchor.row,
            endCol: current.col,
            endRow: current.row,
            coordinateSpace: .viewport,
            rectangular: rectangular
        ) {
            syncRenderSnapshotAndInvalidate()
        }
    }

    public override func mouseUp(with event: NSEvent) {
        selectionAnchor = nil
    }

    public override func scrollWheel(with event: NSEvent) {
        let deltaLines: Int
        if event.hasPreciseScrollingDeltas {
            scrollDeltaAccumulator += event.scrollingDeltaY
            let lineStep = max(metrics.cellHeight, 12.0)
            let wholeLines = Int(truncating: NSNumber(value: Double(scrollDeltaAccumulator / lineStep)))
            if wholeLines != 0 {
                scrollDeltaAccumulator -= CGFloat(wholeLines) * lineStep
            }
            // Positive scrollingDeltaY scrolls up into history (negative delta in libghostty-vt).
            deltaLines = -wholeLines
        } else {
            let notched = event.scrollingDeltaY
            if abs(notched) < 0.01 { return }
            let lines = Int((notched * 3.0).rounded())
            deltaLines = -(lines == 0 ? (notched > 0 ? 1 : -1) : lines)
        }

        guard deltaLines != 0 else { return }
        session.scrollViewport(deltaRows: deltaLines)
        syncRenderSnapshotAndInvalidate()
    }

    // MARK: - File Drag and Drop

    public override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        let urls = Self.extractFileURLs(from: sender.draggingPasteboard)
        guard !urls.isEmpty else { return [] }
        isDropTargeted = true
        needsDisplay = true
        return .copy
    }

    public override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        isDropTargeted ? .copy : []
    }

    public override func draggingExited(_ sender: NSDraggingInfo?) {
        if isDropTargeted {
            isDropTargeted = false
            needsDisplay = true
        }
    }

    public override func draggingEnded(_ sender: NSDraggingInfo) {
        if isDropTargeted {
            isDropTargeted = false
            needsDisplay = true
        }
    }

    public override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        isDropTargeted = false
        needsDisplay = true
        let urls = Self.extractFileURLs(from: sender.draggingPasteboard)
        guard !urls.isEmpty else { return false }
        onDropFiles?(urls)
        return true
    }

    public static func extractFileURLs(from pasteboard: NSPasteboard) -> [URL] {
        let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        guard let objects = pasteboard.readObjects(forClasses: [NSURL.self], options: options) as? [URL] else {
            return []
        }
        return objects.filter(\.isFileURL)
    }
}

// MARK: - SwiftUI Bridge

/// Self-contained SwiftUI wrapper around `GhosttyTerminalNSView` with pure closure callbacks.
public struct GhosttyTerminalRepresentable: NSViewRepresentable {
    public let session: GhosttyTerminalSession
    public var font: NSFont
    public var palette: GhosttyTerminalPalette
    public var optionAsAlt: GhosttyOptionAsAlt
    public var isFocused: Bool
    public var onSendBytes: ((Data, Bool) -> Void)?
    public var onResize: ((UInt16, UInt16) -> Void)?
    public var onFocusChange: ((Bool) -> Void)?
    public var onDropFiles: (([URL]) -> Void)?

    public init(
        session: GhosttyTerminalSession,
        font: NSFont = .monospacedSystemFont(ofSize: 13, weight: .regular),
        palette: GhosttyTerminalPalette = .dark,
        optionAsAlt: GhosttyOptionAsAlt = GHOSTTY_OPTION_AS_ALT_LEFT,
        isFocused: Bool = false,
        onSendBytes: ((Data, Bool) -> Void)? = nil,
        onResize: ((UInt16, UInt16) -> Void)? = nil,
        onFocusChange: ((Bool) -> Void)? = nil,
        onDropFiles: (([URL]) -> Void)? = nil
    ) {
        self.session = session
        self.font = font
        self.palette = palette
        self.optionAsAlt = optionAsAlt
        self.isFocused = isFocused
        self.onSendBytes = onSendBytes
        self.onResize = onResize
        self.onFocusChange = onFocusChange
        self.onDropFiles = onDropFiles
    }

    public final class Coordinator {
        var wasFocused: Bool = false
        var pendingFocusRequest: Bool = false
    }

    public func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    public func makeNSView(context: Context) -> GhosttyTerminalNSView {
        let view = GhosttyTerminalNSView(
            session: session,
            font: font,
            palette: palette
        )
        view.optionAsAlt = optionAsAlt
        view.onSendBytes = onSendBytes
        view.onResize = onResize
        view.onFocusChange = onFocusChange
        view.onDropFiles = onDropFiles
        return view
    }

    public func updateNSView(_ nsView: GhosttyTerminalNSView, context: Context) {
        if nsView.session !== session {
            nsView.session = session
        }
        if nsView.terminalFont != font {
            nsView.terminalFont = font
        }
        if nsView.palette != palette {
            nsView.palette = palette
        }
        nsView.optionAsAlt = optionAsAlt
        nsView.onSendBytes = onSendBytes
        nsView.onResize = onResize
        nsView.onFocusChange = onFocusChange
        nsView.onDropFiles = onDropFiles

        // Gate first-responder acquisition strictly on `isFocused` false -> true transitions
        // (preserving a one-shot pending request if `nsView.window` wasn't attached on that tick)
        // so unrelated SwiftUI updates never steal focus from text fields, sheets, or menus.
        let becameFocused = isFocused && !context.coordinator.wasFocused
        context.coordinator.wasFocused = isFocused
        if !isFocused {
            context.coordinator.pendingFocusRequest = false
        } else if becameFocused {
            context.coordinator.pendingFocusRequest = true
        }

        if context.coordinator.pendingFocusRequest, let window = nsView.window {
            context.coordinator.pendingFocusRequest = false
            if window.firstResponder !== nsView {
                window.makeFirstResponder(nsView)
            }
        }
    }
}
