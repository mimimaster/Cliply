use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use crate::contracts::AppSettings;
use crate::storage::blobs::ensure_private_dir;

static SETTINGS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn load_settings(path: &Path) -> Result<AppSettings, String> {
    let content = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AppSettings::default());
        }
        Err(err) => {
            return Err(format!(
                "读取配置文件 {} 失败（已保留原文件）: {err}",
                path.display()
            ));
        }
    };

    let mut parsed: AppSettings = serde_json::from_str(&content).map_err(|err| {
        format!(
            "配置文件 {} 格式损坏（已保留原文件）: {err}",
            path.display()
        )
    })?;
    parsed.sanitize();
    Ok(parsed)
}

pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<(), String> {
    let mut normalized = settings.clone();
    normalized.sanitize();

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        ensure_private_dir(parent)?;
    }

    let bytes =
        serde_json::to_vec_pretty(&normalized).map_err(|err| format!("序列化配置失败: {err}"))?;

    let (tmp_path, mut file) = create_unique_sibling_tmp(parent)?;
    let write_result = (|| -> Result<(), String> {
        file.write_all(&bytes)
            .map_err(|err| format!("写入临时配置 {} 失败: {err}", tmp_path.display()))?;
        file.write_all(b"\n")
            .map_err(|err| format!("写入临时配置换行 {} 失败: {err}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|err| format!("刷新临时配置 {} 失败: {err}", tmp_path.display()))?;
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|err| format!("设置配置权限 {} 失败: {err}", tmp_path.display()))?;
        drop(file);
        fs::rename(&tmp_path, path).map_err(|err| {
            format!(
                "原子替换配置 {} -> {} 失败: {err}",
                tmp_path.display(),
                path.display()
            )
        })?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

fn create_unique_sibling_tmp(parent: &Path) -> Result<(PathBuf, fs::File), String> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    for _ in 0..16 {
        let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".settings-{pid}-{nanos}-{seq}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "创建临时配置文件 {} 失败: {err}",
                    candidate.display()
                ));
            }
        }
    }
    Err(format!(
        "在 {} 中无法生成唯一临时配置文件",
        parent.display()
    ))
}
