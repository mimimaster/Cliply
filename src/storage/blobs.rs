use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
    blobs_dir: PathBuf,
    thumbs_dir: PathBuf,
    tmp_dir: PathBuf,
}

impl BlobStore {
    pub fn open(root: &Path) -> Result<Self, String> {
        let blobs_dir = root.join("blobs");
        let thumbs_dir = root.join("thumbs");
        let tmp_dir = root.join("tmp");

        ensure_private_dir(root)?;
        ensure_private_dir(&blobs_dir)?;
        ensure_private_dir(&thumbs_dir)?;
        ensure_private_dir(&tmp_dir)?;

        Ok(Self {
            root: root.to_path_buf(),
            blobs_dir,
            thumbs_dir,
            tmp_dir,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    pub fn thumbs_dir(&self) -> &Path {
        &self.thumbs_dir
    }

    pub fn tmp_dir(&self) -> &Path {
        &self.tmp_dir
    }

    pub fn blob_path(&self, rel_name: &str) -> Result<PathBuf, String> {
        validate_file_name(rel_name)?;
        Ok(self.blobs_dir.join(rel_name))
    }

    pub fn thumb_path(&self, rel_name: &str) -> Result<PathBuf, String> {
        validate_file_name(rel_name)?;
        Ok(self.thumbs_dir.join(rel_name))
    }

    pub fn write_atomic(
        &self,
        subdir: &str,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, String> {
        validate_file_name(file_name)?;
        let target_dir = match subdir {
            "blobs" => &self.blobs_dir,
            "thumbs" => &self.thumbs_dir,
            other => return Err(format!("不支持的 Blob 子目录: {other}")),
        };
        let target_path = target_dir.join(file_name);

        let (tmp_path, mut file) = create_unique_tmp_file(&self.tmp_dir)?;
        let write_result = (|| -> Result<(), String> {
            file.write_all(bytes)
                .map_err(|err| format!("写入临时文件 {} 失败: {err}", tmp_path.display()))?;
            file.sync_all()
                .map_err(|err| format!("刷新临时文件 {} 失败: {err}", tmp_path.display()))?;
            #[cfg(unix)]
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|err| format!("设置文件权限 {} 失败: {err}", tmp_path.display()))?;
            drop(file);
            fs::rename(&tmp_path, &target_path).map_err(|err| {
                format!(
                    "原子替换 {} -> {} 失败: {err}",
                    tmp_path.display(),
                    target_path.display()
                )
            })?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        Ok(target_path)
    }

    pub fn write_blob(&self, file_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        self.write_atomic("blobs", file_name, bytes)
    }

    pub fn write_thumb(&self, file_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        self.write_atomic("thumbs", file_name, bytes)
    }

    pub fn read_blob(&self, rel_name: &str) -> Result<Vec<u8>, String> {
        let path = self.blob_path(rel_name)?;
        fs::read(&path).map_err(|err| format!("读取 Blob {} 失败: {err}", path.display()))
    }

    pub fn read_thumb(&self, rel_name: &str) -> Result<Vec<u8>, String> {
        let path = self.thumb_path(rel_name)?;
        fs::read(&path).map_err(|err| format!("读取缩略图 {} 失败: {err}", path.display()))
    }

    pub fn delete_blob(&self, rel_name: &str) -> Result<(), String> {
        let path = self.blob_path(rel_name)?;
        remove_file_if_exists(&path)
    }

    pub fn delete_thumb(&self, rel_name: &str) -> Result<(), String> {
        let path = self.thumb_path(rel_name)?;
        remove_file_if_exists(&path)
    }

    pub fn blob_file_bytes(&self, rel_name: &str) -> u64 {
        self.blob_path(rel_name)
            .ok()
            .and_then(|p| fs::symlink_metadata(p).ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    pub fn thumb_file_bytes(&self, rel_name: &str) -> u64 {
        self.thumb_path(rel_name)
            .ok()
            .and_then(|p| fs::symlink_metadata(p).ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    pub fn purge_thumbs(&self) -> Result<u64, String> {
        let mut freed = 0u64;
        let entries = fs::read_dir(&self.thumbs_dir)
            .map_err(|err| format!("读取缩略图目录 {} 失败: {err}", self.thumbs_dir.display()))?;
        for entry_res in entries {
            let entry = entry_res.map_err(|err| format!("遍历缩略图目录失败: {err}"))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|err| format!("读取文件信息 {} 失败: {err}", path.display()))?;
            if meta.is_file() {
                freed = freed.saturating_add(meta.len());
                fs::remove_file(&path)
                    .map_err(|err| format!("删除缩略图 {} 失败: {err}", path.display()))?;
            }
        }
        Ok(freed)
    }

    pub fn cleanup_tmp(&self) -> Result<usize, String> {
        let mut removed = 0usize;
        let entries = fs::read_dir(&self.tmp_dir)
            .map_err(|err| format!("读取临时目录 {} 失败: {err}", self.tmp_dir.display()))?;
        for entry_res in entries {
            let entry = entry_res.map_err(|err| format!("遍历临时目录失败: {err}"))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|err| format!("读取临时文件类型 {} 失败: {err}", path.display()))?;
            if file_type.is_dir() {
                fs::remove_dir_all(&path)
                    .map_err(|err| format!("清理临时目录 {} 失败: {err}", path.display()))?;
            } else {
                fs::remove_file(&path)
                    .map_err(|err| format!("清理临时文件 {} 失败: {err}", path.display()))?;
            }
            removed += 1;
        }
        Ok(removed)
    }

    pub fn gc_orphans(
        &self,
        keep_blobs: &HashSet<String>,
        keep_thumbs: &HashSet<String>,
    ) -> Result<usize, String> {
        let removed_blobs = remove_unreferenced(&self.blobs_dir, keep_blobs)?;
        let removed_thumbs = remove_unreferenced(&self.thumbs_dir, keep_thumbs)?;
        Ok(removed_blobs + removed_thumbs)
    }

    pub fn blobs_bytes(&self) -> u64 {
        dir_bytes(&self.blobs_dir)
    }

    pub fn thumbs_bytes(&self) -> u64 {
        dir_bytes(&self.thumbs_dir)
    }
}

pub fn dir_bytes(path: &Path) -> u64 {
    let entries = match fs::read_dir(path) {
        Ok(iter) => iter,
        Err(_) => return 0,
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            total = total.saturating_add(dir_bytes(&entry.path()));
        } else if file_type.is_file() {
            if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

pub fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if !path.exists() {
        fs::create_dir_all(path)
            .map_err(|err| format!("创建目录 {} 失败: {err}", path.display()))?;
    }
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("设置目录权限 {} 失败: {err}", path.display()))?;
    }
    Ok(())
}

pub fn validate_file_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(format!("非法文件名: {name}"));
    }
    Ok(())
}

fn create_unique_tmp_file(tmp_dir: &Path) -> Result<(PathBuf, File), String> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    for _ in 0..16 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = tmp_dir.join(format!("cliply-{pid}-{nanos}-{seq}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!("创建临时文件 {} 失败: {err}", candidate.display()));
            }
        }
    }
    Err(format!("在 {} 中无法生成唯一临时文件", tmp_dir.display()))
}

fn remove_file_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("删除文件 {} 失败: {err}", path.display())),
    }
}

fn remove_unreferenced(dir: &Path, keep: &HashSet<String>) -> Result<usize, String> {
    let mut removed = 0usize;
    let entries =
        fs::read_dir(dir).map_err(|err| format!("读取目录 {} 失败: {err}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| format!("遍历目录 {} 失败: {err}", dir.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|err| format!("读取文件类型失败: {err}"))?;
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !keep.contains(&name) {
            let path = entry.path();
            fs::remove_file(&path)
                .map_err(|err| format!("删除孤立文件 {} 失败: {err}", path.display()))?;
            removed += 1;
        }
    }
    Ok(removed)
}
