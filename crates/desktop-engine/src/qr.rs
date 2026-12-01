use std::io::Cursor;

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, GrayImage, ImageEncoder, ImageFormat, Luma, RgbaImage, codecs::png::PngEncoder};
use remoters_core::network::pairing_qr::{
    PairingUri, QrMatrix, decode_pairing_qr_luma, encode_pairing_qr_matrix,
};

const QUIET_ZONE_MODULES: usize = 4;

/// Encodes `(address, code)` as a crisp black-on-white PNG QR code with a
/// 4-module white quiet zone on all four sides.
pub fn encode_pairing_qr_png(address: &str, code: &str, module_px: u32) -> Result<Vec<u8>> {
    ensure!(module_px > 0, "QR module pixel size must be greater than zero.");
    let matrix = encode_pairing_qr_matrix(address, code)?;
    render_matrix_png(&matrix, module_px)
}

fn render_matrix_png(matrix: &QrMatrix, module_px: u32) -> Result<Vec<u8>> {
    let total_modules = matrix
        .width
        .checked_add(QUIET_ZONE_MODULES * 2)
        .context("QR matrix size overflow.")?;
    let total_modules_u32 = u32::try_from(total_modules).context("QR matrix size exceeds u32.")?;
    let px_size = total_modules_u32
        .checked_mul(module_px)
        .context("QR image pixel dimensions overflow.")?;

    let mut image = GrayImage::from_pixel(px_size, px_size, Luma([255]));
    for my in 0..matrix.width {
        for mx in 0..matrix.width {
            if !matrix.modules[my * matrix.width + mx] {
                continue;
            }
            let start_x = ((mx + QUIET_ZONE_MODULES) as u32) * module_px;
            let start_y = ((my + QUIET_ZONE_MODULES) as u32) * module_px;
            for dy in 0..module_px {
                for dx in 0..module_px {
                    image.put_pixel(start_x + dx, start_y + dy, Luma([0]));
                }
            }
        }
    }

    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    encoder
        .write_image(
            image.as_raw(),
            px_size,
            px_size,
            image::ExtendedColorType::L8,
        )
        .context("Failed to encode pairing QR PNG.")?;
    Ok(out)
}

/// Decodes a pairing QR code from PNG, JPEG, WebP, or BMP image bytes.
pub fn decode_pairing_qr_image(bytes: &[u8]) -> Result<PairingUri> {
    let decoded = image::load_from_memory(bytes).context("Unsupported or corrupted image file.")?;
    let luma = to_luma_over_white(decoded);
    decode_pairing_qr_luma(
        usize::try_from(luma.width()).context("Image width exceeds usize.")?,
        usize::try_from(luma.height()).context("Image height exceeds usize.")?,
        luma.as_raw(),
    )
}

fn to_luma_over_white(image: DynamicImage) -> GrayImage {
    if !image.color().has_alpha() {
        return image.to_luma8();
    }
    let rgba: RgbaImage = image.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = GrayImage::new(w, h);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let [r, g, b, a] = pixel.0;
        let alpha = u32::from(a);
        let inv = 255 - alpha;
        let r_w = (u32::from(r) * alpha + 255 * inv) / 255;
        let g_w = (u32::from(g) * alpha + 255 * inv) / 255;
        let b_w = (u32::from(b) * alpha + 255 * inv) / 255;
        // Standard Rec.601 luma matching `image`'s RGB -> Luma8 weights.
        let luma = ((299 * r_w + 587 * g_w + 114 * b_w) / 1000) as u8;
        out.put_pixel(x, y, Luma([luma]));
    }
    out
}

#[allow(dead_code)]
fn encode_dynamic_format(image: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    image.write_to(&mut buf, format)?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{DynamicImage, GrayImage, ImageFormat, Luma, Rgba, RgbaImage};
    use remoters_core::network::{
        Pairing,
        pairing_qr::{PairingQrError, encode_pairing_qr_matrix},
    };

    use super::{decode_pairing_qr_image, encode_pairing_qr_png};

    fn sample_pairing_code() -> String {
        let code = "0".repeat(76);
        assert!(Pairing::parse(&code).is_ok());
        code
    }

    #[test]
    fn encode_png_and_decode_round_trip() {
        let code = sample_pairing_code();
        let png = encode_pairing_qr_png("192.168.1.42:47821", &code, 8).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let decoded = decode_pairing_qr_image(&png).unwrap();
        assert_eq!(decoded.address, "192.168.1.42:47821");
        assert_eq!(decoded.code, code);
    }

    #[test]
    fn decode_supports_jpeg_webp_and_bmp() {
        let code = sample_pairing_code();
        let png = encode_pairing_qr_png("10.0.0.15:47821", &code, 8).unwrap();
        let img = image::load_from_memory(&png).unwrap();

        for format in [ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Bmp] {
            let mut buf = Cursor::new(Vec::new());
            img.write_to(&mut buf, format).unwrap();
            let decoded = decode_pairing_qr_image(buf.get_ref()).unwrap();
            assert_eq!(decoded.address, "10.0.0.15:47821", "format {format:?}");
            assert_eq!(decoded.code, code, "format {format:?}");
        }
    }

    #[test]
    fn decode_supports_transparent_png_and_dark_padded_screenshot() {
        let code = sample_pairing_code();
        let matrix = encode_pairing_qr_matrix("100.64.1.9:47821", &code).unwrap();
        let module_px = 6u32;
        let quiet = 4u32;
        let qr_px = (matrix.width as u32 + quiet * 2) * module_px;

        // 1. Transparent PNG (black QR modules on transparent black background).
        let mut transparent = RgbaImage::from_pixel(qr_px, qr_px, Rgba([0, 0, 0, 0]));
        for my in 0..matrix.width {
            for mx in 0..matrix.width {
                if !matrix.modules[my * matrix.width + mx] {
                    continue;
                }
                let sx = (mx as u32 + quiet) * module_px;
                let sy = (my as u32 + quiet) * module_px;
                for dy in 0..module_px {
                    for dx in 0..module_px {
                        transparent.put_pixel(sx + dx, sy + dy, Rgba([0, 0, 0, 255]));
                    }
                }
            }
        }
        let mut transparent_png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(transparent)
            .write_to(&mut transparent_png, ImageFormat::Png)
            .unwrap();
        let decoded = decode_pairing_qr_image(transparent_png.get_ref()).unwrap();
        assert_eq!(decoded.address, "100.64.1.9:47821");
        assert_eq!(decoded.code, code);

        // 2. Dark-background padded screenshot (dark card outer frame, white quiet zone).
        let pad = 40u32;
        let total = qr_px + pad * 2;
        let mut dark_shot = RgbaImage::from_pixel(total, total, Rgba([22, 24, 29, 255]));
        let qr_png = encode_pairing_qr_png("100.64.1.9:47821", &code, module_px).unwrap();
        let qr_img = image::load_from_memory(&qr_png).unwrap().to_rgba8();
        image::imageops::overlay(&mut dark_shot, &qr_img, i64::from(pad), i64::from(pad));
        let mut dark_png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(dark_shot)
            .write_to(&mut dark_png, ImageFormat::Png)
            .unwrap();
        let decoded = decode_pairing_qr_image(dark_png.get_ref()).unwrap();
        assert_eq!(decoded.address, "100.64.1.9:47821");
        assert_eq!(decoded.code, code);
    }

    #[test]
    fn decode_rejects_non_qr_and_wrong_qr_content_cleanly() {
        assert!(encode_pairing_qr_png("192.168.1.42:47821", &sample_pairing_code(), 0).is_err());
        assert!(decode_pairing_qr_image(b"not an image").is_err());

        // Valid PNG with no QR code -> NoQrFound.
        let blank = GrayImage::from_pixel(160, 160, Luma([240]));
        let mut blank_png = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(blank)
            .write_to(&mut blank_png, ImageFormat::Png)
            .unwrap();
        let err = decode_pairing_qr_image(blank_png.get_ref()).unwrap_err();
        assert_eq!(
            err.downcast_ref::<PairingQrError>(),
            Some(&PairingQrError::NoQrFound)
        );

        // Valid QR PNG containing unrelated URL ("https://example.com") -> InvalidPairingUri.
        const EXAMPLE_QR_ROWS: [&str; 25] = [
            "#######.#.#.#.#...#######",
            "#.....#..##.###.#.#.....#",
            "#.###.#.###..#..#.#.###.#",
            "#.###.#..#..###...#.###.#",
            "#.###.#..#.#..#...#.###.#",
            "#.....#.##.##.#...#.....#",
            "#######.#.#.#.#.#.#######",
            ".........#..#.###........",
            "#.#...##..#####.#..#..#.#",
            "##.###..######.#.###.#.##",
            "#..#.###.###...#.#..###.#",
            ".#..##..######..#..#.#...",
            "...######.#.##.##.##....#",
            ".##.#...###.#..##.##...##",
            "###.###.#...#######..##.#",
            ".......#.#.##.#.##.###...",
            "##..#.##.#...##.#####..#.",
            "........#....##.#...#...#",
            "#######.#.##....#.#.#...#",
            "#.....#......#.##...#..##",
            "#.###.#..#.###.######..##",
            "#.###.#..#..#....#..#.##.",
            "#.###.#.##..######.###.##",
            "#.....#..#.##.#######....",
            "#######.###..##.#.#..#..#",
        ];
        let w = EXAMPLE_QR_ROWS.len();
        let quiet = 4usize;
        let px = 6usize;
        let side = ((w + quiet * 2) * px) as u32;
        let mut wrong_img = GrayImage::from_pixel(side, side, Luma([255]));
        for (my, row) in EXAMPLE_QR_ROWS.iter().enumerate() {
            for (mx, ch) in row.bytes().enumerate() {
                if ch != b'#' {
                    continue;
                }
                for dy in 0..px {
                    for dx in 0..px {
                        wrong_img.put_pixel(
                            ((mx + quiet) * px + dx) as u32,
                            ((my + quiet) * px + dy) as u32,
                            Luma([0]),
                        );
                    }
                }
            }
        }
        let mut wrong_png = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(wrong_img)
            .write_to(&mut wrong_png, ImageFormat::Png)
            .unwrap();
        let err = decode_pairing_qr_image(wrong_png.get_ref()).unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<PairingQrError>(),
                Some(PairingQrError::InvalidPairingUri(_))
            ),
            "expected InvalidPairingUri, got {err:?}"
        );
    }
}
