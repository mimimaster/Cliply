use std::io::Read;
use std::time::Duration;

use serde::Deserialize;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_RELEASE_API_URL: &str =
    "https://api.github.com/repos/mimimaster/Cliply/releases/latest";
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/mimimaster/Cliply/releases/latest";
pub const AUTO_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const MAX_SUMMARY_CHARS: usize = 140;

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
    Failed(String),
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

    Ok(Some(UpdateInfo {
        version,
        tag_name,
        release_url,
        summary,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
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
    }

    #[test]
    fn check_latest_release_over_local_http_parses_update_and_skips_prerelease() {
        let spawn_mock = |status: &'static str, body: &'static str| -> String {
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

        // 1) Newer release with valid GitHub URL
        let url1 = spawn_mock(
            "200 OK",
            r###"{"tag_name":"v0.2.0","html_url":"https://github.com/mimimaster/Cliply/releases/tag/v0.2.0","body":"## What's New\n- Added iCloud & Google Drive sync\n- Fixed single-instance lock","draft":false,"prerelease":false}"###,
        );
        let info = check_latest_release(&url1, "0.1.3").unwrap().unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.tag_name, "v0.2.0");
        assert_eq!(
            info.release_url,
            "https://github.com/mimimaster/Cliply/releases/tag/v0.2.0"
        );
        assert!(info.summary.contains("What's New"));

        // 2) Same version -> None
        let url2 = spawn_mock(
            "200 OK",
            r#"{"tag_name":"v0.1.3","html_url":"https://github.com/mimimaster/Cliply/releases/tag/v0.1.3","draft":false,"prerelease":false}"#,
        );
        assert!(check_latest_release(&url2, "0.1.3").unwrap().is_none());

        // 3) Prerelease -> skipped even if higher version
        let url3 = spawn_mock(
            "200 OK",
            r#"{"tag_name":"v0.9.0","html_url":"https://github.com/mimimaster/Cliply/releases/tag/v0.9.0","draft":false,"prerelease":true}"#,
        );
        assert!(check_latest_release(&url3, "0.1.3").unwrap().is_none());

        // 4) Untrusted URL falls back to official releases page
        let url4 = spawn_mock(
            "200 OK",
            r#"{"tag_name":"v0.2.1","html_url":"https://phishing.example/download","draft":false,"prerelease":false}"#,
        );
        let safe = check_latest_release(&url4, "0.1.3").unwrap().unwrap();
        assert_eq!(safe.release_url, DEFAULT_RELEASES_PAGE_URL);
    }
}
