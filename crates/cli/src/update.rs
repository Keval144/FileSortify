//! GitHub Releases update checker, SHA-256 verifier, and atomic self-updater.

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use filesortify_core::config::{state_dir, UpdateConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Current running CLI version compiled from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_API_BYTES: u64 = 1024 * 1024;
const MAX_CHECKSUMS_BYTES: u64 = 128 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 50 * 1024 * 1024;
const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";

/// Classification of how the currently running executable appears to be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// Standalone binary that can safely self-update in place.
    Standalone,
    /// Managed by npm, Cargo, or a system package manager (do not overwrite silently).
    PackageManager {
        /// Suggested user-facing upgrade command.
        hint: &'static str,
    },
    /// Built inside a local Cargo `target/debug` or `target/release` directory.
    DevBuild,
}

/// Platform release artifact descriptor matching `.github/workflows/release.yml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseTarget {
    /// Rust target triple used in the archive filename.
    pub triple: &'static str,
    /// Archive extension (`tar.gz` or `zip`).
    pub archive_ext: &'static str,
    /// Main CLI binary filename inside the archive.
    pub cli_bin: &'static str,
    /// Optional sibling TUI binary filename inside the archive.
    pub tui_bin: &'static str,
}

impl ReleaseTarget {
    /// Expected GitHub Release asset name for this target.
    pub fn asset_name(self) -> String {
        format!("filesortify-{}.{}", self.triple, self.archive_ext)
    }
}

/// Return the release target metadata for the current OS and CPU architecture.
pub fn current_target() -> Option<ReleaseTarget> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(ReleaseTarget {
            triple: "x86_64-unknown-linux-musl",
            archive_ext: "tar.gz",
            cli_bin: "filesortify",
            tui_bin: "filesortify-tui",
        })
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(ReleaseTarget {
            triple: "aarch64-unknown-linux-gnu",
            archive_ext: "tar.gz",
            cli_bin: "filesortify",
            tui_bin: "filesortify-tui",
        })
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        Some(ReleaseTarget {
            triple: "x86_64-pc-windows-msvc",
            archive_ext: "zip",
            cli_bin: "filesortify.exe",
            tui_bin: "filesortify-tui.exe",
        })
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        Some(ReleaseTarget {
            triple: "aarch64-pc-windows-msvc",
            archive_ext: "zip",
            cli_bin: "filesortify.exe",
            tui_bin: "filesortify-tui.exe",
        })
    } else {
        None
    }
}

/// Minimal `SemVer` value (`major.minor.patch[-prerelease]`) with zero extra crate dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Major version component.
    pub major: u64,
    /// Minor version component.
    pub minor: u64,
    /// Patch version component.
    pub patch: u64,
    /// Optional dot-separated prerelease identifiers.
    pub prerelease: Vec<String>,
}

impl Version {
    /// Parse a version string with optional leading `v` and optional `+build` metadata.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let without_build = without_v.split('+').next().unwrap_or(without_v);
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let parse_part = |part: Option<&str>, label: &str| -> Result<u64> {
            let text = part.with_context(|| format!("missing {label} component in {raw:?}"))?;
            text.parse::<u64>()
                .with_context(|| format!("invalid {label} component {text:?} in {raw:?}"))
        };

        let major = parse_part(parts.next(), "major")?;
        let minor = parse_part(parts.next(), "minor")?;
        let patch = parse_part(parts.next(), "patch")?;
        if parts.next().is_some() {
            bail!("too many version segments in {raw:?}");
        }

        let prerelease = match pre {
            Some(p) if !p.is_empty() => p.split('.').map(str::to_string).collect(),
            Some(_) => bail!("empty prerelease suffix in {raw:?}"),
            None => Vec::new(),
        };

        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => compare_prerelease(&self.prerelease, &other.prerelease),
                },
            )
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &[String], b: &[String]) -> Ordering {
    for (left, right) in a.iter().zip(b.iter()) {
        if left == right {
            continue;
        }
        return match (left.parse::<u64>(), right.parse::<u64>()) {
            (Ok(ln), Ok(rn)) => ln.cmp(&rn),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => left.cmp(right),
        };
    }
    a.len().cmp(&b.len())
}

/// Asset metadata parsed from the GitHub Releases API.
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseAsset {
    /// Asset filename.
    pub name: String,
    /// HTTPS browser download URL for the asset.
    pub browser_download_url: String,
}

/// Release metadata returned by `GET /repos/{owner}/{repo}/releases/latest`.
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseInfo {
    /// Git tag name (e.g. `v0.2.3`).
    pub tag_name: String,
    /// Web URL of the release page.
    pub html_url: String,
    /// Whether this release is a draft.
    #[serde(default)]
    pub draft: bool,
    /// Whether this release is marked as a prerelease.
    #[serde(default)]
    pub prerelease: bool,
    /// Downloadable assets attached to the release.
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

/// Persisted state preventing excessive GitHub API polling across restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateState {
    /// Unix epoch timestamp (seconds) of the last completed update check attempt.
    pub last_checked_unix: u64,
    /// Latest release tag observed during the last check (without leading `v`).
    pub latest_version: Option<String>,
    /// Version for which an "update available" notice was already emitted.
    pub last_notified_version: Option<String>,
    /// Version most recently installed by the self-updater.
    pub last_updated_to: Option<String>,
    /// Last error message recorded during a check or install attempt.
    pub last_error: Option<String>,
}

/// Structured outcome of an update check or installation run.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateOutcome {
    /// Version currently running before this action.
    pub current_version: String,
    /// Latest release version reported by GitHub Releases.
    pub latest_version: String,
    /// Release web URL.
    pub release_url: String,
    /// Outcome status string (`up_to_date`, `update_available`, `updated`, `managed_install`).
    pub status: &'static str,
    /// Whether the executable was replaced on disk.
    pub installed: bool,
    /// Whether the optional sibling `filesortify-tui` binary was also updated.
    pub tui_updated: bool,
    /// Optional human-readable detail or upgrade hint.
    pub message: Option<String>,
}

/// Abstract HTTP client for GitHub Releases so updater tests run offline.
pub trait ReleaseClient {
    /// Fetch JSON metadata for the latest published release of `repo`.
    fn fetch_latest_release(&self, repo: &str) -> Result<ReleaseInfo>;
    /// Download a release asset body enforcing a hard byte ceiling.
    fn download_bytes(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>>;
}

/// Synchronous `ureq` + `rustls` (`ring` + `webpki-roots`) client.
pub struct UreqReleaseClient {
    agent: ureq::Agent,
}

impl UreqReleaseClient {
    /// Build a client configured with strict timeouts and `ring`-backed `rustls`.
    pub fn new(timeout: Duration) -> Self {
        // Use `ring` instead of `aws-lc-rs` so cross-compilation (musl, aarch64, Windows) needs no cmake/nasm.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(timeout))
            .build();
        Self {
            agent: config.into(),
        }
    }
}

impl ReleaseClient for UreqReleaseClient {
    fn fetch_latest_release(&self, repo: &str) -> Result<ReleaseInfo> {
        let url = format!("https://api.github.com/repos/{repo}/releases/latest");
        let mut resp = self
            .agent
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", format!("filesortify/{CURRENT_VERSION}"))
            .call()
            .with_context(|| format!("failed to query {url}"))?;
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_API_BYTES)
            .read_to_string()
            .context("failed to read GitHub release response")?;
        let info: ReleaseInfo =
            serde_json::from_str(&body).context("failed to parse GitHub release JSON")?;
        Ok(info)
    }

    fn download_bytes(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>> {
        validate_https_url(url)?;
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", format!("filesortify/{CURRENT_VERSION}"))
            .call()
            .with_context(|| format!("failed to download {url}"))?;
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(max_bytes)
            .read_to_vec()
            .with_context(|| format!("failed to read download body from {url}"))?;
        Ok(bytes)
    }
}

/// Default path for the persisted update state file (`$XDG_STATE_HOME/filesortify/update-state.json`).
pub fn update_state_path() -> PathBuf {
    state_dir().join("update-state.json")
}

/// Load persisted [`UpdateState`], returning defaults if absent or unreadable.
pub fn load_state(path: &Path) -> UpdateState {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Persist [`UpdateState`] atomically via a same-directory temp file.
pub fn save_state(path: &Path, state: &UpdateState) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let encoded = serde_json::to_string_pretty(state)?;
    fs::write(&tmp, encoded).with_context(|| format!("failed to write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("failed to replace {}", path.display()))?;
    Ok(())
}

/// Return current Unix epoch seconds.
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Return `true` when enough time has elapsed since the previous check.
pub fn should_check(state: &UpdateState, now_unix: u64, interval: Duration) -> bool {
    let elapsed = now_unix.saturating_sub(state.last_checked_unix);
    state.last_checked_unix == 0 || elapsed >= interval.as_secs()
}

/// Inspect the running executable path to avoid clobbering package-manager or dev installs.
pub fn detect_install_kind(exe_path: &Path) -> InstallKind {
    let normalized = exe_path.to_string_lossy().replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();

    if lower.contains("/node_modules/") {
        return InstallKind::PackageManager {
            hint: "npm update -g filesortify",
        };
    }
    if lower.contains("/target/debug/") || lower.contains("/target/release/") {
        return InstallKind::DevBuild;
    }
    if lower.contains("/.cargo/bin/") {
        return InstallKind::PackageManager {
            hint: "cargo install --git https://github.com/Keval144/FileSortify filesortify-cli --force",
        };
    }

    #[cfg(unix)]
    {
        if lower.starts_with("/usr/bin/")
            || lower.starts_with("/bin/")
            || lower.starts_with("/usr/lib/")
            || lower.starts_with("/opt/")
        {
            return InstallKind::PackageManager {
                hint: "update using your package manager (e.g. yay -Syu filesortify-bin)",
            };
        }
    }

    InstallKind::Standalone
}

/// Parse a `SHA256SUMS.txt` file and return the lowercase 64-char hex digest for `asset_name`.
pub fn parse_sha256_sums(contents: &str, asset_name: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut split = trimmed.splitn(2, char::is_whitespace);
        let hash = split.next()?.trim();
        let rest = split.next()?.trim();
        let name = rest.strip_prefix('*').unwrap_or(rest).trim();
        let basename = name.rsplit('/').next().unwrap_or(name);
        if (name == asset_name || basename == asset_name)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Verify that `bytes` matches the expected lowercase hex SHA-256 digest.
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<()> {
    let actual = sha256_hex(bytes);
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        bail!("SHA-256 checksum mismatch: expected {expected}, got {actual}");
    }
    Ok(())
}

/// Compute lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Reject non-HTTPS URLs before making asset downloads.
pub fn validate_https_url(url: &str) -> Result<()> {
    if !url.starts_with("https://") {
        bail!("refusing non-HTTPS update URL: {url}");
    }
    Ok(())
}

/// Clean up any leftover `.old` backup left behind by a prior Windows self-update.
pub fn cleanup_stale_backup(exe_path: &Path) {
    let backup = backup_path_for(exe_path);
    if backup.exists() {
        let _ = fs::remove_file(&backup);
    }
    let tui_name = if cfg!(windows) {
        "filesortify-tui.exe"
    } else {
        "filesortify-tui"
    };
    if let Some(parent) = exe_path.parent() {
        let tui_backup = backup_path_for(&parent.join(tui_name));
        if tui_backup.exists() {
            let _ = fs::remove_file(&tui_backup);
        }
    }
}

fn backup_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Extracted binary payloads from a verified release archive.
pub struct ExtractedBinaries {
    /// Bytes for the main `filesortify` executable.
    pub cli: Vec<u8>,
    /// Optional bytes for the sibling `filesortify-tui` executable.
    pub tui: Option<Vec<u8>>,
}

/// Safely extract only the expected CLI (and optional TUI) binary from a release archive.
pub fn extract_binaries(archive_bytes: &[u8], target: ReleaseTarget) -> Result<ExtractedBinaries> {
    match target.archive_ext {
        "tar.gz" => extract_tar_gz(archive_bytes, target),
        "zip" => extract_zip(archive_bytes, target),
        other => bail!("unsupported release archive format: {other}"),
    }
}

#[cfg(unix)]
fn extract_tar_gz(archive_bytes: &[u8], target: ReleaseTarget) -> Result<ExtractedBinaries> {
    use std::io::Read;

    let gz = flate2::read::GzDecoder::new(archive_bytes);
    let mut archive = tar::Archive::new(gz);
    let mut cli_bytes = None;
    let mut tui_bytes = None;

    for entry in archive
        .entries()
        .context("failed to read tar.gz release archive")?
    {
        let mut entry = entry.context("corrupt tar.gz entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("invalid path in tar.gz archive")?;
        if path.components().count() > 2 {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == target.cli_bin {
            let mut buf = Vec::new();
            entry
                .by_ref()
                .take(MAX_BINARY_BYTES + 1)
                .read_to_end(&mut buf)?;
            if buf.len() as u64 > MAX_BINARY_BYTES {
                bail!("extracted {} exceeds size limit", target.cli_bin);
            }
            cli_bytes = Some(buf);
        } else if name == target.tui_bin {
            let mut buf = Vec::new();
            entry
                .by_ref()
                .take(MAX_BINARY_BYTES + 1)
                .read_to_end(&mut buf)?;
            if buf.len() as u64 <= MAX_BINARY_BYTES {
                tui_bytes = Some(buf);
            }
        }
    }

    let cli =
        cli_bytes.with_context(|| format!("{} missing from release archive", target.cli_bin))?;
    Ok(ExtractedBinaries {
        cli,
        tui: tui_bytes,
    })
}

#[cfg(not(unix))]
fn extract_tar_gz(_archive_bytes: &[u8], _target: ReleaseTarget) -> Result<ExtractedBinaries> {
    bail!("tar.gz extraction is only compiled on Unix targets")
}

#[cfg(windows)]
fn extract_zip(archive_bytes: &[u8], target: ReleaseTarget) -> Result<ExtractedBinaries> {
    use std::io::Read;

    let cursor = io::Cursor::new(archive_bytes);
    let mut zip = zip::ZipArchive::new(cursor).context("failed to open zip release archive")?;
    let mut cli_bytes = None;
    let mut tui_bytes = None;

    for idx in 0..zip.len() {
        let mut file = zip.by_index(idx).context("corrupt zip entry")?;
        if file.is_dir() {
            continue;
        }
        let Some(enclosed) = file.enclosed_name() else {
            continue;
        };
        if enclosed.components().count() > 2 {
            continue;
        }
        let Some(name) = enclosed.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case(target.cli_bin) {
            let mut buf = Vec::new();
            file.by_ref()
                .take(MAX_BINARY_BYTES + 1)
                .read_to_end(&mut buf)?;
            if buf.len() as u64 > MAX_BINARY_BYTES {
                bail!("extracted {} exceeds size limit", target.cli_bin);
            }
            cli_bytes = Some(buf);
        } else if name.eq_ignore_ascii_case(target.tui_bin) {
            let mut buf = Vec::new();
            file.by_ref()
                .take(MAX_BINARY_BYTES + 1)
                .read_to_end(&mut buf)?;
            if buf.len() as u64 <= MAX_BINARY_BYTES {
                tui_bytes = Some(buf);
            }
        }
    }

    let cli =
        cli_bytes.with_context(|| format!("{} missing from release archive", target.cli_bin))?;
    Ok(ExtractedBinaries {
        cli,
        tui: tui_bytes,
    })
}

#[cfg(not(windows))]
fn extract_zip(_archive_bytes: &[u8], _target: ReleaseTarget) -> Result<ExtractedBinaries> {
    bail!("zip extraction is only compiled on Windows targets")
}

/// Atomically replace `dest_path` using a sibling temp file on the same filesystem.
///
/// On Windows, the running executable cannot be overwritten directly, so it is moved to
/// `dest_path.old` first and rolled back if moving the replacement into place fails.
pub fn replace_binary(dest_path: &Path, new_bytes: &[u8]) -> Result<()> {
    let parent = dest_path
        .parent()
        .context("executable path has no parent directory")?;
    let file_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("filesortify");
    let tmp_path = parent.join(format!(
        ".filesortify-update-{}-{file_name}.tmp",
        std::process::id()
    ));

    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(new_bytes)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&tmp_path)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&tmp_path, perms)?;
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err)
            .with_context(|| format!("failed to stage update at {}", tmp_path.display()));
    }

    #[cfg(windows)]
    {
        let backup = backup_path_for(dest_path);
        if backup.exists() {
            let _ = fs::remove_file(&backup);
        }
        let had_existing = dest_path.exists();
        if had_existing {
            if let Err(err) = fs::rename(dest_path, &backup) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err).with_context(|| {
                    format!(
                        "failed to move running binary aside to {}",
                        backup.display()
                    )
                });
            }
        }
        if let Err(err) = fs::rename(&tmp_path, dest_path) {
            if had_existing {
                let _ = fs::rename(&backup, dest_path);
            }
            let _ = fs::remove_file(&tmp_path);
            return Err(err)
                .with_context(|| format!("failed to install update at {}", dest_path.display()));
        }
    }

    #[cfg(not(windows))]
    {
        if let Err(err) = fs::rename(&tmp_path, dest_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err)
                .with_context(|| format!("failed to install update at {}", dest_path.display()));
        }
    }

    Ok(())
}

/// Core update workflow parameterized by HTTP client, target, executable path, and state path.
#[allow(clippy::too_many_arguments)]
pub fn check_and_apply(
    client: &dyn ReleaseClient,
    config: &UpdateConfig,
    current_version: &str,
    target: ReleaseTarget,
    exe_path: &Path,
    state_path: &Path,
    now_unix: u64,
    install_if_newer: bool,
    force_install: bool,
) -> Result<UpdateOutcome> {
    let mut state = load_state(state_path);
    state.last_checked_unix = now_unix;

    let release = match client.fetch_latest_release(&config.repo) {
        Ok(r) => r,
        Err(err) => {
            state.last_error = Some(err.to_string());
            let _ = save_state(state_path, &state);
            return Err(err);
        }
    };

    if release.draft || release.prerelease {
        state.last_error = None;
        let _ = save_state(state_path, &state);
        return Ok(UpdateOutcome {
            current_version: current_version.to_string(),
            latest_version: current_version.to_string(),
            release_url: release.html_url,
            status: "up_to_date",
            installed: false,
            tui_updated: false,
            message: Some("latest release is a draft or prerelease; skipping".to_string()),
        });
    }

    let cur_ver = Version::parse(current_version)?;
    let latest_ver = Version::parse(&release.tag_name)?;
    let latest_clean = release
        .tag_name
        .strip_prefix('v')
        .or_else(|| release.tag_name.strip_prefix('V'))
        .unwrap_or(&release.tag_name)
        .to_string();

    state.latest_version = Some(latest_clean.clone());
    state.last_error = None;

    let is_newer = latest_ver > cur_ver;
    if !is_newer && !force_install {
        let _ = save_state(state_path, &state);
        return Ok(UpdateOutcome {
            current_version: current_version.to_string(),
            latest_version: latest_clean,
            release_url: release.html_url,
            status: "up_to_date",
            installed: false,
            tui_updated: false,
            message: None,
        });
    }

    if !install_if_newer {
        let _ = save_state(state_path, &state);
        return Ok(UpdateOutcome {
            current_version: current_version.to_string(),
            latest_version: latest_clean,
            release_url: release.html_url,
            status: "update_available",
            installed: false,
            tui_updated: false,
            message: Some("run `filesortify update` to install".to_string()),
        });
    }

    if !force_install {
        match detect_install_kind(exe_path) {
            InstallKind::Standalone => {}
            InstallKind::PackageManager { hint } => {
                let _ = save_state(state_path, &state);
                return Ok(UpdateOutcome {
                    current_version: current_version.to_string(),
                    latest_version: latest_clean,
                    release_url: release.html_url,
                    status: "managed_install",
                    installed: false,
                    tui_updated: false,
                    message: Some(format!("managed install detected; upgrade via: {hint}")),
                });
            }
            InstallKind::DevBuild => {
                let _ = save_state(state_path, &state);
                return Ok(UpdateOutcome {
                    current_version: current_version.to_string(),
                    latest_version: latest_clean,
                    release_url: release.html_url,
                    status: "managed_install",
                    installed: false,
                    tui_updated: false,
                    message: Some(
                        "local Cargo build detected; pull/rebuild or pass --force".to_string(),
                    ),
                });
            }
        }
    }

    let asset_name = target.asset_name();
    let archive_asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .with_context(|| {
            format!(
                "release {} does not contain asset {asset_name}",
                release.tag_name
            )
        })?;
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET)
        .with_context(|| {
            format!(
                "release {} does not contain {CHECKSUMS_ASSET}",
                release.tag_name
            )
        })?;

    let sums_bytes =
        client.download_bytes(&sums_asset.browser_download_url, MAX_CHECKSUMS_BYTES)?;
    let sums_text = String::from_utf8(sums_bytes).context("SHA256SUMS.txt is not valid UTF-8")?;
    let expected_sha = parse_sha256_sums(&sums_text, &asset_name)
        .with_context(|| format!("no SHA-256 checksum found for {asset_name}"))?;

    let archive_bytes =
        client.download_bytes(&archive_asset.browser_download_url, MAX_ARCHIVE_BYTES)?;
    verify_sha256(&archive_bytes, &expected_sha)?;

    let extracted = extract_binaries(&archive_bytes, target)?;
    replace_binary(exe_path, &extracted.cli)?;

    let mut tui_updated = false;
    if let (Some(tui_bytes), Some(parent)) = (extracted.tui, exe_path.parent()) {
        let tui_path = parent.join(target.tui_bin);
        if tui_path.exists() {
            if let Err(err) = replace_binary(&tui_path, &tui_bytes) {
                eprintln!(
                    "filesortify: failed to update sibling {}: {err}",
                    target.tui_bin
                );
            } else {
                tui_updated = true;
            }
        }
    }

    state.last_updated_to = Some(latest_clean.clone());
    state.last_notified_version = Some(latest_clean.clone());
    let _ = save_state(state_path, &state);

    Ok(UpdateOutcome {
        current_version: current_version.to_string(),
        latest_version: latest_clean,
        release_url: release.html_url,
        status: "updated",
        installed: true,
        tui_updated,
        message: if tui_updated {
            Some("updated filesortify and filesortify-tui".to_string())
        } else {
            None
        },
    })
}

/// Restart the current process with its original arguments after an in-place self-update.
///
/// Must be called only after releasing [`filesortify_watch::InstanceLock`] so the new daemon
/// instance can acquire the lock immediately.
pub fn restart_self() -> Result<()> {
    let exe = std::env::current_exe().context("failed to resolve executable path for restart")?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(&exe).args(&args).exec();
        bail!("failed to re-exec {}: {err}", exe.display());
    }

    #[cfg(windows)]
    {
        std::process::Command::new(&exe)
            .args(&args)
            .spawn()
            .with_context(|| format!("failed to relaunch {}", exe.display()))?;
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (exe, args);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    struct FakeReleaseClient {
        release: ReleaseInfo,
        sums: String,
        archive: Vec<u8>,
    }

    impl ReleaseClient for FakeReleaseClient {
        fn fetch_latest_release(&self, _repo: &str) -> Result<ReleaseInfo> {
            Ok(self.release.clone())
        }

        fn download_bytes(&self, url: &str, _max_bytes: u64) -> Result<Vec<u8>> {
            if url.ends_with(CHECKSUMS_ASSET) {
                Ok(self.sums.as_bytes().to_vec())
            } else {
                Ok(self.archive.clone())
            }
        }
    }

    #[cfg(unix)]
    fn build_tar_gz(cli_bytes: &[u8], tui_bytes: Option<&[u8]>) -> Vec<u8> {
        use flate2::write::GzEncoder;
        use flate2::Compression;

        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut builder = tar::Builder::new(encoder);

        let mut header = tar::Header::new_gnu();
        header.set_size(cli_bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "filesortify", cli_bytes)
            .unwrap();

        if let Some(tui) = tui_bytes {
            let mut h = tar::Header::new_gnu();
            h.set_size(tui.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            builder.append_data(&mut h, "filesortify-tui", tui).unwrap();
        }

        builder.into_inner().unwrap().finish().unwrap()
    }

    #[cfg(windows)]
    fn build_zip(cli_bytes: &[u8], tui_bytes: Option<&[u8]>) -> Vec<u8> {
        use zip::write::SimpleFileOptions;

        let mut cursor = io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            writer.start_file("filesortify.exe", opts).unwrap();
            writer.write_all(cli_bytes).unwrap();
            if let Some(tui) = tui_bytes {
                writer.start_file("filesortify-tui.exe", opts).unwrap();
                writer.write_all(tui).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn build_test_archive(cli_bytes: &[u8], tui_bytes: Option<&[u8]>) -> Vec<u8> {
        #[cfg(unix)]
        {
            build_tar_gz(cli_bytes, tui_bytes)
        }
        #[cfg(windows)]
        {
            build_zip(cli_bytes, tui_bytes)
        }
    }

    #[test]
    fn parses_and_compares_semver() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("v0.2.3") > v("0.2.2"));
        assert!(v("0.10.0") > v("0.2.9"));
        assert!(v("1.0.0") > v("0.9.9"));
        assert!(v("0.2.3-alpha.1") < v("0.2.3"));
        assert!(v("0.2.3-alpha.10") > v("0.2.3-alpha.2"));
        assert_eq!(v("v0.2.2+meta"), v("0.2.2"));
        assert!(Version::parse("not-a-version").is_err());
    }

    #[test]
    fn parses_and_verifies_sha256_sums() {
        let data = b"hello filesortify";
        let digest = sha256_hex(data);
        let sums = format!(
            "# comment\n\
             {digest}  filesortify-x86_64-unknown-linux-musl.tar.gz\n\
             0000000000000000000000000000000000000000000000000000000000000000 *other.zip\n"
        );
        let found = parse_sha256_sums(&sums, "filesortify-x86_64-unknown-linux-musl.tar.gz")
            .expect("should find digest");
        assert_eq!(found, digest);
        assert!(verify_sha256(data, &found).is_ok());
        assert!(verify_sha256(b"tampered", &found).is_err());
    }

    #[test]
    fn detects_install_kinds() {
        assert_eq!(
            detect_install_kind(Path::new("/home/u/.local/bin/filesortify")),
            InstallKind::Standalone
        );
        assert!(matches!(
            detect_install_kind(Path::new(
                "/usr/lib/node_modules/filesortify/bin/filesortify"
            )),
            InstallKind::PackageManager { .. }
        ));
        assert_eq!(
            detect_install_kind(Path::new("/home/u/repo/target/release/filesortify")),
            InstallKind::DevBuild
        );
        assert!(matches!(
            detect_install_kind(Path::new("/home/u/.cargo/bin/filesortify")),
            InstallKind::PackageManager { .. }
        ));
        #[cfg(unix)]
        assert!(matches!(
            detect_install_kind(Path::new("/usr/bin/filesortify")),
            InstallKind::PackageManager { .. }
        ));
    }

    #[test]
    fn should_check_respects_interval() {
        let interval = Duration::from_secs(86_400);
        let fresh = UpdateState::default();
        assert!(should_check(&fresh, 1_000, interval));

        let checked = UpdateState {
            last_checked_unix: 1_000,
            ..UpdateState::default()
        };
        assert!(!should_check(&checked, 1_000 + 3_600, interval));
        assert!(should_check(&checked, 1_000 + 86_400, interval));
    }

    #[test]
    fn check_and_apply_verifies_checksum_and_updates_binaries() {
        let Some(target) = current_target() else {
            return;
        };
        let tmp = TempDir::new().unwrap();
        let install_dir = tmp.path().join("bin");
        fs::create_dir_all(&install_dir).unwrap();
        let exe_path = install_dir.join(target.cli_bin);
        let tui_path = install_dir.join(target.tui_bin);
        let state_path = tmp.path().join("update-state.json");

        fs::write(&exe_path, b"old-cli").unwrap();
        fs::write(&tui_path, b"old-tui").unwrap();

        let archive = build_test_archive(b"new-cli", Some(b"new-tui"));
        let digest = sha256_hex(&archive);
        let asset_name = target.asset_name();
        let client = FakeReleaseClient {
            release: ReleaseInfo {
                tag_name: "v9.9.9".to_string(),
                html_url: "https://github.com/Keval144/FileSortify/releases/tag/v9.9.9".to_string(),
                draft: false,
                prerelease: false,
                assets: vec![
                    ReleaseAsset {
                        name: asset_name.clone(),
                        browser_download_url: format!(
                            "https://github.com/Keval144/FileSortify/releases/download/v9.9.9/{asset_name}"
                        ),
                    },
                    ReleaseAsset {
                        name: CHECKSUMS_ASSET.to_string(),
                        browser_download_url: format!(
                            "https://github.com/Keval144/FileSortify/releases/download/v9.9.9/{CHECKSUMS_ASSET}"
                        ),
                    },
                ],
            },
            sums: format!("{digest}  {asset_name}\n"),
            archive,
        };

        let cfg = UpdateConfig::default();
        let outcome = check_and_apply(
            &client,
            &cfg,
            "0.2.2",
            target,
            &exe_path,
            &state_path,
            5_000,
            true,
            false,
        )
        .unwrap();

        assert_eq!(outcome.status, "updated");
        assert!(outcome.installed);
        assert!(outcome.tui_updated);
        assert_eq!(fs::read(&exe_path).unwrap(), b"new-cli");
        assert_eq!(fs::read(&tui_path).unwrap(), b"new-tui");

        let saved = load_state(&state_path);
        assert_eq!(saved.last_checked_unix, 5_000);
        assert_eq!(saved.last_updated_to.as_deref(), Some("9.9.9"));
    }

    #[test]
    fn check_and_apply_rejects_bad_checksum_without_touching_binary() {
        let Some(target) = current_target() else {
            return;
        };
        let tmp = TempDir::new().unwrap();
        let install_dir = tmp.path().join("bin");
        fs::create_dir_all(&install_dir).unwrap();
        let exe_path = install_dir.join(target.cli_bin);
        let state_path = tmp.path().join("update-state.json");
        fs::write(&exe_path, b"original-cli").unwrap();

        let archive = build_test_archive(b"malicious-cli", None);
        let asset_name = target.asset_name();
        let client = FakeReleaseClient {
            release: ReleaseInfo {
                tag_name: "v9.9.9".to_string(),
                html_url: "https://github.com/Keval144/FileSortify/releases/tag/v9.9.9".to_string(),
                draft: false,
                prerelease: false,
                assets: vec![
                    ReleaseAsset {
                        name: asset_name.clone(),
                        browser_download_url: format!(
                            "https://github.com/Keval144/FileSortify/releases/download/v9.9.9/{asset_name}"
                        ),
                    },
                    ReleaseAsset {
                        name: CHECKSUMS_ASSET.to_string(),
                        browser_download_url: format!(
                            "https://github.com/Keval144/FileSortify/releases/download/v9.9.9/{CHECKSUMS_ASSET}"
                        ),
                    },
                ],
            },
            sums: format!("{}  {asset_name}\n", "0".repeat(64)),
            archive,
        };

        let cfg = UpdateConfig::default();
        let err = check_and_apply(
            &client,
            &cfg,
            "0.2.2",
            target,
            &exe_path,
            &state_path,
            5_000,
            true,
            false,
        );
        assert!(err.is_err());
        assert_eq!(fs::read(&exe_path).unwrap(), b"original-cli");
    }

    #[test]
    fn check_and_apply_reports_up_to_date_without_downloading() {
        let Some(target) = current_target() else {
            return;
        };
        let tmp = TempDir::new().unwrap();
        let exe_path = tmp.path().join(target.cli_bin);
        let state_path = tmp.path().join("update-state.json");
        fs::write(&exe_path, b"current").unwrap();

        let client = FakeReleaseClient {
            release: ReleaseInfo {
                tag_name: "v0.2.2".to_string(),
                html_url: "https://github.com/Keval144/FileSortify/releases/tag/v0.2.2".to_string(),
                draft: false,
                prerelease: false,
                assets: Vec::new(),
            },
            sums: String::new(),
            archive: Vec::new(),
        };

        let cfg = UpdateConfig::default();
        let outcome = check_and_apply(
            &client,
            &cfg,
            "0.2.2",
            target,
            &exe_path,
            &state_path,
            2_000,
            true,
            false,
        )
        .unwrap();

        assert_eq!(outcome.status, "up_to_date");
        assert!(!outcome.installed);
    }

    #[test]
    fn check_and_apply_skips_auto_install_on_dev_build() {
        let Some(target) = current_target() else {
            return;
        };
        let tmp = TempDir::new().unwrap();
        let dev_dir = tmp.path().join("target").join("release");
        fs::create_dir_all(&dev_dir).unwrap();
        let exe_path = dev_dir.join(target.cli_bin);
        let state_path = tmp.path().join("update-state.json");
        fs::write(&exe_path, b"dev-binary").unwrap();

        let client = FakeReleaseClient {
            release: ReleaseInfo {
                tag_name: "v9.9.9".to_string(),
                html_url: "https://github.com/Keval144/FileSortify/releases/tag/v9.9.9".to_string(),
                draft: false,
                prerelease: false,
                assets: Vec::new(),
            },
            sums: String::new(),
            archive: Vec::new(),
        };

        let cfg = UpdateConfig::default();
        let outcome = check_and_apply(
            &client,
            &cfg,
            "0.2.2",
            target,
            &exe_path,
            &state_path,
            3_000,
            true,
            false,
        )
        .unwrap();

        assert_eq!(outcome.status, "managed_install");
        assert!(!outcome.installed);
        assert_eq!(fs::read(&exe_path).unwrap(), b"dev-binary");
    }
}
