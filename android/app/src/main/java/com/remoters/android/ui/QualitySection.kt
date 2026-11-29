package com.remoters.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.video.VideoDecoder

@Composable
internal fun ResolutionChoice.labelText(nativeSize: NativeDisplaySize): String = when (this) {
    ResolutionChoice.Native -> "${stringResource(R.string.opt_native_short)} ${nativeSize.width}×${nativeSize.height}"
    ResolutionChoice.Auto -> stringResource(R.string.opt_auto)
    ResolutionChoice.Fhd -> stringResource(R.string.opt_1080p)
    ResolutionChoice.Qhd -> stringResource(R.string.opt_1440p)
}

internal fun formatAdvancedOptionsSummary(
    resolutionLabel: String,
    codecPref: Int,
    hdrEnabled: Boolean,
    maxFps: Int,
    bitrateMbps: Int,
    autoLabel: String,
    hz120Label: String
): String {
    val codecLabel = when (codecPref) {
        1 -> "H.264"
        2 -> "HEVC"
        3 -> "AV1"
        else -> autoLabel
    }
    val fpsLabel = when (maxFps) {
        60 -> "60 Hz"
        90 -> "90 Hz"
        120 -> hz120Label
        else -> autoLabel
    }
    val parts = mutableListOf(resolutionLabel, codecLabel, fpsLabel)
    if (hdrEnabled) parts.add("HDR")
    if (bitrateMbps > 0) parts.add("${bitrateMbps}M")
    return parts.joinToString(" · ")
}

@Composable
internal fun AdvancedOptionsCard(
    nativeDisplaySize: NativeDisplaySize,
    resolutionChoice: ResolutionChoice,
    onResolutionChange: (ResolutionChoice) -> Unit,
    codecPref: Int,
    onCodecChange: (Int) -> Unit,
    hdrEnabled: Boolean,
    onHdrChange: (Boolean) -> Unit,
    maxFps: Int,
    onFpsChange: (Int) -> Unit,
    bitrateMbps: Int,
    onBitrateChange: (Int) -> Unit,
    framePacingMode: VideoDecoder.FramePacingMode,
    onFramePacingChange: (VideoDecoder.FramePacingMode) -> Unit,
    modifier: Modifier = Modifier,
    initiallyExpanded: Boolean = false
) {
    val colors = LocalRemotersColors.current
    var expanded by rememberSaveable { mutableStateOf(initiallyExpanded) }

    Column(modifier = modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .heightIn(min = 40.dp)
                .clip(RoundedCornerShape(6.dp))
                .clickable { expanded = !expanded }
                .padding(horizontal = 2.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Text(
                text = stringResource(R.string.advanced_options_title),
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = if (expanded) colors.ink else colors.muted,
                maxLines = 1
            )
            Icon(
                imageVector = if (expanded) {
                    Icons.Rounded.KeyboardArrowUp
                } else {
                    Icons.Rounded.KeyboardArrowDown
                },
                contentDescription = null,
                tint = if (expanded) colors.ink else colors.muted,
                modifier = Modifier.size(16.dp)
            )
        }

        AnimatedVisibility(
            visible = expanded,
            enter = fadeIn() + expandVertically(),
            exit = fadeOut() + shrinkVertically()
        ) {
            StreamQualityControls(
                nativeDisplaySize = nativeDisplaySize,
                resolutionChoice = resolutionChoice,
                onResolutionChange = onResolutionChange,
                codecPref = codecPref,
                onCodecChange = onCodecChange,
                hdrEnabled = hdrEnabled,
                onHdrChange = onHdrChange,
                maxFps = maxFps,
                onFpsChange = onFpsChange,
                bitrateMbps = bitrateMbps,
                onBitrateChange = onBitrateChange,
                framePacingMode = framePacingMode,
                onFramePacingChange = onFramePacingChange
            )
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun StreamQualityControls(
    nativeDisplaySize: NativeDisplaySize,
    resolutionChoice: ResolutionChoice,
    onResolutionChange: (ResolutionChoice) -> Unit,
    codecPref: Int,
    onCodecChange: (Int) -> Unit,
    hdrEnabled: Boolean,
    onHdrChange: (Boolean) -> Unit,
    maxFps: Int,
    onFpsChange: (Int) -> Unit,
    bitrateMbps: Int,
    onBitrateChange: (Int) -> Unit,
    framePacingMode: VideoDecoder.FramePacingMode,
    onFramePacingChange: (VideoDecoder.FramePacingMode) -> Unit
) {
    val colors = LocalRemotersColors.current
    val autoLabel = stringResource(R.string.opt_auto)

    Column(
        modifier = Modifier.padding(top = 4.dp, bottom = 10.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                text = stringResource(R.string.quality_display_resolution),
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
                color = colors.muted
            )
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                ResolutionChoice.entries.forEach { option ->
                    CompactChip(
                        label = option.labelText(nativeDisplaySize),
                        selected = resolutionChoice == option,
                        onClick = { onResolutionChange(option) }
                    )
                }
            }
        }

        ChipSelectorRow(
            label = stringResource(R.string.quality_codec),
            options = listOf(0 to autoLabel, 3 to "AV1", 2 to "HEVC", 1 to "H.264"),
            selected = codecPref,
            onSelect = onCodecChange
        )

        ChipSelectorRow(
            label = stringResource(R.string.quality_dynamic_range),
            options = listOf(
                false to stringResource(R.string.opt_sdr),
                true to stringResource(R.string.opt_hdr_10bit)
            ),
            selected = hdrEnabled,
            onSelect = onHdrChange
        )

        ChipSelectorRow(
            label = stringResource(R.string.quality_max_fps),
            options = listOf(
                0 to autoLabel,
                60 to "60",
                90 to "90",
                120 to stringResource(R.string.opt_120_hz)
            ),
            selected = maxFps,
            onSelect = onFpsChange
        )

        ChipSelectorRow(
            label = stringResource(R.string.quality_bitrate),
            options = listOf(
                0 to autoLabel,
                25 to "25M",
                50 to "50M",
                80 to "80M",
                100 to "100M"
            ),
            selected = bitrateMbps,
            onSelect = onBitrateChange
        )

        ChipSelectorRow(
            label = stringResource(R.string.quality_frame_pacing),
            options = listOf(
                VideoDecoder.FramePacingMode.LOWEST_LATENCY to stringResource(R.string.opt_low_latency),
                VideoDecoder.FramePacingMode.BALANCED to stringResource(R.string.opt_balanced)
            ),
            selected = framePacingMode,
            onSelect = onFramePacingChange
        )
    }
}
