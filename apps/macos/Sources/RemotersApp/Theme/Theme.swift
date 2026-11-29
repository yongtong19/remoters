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
