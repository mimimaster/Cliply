use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::contracts::{now_ms, THUMB_MAX_PX};
use crate::media::BitmapCacheKey;
use crate::platform;
use crate::storage::blobs::ensure_private_dir;

pub const DEFAULT_STICKER_PACK_NAME: &str = "默认表情";
pub const MAX_STICKER_BYTES: usize = 20 * 1024 * 1024;

/// Returns the shared `BoundedBitmapCache` key for a sticker thumbnail.
/// Negative IDs are strictly disjoint from SQLite `items.id >= 1`, allowing history and
/// sticker thumbnails to share the single 2 MiB global bitmap budget without collisions.
pub fn sticker_thumb_cache_key(sticker_id: i64) -> BitmapCacheKey {
    (-sticker_id, THUMB_MAX_PX)
}

/// Reads a local sticker image/video file strictly bounded to `MAX_STICKER_BYTES`,
/// checking file metadata BEFORE opening/reading so multi-GB files never enter RAM.
pub fn read_bounded_sticker_file(path: &Path) -> Result<Vec<u8>, String> {
    let meta =
        fs::metadata(path).map_err(|e| format!("读取图片文件 {} 失败: {e}", path.display()))?;
    if !meta.is_file() {
        return Err("只能导入图片文件".to_string());
    }
    if meta.len() == 0 || meta.len() as usize > MAX_STICKER_BYTES {
        return Err("图片体积无效或超过 20 MB 上限".to_string());
    }
    let file =
        fs::File::open(path).map_err(|e| format!("读取图片内容 {} 失败: {e}", path.display()))?;
    let mut raw = Vec::with_capacity((meta.len() as usize).min(MAX_STICKER_BYTES));
    file.take(MAX_STICKER_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("读取图片内容 {} 失败: {e}", path.display()))?;
    if raw.is_empty() || raw.len() > MAX_STICKER_BYTES {
        return Err("图片体积无效或超过 20 MB 上限".to_string());
    }
    Ok(raw)
}
const GIF87A_MAGIC: &[u8; 6] = b"GIF87a";
const GIF89A_MAGIC: &[u8; 6] = b"GIF89a";
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StickerFormat {
    Png,
    Gif,
}

impl StickerFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Gif => "gif",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gif" => Self::Gif,
            _ => Self::Png,
        }
    }

    pub fn is_gif(self) -> bool {
        self == Self::Gif
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickerPack {
    pub id: i64,
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickerItem {
    pub id: i64,
    pub pack_id: i64,
    pub content_hash: String,
    pub label: String,
    pub format: StickerFormat,
    pub blob_rel: String,
    pub thumb_rel: String,
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub use_count: u64,
    pub last_used_at_ms: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StickerPackFilter {
    Frequent,
    #[default]
    All,
    Pack(i64),
}

#[derive(Debug, Clone, Default)]
pub struct StickerPage {
    pub items: Vec<StickerItem>,
    pub page: usize,
    pub page_size: usize,
    pub total_count: usize,
    pub total_pages: usize,
}

#[derive(Debug, Clone)]
pub enum StickerImportResult {
    Added(StickerItem),
    Duplicate(StickerItem),
}

impl StickerImportResult {
    pub fn item(&self) -> &StickerItem {
        match self {
            Self::Added(it) | Self::Duplicate(it) => it,
        }
    }

    pub fn is_added(&self) -> bool {
        matches!(self, Self::Added(_))
    }
}

const STICKER_SCHEMA: &str = r#"
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS sticker_packs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS stickers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pack_id INTEGER NOT NULL,
    content_hash TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL DEFAULT '',
    format TEXT NOT NULL,
    blob_rel TEXT NOT NULL,
    thumb_rel TEXT NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    byte_size INTEGER NOT NULL,
    use_count INTEGER NOT NULL DEFAULT 0,
    last_used_at_ms INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY(pack_id) REFERENCES sticker_packs(id) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_stickers_pack_created ON stickers(pack_id, created_at_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_stickers_frequent ON stickers(use_count DESC, last_used_at_ms DESC, id DESC);
"#;

struct StickerInner {
    conn: Connection,
    root_dir: PathBuf,
    blobs_dir: PathBuf,
    thumbs_dir: PathBuf,
    tmp_dir: PathBuf,
}

#[derive(Clone)]
pub struct StickerStore {
    inner: Arc<Mutex<StickerInner>>,
}

impl StickerStore {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        let root_dir = data_dir.join("stickers");
        let blobs_dir = root_dir.join("blobs");
        let thumbs_dir = root_dir.join("thumbs");
        let tmp_dir = root_dir.join("tmp");
        ensure_private_dir(&root_dir)?;
        ensure_private_dir(&blobs_dir)?;
        ensure_private_dir(&thumbs_dir)?;
        ensure_private_dir(&tmp_dir)?;

        let db_path = root_dir.join("stickers.db");
        let conn = Connection::open(&db_path)
            .map_err(|e| format!("打开表情包数据库 {} 失败: {e}", db_path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000;
             PRAGMA cache_size = -1024;
             PRAGMA journal_size_limit = 4194304;",
        )
        .map_err(|e| format!("配置表情包数据库失败: {e}"))?;
        conn.execute_batch(STICKER_SCHEMA)
            .map_err(|e| format!("初始化表情包表结构失败: {e}"))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600));
        }

        // Seed default pack if empty.
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sticker_packs", [], |r| r.get(0))
            .unwrap_or(0);
        if count == 0 {
            conn.execute(
                "INSERT OR IGNORE INTO sticker_packs (name, sort_order, created_at_ms) VALUES (?1, 0, ?2)",
                params![DEFAULT_STICKER_PACK_NAME, now_ms()],
            )
            .map_err(|e| format!("初始化默认表情分组失败: {e}"))?;
        }

        // Self-heal leftover crash temp files and unreferenced blob/thumb files on startup.
        cleanup_dir_files(&tmp_dir);
        gc_orphan_sticker_files(&conn, &blobs_dir, &thumbs_dir);

        Ok(Self {
            inner: Arc::new(Mutex::new(StickerInner {
                conn,
                root_dir,
                blobs_dir,
                thumbs_dir,
                tmp_dir,
            })),
        })
    }

    pub fn root_dir(&self) -> PathBuf {
        self.lock_inner().root_dir.clone()
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, StickerInner> {
        match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn default_pack_id(&self) -> Result<i64, String> {
        let g = self.lock_inner();
        default_pack_id_in_conn(&g.conn)
    }

    pub fn list_packs(&self) -> Result<Vec<StickerPack>, String> {
        let g = self.lock_inner();
        let mut stmt = g
            .conn
            .prepare(
                "SELECT p.id, p.name, COUNT(s.id)
                 FROM sticker_packs p
                 LEFT JOIN stickers s ON s.pack_id = p.id
                 GROUP BY p.id
                 ORDER BY p.sort_order ASC, p.id ASC",
            )
            .map_err(|e| format!("查询表情分组失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(StickerPack {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    count: r.get::<_, i64>(2)?.max(0) as usize,
                })
            })
            .map_err(|e| format!("读取表情分组失败: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("解析表情分组失败: {e}"))?;
        Ok(rows)
    }

    pub fn find_or_create_pack_by_name(&self, name: &str) -> Result<StickerPack, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            let id = self.default_pack_id()?;
            return Ok(StickerPack {
                id,
                name: DEFAULT_STICKER_PACK_NAME.to_string(),
                count: 0,
            });
        }
        let g = self.lock_inner();
        if let Some((id, existing_name)) = g
            .conn
            .query_row(
                "SELECT id, name FROM sticker_packs WHERE name = ?1",
                params![trimmed],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|e| format!("查询表情分组失败: {e}"))?
        {
            return Ok(StickerPack {
                id,
                name: existing_name,
                count: 0,
            });
        }
        let next_order: i64 = g
            .conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM sticker_packs",
                [],
                |r| r.get(0),
            )
            .unwrap_or(1);
        g.conn
            .execute(
                "INSERT INTO sticker_packs (name, sort_order, created_at_ms) VALUES (?1, ?2, ?3)",
                params![trimmed, next_order, now_ms()],
            )
            .map_err(|e| format!("创建表情分组失败: {e}"))?;
        let id = g.conn.last_insert_rowid();
        Ok(StickerPack {
            id,
            name: trimmed.to_string(),
            count: 0,
        })
    }

    pub fn create_pack(&self, name: &str) -> Result<StickerPack, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("分组名称不能为空".to_string());
        }
        if trimmed.chars().count() > 24 {
            return Err("分组名称不能超过 24 个字符".to_string());
        }
        let g = self.lock_inner();
        let next_order: i64 = g
            .conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM sticker_packs",
                [],
                |r| r.get(0),
            )
            .unwrap_or(1);
        g.conn
            .execute(
                "INSERT INTO sticker_packs (name, sort_order, created_at_ms) VALUES (?1, ?2, ?3)",
                params![trimmed, next_order, now_ms()],
            )
            .map_err(|e| {
                if e.to_string().contains("UNIQUE") {
                    "已存在同名分组".to_string()
                } else {
                    format!("创建表情分组失败: {e}")
                }
            })?;
        Ok(StickerPack {
            id: g.conn.last_insert_rowid(),
            name: trimmed.to_string(),
            count: 0,
        })
    }

    pub fn rename_pack(&self, pack_id: i64, new_name: &str) -> Result<(), String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("分组名称不能为空".to_string());
        }
        if trimmed.chars().count() > 24 {
            return Err("分组名称不能超过 24 个字符".to_string());
        }
        let g = self.lock_inner();
        g.conn
            .execute(
                "UPDATE sticker_packs SET name = ?1 WHERE id = ?2",
                params![trimmed, pack_id],
            )
            .map_err(|e| {
                if e.to_string().contains("UNIQUE") {
                    "已存在同名分组".to_string()
                } else {
                    format!("重命名分组失败: {e}")
                }
            })?;
        Ok(())
    }

    pub fn delete_pack(&self, pack_id: i64) -> Result<(), String> {
        let mut g = self.lock_inner();
        let tx = g
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启删除分组事务失败: {e}"))?;
        let total_packs: i64 = tx
            .query_row("SELECT COUNT(*) FROM sticker_packs", [], |r| r.get(0))
            .map_err(|e| format!("查询分组数量失败: {e}"))?;
        if total_packs <= 1 {
            return Err("至少保留一个表情分组".to_string());
        }
        let fallback_pack: i64 = tx
            .query_row(
                "SELECT id FROM sticker_packs WHERE id != ?1 ORDER BY sort_order ASC, id ASC LIMIT 1",
                params![pack_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("查询备用分组失败: {e}"))?;
        tx.execute(
            "UPDATE stickers SET pack_id = ?1 WHERE pack_id = ?2",
            params![fallback_pack, pack_id],
        )
        .map_err(|e| format!("迁移分组内表情失败: {e}"))?;
        tx.execute("DELETE FROM sticker_packs WHERE id = ?1", params![pack_id])
            .map_err(|e| format!("删除表情分组失败: {e}"))?;
        tx.commit()
            .map_err(|e| format!("提交删除分组事务失败: {e}"))?;
        Ok(())
    }

    pub fn import_file(
        &self,
        path: &Path,
        pack_id: Option<i64>,
        label: Option<&str>,
    ) -> Result<StickerImportResult, String> {
        let raw = read_bounded_sticker_file(path)?;
        let fallback_label = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(sanitize_label)
            .filter(|s| !s.is_empty());
        let chosen_label = label
            .map(sanitize_label)
            .filter(|s| !s.is_empty())
            .or(fallback_label);
        self.import_bytes(&raw, pack_id, chosen_label.as_deref())
    }

    pub fn import_bytes(
        &self,
        raw: &[u8],
        pack_id: Option<i64>,
        label: Option<&str>,
    ) -> Result<StickerImportResult, String> {
        if raw.is_empty() || raw.len() > MAX_STICKER_BYTES {
            return Err("图片体积无效或超过 20 MB 上限".to_string());
        }

        // 1. Detect GIF (preserve animated GIF bytes losslessly), short MP4/MOV video
        // (convert to looping animated GIF89a), or static image (normalize to PNG).
        let is_gif = raw.len() >= 6 && (&raw[..6] == GIF87A_MAGIC || &raw[..6] == GIF89A_MAGIC);
        let (format, stored_bytes, width, height) = if is_gif {
            let (w, h) = platform::image_dimensions(raw)?;
            (StickerFormat::Gif, raw.to_vec(), w, h)
        } else if is_mp4_or_mov_video(raw) {
            let (gif_bytes, w, h) = convert_short_video_for_sticker(raw)?;
            (StickerFormat::Gif, gif_bytes, w, h)
        } else if raw.len() >= 8 && &raw[..8] == PNG_MAGIC {
            let (w, h) = platform::image_dimensions(raw)?;
            (StickerFormat::Png, raw.to_vec(), w, h)
        } else {
            let (png, w, h) = platform::convert_image_to_png(raw)?;
            (StickerFormat::Png, png, w, h)
        };

        let content_hash = sha256_hex(&stored_bytes);
        let clean_label = label.map(sanitize_label).unwrap_or_default();

        // Check deduplication first before writing disk files or building thumbnail.
        {
            let g = self.lock_inner();
            if let Some(existing) = get_sticker_by_hash(&g.conn, &content_hash)? {
                return Ok(StickerImportResult::Duplicate(existing));
            }
        }

        // 2. Generate crisp PNG thumbnail (192px) for fast grid rendering.
        let (thumb_png, _, _) = platform::make_thumbnail_png(&stored_bytes, THUMB_MAX_PX)?;

        // 3. Persist blob & thumbnail atomically on disk.
        let ext = format.as_str();
        let blob_rel = format!("{content_hash}.{ext}");
        let thumb_rel = format!("{content_hash}.png");
        let byte_size = stored_bytes.len() as u64;

        let g = self.lock_inner();
        if let Some(existing) = get_sticker_by_hash(&g.conn, &content_hash)? {
            return Ok(StickerImportResult::Duplicate(existing));
        }

        let blob_dest = g.blobs_dir.join(&blob_rel);
        let thumb_dest = g.thumbs_dir.join(&thumb_rel);
        write_atomic(&g.tmp_dir, &blob_dest, &stored_bytes)?;
        if let Err(err) = write_atomic(&g.tmp_dir, &thumb_dest, &thumb_png) {
            let _ = fs::remove_file(&blob_dest);
            return Err(err);
        }

        let target_pack = match pack_id {
            Some(pid) => {
                let exists: i64 = g
                    .conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sticker_packs WHERE id = ?1)",
                        params![pid],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if exists != 0 {
                    pid
                } else {
                    default_pack_id_in_conn(&g.conn)?
                }
            }
            None => default_pack_id_in_conn(&g.conn)?,
        };

        let now = now_ms();
        let insert_res = g.conn.execute(
            "INSERT INTO stickers
             (pack_id, content_hash, label, format, blob_rel, thumb_rel, width, height, byte_size, use_count, last_used_at_ms, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, ?10)",
            params![
                target_pack,
                content_hash,
                clean_label,
                format.as_str(),
                blob_rel,
                thumb_rel,
                width as i64,
                height as i64,
                byte_size as i64,
                now,
            ],
        );
        if let Err(err) = insert_res {
            let _ = fs::remove_file(&blob_dest);
            let _ = fs::remove_file(&thumb_dest);
            return Err(format!("保存表情记录失败: {err}"));
        }
        let id = g.conn.last_insert_rowid();
        Ok(StickerImportResult::Added(StickerItem {
            id,
            pack_id: target_pack,
            content_hash,
            label: clean_label,
            format,
            blob_rel,
            thumb_rel,
            width,
            height,
            byte_size,
            use_count: 0,
            last_used_at_ms: 0,
            created_at_ms: now,
        }))
    }

    pub fn query_page(
        &self,
        filter: StickerPackFilter,
        query: &str,
        page: usize,
        page_size: usize,
    ) -> Result<StickerPage, String> {
        let g = self.lock_inner();
        let page_size = page_size.max(1);
        let q = query.trim();
        let has_q = !q.is_empty();
        let like_pattern = format!("%{}%", escape_like(q));

        let (where_sql, order_sql) = match filter {
            StickerPackFilter::Frequent => (
                if has_q {
                    "WHERE use_count > 0 AND LOWER(label) LIKE LOWER(?1) ESCAPE '\\'"
                } else {
                    "WHERE use_count > 0"
                },
                "ORDER BY use_count DESC, last_used_at_ms DESC, id DESC",
            ),
            StickerPackFilter::All => (
                if has_q {
                    "WHERE LOWER(label) LIKE LOWER(?1) ESCAPE '\\'"
                } else {
                    ""
                },
                "ORDER BY created_at_ms DESC, id DESC",
            ),
            StickerPackFilter::Pack(_) => (
                if has_q {
                    "WHERE pack_id = ?1 AND LOWER(label) LIKE LOWER(?2) ESCAPE '\\'"
                } else {
                    "WHERE pack_id = ?1"
                },
                "ORDER BY created_at_ms DESC, id DESC",
            ),
        };

        let count_sql = format!("SELECT COUNT(*) FROM stickers {where_sql}");
        let total_count: usize = match (filter, has_q) {
            (StickerPackFilter::Pack(pid), true) => {
                g.conn
                    .query_row(&count_sql, params![pid, like_pattern], |r| {
                        r.get::<_, i64>(0)
                    })
            }
            (StickerPackFilter::Pack(pid), false) => {
                g.conn
                    .query_row(&count_sql, params![pid], |r| r.get::<_, i64>(0))
            }
            (_, true) => g
                .conn
                .query_row(&count_sql, params![like_pattern], |r| r.get::<_, i64>(0)),
            (_, false) => g.conn.query_row(&count_sql, [], |r| r.get::<_, i64>(0)),
        }
        .map_err(|e| format!("统计表情数量失败: {e}"))?
        .max(0) as usize;

        let total_pages = total_count.div_ceil(page_size).max(1);
        let safe_page = page.min(total_pages.saturating_sub(1));
        let offset = safe_page * page_size;

        let select_sql = format!(
            "SELECT id, pack_id, content_hash, label, format, blob_rel, thumb_rel,
                    width, height, byte_size, use_count, last_used_at_ms, created_at_ms
             FROM stickers
             {where_sql}
             {order_sql}
             LIMIT {page_size} OFFSET {offset}"
        );
        let mut stmt = g
            .conn
            .prepare(&select_sql)
            .map_err(|e| format!("准备表情分页查询失败: {e}"))?;
        let items = match (filter, has_q) {
            (StickerPackFilter::Pack(pid), true) => stmt
                .query_map(params![pid, like_pattern], map_sticker_row)
                .map_err(|e| format!("执行表情查询失败: {e}"))?
                .collect::<Result<Vec<_>, _>>(),
            (StickerPackFilter::Pack(pid), false) => stmt
                .query_map(params![pid], map_sticker_row)
                .map_err(|e| format!("执行表情查询失败: {e}"))?
                .collect::<Result<Vec<_>, _>>(),
            (_, true) => stmt
                .query_map(params![like_pattern], map_sticker_row)
                .map_err(|e| format!("执行表情查询失败: {e}"))?
                .collect::<Result<Vec<_>, _>>(),
            (_, false) => stmt
                .query_map([], map_sticker_row)
                .map_err(|e| format!("执行表情查询失败: {e}"))?
                .collect::<Result<Vec<_>, _>>(),
        }
        .map_err(|e| format!("读取表情记录失败: {e}"))?;

        Ok(StickerPage {
            items,
            page: safe_page,
            page_size,
            total_count,
            total_pages,
        })
    }

    pub fn get(&self, id: i64) -> Result<Option<StickerItem>, String> {
        let g = self.lock_inner();
        g.conn
            .query_row(
                "SELECT id, pack_id, content_hash, label, format, blob_rel, thumb_rel,
                        width, height, byte_size, use_count, last_used_at_ms, created_at_ms
                 FROM stickers WHERE id = ?1",
                params![id],
                map_sticker_row,
            )
            .optional()
            .map_err(|e| format!("读取表情 {id} 失败: {e}"))
    }

    pub fn record_use(&self, id: i64) -> Result<(), String> {
        let g = self.lock_inner();
        g.conn
            .execute(
                "UPDATE stickers SET use_count = use_count + 1, last_used_at_ms = ?1 WHERE id = ?2",
                params![now_ms(), id],
            )
            .map_err(|e| format!("更新表情使用次数失败: {e}"))?;
        Ok(())
    }

    pub fn update_label(&self, id: i64, label: &str) -> Result<(), String> {
        let clean = sanitize_label(label);
        let g = self.lock_inner();
        g.conn
            .execute(
                "UPDATE stickers SET label = ?1 WHERE id = ?2",
                params![clean, id],
            )
            .map_err(|e| format!("更新表情备注失败: {e}"))?;
        Ok(())
    }

    pub fn move_to_pack(&self, id: i64, pack_id: i64) -> Result<(), String> {
        let g = self.lock_inner();
        g.conn
            .execute(
                "UPDATE stickers SET pack_id = ?1 WHERE id = ?2",
                params![pack_id, id],
            )
            .map_err(|e| format!("移动表情分组失败: {e}"))?;
        Ok(())
    }

    pub fn move_many_to_pack(&self, ids: &[i64], pack_id: i64) -> Result<usize, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut g = self.lock_inner();
        let tx = g
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启批量移动事务失败: {e}"))?;
        let exists: i64 = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sticker_packs WHERE id = ?1)",
                params![pack_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("检查目标分组失败: {e}"))?;
        if exists == 0 {
            return Err("目标分组不存在".to_string());
        }
        let mut moved = 0usize;
        {
            let mut stmt = tx
                .prepare("UPDATE stickers SET pack_id = ?1 WHERE id = ?2")
                .map_err(|e| format!("准备批量移动失败: {e}"))?;
            for &id in ids {
                moved += stmt
                    .execute(params![pack_id, id])
                    .map_err(|e| format!("移动表情 {id} 失败: {e}"))?;
            }
        }
        tx.commit()
            .map_err(|e| format!("提交批量移动事务失败: {e}"))?;
        Ok(moved)
    }

    pub fn update_many_labels(&self, ids: &[i64], label: &str) -> Result<usize, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        let clean = sanitize_label(label);
        let mut g = self.lock_inner();
        let tx = g
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启批量备注事务失败: {e}"))?;
        let mut updated = 0usize;
        {
            let mut stmt = tx
                .prepare("UPDATE stickers SET label = ?1 WHERE id = ?2")
                .map_err(|e| format!("准备批量更新备注失败: {e}"))?;
            for &id in ids {
                updated += stmt
                    .execute(params![&clean, id])
                    .map_err(|e| format!("更新表情 {id} 备注失败: {e}"))?;
            }
        }
        tx.commit()
            .map_err(|e| format!("提交批量备注事务失败: {e}"))?;
        Ok(updated)
    }

    pub fn delete_sticker(&self, id: i64) -> Result<bool, String> {
        let g = self.lock_inner();
        let files: Option<(String, String)> = g
            .conn
            .query_row(
                "SELECT blob_rel, thumb_rel FROM stickers WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("查询待删表情失败: {e}"))?;
        let Some((blob_rel, thumb_rel)) = files else {
            return Ok(false);
        };
        g.conn
            .execute("DELETE FROM stickers WHERE id = ?1", params![id])
            .map_err(|e| format!("删除表情失败: {e}"))?;
        let _ = fs::remove_file(g.blobs_dir.join(blob_rel));
        let _ = fs::remove_file(g.thumbs_dir.join(thumb_rel));
        Ok(true)
    }

    pub fn delete_many_stickers(&self, ids: &[i64]) -> Result<usize, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut g = self.lock_inner();
        let mut to_remove: Vec<(String, String)> = Vec::with_capacity(ids.len());
        let mut deleted = 0usize;
        {
            let tx = g
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| format!("开启批量删除事务失败: {e}"))?;
            {
                let mut select_stmt = tx
                    .prepare("SELECT blob_rel, thumb_rel FROM stickers WHERE id = ?1")
                    .map_err(|e| format!("准备查询待删表情失败: {e}"))?;
                let mut del_stmt = tx
                    .prepare("DELETE FROM stickers WHERE id = ?1")
                    .map_err(|e| format!("准备批量删除失败: {e}"))?;
                for &id in ids {
                    let files: Option<(String, String)> = select_stmt
                        .query_row(params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()
                        .map_err(|e| format!("查询待删表情 {id} 失败: {e}"))?;
                    if let Some(pair) = files {
                        deleted += del_stmt
                            .execute(params![id])
                            .map_err(|e| format!("删除表情 {id} 失败: {e}"))?;
                        to_remove.push(pair);
                    }
                }
            }
            tx.commit()
                .map_err(|e| format!("提交批量删除事务失败: {e}"))?;
        }
        for (blob_rel, thumb_rel) in to_remove {
            let _ = fs::remove_file(g.blobs_dir.join(blob_rel));
            let _ = fs::remove_file(g.thumbs_dir.join(thumb_rel));
        }
        Ok(deleted)
    }

    pub fn blob_path(&self, blob_rel: &str) -> PathBuf {
        self.lock_inner().blobs_dir.join(blob_rel)
    }

    pub fn read_thumb_bytes(&self, thumb_rel: &str) -> Result<Vec<u8>, String> {
        let p = self.lock_inner().thumbs_dir.join(thumb_rel);
        fs::read(&p).map_err(|e| format!("读取表情缩略图失败: {e}"))
    }

    pub fn shrink_memory(&self) {
        let g = self.lock_inner();
        let _ = g.conn.execute_batch("PRAGMA shrink_memory;");
    }

    pub fn total_count(&self) -> usize {
        let g = self.lock_inner();
        g.conn
            .query_row("SELECT COUNT(*) FROM stickers", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize
    }
}

fn default_pack_id_in_conn(conn: &Connection) -> Result<i64, String> {
    conn.query_row(
        "SELECT id FROM sticker_packs ORDER BY sort_order ASC, id ASC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .map_err(|e| format!("查询默认表情分组失败: {e}"))
}

fn get_sticker_by_hash(conn: &Connection, hash: &str) -> Result<Option<StickerItem>, String> {
    conn.query_row(
        "SELECT id, pack_id, content_hash, label, format, blob_rel, thumb_rel,
                width, height, byte_size, use_count, last_used_at_ms, created_at_ms
         FROM stickers WHERE content_hash = ?1",
        params![hash],
        map_sticker_row,
    )
    .optional()
    .map_err(|e| format!("查重表情失败: {e}"))
}

fn map_sticker_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StickerItem> {
    let fmt_raw: String = r.get(4)?;
    Ok(StickerItem {
        id: r.get(0)?,
        pack_id: r.get(1)?,
        content_hash: r.get(2)?,
        label: r.get(3)?,
        format: StickerFormat::parse(&fmt_raw),
        blob_rel: r.get(5)?,
        thumb_rel: r.get(6)?,
        width: r.get::<_, i64>(7)?.max(0) as u32,
        height: r.get::<_, i64>(8)?.max(0) as u32,
        byte_size: r.get::<_, i64>(9)?.max(0) as u64,
        use_count: r.get::<_, i64>(10)?.max(0) as u64,
        last_used_at_ms: r.get(11)?,
        created_at_ms: r.get(12)?,
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sanitize_label(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(64)
        .collect()
}

fn escape_like(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn is_mp4_or_mov_video(raw: &[u8]) -> bool {
    if raw.len() < 12 || &raw[4..8] != b"ftyp" {
        return false;
    }
    // Exclude still-image ISOBMFF brands (HEIC/HEIF/AVIF) so only actual video containers match.
    matches!(
        &raw[8..12],
        b"isom"
            | b"iso2"
            | b"iso3"
            | b"iso4"
            | b"iso5"
            | b"iso6"
            | b"mp41"
            | b"mp42"
            | b"avc1"
            | b"M4V "
            | b"qt  "
            | b"dash"
            | b"MSNV"
            | b"3gp4"
            | b"3gp5"
            | b"3gp6"
    )
}

fn convert_short_video_for_sticker(raw: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let (gif, w, h) = platform::convert_video_to_gif(raw, 480, 12, 12.0)?;
    if gif.len() <= MAX_STICKER_BYTES {
        return Ok((gif, w, h));
    }
    // Fallback to a tighter resolution/frame-rate pass so larger loops still fit within 20 MB.
    let (gif_small, sw, sh) = platform::convert_video_to_gif(raw, 320, 10, 10.0)?;
    if gif_small.len() <= MAX_STICKER_BYTES {
        return Ok((gif_small, sw, sh));
    }
    Err("转换后的 GIF 超过 20 MB 上限，请换更短的动图".to_string())
}

fn write_atomic(tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp_name = format!("sticker-{}-{}.tmp", std::process::id(), now_ms());
    let tmp_path = tmp_dir.join(tmp_name);
    {
        let mut f =
            fs::File::create(&tmp_path).map_err(|e| format!("创建临时表情文件失败: {e}"))?;
        f.write_all(bytes)
            .map_err(|e| format!("写入临时表情文件失败: {e}"))?;
        let _ = f.sync_all();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp_path, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("保存表情文件失败: {e}")
    })
}

fn cleanup_dir_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let _ = fs::remove_file(path);
        }
    }
}

fn gc_orphan_sticker_files(conn: &Connection, blobs_dir: &Path, thumbs_dir: &Path) {
    let mut live_blobs: HashSet<String> = HashSet::new();
    let mut live_thumbs: HashSet<String> = HashSet::new();
    let Ok(mut stmt) = conn.prepare("SELECT blob_rel, thumb_rel FROM stickers") else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    else {
        return;
    };
    for row in rows.flatten() {
        live_blobs.insert(row.0);
        live_thumbs.insert(row.1);
    }
    for (dir, live) in [(blobs_dir, &live_blobs), (thumbs_dir, &live_thumbs)] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !live.contains(name) {
                let _ = fs::remove_file(path);
            }
        }
    }
}
