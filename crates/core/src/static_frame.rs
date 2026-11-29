//! Pure-Rust lossless QOI RGB codec and dirty-rect patch protocol for static full-color
//! 4:4:4 desktop overlays over 4:2:0 hardware video streams.
//!
//! Zero external crate dependencies: implements the official QOI specification (`qoif`
//! header, 64-entry running pixel hash table, `RUN` / `INDEX` / `DIFF` / `LUMA` / `RGB` /
//! `RGBA` chunks, and 8-byte end marker) together with bounded binary wire framing for
//! [`StaticFramePatch`] and [`StaticFrameBatch`].

use anyhow::{Result, bail, ensure};

const QOI_MAGIC: &[u8; 4] = b"qoif";
const QOI_HEADER_SIZE: usize = 14;
const QOI_END_MARKER: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];
const QOI_OP_INDEX: u8 = 0x00;
const QOI_OP_DIFF: u8 = 0x40;
const QOI_OP_LUMA: u8 = 0x80;
const QOI_OP_RUN: u8 = 0xC0;
const QOI_OP_RGB: u8 = 0xFE;
const QOI_OP_RGBA: u8 = 0xFF;
const QOI_MASK_2: u8 = 0xC0;

/// Wire format version for [`StaticFrameBatch`] serialization.
pub const STATIC_FRAME_WIRE_VERSION: u8 = 1;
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
const PATCH_HEADER_BYTES: usize = 12;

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
        ensure!(
            self.qoi_rgb.len() >= QOI_HEADER_SIZE + QOI_END_MARKER.len()
                && self.qoi_rgb.len() <= MAX_STATIC_FRAME_BYTES,
            "Static patch QOI payload size ({}) out of range.",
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
                .checked_add(PATCH_HEADER_BYTES)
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

    /// Serializes this batch into a compact big-endian binary wire frame.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let patch_count = u16::try_from(self.patches.len())
            .map_err(|_| anyhow::anyhow!("Static batch patch count exceeds u16."))?;
        let total_size: usize = BATCH_HEADER_BYTES
            + self
                .patches
                .iter()
                .map(|p| PATCH_HEADER_BYTES + p.qoi_rgb.len())
                .sum::<usize>();
        let mut out = Vec::with_capacity(total_size);
        out.push(STATIC_FRAME_WIRE_VERSION);
        out.extend_from_slice(&self.generation.to_be_bytes());
        out.extend_from_slice(&self.frame_width.to_be_bytes());
        out.extend_from_slice(&self.frame_height.to_be_bytes());
        out.extend_from_slice(&patch_count.to_be_bytes());
        for patch in &self.patches {
            let qoi_len = u32::try_from(patch.qoi_rgb.len())
                .map_err(|_| anyhow::anyhow!("Static patch payload exceeds u32."))?;
            out.extend_from_slice(&patch.x.to_be_bytes());
            out.extend_from_slice(&patch.y.to_be_bytes());
            out.extend_from_slice(&patch.width.to_be_bytes());
            out.extend_from_slice(&patch.height.to_be_bytes());
            out.extend_from_slice(&qoi_len.to_be_bytes());
            out.extend_from_slice(&patch.qoi_rgb);
        }
        Ok(out)
    }

    /// Deserializes and strictly validates a binary wire frame into a [`StaticFrameBatch`].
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
            version == STATIC_FRAME_WIRE_VERSION,
            "Unsupported static frame batch version: {version}."
        );
        let generation = u64::from_be_bytes(bytes[1..9].try_into()?);
        let frame_width = u16::from_be_bytes([bytes[9], bytes[10]]);
        let frame_height = u16::from_be_bytes([bytes[11], bytes[12]]);
        let patch_count = usize::from(u16::from_be_bytes([bytes[13], bytes[14]]));
        ensure!(
            (1..=MAX_STATIC_PATCHES).contains(&patch_count),
            "Static batch patch count ({patch_count}) out of range."
        );

        let mut offset = BATCH_HEADER_BYTES;
        let mut patches = Vec::with_capacity(patch_count);
        for _ in 0..patch_count {
            ensure!(
                offset + PATCH_HEADER_BYTES <= bytes.len(),
                "Truncated static patch header."
            );
            let x = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]);
            let y = u16::from_be_bytes([bytes[offset + 2], bytes[offset + 3]]);
            let width = u16::from_be_bytes([bytes[offset + 4], bytes[offset + 5]]);
            let height = u16::from_be_bytes([bytes[offset + 6], bytes[offset + 7]]);
            let qoi_len = usize::try_from(u32::from_be_bytes([
                bytes[offset + 8],
                bytes[offset + 9],
                bytes[offset + 10],
                bytes[offset + 11],
            ]))?;
            offset += PATCH_HEADER_BYTES;
            ensure!(
                qoi_len <= bytes.len().saturating_sub(offset),
                "Truncated static patch QOI payload."
            );
            let qoi_rgb = bytes[offset..offset + qoi_len].to_vec();
            offset += qoi_len;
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
}
