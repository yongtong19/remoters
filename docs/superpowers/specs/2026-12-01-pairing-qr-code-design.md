# Pairing QR Code Design

Date: 2026-12-01
Status: Proposed / Core Foundation

## 1. Overview

Remote.rs supports manual peer-to-peer pairing using a host IPv4 endpoint (`address`, defaulting to port `47821`) and a 76-character Base62 `Pairing` code (encoding the host TLS certificate SHA-256 fingerprint and 24-byte pairing secret). Typing or copy-pasting both fields across devices—especially from desktop to mobile or vice versa—is error-prone.

This specification defines a canonical pairing URI and QR code exchange format across all Remote.rs clients:

- **GPUI Desktop** (`crates/desktop` + `crates/desktop-engine`)
- **macOS Native SwiftUI** (`apps/macos`)
- **Android** (`android/` + `crates/android-ffi`)
- **Web PWA** (`web/`)

The design uses pure-Rust QR encoding (`qrcode`) and decoding (`rqrr`) in `crates/core` so desktop, Android, and shared Rust tooling share one validated implementation without adding any native C/C++ libraries or new Android Maven dependencies.

## 2. Canonical URI Specification

### 2.1 Format

Canonical emitted URI:

```text
remoters://connect?address=<url-encoded>&code=<trimmed>
```

Example (using RFC 5737 / private LAN fixture values):

```text
remoters://connect?address=192.168.1.50%3A47821&code=0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789AB
```

### 2.2 Compatibility & Accepted Aliases

1. **Android Deep Link Compatibility**: `android/app/src/main/AndroidManifest.xml` already registers an `ACTION_VIEW` intent filter for `scheme="remoters"`, `host="connect"`. Emitting `remoters://connect?...` ensures system camera apps, QR scanners, and browsers launch `MainActivity` directly on Android.
2. **Parser Tolerance (`PairingUri::parse`)**:
   - Accepts `remoters://connect?...` (canonical) and `remoters://pair?...` (alias), case-insensitive on scheme and host, with optional `/` before `?`.
   - Trims leading and trailing whitespace around the URI and around parameter values.
   - Accepts query parameter `address` (canonical) or `addr` (alias) for the host endpoint, and `code` for the pairing code.
   - Percent-decodes query values so both `192.168.1.50%3A47821` and `192.168.1.50:47821` parse identically.
   - Ignores unknown extra query parameters and any trailing `#fragment` so future metadata parameters remain backwards-compatible.
3. **Validation**:
   - `address` is validated with `remoters_core::network::endpoint(address)` (private, loopback, link-local, or CGNAT `100.64.0.0/10` IPv4 address, port `1..=65535` or defaulted to `47821`). Normalized output is canonical `ip:port`.
   - `code` is validated with `remoters_core::network::Pairing::parse(code)` (76-char Base62 or legacy 75-char URL-safe unpadded Base64).

## 3. Safety & UX Invariant: Auto-Fill Only, Never Auto-Connect

Decoding a QR code or opening a `remoters://connect?...` URI **MUST ONLY** populate the Connect form's host address and pairing code fields and show a confirmation notice (e.g. `qr_filled_notice`).

Clients **MUST NEVER** automatically initiate a connection upon scanning, pasting, dropping, uploading, or receiving a deep-link QR payload:

- Prevents accidental or unauthorized outbound connections from untrusted images, clipboard contents, or external deep links.
- Gives the user an opportunity to inspect the target IP/port, toggle **View only**, or adjust stream quality before pressing **Connect**.

## 4. Shared Rust Architecture

### 4.1 `crates/core` (`remoters_core::network::pairing_qr`)

Dependencies (pure-Rust, `default-features = false` so `image` is not pulled into `core` or `android-ffi`):
- `qrcode` (QR matrix generation, Error Correction Level `M`)
- `rqrr` (grayscale adaptive thresholding + QR grid detection + Reed-Solomon decode)

Public API:
- `PairingUri { pub address: String, pub code: String }`
  - `PairingUri::encode(address: &str, code: &str) -> Result<String>`
  - `PairingUri::parse(raw: &str) -> Result<Self>`
- `QrMatrix { pub width: usize, pub modules: Vec<bool> }`
  - `encode_pairing_qr_matrix(address: &str, code: &str) -> Result<QrMatrix>`
- `decode_pairing_qr_luma(width: usize, height: usize, luma: &[u8]) -> Result<PairingUri>`
  - Uses `rqrr::PreparedImage::prepare_from_greyscale`.
  - Cleanly distinguishes `PairingQrError::NoQrFound` (no readable QR symbol in image), `PairingQrError::InvalidImageDimensions`, and `PairingQrError::InvalidPairingUri` (QR decoded to non-Remoters or invalid URI payload).

### 4.2 `crates/desktop-engine` (`remoters_desktop_engine::qr` + `i18n`)

Dependencies:
- `image` crate features expanded to `["png", "jpeg", "webp", "bmp"]` (still `default-features = false`).

Public API (`crates/desktop-engine/src/qr.rs`):
- `encode_pairing_qr_png(address: &str, code: &str, module_px: u32) -> Result<Vec<u8>>`
  - Renders a crisp black-on-white PNG with a 4-module white quiet zone on all four sides.
- `decode_pairing_qr_image(bytes: &[u8]) -> Result<PairingUri>`
  - Decodes PNG, JPEG, WebP, or BMP bytes via `image::load_from_memory`, composites alpha over white when an alpha channel is present, converts to `Luma8`, and delegates to `decode_pairing_qr_luma`.

Localization (`crates/desktop-engine/src/i18n.rs` + `{en,zh_cn,es,fr,ja,ko}.rs`):
- `pairing_qr`, `pairing_qr_hint`, `copy_qr_code`, `qr_code_copied`, `paste_qr_code`, `upload_qr_image`, `qr_drop_hint`, `qr_filled_notice`, `err_qr_no_clipboard_image`, `err_qr_not_found`, `err_qr_invalid_payload`.

### 4.3 `crates/android-ffi` (`crates/android-ffi/src/qr.rs`)

Zero `image` crate dependency: Android decodes bitmaps/images natively using `android.graphics.Bitmap` / `BitmapFactory` / `ImageDecoder` and extracts 8-bit grayscale (`luma`) bytes in Kotlin before calling JNI.

Exported JNI entry points on `com.remoters.android.nativebridge.NativeBridge`:
- `decodePairingQrLuma(luma: ByteArray, width: Int, height: Int): String`
- `parsePairingUri(raw: String): String`

Both return a compact JSON envelope:
- Success: `{"ok":true,"address":"<ip:port>","code":"<pairing_code>"}`
- Failure: `{"ok":false,"error":"<human-readable message>"}`

## 5. Per-Platform Integration Plan

### 5.1 GPUI Desktop (`crates/desktop`)
- **Share Invitation Card**: Render the QR code directly from `QrMatrix` (or PNG bytes) with a 4-module white quiet zone when sharing is active, rotating automatically when the pairing code rotates, plus a **Copy QR** button copying the PNG to the system clipboard.
- **Connect Panel**: Provide **Paste QR** (clipboard image or `remoters://` text), **Upload QR image** (file dialog for PNG/JPG/WebP/BMP), and drag-and-drop image/file support calling `decode_pairing_qr_image` / `PairingUri::parse`. Auto-fill address & code only.

### 5.2 macOS Native (`apps/macos`)
- Uses CoreImage (`CIQRCodeGenerator` for crisp nearest-neighbor QR rendering/PNG export, `CIDetectorTypeQRCode` for image decoding) plus matching `remoters://connect` URI encode/parse logic in `PairingQrCodec.swift`.
- Share card displays the QR code + Copy QR (`NSPasteboard` PNG); Connect form supports Paste QR, Upload QR Image (`NSOpenPanel`), and `.onDrop(of: [.fileURL, .image])`. Auto-fill only.

### 5.3 Android (`android/`)
- **Zero new Maven dependencies** (no MLKit, no ZXing): QR image decoding from gallery/screenshot/clipboard uses `BitmapFactory`/`ImageDecoder` -> grayscale luma -> `NativeBridge.decodePairingQrLuma`, and incoming `remoters://connect?...` deep links in `MainActivity` use `NativeBridge.parsePairingUri`.
- If a host share card is shown or exported, `QrMatrix` or Android bitmap rendering follows the same canonical URI. Auto-fill only on Connect tab.

### 5.4 Web PWA (`web/`)
- Uses the same canonical `remoters://connect?address=<host:port>&code=<pairing_code>` format (and accepts `remoters://pair` + `addr=` on input).
- Share / WebRTC invitation views render the QR code cleanly on a white quiet-zone card, and Connect supports image upload / paste / drop decoding or URI parsing, strictly auto-filling fields without auto-connecting.

## 6. Error Handling & Edge Cases

- **No QR found vs. Invalid payload**: Non-QR images or unreadable symbols return `PairingQrError::NoQrFound` (`err_qr_not_found`); valid QR codes carrying unrelated URLs/text or invalid IP/code values return `PairingQrError::InvalidPairingUri` (`err_qr_invalid_payload`).
- **Dark-mode screenshots**: `rqrr`'s adaptive local thresholding combined with a white quiet zone around the QR symbol ensures QR codes cropped from dark-themed desktop/mobile UIs decode reliably.
- **Transparent PNGs**: Alpha-bearing images are composited onto white prior to luma conversion so dark modules on a transparent background remain readable.
- **No auto-connect**: Verified in UI/state layers across all clients.
