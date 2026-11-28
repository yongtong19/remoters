use std::{
    collections::HashMap,
    fs,
    io::Write,
    net::SocketAddrV4,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use image::{
    RgbaImage,
    codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder},
    imageops::FilterType,
};
use remoters_core::network;
use tokio::{runtime::Builder, sync::Notify};

use crate::{i18n, platform};

const PREVIEW_MAX_WIDTH: u32 = 640;
const PREVIEW_MAX_HEIGHT: u32 = 360;
const HOST_PREVIEW_CACHE_TTL: Duration = Duration::from_secs(3);
const CLIENT_PREVIEW_STALE_TTL: Duration = Duration::from_secs(20);
const CLIENT_RETRY_COOLDOWN: Duration = Duration::from_secs(5);

static HOST_PREVIEW_CACHE: Mutex<Option<(Option<u32>, Instant, Vec<u8>)>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewSource {
    Live,
    Cached,
}

#[derive(Clone)]
pub struct PreviewEntry {
    pub image: Option<Arc<gpui::RenderImage>>,
    pub width: u32,
    pub height: u32,
    pub source: PreviewSource,
    pub updated_at: Option<Instant>,
    pub loading: bool,
    pub last_attempt: Option<Instant>,
}

impl Default for PreviewEntry {
    fn default() -> Self {
        Self {
            image: None,
            width: 0,
            height: 0,
            source: PreviewSource::Cached,
            updated_at: None,
            loading: false,
            last_attempt: None,
        }
    }
}

pub enum PreviewEvent {
    Loaded {
        key: String,
        image: Arc<gpui::RenderImage>,
        width: u32,
        height: u32,
        source: PreviewSource,
    },
    Failed {
        key: String,
    },
}

pub struct PreviewStore {
    entries: HashMap<String, PreviewEntry>,
    events_tx: Sender<PreviewEvent>,
    events_rx: Receiver<PreviewEvent>,
}

impl PreviewStore {
    pub fn new() -> Self {
        let (events_tx, events_rx) = channel();
        Self {
            entries: HashMap::new(),
            events_tx,
            events_rx,
        }
    }

    pub fn get(&self, key: &str) -> Option<&PreviewEntry> {
        self.entries.get(key)
    }

    pub fn load_cached_sync(&mut self, key: &str) {
        if self.entries.contains_key(key) {
            return;
        }
        let mut entry = PreviewEntry::default();
        if let Some((image, width, height)) = load_preview_from_disk(key) {
            entry.image = Some(image);
            entry.width = width;
            entry.height = height;
            entry.source = PreviewSource::Cached;
        }
        self.entries.insert(key.to_owned(), entry);
    }

    pub fn ensure_remote_preview(
        &mut self,
        key: &str,
        raw_address: Option<&str>,
        pairing_code: Option<&str>,
        force: bool,
        wake: &Arc<Notify>,
    ) -> bool {
        self.load_cached_sync(key);

        let Some(raw_addr) = raw_address.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let Some(code) = pairing_code
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            return false;
        };
        let Ok(address) = network::endpoint(raw_addr) else {
            return false;
        };

        let now = Instant::now();
        let should_fetch = match self.entries.get(key) {
            Some(entry) => {
                if entry.loading {
                    false
                } else if force {
                    true
                } else if let Some(updated_at) = entry.updated_at {
                    now.saturating_duration_since(updated_at) >= CLIENT_PREVIEW_STALE_TTL
                } else {
                    entry.last_attempt.is_none_or(|prev| {
                        now.saturating_duration_since(prev) >= CLIENT_RETRY_COOLDOWN
                    })
                }
            }
            None => true,
        };
        if !should_fetch {
            return false;
        }

        let entry = self.entries.entry(key.to_owned()).or_default();
        entry.loading = true;
        entry.last_attempt = Some(now);

        let key_owned = key.to_owned();
        let tx = self.events_tx.clone();
        let wake = wake.clone();
        std::thread::Builder::new()
            .name("preview-fetch".into())
            .spawn(move || {
                let result = fetch_and_decode_preview(&key_owned, address, &code);
                let event = match result {
                    Some((image, width, height)) => PreviewEvent::Loaded {
                        key: key_owned,
                        image,
                        width,
                        height,
                        source: PreviewSource::Live,
                    },
                    None => PreviewEvent::Failed { key: key_owned },
                };
                let _ = tx.send(event);
                wake.notify_one();
            })
            .ok();

        true
    }

    pub fn store_snapshot(
        &mut self,
        key: &str,
        png_bytes: &[u8],
        image: Arc<gpui::RenderImage>,
        width: u32,
        height: u32,
        replaced: &mut Vec<Arc<gpui::RenderImage>>,
    ) {
        let _ = save_preview_to_disk(key, png_bytes);
        let entry = self.entries.entry(key.to_owned()).or_default();
        if let Some(old) = entry.image.replace(image) {
            replaced.push(old);
        }
        entry.width = width;
        entry.height = height;
        entry.source = PreviewSource::Live;
        entry.updated_at = Some(Instant::now());
        entry.loading = false;
    }

    pub fn poll(&mut self, replaced: &mut Vec<Arc<gpui::RenderImage>>) -> bool {
        let mut changed = false;
        for event in self.events_rx.try_iter() {
            changed = true;
            match event {
                PreviewEvent::Loaded {
                    key,
                    image,
                    width,
                    height,
                    source,
                } => {
                    let entry = self.entries.entry(key).or_default();
                    if let Some(old) = entry.image.replace(image) {
                        replaced.push(old);
                    }
                    entry.width = width;
                    entry.height = height;
                    entry.source = source;
                    entry.updated_at = Some(Instant::now());
                    entry.loading = false;
                }
                PreviewEvent::Failed { key } => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.loading = false;
                    }
                }
            }
        }
        changed
    }
}

fn fetch_and_decode_preview(
    key: &str,
    quic_address: SocketAddrV4,
    pairing_code: &str,
) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
    let runtime = Builder::new_current_thread().enable_all().build().ok()?;
    let png_bytes = runtime
        .block_on(remoters_core::session::webrtc::fetch_host_preview_png(
            quic_address,
            pairing_code,
        ))
        .ok()?;
    let (image, width, height) = decode_png_to_render_image(&png_bytes)?;
    let _ = save_preview_to_disk(key, &png_bytes);
    Some((image, width, height))
}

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
    let encoder = PngEncoder::new_with_quality(
        &mut out,
        CompressionType::Fast,
        PngFilterType::Sub,
    );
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

pub fn decode_png_to_render_image(png_bytes: &[u8]) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
    let decoded = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png).ok()?;
    let rgba = decoded.into_rgba8();
    let width = rgba.width();
    let height = rgba.height();
    let bgra = rgba_to_bgra(rgba);
    let frame = image::Frame::new(bgra);
    Some((
        Arc::new(gpui::RenderImage::new(smallvec::smallvec![frame])),
        width,
        height,
    ))
}

fn rgba_to_bgra(mut image: RgbaImage) -> RgbaImage {
    for px in image.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    image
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

pub fn snapshot_video_frame(
    frame: &platform::VideoFrame,
) -> Option<(Vec<u8>, Arc<gpui::RenderImage>, u32, u32)> {
    #[cfg(target_os = "macos")]
    {
        snapshot_macos_pixel_buffer(&frame.surface)
    }
    #[cfg(target_os = "linux")]
    {
        let width = frame.width;
        let height = frame.height;
        let bgra = frame.surface.as_bytes(0)?;
        let expected = usize::try_from(width).ok()?.checked_mul(usize::try_from(height).ok()?)?.checked_mul(4)?;
        if bgra.len() < expected {
            return None;
        }
        let mut rgba = bgra[..expected].to_vec();
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let rgba_img = RgbaImage::from_raw(width, height, rgba)?;
        let png = encode_rgba_preview_png(&rgba_img)?;
        let (img, out_w, out_h) = decode_png_to_render_image(&png)?;
        Some((png, img, out_w, out_h))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = frame;
        None
    }
}

#[cfg(target_os = "macos")]
fn snapshot_macos_pixel_buffer(
    surface: &screencapturekit::cv::CVPixelBuffer,
) -> Option<(Vec<u8>, Arc<gpui::RenderImage>, u32, u32)> {
    use core_foundation::base::TCFType;
    use core_video::pixel_buffer::{
        CVPixelBuffer, kCVPixelFormatType_32BGRA,
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
        kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
    };

    const LOCK_READ_ONLY: u64 = 1;

    let raw = surface.as_ptr();
    if raw.is_null() {
        return None;
    }
    // SAFETY: `surface` owns a valid retained CVPixelBufferRef; `wrap_under_get_rule` retains it for this scope.
    let pb = unsafe { CVPixelBuffer::wrap_under_get_rule(raw.cast()) };
    if pb.lock_base_address(LOCK_READ_ONLY) != 0 {
        return None;
    }

    let result = (|| {
        let src_w = u32::try_from(pb.get_width()).ok()?;
        let src_h = u32::try_from(pb.get_height()).ok()?;
        if src_w == 0 || src_h == 0 {
            return None;
        }
        let (dst_w, dst_h) = fit_preview_dimensions(src_w, src_h);
        let fmt = pb.get_pixel_format();
        let mut rgba = vec![255u8; dst_w as usize * dst_h as usize * 4];

        if fmt == kCVPixelFormatType_32BGRA && !pb.is_planar() {
            // SAFETY: Base address is locked read-only above.
            let base = unsafe { pb.get_base_address() } as *const u8;
            let stride = pb.get_bytes_per_row();
            if base.is_null() || stride < src_w as usize * 4 {
                return None;
            }
            for y in 0..dst_h {
                let sy = ((u64::from(y) * u64::from(src_h)) / u64::from(dst_h)) as usize;
                let row = unsafe { base.add(sy * stride) };
                for x in 0..dst_w {
                    let sx = ((u64::from(x) * u64::from(src_w)) / u64::from(dst_w)) as usize;
                    let off = sx * 4;
                    let dst = (y as usize * dst_w as usize + x as usize) * 4;
                    unsafe {
                        rgba[dst] = *row.add(off + 2);
                        rgba[dst + 1] = *row.add(off + 1);
                        rgba[dst + 2] = *row.add(off);
                        rgba[dst + 3] = 255;
                    }
                }
            }
        } else if pb.is_planar() && pb.get_plane_count() >= 2 {
            let is_10bit = fmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
                || fmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange;
            let is_8bit = fmt == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                || fmt == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
            if !is_8bit && !is_10bit {
                return None;
            }
            let full_range = fmt == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                || fmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange;

            // SAFETY: Planes 0 and 1 are locked read-only above.
            let y_base = unsafe { pb.get_base_address_of_plane(0) } as *const u8;
            let uv_base = unsafe { pb.get_base_address_of_plane(1) } as *const u8;
            let y_stride = pb.get_bytes_per_row_of_plane(0);
            let uv_stride = pb.get_bytes_per_row_of_plane(1);
            let uv_w = pb.get_width_of_plane(1).max(1);
            let uv_h = pb.get_height_of_plane(1).max(1);
            if y_base.is_null() || uv_base.is_null() {
                return None;
            }

            for y in 0..dst_h {
                let sy = ((u64::from(y) * u64::from(src_h)) / u64::from(dst_h)) as usize;
                let cy = (sy / 2).min(uv_h - 1);
                let y_row = unsafe { y_base.add(sy * y_stride) };
                let uv_row = unsafe { uv_base.add(cy * uv_stride) };
                for x in 0..dst_w {
                    let sx = ((u64::from(x) * u64::from(src_w)) / u64::from(dst_w)) as usize;
                    let cx = (sx / 2).min(uv_w - 1);
                    let (yv, cb, cr) = if is_10bit {
                        let y16 = unsafe {
                            u16::from_le_bytes([*y_row.add(sx * 2), *y_row.add(sx * 2 + 1)])
                        };
                        let u16v = unsafe {
                            u16::from_le_bytes([*uv_row.add(cx * 4), *uv_row.add(cx * 4 + 1)])
                        };
                        let v16v = unsafe {
                            u16::from_le_bytes([
                                *uv_row.add(cx * 4 + 2),
                                *uv_row.add(cx * 4 + 3),
                            ])
                        };
                        (
                            f32::from(y16 >> 6) / 4.0,
                            f32::from(u16v >> 6) / 4.0,
                            f32::from(v16v >> 6) / 4.0,
                        )
                    } else {
                        let y8 = unsafe { *y_row.add(sx) };
                        let u8v = unsafe { *uv_row.add(cx * 2) };
                        let v8v = unsafe { *uv_row.add(cx * 2 + 1) };
                        (f32::from(y8), f32::from(u8v), f32::from(v8v))
                    };
                    let (r, g, b) = yuv_to_rgb(yv, cb, cr, full_range);
                    let dst = (y as usize * dst_w as usize + x as usize) * 4;
                    rgba[dst] = r;
                    rgba[dst + 1] = g;
                    rgba[dst + 2] = b;
                    rgba[dst + 3] = 255;
                }
            }
        } else {
            return None;
        }

        let rgba_img = RgbaImage::from_raw(dst_w, dst_h, rgba)?;
        let png = encode_rgba_preview_png(&rgba_img)?;
        let (img, out_w, out_h) = decode_png_to_render_image(&png)?;
        Some((png, img, out_w, out_h))
    })();

    pb.unlock_base_address(LOCK_READ_ONLY);
    result
}

#[cfg(target_os = "macos")]
#[inline]
fn yuv_to_rgb(y: f32, cb: f32, cr: f32, full_range: bool) -> (u8, u8, u8) {
    let (yy, u, v) = if full_range {
        (y, cb - 128.0, cr - 128.0)
    } else {
        ((y - 16.0).max(0.0) * (255.0 / 219.0), cb - 128.0, cr - 128.0)
    };
    let (r_coef_v, g_coef_u, g_coef_v, b_coef_u) = if full_range {
        (1.402, 0.344_136, 0.714_136, 1.772)
    } else {
        let chroma_scale = 255.0 / 224.0;
        (
            1.5748 * chroma_scale,
            0.1873 * chroma_scale,
            0.4681 * chroma_scale,
            1.8556 * chroma_scale,
        )
    };
    let r = (yy + r_coef_v * v).clamp(0.0, 255.0) as u8;
    let g = (yy - g_coef_u * u - g_coef_v * v).clamp(0.0, 255.0) as u8;
    let b = (yy + b_coef_u * u).clamp(0.0, 255.0) as u8;
    (r, g, b)
}

pub fn sanitize_preview_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "device".to_owned()
    } else {
        out
    }
}

fn preview_cache_path(key: &str) -> Option<PathBuf> {
    let dir = i18n::app_config_dir()?.join("previews");
    Some(dir.join(format!("{}.png", sanitize_preview_key(key))))
}

fn load_preview_from_disk(key: &str) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
    let path = preview_cache_path(key)?;
    let bytes = fs::read(path).ok()?;
    decode_png_to_render_image(&bytes)
}

fn save_preview_to_disk(key: &str, png_bytes: &[u8]) -> std::io::Result<()> {
    let Some(path) = preview_cache_path(key) else {
        return Ok(());
    };
    save_preview_bytes_to_path(&path, png_bytes)
}

pub fn save_preview_bytes_to_path(path: &Path, png_bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("png.tmp.{}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(png_bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::{
        decode_png_to_render_image, encode_rgba_preview_png, fit_preview_dimensions,
        sanitize_preview_key, save_preview_bytes_to_path,
    };

    #[test]
    fn preview_dimensions_preserve_aspect_ratio_within_bounds() {
        assert_eq!(fit_preview_dimensions(1920, 1080), (640, 360));
        assert_eq!(fit_preview_dimensions(2560, 1600), (576, 360));
        assert_eq!(fit_preview_dimensions(640, 360), (640, 360));
        assert_eq!(fit_preview_dimensions(320, 180), (320, 180));
        assert_eq!(fit_preview_dimensions(0, 0), (640, 360));
    }

    #[test]
    fn preview_png_encode_decode_and_disk_round_trip() {
        let mut img = RgbaImage::new(1280, 720);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgba([(x % 256) as u8, (y % 256) as u8, 180, 255]);
        }
        let png = encode_rgba_preview_png(&img).expect("encode preview png");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let (render_img, w, h) = decode_png_to_render_image(&png).expect("decode render image");
        assert_eq!((w, h), (640, 360));
        assert!(render_img.as_bytes(0).is_some());

        let sanitized = sanitize_preview_key("192.168.1.20:47821/dev?a");
        assert_eq!(sanitized, "192.168.1.20_47821_dev_a");

        let temp_dir = std::env::temp_dir().join(format!(
            "remoters-preview-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = temp_dir.join(format!("{sanitized}.png"));
        save_preview_bytes_to_path(&path, &png).expect("save preview file");
        let loaded = std::fs::read(&path).expect("read cached preview");
        assert_eq!(loaded, png);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
