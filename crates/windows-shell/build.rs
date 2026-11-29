use std::path::PathBuf;

/// Embeds `packaging/icons/remoters.ico` (`RT_GROUP_ICON` ID 1) and the Per-Monitor V2 DPI
/// `resources/app.manifest` (`RT_MANIFEST` ID 1) into `remoters-win.exe` in pure Rust with
/// zero external crates or SDK tool dependencies.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("../../packaging/icons/remoters.ico");
    let app_manifest_path = manifest_dir.join("resources/app.manifest");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-changed={}", app_manifest_path.display());

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }

    let ico_bytes = std::fs::read(&ico_path).ok();
    let manifest_bytes = std::fs::read(&app_manifest_path).ok();
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));

    if let Some(res) = build_win32_res(ico_bytes.as_deref(), manifest_bytes.as_deref()) {
        let res_path = out_dir.join("remoters_win_shell.res");
        std::fs::write(&res_path, res).expect("write Win32 .res");
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    }
    // Disable MSVC's default auto-manifest so our embedded RT_MANIFEST ID 1 is authoritative.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
}

fn build_win32_res(ico: Option<&[u8]>, manifest: Option<&[u8]>) -> Option<Vec<u8>> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const RT_MANIFEST: u16 = 24;
    const LANG_EN_US: u16 = 0x0409;

    let mut res = Vec::new();
    // Standard 32-byte Win32 .res header record.
    push_res_record(&mut res, 0, 0, 0, 0, &[]);

    if let Some(ico) = ico
        && ico.len() >= 6
    {
        let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        if icon_type == 1 && count > 0 && ico.len() >= 6 + count * 16 {
            let mut group_icon = Vec::with_capacity(6 + count * 14);
            group_icon.extend_from_slice(&ico[0..6]);
            for idx in 0..count {
                let entry = &ico[6 + idx * 16..6 + (idx + 1) * 16];
                let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
                let offset =
                    u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
                if offset.checked_add(size).is_some_and(|end| end <= ico.len()) {
                    let icon_id = (idx + 1) as u16;
                    push_res_record(
                        &mut res,
                        RT_ICON,
                        icon_id,
                        LANG_EN_US,
                        0x1010,
                        &ico[offset..offset + size],
                    );
                    group_icon.extend_from_slice(&entry[0..12]);
                    group_icon.extend_from_slice(&icon_id.to_le_bytes());
                }
            }
            push_res_record(&mut res, RT_GROUP_ICON, 1, LANG_EN_US, 0x1030, &group_icon);
        }
    }

    if let Some(manifest) = manifest {
        push_res_record(&mut res, RT_MANIFEST, 1, LANG_EN_US, 0x0030, manifest);
    }

    Some(res)
}

fn push_res_record(
    out: &mut Vec<u8>,
    res_type: u16,
    res_name: u16,
    language_id: u16,
    memory_flags: u16,
    data: &[u8],
) {
    let data_size = u32::try_from(data.len()).expect("res data size fits u32");
    let header_size: u32 = 32;
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&header_size.to_le_bytes());
    // Type ordinal: 0xFFFF followed by type ID
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    // Name ordinal: 0xFFFF followed by name ID
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_name.to_le_bytes());
    // DataVersion (4), MemoryFlags (2), LanguageId (2), Version (4), Characteristics (4)
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&language_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
