use anyhow::{Result, anyhow};
use totp_rs::{Algorithm, Builder, Secret, Totp};

pub const TOTP_PERIOD_SECS: u64 = 30;
pub const TOTP_DIGITS: u8 = 6;
pub const TOTP_ISSUER: &str = "Remote.rs";

/// Computes a FIPS 180-4 SHA-1 20-byte digest.
/// Exported so RFC 6455 WebSocket handshakes (`Sec-WebSocket-Accept`) have zero extra dependencies.
pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn parse_secret(secret_b32: &str) -> Result<Secret> {
    let cleaned: String = secret_b32
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '=')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.is_empty() {
        return Err(anyhow!("TOTP secret cannot be empty."));
    }
    Secret::try_from_base32(&cleaned).map_err(|err| anyhow!("Invalid Base32 TOTP secret: {err}"))
}

fn build_totp(secret_b32: &str, account_name: Option<&str>) -> Result<Totp> {
    let secret = parse_secret(secret_b32)?;
    let mut builder = Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_digits(TOTP_DIGITS)
        .with_skew(1)
        .with_step_duration(TOTP_PERIOD_SECS)
        .with_secret(secret);
    if let Some(account) = account_name {
        builder = builder
            .with_issuer(Some(TOTP_ISSUER))
            .with_account_name(account);
    }
    builder
        .build()
        .map_err(|err| anyhow!("Could not construct TOTP instance: {err}"))
}

/// Generates a cryptographically random 160-bit Base32-encoded TOTP secret using `totp-rs`.
pub fn generate_secret() -> Result<String> {
    Ok(Secret::generate().to_base32())
}

/// Builds a standard `otpauth://totp/...` provisioning URI and PNG QR code `data:image/png;base64,...`
/// using `totp-rs`.
pub fn provisioning_material(username: &str, secret: &str) -> Result<(String, String)> {
    let totp = build_totp(secret, Some(username))?;
    let uri = totp
        .to_url()
        .map_err(|err| anyhow!("Could not build otpauth URI: {err}"))?;
    let qr_b64 = totp
        .to_qr_base64()
        .map_err(|err| anyhow!("Could not render TOTP QR code: {err}"))?;
    Ok((uri, format!("data:image/png;base64,{qr_b64}")))
}

/// Builds a standard `otpauth://totp/...` provisioning URI using `totp-rs`.
pub fn otpauth_uri(username: &str, secret: &str) -> Result<String> {
    let totp = build_totp(secret, Some(username))?;
    totp.to_url()
        .map_err(|err| anyhow!("Could not build otpauth URI: {err}"))
}

/// Computes the 6-digit RFC 6238 TOTP code for a Base32 `secret` at `unix_secs`.
pub fn code_at(secret: &str, unix_secs: u64) -> Result<String> {
    let totp = build_totp(secret, None)?;
    Ok(totp.generate(unix_secs).to_string())
}

/// Verifies a 6-digit TOTP `code` against a Base32 `secret` within ±1 time step (±30s).
pub fn verify(secret: &str, code: &str, now_secs: u64) -> Result<bool> {
    let normalized: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if normalized.len() != usize::from(TOTP_DIGITS)
        || !normalized.bytes().all(|b| b.is_ascii_digit())
    {
        return Ok(false);
    }
    let totp = build_totp(secret, None)?;
    Ok(totp.check(&normalized, now_secs).is_some())
}

#[cfg(test)]
mod tests {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use totp_rs::{Algorithm, Builder, Secret};

    use super::{
        code_at, generate_secret, otpauth_uri, provisioning_material, sha1_digest, verify,
    };

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha1_rfc_and_websocket_accept_vectors() {
        assert_eq!(
            to_hex(&sha1_digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            to_hex(&sha1_digest(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // RFC 6455 WebSocket accept vector
        let ws_key = b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
        assert_eq!(
            STANDARD.encode(sha1_digest(ws_key)),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn rfc6238_sha1_test_vectors_and_window_verify() {
        // RFC 6238 Appendix B ASCII test secret for SHA-1: "12345678901234567890"
        let raw_secret = b"12345678901234567890";
        let secret = Secret::from(raw_secret.to_vec());
        let b32_secret = secret.to_base32();
        assert_eq!(b32_secret, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");

        // 8-digit RFC 6238 Appendix B test vectors via totp-rs
        let totp8 = Builder::new()
            .with_algorithm(Algorithm::SHA1)
            .with_digits(8)
            .with_skew(1)
            .with_step_duration(30)
            .with_secret(secret)
            .build()
            .unwrap();
        assert_eq!(totp8.generate(59).to_string(), "94287082");
        assert_eq!(totp8.generate(1_111_111_109).to_string(), "07081804");
        assert_eq!(totp8.generate(1_111_111_111).to_string(), "14050471");
        assert_eq!(totp8.generate(1_234_567_890).to_string(), "89005924");
        assert_eq!(totp8.generate(2_000_000_000).to_string(), "69279037");

        // 6-digit TOTP verify within ±1 30s window
        let code_t0 = code_at(&b32_secret, 1_234_567_890).unwrap();
        assert_eq!(code_t0, "005924");
        assert!(verify(&b32_secret, &code_t0, 1_234_567_890).unwrap());
        assert!(verify(&b32_secret, "005-924", 1_234_567_890 + 30).unwrap());
        assert!(verify(&b32_secret, &code_t0, 1_234_567_890 - 30).unwrap());
        assert!(!verify(&b32_secret, &code_t0, 1_234_567_890 + 60).unwrap());
        assert!(!verify(&b32_secret, "000000", 1_234_567_890).unwrap());
        assert!(!verify(&b32_secret, "12345", 1_234_567_890).unwrap());
    }

    #[test]
    fn generates_secret_otpauth_uri_and_valid_png_qr_data_url() {
        let secret = generate_secret().unwrap();
        assert_eq!(secret.len(), 32);

        let (uri, qr_data_url) = provisioning_material("alice@local", &secret).unwrap();
        assert_eq!(uri, otpauth_uri("alice@local", &secret).unwrap());
        assert!(uri.starts_with("otpauth://totp/Remote.rs:alice%40local?"));
        assert!(uri.contains(&format!("secret={secret}")));
        assert!(uri.contains("issuer=Remote.rs"));

        let b64 = qr_data_url
            .strip_prefix("data:image/png;base64,")
            .expect("QR data URL must use PNG base64 prefix");
        let png_bytes = STANDARD.decode(b64).expect("QR base64 must decode");
        assert!(
            png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            "decoded QR payload must be a valid PNG image"
        );
    }
}
