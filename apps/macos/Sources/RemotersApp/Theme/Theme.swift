import AppKit
import SwiftUI

public enum ThemePreference: String, CaseIterable, Identifiable, Codable, Sendable {
    case system
    case light
    case dark

    public var id: String { rawValue }

    public var preferredColorScheme: ColorScheme? {
        switch self {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }

    public var nsAppearance: NSAppearance? {
        switch self {
        case .system: return nil
        case .light: return NSAppearance(named: .aqua)
        case .dark: return NSAppearance(named: .darkAqua)
        }
    }
}

public struct AppPalette: Sendable {
    public let isDark: Bool
    public let canvas: Color
    public let sidebar: Color
    public let surface: Color
    public let surfaceHover: Color
    public let surfaceActive: Color
    public let inputBg: Color
    public let border: Color
    public let ink: Color
    public let muted: Color
    public let subtle: Color
    public let ctaBg: Color
    public let ctaText: Color
    public let online: Color
    public let accent: Color
    public let amber: Color
    public let amberBg: Color
    public let amberBorder: Color
    public let danger: Color
    public let dangerBg: Color
    public let dangerBorder: Color

    // Session HUD colors
    public let hudBg: Color
    public let hudCardBg: Color
    public let hudBorder: Color
    public let hudDivider: Color
    public let hudBadgeBg: Color
    public let hudBadgeActiveBg: Color
    public let hudTrackBg: Color

    public static func resolved(for colorScheme: ColorScheme) -> AppPalette {
        colorScheme == .dark ? .dark : .light
    }

    public static let light = AppPalette(
        isDark: false,
        canvas: Color(hex: 0xFFFFFF),
        sidebar: Color(hex: 0xF5F6F8),
        surface: Color(hex: 0xF4F4F6),
        surfaceHover: Color(hex: 0xEBECEE),
        surfaceActive: Color(hex: 0xE5E7EB),
        inputBg: Color(hex: 0xFAFAFB),
        border: Color(hex: 0xE5E7EB),
        ink: Color(hex: 0x18181B),
        muted: Color(hex: 0x52525B),
        subtle: Color(hex: 0x71717A),
        ctaBg: Color(hex: 0x18181B),
        ctaText: Color(hex: 0xFFFFFF),
        online: Color(hex: 0x10B981),
        accent: Color(hex: 0x1B4DFF),
        amber: Color(hex: 0xB45309),
        amberBg: Color(hex: 0xFEF3C7),
        amberBorder: Color(hex: 0xFDE68A),
        danger: Color(hex: 0xDC2626),
        dangerBg: Color(hex: 0xFEF2F2),
        dangerBorder: Color(hex: 0xFECACA),
        hudBg: Color(hex: 0xFFFFFF, alpha: 0.94),
        hudCardBg: Color(hex: 0xF4F4F6, alpha: 0.92),
        hudBorder: Color(hex: 0x18181B, alpha: 0.16),
        hudDivider: Color(hex: 0x18181B, alpha: 0.10),
        hudBadgeBg: Color(hex: 0x18181B, alpha: 0.07),
        hudBadgeActiveBg: Color(hex: 0x18181B, alpha: 0.14),
        hudTrackBg: Color(hex: 0xE4E6EC)
    )

    public static let dark = AppPalette(
        isDark: true,
        canvas: Color(hex: 0x131315),
        sidebar: Color(hex: 0x1A1A1D),
        surface: Color(hex: 0x1E1E22),
        surfaceHover: Color(hex: 0x26262B),
        surfaceActive: Color(hex: 0x2E2E35),
        inputBg: Color(hex: 0x18181B),
        border: Color(hex: 0x2A2A30),
        ink: Color(hex: 0xF4F4F5),
        muted: Color(hex: 0xA1A1AA),
        subtle: Color(hex: 0x82828B),
        ctaBg: Color(hex: 0xFFFFFF),
        ctaText: Color(hex: 0x111113),
        online: Color(hex: 0x30D158),
        accent: Color(hex: 0x3B82F6),
        amber: Color(hex: 0xFBBF24),
        amberBg: Color(hex: 0x2A1F0B),
        amberBorder: Color(hex: 0x52390D),
        danger: Color(hex: 0xF87171),
        dangerBg: Color(hex: 0x2B1619),
        dangerBorder: Color(hex: 0x5C232A),
        hudBg: Color(hex: 0x18181C, alpha: 0.92),
        hudCardBg: Color(hex: 0xFFFFFF, alpha: 0.06),
        hudBorder: Color(hex: 0xFFFFFF, alpha: 0.18),
        hudDivider: Color(hex: 0xFFFFFF, alpha: 0.11),
        hudBadgeBg: Color(hex: 0xFFFFFF, alpha: 0.09),
        hudBadgeActiveBg: Color(hex: 0xFFFFFF, alpha: 0.17),
        hudTrackBg: Color(hex: 0x0A0A0C, alpha: 0.75)
    )
}

public extension Color {
    init(hex: UInt32, alpha: Double = 1.0) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: alpha)
    }
}

public struct VisualEffectBlur: NSViewRepresentable {
    public let material: NSVisualEffectView.Material
    public let blendingMode: NSVisualEffectView.BlendingMode

    public init(
        material: NSVisualEffectView.Material = .sidebar,
        blendingMode: NSVisualEffectView.BlendingMode = .behindWindow
    ) {
        self.material = material
        self.blendingMode = blendingMode
    }

    public func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = material
        view.blendingMode = blendingMode
        view.state = .active
        return view
    }

    public func updateNSView(_ nsView: NSVisualEffectView, context: Context) {
        nsView.material = material
        nsView.blendingMode = blendingMode
    }
}

public func osSymbolName(for platform: String) -> String {
    switch platform.lowercased() {
    case "macos", "darwin":
        return "laptopcomputer"
    case "windows", "win32":
        return "pc"
    case "linux":
        return "terminal"
    case "android":
        return "iphone"
    default:
        return "desktopcomputer"
    }
}

// MARK: - Authentic Remote.rs Vector Template Icon

public enum RemotersBrandIcon {
    /// Renders the authentic Remote.rs dual-screen + chevrons monochrome template mark
    /// matching `crates/desktop/native/macos_tray.m` and `packaging/icons/remoters-macos.svg`.
    /// Sized to 18×18 pt with clean optical padding so macOS menu bar renders it razor-sharp
    /// at @1x/@2x in both Light and Dark appearances.
    public static func makeTrayTemplateImage(sharing: Bool = false) -> NSImage {
        let image = NSImage(size: NSSize(width: 18.0, height: 18.0), flipped: true) { _ in
            // Back screen (host display, top-left)
            NSColor.black.withAlphaComponent(0.85).setStroke()
            let back = NSBezierPath(
                roundedRect: NSRect(x: 1.0, y: 2.1, width: 11.0, height: 7.6),
                xRadius: 1.4,
                yRadius: 1.4
            )
            back.lineWidth = 1.25
            back.stroke()

            // Clear overlap region behind the front viewer screen so strokes stay crisp
            let frontRect = NSRect(x: 5.2, y: 5.7, width: 11.8, height: 7.9)
            if let cg = NSGraphicsContext.current?.cgContext {
                cg.saveGState()
                cg.setBlendMode(.copy)
                NSColor.clear.setFill()
                NSBezierPath(
                    roundedRect: frontRect.insetBy(dx: -0.65, dy: -0.65),
                    xRadius: 2.0,
                    yRadius: 2.0
                ).fill()
                cg.restoreGState()
            } else {
                NSColor.clear.setFill()
                frontRect.insetBy(dx: -0.5, dy: -0.5).fill(using: .copy)
            }

            // Front screen (viewer display, bottom-right)
            NSColor.black.setStroke()
            NSColor.black.setFill()
            let front = NSBezierPath(roundedRect: frontRect, xRadius: 1.5, yRadius: 1.5)
            front.lineWidth = 1.35
            front.stroke()

            // Monitor stand neck + rounded base
            let neck = NSBezierPath()
            neck.move(to: NSPoint(x: 11.1, y: 13.6))
            neck.line(to: NSPoint(x: 11.1, y: 15.4))
            neck.lineWidth = 1.4
            neck.stroke()

            let base = NSBezierPath()
            base.move(to: NSPoint(x: 8.5, y: 15.5))
            base.line(to: NSPoint(x: 13.7, y: 15.5))
            base.lineWidth = 1.35
            base.lineCapStyle = .round
            base.stroke()

            // Double right-pointing stream chevrons (>>) centered inside the front screen
            NSColor.black.withAlphaComponent(0.55).setStroke()
            let chevLeft = NSBezierPath()
            chevLeft.move(to: NSPoint(x: 8.8, y: 8.0))
            chevLeft.line(to: NSPoint(x: 10.45, y: 9.65))
            chevLeft.line(to: NSPoint(x: 8.8, y: 11.3))
            chevLeft.lineWidth = 1.25
            chevLeft.lineCapStyle = .round
            chevLeft.lineJoinStyle = .round
            chevLeft.stroke()

            NSColor.black.setStroke()
            let chevRight = NSBezierPath()
            chevRight.move(to: NSPoint(x: 11.3, y: 8.0))
            chevRight.line(to: NSPoint(x: 12.95, y: 9.65))
            chevRight.line(to: NSPoint(x: 11.3, y: 11.3))
            chevRight.lineWidth = 1.25
            chevRight.lineCapStyle = .round
            chevRight.lineJoinStyle = .round
            chevRight.stroke()

            if sharing {
                NSBezierPath(ovalIn: NSRect(x: 14.3, y: 1.3, width: 2.8, height: 2.8)).fill()
            }
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = "Remote.rs"
        return image
    }
}

// MARK: - Leak-Free Pointer Cursor & Tactile Hover Button Styles

/// Ref-counted coordinator for `NSCursor.pointingHand` so overlapping `.onHover`
/// transitions and abrupt view dismissals never leak or over-pop the AppKit cursor stack.
@MainActor
public final class HoverCursorCoordinator {
    public static let shared = HoverCursorCoordinator()

    private var activeTokens: Set<UUID> = []
    private var cursorPushed: Bool = false

    private init() {}

    public func setHovering(_ hovering: Bool, token: UUID) {
        if hovering {
            activeTokens.insert(token)
        } else {
            activeTokens.remove(token)
        }
        let shouldPush = !activeTokens.isEmpty
        if shouldPush && !cursorPushed {
            NSCursor.pointingHand.push()
            cursorPushed = true
        } else if !shouldPush && cursorPushed {
            NSCursor.pop()
            cursorPushed = false
        }
    }

    public var activeHoverCount: Int { activeTokens.count }
}

public enum HoverShape: Equatable, Sendable {
    case roundedRect(CGFloat)
    case capsule
    case circle
}

private struct HoverShapeFill: View {
    let shape: HoverShape
    let color: Color

    var body: some View {
        switch shape {
        case .roundedRect(let radius):
            RoundedRectangle(cornerRadius: radius, style: .continuous).fill(color)
        case .capsule:
            Capsule().fill(color)
        case .circle:
            Circle().fill(color)
        }
    }
}

private struct HoverShapeStroke: View {
    let shape: HoverShape
    let color: Color
    let lineWidth: CGFloat

    var body: some View {
        switch shape {
        case .roundedRect(let radius):
            RoundedRectangle(cornerRadius: radius, style: .continuous).stroke(color, lineWidth: lineWidth)
        case .capsule:
            Capsule().stroke(color, lineWidth: lineWidth)
        case .circle:
            Circle().stroke(color, lineWidth: lineWidth)
        }
    }
}

/// Primary CTA button style (high-contrast dark/white buttons): subtle hover tint,
/// crisp press feedback, and safe pointing-hand cursor.
public struct HoverPrimaryButtonStyle: ButtonStyle, Sendable {
    public let shape: HoverShape

    public init(shape: HoverShape = .roundedRect(7)) {
        self.shape = shape
    }

    public func makeBody(configuration: Configuration) -> some View {
        HoverPrimaryBody(configuration: configuration, shape: shape)
    }
}

private struct HoverPrimaryBody: View {
    let configuration: ButtonStyle.Configuration
    let shape: HoverShape

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false
    @State private var hoverToken = UUID()

    var body: some View {
        let isDark = colorScheme == .dark
        let overlayColor: Color = {
            guard isEnabled else { return .clear }
            if configuration.isPressed {
                return isDark ? Color.black.opacity(0.22) : Color.white.opacity(0.22)
            }
            if isHovered {
                return isDark ? Color.black.opacity(0.11) : Color.white.opacity(0.14)
            }
            return .clear
        }()

        configuration.label
            .overlay(HoverShapeFill(shape: shape, color: overlayColor).allowsHitTesting(false))
            .scaleEffect(configuration.isPressed && isEnabled ? 0.985 : 1.0)
            .opacity(isEnabled ? 1.0 : 0.55)
            .animation(.easeOut(duration: 0.12), value: isHovered)
            .animation(.easeOut(duration: 0.08), value: configuration.isPressed)
            .contentShape(Rectangle())
            .onHover { hovering in
                let active = hovering && isEnabled
                isHovered = active
                HoverCursorCoordinator.shared.setHovering(active, token: hoverToken)
            }
            .onChange(of: isEnabled) { _, enabled in
                if !enabled && isHovered {
                    isHovered = false
                    HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
                }
            }
            .onDisappear {
                isHovered = false
                HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
            }
    }
}

/// Secondary surface/card/pill/tile button style: crisp translucent surface lift and subtle
/// border highlight on hover, plus gentle press feedback.
public struct HoverSurfaceButtonStyle: ButtonStyle, Sendable {
    public let shape: HoverShape
    public let showHoverBorder: Bool

    public init(shape: HoverShape = .roundedRect(7), showHoverBorder: Bool = true) {
        self.shape = shape
        self.showHoverBorder = showHoverBorder
    }

    public func makeBody(configuration: Configuration) -> some View {
        HoverSurfaceBody(configuration: configuration, shape: shape, showHoverBorder: showHoverBorder)
    }
}

private struct HoverSurfaceBody: View {
    let configuration: ButtonStyle.Configuration
    let shape: HoverShape
    let showHoverBorder: Bool

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false
    @State private var hoverToken = UUID()

    var body: some View {
        let isDark = colorScheme == .dark
        let fillTint: Color = {
            guard isEnabled else { return .clear }
            if configuration.isPressed {
                return isDark ? Color.white.opacity(0.14) : Color.black.opacity(0.10)
            }
            if isHovered {
                return isDark ? Color.white.opacity(0.085) : Color.black.opacity(0.055)
            }
            return .clear
        }()
        let borderTint: Color = {
            guard isEnabled, showHoverBorder, isHovered || configuration.isPressed else { return .clear }
            return isDark ? Color.white.opacity(0.22) : Color.black.opacity(0.16)
        }()

        configuration.label
            .overlay(HoverShapeFill(shape: shape, color: fillTint).allowsHitTesting(false))
            .overlay(HoverShapeStroke(shape: shape, color: borderTint, lineWidth: 1).allowsHitTesting(false))
            .scaleEffect(configuration.isPressed && isEnabled ? 0.985 : 1.0)
            .opacity(isEnabled ? 1.0 : 0.5)
            .animation(.easeOut(duration: 0.12), value: isHovered)
            .animation(.easeOut(duration: 0.08), value: configuration.isPressed)
            .contentShape(Rectangle())
            .onHover { hovering in
                let active = hovering && isEnabled
                isHovered = active
                HoverCursorCoordinator.shared.setHovering(active, token: hoverToken)
            }
            .onChange(of: isEnabled) { _, enabled in
                if !enabled && isHovered {
                    isHovered = false
                    HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
                }
            }
            .onDisappear {
                isHovered = false
                HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
            }
    }
}

/// Ghost/icon/row button style (transparent at rest): fades in a crisp hover pill behind the label
/// with safe pointing-hand cursor and press darkening.
public struct HoverGhostButtonStyle: ButtonStyle, Sendable {
    public let shape: HoverShape
    public let hoverFill: Color?
    public let hoverBorder: Color?

    public init(shape: HoverShape = .roundedRect(6), hoverFill: Color? = nil, hoverBorder: Color? = nil) {
        self.shape = shape
        self.hoverFill = hoverFill
        self.hoverBorder = hoverBorder
    }

    public func makeBody(configuration: Configuration) -> some View {
        HoverGhostBody(
            configuration: configuration,
            shape: shape,
            hoverFill: hoverFill,
            hoverBorder: hoverBorder
        )
    }
}

private struct HoverGhostBody: View {
    let configuration: ButtonStyle.Configuration
    let shape: HoverShape
    let hoverFill: Color?
    let hoverBorder: Color?

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false
    @State private var hoverToken = UUID()

    var body: some View {
        let isDark = colorScheme == .dark
        let bgColor: Color = {
            guard isEnabled else { return .clear }
            if configuration.isPressed {
                return isDark ? Color.white.opacity(0.15) : Color.black.opacity(0.11)
            }
            if isHovered {
                return hoverFill ?? (isDark ? Color.white.opacity(0.09) : Color.black.opacity(0.06))
            }
            return .clear
        }()
        let strokeColor: Color = {
            guard isEnabled, isHovered || configuration.isPressed, let hoverBorder else { return .clear }
            return hoverBorder
        }()

        configuration.label
            .background(HoverShapeFill(shape: shape, color: bgColor).allowsHitTesting(false))
            .overlay(HoverShapeStroke(shape: shape, color: strokeColor, lineWidth: 1).allowsHitTesting(false))
            .opacity(isEnabled ? 1.0 : 0.48)
            .animation(.easeOut(duration: 0.12), value: isHovered)
            .animation(.easeOut(duration: 0.08), value: configuration.isPressed)
            .contentShape(Rectangle())
            .onHover { hovering in
                let active = hovering && isEnabled
                isHovered = active
                HoverCursorCoordinator.shared.setHovering(active, token: hoverToken)
            }
            .onChange(of: isEnabled) { _, enabled in
                if !enabled && isHovered {
                    isHovered = false
                    HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
                }
            }
            .onDisappear {
                isHovered = false
                HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
            }
    }
}

/// Destructive button style (Stop Sharing, Deny, Disconnect, Remove, Uninstall): red-tinted hover
/// wash + optional crisp danger border highlight.
public struct HoverDangerButtonStyle: ButtonStyle, Sendable {
    public let shape: HoverShape
    public let showBorder: Bool

    public init(shape: HoverShape = .roundedRect(7), showBorder: Bool = true) {
        self.shape = shape
        self.showBorder = showBorder
    }

    public func makeBody(configuration: Configuration) -> some View {
        HoverDangerBody(configuration: configuration, shape: shape, showBorder: showBorder)
    }
}

private struct HoverDangerBody: View {
    let configuration: ButtonStyle.Configuration
    let shape: HoverShape
    let showBorder: Bool

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false
    @State private var hoverToken = UUID()

    var body: some View {
        let isDark = colorScheme == .dark
        let baseDanger = Color(hex: 0xDC2626)
        let fillTint: Color = {
            guard isEnabled else { return .clear }
            if configuration.isPressed {
                return baseDanger.opacity(isDark ? 0.30 : 0.18)
            }
            if isHovered {
                return baseDanger.opacity(isDark ? 0.20 : 0.11)
            }
            return .clear
        }()
        let borderTint: Color = {
            guard isEnabled, showBorder, isHovered || configuration.isPressed else { return .clear }
            return baseDanger.opacity(isDark ? 0.55 : 0.38)
        }()

        configuration.label
            .overlay(HoverShapeFill(shape: shape, color: fillTint).allowsHitTesting(false))
            .overlay(HoverShapeStroke(shape: shape, color: borderTint, lineWidth: 1).allowsHitTesting(false))
            .scaleEffect(configuration.isPressed && isEnabled ? 0.985 : 1.0)
            .opacity(isEnabled ? 1.0 : 0.5)
            .animation(.easeOut(duration: 0.12), value: isHovered)
            .animation(.easeOut(duration: 0.08), value: configuration.isPressed)
            .contentShape(Rectangle())
            .onHover { hovering in
                let active = hovering && isEnabled
                isHovered = active
                HoverCursorCoordinator.shared.setHovering(active, token: hoverToken)
            }
            .onChange(of: isEnabled) { _, enabled in
                if !enabled && isHovered {
                    isHovered = false
                    HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
                }
            }
            .onDisappear {
                isHovered = false
                HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
            }
    }
}

/// Reusable hover highlight modifier for interactive non-Button elements (e.g. tab pills, Menu triggers,
/// KVM edge slots) that need consistent hover tint + safe pointing-hand cursor.
public struct HoverHighlightModifier: ViewModifier {
    public let shape: HoverShape
    public let active: Bool
    public let hoverFill: Color?
    public let hoverBorder: Color?

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false
    @State private var hoverToken = UUID()

    public init(
        shape: HoverShape = .roundedRect(6),
        active: Bool = false,
        hoverFill: Color? = nil,
        hoverBorder: Color? = nil
    ) {
        self.shape = shape
        self.active = active
        self.hoverFill = hoverFill
        self.hoverBorder = hoverBorder
    }

    public func body(content: Content) -> some View {
        let isDark = colorScheme == .dark
        let fill: Color = {
            guard isEnabled, isHovered else { return .clear }
            if let hoverFill { return hoverFill }
            if active {
                return isDark ? Color.white.opacity(0.06) : Color.black.opacity(0.04)
            }
            return isDark ? Color.white.opacity(0.085) : Color.black.opacity(0.055)
        }()
        let border: Color = {
            guard isEnabled, isHovered else { return .clear }
            return hoverBorder ?? (isDark ? Color.white.opacity(0.16) : Color.black.opacity(0.12))
        }()

        content
            .overlay(HoverShapeFill(shape: shape, color: fill).allowsHitTesting(false))
            .overlay(HoverShapeStroke(shape: shape, color: border, lineWidth: 1).allowsHitTesting(false))
            .animation(.easeOut(duration: 0.12), value: isHovered)
            .onHover { hovering in
                let now = hovering && isEnabled
                isHovered = now
                HoverCursorCoordinator.shared.setHovering(now, token: hoverToken)
            }
            .onChange(of: isEnabled) { _, enabled in
                if !enabled && isHovered {
                    isHovered = false
                    HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
                }
            }
            .onDisappear {
                isHovered = false
                HoverCursorCoordinator.shared.setHovering(false, token: hoverToken)
            }
    }
}

public extension ButtonStyle where Self == HoverPrimaryButtonStyle {
    static var hoverPrimary: HoverPrimaryButtonStyle { HoverPrimaryButtonStyle() }
    static func hoverPrimary(shape: HoverShape = .roundedRect(7)) -> HoverPrimaryButtonStyle {
        HoverPrimaryButtonStyle(shape: shape)
    }
}

public extension ButtonStyle where Self == HoverSurfaceButtonStyle {
    static var hoverSurface: HoverSurfaceButtonStyle { HoverSurfaceButtonStyle() }
    static func hoverSurface(shape: HoverShape = .roundedRect(7), showHoverBorder: Bool = true) -> HoverSurfaceButtonStyle {
        HoverSurfaceButtonStyle(shape: shape, showHoverBorder: showHoverBorder)
    }
}

public extension ButtonStyle where Self == HoverGhostButtonStyle {
    static var hoverGhost: HoverGhostButtonStyle { HoverGhostButtonStyle() }
    static func hoverGhost(
        shape: HoverShape = .roundedRect(6),
        hoverFill: Color? = nil,
        hoverBorder: Color? = nil
    ) -> HoverGhostButtonStyle {
        HoverGhostButtonStyle(shape: shape, hoverFill: hoverFill, hoverBorder: hoverBorder)
    }
}

public extension ButtonStyle where Self == HoverDangerButtonStyle {
    static var hoverDanger: HoverDangerButtonStyle { HoverDangerButtonStyle() }
    static func hoverDanger(shape: HoverShape = .roundedRect(7), showBorder: Bool = true) -> HoverDangerButtonStyle {
        HoverDangerButtonStyle(shape: shape, showBorder: showBorder)
    }
}

public extension View {
    func hoverHighlight(
        shape: HoverShape = .roundedRect(6),
        active: Bool = false,
        hoverFill: Color? = nil,
        hoverBorder: Color? = nil
    ) -> some View {
        modifier(HoverHighlightModifier(shape: shape, active: active, hoverFill: hoverFill, hoverBorder: hoverBorder))
    }
}
