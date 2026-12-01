use std::fmt;

use anyhow::{Result, anyhow};
use qrcode::{Color, EcLevel, QrCode};

use super::{Pairing, endpoint};

const CANONICAL_SCHEME: &str = "remoters";
const CANONICAL_HOST: &str = "connect";
const ALIAS_HOST: &str = "pair";

/// Typed error for pairing URI parsing and QR image decoding so callers can
/// distinguish "no QR found in image" from "QR found, but payload is not a
/// valid Remote.rs pairing URI".
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairingQrError {
    /// No readable QR code was detected in the supplied image buffer.
    NoQrFound,
    /// Image dimensions are zero or do not match the grayscale buffer length.
    InvalidImageDimensions,
    /// A URI or decoded QR payload failed Remote.rs pairing validation.
    InvalidPairingUri(String),
}

impl fmt::Display for PairingQrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoQrFound => write!(f, "No QR code found in the image."),
            Self::InvalidImageDimensions => {
                write!(f, "Image dimensions do not match the grayscale buffer.")
            }
            Self::InvalidPairingUri(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for PairingQrError {}

/// Validated pairing endpoint (`host:port`) and pairing code extracted from or
/// encoded into a `remoters://connect` pairing URI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairingUri {
    pub address: String,
    pub code: String,
}

impl PairingUri {
    /// Validates `address` and `code` and encodes them into the canonical
    /// `remoters://connect?address=<url-encoded>&code=<trimmed>` URI.
    pub fn encode(address: &str, code: &str) -> Result<String> {
        let parsed_addr = endpoint(address)?;
        let _ = Pairing::parse(code)?;
        let canonical_addr = parsed_addr.to_string();
        let trimmed_code = code.trim();
        Ok(format!(
            "{CANONICAL_SCHEME}://{CANONICAL_HOST}?address={}&code={}",
            percent_encode_component(&canonical_addr),
            percent_encode_component(trimmed_code),
        ))
    }

    /// Parses a `remoters://connect?...` or `remoters://pair?...` URI,
    /// accepting `address` or `addr` query keys and validating both fields.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(PairingQrError::InvalidPairingUri("Empty pairing URI.".to_owned()).into());
        }

        let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
        let Some((scheme, rest)) = without_fragment.split_once("://") else {
            return Err(PairingQrError::InvalidPairingUri(
                "Pairing URI must start with remoters://.".to_owned(),
            )
            .into());
        };
        if !scheme.eq_ignore_ascii_case(CANONICAL_SCHEME) {
            return Err(PairingQrError::InvalidPairingUri(format!(
                "Unsupported URI scheme `{scheme}`."
            ))
            .into());
        }

        let Some((authority_and_path, query)) = rest.split_once('?') else {
            return Err(PairingQrError::InvalidPairingUri(
                "Pairing URI is missing query parameters.".to_owned(),
            )
            .into());
        };

        let host = authority_and_path.strip_suffix('/').unwrap_or(authority_and_path);
        if !host.eq_ignore_ascii_case(CANONICAL_HOST) && !host.eq_ignore_ascii_case(ALIAS_HOST) {
            return Err(PairingQrError::InvalidPairingUri(format!(
                "Unsupported pairing URI host `{host}`."
            ))
            .into());
        }

        let mut address_param: Option<String> = None;
        let mut addr_alias_param: Option<String> = None;
        let mut code_param: Option<String> = None;

        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
            let key = percent_decode_component(raw_key).map_err(|msg| {
                PairingQrError::InvalidPairingUri(format!("Invalid query key encoding: {msg}"))
            })?;
            let val = percent_decode_component(raw_val).map_err(|msg| {
                PairingQrError::InvalidPairingUri(format!("Invalid query value encoding: {msg}"))
            })?;
            let trimmed_val = val.trim();
            if trimmed_val.is_empty() {
                continue;
            }
            match key.as_str() {
                "address" => {
                    if address_param.is_none() {
                        address_param = Some(trimmed_val.to_owned());
                    }
                }
                "addr" => {
                    if addr_alias_param.is_none() {
                        addr_alias_param = Some(trimmed_val.to_owned());
                    }
                }
                "code" => {
                    if code_param.is_none() {
                        code_param = Some(trimmed_val.to_owned());
                    }
                }
                _ => {}
            }
        }

        let raw_address = address_param.or(addr_alias_param).ok_or_else(|| {
            PairingQrError::InvalidPairingUri(
                "Pairing URI is missing the `address` parameter.".to_owned(),
            )
        })?;
        let raw_code = code_param.ok_or_else(|| {
            PairingQrError::InvalidPairingUri(
                "Pairing URI is missing the `code` parameter.".to_owned(),
            )
        })?;

        let parsed_addr = endpoint(&raw_address)
            .map_err(|err| PairingQrError::InvalidPairingUri(err.to_string()))?;
        let _ = Pairing::parse(&raw_code)
            .map_err(|err| PairingQrError::InvalidPairingUri(err.to_string()))?;

        Ok(Self {
            address: parsed_addr.to_string(),
            code: raw_code,
        })
    }
}

/// Square row-major QR module matrix without quiet-zone padding (`true` = dark).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QrMatrix {
    pub width: usize,
    pub modules: Vec<bool>,
}

/// Validates `(address, code)`, encodes the canonical pairing URI, and returns
/// the resulting QR code matrix (`EcLevel::M`, row-major, no quiet zone).
pub fn encode_pairing_qr_matrix(address: &str, code: &str) -> Result<QrMatrix> {
    let uri = PairingUri::encode(address, code)?;
    let qr = QrCode::with_error_correction_level(uri.as_bytes(), EcLevel::M)
        .map_err(|err| anyhow!("Failed to encode pairing QR matrix: {err}"))?;
    let width = qr.width();
    let modules = qr
        .into_colors()
        .into_iter()
        .map(|color| color != Color::Light)
        .collect();
    Ok(QrMatrix { width, modules })
}

/// Detects and decodes a Remote.rs pairing QR code from an 8-bit grayscale
/// (`luma`) buffer of size `width * height`.
pub fn decode_pairing_qr_luma(width: usize, height: usize, luma: &[u8]) -> Result<PairingUri> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(luma.len()) {
        return Err(PairingQrError::InvalidImageDimensions.into());
    }

    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| luma[y * width + x]);
    let grids = prepared.detect_grids();
    if grids.is_empty() {
        return Err(PairingQrError::NoQrFound.into());
    }

    let mut invalid_uri_reason: Option<String> = None;
    for grid in grids {
        if let Ok((_meta, content)) = grid.decode() {
            match PairingUri::parse(&content) {
                Ok(uri) => return Ok(uri),
                Err(err) => {
                    invalid_uri_reason.get_or_insert_with(|| err.to_string());
                }
            }
        }
    }

    if let Some(reason) = invalid_uri_reason {
        Err(PairingQrError::InvalidPairingUri(reason).into())
    } else {
        Err(PairingQrError::NoQrFound.into())
    }
}

fn percent_encode_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0x0f)] as char);
        }
    }
    out
}

fn percent_decode_component(input: &str) -> std::result::Result<String, &'static str> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("truncated percent-escape");
            }
            let hi = hex_nibble(bytes[i + 1]).ok_or("invalid hex escape")?;
            let lo = hex_nibble(bytes[i + 2]).ok_or("invalid hex escape")?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid UTF-8")
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use qrcode::QrCode;

    use super::{PairingQrError, PairingUri, QrMatrix, decode_pairing_qr_luma, encode_pairing_qr_matrix};
    use crate::network::Pairing;

    fn sample_pairing_code() -> String {
        let (pairing, _, _) = Pairing::identity().expect("pairing identity");
        pairing.code()
    }

    fn render_matrix_luma(
        matrix: &QrMatrix,
        module_px: usize,
        quiet_modules: usize,
        outer_pad_px: usize,
        outer_bg: u8,
    ) -> (usize, usize, Vec<u8>) {
        let qr_modules = matrix.width + quiet_modules * 2;
        let qr_px = qr_modules * module_px;
        let total_px = qr_px + outer_pad_px * 2;
        let mut luma = vec![outer_bg; total_px * total_px];

        // Fill white quiet-zone card inside outer padding.
        for y in outer_pad_px..(outer_pad_px + qr_px) {
            let row_start = y * total_px + outer_pad_px;
            luma[row_start..(row_start + qr_px)].fill(255);
        }

        for my in 0..matrix.width {
            for mx in 0..matrix.width {
                if !matrix.modules[my * matrix.width + mx] {
                    continue;
                }
                let start_x = outer_pad_px + (mx + quiet_modules) * module_px;
                let start_y = outer_pad_px + (my + quiet_modules) * module_px;
                for dy in 0..module_px {
                    let row_start = (start_y + dy) * total_px + start_x;
                    luma[row_start..(row_start + module_px)].fill(0);
                }
            }
        }
        (total_px, total_px, luma)
    }

    fn render_raw_text_qr_luma(text: &str, module_px: usize, quiet_modules: usize) -> (usize, usize, Vec<u8>) {
        let qr = QrCode::new(text.as_bytes()).expect("encode text qr");
        let width = qr.width();
        let modules = qr
            .into_colors()
            .into_iter()
            .map(|c| c != qrcode::Color::Light)
            .collect();
        render_matrix_luma(&QrMatrix { width, modules }, module_px, quiet_modules, 0, 255)
    }

    #[test]
    fn pairing_uri_round_trips_and_normalizes_default_port() {
        let code = sample_pairing_code();
        let encoded = PairingUri::encode(" 192.168.1.50 ", &format!(" {code} ")).unwrap();
        assert_eq!(
            encoded,
            format!("remoters://connect?address=192.168.1.50%3A47821&code={code}")
        );

        let parsed = PairingUri::parse(&encoded).unwrap();
        assert_eq!(
            parsed,
            PairingUri {
                address: "192.168.1.50:47821".to_owned(),
                code,
            }
        );
    }

    #[test]
    fn pairing_uri_accepts_pair_host_and_addr_alias() {
        let code = sample_pairing_code();
        let raw = format!("  REMOTERS://PAIR/?foo=bar&addr=100.64.0.12:48000&code={code}#fragment  ");
        let parsed = PairingUri::parse(&raw).unwrap();
        assert_eq!(parsed.address, "100.64.0.12:48000");
        assert_eq!(parsed.code, code);
    }

    #[test]
    fn pairing_uri_rejects_invalid_address_code_or_scheme() {
        let code = sample_pairing_code();
        // Public IP rejected by endpoint().
        assert!(PairingUri::encode("8.8.8.8:47821", &code).is_err());
        // Port 0 rejected.
        assert!(PairingUri::encode("192.168.1.10:0", &code).is_err());
        // Invalid pairing code rejected.
        assert!(PairingUri::encode("192.168.1.10:47821", "not-a-valid-code").is_err());

        for bad in [
            "",
            "https://example.com?address=192.168.1.10:47821&code=abc",
            "remoters://other?address=192.168.1.10:47821&code=abc",
            &format!("remoters://connect?address=8.8.8.8:47821&code={code}"),
            &format!("remoters://connect?address=192.168.1.10:47821"),
            &format!("remoters://connect?code={code}"),
            "remoters://connect?address=192.168.1.10:47821&code=bad",
        ] {
            let err = PairingUri::parse(bad).unwrap_err();
            assert!(
                matches!(err.downcast_ref::<PairingQrError>(), Some(PairingQrError::InvalidPairingUri(_))),
                "expected InvalidPairingUri for {bad:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn qr_matrix_and_luma_round_trip() {
        let code = sample_pairing_code();
        let matrix = encode_pairing_qr_matrix("192.168.10.25:47821", &code).unwrap();
        assert_eq!(matrix.modules.len(), matrix.width * matrix.width);
        assert!(matrix.width >= 21);

        let (w, h, luma) = render_matrix_luma(&matrix, 6, 4, 0, 255);
        let decoded = decode_pairing_qr_luma(w, h, &luma).unwrap();
        assert_eq!(decoded.address, "192.168.10.25:47821");
        assert_eq!(decoded.code, code);
    }

    #[test]
    fn decodes_qr_from_dark_background_padded_screenshot() {
        let code = sample_pairing_code();
        let matrix = encode_pairing_qr_matrix("10.0.0.8:47821", &code).unwrap();
        // Dark-mode UI background (#18181B -> luma ~24) around a white quiet-zone card.
        let (w, h, luma) = render_matrix_luma(&matrix, 6, 4, 48, 24);
        let decoded = decode_pairing_qr_luma(w, h, &luma).unwrap();
        assert_eq!(decoded.address, "10.0.0.8:47821");
        assert_eq!(decoded.code, code);
    }

    #[test]
    fn decode_distinguishes_no_qr_from_invalid_pairing_uri() {
        // Non-QR flat grayscale buffer -> NoQrFound.
        let blank = vec![240u8; 200 * 200];
        let err = decode_pairing_qr_luma(200, 200, &blank).unwrap_err();
        assert_eq!(
            err.downcast_ref::<PairingQrError>(),
            Some(&PairingQrError::NoQrFound)
        );

        // Wrong-content QR -> InvalidPairingUri.
        let (w, h, luma) = render_raw_text_qr_luma("https://example.com/not-remoters", 6, 4);
        let err = decode_pairing_qr_luma(w, h, &luma).unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<PairingQrError>(),
                Some(PairingQrError::InvalidPairingUri(_))
            ),
            "expected InvalidPairingUri, got {err:?}"
        );

        // Dimension mismatch -> InvalidImageDimensions.
        let dim_err = decode_pairing_qr_luma(10, 10, &[255u8; 99]).unwrap_err();
        assert_eq!(
            dim_err.downcast_ref::<PairingQrError>(),
            Some(&PairingQrError::InvalidImageDimensions)
        );
    }
}
