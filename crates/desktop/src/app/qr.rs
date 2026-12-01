use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{ClipboardItem, Context, Focusable, Keystroke, PathPromptOptions, RenderImage, Window};
use remoters_core::{
    network::pairing_qr::{PairingQrError, PairingUri},
    session::{ClipboardData, ClipboardImageFormat},
};
use remoters_desktop_engine::qr::{decode_pairing_qr_image, encode_pairing_qr_png};

use crate::{clipboard, i18n, preview::decode_png_to_render_image};

use super::state::{ActiveTab, Desktop, Role, resolve_service_display_endpoint};

pub(crate) const SHARE_QR_MODULE_PX: u32 = 8;
const MAX_QR_IMAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;
const SUPPORTED_QR_IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "bmp"];
const PAIRING_URI_SCHEME_PREFIX: &str = "remoters://";

pub(crate) struct ShareQrCache {
    pub(crate) address: String,
    pub(crate) code: String,
    pub(crate) png_bytes: Vec<u8>,
    pub(crate) image: Arc<RenderImage>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct FixtureShareInvite {
    pub(crate) address: String,
    pub(crate) code: String,
    pub(crate) display_summary: String,
    pub(crate) active_format: Option<(u16, u16, u16)>,
    pub(crate) discoverable_on_lan: bool,
    pub(crate) view_only: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QrDecodeFailure {
    NoClipboardPayload,
    NotFound,
    InvalidPayload,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ClipboardQrPayload {
    File(PathBuf),
    ImageBytes(Vec<u8>),
    UriText(String),
    None,
}

pub(crate) fn update_share_qr_cache(
    cache: &mut Option<ShareQrCache>,
    target: Option<(&str, &str)>,
) -> Option<Arc<RenderImage>> {
    let Some((address, code)) = target else {
        return cache.take().map(|old| old.image);
    };
    if let Some(existing) = cache.as_ref()
        && existing.address == address
        && existing.code == code
    {
        return None;
    }

    let old = cache.take().map(|prev| prev.image);
    if let Some(next) = build_share_qr_cache(address, code) {
        *cache = Some(next);
    }
    old
}

fn build_share_qr_cache(address: &str, code: &str) -> Option<ShareQrCache> {
    let png_bytes = encode_pairing_qr_png(address, code, SHARE_QR_MODULE_PX).ok()?;
    let (image, width, height) = decode_png_to_render_image(&png_bytes)?;
    Some(ShareQrCache {
        address: address.to_owned(),
        code: code.to_owned(),
        png_bytes,
        image,
        width,
        height,
    })
}

pub(crate) fn is_supported_qr_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            SUPPORTED_QR_IMAGE_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

pub(crate) fn select_dropped_qr_path(paths: &[PathBuf]) -> Option<PathBuf> {
    paths
        .iter()
        .find(|path| is_supported_qr_image_path(path))
        .or_else(|| paths.first())
        .cloned()
}

pub(crate) fn is_pairing_uri_text(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed
        .get(..PAIRING_URI_SCHEME_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PAIRING_URI_SCHEME_PREFIX))
}

pub(crate) fn is_paste_keystroke(keystroke: &Keystroke) -> bool {
    if !keystroke.key.eq_ignore_ascii_case("v") {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        keystroke.modifiers.platform
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.shift
    }
    #[cfg(not(target_os = "macos"))]
    {
        keystroke.modifiers.control
            && !keystroke.modifiers.platform
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.shift
    }
}

pub(crate) fn map_qr_decode_error(err: &anyhow::Error) -> QrDecodeFailure {
    match err.downcast_ref::<PairingQrError>() {
        Some(PairingQrError::InvalidPairingUri(_)) => QrDecodeFailure::InvalidPayload,
        Some(PairingQrError::NoQrFound) | Some(PairingQrError::InvalidImageDimensions) | None => {
            QrDecodeFailure::NotFound
        }
    }
}

pub(crate) fn qr_failure_message(
    failure: QrDecodeFailure,
    strings: &i18n::Strings,
) -> &'static str {
    match failure {
        QrDecodeFailure::NoClipboardPayload => strings.err_qr_no_clipboard_image,
        QrDecodeFailure::NotFound => strings.err_qr_not_found,
        QrDecodeFailure::InvalidPayload => strings.err_qr_invalid_payload,
    }
}

pub(crate) fn decode_qr_image_bytes(bytes: &[u8]) -> Result<PairingUri, QrDecodeFailure> {
    if bytes.is_empty() {
        return Err(QrDecodeFailure::NotFound);
    }
    decode_pairing_qr_image(bytes).map_err(|err| map_qr_decode_error(&err))
}

pub(crate) fn decode_qr_from_file(path: &Path) -> Result<PairingUri, QrDecodeFailure> {
    let meta = std::fs::metadata(path).map_err(|_| QrDecodeFailure::NotFound)?;
    if !meta.is_file() || meta.len() > MAX_QR_IMAGE_FILE_BYTES {
        return Err(QrDecodeFailure::NotFound);
    }
    let bytes = std::fs::read(path).map_err(|_| QrDecodeFailure::NotFound)?;
    decode_qr_image_bytes(&bytes)
}

pub(crate) fn parse_pairing_uri_for_qr(raw: &str) -> Result<PairingUri, QrDecodeFailure> {
    PairingUri::parse(raw).map_err(|err| map_qr_decode_error(&err))
}

fn resolve_clipboard_qr_payload(cx: &gpui::App) -> ClipboardQrPayload {
    if let Some(paths) = clipboard::read_system_clipboard_files()
        && let Some(path) = paths.into_iter().find(|path| is_supported_qr_image_path(path))
    {
        return ClipboardQrPayload::File(path);
    }
    match clipboard::read_clipboard(cx) {
        Some((_, ClipboardData::Image { bytes, .. })) => ClipboardQrPayload::ImageBytes(bytes),
        Some((_, ClipboardData::Text(text))) if is_pairing_uri_text(&text) => {
            ClipboardQrPayload::UriText(text)
        }
        _ => ClipboardQrPayload::None,
    }
}

impl Desktop {
    pub(crate) fn active_share_invite_credentials(&self) -> Option<(String, String)> {
        if let Some(fixture) = self.fixture_share_invite.as_ref() {
            // `endpoint()` enforces LAN/CGNAT/loopback ranges, so fixture mode uses a CGNAT
            // address for QR encoding while the invitation card displays the RFC 5737 fixture IP.
            let qr_addr = if remoters_core::network::endpoint(&fixture.address).is_ok() {
                fixture.address.clone()
            } else {
                "100.64.0.14:47821".to_owned()
            };
            return Some((qr_addr, fixture.code.clone()));
        }
        if let Some(ipc) = self.service_ipc.as_ref().filter(|ipc| ipc.snapshot.sharing) {
            let address = resolve_service_display_endpoint(&ipc.snapshot);
            let code = ipc.snapshot.pairing_code.clone().unwrap_or_default();
            if !address.is_empty() && !code.trim().is_empty() {
                return Some((address, code));
            }
            return None;
        }
        self.sharing
            .as_ref()
            .map(|sharing| (sharing.host.address.to_string(), sharing.host.code.clone()))
    }

    pub(crate) fn sync_share_qr_cache(&mut self, window: &mut Window) {
        let target = self.active_share_invite_credentials();
        let old = update_share_qr_cache(
            &mut self.share_qr_cache,
            target.as_ref().map(|(addr, code)| (addr.as_str(), code.as_str())),
        );
        if let Some(old_image) = old {
            let _ = window.drop_image(old_image);
        }
    }

    pub(crate) fn copy_share_qr(&mut self, cx: &mut Context<Self>) {
        let s = i18n::tr();
        let png_bytes = if let Some(cache) = &self.share_qr_cache {
            cache.png_bytes.clone()
        } else if let Some((address, code)) = self.active_share_invite_credentials() {
            match encode_pairing_qr_png(&address, &code, SHARE_QR_MODULE_PX) {
                Ok(bytes) => bytes,
                Err(_) => {
                    self.status = Some((s.err_qr_invalid_payload.into(), true));
                    cx.notify();
                    return;
                }
            }
        } else {
            return;
        };

        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes.clone());
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        let clipboard_data = ClipboardData::Image {
            format: ClipboardImageFormat::Png,
            bytes: png_bytes,
        };
        #[cfg(target_os = "linux")]
        let _ = clipboard::linux::write_system_clipboard(&clipboard_data);
        self.last_clipboard_hash = Some(clipboard::clipboard_fingerprint(&clipboard_data));
        self.status = Some((s.qr_code_copied.into(), false));
        cx.notify();
    }

    pub(crate) fn is_connect_panel_active(&self) -> bool {
        self.active_tab == ActiveTab::Home
            && !self.account.is_active_workspace()
            && self.role == Role::Connect
            && !self.has_pending_approvals()
            && !self.update.popover_open
            && !self.locale_menu_open
    }

    /// CRITICAL UX RULE: ONLY fills `self.address` and `self.code` and sets `self.status`;
    /// NEVER auto-connects.
    pub(crate) fn apply_qr_decode_result(
        &mut self,
        result: Result<PairingUri, QrDecodeFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = i18n::tr();
        match result {
            Ok(uri) => {
                self.address.update(cx, |input, cx| {
                    input.set_value(uri.address.clone(), window, cx);
                });
                self.code.update(cx, |input, cx| {
                    input.set_value(uri.code.clone(), window, cx);
                });
                self.status = Some((s.qr_filled_notice.into(), false));
            }
            Err(failure) => {
                self.status = Some((qr_failure_message(failure, s).into(), true));
            }
        }
        cx.notify();
    }

    fn apply_clipboard_qr_payload(
        &mut self,
        payload: ClipboardQrPayload,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match payload {
            ClipboardQrPayload::File(path) => {
                self.spawn_qr_file_decode(path, window, cx);
            }
            ClipboardQrPayload::ImageBytes(bytes) => {
                let result = decode_qr_image_bytes(&bytes);
                self.apply_qr_decode_result(result, window, cx);
            }
            ClipboardQrPayload::UriText(text) => {
                let result = parse_pairing_uri_for_qr(&text);
                self.apply_qr_decode_result(result, window, cx);
            }
            ClipboardQrPayload::None => {
                self.apply_qr_decode_result(Err(QrDecodeFailure::NoClipboardPayload), window, cx);
            }
        }
    }

    pub(crate) fn paste_qr_from_clipboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let payload = resolve_clipboard_qr_payload(cx);
        self.apply_clipboard_qr_payload(payload, window, cx);
    }

    pub(crate) fn handle_connect_paste_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .main_window_handle
            .is_some_and(|handle| handle != window.window_handle())
        {
            return false;
        }
        if !self.is_connect_panel_active() || !is_paste_keystroke(keystroke) {
            return false;
        }
        let payload = resolve_clipboard_qr_payload(cx);
        match payload {
            ClipboardQrPayload::File(_)
            | ClipboardQrPayload::ImageBytes(_)
            | ClipboardQrPayload::UriText(_) => {
                self.apply_clipboard_qr_payload(payload, window, cx);
                true
            }
            ClipboardQrPayload::None => {
                let input_focused = self.address.read(cx).focus_handle(cx).is_focused(window)
                    || self.code.read(cx).focus_handle(cx).is_focused(window);
                if !input_focused {
                    self.apply_qr_decode_result(
                        Err(QrDecodeFailure::NoClipboardPayload),
                        window,
                        cx,
                    );
                    true
                } else {
                    false
                }
            }
        }
    }

    pub(crate) fn upload_qr_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = i18n::tr();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(s.upload_qr_image.into()),
        });
        cx.spawn_in(window, async move |handle, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move { decode_qr_from_file(&path) })
                .await;
            let _ = handle.update_in(cx, |desktop, window, cx| {
                desktop.apply_qr_decode_result(result, window, cx);
            });
        })
        .detach();
    }

    pub(crate) fn drop_qr_files(
        &mut self,
        paths: &gpui::ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = select_dropped_qr_path(paths.paths()) else {
            return;
        };
        self.spawn_qr_file_decode(path, window, cx);
    }

    fn spawn_qr_file_decode(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |handle, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { decode_qr_from_file(&path) })
                .await;
            let _ = handle.update_in(cx, |desktop, window, cx| {
                desktop.apply_qr_decode_result(result, window, cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Cursor,
        path::{Path, PathBuf},
        sync::Arc,
    };

    use gpui::{Keystroke, Modifiers};
    use image::{DynamicImage, GrayImage, ImageFormat, Luma};
    use remoters_core::network::{
        Pairing,
        pairing_qr::{PairingQrError, PairingUri},
    };
    use remoters_desktop_engine::qr::encode_pairing_qr_png;

    use crate::i18n::{self, Locale};

    use super::{
        QrDecodeFailure, ShareQrCache, decode_qr_from_file, decode_qr_image_bytes,
        is_pairing_uri_text, is_paste_keystroke, is_supported_qr_image_path, map_qr_decode_error,
        parse_pairing_uri_for_qr, qr_failure_message, select_dropped_qr_path,
        update_share_qr_cache,
    };

    fn fixture_code(suffix: char) -> String {
        format!("0{}", suffix.to_string().repeat(75))
    }

    #[test]
    fn share_qr_cache_hits_same_pair_rotates_on_change_and_clears() {
        let mut cache: Option<ShareQrCache> = None;
        let code_a = fixture_code('1');
        let code_b = fixture_code('2');

        assert!(update_share_qr_cache(&mut cache, Some(("192.168.1.42:47821", &code_a))).is_none());
        let first = cache.as_ref().expect("qr cache populated");
        let first_img = Arc::clone(&first.image);
        assert!(first.width > 0 && first.width == first.height);

        let decoded = decode_qr_image_bytes(&first.png_bytes).expect("cached png decodes");
        assert_eq!(decoded.address, "192.168.1.42:47821");
        assert_eq!(decoded.code, code_a);

        // Cache hit: identical (address, code) keeps the same RenderImage allocation.
        assert!(update_share_qr_cache(&mut cache, Some(("192.168.1.42:47821", &code_a))).is_none());
        assert!(Arc::ptr_eq(&first_img, &cache.as_ref().unwrap().image));

        // Rotating pairing code invalidates cache and returns old RenderImage for drop_image.
        let replaced =
            update_share_qr_cache(&mut cache, Some(("192.168.1.42:47821", &code_b)))
                .expect("old image returned on rotation");
        assert!(Arc::ptr_eq(&first_img, &replaced));
        let rotated = cache.as_ref().expect("rotated cache populated");
        let rotated_img = Arc::clone(&rotated.image);
        assert!(!Arc::ptr_eq(&first_img, &rotated_img));
        let decoded_rotated = decode_qr_image_bytes(&rotated.png_bytes).unwrap();
        assert_eq!(decoded_rotated.code, code_b);

        // Clearing target removes cache and returns active RenderImage to drop.
        let cleared = update_share_qr_cache(&mut cache, None).expect("old image returned on clear");
        assert!(Arc::ptr_eq(&rotated_img, &cleared));
        assert!(cache.is_none());
    }

    #[test]
    fn share_qr_cache_handles_invalid_credentials_without_panicking() {
        let mut cache: Option<ShareQrCache> = None;
        let code = fixture_code('3');
        assert!(update_share_qr_cache(&mut cache, Some(("192.168.1.42:47821", &code))).is_none());
        let prev = Arc::clone(&cache.as_ref().unwrap().image);

        // Invalid empty pairing code clears stale cache cleanly.
        let evicted = update_share_qr_cache(&mut cache, Some(("192.168.1.42:47821", "")))
            .expect("stale image evicted");
        assert!(Arc::ptr_eq(&prev, &evicted));
        assert!(cache.is_none());
    }

    #[test]
    fn pairing_uri_and_image_decode_errors_map_to_expected_i18n_keys() {
        let code = fixture_code('4');
        assert!(Pairing::parse(&code).is_ok());

        let uri = PairingUri::encode("100.64.1.9:47821", &code).unwrap();
        assert!(is_pairing_uri_text(&uri));
        assert!(is_pairing_uri_text(&format!(
            "  REMOTERS://connect?address=100.64.1.9%3A47821&code={code}  "
        )));
        assert!(!is_pairing_uri_text("https://example.com"));
        assert!(!is_pairing_uri_text("100.64.1.9:47821"));

        let parsed = parse_pairing_uri_for_qr(&format!(
            "remoters://pair?addr=100.64.1.9%3A47821&code={code}"
        ))
        .unwrap();
        assert_eq!(parsed.address, "100.64.1.9:47821");
        assert_eq!(parsed.code, code);

        assert_eq!(
            parse_pairing_uri_for_qr("remoters://connect?address=bad"),
            Err(QrDecodeFailure::InvalidPayload)
        );
        // Non-LAN/non-CGNAT addresses fail endpoint() validation cleanly.
        assert_eq!(
            parse_pairing_uri_for_qr(&format!(
                "remoters://connect?address=198.51.100.14%3A47821&code={code}"
            )),
            Err(QrDecodeFailure::InvalidPayload)
        );
        assert_eq!(decode_qr_image_bytes(b""), Err(QrDecodeFailure::NotFound));
        assert_eq!(
            decode_qr_image_bytes(b"not-an-image"),
            Err(QrDecodeFailure::NotFound)
        );

        let blank = GrayImage::from_pixel(120, 120, Luma([255]));
        let mut blank_png = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(blank)
            .write_to(&mut blank_png, ImageFormat::Png)
            .unwrap();
        assert_eq!(
            decode_qr_image_bytes(blank_png.get_ref()),
            Err(QrDecodeFailure::NotFound)
        );

        assert_eq!(
            map_qr_decode_error(&anyhow::Error::new(PairingQrError::NoQrFound)),
            QrDecodeFailure::NotFound
        );
        assert_eq!(
            map_qr_decode_error(&anyhow::Error::new(PairingQrError::InvalidImageDimensions)),
            QrDecodeFailure::NotFound
        );
        assert_eq!(
            map_qr_decode_error(&anyhow::Error::new(PairingQrError::InvalidPairingUri(
                "bad".into()
            ))),
            QrDecodeFailure::InvalidPayload
        );

        let en = i18n::strings_for(Locale::En);
        assert_eq!(
            qr_failure_message(QrDecodeFailure::NoClipboardPayload, en),
            en.err_qr_no_clipboard_image
        );
        assert_eq!(
            qr_failure_message(QrDecodeFailure::NotFound, en),
            en.err_qr_not_found
        );
        assert_eq!(
            qr_failure_message(QrDecodeFailure::InvalidPayload, en),
            en.err_qr_invalid_payload
        );
    }

    #[test]
    fn qr_file_helpers_filter_extensions_and_decode_saved_png() {
        assert!(is_supported_qr_image_path(Path::new("/tmp/pairing.png")));
        assert!(is_supported_qr_image_path(Path::new("/tmp/PAIRING.JPG")));
        assert!(is_supported_qr_image_path(Path::new("/tmp/pairing.jpeg")));
        assert!(is_supported_qr_image_path(Path::new("/tmp/pairing.webp")));
        assert!(is_supported_qr_image_path(Path::new("/tmp/pairing.bmp")));
        assert!(!is_supported_qr_image_path(Path::new("/tmp/notes.txt")));

        let selected = select_dropped_qr_path(&[
            PathBuf::from("/tmp/readme.txt"),
            PathBuf::from("/tmp/qr.PNG"),
        ]);
        assert_eq!(selected, Some(PathBuf::from("/tmp/qr.PNG")));
        assert_eq!(
            select_dropped_qr_path(&[PathBuf::from("/tmp/readme.txt")]),
            Some(PathBuf::from("/tmp/readme.txt"))
        );
        assert_eq!(select_dropped_qr_path(&[]), None);

        let dir = std::env::temp_dir().join(format!(
            "remoters-gpui-qr-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("invite.png");
        let code = fixture_code('9');
        let png = encode_pairing_qr_png("192.168.1.42:47821", &code, 8).unwrap();
        std::fs::write(&file_path, png).unwrap();

        let decoded = decode_qr_from_file(&file_path).unwrap();
        assert_eq!(decoded.address, "192.168.1.42:47821");
        assert_eq!(decoded.code, code);
        assert_eq!(
            decode_qr_from_file(&dir.join("missing.png")),
            Err(QrDecodeFailure::NotFound)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paste_keystroke_matches_platform_modifier() {
        let mut primary = Modifiers::default();
        if cfg!(target_os = "macos") {
            primary.platform = true;
        } else {
            primary.control = true;
        }
        let paste_key = Keystroke {
            key: "v".to_owned(),
            key_char: None,
            modifiers: primary,
        };
        assert!(is_paste_keystroke(&paste_key));

        let mut shifted = primary;
        shifted.shift = true;
        assert!(!is_paste_keystroke(&Keystroke {
            key: "v".to_owned(),
            key_char: None,
            modifiers: shifted,
        }));
        assert!(!is_paste_keystroke(&Keystroke {
            key: "c".to_owned(),
            key_char: None,
            modifiers: primary,
        }));
    }
}
