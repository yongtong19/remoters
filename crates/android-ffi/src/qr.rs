use anyhow::{Context, Result, anyhow, ensure};
use jni::{
    JNIEnv,
    objects::{JByteArray, JClass, JString},
    sys::{jint, jstring},
};
use remoters_core::network::pairing_qr::{PairingUri, decode_pairing_qr_luma};
use serde::Serialize;

use crate::{
    jni_bridge::{make_jstring, read_jstring},
    types::error_json,
};

#[derive(Debug, Serialize)]
struct PairingQrOkResponse {
    ok: bool,
    address: String,
    code: String,
}

fn pairing_qr_ok_json(uri: PairingUri) -> String {
    serde_json::to_string(&PairingQrOkResponse {
        ok: true,
        address: uri.address,
        code: uri.code,
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn decode_pairing_qr_luma_json(width: i32, height: i32, luma: &[u8]) -> String {
    let result = (|| -> Result<PairingUri> {
        ensure!(width > 0 && height > 0, "Image dimensions must be positive.");
        let w = usize::try_from(width).context("Invalid image width.")?;
        let h = usize::try_from(height).context("Invalid image height.")?;
        decode_pairing_qr_luma(w, h, luma)
    })();
    match result {
        Ok(uri) => pairing_qr_ok_json(uri),
        Err(error) => error_json(&error),
    }
}

pub(crate) fn parse_pairing_uri_json(raw: &str) -> String {
    match PairingUri::parse(raw) {
        Ok(uri) => pairing_qr_ok_json(uri),
        Err(error) => error_json(&error),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_decodePairingQrLuma<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    luma: JByteArray<'local>,
    width: jint,
    height: jint,
) -> jstring {
    let json = match (|| -> Result<String> {
        if luma.is_null() {
            return Err(anyhow!("Null luma byte array."));
        }
        let bytes = env
            .convert_byte_array(&luma)
            .context("Failed to read Java luma byte array.")?;
        Ok(decode_pairing_qr_luma_json(width, height, &bytes))
    })() {
        Ok(json) => json,
        Err(error) => error_json(&error),
    };
    make_jstring(&mut env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_parsePairingUri<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    raw: JString<'local>,
) -> jstring {
    let json = match read_jstring(&mut env, &raw) {
        Ok(raw_str) => parse_pairing_uri_json(&raw_str),
        Err(error) => error_json(&error),
    };
    make_jstring(&mut env, &json)
}

#[cfg(test)]
mod tests {
    use remoters_core::network::{
        Pairing,
        pairing_qr::{PairingUri, encode_pairing_qr_matrix},
    };
    use serde_json::Value;

    use super::{decode_pairing_qr_luma_json, parse_pairing_uri_json};

    fn sample_code() -> String {
        // Construct a valid 76-char base62 pairing code directly (all zeros -> 76 '0's).
        let zeros = "0".repeat(76);
        assert!(Pairing::parse(&zeros).is_ok());
        zeros
    }

    #[test]
    fn parse_pairing_uri_json_formats_success_and_error() {
        let code = sample_code();
        let uri = PairingUri::encode("192.168.1.77:47821", &code).unwrap();
        let ok: Value = serde_json::from_str(&parse_pairing_uri_json(&uri)).unwrap();
        assert_eq!(ok["ok"], Value::Bool(true));
        assert_eq!(ok["address"], Value::String("192.168.1.77:47821".to_owned()));
        assert_eq!(ok["code"], Value::String(code.clone()));

        let alias_uri = format!("remoters://pair?addr=10.0.0.4&code={code}");
        let ok_alias: Value = serde_json::from_str(&parse_pairing_uri_json(&alias_uri)).unwrap();
        assert_eq!(ok_alias["ok"], Value::Bool(true));
        assert_eq!(
            ok_alias["address"],
            Value::String("10.0.0.4:47821".to_owned())
        );
        assert_eq!(ok_alias["code"], Value::String(code));

        let bad: Value = serde_json::from_str(&parse_pairing_uri_json("https://example.com")).unwrap();
        assert_eq!(bad["ok"], Value::Bool(false));
        assert!(!bad["error"].as_str().unwrap_or("").is_empty());
    }

    #[test]
    fn decode_pairing_qr_luma_json_round_trips_and_reports_errors() {
        let code = sample_code();
        let matrix = encode_pairing_qr_matrix("100.64.0.18:47821", &code).unwrap();
        let quiet = 4usize;
        let module_px = 6usize;
        let side = (matrix.width + quiet * 2) * module_px;
        let mut luma = vec![255u8; side * side];
        for my in 0..matrix.width {
            for mx in 0..matrix.width {
                if !matrix.modules[my * matrix.width + mx] {
                    continue;
                }
                let sx = (mx + quiet) * module_px;
                let sy = (my + quiet) * module_px;
                for dy in 0..module_px {
                    let row = (sy + dy) * side + sx;
                    luma[row..(row + module_px)].fill(0);
                }
            }
        }

        let side_i32 = i32::try_from(side).unwrap();
        let ok: Value =
            serde_json::from_str(&decode_pairing_qr_luma_json(side_i32, side_i32, &luma)).unwrap();
        assert_eq!(ok["ok"], Value::Bool(true));
        assert_eq!(
            ok["address"],
            Value::String("100.64.0.18:47821".to_owned())
        );
        assert_eq!(ok["code"], Value::String(code));

        let neg: Value =
            serde_json::from_str(&decode_pairing_qr_luma_json(0, 10, &luma)).unwrap();
        assert_eq!(neg["ok"], Value::Bool(false));
        assert!(!neg["error"].as_str().unwrap_or("").is_empty());

        let blank = vec![240u8; 120 * 120];
        let no_qr: Value =
            serde_json::from_str(&decode_pairing_qr_luma_json(120, 120, &blank)).unwrap();
        assert_eq!(no_qr["ok"], Value::Bool(false));
        assert!(
            no_qr["error"]
                .as_str()
                .unwrap_or("")
                .contains("No QR code found")
        );
    }
}
