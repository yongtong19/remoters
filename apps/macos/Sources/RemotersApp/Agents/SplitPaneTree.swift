import AppKit
import CoreGraphics
import Foundation
import SwiftUI

// MARK: - Pure Value-Type Binary-Tree Split Layout Model

public typealias PaneID = UUID

/// Split orientation:
/// - `.horizontal`: children laid out side-by-side (left | right), separated by a vertical draggable divider.
/// - `.vertical`: children laid out stacked (top / bottom), separated by a horizontal draggable divider.
public enum SplitAxis: String, Codable, Equatable, Hashable, Sendable {
    case horizontal
    case vertical
}

/// Spatial focus navigation directions across arbitrary nested binary split trees.
public enum FocusDirection: String, Codable, Equatable, Hashable, Sendable {
    case left
    case right
    case up
    case down
}

/// Content hosted inside a single leaf pane of the Agents Console.
public enum PaneContent: Codable, Equatable, Hashable, Sendable {
    case agentTerminal(machineId: String, terminalAddress: String)
    case remoteDesktop(deviceId: String, sessionId: UInt64?)
    case empty

    public var isTerminal: Bool {
        if case .agentTerminal = self { return true }
        return false
    }

    public var isRemoteDesktop: Bool {
        if case .remoteDesktop = self { return true }
        return false
    }

    public var isEmpty: Bool {
        if case .empty = self { return true }
        return false
    }
}

/// Pure value-type binary tree representing arbitrarily nested horizontal & vertical splits (Ghostty / tmux style).
public indirect enum SplitNode: Codable, Equatable, Hashable, Sendable {
    case leaf(id: PaneID, content: PaneContent)
    case split(id: UUID, axis: SplitAxis, ratio: CGFloat, first: SplitNode, second: SplitNode)

    public static let minRatio: CGFloat = 0.15
    public static let maxRatio: CGFloat = 0.85

    public static func clampRatio(_ ratio: CGFloat) -> CGFloat {
        guard ratio.isFinite else { return 0.5 }
        return min(max(ratio, minRatio), maxRatio)
    }

    /// All leaf panes in deterministic visual order (first subtree before second subtree).
    public func allLeaves() -> [(id: PaneID, content: PaneContent)] {
        switch self {
        case .leaf(let id, let content):
            return [(id: id, content: content)]
        case .split(_, _, _, let first, let second):
            return first.allLeaves() + second.allLeaves()
        }
    }

    public func containsPane(id targetId: PaneID) -> Bool {
        switch self {
        case .leaf(let id, _):
            return id == targetId
        case .split(_, _, _, let first, let second):
            return first.containsPane(id: targetId) || second.containsPane(id: targetId)
        }
    }

    public func content(for paneId: PaneID) -> PaneContent? {
        switch self {
        case .leaf(let id, let content):
            return id == paneId ? content : nil
        case .split(_, _, _, let first, let second):
            return first.content(for: paneId) ?? second.content(for: paneId)
        }
    }

    public func containsTerminal(machineId: String, address: String) -> Bool {
        paneId(forTerminalMachineId: machineId, address: address) != nil
    }

    public func paneId(forTerminalMachineId machineId: String, address: String) -> PaneID? {
        switch self {
        case .leaf(let id, let content):
            if case .agentTerminal(let mId, let addr) = content, mId == machineId, addr == address {
                return id
            }
            return nil
        case .split(_, _, _, let first, let second):
            return first.paneId(forTerminalMachineId: machineId, address: address)
                ?? second.paneId(forTerminalMachineId: machineId, address: address)
        }
    }

    public func paneId(forRemoteDesktopDeviceId deviceId: String) -> PaneID? {
        switch self {
        case .leaf(let id, let content):
            if case .remoteDesktop(let devId, _) = content, devId == deviceId {
                return id
            }
            return nil
        case .split(_, _, _, let first, let second):
            return first.paneId(forRemoteDesktopDeviceId: deviceId)
                ?? second.paneId(forRemoteDesktopDeviceId: deviceId)
        }
    }

    /// Splits the leaf with `targetId` along `axis`, placing the new leaf in the `second` branch.
    public func splitting(
        paneId targetId: PaneID,
        axis: SplitAxis,
        newPaneId: PaneID,
        newContent: PaneContent,
        splitId: UUID = UUID(),
        ratio: CGFloat = 0.5
    ) -> (node: SplitNode, didSplit: Bool) {
        switch self {
        case .leaf(let id, let content):
            if id == targetId {
                let splitNode = SplitNode.split(
                    id: splitId,
                    axis: axis,
                    ratio: Self.clampRatio(ratio),
                    first: .leaf(id: id, content: content),
                    second: .leaf(id: newPaneId, content: newContent)
                )
                return (splitNode, true)
            }
            return (self, false)

        case .split(let id, let existingAxis, let existingRatio, let first, let second):
            let left = first.splitting(
                paneId: targetId,
                axis: axis,
                newPaneId: newPaneId,
                newContent: newContent,
                splitId: splitId,
                ratio: ratio
            )
            if left.didSplit {
                return (.split(id: id, axis: existingAxis, ratio: existingRatio, first: left.node, second: second), true)
            }
            let right = second.splitting(
                paneId: targetId,
                axis: axis,
                newPaneId: newPaneId,
                newContent: newContent,
                splitId: splitId,
                ratio: ratio
            )
            if right.didSplit {
                return (.split(id: id, axis: existingAxis, ratio: existingRatio, first: first, second: right.node), true)
            }
            return (self, false)
        }
    }

    /// Removes `targetId`, collapsing its parent split cleanly into the surviving sibling so
    /// no degenerate single-child split can ever exist. Returns `nil` if the root leaf itself was closed.
    public func removing(paneId targetId: PaneID) -> (node: SplitNode?, removed: Bool) {
        switch self {
        case .leaf(let id, _):
            if id == targetId {
                return (nil, true)
            }
            return (self, false)

        case .split(let id, let axis, let ratio, let first, let second):
            let leftRes = first.removing(paneId: targetId)
            if leftRes.removed {
                if let remainingFirst = leftRes.node {
                    return (.split(id: id, axis: axis, ratio: ratio, first: remainingFirst, second: second), true)
                }
                // Collapse parent split cleanly up to surviving sibling
                return (second, true)
            }
            let rightRes = second.removing(paneId: targetId)
            if rightRes.removed {
                if let remainingSecond = rightRes.node {
                    return (.split(id: id, axis: axis, ratio: ratio, first: first, second: remainingSecond), true)
                }
                return (first, true)
            }
            return (self, false)
        }
    }

    /// Updates a split node's ratio, strictly clamped to `0.15...0.85`.
    public func updatingRatio(splitId targetSplitId: UUID, ratio: CGFloat) -> SplitNode {
        switch self {
        case .leaf:
            return self
        case .split(let id, let axis, let existingRatio, let first, let second):
            if id == targetSplitId {
                return .split(id: id, axis: axis, ratio: Self.clampRatio(ratio), first: first, second: second)
            }
            return .split(
                id: id,
                axis: axis,
                ratio: existingRatio,
                first: first.updatingRatio(splitId: targetSplitId, ratio: ratio),
                second: second.updatingRatio(splitId: targetSplitId, ratio: ratio)
            )
        }
    }

    /// Replaces the `PaneContent` inside a specific leaf pane.
    public func replacingContent(paneId targetId: PaneID, content newContent: PaneContent) -> SplitNode {
        switch self {
        case .leaf(let id, let existing):
            return id == targetId ? .leaf(id: id, content: newContent) : .leaf(id: id, content: existing)
        case .split(let id, let axis, let ratio, let first, let second):
            return .split(
                id: id,
                axis: axis,
                ratio: ratio,
                first: first.replacingContent(paneId: targetId, content: newContent),
                second: second.replacingContent(paneId: targetId, content: newContent)
            )
        }
    }

    /// Computes normalized leaf bounding boxes within `bounds` (default `0...1 x 0...1`) for spatial navigation.
    public func leafRects(in bounds: CGRect = CGRect(x: 0, y: 0, width: 1, height: 1)) -> [(id: PaneID, rect: CGRect)] {
        switch self {
        case .leaf(let id, _):
            return [(id: id, rect: bounds)]
        case .split(_, let axis, let rawRatio, let first, let second):
            let ratio = Self.clampRatio(rawRatio)
            let firstRect: CGRect
            let secondRect: CGRect
            switch axis {
            case .horizontal:
                let w1 = bounds.width * ratio
                firstRect = CGRect(x: bounds.minX, y: bounds.minY, width: w1, height: bounds.height)
                secondRect = CGRect(x: bounds.minX + w1, y: bounds.minY, width: bounds.width - w1, height: bounds.height)
            case .vertical:
                let h1 = bounds.height * ratio
                firstRect = CGRect(x: bounds.minX, y: bounds.minY, width: bounds.width, height: h1)
                secondRect = CGRect(x: bounds.minX, y: bounds.minY + h1, width: bounds.width, height: bounds.height - h1)
            }
            return first.leafRects(in: firstRect) + second.leafRects(in: secondRect)
        }
    }
}

// MARK: - SplitPaneLayout State Container

/// Value-type split layout combining the binary split tree with focus tracking and navigation.
public struct SplitPaneLayout: Codable, Equatable, Hashable, Sendable {
    public var root: SplitNode?
    public var focusedPaneId: PaneID?

    public init(root: SplitNode? = nil, focusedPaneId: PaneID? = nil) {
        self.root = root
        if let focusedPaneId, root?.containsPane(id: focusedPaneId) == true {
            self.focusedPaneId = focusedPaneId
        } else {
            self.focusedPaneId = root?.allLeaves().first?.id
        }
    }

    public var isEmpty: Bool {
        root == nil
    }

    public func allLeaves() -> [(id: PaneID, content: PaneContent)] {
        root?.allLeaves() ?? []
    }

    public func containsTerminal(machineId: String, address: String) -> Bool {
        root?.containsTerminal(machineId: machineId, address: address) ?? false
    }

    public func paneId(forTerminalMachineId machineId: String, address: String) -> PaneID? {
        root?.paneId(forTerminalMachineId: machineId, address: address)
    }

    public func paneId(forRemoteDesktopDeviceId deviceId: String) -> PaneID? {
        root?.paneId(forRemoteDesktopDeviceId: deviceId)
    }

    public func content(for paneId: PaneID) -> PaneContent? {
        root?.content(for: paneId)
    }

    /// Splits the currently focused pane (or creates the root leaf if layout is empty).
    @discardableResult
    public mutating func splitFocused(axis: SplitAxis, newContent: PaneContent) -> PaneID {
        let newId = PaneID()
        guard let currentRoot = root else {
            root = .leaf(id: newId, content: newContent)
            focusedPaneId = newId
            return newId
        }
        let targetId = focusedPaneId.flatMap { currentRoot.containsPane(id: $0) ? $0 : nil }
            ?? currentRoot.allLeaves().first?.id
        guard let targetId else {
            root = .leaf(id: newId, content: newContent)
            focusedPaneId = newId
            return newId
        }
        let result = currentRoot.splitting(
            paneId: targetId,
            axis: axis,
            newPaneId: newId,
            newContent: newContent
        )
        root = result.node
        focusedPaneId = newId
        return newId
    }

    /// Splits a specific pane by `id` along `axis` and focuses the newly created pane.
    @discardableResult
    public mutating func splitPane(id targetId: PaneID, axis: SplitAxis, newContent: PaneContent) -> PaneID? {
        guard let currentRoot = root else { return nil }
        let newId = PaneID()
        let result = currentRoot.splitting(
            paneId: targetId,
            axis: axis,
            newPaneId: newId,
            newContent: newContent
        )
        guard result.didSplit else { return nil }
        root = result.node
        focusedPaneId = newId
        return newId
    }

    /// Closes `id`, collapsing its sibling cleanly upward and transferring focus if needed.
    public mutating func closePane(id targetId: PaneID) {
        guard let currentRoot = root else { return }
        let leavesBefore = currentRoot.allLeaves()
        let closedIndex = leavesBefore.firstIndex { $0.id == targetId }

        let result = currentRoot.removing(paneId: targetId)
        guard result.removed else { return }

        root = result.node
        guard let nextRoot = result.node else {
            focusedPaneId = nil
            return
        }
        if focusedPaneId == targetId || focusedPaneId.map({ !nextRoot.containsPane(id: $0) }) == true {
            let remaining = nextRoot.allLeaves()
            if remaining.isEmpty {
                focusedPaneId = nil
            } else if let idx = closedIndex {
                let targetIdx = min(idx, remaining.count - 1)
                focusedPaneId = remaining[targetIdx].id
            } else {
                focusedPaneId = remaining.first?.id
            }
        }
    }

    /// Updates a split divider's ratio, clamped to `0.15...0.85`.
    public mutating func updateRatio(splitId: UUID, ratio: CGFloat) {
        guard let currentRoot = root else { return }
        root = currentRoot.updatingRatio(splitId: splitId, ratio: ratio)
    }

    /// Replaces the content of a specific leaf pane.
    public mutating func replaceContent(paneId: PaneID, content: PaneContent) {
        guard let currentRoot = root else { return }
        root = currentRoot.replacingContent(paneId: paneId, content: content)
    }

    /// Focuses an existing pane displaying `content`, or opens it in the active pane (or creates root if empty).
    @discardableResult
    public mutating func focusOrOpen(content: PaneContent) -> PaneID {
        switch content {
        case .agentTerminal(let machineId, let address):
            if let existing = paneId(forTerminalMachineId: machineId, address: address) {
                focusedPaneId = existing
                return existing
            }
        case .remoteDesktop(let deviceId, _):
            if let existing = paneId(forRemoteDesktopDeviceId: deviceId) {
                focusedPaneId = existing
                return existing
            }
        case .empty:
            break
        }

        guard let currentRoot = root else {
            let newId = PaneID()
            root = .leaf(id: newId, content: content)
            focusedPaneId = newId
            return newId
        }

        if let focused = focusedPaneId, currentRoot.containsPane(id: focused) {
            root = currentRoot.replacingContent(paneId: focused, content: content)
            return focused
        }
        if let first = currentRoot.allLeaves().first {
            root = currentRoot.replacingContent(paneId: first.id, content: content)
            focusedPaneId = first.id
            return first.id
        }
        let newId = PaneID()
        root = .leaf(id: newId, content: content)
        focusedPaneId = newId
        return newId
    }

    /// Moves focus to the next leaf pane in visual reading order (wrapping around).
    public mutating func focusNext() {
        let leaves = allLeaves()
        guard !leaves.isEmpty else {
            focusedPaneId = nil
            return
        }
        guard let current = focusedPaneId,
              let idx = leaves.firstIndex(where: { $0.id == current }) else {
            focusedPaneId = leaves[0].id
            return
        }
        focusedPaneId = leaves[(idx + 1) % leaves.count].id
    }

    /// Moves focus to the previous leaf pane in visual reading order (wrapping around).
    public mutating func focusPrevious() {
        let leaves = allLeaves()
        guard !leaves.isEmpty else {
            focusedPaneId = nil
            return
        }
        guard let current = focusedPaneId,
              let idx = leaves.firstIndex(where: { $0.id == current }) else {
            focusedPaneId = leaves[leaves.count - 1].id
            return
        }
        focusedPaneId = leaves[(idx - 1 + leaves.count) % leaves.count].id
    }

    /// Spatial focus navigation across arbitrary nested split trees using normalized leaf geometry.
    public mutating func focusDirection(_ direction: FocusDirection) {
        guard let currentRoot = root else {
            focusedPaneId = nil
            return
        }
        let rects = currentRoot.leafRects()
        guard !rects.isEmpty else { return }

        guard let currentId = focusedPaneId,
              let currentRect = rects.first(where: { $0.id == currentId })?.rect else {
            focusedPaneId = rects[0].id
            return
        }

        let eps: CGFloat = 1e-4
        let currentCenter = CGPoint(x: currentRect.midX, y: currentRect.midY)

        var bestId: PaneID?
        var bestScore: (primaryGap: CGFloat, hasOverlap: Int, centerDistance: CGFloat)?

        for candidate in rects where candidate.id != currentId {
            let r = candidate.rect
            let primaryGap: CGFloat
            let perpOverlap: CGFloat

            switch direction {
            case .left:
                guard r.maxX <= currentRect.minX + eps else { continue }
                primaryGap = max(0, currentRect.minX - r.maxX)
                perpOverlap = max(0, min(currentRect.maxY, r.maxY) - max(currentRect.minY, r.minY))
            case .right:
                guard r.minX >= currentRect.maxX - eps else { continue }
                primaryGap = max(0, r.minX - currentRect.maxX)
                perpOverlap = max(0, min(currentRect.maxY, r.maxY) - max(currentRect.minY, r.minY))
            case .up:
                guard r.maxY <= currentRect.minY + eps else { continue }
                primaryGap = max(0, currentRect.minY - r.maxY)
                perpOverlap = max(0, min(currentRect.maxX, r.maxX) - max(currentRect.minX, r.minX))
            case .down:
                guard r.minY >= currentRect.maxY - eps else { continue }
                primaryGap = max(0, r.minY - currentRect.maxY)
                perpOverlap = max(0, min(currentRect.maxX, r.maxX) - max(currentRect.minX, r.minX))
            }

            let dx = r.midX - currentCenter.x
            let dy = r.midY - currentCenter.y
            let centerDist = hypot(dx, dy)
            let overlapRank = perpOverlap > eps ? 0 : 1
            let score = (primaryGap: primaryGap, hasOverlap: overlapRank, centerDistance: centerDist)

            if let existing = bestScore {
                let isBetter: Bool
                if score.hasOverlap != existing.hasOverlap {
                    isBetter = score.hasOverlap < existing.hasOverlap
                } else if abs(score.primaryGap - existing.primaryGap) > eps {
                    isBetter = score.primaryGap < existing.primaryGap
                } else {
                    isBetter = score.centerDistance < existing.centerDistance
                }
                if isBetter {
                    bestScore = score
                    bestId = candidate.id
                }
            } else {
                bestScore = score
                bestId = candidate.id
            }
        }

        if let bestId {
            focusedPaneId = bestId
        }
    }
}

// MARK: - Fixture Split Layout Helper

public extension AgentFixtures {
    /// Sample 3-pane workspace: left blocked local Claude terminal, right-top Render Rig working terminal,
    /// right-bottom Win11 remote desktop pane.
    static func sampleSplitLayout() -> SplitPaneLayout {
        let leftId = PaneID()
        let topRightId = PaneID()
        let bottomRightId = PaneID()

        let rightBranch = SplitNode.split(
            id: UUID(),
            axis: .vertical,
            ratio: 0.56,
            first: .leaf(
                id: topRightId,
                content: .agentTerminal(machineId: "dev-render-03", terminalAddress: "t-linux-cargo")
            ),
            second: .leaf(
                id: bottomRightId,
                content: .remoteDesktop(deviceId: "dev-win11-02", sessionId: nil)
            )
        )

        let root = SplitNode.split(
            id: UUID(),
            axis: .horizontal,
            ratio: 0.52,
            first: .leaf(
                id: leftId,
                content: .agentTerminal(machineId: "local", terminalAddress: "t-local-claude")
            ),
            second: rightBranch
        )

        return SplitPaneLayout(root: root, focusedPaneId: leftId)
    }
}

// MARK: - Pane Header Descriptor

/// Presentation metadata for a pane's compact header bar.
public struct SplitPaneHeaderDescriptor: Equatable, Sendable {
    public var machineLabel: String
    public var title: String
    public var subtitle: String?
    public var workState: AgentWorkState?
    public var isDesktop: Bool
    public var canSwitchToDesktop: Bool
    public var canInterrupt: Bool

    public init(
        machineLabel: String,
        title: String,
        subtitle: String? = nil,
        workState: AgentWorkState? = nil,
        isDesktop: Bool = false,
        canSwitchToDesktop: Bool = false,
        canInterrupt: Bool = false
    ) {
        self.machineLabel = machineLabel
        self.title = title
        self.subtitle = subtitle
        self.workState = workState
        self.isDesktop = isDesktop
        self.canSwitchToDesktop = canSwitchToDesktop
        self.canInterrupt = canInterrupt
    }
}

// MARK: - Leak-Free Split Divider Resize Cursor Coordinator

@MainActor
public final class SplitDividerCursorCoordinator {
    public static let shared = SplitDividerCursorCoordinator()

    private var activeHorizontalTokens: Set<UUID> = []
    private var activeVerticalTokens: Set<UUID> = []
    private var currentPushedAxis: SplitAxis?

    private init() {}

    public func setActive(_ active: Bool, axis: SplitAxis, token: UUID) {
        switch axis {
        case .horizontal:
            if active { activeHorizontalTokens.insert(token) } else { activeHorizontalTokens.remove(token) }
        case .vertical:
            if active { activeVerticalTokens.insert(token) } else { activeVerticalTokens.remove(token) }
        }
        reconcileCursor()
    }

    private func reconcileCursor() {
        let desiredAxis: SplitAxis?
        if !activeHorizontalTokens.isEmpty {
            desiredAxis = .horizontal
        } else if !activeVerticalTokens.isEmpty {
            desiredAxis = .vertical
        } else {
            desiredAxis = nil
        }

        if desiredAxis == currentPushedAxis {
            return
        }
        if currentPushedAxis != nil {
            NSCursor.pop()
            currentPushedAxis = nil
        }
        if let desiredAxis {
            let cursor: NSCursor = desiredAxis == .horizontal ? .resizeLeftRight : .resizeUpDown
            cursor.push()
            currentPushedAxis = desiredAxis
        }
    }
}

// MARK: - SwiftUI Recursive Split Pane Container View

/// Recursive Ghostty/tmux-style binary-tree split pane container with smooth 5pt draggable dividers,
/// active-pane accent ring, compact pane header bars, and generic content builders.
public struct SplitPaneContainerView<TerminalContent: View, DesktopContent: View, EmptyContent: View>: View {
    @Binding public var layout: SplitPaneLayout
    public let palette: AppPalette
    public let isChinese: Bool
    public let headerDescriptor: (PaneID, PaneContent) -> SplitPaneHeaderDescriptor
    public let onSplitPane: (PaneID, SplitAxis) -> Void
    public let onClosePane: (PaneID) -> Void
    public let onSwitchToDesktop: ((PaneID, PaneContent) -> Void)?
    public let onInterruptPane: ((PaneID, PaneContent) -> Void)?
    private let terminalContent: (PaneID, String, String, Bool) -> TerminalContent
    private let desktopContent: (PaneID, String, UInt64?, Bool) -> DesktopContent
    private let emptyContent: (PaneID, Bool) -> EmptyContent

    public init(
        layout: Binding<SplitPaneLayout>,
        palette: AppPalette,
        isChinese: Bool = false,
        headerDescriptor: @escaping (PaneID, PaneContent) -> SplitPaneHeaderDescriptor,
        onSplitPane: @escaping (PaneID, SplitAxis) -> Void,
        onClosePane: @escaping (PaneID) -> Void,
        onSwitchToDesktop: ((PaneID, PaneContent) -> Void)? = nil,
        onInterruptPane: ((PaneID, PaneContent) -> Void)? = nil,
        @ViewBuilder terminalContent: @escaping (PaneID, String, String, Bool) -> TerminalContent,
        @ViewBuilder desktopContent: @escaping (PaneID, String, UInt64?, Bool) -> DesktopContent,
        @ViewBuilder emptyContent: @escaping (PaneID, Bool) -> EmptyContent
    ) {
        self._layout = layout
        self.palette = palette
        self.isChinese = isChinese
        self.headerDescriptor = headerDescriptor
        self.onSplitPane = onSplitPane
        self.onClosePane = onClosePane
        self.onSwitchToDesktop = onSwitchToDesktop
        self.onInterruptPane = onInterruptPane
        self.terminalContent = terminalContent
        self.desktopContent = desktopContent
        self.emptyContent = emptyContent
    }

    public var body: some View {
        if let root = layout.root {
            SplitNodeRendererView(
                node: root,
                layout: $layout,
                palette: palette,
                isChinese: isChinese,
                headerDescriptor: headerDescriptor,
                onSplitPane: onSplitPane,
                onClosePane: onClosePane,
                onSwitchToDesktop: onSwitchToDesktop,
                onInterruptPane: onInterruptPane,
                terminalContent: terminalContent,
                desktopContent: desktopContent,
                emptyContent: emptyContent
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            Color.clear
        }
    }
}

private struct SplitNodeRendererView<TerminalContent: View, DesktopContent: View, EmptyContent: View>: View {
    let node: SplitNode
    @Binding var layout: SplitPaneLayout
    let palette: AppPalette
    let isChinese: Bool
    let headerDescriptor: (PaneID, PaneContent) -> SplitPaneHeaderDescriptor
    let onSplitPane: (PaneID, SplitAxis) -> Void
    let onClosePane: (PaneID) -> Void
    let onSwitchToDesktop: ((PaneID, PaneContent) -> Void)?
    let onInterruptPane: ((PaneID, PaneContent) -> Void)?
    let terminalContent: (PaneID, String, String, Bool) -> TerminalContent
    let desktopContent: (PaneID, String, UInt64?, Bool) -> DesktopContent
    let emptyContent: (PaneID, Bool) -> EmptyContent

    private let dividerHitSize: CGFloat = 5

    var body: some View {
        switch node {
        case .leaf(let paneId, let content):
            SplitLeafPaneView(
                paneId: paneId,
                content: content,
                isFocused: layout.focusedPaneId == paneId,
                palette: palette,
                isChinese: isChinese,
                header: headerDescriptor(paneId, content),
                onFocus: {
                    if layout.focusedPaneId != paneId {
                        layout.focusedPaneId = paneId
                    }
                },
                onSplit: { axis in onSplitPane(paneId, axis) },
                onClose: { onClosePane(paneId) },
                onSwitchToDesktop: onSwitchToDesktop.map { cb in { cb(paneId, content) } },
                onInterrupt: onInterruptPane.map { cb in { cb(paneId, content) } },
                terminalContent: terminalContent,
                desktopContent: desktopContent,
                emptyContent: emptyContent
            )

        case .split(let splitId, let axis, let rawRatio, let first, let second):
            let ratio = SplitNode.clampRatio(rawRatio)
            let spaceName = "split-\(splitId.uuidString)"

            GeometryReader { geo in
                let totalWidth = max(geo.size.width, 1)
                let totalHeight = max(geo.size.height, 1)

                if axis == .horizontal {
                    let usableWidth = max(totalWidth - dividerHitSize, 2)
                    let firstWidth = max(usableWidth * ratio, 1)
                    let secondWidth = max(usableWidth - firstWidth, 1)

                    HStack(spacing: 0) {
                        SplitNodeRendererView(
                            node: first,
                            layout: $layout,
                            palette: palette,
                            isChinese: isChinese,
                            headerDescriptor: headerDescriptor,
                            onSplitPane: onSplitPane,
                            onClosePane: onClosePane,
                            onSwitchToDesktop: onSwitchToDesktop,
                            onInterruptPane: onInterruptPane,
                            terminalContent: terminalContent,
                            desktopContent: desktopContent,
                            emptyContent: emptyContent
                        )
                        .frame(width: firstWidth, height: totalHeight)

                        SplitDividerHandle(
                            axis: .horizontal,
                            hitSize: dividerHitSize,
                            palette: palette,
                            coordinateSpaceName: spaceName,
                            onDragLocation: { location in
                                let nextRatio = location.x / totalWidth
                                layout.updateRatio(splitId: splitId, ratio: nextRatio)
                            },
                            onResetRatio: {
                                layout.updateRatio(splitId: splitId, ratio: 0.5)
                            }
                        )
                        .frame(width: dividerHitSize, height: totalHeight)

                        SplitNodeRendererView(
                            node: second,
                            layout: $layout,
                            palette: palette,
                            isChinese: isChinese,
                            headerDescriptor: headerDescriptor,
                            onSplitPane: onSplitPane,
                            onClosePane: onClosePane,
                            onSwitchToDesktop: onSwitchToDesktop,
                            onInterruptPane: onInterruptPane,
                            terminalContent: terminalContent,
                            desktopContent: desktopContent,
                            emptyContent: emptyContent
                        )
                        .frame(width: secondWidth, height: totalHeight)
                    }
                    .coordinateSpace(name: spaceName)
                } else {
                    let usableHeight = max(totalHeight - dividerHitSize, 2)
                    let firstHeight = max(usableHeight * ratio, 1)
                    let secondHeight = max(usableHeight - firstHeight, 1)

                    VStack(spacing: 0) {
                        SplitNodeRendererView(
                            node: first,
                            layout: $layout,
                            palette: palette,
                            isChinese: isChinese,
                            headerDescriptor: headerDescriptor,
                            onSplitPane: onSplitPane,
                            onClosePane: onClosePane,
                            onSwitchToDesktop: onSwitchToDesktop,
                            onInterruptPane: onInterruptPane,
                            terminalContent: terminalContent,
                            desktopContent: desktopContent,
                            emptyContent: emptyContent
                        )
                        .frame(width: totalWidth, height: firstHeight)

                        SplitDividerHandle(
                            axis: .vertical,
                            hitSize: dividerHitSize,
                            palette: palette,
                            coordinateSpaceName: spaceName,
                            onDragLocation: { location in
                                let nextRatio = location.y / totalHeight
                                layout.updateRatio(splitId: splitId, ratio: nextRatio)
                            },
                            onResetRatio: {
                                layout.updateRatio(splitId: splitId, ratio: 0.5)
                            }
                        )
                        .frame(width: totalWidth, height: dividerHitSize)

                        SplitNodeRendererView(
                            node: second,
                            layout: $layout,
                            palette: palette,
                            isChinese: isChinese,
                            headerDescriptor: headerDescriptor,
                            onSplitPane: onSplitPane,
                            onClosePane: onClosePane,
                            onSwitchToDesktop: onSwitchToDesktop,
                            onInterruptPane: onInterruptPane,
                            terminalContent: terminalContent,
                            desktopContent: desktopContent,
                            emptyContent: emptyContent
                        )
                        .frame(width: totalWidth, height: secondHeight)
                    }
                    .coordinateSpace(name: spaceName)
                }
            }
        }
    }
}

private struct SplitDividerHandle: View {
    let axis: SplitAxis
    let hitSize: CGFloat
    let palette: AppPalette
    let coordinateSpaceName: String
    let onDragLocation: (CGPoint) -> Void
    let onResetRatio: () -> Void

    @State private var isHovered = false
    @State private var isDragging = false
    @State private var cursorToken = UUID()

    var body: some View {
        let highlighted = isHovered || isDragging
        let lineThickness: CGFloat = highlighted ? 2 : 1
        let lineColor = highlighted ? palette.accent.opacity(0.85) : palette.border

        ZStack {
            Color.clear
            if axis == .horizontal {
                Rectangle()
                    .fill(lineColor)
                    .frame(width: lineThickness)
            } else {
                Rectangle()
                    .fill(lineColor)
                    .frame(height: lineThickness)
            }
        }
        .contentShape(Rectangle())
        .onHover { hovering in
            isHovered = hovering
            SplitDividerCursorCoordinator.shared.setActive(hovering || isDragging, axis: axis, token: cursorToken)
        }
        .gesture(
            DragGesture(minimumDistance: 0, coordinateSpace: .named(coordinateSpaceName))
                .onChanged { value in
                    if !isDragging {
                        isDragging = true
                        SplitDividerCursorCoordinator.shared.setActive(true, axis: axis, token: cursorToken)
                    }
                    onDragLocation(value.location)
                }
                .onEnded { _ in
                    isDragging = false
                    SplitDividerCursorCoordinator.shared.setActive(isHovered, axis: axis, token: cursorToken)
                }
        )
        .onTapGesture(count: 2) {
            onResetRatio()
        }
        .onDisappear {
            isHovered = false
            isDragging = false
            SplitDividerCursorCoordinator.shared.setActive(false, axis: axis, token: cursorToken)
        }
        .animation(.easeOut(duration: 0.12), value: highlighted)
    }
}

private struct SplitLeafPaneView<TerminalContent: View, DesktopContent: View, EmptyContent: View>: View {
    let paneId: PaneID
    let content: PaneContent
    let isFocused: Bool
    let palette: AppPalette
    let isChinese: Bool
    let header: SplitPaneHeaderDescriptor
    let onFocus: () -> Void
    let onSplit: (SplitAxis) -> Void
    let onClose: () -> Void
    let onSwitchToDesktop: (() -> Void)?
    let onInterrupt: (() -> Void)?
    let terminalContent: (PaneID, String, String, Bool) -> TerminalContent
    let desktopContent: (PaneID, String, UInt64?, Bool) -> DesktopContent
    let emptyContent: (PaneID, Bool) -> EmptyContent

    var body: some View {
        let p = palette
        VStack(spacing: 0) {
            paneHeaderBar(p: p)
            Divider().overlay(p.border)

            ZStack {
                switch content {
                case .agentTerminal(let machineId, let address):
                    terminalContent(paneId, machineId, address, isFocused)
                case .remoteDesktop(let deviceId, let sessionId):
                    desktopContent(paneId, deviceId, sessionId, isFocused)
                case .empty:
                    emptyContent(paneId, isFocused)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .clipped()
        }
        .background(p.canvas)
        .overlay(
            RoundedRectangle(cornerRadius: 0)
                .strokeBorder(isFocused ? p.accent.opacity(0.68) : Color.clear, lineWidth: 1.5)
                .allowsHitTesting(false)
        )
        .contentShape(Rectangle())
        .simultaneousGesture(
            TapGesture().onEnded {
                onFocus()
            }
        )
    }

    private func paneHeaderBar(p: AppPalette) -> some View {
        HStack(spacing: 6) {
            // Focus indicator bar + status dot
            if let state = header.workState {
                AgentWorkStateDot(state: state, palette: p, size: 7)
            } else {
                Image(systemName: header.isDesktop ? "display" : "terminal")
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(header.isDesktop ? p.accent : p.subtle)
            }

            // Machine pill
            Text(header.machineLabel)
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(isFocused ? p.ink : p.muted)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(
                    (isFocused ? p.surfaceActive : p.surface),
                    in: RoundedRectangle(cornerRadius: 4, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 4, style: .continuous)
                        .stroke(p.border, lineWidth: 0.75)
                )
                .lineLimit(1)

            // Pane title
            Text(header.title)
                .font(.system(size: 11.5, weight: isFocused ? .semibold : .medium))
                .foregroundStyle(isFocused ? p.ink : p.muted)
                .lineLimit(1)
                .truncationMode(.middle)

            if let state = header.workState, state.needsAttention {
                Text(state.label(isChinese: isChinese))
                    .font(.system(size: 9.5, weight: .semibold))
                    .foregroundStyle(state == .blocked ? p.amber : p.danger)
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1.5)
                    .background(
                        (state == .blocked ? p.amberBg : p.dangerBg),
                        in: Capsule()
                    )
                    .overlay(
                        Capsule().stroke(state == .blocked ? p.amberBorder : p.dangerBorder, lineWidth: 0.75)
                    )
            }

            Spacer(minLength: 4)

            // Action buttons
            HStack(spacing: 2) {
                paneIconButton(
                    systemImage: "rectangle.split.2x1",
                    help: isChinese ? "左右分屏" : "Split Right",
                    p: p
                ) {
                    onSplit(.horizontal)
                }

                paneIconButton(
                    systemImage: "rectangle.split.1x2",
                    help: isChinese ? "上下分屏" : "Split Down",
                    p: p
                ) {
                    onSplit(.vertical)
                }

                if header.canSwitchToDesktop, let onSwitchToDesktop {
                    paneIconButton(
                        systemImage: "display",
                        help: isChinese ? "切换到远程桌面" : "Switch to Remote Desktop",
                        p: p
                    ) {
                        onSwitchToDesktop()
                    }
                }

                if header.canInterrupt, let onInterrupt {
                    paneIconButton(
                        systemImage: "stop.circle",
                        help: isChinese ? "发送中断 (Ctrl+C)" : "Interrupt (Ctrl+C)",
                        tint: p.amber,
                        p: p
                    ) {
                        onInterrupt()
                    }
                }

                paneIconButton(
                    systemImage: "xmark",
                    help: isChinese ? "关闭窗格" : "Close Pane",
                    p: p
                ) {
                    onClose()
                }
            }
        }
        .padding(.horizontal, 8)
        .frame(height: 30)
        .background(isFocused ? p.surface : p.sidebar)
    }

    private func paneIconButton(
        systemImage: String,
        help: String,
        tint: Color? = nil,
        p: AppPalette,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: systemImage)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(tint ?? p.muted)
                .frame(width: 22, height: 22)
        }
        .buttonStyle(.hoverGhost(shape: .roundedRect(5)))
        .help(help)
    }
}

// MARK: - Shared Status Indicator Dot

/// Crisp status dot shared between pane headers and sidebar rows; gently pulses when `.blocked`.
public struct AgentWorkStateDot: View {
    public let state: AgentWorkState
    public let palette: AppPalette
    public let size: CGFloat

    @State private var pulse = false

    public init(state: AgentWorkState, palette: AppPalette, size: CGFloat = 7.5) {
        self.state = state
        self.palette = palette
        self.size = size
    }

    public var body: some View {
        let dotColor = Self.color(for: state, palette: palette)

        ZStack {
            if state == .blocked {
                Circle()
                    .fill(dotColor.opacity(pulse ? 0.16 : 0.42))
                    .frame(width: size * 2.0, height: size * 2.0)
                    .scaleEffect(pulse ? 1.15 : 0.82)
            }

            if state == .done {
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: size + 3, weight: .semibold))
                    .foregroundStyle(dotColor)
            } else {
                Circle()
                    .fill(dotColor)
                    .frame(width: size, height: size)
            }
        }
        .frame(width: size + 6, height: size + 6)
        .onAppear {
            if state == .blocked {
                withAnimation(.easeInOut(duration: 1.1).repeatForever(autoreverses: true)) {
                    pulse = true
                }
            }
        }
        .onChange(of: state) { _, next in
            if next == .blocked {
                withAnimation(.easeInOut(duration: 1.1).repeatForever(autoreverses: true)) {
                    pulse = true
                }
            } else {
                pulse = false
            }
        }
    }

    public static func color(for state: AgentWorkState, palette: AppPalette) -> Color {
        switch state {
        case .blocked:
            return palette.amber
        case .error:
            return palette.danger
        case .working:
            return palette.accent
        case .done:
            return palette.online
        case .idle:
            return palette.subtle.opacity(0.75)
        case .finished:
            return palette.subtle.opacity(0.38)
        }
    }
}
