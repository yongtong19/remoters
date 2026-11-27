//! Native Windows DirectComposition + DXGI Flip-Model video presentation layer.
//!
//! # GPUI 0.2.2 Windows Compositor Pairing
//!
//! Inspected in `vendor/gpui/src/platform/windows/` (matching upstream `gpui 0.2.2`):
//!
//! 1. **Window Creation (`window.rs`)**: Unless `GPUI_DISABLE_DIRECT_COMPOSITION` is
//!    set to `"1"` or `"true"` (`platform.rs`), GPUI creates the main `HWND` with
//!    `WS_EX_NOREDIRECTIONBITMAP` and exposes the raw handle via
//!    `raw_window_handle::HasWindowHandle` (`Win32WindowHandle::hwnd`).
//! 2. **D3D11 Device (`directx_devices.rs`, `window.rs`)**: `vendor/gpui` creates a
//!    hardware `ID3D11Device` with
//!    `D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT`, sets
//!    `IDXGIDevice1::SetMaximumFrameLatency(1)`, and exposes it via
//!    `window.d3d11_device()`. `mft_decoder.rs` decodes onto this exact same device
//!    and outputs `DXGI_FORMAT_B8G8R8A8_UNORM` `ID3D11Texture2D` frames.
//! 3. **GPUI DirectComposition Target (`directx_renderer.rs`)**:
//!    - GPUI binds `comp_device.CreateTargetForHwnd(hwnd, true)` (**`topmost = true`**).
//!    - GPUI creates its UI swapchain via `CreateSwapChainForComposition` with
//!      `DXGI_FORMAT_B8G8R8A8_UNORM`, `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`, and
//!      **`DXGI_ALPHA_MODE_PREMULTIPLIED`**, clearing the render target to
//!      `[0.0, 0.0, 0.0, 0.0]` before every UI draw (`pre_draw()`).
//! 4. **Our Video Visual Tree (`topmost = false`)**:
//!    - Windows DirectComposition allows two `IDCompositionTarget` bindings per `HWND`
//!      in the same process: one `topmost = true` and one `topmost = false`.
//!    - Because GPUI occupies `topmost = true`, binding our `IDCompositionTarget` with
//!      `CreateTargetForHwnd(hwnd, false)` on the **exact same `HWND`** places our
//!      opaque `DXGI_SWAP_EFFECT_FLIP_DISCARD` (`DXGI_ALPHA_MODE_IGNORE`) video visual
//!      **strictly behind** GPUI's premultiplied-alpha UI visual tree in DWM.
//!    - Benefits: zero child `HWND` needed, zero mouse/keyboard/focus/cursor/drag-drop
//!      interference, all GPUI overlays (TitleBar, Home/Sidebar, Control Pill, Stats HUD,
//!      Fullscreen Top Bar, Custom Cursor) composite cleanly above hardware video, and
//!      the opaque Flip-Discard swapchain is eligible for DWM DirectFlip / MPO promotion.
//!    - When `GPUI_DISABLE_DIRECT_COMPOSITION` is enabled, GPUI falls back to an opaque
//!      `CreateSwapChainForHwnd` (`DXGI_ALPHA_MODE_IGNORE`); `WindowsVideoLayer::attach`
//!      detects this and returns `Err` so the caller transparently falls back to
//!      `window.paint_surface(...)`.

/// Environment variable toggling the native DirectComposition video layer (default: enabled).
pub const NATIVE_VIDEO_LAYER_ENV: &str = "REMOTERS_NATIVE_VIDEO_LAYER";

/// GPUI's environment variable that disables DirectComposition on Windows
/// (see `vendor/gpui/src/platform/windows/directx_renderer.rs` & `platform.rs`).
pub const GPUI_DISABLE_DIRECT_COMPOSITION_ENV: &str = "GPUI_DISABLE_DIRECT_COMPOSITION";

/// Maximum swapchain texture dimension supported by D3D11 feature level 11.0+.
pub const MAX_SWAPCHAIN_DIMENSION: u32 = 16_384;

/// Clamped physical-pixel viewport rectangle relative to the HWND client origin (top-left, y-down).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ViewportPx {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Aspect-fit destination rectangle in swapchain-local coordinates `(0..viewport.width, 0..viewport.height)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FittedRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// GPU transfer strategy chosen for blitting a `VideoFrame` into the Flip-Model backbuffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferPath {
    /// Exact 1:1 size, zero letterbox/pillarbox, matching format -> `ID3D11DeviceContext::CopyResource`.
    CopyResource,
    /// Exact 1:1 scale filling the full viewport, but source texture has padding -> `CopySubresourceRegion`.
    CopySubresourceRegion,
    /// Scaling and/or letterboxing/pillarboxing required -> `ID3D11VideoContext::VideoProcessorBlt`
    /// with opaque `SESSION_BACKGROUND` fill (no 3D pipeline state mutation).
    VideoProcessorBlt,
}

/// Parses `REMOTERS_NATIVE_VIDEO_LAYER` (defaults to `true`; accepts `0`/`false`/`no`/`off` to disable).
pub fn parse_env_enabled(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no")
                || v.eq_ignore_ascii_case("off") =>
        {
            false
        }
        _ => true,
    }
}

/// Returns whether the native Windows DirectComposition video layer is enabled via
/// `REMOTERS_NATIVE_VIDEO_LAYER` (default `true`).
pub fn env_enabled() -> bool {
    let val = std::env::var(NATIVE_VIDEO_LAYER_ENV).ok();
    parse_env_enabled(val.as_deref())
}

/// Matches GPUI's exact check in `vendor/gpui/src/platform/windows/platform.rs`:
/// `GPUI_DISABLE_DIRECT_COMPOSITION` equals `"true"` or `"1"`.
pub fn parse_gpui_dcomp_disabled(value: Option<&str>) -> bool {
    matches!(value, Some("true" | "1"))
}

/// Clamps and sanitizes a raw `(x, y, width, height)` physical-pixel viewport tuple.
///
/// - Clips any negative client-area origin (`x < 0` or `y < 0`) against the extent so
///   the resulting visual never renders at negative coordinates or overflows `i32`.
/// - Clamps `width` and `height` to [`MAX_SWAPCHAIN_DIMENSION`].
/// - Returns `None` if the clipped viewport has zero area (e.g. minimized window or
///   completely off-screen rectangle).
pub fn clamp_viewport(viewport_px: (i32, i32, u32, u32)) -> Option<ViewportPx> {
    let (mut x, mut y, mut width, mut height) = viewport_px;
    if width == 0 || height == 0 {
        return None;
    }
    if x < 0 {
        let shift = x.unsigned_abs();
        if shift >= width {
            return None;
        }
        width -= shift;
        x = 0;
    }
    if y < 0 {
        let shift = y.unsigned_abs();
        if shift >= height {
            return None;
        }
        height -= shift;
        y = 0;
    }
    width = width.min(MAX_SWAPCHAIN_DIMENSION);
    height = height.min(MAX_SWAPCHAIN_DIMENSION);
    if width == 0 || height == 0 {
        return None;
    }
    Some(ViewportPx {
        x,
        y,
        width,
        height,
    })
}

/// Computes the centered aspect-fit destination rectangle inside `(0..viewport_w, 0..viewport_h)`.
///
/// Preserves the exact aspect ratio of `frame_w x frame_h` with letterbox (top/bottom bars)
/// when the frame is wider than the viewport, or pillarbox (left/right bars) when taller.
/// Identical aspect ratios short-circuit to the exact full viewport with zero rounding drift.
pub fn aspect_fit_rect(
    frame_w: u32,
    frame_h: u32,
    viewport_w: u32,
    viewport_h: u32,
) -> Option<FittedRect> {
    if frame_w == 0 || frame_h == 0 || viewport_w == 0 || viewport_h == 0 {
        return None;
    }

    let lhs = u64::from(frame_w) * u64::from(viewport_h);
    let rhs = u64::from(frame_h) * u64::from(viewport_w);

    if lhs == rhs {
        return Some(FittedRect {
            x: 0,
            y: 0,
            width: viewport_w,
            height: viewport_h,
        });
    }

    if lhs > rhs {
        // Frame is wider than viewport -> fill width, center vertically (letterbox).
        let fitted_w = viewport_w;
        let fitted_h = ((f64::from(viewport_w) * f64::from(frame_h)) / f64::from(frame_w))
            .round()
            .clamp(1.0, f64::from(viewport_h)) as u32;
        let y = (viewport_h - fitted_h) / 2;
        Some(FittedRect {
            x: 0,
            y,
            width: fitted_w,
            height: fitted_h,
        })
    } else {
        // Frame is taller than viewport -> fill height, center horizontally (pillarbox).
        let fitted_h = viewport_h;
        let fitted_w = ((f64::from(viewport_h) * f64::from(frame_w)) / f64::from(frame_h))
            .round()
            .clamp(1.0, f64::from(viewport_w)) as u32;
        let x = (viewport_w - fitted_w) / 2;
        Some(FittedRect {
            x,
            y: 0,
            width: fitted_w,
            height: fitted_h,
        })
    }
}

/// Selects the optimal zero-copy GPU transfer path for the current frame & viewport.
pub fn select_transfer_path(
    src_tex_w: u32,
    src_tex_h: u32,
    src_w: u32,
    src_h: u32,
    viewport_w: u32,
    viewport_h: u32,
    fitted: FittedRect,
    format_matches: bool,
    single_sampled: bool,
) -> TransferPath {
    let fills_viewport =
        fitted.x == 0 && fitted.y == 0 && fitted.width == viewport_w && fitted.height == viewport_h;
    if format_matches && single_sampled && fills_viewport {
        if src_tex_w == viewport_w
            && src_tex_h == viewport_h
            && src_w == viewport_w
            && src_h == viewport_h
        {
            return TransferPath::CopyResource;
        }
        if src_w == viewport_w
            && src_h == viewport_h
            && src_tex_w >= viewport_w
            && src_tex_h >= viewport_h
        {
            return TransferPath::CopySubresourceRegion;
        }
    }
    TransferPath::VideoProcessorBlt
}

#[cfg(target_os = "windows")]
mod imp {
    use std::mem::ManuallyDrop;

    use anyhow::{Context, Result, anyhow, ensure};
    use gpui::{ID3D11Device, ID3D11Texture2D};
    use windows::{
        Win32::{
            Foundation::{HWND, RECT, TRUE},
            Graphics::{
                Direct3D10::ID3D10Multithread,
                Direct3D11::{
                    D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
                    D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
                    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
                    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
                    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
                    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
                    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11DeviceContext, ID3D11VideoContext,
                    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
                    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
                    ID3D11VideoProcessorOutputView,
                },
                DirectComposition::{
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR, DCompositionCreateDevice,
                    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
                },
                Dxgi::{Common::*, *},
            },
        },
        core::{IUnknown, Interface},
    };

    use crate::platform::VideoFrame;

    use super::{
        FittedRect, GPUI_DISABLE_DIRECT_COMPOSITION_ENV, TransferPath, ViewportPx, aspect_fit_rect,
        clamp_viewport, env_enabled, parse_gpui_dcomp_disabled, select_transfer_path,
    };

    /// Flip-Discard swapchain buffer count (3 prevents GPU stalls on back-to-back
    /// `Present(0, 0)` while `DXGI_SWAP_EFFECT_FLIP_DISCARD` drops superseded frames).
    const SWAPCHAIN_BUFFER_COUNT: u32 = 3;
    const SWAPCHAIN_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
    /// Matches `mft_decoder.rs`'s `OUTPUT_RING_SIZE` so steady-state frames get 100% cache hits
    /// without pinning stale textures across session switches.
    const MAX_CACHED_INPUT_VIEWS: usize = 4;
    /// `DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709` (matches `codec/windows/common.rs`).
    const DXGI_CS_RGB_FULL_G22_NONE_P709: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_TYPE(0);
    /// Matches `ui/theme.rs::SESSION_BACKGROUND` (`0x09090B`) for opaque letterbox/pillarbox bars.
    const LETTERBOX_BG_R: f32 = 9.0 / 255.0;
    const LETTERBOX_BG_G: f32 = 9.0 / 255.0;
    const LETTERBOX_BG_B: f32 = 11.0 / 255.0;

    struct CachedInputView {
        resource: ID3D11Texture2D,
        view: ID3D11VideoProcessorInputView,
    }

    struct VideoProcessorState {
        input_views: Vec<CachedInputView>,
        processor: ID3D11VideoProcessor,
        enumerator: ID3D11VideoProcessorEnumerator,
        input_width: u32,
        input_height: u32,
        output_width: u32,
        output_height: u32,
    }

    /// DirectComposition + DXGI Flip-Model (`DXGI_SWAP_EFFECT_FLIP_DISCARD`) native video layer
    /// bound to the `topmost = false` composition target on GPUI's `HWND`.
    ///
    /// Field declaration order ensures child COM interfaces are dropped before parent devices.
    pub struct WindowsVideoLayer {
        vp_state: Option<VideoProcessorState>,
        video_context: Option<ID3D11VideoContext>,
        video_device: Option<ID3D11VideoDevice>,
        swap_chain: Option<IDXGISwapChain1>,
        swapchain_width: u32,
        swapchain_height: u32,
        comp_visual: IDCompositionVisual,
        comp_target: IDCompositionTarget,
        comp_device: IDCompositionDevice,
        dxgi_factory: IDXGIFactory2,
        context: ID3D11DeviceContext,
        device: ID3D11Device,
        viewport: Option<ViewportPx>,
        visual_offset: (i32, i32),
        visible: bool,
        has_content: bool,
        attached_to_target: bool,
    }

    impl WindowsVideoLayer {
        /// Returns whether the native Windows DirectComposition video layer is enabled via
        /// `REMOTERS_NATIVE_VIDEO_LAYER` (default `true`).
        #[allow(dead_code)]
        pub fn env_enabled() -> bool {
            env_enabled()
        }

        /// Attaches a DirectComposition Flip-Model video visual behind GPUI's `topmost = true`
        /// UI visual on the given `HWND`, sharing GPUI's `ID3D11Device`.
        ///
        /// Returns `Err` if DirectComposition is disabled in GPUI (`GPUI_DISABLE_DIRECT_COMPOSITION`),
        /// if `hwnd` is null, or if DXGI/DirectComposition initialization fails so the caller can
        /// fall back cleanly to `window.paint_surface(...)`.
        pub fn attach(hwnd: isize, device: &ID3D11Device) -> Result<Self> {
            let gpui_dcomp_disabled = std::env::var(GPUI_DISABLE_DIRECT_COMPOSITION_ENV).ok();
            ensure!(
                !parse_gpui_dcomp_disabled(gpui_dcomp_disabled.as_deref()),
                "GPUI DirectComposition is disabled ({GPUI_DISABLE_DIRECT_COMPOSITION_ENV}); \
                 native video layer cannot sit behind an opaque HWND swapchain."
            );
            ensure!(hwnd != 0, "Cannot attach WindowsVideoLayer to a null HWND.");

            let hwnd = HWND(hwnd as *mut std::ffi::c_void);
            let device = device.clone();
            let context = unsafe { device.GetImmediateContext() }
                .context("ID3D11Device::GetImmediateContext failed")?;

            // Ensure D3D11 immediate context access is thread-safe with the MFT decoder thread.
            if let Ok(multithread) = context.cast::<ID3D10Multithread>() {
                let _ = unsafe { multithread.SetMultithreadProtected(true) };
            }

            let dxgi_device: IDXGIDevice = device
                .cast()
                .context("Could not cast ID3D11Device to IDXGIDevice")?;
            let dxgi_adapter: IDXGIAdapter =
                unsafe { dxgi_device.GetAdapter() }.context("IDXGIDevice::GetAdapter failed")?;
            let dxgi_factory: IDXGIFactory2 = unsafe { dxgi_adapter.GetParent() }
                .context("IDXGIAdapter::GetParent::<IDXGIFactory2> failed")?;

            let comp_device: IDCompositionDevice =
                unsafe { DCompositionCreateDevice(&dxgi_device) }
                    .context("DCompositionCreateDevice failed")?;
            // GPUI 0.2.2 binds `CreateTargetForHwnd(hwnd, true)` (`topmost = true`).
            // Binding `topmost = false` on the same HWND places our video visual strictly
            // beneath GPUI's premultiplied-alpha UI visual tree in DWM.
            let comp_target: IDCompositionTarget =
                unsafe { comp_device.CreateTargetForHwnd(hwnd, false) }
                    .context("IDCompositionDevice::CreateTargetForHwnd(topmost=false) failed")?;
            let comp_visual: IDCompositionVisual = unsafe { comp_device.CreateVisual() }
                .context("IDCompositionDevice::CreateVisual failed")?;
            let _ = unsafe {
                comp_visual
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)
            };

            // Video device/context are queried opportunistically; exact 1:1 frames use
            // CopyResource and do not require them, while scaled/letterboxed frames do.
            let video_device = device.cast::<ID3D11VideoDevice>().ok();
            let video_context = context.cast::<ID3D11VideoContext>().ok();

            Ok(Self {
                vp_state: None,
                video_context,
                video_device,
                swap_chain: None,
                swapchain_width: 0,
                swapchain_height: 0,
                comp_visual,
                comp_target,
                comp_device,
                dxgi_factory,
                context,
                device,
                viewport: None,
                visual_offset: (0, 0),
                visible: true,
                has_content: false,
                attached_to_target: false,
            })
        }

        /// Presents a decoded GPU `VideoFrame` into the Flip-Model swapchain at `viewport_px`
        /// (physical client-area pixels `(x, y, width, height)`) and commits DirectComposition.
        ///
        /// Uses zero-copy `CopyResource` / `CopySubresourceRegion` when 1:1, or hardware
        /// `ID3D11VideoProcessorBlt` with opaque `SESSION_BACKGROUND` letterbox/pillarbox bars
        /// when scaling or aspect-ratio fitting is required.
        ///
        /// On device-lost or DXGI/DComp errors, releases transient GPU resources cleanly and
        /// returns `Err` so the caller can fall back to `window.paint_surface(...)`.
        pub fn present(
            &mut self,
            frame: &VideoFrame,
            viewport_px: (i32, i32, u32, u32),
        ) -> Result<()> {
            ensure!(
                frame.width > 0 && frame.height > 0,
                "Cannot present zero-sized VideoFrame ({}x{}).",
                frame.width,
                frame.height
            );

            let Some(viewport) = clamp_viewport(viewport_px) else {
                self.viewport = None;
                self.sync_target_attachment()?;
                return Ok(());
            };
            self.viewport = Some(viewport);

            let result = self.present_inner(frame, viewport);
            if let Err(err) = result {
                let removed = unsafe { self.device.GetDeviceRemovedReason() };
                if self.attached_to_target {
                    let _ = unsafe { self.comp_target.SetRoot(None::<&IDCompositionVisual>) };
                    self.attached_to_target = false;
                }
                let _ = unsafe { self.comp_visual.SetContent(None::<&IUnknown>) };
                let _ = unsafe { self.comp_device.Commit() };
                self.reset_gpu_resources();
                self.has_content = false;
                if removed.is_err() {
                    return Err(err.context(format!(
                        "D3D11 device removed during native video present ({removed:?})"
                    )));
                }
                return Err(err);
            }
            Ok(())
        }

        /// Updates the visual's physical client-area bounds `(x, y, width, height)`.
        ///
        /// Immediately updates the DirectComposition visual offset and hides the visual if the
        /// viewport collapses to zero area (e.g. minimized window). SwapChain buffer resize is
        /// applied on the next `present()` so interactive window resizing never flashes blank.
        pub fn set_bounds(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
            let Some(viewport) = clamp_viewport((x, y, width, height)) else {
                self.viewport = None;
                self.sync_target_attachment()?;
                return Ok(());
            };

            self.viewport = Some(viewport);
            let mut dirty = false;
            if self.visual_offset != (viewport.x, viewport.y) {
                self.apply_visual_offset(viewport.x, viewport.y)?;
                dirty = true;
            }
            let should_attach = self.should_attach();
            if should_attach != self.attached_to_target {
                self.set_target_root(should_attach)?;
                dirty = true;
            }
            if dirty {
                unsafe { self.comp_device.Commit() }
                    .context("IDCompositionDevice::Commit failed in set_bounds")?;
            }
            Ok(())
        }

        /// Shows or hides the DirectComposition video visual without discarding the swapchain.
        pub fn set_visible(&mut self, visible: bool) -> Result<()> {
            self.visible = visible;
            self.sync_target_attachment()
        }

        /// Detaches the video visual and releases swapchain & video-processor GPU resources.
        ///
        /// The DirectComposition device/target/visual remain valid so a subsequent `present()`
        /// seamlessly creates a fresh swapchain.
        pub fn clear(&mut self) -> Result<()> {
            let mut commit_needed = false;
            if self.attached_to_target {
                unsafe { self.comp_target.SetRoot(None::<&IDCompositionVisual>) }
                    .context("IDCompositionTarget::SetRoot(None) failed in clear")?;
                self.attached_to_target = false;
                commit_needed = true;
            }
            if self.swap_chain.is_some() || self.has_content {
                unsafe { self.comp_visual.SetContent(None::<&IUnknown>) }
                    .context("IDCompositionVisual::SetContent(None) failed in clear")?;
                commit_needed = true;
            }
            if commit_needed {
                unsafe { self.comp_device.Commit() }
                    .context("IDCompositionDevice::Commit failed in clear")?;
            }
            self.reset_gpu_resources();
            self.has_content = false;
            Ok(())
        }

        fn should_attach(&self) -> bool {
            self.visible && self.has_content && self.viewport.is_some()
        }

        fn set_target_root(&mut self, attach: bool) -> Result<()> {
            if attach {
                unsafe { self.comp_target.SetRoot(&self.comp_visual) }
                    .context("IDCompositionTarget::SetRoot(visual) failed")?;
            } else {
                unsafe { self.comp_target.SetRoot(None::<&IDCompositionVisual>) }
                    .context("IDCompositionTarget::SetRoot(None) failed")?;
            }
            self.attached_to_target = attach;
            Ok(())
        }

        fn sync_target_attachment(&mut self) -> Result<()> {
            let should_attach = self.should_attach();
            if should_attach != self.attached_to_target {
                self.set_target_root(should_attach)?;
                unsafe { self.comp_device.Commit() }
                    .context("IDCompositionDevice::Commit failed syncing visibility")?;
            }
            Ok(())
        }

        fn apply_visual_offset(&mut self, x: i32, y: i32) -> Result<()> {
            unsafe {
                self.comp_visual
                    .SetOffsetX2(x as f32)
                    .context("IDCompositionVisual::SetOffsetX2 failed")?;
                self.comp_visual
                    .SetOffsetY2(y as f32)
                    .context("IDCompositionVisual::SetOffsetY2 failed")?;
            }
            self.visual_offset = (x, y);
            Ok(())
        }

        fn present_inner(&mut self, frame: &VideoFrame, viewport: ViewportPx) -> Result<()> {
            self.ensure_swap_chain(viewport.width, viewport.height)?;

            if self.visual_offset != (viewport.x, viewport.y) {
                self.apply_visual_offset(viewport.x, viewport.y)?;
            }

            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { frame.surface.GetDesc(&mut src_desc) };
            let src_w = frame.width.min(src_desc.Width).max(1);
            let src_h = frame.height.min(src_desc.Height).max(1);

            let fitted = aspect_fit_rect(src_w, src_h, viewport.width, viewport.height)
                .ok_or_else(|| anyhow!("Failed to compute aspect-fit rect for video frame."))?;

            let swap_chain = self
                .swap_chain
                .as_ref()
                .context("Missing DXGI composition swapchain")?
                .clone();

            {
                let backbuffer: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0) }
                    .context("IDXGISwapChain1::GetBuffer(0) failed")?;

                let path = select_transfer_path(
                    src_desc.Width,
                    src_desc.Height,
                    src_w,
                    src_h,
                    viewport.width,
                    viewport.height,
                    fitted,
                    src_desc.Format == SWAPCHAIN_FORMAT,
                    src_desc.SampleDesc.Count <= 1,
                );

                match path {
                    TransferPath::CopyResource => unsafe {
                        self.context.CopyResource(&backbuffer, &frame.surface);
                    },
                    TransferPath::CopySubresourceRegion => {
                        let src_box = D3D11_BOX {
                            left: 0,
                            top: 0,
                            front: 0,
                            right: src_w,
                            bottom: src_h,
                            back: 1,
                        };
                        unsafe {
                            self.context.CopySubresourceRegion(
                                &backbuffer,
                                0,
                                0,
                                0,
                                0,
                                &frame.surface,
                                0,
                                Some(&src_box),
                            );
                        }
                    }
                    TransferPath::VideoProcessorBlt => {
                        self.blit_with_video_processor(
                            &frame.surface,
                            src_desc.Width,
                            src_desc.Height,
                            src_w,
                            src_h,
                            &backbuffer,
                            viewport.width,
                            viewport.height,
                            fitted,
                        )?;
                    }
                }
                // `backbuffer` (and any transient VideoProcessorOutputView) are dropped here
                // before `Present` so zero swapchain backbuffer references linger.
            }

            unsafe { swap_chain.Present(0, DXGI_PRESENT(0)) }
                .ok()
                .context("IDXGISwapChain1::Present failed")?;

            self.has_content = true;
            let should_attach = self.should_attach();
            if should_attach != self.attached_to_target {
                self.set_target_root(should_attach)?;
            }
            unsafe { self.comp_device.Commit() }
                .context("IDCompositionDevice::Commit failed after Present")?;
            Ok(())
        }

        fn ensure_swap_chain(&mut self, width: u32, height: u32) -> Result<()> {
            if let Some(swap_chain) = self.swap_chain.as_ref() {
                if self.swapchain_width == width && self.swapchain_height == height {
                    return Ok(());
                }
                // Drop any VideoProcessor state tied to the old output dimensions before resizing.
                self.vp_state = None;
                unsafe {
                    swap_chain
                        .ResizeBuffers(
                            SWAPCHAIN_BUFFER_COUNT,
                            width,
                            height,
                            SWAPCHAIN_FORMAT,
                            DXGI_SWAP_CHAIN_FLAG(0),
                        )
                        .context("IDXGISwapChain1::ResizeBuffers failed")?;
                }
                self.swapchain_width = width;
                self.swapchain_height = height;
                return Ok(());
            }

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: SWAPCHAIN_FORMAT,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: SWAPCHAIN_BUFFER_COUNT,
                // Composition swapchains strictly require DXGI_SCALING_STRETCH.
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                // Opaque video surface enables DWM DirectFlip / MPO promotion.
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let swap_chain = unsafe {
                self.dxgi_factory
                    .CreateSwapChainForComposition(&self.device, &desc, None)
            }
            .context("IDXGIFactory2::CreateSwapChainForComposition failed")?;

            unsafe { self.comp_visual.SetContent(&swap_chain) }
                .context("IDCompositionVisual::SetContent(swap_chain) failed")?;

            self.swap_chain = Some(swap_chain);
            self.swapchain_width = width;
            self.swapchain_height = height;
            Ok(())
        }

        #[allow(clippy::too_many_arguments)]
        fn blit_with_video_processor(
            &mut self,
            src_tex: &ID3D11Texture2D,
            src_tex_w: u32,
            src_tex_h: u32,
            src_w: u32,
            src_h: u32,
            dst_tex: &ID3D11Texture2D,
            dst_w: u32,
            dst_h: u32,
            fitted: FittedRect,
        ) -> Result<()> {
            let video_device = self
                .video_device
                .as_ref()
                .context("D3D11 device does not expose ID3D11VideoDevice for video scaling.")?
                .clone();
            let video_context = self
                .video_context
                .as_ref()
                .context("D3D11 context does not expose ID3D11VideoContext for video scaling.")?
                .clone();

            let needs_new_vp = !matches!(
                &self.vp_state,
                Some(vp)
                    if vp.input_width == src_tex_w
                        && vp.input_height == src_tex_h
                        && vp.output_width == dst_w
                        && vp.output_height == dst_h
            );
            if needs_new_vp {
                self.vp_state = None;
                let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputWidth: src_tex_w,
                    InputHeight: src_tex_h,
                    OutputWidth: dst_w,
                    OutputHeight: dst_h,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                    ..Default::default()
                };
                let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content) }
                    .context("CreateVideoProcessorEnumerator failed")?;
                let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
                    .context("CreateVideoProcessor failed")?;
                self.vp_state = Some(VideoProcessorState {
                    input_views: Vec::with_capacity(MAX_CACHED_INPUT_VIEWS),
                    processor,
                    enumerator,
                    input_width: src_tex_w,
                    input_height: src_tex_h,
                    output_width: dst_w,
                    output_height: dst_h,
                });
            }

            let vp = self.vp_state.as_mut().unwrap();
            let input_view = get_or_create_input_view(
                &video_device,
                &vp.enumerator,
                &mut vp.input_views,
                src_tex,
            )?;

            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
            unsafe {
                video_device.CreateVideoProcessorOutputView(
                    dst_tex,
                    &vp.enumerator,
                    &out_desc,
                    Some(&mut output_view),
                )
            }
            .context("CreateVideoProcessorOutputView failed for swapchain backbuffer")?;
            let output_view =
                output_view.context("CreateVideoProcessorOutputView returned null view")?;

            let src_rect = RECT {
                left: 0,
                top: 0,
                right: src_w as i32,
                bottom: src_h as i32,
            };
            let dst_rect = RECT {
                left: fitted.x as i32,
                top: fitted.y as i32,
                right: (fitted.x + fitted.width) as i32,
                bottom: (fitted.y + fitted.height) as i32,
            };
            let target_rect = RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            };
            let bg_color = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        R: LETTERBOX_BG_R,
                        G: LETTERBOX_BG_G,
                        B: LETTERBOX_BG_B,
                        A: 1.0,
                    },
                },
            };

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: TRUE,
                pInputSurface: ManuallyDrop::new(Some(input_view)),
                ..Default::default()
            }];

            unsafe {
                video_context.VideoProcessorSetStreamSourceRect(
                    &vp.processor,
                    0,
                    true,
                    Some(&src_rect),
                );
                video_context.VideoProcessorSetStreamDestRect(
                    &vp.processor,
                    0,
                    true,
                    Some(&dst_rect),
                );
                video_context.VideoProcessorSetOutputTargetRect(
                    &vp.processor,
                    true,
                    Some(&target_rect),
                );
                video_context.VideoProcessorSetStreamAutoProcessingMode(&vp.processor, 0, false);
                video_context.VideoProcessorSetOutputBackgroundColor(
                    &vp.processor,
                    false,
                    &bg_color,
                );
                video_context.VideoProcessorSetOutputAlphaFillMode(
                    &vp.processor,
                    D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
                    0,
                );
                if let Ok(ctx1) = video_context.cast::<ID3D11VideoContext1>() {
                    ctx1.VideoProcessorSetStreamColorSpace1(
                        &vp.processor,
                        0,
                        DXGI_CS_RGB_FULL_G22_NONE_P709,
                    );
                    ctx1.VideoProcessorSetOutputColorSpace1(
                        &vp.processor,
                        DXGI_CS_RGB_FULL_G22_NONE_P709,
                    );
                }

                let blt = video_context.VideoProcessorBlt(&vp.processor, &output_view, 0, &streams);
                // Always release `pInputSurface` even if `VideoProcessorBlt` returns an error.
                let _ = ManuallyDrop::take(&mut streams[0].pInputSurface);
                blt.context("ID3D11VideoContext::VideoProcessorBlt failed")?;
            }

            Ok(())
        }

        fn reset_gpu_resources(&mut self) {
            self.vp_state = None;
            self.swap_chain = None;
            self.swapchain_width = 0;
            self.swapchain_height = 0;
        }
    }

    impl Drop for WindowsVideoLayer {
        fn drop(&mut self) {
            let _ = unsafe { self.comp_target.SetRoot(None::<&IDCompositionVisual>) };
            let _ = unsafe { self.comp_visual.SetContent(None::<&IUnknown>) };
            let _ = unsafe { self.comp_device.Commit() };
            self.attached_to_target = false;
            self.has_content = false;
            self.reset_gpu_resources();
        }
    }

    fn get_or_create_input_view(
        video_device: &ID3D11VideoDevice,
        enumerator: &ID3D11VideoProcessorEnumerator,
        cache: &mut Vec<CachedInputView>,
        texture: &ID3D11Texture2D,
    ) -> Result<ID3D11VideoProcessorInputView> {
        let raw = texture.as_raw();
        if let Some(entry) = cache.iter().find(|entry| entry.resource.as_raw() == raw) {
            return Ok(entry.view.clone());
        }

        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0::default(),
            ..Default::default()
        };
        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            video_device.CreateVideoProcessorInputView(
                texture,
                enumerator,
                &in_desc,
                Some(&mut input_view),
            )
        }
        .context("CreateVideoProcessorInputView failed for decoded VideoFrame")?;
        let view = input_view.context("CreateVideoProcessorInputView returned null view")?;

        if cache.len() >= MAX_CACHED_INPUT_VIEWS {
            cache.remove(0);
        }
        cache.push(CachedInputView {
            resource: texture.clone(),
            view: view.clone(),
        });
        Ok(view)
    }
}

#[cfg(target_os = "windows")]
pub use imp::WindowsVideoLayer;

#[cfg(test)]
mod tests {
    use super::{
        FittedRect, MAX_SWAPCHAIN_DIMENSION, TransferPath, ViewportPx, aspect_fit_rect,
        clamp_viewport, parse_env_enabled, parse_gpui_dcomp_disabled, select_transfer_path,
    };

    #[test]
    fn env_parsing_defaults_true_and_accepts_false_tokens() {
        assert!(parse_env_enabled(None));
        assert!(parse_env_enabled(Some("")));
        assert!(parse_env_enabled(Some("1")));
        assert!(parse_env_enabled(Some("true")));
        assert!(parse_env_enabled(Some("YES")));
        assert!(parse_env_enabled(Some("on")));
        assert!(parse_env_enabled(Some("unknown")));

        assert!(!parse_env_enabled(Some("0")));
        assert!(!parse_env_enabled(Some("false")));
        assert!(!parse_env_enabled(Some("FALSE")));
        assert!(!parse_env_enabled(Some("no")));
        assert!(!parse_env_enabled(Some("off")));
        assert!(!parse_env_enabled(Some("  OfF  ")));
        assert!(!parse_env_enabled(Some("\t0\n")));
    }

    #[test]
    fn gpui_dcomp_disabled_matches_gpui_platform_rules() {
        assert!(!parse_gpui_dcomp_disabled(None));
        assert!(!parse_gpui_dcomp_disabled(Some("")));
        assert!(!parse_gpui_dcomp_disabled(Some("0")));
        assert!(!parse_gpui_dcomp_disabled(Some("false")));
        assert!(!parse_gpui_dcomp_disabled(Some("TRUE")));
        assert!(parse_gpui_dcomp_disabled(Some("1")));
        assert!(parse_gpui_dcomp_disabled(Some("true")));
    }

    #[test]
    fn clamp_viewport_handles_valid_negative_zero_and_oversized_bounds() {
        assert_eq!(
            clamp_viewport((0, 40, 1920, 1040)),
            Some(ViewportPx {
                x: 0,
                y: 40,
                width: 1920,
                height: 1040,
            })
        );
        // Zero-area viewports collapse cleanly to None (e.g. minimized window).
        assert_eq!(clamp_viewport((0, 0, 0, 1080)), None);
        assert_eq!(clamp_viewport((0, 0, 1920, 0)), None);
        assert_eq!(clamp_viewport((10, 20, 0, 0)), None);

        // Partially negative origin clips cleanly to client origin (0, 0).
        assert_eq!(
            clamp_viewport((-20, -10, 200, 100)),
            Some(ViewportPx {
                x: 0,
                y: 0,
                width: 180,
                height: 90,
            })
        );
        // Entirely off-screen to the left or top returns None.
        assert_eq!(clamp_viewport((-200, 0, 200, 100)), None);
        assert_eq!(clamp_viewport((-250, 0, 200, 100)), None);
        assert_eq!(clamp_viewport((0, -100, 200, 100)), None);

        // Absurd dimensions clamp to D3D11 maximum texture dimension.
        assert_eq!(
            clamp_viewport((12, 34, 99_999, 50_000)),
            Some(ViewportPx {
                x: 12,
                y: 34,
                width: MAX_SWAPCHAIN_DIMENSION,
                height: MAX_SWAPCHAIN_DIMENSION,
            })
        );
    }

    #[test]
    fn aspect_fit_exact_ratio_has_zero_bars_and_zero_rounding_drift() {
        assert_eq!(
            aspect_fit_rect(1920, 1080, 1920, 1080),
            Some(FittedRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            })
        );
        assert_eq!(
            aspect_fit_rect(3840, 2160, 1920, 1080),
            Some(FittedRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            })
        );
        assert_eq!(
            aspect_fit_rect(1920, 1080, 2560, 1440),
            Some(FittedRect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            })
        );
    }

    #[test]
    fn aspect_fit_computes_centered_letterbox_and_pillarbox_rects() {
        // 16:9 frame inside 16:10 viewport -> letterbox (top/bottom bars).
        let letterbox = aspect_fit_rect(1920, 1080, 1920, 1200).unwrap();
        assert_eq!(
            letterbox,
            FittedRect {
                x: 0,
                y: 60,
                width: 1920,
                height: 1080,
            }
        );

        // 16:9 frame inside 1110x665 windowed panel -> letterbox.
        let windowed = aspect_fit_rect(1920, 1080, 1110, 665).unwrap();
        assert_eq!(windowed.x, 0);
        assert_eq!(windowed.width, 1110);
        assert_eq!(windowed.height, 624);
        assert_eq!(windowed.y, (665 - 624) / 2);
        assert!(windowed.y + windowed.height <= 665);

        // 4:3 frame inside 16:9 viewport -> pillarbox (left/right bars).
        let pillarbox = aspect_fit_rect(1600, 1200, 1920, 1080).unwrap();
        assert_eq!(
            pillarbox,
            FittedRect {
                x: 240,
                y: 0,
                width: 1440,
                height: 1080,
            }
        );

        // Ultrawide 21:9 inside 16:9 -> letterbox.
        let ultrawide = aspect_fit_rect(3440, 1440, 1920, 1080).unwrap();
        assert_eq!(ultrawide.x, 0);
        assert_eq!(ultrawide.width, 1920);
        assert!(ultrawide.height > 0 && ultrawide.height < 1080);
        assert_eq!(ultrawide.y, (1080 - ultrawide.height) / 2);

        // Portrait phone stream inside landscape desktop viewport -> pillarbox.
        let portrait = aspect_fit_rect(1080, 2400, 1920, 1080).unwrap();
        assert_eq!(portrait.y, 0);
        assert_eq!(portrait.height, 1080);
        assert_eq!(portrait.width, 486);
        assert_eq!(portrait.x, (1920 - 486) / 2);

        // Degenerate zero dimensions return None.
        assert_eq!(aspect_fit_rect(0, 1080, 1920, 1080), None);
        assert_eq!(aspect_fit_rect(1920, 0, 1920, 1080), None);
        assert_eq!(aspect_fit_rect(1920, 1080, 0, 1080), None);
        assert_eq!(aspect_fit_rect(1920, 1080, 1920, 0), None);
    }

    #[test]
    fn aspect_fit_never_collapses_extreme_aspect_ratios_below_1px() {
        let ultra_thin = aspect_fit_rect(10_000, 1, 100, 100).unwrap();
        assert_eq!(ultra_thin.width, 100);
        assert_eq!(ultra_thin.height, 1);
        assert!(ultra_thin.y + ultra_thin.height <= 100);

        let ultra_tall = aspect_fit_rect(1, 10_000, 100, 100).unwrap();
        assert_eq!(ultra_tall.width, 1);
        assert_eq!(ultra_tall.height, 100);
        assert!(ultra_tall.x + ultra_tall.width <= 100);
    }

    #[test]
    fn transfer_path_selects_zero_copy_when_exact_and_video_processor_otherwise() {
        let full = FittedRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            select_transfer_path(1920, 1080, 1920, 1080, 1920, 1080, full, true, true),
            TransferPath::CopyResource
        );
        // Padded decoder texture (e.g. 1920x1088 macroblock alignment) at 1:1 scale.
        assert_eq!(
            select_transfer_path(1920, 1088, 1920, 1080, 1920, 1080, full, true, true),
            TransferPath::CopySubresourceRegion
        );
        // Scaled down (4K -> 1080p) uses VideoProcessorBlt.
        assert_eq!(
            select_transfer_path(3840, 2160, 3840, 2160, 1920, 1080, full, true, true),
            TransferPath::VideoProcessorBlt
        );
        // Letterboxed 1:1 (1920x1080 inside 1920x1200) uses VideoProcessorBlt for opaque bars.
        let letterbox = FittedRect {
            x: 0,
            y: 60,
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            select_transfer_path(1920, 1080, 1920, 1080, 1920, 1200, letterbox, true, true),
            TransferPath::VideoProcessorBlt
        );
        // Mismatched pixel format or MSAA falls back to VideoProcessorBlt.
        assert_eq!(
            select_transfer_path(1920, 1080, 1920, 1080, 1920, 1080, full, false, true),
            TransferPath::VideoProcessorBlt
        );
        assert_eq!(
            select_transfer_path(1920, 1080, 1920, 1080, 1920, 1080, full, true, false),
            TransferPath::VideoProcessorBlt
        );
    }
}
