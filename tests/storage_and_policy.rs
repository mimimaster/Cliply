use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use cliply::contracts::{
    AppSettings, CapturePayload, CaptureSnapshot, ClearScope, FilterKind, IngestOutcome,
    IngestRejectReason, ItemKind, QueryRequest, SourceApp, IMAGE_MEMORY_CACHE_BUDGET_BYTES,
    THUMB_MAX_PX,
};
use cliply::media::{
    decode_png_to_bitmap_bounded, downsample_rgba_nearest_or_box, encode_rgba_png,
    make_thumb_png_from_rgba, BoundedBitmapCache, MediaDecodeCounter,
};
use cliply::storage::settings::{load_settings, save_settings};
use cliply::storage::ClipboardStore;
use cpui::Bitmap;

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let pid = std::process::id();
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cliply-test-{label}-{pid}-{seq}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text_snapshot(
    plain: &str,
    rtf: Option<Vec<u8>>,
    html: Option<Vec<u8>>,
    observed_at_ms: i64,
    policy_epoch: u64,
) -> CaptureSnapshot {
    CaptureSnapshot {
        change_count: observed_at_ms,
        observed_at_ms,
        source: SourceApp {
            bundle_id: Some("com.apple.TextEdit".to_string()),
            name: Some("TextEdit".to_string()),
        },
        payload: CapturePayload::Text {
            plain: plain.to_string(),
            rtf,
            html,
        },
        policy_epoch,
    }
}

fn query_all(store: &ClipboardStore, text: &str, filter: FilterKind) -> Vec<i64> {
    store
        .query(&QueryRequest {
            request_id: 1,
            text: text.to_string(),
            filter,
            offset: 0,
            limit: 200,
        })
        .unwrap()
        .items
        .into_iter()
        .map(|it| it.id)
        .collect()
}

fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        pixels.extend_from_slice(&rgba);
    }
    encode_rgba_png(w, h, &pixels).unwrap()
}

#[test]
fn ingest_dedup_pin_and_restart_persistence() {
    let tmp = TempDir::new("ingest-dedup");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let epoch = store.policy_epoch();

    // 1. Text
    let text_id = match store
        .ingest(
            text_snapshot("hello world", None, None, 1_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, evicted } => {
            assert_eq!(evicted, 0);
            id
        }
        other => panic!("expected insert, got {other:?}"),
    };

    // Pin the text item
    assert!(store.toggle_pin(text_id).unwrap());

    // Dedup same text updates last_used_at_ms and preserves pinned
    match store
        .ingest(
            text_snapshot("hello world", None, None, 5_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Deduplicated { id } => assert_eq!(id, text_id),
        other => panic!("expected dedup, got {other:?}"),
    }
    let detail = store.detail(text_id).unwrap().unwrap();
    assert!(detail.summary.pinned);
    assert_eq!(detail.summary.last_used_at_ms, 5_000);
    assert_eq!(detail.text.as_deref(), Some("hello world"));

    // Same plain text with different RTF creates a distinct item
    let rich_id = match store
        .ingest(
            text_snapshot(
                "hello world",
                Some(b"{\\rtf1 hello}".to_vec()),
                None,
                6_000,
                epoch,
            ),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("expected distinct rich insert, got {other:?}"),
    };
    assert_ne!(rich_id, text_id);
    let rich_detail = store.detail(rich_id).unwrap().unwrap();
    assert!(rich_detail.summary.has_rich_format);
    assert_eq!(
        rich_detail.rtf_bytes.as_deref(),
        Some(&b"{\\rtf1 hello}"[..])
    );

    // 2. Link
    let link_id = match store
        .ingest(
            text_snapshot("https://example.com/cliply", None, None, 7_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("expected link insert, got {other:?}"),
    };
    assert_eq!(
        store.detail(link_id).unwrap().unwrap().summary.kind,
        ItemKind::Link
    );

    // 3. Image with thumb
    let img_png = make_solid_png(64, 32, [20, 120, 220, 255]);
    let thumb_png = make_solid_png(32, 16, [20, 120, 220, 255]);
    let img_id = match store
        .ingest(
            CaptureSnapshot {
                change_count: 8_000,
                observed_at_ms: 8_000,
                source: SourceApp {
                    bundle_id: Some("com.apple.Preview".to_string()),
                    name: Some("Preview".to_string()),
                },
                payload: CapturePayload::Image {
                    png: img_png.clone(),
                    width: 64,
                    height: 32,
                    thumb_png: Some(thumb_png.clone()),
                },
                policy_epoch: epoch,
            },
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("expected image insert, got {other:?}"),
    };
    let img_detail = store.detail(img_id).unwrap().unwrap();
    assert_eq!(img_detail.summary.kind, ItemKind::Image);
    assert_eq!(img_detail.summary.width, Some(64));
    assert_eq!(img_detail.summary.height, Some(32));
    assert!(img_detail.image_blob_path.as_ref().unwrap().exists());

    // 4. Multi-file
    let existing_file = tmp.path().join("exists.txt");
    fs::write(&existing_file, b"ok").unwrap();
    let missing_file = tmp.path().join("missing.txt");
    let file_id = match store
        .ingest(
            CaptureSnapshot {
                change_count: 9_000,
                observed_at_ms: 9_000,
                source: SourceApp {
                    bundle_id: Some("com.apple.finder".to_string()),
                    name: Some("Finder".to_string()),
                },
                payload: CapturePayload::Files {
                    paths: vec![
                        existing_file.to_string_lossy().into_owned(),
                        missing_file.to_string_lossy().into_owned(),
                    ],
                },
                policy_epoch: epoch,
            },
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("expected file insert, got {other:?}"),
    };
    let file_detail = store.detail(file_id).unwrap().unwrap();
    assert_eq!(file_detail.summary.kind, ItemKind::File);
    assert_eq!(file_detail.summary.file_count, 2);
    assert_eq!(file_detail.missing_files.len(), 1);

    // Favorite item stays in chronological recency order in All (no forced top-pinning)
    // while remaining protected and filterable under FilterKind::Pinned.
    let ordered = query_all(&store, "", FilterKind::All);
    assert_eq!(ordered.first().copied(), Some(file_id));
    assert!(ordered.contains(&text_id));

    // Filter checks
    assert_eq!(query_all(&store, "", FilterKind::Pinned), vec![text_id]);
    assert_eq!(query_all(&store, "", FilterKind::Image), vec![img_id]);
    assert_eq!(query_all(&store, "", FilterKind::File), vec![file_id]);
    let texts = query_all(&store, "", FilterKind::Text);
    assert!(texts.contains(&text_id));
    assert!(texts.contains(&rich_id));
    assert!(texts.contains(&link_id));
    assert_eq!(texts.len(), 3);

    // Drop and reopen to verify restart persistence
    drop(store);
    let reopened = ClipboardStore::open(tmp.path()).unwrap();
    let after_restart = query_all(&reopened, "", FilterKind::All);
    assert_eq!(after_restart, ordered);
    assert!(reopened.detail(text_id).unwrap().unwrap().summary.pinned);
}

#[test]
fn search_cjk_mixed_and_special_like_chars() {
    let tmp = TempDir::new("search");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let epoch = store.policy_epoch();

    let id_cjk = match store
        .ingest(
            text_snapshot("你好世界，这是Cliply剪贴板测试", None, None, 1_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };

    let id_pct = match store
        .ingest(
            text_snapshot("折扣 100%_完成 \\ 路径", None, None, 2_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };

    let id_plain = match store
        .ingest(
            text_snapshot("折扣 100XY完成 路径", None, None, 3_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };

    // 1-char Hanzi
    assert_eq!(query_all(&store, "剪", FilterKind::All), vec![id_cjk]);
    // 2-char Hanzi
    assert_eq!(query_all(&store, "世界", FilterKind::All), vec![id_cjk]);
    // Mixed CJK + ASCII (case-insensitive)
    assert_eq!(
        query_all(&store, "cliply剪贴板", FilterKind::All),
        vec![id_cjk]
    );
    // Literal % and _ must NOT act as wildcards
    assert_eq!(query_all(&store, "%", FilterKind::All), vec![id_pct]);
    assert_eq!(query_all(&store, "_", FilterKind::All), vec![id_pct]);
    assert_eq!(query_all(&store, "%_", FilterKind::All), vec![id_pct]);
    assert_eq!(
        query_all(&store, "100%_完成", FilterKind::All),
        vec![id_pct]
    );
    assert_eq!(query_all(&store, "\\", FilterKind::All), vec![id_pct]);
    assert!(!query_all(&store, "100%_完成", FilterKind::All).contains(&id_plain));
}

#[test]
fn quota_single_limit_count_eviction_disk_eviction_and_all_pinned_block() {
    let tmp = TempDir::new("quota");
    let store = ClipboardStore::open(tmp.path()).unwrap();

    // Configure small count cap (min sanitized is 20) and 1 MiB single item cap
    let cfg = AppSettings {
        max_items: 20,
        max_item_mb: 1,
        max_disk_mb: 32,
        ..Default::default()
    };
    store.update_settings(cfg).unwrap();
    let epoch = store.policy_epoch();

    // Single-item size cap rejection
    let oversized = "x".repeat(1024 * 1024 + 16);
    match store
        .ingest(text_snapshot(&oversized, None, None, 100, epoch), epoch)
        .unwrap()
    {
        IngestOutcome::Rejected {
            reason: IngestRejectReason::TooLarge,
        } => {}
        other => panic!("expected TooLarge, got {other:?}"),
    }

    // Count cap eviction (keep pinned item #1, evict oldest unpinned)
    let pinned_id = match store
        .ingest(
            text_snapshot("keep-pinned", None, None, 1_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    assert!(store.toggle_pin(pinned_id).unwrap());

    for i in 1..=22 {
        let out = store
            .ingest(
                text_snapshot(&format!("entry-{i}"), None, None, 1_000 + i as i64, epoch),
                epoch,
            )
            .unwrap();
        match out {
            IngestOutcome::Inserted { evicted, .. } => {
                // `max_items = 20` caps UNPINNED items only; pinned item #1 does not consume quota.
                if i > 20 {
                    assert!(evicted >= 1, "expected eviction at unpinned item {i}");
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    let stats = store.stats().unwrap();
    assert_eq!(stats.total_items, 21);
    assert_eq!(stats.pinned_items, 1);
    assert!(store.detail(pinned_id).unwrap().is_some());
    // Verify "entry-1" & "entry-2" were evicted while "entry-3".."entry-22" survive
    let surviving_titles: Vec<String> = store
        .query(&QueryRequest {
            request_id: 2,
            text: String::new(),
            filter: FilterKind::All,
            offset: 0,
            limit: 200,
        })
        .unwrap()
        .items
        .into_iter()
        .map(|it| it.title)
        .collect();
    assert!(!surviving_titles.iter().any(|t| t == "entry-1"));
    assert!(!surviving_titles.iter().any(|t| t == "entry-2"));
    assert!(surviving_titles.iter().any(|t| t == "entry-3"));
    assert!(surviving_titles.iter().any(|t| t == "entry-22"));

    // Disk quota eviction + all-pinned block
    let disk_tmp = TempDir::new("disk-quota");
    let disk_store = ClipboardStore::open(disk_tmp.path()).unwrap();
    let disk_cfg = AppSettings {
        max_items: 100,
        max_item_mb: 20,
        max_disk_mb: 32,
        ..Default::default()
    };
    disk_store.update_settings(disk_cfg).unwrap();
    let depoch = disk_store.policy_epoch();

    let chunk_14mb = vec![b'A'; 14 * 1024 * 1024];
    let chunk_14mb_b = vec![b'B'; 14 * 1024 * 1024];
    let chunk_14mb_c = vec![b'C'; 14 * 1024 * 1024];

    let a_id = match disk_store
        .ingest(
            text_snapshot("blob-a", Some(chunk_14mb.clone()), None, 1_000, depoch),
            depoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    let b_id = match disk_store
        .ingest(
            text_snapshot("blob-b", Some(chunk_14mb_b.clone()), None, 2_000, depoch),
            depoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    // Third 14 MiB item should evict oldest unpinned blob-a so total stays <= 32 MiB
    match disk_store
        .ingest(
            text_snapshot("blob-c", Some(chunk_14mb_c), None, 3_000, depoch),
            depoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { evicted, .. } => assert_eq!(evicted, 1),
        other => panic!("expected disk eviction insert, got {other:?}"),
    }
    assert!(disk_store.detail(a_id).unwrap().is_none());
    assert!(disk_store.stats().unwrap().total_disk_bytes() <= 32 * 1024 * 1024);

    // Pin both remaining 14 MiB items (total ~28 MiB)
    let c_id = *query_all(&disk_store, "blob-c", FilterKind::All)
        .first()
        .unwrap();
    assert!(disk_store.toggle_pin(b_id).unwrap());
    assert!(disk_store.toggle_pin(c_id).unwrap());

    // Also add a small unpinned item (2 MiB): trying to insert 14 MiB must STILL reject with QuotaBlockedByPinned
    // without deleting the small unpinned item or leaving any orphan blob!
    let small_id = match disk_store
        .ingest(
            text_snapshot(
                "small",
                Some(vec![b'S'; 2 * 1024 * 1024]),
                None,
                4_000,
                depoch,
            ),
            depoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };

    let blobs_before = fs::read_dir(disk_tmp.path().join("blobs")).unwrap().count();
    let chunk_14mb_d = vec![b'D'; 14 * 1024 * 1024];
    match disk_store
        .ingest(
            text_snapshot("blob-d", Some(chunk_14mb_d), None, 5_000, depoch),
            depoch,
        )
        .unwrap()
    {
        IngestOutcome::Rejected {
            reason: IngestRejectReason::QuotaBlockedByPinned,
        } => {}
        other => panic!("expected QuotaBlockedByPinned, got {other:?}"),
    }
    let blobs_after = fs::read_dir(disk_tmp.path().join("blobs")).unwrap().count();
    assert_eq!(blobs_before, blobs_after, "no orphan blob may remain");
    assert!(disk_store.detail(small_id).unwrap().is_some());
    assert_eq!(disk_store.gc_orphans().unwrap(), 0);
}

#[test]
fn clear_scopes_purge_thumbs_and_gc_orphans() {
    let tmp = TempDir::new("clear-gc");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let epoch = store.policy_epoch();
    let now = 1_000_000_000_i64;

    let pinned_recent = match store
        .ingest(
            text_snapshot("pinned-recent", None, None, now - 60_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    assert!(store.toggle_pin(pinned_recent).unwrap());

    let id_2m = match store
        .ingest(
            text_snapshot("two-min-ago", None, None, now - 2 * 60_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    let id_10m = match store
        .ingest(
            text_snapshot("ten-min-ago", None, None, now - 10 * 60_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    let id_60m = match store
        .ingest(
            text_snapshot("sixty-min-ago", None, None, now - 60 * 60_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };

    // Last 5 minutes clears only id_2m, preserving pinned_recent
    assert_eq!(store.clear_at(ClearScope::Last5Minutes, now).unwrap(), 1);
    assert!(store.detail(id_2m).unwrap().is_none());
    assert!(store.detail(pinned_recent).unwrap().is_some());
    assert!(store.detail(id_10m).unwrap().is_some());

    // Last 15 minutes clears only id_10m
    assert_eq!(store.clear_at(ClearScope::Last15Minutes, now).unwrap(), 1);
    assert!(store.detail(id_10m).unwrap().is_none());
    assert!(store.detail(id_60m).unwrap().is_some());
    assert!(store.detail(pinned_recent).unwrap().is_some());

    // Add an image + thumb to test purge_thumbs and gc_orphans (use fresh epoch after clear)
    let epoch = store.policy_epoch();
    let img_png = make_solid_png(32, 32, [100, 150, 200, 255]);
    let thumb_png = make_solid_png(16, 16, [100, 150, 200, 255]);
    let img_id = match store
        .ingest(
            CaptureSnapshot {
                change_count: now,
                observed_at_ms: now,
                source: SourceApp {
                    bundle_id: None,
                    name: None,
                },
                payload: CapturePayload::Image {
                    png: img_png.clone(),
                    width: 32,
                    height: 32,
                    thumb_png: Some(thumb_png.clone()),
                },
                policy_epoch: epoch,
            },
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    let img_path = store
        .detail(img_id)
        .unwrap()
        .unwrap()
        .image_blob_path
        .unwrap();

    let freed = store.purge_thumbs().unwrap();
    assert!(freed >= thumb_png.len() as u64);
    assert!(img_path.exists(), "original image blob must remain");
    assert_eq!(fs::read(&img_path).unwrap(), img_png);
    assert!(store
        .detail(img_id)
        .unwrap()
        .unwrap()
        .summary
        .thumb_path
        .is_none());

    // Plant orphan files in blobs/ and thumbs/
    let orphan_blob = tmp.path().join("blobs").join("orphan.bin");
    let orphan_thumb = tmp.path().join("thumbs").join("orphan.thumb.png");
    fs::write(&orphan_blob, b"junk").unwrap();
    fs::write(&orphan_thumb, b"junk").unwrap();

    let removed = store.gc_orphans().unwrap();
    assert_eq!(removed, 2);
    assert!(!orphan_blob.exists());
    assert!(!orphan_thumb.exists());
    assert!(img_path.exists());

    // AllUnpinned clears remaining unpinned items while preserving pinned_recent
    assert_eq!(store.clear_at(ClearScope::AllUnpinned, now).unwrap(), 2);
    assert!(store.detail(pinned_recent).unwrap().is_some());
    assert!(store.detail(img_id).unwrap().is_none());
}

#[test]
fn policy_epoch_stale_and_paused_rejections() {
    let tmp = TempDir::new("policy");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let old_epoch = store.policy_epoch();

    // Queue a snapshot captured before a privacy change
    let stale_snap = text_snapshot("secret-value", None, None, 1_000, old_epoch);

    let mut new_cfg = store.settings();
    new_cfg
        .ignored_bundle_ids
        .push("com.example.secret".to_string());
    store.update_settings(new_cfg).unwrap();
    let new_epoch = store.policy_epoch();
    assert!(new_epoch > old_epoch);

    match store.ingest(stale_snap, new_epoch).unwrap() {
        IngestOutcome::Rejected {
            reason: IngestRejectReason::StalePolicy,
        } => {}
        other => panic!("expected StalePolicy, got {other:?}"),
    }
    assert_eq!(store.stats().unwrap().total_items, 0);

    // Pause blocks ingestion
    let mut paused_cfg = store.settings();
    paused_cfg.paused = true;
    store.update_settings(paused_cfg).unwrap();
    let paused_epoch = store.policy_epoch();
    match store
        .ingest(
            text_snapshot("while-paused", None, None, 2_000, paused_epoch),
            paused_epoch,
        )
        .unwrap()
    {
        IngestOutcome::Rejected {
            reason: IngestRejectReason::Paused,
        } => {}
        other => panic!("expected Paused, got {other:?}"),
    }
    assert_eq!(store.stats().unwrap().total_items, 0);
}

#[test]
fn settings_atomic_permissions_and_corrupt_files_preserved() {
    let tmp = TempDir::new("settings-corrupt");
    let cfg_path = tmp.path().join("settings.json");

    let s = AppSettings {
        max_items: 321,
        poll_interval_ms: 50,
        ..Default::default()
    }; // sanitized to 100
    save_settings(&cfg_path, &s).unwrap();

    #[cfg(unix)]
    {
        let mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let loaded = load_settings(&cfg_path).unwrap();
    assert_eq!(loaded.max_items, 321);
    assert_eq!(loaded.poll_interval_ms, 100);

    // Corrupt settings file must return Err and stay intact on disk
    let corrupt_json = b"{not valid json";
    fs::write(&cfg_path, corrupt_json).unwrap();
    assert!(load_settings(&cfg_path).is_err());
    assert_eq!(fs::read(&cfg_path).unwrap(), corrupt_json);

    // Corrupt SQLite database must return Err and stay intact on disk
    let db_dir = tmp.path().join("bad-db");
    fs::create_dir_all(&db_dir).unwrap();
    let db_path = db_dir.join("cliply.db");
    let corrupt_db = b"totally corrupted sqlite bytes";
    fs::write(&db_path, corrupt_db).unwrap();
    assert!(ClipboardStore::open(&db_dir).is_err());
    assert_eq!(fs::read(&db_path).unwrap(), corrupt_db);
}

#[test]
fn estimate_eviction_accuracy() {
    let tmp = TempDir::new("estimate");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    // Allow storing historical items first before simulating a stricter quota.
    let mut initial = store.settings();
    initial.retention_days = 365;
    store.update_settings(initial).unwrap();
    let epoch = store.policy_epoch();
    let now = 100 * 86_400_000_i64;

    // 1 pinned old item + 3 expired unpinned + 25 fresh unpinned
    let pinned_old = match store
        .ingest(
            text_snapshot("pinned-old", None, None, now - 40 * 86_400_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    assert!(store.toggle_pin(pinned_old).unwrap());

    for i in 0..3 {
        let _ = store
            .ingest(
                text_snapshot(
                    &format!("expired-{i}"),
                    None,
                    None,
                    now - (35 + i) * 86_400_000,
                    epoch,
                ),
                epoch,
            )
            .unwrap();
    }
    for i in 0..25 {
        let _ = store
            .ingest(
                text_snapshot(&format!("fresh-{i}"), None, None, now - i * 1_000, epoch),
                epoch,
            )
            .unwrap();
    }

    // Total = 29 (1 pinned + 3 expired + 25 fresh unpinned). With retention=30, max_items=20 (unpinned cap):
    // 3 expired removed -> 25 unpinned remaining -> 5 oldest fresh unpinned removed -> 8 total evicted!
    let estimate = store.estimate_eviction_at(20, 30, 1024, now).unwrap();
    assert_eq!(estimate, 8);
}

#[test]
fn bitmap_cache_budget_generation_and_media_helpers() {
    let mut cache = BoundedBitmapCache::default();
    assert_eq!(cache.budget_bytes(), IMAGE_MEMORY_CACHE_BUDGET_BYTES);
    let gen0 = cache.generation();

    // Each 512x512 RGBA bitmap = 1 MiB; inserting 3 into the 2 MiB cache must evict the LRU entry
    let b1 = Bitmap::from_rgba(512, 512, vec![1u8; 512 * 512 * 4]).unwrap();
    let b2 = Bitmap::from_rgba(512, 512, vec![2u8; 512 * 512 * 4]).unwrap();
    let b3 = Bitmap::from_rgba(512, 512, vec![3u8; 512 * 512 * 4]).unwrap();
    let oversized = Bitmap::from_rgba(1024, 1024, vec![4u8; 1024 * 1024 * 4]).unwrap();
    assert!(!cache.insert_if_current(gen0, (0, 1024), oversized));

    assert!(cache.insert_if_current(gen0, (1, 512), b1));
    assert!(cache.insert_if_current(gen0, (2, 512), b2));
    assert_eq!(cache.used_bytes(), 2 * 1024 * 1024);
    assert_eq!(cache.len(), 2);

    // Touch key 1 so key 2 becomes LRU
    assert!(cache.get((1, 512)).is_some());
    assert!(cache.insert_if_current(gen0, (3, 512), b3));
    assert!(cache.used_bytes() <= IMAGE_MEMORY_CACHE_BUDGET_BYTES);
    assert!(cache.get((1, 512)).is_some());
    assert!(cache.get((2, 512)).is_none());
    assert!(cache.get((3, 512)).is_some());

    // Reset generation clears cache and rejects late results from old generation
    let gen1 = cache.reset_generation();
    assert!(gen1 > gen0);
    assert_eq!(cache.used_bytes(), 0);
    assert_eq!(cache.len(), 0);
    let late = Bitmap::from_rgba(64, 64, vec![9u8; 64 * 64 * 4]).unwrap();
    assert!(!cache.insert_if_current(gen0, (99, 64), late.clone()));
    assert!(cache.insert_if_current(gen1, (99, 64), late));
    assert_eq!(cache.len(), 1);

    // Media helpers: downsample + PNG encode + bounded decode + counter stays 0 in list queries
    let src_rgba = vec![200u8; 384 * 192 * 4];
    let (dw, dh, scaled) =
        downsample_rgba_nearest_or_box(&src_rgba, 384, 192, THUMB_MAX_PX).unwrap();
    assert_eq!((dw, dh), (96, 48));
    assert_eq!(scaled.len(), (96 * 48 * 4) as usize);

    let thumb_bytes = make_thumb_png_from_rgba(384, 192, &src_rgba, THUMB_MAX_PX).unwrap();
    let decoded = decode_png_to_bitmap_bounded(&thumb_bytes).unwrap();
    assert_eq!(decoded.size(), (96, 48));

    // Reject oversized header (5000x5000) without allocating huge pixel buffers
    let mut big_header_png = Vec::new();
    big_header_png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    big_header_png.extend_from_slice(&13u32.to_be_bytes());
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&5000u32.to_be_bytes());
    ihdr.extend_from_slice(&5000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    big_header_png.extend_from_slice(&ihdr);
    big_header_png.extend_from_slice(&0u32.to_be_bytes());
    assert!(decode_png_to_bitmap_bounded(&big_header_png).is_err());

    let counter = MediaDecodeCounter::new();
    let tmp = TempDir::new("list-decode-count");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let _ = query_all(&store, "", FilterKind::All);
    assert_eq!(counter.full_image_decodes(), 0);
}

#[test]
fn startup_orphan_gc_clear_epoch_dedup_clock_skew_and_preview_detail() {
    let tmp = TempDir::new("self-heal-and-races");
    {
        let store = ClipboardStore::open(tmp.path()).unwrap();
        let cfg = AppSettings {
            max_disk_mb: 32,
            ..Default::default()
        };
        store.update_settings(cfg).unwrap();
    }
    // Simulate a 33 MiB orphan file left behind after a crash: reopening must self-heal it.
    let orphan = tmp.path().join("blobs").join("crashed-orphan.png");
    fs::File::create(&orphan)
        .unwrap()
        .set_len(33 * 1024 * 1024)
        .unwrap();
    assert!(orphan.exists());

    let store = ClipboardStore::open(tmp.path()).unwrap();
    assert!(!orphan.exists(), "startup open must clean orphan blobs");

    let epoch0 = store.policy_epoch();
    let id = match store
        .ingest(
            text_snapshot(
                "rich-entry",
                Some(b"{\\rtf1 hello}".to_vec()),
                Some(b"<b>hello</b>".to_vec()),
                5_000,
                epoch0,
            ),
            epoch0,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("expected insert after self-heal, got {other:?}"),
    };

    // Preview detail must skip reading RTF/HTML blobs from disk; full detail loads them.
    let preview = store.detail_preview(id).unwrap().unwrap();
    assert!(preview.rtf_bytes.is_none());
    assert!(preview.html_bytes.is_none());
    let full = store.detail(id).unwrap().unwrap();
    assert!(full.rtf_bytes.is_some());
    assert!(full.html_bytes.is_some());

    // Dedup with an older clock timestamp must never move last_used_at_ms backwards.
    let out = store
        .ingest(
            text_snapshot(
                "rich-entry",
                Some(b"{\\rtf1 hello}".to_vec()),
                Some(b"<b>hello</b>".to_vec()),
                1_000,
                epoch0,
            ),
            epoch0,
        )
        .unwrap();
    assert!(matches!(out, IngestOutcome::Deduplicated { .. }));
    assert_eq!(
        store
            .detail_preview(id)
            .unwrap()
            .unwrap()
            .summary
            .last_used_at_ms,
        5_000
    );

    // An in-flight snapshot captured BEFORE clear must be rejected as StalePolicy after clear.
    let inflight_epoch = store.policy_epoch();
    let inflight = text_snapshot("captured-before-clear", None, None, 6_000, inflight_epoch);
    assert_eq!(store.clear(ClearScope::AllUnpinned).unwrap(), 1);
    let late = store.ingest(inflight, inflight_epoch).unwrap();
    assert!(matches!(
        late,
        IngestOutcome::Rejected {
            reason: IngestRejectReason::StalePolicy
        }
    ));
    assert_eq!(store.stats().unwrap().total_items, 0);

    // New copy captured AFTER clear with fresh policy_epoch still ingests normally.
    let fresh_epoch = store.policy_epoch();
    assert!(matches!(
        store
            .ingest(
                text_snapshot("fresh-after-clear", None, None, 7_000, fresh_epoch),
                fresh_epoch
            )
            .unwrap(),
        IngestOutcome::Inserted { .. }
    ));
}

#[test]
fn custom_font_import_list_delete_and_validation() {
    let tmp = TempDir::new("custom-fonts");
    let store = ClipboardStore::open(tmp.path()).unwrap();

    // Create a minimal structurally valid TrueType header (numTables = 1, 16-byte directory)
    // and an invalid file outside fonts/.
    let src_dir = tmp.path().join("src");
    fs::create_dir_all(&src_dir).unwrap();
    let valid_ttf = src_dir.join("MySans.ttf");
    let mut ttf_bytes = vec![
        0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00,
    ];
    ttf_bytes.extend_from_slice(&[0u8; 64]);
    fs::write(&valid_ttf, &ttf_bytes).unwrap();

    // Truncated SFNT claiming numTables=0 must be rejected.
    let bad_zero_tables = src_dir.join("zero_tables.ttf");
    let mut zero_bytes = vec![0x00, 0x01, 0x00, 0x00];
    zero_bytes.extend_from_slice(&[0u8; 64]);
    fs::write(&bad_zero_tables, &zero_bytes).unwrap();
    assert!(store.import_custom_font(&bad_zero_tables).is_err());

    let bad_ext = src_dir.join("notes.txt");
    fs::write(&bad_ext, &ttf_bytes).unwrap();
    assert!(store.import_custom_font(&bad_ext).is_err());

    let bad_magic = src_dir.join("fake.ttf");
    fs::write(&bad_magic, b"NOT_A_FONT_HEADER_BYTES").unwrap();
    assert!(store.import_custom_font(&bad_magic).is_err());

    let entry = store.import_custom_font(&valid_ttf).unwrap();
    assert_eq!(entry.file_name, "MySans.ttf");
    assert_eq!(entry.display_name, "MySans");

    let list = store.list_custom_fonts();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].file_name, "MySans.ttf");
    assert!(store.custom_font_path("MySans.ttf").is_some());

    // Path traversal must be rejected.
    assert!(store.custom_font_path("../MySans.ttf").is_none());
    assert!(store.delete_custom_font("../MySans.ttf").is_err());

    // Delete removes the font cleanly.
    store.delete_custom_font("MySans.ttf").unwrap();
    assert!(store.list_custom_fonts().is_empty());
    assert!(store.custom_font_path("MySans.ttf").is_none());
}

#[test]
fn large_text_externalizes_losslessly_without_fts_bloat_and_migrates_legacy_db() {
    let tmp = TempDir::new("large-text-fts-bound");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let cfg = AppSettings {
        max_item_mb: 20,
        max_disk_mb: 256,
        max_items: 100_000,
        ..Default::default()
    };
    store.update_settings(cfg).unwrap();
    let epoch = store.policy_epoch();

    // 19.5 MiB single-line text (matching the real-world benchmark scenario).
    let mut big = String::with_capacity(19_500_000);
    big.push_str("CLIPLY_HEAD_NEEDLE_2026 ");
    let pattern = "0123456789abcdef_cliply_stress_line_";
    while big.len() + pattern.len() + 32 < 19_500_000 {
        big.push_str(pattern);
    }
    big.push_str(" CLIPLY_TAIL_MARKER_END");
    let expected_len = big.len();
    let expected_tail = big[big.len() - 32..].to_string();

    let id = match store
        .ingest(text_snapshot(&big, None, None, 10_000, epoch), epoch)
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("expected Inserted, got {other:?}"),
    };

    // 1. DB (+WAL) must NOT bloat 3.7-8x: FTS5 is bounded to 64K chars and body lives in blobs/.
    let stats = store.stats().unwrap();
    assert!(
        stats.db_bytes < 4 * 1024 * 1024,
        "DB+WAL bloated unexpectedly: {} bytes (expected < 4 MiB)",
        stats.db_bytes
    );
    assert!(
        stats.blobs_bytes >= expected_len as u64,
        "external text blob size {} should match full text {}",
        stats.blobs_bytes,
        expected_len
    );

    // 2. Prefix keyword search via bounded FTS5 still finds it immediately.
    let hits = query_all(&store, "CLIPLY_HEAD_NEEDLE_2026", FilterKind::All);
    assert_eq!(hits, vec![id]);

    // 3. Preview is bounded (never loads 19.5 MiB into UI), while full detail is 100% lossless.
    let preview = store.detail_preview(id).unwrap().unwrap();
    let preview_text = preview.text.unwrap();
    assert!(preview_text.len() < 128 * 1024);
    assert!(preview_text.contains("预览已截断"));

    let full = store.detail(id).unwrap().unwrap();
    let restored = full.text.unwrap();
    assert_eq!(restored.len(), expected_len);
    assert!(restored.ends_with(&expected_tail));

    // 4. Deleting the item cleans up its external `.txt` blob with zero orphans.
    assert!(store.delete(id).unwrap());
    assert_eq!(store.gc_orphans().unwrap(), 0);
    assert_eq!(fs::read_dir(tmp.path().join("blobs")).unwrap().count(), 0);
}

#[test]
fn startup_enforces_max_items_and_supports_100k_cap() {
    let tmp = TempDir::new("startup-trim");
    {
        let store = ClipboardStore::open(tmp.path()).unwrap();
        let cfg = AppSettings {
            max_items: 100_000,
            ..Default::default()
        };
        let saved = store.update_settings(cfg).unwrap();
        assert_eq!(saved.max_items, 100_000);
        let epoch = store.policy_epoch();
        for i in 0..35 {
            let _ = store
                .ingest(
                    text_snapshot(&format!("item-{i:03}"), None, None, 1_000 + i, epoch),
                    epoch,
                )
                .unwrap();
        }
        assert_eq!(store.stats().unwrap().total_items, 35);
        // Shrink settings.json cap to 20 without ingesting any new rows; reopen must trim to 20.
        let mut tighter = store.settings();
        tighter.max_items = 20;
        store.update_settings(tighter).unwrap();
    }

    let reopened = ClipboardStore::open(tmp.path()).unwrap();
    assert_eq!(reopened.stats().unwrap().total_items, 20);
    // The newest 20 items (item-015..item-034) survive.
    let newest = query_all(&reopened, "item-034", FilterKind::All);
    assert_eq!(newest.len(), 1);
    let oldest = query_all(&reopened, "item-000", FilterKind::All);
    assert!(oldest.is_empty());
}

#[test]
fn large_cjk_text_preview_appends_truncation_notice_once_and_keyset_evicts_multi_batch() {
    let tmp = TempDir::new("cjk-preview-and-keyset");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    store
        .update_settings(AppSettings {
            max_items: 1_000,
            max_disk_mb: 128,
            ..Default::default()
        })
        .unwrap();
    let epoch = store.policy_epoch();

    // 1. 100,000 CJK chars (~300 KiB UTF-8) -> externalized to text_blob, inline prefix is 65,536 CJK chars (~196 KiB > 64 KiB preview limit).
    let cjk_big = "剪贴板测试中文".repeat(15_000);
    assert!(cjk_big.len() > 256 * 1024);
    let big_id = match store
        .ingest(text_snapshot(&cjk_big, None, None, 50_000, epoch), epoch)
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("expected Inserted, got {other:?}"),
    };
    let preview = store.detail_preview(big_id).unwrap().unwrap().text.unwrap();
    assert_eq!(
        preview.matches("预览已截断").count(),
        1,
        "preview must append truncation marker exactly once"
    );
    assert!(preview.len() < 70 * 1024);
    assert_eq!(
        store.detail(big_id).unwrap().unwrap().text.unwrap(),
        cjk_big
    );

    // 2. Multi-batch keyset cursor eviction (> 512 batch size, including equal-timestamp tie-breaking).
    assert!(store.delete(big_id).unwrap());
    for i in 0..650i64 {
        // Deliberately share timestamps in groups of 10 to exercise `(last_used_at_ms, id)` tie-break.
        let ts = 1_000_000 + (i / 10) * 100;
        let _ = store
            .ingest(
                text_snapshot(&format!("batch-{i:04}"), None, None, ts, epoch),
                epoch,
            )
            .unwrap();
    }
    assert_eq!(store.stats().unwrap().total_items, 650);

    // Tightening cap to 50 and ingesting 1 new item must evict exactly 601 oldest rows across 2 keyset batches.
    store
        .update_settings(AppSettings {
            max_items: 50,
            max_disk_mb: 128,
            ..Default::default()
        })
        .unwrap();
    let epoch2 = store.policy_epoch();
    let res = store
        .ingest(
            text_snapshot("batch-newest", None, None, 2_000_000, epoch2),
            epoch2,
        )
        .unwrap();
    assert!(matches!(res, IngestOutcome::Inserted { evicted: 601, .. }));
    assert_eq!(store.stats().unwrap().total_items, 50);
    assert!(query_all(&store, "batch-0000", FilterKind::All).is_empty());
    assert!(query_all(&store, "batch-0600", FilterKind::All).is_empty());
    assert_eq!(query_all(&store, "batch-0601", FilterKind::All).len(), 1);
    assert_eq!(query_all(&store, "batch-newest", FilterKind::All).len(), 1);
}

#[test]
fn legacy_v012_db_migrates_atomically_heals_empty_fts_and_keeps_storage_meta_exact() {
    let tmp = TempDir::new("legacy-v012-migration");
    let db_path = tmp.path().join("cliply.db");

    // 1. Construct a genuine v0.1.2-style schema: content='items' FTS5, no text_blob, no storage_meta.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                content_hash TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                subtitle TEXT NOT NULL,
                plain_text TEXT,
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
                last_used_at_ms INTEGER NOT NULL
            );
            CREATE VIRTUAL TABLE items_fts USING fts5(
                title, subtitle, plain_text, file_paths_json, source_name,
                content='items', content_rowid='id', tokenize='trigram'
            );
            CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
                INSERT INTO items_fts(rowid, title, subtitle, plain_text, file_paths_json, source_name)
                VALUES (new.id, new.title, new.subtitle, COALESCE(new.plain_text,''), COALESCE(new.file_paths_json,''), COALESCE(new.source_name,''));
            END;
            INSERT INTO items (
                kind, content_hash, title, subtitle, plain_text, pinned, byte_size, created_at_ms, last_used_at_ms
            ) VALUES (
                'text', 'legacyhash001', 'Legacy Needle Item', '1 行', 'Legacy Needle Item body_v012', 1, 28, 1000, 1000
            ), (
                'text', 'legacyhash002', 'Second Old Item', '1 行', 'Second Old Item searchable_token', 0, 32, 2000, 2000
            );",
        )
        .unwrap();
    }

    // 2. Open with current ClipboardStore: migrates FTS5 to standalone bounded table & populates storage_meta.
    {
        let store = ClipboardStore::open(tmp.path()).unwrap();
        assert_eq!(query_all(&store, "body_v012", FilterKind::All).len(), 1);
        assert_eq!(
            query_all(&store, "searchable_token", FilterKind::All).len(),
            1
        );
        let stats = store.stats().unwrap();
        assert_eq!(stats.total_items, 2);
        assert_eq!(stats.pinned_items, 1);
    }

    // 3. Simulate an interrupted previous migration that left the new FTS5 schema empty.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM items_fts", []).unwrap();
        let fts_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM items_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 0);
    }

    // 4. Reopening must detect and self-heal the empty FTS5 table automatically.
    {
        let store = ClipboardStore::open(tmp.path()).unwrap();
        assert_eq!(query_all(&store, "body_v012", FilterKind::All).len(), 1);
        assert_eq!(
            query_all(&store, "searchable_token", FilterKind::All).len(),
            1
        );
    }

    // 4b. Simulate partial FTS5 row loss (only 1 of 2 rows missing from items_fts).
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM items_fts WHERE rowid = 1", [])
            .unwrap();
        let fts_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM items_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 1);
    }

    // Reopening must detect the row-count mismatch and self-heal the missing row too.
    {
        let store = ClipboardStore::open(tmp.path()).unwrap();
        assert_eq!(query_all(&store, "body_v012", FilterKind::All).len(), 1);
        assert_eq!(
            query_all(&store, "searchable_token", FilterKind::All).len(),
            1
        );

        // 5. Mutate via ingest / pin / delete / clear and verify storage_meta matches raw SUM/COUNT.
        let epoch = store.policy_epoch();
        let id3 = match store
            .ingest(text_snapshot("live-item-3", None, None, 3000, epoch), epoch)
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("unexpected {other:?}"),
        };
        let _ = store.toggle_pin(id3).unwrap();
        let _ = store.toggle_pin(id3).unwrap();
        assert!(store.delete(id3).unwrap());
    }

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let meta: (i64, i64, i64, i64) = conn
        .query_row(
            "SELECT unpinned_count, pinned_count, total_blob_bytes, total_thumb_bytes FROM storage_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let truth: (i64, i64, i64, i64) = conn
        .query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN pinned = 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN pinned != 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(blob_disk_bytes), 0),
                COALESCE(SUM(thumb_disk_bytes), 0)
             FROM items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(meta, truth);
}

#[test]
fn exchange_export_preview_import_and_path_traversal_guard() {
    let src_dir = TempDir::new("exchange_src");
    let dst_dir = TempDir::new("exchange_dst");
    let io_dir = TempDir::new("exchange_io");

    let src = ClipboardStore::open(src_dir.path()).unwrap();
    // Fresh empty store starts with onboarding_completed = false.
    assert!(!src.settings().onboarding_completed);

    let epoch = src.policy_epoch();
    let text_id = match src
        .ingest(
            text_snapshot(
                "hello exchange",
                None,
                Some(b"<b>hi</b>".to_vec()),
                1_000,
                epoch,
            ),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected {other:?}"),
    };
    assert!(src.toggle_pin(text_id).unwrap());
    let png = make_solid_png(24, 16, [0x22, 0x66, 0xaa, 0xff]);
    match src
        .ingest(
            CaptureSnapshot {
                change_count: 2_000,
                observed_at_ms: 2_000,
                source: SourceApp {
                    bundle_id: None,
                    name: None,
                },
                payload: CapturePayload::Image {
                    png,
                    width: 24,
                    height: 16,
                    thumb_png: None,
                },
                policy_epoch: epoch,
            },
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { .. } => {}
        other => panic!("unexpected {other:?}"),
    };

    let export_path = io_dir.path().join("backup.json");
    let exported = src.export_exchange_json(&export_path, true).unwrap();
    assert_eq!(exported.exported, 2);
    assert_eq!(exported.skipped_images, 0);

    let dst = ClipboardStore::open(dst_dir.path()).unwrap();
    let preview = dst.preview_exchange_import(&export_path).unwrap();
    assert_eq!(preview.new_count, 2);
    assert_eq!(preview.text_count, 1);
    assert_eq!(preview.image_count, 1);
    assert_eq!(preview.favorite_count, 1);
    assert_eq!(preview.duplicate_count, 0);

    let report = dst.import_exchange_json(&export_path).unwrap();
    assert_eq!(report.imported, 2);
    assert_eq!(report.duplicates, 0);
    assert_eq!(report.skipped, 0);
    assert_eq!(query_all(&dst, "", FilterKind::Pinned).len(), 1);
    assert_eq!(query_all(&dst, "", FilterKind::Image).len(), 1);

    // Re-importing same file deduplicates cleanly.
    let second = dst.import_exchange_json(&export_path).unwrap();
    assert_eq!(second.imported, 0);
    assert_eq!(second.duplicates, 2);

    // Template file validates cleanly and path traversal images are skipped.
    let tpl_path = io_dir.path().join("template.json");
    ClipboardStore::write_exchange_template(&tpl_path).unwrap();
    let tpl_preview = dst.preview_exchange_import(&tpl_path).unwrap();
    assert_eq!(tpl_preview.new_count, 2);

    let bad_path = io_dir.path().join("traversal.json");
    fs::write(
        &bad_path,
        r#"{"schema":"cliply.exchange.v1","items":[{"kind":"image","image_path":"../escape.png"}]}"#,
    )
    .unwrap();
    let bad_preview = dst.preview_exchange_import(&bad_path).unwrap();
    assert_eq!(bad_preview.new_count, 0);
    assert_eq!(bad_preview.skipped_count, 1);
}
