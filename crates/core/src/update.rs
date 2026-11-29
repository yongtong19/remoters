use std::{
    cmp::Ordering,
    collections::HashMap,
    fmt, fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering as AtomicOrdering},
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{
    Method, Request, StatusCode, Uri,
    client::conn::http1,
    header::{ACCEPT, ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, HOST, LOCATION, USER_AGENT},
};
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

/// Primary CNB public release JSON endpoint (fast mirror in mainland China; requires `Accept: application/json`).
pub const CNB_LATEST_RELEASE_URL: &str = "https://cnb.cool/yongtong.me/remote.rs/-/releases/latest";

/// Fallback GitHub Releases API endpoint.
pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/yongtong19/remoters/releases/latest";

const CNB_RELEASE_TAG_BASE_URL: &str = "https://cnb.cool/yongtong.me/remote.rs/-/releases/tag";
const USER_AGENT_VALUE: &str = concat!("remoters-updater/", env!("CARGO_PKG_VERSION"));
const METADATA_REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_METADATA_BYTES: usize = 512 * 1024;
const MAX_REDIRECTS: usize = 10;

static TEMP_DOWNLOAD_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Release feed source that provided update metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateSource {
    Cnb,
    GitHub,
}

impl UpdateSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Cnb => "cnb",
            Self::GitHub => "github",
        }
    }
}

impl fmt::Display for UpdateSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Downloadable file attached to a release.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Parsed release metadata from CNB or GitHub.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub title: String,
    pub notes: String,
    pub html_url: String,
    pub source: UpdateSource,
    pub assets: Vec<ReleaseAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256sums_url: Option<String>,
}

/// Result of comparing the local version against the latest published release.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest: Option<ReleaseInfo>,
    pub update_available: bool,
}

/// Semantic version (`MAJOR.MINOR.PATCH[-PRERELEASE]`) with SemVer 2.0.0 ordering.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre: Option<String>,
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| compare_prerelease(self.pre.as_deref(), other.pre.as_deref()))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        // Per SemVer 2.0.0: a normal version has higher precedence than a pre-release version.
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(lhs), Some(rhs)) => {
            for (l_id, r_id) in lhs.split('.').zip(rhs.split('.')) {
                let ord = match (l_id.parse::<u64>(), r_id.parse::<u64>()) {
                    (Ok(ln), Ok(rn)) => ln.cmp(&rn),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => l_id.cmp(r_id),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            lhs.split('.').count().cmp(&rhs.split('.').count())
        }
    }
}

/// Parses a semantic version string such as `0.3.0`, `v0.3.0`, or `v0.3.0-rc.1+build.4`.
pub fn parse_semver(raw: &str) -> Result<SemVer> {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    ensure!(!without_prefix.is_empty(), "Version string is empty.");

    // Strip optional `+build` metadata (ignored for version precedence).
    let without_build = without_prefix
        .split_once('+')
        .map_or(without_prefix, |(before, _)| before);

    let (core, pre) = match without_build.split_once('-') {
        Some((core, pre_str)) => {
            let pre_trimmed = pre_str.trim();
            ensure!(
                !pre_trimmed.is_empty()
                    && pre_trimmed.split('.').all(|id| !id.is_empty())
                    && pre_trimmed
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
                "Invalid pre-release identifier in version `{raw}`."
            );
            (core, Some(pre_trimmed.to_owned()))
        }
        None => (without_build, None),
    };

    let mut parts = core.split('.');
    let major = parts
        .next()
        .ok_or_else(|| anyhow!("Missing major version in `{raw}`."))?
        .parse::<u64>()
        .with_context(|| format!("Invalid major version in `{raw}`."))?;
    let minor = parts
        .next()
        .ok_or_else(|| anyhow!("Missing minor version in `{raw}`."))?
        .parse::<u64>()
        .with_context(|| format!("Invalid minor version in `{raw}`."))?;
    let patch = parts
        .next()
        .ok_or_else(|| anyhow!("Missing patch version in `{raw}`."))?
        .parse::<u64>()
        .with_context(|| format!("Invalid patch version in `{raw}`."))?;
    ensure!(
        parts.next().is_none(),
        "Too many numeric components in version `{raw}`."
    );

    Ok(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

/// Returns `true` when `candidate` is strictly newer than `current` under SemVer 2.0.0 rules.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Ok(cur), Ok(cand)) => cand > cur,
        _ => false,
    }
}

/// Checks CNB first (fast mainland China mirror) and falls back to GitHub Releases.
pub async fn check_for_update(current_version: &str) -> Result<UpdateCheckResult> {
    check_for_update_with_endpoints(
        current_version,
        CNB_LATEST_RELEASE_URL,
        GITHUB_LATEST_RELEASE_URL,
    )
    .await
}

/// Checks the given primary CNB endpoint and falls back to the given GitHub endpoint.
pub async fn check_for_update_with_endpoints(
    current_version: &str,
    cnb_url: &str,
    github_url: &str,
) -> Result<UpdateCheckResult> {
    let normalized_current = parse_semver(current_version)
        .map(|v| v.to_string())
        .unwrap_or_else(|_| {
            current_version
                .trim()
                .trim_start_matches(['v', 'V'])
                .to_owned()
        });

    let cnb_err = match fetch_release_from_endpoint(cnb_url, UpdateSource::Cnb).await {
        Ok(release) => {
            let update_available = is_newer_version(&normalized_current, &release.version);
            return Ok(UpdateCheckResult {
                current_version: normalized_current,
                latest: Some(release),
                update_available,
            });
        }
        Err(err) => err,
    };

    match fetch_release_from_endpoint(github_url, UpdateSource::GitHub).await {
        Ok(release) => {
            let update_available = is_newer_version(&normalized_current, &release.version);
            Ok(UpdateCheckResult {
                current_version: normalized_current,
                latest: Some(release),
                update_available,
            })
        }
        Err(gh_err) => Err(anyhow!(
            "Could not check for updates from CNB ({cnb_err:#}) or GitHub ({gh_err:#})."
        )),
    }
}

/// Selects the recommended installer/package asset for the current compiled target platform.
pub fn select_platform_asset(release: &ReleaseInfo) -> Option<&ReleaseAsset> {
    select_asset_for_target(release, std::env::consts::OS, std::env::consts::ARCH)
}

/// Selects the recommended installer/package asset for a specific `(os, arch)` pair.
///
/// Matches:
/// - macOS: `*macos-arm64.dmg` (or fallback `*.dmg`)
/// - Windows: `*Setup-*-x64.exe` (or fallback `*.exe`)
/// - Linux: `*amd64.deb` (or fallback `*.deb`)
/// - Android: `*android.apk` (or fallback `*.apk`)
pub fn select_asset_for_target<'a>(
    release: &'a ReleaseInfo,
    os: &str,
    arch: &str,
) -> Option<&'a ReleaseAsset> {
    let os_lower = os.to_ascii_lowercase();
    let arch_lower = arch.to_ascii_lowercase();
    let candidates: Vec<&ReleaseAsset> = release
        .assets
        .iter()
        .filter(|a| !a.name.to_ascii_lowercase().ends_with(".sha256"))
        .collect();

    match os_lower.as_str() {
        "macos" => {
            if arch_lower == "aarch64" || arch_lower == "arm64" {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with("macos-arm64.dmg"))
                    .or_else(|| {
                        candidates
                            .iter()
                            .copied()
                            .find(|a| a.name.to_ascii_lowercase().ends_with(".dmg"))
                    })
            } else {
                candidates
                    .iter()
                    .copied()
                    .find(|a| {
                        let lower = a.name.to_ascii_lowercase();
                        lower.ends_with("macos-x64.dmg") || lower.ends_with("macos-amd64.dmg")
                    })
                    .or_else(|| {
                        candidates
                            .iter()
                            .copied()
                            .find(|a| a.name.to_ascii_lowercase().ends_with("macos-arm64.dmg"))
                    })
                    .or_else(|| {
                        candidates
                            .iter()
                            .copied()
                            .find(|a| a.name.to_ascii_lowercase().ends_with(".dmg"))
                    })
            }
        }
        "windows" => candidates
            .iter()
            .copied()
            .find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.contains("setup-") && lower.ends_with("-x64.exe")
            })
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
            }),
        "linux" => candidates
            .iter()
            .copied()
            .find(|a| a.name.to_ascii_lowercase().ends_with("amd64.deb"))
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".deb"))
            }),
        "android" => candidates
            .iter()
            .copied()
            .find(|a| a.name.to_ascii_lowercase().ends_with("android.apk"))
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".apk"))
            }),
        _ => None,
    }
}

/// Parses a `SHA256SUMS.txt` manifest (GNU coreutils / BSD `shasum -a 256` format) into a
/// map of `filename -> lowercase_sha256_hex`.
pub fn parse_sha256sums(content: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let Some(hash_raw) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        let Some(normalized_hash) = normalize_sha256(hash_raw) else {
            continue;
        };
        let filename = rest.trim().trim_start_matches('*').trim_start_matches("./");
        if filename.is_empty() {
            continue;
        }
        out.insert(filename.to_owned(), normalized_hash);
    }
    out
}

/// Fetches and parses a `SHA256SUMS.txt` file from `url` (following HTTP redirects).
pub async fn fetch_sha256sums(url: &str) -> Result<HashMap<String, String>> {
    let bytes = fetch_small_bytes(url, "text/plain, */*", METADATA_REQUEST_TIMEOUT).await?;
    let text = String::from_utf8(bytes.to_vec())
        .context("SHA256SUMS.txt response was not valid UTF-8.")?;
    let sums = parse_sha256sums(&text);
    ensure!(
        !sums.is_empty(),
        "SHA256SUMS.txt at `{url}` contained no valid SHA-256 entries."
    );
    Ok(sums)
}

/// Resolves the expected SHA-256 hex digest for `asset`:
/// 1. Uses `asset.sha256` embedded in CNB/GitHub release metadata if valid.
/// 2. Otherwise fetches `release.sha256sums_url` and looks up `asset.name`.
/// 3. Otherwise fetches a companion `<asset.name>.sha256` asset if attached to the release.
pub async fn resolve_asset_sha256(release: &ReleaseInfo, asset: &ReleaseAsset) -> Result<String> {
    if let Some(inline) = asset.sha256.as_deref().and_then(normalize_sha256) {
        return Ok(inline);
    }
    if let Some(sums_url) = release.sha256sums_url.as_deref() {
        let sums = fetch_sha256sums(sums_url).await?;
        if let Some(found) = sums.get(&asset.name) {
            return Ok(found.clone());
        }
    }
    let sidecar_name = format!("{}.sha256", asset.name);
    if let Some(sidecar) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&sidecar_name))
    {
        let sums = fetch_sha256sums(&sidecar.download_url).await?;
        if let Some(found) = sums.get(&asset.name).or_else(|| sums.values().next()) {
            return Ok(found.clone());
        }
    }
    bail!(
        "No SHA-256 checksum available for release asset `{}`.",
        asset.name
    )
}

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("TempFileGuard path active")
    }

    fn defuse(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Streams a release asset from `url` (following HTTP 301/302/303/307/308 redirects) to a
/// temporary sibling file, verifies its SHA-256 digest against `expected_sha256`, and atomically
/// renames it into `dest_path`.
///
/// `on_progress` is invoked with `(downloaded_bytes, total_bytes_if_known)` as chunks arrive.
pub async fn download_and_verify_asset<F>(
    url: &str,
    expected_sha256: &str,
    dest_path: &Path,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>),
{
    let expected = normalize_sha256(expected_sha256).ok_or_else(|| {
        anyhow!("Invalid expected SHA-256 digest `{expected_sha256}` (must be 64 hex chars).")
    })?;

    if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "Could not create download directory `{}`.",
                parent.display()
            )
        })?;
    }

    let (response, conn_driver) =
        open_http_get_following_redirects(url, "*/*", DOWNLOAD_CONNECT_TIMEOUT).await?;
    let _conn_guard = AbortOnDrop(conn_driver);
    let total_bytes = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());

    let mut temp_guard = TempFileGuard::new(make_temp_part_path(dest_path));
    let actual_hex: String = {
        let file = fs::File::create(temp_guard.path()).with_context(|| {
            format!(
                "Could not create temporary download file `{}`.",
                temp_guard.path().display()
            )
        })?;
        let mut writer = BufWriter::new(file);
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut body = response.into_body();

        on_progress(0, total_bytes);

        while let Some(frame_res) = timeout(DOWNLOAD_CHUNK_TIMEOUT, body.frame())
            .await
            .context("Timed out waiting for asset download chunk.")?
        {
            let frame = frame_res.context("Error reading asset download stream.")?;
            if let Some(data) = frame.data_ref() {
                if !data.is_empty() {
                    writer
                        .write_all(data)
                        .context("Failed writing downloaded asset chunk to disk.")?;
                    hasher.update(data);
                    downloaded = downloaded.saturating_add(data.len() as u64);
                    on_progress(downloaded, total_bytes);
                }
            }
        }

        writer
            .flush()
            .context("Failed flushing temporary download file.")?;
        let file = writer
            .into_inner()
            .map_err(|err| anyhow!("Failed finalizing buffered download writer: {err}"))?;
        file.sync_all()
            .context("Failed syncing temporary download file to disk.")?;
        drop(file);

        bytes_to_hex(&hasher.finalize())
    };

    if actual_hex != expected {
        bail!(
            "SHA-256 verification failed for `{}`: expected {expected}, got {actual_hex}.",
            dest_path.display()
        );
    }

    atomic_replace_file(temp_guard.path(), dest_path)?;
    temp_guard.defuse();

    Ok(dest_path.to_path_buf())
}

fn make_temp_part_path(dest_path: &Path) -> PathBuf {
    let seq = TEMP_DOWNLOAD_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    let pid = std::process::id();
    let file_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    let temp_name = format!(".{file_name}.part.{pid}.{seq}");
    match dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => parent.join(temp_name),
        None => PathBuf::from(temp_name),
    }
}

fn atomic_replace_file(temp_path: &Path, dest_path: &Path) -> Result<()> {
    match fs::rename(temp_path, dest_path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            // On Windows, `fs::rename` fails when `dest_path` already exists.
            if dest_path.exists() {
                let _ = fs::remove_file(dest_path);
                fs::rename(temp_path, dest_path).with_context(|| {
                    format!(
                        "Could not move verified download `{}` into `{}` (initial error: {first_err}).",
                        temp_path.display(),
                        dest_path.display()
                    )
                })
            } else {
                Err(first_err).with_context(|| {
                    format!(
                        "Could not move verified download `{}` into `{}`.",
                        temp_path.display(),
                        dest_path.display()
                    )
                })
            }
        }
    }
}

/// Normalizes an optional `sha256:`-prefixed or bare 64-character hex digest into lowercase hex.
fn normalize_sha256(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed)
        .trim();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

// --- Release JSON parsing (CNB + GitHub) ---

#[derive(Deserialize)]
struct RawReleaseAsset {
    name: String,
    #[serde(default)]
    browser_download_url: Option<String>,
    // CNB release JSON historically includes a `brower_download_url` typo alongside `browser_download_url`.
    #[serde(default)]
    brower_download_url: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    size: u64,
    // GitHub API v2025+ asset digest: "sha256:<64-hex>"
    #[serde(default)]
    digest: Option<String>,
    // CNB asset hash fields: hash_algo = "sha256", hash_value = "<64-hex>"
    #[serde(default)]
    hash_algo: Option<String>,
    #[serde(default)]
    hash_value: Option<String>,
}

#[derive(Deserialize)]
struct RawReleasePayload {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<RawReleaseAsset>,
}

/// Parses a CNB or GitHub latest-release JSON payload into [`ReleaseInfo`].
pub fn parse_release_json(body: &[u8], source: UpdateSource) -> Result<ReleaseInfo> {
    let raw: RawReleasePayload = serde_json::from_slice(body)
        .with_context(|| format!("Invalid {source} release JSON response."))?;
    let tag = raw.tag_name.trim().to_owned();
    ensure!(
        !tag.is_empty(),
        "{source} release response had empty tag_name."
    );

    let version = parse_semver(&tag)
        .map(|v| v.to_string())
        .with_context(|| format!("{source} release tag `{tag}` is not a valid SemVer."))?;

    let title = raw
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Remote.rs {tag}"));
    let notes = raw.body.unwrap_or_default();
    let html_url = raw
        .html_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| match source {
            UpdateSource::Cnb => format!("{CNB_RELEASE_TAG_BASE_URL}/{tag}"),
            UpdateSource::GitHub => {
                format!("https://github.com/yongtong19/remoters/releases/tag/{tag}")
            }
        });

    let mut assets = Vec::with_capacity(raw.assets.len());
    let mut sha256sums_url = None;

    for asset in raw.assets {
        let name = asset.name.trim().to_owned();
        if name.is_empty() {
            continue;
        }
        let download_url = asset
            .browser_download_url
            .or(asset.brower_download_url)
            .or(asset.url)
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty());
        let Some(download_url) = download_url else {
            continue;
        };

        if name.eq_ignore_ascii_case("SHA256SUMS.txt") {
            sha256sums_url = Some(download_url.clone());
        }

        let sha256 = asset
            .digest
            .as_deref()
            .and_then(normalize_sha256)
            .or_else(|| {
                let is_sha256 = asset
                    .hash_algo
                    .as_deref()
                    .is_some_and(|algo| algo.eq_ignore_ascii_case("sha256"));
                if is_sha256 {
                    asset.hash_value.as_deref().and_then(normalize_sha256)
                } else {
                    None
                }
            });

        assets.push(ReleaseAsset {
            name,
            download_url,
            size: asset.size,
            sha256,
        });
    }

    Ok(ReleaseInfo {
        version,
        tag,
        title,
        notes,
        html_url,
        source,
        assets,
        sha256sums_url,
    })
}

async fn fetch_release_from_endpoint(url: &str, source: UpdateSource) -> Result<ReleaseInfo> {
    let accept = match source {
        UpdateSource::Cnb => "application/json",
        UpdateSource::GitHub => "application/vnd.github+json",
    };
    let bytes = fetch_small_bytes(url, accept, METADATA_REQUEST_TIMEOUT).await?;
    parse_release_json(&bytes, source)
}

// --- Lightweight HTTPS/HTTP1.1 client with redirect support (0 extra crates) ---

enum UpdateStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for UpdateStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for UpdateStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

fn updater_tls_client_config() -> Result<Arc<ClientConfig>> {
    static TLS_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(cached) = TLS_CONFIG.get() {
        return Ok(Arc::clone(cached));
    }

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .context("Failed to configure TLS protocol versions for updater.")?
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let arc = Arc::new(config);
    let _ = TLS_CONFIG.set(Arc::clone(&arc));
    Ok(TLS_CONFIG.get().map(Arc::clone).unwrap_or(arc))
}

struct ParsedHttpUrl {
    scheme: String,
    host: String,
    server_name: String,
    port: u16,
    use_tls: bool,
    host_header: String,
    path_and_query: String,
}

fn parse_http_url(raw: &str) -> Result<ParsedHttpUrl> {
    let uri: Uri = raw
        .trim()
        .parse()
        .with_context(|| format!("Invalid HTTP URL `{raw}`."))?;
    let (scheme, default_port, use_tls) = match uri.scheme_str() {
        Some("https") => ("https".to_owned(), 443u16, true),
        Some("http") => ("http".to_owned(), 80u16, false),
        Some(other) => bail!("Unsupported URL scheme `{other}` in `{raw}`."),
        None => bail!("URL `{raw}` is missing an `http://` or `https://` scheme."),
    };
    let authority = uri
        .authority()
        .ok_or_else(|| anyhow!("URL `{raw}` is missing a host."))?;
    let host = authority.host().to_owned();
    ensure!(!host.is_empty(), "URL `{raw}` has an empty host.");
    let port = authority.port_u16().unwrap_or(default_port);
    let server_name = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let host_header = if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| "/".to_owned());

    Ok(ParsedHttpUrl {
        scheme,
        host,
        server_name,
        port,
        use_tls,
        host_header,
        path_and_query,
    })
}

fn resolve_redirect_url(base: &ParsedHttpUrl, location: &str) -> Result<String> {
    let loc = location.trim();
    ensure!(!loc.is_empty(), "HTTP redirect had empty Location header.");
    let resolved = if loc.starts_with("http://") || loc.starts_with("https://") {
        loc.to_owned()
    } else if let Some(rest) = loc.strip_prefix("//") {
        format!("{}://{rest}", base.scheme)
    } else if loc.starts_with('/') {
        format!("{}://{}{loc}", base.scheme, base.host_header)
    } else {
        let base_path = base.path_and_query.split('?').next().unwrap_or("/");
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        format!("{}://{}{dir}{loc}", base.scheme, base.host_header)
    };

    let next_parsed = parse_http_url(&resolved)?;
    if base.use_tls && !next_parsed.use_tls {
        bail!(
            "Refusing insecure HTTPS -> HTTP redirect downgrade from `{}://{}` to `{resolved}`.",
            base.scheme,
            base.host_header
        );
    }

    Ok(resolved)
}

async fn connect_http_stream(parsed: &ParsedHttpUrl) -> Result<UpdateStream> {
    let connect_host = parsed.server_name.as_str();
    let tcp = TcpStream::connect((connect_host, parsed.port))
        .await
        .with_context(|| format!("Could not connect to {}:{}.", parsed.host, parsed.port))?;
    let _ = tcp.set_nodelay(true);
    if !parsed.use_tls {
        return Ok(UpdateStream::Plain(tcp));
    }
    let tls_config = updater_tls_client_config()?;
    let server_name = ServerName::try_from(parsed.server_name.clone())
        .map_err(|_| anyhow!("Invalid TLS server name `{}`.", parsed.server_name))?;
    let tls = TlsConnector::from(tls_config)
        .connect(server_name, tcp)
        .await
        .with_context(|| format!("TLS handshake failed for {}:{}.", parsed.host, parsed.port))?;
    Ok(UpdateStream::Tls(Box::new(tls)))
}

async fn open_http_get_following_redirects(
    initial_url: &str,
    accept: &str,
    req_timeout: Duration,
) -> Result<(
    hyper::Response<hyper::body::Incoming>,
    tokio::task::JoinHandle<()>,
)> {
    let mut current_url = initial_url.to_owned();

    for hop in 0..=MAX_REDIRECTS {
        let parsed = parse_http_url(&current_url)?;
        let req = Request::builder()
            .method(Method::GET)
            .uri(&parsed.path_and_query)
            .header(HOST, &parsed.host_header)
            .header(USER_AGENT, USER_AGENT_VALUE)
            .header(ACCEPT, accept)
            .header(ACCEPT_ENCODING, "identity")
            .header(CONNECTION, "close")
            .body(Empty::<Bytes>::new())
            .context("Could not build HTTP GET request.")?;

        let (resp, conn_driver) = timeout(req_timeout, async {
            let stream = connect_http_stream(&parsed).await?;
            let (mut sender, conn) = http1::handshake(TokioIo::new(stream))
                .await
                .context("HTTP/1.1 handshake failed.")?;
            let conn_driver = tokio::spawn(async move {
                let _ = conn.await;
            });
            let resp = sender
                .send_request(req)
                .await
                .context("HTTP GET request failed.")?;
            Ok::<_, anyhow::Error>((resp, conn_driver))
        })
        .await
        .with_context(|| format!("Timed out requesting `{current_url}`."))??;

        let status = resp.status();
        if matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            conn_driver.abort();
            ensure!(
                hop < MAX_REDIRECTS,
                "Exceeded maximum redirect limit ({MAX_REDIRECTS}) while fetching `{initial_url}`."
            );
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("HTTP {status} redirect missing Location header."))?;
            let next_url = resolve_redirect_url(&parsed, location)?;
            let next_parsed = parse_http_url(&next_url)?;
            ensure!(
                !(parsed.use_tls && !next_parsed.use_tls),
                "Refusing insecure HTTPS -> HTTP redirect downgrade to `{next_url}`."
            );
            current_url = next_url;
            continue;
        }

        if !status.is_success() {
            conn_driver.abort();
            bail!("HTTP {status} from `{current_url}`.");
        }

        return Ok((resp, conn_driver));
    }

    bail!("Exceeded maximum redirect limit while fetching `{initial_url}`.")
}

async fn fetch_small_bytes(url: &str, accept: &str, req_timeout: Duration) -> Result<Bytes> {
    let (resp, conn_driver) = open_http_get_following_redirects(url, accept, req_timeout).await?;
    let body_res = timeout(
        req_timeout,
        Limited::new(resp.into_body(), MAX_METADATA_BYTES).collect(),
    )
    .await
    .with_context(|| format!("Timed out reading response body from `{url}`."))?
    .map_err(|err| anyhow!("Could not read response body from `{url}`: {err}"))
    .map(|collected| collected.to_bytes());
    conn_driver.abort();
    body_res
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
    };

    use sha2::{Digest, Sha256};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::{
        ReleaseAsset, ReleaseInfo, SemVer, UpdateSource, bytes_to_hex,
        check_for_update_with_endpoints, download_and_verify_asset, is_newer_version,
        parse_http_url, parse_release_json, parse_semver, parse_sha256sums, resolve_redirect_url,
        select_asset_for_target,
    };

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "remoters-update-test-{prefix}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const REAL_CNB_RELEASE_FIXTURE: &str = r###"{
        "id": "2127038638894100480",
        "tag_name": "v0.3.0",
        "tag_commitish": "refs/tags/v0.3.0",
        "name": "Remote.rs v0.3.0",
        "body": "## What's New\n- Auto-updater\n- Self-hosted coturn HMAC",
        "draft": false,
        "prerelease": false,
        "is_latest": true,
        "assets": [
            {
                "id": "1",
                "name": "Remote.rs-0.3.0-macos-arm64.dmg",
                "size": 19060939,
                "hash_algo": "sha256",
                "hash_value": "55b67ebeb8ccd2d610f91b8806c69f41adbcc8ffe2b3933d7237fdc1d01c3195",
                "browser_download_url": "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/Remote.rs-0.3.0-macos-arm64.dmg"
            },
            {
                "id": "2",
                "name": "Remote.rs-0.3.0-macos-arm64.dmg.sha256",
                "size": 98,
                "hash_algo": "sha256",
                "hash_value": "a4a3a6c071b02c5398bf5b1998a998c05c764dae632d218c20d570417fe7a9d0",
                "browser_download_url": "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/Remote.rs-0.3.0-macos-arm64.dmg.sha256"
            },
            {
                "id": "3",
                "name": "Remote.rs-Setup-0.3.0-x64.exe",
                "size": 14229767,
                "hash_algo": "sha256",
                "hash_value": "5f94d8740bea68336fe10c9b58473d0dd63ff0199555b28397f8853de69d19ae",
                "browser_download_url": "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/Remote.rs-Setup-0.3.0-x64.exe"
            },
            {
                "id": "4",
                "name": "remoters_0.3.0_amd64.deb",
                "size": 19930404,
                "hash_algo": "sha256",
                "hash_value": "66035fb940c4937452860553b5ec6a408b203c61beaa6dace1ea1d1adae7d035",
                "browser_download_url": "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/remoters_0.3.0_amd64.deb"
            },
            {
                "id": "5",
                "name": "Remote.rs-0.3.0-android.apk",
                "size": 39532417,
                "hash_algo": "sha256",
                "hash_value": "7d563d69f5235c9d995adac1d275bbd237317d505fa601a857ee0faa4b9cbb9c",
                "browser_download_url": "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/Remote.rs-0.3.0-android.apk"
            },
            {
                "id": "6",
                "name": "SHA256SUMS.txt",
                "size": 595,
                "hash_algo": "sha256",
                "hash_value": "63f7771544c742aca12e268b57146143e976be54d347715bfb3b58a7ed424841",
                "browser_download_url": "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/SHA256SUMS.txt"
            }
        ]
    }"###;

    const REAL_GITHUB_RELEASE_FIXTURE: &str = r#"{
        "tag_name": "v0.3.0",
        "name": "Remote.rs v0.3.0",
        "body": "GitHub release notes",
        "html_url": "https://github.com/yongtong19/remoters/releases/tag/v0.3.0",
        "assets": [
            {
                "name": "Remote.rs-0.3.0-macos-arm64.dmg",
                "size": 19060939,
                "digest": "sha256:55b67ebeb8ccd2d610f91b8806c69f41adbcc8ffe2b3933d7237fdc1d01c3195",
                "browser_download_url": "https://github.com/yongtong19/remoters/releases/download/v0.3.0/Remote.rs-0.3.0-macos-arm64.dmg"
            },
            {
                "name": "SHA256SUMS.txt",
                "size": 595,
                "digest": "sha256:63f7771544c742aca12e268b57146143e976be54d347715bfb3b58a7ed424841",
                "browser_download_url": "https://github.com/yongtong19/remoters/releases/download/v0.3.0/SHA256SUMS.txt"
            }
        ]
    }"#;

    #[test]
    fn parses_and_compares_semver() {
        assert_eq!(
            parse_semver("v0.3.0").unwrap(),
            SemVer {
                major: 0,
                minor: 3,
                patch: 0,
                pre: None
            }
        );
        assert_eq!(
            parse_semver("0.3.0-rc.2+20261129").unwrap(),
            SemVer {
                major: 0,
                minor: 3,
                patch: 0,
                pre: Some("rc.2".into())
            }
        );

        assert!(is_newer_version("0.2.2", "v0.3.0"));
        assert!(is_newer_version("v0.3.0-rc.1", "0.3.0"));
        assert!(is_newer_version("0.3.0-alpha.2", "0.3.0-alpha.10"));
        assert!(!is_newer_version("0.3.0", "0.3.0"));
        assert!(!is_newer_version("0.3.0", "0.3.0-rc.1"));
        assert!(!is_newer_version("0.3.1", "0.3.0"));
        assert!(!is_newer_version("not-a-ver", "0.3.0"));

        assert!(parse_semver("").is_err());
        assert!(parse_semver("0.3").is_err());
        assert!(parse_semver("0.3.0.1").is_err());
        assert!(parse_semver("0.3.0-").is_err());
    }

    #[test]
    fn parses_cnb_and_github_release_fixtures_and_selects_platform_assets() {
        let cnb = parse_release_json(REAL_CNB_RELEASE_FIXTURE.as_bytes(), UpdateSource::Cnb)
            .expect("CNB release JSON must parse");
        assert_eq!(cnb.version, "0.3.0");
        assert_eq!(cnb.tag, "v0.3.0");
        assert_eq!(cnb.title, "Remote.rs v0.3.0");
        assert_eq!(cnb.source, UpdateSource::Cnb);
        assert_eq!(
            cnb.html_url,
            "https://cnb.cool/yongtong.me/remote.rs/-/releases/tag/v0.3.0"
        );
        assert_eq!(
            cnb.sha256sums_url.as_deref(),
            Some(
                "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/SHA256SUMS.txt"
            )
        );

        let mac = select_asset_for_target(&cnb, "macos", "aarch64").unwrap();
        assert_eq!(mac.name, "Remote.rs-0.3.0-macos-arm64.dmg");
        assert_eq!(
            mac.sha256.as_deref(),
            Some("55b67ebeb8ccd2d610f91b8806c69f41adbcc8ffe2b3933d7237fdc1d01c3195")
        );

        let win = select_asset_for_target(&cnb, "windows", "x86_64").unwrap();
        assert_eq!(win.name, "Remote.rs-Setup-0.3.0-x64.exe");

        let linux = select_asset_for_target(&cnb, "linux", "x86_64").unwrap();
        assert_eq!(linux.name, "remoters_0.3.0_amd64.deb");

        let android = select_asset_for_target(&cnb, "android", "aarch64").unwrap();
        assert_eq!(android.name, "Remote.rs-0.3.0-android.apk");

        let gh = parse_release_json(REAL_GITHUB_RELEASE_FIXTURE.as_bytes(), UpdateSource::GitHub)
            .expect("GitHub release JSON must parse");
        assert_eq!(gh.source, UpdateSource::GitHub);
        assert_eq!(
            gh.html_url,
            "https://github.com/yongtong19/remoters/releases/tag/v0.3.0"
        );
        assert_eq!(
            gh.assets[0].sha256.as_deref(),
            Some("55b67ebeb8ccd2d610f91b8806c69f41adbcc8ffe2b3933d7237fdc1d01c3195")
        );
    }

    #[test]
    fn parses_sha256sums_manifest() {
        let raw = "\
# generated checksums
7d563d69f5235c9d995adac1d275bbd237317d505fa601a857ee0faa4b9cbb9c  Remote.rs-0.2.2-android.apk
55B67EBEB8CCD2D610F91B8806C69F41ADBCC8FFE2B3933D7237FDC1D01C3195 *./Remote.rs-0.2.2-macos-arm64.dmg
badhash  ignored.bin
";
        let map = parse_sha256sums(raw);
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("Remote.rs-0.2.2-android.apk").map(String::as_str),
            Some("7d563d69f5235c9d995adac1d275bbd237317d505fa601a857ee0faa4b9cbb9c")
        );
        assert_eq!(
            map.get("Remote.rs-0.2.2-macos-arm64.dmg")
                .map(String::as_str),
            Some("55b67ebeb8ccd2d610f91b8806c69f41adbcc8ffe2b3933d7237fdc1d01c3195")
        );
    }

    #[tokio::test]
    async fn check_for_update_prefers_cnb_and_falls_back_to_github() {
        // 1. Primary CNB succeeds -> UpdateSource::Cnb
        let cnb_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cnb_addr = cnb_listener.local_addr().unwrap();
        let cnb_task = tokio::spawn(async move {
            let (mut sock, _) = cnb_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req.to_ascii_lowercase()
                    .contains("accept: application/json")
            );
            let body = REAL_CNB_RELEASE_FIXTURE;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let result = check_for_update_with_endpoints(
            "0.2.2",
            &format!("http://{cnb_addr}/latest"),
            "http://127.0.0.1:1/never-reached",
        )
        .await
        .unwrap();
        cnb_task.await.unwrap();
        assert!(result.update_available);
        assert_eq!(result.current_version, "0.2.2");
        assert_eq!(result.latest.as_ref().unwrap().source, UpdateSource::Cnb);

        // 2. Primary CNB fails (503) -> seamlessly falls back to GitHub
        let failing_cnb = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let failing_cnb_addr = failing_cnb.local_addr().unwrap();
        let fail_task = tokio::spawn(async move {
            let (mut sock, _) = failing_cnb.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let gh_task = tokio::spawn(async move {
            let (mut sock, _) = gh_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = REAL_GITHUB_RELEASE_FIXTURE;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let fallback = check_for_update_with_endpoints(
            "0.3.0",
            &format!("http://{failing_cnb_addr}/latest"),
            &format!("http://{gh_addr}/latest"),
        )
        .await
        .unwrap();
        fail_task.await.unwrap();
        gh_task.await.unwrap();
        assert!(!fallback.update_available);
        assert_eq!(
            fallback.latest.as_ref().unwrap().source,
            UpdateSource::GitHub
        );
    }

    #[tokio::test]
    async fn download_and_verify_follows_redirects_and_rejects_bad_sha256() {
        let payload = Arc::new(b"Remote.rs v0.3.0 verified binary payload!!".to_vec());
        let expected_hex = bytes_to_hex(&Sha256::digest(&payload[..]));

        // Final file server
        let asset_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let asset_addr = asset_listener.local_addr().unwrap();
        let payload_clone = payload.clone();
        let asset_server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = asset_listener.accept().await.unwrap();
                let mut buf = vec![0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_clone.len()
                );
                sock.write_all(header.as_bytes()).await.unwrap();
                sock.write_all(&payload_clone).await.unwrap();
            }
        });

        // 302 redirector -> 307 redirector -> asset server
        let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let redir_server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = redir_listener.accept().await.unwrap();
                let mut buf = vec![0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /start ") {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: /hop2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let resp = format!(
                        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{asset_addr}/asset.dmg\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let dir = temp_test_dir("verify");
        let dest = dir.join("Remote.rs-0.3.0-macos-arm64.dmg");
        let mut progress_events: Vec<(u64, Option<u64>)> = Vec::new();
        let saved = download_and_verify_asset(
            &format!("http://{redir_addr}/start"),
            &expected_hex,
            &dest,
            |done, total| progress_events.push((done, total)),
        )
        .await
        .expect("verified download must succeed");

        assert_eq!(saved, dest);
        assert_eq!(fs::read(&dest).unwrap(), &payload[..]);
        assert_eq!(
            progress_events.last().copied(),
            Some((payload.len() as u64, Some(payload.len() as u64)))
        );

        // Now test SHA-256 mismatch: must fail and NOT leave destination or temp file behind.
        let bad_dest = dir.join("tampered.dmg");
        let bad_sha = "0".repeat(64);
        let err = download_and_verify_asset(
            &format!("http://{redir_addr}/start"),
            &bad_sha,
            &bad_dest,
            |_, _| {},
        )
        .await
        .expect_err("tampered digest must be rejected");
        assert!(err.to_string().contains("SHA-256 verification failed"));
        assert!(!bad_dest.exists());

        // Ensure no lingering .part temp files remain
        let leftover: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".part."))
            .collect();
        assert!(leftover.is_empty(), "temp .part files were not cleaned up");

        asset_server.await.unwrap();
        redir_server.await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_future_is_send_when_callback_is_send() {
        fn assert_send<T: Send>(_: T) {}
        let path = PathBuf::from("/tmp/dummy");
        assert_send(async move {
            let _ = download_and_verify_asset(
                "http://127.0.0.1:1/a",
                &"0".repeat(64),
                &path,
                |_, _| {},
            )
            .await;
        });
    }

    #[test]
    fn select_asset_ignores_sha256_sidecars() {
        let release = ReleaseInfo {
            version: "0.3.0".into(),
            tag: "v0.3.0".into(),
            title: "Remote.rs v0.3.0".into(),
            notes: String::new(),
            html_url: "https://example.com".into(),
            source: UpdateSource::Cnb,
            assets: vec![ReleaseAsset {
                name: "Remote.rs-0.3.0-macos-arm64.dmg.sha256".into(),
                download_url: "https://example.com/a.sha256".into(),
                size: 98,
                sha256: None,
            }],
            sha256sums_url: None,
        };
        assert!(select_asset_for_target(&release, "macos", "aarch64").is_none());
    }

    #[test]
    fn resolve_redirect_handles_scheme_relative_and_blocks_https_downgrade() {
        let https_base =
            parse_http_url("https://cnb.cool/yongtong.me/remote.rs/-/releases/latest").unwrap();

        assert_eq!(
            resolve_redirect_url(&https_base, "//asset.cnb.cool/assets/t/abc123").unwrap(),
            "https://asset.cnb.cool/assets/t/abc123"
        );
        assert_eq!(
            resolve_redirect_url(&https_base, "/other/path?x=1").unwrap(),
            "https://cnb.cool/other/path?x=1"
        );
        assert_eq!(
            resolve_redirect_url(&https_base, "v0.3.0").unwrap(),
            "https://cnb.cool/yongtong.me/remote.rs/-/releases/v0.3.0"
        );
        assert_eq!(
            resolve_redirect_url(
                &https_base,
                "https://objects.githubusercontent.com/file.dmg"
            )
            .unwrap(),
            "https://objects.githubusercontent.com/file.dmg"
        );

        let downgrade_err =
            resolve_redirect_url(&https_base, "http://insecure.example.com/asset.dmg")
                .expect_err("HTTPS -> HTTP redirect downgrade must be rejected");
        assert!(
            downgrade_err.to_string().contains("downgrade"),
            "unexpected downgrade error: {downgrade_err}"
        );

        // HTTP -> HTTPS upgrade is allowed.
        let http_base = parse_http_url("http://127.0.0.1:8080/start").unwrap();
        assert_eq!(
            resolve_redirect_url(&http_base, "https://example.com/file.dmg").unwrap(),
            "https://example.com/file.dmg"
        );
    }

    #[tokio::test]
    async fn cancelling_download_mid_stream_cleans_up_part_file() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (_release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let _ = sock.read(&mut buf).await;
            // Advertise 1024 bytes, send only 16 bytes, then stall until cancelled.
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n0123456789abcdef";
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
            let _ = release_rx.await;
        });

        let dir = temp_test_dir("cancel");
        let dest = dir.join("cancelled.dmg");
        let sha = "a".repeat(64);
        let url = format!("http://{addr}/slow");
        let dest_clone = dest.clone();

        let mut started_tx = Some(started_tx);
        let handle = tokio::spawn(async move {
            let _ = download_and_verify_asset(&url, &sha, &dest_clone, move |done, _| {
                if done > 0 {
                    if let Some(tx) = started_tx.take() {
                        let _ = tx.send(());
                    }
                }
            })
            .await;
        });

        started_rx.await.expect("first chunk should arrive");
        handle.abort();
        let _ = handle.await;

        let leftover: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".part."))
            .collect();
        assert!(
            leftover.is_empty(),
            "orphan .part files remained after cancellation: {leftover:?}"
        );
        assert!(!dest.exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}
