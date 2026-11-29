package com.remoters.android.ui

import android.graphics.BitmapFactory
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.displayCutoutPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalInspectionMode
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.BuildConfig
import com.remoters.android.R
import com.remoters.android.nativebridge.NativeBridge
import com.remoters.android.update.AppUpdateRelease
import com.remoters.android.update.AppUpdateUiState
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

private enum class AccountSubTab {
    Security,
    Sessions,
    Audit,
    Invites
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun AccountTab(
    session: SavedAccountSession,
    onSessionUpdated: (SavedAccountSession) -> Unit,
    onServerUrlChanged: (String) -> Unit,
    onSignOut: () -> Unit,
    initialFormState: AuthFormState = AuthFormState(),
    initialTotpSetup: TotpSetupInfo? = null,
    currentTheme: AppThemeMode = AppThemeMode.SYSTEM,
    onSelectTheme: (AppThemeMode) -> Unit = {},
    currentVersion: String = BuildConfig.VERSION_NAME,
    updateState: AppUpdateUiState = AppUpdateUiState.Idle,
    onCheckUpdates: () -> Unit = {},
    onDownloadAndInstall: (AppUpdateRelease) -> Unit = {},
    onInstallReady: (AppUpdateRelease, File) -> Unit = { _, _ -> }
) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var serverUrl by remember(session.serverUrl) { mutableStateOf(session.serverUrl) }
    var formState by remember(initialFormState) { mutableStateOf(initialFormState) }
    var username by remember { mutableStateOf(session.username) }
    var displayName by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var loading by remember { mutableStateOf(false) }

    if (session.token.isNotBlank()) {
        SignedInAccountContent(
            session = session,
            onSessionUpdated = onSessionUpdated,
            onSignOut = {
                val url = session.serverUrl
                val tok = session.token
                scope.launch(Dispatchers.IO) {
                    runCatching { NativeBridge.accountLogout(url, tok) }
                }
                onSignOut()
            },
            initialTotpSetup = initialTotpSetup,
            currentTheme = currentTheme,
            onSelectTheme = onSelectTheme,
            currentVersion = currentVersion,
            updateState = updateState,
            onCheckUpdates = onCheckUpdates,
            onDownloadAndInstall = onDownloadAndInstall,
            onInstallReady = onInstallReady
        )
        return
    }

    fun submitAuth() {
        if (loading) return
        scope.launch {
            loading = true
            formState = formState.copy(error = null)
            val trimmedUrl = serverUrl.trim()
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    if (formState.isRegisterMode) {
                        NativeBridge.accountRegisterWithInvite(
                            trimmedUrl,
                            username.trim(),
                            displayName.trim().ifBlank { username.trim() },
                            password,
                            formState.inviteCode.trim().ifBlank { null }
                        )
                    } else {
                        NativeBridge.accountLoginWithTotp(
                            trimmedUrl,
                            username.trim(),
                            password,
                            formState.totpCode.trim().ifBlank { null }
                        )
                    }
                }.fold(
                    onSuccess = { JsonParsers.parseAuthSession(it, trimmedUrl) },
                    onFailure = { Result.failure(it) }
                )
            }
            result.onSuccess {
                password = ""
                formState = formState.onAuthSuccess()
                onSessionUpdated(it)
            }.onFailure { err ->
                formState = formState.onAuthFailure(
                    err,
                    context.getString(R.string.err_auth_failed)
                )
            }
            loading = false
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(colors.canvas)
            .displayCutoutPadding()
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            Text(
                text = if (formState.isRegisterMode) {
                    stringResource(R.string.account_create_title)
                } else {
                    stringResource(R.string.account_sign_in_title)
                },
                fontSize = 20.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.3).sp,
                color = colors.ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier
                    .align(Alignment.CenterVertically)
                    .padding(end = 8.dp)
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
                    selected = !formState.isRegisterMode,
                    enabled = !loading,
                    onClick = { formState = formState.switchMode(register = false) }
                )
                AuthModePill(
                    label = stringResource(R.string.action_register),
                    selected = formState.isRegisterMode,
                    enabled = !loading,
                    onClick = { formState = formState.switchMode(register = true) }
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
            monospace = true,
            keyboardType = KeyboardType.Uri,
            imeAction = ImeAction.Next
        )
        RemotersField(
            value = username,
            onValueChange = {
                username = it
                formState = formState.copy(error = null)
            },
            label = stringResource(R.string.field_username),
            placeholder = stringResource(R.string.field_username_placeholder),
            keyboardType = KeyboardType.Ascii,
            imeAction = ImeAction.Next
        )
        if (formState.isRegisterMode) {
            RemotersField(
                value = displayName,
                onValueChange = { displayName = it },
                label = stringResource(R.string.field_display_name),
                placeholder = stringResource(R.string.field_display_name_placeholder),
                ascii = false,
                keyboardType = KeyboardType.Text,
                imeAction = ImeAction.Next
            )
            RemotersField(
                value = formState.inviteCode,
                onValueChange = { formState = formState.copy(inviteCode = it, error = null) },
                label = stringResource(R.string.field_invite_code),
                placeholder = stringResource(R.string.field_invite_code_placeholder),
                monospace = true,
                showPasteButton = true,
                keyboardType = KeyboardType.Ascii,
                imeAction = ImeAction.Next
            )
        }
        val showTotp = !formState.isRegisterMode && formState.totpPromptVisible
        RemotersField(
            value = password,
            onValueChange = {
                password = it
                formState = formState.copy(error = null)
            },
            label = stringResource(R.string.field_password),
            placeholder = "••••••••",
            isPassword = true,
            imeAction = if (showTotp) ImeAction.Next else ImeAction.Done,
            onImeAction = if (showTotp) null else { { submitAuth() } }
        )

        if (showTotp) {
            NoticeBanner(
                message = stringResource(R.string.totp_required_hint),
                isError = false
            )
            RemotersField(
                value = formState.totpCode,
                onValueChange = { input ->
                    val cleaned = input.filter { it.isDigit() }.take(6)
                    formState = formState.copy(totpCode = cleaned, error = null)
                },
                label = stringResource(R.string.field_totp_code),
                placeholder = stringResource(R.string.field_totp_code_placeholder),
                monospace = true,
                showPasteButton = true,
                keyboardType = KeyboardType.Number,
                imeAction = ImeAction.Done,
                onImeAction = { submitAuth() }
            )
        }

        if (formState.error != null) {
            NoticeBanner(message = formState.error!!, isError = true)
        }

        CompactPrimaryButton(
            label = when {
                loading -> stringResource(R.string.status_working)
                formState.isRegisterMode -> stringResource(R.string.action_register)
                else -> stringResource(R.string.action_sign_in)
            },
            enabled = !loading,
            height = 46.dp,
            shape = RoundedCornerShape(8.dp),
            modifier = Modifier.fillMaxWidth(),
            onClick = { submitAuth() }
        )

        AppSettingsAndUpdateSection(
            currentTheme = currentTheme,
            onSelectTheme = onSelectTheme,
            currentVersion = currentVersion,
            updateState = updateState,
            onCheckUpdates = onCheckUpdates,
            onDownloadAndInstall = onDownloadAndInstall,
            onInstallReady = onInstallReady
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SignedInAccountContent(
    session: SavedAccountSession,
    onSessionUpdated: (SavedAccountSession) -> Unit,
    onSignOut: () -> Unit,
    initialTotpSetup: TotpSetupInfo? = null,
    currentTheme: AppThemeMode = AppThemeMode.SYSTEM,
    onSelectTheme: (AppThemeMode) -> Unit = {},
    currentVersion: String = BuildConfig.VERSION_NAME,
    updateState: AppUpdateUiState = AppUpdateUiState.Idle,
    onCheckUpdates: () -> Unit = {},
    onDownloadAndInstall: (AppUpdateRelease) -> Unit = {},
    onInstallReady: (AppUpdateRelease, File) -> Unit = { _, _ -> }
) {
    val colors = LocalRemotersColors.current
    var confirmSignOut by remember { mutableStateOf(false) }

    var selectedSubTab by remember { mutableStateOf(AccountSubTab.Security) }
    val availableTabs = remember(session.isAdmin) {
        buildList {
            add(AccountSubTab.Security)
            add(AccountSubTab.Sessions)
            add(AccountSubTab.Audit)
            if (session.isAdmin) add(AccountSubTab.Invites)
        }
    }

    LaunchedEffect(session.isAdmin) {
        if (!session.isAdmin && selectedSubTab == AccountSubTab.Invites) {
            selectedSubTab = AccountSubTab.Security
        }
    }

    val isInspection = LocalInspectionMode.current

    LaunchedEffect(session.serverUrl, session.token) {
        if (isInspection) return@LaunchedEffect
        val refreshed = withContext(Dispatchers.IO) {
            runCatching {
                NativeBridge.accountMe(session.serverUrl, session.token)
            }.fold(
                onSuccess = { JsonParsers.parseUserProfile(it, session) },
                onFailure = { Result.failure(it) }
            )
        }
        refreshed.onSuccess { updated ->
            if (updated != session) {
                onSessionUpdated(updated)
            }
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(colors.canvas)
            .displayCutoutPadding()
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        val primaryName = session.displayName.ifBlank { session.username }
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Row(
                    modifier = Modifier.weight(1f),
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
                }
                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier
                        .heightIn(min = 40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable { confirmSignOut = true }
                        .padding(horizontal = 10.dp, vertical = 8.dp)
                ) {
                    Text(
                        text = stringResource(R.string.action_sign_out),
                        color = colors.danger,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium
                    )
                }
            }

            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                if (session.username.isNotBlank()) {
                    Text(
                        text = "@${session.username}",
                        fontSize = 12.sp,
                        color = colors.muted,
                        modifier = Modifier.align(Alignment.CenterVertically)
                    )
                }
                if (session.isAdmin) {
                    AccountStatusPill(
                        label = stringResource(R.string.badge_admin),
                        accent = colors.ink
                    )
                }
                AccountStatusPill(
                    label = if (session.totpEnabled) {
                        stringResource(R.string.badge_2fa_on)
                    } else {
                        stringResource(R.string.badge_2fa_off)
                    },
                    accent = if (session.totpEnabled) colors.online else colors.muted
                )
            }

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 2.dp),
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
        }

        HorizontalDivider(thickness = 1.dp, color = colors.border)

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            availableTabs.forEach { tab ->
                val label = when (tab) {
                    AccountSubTab.Security -> stringResource(R.string.account_tab_security)
                    AccountSubTab.Sessions -> stringResource(R.string.account_tab_sessions)
                    AccountSubTab.Audit -> stringResource(R.string.account_tab_audit)
                    AccountSubTab.Invites -> stringResource(R.string.account_tab_invites)
                }
                CompactChip(
                    label = label,
                    selected = selectedSubTab == tab,
                    onClick = { selectedSubTab = tab }
                )
            }
        }

        when (selectedSubTab) {
            AccountSubTab.Security -> SecuritySection(
                session = session,
                onSessionUpdated = onSessionUpdated,
                initialTotpSetup = initialTotpSetup
            )

            AccountSubTab.Sessions -> SessionsSection(session = session)
            AccountSubTab.Audit -> AuditLogsSection(session = session)
            AccountSubTab.Invites -> AdminInvitesSection(session = session)
        }

        AppSettingsAndUpdateSection(
            currentTheme = currentTheme,
            onSelectTheme = onSelectTheme,
            currentVersion = currentVersion,
            updateState = updateState,
            onCheckUpdates = onCheckUpdates,
            onDownloadAndInstall = onDownloadAndInstall,
            onInstallReady = onInstallReady
        )
    }

    if (confirmSignOut) {
        ConfirmActionDialog(
            title = stringResource(R.string.confirm_sign_out_title),
            message = stringResource(R.string.confirm_sign_out_message),
            confirmLabel = stringResource(R.string.action_sign_out),
            onConfirm = {
                confirmSignOut = false
                onSignOut()
            },
            onDismiss = { confirmSignOut = false }
        )
    }
}

@Composable
private fun SecuritySection(
    session: SavedAccountSession,
    onSessionUpdated: (SavedAccountSession) -> Unit,
    initialTotpSetup: TotpSetupInfo? = null
) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    val scope = rememberCoroutineScope()

    var totpSetup by remember(initialTotpSetup) { mutableStateOf(initialTotpSetup) }
    var totpCode by remember { mutableStateOf("") }
    var disablePassword by remember { mutableStateOf("") }
    var totpBusy by remember { mutableStateOf(false) }
    var totpNotice by remember { mutableStateOf<Pair<String, Boolean>?>(null) }
    var copiedSecret by remember { mutableStateOf(false) }

    var currentPassword by remember { mutableStateOf("") }
    var newPassword by remember { mutableStateOf("") }
    var confirmPassword by remember { mutableStateOf("") }
    var passwordBusy by remember { mutableStateOf(false) }
    var passwordNotice by remember { mutableStateOf<Pair<String, Boolean>?>(null) }

    LaunchedEffect(copiedSecret) {
        if (copiedSecret) {
            delay(1500L)
            copiedSecret = false
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(16.dp)) {
        // 2FA TOTP Card
        SectionCard(title = stringResource(R.string.section_2fa_title)) {
            if (!session.totpEnabled) {
                Text(
                    text = stringResource(R.string.totp_setup_desc),
                    fontSize = 12.sp,
                    color = colors.muted
                )
                if (totpSetup == null) {
                    CompactPrimaryButton(
                        label = if (totpBusy) {
                            stringResource(R.string.status_working)
                        } else {
                            stringResource(R.string.action_setup_2fa)
                        },
                        enabled = !totpBusy,
                        height = 42.dp,
                        onClick = {
                            scope.launch {
                                totpBusy = true
                                totpNotice = null
                                val res = withContext(Dispatchers.IO) {
                                    runCatching {
                                        NativeBridge.accountSetupTotp(session.serverUrl, session.token)
                                    }.fold(
                                        onSuccess = { JsonParsers.parseTotpSetup(it) },
                                        onFailure = { Result.failure(it) }
                                    )
                                }
                                res.onSuccess {
                                    totpSetup = it
                                    copiedSecret = false
                                }.onFailure {
                                    totpNotice = (it.message ?: context.getString(R.string.err_setup_2fa)) to true
                                }
                                totpBusy = false
                            }
                        }
                    )
                } else {
                    val setup = totpSetup!!
                    val qrBitmap = remember(setup.qrCodeDataUrl) {
                        decodeDataUrlBase64Bytes(setup.qrCodeDataUrl)?.let { bytes ->
                            runCatching {
                                BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
                            }.getOrNull()
                        }
                    }
                    if (qrBitmap != null) {
                        Column(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(184.dp)
                                    .clip(RoundedCornerShape(10.dp))
                                    .background(Color.White)
                                    .border(1.dp, colors.border, RoundedCornerShape(10.dp))
                                    .padding(12.dp),
                                contentAlignment = Alignment.Center
                            ) {
                                Image(
                                    bitmap = qrBitmap,
                                    contentDescription = stringResource(R.string.section_2fa_title),
                                    filterQuality = FilterQuality.None,
                                    contentScale = ContentScale.Fit,
                                    modifier = Modifier.fillMaxSize()
                                )
                            }
                            Text(
                                text = stringResource(R.string.totp_scan_qr_hint),
                                fontSize = 11.sp,
                                color = colors.muted,
                                textAlign = TextAlign.Center
                            )
                        }
                    }
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(8.dp))
                            .background(colors.inputBg)
                            .border(1.dp, colors.border, RoundedCornerShape(8.dp))
                            .padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(
                                text = stringResource(R.string.field_totp_secret),
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                color = colors.muted
                            )
                            CompactSecondaryButton(
                                label = if (copiedSecret) {
                                    stringResource(R.string.status_copied)
                                } else {
                                    stringResource(R.string.action_copy)
                                },
                                onClick = {
                                    clipboard.setText(AnnotatedString(setup.secret))
                                    copiedSecret = true
                                }
                            )
                        }
                        Text(
                            text = setup.secret,
                            fontSize = 13.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = colors.ink
                        )
                        Text(
                            text = setup.otpauthUri,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = colors.muted,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis
                        )
                    }

                    RemotersField(
                        value = totpCode,
                        onValueChange = { totpCode = it.filter(Char::isDigit).take(6) },
                        label = stringResource(R.string.field_totp_code),
                        placeholder = stringResource(R.string.field_totp_code_placeholder),
                        monospace = true,
                        showPasteButton = true,
                        keyboardType = KeyboardType.Number,
                        imeAction = ImeAction.Done
                    )

                    CompactPrimaryButton(
                        label = if (totpBusy) {
                            stringResource(R.string.status_working)
                        } else {
                            stringResource(R.string.action_enable_2fa)
                        },
                        enabled = !totpBusy && totpCode.length == 6,
                        height = 42.dp,
                        onClick = {
                            scope.launch {
                                totpBusy = true
                                totpNotice = null
                                val res = withContext(Dispatchers.IO) {
                                    runCatching {
                                        NativeBridge.accountEnableTotp(
                                            session.serverUrl,
                                            session.token,
                                            totpCode
                                        )
                                    }.fold(
                                        onSuccess = { JsonParsers.parseOkResult(it) },
                                        onFailure = { Result.failure(it) }
                                    )
                                }
                                res.onSuccess {
                                    totpSetup = null
                                    totpCode = ""
                                    onSessionUpdated(session.copy(totpEnabled = true))
                                    totpNotice = context.getString(R.string.totp_enabled_notice) to false
                                }.onFailure {
                                    totpNotice = (it.message ?: context.getString(R.string.err_enable_2fa)) to true
                                }
                                totpBusy = false
                            }
                        }
                    )
                }
            } else {
                RemotersField(
                    value = disablePassword,
                    onValueChange = { disablePassword = it },
                    label = stringResource(R.string.field_current_password),
                    placeholder = "••••••••",
                    isPassword = true,
                    imeAction = ImeAction.Next
                )
                RemotersField(
                    value = totpCode,
                    onValueChange = { totpCode = it.filter(Char::isDigit).take(6) },
                    label = stringResource(R.string.field_totp_code),
                    placeholder = stringResource(R.string.field_totp_code_placeholder),
                    monospace = true,
                    keyboardType = KeyboardType.Number,
                    imeAction = ImeAction.Done
                )
                CompactSecondaryButton(
                    label = if (totpBusy) {
                        stringResource(R.string.status_working)
                    } else {
                        stringResource(R.string.action_disable_2fa)
                    },
                    enabled = !totpBusy && (disablePassword.isNotBlank() || totpCode.length == 6),
                    onClick = {
                        scope.launch {
                            totpBusy = true
                            totpNotice = null
                            val res = withContext(Dispatchers.IO) {
                                runCatching {
                                    NativeBridge.accountDisableTotp(
                                        session.serverUrl,
                                        session.token,
                                        disablePassword.ifBlank { null },
                                        totpCode.ifBlank { null }
                                    )
                                }.fold(
                                    onSuccess = { JsonParsers.parseOkResult(it) },
                                    onFailure = { Result.failure(it) }
                                )
                            }
                            res.onSuccess {
                                disablePassword = ""
                                totpCode = ""
                                onSessionUpdated(session.copy(totpEnabled = false))
                                totpNotice = context.getString(R.string.totp_disabled_notice) to false
                            }.onFailure {
                                totpNotice = (it.message ?: context.getString(R.string.err_disable_2fa)) to true
                            }
                            totpBusy = false
                        }
                    }
                )
            }

            totpNotice?.let { (msg, isErr) ->
                NoticeBanner(message = msg, isError = isErr)
            }
        }

        // Change Password Card
        SectionCard(title = stringResource(R.string.section_change_password)) {
            RemotersField(
                value = currentPassword,
                onValueChange = { currentPassword = it; passwordNotice = null },
                label = stringResource(R.string.field_current_password),
                placeholder = "••••••••",
                isPassword = true,
                imeAction = ImeAction.Next
            )
            RemotersField(
                value = newPassword,
                onValueChange = { newPassword = it; passwordNotice = null },
                label = stringResource(R.string.field_new_password),
                placeholder = "••••••••",
                isPassword = true,
                imeAction = ImeAction.Next
            )
            RemotersField(
                value = confirmPassword,
                onValueChange = { confirmPassword = it; passwordNotice = null },
                label = stringResource(R.string.field_confirm_password),
                placeholder = "••••••••",
                isPassword = true,
                imeAction = ImeAction.Done
            )

            passwordNotice?.let { (msg, isErr) ->
                NoticeBanner(message = msg, isError = isErr)
            }

            CompactPrimaryButton(
                label = if (passwordBusy) {
                    stringResource(R.string.status_working)
                } else {
                    stringResource(R.string.action_update_password)
                },
                enabled = !passwordBusy && currentPassword.isNotBlank() && newPassword.isNotBlank(),
                height = 42.dp,
                onClick = {
                    if (newPassword != confirmPassword) {
                        passwordNotice = context.getString(R.string.err_passwords_mismatch) to true
                        return@CompactPrimaryButton
                    }
                    scope.launch {
                        passwordBusy = true
                        passwordNotice = null
                        val res = withContext(Dispatchers.IO) {
                            runCatching {
                                NativeBridge.accountChangePassword(
                                    session.serverUrl,
                                    session.token,
                                    currentPassword,
                                    newPassword
                                )
                            }.fold(
                                onSuccess = { JsonParsers.parseOkResult(it) },
                                onFailure = { Result.failure(it) }
                            )
                        }
                        res.onSuccess {
                            currentPassword = ""
                            newPassword = ""
                            confirmPassword = ""
                            passwordNotice = context.getString(R.string.password_updated_notice) to false
                        }.onFailure {
                            passwordNotice = (it.message ?: context.getString(R.string.err_update_password)) to true
                        }
                        passwordBusy = false
                    }
                }
            )
        }
    }
}

@Composable
private fun SessionsSection(session: SavedAccountSession) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var sessions by remember { mutableStateOf<List<UserSessionRecord>>(emptyList()) }
    var loading by remember { mutableStateOf(false) }
    var notice by remember { mutableStateOf<Pair<String, Boolean>?>(null) }
    var pendingRevokeSession by remember { mutableStateOf<UserSessionRecord?>(null) }

    fun reload() {
        scope.launch {
            loading = true
            val res = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.accountListSessions(session.serverUrl, session.token)
                }.fold(
                    onSuccess = { JsonParsers.parseSessions(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            res.onSuccess { sessions = it }
                .onFailure { notice = (it.message ?: context.getString(R.string.err_load_sessions)) to true }
            loading = false
        }
    }

    LaunchedEffect(session.serverUrl, session.token) { reload() }

    SectionCard(
        title = stringResource(R.string.section_active_sessions),
        trailing = {
            RefreshInlineButton(loading = loading, onClick = { reload() })
        }
    ) {
        notice?.let { (msg, isErr) -> NoticeBanner(message = msg, isError = isErr) }

        if (loading && sessions.isEmpty()) {
            CenteredLoader()
        } else if (sessions.isEmpty()) {
            Text(
                text = stringResource(R.string.sessions_empty),
                fontSize = 12.sp,
                color = colors.muted
            )
        } else {
            sessions.forEachIndexed { idx, item ->
                if (idx > 0) HorizontalDivider(thickness = 1.dp, color = colors.border)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 6.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp)
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Text(
                                text = item.deviceLabel ?: item.sessionId.take(12),
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = colors.ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                            if (item.current) {
                                AccountStatusPill(
                                    label = stringResource(R.string.badge_current_session),
                                    accent = colors.online
                                )
                            }
                        }
                        val meta = listOfNotNull(
                            item.ipAddress,
                            formatTimestamp(item.lastUsedUnixMs)
                        ).joinToString(" · ")
                        Text(
                            text = meta,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = colors.muted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }

                    if (!item.current) {
                        Box(
                            contentAlignment = Alignment.Center,
                            modifier = Modifier
                                .heightIn(min = 40.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable { pendingRevokeSession = item }
                                .padding(horizontal = 10.dp, vertical = 8.dp)
                        ) {
                            Text(
                                text = stringResource(R.string.action_revoke),
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                color = colors.danger
                            )
                        }
                    }
                }
            }
        }
    }

    pendingRevokeSession?.let { target ->
        ConfirmActionDialog(
            title = stringResource(R.string.confirm_revoke_session_title),
            message = stringResource(
                R.string.confirm_revoke_session_message,
                target.deviceLabel ?: target.sessionId.take(12)
            ),
            confirmLabel = stringResource(R.string.action_revoke),
            onConfirm = {
                pendingRevokeSession = null
                scope.launch {
                    val res = withContext(Dispatchers.IO) {
                        runCatching {
                            NativeBridge.accountRevokeSession(
                                session.serverUrl,
                                session.token,
                                target.sessionId
                            )
                        }.fold(
                            onSuccess = { JsonParsers.parseOkResult(it) },
                            onFailure = { Result.failure(it) }
                        )
                    }
                    res.onSuccess {
                        sessions = sessions.filterNot { it.sessionId == target.sessionId }
                        notice = context.getString(R.string.session_revoked_notice) to false
                    }.onFailure {
                        notice = (it.message ?: context.getString(R.string.err_revoke_session)) to true
                    }
                }
            },
            onDismiss = { pendingRevokeSession = null }
        )
    }
}

@Composable
private fun AuditLogsSection(session: SavedAccountSession) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var logs by remember { mutableStateOf<List<AuditLogRecord>>(emptyList()) }
    var loading by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }

    fun reload() {
        scope.launch {
            loading = true
            error = null
            val res = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.accountListAuditLogs(session.serverUrl, session.token, null, 50)
                }.fold(
                    onSuccess = { JsonParsers.parseAuditLogs(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            res.onSuccess { logs = it }
                .onFailure { error = it.message ?: context.getString(R.string.err_load_audit_logs) }
            loading = false
        }
    }

    LaunchedEffect(session.serverUrl, session.token) { reload() }

    SectionCard(
        title = stringResource(R.string.section_audit_logs),
        trailing = { RefreshInlineButton(loading = loading, onClick = { reload() }) }
    ) {
        if (error != null) {
            NoticeBanner(message = error!!, isError = true)
        }
        if (loading && logs.isEmpty()) {
            CenteredLoader()
        } else if (logs.isEmpty()) {
            Text(
                text = stringResource(R.string.audit_logs_empty),
                fontSize = 12.sp,
                color = colors.muted
            )
        } else {
            logs.forEachIndexed { idx, log ->
                if (idx > 0) HorizontalDivider(thickness = 1.dp, color = colors.border)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(2.dp)
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = log.eventType,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = colors.ink,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f)
                        )
                        Text(
                            text = formatTimestamp(log.createdAtUnixMs),
                            fontSize = 11.sp,
                            color = colors.subtle
                        )
                    }
                    val subtitle = listOfNotNull(
                        log.actorUsername?.let { "@$it" },
                        log.deviceId?.take(12),
                        log.sourceIp,
                        log.protocol
                    ).joinToString(" · ")
                    if (subtitle.isNotBlank()) {
                        Text(
                            text = subtitle,
                            fontSize = 11.sp,
                            color = colors.muted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun AdminInvitesSection(session: SavedAccountSession) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    val scope = rememberCoroutineScope()

    var invites by remember { mutableStateOf<List<RegistrationInviteRecord>>(emptyList()) }
    var loading by remember { mutableStateOf(false) }
    var creating by remember { mutableStateOf(false) }
    var maxUsesText by remember { mutableStateOf("5") }
    var expiresHoursText by remember { mutableStateOf("168") }
    var notice by remember { mutableStateOf<Pair<String, Boolean>?>(null) }
    var copiedId by remember { mutableStateOf<String?>(null) }
    var pendingRevokeInvite by remember { mutableStateOf<RegistrationInviteRecord?>(null) }

    LaunchedEffect(copiedId) {
        if (copiedId != null) {
            delay(1500L)
            copiedId = null
        }
    }

    fun reload() {
        scope.launch {
            loading = true
            val res = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.accountListRegistrationInvites(session.serverUrl, session.token)
                }.fold(
                    onSuccess = { JsonParsers.parseRegistrationInvites(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            res.onSuccess { invites = it }
                .onFailure { notice = (it.message ?: context.getString(R.string.err_load_invites)) to true }
            loading = false
        }
    }

    LaunchedEffect(session.serverUrl, session.token) { reload() }

    SectionCard(
        title = stringResource(R.string.section_admin_invites),
        trailing = { RefreshInlineButton(loading = loading, onClick = { reload() }) }
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Box(modifier = Modifier.weight(1f)) {
                RemotersField(
                    value = maxUsesText,
                    onValueChange = { maxUsesText = it.filter(Char::isDigit).take(4) },
                    label = stringResource(R.string.field_max_uses),
                    placeholder = "5",
                    monospace = true,
                    keyboardType = KeyboardType.Number,
                    imeAction = ImeAction.Next
                )
            }
            Box(modifier = Modifier.weight(1f)) {
                RemotersField(
                    value = expiresHoursText,
                    onValueChange = { expiresHoursText = it.filter(Char::isDigit).take(5) },
                    label = stringResource(R.string.field_expires_hours),
                    placeholder = "168",
                    monospace = true,
                    keyboardType = KeyboardType.Number,
                    imeAction = ImeAction.Done
                )
            }
        }

        CompactPrimaryButton(
            label = if (creating) {
                stringResource(R.string.status_working)
            } else {
                stringResource(R.string.action_create_invite)
            },
            enabled = !creating,
            height = 42.dp,
            onClick = {
                scope.launch {
                    creating = true
                    notice = null
                    val maxUses = maxUsesText.toIntOrNull()?.coerceAtLeast(1) ?: 1
                    val expiresSecs = (expiresHoursText.toLongOrNull() ?: 168L).coerceAtLeast(0L) * 3600L
                    val res = withContext(Dispatchers.IO) {
                        runCatching {
                            NativeBridge.accountCreateRegistrationInvite(
                                session.serverUrl,
                                session.token,
                                maxUses,
                                expiresSecs
                            )
                        }.fold(
                            onSuccess = { JsonParsers.parseRegistrationInvite(it) },
                            onFailure = { Result.failure(it) }
                        )
                    }
                    res.onSuccess { created ->
                        invites = listOf(created) + invites
                    }.onFailure {
                        notice = (it.message ?: context.getString(R.string.err_create_invite)) to true
                    }
                    creating = false
                }
            }
        )

        notice?.let { (msg, isErr) -> NoticeBanner(message = msg, isError = isErr) }

        if (loading && invites.isEmpty()) {
            CenteredLoader()
        } else if (invites.isEmpty()) {
            Text(
                text = stringResource(R.string.admin_invites_empty),
                fontSize = 12.sp,
                color = colors.muted
            )
        } else {
            invites.forEachIndexed { idx, invite ->
                if (idx > 0) HorizontalDivider(thickness = 1.dp, color = colors.border)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 6.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp)
                    ) {
                        Text(
                            text = invite.code,
                            fontSize = 13.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = if (invite.isRevoked) colors.subtle else colors.ink,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                        val usesLabel = if (invite.maxUses == 0) {
                            stringResource(R.string.invite_unlimited_uses, invite.usesCount)
                        } else {
                            stringResource(R.string.invite_uses_format, invite.usesCount, invite.maxUses)
                        }
                        Text(
                            text = usesLabel,
                            fontSize = 11.sp,
                            color = colors.muted
                        )
                    }

                    Row(
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        if (invite.isRevoked) {
                            AccountStatusPill(
                                label = stringResource(R.string.badge_revoked),
                                accent = colors.subtle
                            )
                        } else {
                            CompactSecondaryButton(
                                label = if (copiedId == invite.id) {
                                    stringResource(R.string.status_copied)
                                } else {
                                    stringResource(R.string.action_copy)
                                },
                                onClick = {
                                    clipboard.setText(AnnotatedString(invite.code))
                                    copiedId = invite.id
                                }
                            )
                            Box(
                                contentAlignment = Alignment.Center,
                                modifier = Modifier
                                    .heightIn(min = 40.dp)
                                    .clip(RoundedCornerShape(6.dp))
                                    .clickable { pendingRevokeInvite = invite }
                                    .padding(horizontal = 10.dp, vertical = 8.dp)
                            ) {
                                Text(
                                    text = stringResource(R.string.action_revoke),
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = colors.danger
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    pendingRevokeInvite?.let { target ->
        ConfirmActionDialog(
            title = stringResource(R.string.confirm_revoke_invite_title),
            message = stringResource(R.string.confirm_revoke_invite_message, target.code),
            confirmLabel = stringResource(R.string.action_revoke),
            onConfirm = {
                pendingRevokeInvite = null
                scope.launch {
                    val res = withContext(Dispatchers.IO) {
                        runCatching {
                            NativeBridge.accountRevokeRegistrationInvite(
                                session.serverUrl,
                                session.token,
                                target.id
                            )
                        }.fold(
                            onSuccess = { JsonParsers.parseOkResult(it) },
                            onFailure = { Result.failure(it) }
                        )
                    }
                    res.onSuccess { reload() }
                        .onFailure { notice = (it.message ?: context.getString(R.string.err_revoke_failed)) to true }
                }
            },
            onDismiss = { pendingRevokeInvite = null }
        )
    }
}

@Composable
internal fun SectionCard(
    title: String,
    trailing: (@Composable () -> Unit)? = null,
    content: @Composable () -> Unit
) {
    val colors = LocalRemotersColors.current
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(colors.surface)
            .border(1.dp, colors.border, RoundedCornerShape(10.dp))
            .padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = title,
                fontSize = 14.sp,
                fontWeight = FontWeight.SemiBold,
                color = colors.ink
            )
            trailing?.invoke()
        }
        content()
    }
}

@Composable
internal fun AccountStatusPill(
    label: String,
    accent: Color
) {
    val colors = LocalRemotersColors.current
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(5.dp))
            .background(colors.surface)
            .border(1.dp, accent.copy(alpha = 0.35f), RoundedCornerShape(5.dp))
            .padding(horizontal = 6.dp, vertical = 2.dp)
    ) {
        Text(
            text = label,
            fontSize = 10.sp,
            fontWeight = FontWeight.SemiBold,
            color = accent,
            maxLines = 1
        )
    }
}

@Composable
private fun RefreshInlineButton(loading: Boolean, onClick: () -> Unit) {
    val colors = LocalRemotersColors.current
    Row(
        modifier = Modifier
            .heightIn(min = 40.dp)
            .clip(RoundedCornerShape(6.dp))
            .clickable(enabled = !loading, onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp)
    ) {
        Icon(
            imageVector = Icons.Rounded.Refresh,
            contentDescription = null,
            tint = if (loading) colors.subtle else colors.muted,
            modifier = Modifier.size(14.dp)
        )
        Text(
            text = if (loading) {
                stringResource(R.string.status_refreshing)
            } else {
                stringResource(R.string.action_refresh)
            },
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            color = if (loading) colors.subtle else colors.muted
        )
    }
}

@Composable
private fun CenteredLoader() {
    val colors = LocalRemotersColors.current
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 16.dp),
        contentAlignment = Alignment.Center
    ) {
        CircularProgressIndicator(
            color = colors.ink,
            strokeWidth = 2.dp,
            modifier = Modifier.size(20.dp)
        )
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
            .height(34.dp)
            .clip(RoundedCornerShape(6.dp))
            .clickable(enabled = enabled, onClick = onClick),
        shape = RoundedCornerShape(6.dp),
        color = if (selected) colors.canvas else Color.Transparent,
        border = if (selected) BorderStroke(1.dp, colors.border) else null,
        shadowElevation = 0.dp
    ) {
        Box(
            modifier = Modifier.padding(horizontal = 12.dp),
            contentAlignment = Alignment.Center
        ) {
            Text(
                text = label,
                fontSize = 12.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                color = if (selected) colors.ink else colors.muted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

private fun formatTimestamp(unixMs: Long): String {
    if (unixMs <= 0L) return ""
    return runCatching {
        SimpleDateFormat("MM-dd HH:mm", Locale.getDefault()).format(Date(unixMs))
    }.getOrDefault("")
}
