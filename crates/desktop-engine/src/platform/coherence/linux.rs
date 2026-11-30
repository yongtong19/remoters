//! Linux Coherence Mode host backend with graceful window-manager fallback
//! and XDG `.desktop` application discovery.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Result, bail, ensure};
use remoters_core::{
    CoherenceAppEntry, CoherenceWindowRect, CoherenceWindowState, MAX_COHERENCE_APPS,
};

use super::{
    CoherenceBackend, CoherencePlatformSnapshot, canonical_path_within_roots,
    resolve_whitelisted_app,
};

pub struct LinuxCoherenceBackend;

impl LinuxCoherenceBackend {
    pub fn new() -> Self {
        Self
    }
}

fn desktop_app_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for dir in ["/usr/share/applications", "/usr/local/share/applications"] {
        let pb = PathBuf::from(dir);
        if pb.is_dir() {
            roots.push(pb);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let local = PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("applications");
        if local.is_dir() {
            roots.push(local);
        }
    }
    roots
}

fn parse_desktop_file(path: &Path) -> Option<CoherenceAppEntry> {
    let contents = std::fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut entry_type: Option<String> = None;
    let mut hidden = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "Type" => entry_type = Some(value.trim().to_owned()),
            "Name" if name.is_none() => {
                let v = value.trim();
                if !v.is_empty() {
                    name = Some(v.to_owned());
                }
            }
            "Exec" if exec.is_none() => {
                let first_token = value.split_whitespace().next().unwrap_or("").trim();
                if !first_token.is_empty() {
                    exec = Some(
                        Path::new(first_token)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or(first_token)
                            .to_owned(),
                    );
                }
            }
            "NoDisplay" | "Hidden" => {
                if value.trim().eq_ignore_ascii_case("true") {
                    hidden = true;
                }
            }
            _ => {}
        }
    }

    if hidden || entry_type.as_deref() != Some("Application") {
        return None;
    }
    let name = name?;
    let canon = std::fs::canonicalize(path).ok()?;
    let mut app = CoherenceAppEntry {
        id: canon.to_string_lossy().into_owned(),
        name,
        exec_hint: exec.unwrap_or_default(),
    };
    app.sanitize();
    Some(app)
}

impl CoherenceBackend for LinuxCoherenceBackend {
    fn snapshot_windows(
        &self,
        monitor_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Result<CoherencePlatformSnapshot> {
        let (screen_width, screen_height) = monitor_bounds
            .map(|(_, _, w, h)| (w.max(1), h.max(1)))
            .unwrap_or((1920, 1080));
        Ok(CoherencePlatformSnapshot {
            screen_width,
            screen_height,
            atlas_width: None,
            atlas_height: None,
            windows: Vec::new(),
        })
    }

    fn focus_window(&self, _window_id: u64) -> Result<()> {
        bail!("Per-window Coherence control is not supported on this Linux session.")
    }

    fn move_resize_window(
        &self,
        _window_id: u64,
        bounds: CoherenceWindowRect,
        _monitor_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Result<()> {
        bounds.validate()?;
        bail!("Per-window Coherence move/resize is not supported on this Linux session.")
    }

    fn set_window_state(&self, _window_id: u64, _state: CoherenceWindowState) -> Result<()> {
        bail!("Per-window Coherence state control is not supported on this Linux session.")
    }

    fn close_window(&self, _window_id: u64) -> Result<()> {
        bail!("Per-window Coherence close is not supported on this Linux session.")
    }

    fn list_apps(&self) -> Result<Vec<CoherenceAppEntry>> {
        let roots = desktop_app_roots();
        let mut seen = HashSet::new();
        let mut apps = Vec::with_capacity(64);
        for root in &roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                if apps.len() >= MAX_COHERENCE_APPS {
                    break;
                }
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                if let Some(app) = parse_desktop_file(&path)
                    && seen.insert(app.name.to_ascii_lowercase())
                {
                    apps.push(app);
                }
            }
        }
        apps.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        apps.truncate(MAX_COHERENCE_APPS);
        Ok(apps)
    }

    fn launch_app(&self, app_id: &str, allowed_apps: &[CoherenceAppEntry]) -> Result<()> {
        let Some(entry) = resolve_whitelisted_app(app_id, allowed_apps) else {
            bail!("App ID is not in the host-approved .desktop whitelist.");
        };
        let roots = desktop_app_roots();
        let canonical = canonical_path_within_roots(Path::new(&entry.id), &roots)?;
        ensure!(
            canonical.extension().and_then(|e| e.to_str()) == Some("desktop"),
            "Only .desktop entries can be launched on Linux."
        );
        let desktop_id = canonical
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow::anyhow!("Invalid .desktop file name."))?;
        Command::new("gtk-launch")
            .arg(desktop_id)
            .spawn()
            .map_err(|err| anyhow::anyhow!("Failed to launch {}: {err}", entry.name))?;
        Ok(())
    }
}
