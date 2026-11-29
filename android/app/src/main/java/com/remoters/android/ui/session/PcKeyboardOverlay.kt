package com.remoters.android.ui.session

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.Backspace
import androidx.compose.material.icons.automirrored.rounded.KeyboardReturn
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.input.PcModifier
import com.remoters.android.input.PcShortcut
import com.remoters.android.input.PcVirtualKeys
import com.remoters.android.input.StickyModifierState
import com.remoters.android.ui.RemotersColors

private val KeycapFace = Color(0xFF1C222E)
private val KeycapBorder = Color(0xFF2F384A)

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun PcKeyboardOverlay(
    modifierStates: Map<PcModifier, StickyModifierState>,
    onTapModifier: (PcModifier) -> Unit,
    onSendKey: (vkCode: Int) -> Unit,
    onSendShortcut: (PcShortcut) -> Unit,
    onOpenSoftKeyboard: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
    quickShortcuts: List<PcShortcut> = PcVirtualKeys.DEFAULT_QUICK_SHORTCUTS,
    onToggleQuickShortcut: ((shortcutId: String) -> Unit)? = null,
    onResetQuickShortcuts: (() -> Unit)? = null
) {
    var showFunctionRow by rememberSaveable { mutableStateOf(false) }
    var editingShortcuts by rememberSaveable { mutableStateOf(false) }
    val imeVisible = WindowInsets.isImeVisible

    Surface(
        shape = RoundedCornerShape(8.dp),
        color = RemotersColors.SessionGlassPanel,
        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
        shadowElevation = 10.dp,
        modifier = modifier
            .imePadding()
            .navigationBarsPadding()
            .padding(horizontal = 10.dp, vertical = if (imeVisible) 4.dp else 8.dp)
            .widthIn(max = 720.dp)
            .fillMaxWidth()
    ) {
        if (imeVisible) {
            // Compact single-row modifier, quick-shortcuts & quick-key strip while system IME is open
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp)
            ) {
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    quickShortcuts.forEach { shortcut ->
                        PcShortcutChip(
                            label = shortcut.label,
                            onClick = { onSendShortcut(shortcut) }
                        )
                    }
                    Box(
                        modifier = Modifier
                            .padding(horizontal = 2.dp)
                            .width(1.dp)
                            .height(22.dp)
                            .background(RemotersColors.SessionGlassDivider)
                    )
                    PcModifier.entries.forEach { mod ->
                        StickyModifierKeycap(
                            label = mod.label,
                            state = modifierStates[mod] ?: StickyModifierState.IDLE,
                            onClick = { onTapModifier(mod) }
                        )
                    }
                    Box(
                        modifier = Modifier
                            .padding(horizontal = 2.dp)
                            .width(1.dp)
                            .height(22.dp)
                            .background(RemotersColors.SessionGlassDivider)
                    )
                    PcVirtualKeys.SPECIAL_KEYS.forEach { key ->
                        PcKeycap(
                            label = key.label,
                            onClick = { onSendKey(key.vkCode) },
                            horizontalPadding = 10.dp
                        )
                    }
                    PcVirtualKeys.ARROW_KEYS.forEach { arrow ->
                        PcKeycap(
                            label = arrow.label,
                            onClick = { onSendKey(arrow.vkCode) },
                            horizontalPadding = 12.dp
                        )
                    }
                }

                SoftKeyboardToggleButton(
                    active = true,
                    onClick = onOpenSoftKeyboard
                )

                PcKeyboardCloseButton(onClick = onClose)
            }
            return@Surface
        }

        Column(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 9.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            // Row 1: Customizable one-tap Quick Shortcuts + Customize + F1-F12 + System IME + Close
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    quickShortcuts.forEach { shortcut ->
                        PcShortcutChip(
                            label = shortcut.label,
                            onClick = { onSendShortcut(shortcut) }
                        )
                    }
                }

                if (onToggleQuickShortcut != null) {
                    Box(
                        contentAlignment = Alignment.Center,
                        modifier = Modifier
                            .size(38.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (editingShortcuts) RemotersColors.Accent else KeycapFace)
                            .border(
                                width = 1.dp,
                                color = if (editingShortcuts) RemotersColors.Accent else KeycapBorder,
                                shape = RoundedCornerShape(6.dp)
                            )
                            .clickable { editingShortcuts = !editingShortcuts }
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Tune,
                            contentDescription = stringResource(R.string.cd_customize_shortcuts),
                            tint = if (editingShortcuts) Color.White else RemotersColors.SessionGlassMuted,
                            modifier = Modifier.size(16.dp)
                        )
                    }
                }

                PcKeycap(
                    label = stringResource(R.string.pc_kb_fn_row),
                    active = showFunctionRow,
                    onClick = { showFunctionRow = !showFunctionRow },
                    horizontalPadding = 10.dp
                )

                SoftKeyboardToggleButton(
                    active = false,
                    onClick = onOpenSoftKeyboard
                )

                PcKeyboardCloseButton(onClick = onClose)
            }

            if (editingShortcuts && onToggleQuickShortcut != null) {
                val activeIds = quickShortcuts.map { it.id }.toSet()
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = stringResource(R.string.quick_shortcuts_customize_label),
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Medium,
                        color = RemotersColors.SessionGlassMuted,
                        modifier = Modifier.padding(end = 2.dp)
                    )
                    PcVirtualKeys.ALL_QUICK_SHORTCUTS.forEach { candidate ->
                        val active = candidate.id in activeIds
                        PcShortcutChip(
                            label = candidate.label,
                            active = active,
                            onClick = { onToggleQuickShortcut(candidate.id) }
                        )
                    }
                    if (onResetQuickShortcuts != null) {
                        PcKeycap(
                            label = stringResource(R.string.action_reset),
                            onClick = onResetQuickShortcuts,
                            horizontalPadding = 9.dp,
                            height = 36.dp
                        )
                    }
                }
            }

            // Toggleable F1-F12 row
            if (showFunctionRow) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    PcVirtualKeys.FUNCTION_KEYS.forEach { key ->
                        PcKeycap(
                            label = key.label,
                            onClick = { onSendKey(key.vkCode) },
                            horizontalPadding = 10.dp
                        )
                    }
                }
            }

            HorizontalDivider(thickness = 1.dp, color = RemotersColors.SessionGlassDivider)

            // Row 2: Sticky Modifiers + PC Special Navigation Keys
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(5.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                PcModifier.entries.forEach { mod ->
                    StickyModifierKeycap(
                        label = mod.label,
                        state = modifierStates[mod] ?: StickyModifierState.IDLE,
                        onClick = { onTapModifier(mod) }
                    )
                }

                Box(
                    modifier = Modifier
                        .padding(horizontal = 2.dp)
                        .width(1.dp)
                        .height(22.dp)
                        .background(RemotersColors.SessionGlassDivider)
                )

                PcVirtualKeys.SPECIAL_KEYS.forEach { key ->
                    PcKeycap(
                        label = key.label,
                        onClick = { onSendKey(key.vkCode) },
                        horizontalPadding = 10.dp
                    )
                }
            }

            // Row 3: Quick Backspace / Space / Enter + Arrow Cluster (← ↑ ↓ →)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp)
            ) {
                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier
                        .height(40.dp)
                        .widthIn(min = 44.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(KeycapFace)
                        .border(1.dp, KeycapBorder, RoundedCornerShape(6.dp))
                        .clickable { onSendKey(PcVirtualKeys.VK_BACK) }
                        .padding(horizontal = 12.dp)
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.Backspace,
                        contentDescription = stringResource(R.string.cd_backspace),
                        tint = RemotersColors.SessionGlassInk,
                        modifier = Modifier.size(16.dp)
                    )
                }

                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier
                        .weight(1f)
                        .height(40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(KeycapFace)
                        .border(1.dp, KeycapBorder, RoundedCornerShape(6.dp))
                        .clickable { onSendKey(PcVirtualKeys.VK_SPACE) }
                        .padding(horizontal = 10.dp)
                ) {
                    Text(
                        text = stringResource(R.string.pc_kb_space),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = RemotersColors.SessionGlassMuted,
                        maxLines = 1
                    )
                }

                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier
                        .height(40.dp)
                        .widthIn(min = 44.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(KeycapFace)
                        .border(1.dp, KeycapBorder, RoundedCornerShape(6.dp))
                        .clickable { onSendKey(PcVirtualKeys.VK_RETURN) }
                        .padding(horizontal = 12.dp)
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.KeyboardReturn,
                        contentDescription = stringResource(R.string.cd_enter),
                        tint = RemotersColors.SessionGlassInk,
                        modifier = Modifier.size(16.dp)
                    )
                }

                Spacer(Modifier.width(2.dp))

                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    PcVirtualKeys.ARROW_KEYS.forEach { arrow ->
                        PcKeycap(
                            label = arrow.label,
                            onClick = { onSendKey(arrow.vkCode) },
                            horizontalPadding = 13.dp,
                            height = 40.dp
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SoftKeyboardToggleButton(
    active: Boolean,
    onClick: () -> Unit
) {
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = if (active) RemotersColors.Accent else KeycapFace,
        border = BorderStroke(1.dp, if (active) RemotersColors.Accent else KeycapBorder),
        shadowElevation = 0.dp,
        modifier = Modifier
            .height(38.dp)
            .clip(RoundedCornerShape(6.dp))
            .clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)
        ) {
            Icon(
                imageVector = Icons.Rounded.Keyboard,
                contentDescription = stringResource(R.string.cd_soft_keyboard),
                tint = if (active) Color.White else RemotersColors.SessionGlassInk,
                modifier = Modifier.size(15.dp)
            )
            Text(
                text = stringResource(R.string.pc_kb_ime_btn),
                fontSize = 11.sp,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                color = if (active) Color.White else RemotersColors.SessionGlassInk,
                maxLines = 1
            )
        }
    }
}

@Composable
private fun PcKeyboardCloseButton(onClick: () -> Unit) {
    Box(
        contentAlignment = Alignment.Center,
        modifier = Modifier
            .size(38.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(KeycapFace)
            .border(1.dp, KeycapBorder, RoundedCornerShape(6.dp))
            .clickable(onClick = onClick)
    ) {
        Icon(
            imageVector = Icons.Rounded.Close,
            contentDescription = stringResource(R.string.cd_collapse),
            tint = RemotersColors.SessionGlassMuted,
            modifier = Modifier.size(16.dp)
        )
    }
}

@Composable
private fun StickyModifierKeycap(
    label: String,
    state: StickyModifierState,
    onClick: () -> Unit
) {
    val latched = state == StickyModifierState.LATCHED
    val locked = state == StickyModifierState.LOCKED
    val active = state != StickyModifierState.IDLE

    val bgColor = when {
        locked -> RemotersColors.Online.copy(alpha = 0.18f)
        latched -> RemotersColors.Accent.copy(alpha = 0.24f)
        else -> KeycapFace
    }
    val borderColor = when {
        locked -> RemotersColors.Online
        latched -> RemotersColors.Accent
        else -> KeycapBorder
    }

    Box(
        modifier = Modifier
            .height(38.dp)
            .widthIn(min = 44.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(bgColor)
            .drawWithContent {
                drawContent()
                if (locked) {
                    drawRect(
                        color = RemotersColors.Online,
                        topLeft = Offset.Zero,
                        size = Size(size.width, 3.dp.toPx())
                    )
                }
            }
            .border(1.dp, borderColor, RoundedCornerShape(6.dp))
            .clickable(onClick = onClick)
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            modifier = Modifier
                .align(Alignment.Center)
                .padding(horizontal = 11.dp)
        ) {
            Text(
                text = label,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                color = if (active) Color.White else RemotersColors.SessionGlassInk,
                maxLines = 1
            )
            when (state) {
                StickyModifierState.LOCKED -> {
                    Icon(
                        imageVector = Icons.Rounded.Lock,
                        contentDescription = null,
                        tint = RemotersColors.Online,
                        modifier = Modifier.size(11.dp)
                    )
                }
                StickyModifierState.LATCHED -> {
                    Box(
                        modifier = Modifier
                            .size(5.dp)
                            .clip(CircleShape)
                            .background(RemotersColors.Accent)
                    )
                }
                StickyModifierState.IDLE -> Unit
            }
        }
    }
}

@Composable
private fun PcKeycap(
    label: String,
    onClick: () -> Unit,
    active: Boolean = false,
    horizontalPadding: Dp = 10.dp,
    height: Dp = 38.dp
) {
    Box(
        contentAlignment = Alignment.Center,
        modifier = Modifier
            .height(height)
            .widthIn(min = 40.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(if (active) RemotersColors.Accent else KeycapFace)
            .border(
                width = 1.dp,
                color = if (active) RemotersColors.Accent else KeycapBorder,
                shape = RoundedCornerShape(6.dp)
            )
            .clickable(onClick = onClick)
            .padding(horizontal = horizontalPadding)
    ) {
        Text(
            text = label,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
            color = if (active) Color.White else RemotersColors.SessionGlassInk,
            maxLines = 1
        )
    }
}

@Composable
private fun PcShortcutChip(
    label: String,
    onClick: () -> Unit,
    active: Boolean = false
) {
    Box(
        contentAlignment = Alignment.Center,
        modifier = Modifier
            .height(36.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(if (active) RemotersColors.Accent else RemotersColors.SessionGlassInset)
            .border(
                width = 1.dp,
                color = if (active) RemotersColors.Accent else KeycapBorder,
                shape = RoundedCornerShape(6.dp)
            )
            .clickable(onClick = onClick)
            .padding(horizontal = 11.dp)
    ) {
        Text(
            text = label,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
            color = if (active) Color.White else RemotersColors.SessionGlassInk,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis
        )
    }
}
