fn main() {
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            println!("cargo:rerun-if-changed=native/macos_display.m");
            println!("cargo:rerun-if-changed=native/macos_cursor.m");
            println!("cargo:rerun-if-changed=native/macos_audio.m");
            println!("cargo:rerun-if-changed=native/macos_gamepad.m");
            println!("cargo:rerun-if-changed=native/macos_privacy.m");
            println!("cargo:rerun-if-changed=native/macos_power.m");
            println!("cargo:rerun-if-changed=native/macos_tray.m");
            println!("cargo:rerun-if-changed=native/macos_clipboard.m");
            println!("cargo:rerun-if-changed=native/macos_drop.m");
            cc::Build::new()
                .flag("-fobjc-arc")
                .file("native/macos_display.m")
                .file("native/macos_cursor.m")
                .file("native/macos_audio.m")
                .file("native/macos_gamepad.m")
                .file("native/macos_privacy.m")
                .file("native/macos_power.m")
                .file("native/macos_tray.m")
                .file("native/macos_clipboard.m")
                .file("native/macos_drop.m")
                .compile("remoters_macos_display");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
            println!("cargo:rustc-link-lib=framework=ApplicationServices");
            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=AudioToolbox");
            println!("cargo:rustc-link-lib=framework=CoreAudio");
            println!("cargo:rustc-link-lib=framework=AVFoundation");
            println!("cargo:rustc-link-lib=framework=CoreMedia");
            println!("cargo:rustc-link-lib=framework=GameController");
            println!("cargo:rustc-link-lib=framework=IOKit");
            println!("cargo:rustc-link-lib=framework=SystemConfiguration");
            // ScreenCaptureKit uses Swift concurrency from the macOS runtime.
            println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
        }
        Ok("windows") => {
            println!("cargo:rerun-if-changed=native/windows_display.cpp");
            println!("cargo:rerun-if-changed=native/windows_audio.cpp");
            println!("cargo:rerun-if-changed=native/windows_gamepad.cpp");
            println!("cargo:rerun-if-changed=native/windows_tray.cpp");
            println!("cargo:rerun-if-changed=native/windows_file_transfer.cpp");
            cc::Build::new()
                .cpp(true)
                .std("c++17")
                .flag("/EHsc")
                .file("native/windows_display.cpp")
                .file("native/windows_audio.cpp")
                .file("native/windows_gamepad.cpp")
                .file("native/windows_tray.cpp")
                .file("native/windows_file_transfer.cpp")
                .compile("remoters_windows_display");
            for library in [
                "ole32", "oleaut32", "uuid", "user32", "gdi32", "setupapi", "shell32",
            ] {
                println!("cargo:rustc-link-lib={library}");
            }
            embed_windows_icon();
        }
        Ok("linux") => {
            println!("cargo:rerun-if-changed=native/linux_gamepad.c");
            println!("cargo:rerun-if-changed=native/linux_pipewire.c");
            cc::Build::new()
                .file("native/linux_gamepad.c")
                .compile("remoters_linux_gamepad");

            let mut pw_build = cc::Build::new();
            pw_build.file("native/linux_pipewire.c");
            let cflags = std::process::Command::new("pkg-config")
                .args(["--cflags", "libpipewire-0.3"])
                .output();
            if let Ok(output) = cflags
                && output.status.success()
            {
                for flag in String::from_utf8_lossy(&output.stdout).split_whitespace() {
                    pw_build.flag(flag);
                }
            } else {
                pw_build.include("/usr/include/pipewire-0.3");
                pw_build.include("/usr/include/spa-0.2");
            }
            pw_build.compile("remoters_linux_pipewire");
            println!("cargo:rustc-link-lib=pipewire-0.3");
        }
        _ => {}
    }
}

/// Converts `packaging/icons/remoters.ico` into a Win32 `.res` file and links it into `remoters.exe`
/// with `RT_GROUP_ICON` ID 1 (required by GPUI's `LoadImageW(..., PCWSTR(1 as _), ...)` and Explorer).
/// Pure Rust with zero external crates or SDK tool assumptions so `--offline` stays green everywhere.
fn embed_windows_icon() {
    use std::path::PathBuf;

    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("../../packaging/icons/remoters.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let ico = std::fs::read(&ico_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));
    let res_bytes = ico_to_win32_res(&ico)
        .unwrap_or_else(|e| panic!("invalid ICO {}: {e}", ico_path.display()));

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("remoters_icon.res");
    std::fs::write(&res_path, res_bytes)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", res_path.display()));
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn ico_to_win32_res(ico: &[u8]) -> Result<Vec<u8>, &'static str> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const LANG_EN_US: u16 = 0x0409;

    if ico.len() < 6 {
        return Err("truncated ICONDIR");
    }
    let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if icon_type != 1 || count == 0 {
        return Err("not a valid icon file");
    }
    let dir_end = 6 + count * 16;
    if ico.len() < dir_end {
        return Err("truncated ICONDIRENTRY table");
    }

    let mut res = Vec::new();
    // Standard 32-byte Win32 .res header record (resource type 0, name 0, size 0).
    push_res_record(&mut res, 0, 0, 0, 0, &[]);

    let mut group_icon = Vec::with_capacity(6 + count * 14);
    group_icon.extend_from_slice(&ico[0..6]);

    for idx in 0..count {
        let entry = &ico[6 + idx * 16..6 + (idx + 1) * 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let end = offset
            .checked_add(size)
            .ok_or("icon entry offset overflow")?;
        if end > ico.len() {
            return Err("icon entry exceeds file size");
        }
        let icon_id = u16::try_from(idx + 1).map_err(|_| "too many icon entries")?;
        push_res_record(
            &mut res,
            RT_ICON,
            icon_id,
            0x1010,
            LANG_EN_US,
            &ico[offset..end],
        );
        // GRPICONDIRENTRY: first 12 bytes of ICONDIRENTRY + 2-byte resource ID.
        group_icon.extend_from_slice(&entry[0..12]);
        group_icon.extend_from_slice(&icon_id.to_le_bytes());
    }

    push_res_record(&mut res, RT_GROUP_ICON, 1, 0x1030, LANG_EN_US, &group_icon);
    Ok(res)
}

fn push_res_record(
    buf: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    flags: u16,
    lang_id: u16,
    data: &[u8],
) {
    let data_size = u32::try_from(data.len()).expect("resource too large");
    buf.extend_from_slice(&data_size.to_le_bytes());
    buf.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize for numeric TYPE + NAME
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&type_id.to_le_bytes());
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&name_id.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&lang_id.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // Version
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(data);
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}
