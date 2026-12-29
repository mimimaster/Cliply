use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use cliply::contracts::{
    AppSettings, CapturePayload, CaptureSnapshot, ClearScope, FilterKind, IngestOutcome,
    QueryRequest, SourceApp, SyncProvider, SyncRuntimeSnapshot,
};
use cliply::storage::ClipboardStore;
use cliply::sync::crypto::{MasterKey, SegmentCipher};
use cliply::sync::engine::{
    SyncController, SyncControllerEvent, SyncEngine, SyncNoticeTone, SyncScope,
    DEFAULT_SYNC_SPACE_ID,
};
use cliply::sync::secrets::{MemorySecretStore, SecretStore, SECRET_GOOGLE_TOKENS};
use cliply::sync::transport::{
    GoogleDriveEndpoints, GoogleDriveTransport, GoogleOAuthTokens, ICloudTransport,
    MemoryTransport, RemoteSegmentInfo, SyncTransport, SyncTransportError,
};
use cliply::sync::{SyncDiagnostics, SyncDiagnosticsSnapshot};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cliply-sync-test-{prefix}-{}-{seq}",
            std::process::id()
        ));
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
    text: &str,
    rtf: Option<&[u8]>,
    source: Option<&str>,
    at_ms: i64,
    epoch: u64,
) -> CaptureSnapshot {
    CaptureSnapshot {
        change_count: at_ms,
        observed_at_ms: at_ms,
        policy_epoch: epoch,
        source: SourceApp {
            name: source.map(ToOwned::to_owned),
            bundle_id: source.map(|s| format!("com.test.{}", s.to_ascii_lowercase())),
        },
        payload: CapturePayload::Text {
            plain: text.to_string(),
            rtf: rtf.map(|b| b.to_vec()),
            html: None,
        },
    }
}

fn tiny_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 2, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[255u8; 16]).unwrap();
    drop(writer);
    out
}

fn bytes_contain(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn pass_cipher(pass: &str) -> SegmentCipher {
    SegmentCipher::Passphrase(MasterKey::derive_from_passphrase(pass, "google_drive").unwrap())
}

#[test]
fn disabled_sync_performs_zero_threads_io_secrets_or_http() {
    let tmp = TempDir::new("zero-overhead");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());

    let mut ctrl = SyncController::with_backends(
        store.clone(),
        Arc::clone(&secrets),
        Arc::clone(&diag),
        |_| {},
    );
    let settings = store.settings();
    assert_eq!(settings.sync.provider, SyncProvider::LocalOnly);

    ctrl.reconcile(&settings, None);
    assert!(!ctrl.is_active());

    let epoch = store.policy_epoch();
    let id = match store
        .ingest(
            text_snapshot("local-only-snippet", None, Some("Notes"), 1_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("unexpected ingest outcome: {other:?}"),
    };
    let pinned = store.toggle_pin(id).unwrap();
    ctrl.notify_local_pin_changed(id, pinned);
    ctrl.notify_local_only_deleted(id);
    assert!(store.delete(id).unwrap());

    assert_eq!(diag.snapshot(), SyncDiagnosticsSnapshot::default());
    assert!(
        !tmp.path().join("sync").exists(),
        "sync directory must not even be created when sync is disabled"
    );
}

#[test]
fn sync_pinned_switch_false_blocks_worker_and_uploads() {
    let tmp = TempDir::new("scope-false");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());

    let mut ctrl = SyncController::with_backends(
        store.clone(),
        Arc::clone(&secrets),
        Arc::clone(&diag),
        |_| {},
    );
    secrets
        .set(
            SECRET_GOOGLE_TOKENS,
            r#"{"access_token":"fake","refresh_token":null,"expires_at_ms":0,"client_id":"cid"}"#,
        )
        .unwrap();

    let mut cfg = store.settings();
    cfg.sync.provider = SyncProvider::GoogleDrive;
    cfg.sync.sync_pinned = false;
    cfg.sync.sync_history = false;
    cfg.sync.sync_images = false;
    store.update_settings(cfg.clone()).unwrap();

    ctrl.reconcile(&cfg, None);
    assert!(
        !ctrl.is_active(),
        "worker must NOT start when all sync scopes are false"
    );
    assert_eq!(diag.snapshot().threads_spawned, 0);
    assert_eq!(diag.snapshot().http_requests, 0);

    let epoch = store.policy_epoch();
    let id = match store
        .ingest(
            text_snapshot("must-never-enqueue", None, None, 1_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    let pinned = store.toggle_pin(id).unwrap();
    ctrl.notify_local_pin_changed(id, pinned);
    assert!(!tmp.path().join("sync").exists());
    ctrl.stop_all_blocking();
}

#[test]
fn offline_delete_cancels_unsent_pin_with_zero_plaintext_on_disk_or_wire() {
    let tmp = TempDir::new("offline-cancel");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let cipher = pass_cipher("offline-pass-123");
    let cloud = MemoryTransport::default();
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    let mut eng = SyncEngine::open(
        store.clone(),
        Arc::new(cloud.clone()),
        cipher.clone(),
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();

    let secret_body = "SYNTHETIC_DELETED_OFFLINE_PLAINTEXT_999";
    let epoch = store.policy_epoch();
    let id = match store
        .ingest(text_snapshot(secret_body, None, None, 1_000, epoch), epoch)
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    assert!(store.toggle_pin(id).unwrap());
    assert!(eng.enqueue_local_pin(id).unwrap());

    let sync_db_bytes = fs::read(eng.state().db_path()).unwrap();
    assert!(
        !bytes_contain(&sync_db_bytes, secret_body.as_bytes()),
        "sync ledger DB must never persist clipboard plaintext"
    );

    cloud.set_offline(true);
    assert!(eng.sync_once(&cancel).is_err());
    assert!(store.delete(id).unwrap());
    assert!(!eng.enqueue_local_delete_everywhere(id).unwrap());
    assert_eq!(eng.pending_ops_count(), 0);
    drop(eng);

    let cloud2 = MemoryTransport::default();
    let mut eng2 = SyncEngine::open(
        store.clone(),
        Arc::new(cloud2.clone()),
        cipher,
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();
    let rep = eng2.sync_once(&cancel).unwrap();
    assert_eq!(rep.pushed_ops, 0);
    assert_eq!(cloud2.raw_file_count(), 0);
}

#[test]
fn remote_delete_protects_preexisting_local_rich_text_and_local_delete_stays_local() {
    let dir_a = TempDir::new("rich-protect-a");
    let dir_b = TempDir::new("rich-protect-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();

    let cloud = MemoryTransport::default();
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    // Scheme 1 default: Standard mode (direct sync without sync password).
    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        Arc::new(cloud.clone()),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        Arc::new(cloud.clone()),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();

    let epoch_a = store_a.policy_epoch();
    let id_shared = match store_a
        .ingest(
            text_snapshot(
                "SAME_PLAIN_BODY_RICH",
                None,
                Some("Terminal"),
                1_000,
                epoch_a,
            ),
            epoch_a,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    let id_remote_only = match store_a
        .ingest(
            text_snapshot("REMOTE_ONLY_PINNED", None, None, 2_000, epoch_a),
            epoch_a,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    let id_local_del = match store_a
        .ingest(
            text_snapshot("LOCAL_ONLY_DELETE_TEST", None, None, 3_000, epoch_a),
            epoch_a,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    let id_img = match store_a
        .ingest(
            CaptureSnapshot {
                change_count: 4_000,
                observed_at_ms: 4_000,
                policy_epoch: epoch_a,
                source: SourceApp {
                    name: None,
                    bundle_id: None,
                },
                payload: CapturePayload::Image {
                    png: tiny_png(),
                    width: 2,
                    height: 2,
                    thumb_png: None,
                },
            },
            epoch_a,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    assert!(store_a.toggle_pin(id_shared).unwrap());
    assert!(store_a.toggle_pin(id_remote_only).unwrap());
    assert!(store_a.toggle_pin(id_local_del).unwrap());
    assert!(store_a.toggle_pin(id_img).unwrap());

    assert!(eng_a.enqueue_local_pin(id_shared).unwrap());
    assert!(eng_a.enqueue_local_pin(id_remote_only).unwrap());
    assert!(eng_a.enqueue_local_pin(id_local_del).unwrap());
    assert!(!eng_a.enqueue_local_pin(id_img).unwrap());
    eng_a.sync_once(&cancel).unwrap();

    let epoch_b = store_b.policy_epoch();
    let rtf_bytes = b"{\\rtf1\\ansi PreExistingLocalRTF}";
    let local_rich_id = match store_b
        .ingest(
            text_snapshot(
                "SAME_PLAIN_BODY_RICH",
                Some(rtf_bytes),
                Some("Notes"),
                900,
                epoch_b,
            ),
            epoch_b,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };

    eng_b.sync_once(&cancel).unwrap();
    let rich_after_sync = store_b.detail(local_rich_id).unwrap().unwrap();
    assert!(rich_after_sync.summary.pinned);
    assert_eq!(
        rich_after_sync.rtf_bytes.as_deref(),
        Some(rtf_bytes.as_slice())
    );
    assert_eq!(
        rich_after_sync.summary.source_name.as_deref(),
        Some("Notes")
    );
    assert_eq!(store_b.stats().unwrap().pinned_items, 3);

    assert!(store_a.delete(id_local_del).unwrap());
    eng_a.record_local_only_delete(id_local_del).unwrap();

    assert!(store_a.delete(id_shared).unwrap());
    assert!(eng_a.enqueue_local_delete_everywhere(id_shared).unwrap());
    assert!(store_a.delete(id_remote_only).unwrap());
    assert!(eng_a
        .enqueue_local_delete_everywhere(id_remote_only)
        .unwrap());

    eng_a.sync_once(&cancel).unwrap();
    eng_b.sync_once(&cancel).unwrap();

    let preserved = store_b
        .detail(local_rich_id)
        .unwrap()
        .expect("pre-existing local RTF item must never be deleted by remote DeleteEverywhere");
    assert!(!preserved.summary.pinned);
    assert_eq!(preserved.rtf_bytes.as_deref(), Some(rtf_bytes.as_slice()));
    assert_eq!(preserved.summary.source_name.as_deref(), Some("Notes"));

    let remaining_pinned = store_b
        .query(&QueryRequest {
            request_id: 1,
            text: String::new(),
            filter: FilterKind::Pinned,
            limit: 10,
            offset: 0,
        })
        .unwrap();
    assert_eq!(remaining_pinned.total_count, 1);
    assert!(remaining_pinned.items[0]
        .title
        .contains("LOCAL_ONLY_DELETE_TEST"));

    let cloud_before_clear = cloud.raw_file_count();
    let _ = store_b.clear(ClearScope::AllUnpinned).unwrap();
    assert_eq!(cloud.raw_file_count(), cloud_before_clear);
}

#[test]
fn passphrase_unlock_detects_encrypted_cloud_and_rejects_wrong_password() {
    let dir_a = TempDir::new("pwd-a");
    let dir_b = TempDir::new("pwd-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();
    let cloud = MemoryTransport::default();
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    // Device A enables sync password and uploads an encrypted pinned text.
    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        Arc::new(cloud.clone()),
        pass_cipher("CliplyPass2026"),
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    let ea = store_a.policy_epoch();
    let id = match store_a
        .ingest(
            text_snapshot("ENCRYPTED_SECRET_NOTE", None, None, 1_000, ea),
            ea,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    store_a.toggle_pin(id).unwrap();
    eng_a.enqueue_local_pin(id).unwrap();
    eng_a.sync_once(&cancel).unwrap();

    // Ciphertext in cloud must hide plaintext.
    let (_, raw_ct) = &cloud.raw_payloads()[0];
    assert!(!bytes_contain(raw_ct, b"ENCRYPTED_SECRET_NOTE"));

    // Device B (Standard mode, no password yet) gets explicit PasswordRequired!
    let mut eng_b_std = SyncEngine::open(
        store_b.clone(),
        Arc::new(cloud.clone()),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    assert!(matches!(
        eng_b_std.sync_once(&cancel),
        Err(SyncTransportError::PasswordRequired(_))
    ));
    assert_eq!(store_b.stats().unwrap().total_items, 0);

    // Device B with wrong password gets WrongPassword!
    let mut eng_b_wrong = SyncEngine::open(
        store_b.clone(),
        Arc::new(cloud.clone()),
        pass_cipher("WrongPassword999"),
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    assert!(matches!(
        eng_b_wrong.sync_once(&cancel),
        Err(SyncTransportError::WrongPassword(_))
    ));
    assert_eq!(store_b.stats().unwrap().total_items, 0);

    // Device B enters the matching password -> immediately unlocks and syncs!
    let mut eng_b_ok = SyncEngine::open(
        store_b.clone(),
        Arc::new(cloud),
        pass_cipher("CliplyPass2026"),
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();
    let rep = eng_b_ok.sync_once(&cancel).unwrap();
    assert_eq!(rep.pulled_segments, 1);
    assert_eq!(store_b.stats().unwrap().pinned_items, 1);
}

#[test]
fn icloud_transport_two_devices_atomic_sync_placeholder_detection_and_clear() {
    let icloud_dir = TempDir::new("icloud-shared");
    let dir_a = TempDir::new("icloud-dev-a");
    let dir_b = TempDir::new("icloud-dev-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    let transport_a: Arc<dyn SyncTransport> =
        Arc::new(ICloudTransport::new(icloud_dir.path().to_path_buf()));
    let transport_b: Arc<dyn SyncTransport> =
        Arc::new(ICloudTransport::new(icloud_dir.path().to_path_buf()));

    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        Arc::clone(&transport_a),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        Arc::clone(&transport_b),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();

    // Device A pins two items and publishes atomically to iCloud directory.
    let ea = store_a.policy_epoch();
    for (idx, body) in [
        (1, "iCloud 置顶片段一"),
        (2, "https://apple.example/icloud"),
    ] {
        let id = match store_a
            .ingest(text_snapshot(body, None, None, idx * 1_000, ea), ea)
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("{other:?}"),
        };
        assert!(store_a.toggle_pin(id).unwrap());
        assert!(eng_a.enqueue_local_pin(id).unwrap());
    }

    let rep_a = eng_a.sync_once(&cancel).unwrap();
    assert_eq!(rep_a.pushed_segments, 1);
    assert_eq!(rep_a.pushed_ops, 2);

    // Ensure no leftover temp files exist in iCloud directory.
    let files: Vec<String> = fs::read_dir(icloud_dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with(".cseg"));

    // Device B pulls from iCloud directory seamlessly.
    let rep_b = eng_b.sync_once(&cancel).unwrap();
    assert_eq!(rep_b.pulled_segments, 1);
    assert_eq!(store_b.stats().unwrap().pinned_items, 2);

    // Verify `.icloud` evicted placeholder discovery works cleanly.
    let fake_placeholder = icloud_dir
        .path()
        .join(".cliply-seg-v1-cliplyv1-deadbeef-00000002-abcd.cseg.icloud");
    fs::write(&fake_placeholder, b"placeholder").unwrap();
    let listed = transport_b.list_segments(DEFAULT_SYNC_SPACE_ID).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed
        .iter()
        .any(|f| f.name == "cliply-seg-v1-cliplyv1-deadbeef-00000002-abcd.cseg"));

    // Clear iCloud space removes both materialized and placeholder segments while preserving local DB.
    let cleared = eng_b.clear_remote_space().unwrap();
    assert_eq!(cleared, 2);
    assert_eq!(
        transport_b
            .list_segments(DEFAULT_SYNC_SPACE_ID)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(store_b.stats().unwrap().pinned_items, 2);
}

#[test]
fn out_of_order_unpin_and_concurrent_same_body_pins_converge_cleanly() {
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    // Case 1: Out-of-order delivery (Unpin arrives BEFORE original PinUpsert).
    {
        let dir_a = TempDir::new("ooo-a");
        let dir_b = TempDir::new("ooo-b");
        let store_a = ClipboardStore::open(dir_a.path()).unwrap();
        let store_b = ClipboardStore::open(dir_b.path()).unwrap();
        let cloud = MemoryTransport::default();

        let mut eng_a = SyncEngine::open(
            store_a.clone(),
            Arc::new(cloud.clone()),
            SegmentCipher::Standard,
            DEFAULT_SYNC_SPACE_ID,
            Arc::clone(&diag),
        )
        .unwrap();
        let epoch_a = store_a.policy_epoch();
        let id = match store_a
            .ingest(
                text_snapshot("ordered-unpin", None, None, 1_000, epoch_a),
                epoch_a,
            )
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("{other:?}"),
        };
        assert!(store_a.toggle_pin(id).unwrap());
        assert!(eng_a.enqueue_local_pin(id).unwrap());
        eng_a.sync_once(&cancel).unwrap();

        assert!(!store_a.toggle_pin(id).unwrap());
        assert!(eng_a.enqueue_local_unpin(id).unwrap());
        eng_a.sync_once(&cancel).unwrap();

        cloud.set_reverse_listing(true);
        let mut eng_b = SyncEngine::open(
            store_b.clone(),
            Arc::new(cloud),
            SegmentCipher::Standard,
            DEFAULT_SYNC_SPACE_ID,
            Arc::clone(&diag),
        )
        .unwrap();
        let rep = eng_b.sync_once(&cancel).unwrap();
        assert_eq!(rep.pulled_segments, 2);
        assert_eq!(store_a.stats().unwrap().pinned_items, 0);
        assert_eq!(store_b.stats().unwrap().pinned_items, 0);
    }

    // Case 2: Both devices concurrently pin identical plain text; unpinning on A unpins ALL refs.
    {
        let dir_a = TempDir::new("dup-a");
        let dir_b = TempDir::new("dup-b");
        let dir_c = TempDir::new("dup-c");
        let store_a = ClipboardStore::open(dir_a.path()).unwrap();
        let store_b = ClipboardStore::open(dir_b.path()).unwrap();
        let store_c = ClipboardStore::open(dir_c.path()).unwrap();
        let cloud = MemoryTransport::default();

        let mut eng_a = SyncEngine::open(
            store_a.clone(),
            Arc::new(cloud.clone()),
            SegmentCipher::Standard,
            DEFAULT_SYNC_SPACE_ID,
            Arc::clone(&diag),
        )
        .unwrap();
        let mut eng_b = SyncEngine::open(
            store_b.clone(),
            Arc::new(cloud.clone()),
            SegmentCipher::Standard,
            DEFAULT_SYNC_SPACE_ID,
            Arc::clone(&diag),
        )
        .unwrap();

        let ea = store_a.policy_epoch();
        let id_a = match store_a
            .ingest(text_snapshot("concurrent-dup", None, None, 1_000, ea), ea)
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("{other:?}"),
        };
        assert!(store_a.toggle_pin(id_a).unwrap());
        assert!(eng_a.enqueue_local_pin(id_a).unwrap());

        let eb = store_b.policy_epoch();
        let id_b = match store_b
            .ingest(text_snapshot("concurrent-dup", None, None, 1_100, eb), eb)
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("{other:?}"),
        };
        assert!(store_b.toggle_pin(id_b).unwrap());
        assert!(eng_b.enqueue_local_pin(id_b).unwrap());

        eng_a.sync_once(&cancel).unwrap();
        eng_b.sync_once(&cancel).unwrap();
        eng_a.sync_once(&cancel).unwrap();
        assert_eq!(store_a.stats().unwrap().pinned_items, 1);
        assert_eq!(eng_a.active_synced_count(), 1);

        assert!(!store_a.toggle_pin(id_a).unwrap());
        assert!(eng_a.enqueue_local_unpin(id_a).unwrap());
        eng_a.sync_once(&cancel).unwrap();
        eng_b.sync_once(&cancel).unwrap();

        let mut eng_c = SyncEngine::open(
            store_c.clone(),
            Arc::new(cloud),
            SegmentCipher::Standard,
            DEFAULT_SYNC_SPACE_ID,
            diag,
        )
        .unwrap();
        eng_c.sync_once(&cancel).unwrap();

        assert_eq!(store_a.stats().unwrap().pinned_items, 0);
        assert_eq!(eng_a.active_synced_count(), 0);
        assert_eq!(store_b.stats().unwrap().pinned_items, 0);
        assert_eq!(store_c.stats().unwrap().pinned_items, 0);
    }
}

#[test]
fn cancel_during_download_aborts_before_writing_local_db() {
    struct CancelOnDownload(MemoryTransport, Arc<AtomicBool>);
    impl SyncTransport for CancelOnDownload {
        fn list_segments(
            &self,
            space_id: &str,
        ) -> Result<Vec<RemoteSegmentInfo>, SyncTransportError> {
            self.0.list_segments(space_id)
        }
        fn download_segment(&self, file_id: &str) -> Result<Vec<u8>, SyncTransportError> {
            let data = self.0.download_segment(file_id);
            self.1.store(true, Ordering::Release);
            data
        }
        fn upload_segment(
            &self,
            name: &str,
            bytes: &[u8],
        ) -> Result<RemoteSegmentInfo, SyncTransportError> {
            self.0.upload_segment(name, bytes)
        }
        fn delete_segment(&self, file_id: &str) -> Result<(), SyncTransportError> {
            self.0.delete_segment(file_id)
        }
        fn clear_space(&self, space_id: &str) -> Result<usize, SyncTransportError> {
            self.0.clear_space(space_id)
        }
    }

    let dir_a = TempDir::new("cancel-a");
    let dir_b = TempDir::new("cancel-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();
    let cloud = MemoryTransport::default();
    let diag = Arc::new(SyncDiagnostics::default());
    let go = AtomicBool::new(false);

    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        Arc::new(cloud.clone()),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    let ea = store_a.policy_epoch();
    let id = match store_a
        .ingest(
            text_snapshot("late-write-must-abort", None, None, 1_000, ea),
            ea,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    store_a.toggle_pin(id).unwrap();
    eng_a.enqueue_local_pin(id).unwrap();
    eng_a.sync_once(&go).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        Arc::new(CancelOnDownload(cloud, Arc::clone(&stop))),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();
    eng_b.sync_once(&stop).unwrap();
    assert!(stop.load(Ordering::Acquire));
    assert_eq!(store_b.stats().unwrap().total_items, 0);
}

#[test]
fn switching_sync_password_restarts_live_worker_and_isolates_space_dbs() {
    let tmp = TempDir::new("pwd-switch");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let (tx, rx) = mpsc::channel();

    let mut ctrl = SyncController::with_backends(
        store.clone(),
        Arc::clone(&secrets),
        Arc::clone(&diag),
        move |ev| {
            let _ = tx.send(ev);
        },
    );

    secrets
        .set(
            SECRET_GOOGLE_TOKENS,
            r#"{"access_token":"fake","refresh_token":null,"expires_at_ms":0,"client_id":"cid"}"#,
        )
        .unwrap();

    let mut cfg = store.settings();
    cfg.sync.provider = SyncProvider::GoogleDrive;
    cfg.sync.sync_pinned = true;
    cfg.sync.password_protected = false;
    store.update_settings(cfg.clone()).unwrap();

    ctrl.reconcile(&cfg, None);
    assert!(ctrl.is_active());
    let gen1 = ctrl.current_session_gen();
    let ev1 = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    ctrl.apply_event(&ev1);
    assert!(!ctrl.snapshot().password_enabled);

    // Enable sync password while worker 1 was running -> must tear down worker 1 and isolate space DB!
    ctrl.set_sync_password(SyncProvider::GoogleDrive, "NewPass2026!")
        .unwrap();
    cfg.sync.password_protected = true;
    let gen_after_pwd = ctrl.current_session_gen();
    assert!(gen_after_pwd > gen1);

    ctrl.reconcile(&cfg, None);
    let gen2 = ctrl.current_session_gen();
    assert!(gen2 > gen_after_pwd);

    let mut saw_gen2 = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(250)) {
            ctrl.apply_event(&ev);
            if matches!(ev, SyncControllerEvent::StatusUpdated { session_gen, .. } if session_gen == gen2)
            {
                saw_gen2 = true;
                break;
            }
        }
    }
    assert!(saw_gen2);
    assert!(ctrl.snapshot().password_enabled);

    let spaces_count = fs::read_dir(tmp.path().join("sync").join("spaces"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "db"))
        .count();
    assert_eq!(spaces_count, 2);

    // Switching back to LocalOnly stops worker immediately and drops stale events.
    cfg.sync.provider = SyncProvider::LocalOnly;
    ctrl.reconcile(&cfg, None);
    assert!(!ctrl.is_active());
    let stale_mutated = ctrl.apply_event(&SyncControllerEvent::StatusUpdated {
        session_gen: gen2,
        snapshot: SyncRuntimeSnapshot {
            provider: SyncProvider::GoogleDrive,
            connected: true,
            ..Default::default()
        },
        local_mutated: true,
        notice: None,
    });
    assert!(!stale_mutated);
    assert_eq!(ctrl.snapshot().provider, SyncProvider::LocalOnly);
    assert_eq!(diag.snapshot().http_requests, 0);
    ctrl.stop_all_blocking();
}

#[test]
fn google_drive_transport_real_http_multipart_upload_pagination_refresh_and_clear() {
    #[derive(Default)]
    struct MockDriveState {
        next_id: u64,
        valid_token: String,
        files: Vec<(String, String, Vec<u8>)>,
        refresh_calls: usize,
    }

    let state = Arc::new(Mutex::new(MockDriveState {
        next_id: 1,
        valid_token: "fresh-access-token".to_string(),
        files: Vec::new(),
        refresh_calls: 0,
    }));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let server_shutdown = Arc::clone(&shutdown);
    let server_state = Arc::clone(&state);

    let server_handle = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !server_shutdown.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));

            let mut req_buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end;
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    header_end = None;
                    break;
                }
                req_buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    break;
                }
            }
            let Some(hdr_end) = header_end else {
                continue;
            };
            let header_str = String::from_utf8_lossy(&req_buf[..hdr_end]).to_string();
            let content_len: usize = header_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("Content-Length") {
                        v.trim().parse().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while req_buf.len() < hdr_end + content_len {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&chunk[..n]);
            }
            let body = &req_buf[hdr_end..hdr_end + content_len.min(req_buf.len() - hdr_end)];
            let first = header_str.lines().next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");

            if method == "POST" && target == "/token" {
                let mut g = server_state.lock().unwrap();
                g.refresh_calls += 1;
                let resp_json = serde_json::json!({
                    "access_token": g.valid_token,
                    "expires_in": 3600,
                    "token_type": "Bearer"
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = stream.write_all(resp.as_bytes());
                continue;
            }

            let auth_header = header_str.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("Authorization").then(|| v.trim())
            });
            let expected_auth = {
                let g = server_state.lock().unwrap();
                format!("Bearer {}", g.valid_token)
            };
            if auth_header != Some(expected_auth.as_str()) {
                let resp =
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
                continue;
            }

            if method == "POST" && target.starts_with("/upload/drive/v3/files") {
                let marker = b"--cliply_sync_boundary_v1";
                let mut segments = Vec::new();
                let mut pos = 0;
                while let Some(idx) = body[pos..].windows(marker.len()).position(|w| w == marker) {
                    let start = pos + idx + marker.len();
                    if body[start..].starts_with(b"--") {
                        break;
                    }
                    let next = body[start..]
                        .windows(marker.len())
                        .position(|w| w == marker)
                        .map(|n| start + n)
                        .unwrap_or(body.len());
                    let part = &body[start..next];
                    if let Some(p_end) = part.windows(4).position(|w| w == b"\r\n\r\n") {
                        let content = &part[p_end + 4..];
                        let trimmed = content.strip_suffix(b"\r\n").unwrap_or(content);
                        segments.push(trimmed.to_vec());
                    }
                    pos = next;
                }
                let meta: serde_json::Value = serde_json::from_slice(&segments[0]).unwrap();
                assert_eq!(meta["parents"][0], "appDataFolder");
                let name = meta["name"].as_str().unwrap().to_string();
                let payload = segments[1].clone();

                let mut g = server_state.lock().unwrap();
                let id = format!("gd-{}", g.next_id);
                g.next_id += 1;
                let size = payload.len();
                g.files.push((id.clone(), name.clone(), payload));
                let resp_json =
                    serde_json::json!({ "id": id, "name": name, "size": size.to_string() })
                        .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if method == "GET" && target.starts_with("/drive/v3/files?") {
                assert!(target.contains("spaces=appDataFolder"));
                let page_idx: usize = target
                    .split('&')
                    .find_map(|p| p.strip_prefix("pageToken="))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let g = server_state.lock().unwrap();
                let slice: Vec<serde_json::Value> = g
                    .files
                    .iter()
                    .skip(page_idx)
                    .take(1)
                    .map(|(id, name, bytes)| {
                        serde_json::json!({ "id": id, "name": name, "size": bytes.len().to_string() })
                    })
                    .collect();
                let next_token = if page_idx + 1 < g.files.len() {
                    Some((page_idx + 1).to_string())
                } else {
                    None
                };
                let mut obj = serde_json::json!({ "files": slice });
                if let Some(nt) = next_token {
                    obj["nextPageToken"] = serde_json::Value::String(nt);
                }
                let resp_json = obj.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if method == "GET" && target.starts_with("/drive/v3/files/") {
                let id = target
                    .trim_start_matches("/drive/v3/files/")
                    .split('?')
                    .next()
                    .unwrap_or("");
                let g = server_state.lock().unwrap();
                if let Some((_, _, bytes)) = g.files.iter().find(|(fid, _, _)| fid == id) {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(bytes);
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            } else if method == "DELETE" && target.starts_with("/drive/v3/files/") {
                let id = target
                    .trim_start_matches("/drive/v3/files/")
                    .split('?')
                    .next()
                    .unwrap_or("");
                let mut g = server_state.lock().unwrap();
                g.files.retain(|(fid, _, _)| fid != id);
                let _ = stream.write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
    });

    let base = format!("http://{addr}");
    let endpoints = GoogleDriveEndpoints {
        auth_url: format!("{base}/auth"),
        token_url: format!("{base}/token"),
        api_base_url: format!("{base}/drive/v3"),
        upload_base_url: format!("{base}/upload/drive/v3"),
    };

    let dir_a = TempDir::new("gd-a");
    let dir_b = TempDir::new("gd-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();

    let diag = Arc::new(SyncDiagnostics::default());
    let secrets_a: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let secrets_b: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());

    let transport_a: Arc<dyn SyncTransport> = Arc::new(GoogleDriveTransport::new(
        GoogleOAuthTokens {
            access_token: "expired-token".to_string(),
            refresh_token: Some("valid-refresh-token".to_string()),
            expires_at_ms: i64::MAX / 2,
            client_id: "test-client".to_string(),
            account_email: Some("test@gmail.com".to_string()),
        },
        None,
        endpoints.clone(),
        Arc::clone(&secrets_a),
        Arc::clone(&diag),
    ));
    let transport_b: Arc<dyn SyncTransport> = Arc::new(GoogleDriveTransport::new(
        GoogleOAuthTokens {
            access_token: "fresh-access-token".to_string(),
            refresh_token: Some("valid-refresh-token".to_string()),
            expires_at_ms: i64::MAX / 2,
            client_id: "test-client".to_string(),
            account_email: Some("test@gmail.com".to_string()),
        },
        None,
        endpoints,
        Arc::clone(&secrets_b),
        Arc::clone(&diag),
    ));

    let cipher = pass_cipher("DrivePass2026");
    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        transport_a,
        cipher.clone(),
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        transport_b,
        cipher,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();

    let cancel = AtomicBool::new(false);
    let epoch_a = store_a.policy_epoch();
    for i in 1..=2 {
        let id = match store_a
            .ingest(
                text_snapshot(
                    &format!("drive-synced-item-{i}"),
                    None,
                    None,
                    i * 1000,
                    epoch_a,
                ),
                epoch_a,
            )
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("{other:?}"),
        };
        store_a.toggle_pin(id).unwrap();
        eng_a.enqueue_local_pin(id).unwrap();
        eng_a.sync_once(&cancel).unwrap();
    }

    assert_eq!(state.lock().unwrap().refresh_calls, 1);
    assert!(secrets_a.get(SECRET_GOOGLE_TOKENS).unwrap().is_some());

    let rep_b = eng_b.sync_once(&cancel).unwrap();
    assert_eq!(rep_b.pulled_segments, 2);
    assert_eq!(store_b.stats().unwrap().pinned_items, 2);

    let cleared = eng_b.clear_remote_space().unwrap();
    assert_eq!(cleared, 2);
    assert_eq!(state.lock().unwrap().files.len(), 0);
    assert_eq!(store_b.stats().unwrap().pinned_items, 2);

    shutdown.store(true, Ordering::Release);
    let _ = server_handle.join();
}

#[test]
fn large_outbox_splits_into_bounded_segments() {
    let dir_a = TempDir::new("batch-a");
    let dir_b = TempDir::new("batch-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();

    let cloud = MemoryTransport::default();
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        Arc::new(cloud.clone()),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        Arc::new(cloud.clone()),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();

    let epoch_a = store_a.policy_epoch();
    for i in 0..2 {
        let big = format!("BATCH_{i}_") + &"X".repeat(5 * 1024 * 1024);
        let id = match store_a
            .ingest(text_snapshot(&big, None, None, 1_000 + i, epoch_a), epoch_a)
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("{other:?}"),
        };
        assert!(store_a.toggle_pin(id).unwrap());
        assert!(eng_a.enqueue_local_pin(id).unwrap());
    }

    let rep_a = eng_a.sync_once(&cancel).unwrap();
    assert_eq!(rep_a.pushed_segments, 2);
    assert_eq!(rep_a.pushed_ops, 2);
    assert_eq!(cloud.raw_file_count(), 2);

    let rep_b = eng_b.sync_once(&cancel).unwrap();
    assert_eq!(rep_b.pulled_segments, 2);
    assert_eq!(store_b.stats().unwrap().pinned_items, 2);
}

#[test]
fn disable_after_enable_stops_worker_and_ignores_stale_events() {
    let tmp = TempDir::new("disable-reconcile");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());

    let mut ctrl = SyncController::with_backends(
        store.clone(),
        Arc::clone(&secrets),
        Arc::clone(&diag),
        |_| {},
    );

    ctrl.set_sync_password(SyncProvider::GoogleDrive, "MyPass2026")
        .unwrap();

    let mut settings = AppSettings::default();
    settings.sync.provider = SyncProvider::GoogleDrive;
    settings.sync.password_protected = true;
    ctrl.reconcile(&settings, None);
    let stale_gen = ctrl.current_session_gen();

    settings.sync.provider = SyncProvider::LocalOnly;
    ctrl.reconcile(&settings, None);
    assert!(!ctrl.is_active());

    let stale_mutated = ctrl.apply_event(&SyncControllerEvent::StatusUpdated {
        session_gen: stale_gen.wrapping_add(999),
        snapshot: SyncRuntimeSnapshot {
            provider: SyncProvider::GoogleDrive,
            connected: true,
            ..Default::default()
        },
        local_mutated: true,
        notice: None,
    });
    assert!(!stale_mutated);
    assert_eq!(ctrl.snapshot().provider, SyncProvider::LocalOnly);
    assert_eq!(diag.snapshot().http_requests, 0);
}

#[test]
fn switching_provider_clears_stale_error_and_status() {
    let tmp = TempDir::new("switch-provider-clears-err");
    let store = ClipboardStore::open(tmp.path()).unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let mut ctrl =
        SyncController::with_backends(store, Arc::clone(&secrets), Arc::clone(&diag), |_| {});

    // Simulate an active error snapshot on iCloud (e.g. missing iCloud container or sync error).
    let gen = ctrl.current_session_gen();
    ctrl.apply_event(&SyncControllerEvent::StatusUpdated {
        session_gen: gen,
        snapshot: SyncRuntimeSnapshot {
            provider: SyncProvider::ICloud,
            connected: false,
            synced_pinned_count: 5,
            pending_ops: 2,
            needs_password_unlock: true,
            last_error: Some("未检测到已开启的 iCloud 云盘".to_string()),
            ..Default::default()
        },
        local_mutated: false,
        notice: None,
    });
    assert!(ctrl.snapshot().last_error.is_some());

    // Switching to GoogleDrive must immediately clear the stale iCloud error and counters.
    let mut settings = AppSettings::default();
    settings.sync.provider = SyncProvider::GoogleDrive;
    ctrl.reconcile(&settings, None);

    let snap = ctrl.snapshot();
    assert_eq!(snap.provider, SyncProvider::GoogleDrive);
    assert!(!snap.connected);
    assert!(
        snap.last_error.is_none(),
        "stale iCloud error must not leak into GoogleDrive: {:?}",
        snap.last_error
    );
    assert_eq!(snap.synced_pinned_count, 0);
    assert_eq!(snap.pending_ops, 0);
    assert!(!snap.needs_password_unlock);
}

#[test]
fn icloud_list_creates_sync_dir_and_manual_actions_emit_explicit_notices() {
    let tmp = TempDir::new("icloud-manual-notice");
    let icloud_root = TempDir::new("icloud-dir-auto");
    let sync_dir = icloud_root.path().join(".CliplySync");
    assert!(!sync_dir.exists());

    let store = ClipboardStore::open(tmp.path()).unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let (ev_tx, ev_rx) = mpsc::channel::<SyncControllerEvent>();
    let mut ctrl = SyncController::with_backends(
        store.clone(),
        Arc::clone(&secrets),
        Arc::clone(&diag),
        move |ev| {
            let _ = ev_tx.send(ev);
        },
    )
    .with_icloud_dir(sync_dir.clone());

    assert!(!ctrl.trigger_sync_now());
    assert!(!ctrl.trigger_upload_existing_pinned());

    let mut settings = AppSettings::default();
    settings.sync.provider = SyncProvider::ICloud;
    settings.sync.sync_pinned = true;
    settings.sync.paused = false;
    ctrl.reconcile(&settings, None);
    assert!(ctrl.is_active());

    // Initial background sync completes silently (notice = None) and creates `.CliplySync`.
    let first = ev_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    ctrl.apply_event(&first);
    assert!(sync_dir.is_dir());
    assert!(ctrl.snapshot().last_sync_at_ms.is_some());
    assert!(matches!(
        first,
        SyncControllerEvent::StatusUpdated { notice: None, .. }
    ));

    let recv_notice = |ctrl: &mut SyncController| -> cliply::sync::engine::SyncNotice {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(ev) = ev_rx.recv_timeout(Duration::from_millis(250)) {
                ctrl.apply_event(&ev);
                if let SyncControllerEvent::StatusUpdated {
                    notice: Some(n), ..
                } = ev
                {
                    return n;
                }
            }
        }
        panic!("timed out waiting for manual sync notice");
    };

    // 1) Manual SyncNow with 0 eligible items -> explicit Info notice explaining why 0.
    assert!(ctrl.trigger_sync_now());
    let n1 = recv_notice(&mut ctrl);
    assert_eq!(n1.tone, SyncNoticeTone::Info);
    assert!(
        n1.message.contains("暂无可同步记录"),
        "unexpected: {}",
        n1.message
    );

    // 2) Pin 1 text item locally, then click SyncNow -> auto-enqueues, uploads & reports Success.
    let epoch = store.policy_epoch();
    let id = match store
        .ingest(
            text_snapshot("我的置顶笔记", None, None, 10_000, epoch),
            epoch,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    assert!(store.toggle_pin(id).unwrap());

    assert!(ctrl.trigger_sync_now());
    let n2 = recv_notice(&mut ctrl);
    assert_eq!(n2.tone, SyncNoticeTone::Success);
    assert!(
        n2.message.contains("已上传 1 条"),
        "unexpected: {}",
        n2.message
    );
    assert_eq!(ctrl.snapshot().synced_pinned_count, 1);

    // 3) Subsequent manual SyncNow -> Success "已是最新（共 1 条）".
    assert!(ctrl.trigger_sync_now());
    let n3 = recv_notice(&mut ctrl);
    assert_eq!(n3.tone, SyncNoticeTone::Success);
    assert!(
        n3.message.contains("已是最新"),
        "unexpected: {}",
        n3.message
    );

    ctrl.stop_all_blocking();
}

#[test]
fn recent_history_text_and_optional_images_respect_scopes_limits_dedup_and_encryption() {
    let dir_a = TempDir::new("scope-hist-img-a");
    let dir_b = TempDir::new("scope-hist-img-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();
    let transport = Arc::new(MemoryTransport::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);
    let cipher = pass_cipher("PhotoPass#2026");

    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        transport.clone(),
        cipher.clone(),
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        transport.clone(),
        cipher,
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();

    // Populate Device A with: 1 pinned text, 1 normal history text, 1 oversized (>128 KiB) text, 1 PNG image.
    let ea = store_a.policy_epoch();
    let pin_id = match store_a
        .ingest(text_snapshot("常驻置顶文本", None, None, 1_000, ea), ea)
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    assert!(store_a.toggle_pin(pin_id).unwrap());

    let _hist_id = match store_a
        .ingest(text_snapshot("普通最近文本历史", None, None, 2_000, ea), ea)
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    let big_body = "x".repeat(140 * 1024);
    let _big_id = match store_a
        .ingest(text_snapshot(&big_body, None, None, 3_000, ea), ea)
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    let png = tiny_png();
    let img_snap = CaptureSnapshot {
        change_count: 4_000,
        observed_at_ms: 4_000,
        policy_epoch: ea,
        source: SourceApp {
            name: None,
            bundle_id: None,
        },
        payload: CapturePayload::Image {
            png: png.clone(),
            thumb_png: None,
            width: 1,
            height: 1,
        },
    };
    let _img_id = match store_a.ingest(img_snap, ea).unwrap() {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };

    // Default scope (pinned=true, history=true, images=false):
    // Must sync pinned + small history text ONLY; must skip >128 KiB text and skip image.
    assert_eq!(eng_a.enqueue_in_scope_existing().unwrap(), 2);
    let rep_a1 = eng_a.sync_once(&cancel).unwrap();
    assert_eq!(rep_a1.pushed_ops, 2);
    assert_eq!(rep_a1.pushed_segments, 2); // 1 cliply-seg-v1 + 1 cliply-hist-v1
    let counts_a1 = eng_a.synced_counts();
    assert_eq!(counts_a1.pinned, 1);
    assert_eq!(counts_a1.history, 1);
    assert_eq!(counts_a1.images, 0);

    // Device B with history=false only pulls pinned item (never downloads cliply-hist-v1-*).
    eng_b.set_scope(SyncScope {
        pinned: true,
        history: false,
        images: false,
    });
    let rep_b1 = eng_b.sync_once(&cancel).unwrap();
    assert_eq!(rep_b1.pulled_segments, 1);
    assert_eq!(store_b.stats().unwrap().total_items, 1);
    assert_eq!(store_b.stats().unwrap().pinned_items, 1);

    // Turning history=true on Device B immediately pulls the missed cliply-hist-v1-* segment!
    eng_b.set_scope(SyncScope {
        pinned: true,
        history: true,
        images: false,
    });
    let rep_b2 = eng_b.sync_once(&cancel).unwrap();
    assert_eq!(rep_b2.pulled_segments, 1);
    assert_eq!(store_b.stats().unwrap().total_items, 2);
    assert_eq!(store_b.stats().unwrap().pinned_items, 1);

    // Now enable images on Device A -> uploads 1 encrypted binary `cliply-img-v1-*.cseg`.
    eng_a.set_scope(SyncScope {
        pinned: true,
        history: true,
        images: true,
    });
    assert_eq!(eng_a.enqueue_in_scope_existing().unwrap(), 1);
    // Calling enqueue again must deduplicate by local_item_id/content_hash -> 0 new.
    assert_eq!(eng_a.enqueue_in_scope_existing().unwrap(), 0);
    let rep_a2 = eng_a.sync_once(&cancel).unwrap();
    assert_eq!(rep_a2.pushed_segments, 1);
    assert_eq!(rep_a2.pushed_ops, 1);
    assert_eq!(eng_a.synced_counts().images, 1);

    // Verify encrypted image segment on wire does NOT contain plaintext PNG magic header.
    let all_files = transport.list_segments(DEFAULT_SYNC_SPACE_ID).unwrap();
    let img_seg = all_files
        .iter()
        .find(|f| f.name.starts_with("cliply-img-v1-"))
        .expect("image segment must use cliply-img-v1- prefix");
    let raw_wire = transport.download_segment(&img_seg.file_id).unwrap();
    assert!(
        !bytes_contain(&raw_wire, b"\x89PNG\r\n\x1a\n"),
        "encrypted image segment must not leak plaintext PNG signature"
    );

    // Device B still has images=false -> must NOT download the image segment!
    let rep_b3 = eng_b.sync_once(&cancel).unwrap();
    assert_eq!(rep_b3.pulled_segments, 0);
    assert_eq!(store_b.stats().unwrap().image_items, 0);

    // Device B turns images=true -> pulls image segment and restores PNG bytes intact!
    eng_b.set_scope(SyncScope {
        pinned: true,
        history: true,
        images: true,
    });
    let rep_b4 = eng_b.sync_once(&cancel).unwrap();
    assert_eq!(rep_b4.pulled_segments, 1);
    assert_eq!(store_b.stats().unwrap().image_items, 1);
    assert_eq!(eng_b.synced_counts().images, 1);

    // clear_remote_space removes all 3 prefixes (seg + hist + img).
    let cleared = eng_b.clear_remote_space().unwrap();
    assert_eq!(cleared, 3);
    assert_eq!(
        transport
            .list_segments(DEFAULT_SYNC_SPACE_ID)
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn password_protected_missing_key_blocks_uploads_and_never_falls_back_to_plaintext() {
    let local_dir = TempDir::new("pwd-fail-closed-local");
    let icloud_root = TempDir::new("pwd-fail-closed-cloud");
    let sync_dir = icloud_root.path().join(".CliplySync");

    let store = ClipboardStore::open(local_dir.path()).unwrap();
    let ep = store.policy_epoch();
    let _ = store
        .ingest(
            text_snapshot("TOP_SECRET_NEVER_PLAINTEXT", None, None, 1_000, ep),
            ep,
        )
        .unwrap();

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let (ev_tx, _ev_rx) = mpsc::channel::<SyncControllerEvent>();
    let mut ctrl =
        SyncController::with_backends(store, Arc::clone(&secrets), Arc::clone(&diag), move |ev| {
            let _ = ev_tx.send(ev);
        })
        .with_icloud_dir(sync_dir.clone());

    let mut cfg = AppSettings::default();
    cfg.sync.provider = SyncProvider::ICloud;
    cfg.sync.sync_history = true;
    cfg.sync.password_protected = true;

    ctrl.reconcile(&cfg, None);
    let snap = ctrl.snapshot();
    assert!(snap.connected);
    assert!(snap.needs_password_unlock);
    assert!(!snap.password_enabled);
    assert!(snap.last_error.is_some());
    assert!(
        !ctrl.is_active(),
        "worker must not start without passphrase key"
    );
    assert!(
        !sync_dir.exists() || fs::read_dir(&sync_dir).unwrap().next().is_none(),
        "must not write any plaintext segment when passphrase key is missing"
    );
}

#[test]
fn clear_cloud_prevents_reupload_on_manual_sync_and_restart_while_syncing_new_items() {
    let local_dir = TempDir::new("clear-boundary-local");
    let icloud_root = TempDir::new("clear-boundary-cloud");
    let sync_dir = icloud_root.path().join(".CliplySync");

    let store = ClipboardStore::open(local_dir.path()).unwrap();
    let ep = store.policy_epoch();
    let _ = store
        .ingest(text_snapshot("old-before-clear", None, None, 1_000, ep), ep)
        .unwrap();

    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let (ev_tx, ev_rx) = mpsc::channel::<SyncControllerEvent>();
    let mut ctrl = SyncController::with_backends(
        store.clone(),
        Arc::clone(&secrets),
        Arc::clone(&diag),
        move |ev| {
            let _ = ev_tx.send(ev);
        },
    )
    .with_icloud_dir(sync_dir.clone());

    let mut cfg = AppSettings::default();
    cfg.sync.provider = SyncProvider::ICloud;
    cfg.sync.sync_history = true;

    let file_count = || -> usize {
        fs::read_dir(&sync_dir)
            .map(|rd| rd.flatten().filter(|e| e.path().is_file()).count())
            .unwrap_or(0)
    };
    let next_ev = || ev_rx.recv_timeout(Duration::from_secs(4)).unwrap();

    ctrl.reconcile(&cfg, None);
    let ev = next_ev();
    ctrl.apply_event(&ev);
    assert_eq!(file_count(), 1);

    // Clear cloud space.
    assert!(ctrl.trigger_clear_cloud());
    let ev = next_ev();
    assert!(matches!(
        ev,
        SyncControllerEvent::CloudCleared { result: Ok(_), .. }
    ));
    ctrl.apply_event(&ev);
    assert_eq!(file_count(), 0);
    assert_eq!(store.stats().unwrap().total_items, 1);

    // Manual sync with no new items must NOT re-upload old records.
    assert!(ctrl.trigger_sync_now());
    loop {
        let ev = next_ev();
        ctrl.apply_event(&ev);
        if matches!(
            ev,
            SyncControllerEvent::StatusUpdated {
                notice: Some(_),
                ..
            }
        ) {
            break;
        }
    }
    assert_eq!(file_count(), 0);

    // Restarting worker also must NOT re-upload old records.
    ctrl.stop_all_blocking();
    ctrl.reconcile(&cfg, None);
    let ev = next_ev();
    ctrl.apply_event(&ev);
    assert_eq!(file_count(), 0);

    // Newly captured item after cloud clear MUST still sync normally.
    let new_id = match store
        .ingest(text_snapshot("new-after-clear", None, None, 2_000, ep), ep)
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    ctrl.notify_local_item_captured(new_id);
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline && file_count() == 0 {
        if let Ok(ev) = ev_rx.recv_timeout(Duration::from_millis(200)) {
            ctrl.apply_event(&ev);
        }
    }
    assert_eq!(file_count(), 1);
    ctrl.stop_all_blocking();
}

#[test]
fn delete_everywhere_reaches_history_only_device_across_scopes() {
    let dir_a = TempDir::new("del-cross-scope-a");
    let dir_b = TempDir::new("del-cross-scope-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();
    let transport = Arc::new(MemoryTransport::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        transport.clone(),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    eng_a.set_scope(SyncScope {
        pinned: true,
        history: true,
        images: false,
    });

    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        transport.clone(),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();
    eng_b.set_scope(SyncScope {
        pinned: false,
        history: true,
        images: false,
    });

    let ea = store_a.policy_epoch();
    let id = match store_a
        .ingest(
            text_snapshot("history-then-pin-then-delete", None, None, 1_000, ea),
            ea,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    assert!(eng_a.enqueue_local_captured(id).unwrap());
    eng_a.sync_once(&cancel).unwrap();
    eng_b.sync_once(&cancel).unwrap();
    assert_eq!(store_b.stats().unwrap().total_items, 1);

    assert!(store_a.toggle_pin(id).unwrap());
    assert!(eng_a.enqueue_local_pin(id).unwrap());
    eng_a.sync_once(&cancel).unwrap();
    eng_b.sync_once(&cancel).unwrap();

    assert!(store_a.delete(id).unwrap());
    assert!(eng_a.enqueue_local_delete_everywhere(id).unwrap());
    let pushed = eng_a.sync_once(&cancel).unwrap();
    assert!(pushed.pushed_ops >= 1);

    // Device B has pinned=false, history=true, yet MUST receive cliply-del-v1-* and delete the item.
    let pulled = eng_b.sync_once(&cancel).unwrap();
    assert!(pulled.applied_ops >= 1);
    assert_eq!(store_b.stats().unwrap().total_items, 0);
}

#[test]
fn rolling_history_window_bounds_live_uploads_counts_and_new_device_intake() {
    let cap = cliply::contracts::SYNC_MAX_HISTORY_TEXT_COUNT;
    let dir_a = TempDir::new("rolling-window-a");
    let dir_b = TempDir::new("rolling-window-b");
    let store_a = ClipboardStore::open(dir_a.path()).unwrap();
    let store_b = ClipboardStore::open(dir_b.path()).unwrap();
    let transport = Arc::new(MemoryTransport::default());
    let diag = Arc::new(SyncDiagnostics::default());
    let cancel = AtomicBool::new(false);

    let mut eng_a = SyncEngine::open(
        store_a.clone(),
        transport.clone(),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        Arc::clone(&diag),
    )
    .unwrap();
    eng_a.set_scope(SyncScope {
        pinned: true,
        history: true,
        images: false,
    });

    let mut eng_b = SyncEngine::open(
        store_b.clone(),
        transport.clone(),
        SegmentCipher::Standard,
        DEFAULT_SYNC_SPACE_ID,
        diag,
    )
    .unwrap();
    eng_b.set_scope(SyncScope {
        pinned: false,
        history: true,
        images: false,
    });

    let ea = store_a.policy_epoch();
    for n in 1..=(cap + 2) {
        let id = match store_a
            .ingest(
                text_snapshot(
                    &format!("rolling-item-{n}"),
                    None,
                    None,
                    (n as i64) * 1_000,
                    ea,
                ),
                ea,
            )
            .unwrap()
        {
            IngestOutcome::Inserted { id, .. } => id,
            other => panic!("{other:?}"),
        };
        assert!(eng_a.enqueue_local_captured(id).unwrap());
    }

    // Before upload completes, synced_counts must not count unuploaded outbox rows.
    assert_eq!(eng_a.synced_counts().history, 0);
    assert_eq!(eng_a.pending_ops_count(), cap + 2);

    let rep_a = eng_a.sync_once(&cancel).unwrap();
    assert_eq!(rep_a.pushed_ops, cap);
    assert_eq!(eng_a.synced_counts().history, cap);

    // New device receives at most `cap` items.
    eng_b.sync_once(&cancel).unwrap();
    assert_eq!(store_b.stats().unwrap().total_items, cap);
    assert_eq!(eng_b.synced_counts().history, cap);

    // One more live capture after steady state keeps synced count bounded and preserves all local items.
    let extra_id = match store_a
        .ingest(
            text_snapshot(
                "rolling-item-extra",
                None,
                None,
                ((cap + 3) as i64) * 1_000,
                ea,
            ),
            ea,
        )
        .unwrap()
    {
        IngestOutcome::Inserted { id, .. } => id,
        other => panic!("{other:?}"),
    };
    assert!(eng_a.enqueue_local_captured(extra_id).unwrap());
    eng_a.sync_once(&cancel).unwrap();
    assert_eq!(eng_a.synced_counts().history, cap);
    assert_eq!(store_a.stats().unwrap().total_items, cap + 3);
}

#[test]
fn google_account_key_stays_stable_across_token_rotation_when_email_present() {
    let t1 = GoogleOAuthTokens {
        access_token: "acc-1".to_string(),
        refresh_token: Some("ref-1".to_string()),
        expires_at_ms: 1000,
        client_id: "cid-1".to_string(),
        account_email: Some("User@Example.COM ".to_string()),
    };
    let t2 = GoogleOAuthTokens {
        access_token: "acc-2".to_string(),
        refresh_token: Some("ref-2".to_string()),
        expires_at_ms: 2000,
        client_id: "cid-1".to_string(),
        account_email: Some("user@example.com".to_string()),
    };
    assert_eq!(
        cliply::sync::engine::derive_google_account_key(&t1),
        cliply::sync::engine::derive_google_account_key(&t2)
    );
}
