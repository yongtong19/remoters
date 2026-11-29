package com.remoters.android.input

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

enum class StickyModifierState {
    IDLE,
    LATCHED,
    LOCKED
}

enum class PcModifier(
    val label: String,
    val vkCode: Int
) {
    CTRL("Ctrl", PcVirtualKeys.VK_LCONTROL),
    ALT("Alt", PcVirtualKeys.VK_LMENU),
    SHIFT("Shift", PcVirtualKeys.VK_LSHIFT),
    WIN("Win", PcVirtualKeys.VK_LWIN)
}

data class PcKey(
    val label: String,
    val vkCode: Int
)

data class PcShortcut(
    val label: String,
    val modifiers: List<PcModifier>,
    val keyVk: Int,
    val id: String = label.lowercase().replace('+', '_')
)

object PcVirtualKeys {
    const val VK_BACK = 0x08
    const val VK_TAB = 0x09
    const val VK_RETURN = 0x0D
    const val VK_ESCAPE = 0x1B
    const val VK_SPACE = 0x20
    const val VK_PRIOR = 0x21   // Page Up
    const val VK_NEXT = 0x22    // Page Down
    const val VK_END = 0x23
    const val VK_HOME = 0x24
    const val VK_LEFT = 0x25
    const val VK_UP = 0x26
    const val VK_RIGHT = 0x27
    const val VK_DOWN = 0x28
    const val VK_INSERT = 0x2D
    const val VK_DELETE = 0x2E

    const val VK_LWIN = 0x5B
    const val VK_LSHIFT = 0xA0
    const val VK_LCONTROL = 0xA2
    const val VK_LMENU = 0xA4

    const val VK_F1 = 0x70
    const val VK_F4 = 0x73
    const val VK_F12 = 0x7B

    const val VK_A = 0x41
    const val VK_C = 0x43
    const val VK_D = 0x44
    const val VK_S = 0x53
    const val VK_V = 0x56
    const val VK_W = 0x57
    const val VK_X = 0x58
    const val VK_Z = 0x5A

    fun functionKeyVk(number: Int): Int {
        require(number in 1..12) { "Function key number must be 1..12, got $number" }
        return VK_F1 + (number - 1)
    }

    val SPECIAL_KEYS: List<PcKey> = listOf(
        PcKey("Esc", VK_ESCAPE),
        PcKey("Tab", VK_TAB),
        PcKey("Ins", VK_INSERT),
        PcKey("Del", VK_DELETE),
        PcKey("Home", VK_HOME),
        PcKey("End", VK_END),
        PcKey("PgUp", VK_PRIOR),
        PcKey("PgDn", VK_NEXT)
    )

    val ARROW_KEYS: List<PcKey> = listOf(
        PcKey("←", VK_LEFT),
        PcKey("↑", VK_UP),
        PcKey("↓", VK_DOWN),
        PcKey("→", VK_RIGHT)
    )

    val FUNCTION_KEYS: List<PcKey> = (1..12).map { n ->
        PcKey("F$n", functionKeyVk(n))
    }

    val COMMON_SHORTCUTS: List<PcShortcut> = listOf(
        PcShortcut("Ctrl+C", listOf(PcModifier.CTRL), VK_C),
        PcShortcut("Ctrl+V", listOf(PcModifier.CTRL), VK_V),
        PcShortcut("Ctrl+X", listOf(PcModifier.CTRL), VK_X),
        PcShortcut("Ctrl+A", listOf(PcModifier.CTRL), VK_A),
        PcShortcut("Ctrl+Z", listOf(PcModifier.CTRL), VK_Z),
        PcShortcut("Alt+Tab", listOf(PcModifier.ALT), VK_TAB),
        PcShortcut("Win+D", listOf(PcModifier.WIN), VK_D),
        PcShortcut("Ctrl+Shift+Esc", listOf(PcModifier.CTRL, PcModifier.SHIFT), VK_ESCAPE)
    )

    val DEFAULT_QUICK_SHORTCUTS: List<PcShortcut> = listOf(
        PcShortcut("Ctrl+C", listOf(PcModifier.CTRL), VK_C),
        PcShortcut("Ctrl+V", listOf(PcModifier.CTRL), VK_V),
        PcShortcut("Ctrl+Z", listOf(PcModifier.CTRL), VK_Z),
        PcShortcut("Ctrl+A", listOf(PcModifier.CTRL), VK_A),
        PcShortcut("Alt+Tab", listOf(PcModifier.ALT), VK_TAB),
        PcShortcut("Win+D", listOf(PcModifier.WIN), VK_D),
        PcShortcut("Esc", emptyList(), VK_ESCAPE)
    )

    val ALL_QUICK_SHORTCUTS: List<PcShortcut> = DEFAULT_QUICK_SHORTCUTS + listOf(
        PcShortcut("Ctrl+X", listOf(PcModifier.CTRL), VK_X),
        PcShortcut("Ctrl+S", listOf(PcModifier.CTRL), VK_S),
        PcShortcut("Ctrl+W", listOf(PcModifier.CTRL), VK_W),
        PcShortcut("Alt+F4", listOf(PcModifier.ALT), VK_F4),
        PcShortcut("Ctrl+Shift+Esc", listOf(PcModifier.CTRL, PcModifier.SHIFT), VK_ESCAPE)
    )

    val DEFAULT_QUICK_SHORTCUT_IDS: List<String> = DEFAULT_QUICK_SHORTCUTS.map { it.id }

    fun resolveQuickShortcuts(storedIds: List<String>?): List<PcShortcut> {
        if (storedIds.isNullOrEmpty()) return DEFAULT_QUICK_SHORTCUTS
        val byId = ALL_QUICK_SHORTCUTS.associateBy { it.id }
        val resolved = storedIds.mapNotNull { byId[it.trim()] }.distinctBy { it.id }
        return resolved.ifEmpty { DEFAULT_QUICK_SHORTCUTS }
    }

    fun toggleQuickShortcutId(currentIds: List<String>, toggleId: String): List<String> {
        val validIds = ALL_QUICK_SHORTCUTS.map { it.id }.toSet()
        if (toggleId !in validIds) return currentIds
        val cleaned = currentIds.filter { it in validIds }.distinct()
        return if (toggleId in cleaned) {
            if (cleaned.size <= 1) cleaned else cleaned.filterNot { it == toggleId }
        } else {
            cleaned + toggleId
        }
    }
}

/**
 * Sticky modifier state machine for the mobile PC virtual keyboard and soft IME input.
 *
 * Tap once  -> LATCHED (sends key down immediately; auto-releases after next non-modifier key).
 * Tap twice -> LOCKED  (stays held down across multiple keys until tapped again).
 * Tap thrice -> IDLE   (sends key up).
 */
class StickyModifierController(
    private val sink: InputSink
) {
    private val lock = Any()
    private val _states = MutableStateFlow(defaultStates())
    val states: StateFlow<Map<PcModifier, StickyModifierState>> = _states.asStateFlow()

    fun stateOf(modifier: PcModifier): StickyModifierState =
        _states.value[modifier] ?: StickyModifierState.IDLE

    fun isActive(modifier: PcModifier): Boolean = stateOf(modifier) != StickyModifierState.IDLE

    fun hasAnyActive(): Boolean = _states.value.values.any { it != StickyModifierState.IDLE }

    fun tapModifier(modifier: PcModifier): StickyModifierState {
        var sendDown: Boolean? = null
        var nextState = StickyModifierState.IDLE
        synchronized(lock) {
            val current = _states.value[modifier] ?: StickyModifierState.IDLE
            nextState = when (current) {
                StickyModifierState.IDLE -> {
                    sendDown = true
                    StickyModifierState.LATCHED
                }
                StickyModifierState.LATCHED -> {
                    StickyModifierState.LOCKED
                }
                StickyModifierState.LOCKED -> {
                    sendDown = false
                    StickyModifierState.IDLE
                }
            }
            _states.update { it + (modifier to nextState) }
        }
        sendDown?.let { down -> sink.sendKey(modifier.vkCode, down) }
        return nextState
    }

    fun sendKey(vkCode: Int) {
        sink.sendKey(vkCode, true)
        sink.sendKey(vkCode, false)
        consumeLatchedModifiers()
    }

    fun sendShortcut(shortcut: PcShortcut) {
        val extraModifiers = synchronized(lock) {
            shortcut.modifiers.filter { (_states.value[it] ?: StickyModifierState.IDLE) == StickyModifierState.IDLE }
        }
        extraModifiers.forEach { sink.sendKey(it.vkCode, true) }
        sink.sendKey(shortcut.keyVk, true)
        sink.sendKey(shortcut.keyVk, false)
        extraModifiers.asReversed().forEach { sink.sendKey(it.vkCode, false) }
        consumeLatchedModifiers()
    }

    fun consumeLatchedModifiers(): List<PcModifier> {
        val toRelease = synchronized(lock) {
            val latched = PcModifier.entries.filter {
                _states.value[it] == StickyModifierState.LATCHED
            }
            if (latched.isEmpty()) return emptyList()
            _states.update { current ->
                current.toMutableMap().apply {
                    latched.forEach { put(it, StickyModifierState.IDLE) }
                }
            }
            latched
        }
        toRelease.asReversed().forEach { sink.sendKey(it.vkCode, false) }
        return toRelease
    }

    fun releaseAll(): List<PcModifier> {
        val toRelease = synchronized(lock) {
            val active = PcModifier.entries.filter {
                (_states.value[it] ?: StickyModifierState.IDLE) != StickyModifierState.IDLE
            }
            if (active.isEmpty()) return emptyList()
            _states.value = defaultStates()
            active
        }
        toRelease.asReversed().forEach { sink.sendKey(it.vkCode, false) }
        return toRelease
    }

    companion object {
        private fun defaultStates(): Map<PcModifier, StickyModifierState> =
            PcModifier.entries.associateWith { StickyModifierState.IDLE }
    }
}
