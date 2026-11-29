//! Vision processing for MCP: decoded frame RGBA extraction, Set-of-Mark UI tree annotation,
//! region cropping, PNG/JPEG encoding, Base64 encoding, and visual delta computation.

use anyhow::{Context, Result, ensure};
use image::{
    Rgba, RgbaImage,
    codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder},
    imageops::FilterType,
};
use remoters_core::UiTreeSnapshot;

use crate::platform::VideoFrame;

/// Optional rectangular crop region in pixel or normalized `0..1` coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl CropRegion {
    /// Resolves this crop region into clamped pixel bounds `(x, y, w, h)` for an image of size `(img_w, img_h)`.
    pub fn to_pixel_rect(self, img_w: u32, img_h: u32) -> Result<(u32, u32, u32, u32)> {
        ensure!(
            self.x.is_finite()
                && self.y.is_finite()
                && self.width.is_finite()
                && self.height.is_finite(),
            "Region coordinates must be finite."
        );
        ensure!(
            self.width > 0.0 && self.height > 0.0,
            "Region width and height must be positive."
        );
        ensure!(img_w > 0 && img_h > 0, "Image dimensions must be positive.");
        let normalized = self.x >= 0.0
            && self.y >= 0.0
            && self.x <= 1.0
            && self.y <= 1.0
            && self.width <= 1.0
            && self.height <= 1.0;
        let (px, py, pw, ph) = if normalized {
            (
                (self.x * f64::from(img_w)).floor() as i64,
                (self.y * f64::from(img_h)).floor() as i64,
                (self.width * f64::from(img_w)).round() as i64,
                (self.height * f64::from(img_h)).round() as i64,
            )
        } else {
            (
                self.x.floor() as i64,
                self.y.floor() as i64,
                self.width.round() as i64,
                self.height.round() as i64,
            )
        };
        let x0 = px.clamp(0, i64::from(img_w.saturating_sub(1))) as u32;
        let y0 = py.clamp(0, i64::from(img_h.saturating_sub(1))) as u32;
        let max_w = img_w.saturating_sub(x0).max(1);
        let max_h = img_h.saturating_sub(y0).max(1);
        let w = (pw.max(1) as u32).min(max_w);
        let h = (ph.max(1) as u32).min(max_h);
        Ok((x0, y0, w, h))
    }
}

/// Crops `img` to `region`.
pub fn crop_rgba(img: &RgbaImage, region: CropRegion) -> Result<RgbaImage> {
    let (x, y, w, h) = region.to_pixel_rect(img.width(), img.height())?;
    Ok(image::imageops::crop_imm(img, x, y, w, h).to_image())
}

/// Downscales `img` proportionally so its width does not exceed `max_width`.
pub fn downscale_to_max_width(img: RgbaImage, max_width: u32) -> RgbaImage {
    let max_width = max_width.max(16);
    if img.width() <= max_width {
        return img;
    }
    let scale = f64::from(max_width) / f64::from(img.width());
    let dst_h = ((f64::from(img.height()) * scale).round() as u32).max(1);
    image::imageops::resize(&img, max_width, dst_h, FilterType::Triangle)
}

/// High-contrast Set-of-Mark palette (RGBA).
const SOM_PALETTE: [[u8; 4]; 8] = [
    [220, 38, 38, 255],  // Crimson
    [22, 163, 74, 255],  // Emerald
    [37, 99, 235, 255],  // Cobalt
    [217, 119, 6, 255],  // Amber
    [147, 51, 234, 255], // Violet
    [8, 145, 178, 255],  // Cyan
    [234, 88, 12, 255],  // Orange
    [219, 39, 119, 255], // Magenta
];

/// Crisp 5x7 bitmap glyphs for Set-of-Mark badges (`0-9`, `[`, `]`).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '[' => [
            0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110,
        ],
        ']' => [
            0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110,
        ],
        _ => [0; 7],
    }
}

fn fill_rect(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, color: Rgba<u8>) {
    let img_w = img.width() as i32;
    let img_h = img.height() as i32;
    let x0 = x.clamp(0, img_w);
    let y0 = y.clamp(0, img_h);
    let x1 = (x + w).clamp(0, img_w);
    let y1 = (y + h).clamp(0, img_h);
    for py in y0..y1 {
        for px in x0..x1 {
            img.put_pixel(px as u32, py as u32, color);
        }
    }
}

fn stroke_rect(
    img: &mut RgbaImage,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    thickness: i32,
    color: Rgba<u8>,
) {
    if w <= 0 || h <= 0 || thickness <= 0 {
        return;
    }
    fill_rect(img, x, y, w, thickness, color);
    fill_rect(img, x, y + h - thickness, w, thickness, color);
    fill_rect(img, x, y, thickness, h, color);
    fill_rect(img, x + w - thickness, y, thickness, h, color);
}

fn draw_badge(img: &mut RgbaImage, x: i32, y: i32, label: &str, bg: Rgba<u8>, scale: i32) {
    let scale = scale.max(1);
    let char_w = 5 * scale;
    let char_h = 7 * scale;
    let gap = scale;
    let pad_x = 2 * scale;
    let pad_y = 2 * scale;
    let count = label.chars().count() as i32;
    if count == 0 {
        return;
    }
    let badge_w = pad_x * 2 + count * char_w + (count - 1).max(0) * gap;
    let badge_h = pad_y * 2 + char_h;
    let bx = x.clamp(0, (img.width() as i32 - badge_w).max(0));
    let by = y.clamp(0, (img.height() as i32 - badge_h).max(0));
    fill_rect(img, bx, by, badge_w, badge_h, bg);
    let fg = Rgba([255, 255, 255, 255]);
    for (idx, ch) in label.chars().enumerate() {
        let glyph = glyph_5x7(ch);
        let gx = bx + pad_x + (idx as i32) * (char_w + gap);
        let gy = by + pad_y;
        for (row_idx, &row_bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (row_bits & (1 << (4 - col))) != 0 {
                    fill_rect(
                        img,
                        gx + col * scale,
                        gy + (row_idx as i32) * scale,
                        scale,
                        scale,
                        fg,
                    );
                }
            }
        }
    }
}

/// Draws crisp Set-of-Mark (`[1]`, `[2]`, ...) bounding boxes and numeric ID badges onto `img`
/// for every valid node in `snapshot`, scaling coordinates cleanly when `img` dimensions differ
/// from `snapshot.screen_width x snapshot.screen_height`.
pub fn annotate_set_of_mark(img: &mut RgbaImage, snapshot: &UiTreeSnapshot) -> usize {
    let img_w = img.width();
    let img_h = img.height();
    if img_w == 0 || img_h == 0 || snapshot.nodes.is_empty() {
        return 0;
    }
    let src_w = if snapshot.screen_width > 0 {
        snapshot.screen_width as f32
    } else {
        img_w as f32
    };
    let src_h = if snapshot.screen_height > 0 {
        snapshot.screen_height as f32
    } else {
        img_h as f32
    };
    let sx = img_w as f32 / src_w;
    let sy = img_h as f32 / src_h;
    let badge_scale = if img_w >= 1600 { 2 } else { 1 };
    let border = if img_w >= 1600 { 2 } else { 2 };

    let mut drawn = 0usize;
    for node in &snapshot.nodes {
        if !node.bounds.is_valid() {
            continue;
        }
        let x = (node.bounds.x * sx).round() as i32;
        let y = (node.bounds.y * sy).round() as i32;
        let w = (node.bounds.width * sx).round().max(4.0) as i32;
        let h = (node.bounds.height * sy).round().max(4.0) as i32;
        let color = Rgba(SOM_PALETTE[(node.id as usize) % SOM_PALETTE.len()]);
        stroke_rect(img, x, y, w, h, border, color);
        let badge_h = 11 * badge_scale;
        let badge_y = if y >= badge_h { y - badge_h } else { y };
        let label = format!("[{}]", node.id);
        draw_badge(img, x, badge_y, &label, color, badge_scale);
        drawn += 1;
    }
    drawn
}

/// Builds a compact, token-efficient element legend pairing Set-of-Mark IDs with roles, names,
/// values, and pixel bounding boxes.
pub fn format_element_legend(snapshot: &UiTreeSnapshot) -> String {
    let mut out = String::new();
    if !snapshot.window_title.is_empty() || !snapshot.process_name.is_empty() {
        out.push_str(&format!(
            "Window: \"{}\" ({}) {}x{}\n",
            snapshot.window_title,
            snapshot.process_name,
            snapshot.screen_width,
            snapshot.screen_height
        ));
    }
    if !snapshot.supported {
        if let Some(err) = &snapshot.error {
            out.push_str(&format!("UI Tree unavailable: {err}\n"));
        }
        return out;
    }
    if snapshot.nodes.is_empty() {
        out.push_str("(no UI elements detected)\n");
        return out;
    }
    for node in &snapshot.nodes {
        out.push_str(&format!("[{}] {}", node.id, node.role));
        if !node.name.is_empty() {
            out.push_str(&format!(" \"{}\"", node.name));
        }
        if let Some(val) = &node.value {
            out.push_str(&format!(" val=\"{val}\""));
        }
        out.push_str(&format!(
            " @({:.0},{:.0},{:.0}x{:.0})",
            node.bounds.x, node.bounds.y, node.bounds.width, node.bounds.height
        ));
        if node.focused {
            out.push_str(" [focused]");
        }
        if !node.enabled {
            out.push_str(" [disabled]");
        }
        out.push('\n');
    }
    out
}

/// Computes normalized mean absolute RGB delta (`0.0..=1.0`) between two frames (optionally scoped
/// to a crop region) using fast grid subsampling.
pub fn frame_visual_delta(
    baseline: &RgbaImage,
    current: &RgbaImage,
    region: Option<CropRegion>,
) -> f32 {
    if baseline.dimensions() != current.dimensions() {
        return 1.0;
    }
    let (w, h) = baseline.dimensions();
    if w == 0 || h == 0 {
        return 0.0;
    }
    let (x0, y0, rw, rh) = match region {
        Some(r) => match r.to_pixel_rect(w, h) {
            Ok(rect) => rect,
            Err(_) => (0, 0, w, h),
        },
        None => (0, 0, w, h),
    };
    let step_x = (rw / 96).max(1);
    let step_y = (rh / 54).max(1);
    let mut sum: u64 = 0;
    let mut samples: u64 = 0;
    let base_raw = baseline.as_raw();
    let curr_raw = current.as_raw();
    let stride = w as usize * 4;
    let mut y = y0;
    while y < y0 + rh {
        let row = y as usize * stride;
        let mut x = x0;
        while x < x0 + rw {
            let idx = row + x as usize * 4;
            let dr = base_raw[idx].abs_diff(curr_raw[idx]) as u64;
            let dg = base_raw[idx + 1].abs_diff(curr_raw[idx + 1]) as u64;
            let db = base_raw[idx + 2].abs_diff(curr_raw[idx + 2]) as u64;
            sum += dr + dg + db;
            samples += 3;
            x += step_x;
        }
        y += step_y;
    }
    if samples == 0 {
        0.0
    } else {
        (sum as f64 / (samples as f64 * 255.0)) as f32
    }
}

/// Encodes an [`RgbaImage`] as PNG bytes.
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((img.width() as usize * img.height() as usize) / 4);
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilterType::Sub);
    image::ImageEncoder::write_image(
        encoder,
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgba8,
    )
    .context("Failed to encode screenshot PNG.")?;
    Ok(out)
}

/// Encodes an [`RgbaImage`] as a standard baseline JFIF JPEG (4:4:4 YCbCr, quality ~82) in pure
/// Rust with zero extra crate dependencies.
pub fn encode_jpeg(img: &RgbaImage) -> Result<Vec<u8>> {
    ensure!(
        img.width() > 0 && img.height() > 0 && img.width() <= 65535 && img.height() <= 65535,
        "JPEG dimensions out of range."
    );
    Ok(jpeg::encode_rgba(img.as_raw(), img.width(), img.height()))
}

/// Pure-Rust RFC 4648 standard Base64 encoder (zero extra dependencies).
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }
    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Extracts a full-resolution CPU [`RgbaImage`] from a platform decoded [`VideoFrame`].
pub fn video_frame_to_rgba(frame: &VideoFrame) -> Option<RgbaImage> {
    #[cfg(target_os = "macos")]
    {
        macos_pixel_buffer_to_rgba(&frame.surface)
    }
    #[cfg(target_os = "linux")]
    {
        let width = frame.width;
        let height = frame.height;
        let bgra = frame.surface.as_bytes(0)?;
        let expected = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)?;
        if bgra.len() < expected {
            return None;
        }
        let mut rgba = bgra[..expected].to_vec();
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        RgbaImage::from_raw(width, height, rgba)
    }
    #[cfg(target_os = "windows")]
    {
        windows_texture_to_rgba(&frame.surface, frame.width, frame.height)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = frame;
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_pixel_buffer_to_rgba(surface: &screencapturekit::cv::CVPixelBuffer) -> Option<RgbaImage> {
    use core_foundation::base::TCFType;
    use core_video::pixel_buffer::{
        CVPixelBuffer, kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
        kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
    };

    const LOCK_READ_ONLY: u64 = 1;
    let raw = surface.as_ptr();
    if raw.is_null() {
        return None;
    }
    let pb = unsafe { CVPixelBuffer::wrap_under_get_rule(raw.cast()) };
    if pb.lock_base_address(LOCK_READ_ONLY) != 0 {
        return None;
    }
    let out = (|| {
        let width = u32::try_from(pb.get_width()).ok()?;
        let height = u32::try_from(pb.get_height()).ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        let fmt = pb.get_pixel_format();
        let mut rgba = vec![255u8; width as usize * height as usize * 4];
        if fmt == kCVPixelFormatType_32BGRA && !pb.is_planar() {
            let base = unsafe { pb.get_base_address() } as *const u8;
            let stride = pb.get_bytes_per_row();
            if base.is_null() || stride < width as usize * 4 {
                return None;
            }
            for y in 0..height as usize {
                let row = unsafe { base.add(y * stride) };
                for x in 0..width as usize {
                    let off = x * 4;
                    let dst = (y * width as usize + x) * 4;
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
            let y_base = unsafe { pb.get_base_address_of_plane(0) } as *const u8;
            let uv_base = unsafe { pb.get_base_address_of_plane(1) } as *const u8;
            let y_stride = pb.get_bytes_per_row_of_plane(0);
            let uv_stride = pb.get_bytes_per_row_of_plane(1);
            let uv_w = pb.get_width_of_plane(1).max(1);
            let uv_h = pb.get_height_of_plane(1).max(1);
            if y_base.is_null() || uv_base.is_null() {
                return None;
            }
            for y in 0..height as usize {
                let cy = (y / 2).min(uv_h - 1);
                let y_row = unsafe { y_base.add(y * y_stride) };
                let uv_row = unsafe { uv_base.add(cy * uv_stride) };
                for x in 0..width as usize {
                    let cx = (x / 2).min(uv_w - 1);
                    let (yv, cb, cr) = if is_10bit {
                        let y16 = unsafe {
                            u16::from_le_bytes([*y_row.add(x * 2), *y_row.add(x * 2 + 1)])
                        };
                        let u16v = unsafe {
                            u16::from_le_bytes([*uv_row.add(cx * 4), *uv_row.add(cx * 4 + 1)])
                        };
                        let v16v = unsafe {
                            u16::from_le_bytes([*uv_row.add(cx * 4 + 2), *uv_row.add(cx * 4 + 3)])
                        };
                        (
                            f32::from(y16 >> 6) / 4.0,
                            f32::from(u16v >> 6) / 4.0,
                            f32::from(v16v >> 6) / 4.0,
                        )
                    } else {
                        let y8 = unsafe { *y_row.add(x) };
                        let u8v = unsafe { *uv_row.add(cx * 2) };
                        let v8v = unsafe { *uv_row.add(cx * 2 + 1) };
                        (f32::from(y8), f32::from(u8v), f32::from(v8v))
                    };
                    let (yy, u, v) = if full_range {
                        (yv, cb - 128.0, cr - 128.0)
                    } else {
                        (
                            (yv - 16.0).max(0.0) * (255.0 / 219.0),
                            cb - 128.0,
                            cr - 128.0,
                        )
                    };
                    let (rv, gu, gv, bu) = if full_range {
                        (1.402_f32, 0.344_136_f32, 0.714_136_f32, 1.772_f32)
                    } else {
                        let s = 255.0 / 224.0;
                        (1.5748 * s, 0.1873 * s, 0.4681 * s, 1.8556 * s)
                    };
                    let dst = (y * width as usize + x) * 4;
                    rgba[dst] = (yy + rv * v).clamp(0.0, 255.0) as u8;
                    rgba[dst + 1] = (yy - gu * u - gv * v).clamp(0.0, 255.0) as u8;
                    rgba[dst + 2] = (yy + bu * u).clamp(0.0, 255.0) as u8;
                    rgba[dst + 3] = 255;
                }
            }
        } else {
            return None;
        }
        RgbaImage::from_raw(width, height, rgba)
    })();
    pb.unlock_base_address(LOCK_READ_ONLY);
    out
}

#[cfg(target_os = "windows")]
fn windows_texture_to_rgba(
    texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Option<RgbaImage> {
    use windows::Win32::Graphics::{
        Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_STAGING, ID3D11Texture2D,
        },
        Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    };

    if width == 0 || height == 0 {
        return None;
    }
    let device = unsafe { texture.GetDevice().ok()? };
    let context = unsafe { device.GetImmediateContext().ok()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return None;
    }
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }.ok()?;
    let staging = staging?;
    unsafe { context.CopyResource(&staging, texture) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.ok()?;
    let w = width.min(desc.Width) as usize;
    let h = height.min(desc.Height) as usize;
    let row_pitch = mapped.RowPitch as usize;
    let src = mapped.pData as *const u8;
    let out = if src.is_null() || row_pitch < w * 4 {
        None
    } else {
        let mut rgba = vec![255u8; w * h * 4];
        for y in 0..h {
            let row = unsafe { src.add(y * row_pitch) };
            for x in 0..w {
                let off = x * 4;
                let dst = (y * w + x) * 4;
                unsafe {
                    rgba[dst] = *row.add(off + 2);
                    rgba[dst + 1] = *row.add(off + 1);
                    rgba[dst + 2] = *row.add(off);
                    rgba[dst + 3] = 255;
                }
            }
        }
        RgbaImage::from_raw(w as u32, h as u32, rgba)
    };
    unsafe { context.Unmap(&staging, 0) };
    out
}

/// Minimal pure-Rust baseline JFIF JPEG encoder (YCbCr 4:4:4, 8x8 DCT, Annex K tables).
mod jpeg {
    const ZIGZAG: [usize; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
        20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
        58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
    ];

    // Quality ~80 quantization tables (zig-zag order).
    const Y_QUANT: [u8; 64] = [
        6, 4, 4, 6, 10, 16, 20, 24, 5, 5, 6, 8, 10, 23, 24, 22, 6, 5, 6, 10, 16, 23, 28, 22, 6, 7,
        9, 12, 20, 35, 32, 25, 7, 9, 15, 22, 27, 44, 41, 31, 10, 14, 22, 26, 32, 42, 45, 37, 20,
        26, 31, 35, 41, 48, 48, 40, 29, 37, 38, 39, 45, 40, 41, 40,
    ];

    const C_QUANT: [u8; 64] = [
        7, 7, 10, 19, 40, 40, 40, 40, 7, 8, 10, 26, 40, 40, 40, 40, 10, 10, 22, 40, 40, 40, 40, 40,
        19, 26, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40,
        40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40,
    ];

    const STD_DC_LUM_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
    const STD_DC_LUM_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const STD_DC_CHR_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
    const STD_DC_CHR_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const STD_AC_LUM_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
    const STD_AC_LUM_VALS: [u8; 162] = [
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61,
        0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52,
        0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25,
        0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45,
        0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64,
        0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83,
        0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
        0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6,
        0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3,
        0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8,
        0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ];
    const STD_AC_CHR_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
    const STD_AC_CHR_VALS: [u8; 162] = [
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61,
        0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33,
        0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18,
        0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44,
        0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63,
        0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a,
        0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97,
        0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4,
        0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
        0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7,
        0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ];

    struct HuffTable {
        codes: [u16; 256],
        lens: [u8; 256],
    }

    impl HuffTable {
        fn build(bits: &[u8; 16], vals: &[u8]) -> Self {
            let mut codes = [0u16; 256];
            let mut lens = [0u8; 256];
            let mut code: u16 = 0;
            let mut idx = 0usize;
            for (len_idx, &count) in bits.iter().enumerate() {
                let len = (len_idx + 1) as u8;
                for _ in 0..count {
                    let sym = vals[idx] as usize;
                    codes[sym] = code;
                    lens[sym] = len;
                    code = code.wrapping_add(1);
                    idx += 1;
                }
                code <<= 1;
            }
            Self { codes, lens }
        }
    }

    struct BitWriter<'a> {
        out: &'a mut Vec<u8>,
        buf: u32,
        bits: u8,
    }

    impl<'a> BitWriter<'a> {
        fn new(out: &'a mut Vec<u8>) -> Self {
            Self {
                out,
                buf: 0,
                bits: 0,
            }
        }

        fn write_bits(&mut self, val: u16, count: u8) {
            if count == 0 {
                return;
            }
            self.buf = (self.buf << count) | u32::from(val & ((1u32 << count) - 1) as u16);
            self.bits += count;
            while self.bits >= 8 {
                self.bits -= 8;
                let byte = ((self.buf >> self.bits) & 0xFF) as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0x00);
                }
            }
        }

        fn flush(&mut self) {
            if self.bits > 0 {
                let pad = 8 - self.bits;
                self.write_bits((1u16 << pad) - 1, pad);
            }
        }
    }

    fn fdct_8x8(block: &mut [f32; 64]) {
        const PI: f32 = std::f32::consts::PI;
        let mut tmp = [0.0f32; 64];
        for row in 0..8 {
            for u in 0..8 {
                let cu = if u == 0 { 0.353_553_38 } else { 0.5 };
                let mut sum = 0.0f32;
                for x in 0..8 {
                    let angle = ((2 * x + 1) as f32 * u as f32 * PI) / 16.0;
                    sum += block[row * 8 + x] * angle.cos();
                }
                tmp[row * 8 + u] = cu * sum;
            }
        }
        for col in 0..8 {
            for v in 0..8 {
                let cv = if v == 0 { 0.353_553_38 } else { 0.5 };
                let mut sum = 0.0f32;
                for y in 0..8 {
                    let angle = ((2 * y + 1) as f32 * v as f32 * PI) / 16.0;
                    sum += tmp[y * 8 + col] * angle.cos();
                }
                block[v * 8 + col] = cv * sum;
            }
        }
    }

    fn magnitude_bits(val: i32) -> (u8, u16) {
        if val == 0 {
            return (0, 0);
        }
        let abs = val.unsigned_abs();
        let bits = (32 - abs.leading_zeros()) as u8;
        let encoded = if val > 0 {
            val as u16
        } else {
            ((val - 1) & ((1 << bits) - 1)) as u16
        };
        (bits, encoded)
    }

    fn encode_block(
        bw: &mut BitWriter<'_>,
        block: &mut [f32; 64],
        quant: &[u8; 64],
        prev_dc: &mut i32,
        dc_ht: &HuffTable,
        ac_ht: &HuffTable,
    ) {
        fdct_8x8(block);
        let mut zz = [0i32; 64];
        for (i, &pos) in ZIGZAG.iter().enumerate() {
            zz[i] = (block[pos] / f32::from(quant[pos])).round() as i32;
        }
        let dc_diff = zz[0] - *prev_dc;
        *prev_dc = zz[0];
        let (dc_cat, dc_bits) = magnitude_bits(dc_diff);
        bw.write_bits(dc_ht.codes[dc_cat as usize], dc_ht.lens[dc_cat as usize]);
        bw.write_bits(dc_bits, dc_cat);

        let mut last_nz = 63usize;
        while last_nz > 0 && zz[last_nz] == 0 {
            last_nz -= 1;
        }
        let mut i = 1usize;
        while i <= last_nz {
            let mut zeros = 0usize;
            while i <= last_nz && zz[i] == 0 {
                zeros += 1;
                i += 1;
            }
            while zeros >= 16 {
                bw.write_bits(ac_ht.codes[0xF0], ac_ht.lens[0xF0]);
                zeros -= 16;
            }
            let (cat, bits) = magnitude_bits(zz[i]);
            let sym = ((zeros as u8) << 4) | cat;
            bw.write_bits(ac_ht.codes[sym as usize], ac_ht.lens[sym as usize]);
            bw.write_bits(bits, cat);
            i += 1;
        }
        if last_nz < 63 {
            bw.write_bits(ac_ht.codes[0x00], ac_ht.lens[0x00]);
        }
    }

    fn write_dqt(out: &mut Vec<u8>, table_id: u8, quant: &[u8; 64]) {
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, table_id]);
        for &pos in &ZIGZAG {
            out.push(quant[pos]);
        }
    }

    fn write_dht(out: &mut Vec<u8>, class_id: u8, bits: &[u8; 16], vals: &[u8]) {
        let len = (2 + 1 + 16 + vals.len()) as u16;
        out.extend_from_slice(&[0xFF, 0xC4]);
        out.extend_from_slice(&len.to_be_bytes());
        out.push(class_id);
        out.extend_from_slice(bits);
        out.extend_from_slice(vals);
    }

    pub fn encode_rgba(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((width as usize * height as usize) / 4 + 1024);
        // SOI + APP0 JFIF
        out.extend_from_slice(&[
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00,
            0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        ]);
        write_dqt(&mut out, 0, &Y_QUANT);
        write_dqt(&mut out, 1, &C_QUANT);
        // SOF0 (Baseline DCT, 3 components, 4:4:4)
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 17, 8]);
        out.extend_from_slice(&(height as u16).to_be_bytes());
        out.extend_from_slice(&(width as u16).to_be_bytes());
        out.extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
        write_dht(&mut out, 0x00, &STD_DC_LUM_BITS, &STD_DC_LUM_VALS);
        write_dht(&mut out, 0x10, &STD_AC_LUM_BITS, &STD_AC_LUM_VALS);
        write_dht(&mut out, 0x01, &STD_DC_CHR_BITS, &STD_DC_CHR_VALS);
        write_dht(&mut out, 0x11, &STD_AC_CHR_BITS, &STD_AC_CHR_VALS);
        // SOS
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

        let dc_lum = HuffTable::build(&STD_DC_LUM_BITS, &STD_DC_LUM_VALS);
        let ac_lum = HuffTable::build(&STD_AC_LUM_BITS, &STD_AC_LUM_VALS);
        let dc_chr = HuffTable::build(&STD_DC_CHR_BITS, &STD_DC_CHR_VALS);
        let ac_chr = HuffTable::build(&STD_AC_CHR_BITS, &STD_AC_CHR_VALS);

        let mut bw = BitWriter::new(&mut out);
        let mut prev_y = 0i32;
        let mut prev_cb = 0i32;
        let mut prev_cr = 0i32;
        let w = width as usize;
        let h = height as usize;

        for by in (0..h).step_by(8) {
            for bx in (0..w).step_by(8) {
                let mut yb = [0.0f32; 64];
                let mut cbb = [0.0f32; 64];
                let mut crb = [0.0f32; 64];
                for dy in 0..8 {
                    let sy = (by + dy).min(h - 1);
                    for dx in 0..8 {
                        let sx = (bx + dx).min(w - 1);
                        let off = (sy * w + sx) * 4;
                        let r = f32::from(rgba[off]);
                        let g = f32::from(rgba[off + 1]);
                        let b = f32::from(rgba[off + 2]);
                        let idx = dy * 8 + dx;
                        yb[idx] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                        cbb[idx] = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
                        crb[idx] = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
                    }
                }
                encode_block(&mut bw, &mut yb, &Y_QUANT, &mut prev_y, &dc_lum, &ac_lum);
                encode_block(&mut bw, &mut cbb, &C_QUANT, &mut prev_cb, &dc_chr, &ac_chr);
                encode_block(&mut bw, &mut crb, &C_QUANT, &mut prev_cr, &dc_chr, &ac_chr);
            }
        }
        bw.flush();
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }
}

#[cfg(test)]
mod tests {
    use remoters_core::{UiNode, UiRect};

    use super::*;

    #[test]
    fn set_of_mark_annotation_draws_boxes_and_badges() {
        let mut img = RgbaImage::from_pixel(320, 180, Rgba([240, 240, 240, 255]));
        let snapshot = UiTreeSnapshot {
            window_title: "Demo".into(),
            process_name: "DemoApp".into(),
            screen_width: 640,
            screen_height: 360,
            supported: true,
            error: None,
            nodes: vec![
                UiNode {
                    id: 1,
                    role: "button".into(),
                    name: "Save".into(),
                    value: None,
                    bounds: UiRect {
                        x: 40.0,
                        y: 60.0,
                        width: 120.0,
                        height: 48.0,
                    },
                    enabled: true,
                    focused: false,
                    interactive: true,
                },
                UiNode {
                    id: 2,
                    role: "text_field".into(),
                    name: "Query".into(),
                    value: Some("rust".into()),
                    bounds: UiRect {
                        x: 200.0,
                        y: 60.0,
                        width: 240.0,
                        height: 40.0,
                    },
                    enabled: true,
                    focused: true,
                    interactive: true,
                },
            ],
        };
        let drawn = annotate_set_of_mark(&mut img, &snapshot);
        assert_eq!(drawn, 2);
        // Box 1 scaled 0.5x -> top-left at (20, 30) should be colored with SOM_PALETTE[1].
        assert_eq!(*img.get_pixel(20, 30), Rgba(SOM_PALETTE[1]));
        // Badge sits above (20, 30) so (22, 22) should no longer be plain background.
        assert_ne!(*img.get_pixel(22, 22), Rgba([240, 240, 240, 255]));

        let legend = format_element_legend(&snapshot);
        assert!(legend.contains("[1] button \"Save\""));
        assert!(legend.contains("[2] text_field \"Query\" val=\"rust\""));
        assert!(legend.contains("[focused]"));

        let png = encode_png(&img).expect("encode png");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let jpeg = encode_jpeg(&img).expect("encode jpeg");
        assert!(jpeg.starts_with(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(jpeg.ends_with(&[0xFF, 0xD9]));
    }

    #[test]
    fn visual_delta_and_base64_work_accurately() {
        let a = RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 255]));
        let mut b = a.clone();
        assert_eq!(frame_visual_delta(&a, &b, None), 0.0);

        fill_rect(&mut b, 0, 0, 64, 64, Rgba([255, 255, 255, 255]));
        assert!((frame_visual_delta(&a, &b, None) - 1.0).abs() < 1e-4);

        let mut c = a.clone();
        fill_rect(&mut c, 0, 0, 32, 64, Rgba([255, 255, 255, 255]));
        let left_delta = frame_visual_delta(
            &a,
            &c,
            Some(CropRegion {
                x: 0.0,
                y: 0.0,
                width: 0.5,
                height: 1.0,
            }),
        );
        let right_delta = frame_visual_delta(
            &a,
            &c,
            Some(CropRegion {
                x: 0.5,
                y: 0.0,
                width: 0.5,
                height: 1.0,
            }),
        );
        assert!(left_delta > 0.95);
        assert!(right_delta < 0.05);

        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"Hello!"), "SGVsbG8h");
    }
}
