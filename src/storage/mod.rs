pub mod blobs;
pub mod db;
pub mod exchange;
pub mod settings;
pub mod stickers;

use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::contracts::{
    now_ms, AppSettings, CapturePayload, CaptureSnapshot, ClearScope, CustomFontEntry,
    IngestOutcome, IngestRejectReason, ItemDetail, QueryPage, QueryRequest, StorageStats,
    MAX_CUSTOM_FONT_BYTES, MAX_IMAGE_DIMENSION,
};
use blobs::{ensure_private_dir, BlobStore};
use db::ClipboardDb;
use settings::{load_settings, save_settings};

struct StoreInner {
    db: ClipboardDb,
    blobs: BlobStore,
    settings: AppSettings,
    settings_path: PathBuf,
}

#[derive(Clone)]
pub struct ClipboardStore {
    data_dir: PathBuf,
    policy_epoch: Arc<AtomicU64>,
    inner: Arc<Mutex<StoreInner>>,
}

impl ClipboardStore {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        ensure_private_dir(data_dir)?;

        let settings_path = data_dir.join("settings.json");
        let settings_existed = settings_path.is_file();
        let mut settings = load_settings(&settings_path)?;

        let blobs = BlobStore::open(data_dir)?;
        let _ = blobs.cleanup_tmp()?;

        let mut db = ClipboardDb::open(&data_dir.join("cliply.db"), &blobs)?;
        if !settings_existed && db.stats().is_ok_and(|s| s.total_items == 0) {
            settings.onboarding_completed = false;
        }
        // Enforce max_items cap on startup (O(1) when within quota) before cleaning any orphan blobs.
        let _ = db.enforce_startup_max_items(settings.max_items, &blobs);
        // Self-heal orphan files left by any previous crash so they never starve disk quota.
        let _ = db.gc_orphans(&blobs);

        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            policy_epoch: Arc::new(AtomicU64::new(0)),
            inner: Arc::new(Mutex::new(StoreInner {
                db,
                blobs,
                settings,
                settings_path,
            })),
        })
    }

    pub fn open_default() -> Result<Self, String> {
        Self::open(&default_data_dir())
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn fonts_dir(&self) -> PathBuf {
        self.data_dir.join("fonts")
    }

    pub fn custom_font_path(&self, file_name: &str) -> Option<PathBuf> {
        let safe = safe_font_filename(file_name)?;
        let path = self.fonts_dir().join(safe);
        path.is_file().then_some(path)
    }

    pub fn list_custom_fonts(&self) -> Vec<CustomFontEntry> {
        let dir = self.fonts_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || !has_supported_font_ext(&path) {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let display_name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(file_name)
                .to_string();
            out.push(CustomFontEntry {
                file_name: file_name.to_string(),
                display_name,
            });
        }
        out.sort_by(|a, b| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
        });
        out
    }

    pub fn import_custom_font(&self, source: &Path) -> Result<CustomFontEntry, String> {
        if !source.is_file() {
            return Err("字体文件不存在".to_string());
        }
        if !has_supported_font_ext(source) {
            return Err("仅支持 .ttf / .otf / .ttc 字体文件".to_string());
        }
        let meta = fs::metadata(source).map_err(|e| format!("读取字体文件失败：{e}"))?;
        if meta.len() < 12 {
            return Err("字体文件无效".to_string());
        }
        if meta.len() > MAX_CUSTOM_FONT_BYTES {
            return Err("字体文件超过 64 MB 上限".to_string());
        }
        let mut header = [0u8; 12];
        {
            let mut file = fs::File::open(source).map_err(|e| format!("打开字体文件失败：{e}"))?;
            file.read_exact(&mut header)
                .map_err(|e| format!("读取字体文件头失败：{e}"))?;
        }
        if !is_supported_font_header(&header, meta.len()) {
            return Err("不是有效的 TTF / OTF / TTC 字体文件".to_string());
        }
        let raw_name = source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "字体文件名无效".to_string())?;
        let file_name =
            safe_font_filename(raw_name).ok_or_else(|| "字体文件名不合法".to_string())?;

        let dir = self.fonts_dir();
        ensure_private_dir(&dir)?;
        let dest = dir.join(&file_name);
        let same_file = fs::canonicalize(&dest)
            .ok()
            .zip(fs::canonicalize(source).ok())
            .is_some_and(|(a, b)| a == b);
        if !same_file {
            // Write to a sibling temp file then atomically rename so overwriting an actively
            // mmap'd font file never mutates the live inode or leaves a truncated font.
            let tmp_name = format!(
                ".{file_name}.{}.{}.tmp",
                std::process::id(),
                now_ms().max(0)
            );
            let tmp_path = dir.join(tmp_name);
            if let Err(err) = fs::copy(source, &tmp_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("保存字体文件失败：{err}"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
            }
            if let Err(err) = fs::rename(&tmp_path, &dest) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("替换字体文件失败：{err}"));
            }
        }
        let display_name = dest
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&file_name)
            .to_string();
        Ok(CustomFontEntry {
            file_name,
            display_name,
        })
    }

    pub fn delete_custom_font(&self, file_name: &str) -> Result<(), String> {
        let safe = safe_font_filename(file_name).ok_or_else(|| "字体文件名不合法".to_string())?;
        let path = self.fonts_dir().join(safe);
        if path.is_file() {
            fs::remove_file(&path).map_err(|e| format!("删除字体失败：{e}"))?;
        }
        Ok(())
    }

    pub fn settings(&self) -> AppSettings {
        self.lock_inner().settings.clone()
    }

    pub fn revision(&self) -> u64 {
        self.lock_inner().db.revision()
    }

    pub fn fts_enabled(&self) -> bool {
        self.lock_inner().db.fts_enabled()
    }

    pub fn policy_epoch(&self) -> u64 {
        self.policy_epoch.load(Ordering::SeqCst)
    }

    pub fn bump_policy_epoch(&self) -> u64 {
        let _guard = self.lock_inner();
        self.policy_epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn update_settings(&self, mut new_settings: AppSettings) -> Result<AppSettings, String> {
        new_settings.sanitize();
        let mut inner = self.lock_inner();
        let privacy_changed = privacy_policy_changed(&inner.settings, &new_settings);
        save_settings(&inner.settings_path, &new_settings)?;
        inner.settings = new_settings.clone();
        if privacy_changed {
            self.policy_epoch.fetch_add(1, Ordering::SeqCst);
        }
        Ok(new_settings)
    }

    pub fn ingest(
        &self,
        mut snapshot: CaptureSnapshot,
        current_policy_epoch: u64,
    ) -> Result<IngestOutcome, String> {
        let mut inner = self.lock_inner();
        let authoritative_epoch = self.policy_epoch.load(Ordering::SeqCst);

        if snapshot.policy_epoch != current_policy_epoch
            || snapshot.policy_epoch != authoritative_epoch
        {
            return Ok(IngestOutcome::Rejected {
                reason: IngestRejectReason::StalePolicy,
            });
        }

        if inner.settings.paused {
            return Ok(IngestOutcome::Rejected {
                reason: IngestRejectReason::Paused,
            });
        }

        if let Some(bundle_id) = snapshot.source.bundle_id.as_deref() {
            if inner.settings.is_bundle_ignored(bundle_id) {
                return Ok(IngestOutcome::Rejected {
                    reason: IngestRejectReason::IgnoredSource,
                });
            }
        }

        if let CapturePayload::Image {
            ref png,
            ref mut width,
            ref mut height,
            ref mut thumb_png,
        } = snapshot.payload
        {
            if !inner.settings.save_images {
                return Ok(IngestOutcome::Rejected {
                    reason: IngestRejectReason::DisabledBySettings,
                });
            }
            if png.len() as u64 > inner.settings.max_item_bytes() {
                return Ok(IngestOutcome::Rejected {
                    reason: IngestRejectReason::TooLarge,
                });
            }
            match is_valid_png_dimensions(png) {
                Ok((header_w, header_h)) => {
                    *width = header_w;
                    *height = header_h;
                }
                Err(_) => {
                    return Ok(IngestOutcome::Rejected {
                        reason: IngestRejectReason::InvalidImage,
                    });
                }
            }
            if let Some(ref thumb) = thumb_png {
                if is_valid_png_dimensions(thumb).is_err() {
                    *thumb_png = None;
                }
            }
        }

        let StoreInner {
            ref mut db,
            ref blobs,
            ref settings,
            ..
        } = *inner;
        db.ingest(snapshot, settings, blobs)
    }

    pub fn query(&self, req: &QueryRequest) -> Result<QueryPage, String> {
        self.lock_inner().db.query(req)
    }

    pub fn detail(&self, id: i64) -> Result<Option<ItemDetail>, String> {
        let inner = self.lock_inner();
        inner.db.get_detail(id, &inner.blobs)
    }

    pub fn detail_preview(&self, id: i64) -> Result<Option<ItemDetail>, String> {
        let inner = self.lock_inner();
        inner.db.get_detail_preview(id, &inner.blobs)
    }

    pub fn shrink_memory(&self) {
        self.lock_inner().db.shrink_memory();
    }

    pub fn touch_item(&self, id: i64) -> Result<bool, String> {
        self.lock_inner().db.touch_item(id, now_ms())
    }

    pub fn toggle_pin(&self, id: i64) -> Result<bool, String> {
        self.lock_inner().db.toggle_pin(id)
    }

    pub fn set_pinned_exact(&self, id: i64, pinned: bool) -> Result<bool, String> {
        self.lock_inner().db.set_pinned_exact(id, pinned)
    }

    pub fn list_pinned_text_items(&self) -> Result<Vec<db::PinnedTextRecord>, String> {
        let inner = self.lock_inner();
        inner.db.list_pinned_text_items(&inner.blobs)
    }

    pub fn list_recent_text_items(
        &self,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<db::PinnedTextRecord>, String> {
        let inner = self.lock_inner();
        inner
            .db
            .list_recent_text_items(limit, max_bytes, &inner.blobs)
    }

    pub fn list_recent_image_items(
        &self,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<db::ImageSyncRecord>, String> {
        self.lock_inner()
            .db
            .list_recent_image_items(limit, max_bytes)
    }

    pub fn max_item_id(&self) -> Result<i64, String> {
        self.lock_inner().db.max_item_id()
    }

    pub fn read_image_bytes(
        &self,
        id: i64,
    ) -> Result<Option<(db::ImageSyncRecord, Vec<u8>)>, String> {
        let inner = self.lock_inner();
        inner.db.read_image_bytes(id, &inner.blobs)
    }

    pub fn apply_remote_pinned_text(
        &self,
        plain_text: &str,
        created_at_ms: i64,
    ) -> Result<db::RemotePinApplyResult, String> {
        self.apply_remote_text(plain_text, created_at_ms, true)
    }

    pub fn apply_remote_text(
        &self,
        plain_text: &str,
        created_at_ms: i64,
        pinned: bool,
    ) -> Result<db::RemotePinApplyResult, String> {
        let mut inner = self.lock_inner();
        let StoreInner {
            ref mut db,
            ref blobs,
            ref settings,
            ..
        } = *inner;
        db.apply_remote_text(plain_text, created_at_ms, pinned, settings, blobs)
    }

    pub fn apply_remote_image(
        &self,
        payload: db::RemoteImagePayload,
    ) -> Result<db::RemotePinApplyResult, String> {
        let mut inner = self.lock_inner();
        let StoreInner {
            ref mut db,
            ref blobs,
            ref settings,
            ..
        } = *inner;
        db.apply_remote_image(payload, settings, blobs)
    }

    pub fn delete(&self, id: i64) -> Result<bool, String> {
        let mut inner = self.lock_inner();
        let StoreInner {
            ref mut db,
            ref blobs,
            ..
        } = *inner;
        db.delete_item(id, blobs)
    }

    pub fn clear(&self, scope: ClearScope) -> Result<usize, String> {
        self.clear_at(scope, now_ms())
    }

    pub fn clear_at(&self, scope: ClearScope, at_ms: i64) -> Result<usize, String> {
        let mut inner = self.lock_inner();
        // Advance policy_epoch atomically under the store lock so any in-flight clipboard snapshot
        // captured before this clear is rejected as StalePolicy and cannot resurrect deleted history.
        self.policy_epoch.fetch_add(1, Ordering::SeqCst);
        let StoreInner {
            ref mut db,
            ref blobs,
            ..
        } = *inner;
        db.clear(scope, at_ms, blobs)
    }

    pub fn stats(&self) -> Result<StorageStats, String> {
        let inner = self.lock_inner();
        inner.db.stats()
    }

    pub fn estimate_eviction(
        &self,
        max_items: usize,
        retention_days: u32,
        max_disk_mb: u64,
    ) -> Result<usize, String> {
        self.estimate_eviction_at(max_items, retention_days, max_disk_mb, now_ms())
    }

    pub fn estimate_eviction_at(
        &self,
        max_items: usize,
        retention_days: u32,
        max_disk_mb: u64,
        at_ms: i64,
    ) -> Result<usize, String> {
        let inner = self.lock_inner();
        inner
            .db
            .estimate_eviction_count(max_items, retention_days, max_disk_mb, at_ms)
    }

    pub fn purge_thumbs(&self) -> Result<u64, String> {
        let mut inner = self.lock_inner();
        let StoreInner {
            ref mut db,
            ref blobs,
            ..
        } = *inner;
        db.purge_thumbs_and_clear_refs(blobs)
    }

    pub fn preview_exchange_import(&self, path: &Path) -> Result<exchange::ImportPreview, String> {
        let inner = self.lock_inner();
        exchange::preview_import(&inner.db, path, &inner.settings)
    }

    pub fn import_exchange_json(&self, path: &Path) -> Result<exchange::ImportReport, String> {
        let mut inner = self.lock_inner();
        let StoreInner {
            ref mut db,
            ref blobs,
            ref settings,
            ..
        } = *inner;
        exchange::execute_import(db, blobs, path, settings)
    }

    pub fn export_exchange_json(
        &self,
        path: &Path,
        include_images: bool,
    ) -> Result<exchange::ExportReport, String> {
        let inner = self.lock_inner();
        exchange::export_to_json(
            &inner.db,
            &inner.blobs,
            path,
            &inner.settings,
            include_images,
        )
    }

    pub fn write_exchange_template(path: &Path) -> Result<(), String> {
        exchange::write_template_json(path)
    }

    pub fn gc_orphans(&self) -> Result<usize, String> {
        let inner = self.lock_inner();
        inner.db.gc_orphans(&inner.blobs)
    }

    pub fn read_thumb_bytes(&self, rel: &str) -> Result<Vec<u8>, String> {
        self.lock_inner().blobs.read_thumb(rel)
    }

    pub fn read_blob_bytes(&self, rel: &str) -> Result<Vec<u8>, String> {
        self.lock_inner().blobs.read_blob(rel)
    }

    pub fn update_thumb(&self, id: i64, thumb_png: &[u8]) -> Result<String, String> {
        is_valid_png_dimensions(thumb_png)?;
        let mut inner = self.lock_inner();
        let StoreInner {
            ref mut db,
            ref blobs,
            ..
        } = *inner;
        db.update_thumb(id, thumb_png, blobs)
    }

    fn lock_inner(&self) -> MutexGuard<'_, StoreInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub fn default_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Cliply");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join("Cliply");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile).join(".cliply");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("cliply");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("cliply");
        }
    }
    PathBuf::from(".cliply")
}

/// Validates PNG header dimensions without decoding pixel data.
pub fn is_valid_png_dimensions(png_bytes: &[u8]) -> Result<(u32, u32), String> {
    if png_bytes.is_empty() {
        return Err("PNG 数据为空".to_string());
    }
    let decoder = png::Decoder::new(Cursor::new(png_bytes));
    let reader = decoder
        .read_info()
        .map_err(|err| format!("读取 PNG 头信息失败: {err}"))?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    if width == 0 || height == 0 {
        return Err("PNG 尺寸不能为 0".to_string());
    }
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(format!(
            "PNG 尺寸超出上限: {width}×{height} (上限 {MAX_IMAGE_DIMENSION})"
        ));
    }
    if width
        .checked_mul(height)
        .and_then(|px| px.checked_mul(4))
        .is_none()
    {
        return Err(format!("PNG 像素缓冲尺寸溢出: {width}×{height}"));
    }
    Ok((width, height))
}

fn privacy_policy_changed(old: &AppSettings, new: &AppSettings) -> bool {
    old.paused != new.paused
        || old.save_text != new.save_text
        || old.save_images != new.save_images
        || old.save_files != new.save_files
        || old.max_item_mb != new.max_item_mb
        || old.ignored_bundle_ids != new.ignored_bundle_ids
        || old.ignored_utis != new.ignored_utis
}

fn safe_font_filename(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn has_supported_font_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc"))
}

fn is_supported_font_header(header: &[u8; 12], file_len: u64) -> bool {
    let magic = &header[0..4];
    match magic {
        [0x00, 0x01, 0x00, 0x00] | b"true" | b"OTTO" => {
            let num_tables = u16::from_be_bytes([header[4], header[5]]) as u64;
            num_tables > 0 && file_len >= 12u64.saturating_add(num_tables.saturating_mul(16))
        }
        b"ttcf" => {
            let num_fonts =
                u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as u64;
            num_fonts > 0 && file_len >= 12u64.saturating_add(num_fonts.saturating_mul(4))
        }
        _ => false,
    }
}
