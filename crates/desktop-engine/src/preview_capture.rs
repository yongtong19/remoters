use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use image::{
    RgbaImage,
    codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder},
    imageops::FilterType,
};

pub const PREVIEW_MAX_WIDTH: u32 = 640;
pub const PREVIEW_MAX_HEIGHT: u32 = 360;
const HOST_PREVIEW_CACHE_TTL: Duration = Duration::from_secs(3);

static HOST_PREVIEW_CACHE: Mutex<Option<(Option<u32>, Instant, Vec<u8>)>> = Mutex::new(None);

pub fn fit_preview_dimensions(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (PREVIEW_MAX_WIDTH, PREVIEW_MAX_HEIGHT);
    }
    if width <= PREVIEW_MAX_WIDTH && height <= PREVIEW_MAX_HEIGHT {
        return (width.max(1), height.max(1));
    }
    let scale = (f64::from(PREVIEW_MAX_WIDTH) / f64::from(width))
        .min(f64::from(PREVIEW_MAX_HEIGHT) / f64::from(height));
    let out_w = ((f64::from(width) * scale).round() as u32).clamp(1, PREVIEW_MAX_WIDTH);
    let out_h = ((f64::from(height) * scale).round() as u32).clamp(1, PREVIEW_MAX_HEIGHT);
    (out_w, out_h)
}

pub fn encode_rgba_preview_png(rgba: &RgbaImage) -> Option<Vec<u8>> {
    let (dst_w, dst_h) = fit_preview_dimensions(rgba.width(), rgba.height());
    let resized = if (dst_w, dst_h) == (rgba.width(), rgba.height()) {
        rgba.clone()
    } else {
        image::imageops::resize(rgba, dst_w, dst_h, FilterType::Triangle)
    };
    let mut out = Vec::with_capacity((dst_w as usize * dst_h as usize) / 4);
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilterType::Sub);
    image::ImageEncoder::write_image(
        encoder,
        resized.as_raw(),
        dst_w,
        dst_h,
        image::ExtendedColorType::Rgba8,
    )
    .ok()?;
    Some(out)
}

/// Captures and downscales the active host display into a PNG thumbnail (cached for 3s).
pub fn capture_host_preview_png(display_id: Option<u32>) -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    if crate::platform::macos_power::is_screen_locked() {
        return None;
    }

    let now = Instant::now();
    if let Ok(guard) = HOST_PREVIEW_CACHE.lock()
        && let Some((cached_id, captured_at, ref bytes)) = *guard
        && cached_id == display_id
        && now.saturating_duration_since(captured_at) < HOST_PREVIEW_CACHE_TTL
    {
        return Some(bytes.clone());
    }

    let monitors = xcap::Monitor::all().ok()?;
    let monitor = match display_id {
        Some(id) => monitors
            .iter()
            .find(|m| m.id().ok() == Some(id))
            .or_else(|| monitors.iter().find(|m| m.is_primary().ok() == Some(true)))
            .or_else(|| monitors.first()),
        None => monitors
            .iter()
            .find(|m| m.is_primary().ok() == Some(true))
            .or_else(|| monitors.first()),
    }?;

    let captured = monitor.capture_image().ok()?;
    let png = encode_rgba_preview_png(&captured)?;
    if let Ok(mut guard) = HOST_PREVIEW_CACHE.lock() {
        *guard = Some((display_id, now, png.clone()));
    }
    Some(png)
}
