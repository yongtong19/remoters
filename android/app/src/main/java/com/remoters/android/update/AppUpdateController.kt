package com.remoters.android.update

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.io.File
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

sealed interface AppUpdateUiState {
    data object Idle : AppUpdateUiState
    data object Checking : AppUpdateUiState
    data class UpToDate(val currentVersion: String) : AppUpdateUiState
    data class Available(val release: AppUpdateRelease) : AppUpdateUiState
    data class Downloading(
        val release: AppUpdateRelease,
        val bytesRead: Long,
        val totalBytes: Long
    ) : AppUpdateUiState {
        val progress: Float
            get() = if (totalBytes > 0L) {
                (bytesRead.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f)
            } else {
                0f
            }
    }

    data class Verifying(val release: AppUpdateRelease) : AppUpdateUiState
    data class PermissionRequired(val release: AppUpdateRelease, val apkFile: File) : AppUpdateUiState
    data class ReadyToInstall(val release: AppUpdateRelease, val apkFile: File) : AppUpdateUiState
    data class Error(val message: String, val release: AppUpdateRelease? = null) : AppUpdateUiState
}

object AppUpdateController {
    private val executor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "remoters-app-update").apply { isDaemon = true }
    }
    private val silentCheckStarted = AtomicBoolean(false)
    private val busy = AtomicBoolean(false)

    private val _state = MutableStateFlow<AppUpdateUiState>(AppUpdateUiState.Idle)
    val state: StateFlow<AppUpdateUiState> = _state.asStateFlow()

    val hasAvailableUpdate: Boolean
        get() = when (_state.value) {
            is AppUpdateUiState.Available,
            is AppUpdateUiState.Downloading,
            is AppUpdateUiState.Verifying,
            is AppUpdateUiState.PermissionRequired,
            is AppUpdateUiState.ReadyToInstall -> true
            else -> false
        }

    fun checkSilentlyOnce(currentVersion: String) {
        if (!silentCheckStarted.compareAndSet(false, true)) return
        if (!busy.compareAndSet(false, true)) return
        executor.execute {
            try {
                when (val result = AppUpdateChecker.checkForUpdate(currentVersion)) {
                    is UpdateCheckResult.UpdateAvailable -> {
                        _state.value = AppUpdateUiState.Available(result.release)
                    }
                    is UpdateCheckResult.UpToDate -> {
                        _state.value = AppUpdateUiState.UpToDate(result.currentVersion)
                    }
                    is UpdateCheckResult.Error -> {
                        // Silent check fails quietly without showing an error banner
                    }
                }
            } finally {
                busy.set(false)
            }
        }
    }

    fun checkManually(currentVersion: String) {
        if (!busy.compareAndSet(false, true)) return
        _state.value = AppUpdateUiState.Checking
        executor.execute {
            try {
                when (val result = AppUpdateChecker.checkForUpdate(currentVersion)) {
                    is UpdateCheckResult.UpdateAvailable -> {
                        _state.value = AppUpdateUiState.Available(result.release)
                    }
                    is UpdateCheckResult.UpToDate -> {
                        _state.value = AppUpdateUiState.UpToDate(result.currentVersion)
                    }
                    is UpdateCheckResult.Error -> {
                        _state.value = AppUpdateUiState.Error(result.message)
                    }
                }
            } finally {
                busy.set(false)
            }
        }
    }

    fun downloadAndInstall(
        context: Context,
        release: AppUpdateRelease,
        currentVersion: String
    ) {
        if (!busy.compareAndSet(false, true)) return
        val appCtx = context.applicationContext
        _state.value = AppUpdateUiState.Downloading(release, 0L, release.assetSizeBytes)
        executor.execute {
            try {
                val downloadResult = AppUpdateInstaller.downloadAndVerifyApk(
                    context = appCtx,
                    release = release,
                    userAgentVersion = currentVersion,
                    onProgress = { read, total ->
                        _state.value = AppUpdateUiState.Downloading(release, read, total)
                    },
                    onVerifying = {
                        _state.value = AppUpdateUiState.Verifying(release)
                    }
                )
                downloadResult.onSuccess { apkFile ->
                    if (!AppUpdateInstaller.canRequestPackageInstalls(appCtx)) {
                        _state.value = AppUpdateUiState.PermissionRequired(release, apkFile)
                    } else {
                        _state.value = AppUpdateUiState.ReadyToInstall(release, apkFile)
                        AppUpdateInstaller.launchApkInstaller(appCtx, apkFile).onFailure { err ->
                            _state.value = AppUpdateUiState.Error(
                                err.message ?: "Failed to launch installer.",
                                release
                            )
                        }
                    }
                }.onFailure { err ->
                    _state.value = AppUpdateUiState.Error(
                        err.message ?: "Download failed.",
                        release
                    )
                }
            } finally {
                busy.set(false)
            }
        }
    }

    fun installOrRequestPermission(context: Context, release: AppUpdateRelease, apkFile: File) {
        val appCtx = context.applicationContext
        if (!apkFile.isFile) {
            _state.value = AppUpdateUiState.Available(release)
            return
        }
        if (!AppUpdateInstaller.canRequestPackageInstalls(appCtx)) {
            _state.value = AppUpdateUiState.PermissionRequired(release, apkFile)
            runCatching {
                context.startActivity(AppUpdateInstaller.createUnknownSourcesSettingsIntent(appCtx))
            }
            return
        }
        _state.value = AppUpdateUiState.ReadyToInstall(release, apkFile)
        AppUpdateInstaller.launchApkInstaller(appCtx, apkFile).onFailure { err ->
            _state.value = AppUpdateUiState.Error(
                err.message ?: "Failed to launch installer.",
                release
            )
        }
    }

    fun onResumeCheckPendingInstall(context: Context) {
        val current = _state.value
        if (current is AppUpdateUiState.PermissionRequired &&
            current.apkFile.isFile &&
            AppUpdateInstaller.canRequestPackageInstalls(context.applicationContext)
        ) {
            installOrRequestPermission(context, current.release, current.apkFile)
        }
    }
}
