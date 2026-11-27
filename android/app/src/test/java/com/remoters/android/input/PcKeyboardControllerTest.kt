package com.remoters.android.input

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PcKeyboardControllerTest {

    private data class KeyAction(val vk: Int, val down: Boolean)

    private class RecordingKeySink : InputSink {
        val keys = mutableListOf<KeyAction>()

        override fun sendPointerMove(x: Int, y: Int) = Unit
        override fun sendPointerButton(x: Int, y: Int, button: Int, down: Boolean) = Unit
        override fun sendScroll(x: Int, y: Int, vertical: Int, horizontal: Int) = Unit
        override fun sendKey(vkCode: Int, down: Boolean) {
            keys.add(KeyAction(vkCode, down))
        }
    }

    @Test
    fun stickyModifierStateMachineTransitionsIdleLatchedLockedIdle() {
        val sink = RecordingKeySink()
        val controller = StickyModifierController(sink)

        assertEquals(StickyModifierState.IDLE, controller.stateOf(PcModifier.CTRL))
        assertFalse(controller.hasAnyActive())

        // Tap 1 -> LATCHED, sends Ctrl down
        assertEquals(StickyModifierState.LATCHED, controller.tapModifier(PcModifier.CTRL))
        assertTrue(controller.isActive(PcModifier.CTRL))
        assertTrue(controller.hasAnyActive())
        assertEquals(listOf(KeyAction(PcVirtualKeys.VK_LCONTROL, true)), sink.keys)

        // Tap 2 -> LOCKED, does not re-send key down
        assertEquals(StickyModifierState.LOCKED, controller.tapModifier(PcModifier.CTRL))
        assertTrue(controller.isActive(PcModifier.CTRL))
        assertEquals(listOf(KeyAction(PcVirtualKeys.VK_LCONTROL, true)), sink.keys)

        // Tap 3 -> IDLE, sends Ctrl up
        assertEquals(StickyModifierState.IDLE, controller.tapModifier(PcModifier.CTRL))
        assertFalse(controller.isActive(PcModifier.CTRL))
        assertFalse(controller.hasAnyActive())
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_LCONTROL, true),
                KeyAction(PcVirtualKeys.VK_LCONTROL, false)
            ),
            sink.keys
        )
    }

    @Test
    fun latchedModifierAutoReleasesAfterNextKeyWhileLockedModifierPersists() {
        val sink = RecordingKeySink()
        val controller = StickyModifierController(sink)

        // Latch Alt, lock Ctrl
        controller.tapModifier(PcModifier.ALT)
        controller.tapModifier(PcModifier.CTRL)
        controller.tapModifier(PcModifier.CTRL)
        assertEquals(StickyModifierState.LATCHED, controller.stateOf(PcModifier.ALT))
        assertEquals(StickyModifierState.LOCKED, controller.stateOf(PcModifier.CTRL))
        sink.keys.clear()

        // Sending Tab auto-releases Alt (latched) and keeps Ctrl (locked)
        controller.sendKey(PcVirtualKeys.VK_TAB)
        assertEquals(StickyModifierState.IDLE, controller.stateOf(PcModifier.ALT))
        assertEquals(StickyModifierState.LOCKED, controller.stateOf(PcModifier.CTRL))
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_TAB, true),
                KeyAction(PcVirtualKeys.VK_TAB, false),
                KeyAction(PcVirtualKeys.VK_LMENU, false)
            ),
            sink.keys
        )

        // Second key keeps Ctrl locked without releasing it
        sink.keys.clear()
        controller.sendKey(PcVirtualKeys.VK_C)
        assertEquals(StickyModifierState.LOCKED, controller.stateOf(PcModifier.CTRL))
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_C, true),
                KeyAction(PcVirtualKeys.VK_C, false)
            ),
            sink.keys
        )
    }

    @Test
    fun releaseAllClearsBothLatchedAndLockedModifiersCleanly() {
        val sink = RecordingKeySink()
        val controller = StickyModifierController(sink)

        controller.tapModifier(PcModifier.CTRL) // LATCHED
        controller.tapModifier(PcModifier.SHIFT) // LATCHED
        controller.tapModifier(PcModifier.SHIFT) // LOCKED
        controller.tapModifier(PcModifier.WIN) // LATCHED
        sink.keys.clear()

        val released = controller.releaseAll()
        assertEquals(listOf(PcModifier.CTRL, PcModifier.SHIFT, PcModifier.WIN), released)
        assertFalse(controller.hasAnyActive())
        PcModifier.entries.forEach { mod ->
            assertEquals(StickyModifierState.IDLE, controller.stateOf(mod))
        }
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_LWIN, false),
                KeyAction(PcVirtualKeys.VK_LSHIFT, false),
                KeyAction(PcVirtualKeys.VK_LCONTROL, false)
            ),
            sink.keys
        )

        // Releasing again is a no-op
        sink.keys.clear()
        assertTrue(controller.releaseAll().isEmpty())
        assertTrue(sink.keys.isEmpty())
    }

    @Test
    fun sendShortcutHandlesCleanCombosAndRespectsExistingStickyModifiers() {
        val sink = RecordingKeySink()
        val controller = StickyModifierController(sink)

        // Clean Ctrl+Shift+Esc
        val taskMgr = PcVirtualKeys.COMMON_SHORTCUTS.first { it.label == "Ctrl+Shift+Esc" }
        controller.sendShortcut(taskMgr)
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_LCONTROL, true),
                KeyAction(PcVirtualKeys.VK_LSHIFT, true),
                KeyAction(PcVirtualKeys.VK_ESCAPE, true),
                KeyAction(PcVirtualKeys.VK_ESCAPE, false),
                KeyAction(PcVirtualKeys.VK_LSHIFT, false),
                KeyAction(PcVirtualKeys.VK_LCONTROL, false)
            ),
            sink.keys
        )

        // With Ctrl LOCKED and Shift LATCHED, tapping Ctrl+C does NOT double-press/release Ctrl,
        // and consumes latched Shift afterward
        sink.keys.clear()
        controller.tapModifier(PcModifier.CTRL)
        controller.tapModifier(PcModifier.CTRL) // LOCKED
        controller.tapModifier(PcModifier.SHIFT) // LATCHED
        sink.keys.clear()

        val copyShortcut = PcVirtualKeys.COMMON_SHORTCUTS.first { it.label == "Ctrl+C" }
        controller.sendShortcut(copyShortcut)
        assertEquals(StickyModifierState.LOCKED, controller.stateOf(PcModifier.CTRL))
        assertEquals(StickyModifierState.IDLE, controller.stateOf(PcModifier.SHIFT))
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_C, true),
                KeyAction(PcVirtualKeys.VK_C, false),
                KeyAction(PcVirtualKeys.VK_LSHIFT, false)
            ),
            sink.keys
        )
    }

    @Test
    fun touchInputHandlerIntegratesStickyModifiersWithSoftKeyboardAndTypedText() {
        val sink = RecordingKeySink()
        val sticky = StickyModifierController(sink)
        val handler = TouchInputHandler(sink = sink, stickyModifiers = sticky)

        // Latch Ctrl, then type "ab" via IME commitText -> only 'a' gets Ctrl, then Ctrl releases
        sticky.tapModifier(PcModifier.CTRL)
        sink.keys.clear()
        handler.sendTypedText("ab")
        assertEquals(StickyModifierState.IDLE, sticky.stateOf(PcModifier.CTRL))
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_A, true),
                KeyAction(PcVirtualKeys.VK_A, false),
                KeyAction(PcVirtualKeys.VK_LCONTROL, false),
                KeyAction(0x42, true),
                KeyAction(0x42, false)
            ),
            sink.keys
        )

        // Lock Shift, then type uppercase 'A' -> does NOT prematurely release locked Shift
        sink.keys.clear()
        sticky.tapModifier(PcModifier.SHIFT)
        sticky.tapModifier(PcModifier.SHIFT)
        assertEquals(StickyModifierState.LOCKED, sticky.stateOf(PcModifier.SHIFT))
        sink.keys.clear()
        handler.sendTypedChar('A')
        assertEquals(StickyModifierState.LOCKED, sticky.stateOf(PcModifier.SHIFT))
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_A, true),
                KeyAction(PcVirtualKeys.VK_A, false)
            ),
            sink.keys
        )
        sticky.releaseAll()

        // Latch Win, send KEYCODE_D DOWN + UP -> Win stays held during DOWN, releases after UP
        sink.keys.clear()
        sticky.tapModifier(PcModifier.WIN)
        sink.keys.clear()
        assertTrue(handler.handleMappedKeyEvent(KeyEvent.KEYCODE_D, down = true))
        assertEquals(StickyModifierState.LATCHED, sticky.stateOf(PcModifier.WIN))
        assertTrue(handler.handleMappedKeyEvent(KeyEvent.KEYCODE_D, down = false))
        assertEquals(StickyModifierState.IDLE, sticky.stateOf(PcModifier.WIN))
        assertEquals(
            listOf(
                KeyAction(PcVirtualKeys.VK_D, true),
                KeyAction(PcVirtualKeys.VK_D, false),
                KeyAction(PcVirtualKeys.VK_LWIN, false)
            ),
            sink.keys
        )

        // Modifier key event itself does NOT consume another latched modifier
        sink.keys.clear()
        sticky.tapModifier(PcModifier.CTRL)
        sink.keys.clear()
        assertTrue(handler.handleMappedKeyEvent(KeyEvent.KEYCODE_SHIFT_LEFT, down = true))
        assertTrue(handler.handleMappedKeyEvent(KeyEvent.KEYCODE_SHIFT_LEFT, down = false))
        assertEquals(StickyModifierState.LATCHED, sticky.stateOf(PcModifier.CTRL))
        sticky.releaseAll()
    }

    @Test
    fun pcVirtualKeyCodesAndCommonShortcutsMatchProtocolSpec() {
        assertEquals(0xA2, PcModifier.CTRL.vkCode)
        assertEquals(0xA4, PcModifier.ALT.vkCode)
        assertEquals(0xA0, PcModifier.SHIFT.vkCode)
        assertEquals(0x5B, PcModifier.WIN.vkCode)

        val specialMap = PcVirtualKeys.SPECIAL_KEYS.associate { it.label to it.vkCode }
        assertEquals(0x1B, specialMap["Esc"])
        assertEquals(0x09, specialMap["Tab"])
        assertEquals(0x2D, specialMap["Ins"])
        assertEquals(0x2E, specialMap["Del"])
        assertEquals(0x24, specialMap["Home"])
        assertEquals(0x23, specialMap["End"])
        assertEquals(0x21, specialMap["PgUp"])
        assertEquals(0x22, specialMap["PgDn"])

        val arrowMap = PcVirtualKeys.ARROW_KEYS.associate { it.label to it.vkCode }
        assertEquals(0x25, arrowMap["←"])
        assertEquals(0x26, arrowMap["↑"])
        assertEquals(0x28, arrowMap["↓"])
        assertEquals(0x27, arrowMap["→"])

        assertEquals(12, PcVirtualKeys.FUNCTION_KEYS.size)
        for (n in 1..12) {
            val fn = PcVirtualKeys.FUNCTION_KEYS[n - 1]
            assertEquals("F$n", fn.label)
            assertEquals(0x70 + (n - 1), fn.vkCode)
        }

        val shortcutLabels = PcVirtualKeys.COMMON_SHORTCUTS.map { it.label }
        assertEquals(
            listOf("Ctrl+C", "Ctrl+V", "Ctrl+X", "Ctrl+A", "Ctrl+Z", "Alt+Tab", "Win+D", "Ctrl+Shift+Esc"),
            shortcutLabels
        )
        val winD = PcVirtualKeys.COMMON_SHORTCUTS.first { it.label == "Win+D" }
        assertEquals(listOf(PcModifier.WIN), winD.modifiers)
        assertEquals(0x44, winD.keyVk)
        val altTab = PcVirtualKeys.COMMON_SHORTCUTS.first { it.label == "Alt+Tab" }
        assertEquals(listOf(PcModifier.ALT), altTab.modifiers)
        assertEquals(0x09, altTab.keyVk)
    }
}
