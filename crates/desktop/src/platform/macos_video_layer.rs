//! Dedicated macOS native video presentation layer backed by `AVSampleBufferDisplayLayer`.
//!
//! Inserts a non-interactive host `NSView` directly below GPUI's `GPUIView` inside the
//! `NSWindow`'s `contentView`. Because GPUI 0.2.2's `CAMetalLayer` is already non-opaque and
//! clears its drawable to transparent black `(0, 0, 0, 0)`, leaving the session viewport
//! unpainted in GPUI allows CoreAnimation to composite all GPUI overlays (Control Pill,
//! Stats HUD, Fullscreen Top Bar, Transfer Toast, Custom Cursor, TitleBar) in hardware on
//! top of `AVSampleBufferDisplayLayer`, while steady-state decoded `CVPixelBuffer` frames
//! enqueue directly to the display layer without triggering GPUI tree re-renders.

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const NATIVE_VIDEO_LAYER_ENV: &str = "REMOTERS_NATIVE_VIDEO_LAYER";

/// Parses `REMOTERS_NATIVE_VIDEO_LAYER`. Enabled by default; `"0"`, `"false"`, `"no"`,
/// and `"off"` (case-insensitive) disable the native layer and fall back to `gpui::surface`.
pub fn parse_env_enabled(raw: Option<&str>) -> bool {
    let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return true;
    };
    !matches!(
        value.to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Returns `true` unless `REMOTERS_NATIVE_VIDEO_LAYER` explicitly disables the native layer.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn env_enabled() -> bool {
    parse_env_enabled(std::env::var(NATIVE_VIDEO_LAYER_ENV).ok().as_deref())
}

/// Returns `true` for 8-bit SDR NV12 pixel formats (`420f` and `420v`), excluding 10-bit HDR P010.
pub fn is_sdr_8bit_pixel_format(pixel_format: u32) -> bool {
    matches!(pixel_format, 0x3432_3066 | 0x3432_3076)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl RectF {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn approx_eq(self, other: Self, epsilon: f64) -> bool {
        (self.x - other.x).abs() <= epsilon
            && (self.y - other.y).abs() <= epsilon
            && (self.width - other.width).abs() <= epsilon
            && (self.height - other.height).abs() <= epsilon
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoLayerGeometry {
    /// Host container view rect in `NSWindow.contentView` coordinates (points).
    /// Covers the entire `remote-screen` viewport with an opaque black backdrop so
    /// letterbox/pillarbox regions stay pure black.
    pub container_rect: RectF,
    /// Aspect-fitted video rect inside `container_rect`'s local coordinate space (points).
    pub video_local_rect: RectF,
    /// Window backing scale factor (e.g. `2.0` on Retina).
    pub scale_factor: f64,
}

impl VideoLayerGeometry {
    pub fn approx_eq(self, other: Self) -> bool {
        self.container_rect.approx_eq(other.container_rect, 0.05)
            && self
                .video_local_rect
                .approx_eq(other.video_local_rect, 0.05)
            && (self.scale_factor - other.scale_factor).abs() <= 0.001
    }
}

/// Computes the centered aspect-fit rectangle for a `frame_width x frame_height` video inside
/// `viewport`, matching `ui/session.rs` and `app/input.rs` coordinate math.
pub fn compute_aspect_fit_rect(
    viewport: RectF,
    frame_width: u32,
    frame_height: u32,
) -> Option<RectF> {
    if !viewport.x.is_finite()
        || !viewport.y.is_finite()
        || !viewport.width.is_finite()
        || !viewport.height.is_finite()
        || viewport.width <= 0.0
        || viewport.height <= 0.0
        || frame_width == 0
        || frame_height == 0
    {
        return None;
    }
    let fw = f64::from(frame_width);
    let fh = f64::from(frame_height);
    let scale = (viewport.width / fw).min(viewport.height / fh);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let fitted_w = fw * scale;
    let fitted_h = fh * scale;
    Some(RectF::new(
        viewport.x + (viewport.width - fitted_w) * 0.5,
        viewport.y + (viewport.height - fitted_h) * 0.5,
        fitted_w,
        fitted_h,
    ))
}

/// Converts a top-left-origin GPUI rectangle (points) into Cocoa `contentView` coordinates.
/// When `content_is_flipped` is `false` (the AppKit default), origin is bottom-left and +Y points up.
pub fn gpui_rect_to_cocoa(rect: RectF, content_height: f64, content_is_flipped: bool) -> RectF {
    let y = if content_is_flipped {
        rect.y
    } else {
        content_height - (rect.y + rect.height)
    };
    RectF::new(rect.x, y, rect.width, rect.height)
}

/// Resolves the live video viewport rect in GPUI top-left coordinates.
/// Prefers `screen_bounds` captured by the canvas prepaint pass when it aligns with the current
/// window viewport; otherwise derives the exact bounds from `(viewport_w, viewport_h, top_inset)`
/// so live resize / fullscreen transitions update without waiting for a GPUI repaint.
pub fn resolve_video_viewport(
    screen_bounds: Option<RectF>,
    viewport_width: f64,
    viewport_height: f64,
    fullscreen: bool,
    titlebar_height: f64,
) -> Option<RectF> {
    if !viewport_width.is_finite()
        || !viewport_height.is_finite()
        || viewport_width <= 0.0
        || viewport_height <= 0.0
    {
        return None;
    }
    let top_inset = if fullscreen { 0.0 } else { titlebar_height };
    let expected = RectF::new(
        0.0,
        top_inset,
        viewport_width,
        (viewport_height - top_inset).max(0.0),
    );
    if let Some(bounds) = screen_bounds
        && bounds.width > 0.0
        && bounds.height > 0.0
        && ((bounds.x + bounds.width) - viewport_width).abs() <= 1.5
        && ((bounds.y + bounds.height) - viewport_height).abs() <= 1.5
        && (bounds.y - top_inset).abs() <= 1.5
    {
        return Some(bounds);
    }
    (expected.width > 0.0 && expected.height > 0.0).then_some(expected)
}

/// Computes complete Cocoa container + local `AVSampleBufferDisplayLayer` geometry.
pub fn compute_video_layer_geometry(
    viewport_gpui: RectF,
    content_height: f64,
    content_is_flipped: bool,
    frame_width: u32,
    frame_height: u32,
    scale_factor: f64,
) -> Option<VideoLayerGeometry> {
    if !content_height.is_finite()
        || content_height <= 0.0
        || !scale_factor.is_finite()
        || scale_factor <= 0.0
    {
        return None;
    }
    let video_local_rect = compute_aspect_fit_rect(
        RectF::new(0.0, 0.0, viewport_gpui.width, viewport_gpui.height),
        frame_width,
        frame_height,
    )?;
    let container_rect = gpui_rect_to_cocoa(viewport_gpui, content_height, content_is_flipped);
    Some(VideoLayerGeometry {
        container_rect,
        video_local_rect,
        scale_factor,
    })
}

#[cfg(target_os = "macos")]
mod imp {
    use std::{
        ffi::c_void,
        ptr::{self, NonNull, null},
        sync::OnceLock,
    };

    use anyhow::{Context, Result, anyhow, bail, ensure};
    use core_foundation::{base::CFRelease, boolean::kCFBooleanTrue, string::CFStringRef};
    use objc2::{
        Encode, Encoding, msg_send,
        runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
        sel,
    };
    use screencapturekit::cv::CVPixelBuffer;

    use super::{RectF, VideoLayerGeometry, compute_video_layer_geometry};

    const NS_WINDOW_BELOW: isize = -1;
    const AV_QUEUED_SAMPLE_BUFFER_RENDERING_STATUS_FAILED: isize = 2;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct ObjcPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct ObjcSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct ObjcRect {
        origin: ObjcPoint,
        size: ObjcSize,
    }

    impl From<RectF> for ObjcRect {
        fn from(rect: RectF) -> Self {
            Self {
                origin: ObjcPoint {
                    x: rect.x,
                    y: rect.y,
                },
                size: ObjcSize {
                    width: rect.width,
                    height: rect.height,
                },
            }
        }
    }

    unsafe impl Encode for ObjcPoint {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }

    unsafe impl Encode for ObjcSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    unsafe impl Encode for ObjcRect {
        const ENCODING: Encoding =
            Encoding::Struct("CGRect", &[ObjcPoint::ENCODING, ObjcSize::ENCODING]);
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }

    impl CMTime {
        const INVALID: Self = Self {
            value: 0,
            timescale: 0,
            flags: 0,
            epoch: 0,
        };

        const fn new(value: i64, timescale: i32) -> Self {
            Self {
                value,
                timescale,
                flags: 1, // kCMTimeFlags_Valid
                epoch: 0,
            }
        }
    }

    #[repr(C)]
    struct CMSampleTimingInfo {
        duration: CMTime,
        presentation_time_stamp: CMTime,
        decode_time_stamp: CMTime,
    }

    type CFRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(the_array: CFRef) -> isize;
        fn CFArrayGetValueAtIndex(the_array: CFRef, idx: isize) -> CFRef;
        fn CFDictionarySetValue(the_dict: *mut c_void, key: CFRef, value: CFRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorCreateGenericRGB(red: f64, green: f64, blue: f64, alpha: f64) -> *mut c_void;
        fn CGColorRelease(color: *mut c_void);
    }

    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        static kCMSampleAttachmentKey_DisplayImmediately: CFStringRef;
        fn CMVideoFormatDescriptionCreateForImageBuffer(
            allocator: CFRef,
            image_buffer: CFRef,
            format_description_out: *mut CFRef,
        ) -> i32;
        fn CMSampleBufferCreateReadyWithImageBuffer(
            allocator: CFRef,
            image_buffer: CFRef,
            format_description: CFRef,
            sample_timing: *const CMSampleTimingInfo,
            sample_buffer_out: *mut CFRef,
        ) -> i32;
        fn CMSampleBufferGetSampleAttachmentsArray(sbuf: CFRef, create_if_necessary: u8) -> CFRef;
    }

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVLayerVideoGravityResizeAspect: *mut AnyObject;
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        static kCVImageBufferColorPrimariesKey: CFRef;
        static kCVImageBufferColorPrimaries_ITU_R_709_2: CFRef;
        static kCVImageBufferTransferFunctionKey: CFRef;
        static kCVImageBufferTransferFunction_sRGB: CFRef;
        static kCVImageBufferYCbCrMatrixKey: CFRef;
        static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFRef;
        fn CVBufferSetAttachment(buffer: CFRef, key: CFRef, value: CFRef, attachment_mode: u32);
    }

    const K_CV_ATTACHMENT_MODE_SHOULD_PROPAGATE: u32 = 1;

    fn normalize_sdr_srgb_attachments(pixel_buffer: &CVPixelBuffer) {
        if !super::is_sdr_8bit_pixel_format(pixel_buffer.pixel_format()) {
            return;
        }
        let image_buffer = pixel_buffer.as_ptr().cast::<c_void>() as CFRef;
        if image_buffer.is_null() {
            return;
        }
        // Tag 8-bit SDR frames with sRGB transfer (1-13-1) so AVSampleBufferDisplayLayer matches
        // GPUI's Extended sRGB CAMetalLayer on Mini-LED XDR displays without switching to BT.1886 2.4 gamma.
        unsafe {
            CVBufferSetAttachment(
                image_buffer,
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferColorPrimaries_ITU_R_709_2,
                K_CV_ATTACHMENT_MODE_SHOULD_PROPAGATE,
            );
            CVBufferSetAttachment(
                image_buffer,
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferTransferFunction_sRGB,
                K_CV_ATTACHMENT_MODE_SHOULD_PROPAGATE,
            );
            CVBufferSetAttachment(
                image_buffer,
                kCVImageBufferYCbCrMatrixKey,
                kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                K_CV_ATTACHMENT_MODE_SHOULD_PROPAGATE,
            );
        }
    }

    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    /// RAII wrapper for a `+1` retained CoreFoundation reference.
    struct OwnedCf(CFRef);

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` holds one retained CF reference owned by `OwnedCf`.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    /// RAII wrapper for a `+1` retained Objective-C object pointer.
    struct ObjcOwned(NonNull<AnyObject>);

    impl ObjcOwned {
        /// Takes ownership of an already-retained (`+1`) Objective-C object (e.g. from `alloc/init`).
        unsafe fn from_retained(ptr: *mut AnyObject) -> Result<Self> {
            NonNull::new(ptr)
                .map(Self)
                .ok_or_else(|| anyhow!("Objective-C initializer returned nil."))
        }

        /// Retains a borrowed (`+0`) Objective-C object pointer.
        unsafe fn retain(ptr: *mut AnyObject) -> Result<Self> {
            let non_null =
                NonNull::new(ptr).ok_or_else(|| anyhow!("Expected non-nil Objective-C object."))?;
            // SAFETY: `non_null` is a valid Objective-C object; `objc_retain` increments refcount.
            let retained = unsafe { objc2::ffi::objc_retain(non_null.as_ptr().cast()) };
            NonNull::new(retained.cast())
                .map(Self)
                .ok_or_else(|| anyhow!("objc_retain returned nil."))
        }

        fn as_ptr(&self) -> *mut AnyObject {
            self.0.as_ptr()
        }
    }

    impl Drop for ObjcOwned {
        fn drop(&mut self) {
            // SAFETY: `self.0` owns one Objective-C retain count.
            unsafe {
                objc2::ffi::objc_release(self.0.as_ptr().cast());
            }
        }
    }

    fn ensure_main_thread() -> Result<()> {
        let ns_thread = AnyClass::get(c"NSThread").context("NSThread class unavailable.")?;
        // SAFETY: `+[NSThread isMainThread]` is thread-safe and returns `BOOL`.
        let is_main: Bool = unsafe { msg_send![ns_thread, isMainThread] };
        ensure!(
            is_main.as_bool(),
            "MacosVideoLayer must only be accessed on the main thread."
        );
        Ok(())
    }

    extern "C-unwind" fn host_view_hit_test(
        _this: *mut AnyObject,
        _cmd: Sel,
        _point: ObjcPoint,
    ) -> *mut AnyObject {
        ptr::null_mut()
    }

    extern "C-unwind" fn host_view_no(_this: *mut AnyObject, _cmd: Sel) -> Bool {
        Bool::NO
    }

    fn video_host_view_class() -> Result<&'static AnyClass> {
        static CLASS: OnceLock<usize> = OnceLock::new();
        if let Some(&addr) = CLASS.get() {
            // SAFETY: Registered Objective-C class pointers remain valid for process lifetime.
            return Ok(unsafe { &*(addr as *const AnyClass) });
        }
        if let Some(existing) = AnyClass::get(c"RemotersVideoHostView") {
            let _ = CLASS.set(ptr::from_ref(existing) as usize);
            return Ok(existing);
        }
        let ns_view = AnyClass::get(c"NSView").context("NSView class unavailable.")?;
        let mut builder = ClassBuilder::new(c"RemotersVideoHostView", ns_view)
            .ok_or_else(|| anyhow!("Could not allocate RemotersVideoHostView class."))?;
        // SAFETY: Method signatures match AppKit's `NSView`:
        // `- (NSView *)hitTest:(NSPoint)point`, `- (BOOL)acceptsFirstResponder`,
        // `- (BOOL)mouseDownCanMoveWindow`.
        unsafe {
            builder.add_method(
                sel!(hitTest:),
                host_view_hit_test
                    as extern "C-unwind" fn(*mut AnyObject, Sel, ObjcPoint) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(acceptsFirstResponder),
                host_view_no as extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(mouseDownCanMoveWindow),
                host_view_no as extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool,
            );
        }
        let registered = builder.register();
        let _ = CLASS.set(ptr::from_ref(registered) as usize);
        Ok(registered)
    }

    fn with_disabled_ca_actions(f: impl FnOnce()) {
        if let Some(ca_tx) = AnyClass::get(c"CATransaction") {
            // SAFETY: Paired `CATransaction` begin/commit on the main thread.
            unsafe {
                let _: () = msg_send![ca_tx, begin];
                let _: () = msg_send![ca_tx, setDisableActions: Bool::YES];
                f();
                let _: () = msg_send![ca_tx, commit];
            }
        } else {
            f();
        }
    }

    fn set_black_background(layer: *mut AnyObject) {
        // SAFETY: `CGColorCreateGenericRGB` returns a `+1` CGColorRef; `CALayer` retains/copies it
        // in `setBackgroundColor:`, so we release our local reference immediately afterwards.
        unsafe {
            let black = CGColorCreateGenericRGB(0.0, 0.0, 0.0, 1.0);
            if !black.is_null() {
                let _: () = msg_send![layer, setBackgroundColor: black];
                CGColorRelease(black);
            }
        }
    }

    fn find_gpui_views() -> Result<(ObjcOwned, ObjcOwned)> {
        let ns_app_cls =
            AnyClass::get(c"NSApplication").context("NSApplication class unavailable.")?;
        let gpui_window_cls = AnyClass::get(c"GPUIWindow");
        let gpui_view_cls = AnyClass::get(c"GPUIView").context("GPUIView class unavailable.")?;

        // SAFETY: Main-thread AppKit queries on `NSApplication.sharedApplication`.
        unsafe {
            let app: *mut AnyObject = msg_send![ns_app_cls, sharedApplication];
            ensure!(
                !app.is_null(),
                "NSApplication.sharedApplication returned nil."
            );

            let mut candidates: Vec<*mut AnyObject> = Vec::new();
            let key_window: *mut AnyObject = msg_send![app, keyWindow];
            if !key_window.is_null() {
                candidates.push(key_window);
            }
            let main_window: *mut AnyObject = msg_send![app, mainWindow];
            if !main_window.is_null() && !candidates.contains(&main_window) {
                candidates.push(main_window);
            }
            let windows: *mut AnyObject = msg_send![app, windows];
            if !windows.is_null() {
                let count: usize = msg_send![windows, count];
                for index in (0..count).rev() {
                    let win: *mut AnyObject = msg_send![windows, objectAtIndex: index];
                    if !win.is_null() && !candidates.contains(&win) {
                        candidates.push(win);
                    }
                }
            }

            for window in candidates {
                if let Some(win_cls) = gpui_window_cls {
                    let is_gpui_win: Bool = msg_send![window, isKindOfClass: win_cls];
                    if !is_gpui_win.as_bool() {
                        continue;
                    }
                }
                let content_view: *mut AnyObject = msg_send![window, contentView];
                if content_view.is_null() {
                    continue;
                }
                let subviews: *mut AnyObject = msg_send![content_view, subviews];
                if subviews.is_null() {
                    continue;
                }
                let count: usize = msg_send![subviews, count];
                for index in 0..count {
                    let subview: *mut AnyObject = msg_send![subviews, objectAtIndex: index];
                    if subview.is_null() {
                        continue;
                    }
                    let is_gpui_view: Bool = msg_send![subview, isKindOfClass: gpui_view_cls];
                    if is_gpui_view.as_bool() {
                        return Ok((
                            ObjcOwned::retain(content_view)?,
                            ObjcOwned::retain(subview)?,
                        ));
                    }
                }
            }
        }
        bail!("Could not locate GPUIWindow/GPUIView in NSApplication.")
    }

    /// Dedicated macOS hardware video layer attached behind GPUI's `CAMetalLayer`.
    pub struct MacosVideoLayer {
        content_view: ObjcOwned,
        _gpui_view: ObjcOwned,
        host_view: ObjcOwned,
        container_layer: ObjcOwned,
        display_layer: ObjcOwned,
        visible: bool,
        last_geometry: Option<VideoLayerGeometry>,
        presented_key: Option<(u64, u64)>,
        sample_seq: i64,
    }

    impl MacosVideoLayer {
        /// Attaches an `AVSampleBufferDisplayLayer`-backed host view directly beneath `GPUIView`.
        pub fn attach_to_current_window() -> Result<Self> {
            ensure_main_thread()?;
            let (content_view, gpui_view) = find_gpui_views()?;
            let host_cls = video_host_view_class()?;
            let ca_layer_cls = AnyClass::get(c"CALayer").context("CALayer class unavailable.")?;
            let display_layer_cls = AnyClass::get(c"AVSampleBufferDisplayLayer")
                .context("AVSampleBufferDisplayLayer class unavailable.")?;

            let zero_rect = ObjcRect::from(RectF::new(0.0, 0.0, 0.0, 0.0));

            // SAFETY: All AppKit/CoreAnimation allocations and subview mutations happen on the
            // main thread, and every `+1` object is wrapped in `ObjcOwned` before returning.
            let (host_view, container_layer, display_layer) = unsafe {
                let raw_container: *mut AnyObject = msg_send![ca_layer_cls, alloc];
                let raw_container: *mut AnyObject = msg_send![raw_container, init];
                let container_layer = ObjcOwned::from_retained(raw_container)?;

                let raw_display: *mut AnyObject = msg_send![display_layer_cls, alloc];
                let raw_display: *mut AnyObject = msg_send![raw_display, init];
                let display_layer = ObjcOwned::from_retained(raw_display)?;

                let raw_host: *mut AnyObject = msg_send![host_cls, alloc];
                let raw_host: *mut AnyObject = msg_send![raw_host, initWithFrame: zero_rect];
                let host_view = ObjcOwned::from_retained(raw_host)?;

                with_disabled_ca_actions(|| {
                    let _: () = msg_send![container_layer.as_ptr(), setMasksToBounds: Bool::YES];
                    let _: () = msg_send![container_layer.as_ptr(), setOpaque: Bool::YES];
                    set_black_background(container_layer.as_ptr());

                    let _: () = msg_send![
                        display_layer.as_ptr(),
                        setVideoGravity: AVLayerVideoGravityResizeAspect
                    ];
                    let _: () = msg_send![display_layer.as_ptr(), setMasksToBounds: Bool::YES];
                    let _: () = msg_send![display_layer.as_ptr(), setOpaque: Bool::YES];
                    set_black_background(display_layer.as_ptr());
                    let _: () = msg_send![display_layer.as_ptr(), setHidden: Bool::YES];
                    let _: () =
                        msg_send![container_layer.as_ptr(), addSublayer: display_layer.as_ptr()];

                    // Layer-hosting view pattern: assign `setLayer:` before `setWantsLayer:YES`.
                    let _: () = msg_send![host_view.as_ptr(), setLayer: container_layer.as_ptr()];
                    let _: () = msg_send![host_view.as_ptr(), setWantsLayer: Bool::YES];
                    let _: () = msg_send![host_view.as_ptr(), setHidden: Bool::YES];

                    // Ensure `contentView` is layer-backed so sibling z-order matches subview order.
                    let _: () = msg_send![content_view.as_ptr(), setWantsLayer: Bool::YES];
                    let _: () = msg_send![
                        content_view.as_ptr(),
                        addSubview: host_view.as_ptr(),
                        positioned: NS_WINDOW_BELOW,
                        relativeTo: gpui_view.as_ptr()
                    ];
                });

                (host_view, container_layer, display_layer)
            };

            Ok(Self {
                content_view,
                _gpui_view: gpui_view,
                host_view,
                container_layer,
                display_layer,
                visible: false,
                last_geometry: None,
                presented_key: None,
                sample_seq: 1,
            })
        }

        pub fn is_visible(&self) -> bool {
            self.visible
        }

        pub fn presented_key(&self) -> Option<(u64, u64)> {
            self.presented_key
        }

        /// Updates host view and `AVSampleBufferDisplayLayer` bounds/scale to match GPUI's
        /// `remote-screen` viewport and aspect-fit video rect. Returns `true` if geometry changed.
        pub fn update_layout(
            &mut self,
            viewport_gpui: RectF,
            frame_width: u32,
            frame_height: u32,
            scale_factor: f64,
        ) -> Result<bool> {
            ensure_main_thread()?;
            // SAFETY: `content_view` is retained by `self` and accessed on the main thread.
            let (content_height, content_is_flipped) = unsafe {
                let bounds: ObjcRect = msg_send![self.content_view.as_ptr(), bounds];
                let flipped: Bool = msg_send![self.content_view.as_ptr(), isFlipped];
                (bounds.size.height, flipped.as_bool())
            };
            let Some(geometry) = compute_video_layer_geometry(
                viewport_gpui,
                content_height,
                content_is_flipped,
                frame_width,
                frame_height,
                scale_factor,
            ) else {
                return Ok(false);
            };
            if self
                .last_geometry
                .is_some_and(|prev| prev.approx_eq(geometry))
            {
                return Ok(false);
            }

            let container_frame = ObjcRect::from(geometry.container_rect);
            let container_bounds = ObjcRect::from(RectF::new(
                0.0,
                0.0,
                geometry.container_rect.width,
                geometry.container_rect.height,
            ));
            let display_frame = ObjcRect::from(geometry.video_local_rect);

            with_disabled_ca_actions(|| {
                // SAFETY: Main-thread AppKit/CALayer geometry updates on retained objects.
                unsafe {
                    let _: () = msg_send![self.host_view.as_ptr(), setFrame: container_frame];
                    let _: () =
                        msg_send![self.container_layer.as_ptr(), setBounds: container_bounds];
                    let _: () = msg_send![
                        self.container_layer.as_ptr(),
                        setContentsScale: geometry.scale_factor
                    ];
                    let _: () = msg_send![self.display_layer.as_ptr(), setFrame: display_frame];
                    let _: () = msg_send![
                        self.display_layer.as_ptr(),
                        setContentsScale: geometry.scale_factor
                    ];
                }
            });

            self.last_geometry = Some(geometry);
            Ok(true)
        }

        /// Enqueues a hardware `CVPixelBuffer` directly to `AVSampleBufferDisplayLayer`
        /// with `kCMSampleAttachmentKey_DisplayImmediately = true` for minimal latency.
        pub fn enqueue(
            &mut self,
            pixel_buffer: &CVPixelBuffer,
            frame_key: (u64, u64),
        ) -> Result<()> {
            ensure_main_thread()?;

            // SAFETY: Main-thread status check + recovery flush on retained `display_layer`.
            unsafe {
                let status: isize = msg_send![self.display_layer.as_ptr(), status];
                let responds_requires_flush: Bool = msg_send![
                    self.display_layer.as_ptr(),
                    respondsToSelector: sel!(requiresFlushToResumeDecoding)
                ];
                let requires_flush = if responds_requires_flush.as_bool() {
                    let flag: Bool =
                        msg_send![self.display_layer.as_ptr(), requiresFlushToResumeDecoding];
                    flag.as_bool()
                } else {
                    false
                };
                let ready_for_more: Bool =
                    msg_send![self.display_layer.as_ptr(), isReadyForMoreMediaData];
                if status == AV_QUEUED_SAMPLE_BUFFER_RENDERING_STATUS_FAILED
                    || requires_flush
                    || !ready_for_more.as_bool()
                {
                    let _: () = msg_send![self.display_layer.as_ptr(), flush];
                }
            }

            normalize_sdr_srgb_attachments(pixel_buffer);

            let image_buffer = pixel_buffer.as_ptr().cast::<c_void>() as CFRef;
            ensure!(!image_buffer.is_null(), "CVPixelBuffer pointer was null.");

            let mut raw_format: CFRef = null();
            // SAFETY: `image_buffer` is a valid CVPixelBufferRef; `raw_format` receives a `+1`
            // retained CMVideoFormatDescriptionRef on status 0 and is immediately wrapped in `OwnedCf`.
            let fmt_status = unsafe {
                CMVideoFormatDescriptionCreateForImageBuffer(null(), image_buffer, &mut raw_format)
            };
            ensure!(
                fmt_status == 0 && !raw_format.is_null(),
                "CMVideoFormatDescriptionCreateForImageBuffer failed with status {fmt_status}."
            );
            let format_desc = OwnedCf(raw_format);

            let timing = CMSampleTimingInfo {
                duration: CMTime::INVALID,
                presentation_time_stamp: CMTime::new(self.sample_seq, 600),
                decode_time_stamp: CMTime::INVALID,
            };
            self.sample_seq = self.sample_seq.wrapping_add(1).max(1);

            let mut raw_sample: CFRef = null();
            // SAFETY: `image_buffer` and `format_desc.0` are valid; CoreMedia retains both
            // inside the new `CMSampleBufferRef`, wrapped immediately in `OwnedCf`.
            let sample_status = unsafe {
                CMSampleBufferCreateReadyWithImageBuffer(
                    null(),
                    image_buffer,
                    format_desc.0,
                    &timing,
                    &mut raw_sample,
                )
            };
            ensure!(
                sample_status == 0 && !raw_sample.is_null(),
                "CMSampleBufferCreateReadyWithImageBuffer failed with status {sample_status}."
            );
            let sample = OwnedCf(raw_sample);

            // SAFETY: Mark the sample for immediate display so `AVSampleBufferDisplayLayer`
            // presents it on the next CoreAnimation commit without timebase buffering.
            unsafe {
                let attachments = CMSampleBufferGetSampleAttachmentsArray(sample.0, 1);
                if !attachments.is_null() && CFArrayGetCount(attachments) > 0 {
                    let dict = CFArrayGetValueAtIndex(attachments, 0);
                    if !dict.is_null() {
                        CFDictionarySetValue(
                            dict.cast_mut(),
                            kCMSampleAttachmentKey_DisplayImmediately.cast(),
                            kCFBooleanTrue.cast(),
                        );
                    }
                }
                let _: () = msg_send![self.display_layer.as_ptr(), enqueueSampleBuffer: sample.0];
                let post_status: isize = msg_send![self.display_layer.as_ptr(), status];
                if post_status == AV_QUEUED_SAMPLE_BUFFER_RENDERING_STATUS_FAILED {
                    let _: () = msg_send![self.display_layer.as_ptr(), flushAndRemoveImage];
                    bail!("AVSampleBufferDisplayLayer entered Failed status after enqueue.");
                }
            }

            self.presented_key = Some(frame_key);
            Ok(())
        }

        /// Shows or hides the native video host view and display layer without animation.
        pub fn set_visible(&mut self, visible: bool) {
            if self.visible == visible {
                return;
            }
            if ensure_main_thread().is_err() {
                return;
            }
            let hidden = Bool::new(!visible);
            with_disabled_ca_actions(|| {
                // SAFETY: Main-thread visibility toggle on retained objects.
                unsafe {
                    let _: () = msg_send![self.host_view.as_ptr(), setHidden: hidden];
                    let _: () = msg_send![self.display_layer.as_ptr(), setHidden: hidden];
                }
            });
            self.visible = visible;
        }

        /// Flushes any displayed frame immediately (`flushAndRemoveImage`) while keeping the
        /// layer attached for the next session or tab.
        pub fn flush_image(&mut self) {
            if self.presented_key.is_none() {
                return;
            }
            if ensure_main_thread().is_err() {
                return;
            }
            with_disabled_ca_actions(|| {
                // SAFETY: Main-thread flush on retained `display_layer`.
                unsafe {
                    let _: () = msg_send![self.display_layer.as_ptr(), flushAndRemoveImage];
                }
            });
            self.presented_key = None;
        }

        /// Hides the video host view and flushes any retained frame from `AVSampleBufferDisplayLayer`.
        pub fn hide_and_flush(&mut self) {
            if !self.visible && self.presented_key.is_none() {
                return;
            }
            if ensure_main_thread().is_err() {
                return;
            }
            with_disabled_ca_actions(|| {
                // SAFETY: Main-thread flush and hide on retained objects.
                unsafe {
                    let _: () = msg_send![self.display_layer.as_ptr(), flushAndRemoveImage];
                    let _: () = msg_send![self.display_layer.as_ptr(), setHidden: Bool::YES];
                    let _: () = msg_send![self.host_view.as_ptr(), setHidden: Bool::YES];
                }
            });
            self.visible = false;
            self.last_geometry = None;
            self.presented_key = None;
        }
    }

    impl Drop for MacosVideoLayer {
        fn drop(&mut self) {
            if ensure_main_thread().is_err() {
                return;
            }
            with_disabled_ca_actions(|| {
                // SAFETY: Cleanly flush and detach sublayer/subview on the main thread before
                // `ObjcOwned` drops release the Objective-C references.
                unsafe {
                    let _: () = msg_send![self.display_layer.as_ptr(), flushAndRemoveImage];
                    let _: () = msg_send![self.display_layer.as_ptr(), removeFromSuperlayer];
                    let _: () = msg_send![self.host_view.as_ptr(), removeFromSuperview];
                }
            });
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::MacosVideoLayer;

#[cfg(test)]
mod tests {
    use super::{
        RectF, VideoLayerGeometry, compute_aspect_fit_rect, compute_video_layer_geometry,
        gpui_rect_to_cocoa, parse_env_enabled, resolve_video_viewport,
    };

    #[test]
    fn env_kill_switch_defaults_enabled_and_parses_disable_values() {
        assert!(parse_env_enabled(None));
        assert!(parse_env_enabled(Some("")));
        assert!(parse_env_enabled(Some("   ")));
        assert!(parse_env_enabled(Some("1")));
        assert!(parse_env_enabled(Some("true")));
        assert!(parse_env_enabled(Some("YES")));
        assert!(parse_env_enabled(Some("on")));

        assert!(!parse_env_enabled(Some("0")));
        assert!(!parse_env_enabled(Some(" 0 ")));
        assert!(!parse_env_enabled(Some("false")));
        assert!(!parse_env_enabled(Some("FALSE")));
        assert!(!parse_env_enabled(Some("no")));
        assert!(!parse_env_enabled(Some("Off")));
    }

    #[test]
    fn aspect_fit_computes_letterbox_and_pillarbox_rects() {
        // 16:9 frame inside a narrower 1110x665 viewport -> letterbox (top/bottom bars).
        let letterbox = compute_aspect_fit_rect(RectF::new(0.0, 40.0, 1110.0, 665.0), 1920, 1080)
            .expect("valid letterbox rect");
        assert!((letterbox.x - 0.0).abs() < 1e-6);
        assert!((letterbox.width - 1110.0).abs() < 1e-6);
        let expected_h = 1080.0 * (1110.0 / 1920.0);
        assert!((letterbox.height - expected_h).abs() < 1e-6);
        assert!((letterbox.y - (40.0 + (665.0 - expected_h) * 0.5)).abs() < 1e-6);

        // 4:3 frame inside a wide 1600x900 viewport -> pillarbox (left/right bars).
        let pillarbox = compute_aspect_fit_rect(RectF::new(0.0, 0.0, 1600.0, 900.0), 1024, 768)
            .expect("valid pillarbox rect");
        assert!((pillarbox.y - 0.0).abs() < 1e-6);
        assert!((pillarbox.height - 900.0).abs() < 1e-6);
        assert!((pillarbox.width - 1200.0).abs() < 1e-6);
        assert!((pillarbox.x - 200.0).abs() < 1e-6);

        // Invalid dimensions return None.
        assert_eq!(
            compute_aspect_fit_rect(RectF::new(0.0, 0.0, 0.0, 600.0), 1920, 1080),
            None
        );
        assert_eq!(
            compute_aspect_fit_rect(RectF::new(0.0, 0.0, 800.0, 600.0), 0, 1080),
            None
        );
    }

    #[test]
    fn maps_gpui_top_left_rects_to_cocoa_bottom_left_and_flipped_coords() {
        // Windowed session below 40pt titlebar in a 1110x705 window:
        // GPUI y=40..705 maps to Cocoa bottom-left y=0..665.
        let gpui_viewport = RectF::new(0.0, 40.0, 1110.0, 665.0);
        let unflipped = gpui_rect_to_cocoa(gpui_viewport, 705.0, false);
        assert_eq!(unflipped, RectF::new(0.0, 0.0, 1110.0, 665.0));

        // Asymmetric inset rect verifies `content_h - (y + h)`.
        let inset = RectF::new(24.0, 50.0, 800.0, 400.0);
        let unflipped_inset = gpui_rect_to_cocoa(inset, 700.0, false);
        assert_eq!(unflipped_inset, RectF::new(24.0, 250.0, 800.0, 400.0));

        // Flipped coordinate space leaves Y unchanged.
        let flipped_inset = gpui_rect_to_cocoa(inset, 700.0, true);
        assert_eq!(flipped_inset, inset);
    }

    #[test]
    fn full_layer_geometry_handles_windowed_fullscreen_and_retina_dpi() {
        let windowed = compute_video_layer_geometry(
            RectF::new(0.0, 40.0, 1110.0, 665.0),
            705.0,
            false,
            1920,
            1080,
            2.0,
        )
        .expect("windowed geometry");
        assert_eq!(windowed.container_rect, RectF::new(0.0, 0.0, 1110.0, 665.0));
        assert_eq!(windowed.scale_factor, 2.0);
        let expected_h = 1080.0 * (1110.0 / 1920.0);
        assert!(windowed.video_local_rect.approx_eq(
            RectF::new(0.0, (665.0 - expected_h) * 0.5, 1110.0, expected_h),
            1e-6
        ));

        // Fullscreen 1512x982 MacBook Pro display with 16:9 2560x1440 video.
        let fullscreen = compute_video_layer_geometry(
            RectF::new(0.0, 0.0, 1512.0, 982.0),
            982.0,
            false,
            2560,
            1440,
            2.0,
        )
        .expect("fullscreen geometry");
        assert_eq!(
            fullscreen.container_rect,
            RectF::new(0.0, 0.0, 1512.0, 982.0)
        );
        let fs_h = 1440.0 * (1512.0 / 2560.0);
        assert!(
            fullscreen
                .video_local_rect
                .approx_eq(RectF::new(0.0, (982.0 - fs_h) * 0.5, 1512.0, fs_h), 1e-6)
        );

        // Identical geometry compares equal; DPI change triggers layout update.
        let mut dpi_changed = fullscreen;
        dpi_changed.scale_factor = 1.0;
        assert!(fullscreen.approx_eq(fullscreen));
        assert!(!fullscreen.approx_eq(dpi_changed));
        assert_eq!(
            compute_video_layer_geometry(
                RectF::new(0.0, 0.0, 1000.0, 600.0),
                600.0,
                false,
                1920,
                1080,
                0.0
            ),
            None
        );
        let _ = VideoLayerGeometry { ..fullscreen };
    }

    #[test]
    fn resolve_video_viewport_uses_fresh_bounds_and_falls_back_during_resize() {
        // Fresh screen_bounds matching current windowed viewport.
        let fresh = resolve_video_viewport(
            Some(RectF::new(0.0, 40.0, 1110.0, 665.0)),
            1110.0,
            705.0,
            false,
            40.0,
        );
        assert_eq!(fresh, Some(RectF::new(0.0, 40.0, 1110.0, 665.0)));

        // Stale screen_bounds from before resize -> derives fresh viewport immediately.
        let resized = resolve_video_viewport(
            Some(RectF::new(0.0, 40.0, 1110.0, 665.0)),
            1400.0,
            900.0,
            false,
            40.0,
        );
        assert_eq!(resized, Some(RectF::new(0.0, 40.0, 1400.0, 860.0)));

        // Fullscreen transition ignores old titlebar-inset screen_bounds.
        let fullscreen = resolve_video_viewport(
            Some(RectF::new(0.0, 40.0, 1400.0, 860.0)),
            1512.0,
            982.0,
            true,
            40.0,
        );
        assert_eq!(fullscreen, Some(RectF::new(0.0, 0.0, 1512.0, 982.0)));

        // None before first paint still yields exact expected viewport.
        let initial = resolve_video_viewport(None, 1110.0, 705.0, false, 40.0);
        assert_eq!(initial, Some(RectF::new(0.0, 40.0, 1110.0, 665.0)));
    }

    #[test]
    fn sdr_pixel_format_detection_excludes_10bit_hdr() {
        assert!(super::is_sdr_8bit_pixel_format(0x3432_3066)); // '420f'
        assert!(super::is_sdr_8bit_pixel_format(0x3432_3076)); // '420v'
        assert!(!super::is_sdr_8bit_pixel_format(0x7834_3230)); // 'x420' P010 video range
        assert!(!super::is_sdr_8bit_pixel_format(0x7866_3230)); // 'xf20' P010 full range
    }
}
