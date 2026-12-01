package com.remoters.android.ui

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutoutPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.view.WindowCompat
import com.remoters.android.BuildConfig
import com.remoters.android.R
import com.remoters.android.i18n.AppLocale
import com.remoters.android.i18n.AppLocaleManager
import com.remoters.android.i18n.LocalizedAppContent
import com.remoters.android.nativebridge.NativeBridge
import com.remoters.android.session.ManagedSession
import com.remoters.android.session.SessionLaunchRequest
import com.remoters.android.session.SessionManager
import com.remoters.android.ui.session.SessionActivity
import com.remoters.android.update.AppUpdateController
import com.remoters.android.update.AppUpdateRelease
import com.remoters.android.update.AppUpdateUiState
import com.remoters.android.video.VideoDecoder
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File

private enum class HomeTab {
    Devices,
    Connect,
    Account
}

private val TopNavTabs = listOf(HomeTab.Devices, HomeTab.Connect)
private val LandscapeNavTabs = listOf(HomeTab.Devices, HomeTab.Connect, HomeTab.Account)

@Composable
private fun HomeTab.labelText(): String = when (this) {
    HomeTab.Devices -> stringResource(R.string.tab_devices)
    HomeTab.Connect -> stringResource(R.string.tab_connect)
    HomeTab.Account -> stringResource(R.string.tab_account)
}

private data class DeepLinkPairingFill(
    val address: String,
    val code: String,
    val seq: Long
)

class MainActivity : ComponentActivity() {
    private var deepLinkSeq = 0L
    private var pendingDeepLinkState by mutableStateOf<DeepLinkPairingFill?>(null)

    private fun extractDeepLinkFields(intent: Intent?): DeepLinkPairingFields? {
        val dataString = intent?.dataString
        extractDeepLinkPairingFields(dataString)?.let { return it }
        val uri = intent?.data ?: return null
        if (!uri.scheme.equals("remoters", ignoreCase = true)) return null
        val host = uri.host.orEmpty()
        if (!host.equals("connect", ignoreCase = true) && !host.equals("pair", ignoreCase = true)) {
            return null
        }
        val rawAddr = uri.getQueryParameter("address")?.trim()
            ?.takeIf { it.isNotEmpty() }
            ?: uri.getQueryParameter("addr")?.trim().orEmpty()
        val addr = if (rawAddr.isNotEmpty()) normalizePairingEndpoint(rawAddr) else ""
        val code = uri.getQueryParameter("code")?.trim().orEmpty()
        if (addr.isEmpty() && code.isEmpty()) return null
        return DeepLinkPairingFields(address = addr, code = code)
    }

    override fun attachBaseContext(newBase: Context) {
        super.attachBaseContext(AppLocaleManager.wrapContext(newBase))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        NativeBridge.initAndroidContext(applicationContext)
        SessionManager.initAppContext(applicationContext)
        AppLocaleManager.resolveLocale(this)
        AppThemeManager.resolveTheme(this)
        AppUpdateController.checkSilentlyOnce(BuildConfig.VERSION_NAME)
        val initialDeepLink = extractDeepLinkFields(intent)
        if (initialDeepLink != null) {
            pendingDeepLinkState = DeepLinkPairingFill(
                address = initialDeepLink.address,
                code = initialDeepLink.code,
                seq = ++deepLinkSeq
            )
        }

        setContent {
            val currentLocale by AppLocaleManager.currentLocale.collectAsState()
            val currentTheme by AppThemeManager.currentTheme.collectAsState()
            val updateState by AppUpdateController.state.collectAsState()
            LocalizedAppContent(locale = currentLocale) {
                RemotersTheme(themeMode = currentTheme) {
                    SyncSystemBarsWithPalette()
                    RemotersMainScreen(
                        currentLocale = currentLocale,
                        onSelectLocale = { locale ->
                            AppLocaleManager.setLocale(this@MainActivity, locale)
                        },
                        currentTheme = currentTheme,
                        onSelectTheme = { mode ->
                            AppThemeManager.setTheme(this@MainActivity, mode)
                        },
                        updateState = updateState,
                        onCheckUpdates = {
                            AppUpdateController.checkManually(BuildConfig.VERSION_NAME)
                        },
                        onDownloadAndInstall = { release ->
                            AppUpdateController.downloadAndInstall(
                                context = this@MainActivity,
                                release = release,
                                currentVersion = BuildConfig.VERSION_NAME
                            )
                        },
                        onInstallReady = { release, apkFile ->
                            AppUpdateController.installOrRequestPermission(
                                context = this@MainActivity,
                                release = release,
                                apkFile = apkFile
                            )
                        },
                        initialAddress = initialDeepLink?.address.orEmpty(),
                        initialCode = initialDeepLink?.code.orEmpty(),
                        deepLinkFill = pendingDeepLinkState,
                        onOpenSession = { sessionId ->
                            val intent = Intent(this@MainActivity, SessionActivity::class.java).apply {
                                putExtra(SessionActivity.EXTRA_SESSION_ID, sessionId)
                            }
                            startActivity(intent)
                        }
                    )
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        val fields = extractDeepLinkFields(intent) ?: return
        pendingDeepLinkState = DeepLinkPairingFill(
            address = fields.address,
            code = fields.code,
            seq = ++deepLinkSeq
        )
    }

    override fun onResume() {
        super.onResume()
        AppUpdateController.onResumeCheckPendingInstall(this)
    }
}

@Composable
private fun SyncSystemBarsWithPalette() {
    val colors = LocalRemotersColors.current
    val view = LocalView.current
    if (!view.isInEditMode) {
        SideEffect {
            val window = (view.context as? Activity)?.window ?: return@SideEffect
            @Suppress("DEPRECATION")
            window.statusBarColor = colors.sidebar.toArgb()
            @Suppress("DEPRECATION")
            window.navigationBarColor = colors.sidebar.toArgb()
            WindowCompat.getInsetsController(window, view).apply {
                isAppearanceLightStatusBars = !colors.isDark
                isAppearanceLightNavigationBars = !colors.isDark
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RemotersMainScreen(
    currentLocale: AppLocale,
    onSelectLocale: (AppLocale) -> Unit,
    currentTheme: AppThemeMode,
    onSelectTheme: (AppThemeMode) -> Unit,
    updateState: AppUpdateUiState,
    onCheckUpdates: () -> Unit,
    onDownloadAndInstall: (AppUpdateRelease) -> Unit,
    onInstallReady: (AppUpdateRelease, File) -> Unit,
    initialAddress: String = "",
    initialCode: String = "",
    deepLinkFill: DeepLinkPairingFill? = null,
    onOpenSession: (sessionId: String) -> Unit
) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val isLandscape = LocalConfiguration.current.orientation == Configuration.ORIENTATION_LANDSCAPE
    val imeVisible = WindowInsets.isImeVisible
    val prefs = remember { AccountPreferences(context) }
    val nativeDisplaySize = remember(context) { detectNativeLandscapeSize(context) }
    val supportedCodecsMask = remember { VideoDecoder.probeSupportedCodecsMask() }
    val scope = rememberCoroutineScope()

    val liveSessions by SessionManager.sessions.collectAsState()

    var accountSession by remember { mutableStateOf(prefs.load()) }
    var confirmFooterSignOut by remember { mutableStateOf(false) }
    var selectedTab by remember {
        mutableStateOf(
            if (initialAddress.isBlank() && initialCode.isBlank() && accountSession.token.isNotBlank()) {
                HomeTab.Devices
            } else {
                HomeTab.Connect
            }
        )
    }

    var address by remember { mutableStateOf(initialAddress.ifBlank { prefs.loadLastAddress() }) }
    var pairingCode by remember { mutableStateOf(initialCode) }
    var selectedHostTitle by remember { mutableStateOf("") }
    var resolutionChoice by remember {
        mutableStateOf(ResolutionChoice.fromStoredName(prefs.loadResolutionChoice()))
    }
    var codecPref by remember { mutableIntStateOf(0) } // 0=Auto, 1=H264, 2=HEVC, 3=AV1
    var hdrEnabled by remember { mutableStateOf(false) }
    var maxFps by remember { mutableIntStateOf(0) } // 0=Auto, 60, 90, 120
    var bitrateMbps by remember { mutableIntStateOf(0) } // 0=Auto, 25, 50, 80, 100
    var framePacingMode by remember { mutableStateOf(VideoDecoder.FramePacingMode.LOWEST_LATENCY) }
    var connectError by remember { mutableStateOf<String?>(null) }
    var connectNotice by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(deepLinkFill?.seq) {
        val fill = deepLinkFill ?: return@LaunchedEffect
        if (fill.address.isNotBlank()) {
            address = fill.address
        }
        if (fill.code.isNotBlank()) {
            pairingCode = fill.code
        }
        selectedHostTitle = ""
        connectError = null
        connectNotice = null
        connectNotice = context.getString(R.string.qr_deeplink_filled_notice)
        selectedTab = HomeTab.Connect
    }

    var devices by remember { mutableStateOf<List<AccountDevice>>(emptyList()) }
    var devicesLoading by remember { mutableStateOf(false) }
    var devicesError by remember { mutableStateOf<String?>(null) }

    var nearbyHosts by remember { mutableStateOf<List<NearbyHost>>(emptyList()) }
    var nearbyLoading by remember { mutableStateOf(false) }

    fun launchWithPreferences(
        targetAddress: String,
        targetCode: String,
        targetTitle: String = "",
        relayAccountServerUrl: String? = null,
        relayAuthToken: String? = null,
        relayDeviceId: String? = null
    ) {
        val normalizedAddr = normalizeHostAddress(targetAddress)
        val normalizedCode = targetCode.filterNot { it.isWhitespace() }
        val hasRelayContext = !relayAccountServerUrl.isNullOrBlank() &&
            !relayAuthToken.isNullOrBlank() &&
            !relayDeviceId.isNullOrBlank()
        if (normalizedAddr.isBlank() && !hasRelayContext) {
            connectError = context.getString(R.string.err_enter_host_address)
            selectedTab = HomeTab.Connect
            return
        }
        if (normalizedCode.isBlank()) {
            connectError = context.getString(R.string.err_enter_pairing_code)
            selectedTab = HomeTab.Connect
            return
        }
        connectError = null
        connectNotice = null
        if (normalizedAddr.isNotBlank()) {
            prefs.saveLastAddress(normalizedAddr)
        }
        prefs.saveResolutionChoice(resolutionChoice.name)
        val (targetWidth, targetHeight) = resolutionChoice.resolveDimensions(nativeDisplaySize)
        val result = SessionManager.connectOrSwitch(
            SessionLaunchRequest(
                title = targetTitle.ifBlank { selectedHostTitle },
                address = normalizedAddr,
                code = normalizedCode,
                width = targetWidth,
                height = targetHeight,
                codecPref = codecPref,
                supportedCodecs = supportedCodecsMask,
                hdr = hdrEnabled,
                maxFps = maxFps,
                bitrateMbps = bitrateMbps,
                framePacingMode = framePacingMode,
                accountServerUrl = relayAccountServerUrl,
                authToken = relayAuthToken,
                deviceId = relayDeviceId
            )
        )
        onOpenSession(result.session.id)
    }

    fun refreshDevices() {
        val session = accountSession
        if (session.token.isBlank()) return
        scope.launch {
            devicesLoading = true
            devicesError = null
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.accountListDevices(session.serverUrl, session.token)
                }.fold(
                    onSuccess = { JsonParsers.parseDevices(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            result.onSuccess { devices = it }
                .onFailure { devicesError = it.message ?: context.getString(R.string.err_load_devices) }
            devicesLoading = false
        }
    }

    fun scanNearby() {
        if (nearbyLoading) return
        scope.launch {
            nearbyLoading = true
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.discoverNearby(1500)
                }.fold(
                    onSuccess = { JsonParsers.parseNearbyHosts(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            result.onSuccess { nearbyHosts = it }
            nearbyLoading = false
        }
    }

    fun signOut() {
        prefs.clearAuth()
        accountSession = accountSession.copy(
            token = "",
            userId = "",
            username = "",
            displayName = "",
            role = "member",
            totpEnabled = false
        )
        devices = emptyList()
    }

    LaunchedEffect(selectedTab, accountSession.token) {
        if (selectedTab == HomeTab.Devices) {
            if (accountSession.token.isNotBlank()) {
                refreshDevices()
            }
            if (nearbyHosts.isEmpty()) {
                scanNearby()
            }
        }
    }

    Scaffold(
        containerColor = colors.canvas,
        contentWindowInsets = WindowInsets(0, 0, 0, 0),
        topBar = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(colors.sidebar)
                    .statusBarsPadding()
            ) {
                MinimalTopBar(
                    sessions = liveSessions,
                    currentLocale = currentLocale,
                    onSelectLocale = onSelectLocale,
                    currentTheme = currentTheme,
                    onSelectTheme = onSelectTheme,
                    isLandscape = isLandscape,
                    selectedTab = selectedTab,
                    onSelectTab = { selectedTab = it },
                    onGoHome = {
                        if (selectedTab == HomeTab.Account) {
                            selectedTab = HomeTab.Devices
                        }
                    },
                    onAddConnection = {
                        connectError = null
                        connectNotice = null
                        selectedTab = HomeTab.Connect
                    },
                    onSelectSession = { session ->
                        SessionManager.switchTo(session.id)
                        onOpenSession(session.id)
                    },
                    onCloseSession = { session ->
                        SessionManager.closeSession(session.id)
                    }
                )
                HorizontalDivider(thickness = 1.dp, color = colors.border)
                if (!isLandscape) {
                    MinimalNavigationBar(
                        selectedTab = selectedTab,
                        onSelectTab = { selectedTab = it }
                    )
                    HorizontalDivider(thickness = 1.dp, color = colors.border)
                }
            }
        },
        bottomBar = {
            if (!isLandscape && !imeVisible) {
                val hasUpdate = updateState is AppUpdateUiState.Available ||
                    updateState is AppUpdateUiState.Downloading ||
                    updateState is AppUpdateUiState.Verifying ||
                    updateState is AppUpdateUiState.PermissionRequired ||
                    updateState is AppUpdateUiState.ReadyToInstall
                AccountFooterBar(
                    session = accountSession,
                    selected = selectedTab == HomeTab.Account,
                    hasUpdateBadge = hasUpdate,
                    onClick = { selectedTab = HomeTab.Account },
                    onSignOut = { confirmFooterSignOut = true }
                )
            }
        }
    ) { padding ->
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(colors.canvas)
                .padding(padding)
                .then(
                    if (isLandscape) Modifier.navigationBarsPadding() else Modifier
                )
        ) {
            when (selectedTab) {
                HomeTab.Connect -> ConnectTab(
                    address = address,
                    onAddressChange = {
                        address = it
                        selectedHostTitle = ""
                        connectError = null
                        connectNotice = null
                    },
                    pairingCode = pairingCode,
                    onCodeChange = {
                        pairingCode = it
                        connectError = null
                        connectNotice = null
                    },
                    nativeDisplaySize = nativeDisplaySize,
                    resolutionChoice = resolutionChoice,
                    onResolutionChange = { choice ->
                        resolutionChoice = choice
                        prefs.saveResolutionChoice(choice.name)
                    },
                    codecPref = codecPref,
                    onCodecChange = { codecPref = it },
                    hdrEnabled = hdrEnabled,
                    onHdrChange = { hdrEnabled = it },
                    maxFps = maxFps,
                    onFpsChange = { maxFps = it },
                    bitrateMbps = bitrateMbps,
                    onBitrateChange = { bitrateMbps = it },
                    framePacingMode = framePacingMode,
                    onFramePacingChange = { framePacingMode = it },
                    error = connectError,
                    notice = connectNotice,
                    onQrDecoded = { scannedAddress, scannedCode ->
                        address = scannedAddress
                        pairingCode = scannedCode
                        selectedHostTitle = ""
                        connectError = null
                        connectNotice = context.getString(R.string.qr_filled_notice)
                    },
                    onConnect = { launchWithPreferences(address, pairingCode, selectedHostTitle) }
                )

                HomeTab.Devices -> MyDevicesTab(
                    signedIn = accountSession.token.isNotBlank(),
                    accountServerUrl = accountSession.serverUrl,
                    authToken = accountSession.token,
                    devices = devices,
                    loading = devicesLoading,
                    error = devicesError,
                    nearbyHosts = nearbyHosts,
                    nearbyLoading = nearbyLoading,
                    nativeDisplaySize = nativeDisplaySize,
                    resolutionChoice = resolutionChoice,
                    onResolutionChange = { choice ->
                        resolutionChoice = choice
                        prefs.saveResolutionChoice(choice.name)
                    },
                    codecPref = codecPref,
                    onCodecChange = { codecPref = it },
                    hdrEnabled = hdrEnabled,
                    onHdrChange = { hdrEnabled = it },
                    maxFps = maxFps,
                    onFpsChange = { maxFps = it },
                    bitrateMbps = bitrateMbps,
                    onBitrateChange = { bitrateMbps = it },
                    framePacingMode = framePacingMode,
                    onFramePacingChange = { framePacingMode = it },
                    onRefresh = {
                        refreshDevices()
                        scanNearby()
                    },
                    onScanNearby = { scanNearby() },
                    onGoAccount = { selectedTab = HomeTab.Account },
                    onConnectDevice = { device ->
                        val hostAddr = device.hostAddress.orEmpty()
                        val code = device.pairingCode.orEmpty()
                        if ((hostAddr.isNotBlank() || device.relayAvailable || device.hasIroh) && code.isNotBlank()) {
                            if (hostAddr.isNotBlank()) {
                                address = hostAddr
                            }
                            pairingCode = code
                            selectedHostTitle = device.name
                            launchWithPreferences(
                                targetAddress = hostAddr,
                                targetCode = code,
                                targetTitle = device.name,
                                relayAccountServerUrl = accountSession.serverUrl,
                                relayAuthToken = accountSession.token,
                                relayDeviceId = device.deviceId
                            )
                        } else {
                            address = hostAddr
                            selectedHostTitle = device.name
                            selectedTab = HomeTab.Connect
                            connectNotice = null
                            connectError = context.getString(R.string.err_device_missing_address_or_code)
                        }
                    },
                    onDeviceUpdated = { updated ->
                        devices = devices.map { existing ->
                            if (existing.deviceId == updated.deviceId) updated else existing
                        }
                    },
                    onDeleteDevice = { device ->
                        scope.launch {
                            val result = withContext(Dispatchers.IO) {
                                runCatching {
                                    NativeBridge.accountDeleteDevice(
                                        accountSession.serverUrl,
                                        accountSession.token,
                                        device.deviceId
                                    )
                                }.fold(
                                    onSuccess = { JsonParsers.parseDeleteResult(it) },
                                    onFailure = { Result.failure(it) }
                                )
                            }
                            result.onSuccess {
                                devices = devices.filterNot { it.deviceId == device.deviceId }
                            }.onFailure {
                                devicesError = it.message ?: context.getString(R.string.err_remove_device)
                            }
                        }
                    },
                    onSelectNearbyHost = { host ->
                        address = host.address
                        selectedHostTitle = host.hostName
                        connectNotice = null
                        connectError = null
                        selectedTab = HomeTab.Connect
                    }
                )

                HomeTab.Account -> AccountTab(
                    session = accountSession,
                    onSessionUpdated = { updated ->
                        accountSession = updated
                        prefs.saveSession(updated)
                    },
                    onServerUrlChanged = { url ->
                        accountSession = accountSession.copy(serverUrl = url)
                        prefs.saveServerUrl(url)
                    },
                    onSignOut = { signOut() },
                    currentTheme = currentTheme,
                    onSelectTheme = onSelectTheme,
                    currentVersion = BuildConfig.VERSION_NAME,
                    updateState = updateState,
                    onCheckUpdates = onCheckUpdates,
                    onDownloadAndInstall = onDownloadAndInstall,
                    onInstallReady = onInstallReady
                )
            }
        }
    }

    if (confirmFooterSignOut) {
        ConfirmActionDialog(
            title = stringResource(R.string.confirm_sign_out_title),
            message = stringResource(R.string.confirm_sign_out_message),
            confirmLabel = stringResource(R.string.action_sign_out),
            onConfirm = {
                confirmFooterSignOut = false
                signOut()
            },
            onDismiss = { confirmFooterSignOut = false }
        )
    }
}

@Composable
private fun MinimalTopBar(
    sessions: List<ManagedSession>,
    currentLocale: AppLocale,
    onSelectLocale: (AppLocale) -> Unit,
    currentTheme: AppThemeMode,
    onSelectTheme: (AppThemeMode) -> Unit,
    isLandscape: Boolean,
    selectedTab: HomeTab,
    onSelectTab: (HomeTab) -> Unit,
    onGoHome: () -> Unit,
    onAddConnection: () -> Unit,
    onSelectSession: (ManagedSession) -> Unit,
    onCloseSession: (ManagedSession) -> Unit
) {
    val colors = LocalRemotersColors.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .displayCutoutPadding()
            .height(48.dp)
            .background(colors.sidebar)
            .padding(horizontal = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        Box(
            contentAlignment = Alignment.CenterStart,
            modifier = Modifier
                .heightIn(min = 40.dp)
                .clip(RoundedCornerShape(6.dp))
                .clickable(onClick = onGoHome)
                .padding(horizontal = 2.dp)
        ) {
            Text(
                text = stringResource(R.string.app_name),
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.2).sp,
                color = colors.ink,
                maxLines = 1
            )
        }

        if (isLandscape) {
            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                LandscapeNavTabs.forEach { tab ->
                    val selected = selectedTab == tab
                    Box(
                        contentAlignment = Alignment.Center,
                        modifier = Modifier
                            .height(40.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (selected) colors.surfaceHover else Color.Transparent)
                            .clickable { onSelectTab(tab) }
                            .padding(horizontal = 10.dp)
                    ) {
                        Text(
                            text = tab.labelText(),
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

        Row(
            modifier = Modifier
                .weight(1f)
                .horizontalScroll(rememberScrollState()),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            if (sessions.isNotEmpty()) {
                sessions.forEach { session ->
                    SessionTabPill(
                        session = session,
                        selected = false,
                        onClick = { onSelectSession(session) },
                        onClose = { onCloseSession(session) }
                    )
                }
                TopBarAddTabButton(onClick = onAddConnection)
            }
        }

        ThemePickerPill(
            currentTheme = currentTheme,
            onSelectTheme = onSelectTheme
        )

        LanguagePickerPill(
            currentLocale = currentLocale,
            onSelectLocale = onSelectLocale
        )
    }
}

@Composable
private fun MinimalNavigationBar(
    selectedTab: HomeTab,
    onSelectTab: (HomeTab) -> Unit
) {
    val colors = LocalRemotersColors.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .displayCutoutPadding()
            .background(colors.canvas)
            .padding(horizontal = 20.dp),
        horizontalArrangement = Arrangement.spacedBy(22.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        TopNavTabs.forEach { tab ->
            val selected = selectedTab == tab
            Column(
                modifier = Modifier
                    .width(IntrinsicSize.Max)
                    .heightIn(min = 44.dp)
                    .clickable { onSelectTab(tab) },
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Bottom
            ) {
                Text(
                    text = tab.labelText(),
                    fontSize = 13.sp,
                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                    color = if (selected) colors.ink else colors.muted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = 12.dp, bottom = 10.dp)
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(2.dp)
                        .background(if (selected) colors.ink else Color.Transparent)
                )
            }
        }
    }
}

@Composable
private fun AccountFooterBar(
    session: SavedAccountSession,
    selected: Boolean,
    hasUpdateBadge: Boolean = false,
    onClick: () -> Unit,
    onSignOut: () -> Unit
) {
    val colors = LocalRemotersColors.current
    val signedIn = session.token.isNotBlank()

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(colors.sidebar)
            .navigationBarsPadding()
    ) {
        HorizontalDivider(thickness = 1.dp, color = colors.border)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .displayCutoutPadding()
                .background(if (selected) colors.surfaceHover else colors.sidebar)
                .padding(horizontal = 12.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            if (signedIn) {
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onClick)
                        .padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    StatusDot(online = true, sharing = true, size = 6.dp)
                    Text(
                        text = "@${session.username.ifBlank { session.displayName }}",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = colors.ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    if (hasUpdateBadge) {
                        Box(
                            modifier = Modifier
                                .size(6.dp)
                                .clip(CircleShape)
                                .background(RemotersColors.Accent)
                        )
                    }
                }

                if (!selected) {
                    Box(
                        contentAlignment = Alignment.Center,
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onSignOut)
                            .padding(horizontal = 12.dp)
                    ) {
                        Text(
                            text = stringResource(R.string.action_sign_out),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = colors.muted,
                            maxLines = 1
                        )
                    }
                }
            } else {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onClick)
                        .padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Text(
                            text = stringResource(R.string.tab_account),
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = colors.muted
                        )
                        if (hasUpdateBadge) {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .clip(CircleShape)
                                    .background(RemotersColors.Accent)
                            )
                        }
                    }
                    Text(
                        text = stringResource(R.string.action_sign_in),
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = colors.ink
                    )
                }
            }
        }
    }
}
