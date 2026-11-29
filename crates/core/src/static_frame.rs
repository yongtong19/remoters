//! Pure-Rust lossless QOI RGB codec, adaptive LZ4 second-stage compression, and dirty-rect
//! patch protocol for static full-color 4:4:4 desktop overlays over 4:2:0 hardware video
//! streams.
//!
//! Zero C/native dependencies: implements the official QOI specification (`qoif` header,
//! 64-entry running pixel hash table, `RUN` / `INDEX` / `DIFF` / `LUMA` / `RGB` / `RGBA`
//! chunks, and 8-byte end marker) together with bounded binary wire framing for
//! [`StaticFramePatch`] and [`StaticFrameBatch`] using pure-Rust `lz4_flex` block compression
//! with ZFS-style incompressible bypass.

use anyhow::{Result, bail, ensure};

const QOI_MAGIC: &[u8; 4] = b"qoif";
const QOI_HEADER_SIZE: usize = 14;
const QOI_END_MARKER: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];
const MIN_QOI_BYTES: usize = QOI_HEADER_SIZE + QOI_END_MARKER.len();
const QOI_OP_INDEX: u8 = 0x00;
const QOI_OP_DIFF: u8 = 0x40;
const QOI_OP_LUMA: u8 = 0x80;
const QOI_OP_RUN: u8 = 0xC0;
const QOI_OP_RGB: u8 = 0xFE;
const QOI_OP_RGBA: u8 = 0xFF;
const QOI_MASK_2: u8 = 0xC0;

/// Legacy wire format version 1 (uncompressed raw QOI payloads, 12-byte patch headers).
const STATIC_FRAME_WIRE_VERSION_V1: u8 = 1;
/// Wire format version for [`StaticFrameBatch`] serialization (adaptive per-patch QOI / QOI+LZ4).
pub const STATIC_FRAME_WIRE_VERSION: u8 = 2;
/// Patch wire codec: raw QOI payload without second-stage compression.
pub const STATIC_FRAME_PAYLOAD_RAW: u8 = 0;
/// Patch wire codec: LZ4-block compressed QOI payload prefixed with big-endian `u32` uncompressed length.
pub const STATIC_FRAME_PAYLOAD_LZ4: u8 = 1;
/// Default tile edge length (pixels) for dirty-rect hashing and extraction.
pub const STATIC_TILE_SIZE: u16 = 64;
/// Maximum allowed frame dimension on either axis (covers up to 8K UHD).
pub const MAX_STATIC_DIMENSION: u16 = 8192;
/// Maximum decoded pixel count accepted by the QOI decoder (8K UHD = 33.18M pixels).
pub const MAX_STATIC_PIXELS: usize = 7680 * 4320;
/// Maximum number of dirty-rect patches permitted in a single [`StaticFrameBatch`].
pub const MAX_STATIC_PATCHES: usize = 4096;
/// Maximum serialized byte size of a [`StaticFrameBatch`] (8 MiB).
pub const MAX_STATIC_FRAME_BYTES: usize = 8 * 1024 * 1024;

const BATCH_HEADER_BYTES: usize = 15;
const PATCH_HEADER_BYTES_V1: usize = 12;
const PATCH_HEADER_BYTES_V2: usize = 13;
const LZ4_LEN_PREFIX_BYTES: usize = 4;

/// Strict mathematical upper bound on a valid QOI stream for `width x height` pixels
/// (`header + 5 bytes/pixel worst-case QOI_OP_RGBA + end marker`), clamped to
/// [`MAX_STATIC_FRAME_BYTES`].
#[inline]
fn max_qoi_bytes_for_dimensions(width: u16, height: u16) -> usize {
    let pixels = usize::from(width).saturating_mul(usize::from(height));
    MIN_QOI_BYTES
        .saturating_add(pixels.saturating_mul(5))
        .min(MAX_STATIC_FRAME_BYTES)
}

/// Pixel channel ordering for raw 4-byte input buffers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PixelOrder {
    /// Red, Green, Blue, Alpha (`[R, G, B, A]`).
    Rgba,
    /// Blue, Green, Red, Alpha (`[B, G, R, A]`).
    Bgra,
}

/// Decoded QOI image metadata + raw pixels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedQoi {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub colorspace: u8,
    pub pixels: Vec<u8>,
}

#[inline]
fn qoi_hash(px: [u8; 4]) -> usize {
    (usize::from(px[0]) * 3
        + usize::from(px[1]) * 5
        + usize::from(px[2]) * 7
        + usize::from(px[3]) * 11)
        & 63
}

/// Core QOI encoder iterating over an exact-size sequence of `[R, G, B, A]` pixels.
fn encode_qoi_pixels<I>(width: u32, height: u32, channels: u8, pixels: I) -> Result<Vec<u8>>
where
    I: Iterator<Item = [u8; 4]>,
{
    ensure!(
        width >= 1
            && height >= 1
            && width <= u32::from(MAX_STATIC_DIMENSION)
            && height <= u32::from(MAX_STATIC_DIMENSION),
        "QOI dimensions {width}x{height} out of supported range."
    );
    ensure!(
        channels == 3 || channels == 4,
        "QOI channels must be 3 (RGB) or 4 (RGBA), got {channels}."
    );
    let pixel_count = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .filter(|&n| n <= MAX_STATIC_PIXELS)
        .ok_or_else(|| anyhow::anyhow!("QOI pixel count exceeds maximum limit."))?;

    let mut out =
        Vec::with_capacity(QOI_HEADER_SIZE + QOI_END_MARKER.len() + (pixel_count / 2).max(64));
    out.extend_from_slice(QOI_MAGIC);
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.push(channels);
    out.push(0); // sRGB with linear alpha

    let mut index = [[0u8; 4]; 64];
    let mut prev = [0u8, 0u8, 0u8, 255u8];
    let mut run: u8 = 0;
    let mut encoded_count = 0usize;

    for px in pixels {
        encoded_count += 1;
        if px == prev {
            run += 1;
            if run == 62 {
                out.push(QOI_OP_RUN | (run - 1));
                run = 0;
            }
        } else {
            if run > 0 {
                out.push(QOI_OP_RUN | (run - 1));
                run = 0;
            }
            let hash_idx = qoi_hash(px);
            if index[hash_idx] == px {
                out.push(QOI_OP_INDEX | (hash_idx as u8));
            } else {
                index[hash_idx] = px;
                if px[3] == prev[3] {
                    let vr = px[0].wrapping_sub(prev[0]) as i8;
                    let vg = px[1].wrapping_sub(prev[1]) as i8;
                    let vb = px[2].wrapping_sub(prev[2]) as i8;
                    let vg_r = vr.wrapping_sub(vg);
                    let vg_b = vb.wrapping_sub(vg);
                    if (-2..=1).contains(&vr) && (-2..=1).contains(&vg) && (-2..=1).contains(&vb) {
                        out.push(
                            QOI_OP_DIFF
                                | (((vr + 2) as u8) << 4)
                                | (((vg + 2) as u8) << 2)
                                | ((vb + 2) as u8),
                        );
                    } else if (-32..=31).contains(&vg)
                        && (-8..=7).contains(&vg_r)
                        && (-8..=7).contains(&vg_b)
                    {
                        out.push(QOI_OP_LUMA | ((vg + 32) as u8));
                        out.push((((vg_r + 8) as u8) << 4) | ((vg_b + 8) as u8));
                    } else {
                        out.push(QOI_OP_RGB);
                        out.push(px[0]);
                        out.push(px[1]);
                        out.push(px[2]);
                    }
                } else {
                    out.push(QOI_OP_RGBA);
                    out.extend_from_slice(&px);
                }
            }
            prev = px;
        }
    }

    ensure!(
        encoded_count == pixel_count,
        "QOI encoder received {encoded_count} pixels, expected {pixel_count}."
    );
    if run > 0 {
        out.push(QOI_OP_RUN | (run - 1));
    }
    out.extend_from_slice(&QOI_END_MARKER);
    Ok(out)
}

/// Encodes packed 24-bit RGB pixels (`width * height * 3` bytes) into a spec-compliant
/// 3-channel QOI stream.
pub fn encode_qoi_rgb(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| anyhow::anyhow!("RGB buffer size overflow."))?;
    ensure!(
        rgb.len() == expected,
        "RGB buffer length ({}) does not match {}x{}x3 ({expected}).",
        rgb.len(),
        width,
        height
    );
    encode_qoi_pixels(
        width,
        height,
        3,
        rgb.chunks_exact(3).map(|c| [c[0], c[1], c[2], 255]),
    )
}

/// Encodes packed 32-bit RGBA pixels (`width * height * 4` bytes) into a spec-compliant
/// 4-channel QOI stream.
pub fn encode_qoi_rgba(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("RGBA buffer size overflow."))?;
    ensure!(
        rgba.len() == expected,
        "RGBA buffer length ({}) does not match {}x{}x4 ({expected}).",
        rgba.len(),
        width,
        height
    );
    encode_qoi_pixels(
        width,
        height,
        4,
        rgba.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]),
    )
}

/// Encodes a rectangular sub-region `(x, y, rect_w, rect_h)` from a 4-byte-per-pixel
/// (`RGBA` or `BGRA`) framebuffer directly to 3-channel QOI RGB24 without allocating an
/// intermediate cropped RGB buffer.
#[allow(clippy::too_many_arguments)]
pub fn encode_qoi_rgb_rect(
    frame_pixels: &[u8],
    frame_width: u16,
    frame_height: u16,
    order: PixelOrder,
    x: u16,
    y: u16,
    rect_w: u16,
    rect_h: u16,
) -> Result<Vec<u8>> {
    ensure!(
        frame_width >= 1
            && frame_height >= 1
            && frame_width <= MAX_STATIC_DIMENSION
            && frame_height <= MAX_STATIC_DIMENSION,
        "Frame dimensions {}x{} out of range.",
        frame_width,
        frame_height
    );
    ensure!(
        rect_w >= 1 && rect_h >= 1,
        "Patch dimensions {}x{} must be non-zero.",
        rect_w,
        rect_h
    );
    ensure!(
        u32::from(x) + u32::from(rect_w) <= u32::from(frame_width)
            && u32::from(y) + u32::from(rect_h) <= u32::from(frame_height),
        "Patch ({x},{y} {rect_w}x{rect_h}) exceeds frame bounds ({frame_width}x{frame_height})."
    );
    let stride = usize::from(frame_width) * 4;
    let needed = stride * usize::from(frame_height);
    ensure!(
        frame_pixels.len() >= needed,
        "Framebuffer length ({}) is smaller than {}x{}x4 ({needed}).",
        frame_pixels.len(),
        frame_width,
        frame_height
    );

    let x0 = usize::from(x);
    let y0 = usize::from(y);
    let rw = usize::from(rect_w);
    let rh = usize::from(rect_h);
    let iter = (y0..y0 + rh).flat_map(move |row| {
        let row_start = row * stride + x0 * 4;
        let slice = &frame_pixels[row_start..row_start + rw * 4];
        slice.chunks_exact(4).map(move |c| match order {
            PixelOrder::Rgba => [c[0], c[1], c[2], 255],
            PixelOrder::Bgra => [c[2], c[1], c[0], 255],
        })
    });
    encode_qoi_pixels(u32::from(rect_w), u32::from(rect_h), 3, iter)
}

/// Parses and validates a QOI header, returning `(width, height, channels, colorspace, pixel_count)`.
fn parse_qoi_header(data: &[u8]) -> Result<(u32, u32, u8, u8, usize)> {
    ensure!(
        data.len() >= QOI_HEADER_SIZE + QOI_END_MARKER.len(),
        "QOI data is too short ({} bytes).",
        data.len()
    );
    ensure!(
        data.len() <= MAX_STATIC_FRAME_BYTES,
        "QOI payload ({} bytes) exceeds maximum ({MAX_STATIC_FRAME_BYTES} bytes).",
        data.len()
    );
    ensure!(&data[..4] == QOI_MAGIC, "Invalid QOI magic header.");
    ensure!(
        data[data.len() - QOI_END_MARKER.len()..] == QOI_END_MARKER,
        "Missing or invalid QOI 8-byte end marker."
    );
    let width = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let height = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    let channels = data[12];
    let colorspace = data[13];
    ensure!(
        width >= 1
            && height >= 1
            && width <= u32::from(MAX_STATIC_DIMENSION)
            && height <= u32::from(MAX_STATIC_DIMENSION),
        "QOI dimensions {width}x{height} out of supported bounds."
    );
    ensure!(
        channels == 3 || channels == 4,
        "Unsupported QOI channel count: {channels}."
    );
    ensure!(
        colorspace <= 1,
        "Unsupported QOI colorspace value: {colorspace}."
    );
    let pixel_count = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .filter(|&n| n <= MAX_STATIC_PIXELS)
        .ok_or_else(|| anyhow::anyhow!("QOI pixel count exceeds maximum allowed pixels."))?;
    Ok((width, height, channels, colorspace, pixel_count))
}

/// Streams decoded `[R, G, B, A]` pixels from a validated QOI payload into `emit`.
fn decode_qoi_streaming<F>(data: &[u8], mut emit: F) -> Result<(u32, u32, u8, u8)>
where
    F: FnMut(usize, [u8; 4]),
{
    let (width, height, channels, colorspace, pixel_count) = parse_qoi_header(data)?;
    let chunks_end = data.len() - QOI_END_MARKER.len();
    let mut pos = QOI_HEADER_SIZE;
    let mut index = [[0u8; 4]; 64];
    let mut px = [0u8, 0u8, 0u8, 255u8];
    let mut written = 0usize;

    while written < pixel_count {
        ensure!(pos < chunks_end, "Truncated QOI chunk stream.");
        let b1 = data[pos];
        pos += 1;

        if b1 == QOI_OP_RGB {
            ensure!(pos + 3 <= chunks_end, "Truncated QOI_OP_RGB chunk.");
            px[0] = data[pos];
            px[1] = data[pos + 1];
            px[2] = data[pos + 2];
            pos += 3;
            index[qoi_hash(px)] = px;
            emit(written, px);
            written += 1;
        } else if b1 == QOI_OP_RGBA {
            ensure!(pos + 4 <= chunks_end, "Truncated QOI_OP_RGBA chunk.");
            px[0] = data[pos];
            px[1] = data[pos + 1];
            px[2] = data[pos + 2];
            px[3] = data[pos + 3];
            pos += 4;
            index[qoi_hash(px)] = px;
            emit(written, px);
            written += 1;
        } else {
            match b1 & QOI_MASK_2 {
                QOI_OP_INDEX => {
                    px = index[usize::from(b1 & 0x3F)];
                    emit(written, px);
                    written += 1;
                }
                QOI_OP_DIFF => {
                    px[0] = px[0].wrapping_add(((b1 >> 4) & 0x03).wrapping_sub(2));
                    px[1] = px[1].wrapping_add(((b1 >> 2) & 0x03).wrapping_sub(2));
                    px[2] = px[2].wrapping_add((b1 & 0x03).wrapping_sub(2));
                    index[qoi_hash(px)] = px;
                    emit(written, px);
                    written += 1;
                }
                QOI_OP_LUMA => {
                    ensure!(pos < chunks_end, "Truncated QOI_OP_LUMA chunk.");
                    let b2 = data[pos];
                    pos += 1;
                    let vg = (b1 & 0x3F).wrapping_sub(32);
                    px[0] = px[0].wrapping_add(vg.wrapping_sub(8).wrapping_add((b2 >> 4) & 0x0F));
                    px[1] = px[1].wrapping_add(vg);
                    px[2] = px[2].wrapping_add(vg.wrapping_sub(8).wrapping_add(b2 & 0x0F));
                    index[qoi_hash(px)] = px;
                    emit(written, px);
                    written += 1;
                }
                QOI_OP_RUN => {
                    let count = usize::from(b1 & 0x3F) + 1;
                    ensure!(
                        written + count <= pixel_count,
                        "QOI run length ({count}) overflows pixel buffer."
                    );
                    for _ in 0..count {
                        emit(written, px);
                        written += 1;
                    }
                }
                _ => unreachable!(),
            }
        }
    }

    ensure!(
        pos == chunks_end,
        "QOI stream has {} unexpected trailing bytes before end marker.",
        chunks_end.saturating_sub(pos)
    );
    Ok((width, height, channels, colorspace))
}

/// Decodes a QOI payload into packed 24-bit RGB bytes (`width * height * 3`).
pub fn decode_qoi_rgb(data: &[u8]) -> Result<DecodedQoi> {
    let (width, height, channels, colorspace, pixel_count) = parse_qoi_header(data)?;
    let mut pixels = vec![0u8; pixel_count * 3];
    decode_qoi_streaming(data, |idx, px| {
        let base = idx * 3;
        pixels[base] = px[0];
        pixels[base + 1] = px[1];
        pixels[base + 2] = px[2];
    })?;
    Ok(DecodedQoi {
        width,
        height,
        channels,
        colorspace,
        pixels,
    })
}

/// Decodes a QOI payload into packed 32-bit RGBA bytes (`width * height * 4`).
pub fn decode_qoi_rgba(data: &[u8]) -> Result<DecodedQoi> {
    let (width, height, channels, colorspace, pixel_count) = parse_qoi_header(data)?;
    let mut pixels = vec![0u8; pixel_count * 4];
    decode_qoi_streaming(data, |idx, px| {
        let base = idx * 4;
        pixels[base..base + 4].copy_from_slice(&px);
    })?;
    Ok(DecodedQoi {
        width,
        height,
        channels,
        colorspace,
        pixels,
    })
}

/// Decodes a QOI patch directly into a target 4-byte-per-pixel (`RGBA` or `BGRA`) canvas at
/// `(x, y)` without an intermediate full-patch allocation.
#[allow(clippy::too_many_arguments)]
pub fn decode_qoi_into_rect(
    qoi_data: &[u8],
    dst_pixels: &mut [u8],
    frame_width: u16,
    frame_height: u16,
    order: PixelOrder,
    x: u16,
    y: u16,
    expected_w: u16,
    expected_h: u16,
) -> Result<()> {
    ensure!(
        u32::from(x) + u32::from(expected_w) <= u32::from(frame_width)
            && u32::from(y) + u32::from(expected_h) <= u32::from(frame_height),
        "Patch ({x},{y} {expected_w}x{expected_h}) exceeds frame bounds ({frame_width}x{frame_height})."
    );
    let stride = usize::from(frame_width) * 4;
    let needed = stride * usize::from(frame_height);
    ensure!(
        dst_pixels.len() >= needed,
        "Destination buffer length ({}) is smaller than {}x{}x4 ({needed}).",
        dst_pixels.len(),
        frame_width,
        frame_height
    );
    let (qoi_w, qoi_h, _, _, _) = parse_qoi_header(qoi_data)?;
    ensure!(
        qoi_w == u32::from(expected_w) && qoi_h == u32::from(expected_h),
        "QOI patch dimensions ({qoi_w}x{qoi_h}) do not match patch metadata ({expected_w}x{expected_h})."
    );

    let x0 = usize::from(x);
    let y0 = usize::from(y);
    let pw = usize::from(expected_w);
    decode_qoi_streaming(qoi_data, |idx, px| {
        let py = idx / pw;
        let px_x = idx - py * pw;
        let dst = (y0 + py) * stride + (x0 + px_x) * 4;
        match order {
            PixelOrder::Rgba => {
                dst_pixels[dst] = px[0];
                dst_pixels[dst + 1] = px[1];
                dst_pixels[dst + 2] = px[2];
                dst_pixels[dst + 3] = 255;
            }
            PixelOrder::Bgra => {
                dst_pixels[dst] = px[2];
                dst_pixels[dst + 1] = px[1];
                dst_pixels[dst + 2] = px[0];
                dst_pixels[dst + 3] = 255;
            }
        }
    })?;
    Ok(())
}

/// One lossless QOI RGB dirty-rectangle patch belonging to a settled static frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StaticFramePatch {
    pub frame_width: u16,
    pub frame_height: u16,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub qoi_rgb: Vec<u8>,
}

impl StaticFramePatch {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.frame_width >= 1
                && self.frame_height >= 1
                && self.frame_width <= MAX_STATIC_DIMENSION
                && self.frame_height <= MAX_STATIC_DIMENSION,
            "Static frame dimensions {}x{} out of range.",
            self.frame_width,
            self.frame_height
        );
        ensure!(
            self.width >= 1 && self.height >= 1,
            "Static patch dimensions {}x{} must be non-zero.",
            self.width,
            self.height
        );
        let right = u32::from(self.x) + u32::from(self.width);
        let bottom = u32::from(self.y) + u32::from(self.height);
        ensure!(
            right <= u32::from(self.frame_width) && bottom <= u32::from(self.frame_height),
            "Static patch ({},{} {}x{}) exceeds frame bounds ({}x{}).",
            self.x,
            self.y,
            self.width,
            self.height,
            self.frame_width,
            self.frame_height
        );
        let max_qoi_bytes = max_qoi_bytes_for_dimensions(self.width, self.height);
        ensure!(
            self.qoi_rgb.len() >= MIN_QOI_BYTES && self.qoi_rgb.len() <= max_qoi_bytes,
            "Static patch QOI payload size ({}) out of range ({MIN_QOI_BYTES}..={max_qoi_bytes}).",
            self.qoi_rgb.len()
        );
        Ok(())
    }
}

/// A generation-tagged batch of lossless QOI RGB dirty-rect patches for a settled desktop frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StaticFrameBatch {
    pub generation: u64,
    pub frame_width: u16,
    pub frame_height: u16,
    pub patches: Vec<StaticFramePatch>,
}

impl StaticFrameBatch {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.frame_width >= 1
                && self.frame_height >= 1
                && self.frame_width <= MAX_STATIC_DIMENSION
                && self.frame_height <= MAX_STATIC_DIMENSION,
            "Static batch dimensions {}x{} out of range.",
            self.frame_width,
            self.frame_height
        );
        let frame_pixels = u64::from(self.frame_width) * u64::from(self.frame_height);
        ensure!(
            frame_pixels <= MAX_STATIC_PIXELS as u64,
            "Static batch pixel count ({frame_pixels}) exceeds limit."
        );
        ensure!(
            !self.patches.is_empty() && self.patches.len() <= MAX_STATIC_PATCHES,
            "Static batch patch count ({}) must be in 1..={MAX_STATIC_PATCHES}.",
            self.patches.len()
        );
        let mut wire_bytes = BATCH_HEADER_BYTES;
        let mut total_patch_pixels = 0u64;
        for patch in &self.patches {
            ensure!(
                patch.frame_width == self.frame_width && patch.frame_height == self.frame_height,
                "Static patch frame size ({}x{}) does not match batch ({}x{}).",
                patch.frame_width,
                patch.frame_height,
                self.frame_width,
                self.frame_height
            );
            patch.validate()?;
            wire_bytes = wire_bytes
                .checked_add(PATCH_HEADER_BYTES_V2)
                .and_then(|n| n.checked_add(patch.qoi_rgb.len()))
                .ok_or_else(|| anyhow::anyhow!("Static batch wire size overflow."))?;
            ensure!(
                wire_bytes <= MAX_STATIC_FRAME_BYTES,
                "Static batch wire size ({wire_bytes}) exceeds {MAX_STATIC_FRAME_BYTES} bytes."
            );
            total_patch_pixels =
                total_patch_pixels.saturating_add(u64::from(patch.width) * u64::from(patch.height));
        }
        ensure!(
            total_patch_pixels <= frame_pixels.saturating_mul(2),
            "Static batch cumulative patch area exceeds allowed frame coverage."
        );
        Ok(())
    }

    /// Serializes this batch into a compact big-endian binary wire frame with adaptive
    /// per-patch LZ4 second-stage compression.
    ///
    /// For each QOI patch, LZ4 block compression is applied only when
    /// `4 + compressed.len() < raw.len()` (ZFS-style incompressible bypass so dense or tiny
    /// patches never bloat).
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let patch_count = u16::try_from(self.patches.len())
            .map_err(|_| anyhow::anyhow!("Static batch patch count exceeds u16."))?;
        let uncompressed_estimate: usize = BATCH_HEADER_BYTES
            + self
                .patches
                .iter()
                .map(|p| PATCH_HEADER_BYTES_V2 + p.qoi_rgb.len())
                .sum::<usize>();
        let mut out = Vec::with_capacity(uncompressed_estimate.min(256 * 1024));
        out.push(STATIC_FRAME_WIRE_VERSION);
        out.extend_from_slice(&self.generation.to_be_bytes());
        out.extend_from_slice(&self.frame_width.to_be_bytes());
        out.extend_from_slice(&self.frame_height.to_be_bytes());
        out.extend_from_slice(&patch_count.to_be_bytes());
        for patch in &self.patches {
            out.extend_from_slice(&patch.x.to_be_bytes());
            out.extend_from_slice(&patch.y.to_be_bytes());
            out.extend_from_slice(&patch.width.to_be_bytes());
            out.extend_from_slice(&patch.height.to_be_bytes());

            let compressed = lz4_flex::block::compress(&patch.qoi_rgb);
            let lz4_payload_len = LZ4_LEN_PREFIX_BYTES.checked_add(compressed.len());
            if let Some(lz4_total) = lz4_payload_len
                && lz4_total < patch.qoi_rgb.len()
            {
                let payload_len = u32::try_from(lz4_total)
                    .map_err(|_| anyhow::anyhow!("Static patch LZ4 payload exceeds u32."))?;
                let uncompressed_len = u32::try_from(patch.qoi_rgb.len())
                    .map_err(|_| anyhow::anyhow!("Static patch QOI payload exceeds u32."))?;
                out.push(STATIC_FRAME_PAYLOAD_LZ4);
                out.extend_from_slice(&payload_len.to_be_bytes());
                out.extend_from_slice(&uncompressed_len.to_be_bytes());
                out.extend_from_slice(&compressed);
            } else {
                let payload_len = u32::try_from(patch.qoi_rgb.len())
                    .map_err(|_| anyhow::anyhow!("Static patch payload exceeds u32."))?;
                out.push(STATIC_FRAME_PAYLOAD_RAW);
                out.extend_from_slice(&payload_len.to_be_bytes());
                out.extend_from_slice(&patch.qoi_rgb);
            }
        }
        Ok(out)
    }

    /// Deserializes and strictly validates a binary wire frame into a [`StaticFrameBatch`].
    ///
    /// Supports both wire version 2 (adaptive per-patch raw QOI / LZ4-compressed QOI) and
    /// legacy wire version 1 (raw QOI). For LZ4 payloads, `uncompressed_len` is strictly
    /// validated against [`MAX_STATIC_FRAME_BYTES`], per-patch dimension caps, and remaining
    /// batch byte budget before allocating or decompressing.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= BATCH_HEADER_BYTES,
            "Static frame batch header is truncated."
        );
        ensure!(
            bytes.len() <= MAX_STATIC_FRAME_BYTES,
            "Static frame batch ({} bytes) exceeds maximum ({MAX_STATIC_FRAME_BYTES} bytes).",
            bytes.len()
        );
        let version = bytes[0];
        ensure!(
            version == STATIC_FRAME_WIRE_VERSION || version == STATIC_FRAME_WIRE_VERSION_V1,
            "Unsupported static frame batch version: {version}."
        );
        let generation = u64::from_be_bytes(bytes[1..9].try_into()?);
        let frame_width = u16::from_be_bytes([bytes[9], bytes[10]]);
        let frame_height = u16::from_be_bytes([bytes[11], bytes[12]]);
        ensure!(
            frame_width >= 1
                && frame_height >= 1
                && frame_width <= MAX_STATIC_DIMENSION
                && frame_height <= MAX_STATIC_DIMENSION,
            "Static batch dimensions {frame_width}x{frame_height} out of range."
        );
        let frame_pixels = u64::from(frame_width) * u64::from(frame_height);
        ensure!(
            frame_pixels <= MAX_STATIC_PIXELS as u64,
            "Static batch pixel count ({frame_pixels}) exceeds limit."
        );
        let patch_count = usize::from(u16::from_be_bytes([bytes[13], bytes[14]]));
        ensure!(
            (1..=MAX_STATIC_PATCHES).contains(&patch_count),
            "Static batch patch count ({patch_count}) out of range."
        );
        let patch_header_bytes = if version == STATIC_FRAME_WIRE_VERSION_V1 {
            PATCH_HEADER_BYTES_V1
        } else {
            PATCH_HEADER_BYTES_V2
        };
        let min_wire_bytes = BATCH_HEADER_BYTES
            .checked_add(patch_count.saturating_mul(patch_header_bytes))
            .ok_or_else(|| anyhow::anyhow!("Static batch size calculation overflow."))?;
        ensure!(
            bytes.len() >= min_wire_bytes,
            "Truncated static frame batch for {patch_count} patches."
        );

        let mut offset = BATCH_HEADER_BYTES;
        let mut decoded_wire_bytes = BATCH_HEADER_BYTES;
        let mut total_patch_pixels = 0u64;
        let mut patches = Vec::with_capacity(patch_count);
        for _ in 0..patch_count {
            ensure!(
                offset + patch_header_bytes <= bytes.len(),
                "Truncated static patch header."
            );
            let x = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]);
            let y = u16::from_be_bytes([bytes[offset + 2], bytes[offset + 3]]);
            let width = u16::from_be_bytes([bytes[offset + 4], bytes[offset + 5]]);
            let height = u16::from_be_bytes([bytes[offset + 6], bytes[offset + 7]]);
            ensure!(
                width >= 1 && height >= 1,
                "Static patch dimensions {width}x{height} must be non-zero."
            );
            let right = u32::from(x) + u32::from(width);
            let bottom = u32::from(y) + u32::from(height);
            ensure!(
                right <= u32::from(frame_width) && bottom <= u32::from(frame_height),
                "Static patch ({x},{y} {width}x{height}) exceeds frame bounds ({frame_width}x{frame_height})."
            );
            total_patch_pixels =
                total_patch_pixels.saturating_add(u64::from(width) * u64::from(height));
            ensure!(
                total_patch_pixels <= frame_pixels.saturating_mul(2),
                "Static batch cumulative patch area exceeds allowed frame coverage."
            );

            let (codec, payload_len) = if version == STATIC_FRAME_WIRE_VERSION_V1 {
                let len = usize::try_from(u32::from_be_bytes([
                    bytes[offset + 8],
                    bytes[offset + 9],
                    bytes[offset + 10],
                    bytes[offset + 11],
                ]))?;
                (STATIC_FRAME_PAYLOAD_RAW, len)
            } else {
                let codec = bytes[offset + 8];
                let len = usize::try_from(u32::from_be_bytes([
                    bytes[offset + 9],
                    bytes[offset + 10],
                    bytes[offset + 11],
                    bytes[offset + 12],
                ]))?;
                (codec, len)
            };
            offset += patch_header_bytes;
            ensure!(
                payload_len <= bytes.len().saturating_sub(offset),
                "Truncated static patch QOI payload."
            );
            let payload = &bytes[offset..offset + payload_len];
            offset += payload_len;

            decoded_wire_bytes = decoded_wire_bytes
                .checked_add(PATCH_HEADER_BYTES_V2)
                .ok_or_else(|| anyhow::anyhow!("Static batch decoded wire size overflow."))?;
            ensure!(
                decoded_wire_bytes <= MAX_STATIC_FRAME_BYTES,
                "Static batch decoded wire size exceeds {MAX_STATIC_FRAME_BYTES} bytes."
            );
            let remaining_batch_budget = MAX_STATIC_FRAME_BYTES - decoded_wire_bytes;
            let per_patch_cap =
                max_qoi_bytes_for_dimensions(width, height).min(remaining_batch_budget);

            let qoi_rgb = match codec {
                STATIC_FRAME_PAYLOAD_RAW => {
                    ensure!(
                        payload.len() >= MIN_QOI_BYTES && payload.len() <= per_patch_cap,
                        "Static patch raw QOI payload size ({}) out of allowed range ({MIN_QOI_BYTES}..={per_patch_cap}).",
                        payload.len()
                    );
                    decoded_wire_bytes += payload.len();
                    payload.to_vec()
                }
                STATIC_FRAME_PAYLOAD_LZ4 => {
                    ensure!(
                        payload.len() > LZ4_LEN_PREFIX_BYTES,
                        "Truncated static patch LZ4 payload."
                    );
                    let uncompressed_len = usize::try_from(u32::from_be_bytes([
                        payload[0], payload[1], payload[2], payload[3],
                    ]))?;
                    ensure!(
                        (MIN_QOI_BYTES..=MAX_STATIC_FRAME_BYTES).contains(&uncompressed_len)
                            && uncompressed_len <= per_patch_cap,
                        "Static patch LZ4 uncompressed length ({uncompressed_len}) out of allowed range ({MIN_QOI_BYTES}..={per_patch_cap})."
                    );
                    decoded_wire_bytes += uncompressed_len;
                    let lz4_src = &payload[LZ4_LEN_PREFIX_BYTES..];
                    let decompressed = lz4_flex::block::decompress(lz4_src, uncompressed_len)
                        .map_err(|err| {
                            anyhow::anyhow!("Failed to decompress LZ4 static patch payload: {err}")
                        })?;
                    ensure!(
                        decompressed.len() == uncompressed_len,
                        "Static patch LZ4 decompressed size ({}) does not match declared length ({uncompressed_len}).",
                        decompressed.len()
                    );
                    decompressed
                }
                other => bail!("Unsupported static patch payload codec: {other}."),
            };

            patches.push(StaticFramePatch {
                frame_width,
                frame_height,
                x,
                y,
                width,
                height,
                qoi_rgb,
            });
        }
        ensure!(
            offset == bytes.len(),
            "Static frame batch has {} trailing bytes.",
            bytes.len().saturating_sub(offset)
        );
        let batch = Self {
            generation,
            frame_width,
            frame_height,
            patches,
        };
        batch.validate()?;
        Ok(batch)
    }
}

/// Computes fast 64-bit FNV-1a hashes for every `tile_size x tile_size` tile in an RGBA/BGRA
/// framebuffer (ignoring alpha), plus a combined whole-frame hash.
pub fn compute_tile_hashes(
    frame_pixels: &[u8],
    frame_width: u16,
    frame_height: u16,
    order: PixelOrder,
    tile_size: u16,
) -> Result<(Vec<u64>, u64)> {
    ensure!(
        frame_width >= 1
            && frame_height >= 1
            && frame_width <= MAX_STATIC_DIMENSION
            && frame_height <= MAX_STATIC_DIMENSION,
        "Frame dimensions {}x{} out of range.",
        frame_width,
        frame_height
    );
    let tile = tile_size.max(8);
    let stride = usize::from(frame_width) * 4;
    let needed = stride * usize::from(frame_height);
    ensure!(
        frame_pixels.len() >= needed,
        "Framebuffer length ({}) is smaller than {}x{}x4 ({needed}).",
        frame_pixels.len(),
        frame_width,
        frame_height
    );

    let cols = usize::from(frame_width).div_ceil(usize::from(tile));
    let rows = usize::from(frame_height).div_ceil(usize::from(tile));
    let mut tile_hashes = Vec::with_capacity(cols * rows);
    let mut frame_hash: u64 = 0xcbf29ce484222325;

    for ty in 0..rows {
        let y0 = ty * usize::from(tile);
        let y1 = (y0 + usize::from(tile)).min(usize::from(frame_height));
        for tx in 0..cols {
            let x0 = tx * usize::from(tile);
            let x1 = (x0 + usize::from(tile)).min(usize::from(frame_width));
            let mut h: u64 = 0xcbf29ce484222325;
            for y in y0..y1 {
                let row = &frame_pixels[y * stride + x0 * 4..y * stride + x1 * 4];
                for px in row.chunks_exact(4) {
                    let rgb_word = match order {
                        PixelOrder::Rgba => {
                            u64::from(px[0]) | (u64::from(px[1]) << 8) | (u64::from(px[2]) << 16)
                        }
                        PixelOrder::Bgra => {
                            u64::from(px[2]) | (u64::from(px[1]) << 8) | (u64::from(px[0]) << 16)
                        }
                    };
                    h ^= rgb_word;
                    h = h.wrapping_mul(0x100000001b3);
                }
            }
            tile_hashes.push(h);
            frame_hash ^= h;
            frame_hash = frame_hash.wrapping_mul(0x100000001b3);
        }
    }

    Ok((tile_hashes, frame_hash))
}

/// Computes merged dirty rectangles `(x, y, width, height)` by comparing `current_hashes`
/// against `previous_hashes` over a `tile_size x tile_size` grid.
///
/// Adjacent dirty tiles in the same row are coalesced into horizontal strips, and when >= 80%
/// of tiles are dirty (or on first frame when `previous_hashes` is empty / different length)
/// this collapses to a single full-frame rectangle for optimal QOI compression.
pub fn diff_dirty_rects(
    frame_width: u16,
    frame_height: u16,
    tile_size: u16,
    previous_hashes: &[u64],
    current_hashes: &[u64],
) -> Vec<(u16, u16, u16, u16)> {
    if frame_width == 0 || frame_height == 0 {
        return Vec::new();
    }
    let tile = tile_size.max(8);
    let cols = usize::from(frame_width).div_ceil(usize::from(tile));
    let rows = usize::from(frame_height).div_ceil(usize::from(tile));
    let total_tiles = cols * rows;
    if current_hashes.len() != total_tiles {
        return Vec::new();
    }
    if previous_hashes.len() != total_tiles {
        return vec![(0, 0, frame_width, frame_height)];
    }

    let dirty_count = previous_hashes
        .iter()
        .zip(current_hashes.iter())
        .filter(|(a, b)| a != b)
        .count();
    if dirty_count == 0 {
        return Vec::new();
    }
    if dirty_count * 5 >= total_tiles * 4 {
        return vec![(0, 0, frame_width, frame_height)];
    }

    let mut rects = Vec::new();
    for ty in 0..rows {
        let y = (ty * usize::from(tile)) as u16;
        let h = (usize::from(frame_height) - usize::from(y)).min(usize::from(tile)) as u16;
        let mut tx = 0usize;
        while tx < cols {
            let idx = ty * cols + tx;
            if previous_hashes[idx] == current_hashes[idx] {
                tx += 1;
                continue;
            }
            let start_tx = tx;
            while tx < cols && previous_hashes[ty * cols + tx] != current_hashes[ty * cols + tx] {
                tx += 1;
            }
            let x = (start_tx * usize::from(tile)) as u16;
            let end_x = (tx * usize::from(tile)).min(usize::from(frame_width)) as u16;
            rects.push((x, y, end_x - x, h));
        }
    }
    // Vertically merge consecutive strips with identical (x, width) that touch on Y.
    let mut merged: Vec<(u16, u16, u16, u16)> = Vec::with_capacity(rects.len());
    for rect in rects {
        if let Some(prev) = merged
            .iter_mut()
            .rev()
            .find(|p| p.0 == rect.0 && p.2 == rect.2 && p.1.saturating_add(p.3) == rect.1)
        {
            prev.3 = prev.3.saturating_add(rect.3);
        } else {
            merged.push(rect);
        }
    }
    merged
}

/// Extracts and QOI-encodes dirty RGB24 patches for `current_pixels` relative to
/// `previous_hashes`, returning `Ok(None)` if no tiles changed.
#[allow(clippy::too_many_arguments)]
pub fn build_dirty_static_batch(
    generation: u64,
    frame_pixels: &[u8],
    frame_width: u16,
    frame_height: u16,
    order: PixelOrder,
    tile_size: u16,
    previous_hashes: &[u64],
    current_hashes: &[u64],
) -> Result<Option<StaticFrameBatch>> {
    let rects = diff_dirty_rects(
        frame_width,
        frame_height,
        tile_size,
        previous_hashes,
        current_hashes,
    );
    if rects.is_empty() {
        return Ok(None);
    }
    if rects.len() > MAX_STATIC_PATCHES {
        bail!(
            "Dirty rect count ({}) exceeds MAX_STATIC_PATCHES ({MAX_STATIC_PATCHES}).",
            rects.len()
        );
    }
    let mut patches = Vec::with_capacity(rects.len());
    for (x, y, width, height) in rects {
        let qoi_rgb = encode_qoi_rgb_rect(
            frame_pixels,
            frame_width,
            frame_height,
            order,
            x,
            y,
            width,
            height,
        )?;
        patches.push(StaticFramePatch {
            frame_width,
            frame_height,
            x,
            y,
            width,
            height,
            qoi_rgb,
        });
    }
    let batch = StaticFrameBatch {
        generation,
        frame_width,
        frame_height,
        patches,
    };
    batch.validate()?;
    Ok(Some(batch))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u64) -> u8 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*seed >> 33) as u8
    }

    #[test]
    fn qoi_rgb_and_rgba_round_trip_all_chunk_types() {
        // 1x1 black (hits RUN) and 1x1 non-black (hits RGB/DIFF).
        for px in [[0u8, 0, 0], [255, 128, 64], [1, 255, 0]] {
            let encoded = encode_qoi_rgb(&px, 1, 1).unwrap();
            assert_eq!(&encoded[..4], b"qoif");
            assert_eq!(&encoded[encoded.len() - 8..], &QOI_END_MARKER);
            let decoded = decode_qoi_rgb(&encoded).unwrap();
            assert_eq!((decoded.width, decoded.height, decoded.channels), (1, 1, 3));
            assert_eq!(decoded.pixels, px);
        }

        // Long RUN (> 62 identical pixels) + DIFF + LUMA + INDEX + RGB fallback.
        let (w, h) = (131u32, 73u32);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        let mut seed = 0x1234_5678_9abc_def0u64;
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = if y < 10 {
                    // Long runs of identical flat background
                    (30, 34, 42)
                } else if y < 25 {
                    // Small DIFF deltas (-2..=1)
                    ((x % 64) as u8, ((x + y) % 64) as u8, (y % 64) as u8)
                } else if y < 40 {
                    // LUMA deltas
                    (
                        ((x * 5) % 256) as u8,
                        ((x * 7) % 256) as u8,
                        ((x * 6) % 256) as u8,
                    )
                } else if y < 55 {
                    // Repeating text-like palette (INDEX hits)
                    match (x + y) % 4 {
                        0 => (240, 240, 245),
                        1 => (15, 23, 42),
                        2 => (56, 189, 248),
                        _ => (244, 63, 94),
                    }
                } else {
                    // High-entropy noise (RGB chunks)
                    (lcg(&mut seed), lcg(&mut seed), lcg(&mut seed))
                };
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let encoded = encode_qoi_rgb(&rgb, w, h).unwrap();
        let decoded = decode_qoi_rgb(&encoded).unwrap();
        assert_eq!(decoded.width, w);
        assert_eq!(decoded.height, h);
        assert_eq!(decoded.pixels, rgb);

        // RGBA round-trip with varying alpha (hits QOI_OP_RGBA and transparent index 0).
        let mut rgba = Vec::with_capacity((37 * 29 * 4) as usize);
        rgba.extend_from_slice(&[0, 0, 0, 0]); // transparent black first pixel
        for i in 1..(37 * 29) {
            rgba.extend_from_slice(&[
                lcg(&mut seed),
                lcg(&mut seed),
                lcg(&mut seed),
                if i % 3 == 0 { 255 } else { lcg(&mut seed) },
            ]);
        }
        let encoded_rgba = encode_qoi_rgba(&rgba, 37, 29).unwrap();
        let decoded_rgba = decode_qoi_rgba(&encoded_rgba).unwrap();
        assert_eq!(decoded_rgba.channels, 4);
        assert_eq!(decoded_rgba.pixels, rgba);
    }

    #[test]
    fn qoi_decoder_rejects_malformed_and_fuzz_inputs_without_panicking() {
        // Too short / empty / bad magic / bad end marker.
        assert!(decode_qoi_rgb(&[]).is_err());
        assert!(decode_qoi_rgb(&[0; 21]).is_err());
        let mut bad_magic = encode_qoi_rgb(&[1, 2, 3], 1, 1).unwrap();
        bad_magic[0] = b'x';
        assert!(decode_qoi_rgb(&bad_magic).is_err());

        let mut bad_marker = encode_qoi_rgb(&[1, 2, 3], 1, 1).unwrap();
        *bad_marker.last_mut().unwrap() = 0;
        assert!(decode_qoi_rgb(&bad_marker).is_err());

        // Zero width / zero height / huge OOM dimensions.
        for (w, h, ch, cs) in [
            (0u32, 1u32, 3u8, 0u8),
            (1, 0, 3, 0),
            (u32::MAX, u32::MAX, 3, 0),
            (9000, 9000, 3, 0),
            (4, 4, 2, 0),
            (4, 4, 5, 0),
            (4, 4, 3, 2),
        ] {
            let mut buf = Vec::new();
            buf.extend_from_slice(QOI_MAGIC);
            buf.extend_from_slice(&w.to_be_bytes());
            buf.extend_from_slice(&h.to_be_bytes());
            buf.push(ch);
            buf.push(cs);
            buf.extend_from_slice(&QOI_END_MARKER);
            assert!(decode_qoi_rgb(&buf).is_err());
        }

        // Run overflow: 2x1 image with run length 5.
        let mut run_overflow = Vec::new();
        run_overflow.extend_from_slice(QOI_MAGIC);
        run_overflow.extend_from_slice(&2u32.to_be_bytes());
        run_overflow.extend_from_slice(&1u32.to_be_bytes());
        run_overflow.extend_from_slice(&[3, 0, QOI_OP_RUN | 4]);
        run_overflow.extend_from_slice(&QOI_END_MARKER);
        assert!(decode_qoi_rgb(&run_overflow).is_err());

        // Truncated RGB chunk right before end marker.
        let mut trunc_rgb = Vec::new();
        trunc_rgb.extend_from_slice(QOI_MAGIC);
        trunc_rgb.extend_from_slice(&1u32.to_be_bytes());
        trunc_rgb.extend_from_slice(&1u32.to_be_bytes());
        trunc_rgb.extend_from_slice(&[3, 0, QOI_OP_RGB, 10, 20]);
        trunc_rgb.extend_from_slice(&QOI_END_MARKER);
        assert!(decode_qoi_rgb(&trunc_rgb).is_err());

        // Extra garbage byte between end of pixels and end marker.
        let mut extra = encode_qoi_rgb(&[10, 20, 30], 1, 1).unwrap();
        extra.insert(extra.len() - 8, 0x00);
        assert!(decode_qoi_rgb(&extra).is_err());

        // Deterministic fuzz corpus: random mutations on valid & random headers must never panic.
        let valid = encode_qoi_rgb(&[12, 34, 56, 78, 90, 12, 12, 34, 56, 0, 0, 0], 2, 2).unwrap();
        let mut seed = 0xdead_beef_cafe_babeu64;
        for case in 0..256 {
            let mut data = if case % 2 == 0 {
                let mut mutated = valid.clone();
                let idx = (lcg(&mut seed) as usize) % mutated.len();
                mutated[idx] ^= lcg(&mut seed).max(1);
                mutated
            } else {
                let len = (lcg(&mut seed) as usize % 64) + 1;
                let mut buf = vec![0u8; len];
                for b in &mut buf {
                    *b = lcg(&mut seed);
                }
                if len >= 22 {
                    buf[..4].copy_from_slice(QOI_MAGIC);
                    buf[len - 8..].copy_from_slice(&QOI_END_MARKER);
                }
                buf
            };
            let _ = decode_qoi_rgb(&data);
            let _ = decode_qoi_rgba(&data);
            if data.len() > 2 {
                data.pop();
                let _ = decode_qoi_rgb(&data);
            }
        }
    }

    #[test]
    fn static_frame_batch_wire_round_trip_and_bounds_rejection() {
        let qoi = encode_qoi_rgb(&vec![42u8; 16 * 8 * 3], 16, 8).unwrap();
        let batch = StaticFrameBatch {
            generation: 7,
            frame_width: 1920,
            frame_height: 1080,
            patches: vec![
                StaticFramePatch {
                    frame_width: 1920,
                    frame_height: 1080,
                    x: 64,
                    y: 128,
                    width: 16,
                    height: 8,
                    qoi_rgb: qoi.clone(),
                },
                StaticFramePatch {
                    frame_width: 1920,
                    frame_height: 1080,
                    x: 1904,
                    y: 1072,
                    width: 16,
                    height: 8,
                    qoi_rgb: qoi.clone(),
                },
            ],
        };
        let wire = batch.encode().unwrap();
        let decoded = StaticFrameBatch::decode(&wire).unwrap();
        assert_eq!(decoded, batch);

        // Out-of-bounds patch (x + width > frame_width, including u16 overflow).
        let mut oob = batch.clone();
        oob.patches[0].x = 1910;
        assert!(oob.encode().is_err());

        let mut u16_overflow = batch.clone();
        u16_overflow.patches[0].x = u16::MAX - 4;
        assert!(u16_overflow.encode().is_err());

        // Empty patches rejected.
        let empty = StaticFrameBatch {
            generation: 1,
            frame_width: 64,
            frame_height: 64,
            patches: Vec::new(),
        };
        assert!(empty.encode().is_err());

        // Trailing bytes / truncated wire / bad version rejected.
        let mut with_trailing = wire.clone();
        with_trailing.push(0);
        assert!(StaticFrameBatch::decode(&with_trailing).is_err());
        assert!(StaticFrameBatch::decode(&wire[..wire.len() - 1]).is_err());
        let mut bad_ver = wire.clone();
        bad_ver[0] = 99;
        assert!(StaticFrameBatch::decode(&bad_ver).is_err());
    }

    #[test]
    fn dirty_rect_tiling_extracts_localized_patches_and_reconstructs_losslessly() {
        let (fw, fh) = (200u16, 150u16); // non-multiple of 64
        let mut frame_a = vec![0u8; usize::from(fw) * usize::from(fh) * 4];
        for y in 0..usize::from(fh) {
            for x in 0..usize::from(fw) {
                let off = (y * usize::from(fw) + x) * 4;
                frame_a[off] = (x % 256) as u8; // B
                frame_a[off + 1] = (y % 256) as u8; // G
                frame_a[off + 2] = ((x + y) % 256) as u8; // R
                frame_a[off + 3] = 255;
            }
        }
        let (hashes_a, _) =
            compute_tile_hashes(&frame_a, fw, fh, PixelOrder::Bgra, STATIC_TILE_SIZE).unwrap();

        // First settle: empty previous hashes -> single full-frame patch.
        let batch1 = build_dirty_static_batch(
            1,
            &frame_a,
            fw,
            fh,
            PixelOrder::Bgra,
            STATIC_TILE_SIZE,
            &[],
            &hashes_a,
        )
        .unwrap()
        .expect("first settle emits full frame");
        assert_eq!(batch1.patches.len(), 1);
        assert_eq!(
            (
                batch1.patches[0].x,
                batch1.patches[0].y,
                batch1.patches[0].width,
                batch1.patches[0].height
            ),
            (0, 0, fw, fh)
        );

        let mut canvas = vec![0u8; frame_a.len()];
        for patch in &batch1.patches {
            decode_qoi_into_rect(
                &patch.qoi_rgb,
                &mut canvas,
                fw,
                fh,
                PixelOrder::Bgra,
                patch.x,
                patch.y,
                patch.width,
                patch.height,
            )
            .unwrap();
        }
        assert_eq!(canvas, frame_a);

        // Identical frame -> None.
        assert!(
            build_dirty_static_batch(
                2,
                &frame_a,
                fw,
                fh,
                PixelOrder::Bgra,
                STATIC_TILE_SIZE,
                &hashes_a,
                &hashes_a,
            )
            .unwrap()
            .is_none()
        );

        // Mutate a small text region inside tile (1, 1) and edge tile (3, 2).
        let mut frame_b = frame_a.clone();
        for y in 70..82usize {
            for x in 70..110usize {
                let off = (y * usize::from(fw) + x) * 4;
                frame_b[off..off + 4].copy_from_slice(&[20, 220, 250, 255]);
            }
        }
        let edge_off = (145 * usize::from(fw) + 195) * 4;
        frame_b[edge_off..edge_off + 4].copy_from_slice(&[255, 0, 128, 255]);

        let (hashes_b, _) =
            compute_tile_hashes(&frame_b, fw, fh, PixelOrder::Bgra, STATIC_TILE_SIZE).unwrap();
        let batch2 = build_dirty_static_batch(
            2,
            &frame_b,
            fw,
            fh,
            PixelOrder::Bgra,
            STATIC_TILE_SIZE,
            &hashes_a,
            &hashes_b,
        )
        .unwrap()
        .expect("dirty tiles emit localized patches");
        assert_eq!(batch2.patches.len(), 2);

        for patch in &batch2.patches {
            decode_qoi_into_rect(
                &patch.qoi_rgb,
                &mut canvas,
                fw,
                fh,
                PixelOrder::Bgra,
                patch.x,
                patch.y,
                patch.width,
                patch.height,
            )
            .unwrap();
        }
        assert_eq!(canvas, frame_b);
    }

    /// Helper to build a synthetic 640x480 IDE/code-editor UI RGB frame with sidebar,
    /// line-number gutter, repeating syntax-highlighted glyph rows, and subtle anti-aliasing.
    fn build_synthetic_ui_code_frame(w: u16, h: u16) -> Vec<u8> {
        let mut rgb = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
        let bg_editor = [24u8, 26, 31];
        let bg_sidebar = [19u8, 21, 26];
        let bg_gutter = [28u8, 31, 38];
        let divider = [46u8, 52, 64];
        let palette = [
            [216u8, 222, 233], // identifier text
            [129u8, 161, 193], // keyword
            [163u8, 190, 140], // string literal
            [235u8, 203, 139], // type
            [180u8, 142, 173], // number
        ];
        for y in 0..usize::from(h) {
            let line_idx = y / 18;
            let row_in_line = y % 18;
            for x in 0..usize::from(w) {
                let px = if y < 28 {
                    // Top tab bar with repeating tab separators
                    if x % 120 == 0 || y == 27 {
                        divider
                    } else if (8..20).contains(&y) && (x % 120) >= 12 && (x % 120) < 88 {
                        if ((x + y) % 5 == 0) || ((x % 7) == 2 && (y % 3) == 1) {
                            palette[0]
                        } else {
                            [36, 40, 48]
                        }
                    } else {
                        bg_sidebar
                    }
                } else if x < 140 {
                    // Left file tree sidebar
                    if x == 139 {
                        divider
                    } else if (4..13).contains(&row_in_line) && (16..112).contains(&x) {
                        let glyph_bit = ((x / 2 + line_idx * 3 + row_in_line) % 4) == 0;
                        if glyph_bit {
                            palette[line_idx % 2]
                        } else {
                            bg_sidebar
                        }
                    } else {
                        bg_sidebar
                    }
                } else if x < 184 {
                    // Line-number gutter
                    if x == 183 {
                        divider
                    } else if (4..14).contains(&row_in_line) && (152..176).contains(&x) {
                        if ((x + row_in_line + line_idx) % 3) == 0 {
                            [92, 102, 120]
                        } else {
                            bg_gutter
                        }
                    } else {
                        bg_gutter
                    }
                } else {
                    // Code area with indented syntax-highlighted tokens and AA-like edges
                    let indent = 196 + (line_idx % 4) * 16;
                    let line_end = indent + 220 + ((line_idx * 37) % 140);
                    if (3..14).contains(&row_in_line)
                        && x >= indent
                        && x < line_end.min(usize::from(w) - 16)
                    {
                        let cell_x = (x - indent) % 8;
                        let token_idx = ((x - indent) / 48 + line_idx) % palette.len();
                        let fg = palette[token_idx];
                        if cell_x == 0 || cell_x == 7 {
                            bg_editor
                        } else if (cell_x + row_in_line + token_idx).is_multiple_of(3) {
                            fg
                        } else if (cell_x * 2 + row_in_line).is_multiple_of(5) {
                            // Anti-aliased midpoint blend between fg and bg
                            [
                                ((u16::from(fg[0]) + u16::from(bg_editor[0])) / 2) as u8,
                                ((u16::from(fg[1]) + u16::from(bg_editor[1])) / 2) as u8,
                                ((u16::from(fg[2]) + u16::from(bg_editor[2])) / 2) as u8,
                            ]
                        } else {
                            bg_editor
                        }
                    } else {
                        bg_editor
                    }
                };
                rgb.extend_from_slice(&px);
            }
        }
        rgb
    }

    #[test]
    fn static_frame_lz4_shrinks_ui_code_frame_and_round_trips_losslessly() {
        let (w, h) = (640u16, 480u16);
        let rgb = build_synthetic_ui_code_frame(w, h);
        let qoi_rgb = encode_qoi_rgb(&rgb, u32::from(w), u32::from(h)).unwrap();
        let raw_qoi_len = qoi_rgb.len();

        let batch = StaticFrameBatch {
            generation: 42,
            frame_width: w,
            frame_height: h,
            patches: vec![StaticFramePatch {
                frame_width: w,
                frame_height: h,
                x: 0,
                y: 0,
                width: w,
                height: h,
                qoi_rgb,
            }],
        };

        let wire = batch.encode().unwrap();
        assert_eq!(wire[0], STATIC_FRAME_WIRE_VERSION);
        let codec_offset = BATCH_HEADER_BYTES + 8;
        assert_eq!(
            wire[codec_offset], STATIC_FRAME_PAYLOAD_LZ4,
            "UI/code QOI frame should trigger LZ4 second-stage compression"
        );
        let raw_wire_len = BATCH_HEADER_BYTES + PATCH_HEADER_BYTES_V2 + raw_qoi_len;
        assert!(
            wire.len() < raw_wire_len,
            "LZ4 wire frame ({} B) must be smaller than raw QOI wire frame ({raw_wire_len} B)",
            wire.len()
        );
        // Confirm meaningful savings (>20% further reduction on top of QOI for UI/code).
        assert!(
            wire.len() * 5 < raw_wire_len * 4,
            "expected >20% LZ4 reduction on synthetic UI/code frame: raw_qoi={raw_qoi_len} B, wire={} B",
            wire.len()
        );
        let lz4_payload_len = wire.len() - BATCH_HEADER_BYTES - PATCH_HEADER_BYTES_V2;
        println!(
            "UI/code {w}x{h}: raw_rgb={} B -> qoi={} B -> qoi+lz4={} B ({:.2}x over QOI, {:.1}% smaller)",
            rgb.len(),
            raw_qoi_len,
            lz4_payload_len,
            raw_qoi_len as f64 / lz4_payload_len as f64,
            (1.0 - lz4_payload_len as f64 / raw_qoi_len as f64) * 100.0
        );

        let decoded_batch = StaticFrameBatch::decode(&wire).unwrap();
        assert_eq!(decoded_batch, batch);
        let decoded_qoi = decode_qoi_rgb(&decoded_batch.patches[0].qoi_rgb).unwrap();
        assert_eq!(decoded_qoi.pixels, rgb);
    }

    #[test]
    fn static_frame_incompressible_and_tiny_patches_bypass_lz4_without_bloat() {
        // 1) Tiny 1x1 patch: LZ4 + 4-byte length prefix cannot beat raw 26-byte QOI.
        let tiny_qoi = encode_qoi_rgb(&[12, 34, 56], 1, 1).unwrap();
        let tiny_batch = StaticFrameBatch {
            generation: 1,
            frame_width: 64,
            frame_height: 64,
            patches: vec![StaticFramePatch {
                frame_width: 64,
                frame_height: 64,
                x: 0,
                y: 0,
                width: 1,
                height: 1,
                qoi_rgb: tiny_qoi.clone(),
            }],
        };
        let tiny_wire = tiny_batch.encode().unwrap();
        assert_eq!(tiny_wire[BATCH_HEADER_BYTES + 8], STATIC_FRAME_PAYLOAD_RAW);
        assert_eq!(
            tiny_wire.len(),
            BATCH_HEADER_BYTES + PATCH_HEADER_BYTES_V2 + tiny_qoi.len()
        );
        assert_eq!(StaticFrameBatch::decode(&tiny_wire).unwrap(), tiny_batch);

        // 2) High-entropy random noise 64x64 patch: incompressible -> raw QOI bypass, zero bloat.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut noise_rgb = Vec::with_capacity(64 * 64 * 3);
        for _ in 0..(64 * 64 * 3) {
            noise_rgb.push(lcg(&mut seed));
        }
        let noise_qoi = encode_qoi_rgb(&noise_rgb, 64, 64).unwrap();
        let noise_batch = StaticFrameBatch {
            generation: 2,
            frame_width: 256,
            frame_height: 256,
            patches: vec![StaticFramePatch {
                frame_width: 256,
                frame_height: 256,
                x: 64,
                y: 64,
                width: 64,
                height: 64,
                qoi_rgb: noise_qoi.clone(),
            }],
        };
        let noise_wire = noise_batch.encode().unwrap();
        assert_eq!(
            noise_wire[BATCH_HEADER_BYTES + 8],
            STATIC_FRAME_PAYLOAD_RAW,
            "high-entropy noise patch must bypass LZ4 cleanly"
        );
        assert_eq!(
            noise_wire.len(),
            BATCH_HEADER_BYTES + PATCH_HEADER_BYTES_V2 + noise_qoi.len()
        );
        let decoded_noise = StaticFrameBatch::decode(&noise_wire).unwrap();
        assert_eq!(decoded_noise, noise_batch);
        assert_eq!(
            decode_qoi_rgb(&decoded_noise.patches[0].qoi_rgb)
                .unwrap()
                .pixels,
            noise_rgb
        );

        // 3) Mixed batch: patch 0 compressible UI (LZ4), patch 1 incompressible noise (RAW).
        let ui_rgb = build_synthetic_ui_code_frame(192, 128);
        let ui_qoi = encode_qoi_rgb(&ui_rgb, 192, 128).unwrap();
        let mixed_batch = StaticFrameBatch {
            generation: 3,
            frame_width: 256,
            frame_height: 256,
            patches: vec![
                StaticFramePatch {
                    frame_width: 256,
                    frame_height: 256,
                    x: 0,
                    y: 0,
                    width: 192,
                    height: 128,
                    qoi_rgb: ui_qoi,
                },
                StaticFramePatch {
                    frame_width: 256,
                    frame_height: 256,
                    x: 192,
                    y: 0,
                    width: 64,
                    height: 64,
                    qoi_rgb: noise_qoi,
                },
            ],
        };
        let mixed_wire = mixed_batch.encode().unwrap();
        let p0_codec = mixed_wire[BATCH_HEADER_BYTES + 8];
        let p0_payload_len = u32::from_be_bytes(
            mixed_wire[BATCH_HEADER_BYTES + 9..BATCH_HEADER_BYTES + 13]
                .try_into()
                .unwrap(),
        ) as usize;
        let p1_offset = BATCH_HEADER_BYTES + PATCH_HEADER_BYTES_V2 + p0_payload_len;
        let p1_codec = mixed_wire[p1_offset + 8];
        assert_eq!(p0_codec, STATIC_FRAME_PAYLOAD_LZ4);
        assert_eq!(p1_codec, STATIC_FRAME_PAYLOAD_RAW);
        assert_eq!(StaticFrameBatch::decode(&mixed_wire).unwrap(), mixed_batch);
    }

    #[test]
    fn static_frame_lz4_rejects_zip_bombs_and_malformed_payloads() {
        type RawPatchSpec<'a> = (u16, u16, u16, u16, u8, &'a [u8]);
        let build_raw_v2_batch = |fw: u16, fh: u16, patches: &[RawPatchSpec<'_>]| -> Vec<u8> {
            let mut out = Vec::new();
            out.push(STATIC_FRAME_WIRE_VERSION);
            out.extend_from_slice(&1u64.to_be_bytes());
            out.extend_from_slice(&fw.to_be_bytes());
            out.extend_from_slice(&fh.to_be_bytes());
            out.extend_from_slice(&(patches.len() as u16).to_be_bytes());
            for &(x, y, w, h, codec, payload) in patches {
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
                out.extend_from_slice(&w.to_be_bytes());
                out.extend_from_slice(&h.to_be_bytes());
                out.push(codec);
                out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                out.extend_from_slice(payload);
            }
            out
        };

        let sample_qoi = encode_qoi_rgb(&vec![0x33u8; 64 * 64 * 3], 64, 64).unwrap();
        let sample_lz4 = lz4_flex::block::compress(&sample_qoi);

        // 1) Zip-bomb: uncompressed_len = u32::MAX (4 GiB) -> instant Err without allocation.
        let mut bomb_u32_max = Vec::new();
        bomb_u32_max.extend_from_slice(&u32::MAX.to_be_bytes());
        bomb_u32_max.extend_from_slice(&sample_lz4);
        let wire_u32_max = build_raw_v2_batch(
            2048,
            2048,
            &[(0, 0, 2048, 2048, STATIC_FRAME_PAYLOAD_LZ4, &bomb_u32_max)],
        );
        assert!(StaticFrameBatch::decode(&wire_u32_max).is_err());

        // 2) Zip-bomb: uncompressed_len = MAX_STATIC_FRAME_BYTES + 1 -> instant Err without allocation.
        let mut bomb_over_max = Vec::new();
        bomb_over_max.extend_from_slice(&((MAX_STATIC_FRAME_BYTES + 1) as u32).to_be_bytes());
        bomb_over_max.extend_from_slice(&sample_lz4);
        let wire_over_max = build_raw_v2_batch(
            2048,
            2048,
            &[(0, 0, 2048, 2048, STATIC_FRAME_PAYLOAD_LZ4, &bomb_over_max)],
        );
        assert!(StaticFrameBatch::decode(&wire_over_max).is_err());

        // 3) Per-patch dimension cap zip-bomb: 4x4 patch claiming 1 MiB (< MAX_STATIC_FRAME_BYTES
        //    but vastly exceeding 4*4*5 + 22 = 102 bytes).
        let mut bomb_per_patch = Vec::new();
        bomb_per_patch.extend_from_slice(&1_000_000u32.to_be_bytes());
        bomb_per_patch.extend_from_slice(&sample_lz4);
        let wire_per_patch = build_raw_v2_batch(
            64,
            64,
            &[(0, 0, 4, 4, STATIC_FRAME_PAYLOAD_LZ4, &bomb_per_patch)],
        );
        assert!(StaticFrameBatch::decode(&wire_per_patch).is_err());

        // 4) Cumulative batch cap zip-bomb: two 2048x1024 patches each claiming 5 MiB (sum 10 MiB > 8 MiB).
        let mut claim_5mib = Vec::new();
        claim_5mib.extend_from_slice(&(5 * 1024 * 1024u32).to_be_bytes());
        claim_5mib.extend_from_slice(&sample_lz4);
        let wire_cumulative = build_raw_v2_batch(
            2048,
            2048,
            &[
                (0, 0, 2048, 1024, STATIC_FRAME_PAYLOAD_LZ4, &claim_5mib),
                (0, 1024, 2048, 1024, STATIC_FRAME_PAYLOAD_LZ4, &claim_5mib),
            ],
        );
        assert!(StaticFrameBatch::decode(&wire_cumulative).is_err());

        // 5) Undersized uncompressed_len (< MIN_QOI_BYTES).
        for tiny_len in [0u32, 1, 21] {
            let mut payload = Vec::new();
            payload.extend_from_slice(&tiny_len.to_be_bytes());
            payload.extend_from_slice(&sample_lz4);
            let wire = build_raw_v2_batch(
                64,
                64,
                &[(0, 0, 64, 64, STATIC_FRAME_PAYLOAD_LZ4, &payload)],
            );
            assert!(StaticFrameBatch::decode(&wire).is_err());
        }

        // 6) Declared uncompressed_len mismatch (header claims 16 bytes more than LZ4 actually yields).
        let mut mismatch_payload = Vec::new();
        mismatch_payload.extend_from_slice(&((sample_qoi.len() + 16) as u32).to_be_bytes());
        mismatch_payload.extend_from_slice(&sample_lz4);
        let wire_mismatch = build_raw_v2_batch(
            64,
            64,
            &[(0, 0, 64, 64, STATIC_FRAME_PAYLOAD_LZ4, &mismatch_payload)],
        );
        assert!(StaticFrameBatch::decode(&wire_mismatch).is_err());

        // 7) Truncated LZ4 payloads (empty, partial u32 prefix, prefix with empty body, truncated body).
        let mut valid_lz4_payload = Vec::new();
        valid_lz4_payload.extend_from_slice(&(sample_qoi.len() as u32).to_be_bytes());
        valid_lz4_payload.extend_from_slice(&sample_lz4);
        for trunc_len in [0usize, 1, 3, 4, 5, valid_lz4_payload.len() - 1] {
            let wire = build_raw_v2_batch(
                64,
                64,
                &[(
                    0,
                    0,
                    64,
                    64,
                    STATIC_FRAME_PAYLOAD_LZ4,
                    &valid_lz4_payload[..trunc_len],
                )],
            );
            assert!(
                StaticFrameBatch::decode(&wire).is_err(),
                "truncated LZ4 payload of len {trunc_len} must be rejected"
            );
        }

        // 8) Unknown codec bytes rejected cleanly.
        for bad_codec in [2u8, 7, 255] {
            let wire = build_raw_v2_batch(64, 64, &[(0, 0, 64, 64, bad_codec, &sample_qoi)]);
            assert!(StaticFrameBatch::decode(&wire).is_err());
        }

        // 9) Corrupted/malformed LZ4 block bytes never panic and fail cleanly.
        let malformed_lz4_cases: &[&[u8]] = &[
            &[0x0E, 0, 0, 0x70, 0, 0, 0, 0], // offset 0
            &[0x0E, 255, 0, 0, 0, 0, 0, 0],  // out-of-bounds offset
            &[0xF0],                         // incomplete literal length
            &[0x0F, 1, 0],                   // incomplete match length
            &[0x40, b'a', 1, 0],             // literal out of bounds
        ];
        for bad_lz4 in malformed_lz4_cases {
            let mut payload = Vec::new();
            payload.extend_from_slice(&(sample_qoi.len() as u32).to_be_bytes());
            payload.extend_from_slice(bad_lz4);
            let wire = build_raw_v2_batch(
                64,
                64,
                &[(0, 0, 64, 64, STATIC_FRAME_PAYLOAD_LZ4, &payload)],
            );
            assert!(StaticFrameBatch::decode(&wire).is_err());
        }
    }

    #[test]
    fn static_frame_decodes_legacy_v1_wire_format() {
        let qoi = encode_qoi_rgb(&vec![77u8; 16 * 8 * 3], 16, 8).unwrap();
        let expected = StaticFrameBatch {
            generation: 9,
            frame_width: 64,
            frame_height: 64,
            patches: vec![StaticFramePatch {
                frame_width: 64,
                frame_height: 64,
                x: 8,
                y: 16,
                width: 16,
                height: 8,
                qoi_rgb: qoi.clone(),
            }],
        };

        let mut v1_wire = Vec::new();
        v1_wire.push(STATIC_FRAME_WIRE_VERSION_V1);
        v1_wire.extend_from_slice(&expected.generation.to_be_bytes());
        v1_wire.extend_from_slice(&expected.frame_width.to_be_bytes());
        v1_wire.extend_from_slice(&expected.frame_height.to_be_bytes());
        v1_wire.extend_from_slice(&1u16.to_be_bytes());
        v1_wire.extend_from_slice(&8u16.to_be_bytes());
        v1_wire.extend_from_slice(&16u16.to_be_bytes());
        v1_wire.extend_from_slice(&16u16.to_be_bytes());
        v1_wire.extend_from_slice(&8u16.to_be_bytes());
        v1_wire.extend_from_slice(&(qoi.len() as u32).to_be_bytes());
        v1_wire.extend_from_slice(&qoi);

        let decoded = StaticFrameBatch::decode(&v1_wire).unwrap();
        assert_eq!(decoded, expected);
    }
}
