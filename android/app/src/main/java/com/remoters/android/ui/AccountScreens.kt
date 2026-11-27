package com.remoters.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.nativebridge.NativeBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

@Composable
internal fun AccountTab(
    session: SavedAccountSession,
    onSessionUpdated: (SavedAccountSession) -> Unit,
    onServerUrlChanged: (String) -> Unit,
    onSignOut: () -> Unit
) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var serverUrl by remember(session.serverUrl) { mutableStateOf(session.serverUrl) }
    var isRegisterMode by remember { mutableStateOf(false) }
    var username by remember { mutableStateOf(session.username) }
    var displayName by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var loading by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(colors.canvas)
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 24.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        if (session.token.isNotBlank()) {
            val primaryName = session.displayName.ifBlank { session.username }
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Text(
                        text = primaryName,
                        fontSize = 20.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = colors.ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    StatusDot(online = true, sharing = true, size = 6.dp)
                    Text(
                        text = stringResource(R.string.status_online),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = colors.online
                    )
                }
                if (session.username.isNotBlank() && primaryName != session.username) {
                    Text(
                        text = "@${session.username}",
                        fontSize = 13.sp,
                        color = colors.muted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }

            HorizontalDivider(thickness = 1.dp, color = colors.border)

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 2.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = stringResource(R.string.field_server_url),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = colors.muted
                )
                Spacer(Modifier.padding(horizontal = 6.dp))
                Text(
                    text = session.serverUrl,
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    color = colors.ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    textAlign = TextAlign.End,
                    modifier = Modifier.weight(1f)
                )
            }

            HorizontalDivider(thickness = 1.dp, color = colors.border)

            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(6.dp))
                    .clickable(onClick = onSignOut)
                    .padding(vertical = 6.dp)
            ) {
                Text(
                    text = stringResource(R.string.action_sign_out),
                    color = colors.danger,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium
                )
            }
        } else {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = if (isRegisterMode) {
                        stringResource(R.string.account_create_title)
                    } else {
                        stringResource(R.string.account_sign_in_title)
                    },
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    letterSpacing = (-0.3).sp,
                    color = colors.ink
                )

                Row(
                    modifier = Modifier
                        .clip(RoundedCornerShape(8.dp))
                        .background(colors.surface)
                        .border(1.dp, colors.border, RoundedCornerShape(8.dp))
                        .padding(3.dp),
                    horizontalArrangement = Arrangement.spacedBy(2.dp)
                ) {
                    AuthModePill(
                        label = stringResource(R.string.action_sign_in),
                        selected = !isRegisterMode,
                        enabled = !loading,
                        onClick = { isRegisterMode = false; error = null }
                    )
                    AuthModePill(
                        label = stringResource(R.string.action_register),
                        selected = isRegisterMode,
                        enabled = !loading,
                        onClick = { isRegisterMode = true; error = null }
                    )
                }
            }

            RemotersField(
                value = serverUrl,
                onValueChange = {
                    serverUrl = it
                    onServerUrlChanged(it)
                },
                label = stringResource(R.string.field_server_url),
                placeholder = AccountPreferences.DEFAULT_SERVER_URL,
                monospace = true
            )
            RemotersField(
                value = username,
                onValueChange = { username = it; error = null },
                label = stringResource(R.string.field_username),
                placeholder = stringResource(R.string.field_username_placeholder)
            )
            if (isRegisterMode) {
                RemotersField(
                    value = displayName,
                    onValueChange = { displayName = it },
                    label = stringResource(R.string.field_display_name),
                    placeholder = stringResource(R.string.field_display_name_placeholder),
                    ascii = false
                )
            }
            RemotersField(
                value = password,
                onValueChange = { password = it; error = null },
                label = stringResource(R.string.field_password),
                placeholder = "••••••••",
                isPassword = true
            )

            if (error != null) {
                NoticeBanner(message = error!!, isError = true)
            }

            CompactPrimaryButton(
                label = when {
                    loading -> stringResource(R.string.status_working)
                    isRegisterMode -> stringResource(R.string.action_register)
                    else -> stringResource(R.string.action_sign_in)
                },
                enabled = !loading,
                height = 44.dp,
                shape = RoundedCornerShape(8.dp),
                modifier = Modifier.fillMaxWidth(),
                onClick = {
                    scope.launch {
                        loading = true
                        error = null
                        val trimmedUrl = serverUrl.trim()
                        val result = withContext(Dispatchers.IO) {
                            runCatching {
                                if (isRegisterMode) {
                                    NativeBridge.accountRegister(
                                        trimmedUrl,
                                        username.trim(),
                                        displayName.trim().ifBlank { username.trim() },
                                        password
                                    )
                                } else {
                                    NativeBridge.accountLogin(
                                        trimmedUrl,
                                        username.trim(),
                                        password
                                    )
                                }
                            }.fold(
                                onSuccess = { JsonParsers.parseAuthSession(it, trimmedUrl) },
                                onFailure = { Result.failure(it) }
                            )
                        }
                        result.onSuccess {
                            password = ""
                            onSessionUpdated(it)
                        }.onFailure {
                            error = it.message ?: context.getString(R.string.err_auth_failed)
                        }
                        loading = false
                    }
                }
            )
        }
    }
}

@Composable
private fun AuthModePill(
    label: String,
    selected: Boolean,
    enabled: Boolean,
    onClick: () -> Unit
) {
    val colors = LocalRemotersColors.current
    Surface(
        modifier = Modifier
            .height(26.dp)
            .clip(RoundedCornerShape(6.dp))
            .clickable(enabled = enabled, onClick = onClick),
        shape = RoundedCornerShape(6.dp),
        color = if (selected) colors.canvas else Color.Transparent,
        border = if (selected) BorderStroke(1.dp, colors.border) else null,
        shadowElevation = 0.dp
    ) {
        Box(
            modifier = Modifier.padding(horizontal = 10.dp),
            contentAlignment = Alignment.Center
        ) {
            Text(
                text = label,
                fontSize = 11.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                color = if (selected) colors.ink else colors.muted
            )
        }
    }
}
