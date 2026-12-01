//! Linux zero-copy hardware video presentation abstraction and surface lifecycle helpers.
//!
//! Pairs GPUI's `BladeRenderer` Vulkan GPU surface path (`gpui::LinuxSurface` +
//! `window.paint_surface(...)`) with hardware zero-copy NVDEC/CUVID decoding on both
//! Wayland and X11, while retaining an automatic, clean fallback to the legacy `ffmpeg`
//! `RenderImage` path whenever zero-copy is disabled via environment variable or hardware
//! acceleration is unavailable.

/// Shared cross-platform env toggle disabling native/zero-copy video presentation (default enabled).
pub const NATIVE_VIDEO_LAYER_ENV: &str = "REMOTERS_NATIVE_VIDEO_LAYER";

/// Linux-specific env toggle disabling zero-copy GPU decode/present (default enabled).
pub const LINUX_ZERO_COPY_ENV: &str = "REMOTERS_LINUX_ZERO_COPY";

/// Linux decoder override env var (`auto|nvdec|vaapi|ffmpeg`; `"software"` aliases `"ffmpeg"`).
pub const LINUX_DECODER_ENV: &str = "REMOTERS_LINUX_DECODER";

/// Active Linux decode/presentation path chosen for a viewer session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxDecodePath {
    /// True zero-copy NVDEC (CUVID) -> Vulkan `OPAQUE_FD` GPU buffer -> `BladeRenderer::paint_surface`.
    ZeroCopyCuvid,
    /// True zero-copy VA-API -> DRM_PRIME_2 DMA-BUF -> Vulkan `VK_EXT_external_memory_dma_buf`
    /// -> `BladeRenderer::paint_surface`.
    ZeroCopyVaapi,
    /// Legacy `ffmpeg` subprocess (CUVID or software) -> BGRA `gpui::RenderImage`.
    FfmpegFallback,
}

/// Aspect-fitted destination rectangle in viewport-local coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FittedViewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Parses a boolean feature flag env var (default `true`; `"0"`, `"false"`, `"no"`, `"off"` disable).
pub fn parse_env_enabled(raw: Option<&str>) -> bool {
    let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return true;
    };
    !matches!(
        value.to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Resolves whether the Linux zero-copy GPU decode + presentation path should be attempted
/// given the relevant environment variable values.
pub fn resolve_zero_copy_enabled(
    native_layer_env: Option<&str>,
    linux_zero_copy_env: Option<&str>,
    linux_decoder_env: Option<&str>,
) -> bool {
    if !parse_env_enabled(native_layer_env) || !parse_env_enabled(linux_zero_copy_env) {
        return false;
    }
    if let Some(decoder) = linux_decoder_env.map(str::trim)
        && (decoder.eq_ignore_ascii_case("software") || decoder.eq_ignore_ascii_case("ffmpeg"))
    {
        return false;
    }
    true
}

/// Returns whether Linux zero-copy hardware video decode & GPU presentation is enabled by
/// environment configuration (default `true`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn env_enabled() -> bool {
    let native_layer = std::env::var(NATIVE_VIDEO_LAYER_ENV).ok();
    let linux_zc = std::env::var(LINUX_ZERO_COPY_ENV).ok();
    let linux_dec = std::env::var(LINUX_DECODER_ENV).ok();
    resolve_zero_copy_enabled(
        native_layer.as_deref(),
        linux_zc.as_deref(),
        linux_dec.as_deref(),
    )
}

/// Computes the centered aspect-fit rectangle for a `frame_w x frame_h` video inside
/// `(viewport_w x viewport_h)`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn compute_aspect_fit(
    viewport_w: f32,
    viewport_h: f32,
    frame_w: u32,
    frame_h: u32,
) -> Option<FittedViewport> {
    if !viewport_w.is_finite()
        || !viewport_h.is_finite()
        || viewport_w <= 0.0
        || viewport_h <= 0.0
        || frame_w == 0
        || frame_h == 0
    {
        return None;
    }
    let fw = frame_w as f32;
    let fh = frame_h as f32;
    let scale = (viewport_w / fw).min(viewport_h / fh);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let width = fw * scale;
    let height = fh * scale;
    Some(FittedViewport {
        x: (viewport_w - width) * 0.5,
        y: (viewport_h - height) * 0.5,
        width,
        height,
    })
}

/// Linux viewer frame backing surface: either a zero-copy Vulkan GPU NV12 surface rendered
/// directly by `BladeRenderer::paint_surface`, or a legacy software `gpui::RenderImage` fallback.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub enum LinuxVideoSurface {
    /// Zero-copy GPU-resident NV12 surface (Vulkan external memory + Blade `fs_surface`).
    Gpu(gpui::LinuxSurface),
    /// Fallback CPU-uploaded BGRA `RenderImage` (used when hardware zero-copy is unavailable).
    Software(std::sync::Arc<gpui::RenderImage>),
}

#[cfg(target_os = "linux")]
impl LinuxVideoSurface {
    /// Returns `true` when this frame stays entirely on the GPU with zero CPU pixel copies.
    #[allow(dead_code)]
    pub fn is_zero_copy(&self) -> bool {
        matches!(self, Self::Gpu(_))
    }

    /// Returns the underlying `gpui::LinuxSurface` for zero-copy GPU frames.
    #[allow(dead_code)]
    pub fn gpu_surface(&self) -> Option<&gpui::LinuxSurface> {
        match self {
            Self::Gpu(surface) => Some(surface),
            Self::Software(_) => None,
        }
    }

    /// Returns the underlying `gpui::RenderImage` for legacy software fallback frames.
    pub fn software_image(&self) -> Option<&std::sync::Arc<gpui::RenderImage>> {
        match self {
            Self::Gpu(_) => None,
            Self::Software(image) => Some(image),
        }
    }

    /// Returns CPU pixel bytes only for legacy software frames (`None` for zero-copy GPU frames,
    /// guaranteeing zero accidental GPU->CPU readback in thumbnail/preview paths).
    pub fn as_bytes(&self, frame_index: usize) -> Option<&[u8]> {
        match self {
            Self::Gpu(_) => None,
            Self::Software(image) => image.as_bytes(frame_index),
        }
    }
}

/// Converts a GPUI-free [`remoters_desktop_engine::platform::LinuxVideoSurface`] (packed BGRA8)
/// into a cached [`gpui::RenderImage`] keyed by the underlying buffer identity and dimensions.
#[cfg(target_os = "linux")]
pub fn render_image_for_surface(
    surface: &remoters_desktop_engine::platform::LinuxVideoSurface,
    width: u32,
    height: u32,
) -> Option<std::sync::Arc<gpui::RenderImage>> {
    use std::{cell::RefCell, sync::Arc};

    thread_local! {
        static CACHED: RefCell<Option<(usize, u32, u32, Arc<gpui::RenderImage>)>> =
            const { RefCell::new(None) };
    }

    let key = Arc::as_ptr(&surface.0) as usize;
    CACHED.with(|cell| {
        if let Some((cached_key, cached_w, cached_h, ref image)) = *cell.borrow()
            && cached_key == key
            && cached_w == width
            && cached_h == height
        {
            return Some(Arc::clone(image));
        }
        let expected = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)?;
        if surface.0.len() < expected {
            return None;
        }
        let buffer = image::RgbaImage::from_raw(width, height, surface.0[..expected].to_vec())?;
        let frame = image::Frame::new(buffer);
        let image = Arc::new(gpui::RenderImage::new(smallvec::smallvec![frame]));
        *cell.borrow_mut() = Some((key, width, height, Arc::clone(&image)));
        Some(image)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_zero_copy_env_flags() {
        assert!(parse_env_enabled(None));
        assert!(parse_env_enabled(Some("")));
        assert!(parse_env_enabled(Some("1")));
        assert!(parse_env_enabled(Some("true")));
        assert!(!parse_env_enabled(Some("0")));
        assert!(!parse_env_enabled(Some("false")));
        assert!(!parse_env_enabled(Some("FALSE")));
        assert!(!parse_env_enabled(Some("no")));
        assert!(!parse_env_enabled(Some("off")));
    }

    #[test]
    fn resolves_zero_copy_enablement_across_all_override_envs() {
        // Default enabled
        assert!(resolve_zero_copy_enabled(None, None, None));
        assert!(resolve_zero_copy_enabled(
            Some("1"),
            Some("1"),
            Some("auto")
        ));
        assert!(resolve_zero_copy_enabled(
            Some("1"),
            Some("1"),
            Some("nvdec")
        ));
        assert!(resolve_zero_copy_enabled(
            Some("1"),
            Some("1"),
            Some("cuvid")
        ));
        assert!(resolve_zero_copy_enabled(
            Some("1"),
            Some("1"),
            Some("vaapi")
        ));
        // Disabled by REMOTERS_NATIVE_VIDEO_LAYER
        assert!(!resolve_zero_copy_enabled(Some("0"), None, None));
        assert!(!resolve_zero_copy_enabled(Some("false"), Some("1"), None));
        // Disabled by REMOTERS_LINUX_ZERO_COPY
        assert!(!resolve_zero_copy_enabled(None, Some("0"), None));
        assert!(!resolve_zero_copy_enabled(Some("1"), Some("off"), None));
        // Disabled when user explicitly requests software/ffmpeg decoder
        assert!(!resolve_zero_copy_enabled(None, None, Some("software")));
        assert!(!resolve_zero_copy_enabled(None, None, Some("ffmpeg")));
        assert!(!resolve_zero_copy_enabled(None, None, Some("SOFTWARE")));
    }

    #[test]
    fn computes_aspect_fit_for_letterbox_pillarbox_and_exact_match() {
        // Exact 16:9 fit
        let exact = compute_aspect_fit(1920.0, 1080.0, 1920, 1080).unwrap();
        assert_eq!(exact.x, 0.0);
        assert_eq!(exact.y, 0.0);
        assert_eq!(exact.width, 1920.0);
        assert_eq!(exact.height, 1080.0);

        // Letterbox (16:9 inside 16:10)
        let lb = compute_aspect_fit(1600.0, 1000.0, 1920, 1080).unwrap();
        assert!((lb.x - 0.0).abs() < 0.01);
        assert!((lb.y - 50.0).abs() < 0.01);
        assert!((lb.width - 1600.0).abs() < 0.01);
        assert!((lb.height - 900.0).abs() < 0.01);

        // Pillarbox (4:3 inside 16:9)
        let pb = compute_aspect_fit(1920.0, 1080.0, 1440, 1080).unwrap();
        assert!((pb.x - 240.0).abs() < 0.01);
        assert!((pb.y - 0.0).abs() < 0.01);
        assert!((pb.width - 1440.0).abs() < 0.01);
        assert!((pb.height - 1080.0).abs() < 0.01);

        assert!(compute_aspect_fit(0.0, 1080.0, 1920, 1080).is_none());
        assert!(compute_aspect_fit(1920.0, 1080.0, 0, 1080).is_none());
    }
}
