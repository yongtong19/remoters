package com.remoters.android.ui

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.ImageReader
import android.net.Uri
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Size
import android.view.Surface
import android.view.TextureView
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.PhotoLibrary
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.remoters.android.R
import com.remoters.android.nativebridge.NativeBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs

@Composable
internal fun QrScannerDialog(
    onDecoded: (address: String, code: String) -> Unit,
    onDismiss: () -> Unit
) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val scope = rememberCoroutineScope()

    val currentOnDecoded by rememberUpdatedState(onDecoded)
    val currentOnDismiss by rememberUpdatedState(onDismiss)

    var hasCameraPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED
        )
    }
    var permissionRequested by remember { mutableStateOf(false) }
    var isDecodingGallery by remember { mutableStateOf(false) }
    var errorMessage by remember { mutableStateOf<String?>(null) }
    var cameraError by remember { mutableStateOf<String?>(null) }
    var textureViewRef by remember { mutableStateOf<TextureView?>(null) }

    val permissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        hasCameraPermission = granted
        permissionRequested = true
        if (granted) {
            cameraError = null
        }
    }

    val galleryLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.GetContent()
    ) { uri: Uri? ->
        if (uri == null) return@rememberLauncherForActivityResult
        scope.launch {
            isDecodingGallery = true
            errorMessage = null
            val result = withContext(Dispatchers.IO) {
                decodeQrFromImageUri(context, uri)
            }
            isDecodingGallery = false
            result.onSuccess { payload ->
                currentOnDecoded(payload.address, payload.code)
            }.onFailure { err ->
                errorMessage = err.message ?: context.getString(R.string.err_qr_read_image)
            }
        }
    }

    LaunchedEffect(Unit) {
        if (!hasCameraPermission && !permissionRequested) {
            permissionLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    val cameraController = remember(context) {
        Camera2QrController(
            context = context,
            onQrDecoded = { payload ->
                currentOnDecoded(payload.address, payload.code)
            },
            onQrErrorHint = { hint ->
                if (!isDecodingGallery) {
                    errorMessage = hint
                }
            },
            onCameraError = { err ->
                cameraError = err
            }
        )
    }

    DisposableEffect(lifecycleOwner, cameraController, hasCameraPermission) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> {
                    val tv = textureViewRef
                    if (hasCameraPermission && tv != null && tv.isAvailable) {
                        cameraController.openCameraIfReady(tv)
                    }
                }
                Lifecycle.Event.ON_PAUSE -> {
                    cameraController.closeCamera()
                }
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
        }
    }

    DisposableEffect(cameraController) {
        onDispose {
            cameraController.release()
        }
    }

    Dialog(
        onDismissRequest = { currentOnDismiss() },
        properties = DialogProperties(usePlatformDefaultWidth = false)
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 24.dp)
                .widthIn(max = 520.dp),
            shape = RoundedCornerShape(14.dp),
            color = colors.canvas,
            border = androidx.compose.foundation.BorderStroke(1.dp, colors.border)
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = stringResource(R.string.qr_scanner_title),
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = colors.ink
                    )
                    Box(
                        modifier = Modifier
                            .size(36.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { currentOnDismiss() },
                        contentAlignment = Alignment.Center
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = stringResource(R.string.action_close),
                            tint = colors.muted,
                            modifier = Modifier.size(18.dp)
                        )
                    }
                }

                Text(
                    text = stringResource(R.string.qr_scanner_hint),
                    fontSize = 12.sp,
                    color = colors.muted
                )

                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 360.dp)
                        .aspectRatio(1f, matchHeightConstraintsFirst = false)
                        .clip(RoundedCornerShape(10.dp))
                        .background(Color.Black)
                        .border(1.dp, colors.border, RoundedCornerShape(10.dp)),
                    contentAlignment = Alignment.Center
                ) {
                    when {
                        !hasCameraPermission -> {
                            Column(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .background(colors.surface)
                                    .padding(20.dp),
                                verticalArrangement = Arrangement.spacedBy(
                                    12.dp,
                                    Alignment.CenterVertically
                                ),
                                horizontalAlignment = Alignment.CenterHorizontally
                            ) {
                                Text(
                                    text = stringResource(R.string.qr_camera_permission_needed),
                                    fontSize = 13.sp,
                                    color = colors.muted,
                                    textAlign = TextAlign.Center
                                )
                                CompactPrimaryButton(
                                    label = stringResource(R.string.action_grant_camera),
                                    onClick = {
                                        permissionLauncher.launch(Manifest.permission.CAMERA)
                                    }
                                )
                            }
                        }

                        cameraError != null -> {
                            Column(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .background(colors.surface)
                                    .padding(20.dp),
                                verticalArrangement = Arrangement.Center,
                                horizontalAlignment = Alignment.CenterHorizontally
                            ) {
                                Text(
                                    text = cameraError.orEmpty(),
                                    fontSize = 13.sp,
                                    color = colors.muted,
                                    textAlign = TextAlign.Center
                                )
                            }
                        }

                        else -> {
                            AndroidView(
                                modifier = Modifier.fillMaxSize(),
                                factory = { viewContext ->
                                    TextureView(viewContext).also { tv ->
                                        textureViewRef = tv
                                        cameraController.attachTextureView(tv)
                                    }
                                },
                                update = { tv ->
                                    textureViewRef = tv
                                    if (tv.isAvailable) {
                                        cameraController.openCameraIfReady(tv)
                                    }
                                }
                            )

                            // Viewfinder corner/frame guide
                            Box(
                                modifier = Modifier
                                    .fillMaxSize(0.66f)
                                    .border(
                                        width = 2.dp,
                                        color = Color.White.copy(alpha = 0.75f),
                                        shape = RoundedCornerShape(12.dp)
                                    )
                            )
                        }
                    }

                    if (isDecodingGallery) {
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .background(Color.Black.copy(alpha = 0.55f)),
                            contentAlignment = Alignment.Center
                        ) {
                            Column(
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(8.dp)
                            ) {
                                CircularProgressIndicator(
                                    color = Color.White,
                                    modifier = Modifier.size(28.dp),
                                    strokeWidth = 2.5.dp
                                )
                                Text(
                                    text = stringResource(R.string.qr_decoding_image),
                                    fontSize = 12.sp,
                                    color = Color.White
                                )
                            }
                        }
                    }
                }

                if (errorMessage != null) {
                    NoticeBanner(message = errorMessage.orEmpty(), isError = true)
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    CompactSecondaryButton(
                        label = stringResource(R.string.qr_pick_from_gallery),
                        icon = Icons.Rounded.PhotoLibrary,
                        enabled = !isDecodingGallery,
                        onClick = { galleryLauncher.launch("image/*") },
                        modifier = Modifier.weight(1f)
                    )
                    CompactSecondaryButton(
                        label = stringResource(R.string.action_cancel),
                        onClick = { currentOnDismiss() }
                    )
                }
            }
        }
    }
}

private fun decodeQrFromImageUri(context: Context, uri: Uri): Result<PairingQrPayload> = runCatching {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    context.contentResolver.openInputStream(uri)?.use { stream ->
        BitmapFactory.decodeStream(stream, null, bounds)
    } ?: error(context.getString(R.string.err_qr_read_image))

    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) {
        error(context.getString(R.string.err_qr_read_image))
    }

    val sampleSize = computeDecodeSampleSize(bounds.outWidth, bounds.outHeight, maxDim = 1600)
    val decodeOpts = BitmapFactory.Options().apply {
        inSampleSize = sampleSize
        inPreferredConfig = Bitmap.Config.ARGB_8888
    }
    val rawBitmap = context.contentResolver.openInputStream(uri)?.use { stream ->
        BitmapFactory.decodeStream(stream, null, decodeOpts)
    } ?: error(context.getString(R.string.err_qr_read_image))

    val argbBitmap = if (rawBitmap.config == Bitmap.Config.ARGB_8888) {
        rawBitmap
    } else {
        rawBitmap.copy(Bitmap.Config.ARGB_8888, false).also { rawBitmap.recycle() }
    }

    try {
        val w = argbBitmap.width
        val h = argbBitmap.height
        val pixels = IntArray(w * h)
        argbBitmap.getPixels(pixels, 0, w, 0, 0, w, h)
        val luma = argbPixelsToLuma(pixels, w, h)
        val json = NativeBridge.decodePairingQrLuma(luma, w, h)
        JsonParsers.parsePairingQrResult(json).getOrThrow()
    } finally {
        argbBitmap.recycle()
    }
}

private class Camera2QrController(
    private val context: Context,
    private val onQrDecoded: (PairingQrPayload) -> Unit,
    private val onQrErrorHint: (String?) -> Unit,
    private val onCameraError: (String) -> Unit
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val cameraThread = HandlerThread("RemotersQrCamera").apply { start() }
    private val cameraHandler = Handler(cameraThread.looper)
    private val decodeExecutor = Executors.newSingleThreadExecutor()

    private val isDecodingFrame = AtomicBoolean(false)
    private val hasSucceeded = AtomicBoolean(false)
    private val isReleased = AtomicBoolean(false)
    private val isOpeningOrOpen = AtomicBoolean(false)

    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var imageReader: ImageReader? = null
    private var previewSize: Size = Size(1280, 720)
    private var analysisSize: Size = Size(1280, 720)
    private var sensorOrientation: Int = 90
    private var supportsContinuousAf: Boolean = false

    fun attachTextureView(textureView: TextureView) {
        textureView.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(
                surface: SurfaceTexture,
                width: Int,
                height: Int
            ) {
                openCameraIfReady(textureView)
            }

            override fun onSurfaceTextureSizeChanged(
                surface: SurfaceTexture,
                width: Int,
                height: Int
            ) {
                configureTransform(textureView, width, height)
            }

            override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
                closeCamera()
                return true
            }

            override fun onSurfaceTextureUpdated(surface: SurfaceTexture) = Unit
        }
    }

    @SuppressLint("MissingPermission")
    fun openCameraIfReady(textureView: TextureView) {
        if (isReleased.get() || hasSucceeded.get()) return
        if (!textureView.isAvailable) return
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        if (!isOpeningOrOpen.compareAndSet(false, true)) return

        val manager = context.getSystemService(Context.CAMERA_SERVICE) as? CameraManager
        if (manager == null) {
            isOpeningOrOpen.set(false)
            postCameraError(context.getString(R.string.qr_no_camera_available))
            return
        }

        val cameraId = selectCameraId(manager)
        if (cameraId == null) {
            isOpeningOrOpen.set(false)
            postCameraError(context.getString(R.string.qr_no_camera_available))
            return
        }

        try {
            val chars = manager.getCameraCharacteristics(cameraId)
            sensorOrientation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            val afModes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)
            supportsContinuousAf = afModes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)

            val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            if (map == null) {
                isOpeningOrOpen.set(false)
                postCameraError(context.getString(R.string.qr_no_camera_available))
                return
            }

            analysisSize = chooseBestSize(
                map.getOutputSizes(ImageFormat.YUV_420_888),
                targetWidth = 1280,
                targetHeight = 720
            )
            previewSize = chooseBestSize(
                map.getOutputSizes(SurfaceTexture::class.java),
                targetWidth = analysisSize.width,
                targetHeight = analysisSize.height
            )

            mainHandler.post {
                if (textureView.isAvailable) {
                    configureTransform(textureView, textureView.width, textureView.height)
                }
            }

            manager.openCamera(
                cameraId,
                object : CameraDevice.StateCallback() {
                    override fun onOpened(camera: CameraDevice) {
                        if (isReleased.get() || hasSucceeded.get()) {
                            camera.close()
                            isOpeningOrOpen.set(false)
                            return
                        }
                        cameraDevice = camera
                        startPreviewAndAnalysis(camera, textureView)
                    }

                    override fun onDisconnected(camera: CameraDevice) {
                        camera.close()
                        if (cameraDevice === camera) {
                            cameraDevice = null
                        }
                        isOpeningOrOpen.set(false)
                    }

                    override fun onError(camera: CameraDevice, error: Int) {
                        camera.close()
                        if (cameraDevice === camera) {
                            cameraDevice = null
                        }
                        isOpeningOrOpen.set(false)
                        postCameraError(context.getString(R.string.qr_no_camera_available))
                    }
                },
                cameraHandler
            )
        } catch (_: Throwable) {
            isOpeningOrOpen.set(false)
            postCameraError(context.getString(R.string.qr_no_camera_available))
        }
    }

    @Suppress("DEPRECATION")
    private fun startPreviewAndAnalysis(camera: CameraDevice, textureView: TextureView) {
        val surfaceTexture = textureView.surfaceTexture
        if (surfaceTexture == null) {
            closeCamera()
            return
        }
        surfaceTexture.setDefaultBufferSize(previewSize.width, previewSize.height)
        val previewSurface = Surface(surfaceTexture)

        val reader = ImageReader.newInstance(
            analysisSize.width,
            analysisSize.height,
            ImageFormat.YUV_420_888,
            2
        )
        reader.setOnImageAvailableListener(
            { r -> processAvailableImage(r) },
            cameraHandler
        )
        imageReader = reader

        try {
            camera.createCaptureSession(
                listOf(previewSurface, reader.surface),
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        if (isReleased.get() || cameraDevice == null || hasSucceeded.get()) {
                            session.close()
                            return
                        }
                        captureSession = session
                        try {
                            val req = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                                addTarget(previewSurface)
                                addTarget(reader.surface)
                                set(
                                    CaptureRequest.CONTROL_MODE,
                                    CaptureRequest.CONTROL_MODE_AUTO
                                )
                                set(
                                    CaptureRequest.CONTROL_AE_MODE,
                                    CaptureRequest.CONTROL_AE_MODE_ON
                                )
                                if (supportsContinuousAf) {
                                    set(
                                        CaptureRequest.CONTROL_AF_MODE,
                                        CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                                    )
                                }
                            }
                            session.setRepeatingRequest(req.build(), null, cameraHandler)
                        } catch (_: Throwable) {
                            postCameraError(context.getString(R.string.qr_no_camera_available))
                        }
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) {
                        session.close()
                        postCameraError(context.getString(R.string.qr_no_camera_available))
                    }
                },
                cameraHandler
            )
        } catch (_: Throwable) {
            closeCamera()
            postCameraError(context.getString(R.string.qr_no_camera_available))
        }
    }

    private fun processAvailableImage(reader: ImageReader) {
        val image = try {
            reader.acquireLatestImage()
        } catch (_: Throwable) {
            null
        } ?: return

        try {
            if (isReleased.get() || hasSucceeded.get()) return
            if (!isDecodingFrame.compareAndSet(false, true)) return

            val yPlane = image.planes.firstOrNull()
            if (yPlane == null) {
                isDecodingFrame.set(false)
                return
            }
            val luma = packYPlaneLuma(
                yBuffer = yPlane.buffer,
                width = image.width,
                height = image.height,
                rowStride = yPlane.rowStride,
                pixelStride = yPlane.pixelStride
            )
            val width = image.width
            val height = image.height

            decodeExecutor.execute {
                try {
                    if (isReleased.get() || hasSucceeded.get()) return@execute
                    val json = NativeBridge.decodePairingQrLuma(luma, width, height)
                    val parsed = JsonParsers.parsePairingQrResult(json)
                    parsed.onSuccess { payload ->
                        if (hasSucceeded.compareAndSet(false, true)) {
                            mainHandler.post {
                                if (!isReleased.get()) {
                                    onQrDecoded(payload)
                                }
                            }
                        }
                    }.onFailure { err ->
                        val msg = err.message.orEmpty()
                        mainHandler.post {
                            if (!isReleased.get() && !hasSucceeded.get()) {
                                if (msg.contains("No QR code found", ignoreCase = true)) {
                                    onQrErrorHint(null)
                                } else if (msg.isNotBlank()) {
                                    onQrErrorHint(msg)
                                }
                            }
                        }
                    }
                } catch (_: Throwable) {
                    // Ignore transient frame decode failure and keep scanning.
                } finally {
                    isDecodingFrame.set(false)
                }
            }
        } catch (_: Throwable) {
            isDecodingFrame.set(false)
        } finally {
            image.close()
        }
    }

    fun closeCamera() {
        isOpeningOrOpen.set(false)
        try {
            captureSession?.close()
        } catch (_: Throwable) {
        }
        captureSession = null

        try {
            cameraDevice?.close()
        } catch (_: Throwable) {
        }
        cameraDevice = null

        try {
            imageReader?.close()
        } catch (_: Throwable) {
        }
        imageReader = null
    }

    fun release() {
        if (!isReleased.compareAndSet(false, true)) return
        closeCamera()
        decodeExecutor.shutdownNow()
        cameraThread.quitSafely()
    }

    private fun postCameraError(message: String) {
        mainHandler.post {
            if (!isReleased.get()) {
                onCameraError(message)
            }
        }
    }

    private fun selectCameraId(manager: CameraManager): String? {
        val ids = manager.cameraIdList
        if (ids.isEmpty()) return null
        return ids.firstOrNull { id ->
            val facing = manager.getCameraCharacteristics(id)
                .get(CameraCharacteristics.LENS_FACING)
            facing == CameraCharacteristics.LENS_FACING_BACK
        } ?: ids.firstOrNull()
    }

    private fun chooseBestSize(sizes: Array<Size>?, targetWidth: Int, targetHeight: Int): Size {
        if (sizes.isNullOrEmpty()) return Size(targetWidth, targetHeight)
        val targetRatio = targetWidth.toFloat() / targetHeight.toFloat()
        val bounded = sizes.filter { it.width in 480..1920 && it.height in 360..1440 }
        val pool = bounded.ifEmpty { sizes.toList() }
        return pool.minWithOrNull(
            compareBy<Size> {
                val ratio = it.width.toFloat() / it.height.toFloat()
                abs(ratio - targetRatio)
            }.thenBy {
                abs(it.width * it.height - targetWidth * targetHeight)
            }
        ) ?: Size(targetWidth, targetHeight)
    }

    private fun configureTransform(textureView: TextureView, viewWidth: Int, viewHeight: Int) {
        if (viewWidth <= 0 || viewHeight <= 0) return
        val displayRotation = textureView.display?.rotation ?: Surface.ROTATION_0
        val displayDegrees = when (displayRotation) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }

        val matrix = Matrix()
        val viewRect = RectF(0f, 0f, viewWidth.toFloat(), viewHeight.toFloat())
        val centerX = viewRect.centerX()
        val centerY = viewRect.centerY()

        // Account for sensor orientation vs display rotation so the preview fills the square frame.
        val relativeRotation = (sensorOrientation - displayDegrees + 360) % 360
        val swapDimensions = relativeRotation == 90 || relativeRotation == 270
        val contentWidth = if (swapDimensions) previewSize.height.toFloat() else previewSize.width.toFloat()
        val contentHeight = if (swapDimensions) previewSize.width.toFloat() else previewSize.height.toFloat()

        val bufferRect = RectF(0f, 0f, previewSize.height.toFloat(), previewSize.width.toFloat())
        bufferRect.offset(centerX - bufferRect.centerX(), centerY - bufferRect.centerY())

        if (Surface.ROTATION_90 == displayRotation || Surface.ROTATION_270 == displayRotation) {
            matrix.setRectToRect(viewRect, bufferRect, Matrix.ScaleToFit.FILL)
            val scale = maxOf(
                viewHeight.toFloat() / previewSize.height,
                viewWidth.toFloat() / previewSize.width
            )
            matrix.postScale(scale, scale, centerX, centerY)
            matrix.postRotate((90 * (displayRotation - 2)).toFloat(), centerX, centerY)
        } else {
            val scaleX = maxOf(viewWidth / contentWidth, viewHeight / contentHeight) *
                (contentWidth / viewWidth)
            val scaleY = maxOf(viewWidth / contentWidth, viewHeight / contentHeight) *
                (contentHeight / viewHeight)
            matrix.setScale(scaleX, scaleY, centerX, centerY)
        }
        textureView.setTransform(matrix)
    }
}
