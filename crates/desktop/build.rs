use std::path::PathBuf;

fn main() {
    check_web_dist();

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
            println!("cargo:rustc-link-lib=framework=CoreVideo");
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
            embed_windows_resources();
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

fn check_web_dist() {
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let web_dist = manifest_dir.join("../../web/dist");
    println!("cargo:rerun-if-changed=../../web/dist");

    let required = [
        "index.html",
        "app.css",
        "app.js",
        "manifest.webmanifest",
        "icon.svg",
    ];
    for file in required {
        println!("cargo:rerun-if-changed=../../web/dist/{file}");
    }

    if required.iter().any(|file| !web_dist.join(file).is_file()) {
        println!(
            "cargo::error=Web assets missing at web/dist. Run: cd web && npm ci && npm run build"
        );
    }
}

/// Embeds `packaging/icons/remoters.ico` (`RT_GROUP_ICON` ID 1, required by GPUI's
/// `LoadImageW(..., PCWSTR(1 as _), ...)` and Explorer) and Win32 `VS_VERSION_INFO` (`RT_VERSION`
/// ID 1) populated from `CARGO_PKG_VERSION` into `remoters.exe`.
///
/// On MSVC this emits a single combined Win32 `.res` file directly in pure Rust with zero external
/// crates or SDK tool assumptions so `--offline` stays green everywhere. On GNU targets it falls
/// back to compiling a generated `.rc` file with `windres` when available.
fn embed_windows_resources() {
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("../../packaging/icons/remoters.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    let pkg_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));

    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => {
            let ico = std::fs::read(&ico_path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));
            let res_bytes = build_win32_res(&ico, &pkg_version)
                .unwrap_or_else(|e| panic!("failed to build Win32 resources: {e}"));
            let res_path = out_dir.join("remoters_resources.res");
            std::fs::write(&res_path, res_bytes)
                .unwrap_or_else(|e| panic!("failed to write {}: {e}", res_path.display()));
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
        Ok("gnu") => {
            embed_windows_resources_gnu(&out_dir, &ico_path, &pkg_version);
        }
        _ => {}
    }
}

fn embed_windows_resources_gnu(
    out_dir: &std::path::Path,
    ico_path: &std::path::Path,
    version: &str,
) {
    let (major, minor, patch, build) = parse_semver_quad(version);
    let ico_escaped = ico_path.to_string_lossy().replace('\\', "/");
    let rc_content = format!(
        r#"1 ICON "{ico_escaped}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},{build}
PRODUCTVERSION {major},{minor},{patch},{build}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "Remote.rs Desktop\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "remoters\0"
            VALUE "OriginalFilename", "remoters.exe\0"
            VALUE "ProductName", "Remote.rs\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );

    let rc_path = out_dir.join("remoters_resources.rc");
    let obj_path = out_dir.join("remoters_resources.o");
    std::fs::write(&rc_path, rc_content)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", rc_path.display()));

    for tool in ["windres", "x86_64-w64-mingw32-windres"] {
        if let Ok(status) = std::process::Command::new(tool)
            .args([
                "-i",
                rc_path.to_str().expect("utf8 rc path"),
                "-o",
                obj_path.to_str().expect("utf8 obj path"),
                "-O",
                "coff",
            ])
            .status()
            && status.success()
        {
            println!("cargo:rustc-link-arg-bins={}", obj_path.display());
            return;
        }
    }
    println!(
        "cargo:warning=windres not found; Windows icon and VERSIONINFO resources were not embedded"
    );
}

fn build_win32_res(ico: &[u8], pkg_version: &str) -> Result<Vec<u8>, &'static str> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const RT_VERSION: u16 = 16;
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

    let version_info = build_vs_version_info(pkg_version);
    push_res_record(&mut res, RT_VERSION, 1, 0x0030, LANG_EN_US, &version_info);
    Ok(res)
}

fn parse_semver_quad(version: &str) -> (u16, u16, u16, u16) {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// Encodes a standard Win32 `VS_VERSIONINFO` resource payload (`RT_VERSION` ID 1).
fn build_vs_version_info(pkg_version: &str) -> Vec<u8> {
    let (major, minor, patch, build) = parse_semver_quad(pkg_version);
    let version_ms = ((major as u32) << 16) | (minor as u32);
    let version_ls = ((patch as u32) << 16) | (build as u32);
    let file_flags: u32 = if pkg_version.contains('-') { 0x2 } else { 0x0 };

    // VS_FIXEDFILEINFO (52 bytes)
    let mut fixed = Vec::with_capacity(52);
    for word in [
        0xFEEF_04BDu32, // dwSignature
        0x0001_0000,    // dwStrucVersion
        version_ms,     // dwFileVersionMS
        version_ls,     // dwFileVersionLS
        version_ms,     // dwProductVersionMS
        version_ls,     // dwProductVersionLS
        0x0000_003F,    // dwFileFlagsMask (VS_FFI_FILEFLAGSMASK)
        file_flags,     // dwFileFlags
        0x0004_0004,    // dwFileOS (VOS_NT_WINDOWS32)
        0x0000_0001,    // dwFileType (VFT_APP)
        0x0000_0000,    // dwFileSubtype
        0x0000_0000,    // dwFileDateMS
        0x0000_0000,    // dwFileDateLS
    ] {
        fixed.extend_from_slice(&word.to_le_bytes());
    }
    debug_assert_eq!(fixed.len(), 52);

    let strings = [
        ("FileDescription", "Remote.rs Desktop"),
        ("FileVersion", pkg_version),
        ("InternalName", "remoters"),
        ("OriginalFilename", "remoters.exe"),
        ("ProductName", "Remote.rs"),
        ("ProductVersion", pkg_version),
    ];

    let mut buf = Vec::new();
    push_version_block(
        &mut buf,
        "VS_VERSION_INFO",
        fixed.len() as u16,
        0,
        &fixed,
        |buf| {
            pad4(buf);
            push_version_block(buf, "StringFileInfo", 0, 1, &[], |buf| {
                pad4(buf);
                push_version_block(buf, "040904B0", 0, 1, &[], |buf| {
                    for (key, value) in strings {
                        pad4(buf);
                        let value_utf16 = encode_utf16z(value);
                        let value_words =
                            u16::try_from(value_utf16.len() / 2).expect("version string too long");
                        push_version_block(buf, key, value_words, 1, &value_utf16, |_| {});
                    }
                });
            });

            pad4(buf);
            push_version_block(buf, "VarFileInfo", 0, 1, &[], |buf| {
                pad4(buf);
                // US English (0x0409) + Unicode UTF-16 codepage (0x04B0 = 1200)
                let translation = [0x09u8, 0x04, 0xB0, 0x04];
                push_version_block(
                    buf,
                    "Translation",
                    translation.len() as u16,
                    0,
                    &translation,
                    |_| {},
                );
            });
        },
    );
    buf
}

fn push_version_block(
    buf: &mut Vec<u8>,
    key: &str,
    value_len_field: u16,
    block_type: u16,
    value: &[u8],
    children: impl FnOnce(&mut Vec<u8>),
) {
    let start = buf.len();
    buf.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    buf.extend_from_slice(&value_len_field.to_le_bytes()); // wValueLength
    buf.extend_from_slice(&block_type.to_le_bytes()); // wType (0 = binary, 1 = text)
    buf.extend_from_slice(&encode_utf16z(key));
    if !value.is_empty() {
        pad4(buf);
        buf.extend_from_slice(value);
    }
    children(buf);
    let total_len = u16::try_from(buf.len() - start).expect("VERSIONINFO block too large");
    buf[start..start + 2].copy_from_slice(&total_len.to_le_bytes());
}

fn encode_utf16z(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn pad4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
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
    pad4(buf);
}
