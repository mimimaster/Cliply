use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::contracts::now_ms;
use crate::sync::crypto::random_hex;
use crate::sync::secrets::{SecretStore, SECRET_GOOGLE_TOKENS};
use crate::sync::SyncDiagnostics;

pub const GOOGLE_DRIVE_APPDATA_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
pub const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
pub const GOOGLE_DRIVE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSegmentInfo {
    pub file_id: String,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub enum SyncTransportError {
    Offline(String),
    AuthExpired(String),
    RateLimited(String),
    PasswordRequired(String),
    WrongPassword(String),
    Fatal(String),
}

impl std::fmt::Display for SyncTransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline(m)
            | Self::AuthExpired(m)
            | Self::RateLimited(m)
            | Self::PasswordRequired(m)
            | Self::WrongPassword(m)
            | Self::Fatal(m) => f.write_str(m),
        }
    }
}

pub trait SyncTransport: Send + Sync {
    fn list_segments(&self, space_id: &str) -> Result<Vec<RemoteSegmentInfo>, SyncTransportError>;
    fn upload_segment(
        &self,
        name: &str,
        bytes: &[u8],
    ) -> Result<RemoteSegmentInfo, SyncTransportError>;
    fn download_segment(&self, file_id: &str) -> Result<Vec<u8>, SyncTransportError>;
    fn delete_segment(&self, file_id: &str) -> Result<(), SyncTransportError>;
    fn clear_space(&self, space_id: &str) -> Result<usize, SyncTransportError>;
}

// ---------------------------------------------------------------------------
// In-Memory Mock Transport (for deterministic multi-device & fault testing)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MemoryCloudInner {
    next_id: u64,
    files: HashMap<String, (String, Vec<u8>)>,
    offline: bool,
    reverse_listing: bool,
}

#[derive(Clone, Default)]
pub struct MemoryTransport {
    inner: Arc<Mutex<MemoryCloudInner>>,
}

impl MemoryTransport {
    pub fn set_offline(&self, offline: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.offline = offline;
        }
    }

    pub fn set_reverse_listing(&self, reverse: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.reverse_listing = reverse;
        }
    }

    pub fn raw_file_count(&self) -> usize {
        self.inner.lock().map(|g| g.files.len()).unwrap_or(0)
    }

    pub fn raw_payloads(&self) -> Vec<(String, Vec<u8>)> {
        self.inner
            .lock()
            .map(|g| g.files.values().cloned().collect())
            .unwrap_or_default()
    }
}

impl SyncTransport for MemoryTransport {
    fn list_segments(&self, space_id: &str) -> Result<Vec<RemoteSegmentInfo>, SyncTransportError> {
        let g = self
            .inner
            .lock()
            .map_err(|_| SyncTransportError::Fatal("模拟云端锁异常".to_string()))?;
        if g.offline {
            return Err(SyncTransportError::Offline("模拟离线状态".to_string()));
        }
        let mut out: Vec<RemoteSegmentInfo> = g
            .files
            .iter()
            .filter(|(_, (name, _))| {
                crate::sync::protocol::SyncSegment::is_segment_file_for_space(name, space_id)
            })
            .map(|(id, (name, bytes))| RemoteSegmentInfo {
                file_id: id.clone(),
                name: name.clone(),
                size: bytes.len() as u64,
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        if g.reverse_listing {
            out.reverse();
        }
        Ok(out)
    }

    fn upload_segment(
        &self,
        name: &str,
        bytes: &[u8],
    ) -> Result<RemoteSegmentInfo, SyncTransportError> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| SyncTransportError::Fatal("模拟云端锁异常".to_string()))?;
        if g.offline {
            return Err(SyncTransportError::Offline("模拟离线状态".to_string()));
        }
        g.next_id += 1;
        let id = format!("mem-{}", g.next_id);
        g.files
            .insert(id.clone(), (name.to_string(), bytes.to_vec()));
        Ok(RemoteSegmentInfo {
            file_id: id,
            name: name.to_string(),
            size: bytes.len() as u64,
        })
    }

    fn download_segment(&self, file_id: &str) -> Result<Vec<u8>, SyncTransportError> {
        let g = self
            .inner
            .lock()
            .map_err(|_| SyncTransportError::Fatal("模拟云端锁异常".to_string()))?;
        if g.offline {
            return Err(SyncTransportError::Offline("模拟离线状态".to_string()));
        }
        g.files
            .get(file_id)
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| SyncTransportError::Fatal(format!("远端分片不存在: {file_id}")))
    }

    fn delete_segment(&self, file_id: &str) -> Result<(), SyncTransportError> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| SyncTransportError::Fatal("模拟云端锁异常".to_string()))?;
        if g.offline {
            return Err(SyncTransportError::Offline("模拟离线状态".to_string()));
        }
        g.files.remove(file_id);
        Ok(())
    }

    fn clear_space(&self, space_id: &str) -> Result<usize, SyncTransportError> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| SyncTransportError::Fatal("模拟云端锁异常".to_string()))?;
        if g.offline {
            return Err(SyncTransportError::Offline("模拟离线状态".to_string()));
        }
        let ids: Vec<String> = g
            .files
            .iter()
            .filter(|(_, (name, _))| {
                crate::sync::protocol::SyncSegment::is_segment_file_for_space(name, space_id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        let count = ids.len();
        for id in ids {
            g.files.remove(&id);
        }
        Ok(count)
    }
}

// ---------------------------------------------------------------------------
// Google Drive `appDataFolder` Transport + OAuth 2.0 PKCE Loopback Flow
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleOAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_ms: i64,
    pub client_id: String,
    #[serde(default)]
    pub account_email: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GoogleDriveEndpoints {
    pub auth_url: String,
    pub token_url: String,
    pub api_base_url: String,
    pub upload_base_url: String,
}

impl Default for GoogleDriveEndpoints {
    fn default() -> Self {
        Self {
            auth_url: GOOGLE_AUTH_ENDPOINT.to_string(),
            token_url: GOOGLE_TOKEN_ENDPOINT.to_string(),
            api_base_url: GOOGLE_DRIVE_API_BASE.to_string(),
            upload_base_url: GOOGLE_DRIVE_UPLOAD_BASE.to_string(),
        }
    }
}

pub fn resolve_google_client_id(settings_client_id: Option<&str>) -> Option<String> {
    option_env!("CLIPLY_GOOGLE_CLIENT_ID")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("CLIPLY_GOOGLE_CLIENT_ID")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            settings_client_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
}

pub fn resolve_google_client_secret() -> Option<String> {
    option_env!("CLIPLY_GOOGLE_CLIENT_SECRET")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("CLIPLY_GOOGLE_CLIENT_SECRET")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

/// Runs an ephemeral localhost OAuth 2.0 PKCE (S256) authorization flow requesting ONLY
/// the non-sensitive `drive.appdata` scope. The loopback listener is opened on demand and
/// closed immediately upon callback, cancellation, or timeout.
pub fn run_google_oauth_pkce_flow(
    client_id: &str,
    client_secret: Option<&str>,
    endpoints: &GoogleDriveEndpoints,
    cancel: &AtomicBool,
    open_browser: impl FnOnce(&str) -> Result<(), String>,
) -> Result<GoogleOAuthTokens, String> {
    let verifier = generate_pkce_verifier()?;
    let challenge = pkce_s256_challenge(&verifier);
    let state = random_hex(16)?;

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("无法绑定本地 OAuth 回调端口: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取 OAuth 回调端口失败: {e}"))?
        .port();
    let _ = listener.set_nonblocking(true);

    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let auth_url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256&access_type=offline&prompt=consent",
        endpoints.auth_url,
        url_encode(client_id),
        url_encode(&redirect_uri),
        url_encode(GOOGLE_DRIVE_APPDATA_SCOPE),
        url_encode(&state),
        url_encode(&challenge),
    );

    open_browser(&auth_url)?;

    let deadline = std::time::Instant::now() + Duration::from_secs(180);
    let auth_code = loop {
        if cancel.load(Ordering::Acquire) {
            return Err("已取消 Google 账号授权".to_string());
        }
        if std::time::Instant::now() >= deadline {
            return Err("Google 账号授权超时，请重试".to_string());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let params = parse_query_params(path);
                let html_ok = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<html><body style=\"font-family:sans-serif;text-align:center;padding:48px\"><h2>Cliply 已完成授权</h2><p>可以关闭此页面并返回 Cliply。</p></body></html>";
                let html_err = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<html><body style=\"font-family:sans-serif;text-align:center;padding:48px\"><h2>授权未完成</h2><p>请返回 Cliply 查看原因。</p></body></html>";

                if let Some(err) = params.get("error") {
                    let _ = stream.write_all(html_err.as_bytes());
                    return Err(format!("Google 授权被拒绝或失败: {err}"));
                }
                let got_state = params.get("state").map(String::as_str).unwrap_or("");
                if got_state != state {
                    let _ = stream.write_all(html_err.as_bytes());
                    continue;
                }
                if let Some(code) = params.get("code") {
                    let _ = stream.write_all(html_ok.as_bytes());
                    break code.clone();
                }
                let _ = stream.write_all(html_err.as_bytes());
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("接收 OAuth 回调失败: {e}")),
        }
    };
    drop(listener);

    let agent = build_sync_http_agent();
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", &auth_code),
        ("client_id", client_id),
        ("redirect_uri", &redirect_uri),
        ("code_verifier", &verifier),
    ];
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }

    let resp = agent
        .post(&endpoints.token_url)
        .send_form(&form)
        .map_err(|e| format!("换取 Google 访问令牌失败: {e}"))?;
    let json: serde_json::Value = resp
        .into_json()
        .map_err(|e| format!("解析 Google 令牌响应失败: {e}"))?;
    let access_token = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Google 令牌响应缺少 access_token".to_string())?
        .to_string();
    let refresh_token = json
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let expires_in = json
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600);

    // Best-effort lookup of user email via Drive `about` endpoint (uses existing `drive.appdata` token, zero extra scope).
    let account_email =
        fetch_google_drive_user_label(&agent, &endpoints.api_base_url, &access_token);

    Ok(GoogleOAuthTokens {
        access_token,
        refresh_token,
        expires_at_ms: now_ms().saturating_add(expires_in.saturating_mul(1000)),
        client_id: client_id.to_string(),
        account_email,
    })
}

fn fetch_google_drive_user_label(
    agent: &ureq::Agent,
    api_base_url: &str,
    access_token: &str,
) -> Option<String> {
    let url = format!("{api_base_url}/about?fields=user(emailAddress,displayName)");
    let resp = agent
        .get(&url)
        .set("Authorization", &format!("Bearer {access_token}"))
        .call()
        .ok()?;
    let json: serde_json::Value = resp.into_json().ok()?;
    let user = json.get("user")?;
    user.get("emailAddress")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            user.get("displayName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
        })
        .map(|s| s.trim().to_string())
}

// ---------------------------------------------------------------------------
// macOS iCloud Transport (immutable atomic segment files + `.icloud` hydration)
// ---------------------------------------------------------------------------

/// Probes the macOS system iCloud container directory on demand (never called when sync is off).
/// Uses a hidden `.CliplySync` subfolder so user iCloud Drive browsing stays clean and only
/// immutable `.cseg` segment files are exchanged via macOS's native `bird` sync daemon.
pub fn probe_macos_icloud_sync_dir() -> Result<PathBuf, String> {
    if let Ok(custom) = std::env::var("CLIPLY_ICLOUD_SYNC_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").ok_or_else(|| "无法定位用户主目录".to_string())?;
        let cloud_docs = PathBuf::from(home)
            .join("Library")
            .join("Mobile Documents")
            .join("com~apple~CloudDocs");
        if !cloud_docs.is_dir() {
            return Err(
                "未检测到已开启的 iCloud 云盘，请先在「系统设置 → Apple 账号 → iCloud」中开启"
                    .to_string(),
            );
        }
        Ok(cloud_docs.join(".CliplySync"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("iCloud 同步仅支持 macOS，当前系统请选择 Google Drive".to_string())
    }
}

/// SyncTransport backed by macOS iCloud's system-managed container directory.
/// Publishes immutable `.cseg` segments atomically (temp write + `fsync` + `rename`) and
/// triggers `brctl download` for macOS `.icloud` on-demand evicted placeholders.
pub struct ICloudTransport {
    sync_dir: PathBuf,
}

impl ICloudTransport {
    pub fn new(sync_dir: PathBuf) -> Self {
        Self { sync_dir }
    }

    pub fn sync_dir(&self) -> &Path {
        &self.sync_dir
    }

    fn validate_segment_name(name: &str) -> Result<(), SyncTransportError> {
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
            || name.contains('\0')
        {
            return Err(SyncTransportError::Fatal(
                "无效的同步分片文件名".to_string(),
            ));
        }
        Ok(())
    }

    fn placeholder_path(&self, name: &str) -> PathBuf {
        self.sync_dir.join(format!(".{name}.icloud"))
    }

    fn hydrate_if_evicted(&self, name: &str) -> Result<PathBuf, SyncTransportError> {
        let path = self.sync_dir.join(name);
        if path.is_file() {
            return Ok(path);
        }
        let placeholder = self.placeholder_path(name);
        if !placeholder.is_file() {
            return Err(SyncTransportError::Offline(format!(
                "iCloud 分片尚未就绪: {name}"
            )));
        }

        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("/usr/bin/brctl")
                .arg("download")
                .arg(&placeholder)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if path.is_file() {
                    return Ok(path);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Err(SyncTransportError::Offline(
            "正在等待 iCloud 从云端下载分片，稍后自动重试".to_string(),
        ))
    }
}

impl SyncTransport for ICloudTransport {
    fn list_segments(&self, space_id: &str) -> Result<Vec<RemoteSegmentInfo>, SyncTransportError> {
        fs::create_dir_all(&self.sync_dir).map_err(|e| {
            SyncTransportError::Offline(format!("无法访问或创建 iCloud 同步目录: {e}"))
        })?;
        let entries = fs::read_dir(&self.sync_dir)
            .map_err(|e| SyncTransportError::Offline(format!("读取 iCloud 同步目录失败: {e}")))?;

        let mut seen = HashSet::new();
        let mut results = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_name_os) = entry.file_name().into_string() else {
                continue;
            };
            // Recognize both materialized `<name>.cseg` and macOS evicted `.<name>.cseg.icloud`.
            let logical_name = if let Some(stripped) = file_name_os
                .strip_prefix('.')
                .and_then(|s| s.strip_suffix(".icloud"))
            {
                stripped.to_string()
            } else {
                file_name_os
            };

            if !crate::sync::protocol::SyncSegment::is_segment_file_for_space(
                &logical_name,
                space_id,
            ) {
                continue;
            }
            if !seen.insert(logical_name.clone()) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            results.push(RemoteSegmentInfo {
                file_id: logical_name.clone(),
                name: logical_name,
                size,
            });
        }
        results.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(results)
    }

    fn upload_segment(
        &self,
        name: &str,
        bytes: &[u8],
    ) -> Result<RemoteSegmentInfo, SyncTransportError> {
        Self::validate_segment_name(name)?;
        fs::create_dir_all(&self.sync_dir)
            .map_err(|e| SyncTransportError::Offline(format!("创建 iCloud 同步目录失败: {e}")))?;

        let rand = random_hex(4).map_err(SyncTransportError::Fatal)?;
        let tmp_path = self
            .sync_dir
            .join(format!(".tmp.{}.{rand}", std::process::id()));
        let dest_path = self.sync_dir.join(name);

        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| SyncTransportError::Offline(format!("创建 iCloud 临时分片失败: {e}")))?;
        if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(SyncTransportError::Offline(format!(
                "写入 iCloud 分片失败: {e}"
            )));
        }
        drop(file);
        if let Err(e) = fs::rename(&tmp_path, &dest_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(SyncTransportError::Offline(format!(
                "发布 iCloud 分片失败: {e}"
            )));
        }
        Ok(RemoteSegmentInfo {
            file_id: name.to_string(),
            name: name.to_string(),
            size: bytes.len() as u64,
        })
    }

    fn download_segment(&self, file_id: &str) -> Result<Vec<u8>, SyncTransportError> {
        Self::validate_segment_name(file_id)?;
        let path = self.hydrate_if_evicted(file_id)?;
        let meta = fs::metadata(&path)
            .map_err(|e| SyncTransportError::Offline(format!("读取 iCloud 分片属性失败: {e}")))?;
        const MAX_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;
        if meta.len() > MAX_DOWNLOAD_BYTES {
            return Err(SyncTransportError::Fatal(
                "iCloud 同步分片超过 32 MiB 上限，已拒绝读取".to_string(),
            ));
        }
        fs::read(&path)
            .map_err(|e| SyncTransportError::Offline(format!("读取 iCloud 分片失败: {e}")))
    }

    fn delete_segment(&self, file_id: &str) -> Result<(), SyncTransportError> {
        Self::validate_segment_name(file_id)?;
        for target in [self.sync_dir.join(file_id), self.placeholder_path(file_id)] {
            match fs::remove_file(&target) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(SyncTransportError::Offline(format!(
                        "删除 iCloud 分片失败: {e}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn clear_space(&self, space_id: &str) -> Result<usize, SyncTransportError> {
        let files = self.list_segments(space_id)?;
        let mut deleted = 0usize;
        for f in files {
            self.delete_segment(&f.file_id)?;
            deleted += 1;
        }
        Ok(deleted)
    }
}

pub struct GoogleDriveTransport {
    agent: ureq::Agent,
    endpoints: GoogleDriveEndpoints,
    tokens: Mutex<GoogleOAuthTokens>,
    client_secret: Option<String>,
    secrets: Arc<dyn SecretStore>,
    diagnostics: Arc<SyncDiagnostics>,
}

impl GoogleDriveTransport {
    pub fn new(
        tokens: GoogleOAuthTokens,
        client_secret: Option<String>,
        endpoints: GoogleDriveEndpoints,
        secrets: Arc<dyn SecretStore>,
        diagnostics: Arc<SyncDiagnostics>,
    ) -> Self {
        Self {
            agent: build_sync_http_agent(),
            endpoints,
            tokens: Mutex::new(tokens),
            client_secret,
            secrets,
            diagnostics,
        }
    }

    fn current_access_token(&self) -> Result<String, SyncTransportError> {
        let needs_refresh = {
            let g = self
                .tokens
                .lock()
                .map_err(|_| SyncTransportError::Fatal("令牌锁异常".to_string()))?;
            // Refresh 60 seconds before expiry.
            now_ms().saturating_add(60_000) >= g.expires_at_ms
        };
        if needs_refresh {
            self.refresh_access_token()?;
        }
        let g = self
            .tokens
            .lock()
            .map_err(|_| SyncTransportError::Fatal("令牌锁异常".to_string()))?;
        Ok(g.access_token.clone())
    }

    fn refresh_access_token(&self) -> Result<(), SyncTransportError> {
        let (client_id, refresh_token) = {
            let g = self
                .tokens
                .lock()
                .map_err(|_| SyncTransportError::Fatal("令牌锁异常".to_string()))?;
            let rt = g.refresh_token.clone().ok_or_else(|| {
                SyncTransportError::AuthExpired("Google 授权已过期，请重新连接账号".to_string())
            })?;
            (g.client_id.clone(), rt)
        };

        self.diagnostics
            .http_requests
            .fetch_add(1, Ordering::AcqRel);
        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "refresh_token"),
            ("client_id", &client_id),
            ("refresh_token", &refresh_token),
        ];
        if let Some(ref secret) = self.client_secret {
            form.push(("client_secret", secret.as_str()));
        }
        let resp = self
            .agent
            .post(&self.endpoints.token_url)
            .send_form(&form)
            .map_err(map_ureq_error)?;
        let json: serde_json::Value = resp
            .into_json()
            .map_err(|e| SyncTransportError::Fatal(format!("解析刷新令牌失败: {e}")))?;
        let new_access = json
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| SyncTransportError::AuthExpired("刷新访问令牌失败".to_string()))?
            .to_string();
        let expires_in = json
            .get("expires_in")
            .and_then(|v| v.as_i64())
            .unwrap_or(3600);

        let updated = {
            let mut g = self
                .tokens
                .lock()
                .map_err(|_| SyncTransportError::Fatal("令牌锁异常".to_string()))?;
            g.access_token = new_access;
            g.expires_at_ms = now_ms().saturating_add(expires_in.saturating_mul(1000));
            if let Some(rt) = json.get("refresh_token").and_then(|v| v.as_str()) {
                g.refresh_token = Some(rt.to_string());
            }
            g.clone()
        };
        if let Ok(serialized) = serde_json::to_string(&updated) {
            let _ = self.secrets.set(SECRET_GOOGLE_TOKENS, &serialized);
        }
        Ok(())
    }

    fn execute_with_retry<T, F>(&self, mut f: F) -> Result<T, SyncTransportError>
    where
        F: FnMut(&str) -> Result<T, SyncTransportError>,
    {
        let token = self.current_access_token()?;
        match f(&token) {
            Err(SyncTransportError::AuthExpired(_)) => {
                self.refresh_access_token()?;
                let refreshed = self.current_access_token()?;
                f(&refreshed)
            }
            other => other,
        }
    }
}

impl SyncTransport for GoogleDriveTransport {
    fn list_segments(&self, space_id: &str) -> Result<Vec<RemoteSegmentInfo>, SyncTransportError> {
        let mut results = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let pt = page_token.clone();
            let json: serde_json::Value = self.execute_with_retry(|token| {
                self.diagnostics
                    .http_requests
                    .fetch_add(1, Ordering::AcqRel);
                let mut url = format!(
                    "{}/files?spaces=appDataFolder&fields={}&pageSize=100",
                    self.endpoints.api_base_url,
                    url_encode("nextPageToken,files(id,name,size)")
                );
                if let Some(ref cur) = pt {
                    url.push_str("&pageToken=");
                    url.push_str(&url_encode(cur));
                }
                let resp = self
                    .agent
                    .get(&url)
                    .set("Authorization", &format!("Bearer {token}"))
                    .call()
                    .map_err(map_ureq_error)?;
                resp.into_json()
                    .map_err(|e| SyncTransportError::Fatal(format!("解析远端列表失败: {e}")))
            })?;

            if let Some(files) = json.get("files").and_then(|v| v.as_array()) {
                for item in files {
                    let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    if !crate::sync::protocol::SyncSegment::is_segment_file_for_space(
                        name, space_id,
                    ) {
                        continue;
                    }
                    let size = item
                        .get("size")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse::<u64>().ok())
                        .or_else(|| item.get("size").and_then(|v| v.as_u64()))
                        .unwrap_or(0);
                    results.push(RemoteSegmentInfo {
                        file_id: id.to_string(),
                        name: name.to_string(),
                        size,
                    });
                }
            }

            match json
                .get("nextPageToken")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                Some(next) => page_token = Some(next.to_string()),
                None => break,
            }
        }

        results.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(results)
    }

    fn upload_segment(
        &self,
        name: &str,
        bytes: &[u8],
    ) -> Result<RemoteSegmentInfo, SyncTransportError> {
        let metadata = serde_json::json!({
            "name": name,
            "parents": ["appDataFolder"],
            "mimeType": "application/octet-stream"
        })
        .to_string();

        // Google Drive multipart uploads are capped at 5 MiB; switch to resumable upload above 4 MiB.
        const MULTIPART_THRESHOLD_BYTES: usize = 4 * 1024 * 1024;
        let json: serde_json::Value = if bytes.len() <= MULTIPART_THRESHOLD_BYTES {
            let boundary = "cliply_sync_boundary_v1";
            let mut body = Vec::with_capacity(metadata.len() + bytes.len() + 256);
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
            body.extend_from_slice(metadata.as_bytes());
            body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
            body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
            body.extend_from_slice(bytes);
            body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

            self.execute_with_retry(|token| {
                self.diagnostics
                    .http_requests
                    .fetch_add(1, Ordering::AcqRel);
                let url = format!(
                    "{}/files?uploadType=multipart&fields=id,name,size",
                    self.endpoints.upload_base_url
                );
                let resp = self
                    .agent
                    .post(&url)
                    .set("Authorization", &format!("Bearer {token}"))
                    .set(
                        "Content-Type",
                        &format!("multipart/related; boundary={boundary}"),
                    )
                    .send_bytes(&body)
                    .map_err(map_ureq_error)?;
                resp.into_json()
                    .map_err(|e| SyncTransportError::Fatal(format!("解析上传响应失败: {e}")))
            })?
        } else {
            let content_len = bytes.len().to_string();
            self.execute_with_retry(|token| {
                self.diagnostics
                    .http_requests
                    .fetch_add(1, Ordering::AcqRel);
                let init_url = format!(
                    "{}/files?uploadType=resumable&fields=id,name,size",
                    self.endpoints.upload_base_url
                );
                let init_resp = self
                    .agent
                    .post(&init_url)
                    .set("Authorization", &format!("Bearer {token}"))
                    .set("Content-Type", "application/json; charset=UTF-8")
                    .set("X-Upload-Content-Type", "application/octet-stream")
                    .set("X-Upload-Content-Length", &content_len)
                    .send_string(&metadata)
                    .map_err(map_ureq_error)?;
                let upload_uri = init_resp
                    .header("Location")
                    .or_else(|| init_resp.header("location"))
                    .ok_or_else(|| {
                        SyncTransportError::Fatal("断点续传响应缺少 Location 头".to_string())
                    })?
                    .to_string();
                self.diagnostics
                    .http_requests
                    .fetch_add(1, Ordering::AcqRel);
                let put_resp = self
                    .agent
                    .put(&upload_uri)
                    .set("Content-Type", "application/octet-stream")
                    .send_bytes(bytes)
                    .map_err(map_ureq_error)?;
                put_resp
                    .into_json()
                    .map_err(|e| SyncTransportError::Fatal(format!("解析续传上传响应失败: {e}")))
            })?
        };

        let file_id = json
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| SyncTransportError::Fatal("上传响应缺少文件 ID".to_string()))?
            .to_string();
        Ok(RemoteSegmentInfo {
            file_id,
            name: name.to_string(),
            size: bytes.len() as u64,
        })
    }

    fn download_segment(&self, file_id: &str) -> Result<Vec<u8>, SyncTransportError> {
        self.execute_with_retry(|token| {
            self.diagnostics
                .http_requests
                .fetch_add(1, Ordering::AcqRel);
            let url = format!(
                "{}/files/{}?alt=media",
                self.endpoints.api_base_url,
                url_encode(file_id)
            );
            let resp = self
                .agent
                .get(&url)
                .set("Authorization", &format!("Bearer {token}"))
                .call()
                .map_err(map_ureq_error)?;
            let mut out = Vec::new();
            const MAX_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;
            // Read up to MAX_DOWNLOAD_BYTES + 1 so oversized segments fail explicitly instead of silently truncating.
            resp.into_reader()
                .take(MAX_DOWNLOAD_BYTES + 1)
                .read_to_end(&mut out)
                .map_err(|e| SyncTransportError::Offline(format!("下载分片失败: {e}")))?;
            if (out.len() as u64) > MAX_DOWNLOAD_BYTES {
                return Err(SyncTransportError::Fatal(
                    "远端同步分片超过 32 MiB 上限，已拒绝下载".to_string(),
                ));
            }
            Ok(out)
        })
    }

    fn delete_segment(&self, file_id: &str) -> Result<(), SyncTransportError> {
        self.execute_with_retry(|token| {
            self.diagnostics
                .http_requests
                .fetch_add(1, Ordering::AcqRel);
            let url = format!(
                "{}/files/{}",
                self.endpoints.api_base_url,
                url_encode(file_id)
            );
            self.agent
                .delete(&url)
                .set("Authorization", &format!("Bearer {token}"))
                .call()
                .map_err(map_ureq_error)?;
            Ok(())
        })
    }

    fn clear_space(&self, space_id: &str) -> Result<usize, SyncTransportError> {
        let files = self.list_segments(space_id)?;
        let mut deleted = 0usize;
        for f in files {
            self.delete_segment(&f.file_id)?;
            deleted += 1;
        }
        Ok(deleted)
    }
}

fn build_sync_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(20))
        .user_agent(concat!("Cliply/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn map_ureq_error(err: ureq::Error) -> SyncTransportError {
    match err {
        ureq::Error::Status(401, _) => {
            SyncTransportError::AuthExpired("Google 授权已失效，请重新连接".to_string())
        }
        ureq::Error::Status(429 | 503, _) => {
            SyncTransportError::RateLimited("云端限流或暂时不可用，将稍后重试".to_string())
        }
        ureq::Error::Status(code, _) => {
            SyncTransportError::Fatal(format!("Google Drive 请求失败 (HTTP {code})"))
        }
        ureq::Error::Transport(t) => {
            SyncTransportError::Offline(format!("网络连接失败，稍后自动重试: {t}"))
        }
    }
}

fn generate_pkce_verifier() -> Result<String, String> {
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw).map_err(|e| format!("生成 PKCE 随机串失败: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

fn parse_query_params(path: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some((_, query)) = path.split_once('?') else {
        return map;
    };
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode_simple(k), percent_decode_simple(v));
        }
    }
    map
}

fn percent_decode_simple(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
