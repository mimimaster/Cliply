use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::contracts::{
    looks_like_url, summarize_text, AppSettings, CapturePayload, CaptureSnapshot, ClearScope,
    FilterKind, IngestOutcome, IngestRejectReason, ItemDetail, ItemKind, ItemSummary, QueryPage,
    QueryRequest, StorageStats,
};
use crate::storage::blobs::BlobStore;

const MS_PER_DAY: i64 = 86_400_000;
const MS_PER_MINUTE: i64 = 60_000;
const SUMMARY_MAX_CHARS: usize = 120;
/// Hard ceiling on characters indexed per item in FTS5 trigram so multi-megabyte pastes
/// never inflate the SQLite database 3-8x while still keeping the full original text lossless.
pub const FTS_TEXT_MAX_CHARS: usize = 65_536;
/// Plain-text items larger than this threshold store their full UTF-8 body in `blobs/<hash>.txt`,
/// keeping only the bounded prefix in `items.plain_text` for fast FTS/LIKE search and low DB bloat.
pub const INLINE_TEXT_MAX_BYTES: usize = 256 * 1024;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    content_hash TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    subtitle TEXT NOT NULL,
    plain_text TEXT,
    text_blob TEXT,
    rtf_blob TEXT,
    html_blob TEXT,
    image_blob TEXT,
    thumb_blob TEXT,
    file_paths_json TEXT,
    source_name TEXT,
    source_bundle_id TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    byte_size INTEGER NOT NULL,
    width INTEGER,
    height INTEGER,
    file_count INTEGER NOT NULL DEFAULT 0,
    has_rich_format INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    last_used_at_ms INTEGER NOT NULL,
    blob_disk_bytes INTEGER NOT NULL DEFAULT 0,
    thumb_disk_bytes INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_items_sort
    ON items(pinned DESC, last_used_at_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_items_kind
    ON items(kind, pinned DESC, last_used_at_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_items_unpinned_evict
    ON items(pinned, last_used_at_ms ASC, id ASC);
CREATE TABLE IF NOT EXISTS storage_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    unpinned_count INTEGER NOT NULL DEFAULT 0,
    pinned_count INTEGER NOT NULL DEFAULT 0,
    total_blob_bytes INTEGER NOT NULL DEFAULT 0,
    total_thumb_bytes INTEGER NOT NULL DEFAULT 0,
    meta_version INTEGER NOT NULL DEFAULT 1
);
"#;

const STORAGE_META_TRIGGERS_SQL: &str = r#"
CREATE TRIGGER IF NOT EXISTS items_meta_ai AFTER INSERT ON items BEGIN
    UPDATE storage_meta
    SET unpinned_count = unpinned_count + CASE WHEN new.pinned = 0 THEN 1 ELSE 0 END,
        pinned_count = pinned_count + CASE WHEN new.pinned != 0 THEN 1 ELSE 0 END,
        total_blob_bytes = total_blob_bytes + new.blob_disk_bytes,
        total_thumb_bytes = total_thumb_bytes + new.thumb_disk_bytes
    WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS items_meta_ad AFTER DELETE ON items BEGIN
    UPDATE storage_meta
    SET unpinned_count = MAX(0, unpinned_count - CASE WHEN old.pinned = 0 THEN 1 ELSE 0 END),
        pinned_count = MAX(0, pinned_count - CASE WHEN old.pinned != 0 THEN 1 ELSE 0 END),
        total_blob_bytes = MAX(0, total_blob_bytes - old.blob_disk_bytes),
        total_thumb_bytes = MAX(0, total_thumb_bytes - old.thumb_disk_bytes)
    WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS items_meta_au
AFTER UPDATE OF pinned, blob_disk_bytes, thumb_disk_bytes ON items BEGIN
    UPDATE storage_meta
    SET unpinned_count = MAX(
            0,
            unpinned_count
            - CASE WHEN old.pinned = 0 THEN 1 ELSE 0 END
            + CASE WHEN new.pinned = 0 THEN 1 ELSE 0 END
        ),
        pinned_count = MAX(
            0,
            pinned_count
            - CASE WHEN old.pinned != 0 THEN 1 ELSE 0 END
            + CASE WHEN new.pinned != 0 THEN 1 ELSE 0 END
        ),
        total_blob_bytes = MAX(0, total_blob_bytes - old.blob_disk_bytes + new.blob_disk_bytes),
        total_thumb_bytes = MAX(0, total_thumb_bytes - old.thumb_disk_bytes + new.thumb_disk_bytes)
    WHERE id = 1;
END;
"#;

const FTS_SQL: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
    title,
    subtitle,
    plain_text,
    file_paths_json,
    source_name,
    tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, title, subtitle, plain_text, file_paths_json, source_name)
    VALUES (
        new.id,
        new.title,
        new.subtitle,
        SUBSTR(COALESCE(new.plain_text, ''), 1, 65536),
        SUBSTR(COALESCE(new.file_paths_json, ''), 1, 16384),
        COALESCE(new.source_name, '')
    );
END;
CREATE TRIGGER IF NOT EXISTS items_ad AFTER DELETE ON items BEGIN
    DELETE FROM items_fts WHERE rowid = old.id;
END;
CREATE TRIGGER IF NOT EXISTS items_au
AFTER UPDATE OF title, subtitle, plain_text, file_paths_json, source_name ON items BEGIN
    DELETE FROM items_fts WHERE rowid = old.id;
    INSERT INTO items_fts(rowid, title, subtitle, plain_text, file_paths_json, source_name)
    VALUES (
        new.id,
        new.title,
        new.subtitle,
        SUBSTR(COALESCE(new.plain_text, ''), 1, 65536),
        SUBSTR(COALESCE(new.file_paths_json, ''), 1, 16384),
        COALESCE(new.source_name, '')
    );
END;
"#;

#[derive(Debug)]
struct BlobRefs {
    id: i64,
    text_blob: Option<String>,
    rtf_blob: Option<String>,
    html_blob: Option<String>,
    image_blob: Option<String>,
    thumb_blob: Option<String>,
    blob_disk_bytes: u64,
    thumb_disk_bytes: u64,
}

impl BlobRefs {
    fn disk_bytes(&self) -> u64 {
        self.blob_disk_bytes.saturating_add(self.thumb_disk_bytes)
    }

    fn delete_files(&self, blobs: &BlobStore) -> usize {
        let mut failed = 0usize;
        if let Some(ref name) = self.text_blob {
            if blobs.delete_blob(name).is_err() {
                failed += 1;
            }
        }
        if let Some(ref name) = self.rtf_blob {
            if blobs.delete_blob(name).is_err() {
                failed += 1;
            }
        }
        if let Some(ref name) = self.html_blob {
            if blobs.delete_blob(name).is_err() {
                failed += 1;
            }
        }
        if let Some(ref name) = self.image_blob {
            if blobs.delete_blob(name).is_err() {
                failed += 1;
            }
        }
        if let Some(ref name) = self.thumb_blob {
            if blobs.delete_thumb(name).is_err() {
                failed += 1;
            }
        }
        failed
    }
}

struct PreparedItem {
    kind: ItemKind,
    content_hash: String,
    title: String,
    subtitle: String,
    plain_text: Option<String>,
    text_bytes: Option<Vec<u8>>,
    rtf_bytes: Option<Vec<u8>>,
    html_bytes: Option<Vec<u8>>,
    image_bytes: Option<Vec<u8>>,
    thumb_bytes: Option<Vec<u8>>,
    file_paths_json: Option<String>,
    byte_size: u64,
    blob_disk_bytes: u64,
    thumb_disk_bytes: u64,
    width: Option<u32>,
    height: Option<u32>,
    file_count: usize,
    has_rich_format: bool,
}

pub struct ClipboardDb {
    conn: Connection,
    db_path: PathBuf,
    fts_enabled: bool,
    revision: u64,
}

impl ClipboardDb {
    pub fn open(db_path: &Path, blobs: &BlobStore) -> Result<Self, String> {
        let conn = Connection::open(db_path).map_err(|err| {
            format!(
                "打开数据库 {} 失败（已保留原文件）: {err}",
                db_path.display()
            )
        })?;

        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=3000;
             PRAGMA cache_size=-1024;
             PRAGMA journal_size_limit=4194304;",
        )
        .map_err(|err| {
            format!(
                "初始化数据库 {} 参数失败（已保留原文件）: {err}",
                db_path.display()
            )
        })?;

        conn.execute_batch(SCHEMA_SQL).map_err(|err| {
            format!(
                "初始化数据库 {} 结构失败（已保留原文件）: {err}",
                db_path.display()
            )
        })?;

        let mut conn = conn;
        let migrated_disk_cols = migrate_disk_byte_columns(&mut conn, blobs)?;
        ensure_storage_meta(&mut conn, migrated_disk_cols)?;

        #[cfg(unix)]
        {
            if let Ok(meta) = fs::metadata(db_path) {
                if meta.is_file() {
                    let _ = fs::set_permissions(db_path, fs::Permissions::from_mode(0o600));
                }
            }
        }

        let fts_enabled = ensure_bounded_fts(&mut conn);

        Ok(Self {
            conn,
            db_path: db_path.to_path_buf(),
            fts_enabled,
            revision: 1,
        })
    }

    /// Trims unpinned rows exceeding `settings.max_items` on startup using an O(1) indexed count check.
    /// Does not purge by wall-clock `retention_days` on open so offline/relative-timestamp databases stay intact.
    pub fn enforce_startup_max_items(
        &mut self,
        max_items: usize,
        blobs: &BlobStore,
    ) -> Result<usize, String> {
        let cap = max_items.max(1);
        let unpinned_count = read_unpinned_count(&self.conn)?;
        let excess = unpinned_count.saturating_sub(cap);
        if excess == 0 {
            return Ok(0);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| format!("开启启动裁剪事务失败: {err}"))?;
        let to_evict = {
            let mut stmt = tx
                .prepare(
                    "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob,
                            blob_disk_bytes, thumb_disk_bytes
                     FROM items
                     WHERE pinned = 0
                     ORDER BY last_used_at_ms ASC, id ASC
                     LIMIT ?1",
                )
                .map_err(|err| format!("准备启动裁剪查询失败: {err}"))?;
            let collected = stmt
                .query_map(params![excess as i64], map_blob_refs)
                .map_err(|err| format!("执行启动裁剪查询失败: {err}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| format!("读取启动裁剪行失败: {err}"))?;
            collected
        };
        for item in &to_evict {
            tx.execute("DELETE FROM items WHERE id = ?1", params![item.id])
                .map_err(|err| format!("启动裁剪条目 {} 失败: {err}", item.id))?;
        }
        tx.commit()
            .map_err(|err| format!("提交启动裁剪事务失败: {err}"))?;

        for item in &to_evict {
            let _ = item.delete_files(blobs);
        }
        if !to_evict.is_empty() {
            self.revision = self.revision.saturating_add(1);
            let _ = self
                .conn
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA shrink_memory;");
        }
        Ok(to_evict.len())
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn fts_enabled(&self) -> bool {
        self.fts_enabled
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn db_bytes(&self) -> u64 {
        sqlite_total_bytes(&self.db_path)
    }

    pub fn shrink_memory(&self) {
        let _ = self.conn.execute_batch("PRAGMA shrink_memory;");
    }

    fn tracked_storage_bytes(&self) -> Result<(u64, u64), String> {
        let (b, t): (i64, i64) = self
            .conn
            .query_row(
                "SELECT total_blob_bytes, total_thumb_bytes FROM storage_meta WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|err| format!("读取磁盘追踪账本失败: {err}"))?;
        Ok((b.max(0) as u64, t.max(0) as u64))
    }

    pub fn ingest(
        &mut self,
        snapshot: CaptureSnapshot,
        settings: &AppSettings,
        blobs: &BlobStore,
    ) -> Result<IngestOutcome, String> {
        let CaptureSnapshot {
            observed_at_ms,
            source,
            payload,
            ..
        } = snapshot;
        let prepared = match prepare_item(payload, settings) {
            Ok(item) => item,
            Err(reason) => return Ok(IngestOutcome::Rejected { reason }),
        };

        // Deduplicate before checking quota so re-copying an existing item refreshes recency
        // even when storage is full.
        type ExistingRow = (i64, Option<String>, i64, Option<String>, Option<String>);
        let existing: Option<ExistingRow> = self
            .conn
            .query_row(
                "SELECT id, thumb_blob, thumb_disk_bytes, source_name, source_bundle_id
                 FROM items WHERE content_hash = ?1",
                params![prepared.content_hash],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|err| format!("去重查询失败: {err}"))?;

        if let Some((
            id,
            existing_thumb,
            existing_thumb_bytes,
            existing_source_name,
            existing_bundle_id,
        )) = existing
        {
            let mut new_thumb_ref = existing_thumb.clone();
            let mut new_thumb_bytes = existing_thumb_bytes.max(0) as u64;
            let mut wrote_thumb: Option<String> = None;
            if existing_thumb.is_none() {
                if let Some(ref thumb_bytes) = prepared.thumb_bytes {
                    let rel = format!("{}.thumb.png", prepared.content_hash);
                    blobs.write_thumb(&rel, thumb_bytes)?;
                    new_thumb_ref = Some(rel.clone());
                    new_thumb_bytes = thumb_bytes.len() as u64;
                    wrote_thumb = Some(rel);
                }
            }

            let merged_source_name = existing_source_name
                .filter(|s| !s.trim().is_empty())
                .or_else(|| source.name.filter(|s| !s.trim().is_empty()));
            let merged_bundle_id = existing_bundle_id
                .filter(|s| !s.trim().is_empty())
                .or_else(|| source.bundle_id.filter(|s| !s.trim().is_empty()));

            if let Err(err) = self.conn.execute(
                "UPDATE items
                 SET last_used_at_ms = MAX(last_used_at_ms, ?1),
                     thumb_blob = ?2,
                     thumb_disk_bytes = ?3,
                     source_name = ?4,
                     source_bundle_id = ?5
                 WHERE id = ?6",
                params![
                    observed_at_ms,
                    new_thumb_ref,
                    i64_from_u64(new_thumb_bytes),
                    merged_source_name,
                    merged_bundle_id,
                    id
                ],
            ) {
                if let Some(rel) = wrote_thumb {
                    let _ = blobs.delete_thumb(&rel);
                }
                return Err(format!("更新重复条目时间失败: {err}"));
            }

            self.revision = self.revision.saturating_add(1);
            return Ok(IngestOutcome::Deduplicated { id });
        }

        // Write blobs first; if quota check rejects or DB insert fails, clean up all files written here.
        let mut written_blobs = Vec::new();
        let mut written_thumbs = Vec::new();
        type WrittenBlobRefs = (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let write_res = (|| -> Result<WrittenBlobRefs, String> {
            let text_ref = match prepared.text_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.txt", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            let rtf_ref = match prepared.rtf_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.rtf", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            let html_ref = match prepared.html_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.html", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            let image_ref = match prepared.image_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.png", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            let thumb_ref = match prepared.thumb_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.thumb.png", prepared.content_hash);
                    blobs.write_thumb(&rel, bytes)?;
                    written_thumbs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            Ok((text_ref, rtf_ref, html_ref, image_ref, thumb_ref))
        })();

        let (text_ref, rtf_ref, html_ref, image_ref, thumb_ref) = match write_res {
            Ok(refs) => refs,
            Err(err) => {
                cleanup_written_files(blobs, &written_blobs, &written_thumbs);
                return Err(err);
            }
        };

        // Drop large byte buffers immediately after writing them to disk so RAM stays flat.
        drop(prepared.text_bytes);
        drop(prepared.rtf_bytes);
        drop(prepared.html_bytes);
        drop(prepared.image_bytes);
        drop(prepared.thumb_bytes);

        // O(1) disk accounting from SQLite columns + new item bytes + sqlite file bytes (zero directory walk).
        let (tracked_blobs, tracked_thumbs) = self.tracked_storage_bytes()?;
        let current_disk_bytes = tracked_blobs
            .saturating_add(tracked_thumbs)
            .saturating_add(prepared.blob_disk_bytes)
            .saturating_add(prepared.thumb_disk_bytes)
            .saturating_add(self.db_bytes());
        let max_disk_bytes = settings.max_disk_bytes();

        let tx_result = (|| -> Result<IngestOutcome, String> {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| format!("开启写入事务失败: {err}"))?;

            let plan = plan_evictions(
                &tx,
                observed_at_ms,
                settings.max_items,
                settings.retention_days,
                max_disk_bytes,
                current_disk_bytes,
                true,
            )?;

            if plan.remaining_disk_bytes > max_disk_bytes {
                return Ok(IngestOutcome::Rejected {
                    reason: IngestRejectReason::QuotaBlockedByPinned,
                });
            }

            let evicted_count = plan.to_evict.len();
            for item in &plan.to_evict {
                tx.execute("DELETE FROM items WHERE id = ?1", params![item.id])
                    .map_err(|err| format!("淘汰旧条目 {} 失败: {err}", item.id))?;
            }

            tx.execute(
                "INSERT INTO items (
                    kind, content_hash, title, subtitle, plain_text,
                    text_blob, rtf_blob, html_blob, image_blob, thumb_blob, file_paths_json,
                    source_name, source_bundle_id, pinned, byte_size,
                    width, height, file_count, has_rich_format,
                    created_at_ms, last_used_at_ms,
                    blob_disk_bytes, thumb_disk_bytes
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, ?7, ?8, ?9, ?10, ?11,
                    ?12, ?13, 0, ?14,
                    ?15, ?16, ?17, ?18,
                    ?19, ?20,
                    ?21, ?22
                )",
                params![
                    prepared.kind.as_str(),
                    prepared.content_hash,
                    prepared.title,
                    prepared.subtitle,
                    prepared.plain_text,
                    text_ref,
                    rtf_ref,
                    html_ref,
                    image_ref,
                    thumb_ref,
                    prepared.file_paths_json,
                    source.name,
                    source.bundle_id,
                    i64_from_u64(prepared.byte_size),
                    prepared.width.map(i64::from),
                    prepared.height.map(i64::from),
                    prepared.file_count as i64,
                    if prepared.has_rich_format { 1i64 } else { 0i64 },
                    observed_at_ms,
                    observed_at_ms,
                    i64_from_u64(prepared.blob_disk_bytes),
                    i64_from_u64(prepared.thumb_disk_bytes),
                ],
            )
            .map_err(|err| format!("插入新条目失败: {err}"))?;

            let inserted_id = tx.last_insert_rowid();
            tx.commit()
                .map_err(|err| format!("提交写入事务失败: {err}"))?;

            for item in &plan.to_evict {
                let _ = item.delete_files(blobs);
            }

            Ok(IngestOutcome::Inserted {
                id: inserted_id,
                evicted: evicted_count,
            })
        })();

        match tx_result {
            Ok(IngestOutcome::Rejected { reason }) => {
                cleanup_written_files(blobs, &written_blobs, &written_thumbs);
                Ok(IngestOutcome::Rejected { reason })
            }
            Ok(outcome) => {
                self.revision = self.revision.saturating_add(1);
                if prepared.byte_size >= 512 * 1024 {
                    let _ = self.conn.execute_batch("PRAGMA shrink_memory;");
                }
                Ok(outcome)
            }
            Err(err) => {
                cleanup_written_files(blobs, &written_blobs, &written_thumbs);
                Err(err)
            }
        }
    }

    pub fn estimate_eviction_count(
        &self,
        max_items: usize,
        retention_days: u32,
        max_disk_mb: u64,
        now_ms: i64,
    ) -> Result<usize, String> {
        let max_disk_bytes = max_disk_mb.max(32).saturating_mul(1024 * 1024);
        let (tracked_blobs, tracked_thumbs) = self.tracked_storage_bytes()?;
        let current_disk_bytes = tracked_blobs
            .saturating_add(tracked_thumbs)
            .saturating_add(self.db_bytes());
        let plan = plan_evictions(
            &self.conn,
            now_ms,
            max_items.max(1),
            retention_days,
            max_disk_bytes,
            current_disk_bytes,
            false,
        )?;
        Ok(plan.to_evict.len())
    }

    pub fn query(&self, req: &QueryRequest) -> Result<QueryPage, String> {
        let mut clauses: Vec<String> = Vec::new();
        let mut sql_params: Vec<String> = Vec::new();

        match req.filter {
            FilterKind::All => {}
            FilterKind::Text => clauses.push("kind IN ('text', 'link')".to_string()),
            FilterKind::Image => clauses.push("kind = 'image'".to_string()),
            FilterKind::File => clauses.push("kind = 'file'".to_string()),
            FilterKind::Pinned => clauses.push("pinned = 1".to_string()),
        }

        let trimmed = req.text.trim();
        if !trimmed.is_empty() {
            let lower = trimmed.to_lowercase();
            let char_count = lower.chars().count();
            if self.fts_enabled && char_count >= 3 && !lower.contains('\0') {
                let fts_query = format!("\"{}\"", lower.replace('"', "\"\""));
                clauses.push(format!(
                    "id IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?{})",
                    sql_params.len() + 1
                ));
                sql_params.push(fts_query);
            } else {
                let idx = sql_params.len() + 1;
                clauses.push(format!(
                    "(COALESCE(plain_text, '') LIKE ?{idx} ESCAPE '\\'
                      OR title LIKE ?{idx} ESCAPE '\\'
                      OR subtitle LIKE ?{idx} ESCAPE '\\'
                      OR COALESCE(file_paths_json, '') LIKE ?{idx} ESCAPE '\\'
                      OR COALESCE(source_name, '') LIKE ?{idx} ESCAPE '\\')"
                ));
                sql_params.push(format!("%{}%", escape_like(&lower)));
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let count_sql = format!("SELECT COUNT(*) FROM items {where_sql}");
        let total_count: i64 = self
            .conn
            .query_row(
                &count_sql,
                rusqlite::params_from_iter(sql_params.iter()),
                |row| row.get(0),
            )
            .map_err(|err| format!("统计查询结果失败: {err}"))?;

        let limit_idx = sql_params.len() + 1;
        let offset_idx = sql_params.len() + 2;
        let select_sql = format!(
            "SELECT id, kind, title, subtitle, source_name, source_bundle_id,
                    pinned, byte_size, width, height, content_hash, thumb_blob,
                    created_at_ms, last_used_at_ms, has_rich_format, file_count
             FROM items
             {where_sql}
             ORDER BY last_used_at_ms DESC, id DESC
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let mut stmt = self
            .conn
            .prepare(&select_sql)
            .map_err(|err| format!("编译列表查询失败: {err}"))?;

        let mut all_params: Vec<rusqlite::types::Value> = sql_params
            .into_iter()
            .map(rusqlite::types::Value::Text)
            .collect();
        all_params.push(rusqlite::types::Value::Integer(req.limit.min(1000) as i64));
        all_params.push(rusqlite::types::Value::Integer(req.offset as i64));

        let rows = stmt
            .query_map(rusqlite::params_from_iter(all_params.iter()), map_summary)
            .map_err(|err| format!("执行列表查询失败: {err}"))?;

        let mut items = Vec::new();
        for row_res in rows {
            items.push(row_res.map_err(|err| format!("读取列表行失败: {err}"))?);
        }

        Ok(QueryPage {
            request_id: req.request_id,
            revision: self.revision,
            total_count: total_count.max(0) as usize,
            items,
        })
    }

    pub fn get_detail(&self, id: i64, blobs: &BlobStore) -> Result<Option<ItemDetail>, String> {
        self.get_detail_inner(id, blobs, true, None)
    }

    /// Lightweight preview query: skips reading potentially large RTF/HTML blobs and truncates
    /// multi-megabyte plain text so UI preview rendering never spikes RAM.
    pub fn get_detail_preview(
        &self,
        id: i64,
        blobs: &BlobStore,
    ) -> Result<Option<ItemDetail>, String> {
        const PREVIEW_TEXT_LIMIT_BYTES: usize = 64 * 1024;
        self.get_detail_inner(id, blobs, false, Some(PREVIEW_TEXT_LIMIT_BYTES))
    }

    fn get_detail_inner(
        &self,
        id: i64,
        blobs: &BlobStore,
        load_rich_blobs: bool,
        text_byte_limit: Option<usize>,
    ) -> Result<Option<ItemDetail>, String> {
        let row = self
            .conn
            .query_row(
                "SELECT id, kind, title, subtitle, source_name, source_bundle_id,
                        pinned, byte_size, width, height, content_hash, thumb_blob,
                        created_at_ms, last_used_at_ms, has_rich_format, file_count,
                        plain_text, text_blob, rtf_blob, html_blob, image_blob, file_paths_json
                 FROM items WHERE id = ?1",
                params![id],
                |r| {
                    let summary = map_summary(r)?;
                    let plain_text: Option<String> = r.get(16)?;
                    let text_blob: Option<String> = r.get(17)?;
                    let rtf_blob: Option<String> = r.get(18)?;
                    let html_blob: Option<String> = r.get(19)?;
                    let image_blob: Option<String> = r.get(20)?;
                    let file_paths_json: Option<String> = r.get(21)?;
                    Ok((
                        summary,
                        plain_text,
                        text_blob,
                        rtf_blob,
                        html_blob,
                        image_blob,
                        file_paths_json,
                    ))
                },
            )
            .optional()
            .map_err(|err| format!("读取条目 {id} 详情失败: {err}"))?;

        let Some((
            summary,
            mut plain_text,
            text_blob,
            rtf_blob,
            html_blob,
            image_blob,
            file_paths_json,
        )) = row
        else {
            return Ok(None);
        };

        let had_text_blob = text_blob.is_some();
        if let Some(ref rel) = text_blob {
            if text_byte_limit.is_none() {
                let raw = blobs.read_blob(rel)?;
                plain_text = Some(String::from_utf8_lossy(&raw).into_owned());
            }
        }

        if let (Some(limit), Some(ref mut text)) = (text_byte_limit, plain_text.as_mut()) {
            let mut truncated = had_text_blob;
            if text.len() > limit {
                let mut end = limit;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                truncated = true;
            }
            if truncated {
                text.push_str("\n…（预览已截断，完整内容将在复制/粘贴时还原）");
            }
        }

        let rtf_bytes = if load_rich_blobs {
            match rtf_blob {
                Some(ref rel) => Some(blobs.read_blob(rel)?),
                None => None,
            }
        } else {
            None
        };
        let html_bytes = if load_rich_blobs {
            match html_blob {
                Some(ref rel) => Some(blobs.read_blob(rel)?),
                None => None,
            }
        } else {
            None
        };
        let image_blob_path = match image_blob {
            Some(ref rel) => Some(blobs.blob_path(rel)?),
            None => None,
        };

        let file_paths: Vec<String> = match file_paths_json {
            Some(ref raw) => serde_json::from_str(raw)
                .map_err(|err| format!("解析文件路径列表失败 (id={id}): {err}"))?,
            None => Vec::new(),
        };
        let missing_files: Vec<String> = if load_rich_blobs {
            file_paths
                .iter()
                .filter(|p| !Path::new(p).exists())
                .cloned()
                .collect()
        } else {
            // Check at most first 32 file entries in preview so network/offline volumes don't stall UI.
            file_paths
                .iter()
                .take(32)
                .filter(|p| !Path::new(p).exists())
                .cloned()
                .collect()
        };

        Ok(Some(ItemDetail {
            summary,
            text: plain_text,
            rtf_bytes,
            html_bytes,
            image_blob_path,
            file_paths,
            missing_files,
        }))
    }

    pub fn touch_item(&mut self, id: i64, now_ms: i64) -> Result<bool, String> {
        let updated = self
            .conn
            .execute(
                "UPDATE items SET last_used_at_ms = ?1 WHERE id = ?2",
                params![now_ms, id],
            )
            .map_err(|err| format!("更新最近使用时间失败 (id={id}): {err}"))?;
        if updated > 0 {
            self.revision = self.revision.saturating_add(1);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn toggle_pin(&mut self, id: i64) -> Result<bool, String> {
        let updated = self
            .conn
            .execute(
                "UPDATE items SET pinned = CASE WHEN pinned = 0 THEN 1 ELSE 0 END WHERE id = ?1",
                params![id],
            )
            .map_err(|err| format!("切换置顶状态失败 (id={id}): {err}"))?;
        if updated == 0 {
            return Err(format!("条目不存在 (id={id})"));
        }
        let pinned: i64 = self
            .conn
            .query_row(
                "SELECT pinned FROM items WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|err| format!("读取置顶状态失败 (id={id}): {err}"))?;
        self.revision = self.revision.saturating_add(1);
        Ok(pinned != 0)
    }

    pub fn delete_item(&mut self, id: i64, blobs: &BlobStore) -> Result<bool, String> {
        let refs = self
            .conn
            .query_row(
                "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob, blob_disk_bytes, thumb_disk_bytes
                 FROM items WHERE id = ?1",
                params![id],
                map_blob_refs,
            )
            .optional()
            .map_err(|err| format!("查询待删条目 {id} 失败: {err}"))?;

        let Some(refs) = refs else {
            return Ok(false);
        };

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| format!("开启删除事务失败: {err}"))?;
        tx.execute("DELETE FROM items WHERE id = ?1", params![id])
            .map_err(|err| format!("删除条目 {id} 失败: {err}"))?;
        tx.commit()
            .map_err(|err| format!("提交删除事务失败: {err}"))?;

        let _ = refs.delete_files(blobs);
        self.revision = self.revision.saturating_add(1);
        Ok(true)
    }

    pub fn clear(
        &mut self,
        scope: ClearScope,
        now_ms: i64,
        blobs: &BlobStore,
    ) -> Result<usize, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| format!("开启清理事务失败: {err}"))?;

        let (select_sql, delete_sql, cutoff) = match scope {
            ClearScope::Last5Minutes => (
                "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob, blob_disk_bytes, thumb_disk_bytes
                 FROM items WHERE pinned = 0 AND last_used_at_ms >= ?1",
                "DELETE FROM items WHERE pinned = 0 AND last_used_at_ms >= ?1",
                Some(now_ms.saturating_sub(5 * MS_PER_MINUTE)),
            ),
            ClearScope::Last15Minutes => (
                "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob, blob_disk_bytes, thumb_disk_bytes
                 FROM items WHERE pinned = 0 AND last_used_at_ms >= ?1",
                "DELETE FROM items WHERE pinned = 0 AND last_used_at_ms >= ?1",
                Some(now_ms.saturating_sub(15 * MS_PER_MINUTE)),
            ),
            ClearScope::AllUnpinned => (
                "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob, blob_disk_bytes, thumb_disk_bytes
                 FROM items WHERE pinned = 0",
                "DELETE FROM items WHERE pinned = 0",
                None,
            ),
        };

        let refs = {
            let mut stmt = tx
                .prepare(select_sql)
                .map_err(|err| format!("准备清理查询失败: {err}"))?;
            let collected = match cutoff {
                Some(ts) => stmt
                    .query_map(params![ts], map_blob_refs)
                    .map_err(|err| format!("查询待清理条目失败: {err}"))?
                    .collect::<Result<Vec<_>, _>>(),
                None => stmt
                    .query_map([], map_blob_refs)
                    .map_err(|err| format!("查询待清理条目失败: {err}"))?
                    .collect::<Result<Vec<_>, _>>(),
            };
            collected.map_err(|err| format!("读取待清理条目失败: {err}"))?
        };

        let deleted = match cutoff {
            Some(ts) => tx.execute(delete_sql, params![ts]),
            None => tx.execute(delete_sql, []),
        }
        .map_err(|err| format!("执行清理删除失败: {err}"))?;

        tx.commit()
            .map_err(|err| format!("提交清理事务失败: {err}"))?;

        let mut failed_files = 0usize;
        for item in &refs {
            failed_files += item.delete_files(blobs);
        }

        if deleted > 0 {
            self.revision = self.revision.saturating_add(1);
            // Reclaim WAL & SQLite page cache memory promptly after bulk deletion.
            let _ = self
                .conn
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA shrink_memory;");
        }
        if failed_files > 0 {
            return Err(format!(
                "已清理 {deleted} 条记录，但有 {failed_files} 个附件文件未能删除"
            ));
        }
        Ok(deleted)
    }

    pub fn stats(&self) -> Result<StorageStats, String> {
        type StatsRow = (i64, i64, i64, i64, i64, i64, i64);
        let (total, pinned, images, texts, files, blobs_bytes, thumbs_bytes): StatsRow = self
            .conn
            .query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN pinned = 1 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN kind = 'image' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN kind IN ('text', 'link') THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN kind = 'file' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(blob_disk_bytes), 0),
                    COALESCE(SUM(thumb_disk_bytes), 0)
                 FROM items",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .map_err(|err| format!("统计数据库条目失败: {err}"))?;

        Ok(StorageStats {
            total_items: total.max(0) as usize,
            pinned_items: pinned.max(0) as usize,
            image_items: images.max(0) as usize,
            text_items: texts.max(0) as usize,
            file_items: files.max(0) as usize,
            blobs_bytes: blobs_bytes.max(0) as u64,
            thumbs_bytes: thumbs_bytes.max(0) as u64,
            db_bytes: self.db_bytes(),
        })
    }

    pub fn gc_orphans(&self, blobs: &BlobStore) -> Result<usize, String> {
        let mut keep_blobs = HashSet::new();
        let mut keep_thumbs = HashSet::new();

        let mut stmt = self
            .conn
            .prepare("SELECT text_blob, rtf_blob, html_blob, image_blob, thumb_blob FROM items")
            .map_err(|err| format!("准备孤立文件扫描查询失败: {err}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(|err| format!("执行孤立文件扫描失败: {err}"))?;

        for row_res in rows {
            let (text, rtf, html, image, thumb) =
                row_res.map_err(|err| format!("读取 Blob 引用失败: {err}"))?;
            if let Some(name) = text {
                keep_blobs.insert(name);
            }
            if let Some(name) = rtf {
                keep_blobs.insert(name);
            }
            if let Some(name) = html {
                keep_blobs.insert(name);
            }
            if let Some(name) = image {
                keep_blobs.insert(name);
            }
            if let Some(name) = thumb {
                keep_thumbs.insert(name);
            }
        }

        blobs.gc_orphans(&keep_blobs, &keep_thumbs)
    }

    pub fn purge_thumbs_and_clear_refs(&mut self, blobs: &BlobStore) -> Result<u64, String> {
        // Delete thumbnail files first so failure leaves DB references consistent; clear refs after.
        let freed = blobs.purge_thumbs()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| format!("开启清空缩略图事务失败: {err}"))?;
        let updated = tx
            .execute(
                "UPDATE items SET thumb_blob = NULL, thumb_disk_bytes = 0 WHERE thumb_blob IS NOT NULL OR thumb_disk_bytes != 0",
                [],
            )
            .map_err(|err| format!("清除缩略图引用失败: {err}"))?;
        tx.commit()
            .map_err(|err| format!("提交清空缩略图事务失败: {err}"))?;

        if updated > 0 || freed > 0 {
            self.revision = self.revision.saturating_add(1);
        }
        Ok(freed)
    }

    pub fn update_thumb(
        &mut self,
        id: i64,
        thumb_png: &[u8],
        blobs: &BlobStore,
    ) -> Result<String, String> {
        let (content_hash, existing_thumb): (String, Option<String>) = self
            .conn
            .query_row(
                "SELECT content_hash, thumb_blob FROM items WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| format!("查询条目 {id} 哈希失败: {err}"))?
            .ok_or_else(|| format!("条目不存在 (id={id})"))?;

        let rel = format!("{content_hash}.thumb.png");
        blobs.write_thumb(&rel, thumb_png)?;
        if let Err(err) = self.conn.execute(
            "UPDATE items SET thumb_blob = ?1, thumb_disk_bytes = ?2 WHERE id = ?3",
            params![rel, i64_from_u64(thumb_png.len() as u64), id],
        ) {
            if existing_thumb.is_none() {
                let _ = blobs.delete_thumb(&rel);
            }
            return Err(format!("更新缩略图引用失败 (id={id}): {err}"));
        }
        self.revision = self.revision.saturating_add(1);
        Ok(rel)
    }

    /// Sets `pinned` explicitly (idempotent) for sync reconciliation without triggering local capture.
    pub fn set_pinned_exact(&mut self, id: i64, pinned: bool) -> Result<bool, String> {
        let val = if pinned { 1i64 } else { 0i64 };
        let updated = self
            .conn
            .execute(
                "UPDATE items SET pinned = ?1 WHERE id = ?2 AND pinned != ?1",
                params![val, id],
            )
            .map_err(|err| format!("更新置顶状态失败 (id={id}): {err}"))?;
        if updated > 0 {
            self.revision = self.revision.saturating_add(1);
            return Ok(true);
        }
        Ok(false)
    }

    /// Lists all locally pinned text/link items with their full lossless UTF-8 body.
    /// Only invoked when the user explicitly opts in to uploading existing pinned items.
    pub fn list_pinned_text_items(
        &self,
        blobs: &BlobStore,
    ) -> Result<Vec<PinnedTextRecord>, String> {
        type RawRow = (
            i64,
            String,
            String,
            Option<String>,
            Option<String>,
            i64,
            i64,
        );
        let rows: Vec<RawRow> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, kind, content_hash, plain_text, text_blob, created_at_ms, last_used_at_ms
                     FROM items
                     WHERE pinned = 1 AND kind IN ('text', 'link')
                     ORDER BY created_at_ms ASC, id ASC",
                )
                .map_err(|err| format!("查询置顶文本失败: {err}"))?;
            let collected = stmt
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                })
                .map_err(|err| format!("读取置顶文本失败: {err}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| format!("解析置顶文本失败: {err}"))?;
            collected
        };

        let mut out = Vec::with_capacity(rows.len());
        for (id, kind_raw, content_hash, plain_text, text_blob, created_at_ms, last_used_at_ms) in
            rows
        {
            let kind = match ItemKind::parse(&kind_raw) {
                k @ (ItemKind::Text | ItemKind::Link) => k,
                _ => continue,
            };
            let full_text = if let Some(ref rel) = text_blob {
                let raw = blobs.read_blob(rel)?;
                String::from_utf8_lossy(&raw).into_owned()
            } else {
                plain_text.unwrap_or_default()
            };
            if !full_text.is_empty() {
                out.push(PinnedTextRecord {
                    id,
                    kind,
                    content_hash,
                    plain_text: full_text,
                    created_at_ms,
                    last_used_at_ms,
                });
            }
        }
        Ok(out)
    }

    /// Lists up to `limit` most recent unpinned text/link items whose byte size is within `max_bytes`.
    pub fn list_recent_text_items(
        &self,
        limit: usize,
        max_bytes: usize,
        blobs: &BlobStore,
    ) -> Result<Vec<PinnedTextRecord>, String> {
        if limit == 0 || max_bytes == 0 {
            return Ok(Vec::new());
        }
        type RawRow = (
            i64,
            String,
            String,
            Option<String>,
            Option<String>,
            i64,
            i64,
        );
        let rows: Vec<RawRow> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, kind, content_hash, plain_text, text_blob, created_at_ms, last_used_at_ms
                     FROM items
                     WHERE pinned = 0
                       AND kind IN ('text', 'link')
                       AND byte_size > 0
                       AND byte_size <= ?1
                     ORDER BY last_used_at_ms DESC, id DESC
                     LIMIT ?2",
                )
                .map_err(|err| format!("查询最近文本历史失败: {err}"))?;
            let collected = stmt
                .query_map(params![max_bytes as i64, limit as i64], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                })
                .map_err(|err| format!("读取最近文本历史失败: {err}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| format!("解析最近文本历史失败: {err}"))?;
            collected
        };

        let mut out = Vec::with_capacity(rows.len());
        for (id, kind_raw, content_hash, plain_text, text_blob, created_at_ms, last_used_at_ms) in
            rows.into_iter().rev()
        {
            let kind = match ItemKind::parse(&kind_raw) {
                k @ (ItemKind::Text | ItemKind::Link) => k,
                _ => continue,
            };
            let full_text = if let Some(ref rel) = text_blob {
                let raw = blobs.read_blob(rel)?;
                String::from_utf8_lossy(&raw).into_owned()
            } else {
                plain_text.unwrap_or_default()
            };
            if !full_text.is_empty() && full_text.len() <= max_bytes {
                out.push(PinnedTextRecord {
                    id,
                    kind,
                    content_hash,
                    plain_text: full_text,
                    created_at_ms,
                    last_used_at_ms,
                });
            }
        }
        Ok(out)
    }

    /// Lists up to `limit` most recent image items (metadata only, zero PNG reads) within `max_bytes`.
    pub fn list_recent_image_items(
        &self,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<ImageSyncRecord>, String> {
        if limit == 0 || max_bytes == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, content_hash, COALESCE(width, 0), COALESCE(height, 0), pinned, byte_size, created_at_ms, last_used_at_ms
                 FROM items
                 WHERE kind = 'image'
                   AND image_blob IS NOT NULL
                   AND byte_size > 0
                   AND byte_size <= ?1
                 ORDER BY last_used_at_ms DESC, id DESC
                 LIMIT ?2",
            )
            .map_err(|err| format!("查询最近图片历史失败: {err}"))?;
        let mut rows = stmt
            .query_map(params![max_bytes as i64, limit as i64], |row| {
                Ok(ImageSyncRecord {
                    id: row.get(0)?,
                    content_hash: row.get(1)?,
                    width: row.get::<_, i64>(2)?.max(0) as u32,
                    height: row.get::<_, i64>(3)?.max(0) as u32,
                    pinned: row.get::<_, i64>(4)? != 0,
                    byte_size: row.get::<_, i64>(5)?.max(0) as usize,
                    created_at_ms: row.get(6)?,
                    last_used_at_ms: row.get(7)?,
                })
            })
            .map_err(|err| format!("读取最近图片历史失败: {err}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| format!("解析最近图片历史失败: {err}"))?;
        rows.reverse();
        Ok(rows)
    }

    /// Returns the highest local `items.id` currently stored (0 if empty).
    pub fn max_item_id(&self) -> Result<i64, String> {
        self.conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM items", [], |r| r.get(0))
            .map_err(|err| format!("查询最大条目 ID 失败: {err}"))
    }

    /// Reads PNG bytes for one image item on demand (used when materializing an image sync segment).
    pub fn read_image_bytes(
        &self,
        id: i64,
        blobs: &BlobStore,
    ) -> Result<Option<(ImageSyncRecord, Vec<u8>)>, String> {
        type RawImg = (i64, String, Option<String>, i64, i64, i64, i64, i64, i64);
        let row: Option<RawImg> = self
            .conn
            .query_row(
                "SELECT id, content_hash, image_blob, COALESCE(width, 0), COALESCE(height, 0), pinned, byte_size, created_at_ms, last_used_at_ms
                 FROM items
                 WHERE id = ?1 AND kind = 'image'",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                },
            )
            .optional()
            .map_err(|err| format!("查询图片记录 {id} 失败: {err}"))?;

        let Some((
            id,
            content_hash,
            Some(rel),
            width,
            height,
            pinned,
            byte_size,
            created_at_ms,
            last_used_at_ms,
        )) = row
        else {
            return Ok(None);
        };
        let bytes = blobs.read_blob(&rel)?;
        let rec = ImageSyncRecord {
            id,
            content_hash,
            width: width.max(0) as u32,
            height: height.max(0) as u32,
            pinned: pinned != 0,
            byte_size: bytes.len().max(byte_size.max(0) as usize),
            created_at_ms,
            last_used_at_ms,
        };
        Ok(Some((rec, bytes)))
    }
}

/// Result of applying a synced remote pinned text/link into the local database.
#[derive(Debug, Clone)]
pub struct RemotePinApplyResult {
    pub local_id: i64,
    pub content_hash: String,
    /// `true` when an already-existing local row (possibly with richer RTF/HTML/source) was
    /// pinned and reused; `false` when a brand-new row was inserted exclusively from remote sync.
    pub reused_existing: bool,
}

/// Applies a remote synced pinned text/link into the local database without touching
/// the system clipboard. If a local item already has the exact same full plain text
/// (even with richer local RTF/HTML or source app metadata), pins and reuses it intact.
/// Enforces local `settings.max_disk_bytes()` before inserting new items.
impl ClipboardDb {
    pub fn apply_remote_pinned_text(
        &mut self,
        plain_text: &str,
        created_at_ms: i64,
        settings: &AppSettings,
        blobs: &BlobStore,
    ) -> Result<RemotePinApplyResult, String> {
        self.apply_remote_text(plain_text, created_at_ms, true, settings, blobs)
    }

    pub fn apply_remote_text(
        &mut self,
        plain_text: &str,
        created_at_ms: i64,
        pinned: bool,
        settings: &AppSettings,
        blobs: &BlobStore,
    ) -> Result<RemotePinApplyResult, String> {
        let prepared = prepare_item(
            CapturePayload::Text {
                plain: plain_text.to_string(),
                rtf: None,
                html: None,
            },
            settings,
        )
        .map_err(|reason| format!("远端同步记录超出本地限制: {}", reason.message_zh()))?;

        // 1. Exact content_hash match (fast path for pure text/link items).
        if let Some((id, hash)) = self
            .conn
            .query_row(
                "SELECT id, content_hash FROM items WHERE content_hash = ?1",
                params![prepared.content_hash],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|err| format!("远端合并哈希查询失败: {err}"))?
        {
            if pinned {
                let updated = self
                    .conn
                    .execute(
                        "UPDATE items SET pinned = 1 WHERE id = ?1 AND pinned = 0",
                        params![id],
                    )
                    .map_err(|err| format!("远端合并置顶已有记录失败: {err}"))?;
                if updated > 0 {
                    self.revision = self.revision.saturating_add(1);
                }
            }
            return Ok(RemotePinApplyResult {
                local_id: id,
                content_hash: hash,
                reused_existing: true,
            });
        }

        // 2. Plain-text equality match against local rich-text/sourced items so we preserve
        // local RTF/HTML and source metadata instead of duplicating or overwriting them.
        if let Some(ref inline_prefix) = prepared.plain_text {
            type CandRow = (i64, String, Option<String>, Option<String>);
            let cands: Vec<CandRow> = {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, content_hash, plain_text, text_blob
                         FROM items
                         WHERE kind IN ('text', 'link') AND plain_text = ?1
                         ORDER BY pinned DESC, last_used_at_ms DESC
                         LIMIT 32",
                    )
                    .map_err(|err| format!("远端合并正文查重失败: {err}"))?;
                let collected = stmt
                    .query_map(params![inline_prefix], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .map_err(|err| format!("读取远端查重候选失败: {err}"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|err| format!("解析远端查重候选失败: {err}"))?;
                collected
            };
            for (id, hash, stored_plain, stored_blob) in cands {
                let matches_full = if let Some(ref rel) = stored_blob {
                    blobs
                        .read_blob(rel)
                        .ok()
                        .is_some_and(|raw| raw.as_slice() == plain_text.as_bytes())
                } else {
                    stored_plain.as_deref() == Some(plain_text)
                };
                if matches_full {
                    if pinned {
                        let updated = self
                            .conn
                            .execute(
                                "UPDATE items SET pinned = 1 WHERE id = ?1 AND pinned = 0",
                                params![id],
                            )
                            .map_err(|err| format!("远端合并置顶富文本记录失败: {err}"))?;
                        if updated > 0 {
                            self.revision = self.revision.saturating_add(1);
                        }
                    }
                    return Ok(RemotePinApplyResult {
                        local_id: id,
                        content_hash: hash,
                        reused_existing: true,
                    });
                }
            }
        }

        // 3. Enforce local disk quota before inserting a new remote item.
        let (tracked_blobs, tracked_thumbs) = self.tracked_storage_bytes()?;
        let projected_disk = tracked_blobs
            .saturating_add(tracked_thumbs)
            .saturating_add(prepared.blob_disk_bytes)
            .saturating_add(self.db_bytes());
        let max_disk_bytes = settings.max_disk_bytes();
        if projected_disk > max_disk_bytes {
            return Err("本地磁盘空间配额已满，远端同步记录暂待处理".to_string());
        }

        // 4. Insert fresh synced item (no source metadata).
        let text_ref = match prepared.text_bytes {
            Some(ref bytes) => {
                let rel = format!("{}.txt", prepared.content_hash);
                blobs.write_blob(&rel, bytes)?;
                Some(rel)
            }
            None => None,
        };

        let pinned_i64 = if pinned { 1i64 } else { 0i64 };
        let tx_res: Result<i64, String> = (|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| format!("开启远端写入事务失败: {err}"))?;
            tx.execute(
                "INSERT INTO items (
                    kind, content_hash, title, subtitle, plain_text,
                    text_blob, rtf_blob, html_blob, image_blob, thumb_blob, file_paths_json,
                    source_name, source_bundle_id, pinned, byte_size,
                    width, height, file_count, has_rich_format,
                    created_at_ms, last_used_at_ms,
                    blob_disk_bytes, thumb_disk_bytes
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, NULL, NULL, NULL, NULL, NULL,
                    NULL, NULL, ?7, ?8,
                    NULL, NULL, 0, 0,
                    ?9, ?9,
                    ?10, 0
                )",
                params![
                    prepared.kind.as_str(),
                    prepared.content_hash,
                    prepared.title,
                    prepared.subtitle,
                    prepared.plain_text,
                    text_ref,
                    pinned_i64,
                    i64_from_u64(prepared.byte_size),
                    created_at_ms,
                    i64_from_u64(prepared.blob_disk_bytes),
                ],
            )
            .map_err(|err| format!("插入远端同步记录失败: {err}"))?;
            let id = tx.last_insert_rowid();
            tx.commit()
                .map_err(|err| format!("提交远端写入事务失败: {err}"))?;
            Ok(id)
        })();

        match tx_res {
            Ok(id) => {
                self.revision = self.revision.saturating_add(1);
                Ok(RemotePinApplyResult {
                    local_id: id,
                    content_hash: prepared.content_hash,
                    reused_existing: false,
                })
            }
            Err(err) => {
                if let Some(ref rel) = text_ref {
                    let _ = blobs.delete_blob(rel);
                }
                Err(err)
            }
        }
    }

    pub fn apply_remote_image(
        &mut self,
        payload: RemoteImagePayload,
        settings: &AppSettings,
        blobs: &BlobStore,
    ) -> Result<RemotePinApplyResult, String> {
        let RemoteImagePayload {
            png_bytes,
            width,
            height,
            created_at_ms,
            pinned,
        } = payload;
        let prepared = prepare_item(
            CapturePayload::Image {
                png: png_bytes,
                thumb_png: None,
                width,
                height,
            },
            settings,
        )
        .map_err(|reason| format!("远端同步图片超出本地限制: {}", reason.message_zh()))?;

        if let Some((id, hash)) = self
            .conn
            .query_row(
                "SELECT id, content_hash FROM items WHERE content_hash = ?1",
                params![prepared.content_hash],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|err| format!("远端图片查重失败: {err}"))?
        {
            if pinned {
                let updated = self
                    .conn
                    .execute(
                        "UPDATE items SET pinned = 1 WHERE id = ?1 AND pinned = 0",
                        params![id],
                    )
                    .map_err(|err| format!("远端图片更新置顶失败: {err}"))?;
                if updated > 0 {
                    self.revision = self.revision.saturating_add(1);
                }
            }
            return Ok(RemotePinApplyResult {
                local_id: id,
                content_hash: hash,
                reused_existing: true,
            });
        }

        let (tracked_blobs, tracked_thumbs) = self.tracked_storage_bytes()?;
        let projected_disk = tracked_blobs
            .saturating_add(tracked_thumbs)
            .saturating_add(prepared.blob_disk_bytes)
            .saturating_add(self.db_bytes());
        if projected_disk > settings.max_disk_bytes() {
            return Err("本地磁盘空间配额已满，远端图片暂待处理".to_string());
        }

        let image_ref = match prepared.image_bytes {
            Some(ref bytes) => {
                let rel = format!("{}.png", prepared.content_hash);
                blobs.write_blob(&rel, bytes)?;
                Some(rel)
            }
            None => return Err("远端图片内容为空".to_string()),
        };

        let pinned_i64 = if pinned { 1i64 } else { 0i64 };
        let tx_res: Result<i64, String> = (|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| format!("开启远端图片写入事务失败: {err}"))?;
            tx.execute(
                "INSERT INTO items (
                    kind, content_hash, title, subtitle, plain_text,
                    text_blob, rtf_blob, html_blob, image_blob, thumb_blob, file_paths_json,
                    source_name, source_bundle_id, pinned, byte_size,
                    width, height, file_count, has_rich_format,
                    created_at_ms, last_used_at_ms,
                    blob_disk_bytes, thumb_disk_bytes
                ) VALUES (
                    'image', ?1, ?2, ?3, NULL,
                    NULL, NULL, NULL, ?4, NULL, NULL,
                    NULL, NULL, ?5, ?6,
                    ?7, ?8, 0, 0,
                    ?9, ?9,
                    ?10, 0
                )",
                params![
                    prepared.content_hash,
                    prepared.title,
                    prepared.subtitle,
                    image_ref,
                    pinned_i64,
                    i64_from_u64(prepared.byte_size),
                    prepared.width.map(|v| v as i64),
                    prepared.height.map(|v| v as i64),
                    created_at_ms,
                    i64_from_u64(prepared.blob_disk_bytes),
                ],
            )
            .map_err(|err| format!("插入远端图片失败: {err}"))?;
            let id = tx.last_insert_rowid();
            tx.commit()
                .map_err(|err| format!("提交远端图片事务失败: {err}"))?;
            Ok(id)
        })();

        match tx_res {
            Ok(id) => {
                self.revision = self.revision.saturating_add(1);
                Ok(RemotePinApplyResult {
                    local_id: id,
                    content_hash: prepared.content_hash,
                    reused_existing: false,
                })
            }
            Err(err) => {
                if let Some(ref rel) = image_ref {
                    let _ = blobs.delete_blob(rel);
                }
                Err(err)
            }
        }
    }

    pub fn list_all_item_ids(&self) -> Result<Vec<i64>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM items ORDER BY created_at_ms ASC, id ASC")
            .map_err(|err| format!("查询导出条目列表失败: {err}"))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .map_err(|err| format!("执行导出条目查询失败: {err}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| format!("读取导出条目 ID 失败: {err}"))?;
        Ok(rows)
    }

    pub fn has_content_hash(&self, content_hash: &str) -> Result<bool, String> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM items WHERE content_hash = ?1",
                params![content_hash],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| format!("查重失败: {err}"))?;
        Ok(found.is_some())
    }

    pub fn preview_import_hash(
        &self,
        payload: CapturePayload,
        settings: &AppSettings,
    ) -> Result<(ItemKind, String), IngestRejectReason> {
        let mut import_settings = settings.clone();
        import_settings.save_text = true;
        import_settings.save_images = true;
        import_settings.save_files = true;
        let prepared = prepare_item(payload, &import_settings)?;
        Ok((prepared.kind, prepared.content_hash))
    }

    pub fn import_record(
        &mut self,
        input: ImportRecordInput,
        settings: &AppSettings,
        blobs: &BlobStore,
    ) -> Result<ImportItemOutcome, String> {
        let mut import_settings = settings.clone();
        import_settings.save_text = true;
        import_settings.save_images = true;
        import_settings.save_files = true;

        let prepared = match prepare_item(input.payload, &import_settings) {
            Ok(item) => item,
            Err(_) => return Ok(ImportItemOutcome::Skipped),
        };

        let existing: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT id, pinned FROM items WHERE content_hash = ?1",
                params![prepared.content_hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| format!("导入查重失败: {err}"))?;

        if let Some((id, existing_pinned)) = existing {
            if input.favorite && existing_pinned == 0 {
                let updated = self
                    .conn
                    .execute("UPDATE items SET pinned = 1 WHERE id = ?1", params![id])
                    .map_err(|err| format!("导入更新收藏状态失败: {err}"))?;
                if updated > 0 {
                    self.revision = self.revision.saturating_add(1);
                }
            }
            return Ok(ImportItemOutcome::Duplicate);
        }

        let (tracked_blobs, tracked_thumbs) = self.tracked_storage_bytes()?;
        let projected_disk = tracked_blobs
            .saturating_add(tracked_thumbs)
            .saturating_add(prepared.blob_disk_bytes)
            .saturating_add(self.db_bytes());
        if projected_disk > settings.max_disk_bytes() {
            return Ok(ImportItemOutcome::Skipped);
        }

        let mut written_blobs = Vec::new();
        type WrittenRefs = (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let write_res = (|| -> Result<WrittenRefs, String> {
            let text_ref = match prepared.text_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.txt", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            let rtf_ref = match prepared.rtf_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.rtf", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            let html_ref = match prepared.html_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.html", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            let image_ref = match prepared.image_bytes {
                Some(ref bytes) => {
                    let rel = format!("{}.png", prepared.content_hash);
                    blobs.write_blob(&rel, bytes)?;
                    written_blobs.push(rel.clone());
                    Some(rel)
                }
                None => None,
            };
            Ok((text_ref, rtf_ref, html_ref, image_ref))
        })();

        let (text_ref, rtf_ref, html_ref, image_ref) = match write_res {
            Ok(refs) => refs,
            Err(err) => {
                cleanup_written_files(blobs, &written_blobs, &[]);
                return Err(err);
            }
        };

        let pinned_i64 = if input.favorite { 1i64 } else { 0i64 };
        let tx_res: Result<(), String> = (|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| format!("开启导入事务失败: {err}"))?;
            tx.execute(
                "INSERT INTO items (
                    kind, content_hash, title, subtitle, plain_text,
                    text_blob, rtf_blob, html_blob, image_blob, thumb_blob, file_paths_json,
                    source_name, source_bundle_id, pinned, byte_size,
                    width, height, file_count, has_rich_format,
                    created_at_ms, last_used_at_ms,
                    blob_disk_bytes, thumb_disk_bytes
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, ?7, ?8, ?9, NULL, ?10,
                    ?11, NULL, ?12, ?13,
                    ?14, ?15, ?16, ?17,
                    ?18, ?19,
                    ?20, 0
                )",
                params![
                    prepared.kind.as_str(),
                    prepared.content_hash,
                    prepared.title,
                    prepared.subtitle,
                    prepared.plain_text,
                    text_ref,
                    rtf_ref,
                    html_ref,
                    image_ref,
                    prepared.file_paths_json,
                    input.source_name,
                    pinned_i64,
                    i64_from_u64(prepared.byte_size),
                    prepared.width.map(i64::from),
                    prepared.height.map(i64::from),
                    prepared.file_count as i64,
                    i64::from(prepared.has_rich_format),
                    input.created_at_ms,
                    input.last_used_at_ms,
                    i64_from_u64(prepared.blob_disk_bytes),
                ],
            )
            .map_err(|err| format!("插入导入条目失败: {err}"))?;
            tx.commit()
                .map_err(|err| format!("提交导入事务失败: {err}"))?;
            Ok(())
        })();

        match tx_res {
            Ok(()) => {
                self.revision = self.revision.saturating_add(1);
                Ok(ImportItemOutcome::Inserted)
            }
            Err(err) => {
                cleanup_written_files(blobs, &written_blobs, &[]);
                Err(err)
            }
        }
    }
}

pub struct ImportRecordInput {
    pub payload: CapturePayload,
    pub favorite: bool,
    pub source_name: Option<String>,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportItemOutcome {
    Inserted,
    Duplicate,
    Skipped,
}

/// Lightweight projection of a locally pinned or recent text/link item for sync.
#[derive(Debug, Clone)]
pub struct PinnedTextRecord {
    pub id: i64,
    pub kind: ItemKind,
    pub content_hash: String,
    pub plain_text: String,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
}

/// Lightweight metadata projection of a local image item eligible for sync.
#[derive(Debug, Clone)]
pub struct ImageSyncRecord {
    pub id: i64,
    pub content_hash: String,
    pub width: u32,
    pub height: u32,
    pub pinned: bool,
    pub byte_size: usize,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
}

/// Payload for inserting or deduplicating a remote synced PNG image.
#[derive(Debug, Clone)]
pub struct RemoteImagePayload {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub created_at_ms: i64,
    pub pinned: bool,
}

struct EvictionPlan {
    to_evict: Vec<BlobRefs>,
    remaining_disk_bytes: u64,
}

fn map_blob_refs(row: &Row<'_>) -> rusqlite::Result<BlobRefs> {
    Ok(BlobRefs {
        id: row.get(0)?,
        text_blob: row.get(1)?,
        rtf_blob: row.get(2)?,
        html_blob: row.get(3)?,
        image_blob: row.get(4)?,
        thumb_blob: row.get(5)?,
        blob_disk_bytes: row.get::<_, i64>(6)?.max(0) as u64,
        thumb_disk_bytes: row.get::<_, i64>(7)?.max(0) as u64,
    })
}

fn plan_evictions(
    conn: &Connection,
    now_ms: i64,
    max_items: usize,
    retention_days: u32,
    max_disk_bytes: u64,
    current_disk_bytes: u64,
    adding_one_item: bool,
) -> Result<EvictionPlan, String> {
    let expiry_cutoff = now_ms.saturating_sub(i64::from(retention_days).saturating_mul(MS_PER_DAY));
    let unpinned_count = read_unpinned_count(conn)?;
    let min_ts: Option<i64> = if unpinned_count == 0 {
        None
    } else {
        conn.query_row(
            "SELECT last_used_at_ms FROM items WHERE pinned = 0 ORDER BY last_used_at_ms ASC, id ASC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| format!("检查最早非置顶时间失败: {err}"))?
    };

    let mut projected_unpinned = unpinned_count.saturating_add(usize::from(adding_one_item));
    let mut remaining_disk_bytes = current_disk_bytes;
    let has_expired = min_ts.is_some_and(|ts| ts < expiry_cutoff);

    // O(1) fast path: when count, expiry, and disk are all within quota, avoid scanning rows.
    if unpinned_count == 0
        || (!has_expired
            && projected_unpinned <= max_items
            && remaining_disk_bytes <= max_disk_bytes)
    {
        return Ok(EvictionPlan {
            to_evict: Vec::new(),
            remaining_disk_bytes,
        });
    }

    // Stream oldest unpinned rows in bounded keyset batches using `idx_items_unpinned_evict`
    // (O(K) indexed scan instead of O(N^2) OFFSET pagination).
    const BATCH_SIZE: i64 = 512;
    let mut to_evict = Vec::new();
    let mut cursor: Option<(i64, i64)> = None;

    let mut first_stmt = conn
        .prepare(
            "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob,
                    blob_disk_bytes, thumb_disk_bytes, last_used_at_ms
             FROM items
             WHERE pinned = 0
             ORDER BY last_used_at_ms ASC, id ASC
             LIMIT ?1",
        )
        .map_err(|err| format!("准备首页淘汰查询失败: {err}"))?;

    let mut next_stmt = conn
        .prepare(
            "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob,
                    blob_disk_bytes, thumb_disk_bytes, last_used_at_ms
             FROM items
             WHERE pinned = 0
               AND (last_used_at_ms > ?1 OR (last_used_at_ms = ?1 AND id > ?2))
             ORDER BY last_used_at_ms ASC, id ASC
             LIMIT ?3",
        )
        .map_err(|err| format!("准备游标淘汰查询失败: {err}"))?;

    loop {
        let batch: Vec<(BlobRefs, i64)> = match cursor {
            None => first_stmt
                .query_map(params![BATCH_SIZE], |row| {
                    Ok((map_blob_refs(row)?, row.get::<_, i64>(8)?))
                })
                .map_err(|err| format!("执行首页淘汰查询失败: {err}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| format!("读取首页淘汰批次失败: {err}"))?,
            Some((last_ts, last_id)) => next_stmt
                .query_map(params![last_ts, last_id, BATCH_SIZE], |row| {
                    Ok((map_blob_refs(row)?, row.get::<_, i64>(8)?))
                })
                .map_err(|err| format!("执行游标淘汰查询失败: {err}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| format!("读取游标淘汰批次失败: {err}"))?,
        };

        if batch.is_empty() {
            break;
        }
        let batch_len = batch.len() as i64;
        if let Some((last_refs, last_ts)) = batch.last() {
            cursor = Some((*last_ts, last_refs.id));
        }

        let mut stopped_early = false;
        for (refs, last_used_at_ms) in batch {
            let need_more = last_used_at_ms < expiry_cutoff
                || projected_unpinned > max_items
                || remaining_disk_bytes > max_disk_bytes;
            if !need_more {
                stopped_early = true;
                break;
            }
            remaining_disk_bytes = remaining_disk_bytes.saturating_sub(refs.disk_bytes());
            projected_unpinned = projected_unpinned.saturating_sub(1);
            to_evict.push(refs);
        }

        if stopped_early || batch_len < BATCH_SIZE {
            break;
        }
    }

    Ok(EvictionPlan {
        to_evict,
        remaining_disk_bytes,
    })
}

fn prepare_item(
    payload: CapturePayload,
    settings: &AppSettings,
) -> Result<PreparedItem, IngestRejectReason> {
    match payload {
        CapturePayload::Text { plain, rtf, html } => {
            if !settings.save_text {
                return Err(IngestRejectReason::DisabledBySettings);
            }
            let rtf_len = rtf.as_ref().map_or(0, Vec::len);
            let html_len = html.as_ref().map_or(0, Vec::len);
            let byte_size = (plain.len() as u64)
                .saturating_add(rtf_len as u64)
                .saturating_add(html_len as u64);
            if byte_size > settings.max_item_bytes() {
                return Err(IngestRejectReason::TooLarge);
            }

            let rtf_hash = rtf.as_deref().map(sha256_hex).unwrap_or_default();
            let html_hash = html.as_deref().map(sha256_hex).unwrap_or_default();
            let mut hasher = Sha256::new();
            hasher.update(b"text\0");
            hasher.update(plain.as_bytes());
            hasher.update(b"\0");
            hasher.update(rtf_hash.as_bytes());
            hasher.update(b"\0");
            hasher.update(html_hash.as_bytes());
            let content_hash = hex_lower(&hasher.finalize());

            let kind = if looks_like_url(&plain) {
                ItemKind::Link
            } else {
                ItemKind::Text
            };
            let (title, subtitle) = summarize_text(&plain, SUMMARY_MAX_CHARS);
            let has_rich_format = rtf.is_some() || html.is_some();

            let (plain_inline, text_bytes, text_blob_bytes) = if plain.len() > INLINE_TEXT_MAX_BYTES
            {
                let prefix = truncate_utf8_chars(&plain, FTS_TEXT_MAX_CHARS).to_string();
                let raw = plain.into_bytes();
                let len = raw.len() as u64;
                (Some(prefix), Some(raw), len)
            } else {
                (Some(plain), None, 0)
            };

            Ok(PreparedItem {
                kind,
                content_hash,
                title,
                subtitle,
                plain_text: plain_inline,
                text_bytes,
                rtf_bytes: rtf,
                html_bytes: html,
                image_bytes: None,
                thumb_bytes: None,
                file_paths_json: None,
                byte_size,
                blob_disk_bytes: text_blob_bytes
                    .saturating_add(rtf_len as u64)
                    .saturating_add(html_len as u64),
                thumb_disk_bytes: 0,
                width: None,
                height: None,
                file_count: 0,
                has_rich_format,
            })
        }
        CapturePayload::Image {
            png,
            width,
            height,
            thumb_png,
        } => {
            if !settings.save_images {
                return Err(IngestRejectReason::DisabledBySettings);
            }
            if width == 0 || height == 0 || png.is_empty() {
                return Err(IngestRejectReason::InvalidImage);
            }
            let byte_size = png.len() as u64;
            if byte_size > settings.max_item_bytes() {
                return Err(IngestRejectReason::TooLarge);
            }

            let mut hasher = Sha256::new();
            hasher.update(b"image\0");
            hasher.update(&png);
            let content_hash = hex_lower(&hasher.finalize());

            let title = format!("图片 {width}×{height}");
            let subtitle = format_human_bytes(byte_size);
            let thumb_len = thumb_png.as_ref().map_or(0, Vec::len) as u64;

            Ok(PreparedItem {
                kind: ItemKind::Image,
                content_hash,
                title,
                subtitle,
                plain_text: None,
                text_bytes: None,
                rtf_bytes: None,
                html_bytes: None,
                image_bytes: Some(png),
                thumb_bytes: thumb_png,
                file_paths_json: None,
                byte_size,
                blob_disk_bytes: byte_size,
                thumb_disk_bytes: thumb_len,
                width: Some(width),
                height: Some(height),
                file_count: 0,
                has_rich_format: false,
            })
        }
        CapturePayload::Files { paths } => {
            if !settings.save_files {
                return Err(IngestRejectReason::DisabledBySettings);
            }
            let joined = paths.join("\0");
            let json = serde_json::to_string(&paths).map_err(|_| IngestRejectReason::TooLarge)?;
            let byte_size = json.len() as u64;
            if byte_size > settings.max_item_bytes() {
                return Err(IngestRejectReason::TooLarge);
            }

            let mut hasher = Sha256::new();
            hasher.update(b"files\0");
            hasher.update(joined.as_bytes());
            let content_hash = hex_lower(&hasher.finalize());

            let first_name = paths
                .first()
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "(文件)".to_string());
            let file_count = paths.len();
            let title = if file_count <= 1 {
                first_name
            } else {
                format!("{first_name} 等 {file_count} 个文件")
            };
            let subtitle = paths.first().cloned().unwrap_or_default();

            Ok(PreparedItem {
                kind: ItemKind::File,
                content_hash,
                title,
                subtitle,
                plain_text: None,
                text_bytes: None,
                rtf_bytes: None,
                html_bytes: None,
                image_bytes: None,
                thumb_bytes: None,
                file_paths_json: Some(json),
                byte_size,
                blob_disk_bytes: 0,
                thumb_disk_bytes: 0,
                width: None,
                height: None,
                file_count,
                has_rich_format: false,
            })
        }
    }
}

fn migrate_disk_byte_columns(conn: &mut Connection, blobs: &BlobStore) -> Result<bool, String> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(items)")
        .map_err(|err| format!("读取表结构失败: {err}"))?;
    let cols: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| format!("查询表列信息失败: {err}"))?
        .collect::<Result<HashSet<_>, _>>()
        .map_err(|err| format!("解析表列信息失败: {err}"))?;
    drop(stmt);

    let need_text_blob = !cols.contains("text_blob");
    let need_blob_bytes = !cols.contains("blob_disk_bytes");
    let need_thumb_bytes = !cols.contains("thumb_disk_bytes");
    let migrated = need_blob_bytes || need_thumb_bytes;

    if !need_text_blob && !migrated {
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_items_unpinned_evict ON items(pinned, last_used_at_ms ASC, id ASC)",
            [],
        )
        .map_err(|err| format!("创建淘汰索引失败: {err}"))?;
        return Ok(false);
    }

    // Perform ALTER TABLE + disk byte backfill inside one atomic transaction so any failure
    // rolls back cleanly and retries on next startup instead of leaving zeroed disk columns.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| format!("开启列迁移事务失败: {err}"))?;

    if need_text_blob {
        tx.execute("ALTER TABLE items ADD COLUMN text_blob TEXT", [])
            .map_err(|err| format!("迁移添加 text_blob 列失败: {err}"))?;
    }
    tx.execute(
        "CREATE INDEX IF NOT EXISTS idx_items_unpinned_evict ON items(pinned, last_used_at_ms ASC, id ASC)",
        [],
    )
    .map_err(|err| format!("创建淘汰索引失败: {err}"))?;
    if need_blob_bytes {
        tx.execute(
            "ALTER TABLE items ADD COLUMN blob_disk_bytes INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| format!("迁移添加 blob_disk_bytes 列失败: {err}"))?;
    }
    if need_thumb_bytes {
        tx.execute(
            "ALTER TABLE items ADD COLUMN thumb_disk_bytes INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| format!("迁移添加 thumb_disk_bytes 列失败: {err}"))?;
    }

    if migrated {
        type RowInfo = (
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<RowInfo> = {
            let mut q = tx
                .prepare(
                    "SELECT id, text_blob, rtf_blob, html_blob, image_blob, thumb_blob FROM items",
                )
                .map_err(|err| format!("迁移回填查询失败: {err}"))?;
            let collected = q
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })
                .map_err(|err| format!("迁移回填扫描失败: {err}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| format!("迁移回填读取失败: {err}"))?;
            collected
        };
        for (id, text, rtf, html, image, thumb) in rows {
            let mut b = 0u64;
            if let Some(ref rel) = text {
                b = b.saturating_add(blobs.blob_file_bytes(rel));
            }
            if let Some(ref rel) = rtf {
                b = b.saturating_add(blobs.blob_file_bytes(rel));
            }
            if let Some(ref rel) = html {
                b = b.saturating_add(blobs.blob_file_bytes(rel));
            }
            if let Some(ref rel) = image {
                b = b.saturating_add(blobs.blob_file_bytes(rel));
            }
            let t = thumb
                .as_deref()
                .map_or(0u64, |rel| blobs.thumb_file_bytes(rel));
            tx.execute(
                "UPDATE items SET blob_disk_bytes = ?1, thumb_disk_bytes = ?2 WHERE id = ?3",
                params![i64_from_u64(b), i64_from_u64(t), id],
            )
            .map_err(|err| format!("迁移回填磁盘占用失败 (id={id}): {err}"))?;
        }
    }
    tx.commit()
        .map_err(|err| format!("提交列迁移事务失败: {err}"))?;
    Ok(migrated)
}

fn read_unpinned_count(conn: &Connection) -> Result<usize, String> {
    let count: i64 = conn
        .query_row(
            "SELECT unpinned_count FROM storage_meta WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|err| format!("读取非置顶计数账本失败: {err}"))?;
    Ok(count.max(0) as usize)
}

/// Ensures the single-row O(1) `storage_meta` ledger and its atomic triggers exist and match
/// `items`. Only performs a one-time reconciliation when initializing or recovering.
fn ensure_storage_meta(conn: &mut Connection, force_reconcile: bool) -> Result<(), String> {
    let meta_row: Option<(i64, i64, i64, i64, i64)> = conn
        .query_row(
            "SELECT unpinned_count, pinned_count, total_blob_bytes, total_thumb_bytes, meta_version
             FROM storage_meta WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(|err| format!("检查统计账本失败: {err}"))?;

    let trigger_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'trigger' AND name IN ('items_meta_ai', 'items_meta_ad', 'items_meta_au')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);

    let needs_reconcile = force_reconcile
        || trigger_count < 3
        || match meta_row {
            None => true,
            Some((u, p, b, t, ver)) => u < 0 || p < 0 || b < 0 || t < 0 || ver != 1,
        };

    if !needs_reconcile {
        return Ok(());
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| format!("开启统计账本初始化事务失败: {err}"))?;
    tx.execute_batch(STORAGE_META_TRIGGERS_SQL)
        .map_err(|err| format!("创建统计账本触发器失败: {err}"))?;
    let (unpinned, pinned, blobs_total, thumbs_total): (i64, i64, i64, i64) = tx
        .query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN pinned = 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN pinned != 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(blob_disk_bytes), 0),
                COALESCE(SUM(thumb_disk_bytes), 0)
             FROM items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|err| format!("对账统计账本失败: {err}"))?;
    tx.execute(
        "INSERT OR REPLACE INTO storage_meta (id, unpinned_count, pinned_count, total_blob_bytes, total_thumb_bytes, meta_version)
         VALUES (1, ?1, ?2, ?3, ?4, 1)",
        params![unpinned.max(0), pinned.max(0), blobs_total.max(0), thumbs_total.max(0)],
    )
    .map_err(|err| format!("写入统计账本失败: {err}"))?;
    tx.commit()
        .map_err(|err| format!("提交统计账本初始化事务失败: {err}"))?;
    Ok(())
}

/// Ensures `items_fts` uses the bounded standalone trigram schema (`SUBSTR(..., 1, 65536)`),
/// transparently migrating legacy unbounded `content='items'` FTS5 databases inside one atomic
/// transaction and self-healing any empty index left behind by an interrupted prior migration.
fn ensure_bounded_fts(conn: &mut Connection) -> bool {
    let fts_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'items_fts'",
            [],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let trigger_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'items_ai'",
            [],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();

    let schema_current = fts_sql
        .as_deref()
        .is_some_and(|s| !s.contains("content='items'"))
        && trigger_sql
            .as_deref()
            .is_some_and(|s| s.contains("SUBSTR("));

    let total_items: i64 = conn
        .query_row(
            "SELECT unpinned_count + pinned_count FROM storage_meta WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| {
            conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
                .unwrap_or(0)
        });
    let has_items = total_items > 0;

    if schema_current {
        if !has_items {
            return true;
        }
        let fts_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM items_fts", [], |r| r.get(0))
            .unwrap_or(-1);
        if fts_rows == total_items {
            return true;
        }
        // Self-heal: schema looks current, but `items_fts` is empty or missing rows (partial corruption).
    }

    let had_old = fts_sql.is_some();
    let rebuild_res: Result<(), String> = (|| {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启 FTS 迁移事务失败: {e}"))?;
        tx.execute_batch(
            "DROP TRIGGER IF EXISTS items_ai;
             DROP TRIGGER IF EXISTS items_ad;
             DROP TRIGGER IF EXISTS items_au;
             DROP TABLE IF EXISTS items_fts;",
        )
        .map_err(|e| format!("清理旧 FTS 结构失败: {e}"))?;
        tx.execute_batch(FTS_SQL)
            .map_err(|e| format!("重建 FTS 结构失败: {e}"))?;
        if has_items {
            tx.execute(
                "INSERT INTO items_fts(rowid, title, subtitle, plain_text, file_paths_json, source_name)
                 SELECT id,
                        title,
                        subtitle,
                        SUBSTR(COALESCE(plain_text, ''), 1, 65536),
                        SUBSTR(COALESCE(file_paths_json, ''), 1, 16384),
                        COALESCE(source_name, '')
                 FROM items",
                [],
            )
            .map_err(|e| format!("回填 FTS 索引失败: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("提交 FTS 迁移事务失败: {e}"))?;
        Ok(())
    })();

    if let Err(err) = rebuild_res {
        eprintln!("[cliply] FTS5 migration failed (falling back to LIKE search): {err}");
        return false;
    }

    if had_old && has_items {
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA shrink_memory;");
    }
    true
}

fn truncate_utf8_chars(input: &str, max_chars: usize) -> &str {
    match input.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &input[..byte_idx],
        None => input,
    }
}

fn map_summary(row: &Row<'_>) -> rusqlite::Result<ItemSummary> {
    let kind_raw: String = row.get(1)?;
    let pinned_raw: i64 = row.get(6)?;
    let byte_size_raw: i64 = row.get(7)?;
    let width_raw: Option<i64> = row.get(8)?;
    let height_raw: Option<i64> = row.get(9)?;
    let has_rich_raw: i64 = row.get(14)?;
    let file_count_raw: i64 = row.get(15)?;

    Ok(ItemSummary {
        id: row.get(0)?,
        kind: ItemKind::parse(&kind_raw),
        title: row.get(2)?,
        subtitle: row.get(3)?,
        source_name: row.get(4)?,
        source_bundle_id: row.get(5)?,
        pinned: pinned_raw != 0,
        byte_size: byte_size_raw.max(0) as u64,
        width: width_raw.and_then(|v| u32::try_from(v).ok()),
        height: height_raw.and_then(|v| u32::try_from(v).ok()),
        content_hash: row.get(10)?,
        thumb_path: row.get(11)?,
        created_at_ms: row.get(12)?,
        last_used_at_ms: row.get(13)?,
        has_rich_format: has_rich_raw != 0,
        file_count: file_count_raw.max(0) as usize,
    })
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if let Some(&hi) = HEX.get(usize::from(b >> 4)) {
            out.push(hi as char);
        }
        if let Some(&lo) = HEX.get(usize::from(b & 0x0f)) {
            out.push(lo as char);
        }
    }
    out
}

fn sqlite_total_bytes(db_path: &Path) -> u64 {
    let mut total = file_len(db_path);
    let base = db_path.as_os_str().to_string_lossy();
    total = total.saturating_add(file_len(Path::new(&format!("{base}-wal"))));
    total = total.saturating_add(file_len(Path::new(&format!("{base}-shm"))));
    total
}

fn file_len(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .unwrap_or(0)
}

fn cleanup_written_files(blobs: &BlobStore, written_blobs: &[String], written_thumbs: &[String]) {
    for rel in written_blobs {
        let _ = blobs.delete_blob(rel);
    }
    for rel in written_thumbs {
        let _ = blobs.delete_thumb(rel);
    }
}

fn i64_from_u64(v: u64) -> i64 {
    v.min(i64::MAX as u64) as i64
}

fn format_human_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}
