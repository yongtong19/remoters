use anyhow::{Result, anyhow};
use remoters_core::account::encode_path_segment;
use subtle::ConstantTimeEq;

pub const TOTP_PERIOD_SECS: u64 = 30;
pub const TOTP_DIGITS: u32 = 6;
const SECRET_BYTES: usize = 20;
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Computes a FIPS 180-4 SHA-1 20-byte digest.
/// Exported so RFC 6455 WebSocket handshakes and RFC 6238 TOTP share zero-dependency SHA-1.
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

/// Computes RFC 2104 HMAC-SHA1.
pub fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha1_digest(key);
        key_block[..20].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad_msg = Vec::with_capacity(64 + message.len());
    for &b in &key_block {
        ipad_msg.push(b ^ 0x36);
    }
    ipad_msg.extend_from_slice(message);
    let inner = sha1_digest(&ipad_msg);

    let mut opad_msg = [0u8; 64 + 20];
    for (i, &b) in key_block.iter().enumerate() {
        opad_msg[i] = b ^ 0x5c;
    }
    opad_msg[64..].copy_from_slice(&inner);
    sha1_digest(&opad_msg)
}

/// Encodes bytes as unpadded uppercase RFC 4648 Base32.
pub fn base32_encode(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity((input.len() * 8).div_ceil(5));
    let mut buffer: u16 = 0;
    let mut bits: u8 = 0;
    for &byte in input {
        buffer = (buffer << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 0x1f) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

/// Decodes RFC 4648 Base32 (case-insensitive, ignoring spaces, hyphens, and `=` padding).
pub fn base32_decode(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    for ch in input.bytes() {
        if ch == b'=' || ch == b' ' || ch == b'-' || ch == b'\t' || ch == b'\n' || ch == b'\r' {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            b'A'..=b'Z' => ch.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => ch - b'2' + 26,
            _ => return Err(anyhow!("Invalid Base32 character in TOTP secret.")),
        };
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        return Err(anyhow!("TOTP secret cannot be empty."));
    }
    Ok(out)
}

/// Generates a random 160-bit Base32-encoded TOTP secret (compatible with Google Authenticator / 1Password / Authy).
pub fn generate_secret() -> Result<String> {
    let mut bytes = [0u8; SECRET_BYTES];
    getrandom::fill(&mut bytes).map_err(|err| anyhow!("TOTP RNG unavailable: {err}"))?;
    Ok(base32_encode(&bytes))
}

/// Builds a standard `otpauth://totp/...` provisioning URI.
pub fn otpauth_uri(username: &str, secret: &str) -> String {
    let encoded_user = encode_path_segment(username);
    format!(
        "otpauth://totp/Remote.rs:{encoded_user}?secret={secret}&issuer=Remote.rs&algorithm=SHA1&digits={TOTP_DIGITS}&period={TOTP_PERIOD_SECS}"
    )
}

/// Computes an RFC 4226 / RFC 6238 HOTP/TOTP numeric code with `digits` digits.
pub fn totp_raw_code(secret_bytes: &[u8], counter: u64, digits: u32) -> String {
    let mac = hmac_sha1(secret_bytes, &counter.to_be_bytes());
    let offset = (mac[19] & 0x0f) as usize;
    let binary = ((u32::from(mac[offset]) & 0x7f) << 24)
        | (u32::from(mac[offset + 1]) << 16)
        | (u32::from(mac[offset + 2]) << 8)
        | u32::from(mac[offset + 3]);
    let modulo = 10u32.pow(digits);
    let code = binary % modulo;
    format!("{code:0width$}", width = digits as usize)
}

/// Computes the 6-digit RFC 6238 TOTP code for a Base32 `secret` at `unix_secs`.
pub fn code_at(secret: &str, unix_secs: u64) -> Result<String> {
    let secret_bytes = base32_decode(secret)?;
    let counter = unix_secs / TOTP_PERIOD_SECS;
    Ok(totp_raw_code(&secret_bytes, counter, TOTP_DIGITS))
}

/// Verifies a 6-digit TOTP `code` against a Base32 `secret` within ±1 time step (±30s).
pub fn verify(secret: &str, code: &str, now_secs: u64) -> Result<bool> {
    let normalized: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if normalized.len() != TOTP_DIGITS as usize || !normalized.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(false);
    }

    let secret_bytes = base32_decode(secret)?;
    let current_step = now_secs / TOTP_PERIOD_SECS;
    let candidate = normalized.as_bytes();
    let mut matched = false;

    for offset in [-1i64, 0, 1] {
        let Some(step) = current_step.checked_add_signed(offset) else {
            continue;
        };
        let expected = totp_raw_code(&secret_bytes, step, TOTP_DIGITS);
        if bool::from(expected.as_bytes().ct_eq(candidate)) {
            matched = true;
        }
    }
    Ok(matched)
}

#[cfg(test)]
mod tests {
    use super::{
        base32_decode, base32_encode, code_at, generate_secret, hmac_sha1, otpauth_uri,
        sha1_digest, totp_raw_code, verify,
    };

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha1_and_hmac_sha1_rfc_vectors() {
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
        let digest = sha1_digest(ws_key);
        use base64::{Engine, engine::general_purpose::STANDARD};
        assert_eq!(STANDARD.encode(digest), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");

        // RFC 2202 HMAC-SHA1 test case 2
        assert_eq!(
            to_hex(&hmac_sha1(b"Jefe", b"what do ya want for nothing?")),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
    }

    #[test]
    fn base32_round_trip_and_rfc_vectors() {
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_decode("MZXW6YTBOI======").unwrap(), b"foobar");
        assert_eq!(base32_decode("mzxw-6ytb oi").unwrap(), b"foobar");
        assert!(base32_decode("INVALID!1890").is_err());
    }

    #[test]
    fn rfc6238_sha1_test_vectors_and_window_verify() {
        // RFC 6238 Appendix B ASCII test secret for SHA-1: "12345678901234567890"
        let raw_secret = b"12345678901234567890";
        let b32_secret = base32_encode(raw_secret);
        assert_eq!(b32_secret, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");

        // 8-digit RFC 6238 test vectors
        assert_eq!(totp_raw_code(raw_secret, 59 / 30, 8), "94287082");
        assert_eq!(totp_raw_code(raw_secret, 1_111_111_109 / 30, 8), "07081804");
        assert_eq!(totp_raw_code(raw_secret, 1_111_111_111 / 30, 8), "14050471");
        assert_eq!(totp_raw_code(raw_secret, 1_234_567_890 / 30, 8), "89005924");
        assert_eq!(totp_raw_code(raw_secret, 2_000_000_000 / 30, 8), "69279037");

        // 6-digit TOTP verify within ±1 30s window
        let code_t0 = code_at(&b32_secret, 1_234_567_890).unwrap();
        assert_eq!(code_t0, "005924");
        assert!(verify(&b32_secret, &code_t0, 1_234_567_890).unwrap());
        assert!(verify(&b32_secret, &code_t0, 1_234_567_890 + 30).unwrap());
        assert!(verify(&b32_secret, &code_t0, 1_234_567_890 - 30).unwrap());
        assert!(!verify(&b32_secret, &code_t0, 1_234_567_890 + 60).unwrap());
        assert!(!verify(&b32_secret, "000000", 1_234_567_890).unwrap());
        assert!(!verify(&b32_secret, "12345", 1_234_567_890).unwrap());
    }

    #[test]
    fn generates_secret_and_otpauth_uri() {
        let secret = generate_secret().unwrap();
        assert_eq!(secret.len(), 32);
        let uri = otpauth_uri("alice@local", &secret);
        assert!(uri.starts_with("otpauth://totp/Remote.rs:alice%40local?secret="));
        assert!(uri.contains(&format!("secret={secret}")));
        assert!(uri.contains("issuer=Remote.rs"));
    }
}
