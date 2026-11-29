package com.remoters.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.BrightnessAuto
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.DarkMode
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.LightMode
import androidx.compose.material.icons.rounded.SystemUpdate
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.update.AppUpdateRelease
import com.remoters.android.update.AppUpdateUiState
import java.io.File
import java.util.Locale
import kotlin.math.roundToInt

@Composable
private fun AppThemeMode.labelText(): String = when (this) {
    AppThemeMode.SYSTEM -> stringResource(R.string.theme_system)
    AppThemeMode.LIGHT -> stringResource(R.string.theme_light)
    AppThemeMode.DARK -> stringResource(R.string.theme_dark)
}

private fun AppThemeMode.iconVector(): ImageVector = when (this) {
    AppThemeMode.SYSTEM -> Icons.Rounded.BrightnessAuto
    AppThemeMode.LIGHT -> Icons.Rounded.LightMode
    AppThemeMode.DARK -> Icons.Rounded.DarkMode
}

@Composable
internal fun ThemePickerPill(
    currentTheme: AppThemeMode,
    onSelectTheme: (AppThemeMode) -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = LocalRemotersColors.current
    val pickerDesc = stringResource(R.string.theme_picker_desc)
    var expanded by remember { mutableStateOf(false) }

    Box(modifier = modifier) {
        Box(
            contentAlignment = Alignment.Center,
            modifier = Modifier
                .size(40.dp)
                .clip(RoundedCornerShape(6.dp))
                .background(if (expanded) colors.surfaceHover else colors.sidebar)
                .clickable { expanded = !expanded }
                .semantics { contentDescription = pickerDesc }
        ) {
            Icon(
                imageVector = currentTheme.iconVector(),
                contentDescription = null,
                tint = if (expanded) colors.ink else colors.muted,
                modifier = Modifier.size(17.dp)
            )
        }

        DropdownMenu(
            expanded = expanded,
            onDismissRequest = { expanded = false },
            shape = RoundedCornerShape(8.dp),
            containerColor = colors.canvas,
            tonalElevation = 0.dp,
            shadowElevation = 4.dp,
            border = BorderStroke(1.dp, colors.border)
        ) {
            AppThemeMode.entries.forEach { mode ->
                val selected = mode == currentTheme
                DropdownMenuItem(
                    modifier = Modifier
                        .padding(horizontal = 4.dp, vertical = 1.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(if (selected) colors.surface else colors.canvas),
                    leadingIcon = {
                        Icon(
                            imageVector = mode.iconVector(),
                            contentDescription = null,
                            tint = if (selected) colors.ink else colors.muted,
                            modifier = Modifier.size(16.dp)
                        )
                    },
                    text = {
                        Text(
                            text = mode.labelText(),
                            fontSize = 12.sp,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                            color = colors.ink
                        )
                    },
                    trailingIcon = if (selected) {
                        {
                            Icon(
                                imageVector = Icons.Rounded.Check,
                                contentDescription = null,
                                tint = colors.ink,
                                modifier = Modifier.size(14.dp)
                            )
                        }
                    } else {
                        null
                    },
                    onClick = {
                        expanded = false
                        onSelectTheme(mode)
                    }
                )
            }
        }
    }
}

@Composable
internal fun AppSettingsAndUpdateSection(
    currentTheme: AppThemeMode,
    onSelectTheme: (AppThemeMode) -> Unit,
    currentVersion: String,
    updateState: AppUpdateUiState,
    onCheckUpdates: () -> Unit,
    onDownloadAndInstall: (AppUpdateRelease) -> Unit,
    onInstallReady: (AppUpdateRelease, File) -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = LocalRemotersColors.current

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(14.dp)
    ) {
        HorizontalDivider(thickness = 1.dp, color = colors.border)

        // Appearance / Theme Switcher
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                text = stringResource(R.string.section_appearance),
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
                color = colors.ink
            )
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(colors.surface)
                    .border(1.dp, colors.border, RoundedCornerShape(8.dp))
                    .padding(3.dp),
                horizontalArrangement = Arrangement.spacedBy(3.dp)
            ) {
                AppThemeMode.entries.forEach { mode ->
                    val selected = mode == currentTheme
                    Row(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 38.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (selected) colors.canvas else Color.Transparent)
                            .clickable { onSelectTheme(mode) }
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterHorizontally)
                    ) {
                        Icon(
                            imageVector = mode.iconVector(),
                            contentDescription = null,
                            tint = if (selected) colors.ink else colors.muted,
                            modifier = Modifier.size(14.dp)
                        )
                        Text(
                            text = mode.labelText(),
                            fontSize = 12.sp,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                            color = if (selected) colors.ink else colors.muted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
            }
        }

        // App Updates Card
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(colors.surface)
                .border(1.dp, colors.border, RoundedCornerShape(8.dp))
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    modifier = Modifier.weight(1f)
                ) {
                    Icon(
                        imageVector = Icons.Rounded.SystemUpdate,
                        contentDescription = null,
                        tint = colors.ink,
                        modifier = Modifier.size(16.dp)
                    )
                    Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
                        Text(
                            text = stringResource(R.string.section_app_updates),
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = colors.ink
                        )
                        Text(
                            text = stringResource(R.string.update_current_version, currentVersion),
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = colors.muted
                        )
                    }
                }

                val isBusy = updateState is AppUpdateUiState.Checking ||
                    updateState is AppUpdateUiState.Downloading ||
                    updateState is AppUpdateUiState.Verifying
                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier
                        .heightIn(min = 38.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(colors.canvas)
                        .border(1.dp, colors.border, RoundedCornerShape(6.dp))
                        .clickable(enabled = !isBusy, onClick = onCheckUpdates)
                        .padding(horizontal = 10.dp, vertical = 6.dp)
                ) {
                    if (updateState is AppUpdateUiState.Checking) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            CircularProgressIndicator(
                                color = colors.ink,
                                strokeWidth = 1.8.dp,
                                modifier = Modifier.size(13.dp)
                            )
                            Text(
                                text = stringResource(R.string.update_checking),
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                color = colors.muted
                            )
                        }
                    } else {
                        Text(
                            text = stringResource(R.string.action_check_updates),
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            color = if (isBusy) colors.subtle else colors.ink
                        )
                    }
                }
            }

            when (updateState) {
                AppUpdateUiState.Idle,
                AppUpdateUiState.Checking -> Unit

                is AppUpdateUiState.UpToDate -> {
                    Text(
                        text = stringResource(R.string.update_up_to_date, updateState.currentVersion),
                        fontSize = 12.sp,
                        color = colors.online
                    )
                }

                is AppUpdateUiState.Available -> {
                    UpdateReleaseDetails(release = updateState.release)
                    UpdateActionButton(
                        label = stringResource(R.string.action_download_install),
                        onClick = { onDownloadAndInstall(updateState.release) }
                    )
                }

                is AppUpdateUiState.Downloading -> {
                    UpdateReleaseDetails(release = updateState.release)
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(
                                text = stringResource(
                                    R.string.update_downloading_progress,
                                    formatMegabytes(updateState.bytesRead),
                                    if (updateState.totalBytes > 0L) {
                                        formatMegabytes(updateState.totalBytes)
                                    } else {
                                        "—"
                                    }
                                ),
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                color = colors.muted
                            )
                            if (updateState.totalBytes > 0L) {
                                Text(
                                    text = "${(updateState.progress * 100f).roundToInt()}%",
                                    fontSize = 11.sp,
                                    fontFamily = FontFamily.Monospace,
                                    fontWeight = FontWeight.SemiBold,
                                    color = colors.ink
                                )
                            }
                        }
                        if (updateState.totalBytes > 0L) {
                            LinearProgressIndicator(
                                progress = { updateState.progress },
                                color = colors.ctaBg,
                                trackColor = colors.border,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(5.dp)
                                    .clip(RoundedCornerShape(3.dp))
                            )
                        } else {
                            LinearProgressIndicator(
                                color = colors.ctaBg,
                                trackColor = colors.border,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(5.dp)
                                    .clip(RoundedCornerShape(3.dp))
                            )
                        }
                    }
                }

                is AppUpdateUiState.Verifying -> {
                    UpdateReleaseDetails(release = updateState.release)
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        CircularProgressIndicator(
                            color = colors.ink,
                            strokeWidth = 2.dp,
                            modifier = Modifier.size(14.dp)
                        )
                        Text(
                            text = stringResource(R.string.update_verifying_sha256),
                            fontSize = 12.sp,
                            color = colors.muted
                        )
                    }
                }

                is AppUpdateUiState.PermissionRequired -> {
                    UpdateReleaseDetails(release = updateState.release)
                    NoticeBanner(
                        message = stringResource(R.string.update_unknown_sources_hint),
                        isError = false
                    )
                    UpdateActionButton(
                        label = stringResource(R.string.action_allow_install_permission),
                        onClick = { onInstallReady(updateState.release, updateState.apkFile) }
                    )
                }

                is AppUpdateUiState.ReadyToInstall -> {
                    UpdateReleaseDetails(release = updateState.release)
                    UpdateActionButton(
                        label = stringResource(R.string.action_install_now),
                        onClick = { onInstallReady(updateState.release, updateState.apkFile) }
                    )
                }

                is AppUpdateUiState.Error -> {
                    NoticeBanner(message = updateState.message, isError = true)
                    if (updateState.release != null) {
                        UpdateActionButton(
                            label = stringResource(R.string.action_download_install),
                            onClick = { onDownloadAndInstall(updateState.release) }
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun UpdateReleaseDetails(release: AppUpdateRelease) {
    val colors = LocalRemotersColors.current
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Text(
                text = stringResource(R.string.update_available_version, release.version),
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                color = colors.ink
            )
            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(4.dp))
                    .background(colors.canvas)
                    .border(1.dp, colors.border, RoundedCornerShape(4.dp))
                    .padding(horizontal = 6.dp, vertical = 2.dp)
            ) {
                Text(
                    text = release.mirror.displayName,
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    color = colors.muted
                )
            }
        }
        if (release.releaseNotes.isNotBlank()) {
            Text(
                text = release.releaseNotes,
                fontSize = 12.sp,
                color = colors.muted,
                maxLines = 6,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
private fun UpdateActionButton(
    label: String,
    onClick: () -> Unit
) {
    val colors = LocalRemotersColors.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(40.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(colors.ctaBg)
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally)
    ) {
        Icon(
            imageVector = Icons.Rounded.Download,
            contentDescription = null,
            tint = colors.ctaText,
            modifier = Modifier.size(16.dp)
        )
        Text(
            text = label,
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            color = colors.ctaText,
            maxLines = 1
        )
    }
}

private fun formatMegabytes(bytes: Long): String {
    if (bytes <= 0L) return "0.0 MB"
    val mb = bytes.toDouble() / (1024.0 * 1024.0)
    return String.format(Locale.US, "%.1f MB", mb)
}
