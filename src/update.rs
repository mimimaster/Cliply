use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_RELEASE_API_URL: &str =
    "https://api.github.com/repos/mimimaster/Cliply/releases/latest";
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/mimimaster/Cliply/releases/latest";
pub const AUTO_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const MAX_SUMMARY_CHARS: usize = 140;
const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CHECKSUMS_BYTES: u64 = 64 * 1024;
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);
#[cfg(any(target_os = "macos", target_os = "windows"))]
const HELPER_WAIT_POLL_MS: u64 = 200;
#[cfg(any(target_os = "macos", target_os = "windows"))]
const HELPER_WAIT_MAX_ATTEMPTS: usize = 75; // 75 * 200ms = 15s
#[cfg(target_os = "macos")]
const EXPECTED_BUNDLE_ID: &str = "app.cliply.desktop";
#[cfg(target_os = "macos")]
const EXPECTED_TEAM_ID: &str = "F47G63A8DM";

const TRUSTED_ASSET_URL_PREFIX: &str = "https://github.com/mimimaster/Cliply/releases/download/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Normalized SemVer string without leading `v` (e.g. `"0.1.4"`).
    pub version: String,
    /// Raw release tag (e.g. `"v0.1.4"`).
    pub tag_name: String,
    /// Validated HTTPS GitHub release URL opened in browser.
    pub release_url: String,
    /// Brief 1-2 line plain summary extracted from release notes (optional).
    pub summary: String,
    /// Matched installer archive for the current OS & CPU architecture (if published).
    pub asset: Option<ReleaseAsset>,
    /// Validated `SHA256SUMS.txt` download URL from the same release (required for in-app update).
    pub checksums_url: Option<String>,
}

impl UpdateInfo {
    pub fn supports_in_app_update(&self) -> bool {
        self.asset.is_some() && self.checksums_url.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateInstallStage {
    Downloading { downloaded: u64, total: u64 },
    Verifying,
    Installing,
    Restarting,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateCheckState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at_ms: i64,
    },
    Available(UpdateInfo),
    Installing {
        info: UpdateInfo,
        stage: UpdateInstallStage,
    },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateInstallError {
    Cancelled,
    Message(String),
}

impl UpdateInstallError {
    fn msg(s: impl Into<String>) -> Self {
        Self::Message(s.into())
    }
}

#[derive(Debug, Deserialize)]
struct GithubAssetResponse {
    name: Option<String>,
    browser_download_url: Option<String>,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseResponse {
    tag_name: Option<String>,
    html_url: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAssetResponse>,
}

pub fn resolve_release_api_url() -> String {
    if let Ok(custom) = std::env::var("CLIPLY_UPDATE_API_URL") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_RELEASE_API_URL.to_string()
}

/// Returns `true` when `CLIPLY_DISABLE_UPDATE_CHECK` is enabled in the process environment.
pub fn is_auto_check_disabled_by_env() -> bool {
    std::env::var("CLIPLY_DISABLE_UPDATE_CHECK")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

/// Pure decision helper (independent of process env) for whether an automatic startup update check
/// should run given user toggle, explicit env override flag, and 24-hour throttle.
pub fn should_auto_check_with_env(
    auto_enabled: bool,
    env_disabled: bool,
    last_check_ms: Option<i64>,
    now_ms: i64,
) -> bool {
    if !auto_enabled || env_disabled {
        return false;
    }
    !matches!(
        last_check_ms,
        Some(prev) if prev > 0 && now_ms.saturating_sub(prev) < AUTO_CHECK_INTERVAL_MS
    )
}

/// Returns `true` when an automatic startup check should run (respecting user toggle,
/// 24-hour throttle, and `CLIPLY_DISABLE_UPDATE_CHECK=1` for offline/CI runs).
pub fn should_auto_check(auto_enabled: bool, last_check_ms: Option<i64>, now_ms: i64) -> bool {
    should_auto_check_with_env(
        auto_enabled,
        is_auto_check_disabled_by_env(),
        last_check_ms,
        now_ms,
    )
}

/// Normalizes a version string by stripping leading `v`/`V` and whitespace.
pub fn normalize_version(raw: &str) -> String {
    raw.trim().trim_start_matches(['v', 'V']).trim().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let cleaned = normalize_version(raw);
    if cleaned.is_empty() {
        return None;
    }
    let without_build = cleaned.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(ParsedSemver {
        major,
        minor,
        patch,
        pre,
    })
}

/// Returns `true` strictly when `candidate` is a newer SemVer release than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    match (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (&cur.pre, &cand.pre) {
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(a), Some(b)) => b > a,
            (None, None) => false,
        },
    }
}

fn sanitize_release_url(raw: Option<&str>) -> String {
    if let Some(url) = raw.map(str::trim) {
        if url.starts_with("https://github.com/mimimaster/Cliply/")
            && !url.chars().any(char::is_whitespace)
            && !url.chars().any(char::is_control)
        {
            return url.to_string();
        }
    }
    DEFAULT_RELEASES_PAGE_URL.to_string()
}

fn is_loopback_http(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:")
}

fn sanitize_asset_download_url(raw: Option<&str>, allow_loopback: bool) -> Option<String> {
    let url = raw?.trim();
    if url.is_empty() || url.chars().any(char::is_whitespace) || url.chars().any(char::is_control) {
        return None;
    }
    if url.starts_with(TRUSTED_ASSET_URL_PREFIX) || (allow_loopback && is_loopback_http(url)) {
        Some(url.to_string())
    } else {
        None
    }
}

/// Returns the expected release asset suffix for the given `(os, arch)` pair.
pub fn expected_asset_suffix_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("-macos-arm64.dmg"),
        ("macos", "x86_64") => Some("-macos-x86_64.dmg"),
        ("windows", "x86_64") => Some("-windows-x64.zip"),
        ("linux", "x86_64") => Some("-linux-x86_64.tar.gz"),
        ("linux", "aarch64") => Some("-linux-arm64.tar.gz"),
        _ => None,
    }
}

fn expected_current_asset_suffix() -> Option<&'static str> {
    expected_asset_suffix_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn match_release_assets(
    assets: &[GithubAssetResponse],
    version: &str,
    suffix: Option<&str>,
    allow_loopback: bool,
) -> (Option<ReleaseAsset>, Option<String>) {
    let mut checksums_url = None;
    let mut exact_asset = None;
    let mut suffix_asset = None;
    let exact_name = suffix.map(|s| format!("Cliply-{version}{s}"));

    for raw in assets {
        let Some(name) = raw.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(url) =
            sanitize_asset_download_url(raw.browser_download_url.as_deref(), allow_loopback)
        else {
            continue;
        };
        if name == "SHA256SUMS.txt" {
            checksums_url = Some(url);
            continue;
        }
        if let Some(ref target_name) = exact_name {
            if name == target_name {
                exact_asset = Some(ReleaseAsset {
                    name: name.to_string(),
                    download_url: url,
                    size: raw.size,
                });
                continue;
            }
        }
        if let Some(sfx) = suffix {
            if suffix_asset.is_none() && name.starts_with("Cliply-") && name.ends_with(sfx) {
                suffix_asset = Some(ReleaseAsset {
                    name: name.to_string(),
                    download_url: url,
                    size: raw.size,
                });
            }
        }
    }

    (exact_asset.or(suffix_asset), checksums_url)
}

/// Parses a standard `sha256sum` / `shasum -a 256` manifest (`<64-hex>  <filename>`)
/// and returns the lowercased expected SHA-256 hex digest for `asset_name`.
pub fn parse_sha256sum_for(manifest: &str, asset_name: &str) -> Option<String> {
    for raw_line in manifest.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?;
        let normalized_file = file
            .trim_start_matches('*')
            .trim_start_matches("./")
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file);
        if normalized_file == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn extract_release_summary(body: Option<&str>) -> String {
    let Some(body) = body else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    for line in body.lines() {
        let trimmed = line
            .trim()
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '•'])
            .trim();
        if trimmed.is_empty()
            || trimmed.starts_with("![")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("```")
        {
            continue;
        }
        parts.push(trimmed.to_string());
        if parts.len() >= 2 {
            break;
        }
    }
    let joined = parts.join(" · ");
    let mut out = String::new();
    for (idx, ch) in joined.chars().enumerate() {
        if idx >= MAX_SUMMARY_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Performs a single bounded HTTP GET against GitHub's latest release endpoint.
/// Runs on a short-lived background thread; drops the HTTP agent immediately on return.
pub fn check_latest_release(
    api_url: &str,
    current_version: &str,
) -> Result<Option<UpdateInfo>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout_read(Duration::from_secs(10))
        .user_agent(concat!("Cliply/", env!("CARGO_PKG_VERSION")))
        .build();

    let resp = agent
        .get(api_url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| match err {
            ureq::Error::Status(404, _) => "尚未发布正式版本".to_string(),
            ureq::Error::Status(403 | 429, _) => "GitHub 接口限流，请稍后再试".to_string(),
            ureq::Error::Status(code, _) => format!("更新服务器返回 HTTP {code}"),
            ureq::Error::Transport(_) => "无法连接到 GitHub，请检查网络".to_string(),
        })?;

    let mut raw = Vec::new();
    resp.into_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("读取更新响应失败: {e}"))?;
    if raw.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("更新响应体积异常".to_string());
    }

    let parsed: GithubReleaseResponse =
        serde_json::from_slice(&raw).map_err(|e| format!("解析更新信息失败: {e}"))?;
    if parsed.draft || parsed.prerelease {
        return Ok(None);
    }
    let Some(tag_name) = parsed
        .tag_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };

    if !is_newer_version(current_version, &tag_name) {
        return Ok(None);
    }

    let version = normalize_version(&tag_name);
    let release_url = sanitize_release_url(parsed.html_url.as_deref());
    let summary = extract_release_summary(parsed.body.as_deref());
    let allow_loopback = is_loopback_http(api_url);
    let (asset, checksums_url) = match_release_assets(
        &parsed.assets,
        &version,
        expected_current_asset_suffix(),
        allow_loopback,
    );

    Ok(Some(UpdateInfo {
        version,
        tag_name,
        release_url,
        summary,
        asset,
        checksums_url,
    }))
}

fn build_download_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout_read(DOWNLOAD_READ_TIMEOUT)
        .user_agent(concat!("Cliply/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn fetch_expected_sha256(
    agent: &ureq::Agent,
    checksums_url: &str,
    asset_name: &str,
) -> Result<String, UpdateInstallError> {
    let resp = agent.get(checksums_url).call().map_err(|err| match err {
        ureq::Error::Status(code, _) => {
            UpdateInstallError::msg(format!("下载校验文件失败（HTTP {code}）"))
        }
        ureq::Error::Transport(_) => {
            UpdateInstallError::msg("下载校验文件失败，请检查网络或改用浏览器下载")
        }
    })?;
    let mut raw = Vec::new();
    resp.into_reader()
        .take(MAX_CHECKSUMS_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| UpdateInstallError::msg(format!("读取校验文件失败: {e}")))?;
    if raw.len() as u64 > MAX_CHECKSUMS_BYTES {
        return Err(UpdateInstallError::msg("校验文件体积异常"));
    }
    let text = String::from_utf8(raw)
        .map_err(|_| UpdateInstallError::msg("校验文件格式无效（非 UTF-8）"))?;
    parse_sha256sum_for(&text, asset_name)
        .ok_or_else(|| UpdateInstallError::msg(format!("校验文件中未找到 {asset_name} 的摘要")))
}

fn update_staging_root() -> Result<PathBuf, UpdateInstallError> {
    let dir = std::env::temp_dir().join(format!(
        "cliply-update-{}-{}",
        std::process::id(),
        crate::contracts::now_ms()
    ));
    fs::create_dir_all(&dir)
        .map_err(|e| UpdateInstallError::msg(format!("创建更新临时目录失败: {e}")))?;
    Ok(dir)
}

fn download_and_verify_asset<F>(
    info: &UpdateInfo,
    staging_dir: &Path,
    cancel: &AtomicBool,
    on_stage: &mut F,
) -> Result<PathBuf, UpdateInstallError>
where
    F: FnMut(UpdateInstallStage),
{
    let asset = info
        .asset
        .as_ref()
        .ok_or_else(|| UpdateInstallError::msg("当前版本未提供本机平台安装包，请改用浏览器下载"))?;
    let checksums_url = info
        .checksums_url
        .as_deref()
        .ok_or_else(|| UpdateInstallError::msg("当前版本缺少校验文件，请改用浏览器下载"))?;
    if asset.size > MAX_PACKAGE_BYTES {
        return Err(UpdateInstallError::msg("安装包体积超出安全上限"));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(UpdateInstallError::Cancelled);
    }

    let agent = build_download_agent();
    on_stage(UpdateInstallStage::Downloading {
        downloaded: 0,
        total: asset.size,
    });

    let expected_hash = fetch_expected_sha256(&agent, checksums_url, &asset.name)?;
    if cancel.load(Ordering::Acquire) {
        return Err(UpdateInstallError::Cancelled);
    }

    let resp = agent
        .get(&asset.download_url)
        .call()
        .map_err(|err| match err {
            ureq::Error::Status(code, _) => {
                UpdateInstallError::msg(format!("下载安装包失败（HTTP {code}）"))
            }
            ureq::Error::Transport(_) => {
                UpdateInstallError::msg("下载安装包中断，请检查网络或改用浏览器下载")
            }
        })?;

    let content_len = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(asset.size);
    if content_len > MAX_PACKAGE_BYTES {
        return Err(UpdateInstallError::msg("安装包体积超出安全上限"));
    }
    let total = if content_len > 0 {
        content_len
    } else {
        asset.size
    };

    let archive_path = staging_dir.join(&asset.name);
    let mut file = File::create(&archive_path)
        .map_err(|e| UpdateInstallError::msg(format!("创建临时安装包失败: {e}")))?;
    let mut reader = resp.into_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();

    loop {
        if cancel.load(Ordering::Acquire) {
            drop(file);
            let _ = fs::remove_file(&archive_path);
            return Err(UpdateInstallError::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(|e| {
            let _ = fs::remove_file(&archive_path);
            UpdateInstallError::msg(format!("下载安装包失败: {e}"))
        })?;
        if n == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(n as u64);
        if downloaded > MAX_PACKAGE_BYTES {
            drop(file);
            let _ = fs::remove_file(&archive_path);
            return Err(UpdateInstallError::msg("安装包体积超出安全上限"));
        }
        file.write_all(&buf[..n]).map_err(|e| {
            let _ = fs::remove_file(&archive_path);
            UpdateInstallError::msg(format!("写入临时安装包失败: {e}"))
        })?;
        hasher.update(&buf[..n]);

        if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            on_stage(UpdateInstallStage::Downloading { downloaded, total });
            last_emit = Instant::now();
        }
    }

    file.sync_all()
        .map_err(|e| UpdateInstallError::msg(format!("刷盘临时安装包失败: {e}")))?;
    drop(file);

    on_stage(UpdateInstallStage::Downloading {
        downloaded,
        total: total.max(downloaded),
    });
    on_stage(UpdateInstallStage::Verifying);

    let actual_hash = hex_encode(&hasher.finalize());
    if actual_hash != expected_hash {
        let _ = fs::remove_file(&archive_path);
        return Err(UpdateInstallError::msg(
            "安装包 SHA-256 校验失败，已放弃安装",
        ));
    }
    if cancel.load(Ordering::Acquire) {
        let _ = fs::remove_file(&archive_path);
        return Err(UpdateInstallError::Cancelled);
    }

    Ok(archive_path)
}

/// Prepared update artifact ready to be applied cleanly right before process exit.
#[derive(Debug)]
pub struct PreparedUpdate {
    staging_dir: PathBuf,
    cleanup_on_drop: bool,
    payload: PreparedPayload,
}

#[derive(Debug)]
enum PreparedPayload {
    #[cfg(target_os = "macos")]
    MacApp {
        staged_app: PathBuf,
        target_app: PathBuf,
    },
    #[cfg(target_os = "windows")]
    WindowsExe {
        staged_exe: PathBuf,
        target_exe: PathBuf,
    },
    #[cfg(target_os = "linux")]
    LinuxBin {
        staged_bin: PathBuf,
        target_bin: PathBuf,
    },
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    Unsupported,
}

impl Drop for PreparedUpdate {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = fs::remove_dir_all(&self.staging_dir);
        }
    }
}

/// Downloads, verifies SHA-256, unpacks, and validates the platform package in a background thread.
/// Leaves the running installation untouched until [`apply_prepared_update_and_relaunch`] is invoked.
pub fn download_and_prepare_update<F>(
    info: &UpdateInfo,
    cancel: &AtomicBool,
    mut on_stage: F,
) -> Result<PreparedUpdate, UpdateInstallError>
where
    F: FnMut(UpdateInstallStage),
{
    let target = preflight_install_target()?;
    let staging_dir = update_staging_root()?;
    let res = (|| -> Result<PreparedUpdate, UpdateInstallError> {
        let archive_path = download_and_verify_asset(info, &staging_dir, cancel, &mut on_stage)?;
        on_stage(UpdateInstallStage::Installing);
        prepare_platform_payload(&archive_path, &staging_dir, target)
    })();
    if res.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    res
}

#[cfg(target_os = "macos")]
fn resolve_macos_target_app() -> Result<PathBuf, UpdateInstallError> {
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| UpdateInstallError::msg(format!("无法定位当前应用路径: {e}")))?;
    // Expected layout: <Target>.app/Contents/MacOS/cliply
    let macos_dir = exe.parent();
    let contents_dir = macos_dir.and_then(Path::parent);
    let app_bundle = contents_dir.and_then(Path::parent);
    let (Some(m), Some(c), Some(app)) = (macos_dir, contents_dir, app_bundle) else {
        return Err(UpdateInstallError::msg(
            "当前未从 .app 应用包运行，请改用浏览器下载安装",
        ));
    };
    if m.file_name().and_then(|s| s.to_str()) != Some("MacOS")
        || c.file_name().and_then(|s| s.to_str()) != Some("Contents")
        || app.extension().and_then(|s| s.to_str()) != Some("app")
    {
        return Err(UpdateInstallError::msg(
            "当前未从 .app 应用包运行，请改用浏览器下载安装",
        ));
    }
    let app_str = app.to_string_lossy();
    if app_str.starts_with("/Volumes/") || app_str.contains("/AppTranslocation/") {
        return Err(UpdateInstallError::msg(
            "请先将 Cliply.app 拖入「应用程序」文件夹后再执行应用内更新",
        ));
    }
    let parent = app
        .parent()
        .ok_or_else(|| UpdateInstallError::msg("无法定位应用所在目录"))?;
    let probe = parent.join(format!(".cliply-update-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
        }
        Err(_) => {
            return Err(UpdateInstallError::msg(
                "当前应用目录无写入权限，请改用浏览器下载手动覆盖",
            ));
        }
    }
    Ok(app.to_path_buf())
}

#[cfg(target_os = "macos")]
fn read_macos_codesign_identity(app: &Path) -> Option<(Option<String>, Option<String>)> {
    let out = std::process::Command::new("codesign")
        .args(["-dv", "--verbose=2"])
        .arg(app)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut identifier = None;
    let mut team = None;
    for line in stderr.lines() {
        if let Some(rest) = line.strip_prefix("Identifier=") {
            identifier = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("TeamIdentifier=") {
            let val = rest.trim();
            if !val.is_empty() && val != "not set" {
                team = Some(val.to_string());
            }
        }
    }
    Some((identifier, team))
}

#[cfg(target_os = "macos")]
fn verify_macos_candidate_signature(
    candidate_app: &Path,
    current_app: &Path,
) -> Result<(), UpdateInstallError> {
    let verify = std::process::Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(candidate_app)
        .output()
        .map_err(|e| UpdateInstallError::msg(format!("执行签名校验失败: {e}")))?;
    if !verify.status.success() {
        return Err(UpdateInstallError::msg("新版本应用签名无效，已中止更新"));
    }

    let Some((cand_id, cand_team)) = read_macos_codesign_identity(candidate_app) else {
        return Err(UpdateInstallError::msg(
            "无法读取新版本签名信息，已中止更新",
        ));
    };
    if cand_id.as_deref() != Some(EXPECTED_BUNDLE_ID) {
        return Err(UpdateInstallError::msg(
            "新版本 Bundle Identifier 不匹配，已中止更新",
        ));
    }

    let expected_team = read_macos_codesign_identity(current_app)
        .and_then(|(_, team)| team)
        .unwrap_or_else(|| EXPECTED_TEAM_ID.to_string());
    if cand_team.as_deref() != Some(expected_team.as_str()) {
        return Err(UpdateInstallError::msg(
            "新版本开发者团队签名不匹配，已中止更新",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn preflight_install_target() -> Result<PathBuf, UpdateInstallError> {
    resolve_macos_target_app()
}

#[cfg(target_os = "macos")]
fn prepare_platform_payload(
    archive_path: &Path,
    staging_dir: &Path,
    target_app: PathBuf,
) -> Result<PreparedUpdate, UpdateInstallError> {
    let mount_point = staging_dir.join("mnt");
    fs::create_dir_all(&mount_point)
        .map_err(|e| UpdateInstallError::msg(format!("创建 DMG 挂载点失败: {e}")))?;

    let attach = std::process::Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount_point)
        .arg(archive_path)
        .output()
        .map_err(|e| UpdateInstallError::msg(format!("挂载 DMG 失败: {e}")))?;
    if !attach.status.success() {
        return Err(UpdateInstallError::msg("挂载安装包 DMG 失败"));
    }

    struct MountGuard(PathBuf);
    impl Drop for MountGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.0)
                .output();
        }
    }
    let _mount_guard = MountGuard(mount_point.clone());

    let mounted_app = mount_point.join("Cliply.app");
    if !mounted_app.is_dir() {
        return Err(UpdateInstallError::msg("DMG 中未找到 Cliply.app"));
    }

    verify_macos_candidate_signature(&mounted_app, &target_app)?;

    let staged_app = staging_dir.join("Cliply.app");
    let copy = std::process::Command::new("ditto")
        .arg(&mounted_app)
        .arg(&staged_app)
        .output()
        .map_err(|e| UpdateInstallError::msg(format!("提取新版本应用失败: {e}")))?;
    if !copy.status.success() {
        return Err(UpdateInstallError::msg("提取新版本 Cliply.app 失败"));
    }
    let _ = fs::remove_file(archive_path);

    Ok(PreparedUpdate {
        staging_dir: staging_dir.to_path_buf(),
        cleanup_on_drop: true,
        payload: PreparedPayload::MacApp {
            staged_app,
            target_app,
        },
    })
}

#[cfg(target_os = "windows")]
fn preflight_install_target() -> Result<PathBuf, UpdateInstallError> {
    let target_exe = std::env::current_exe()
        .map_err(|e| UpdateInstallError::msg(format!("无法定位当前程序路径: {e}")))?;
    let parent = target_exe
        .parent()
        .ok_or_else(|| UpdateInstallError::msg("无法定位当前程序目录"))?;
    let probe = parent.join(format!(".cliply-update-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
        }
        Err(_) => {
            return Err(UpdateInstallError::msg(
                "当前安装目录无写入权限，请改用浏览器下载手动覆盖",
            ));
        }
    }
    Ok(target_exe)
}

#[cfg(target_os = "windows")]
fn prepare_platform_payload(
    archive_path: &Path,
    staging_dir: &Path,
    target_exe: PathBuf,
) -> Result<PreparedUpdate, UpdateInstallError> {
    let extract_dir = staging_dir.join("extract");
    fs::create_dir_all(&extract_dir)
        .map_err(|e| UpdateInstallError::msg(format!("创建解压目录失败: {e}")))?;

    let ps_expand = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        escape_ps_single(&archive_path.to_string_lossy()),
        escape_ps_single(&extract_dir.to_string_lossy()),
    );
    let status = windows_hidden_powershell(&ps_expand)
        .output()
        .map_err(|e| UpdateInstallError::msg(format!("调用 PowerShell 解压失败: {e}")))?;
    if !status.status.success() {
        return Err(UpdateInstallError::msg("解压 Windows 更新包失败"));
    }

    let staged_exe = extract_dir.join("cliply.exe");
    if !staged_exe.is_file() {
        return Err(UpdateInstallError::msg("更新包中未找到 cliply.exe"));
    }
    let _ = fs::remove_file(archive_path);

    Ok(PreparedUpdate {
        staging_dir: staging_dir.to_path_buf(),
        cleanup_on_drop: true,
        payload: PreparedPayload::WindowsExe {
            staged_exe,
            target_exe,
        },
    })
}

#[cfg(target_os = "windows")]
fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
}

#[cfg(target_os = "windows")]
fn windows_hidden_powershell(command: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        command,
    ])
    .creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(target_os = "linux")]
fn find_extracted_linux_binary(extract_dir: &Path) -> Option<PathBuf> {
    let direct = extract_dir.join("cliply");
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(extract_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let nested = path.join("cliply");
            if nested.is_file() {
                return Some(nested);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn preflight_install_target() -> Result<PathBuf, UpdateInstallError> {
    let target_bin = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| UpdateInstallError::msg(format!("无法定位当前程序路径: {e}")))?;
    let parent = target_bin
        .parent()
        .ok_or_else(|| UpdateInstallError::msg("无法定位当前程序目录"))?;
    let probe = parent.join(format!(".cliply-update-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
        }
        Err(_) => {
            return Err(UpdateInstallError::msg(
                "当前安装目录无写入权限，请改用浏览器下载手动覆盖",
            ));
        }
    }
    Ok(target_bin)
}

#[cfg(target_os = "linux")]
fn prepare_platform_payload(
    archive_path: &Path,
    staging_dir: &Path,
    target_bin: PathBuf,
) -> Result<PreparedUpdate, UpdateInstallError> {
    use std::os::unix::fs::PermissionsExt;

    let extract_dir = staging_dir.join("extract");
    fs::create_dir_all(&extract_dir)
        .map_err(|e| UpdateInstallError::msg(format!("创建解压目录失败: {e}")))?;

    let status = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive_path)
        .arg("-C")
        .arg(&extract_dir)
        .output()
        .map_err(|e| UpdateInstallError::msg(format!("调用 tar 解压失败: {e}")))?;
    if !status.status.success() {
        return Err(UpdateInstallError::msg("解压 Linux 更新包失败"));
    }

    let staged_bin = find_extracted_linux_binary(&extract_dir)
        .ok_or_else(|| UpdateInstallError::msg("更新包中未找到 cliply 可执行文件"))?;
    let _ = fs::set_permissions(&staged_bin, fs::Permissions::from_mode(0o755));
    let _ = fs::remove_file(archive_path);

    Ok(PreparedUpdate {
        staging_dir: staging_dir.to_path_buf(),
        cleanup_on_drop: true,
        payload: PreparedPayload::LinuxBin {
            staged_bin,
            target_bin,
        },
    })
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn preflight_install_target() -> Result<PathBuf, UpdateInstallError> {
    Err(UpdateInstallError::msg(
        "当前平台暂不支持应用内更新，请改用浏览器下载",
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn prepare_platform_payload(
    _archive_path: &Path,
    _staging_dir: &Path,
    _target: PathBuf,
) -> Result<PreparedUpdate, UpdateInstallError> {
    Err(UpdateInstallError::msg(
        "当前平台暂不支持应用内更新，请改用浏览器下载",
    ))
}

/// Applies the prepared update and spawns the replacement process.
/// Call this only right before exiting the current Cliply process (after dropping the single-instance lock).
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(unused_mut)
)]
pub fn apply_prepared_update_and_relaunch(mut prepared: PreparedUpdate) -> Result<(), String> {
    match &prepared.payload {
        #[cfg(target_os = "macos")]
        PreparedPayload::MacApp {
            staged_app,
            target_app,
        } => {
            use std::os::unix::fs::PermissionsExt;

            let script_path = prepared.staging_dir.join("apply-update.sh");
            let script = format!(
                r#"#!/bin/sh
set -u
OLD_PID="$1"
STAGED_APP="$2"
TARGET_APP="$3"
STAGING_DIR="$4"
BACKUP_APP="${{TARGET_APP}}.cliply-old-$$"

i=0
while [ "$i" -lt {max_attempts} ]; do
  if ! kill -0 "$OLD_PID" 2>/dev/null; then
    break
  fi
  sleep 0.{poll_ms:03}
  i=$((i + 1))
done

rm -rf "$BACKUP_APP"
if [ -e "$TARGET_APP" ]; then
  if ! mv "$TARGET_APP" "$BACKUP_APP"; then
    rm -rf "$STAGING_DIR"
    exit 1
  fi
fi

if ! mv "$STAGED_APP" "$TARGET_APP"; then
  if [ -e "$BACKUP_APP" ]; then
    mv "$BACKUP_APP" "$TARGET_APP"
  fi
  rm -rf "$STAGING_DIR"
  exit 1
fi

rm -rf "$BACKUP_APP"
open -n -a "$TARGET_APP" --args --settings
rm -rf "$STAGING_DIR"
"#,
                max_attempts = HELPER_WAIT_MAX_ATTEMPTS,
                poll_ms = HELPER_WAIT_POLL_MS,
            );
            fs::write(&script_path, script).map_err(|e| format!("写入更新安装脚本失败: {e}"))?;
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("设置更新脚本权限失败: {e}"))?;

            std::process::Command::new("/bin/sh")
                .arg(&script_path)
                .arg(std::process::id().to_string())
                .arg(staged_app)
                .arg(target_app)
                .arg(&prepared.staging_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("启动更新安装器失败: {e}"))?;
            prepared.cleanup_on_drop = false;
            Ok(())
        }
        #[cfg(target_os = "windows")]
        PreparedPayload::WindowsExe {
            staged_exe,
            target_exe,
        } => {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;

            let script_path = prepared.staging_dir.join("apply-update.ps1");
            let script = format!(
                r#"param([int]$OldPid, [string]$StagedExe, [string]$TargetExe, [string]$StagingDir)
$ErrorActionPreference = 'Stop'
for ($i = 0; $i -lt {max_attempts}; $i++) {{
    if (-not (Get-Process -Id $OldPid -ErrorAction SilentlyContinue)) {{ break }}
    Start-Sleep -Milliseconds {poll_ms}
}}
$backup = "$TargetExe.cliply-old"
$replaced = $false
for ($try = 0; $try -lt 15; $try++) {{
    try {{
        if (Test-Path -LiteralPath $backup) {{ Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue }}
        if (Test-Path -LiteralPath $TargetExe) {{ Move-Item -LiteralPath $TargetExe -Destination $backup -Force }}
        Move-Item -LiteralPath $StagedExe -Destination $TargetExe -Force
        $replaced = $true
        break
    }} catch {{
        if ((Test-Path -LiteralPath $backup) -and (-not (Test-Path -LiteralPath $TargetExe))) {{
            Move-Item -LiteralPath $backup -Destination $TargetExe -Force -ErrorAction SilentlyContinue
        }}
        Start-Sleep -Milliseconds {poll_ms}
    }}
}}
if ($replaced) {{
    Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
    Start-Process -FilePath $TargetExe -ArgumentList '--settings'
}}
Remove-Item -LiteralPath $StagingDir -Recurse -Force -ErrorAction SilentlyContinue
"#,
                max_attempts = HELPER_WAIT_MAX_ATTEMPTS,
                poll_ms = HELPER_WAIT_POLL_MS,
            );
            fs::write(&script_path, script).map_err(|e| format!("写入更新安装脚本失败: {e}"))?;

            std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                ])
                .arg(&script_path)
                .arg(std::process::id().to_string())
                .arg(staged_exe)
                .arg(target_exe)
                .arg(&prepared.staging_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("启动更新安装器失败: {e}"))?;
            prepared.cleanup_on_drop = false;
            Ok(())
        }
        #[cfg(target_os = "linux")]
        PreparedPayload::LinuxBin {
            staged_bin,
            target_bin,
        } => {
            use std::os::unix::fs::PermissionsExt;

            let parent = target_bin
                .parent()
                .ok_or_else(|| "无法定位当前程序目录".to_string())?;
            let tmp_bin = parent.join(format!(".cliply-new-{}", std::process::id()));
            fs::copy(staged_bin, &tmp_bin).map_err(|e| format!("复制新版本可执行文件失败: {e}"))?;
            fs::set_permissions(&tmp_bin, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("设置新版本可执行权限失败: {e}"))?;
            if let Err(e) = fs::rename(&tmp_bin, target_bin) {
                let _ = fs::remove_file(&tmp_bin);
                return Err(format!("替换当前可执行文件失败: {e}"));
            }

            let current_pid = std::process::id().to_string();
            std::process::Command::new(target_bin)
                .args(["--settings", "--wait-pid", &current_pid])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("启动新版本 Cliply 失败: {e}"))?;
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        PreparedPayload::Unsupported => Err("当前平台暂不支持应用内更新".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn semver_comparison_handles_tags_prereleases_and_invalid_inputs() {
        assert!(is_newer_version("0.1.3", "v0.1.4"));
        assert!(is_newer_version("0.1.9", "v0.1.10"));
        assert!(is_newer_version("0.1.3", "0.2.0"));
        assert!(is_newer_version("0.2.0-beta.1", "v0.2.0"));
        assert!(!is_newer_version("0.1.3", "v0.1.3"));
        assert!(!is_newer_version("0.1.3", "v0.1.2"));
        assert!(!is_newer_version("0.2.0", "v0.2.0-rc.1"));
        assert!(!is_newer_version("0.1.3", "not-a-version"));
        assert!(!is_newer_version("0.1.3", ""));
    }

    #[test]
    fn auto_check_throttle_and_url_sanitization_are_strict() {
        let now = 10_000_000_000i64;
        assert!(!should_auto_check_with_env(false, false, None, now));
        assert!(!should_auto_check_with_env(true, true, None, now));
        assert!(should_auto_check_with_env(true, false, None, now));
        assert!(!should_auto_check_with_env(
            true,
            false,
            Some(now - 60_000),
            now
        ));
        assert!(should_auto_check_with_env(
            true,
            false,
            Some(now - AUTO_CHECK_INTERVAL_MS - 1),
            now
        ));

        assert_eq!(
            sanitize_release_url(Some(
                "https://github.com/mimimaster/Cliply/releases/tag/v0.1.4"
            )),
            "https://github.com/mimimaster/Cliply/releases/tag/v0.1.4"
        );
        assert_eq!(
            sanitize_release_url(Some("https://evil.example/cliply.dmg")),
            DEFAULT_RELEASES_PAGE_URL
        );
        assert_eq!(
            sanitize_release_url(Some("javascript:alert(1)")),
            DEFAULT_RELEASES_PAGE_URL
        );

        assert!(sanitize_asset_download_url(
            Some("https://github.com/mimimaster/Cliply/releases/download/v0.1.7/Cliply-0.1.7-macos-arm64.dmg"),
            false
        )
        .is_some());
        assert!(sanitize_asset_download_url(
            Some("https://evil.example/Cliply-0.1.7-macos-arm64.dmg"),
            false
        )
        .is_none());
        assert!(sanitize_asset_download_url(
            Some("http://127.0.0.1:9999/Cliply-0.1.7-macos-arm64.dmg"),
            false
        )
        .is_none());
    }

    #[test]
    fn parses_platform_assets_and_sha256_manifest() {
        assert_eq!(
            expected_asset_suffix_for("macos", "aarch64"),
            Some("-macos-arm64.dmg")
        );
        assert_eq!(
            expected_asset_suffix_for("windows", "x86_64"),
            Some("-windows-x64.zip")
        );
        assert_eq!(
            expected_asset_suffix_for("linux", "x86_64"),
            Some("-linux-x86_64.tar.gz")
        );
        assert_eq!(
            expected_asset_suffix_for("linux", "aarch64"),
            Some("-linux-arm64.tar.gz")
        );

        let manifest = "\
53eb2b6a3e4e918832e917a8eea5b64c8a97e125fa0fed26f86f78f0e269acab  Cliply-0.1.6-linux-arm64.tar.gz
7F0A277AAB5140D726D465EF3A88C97FF9C60B4D9E43BB493951B3F12C132A62 *./dist/Cliply-0.1.6-macos-arm64.dmg
badhash  Cliply-0.1.6-windows-x64.zip
";
        assert_eq!(
            parse_sha256sum_for(manifest, "Cliply-0.1.6-macos-arm64.dmg").as_deref(),
            Some("7f0a277aab5140d726d465ef3a88c97ff9c60b4d9e43bb493951b3f12c132a62")
        );
        assert_eq!(
            parse_sha256sum_for(manifest, "Cliply-0.1.6-linux-arm64.tar.gz").as_deref(),
            Some("53eb2b6a3e4e918832e917a8eea5b64c8a97e125fa0fed26f86f78f0e269acab")
        );
        assert!(parse_sha256sum_for(manifest, "Cliply-0.1.6-windows-x64.zip").is_none());
    }

    #[test]
    fn check_latest_release_over_local_http_parses_update_and_skips_prerelease() {
        let spawn_mock = |status: &'static str, body: String| -> String {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            });
            format!("http://{addr}/releases/latest")
        };

        let suffix = expected_current_asset_suffix().unwrap_or("-macos-arm64.dmg");
        let asset_name = format!("Cliply-0.2.0{suffix}");

        // 1) Newer release with valid GitHub URL + matched platform asset + SHA256SUMS.txt
        let url1 = spawn_mock(
            "200 OK",
            format!(
                r###"{{"tag_name":"v0.2.0","html_url":"https://github.com/mimimaster/Cliply/releases/tag/v0.2.0","body":"## What's New\n- Added iCloud & Google Drive sync\n- Fixed single-instance lock","draft":false,"prerelease":false,"assets":[{{"name":"{asset_name}","browser_download_url":"https://github.com/mimimaster/Cliply/releases/download/v0.2.0/{asset_name}","size":4096}},{{"name":"SHA256SUMS.txt","browser_download_url":"https://github.com/mimimaster/Cliply/releases/download/v0.2.0/SHA256SUMS.txt","size":128}}]}}"###
            ),
        );
        let info = check_latest_release(&url1, "0.1.3").unwrap().unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.tag_name, "v0.2.0");
        assert_eq!(
            info.release_url,
            "https://github.com/mimimaster/Cliply/releases/tag/v0.2.0"
        );
        assert!(info.summary.contains("What's New"));
        assert!(info.supports_in_app_update());
        assert_eq!(info.asset.as_ref().unwrap().name, asset_name);

        // 2) Same version -> None
        let url2 = spawn_mock(
            "200 OK",
            r#"{"tag_name":"v0.1.3","html_url":"https://github.com/mimimaster/Cliply/releases/tag/v0.1.3","draft":false,"prerelease":false}"#.to_string(),
        );
        assert!(check_latest_release(&url2, "0.1.3").unwrap().is_none());

        // 3) Prerelease -> skipped even if higher version
        let url3 = spawn_mock(
            "200 OK",
            r#"{"tag_name":"v0.9.0","html_url":"https://github.com/mimimaster/Cliply/releases/tag/v0.9.0","draft":false,"prerelease":true}"#.to_string(),
        );
        assert!(check_latest_release(&url3, "0.1.3").unwrap().is_none());

        // 4) Untrusted URL falls back to official releases page and rejects untrusted asset URLs
        let url4 = spawn_mock(
            "200 OK",
            format!(
                r#"{{"tag_name":"v0.2.1","html_url":"https://phishing.example/download","draft":false,"prerelease":false,"assets":[{{"name":"{asset_name}","browser_download_url":"https://phishing.example/{asset_name}","size":100}}]}}"#
            ),
        );
        let safe = check_latest_release(&url4, "0.1.3").unwrap().unwrap();
        assert_eq!(safe.release_url, DEFAULT_RELEASES_PAGE_URL);
        assert!(!safe.supports_in_app_update());
    }

    #[test]
    fn download_and_verify_asset_checks_sha256_and_supports_cancellation() {
        let payload = b"cliply-test-update-archive-payload-bytes".to_vec();
        let good_hash = hex_encode(&Sha256::digest(&payload));
        let asset_name = "Cliply-0.2.0-test.bin".to_string();
        let good_manifest = format!("{good_hash}  {asset_name}\n");
        let bad_manifest = format!("{}  {asset_name}\n", "0".repeat(64));

        let spawn_pair = |manifest: String, body: Vec<u8>| -> (String, String) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            thread::spawn(move || {
                for _ in 0..2 {
                    if let Ok((mut stream, _)) = listener.accept() {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let (ct, resp_body) = if req.starts_with("GET /SHA256SUMS.txt ") {
                            ("text/plain", manifest.as_bytes())
                        } else {
                            ("application/octet-stream", body.as_slice())
                        };
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            resp_body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(resp_body);
                    }
                }
            });
            (
                format!("http://{addr}/SHA256SUMS.txt"),
                format!("http://{addr}/{asset_name}"),
            )
        };

        // 1) Valid SHA-256 passes and saves verified archive
        let (sum_url, pkg_url) = spawn_pair(good_manifest, payload.clone());
        let info = UpdateInfo {
            version: "0.2.0".to_string(),
            tag_name: "v0.2.0".to_string(),
            release_url: DEFAULT_RELEASES_PAGE_URL.to_string(),
            summary: String::new(),
            asset: Some(ReleaseAsset {
                name: asset_name.clone(),
                download_url: pkg_url,
                size: payload.len() as u64,
            }),
            checksums_url: Some(sum_url),
        };
        let staging = update_staging_root().unwrap();
        let cancel = AtomicBool::new(false);
        let mut saw_verifying = false;
        let path = download_and_verify_asset(&info, &staging, &cancel, &mut |stage| {
            if matches!(stage, UpdateInstallStage::Verifying) {
                saw_verifying = true;
            }
        })
        .unwrap();
        assert!(saw_verifying);
        assert_eq!(fs::read(&path).unwrap(), payload);
        let _ = fs::remove_dir_all(&staging);

        // 2) Mismatched SHA-256 rejects and deletes file
        let (bad_sum_url, pkg_url2) = spawn_pair(bad_manifest, payload.clone());
        let bad_info = UpdateInfo {
            asset: Some(ReleaseAsset {
                name: asset_name,
                download_url: pkg_url2,
                size: payload.len() as u64,
            }),
            checksums_url: Some(bad_sum_url),
            ..info.clone()
        };
        let staging2 = update_staging_root().unwrap();
        let err =
            download_and_verify_asset(&bad_info, &staging2, &cancel, &mut |_| {}).unwrap_err();
        assert!(matches!(err, UpdateInstallError::Message(m) if m.contains("SHA-256")));
        assert!(!staging2.join("Cliply-0.2.0-test.bin").exists());
        let _ = fs::remove_dir_all(&staging2);

        // 3) Pre-set cancel aborts cleanly
        let cancel_now = AtomicBool::new(true);
        let staging3 = update_staging_root().unwrap();
        let cancelled =
            download_and_verify_asset(&info, &staging3, &cancel_now, &mut |_| {}).unwrap_err();
        assert_eq!(cancelled, UpdateInstallError::Cancelled);
        let _ = fs::remove_dir_all(&staging3);
    }
}
