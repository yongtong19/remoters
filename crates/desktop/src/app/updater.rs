use std::{
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use remoters_core::update::{
    ReleaseInfo, check_for_update, download_and_verify_asset, resolve_asset_sha256,
    select_platform_asset,
};
use tokio::sync::Notify;

pub(crate) const FALLBACK_RELEASES_URL: &str = "https://cnb.cool/yongtong.me/remote.rs/-/releases";

#[derive(Clone, Debug)]
pub(crate) enum UpdatePhase {
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate {
        checked_at: Instant,
    },
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying {
        release: ReleaseInfo,
    },
    Ready {
        release: ReleaseInfo,
        verified_path: PathBuf,
        launched: bool,
    },
    Error {
        release: Option<ReleaseInfo>,
        message: String,
    },
}

enum UpdateEvent {
    CheckDone {
        manual: bool,
        result: Result<Option<ReleaseInfo>, String>,
    },
    DownloadProgress {
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying,
    DownloadDone {
        release: ReleaseInfo,
        result: Result<(PathBuf, bool), String>,
    },
}

pub(crate) struct UpdateState {
    pub(crate) phase: UpdatePhase,
    pub(crate) popover_open: bool,
    rx: Option<mpsc::Receiver<UpdateEvent>>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateState {
    pub(crate) fn new() -> Self {
        Self {
            phase: UpdatePhase::Idle,
            popover_open: false,
            rx: None,
        }
    }

    pub(crate) fn release(&self) -> Option<&ReleaseInfo> {
        match &self.phase {
            UpdatePhase::Available(r)
            | UpdatePhase::Downloading { release: r, .. }
            | UpdatePhase::Verifying { release: r }
            | UpdatePhase::Ready { release: r, .. } => Some(r),
            UpdatePhase::Error { release, .. } => release.as_ref(),
            UpdatePhase::Idle | UpdatePhase::Checking { .. } | UpdatePhase::UpToDate { .. } => None,
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            UpdatePhase::Checking { .. }
                | UpdatePhase::Downloading { .. }
                | UpdatePhase::Verifying { .. }
        )
    }

    pub(crate) fn check_for_updates(&mut self, manual: bool, wake: Arc<Notify>) {
        if self.is_busy() {
            return;
        }
        let prior_release = self.release().cloned();
        if prior_release.is_some() && !manual {
            return;
        }
        self.phase = UpdatePhase::Checking { manual };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let current_version = env!("CARGO_PKG_VERSION").to_owned();
        let _ = thread::Builder::new()
            .name("app-update-check".into())
            .spawn(move || {
                let result = (|| -> Result<Option<ReleaseInfo>> {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let check = rt.block_on(check_for_update(&current_version))?;
                    if check.update_available {
                        Ok(check.latest)
                    } else {
                        Ok(None)
                    }
                })()
                .map_err(|err| format!("{err:#}"));
                let _ = tx.send(UpdateEvent::CheckDone { manual, result });
                wake.notify_one();
            });
    }

    pub(crate) fn start_download_and_install(&mut self, wake: Arc<Notify>) {
        if self.is_busy() {
            return;
        }
        let Some(release) = self.release().cloned() else {
            return;
        };
        let Some(asset) = select_platform_asset(&release).cloned() else {
            self.phase = UpdatePhase::Error {
                release: Some(release),
                message: crate::i18n::tr().update_no_platform_asset.to_owned(),
            };
            return;
        };
        let expected_size = (asset.size > 0).then_some(asset.size);
        self.phase = UpdatePhase::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: expected_size,
        };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let worker_tx = tx.clone();
        let worker_wake = wake.clone();
        let _ = thread::Builder::new()
            .name("app-update-download".into())
            .spawn(move || {
                let release_for_done = release.clone();
                let outcome = (|| -> Result<(PathBuf, bool)> {
                    let safe_name = sanitize_update_filename(&asset.name)?;
                    let dir = update_download_dir();
                    std::fs::create_dir_all(&dir).with_context(|| {
                        format!("Failed to create update directory {}.", dir.display())
                    })?;
                    let dest_path = dir.join(safe_name);
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let verified_path = rt.block_on(async move {
                        let expected_sha256 = resolve_asset_sha256(&release, &asset).await?;
                        let mut last_emit = Instant::now() - Duration::from_secs(1);
                        let progress_tx = worker_tx.clone();
                        let progress_wake = worker_wake.clone();
                        let path = download_and_verify_asset(
                            &asset.download_url,
                            &expected_sha256,
                            &dest_path,
                            move |downloaded, total| {
                                let finished = total.is_some_and(|t| t > 0 && downloaded >= t);
                                if finished || last_emit.elapsed() >= Duration::from_millis(100) {
                                    last_emit = Instant::now();
                                    let _ = progress_tx
                                        .send(UpdateEvent::DownloadProgress { downloaded, total });
                                    if finished {
                                        let _ = progress_tx.send(UpdateEvent::Verifying);
                                    }
                                    progress_wake.notify_one();
                                }
                            },
                        )
                        .await?;
                        Ok::<PathBuf, anyhow::Error>(path)
                    })?;
                    let launched = launch_verified_installer(&verified_path).is_ok();
                    Ok((verified_path, launched))
                })()
                .map_err(|err| format!("{err:#}"));
                let _ = tx.send(UpdateEvent::DownloadDone {
                    release: release_for_done,
                    result: outcome,
                });
                wake.notify_one();
            });
    }

    pub(crate) fn open_verified_installer(&self) -> Result<()> {
        if let UpdatePhase::Ready { verified_path, .. } = &self.phase {
            launch_verified_installer(verified_path)
        } else {
            bail!("No verified update installer is ready.")
        }
    }

    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut clear_rx = false;
        if let Some(rx) = self.rx.as_ref() {
            while let Ok(event) = rx.try_recv() {
                changed = true;
                match event {
                    UpdateEvent::CheckDone { manual, result } => {
                        clear_rx = true;
                        match result {
                            Ok(Some(release)) => {
                                self.phase = UpdatePhase::Available(release);
                                if manual {
                                    self.popover_open = true;
                                }
                            }
                            Ok(None) => {
                                if manual {
                                    self.phase = UpdatePhase::UpToDate {
                                        checked_at: Instant::now(),
                                    };
                                } else {
                                    self.phase = UpdatePhase::Idle;
                                }
                            }
                            Err(message) => {
                                if manual {
                                    self.phase = UpdatePhase::Error {
                                        release: None,
                                        message,
                                    };
                                } else {
                                    self.phase = UpdatePhase::Idle;
                                }
                            }
                        }
                    }
                    UpdateEvent::DownloadProgress { downloaded, total } => {
                        if let UpdatePhase::Downloading {
                            downloaded: d,
                            total: t,
                            ..
                        } = &mut self.phase
                        {
                            *d = downloaded;
                            if total.is_some() {
                                *t = total;
                            }
                        }
                    }
                    UpdateEvent::Verifying => {
                        if let Some(release) = self.release().cloned() {
                            self.phase = UpdatePhase::Verifying { release };
                        }
                    }
                    UpdateEvent::DownloadDone { release, result } => {
                        clear_rx = true;
                        match result {
                            Ok((verified_path, launched)) => {
                                self.phase = UpdatePhase::Ready {
                                    release,
                                    verified_path,
                                    launched,
                                };
                            }
                            Err(message) => {
                                self.phase = UpdatePhase::Error {
                                    release: Some(release),
                                    message,
                                };
                            }
                        }
                    }
                }
            }
        }
        if clear_rx {
            self.rx = None;
        }
        if let UpdatePhase::UpToDate { checked_at } = &self.phase
            && checked_at.elapsed() >= Duration::from_secs(5)
        {
            self.phase = UpdatePhase::Idle;
            changed = true;
        }
        changed
    }
}

pub(crate) fn sanitize_update_filename(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    ensure!(!trimmed.is_empty(), "Release asset filename is empty.");
    ensure!(
        !trimmed.contains('/') && !trimmed.contains('\\') && !trimmed.contains('\0'),
        "Release asset filename contains invalid path separators."
    );
    let mut comps = Path::new(trimmed).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(trimmed),
        _ => Err(anyhow!("Release asset filename is not a safe file name.")),
    }
}

pub(crate) fn update_download_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME") {
        let downloads = PathBuf::from(home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
    }
    std::env::temp_dir().join("remoters-updates")
}

pub(crate) fn launch_verified_installer(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .spawn()
            .with_context(|| format!("Failed to open {}", path.display()))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        if Command::new(path).spawn().is_ok() {
            return Ok(());
        }
        Command::new("explorer")
            .arg(path)
            .spawn()
            .with_context(|| format!("Failed to launch {}", path.display()))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let target = path.parent().unwrap_or(path);
        Command::new("xdg-open")
            .arg(target)
            .spawn()
            .with_context(|| format!("Failed to reveal {}", path.display()))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = path;
        bail!("Unsupported platform for launching installer.")
    }
}

pub(crate) fn summarize_release_notes(notes: &str, max_lines: usize, max_chars: usize) -> String {
    let mut lines = Vec::new();
    let mut total_chars = 0usize;
    let mut in_code_fence = false;
    for raw_line in notes.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence || trimmed.is_empty() {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches('#')
            .trim()
            .replace("**", "")
            .replace('`', "");
        if cleaned.is_empty() {
            continue;
        }
        if lines.len() >= max_lines || total_chars + cleaned.len() > max_chars {
            if !lines.is_empty() {
                break;
            }
            let truncated: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
            lines.push(format!("{truncated}…"));
            break;
        }
        total_chars += cleaned.len() + 1;
        lines.push(cleaned);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::{sanitize_update_filename, summarize_release_notes};

    #[test]
    fn sanitize_update_filename_accepts_safe_names_and_rejects_traversal() {
        assert_eq!(
            sanitize_update_filename("Remote.rs-0.3.0-macos-arm64.dmg").unwrap(),
            "Remote.rs-0.3.0-macos-arm64.dmg"
        );
        assert_eq!(
            sanitize_update_filename("Remote.rs-Setup-0.3.0-x64.exe").unwrap(),
            "Remote.rs-Setup-0.3.0-x64.exe"
        );
        assert!(sanitize_update_filename("").is_err());
        assert!(sanitize_update_filename("..").is_err());
        assert!(sanitize_update_filename("../evil.dmg").is_err());
        assert!(sanitize_update_filename("dir/file.exe").is_err());
        assert!(sanitize_update_filename("dir\\file.exe").is_err());
    }

    #[test]
    fn summarize_release_notes_strips_markdown_and_caps_length() {
        let md = "## What's New in v0.3.0\n\n- **In-app auto-updater** with `SHA-256` verification\n- File transfer progress pill with cancel\n- Automatic reconnect on Wi-Fi switch\n```sh\necho ignore\n```\n- Offline Wake-on-LAN\n- Extra line 5\n- Extra line 6\n";
        let summary = summarize_release_notes(md, 4, 240);
        assert!(!summary.contains("**"));
        assert!(!summary.contains("echo ignore"));
        assert!(summary.contains("In-app auto-updater with SHA-256 verification"));
        assert!(summary.lines().count() <= 4);
    }
}
