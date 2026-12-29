use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpui::Waker;
use sha2::{Digest, Sha256};

use crate::contracts::{
    now_ms, AppSettings, ItemKind, SyncProvider, SyncRuntimeSnapshot, SyncSettings,
    SYNC_MAX_HISTORY_TEXT_BYTES, SYNC_MAX_HISTORY_TEXT_COUNT, SYNC_MAX_IMAGE_BYTES,
    SYNC_MAX_IMAGE_COUNT,
};
use crate::storage::ClipboardStore;
use crate::sync::crypto::{random_hex, DecryptError, MasterKey, SegmentCipher};
use crate::sync::protocol::{
    OutboxOpKind, SegmentClass, SyncImageMeta, SyncImageSegment, SyncItemKind, SyncOp,
    SyncPayloadKind, SyncSegment, SyncStateStore, SyncedCounts, SyncedItemRow, SYNC_FORMAT_VERSION,
};
use crate::sync::secrets::{
    PlatformSecretStore, SecretStore, SECRET_GOOGLE_TOKENS, SECRET_SYNC_KEY_GOOGLE,
    SECRET_SYNC_KEY_ICLOUD,
};
use crate::sync::transport::{
    probe_macos_icloud_sync_dir, resolve_google_client_id, resolve_google_client_secret,
    run_google_oauth_pkce_flow, GoogleDriveEndpoints, GoogleDriveTransport, GoogleOAuthTokens,
    ICloudTransport, SyncTransport, SyncTransportError,
};
use crate::sync::SyncDiagnostics;

/// Unified space identifier shared across devices signed into the same Google Drive / iCloud account.
/// Cross-account isolation comes from each provider's per-account storage; local DBs are isolated
/// by `(provider_tag, account_key, mode_tag)`.
pub const DEFAULT_SYNC_SPACE_ID: &str = "cliplyv1";

const MAX_SEGMENT_PLAINTEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_SINGLE_OP_PLAINTEXT_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct SyncCycleReport {
    pub pulled_segments: usize,
    pub applied_ops: usize,
    pub pushed_segments: usize,
    pub pushed_ops: usize,
    pub local_mutated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncScope {
    pub pinned: bool,
    pub history: bool,
    pub images: bool,
}

impl Default for SyncScope {
    fn default() -> Self {
        Self {
            pinned: true,
            history: true,
            images: false,
        }
    }
}

impl SyncScope {
    pub fn from_settings(s: &SyncSettings) -> Self {
        Self {
            pinned: s.sync_pinned,
            history: s.sync_history,
            images: s.sync_images,
        }
    }

    pub fn any(self) -> bool {
        self.pinned || self.history || self.images
    }
}

/// Core deterministic sync engine decoupled from UI/threads so offline, multi-device,
/// conflict, tombstone, out-of-order, cancellation, iCloud, and mock-HTTP tests exercise
/// the exact production algorithm.
pub struct SyncEngine {
    store: ClipboardStore,
    transport: Arc<dyn SyncTransport>,
    cipher: SegmentCipher,
    state: SyncStateStore,
    scope: SyncScope,
    diagnostics: Arc<SyncDiagnostics>,
}

impl SyncEngine {
    pub fn open(
        store: ClipboardStore,
        transport: Arc<dyn SyncTransport>,
        cipher: SegmentCipher,
        space_id: &str,
        diagnostics: Arc<SyncDiagnostics>,
    ) -> Result<Self, String> {
        let mode_tag = cipher.mode_tag();
        Self::open_isolated(
            store,
            transport,
            cipher,
            "default",
            &mode_tag,
            space_id,
            diagnostics,
        )
    }

    pub fn open_isolated(
        store: ClipboardStore,
        transport: Arc<dyn SyncTransport>,
        cipher: SegmentCipher,
        provider_tag: &str,
        account_key: &str,
        space_id: &str,
        diagnostics: Arc<SyncDiagnostics>,
    ) -> Result<Self, String> {
        diagnostics.engine_inits.fetch_add(1, Ordering::AcqRel);
        diagnostics.state_file_reads.fetch_add(1, Ordering::AcqRel);
        let state = SyncStateStore::open(store.data_dir(), provider_tag, account_key, space_id)?;
        Ok(Self {
            store,
            transport,
            cipher,
            state,
            scope: SyncScope::default(),
            diagnostics,
        })
    }

    pub fn set_scope(&mut self, scope: SyncScope) {
        self.scope = scope;
    }

    pub fn scope(&self) -> SyncScope {
        self.scope
    }

    pub fn state(&self) -> &SyncStateStore {
        &self.state
    }

    pub fn device_id(&self) -> &str {
        self.state.device_id()
    }

    pub fn space_id(&self) -> &str {
        self.state.space_id()
    }

    pub fn pending_ops_count(&self) -> usize {
        self.state.pending_outbox_count()
    }

    pub fn active_synced_count(&self) -> usize {
        self.state.active_synced_count()
    }

    pub fn synced_counts(&self) -> SyncedCounts {
        self.state.synced_counts()
    }

    pub fn enqueue_local_pin(&mut self, local_item_id: i64) -> Result<bool, String> {
        if !self.scope.pinned {
            return Ok(false);
        }
        let Some(detail) = self.store.detail(local_item_id)? else {
            return Ok(false);
        };
        if !detail.summary.pinned {
            return Ok(false);
        }
        if SyncPayloadKind::from_item_kind(detail.summary.kind).is_none() {
            return Ok(false);
        }
        let Some(ref plain_text) = detail.text else {
            return Ok(false);
        };
        if plain_text.is_empty() {
            return Ok(false);
        }
        self.state
            .enqueue_pin_ref(local_item_id, &detail.summary.content_hash)
    }

    pub fn enqueue_local_captured(&mut self, local_item_id: i64) -> Result<bool, String> {
        let Some(detail) = self.store.detail(local_item_id)? else {
            return Ok(false);
        };
        match detail.summary.kind {
            ItemKind::Text | ItemKind::Link => {
                if detail.summary.pinned {
                    if self.scope.pinned {
                        return self.enqueue_local_pin(local_item_id);
                    }
                    return Ok(false);
                }
                if !self.scope.history {
                    return Ok(false);
                }
                let Some(ref plain_text) = detail.text else {
                    return Ok(false);
                };
                if plain_text.is_empty() || plain_text.len() > SYNC_MAX_HISTORY_TEXT_BYTES {
                    return Ok(false);
                }
                self.state
                    .enqueue_history_text_ref(local_item_id, &detail.summary.content_hash)
            }
            ItemKind::Image => {
                if !self.scope.images {
                    return Ok(false);
                }
                if detail.summary.byte_size == 0
                    || detail.summary.byte_size > SYNC_MAX_IMAGE_BYTES as u64
                {
                    return Ok(false);
                }
                self.state
                    .enqueue_image_ref(local_item_id, &detail.summary.content_hash)
            }
            ItemKind::File => Ok(false),
        }
    }

    pub fn enqueue_local_unpin(&mut self, local_item_id: i64) -> Result<bool, String> {
        self.state.enqueue_unpin_for_local(local_item_id)
    }

    pub fn record_local_only_delete(&mut self, local_item_id: i64) -> Result<(), String> {
        self.state.detach_local_only_delete(local_item_id)
    }

    pub fn enqueue_local_delete_everywhere(&mut self, local_item_id: i64) -> Result<bool, String> {
        self.state
            .enqueue_delete_everywhere_for_local(local_item_id)
    }

    fn is_before_cloud_clear(&self, local_id: i64, last_used_at_ms: i64) -> bool {
        let (cleared_at, cleared_max_id) = self.state.cloud_clear_boundary();
        if cleared_at == 0 && cleared_max_id == 0 {
            return false;
        }
        local_id <= cleared_max_id && last_used_at_ms <= cleared_at
    }

    pub fn enqueue_existing_pinned(&mut self) -> Result<usize, String> {
        let pinned = self.store.list_pinned_text_items()?;
        let mut added = 0usize;
        for rec in pinned {
            if self.is_before_cloud_clear(rec.id, rec.last_used_at_ms) {
                continue;
            }
            if SyncPayloadKind::from_item_kind(rec.kind).is_none() || rec.plain_text.is_empty() {
                continue;
            }
            if self.state.enqueue_pin_ref(rec.id, &rec.content_hash)? {
                added += 1;
            }
        }
        Ok(added)
    }

    pub fn enqueue_existing_history_text(&mut self) -> Result<usize, String> {
        let recent = self
            .store
            .list_recent_text_items(SYNC_MAX_HISTORY_TEXT_COUNT, SYNC_MAX_HISTORY_TEXT_BYTES)?;
        let mut added = 0usize;
        for rec in recent {
            if self.is_before_cloud_clear(rec.id, rec.last_used_at_ms) {
                continue;
            }
            if SyncPayloadKind::from_item_kind(rec.kind).is_none() || rec.plain_text.is_empty() {
                continue;
            }
            if self
                .state
                .enqueue_history_text_ref(rec.id, &rec.content_hash)?
            {
                added += 1;
            }
        }
        Ok(added)
    }

    pub fn enqueue_existing_images(&mut self) -> Result<usize, String> {
        let recent = self
            .store
            .list_recent_image_items(SYNC_MAX_IMAGE_COUNT, SYNC_MAX_IMAGE_BYTES)?;
        let mut added = 0usize;
        for rec in recent {
            if self.is_before_cloud_clear(rec.id, rec.last_used_at_ms) {
                continue;
            }
            if self.state.enqueue_image_ref(rec.id, &rec.content_hash)? {
                added += 1;
            }
        }
        Ok(added)
    }

    pub fn enqueue_in_scope_existing(&mut self) -> Result<usize, String> {
        let mut added = 0usize;
        if self.scope.pinned {
            added = added.saturating_add(self.enqueue_existing_pinned()?);
        }
        if self.scope.history {
            added = added.saturating_add(self.enqueue_existing_history_text()?);
        }
        if self.scope.images {
            added = added.saturating_add(self.enqueue_existing_images()?);
        }
        Ok(added)
    }

    pub fn sync_once(
        &mut self,
        cancel: &AtomicBool,
    ) -> Result<SyncCycleReport, SyncTransportError> {
        let mut report = SyncCycleReport::default();
        if cancel.load(Ordering::Acquire) {
            return Ok(report);
        }

        // 1. Pull new remote immutable segments
        let remote_files = self.transport.list_segments(self.state.space_id())?;
        if cancel.load(Ordering::Acquire) {
            return Ok(report);
        }

        let mut remote_file_ids: std::collections::HashMap<String, String> =
            std::collections::HashMap::with_capacity(remote_files.len());
        let mut pending_control_or_pin = Vec::new();
        let mut pending_history = Vec::new();
        let mut pending_images = Vec::new();
        for f in remote_files {
            remote_file_ids.insert(f.name.clone(), f.file_id.clone());
            let Some(class) = SyncSegment::classify_for_space(&f.name, self.state.space_id())
            else {
                continue;
            };
            let wanted = match class {
                SegmentClass::Pinned => self.scope.pinned,
                SegmentClass::HistoryText => self.scope.history,
                SegmentClass::Image => self.scope.images,
                SegmentClass::Delete => self.scope.any(),
            };
            if !wanted {
                continue;
            }
            let applied = self
                .state
                .is_segment_applied(&f.name)
                .map_err(SyncTransportError::Fatal)?;
            if !applied {
                match class {
                    SegmentClass::Pinned | SegmentClass::Delete => {
                        pending_control_or_pin.push((class, f));
                    }
                    SegmentClass::HistoryText => pending_history.push(f),
                    SegmentClass::Image => pending_images.push(f),
                }
            }
        }

        // 1a. Pull pinned & cross-device delete segments (unbounded).
        for (_class, seg_info) in pending_control_or_pin {
            if cancel.load(Ordering::Acquire) {
                return Ok(report);
            }
            let envelope = self.transport.download_segment(&seg_info.file_id)?;
            if cancel.load(Ordering::Acquire) {
                return Ok(report);
            }
            let plaintext = self
                .cipher
                .open_segment(self.state.space_id(), &seg_info.name, &envelope)
                .map_err(|err| match err {
                    DecryptError::PasswordRequired => {
                        SyncTransportError::PasswordRequired(err.to_string())
                    }
                    DecryptError::WrongPassword => {
                        SyncTransportError::WrongPassword(err.to_string())
                    }
                    DecryptError::Corrupt(m) => SyncTransportError::Fatal(m),
                })?;

            let segment: SyncSegment = serde_json::from_slice(&plaintext)
                .map_err(|e| SyncTransportError::Fatal(format!("解析同步分片失败: {e}")))?;
            if segment.version != SYNC_FORMAT_VERSION || segment.space_id != self.state.space_id() {
                return Err(SyncTransportError::Fatal(
                    "同步分片版本或空间标识不匹配".to_string(),
                ));
            }

            let mut aborted_mid_segment = false;
            for op in segment.ops {
                if cancel.load(Ordering::Acquire) {
                    aborted_mid_segment = true;
                    break;
                }
                if self
                    .apply_remote_op(op)
                    .map_err(SyncTransportError::Fatal)?
                {
                    report.local_mutated = true;
                }
                report.applied_ops += 1;
            }
            if aborted_mid_segment {
                return Ok(report);
            }
            self.state
                .mark_segment_applied(&seg_info.name)
                .map_err(SyncTransportError::Fatal)?;
            report.pulled_segments += 1;
        }

        // 1b. Pull recent history text segments, enforcing the rolling SYNC_MAX_HISTORY_TEXT_COUNT window.
        if !pending_history.is_empty() {
            let mut decoded_history_segments: Vec<(String, Vec<SyncOp>)> =
                Vec::with_capacity(pending_history.len());
            for seg_info in pending_history {
                if cancel.load(Ordering::Acquire) {
                    return Ok(report);
                }
                let envelope = self.transport.download_segment(&seg_info.file_id)?;
                if cancel.load(Ordering::Acquire) {
                    return Ok(report);
                }
                let plaintext = self
                    .cipher
                    .open_segment(self.state.space_id(), &seg_info.name, &envelope)
                    .map_err(|err| match err {
                        DecryptError::PasswordRequired => {
                            SyncTransportError::PasswordRequired(err.to_string())
                        }
                        DecryptError::WrongPassword => {
                            SyncTransportError::WrongPassword(err.to_string())
                        }
                        DecryptError::Corrupt(m) => SyncTransportError::Fatal(m),
                    })?;
                let segment: SyncSegment = serde_json::from_slice(&plaintext)
                    .map_err(|e| SyncTransportError::Fatal(format!("解析同步分片失败: {e}")))?;
                if segment.version != SYNC_FORMAT_VERSION
                    || segment.space_id != self.state.space_id()
                {
                    return Err(SyncTransportError::Fatal(
                        "同步分片版本或空间标识不匹配".to_string(),
                    ));
                }
                decoded_history_segments.push((seg_info.name, segment.ops));
            }

            let mut all_hist_ops: Vec<SyncOp> = decoded_history_segments
                .iter()
                .flat_map(|(_, ops)| ops.iter().cloned())
                .collect();
            if all_hist_ops.len() > SYNC_MAX_HISTORY_TEXT_COUNT {
                all_hist_ops.sort_by(|a, b| {
                    let ta = match a {
                        SyncOp::HistoryTextUpsert { created_at_ms, .. }
                        | SyncOp::PinUpsert { created_at_ms, .. } => *created_at_ms,
                        _ => 0,
                    };
                    let tb = match b {
                        SyncOp::HistoryTextUpsert { created_at_ms, .. }
                        | SyncOp::PinUpsert { created_at_ms, .. } => *created_at_ms,
                        _ => 0,
                    };
                    ta.cmp(&tb).then_with(|| a.clock().cmp(b.clock()))
                });
                let drop_count = all_hist_ops.len() - SYNC_MAX_HISTORY_TEXT_COUNT;
                all_hist_ops.drain(..drop_count);
            }

            let mut aborted_mid_history = false;
            for op in all_hist_ops {
                if cancel.load(Ordering::Acquire) {
                    aborted_mid_history = true;
                    break;
                }
                if self
                    .apply_remote_op(op)
                    .map_err(SyncTransportError::Fatal)?
                {
                    report.local_mutated = true;
                }
                report.applied_ops += 1;
            }
            if aborted_mid_history {
                return Ok(report);
            }
            for (seg_name, _) in decoded_history_segments {
                self.state
                    .mark_segment_applied(&seg_name)
                    .map_err(SyncTransportError::Fatal)?;
                report.pulled_segments += 1;
            }
        }

        // 1c. Pull recent image segments, bounding new device intake to the newest SYNC_MAX_IMAGE_COUNT.
        if !pending_images.is_empty() {
            let skip_old = pending_images.len().saturating_sub(SYNC_MAX_IMAGE_COUNT);
            for seg_info in pending_images.drain(..skip_old) {
                self.state
                    .mark_segment_applied(&seg_info.name)
                    .map_err(SyncTransportError::Fatal)?;
            }
            for seg_info in pending_images {
                if cancel.load(Ordering::Acquire) {
                    return Ok(report);
                }
                let envelope = self.transport.download_segment(&seg_info.file_id)?;
                if cancel.load(Ordering::Acquire) {
                    return Ok(report);
                }
                let plaintext = self
                    .cipher
                    .open_segment(self.state.space_id(), &seg_info.name, &envelope)
                    .map_err(|err| match err {
                        DecryptError::PasswordRequired => {
                            SyncTransportError::PasswordRequired(err.to_string())
                        }
                        DecryptError::WrongPassword => {
                            SyncTransportError::WrongPassword(err.to_string())
                        }
                        DecryptError::Corrupt(m) => SyncTransportError::Fatal(m),
                    })?;
                let img_seg =
                    SyncImageSegment::decode(&plaintext).map_err(SyncTransportError::Fatal)?;
                if img_seg.meta.version != SYNC_FORMAT_VERSION
                    || img_seg.meta.space_id != self.state.space_id()
                {
                    return Err(SyncTransportError::Fatal(
                        "图片同步分片版本或空间标识不匹配".to_string(),
                    ));
                }
                if cancel.load(Ordering::Acquire) {
                    return Ok(report);
                }
                if self
                    .apply_remote_image_segment(img_seg)
                    .map_err(SyncTransportError::Fatal)?
                {
                    report.local_mutated = true;
                }
                report.applied_ops += 1;
                self.state
                    .mark_segment_applied(&seg_info.name)
                    .map_err(SyncTransportError::Fatal)?;
                report.pulled_segments += 1;
            }
        }

        if cancel.load(Ordering::Acquire) {
            return Ok(report);
        }

        // 2. Materialize & push reference-only outbox rows separated by class:
        //    - pin/unpin -> `cliply-seg-v1-...`
        //    - cross-device delete -> `cliply-del-v1-...` (applied by any active scope)
        //    - recent history text -> `cliply-hist-v1-...`
        //    - binary PNG image -> one `cliply-img-v1-...` per image (zero base64 bloat)
        let outbox = self
            .state
            .load_outbox()
            .map_err(SyncTransportError::Fatal)?;
        let mut stale_ids = Vec::new();
        let mut pin_ready: Vec<(i64, Option<String>, usize, SyncOp)> = Vec::new();
        let mut del_ready: Vec<(i64, Option<String>, usize, SyncOp)> = Vec::new();
        let mut hist_ready: Vec<(i64, Option<String>, usize, SyncOp)> = Vec::new();
        let mut img_entries = Vec::new();

        for entry in outbox {
            match entry.op_kind {
                OutboxOpKind::Pin => {
                    if !self.scope.pinned {
                        continue;
                    }
                    let detail = self
                        .store
                        .detail(entry.local_item_id)
                        .map_err(SyncTransportError::Fatal)?;
                    let Some(detail) = detail else {
                        stale_ids.push(entry.id);
                        continue;
                    };
                    if !detail.summary.pinned {
                        stale_ids.push(entry.id);
                        continue;
                    }
                    let Some(kind) = SyncPayloadKind::from_item_kind(detail.summary.kind) else {
                        stale_ids.push(entry.id);
                        continue;
                    };
                    let Some(plain_text) = detail.text else {
                        stale_ids.push(entry.id);
                        continue;
                    };
                    if plain_text.is_empty() || plain_text.len() > MAX_SINGLE_OP_PLAINTEXT_BYTES {
                        stale_ids.push(entry.id);
                        continue;
                    }
                    let est_bytes = plain_text.len().saturating_add(256);
                    let sid = entry.sync_id.clone();
                    pin_ready.push((
                        entry.id,
                        Some(sid),
                        est_bytes,
                        SyncOp::PinUpsert {
                            sync_id: entry.sync_id,
                            kind,
                            plain_text,
                            created_at_ms: detail.summary.created_at_ms,
                            clock: entry.clock,
                        },
                    ));
                }
                OutboxOpKind::HistoryText => {
                    if !self.scope.history {
                        continue;
                    }
                    let detail = self
                        .store
                        .detail(entry.local_item_id)
                        .map_err(SyncTransportError::Fatal)?;
                    let Some(detail) = detail else {
                        stale_ids.push(entry.id);
                        continue;
                    };
                    let Some(kind) = SyncPayloadKind::from_item_kind(detail.summary.kind) else {
                        stale_ids.push(entry.id);
                        continue;
                    };
                    let Some(plain_text) = detail.text else {
                        stale_ids.push(entry.id);
                        continue;
                    };
                    if plain_text.is_empty() || plain_text.len() > SYNC_MAX_HISTORY_TEXT_BYTES {
                        stale_ids.push(entry.id);
                        continue;
                    }
                    let est_bytes = plain_text.len().saturating_add(256);
                    let sid = entry.sync_id.clone();
                    hist_ready.push((
                        entry.id,
                        Some(sid),
                        est_bytes,
                        SyncOp::HistoryTextUpsert {
                            sync_id: entry.sync_id,
                            kind,
                            plain_text,
                            created_at_ms: detail.summary.created_at_ms,
                            clock: entry.clock,
                        },
                    ));
                }
                OutboxOpKind::Image => {
                    if !self.scope.images {
                        continue;
                    }
                    img_entries.push(entry);
                }
                OutboxOpKind::Unpin => {
                    pin_ready.push((
                        entry.id,
                        None,
                        128,
                        SyncOp::Unpin {
                            sync_id: entry.sync_id,
                            clock: entry.clock,
                        },
                    ));
                }
                OutboxOpKind::DeleteEverywhere => {
                    del_ready.push((
                        entry.id,
                        None,
                        128,
                        SyncOp::DeleteEverywhere {
                            sync_id: entry.sync_id,
                            clock: entry.clock,
                        },
                    ));
                }
            }
        }

        // Enforce rolling caps on pending history/image bursts before uploading.
        if hist_ready.len() > SYNC_MAX_HISTORY_TEXT_COUNT {
            let excess = hist_ready.len() - SYNC_MAX_HISTORY_TEXT_COUNT;
            for (outbox_id, _, _, _) in hist_ready.drain(..excess) {
                stale_ids.push(outbox_id);
            }
        }
        if img_entries.len() > SYNC_MAX_IMAGE_COUNT {
            let excess = img_entries.len() - SYNC_MAX_IMAGE_COUNT;
            for entry in img_entries.drain(..excess) {
                stale_ids.push(entry.id);
            }
        }

        if !stale_ids.is_empty() {
            self.state
                .remove_stale_outbox_entries(&stale_ids)
                .map_err(SyncTransportError::Fatal)?;
        }

        let mut next_seq = self.state.next_seq().map_err(SyncTransportError::Fatal)?;

        // 2a. Push pin/unpin batches (`cliply-seg-v1-...`).
        self.push_text_batches(
            pin_ready,
            SegmentClass::Pinned,
            &mut next_seq,
            cancel,
            &mut report,
            &mut remote_file_ids,
        )?;
        // 2b. Push cross-device delete batches (`cliply-del-v1-...`).
        self.push_text_batches(
            del_ready,
            SegmentClass::Delete,
            &mut next_seq,
            cancel,
            &mut report,
            &mut remote_file_ids,
        )?;
        // 2c. Push recent text history batches (`cliply-hist-v1-...`).
        self.push_text_batches(
            hist_ready,
            SegmentClass::HistoryText,
            &mut next_seq,
            cancel,
            &mut report,
            &mut remote_file_ids,
        )?;

        // 2d. Push binary image segments one by one (`cliply-img-v1-...`) to keep peak RAM tiny.
        let mut stale_img_ids = Vec::new();
        for entry in img_entries {
            if cancel.load(Ordering::Acquire) {
                return Ok(report);
            }
            let loaded = self
                .store
                .read_image_bytes(entry.local_item_id)
                .map_err(SyncTransportError::Fatal)?;
            let Some((rec, png_bytes)) = loaded else {
                stale_img_ids.push(entry.id);
                continue;
            };
            if png_bytes.is_empty() || png_bytes.len() > SYNC_MAX_IMAGE_BYTES {
                stale_img_ids.push(entry.id);
                continue;
            }
            let seg = SyncImageSegment {
                meta: SyncImageMeta {
                    version: SYNC_FORMAT_VERSION,
                    space_id: self.state.space_id().to_string(),
                    device_id: self.state.device_id().to_string(),
                    seq: next_seq,
                    sync_id: entry.sync_id.clone(),
                    content_hash: rec.content_hash,
                    width: rec.width,
                    height: rec.height,
                    pinned: rec.pinned,
                    created_at_ms: rec.created_at_ms,
                    clock: entry.clock,
                },
                png_bytes,
            };
            let nonce_tag = random_hex(4).map_err(SyncTransportError::Fatal)?;
            let file_name = seg.file_name(&nonce_tag);
            let plaintext = seg.encode().map_err(SyncTransportError::Fatal)?;
            let payload = self
                .cipher
                .seal_segment(self.state.space_id(), &file_name, &plaintext)
                .map_err(SyncTransportError::Fatal)?;
            drop(plaintext);
            drop(seg);

            let uploaded = self.transport.upload_segment(&file_name, &payload)?;
            remote_file_ids.insert(uploaded.name, uploaded.file_id);

            next_seq = next_seq.saturating_add(1);
            self.state
                .commit_pushed_batch(
                    &[entry.id],
                    &[entry.sync_id],
                    &file_name,
                    next_seq,
                    now_ms(),
                )
                .map_err(SyncTransportError::Fatal)?;
            report.pushed_segments += 1;
            report.pushed_ops += 1;
        }
        if !stale_img_ids.is_empty() {
            self.state
                .remove_stale_outbox_entries(&stale_img_ids)
                .map_err(SyncTransportError::Fatal)?;
        }

        // 3. Enforce rolling window on synced history/image ledgers and prune obsolete cloud segments
        //    (never deletes any local clipboard item).
        let mut obsolete_segments = self
            .state
            .prune_bounded_history_kind(SyncItemKind::HistoryText, SYNC_MAX_HISTORY_TEXT_COUNT)
            .map_err(SyncTransportError::Fatal)?;
        obsolete_segments.extend(
            self.state
                .prune_bounded_history_kind(SyncItemKind::Image, SYNC_MAX_IMAGE_COUNT)
                .map_err(SyncTransportError::Fatal)?,
        );
        for seg_name in obsolete_segments {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            if let Some(file_id) = remote_file_ids.get(&seg_name) {
                let _ = self.transport.delete_segment(file_id);
            }
        }

        self.state
            .set_last_sync_at_ms(now_ms())
            .map_err(SyncTransportError::Fatal)?;
        let _ = &self.diagnostics;
        Ok(report)
    }

    fn push_text_batches(
        &mut self,
        ready: Vec<(i64, Option<String>, usize, SyncOp)>,
        class: SegmentClass,
        next_seq: &mut u64,
        cancel: &AtomicBool,
        report: &mut SyncCycleReport,
        remote_file_ids: &mut std::collections::HashMap<String, String>,
    ) -> Result<(), SyncTransportError> {
        if ready.is_empty() {
            return Ok(());
        }
        let mut batches: Vec<Vec<(i64, Option<String>, SyncOp)>> = Vec::new();
        let mut current_batch: Vec<(i64, Option<String>, SyncOp)> = Vec::new();
        let mut current_bytes = 0usize;

        for (outbox_id, item_sid, est_bytes, op) in ready {
            if !current_batch.is_empty()
                && current_bytes.saturating_add(est_bytes) > MAX_SEGMENT_PLAINTEXT_BYTES
            {
                batches.push(std::mem::take(&mut current_batch));
                current_bytes = 0;
            }
            current_bytes = current_bytes.saturating_add(est_bytes);
            current_batch.push((outbox_id, item_sid, op));
        }
        if !current_batch.is_empty() {
            batches.push(current_batch);
        }

        for batch in batches {
            if cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            let outbox_ids: Vec<i64> = batch.iter().map(|(id, _, _)| *id).collect();
            let uploaded_ids: Vec<String> =
                batch.iter().filter_map(|(_, sid, _)| sid.clone()).collect();
            let ops: Vec<SyncOp> = batch.into_iter().map(|(_, _, op)| op).collect();
            let ops_len = ops.len();

            let segment = SyncSegment {
                version: SYNC_FORMAT_VERSION,
                space_id: self.state.space_id().to_string(),
                device_id: self.state.device_id().to_string(),
                seq: *next_seq,
                created_at_ms: now_ms(),
                ops,
            };
            let nonce_tag = random_hex(4).map_err(SyncTransportError::Fatal)?;
            let file_name = match class {
                SegmentClass::HistoryText => segment.history_file_name(&nonce_tag),
                SegmentClass::Delete => segment.delete_file_name(&nonce_tag),
                SegmentClass::Pinned | SegmentClass::Image => segment.file_name(&nonce_tag),
            };
            let plaintext = serde_json::to_vec(&segment)
                .map_err(|e| SyncTransportError::Fatal(format!("序列化同步分片失败: {e}")))?;
            let payload = self
                .cipher
                .seal_segment(self.state.space_id(), &file_name, &plaintext)
                .map_err(SyncTransportError::Fatal)?;

            let uploaded = self.transport.upload_segment(&file_name, &payload)?;
            remote_file_ids.insert(uploaded.name, uploaded.file_id);

            *next_seq = next_seq.saturating_add(1);
            self.state
                .commit_pushed_batch(&outbox_ids, &uploaded_ids, &file_name, *next_seq, now_ms())
                .map_err(SyncTransportError::Fatal)?;
            report.pushed_segments += 1;
            report.pushed_ops += ops_len;
        }
        Ok(())
    }

    pub fn clear_remote_space(&mut self) -> Result<usize, SyncTransportError> {
        let deleted = self.transport.clear_space(self.state.space_id())?;
        let max_local_id = self
            .store
            .max_item_id()
            .map_err(SyncTransportError::Fatal)?;
        self.state
            .reset_after_cloud_clear(now_ms(), max_local_id)
            .map_err(SyncTransportError::Fatal)?;
        Ok(deleted)
    }

    fn apply_remote_op(&mut self, op: SyncOp) -> Result<bool, String> {
        self.state.observe_clock(op.clock())?;
        match op {
            SyncOp::PinUpsert {
                sync_id,
                kind: _kind,
                plain_text,
                created_at_ms,
                clock,
            } => {
                if let Some(tomb) = self.state.get_tombstone(&sync_id)? {
                    if tomb >= clock {
                        return Ok(false);
                    }
                }
                if let Some(unpin_clk) = self.state.get_unpin_clock(&sync_id)? {
                    if unpin_clk >= clock {
                        return Ok(false);
                    }
                }
                if let Some(existing) = self.state.get_item(&sync_id)? {
                    if existing.last_clock >= clock {
                        return Ok(false);
                    }
                }

                let applied = self
                    .store
                    .apply_remote_pinned_text(&plain_text, created_at_ms)?;
                self.state.upsert_remote_item(&SyncedItemRow {
                    sync_id,
                    local_item_id: applied.local_id,
                    content_hash: applied.content_hash,
                    item_kind: SyncItemKind::Pin,
                    pinned: true,
                    owned_by_sync: !applied.reused_existing,
                    uploaded: true,
                    last_clock: clock,
                })?;
                Ok(true)
            }
            SyncOp::HistoryTextUpsert {
                sync_id,
                kind: _kind,
                plain_text,
                created_at_ms,
                clock,
            } => {
                if let Some(tomb) = self.state.get_tombstone(&sync_id)? {
                    if tomb >= clock {
                        return Ok(false);
                    }
                }
                if let Some(existing) = self.state.get_item(&sync_id)? {
                    if existing.last_clock >= clock {
                        return Ok(false);
                    }
                }
                let applied = self
                    .store
                    .apply_remote_text(&plain_text, created_at_ms, false)?;
                self.state.upsert_remote_item(&SyncedItemRow {
                    sync_id,
                    local_item_id: applied.local_id,
                    content_hash: applied.content_hash,
                    item_kind: SyncItemKind::HistoryText,
                    pinned: false,
                    owned_by_sync: !applied.reused_existing,
                    uploaded: true,
                    last_clock: clock,
                })?;
                Ok(!applied.reused_existing)
            }
            SyncOp::Unpin { sync_id, clock } => {
                self.state.record_unpin_clock(&sync_id, &clock)?;
                if let Some(tomb) = self.state.get_tombstone(&sync_id)? {
                    if tomb >= clock {
                        return Ok(false);
                    }
                }
                if let Some(existing) = self.state.get_item(&sync_id)? {
                    if clock > existing.last_clock {
                        self.state.mark_item_unpinned(&sync_id, &clock)?;
                        let other_refs = self
                            .state
                            .count_other_active_refs(existing.local_item_id, &sync_id)?;
                        if other_refs == 0 && existing.local_item_id > 0 {
                            let changed =
                                self.store.set_pinned_exact(existing.local_item_id, false)?;
                            return Ok(changed);
                        }
                    }
                }
                Ok(false)
            }
            SyncOp::DeleteEverywhere { sync_id, clock } => {
                self.state.record_tombstone(&sync_id, &clock)?;
                if let Some(existing) = self.state.get_item(&sync_id)? {
                    if clock >= existing.last_clock {
                        self.state.remove_item(&sync_id)?;
                        let other_refs = self
                            .state
                            .count_other_active_refs(existing.local_item_id, &sync_id)?;
                        if other_refs == 0 && existing.local_item_id > 0 {
                            if existing.owned_by_sync {
                                let deleted = self.store.delete(existing.local_item_id)?;
                                return Ok(deleted);
                            }
                            let changed =
                                self.store.set_pinned_exact(existing.local_item_id, false)?;
                            return Ok(changed);
                        }
                    }
                }
                Ok(false)
            }
        }
    }

    fn apply_remote_image_segment(&mut self, seg: SyncImageSegment) -> Result<bool, String> {
        let meta = seg.meta;
        self.state.observe_clock(&meta.clock)?;
        if let Some(tomb) = self.state.get_tombstone(&meta.sync_id)? {
            if tomb >= meta.clock {
                return Ok(false);
            }
        }
        if let Some(existing) = self.state.get_item(&meta.sync_id)? {
            if existing.last_clock >= meta.clock {
                return Ok(false);
            }
        }
        let applied = self
            .store
            .apply_remote_image(crate::storage::db::RemoteImagePayload {
                png_bytes: seg.png_bytes,
                width: meta.width,
                height: meta.height,
                created_at_ms: meta.created_at_ms,
                pinned: meta.pinned,
            })?;
        self.state.upsert_remote_item(&SyncedItemRow {
            sync_id: meta.sync_id,
            local_item_id: applied.local_id,
            content_hash: applied.content_hash,
            item_kind: SyncItemKind::Image,
            pinned: meta.pinned,
            owned_by_sync: !applied.reused_existing,
            uploaded: true,
            last_clock: meta.clock,
        })?;
        Ok(!applied.reused_existing)
    }
}

// ---------------------------------------------------------------------------
// Lazy, Non-Blocking Lifecycle Controller (Google Drive + macOS iCloud)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncNoticeTone {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncNotice {
    pub tone: SyncNoticeTone,
    pub message: String,
}

#[derive(Debug, Clone)]
pub enum SyncControllerEvent {
    StatusUpdated {
        session_gen: u64,
        snapshot: SyncRuntimeSnapshot,
        local_mutated: bool,
        notice: Option<SyncNotice>,
    },
    AuthFinished {
        session_gen: u64,
        result: Result<(), String>,
    },
    CloudCleared {
        session_gen: u64,
        result: Result<usize, String>,
    },
}

enum WorkerMsg {
    SyncNow { manual: bool },
    UpdateScope(SyncScope),
    LocalCaptured(i64),
    LocalPin(i64),
    LocalUnpin(i64),
    LocalOnlyDelete(i64),
    LocalDeleteEverywhere(i64),
    UploadExistingPinned,
    ClearCloud,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerIdentity {
    provider: SyncProvider,
    account_key: String,
    mode_tag: String,
}

struct ActiveRuntime {
    identity: WorkerIdentity,
    scope: SyncScope,
    cancel: Arc<AtomicBool>,
    queue: Arc<(Mutex<Vec<WorkerMsg>>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl ActiveRuntime {
    fn shutdown_async(&mut self) {
        self.cancel.store(true, Ordering::Release);
        let (_, cvar) = &*self.queue;
        cvar.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = thread::Builder::new()
                .name("cliply-sync-reap".to_string())
                .stack_size(64 * 1024)
                .spawn(move || {
                    let _ = handle.join();
                });
        }
    }

    fn shutdown_blocking(&mut self) {
        self.cancel.store(true, Ordering::Release);
        let (_, cvar) = &*self.queue;
        cvar.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveRuntime {
    fn drop(&mut self) {
        self.shutdown_async();
    }
}

pub struct SyncController {
    store: ClipboardStore,
    secrets: Arc<dyn SecretStore>,
    diagnostics: Arc<SyncDiagnostics>,
    active_flag: Arc<AtomicBool>,
    session_gen: AtomicU64,
    runtime: Option<ActiveRuntime>,
    auth_cancel: Option<Arc<AtomicBool>>,
    snapshot: SyncRuntimeSnapshot,
    icloud_dir_override: Option<std::path::PathBuf>,
    on_event: Arc<dyn Fn(SyncControllerEvent) + Send + Sync>,
}

impl SyncController {
    pub fn new<F>(store: ClipboardStore, on_event: F) -> Self
    where
        F: Fn(SyncControllerEvent) + Send + Sync + 'static,
    {
        let secrets: Arc<dyn SecretStore> =
            Arc::new(PlatformSecretStore::for_data_dir(store.data_dir()));
        Self::with_backends(
            store,
            secrets,
            Arc::new(SyncDiagnostics::default()),
            on_event,
        )
    }

    pub fn with_backends<F>(
        store: ClipboardStore,
        secrets: Arc<dyn SecretStore>,
        diagnostics: Arc<SyncDiagnostics>,
        on_event: F,
    ) -> Self
    where
        F: Fn(SyncControllerEvent) + Send + Sync + 'static,
    {
        Self {
            store,
            secrets,
            diagnostics,
            active_flag: Arc::new(AtomicBool::new(false)),
            session_gen: AtomicU64::new(0),
            runtime: None,
            auth_cancel: None,
            snapshot: SyncRuntimeSnapshot::default(),
            icloud_dir_override: None,
            on_event: Arc::new(on_event),
        }
    }

    pub fn with_icloud_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.icloud_dir_override = Some(dir);
        self
    }

    pub fn diagnostics(&self) -> &Arc<SyncDiagnostics> {
        &self.diagnostics
    }

    pub fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::Relaxed)
    }

    pub fn current_session_gen(&self) -> u64 {
        self.session_gen.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> SyncRuntimeSnapshot {
        self.snapshot.clone()
    }

    fn password_secret_key(provider: SyncProvider) -> Option<&'static str> {
        match provider {
            SyncProvider::GoogleDrive => Some(SECRET_SYNC_KEY_GOOGLE),
            SyncProvider::ICloud => Some(SECRET_SYNC_KEY_ICLOUD),
            SyncProvider::LocalOnly => None,
        }
    }

    fn provider_tag(provider: SyncProvider) -> &'static str {
        match provider {
            SyncProvider::GoogleDrive => "google_drive",
            SyncProvider::ICloud => "icloud",
            SyncProvider::LocalOnly => "local",
        }
    }

    /// Reconciles runtime state against `settings.sync` for both Google Drive and macOS iCloud.
    pub fn reconcile(&mut self, settings: &AppSettings, waker: Option<Waker>) {
        let sync_cfg = &settings.sync;
        let prev_provider = self.snapshot.provider;
        if prev_provider != sync_cfg.provider {
            self.stop_all();
            self.snapshot = SyncRuntimeSnapshot {
                provider: sync_cfg.provider,
                ..Default::default()
            };
        } else {
            self.snapshot.provider = sync_cfg.provider;
        }

        if !sync_cfg.provider.is_enabled() {
            if self.runtime.is_none() && self.auth_cancel.is_none() {
                self.active_flag.store(false, Ordering::Release);
                self.snapshot = SyncRuntimeSnapshot::default();
                return;
            }
            self.stop_all();
            self.snapshot = SyncRuntimeSnapshot::default();
            return;
        }

        // Load optional sync password cipher.
        // Fail closed: when `password_protected` is enabled but the passphrase key is missing,
        // NEVER fall back to unencrypted `Standard` uploads.
        let cipher = if sync_cfg.password_protected {
            match self.load_passphrase_key(sync_cfg.provider) {
                Ok(Some(key)) => {
                    self.snapshot.password_enabled = true;
                    self.snapshot.needs_password_unlock = false;
                    Some(SegmentCipher::Passphrase(key))
                }
                Ok(None) => {
                    self.snapshot.password_enabled = false;
                    self.snapshot.needs_password_unlock = true;
                    self.snapshot.last_error = Some(
                        "已启用同步密码保护，但本机尚未解锁同步密码，已暂停同步。请输入同步密码解锁或关闭密码保护。"
                            .to_string(),
                    );
                    None
                }
                Err(err) => {
                    self.snapshot.password_enabled = false;
                    self.snapshot.needs_password_unlock = false;
                    self.snapshot.last_error = Some(err);
                    if self.runtime.is_some() {
                        self.stop_worker_only(false);
                    }
                    return;
                }
            }
        } else {
            self.snapshot.password_enabled = false;
            Some(SegmentCipher::Standard)
        };

        match sync_cfg.provider {
            SyncProvider::GoogleDrive => {
                self.reconcile_google(sync_cfg, cipher, waker);
            }
            SyncProvider::ICloud => {
                self.reconcile_icloud(sync_cfg, cipher, waker);
            }
            SyncProvider::LocalOnly => {}
        }
    }

    fn reconcile_google(
        &mut self,
        sync_cfg: &crate::contracts::SyncSettings,
        cipher: Option<SegmentCipher>,
        waker: Option<Waker>,
    ) {
        self.diagnostics.secret_reads.fetch_add(1, Ordering::AcqRel);
        let tokens: Option<GoogleOAuthTokens> = match self.secrets.get(SECRET_GOOGLE_TOKENS) {
            Ok(Some(raw)) => serde_json::from_str(&raw).ok(),
            Ok(None) => None,
            Err(err) => {
                self.snapshot.connected = false;
                self.snapshot.last_error = Some(err);
                if self.runtime.is_some() {
                    self.stop_worker_only(false);
                }
                return;
            }
        };

        let Some(tokens) = tokens else {
            self.snapshot.connected = false;
            self.snapshot.account_label = None;
            self.snapshot.synced_pinned_count = 0;
            self.snapshot.synced_history_count = 0;
            self.snapshot.synced_images_count = 0;
            self.snapshot.pending_ops = 0;
            self.snapshot.needs_password_unlock = false;
            if self.runtime.is_some() {
                self.stop_worker_only(false);
            }
            return;
        };

        let account_label = tokens
            .account_email
            .clone()
            .unwrap_or_else(|| "Google Drive".to_string());
        self.snapshot.connected = true;
        self.snapshot.account_label = Some(account_label.clone());

        let Some(cipher) = cipher else {
            if self.runtime.is_some() {
                self.stop_worker_only(false);
            }
            return;
        };

        let scope = SyncScope::from_settings(sync_cfg);
        if sync_cfg.paused || !scope.any() {
            if self.runtime.is_some() {
                self.stop_worker_only(false);
            }
            return;
        }

        let account_key = derive_google_account_key(&tokens);
        let desired = WorkerIdentity {
            provider: SyncProvider::GoogleDrive,
            account_key: account_key.clone(),
            mode_tag: cipher.mode_tag(),
        };
        if let Some(rt) = self.runtime.as_mut() {
            if rt.identity == desired {
                if rt.scope != scope {
                    rt.scope = scope;
                    let _ = self.push_msg(WorkerMsg::UpdateScope(scope));
                }
                return;
            }
        }
        if self.runtime.is_some() {
            self.stop_worker_only(false);
        }

        let transport: Arc<dyn SyncTransport> = Arc::new(GoogleDriveTransport::new(
            tokens,
            resolve_google_client_secret(),
            GoogleDriveEndpoints::default(),
            Arc::clone(&self.secrets),
            Arc::clone(&self.diagnostics),
        ));
        self.spawn_worker(
            SyncProvider::GoogleDrive,
            desired,
            scope,
            transport,
            cipher,
            account_label,
            Duration::from_secs(60),
            waker,
        );
    }

    fn reconcile_icloud(
        &mut self,
        sync_cfg: &crate::contracts::SyncSettings,
        cipher: Option<SegmentCipher>,
        waker: Option<Waker>,
    ) {
        let sync_dir = if let Some(ref dir) = self.icloud_dir_override {
            dir.clone()
        } else {
            match probe_macos_icloud_sync_dir() {
                Ok(dir) => dir,
                Err(err) => {
                    self.snapshot.connected = false;
                    self.snapshot.account_label = None;
                    self.snapshot.last_error = Some(err);
                    if self.runtime.is_some() {
                        self.stop_worker_only(false);
                    }
                    return;
                }
            }
        };

        let account_label = "本机 iCloud".to_string();
        self.snapshot.connected = true;
        self.snapshot.account_label = Some(account_label.clone());

        let Some(cipher) = cipher else {
            if self.runtime.is_some() {
                self.stop_worker_only(false);
            }
            return;
        };
        self.snapshot.last_error = None;

        let scope = SyncScope::from_settings(sync_cfg);
        if sync_cfg.paused || !scope.any() {
            if self.runtime.is_some() {
                self.stop_worker_only(false);
            }
            return;
        }

        let account_key = derive_icloud_dir_key(&sync_dir);
        let desired = WorkerIdentity {
            provider: SyncProvider::ICloud,
            account_key: account_key.clone(),
            mode_tag: cipher.mode_tag(),
        };
        if let Some(rt) = self.runtime.as_mut() {
            if rt.identity == desired {
                if rt.scope != scope {
                    rt.scope = scope;
                    let _ = self.push_msg(WorkerMsg::UpdateScope(scope));
                }
                return;
            }
        }
        if self.runtime.is_some() {
            self.stop_worker_only(false);
        }

        let transport: Arc<dyn SyncTransport> = Arc::new(ICloudTransport::new(sync_dir));
        // iCloud is local filesystem + macOS `bird` daemon (zero network requests from Cliply),
        // so a lightweight 15s directory check keeps cross-Mac sync snappy at ~0% CPU.
        self.spawn_worker(
            SyncProvider::ICloud,
            desired,
            scope,
            transport,
            cipher,
            account_label,
            Duration::from_secs(15),
            waker,
        );
    }

    pub fn stop_all(&mut self) {
        if let Some(cancel) = self.auth_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.stop_worker_only(false);
        self.snapshot.authorizing = false;
    }

    pub fn stop_all_blocking(&mut self) {
        if let Some(cancel) = self.auth_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.stop_worker_only(true);
        self.snapshot.authorizing = false;
    }

    fn stop_worker_only(&mut self, blocking: bool) {
        self.active_flag.store(false, Ordering::Release);
        self.session_gen.fetch_add(1, Ordering::AcqRel);
        if let Some(mut rt) = self.runtime.take() {
            if blocking {
                rt.shutdown_blocking();
            } else {
                rt.shutdown_async();
            }
        }
        self.snapshot.syncing = false;
    }

    fn load_passphrase_key(&self, provider: SyncProvider) -> Result<Option<MasterKey>, String> {
        let Some(key_name) = Self::password_secret_key(provider) else {
            return Ok(None);
        };
        self.diagnostics.secret_reads.fetch_add(1, Ordering::AcqRel);
        match self.secrets.get(key_name)? {
            Some(b64) => MasterKey::from_secret_b64(&b64).map(Some),
            None => Ok(None),
        }
    }

    /// Derives a 256-bit key from the user's sync password, stores it in OS secure storage,
    /// and tears down any running standard worker so the next `reconcile` starts encrypted.
    pub fn set_sync_password(
        &mut self,
        provider: SyncProvider,
        passphrase: &str,
    ) -> Result<(), String> {
        let key_name =
            Self::password_secret_key(provider).ok_or_else(|| "请先选择同步服务".to_string())?;
        let key = MasterKey::derive_from_passphrase(passphrase, Self::provider_tag(provider))?;
        self.stop_worker_only(false);
        self.secrets.set(key_name, &key.to_secret_b64())?;
        self.snapshot.password_enabled = true;
        self.snapshot.needs_password_unlock = false;
        self.snapshot.last_error = None;
        Ok(())
    }

    /// Removes the stored sync password key and stops the encrypted worker so the next
    /// `reconcile` resumes standard sync mode.
    pub fn clear_sync_password(&mut self, provider: SyncProvider) -> Result<(), String> {
        self.stop_worker_only(false);
        if let Some(key_name) = Self::password_secret_key(provider) {
            self.secrets.delete(key_name)?;
        }
        self.snapshot.password_enabled = false;
        self.snapshot.needs_password_unlock = false;
        self.snapshot.last_error = None;
        Ok(())
    }

    pub fn start_google_connect(
        &mut self,
        settings_client_id: Option<&str>,
        waker: Waker,
    ) -> Result<(), String> {
        let Some(client_id) = resolve_google_client_id(settings_client_id) else {
            let err = "当前构建未内置 Google OAuth Client ID（构建或启动前设置 CLIPLY_GOOGLE_CLIENT_ID 即可一键登录）".to_string();
            self.snapshot.last_error = Some(err.clone());
            return Err(err);
        };
        let client_secret = resolve_google_client_secret();

        if let Some(prev) = self.auth_cancel.take() {
            prev.store(true, Ordering::Release);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.auth_cancel = Some(Arc::clone(&cancel));
        self.snapshot.authorizing = true;
        self.snapshot.last_error = None;

        let session_gen = self.session_gen.load(Ordering::Acquire);
        let secrets = Arc::clone(&self.secrets);
        let on_event = Arc::clone(&self.on_event);
        self.diagnostics
            .threads_spawned
            .fetch_add(1, Ordering::AcqRel);

        thread::Builder::new()
            .name("cliply-oauth".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let res = run_google_oauth_pkce_flow(
                    &client_id,
                    client_secret.as_deref(),
                    &GoogleDriveEndpoints::default(),
                    &cancel,
                    crate::platform::open_url,
                )
                .and_then(|tokens| {
                    if cancel.load(Ordering::Acquire) {
                        return Err("已取消 Google 账号授权".to_string());
                    }
                    let serialized = serde_json::to_string(&tokens)
                        .map_err(|e| format!("序列化 Google 令牌失败: {e}"))?;
                    secrets.set(SECRET_GOOGLE_TOKENS, &serialized)
                });
                on_event(SyncControllerEvent::AuthFinished {
                    session_gen,
                    result: res,
                });
                waker.wake();
            })
            .map_err(|e| format!("启动授权线程失败: {e}"))?;

        Ok(())
    }

    pub fn disconnect_google(&mut self) -> Result<(), String> {
        self.stop_all();
        self.secrets.delete(SECRET_GOOGLE_TOKENS)?;
        self.snapshot.connected = false;
        self.snapshot.account_label = None;
        self.snapshot.synced_pinned_count = 0;
        self.snapshot.pending_ops = 0;
        self.snapshot.needs_password_unlock = false;
        self.snapshot.last_error = None;
        Ok(())
    }

    pub fn trigger_sync_now(&self) -> bool {
        self.push_msg(WorkerMsg::SyncNow { manual: true })
    }

    pub fn trigger_upload_existing_pinned(&self) -> bool {
        self.push_msg(WorkerMsg::UploadExistingPinned)
    }

    pub fn trigger_clear_cloud(&self) -> bool {
        self.push_msg(WorkerMsg::ClearCloud)
    }

    pub fn notify_local_item_captured(&self, local_item_id: i64) {
        if !self.active_flag.load(Ordering::Relaxed) {
            return;
        }
        self.push_msg(WorkerMsg::LocalCaptured(local_item_id));
    }

    pub fn notify_local_pin_changed(&self, local_item_id: i64, pinned: bool) {
        if !self.active_flag.load(Ordering::Relaxed) {
            return;
        }
        if pinned {
            self.push_msg(WorkerMsg::LocalPin(local_item_id));
        } else {
            self.push_msg(WorkerMsg::LocalUnpin(local_item_id));
        }
    }

    pub fn notify_local_only_deleted(&self, local_item_id: i64) {
        if !self.active_flag.load(Ordering::Relaxed) {
            return;
        }
        self.push_msg(WorkerMsg::LocalOnlyDelete(local_item_id));
    }

    pub fn notify_local_delete_everywhere(&self, local_item_id: i64) -> bool {
        if !self.active_flag.load(Ordering::Relaxed) {
            return false;
        }
        self.push_msg(WorkerMsg::LocalDeleteEverywhere(local_item_id))
    }

    pub fn apply_event(&mut self, event: &SyncControllerEvent) -> bool {
        match event {
            SyncControllerEvent::StatusUpdated {
                session_gen,
                snapshot,
                local_mutated,
                notice: _,
            } => {
                if *session_gen != self.session_gen.load(Ordering::Acquire) {
                    return false;
                }
                self.snapshot = snapshot.clone();
                *local_mutated
            }
            SyncControllerEvent::AuthFinished {
                session_gen,
                result,
            } => {
                if *session_gen != self.session_gen.load(Ordering::Acquire) {
                    return false;
                }
                self.snapshot.authorizing = false;
                self.auth_cancel = None;
                match result {
                    Ok(()) => {
                        self.snapshot.last_error = None;
                    }
                    Err(err) => {
                        self.snapshot.last_error = Some(err.clone());
                    }
                }
                false
            }
            SyncControllerEvent::CloudCleared {
                session_gen,
                result,
            } => {
                if *session_gen != self.session_gen.load(Ordering::Acquire) {
                    return false;
                }
                match result {
                    Ok(_) => {
                        self.snapshot.synced_pinned_count = 0;
                        self.snapshot.synced_history_count = 0;
                        self.snapshot.synced_images_count = 0;
                        self.snapshot.pending_ops = 0;
                        self.snapshot.needs_password_unlock = false;
                        self.snapshot.last_error = None;
                    }
                    Err(err) => {
                        self.snapshot.last_error = Some(err.clone());
                    }
                }
                false
            }
        }
    }

    fn push_msg(&self, msg: WorkerMsg) -> bool {
        if let Some(ref rt) = self.runtime {
            let (lock, cvar) = &*rt.queue;
            if let Ok(mut q) = lock.lock() {
                q.push(msg);
                cvar.notify_one();
                return true;
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_worker(
        &mut self,
        provider: SyncProvider,
        identity: WorkerIdentity,
        initial_scope: SyncScope,
        transport: Arc<dyn SyncTransport>,
        cipher: SegmentCipher,
        account_label: String,
        base_interval: Duration,
        waker: Option<Waker>,
    ) {
        let session_gen = self.session_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let queue = Arc::new((
            Mutex::new(vec![WorkerMsg::SyncNow { manual: false }]),
            Condvar::new(),
        ));

        let store = self.store.clone();
        let diagnostics = Arc::clone(&self.diagnostics);
        let on_event = Arc::clone(&self.on_event);
        let worker_cancel = Arc::clone(&cancel);
        let worker_queue = Arc::clone(&queue);
        let password_enabled = cipher.is_encrypted();
        let provider_tag = Self::provider_tag(provider);
        let isolated_account_key = format!("{}-{}", identity.account_key, identity.mode_tag);

        diagnostics.threads_spawned.fetch_add(1, Ordering::AcqRel);
        let handle = thread::Builder::new()
            .name(format!("cliply-sync-{provider_tag}"))
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut engine = match SyncEngine::open_isolated(
                    store,
                    transport,
                    cipher,
                    provider_tag,
                    &isolated_account_key,
                    DEFAULT_SYNC_SPACE_ID,
                    diagnostics,
                ) {
                    Ok(e) => e,
                    Err(err) => {
                        on_event(SyncControllerEvent::StatusUpdated {
                            session_gen,
                            snapshot: SyncRuntimeSnapshot {
                                provider,
                                connected: true,
                                account_label: Some(account_label),
                                password_enabled,
                                last_error: Some(err),
                                ..Default::default()
                            },
                            local_mutated: false,
                            notice: None,
                        });
                        if let Some(ref w) = waker {
                            w.wake();
                        }
                        return;
                    }
                };
                engine.set_scope(initial_scope);
                let _ = engine.enqueue_in_scope_existing();

                let base_secs = base_interval.as_secs().max(5);
                let mut backoff_secs = base_secs;
                while !worker_cancel.load(Ordering::Acquire) {
                    let msgs: Vec<WorkerMsg> = {
                        let (lock, cvar) = &*worker_queue;
                        let Ok(mut guard) = lock.lock() else {
                            break;
                        };
                        if guard.is_empty() && !worker_cancel.load(Ordering::Acquire) {
                            let wait_res =
                                cvar.wait_timeout(guard, Duration::from_secs(backoff_secs));
                            guard = match wait_res {
                                Ok((g, _)) => g,
                                Err(_) => break,
                            };
                        }
                        std::mem::take(&mut *guard)
                    };
                    if worker_cancel.load(Ordering::Acquire) {
                        break;
                    }

                    let mut need_sync = msgs.is_empty();
                    let mut manual_sync = false;
                    let mut manual_upload = false;
                    let mut enqueued_existing = 0usize;
                    let mut clear_cloud = false;
                    let mut op_error: Option<String> = None;

                    for msg in msgs {
                        match msg {
                            WorkerMsg::SyncNow { manual } => {
                                need_sync = true;
                                if manual {
                                    manual_sync = true;
                                    match engine.enqueue_in_scope_existing() {
                                        Ok(_) => {}
                                        Err(e) => op_error = Some(e),
                                    }
                                }
                            }
                            WorkerMsg::UpdateScope(next_scope) => {
                                engine.set_scope(next_scope);
                                match engine.enqueue_in_scope_existing() {
                                    Ok(_) => need_sync = true,
                                    Err(e) => {
                                        op_error = Some(e);
                                        need_sync = true;
                                    }
                                }
                            }
                            WorkerMsg::LocalCaptured(id) => {
                                match engine.enqueue_local_captured(id) {
                                    Ok(true) => need_sync = true,
                                    Ok(false) => {}
                                    Err(e) => op_error = Some(e),
                                }
                            }
                            WorkerMsg::LocalPin(id) => match engine.enqueue_local_pin(id) {
                                Ok(true) => need_sync = true,
                                Ok(false) => {}
                                Err(e) => op_error = Some(e),
                            },
                            WorkerMsg::LocalUnpin(id) => match engine.enqueue_local_unpin(id) {
                                Ok(true) => need_sync = true,
                                Ok(false) => {}
                                Err(e) => op_error = Some(e),
                            },
                            WorkerMsg::LocalOnlyDelete(id) => {
                                if let Err(e) = engine.record_local_only_delete(id) {
                                    op_error = Some(e);
                                }
                            }
                            WorkerMsg::LocalDeleteEverywhere(id) => {
                                match engine.enqueue_local_delete_everywhere(id) {
                                    Ok(true) => need_sync = true,
                                    Ok(false) => {}
                                    Err(e) => op_error = Some(e),
                                }
                            }
                            WorkerMsg::UploadExistingPinned => {
                                manual_upload = true;
                                need_sync = true;
                                match engine.enqueue_in_scope_existing() {
                                    Ok(n) => {
                                        enqueued_existing = enqueued_existing.saturating_add(n)
                                    }
                                    Err(e) => op_error = Some(e),
                                }
                            }
                            WorkerMsg::ClearCloud => {
                                clear_cloud = true;
                            }
                        }
                    }

                    if worker_cancel.load(Ordering::Acquire) {
                        break;
                    }

                    if clear_cloud {
                        let res = engine.clear_remote_space().map_err(|e| e.to_string());
                        on_event(SyncControllerEvent::CloudCleared {
                            session_gen,
                            result: res,
                        });
                        if let Some(ref w) = waker {
                            w.wake();
                        }
                        continue;
                    }

                    if !need_sync {
                        if let Some(err) = op_error {
                            let counts = engine.synced_counts();
                            on_event(SyncControllerEvent::StatusUpdated {
                                session_gen,
                                snapshot: SyncRuntimeSnapshot {
                                    provider,
                                    connected: true,
                                    account_label: Some(account_label.clone()),
                                    password_enabled,
                                    pending_ops: engine.pending_ops_count(),
                                    synced_pinned_count: counts.pinned,
                                    synced_history_count: counts.history,
                                    synced_images_count: counts.images,
                                    last_sync_at_ms: engine.state().last_sync_at_ms(),
                                    last_error: Some(err),
                                    ..Default::default()
                                },
                                local_mutated: false,
                                notice: None,
                            });
                            if let Some(ref w) = waker {
                                w.wake();
                            }
                        }
                        continue;
                    }

                    if manual_sync || manual_upload {
                        let counts = engine.synced_counts();
                        on_event(SyncControllerEvent::StatusUpdated {
                            session_gen,
                            snapshot: SyncRuntimeSnapshot {
                                provider,
                                connected: true,
                                account_label: Some(account_label.clone()),
                                password_enabled,
                                syncing: true,
                                pending_ops: engine.pending_ops_count(),
                                synced_pinned_count: counts.pinned,
                                synced_history_count: counts.history,
                                synced_images_count: counts.images,
                                last_sync_at_ms: engine.state().last_sync_at_ms(),
                                ..Default::default()
                            },
                            local_mutated: false,
                            notice: None,
                        });
                        if let Some(ref w) = waker {
                            w.wake();
                        }
                    }

                    match engine.sync_once(&worker_cancel) {
                        Ok(report) => {
                            if worker_cancel.load(Ordering::Acquire) {
                                break;
                            }
                            backoff_secs = base_secs;
                            let counts = engine.synced_counts();
                            let total = counts.total();
                            let notice = if manual_sync || manual_upload {
                                if report.pushed_ops > 0 && report.applied_ops > 0 {
                                    Some(SyncNotice {
                                        tone: SyncNoticeTone::Success,
                                        message: format!(
                                            "同步完成：上传 {} 条，拉取 {} 条",
                                            report.pushed_ops, report.applied_ops
                                        ),
                                    })
                                } else if report.pushed_ops > 0 {
                                    Some(SyncNotice {
                                        tone: SyncNoticeTone::Success,
                                        message: format!(
                                            "同步完成：已上传 {} 条记录",
                                            report.pushed_ops
                                        ),
                                    })
                                } else if report.applied_ops > 0 {
                                    Some(SyncNotice {
                                        tone: SyncNoticeTone::Success,
                                        message: format!(
                                            "同步完成：已拉取 {} 条记录",
                                            report.applied_ops
                                        ),
                                    })
                                } else if total == 0 && enqueued_existing == 0 {
                                    Some(SyncNotice {
                                        tone: SyncNoticeTone::Info,
                                        message: "同步完成：当前范围内暂无可同步记录".to_string(),
                                    })
                                } else {
                                    Some(SyncNotice {
                                        tone: SyncNoticeTone::Success,
                                        message: format!("同步完成：已是最新（共 {total} 条）"),
                                    })
                                }
                            } else {
                                None
                            };
                            let snap = SyncRuntimeSnapshot {
                                provider,
                                connected: true,
                                account_label: Some(account_label.clone()),
                                password_enabled,
                                needs_password_unlock: false,
                                syncing: false,
                                authorizing: false,
                                pending_ops: engine.pending_ops_count(),
                                synced_pinned_count: counts.pinned,
                                synced_history_count: counts.history,
                                synced_images_count: counts.images,
                                last_sync_at_ms: engine.state().last_sync_at_ms(),
                                last_error: op_error,
                            };
                            on_event(SyncControllerEvent::StatusUpdated {
                                session_gen,
                                snapshot: snap,
                                local_mutated: report.local_mutated,
                                notice,
                            });
                        }
                        Err(err) => {
                            if worker_cancel.load(Ordering::Acquire) {
                                break;
                            }
                            let needs_pwd = matches!(
                                err,
                                SyncTransportError::PasswordRequired(_)
                                    | SyncTransportError::WrongPassword(_)
                            );
                            backoff_secs = match err {
                                SyncTransportError::RateLimited(_) => 120,
                                SyncTransportError::Offline(_) => (backoff_secs * 2).min(300),
                                SyncTransportError::AuthExpired(_)
                                | SyncTransportError::PasswordRequired(_)
                                | SyncTransportError::WrongPassword(_)
                                | SyncTransportError::Fatal(_) => 300,
                            };
                            let err_str = err.to_string();
                            let notice = if manual_sync || manual_upload {
                                Some(SyncNotice {
                                    tone: SyncNoticeTone::Error,
                                    message: format!("同步失败：{err_str}"),
                                })
                            } else {
                                None
                            };
                            let counts = engine.synced_counts();
                            let snap = SyncRuntimeSnapshot {
                                provider,
                                connected: !matches!(err, SyncTransportError::AuthExpired(_)),
                                account_label: Some(account_label.clone()),
                                password_enabled,
                                needs_password_unlock: needs_pwd,
                                syncing: false,
                                authorizing: false,
                                pending_ops: engine.pending_ops_count(),
                                synced_pinned_count: counts.pinned,
                                synced_history_count: counts.history,
                                synced_images_count: counts.images,
                                last_sync_at_ms: engine.state().last_sync_at_ms(),
                                last_error: Some(err_str),
                            };
                            on_event(SyncControllerEvent::StatusUpdated {
                                session_gen,
                                snapshot: snap,
                                local_mutated: false,
                                notice,
                            });
                        }
                    }
                    if let Some(ref w) = waker {
                        w.wake();
                    }
                }
            })
            .ok();

        if handle.is_some() {
            self.active_flag.store(true, Ordering::Release);
            self.runtime = Some(ActiveRuntime {
                identity,
                scope: initial_scope,
                cancel,
                queue,
                worker: handle,
            });
        }
    }
}

pub fn derive_google_account_key(tokens: &GoogleOAuthTokens) -> String {
    let mut h = Sha256::new();
    h.update(b"cliply-google-account-v1|");
    h.update(tokens.client_id.as_bytes());
    h.update(b"|");
    if let Some(email) = tokens
        .account_email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        h.update(b"email:");
        h.update(email.to_ascii_lowercase().as_bytes());
    } else if let Some(ref rt) = tokens.refresh_token {
        h.update(rt.as_bytes());
    } else {
        h.update(tokens.access_token.as_bytes());
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn derive_icloud_dir_key(dir: &std::path::Path) -> String {
    let mut h = Sha256::new();
    h.update(b"cliply-icloud-dir-v1|");
    h.update(dir.to_string_lossy().as_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
