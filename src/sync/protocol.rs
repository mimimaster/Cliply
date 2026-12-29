#[cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::contracts::ItemKind;
use crate::storage::blobs::ensure_private_dir;
use crate::sync::crypto::random_hex;

pub const SYNC_FORMAT_VERSION: u32 = 1;
pub const SEGMENT_PREFIX: &str = "cliply-seg-v1-";
pub const HISTORY_SEGMENT_PREFIX: &str = "cliply-hist-v1-";
pub const IMAGE_SEGMENT_PREFIX: &str = "cliply-img-v1-";
pub const DELETE_SEGMENT_PREFIX: &str = "cliply-del-v1-";
pub const SEGMENT_SUFFIX: &str = ".cseg";

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
const MAX_IMAGE_META_BYTES: usize = 64 * 1024;
const MAX_IMAGE_SEGMENT_PNG_BYTES: usize = 4 * 1024 * 1024 + 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentClass {
    Pinned,
    HistoryText,
    Image,
    Delete,
}

/// Deterministic Lamport logical clock (independent of cross-device wall-clock drift).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LamportClock {
    pub counter: u64,
    pub device_id: String,
}

/// Strictly restricted v1 payload kinds: only pinned plain text and links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncPayloadKind {
    Text,
    Link,
}

impl SyncPayloadKind {
    pub fn from_item_kind(kind: ItemKind) -> Option<Self> {
        match kind {
            ItemKind::Text => Some(Self::Text),
            ItemKind::Link => Some(Self::Link),
            ItemKind::Image | ItemKind::File => None,
        }
    }

    pub fn to_item_kind(self) -> ItemKind {
        match self {
            Self::Text => ItemKind::Text,
            Self::Link => ItemKind::Link,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SyncOp {
    PinUpsert {
        sync_id: String,
        kind: SyncPayloadKind,
        plain_text: String,
        created_at_ms: i64,
        clock: LamportClock,
    },
    HistoryTextUpsert {
        sync_id: String,
        kind: SyncPayloadKind,
        plain_text: String,
        created_at_ms: i64,
        clock: LamportClock,
    },
    Unpin {
        sync_id: String,
        clock: LamportClock,
    },
    DeleteEverywhere {
        sync_id: String,
        clock: LamportClock,
    },
}

impl SyncOp {
    pub fn sync_id(&self) -> &str {
        match self {
            Self::PinUpsert { sync_id, .. }
            | Self::HistoryTextUpsert { sync_id, .. }
            | Self::Unpin { sync_id, .. }
            | Self::DeleteEverywhere { sync_id, .. } => sync_id,
        }
    }

    pub fn clock(&self) -> &LamportClock {
        match self {
            Self::PinUpsert { clock, .. }
            | Self::HistoryTextUpsert { clock, .. }
            | Self::Unpin { clock, .. }
            | Self::DeleteEverywhere { clock, .. } => clock,
        }
    }
}

/// Immutable encrypted batch file uploaded to cloud app-private storage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSegment {
    pub version: u32,
    pub space_id: String,
    pub device_id: String,
    pub seq: u64,
    pub created_at_ms: i64,
    pub ops: Vec<SyncOp>,
}

impl SyncSegment {
    pub fn file_name(&self, nonce_tag: &str) -> String {
        Self::format_file_name(
            SEGMENT_PREFIX,
            &self.space_id,
            &self.device_id,
            self.seq,
            nonce_tag,
        )
    }

    pub fn history_file_name(&self, nonce_tag: &str) -> String {
        Self::format_file_name(
            HISTORY_SEGMENT_PREFIX,
            &self.space_id,
            &self.device_id,
            self.seq,
            nonce_tag,
        )
    }

    pub fn delete_file_name(&self, nonce_tag: &str) -> String {
        Self::format_file_name(
            DELETE_SEGMENT_PREFIX,
            &self.space_id,
            &self.device_id,
            self.seq,
            nonce_tag,
        )
    }

    fn format_file_name(
        prefix: &str,
        space_id: &str,
        device_id: &str,
        seq: u64,
        nonce_tag: &str,
    ) -> String {
        let space_short = &space_id[..space_id.len().min(8)];
        let dev_short = &device_id[..device_id.len().min(8)];
        format!("{prefix}{space_short}-{dev_short}-{seq:08}-{nonce_tag}{SEGMENT_SUFFIX}")
    }

    pub fn classify_for_space(file_name: &str, space_id: &str) -> Option<SegmentClass> {
        if !file_name.ends_with(SEGMENT_SUFFIX) {
            return None;
        }
        let space_short = &space_id[..space_id.len().min(8)];
        let pin_prefix = format!("{SEGMENT_PREFIX}{space_short}-");
        if file_name.starts_with(&pin_prefix) {
            return Some(SegmentClass::Pinned);
        }
        let hist_prefix = format!("{HISTORY_SEGMENT_PREFIX}{space_short}-");
        if file_name.starts_with(&hist_prefix) {
            return Some(SegmentClass::HistoryText);
        }
        let img_prefix = format!("{IMAGE_SEGMENT_PREFIX}{space_short}-");
        if file_name.starts_with(&img_prefix) {
            return Some(SegmentClass::Image);
        }
        let del_prefix = format!("{DELETE_SEGMENT_PREFIX}{space_short}-");
        if file_name.starts_with(&del_prefix) {
            return Some(SegmentClass::Delete);
        }
        None
    }

    pub fn is_segment_file_for_space(file_name: &str, space_id: &str) -> bool {
        Self::classify_for_space(file_name, space_id).is_some()
    }
}

/// Binary image segment header (serialized as JSON prefix before raw PNG bytes to avoid base64 bloat).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncImageMeta {
    pub version: u32,
    pub space_id: String,
    pub device_id: String,
    pub seq: u64,
    pub sync_id: String,
    pub content_hash: String,
    pub width: u32,
    pub height: u32,
    pub pinned: bool,
    pub created_at_ms: i64,
    pub clock: LamportClock,
}

#[derive(Debug, Clone)]
pub struct SyncImageSegment {
    pub meta: SyncImageMeta,
    pub png_bytes: Vec<u8>,
}

impl SyncImageSegment {
    pub fn file_name(&self, nonce_tag: &str) -> String {
        SyncSegment::format_file_name(
            IMAGE_SEGMENT_PREFIX,
            &self.meta.space_id,
            &self.meta.device_id,
            self.meta.seq,
            nonce_tag,
        )
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        if self.png_bytes.len() < PNG_SIGNATURE.len()
            || self.png_bytes[..PNG_SIGNATURE.len()] != PNG_SIGNATURE
        {
            return Err("待同步图片不是有效的 PNG 格式".to_string());
        }
        if self.png_bytes.len() > MAX_IMAGE_SEGMENT_PNG_BYTES {
            return Err("待同步图片超过 4 MB 上限".to_string());
        }
        let meta_bytes =
            serde_json::to_vec(&self.meta).map_err(|e| format!("序列化图片同步头失败: {e}"))?;
        if meta_bytes.len() > MAX_IMAGE_META_BYTES {
            return Err("图片同步头异常过大".to_string());
        }
        let mut out = Vec::with_capacity(4 + meta_bytes.len() + self.png_bytes.len());
        out.extend_from_slice(&(meta_bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&meta_bytes);
        out.extend_from_slice(&self.png_bytes);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 4 + PNG_SIGNATURE.len() {
            return Err("图片同步分片长度无效".to_string());
        }
        let meta_len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if meta_len == 0 || meta_len > MAX_IMAGE_META_BYTES || 4 + meta_len > bytes.len() {
            return Err("图片同步分片头长度非法".to_string());
        }
        let meta: SyncImageMeta = serde_json::from_slice(&bytes[4..4 + meta_len])
            .map_err(|e| format!("解析图片同步头失败: {e}"))?;
        let png_bytes = &bytes[4 + meta_len..];
        if png_bytes.len() < PNG_SIGNATURE.len()
            || png_bytes[..PNG_SIGNATURE.len()] != PNG_SIGNATURE
        {
            return Err("图片同步分片不含有效 PNG 数据".to_string());
        }
        if png_bytes.len() > MAX_IMAGE_SEGMENT_PNG_BYTES {
            return Err("图片同步分片超过 4 MB 上限".to_string());
        }
        Ok(Self {
            meta,
            png_bytes: png_bytes.to_vec(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncItemKind {
    Pin,
    HistoryText,
    Image,
}

impl SyncItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::HistoryText => "history_text",
            Self::Image => "image",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "history_text" => Self::HistoryText,
            "image" => Self::Image,
            _ => Self::Pin,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncedCounts {
    pub pinned: usize,
    pub history: usize,
    pub images: usize,
}

impl SyncedCounts {
    pub fn total(self) -> usize {
        self.pinned
            .saturating_add(self.history)
            .saturating_add(self.images)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxOpKind {
    Pin,
    HistoryText,
    Image,
    Unpin,
    DeleteEverywhere,
}

impl OutboxOpKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::HistoryText => "history_text",
            Self::Image => "image",
            Self::Unpin => "unpin",
            Self::DeleteEverywhere => "delete",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pin" => Some(Self::Pin),
            "history_text" => Some(Self::HistoryText),
            "image" => Some(Self::Image),
            "unpin" => Some(Self::Unpin),
            "delete" => Some(Self::DeleteEverywhere),
            _ => None,
        }
    }
}

/// Reference-only outbox row: NEVER stores clipboard plaintext on disk.
#[derive(Debug, Clone)]
pub struct OutboxEntry {
    pub id: i64,
    pub sync_id: String,
    pub op_kind: OutboxOpKind,
    pub local_item_id: i64,
    pub clock: LamportClock,
}

#[derive(Debug, Clone)]
pub struct SyncedItemRow {
    pub sync_id: String,
    pub local_item_id: i64,
    pub content_hash: String,
    pub item_kind: SyncItemKind,
    pub pinned: bool,
    /// `true` only if this row was freshly inserted from remote sync (never existed locally before).
    /// `false` when reusing an existing local item (e.g. one with local RTF/HTML/source).
    pub owned_by_sync: bool,
    /// `true` once this item has been uploaded to or received from remote cloud.
    pub uploaded: bool,
    pub last_clock: LamportClock,
}

const SYNC_DB_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sync_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    version INTEGER NOT NULL,
    space_id TEXT NOT NULL,
    account_key TEXT NOT NULL,
    device_id TEXT NOT NULL,
    next_seq INTEGER NOT NULL,
    lamport INTEGER NOT NULL,
    last_sync_at_ms INTEGER
);
CREATE TABLE IF NOT EXISTS sync_items (
    sync_id TEXT PRIMARY KEY,
    local_item_id INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    pinned INTEGER NOT NULL,
    owned_by_sync INTEGER NOT NULL,
    uploaded INTEGER NOT NULL,
    clock_counter INTEGER NOT NULL,
    clock_device TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sync_items_local ON sync_items(local_item_id, pinned);
CREATE TABLE IF NOT EXISTS sync_tombstones (
    sync_id TEXT PRIMARY KEY,
    clock_counter INTEGER NOT NULL,
    clock_device TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_unpins (
    sync_id TEXT PRIMARY KEY,
    clock_counter INTEGER NOT NULL,
    clock_device TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_applied_segments (
    file_name TEXT PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS sync_outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sync_id TEXT NOT NULL,
    op_kind TEXT NOT NULL,
    local_item_id INTEGER NOT NULL,
    clock_counter INTEGER NOT NULL,
    clock_device TEXT NOT NULL
);
"#;

/// Computes an isolated storage key per `(provider_tag, account_key, space_id)`.
/// Switching accounts or recovery keys always opens a separate DB and never mixes or erases
/// another space's outbox.
pub fn space_storage_key(provider_tag: &str, account_key: &str, space_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"cliply-space-store-v1|");
    h.update(provider_tag.as_bytes());
    h.update(b"|");
    h.update(account_key.as_bytes());
    h.update(b"|");
    h.update(space_id.as_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(24);
    for b in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Isolated transactional SQLite sync ledger stored under `data_dir/sync/spaces/<key>.db`.
/// Never created or opened while sync is disabled (`SyncProvider::LocalOnly`).
/// Outbox rows hold ONLY references and logical clocks — zero clipboard plaintext is persisted here.
pub struct SyncStateStore {
    conn: Connection,
    db_path: PathBuf,
    space_id: String,
    account_key: String,
    device_id: String,
}

impl SyncStateStore {
    pub fn db_path_for(
        data_dir: &Path,
        provider_tag: &str,
        account_key: &str,
        space_id: &str,
    ) -> PathBuf {
        let key = space_storage_key(provider_tag, account_key, space_id);
        data_dir
            .join("sync")
            .join("spaces")
            .join(format!("{key}.db"))
    }

    pub fn open(
        data_dir: &Path,
        provider_tag: &str,
        account_key: &str,
        space_id: &str,
    ) -> Result<Self, String> {
        let spaces_dir = data_dir.join("sync").join("spaces");
        ensure_private_dir(&data_dir.join("sync"))?;
        ensure_private_dir(&spaces_dir)?;

        let db_path = Self::db_path_for(data_dir, provider_tag, account_key, space_id);
        let conn = Connection::open(&db_path)
            .map_err(|e| format!("打开同步状态库 {} 失败: {e}", db_path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000;",
        )
        .map_err(|e| format!("配置同步状态库失败: {e}"))?;
        conn.execute_batch(SYNC_DB_SCHEMA)
            .map_err(|e| format!("初始化同步状态表失败: {e}"))?;
        // Migrate existing spaces/*.db safely to include `item_kind`, `segment_name`, and clear boundary columns.
        let sync_item_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(sync_items)")
            .and_then(|mut stmt| {
                stmt.query_map([], |r| r.get::<_, String>(1))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        if !sync_item_cols.iter().any(|c| c == "item_kind") {
            conn.execute(
                "ALTER TABLE sync_items ADD COLUMN item_kind TEXT NOT NULL DEFAULT 'pin'",
                [],
            )
            .map_err(|e| format!("迁移同步状态表 item_kind 失败: {e}"))?;
        }
        if !sync_item_cols.iter().any(|c| c == "segment_name") {
            conn.execute("ALTER TABLE sync_items ADD COLUMN segment_name TEXT", [])
                .map_err(|e| format!("迁移同步状态表 segment_name 失败: {e}"))?;
        }
        let sync_meta_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(sync_meta)")
            .and_then(|mut stmt| {
                stmt.query_map([], |r| r.get::<_, String>(1))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        if !sync_meta_cols.iter().any(|c| c == "cloud_cleared_at_ms") {
            conn.execute(
                "ALTER TABLE sync_meta ADD COLUMN cloud_cleared_at_ms INTEGER",
                [],
            )
            .map_err(|e| format!("迁移同步元数据 cloud_cleared_at_ms 失败: {e}"))?;
        }
        if !sync_meta_cols
            .iter()
            .any(|c| c == "cloud_cleared_max_local_id")
        {
            conn.execute(
                "ALTER TABLE sync_meta ADD COLUMN cloud_cleared_max_local_id INTEGER",
                [],
            )
            .map_err(|e| format!("迁移同步元数据 cloud_cleared_max_local_id 失败: {e}"))?;
        }
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_sync_items_hash ON sync_items(content_hash, item_kind)",
            [],
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600));
        }

        let existing: Option<(String, String, String)> = conn
            .query_row(
                "SELECT space_id, account_key, device_id FROM sync_meta WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| format!("读取同步元数据失败: {e}"))?;

        let device_id = match existing {
            Some((s, a, dev)) if s == space_id && a == account_key => dev,
            _ => {
                let dev = random_hex(8)?;
                conn.execute(
                    "INSERT OR REPLACE INTO sync_meta
                     (id, version, space_id, account_key, device_id, next_seq, lamport, last_sync_at_ms)
                     VALUES (1, ?1, ?2, ?3, ?4, 1, 0, NULL)",
                    params![SYNC_FORMAT_VERSION as i64, space_id, account_key, dev],
                )
                .map_err(|e| format!("初始化同步元数据失败: {e}"))?;
                dev
            }
        };

        Ok(Self {
            conn,
            db_path,
            space_id: space_id.to_string(),
            account_key: account_key.to_string(),
            device_id,
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn space_id(&self) -> &str {
        &self.space_id
    }

    pub fn account_key(&self) -> &str {
        &self.account_key
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn next_seq(&self) -> Result<u64, String> {
        let v: i64 = self
            .conn
            .query_row("SELECT next_seq FROM sync_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .map_err(|e| format!("读取同步序号失败: {e}"))?;
        Ok(v.max(1) as u64)
    }

    pub fn last_sync_at_ms(&self) -> Option<i64> {
        self.conn
            .query_row(
                "SELECT last_sync_at_ms FROM sync_meta WHERE id = 1",
                [],
                |r| r.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
    }

    pub fn pending_outbox_count(&self) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0)
            .max(0) as usize
    }

    pub fn active_synced_count(&self) -> usize {
        self.synced_counts().pinned
    }

    pub fn cloud_clear_boundary(&self) -> (i64, i64) {
        self.conn
            .query_row(
                "SELECT COALESCE(cloud_cleared_at_ms, 0), COALESCE(cloud_cleared_max_local_id, 0)
                 FROM sync_meta WHERE id = 1",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .unwrap_or((0, 0))
    }

    pub fn synced_counts(&self) -> SyncedCounts {
        let pinned = self
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT local_item_id) FROM sync_items WHERE item_kind = 'pin' AND pinned = 1 AND uploaded = 1 AND local_item_id > 0",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize;
        let history = self
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT local_item_id) FROM sync_items WHERE item_kind = 'history_text' AND uploaded = 1 AND local_item_id > 0",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize;
        let images = self
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT local_item_id) FROM sync_items WHERE item_kind = 'image' AND uploaded = 1 AND local_item_id > 0",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize;
        SyncedCounts {
            pinned,
            history,
            images,
        }
    }

    pub fn is_segment_applied(&self, file_name: &str) -> Result<bool, String> {
        let hit: i64 = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_applied_segments WHERE file_name = ?1)",
                params![file_name],
                |r| r.get(0),
            )
            .map_err(|e| format!("检查已应用分片失败: {e}"))?;
        Ok(hit != 0)
    }

    pub fn mark_segment_applied(&mut self, file_name: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO sync_applied_segments (file_name) VALUES (?1)",
                params![file_name],
            )
            .map_err(|e| format!("标记分片已应用失败: {e}"))?;
        Ok(())
    }

    pub fn set_last_sync_at_ms(&mut self, ts: i64) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE sync_meta SET last_sync_at_ms = ?1 WHERE id = 1",
                params![ts],
            )
            .map_err(|e| format!("更新上次同步时间失败: {e}"))?;
        Ok(())
    }

    pub fn observe_clock(&mut self, remote: &LamportClock) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE sync_meta SET lamport = MAX(lamport, ?1) WHERE id = 1",
                params![remote.counter as i64],
            )
            .map_err(|e| format!("推进逻辑时钟失败: {e}"))?;
        Ok(())
    }

    /// Enqueues a reference-only `Pin` op for `local_item_id` inside one transaction.
    /// Returns `Ok(false)` if `local_item_id` already has an active synced pin mapping.
    pub fn enqueue_pin_ref(
        &mut self,
        local_item_id: i64,
        content_hash: &str,
    ) -> Result<bool, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启置顶入队事务失败: {e}"))?;

        let already_active: i64 = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_items WHERE local_item_id = ?1 AND pinned = 1)",
                params![local_item_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("检查置顶映射失败: {e}"))?;
        if already_active != 0 {
            return Ok(false);
        }

        let sync_id = random_hex(16)?;
        let clock = next_clock_in_tx(&tx, &self.device_id)?;
        tx.execute(
            "INSERT INTO sync_items
             (sync_id, local_item_id, content_hash, item_kind, pinned, owned_by_sync, uploaded, clock_counter, clock_device)
             VALUES (?1, ?2, ?3, 'pin', 1, 0, 0, ?4, ?5)",
            params![
                sync_id,
                local_item_id,
                content_hash,
                clock.counter as i64,
                clock.device_id
            ],
        )
        .map_err(|e| format!("写入置顶映射失败: {e}"))?;
        tx.execute(
            "INSERT INTO sync_outbox (sync_id, op_kind, local_item_id, clock_counter, clock_device)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                sync_id,
                OutboxOpKind::Pin.as_str(),
                local_item_id,
                clock.counter as i64,
                clock.device_id
            ],
        )
        .map_err(|e| format!("写入置顶待发队列失败: {e}"))?;
        tx.commit()
            .map_err(|e| format!("提交置顶入队事务失败: {e}"))?;
        Ok(true)
    }

    /// Enqueues a reference-only `HistoryText` op, deduplicating by both `local_item_id` and
    /// `content_hash` so already-synced text/links are never uploaded twice.
    pub fn enqueue_history_text_ref(
        &mut self,
        local_item_id: i64,
        content_hash: &str,
    ) -> Result<bool, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启文本历史入队事务失败: {e}"))?;

        let already_exists: i64 = tx
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sync_items
                    WHERE (local_item_id = ?1 AND local_item_id > 0)
                       OR (content_hash = ?2 AND item_kind IN ('pin', 'history_text'))
                )",
                params![local_item_id, content_hash],
                |r| r.get(0),
            )
            .map_err(|e| format!("检查文本历史去重失败: {e}"))?;
        if already_exists != 0 {
            return Ok(false);
        }

        let sync_id = random_hex(16)?;
        let clock = next_clock_in_tx(&tx, &self.device_id)?;
        tx.execute(
            "INSERT INTO sync_items
             (sync_id, local_item_id, content_hash, item_kind, pinned, owned_by_sync, uploaded, clock_counter, clock_device)
             VALUES (?1, ?2, ?3, 'history_text', 0, 0, 0, ?4, ?5)",
            params![
                sync_id,
                local_item_id,
                content_hash,
                clock.counter as i64,
                clock.device_id
            ],
        )
        .map_err(|e| format!("写入文本历史映射失败: {e}"))?;
        tx.execute(
            "INSERT INTO sync_outbox (sync_id, op_kind, local_item_id, clock_counter, clock_device)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                sync_id,
                OutboxOpKind::HistoryText.as_str(),
                local_item_id,
                clock.counter as i64,
                clock.device_id
            ],
        )
        .map_err(|e| format!("写入文本历史待发队列失败: {e}"))?;
        tx.commit()
            .map_err(|e| format!("提交文本历史入队事务失败: {e}"))?;
        Ok(true)
    }

    /// Enqueues a reference-only `Image` op, strictly deduplicating by `content_hash` so
    /// identical screenshots are never uploaded more than once.
    pub fn enqueue_image_ref(
        &mut self,
        local_item_id: i64,
        content_hash: &str,
    ) -> Result<bool, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启图片入队事务失败: {e}"))?;

        let already_exists: i64 = tx
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sync_items
                    WHERE item_kind = 'image'
                      AND ((local_item_id = ?1 AND local_item_id > 0) OR content_hash = ?2)
                )",
                params![local_item_id, content_hash],
                |r| r.get(0),
            )
            .map_err(|e| format!("检查图片去重失败: {e}"))?;
        if already_exists != 0 {
            return Ok(false);
        }

        let sync_id = random_hex(16)?;
        let clock = next_clock_in_tx(&tx, &self.device_id)?;
        tx.execute(
            "INSERT INTO sync_items
             (sync_id, local_item_id, content_hash, item_kind, pinned, owned_by_sync, uploaded, clock_counter, clock_device)
             VALUES (?1, ?2, ?3, 'image', 0, 0, 0, ?4, ?5)",
            params![
                sync_id,
                local_item_id,
                content_hash,
                clock.counter as i64,
                clock.device_id
            ],
        )
        .map_err(|e| format!("写入图片映射失败: {e}"))?;
        tx.execute(
            "INSERT INTO sync_outbox (sync_id, op_kind, local_item_id, clock_counter, clock_device)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                sync_id,
                OutboxOpKind::Image.as_str(),
                local_item_id,
                clock.counter as i64,
                clock.device_id
            ],
        )
        .map_err(|e| format!("写入图片待发队列失败: {e}"))?;
        tx.commit()
            .map_err(|e| format!("提交图片入队事务失败: {e}"))?;
        Ok(true)
    }

    /// Unpins ALL active `sync_id`s mapped to `local_item_id` (handles concurrent same-body pins).
    /// Offline cancellation: if a pin was never uploaded yet, cancels its outbox row completely.
    pub fn enqueue_unpin_for_local(&mut self, local_item_id: i64) -> Result<bool, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启取消置顶入队事务失败: {e}"))?;

        let active: Vec<(String, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT sync_id, uploaded FROM sync_items WHERE local_item_id = ?1 AND pinned = 1",
                )
                .map_err(|e| format!("查询活跃同步映射失败: {e}"))?;
            let rows = stmt
                .query_map(params![local_item_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| format!("读取活跃同步映射失败: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("解析活跃同步映射失败: {e}"))?;
            rows
        };

        if active.is_empty() {
            return Ok(false);
        }

        let mut queued_remote = false;
        for (sync_id, uploaded) in active {
            // Cancel any unsent pin in outbox immediately.
            tx.execute(
                "DELETE FROM sync_outbox WHERE sync_id = ?1 AND op_kind = 'pin'",
                params![sync_id],
            )
            .map_err(|e| format!("取消未发置顶失败: {e}"))?;

            if uploaded == 0 {
                tx.execute(
                    "DELETE FROM sync_items WHERE sync_id = ?1",
                    params![sync_id],
                )
                .map_err(|e| format!("清理未上传映射失败: {e}"))?;
            } else {
                let clock = next_clock_in_tx(&tx, &self.device_id)?;
                tx.execute(
                    "UPDATE sync_items SET pinned = 0, clock_counter = ?1, clock_device = ?2 WHERE sync_id = ?3",
                    params![clock.counter as i64, clock.device_id, sync_id],
                )
                .map_err(|e| format!("更新取消置顶映射失败: {e}"))?;
                upsert_unpin_in_tx(&tx, &sync_id, &clock)?;
                tx.execute(
                    "INSERT INTO sync_outbox (sync_id, op_kind, local_item_id, clock_counter, clock_device)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        sync_id,
                        OutboxOpKind::Unpin.as_str(),
                        local_item_id,
                        clock.counter as i64,
                        clock.device_id
                    ],
                )
                .map_err(|e| format!("写入取消置顶队列失败: {e}"))?;
                queued_remote = true;
            }
        }

        tx.commit()
            .map_err(|e| format!("提交取消置顶入队事务失败: {e}"))?;
        Ok(queued_remote)
    }

    /// Local-only delete: cancels any unsent local pins and detaches `local_item_id`,
    /// NEVER enqueuing a remote `DeleteEverywhere` that would wipe other devices.
    pub fn detach_local_only_delete(&mut self, local_item_id: i64) -> Result<(), String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启本地删除解绑事务失败: {e}"))?;
        tx.execute(
            "DELETE FROM sync_outbox WHERE local_item_id = ?1 AND op_kind IN ('pin', 'history_text', 'image')",
            params![local_item_id],
        )
        .map_err(|e| format!("取消未发同步项失败: {e}"))?;
        tx.execute(
            "DELETE FROM sync_items WHERE local_item_id = ?1 AND uploaded = 0",
            params![local_item_id],
        )
        .map_err(|e| format!("删除未上传映射失败: {e}"))?;
        tx.execute(
            "UPDATE sync_items SET local_item_id = -1, pinned = 0 WHERE local_item_id = ?1",
            params![local_item_id],
        )
        .map_err(|e| format!("解绑本机删除映射失败: {e}"))?;
        tx.commit()
            .map_err(|e| format!("提交本地删除解绑事务失败: {e}"))?;
        Ok(())
    }

    /// Explicit "Delete Everywhere": cancels unsent pins cleanly (so offline-deleted text is
    /// NEVER uploaded), and enqueues `DeleteEverywhere` tombstones ONLY for already-uploaded items.
    pub fn enqueue_delete_everywhere_for_local(
        &mut self,
        local_item_id: i64,
    ) -> Result<bool, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启全端删除入队事务失败: {e}"))?;

        let active: Vec<(String, i64)> = {
            let mut stmt = tx
                .prepare("SELECT sync_id, uploaded FROM sync_items WHERE local_item_id = ?1")
                .map_err(|e| format!("查询待删映射失败: {e}"))?;
            let rows = stmt
                .query_map(params![local_item_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| format!("读取待删映射失败: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("解析待删映射失败: {e}"))?;
            rows
        };

        if active.is_empty() {
            return Ok(false);
        }

        let mut queued_remote = false;
        for (sync_id, uploaded) in active {
            // Always drop any unsent Pin/Unpin for this sync_id so deleted plaintext is never uploaded.
            tx.execute(
                "DELETE FROM sync_outbox WHERE sync_id = ?1",
                params![sync_id],
            )
            .map_err(|e| format!("清理已删条目的待发队列失败: {e}"))?;
            tx.execute(
                "DELETE FROM sync_items WHERE sync_id = ?1",
                params![sync_id],
            )
            .map_err(|e| format!("删除同步映射失败: {e}"))?;

            if uploaded != 0 {
                let clock = next_clock_in_tx(&tx, &self.device_id)?;
                upsert_tombstone_in_tx(&tx, &sync_id, &clock)?;
                tx.execute(
                    "INSERT INTO sync_outbox (sync_id, op_kind, local_item_id, clock_counter, clock_device)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        sync_id,
                        OutboxOpKind::DeleteEverywhere.as_str(),
                        local_item_id,
                        clock.counter as i64,
                        clock.device_id
                    ],
                )
                .map_err(|e| format!("写入全端删除队列失败: {e}"))?;
                queued_remote = true;
            }
        }

        tx.commit()
            .map_err(|e| format!("提交全端删除入队事务失败: {e}"))?;
        Ok(queued_remote)
    }

    pub fn load_outbox(&self) -> Result<Vec<OutboxEntry>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, sync_id, op_kind, local_item_id, clock_counter, clock_device
                 FROM sync_outbox ORDER BY id ASC",
            )
            .map_err(|e| format!("准备读取待发队列失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(|e| format!("查询待发队列失败: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("解析待发队列失败: {e}"))?;

        let mut out = Vec::with_capacity(rows.len());
        for (id, sync_id, kind_raw, local_item_id, counter, device_id) in rows {
            if let Some(op_kind) = OutboxOpKind::parse(&kind_raw) {
                out.push(OutboxEntry {
                    id,
                    sync_id,
                    op_kind,
                    local_item_id,
                    clock: LamportClock {
                        counter: counter.max(0) as u64,
                        device_id,
                    },
                });
            }
        }
        Ok(out)
    }

    pub fn remove_stale_outbox_entries(&mut self, ids: &[i64]) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启清理失效队列事务失败: {e}"))?;
        for &id in ids {
            let sid: Option<String> = tx
                .query_row(
                    "SELECT sync_id FROM sync_outbox WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("读取失效待发项映射失败: {e}"))?;
            tx.execute("DELETE FROM sync_outbox WHERE id = ?1", params![id])
                .map_err(|e| format!("删除失效待发项失败: {e}"))?;
            if let Some(sync_id) = sid {
                tx.execute(
                    "DELETE FROM sync_items WHERE sync_id = ?1 AND uploaded = 0",
                    params![sync_id],
                )
                .map_err(|e| format!("清理未上传映射失败: {e}"))?;
            }
        }
        tx.commit()
            .map_err(|e| format!("提交清理失效队列事务失败: {e}"))?;
        Ok(())
    }

    pub fn commit_pushed_batch(
        &mut self,
        outbox_ids: &[i64],
        uploaded_pin_sync_ids: &[String],
        segment_file_name: &str,
        next_seq: u64,
        synced_at_ms: i64,
    ) -> Result<(), String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启推送提交事务失败: {e}"))?;
        for &id in outbox_ids {
            tx.execute("DELETE FROM sync_outbox WHERE id = ?1", params![id])
                .map_err(|e| format!("清理已推送待发项失败: {e}"))?;
        }
        for sid in uploaded_pin_sync_ids {
            tx.execute(
                "UPDATE sync_items SET uploaded = 1, segment_name = ?1 WHERE sync_id = ?2",
                params![segment_file_name, sid],
            )
            .map_err(|e| format!("更新已上传标记失败: {e}"))?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO sync_applied_segments (file_name) VALUES (?1)",
            params![segment_file_name],
        )
        .map_err(|e| format!("记录已推送分片失败: {e}"))?;
        tx.execute(
            "UPDATE sync_meta SET next_seq = ?1, last_sync_at_ms = ?2 WHERE id = 1",
            params![next_seq as i64, synced_at_ms],
        )
        .map_err(|e| format!("更新同步序号失败: {e}"))?;
        tx.commit().map_err(|e| format!("提交推送事务失败: {e}"))?;
        Ok(())
    }

    /// Trims uploaded `sync_items` rows of a bounded history kind (`HistoryText` or `Image`)
    /// down to the newest `max_keep` entries without touching local clipboard history.
    /// Returns any locally-authored segment file names that became completely unreferenced
    /// so the caller can prune obsolete cloud segments.
    pub fn prune_bounded_history_kind(
        &mut self,
        kind: SyncItemKind,
        max_keep: usize,
    ) -> Result<Vec<String>, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启历史滚动窗口裁剪事务失败: {e}"))?;
        let excess: Vec<(String, Option<String>)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT sync_id, segment_name
                     FROM sync_items
                     WHERE item_kind = ?1 AND uploaded = 1
                     ORDER BY clock_counter DESC, rowid DESC
                     LIMIT -1 OFFSET ?2",
                )
                .map_err(|e| format!("查询超窗历史映射失败: {e}"))?;
            let rows = stmt
                .query_map(params![kind.as_str(), max_keep as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .map_err(|e| format!("读取超窗历史映射失败: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("解析超窗历史映射失败: {e}"))?;
            rows
        };
        if excess.is_empty() {
            return Ok(Vec::new());
        }
        let mut candidate_segments = std::collections::HashSet::new();
        for (sid, seg_opt) in excess {
            tx.execute("DELETE FROM sync_items WHERE sync_id = ?1", params![sid])
                .map_err(|e| format!("裁剪超窗历史映射失败: {e}"))?;
            if let Some(seg) = seg_opt {
                if !seg.is_empty() {
                    candidate_segments.insert(seg);
                }
            }
        }
        let mut obsolete_segments = Vec::new();
        for seg in candidate_segments {
            let still_used: i64 = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync_items WHERE segment_name = ?1)",
                    params![seg],
                    |r| r.get(0),
                )
                .map_err(|e| format!("检查历史分片剩余引用失败: {e}"))?;
            if still_used == 0 {
                obsolete_segments.push(seg);
            }
        }
        tx.commit()
            .map_err(|e| format!("提交历史滚动窗口裁剪事务失败: {e}"))?;
        Ok(obsolete_segments)
    }

    pub fn get_tombstone(&self, sync_id: &str) -> Result<Option<LamportClock>, String> {
        self.conn
            .query_row(
                "SELECT clock_counter, clock_device FROM sync_tombstones WHERE sync_id = ?1",
                params![sync_id],
                |r| {
                    Ok(LamportClock {
                        counter: r.get::<_, i64>(0)?.max(0) as u64,
                        device_id: r.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("查询墓碑失败: {e}"))
    }

    pub fn record_tombstone(&mut self, sync_id: &str, clock: &LamportClock) -> Result<(), String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启墓碑事务失败: {e}"))?;
        upsert_tombstone_in_tx(&tx, sync_id, clock)?;
        tx.commit().map_err(|e| format!("提交墓碑事务失败: {e}"))?;
        Ok(())
    }

    pub fn get_unpin_clock(&self, sync_id: &str) -> Result<Option<LamportClock>, String> {
        self.conn
            .query_row(
                "SELECT clock_counter, clock_device FROM sync_unpins WHERE sync_id = ?1",
                params![sync_id],
                |r| {
                    Ok(LamportClock {
                        counter: r.get::<_, i64>(0)?.max(0) as u64,
                        device_id: r.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("查询取消置顶版本失败: {e}"))
    }

    pub fn record_unpin_clock(
        &mut self,
        sync_id: &str,
        clock: &LamportClock,
    ) -> Result<(), String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启取消置顶版本事务失败: {e}"))?;
        upsert_unpin_in_tx(&tx, sync_id, clock)?;
        tx.commit()
            .map_err(|e| format!("提交取消置顶版本事务失败: {e}"))?;
        Ok(())
    }

    pub fn get_item(&self, sync_id: &str) -> Result<Option<SyncedItemRow>, String> {
        self.conn
            .query_row(
                "SELECT sync_id, local_item_id, content_hash, item_kind, pinned, owned_by_sync, uploaded, clock_counter, clock_device
                 FROM sync_items WHERE sync_id = ?1",
                params![sync_id],
                |r| {
                    let kind_raw: String = r.get(3)?;
                    Ok(SyncedItemRow {
                        sync_id: r.get(0)?,
                        local_item_id: r.get(1)?,
                        content_hash: r.get(2)?,
                        item_kind: SyncItemKind::parse(&kind_raw),
                        pinned: r.get::<_, i64>(4)? != 0,
                        owned_by_sync: r.get::<_, i64>(5)? != 0,
                        uploaded: r.get::<_, i64>(6)? != 0,
                        last_clock: LamportClock {
                            counter: r.get::<_, i64>(7)?.max(0) as u64,
                            device_id: r.get(8)?,
                        },
                    })
                },
            )
            .optional()
            .map_err(|e| format!("查询同步映射失败: {e}"))
    }

    pub fn upsert_remote_item(&mut self, row: &SyncedItemRow) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO sync_items
                 (sync_id, local_item_id, content_hash, item_kind, pinned, owned_by_sync, uploaded, clock_counter, clock_device)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    row.sync_id,
                    row.local_item_id,
                    row.content_hash,
                    row.item_kind.as_str(),
                    i64::from(row.pinned),
                    i64::from(row.owned_by_sync),
                    i64::from(row.uploaded),
                    row.last_clock.counter as i64,
                    row.last_clock.device_id
                ],
            )
            .map_err(|e| format!("保存远端映射失败: {e}"))?;
        Ok(())
    }

    pub fn mark_item_unpinned(
        &mut self,
        sync_id: &str,
        clock: &LamportClock,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE sync_items SET pinned = 0, clock_counter = ?1, clock_device = ?2 WHERE sync_id = ?3",
                params![clock.counter as i64, clock.device_id, sync_id],
            )
            .map_err(|e| format!("更新远端取消置顶失败: {e}"))?;
        Ok(())
    }

    pub fn remove_item(&mut self, sync_id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM sync_items WHERE sync_id = ?1",
                params![sync_id],
            )
            .map_err(|e| format!("删除同步映射失败: {e}"))?;
        Ok(())
    }

    pub fn count_other_active_refs(
        &self,
        local_item_id: i64,
        exclude_sync_id: &str,
    ) -> Result<usize, String> {
        let c: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sync_items
                 WHERE local_item_id = ?1 AND pinned = 1 AND sync_id != ?2",
                params![local_item_id, exclude_sync_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("统计其他同步引用失败: {e}"))?;
        Ok(c.max(0) as usize)
    }

    pub fn reset_after_cloud_clear(&mut self, ts: i64, max_local_id: i64) -> Result<(), String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("开启云端清空重置事务失败: {e}"))?;
        tx.execute_batch(
            "DELETE FROM sync_applied_segments;
             DELETE FROM sync_items;
             DELETE FROM sync_tombstones;
             DELETE FROM sync_unpins;
             DELETE FROM sync_outbox;",
        )
        .map_err(|e| format!("重置同步状态失败: {e}"))?;
        tx.execute(
            "UPDATE sync_meta
             SET last_sync_at_ms = ?1,
                 cloud_cleared_at_ms = ?1,
                 cloud_cleared_max_local_id = ?2
             WHERE id = 1",
            params![ts, max_local_id],
        )
        .map_err(|e| format!("更新清空时间失败: {e}"))?;
        tx.commit()
            .map_err(|e| format!("提交云端清空重置事务失败: {e}"))?;
        Ok(())
    }
}

fn next_clock_in_tx(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
) -> Result<LamportClock, String> {
    tx.execute(
        "UPDATE sync_meta SET lamport = lamport + 1 WHERE id = 1",
        [],
    )
    .map_err(|e| format!("递增逻辑时钟失败: {e}"))?;
    let counter: i64 = tx
        .query_row("SELECT lamport FROM sync_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .map_err(|e| format!("读取逻辑时钟失败: {e}"))?;
    Ok(LamportClock {
        counter: counter.max(1) as u64,
        device_id: device_id.to_string(),
    })
}

fn upsert_tombstone_in_tx(
    tx: &rusqlite::Transaction<'_>,
    sync_id: &str,
    clock: &LamportClock,
) -> Result<(), String> {
    let existing: Option<LamportClock> = tx
        .query_row(
            "SELECT clock_counter, clock_device FROM sync_tombstones WHERE sync_id = ?1",
            params![sync_id],
            |r| {
                Ok(LamportClock {
                    counter: r.get::<_, i64>(0)?.max(0) as u64,
                    device_id: r.get(1)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("读取墓碑失败: {e}"))?;
    if existing.as_ref().is_none_or(|prev| clock > prev) {
        tx.execute(
            "INSERT OR REPLACE INTO sync_tombstones (sync_id, clock_counter, clock_device)
             VALUES (?1, ?2, ?3)",
            params![sync_id, clock.counter as i64, clock.device_id],
        )
        .map_err(|e| format!("写入墓碑失败: {e}"))?;
    }
    Ok(())
}

fn upsert_unpin_in_tx(
    tx: &rusqlite::Transaction<'_>,
    sync_id: &str,
    clock: &LamportClock,
) -> Result<(), String> {
    let existing: Option<LamportClock> = tx
        .query_row(
            "SELECT clock_counter, clock_device FROM sync_unpins WHERE sync_id = ?1",
            params![sync_id],
            |r| {
                Ok(LamportClock {
                    counter: r.get::<_, i64>(0)?.max(0) as u64,
                    device_id: r.get(1)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("读取取消置顶版本失败: {e}"))?;
    if existing.as_ref().is_none_or(|prev| clock > prev) {
        tx.execute(
            "INSERT OR REPLACE INTO sync_unpins (sync_id, clock_counter, clock_device)
             VALUES (?1, ?2, ?3)",
            params![sync_id, clock.counter as i64, clock.device_id],
        )
        .map_err(|e| format!("写入取消置顶版本失败: {e}"))?;
    }
    Ok(())
}
