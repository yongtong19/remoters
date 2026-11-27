package com.remoters.android.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color

@Immutable
data class RemotersPalette(
    val canvas: Color,
    val sidebar: Color,
    val surface: Color,
    val surfaceHover: Color,
    val inputBg: Color,
    val border: Color,
    val ink: Color,
    val muted: Color,
    val subtle: Color,
    val ctaBg: Color,
    val ctaText: Color,
    val online: Color,
    val danger: Color,
    val dangerLight: Color,
    val isDark: Boolean
)

val LightRemotersPalette = RemotersPalette(
    canvas = Color(0xFFFFFFFF),
    sidebar = Color(0xFFF7F7F8),
    surface = Color(0xFFF4F4F6),
    surfaceHover = Color(0xFFEBECEE),
    inputBg = Color(0xFFFAFAFB),
    border = Color(0xFFEAECEF),
    ink = Color(0xFF18181B),
    muted = Color(0xFF71717A),
    subtle = Color(0xFFA1A1AA),
    ctaBg = Color(0xFF18181B),
    ctaText = Color(0xFFFFFFFF),
    online = Color(0xFF10B981),
    danger = Color(0xFFDC2626),
    dangerLight = Color(0xFFFEF2F2),
    isDark = false
)

val DarkRemotersPalette = RemotersPalette(
    canvas = Color(0xFF121316),
    sidebar = Color(0xFF0E0F12),
    surface = Color(0xFF1A1C21),
    surfaceHover = Color(0xFF22252C),
    inputBg = Color(0xFF181A1F),
    border = Color(0xFF262930),
    ink = Color(0xFFF2F3F5),
    muted = Color(0xFF8B909A),
    subtle = Color(0xFF555A64),
    ctaBg = Color(0xFFFFFFFF),
    ctaText = Color(0xFF111215),
    online = Color(0xFF30D158),
    danger = Color(0xFFF87171),
    dangerLight = Color(0xFF2B1619),
    isDark = true
)

val LocalRemotersColors = staticCompositionLocalOf { LightRemotersPalette }

object RemotersColors {
    // Reactive palette accessor for Compose callers
    val current: RemotersPalette
        @Composable
        @ReadOnlyComposable
        get() = LocalRemotersColors.current

    // Static fallback constants retained for compatibility with session overlays
    val Canvas = LightRemotersPalette.canvas
    val Sidebar = LightRemotersPalette.sidebar
    val Surface = LightRemotersPalette.surface
    val Keycap = LightRemotersPalette.canvas
    val SidebarActive = LightRemotersPalette.surfaceHover
    val SidebarHover = LightRemotersPalette.surface
    val Border = LightRemotersPalette.border
    val Ink = LightRemotersPalette.ink
    val Muted = LightRemotersPalette.muted
    val Subtle = LightRemotersPalette.subtle
    val Accent = Color(0xFF1B4DFF)
    val AccentHover = Color(0xFF143FE0)
    val AccentLight = Color(0xFFEBF0FF)
    val Online = LightRemotersPalette.online
    val OnlineLight = Color(0xFFE6F7F1)
    val OnlineText = Color(0xFF0A7D56)
    val Connecting = Color(0xFFD97706)
    val Danger = LightRemotersPalette.danger
    val DangerLight = LightRemotersPalette.dangerLight

    // Always-dark active session canvas & floating HUD chrome
    val SessionBg = Color(0xFF0A0C10)
    val SessionGlass = Color(0xE6141922)
    val SessionGlassPanel = Color(0xF2141922)
    val SessionGlassBorder = Color(0x26FFFFFF)
    val SessionGlassSurface = Color(0x16FFFFFF)
    val SessionGlassInset = Color(0x10FFFFFF)
    val SessionGlassDivider = Color(0x1CFFFFFF)
    val SessionGlassInk = Color(0xFFF8F9FB)
    val SessionGlassMuted = Color(0xFF9CA6B8)
    val SessionGlassSubtle = Color(0xFF7B8698)
}

private val LightColorScheme = lightColorScheme(
    primary = LightRemotersPalette.ctaBg,
    onPrimary = LightRemotersPalette.ctaText,
    secondary = LightRemotersPalette.muted,
    onSecondary = LightRemotersPalette.ctaText,
    background = LightRemotersPalette.canvas,
    onBackground = LightRemotersPalette.ink,
    surface = LightRemotersPalette.canvas,
    onSurface = LightRemotersPalette.ink,
    surfaceVariant = LightRemotersPalette.sidebar,
    onSurfaceVariant = LightRemotersPalette.muted,
    outline = LightRemotersPalette.border,
    outlineVariant = LightRemotersPalette.border,
    error = LightRemotersPalette.danger,
    onError = Color.White
)

private val DarkColorScheme = darkColorScheme(
    primary = DarkRemotersPalette.ctaBg,
    onPrimary = DarkRemotersPalette.ctaText,
    secondary = DarkRemotersPalette.muted,
    onSecondary = DarkRemotersPalette.ctaText,
    background = DarkRemotersPalette.canvas,
    onBackground = DarkRemotersPalette.ink,
    surface = DarkRemotersPalette.canvas,
    onSurface = DarkRemotersPalette.ink,
    surfaceVariant = DarkRemotersPalette.sidebar,
    onSurfaceVariant = DarkRemotersPalette.muted,
    outline = DarkRemotersPalette.border,
    outlineVariant = DarkRemotersPalette.border,
    error = DarkRemotersPalette.danger,
    onError = Color(0xFF111215)
)

@Composable
fun RemotersTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit
) {
    val palette = if (darkTheme) DarkRemotersPalette else LightRemotersPalette
    val colorScheme = if (darkTheme) DarkColorScheme else LightColorScheme
    CompositionLocalProvider(LocalRemotersColors provides palette) {
        MaterialTheme(
            colorScheme = colorScheme,
            content = content
        )
    }
}
