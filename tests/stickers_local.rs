use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use cliply::contracts::{IMAGE_MEMORY_CACHE_BUDGET_BYTES, THUMB_MAX_PX};
use cliply::media::{decode_png_to_bitmap_bounded, encode_rgba_png, BoundedBitmapCache};
use cliply::storage::stickers::{
    read_bounded_sticker_file, sticker_thumb_cache_key, StickerFormat, StickerImportResult,
    StickerPackFilter, StickerStore, MAX_STICKER_BYTES,
};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cliply-sticker-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_png(seed: u8) -> Vec<u8> {
    let mut rgba = vec![0u8; 16 * 16 * 4];
    for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px[0] = seed.wrapping_add(i as u8);
        px[1] = seed.wrapping_mul(3);
        px[2] = 180;
        px[3] = 255;
    }
    encode_rgba_png(16, 16, &rgba).unwrap()
}

/// Minimal valid 1x1 GIF89a (losslessly preserved by StickerStore on macOS).
#[cfg(target_os = "macos")]
fn sample_gif89a() -> Vec<u8> {
    vec![
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, // GIF89a
        0x01, 0x00, 0x01, 0x00, // 1x1
        0x80, 0x00, 0x00, // GCT flag
        0xFF, 0x00, 0x00, // color 0: red
        0x00, 0x00, 0x00, // color 1: black
        0x21, 0xF9, 0x04, 0x01, 0x0A, 0x00, 0x01, 0x00, // GCE
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, // Image desc
        0x02, 0x02, 0x44, 0x01, 0x00, // LZW data
        0x3B, // Trailer
    ]
}

#[test]
fn stickers_support_png_and_lossless_gif_dedup_packs_pagination_and_frequent() {
    let tmp = TempDir::new("core");
    let store = StickerStore::open(&tmp.0).unwrap();

    // Default pack exists
    let packs = store.list_packs().unwrap();
    assert_eq!(packs.len(), 1);
    let default_pack_id = packs[0].id;

    // Import PNG + duplicate check
    let png = sample_png(1);
    let added = store.import_bytes(&png, None, Some("猫猫 震惊")).unwrap();
    assert!(added.is_added());
    let png_item = added.item().clone();
    assert_eq!(png_item.format, StickerFormat::Png);
    assert!(store.blob_path(&png_item.blob_rel).is_file());
    assert!(!store
        .read_thumb_bytes(&png_item.thumb_rel)
        .unwrap()
        .is_empty());

    let dup = store.import_bytes(&png, None, Some("重复")).unwrap();
    assert!(matches!(dup, StickerImportResult::Duplicate(it) if it.id == png_item.id));

    // Import GIF89a on macOS (CGImageSource decodes GIF dimensions & first-frame thumb);
    // on non-macOS (where Stickers UI is disabled and image decoding is PNG-only), use a second PNG.
    #[cfg(target_os = "macos")]
    let second_item = {
        let gif = sample_gif89a();
        let gif_res = store.import_bytes(&gif, None, Some("动图 开心")).unwrap();
        assert!(gif_res.is_added());
        let gif_item = gif_res.item().clone();
        assert_eq!(gif_item.format, StickerFormat::Gif);
        assert_eq!(fs::read(store.blob_path(&gif_item.blob_rel)).unwrap(), gif);
        gif_item
    };
    #[cfg(not(target_os = "macos"))]
    let second_item = {
        let png2 = sample_png(2);
        let res = store.import_bytes(&png2, None, Some("动图 开心")).unwrap();
        assert!(res.is_added());
        res.item().clone()
    };

    // Search by label
    let found = store
        .query_page(StickerPackFilter::All, "猫猫", 0, 20)
        .unwrap();
    assert_eq!(found.total_count, 1);
    assert_eq!(found.items[0].id, png_item.id);

    // Frequent tab starts empty, then sorts by use_count
    assert_eq!(
        store
            .query_page(StickerPackFilter::Frequent, "", 0, 20)
            .unwrap()
            .total_count,
        0
    );
    store.record_use(second_item.id).unwrap();
    store.record_use(second_item.id).unwrap();
    store.record_use(png_item.id).unwrap();
    let freq = store
        .query_page(StickerPackFilter::Frequent, "", 0, 20)
        .unwrap();
    assert_eq!(freq.total_count, 2);
    assert_eq!(freq.items[0].id, second_item.id);
    assert_eq!(freq.items[1].id, png_item.id);

    // Custom pack CRUD & safe migration on pack delete
    let cat_pack = store.create_pack("猫猫合集").unwrap();
    store.move_to_pack(png_item.id, cat_pack.id).unwrap();
    let in_cat = store
        .query_page(StickerPackFilter::Pack(cat_pack.id), "", 0, 20)
        .unwrap();
    assert_eq!(in_cat.total_count, 1);

    store.rename_pack(cat_pack.id, "猫咪合集").unwrap();
    store.delete_pack(cat_pack.id).unwrap();
    let moved_back = store.get(png_item.id).unwrap().unwrap();
    assert_eq!(moved_back.pack_id, default_pack_id);

    // Pagination across 25 items (20 per page -> page 0 = 20, page 1 = 5)
    for seed in 10..33u8 {
        store.import_bytes(&sample_png(seed), None, None).unwrap();
    }
    let p0 = store.query_page(StickerPackFilter::All, "", 0, 20).unwrap();
    let p1 = store.query_page(StickerPackFilter::All, "", 1, 20).unwrap();
    assert_eq!(p0.total_count, 25);
    assert_eq!(p0.total_pages, 2);
    assert_eq!(p0.items.len(), 20);
    assert_eq!(p1.items.len(), 5);

    // Delete removes DB row & files
    assert!(store.delete_sticker(second_item.id).unwrap());
    assert!(!store.blob_path(&second_item.blob_rel).exists());
}

#[test]
fn read_bounded_sticker_file_rejects_oversized_sparse_file_before_allocating() {
    let tmp = TempDir::new("oversized");
    let big_path = tmp.0.join("huge_4k_video.mp4");
    let file = fs::File::create(&big_path).unwrap();
    // Sparse 25 MiB file (> 20 MiB MAX_STICKER_BYTES) uses negligible disk blocks.
    file.set_len(MAX_STICKER_BYTES as u64 + 5 * 1024 * 1024)
        .unwrap();
    drop(file);

    let err = read_bounded_sticker_file(&big_path).unwrap_err();
    assert!(err.contains("20 MB"), "unexpected error: {err}");

    let store = StickerStore::open(&tmp.0).unwrap();
    let import_err = store.import_file(&big_path, None, None).unwrap_err();
    assert!(
        import_err.contains("20 MB"),
        "unexpected error: {import_err}"
    );
    assert_eq!(store.total_count(), 0);
}

#[test]
fn sticker_store_enforces_low_memory_pragmas_and_startup_orphan_gc() {
    let tmp = TempDir::new("pragmas_gc");
    let live_blob;
    let live_thumb;
    {
        let store = StickerStore::open(&tmp.0).unwrap();
        let added = store
            .import_bytes(&sample_png(7), None, Some("keep"))
            .unwrap();
        let item = added.item();
        live_blob = item.blob_rel.clone();
        live_thumb = item.thumb_rel.clone();
        store.shrink_memory();

        // Plant crash leftovers in tmp/, blobs/, and thumbs/
        let root = store.root_dir();
        fs::write(root.join("tmp").join("sticker-crash.tmp"), b"partial").unwrap();
        fs::write(root.join("blobs").join("orphan.png"), b"orphan-blob").unwrap();
        fs::write(root.join("thumbs").join("orphan.png"), b"orphan-thumb").unwrap();
    }

    // Reopen must self-heal tmp/ and orphan blobs/thumbs while keeping live sticker intact.
    let reopened = StickerStore::open(&tmp.0).unwrap();
    let root = reopened.root_dir();
    assert!(!root.join("tmp").join("sticker-crash.tmp").exists());
    assert!(!root.join("blobs").join("orphan.png").exists());
    assert!(!root.join("thumbs").join("orphan.png").exists());
    assert!(root.join("blobs").join(&live_blob).is_file());
    assert!(root.join("thumbs").join(&live_thumb).is_file());
    assert_eq!(reopened.total_count(), 1);

    // Verify low-memory PRAGMAs on stickers.db (matching ClipboardDb)
    let conn = rusqlite::Connection::open(root.join("stickers.db")).unwrap();
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
}

#[test]
fn property_sticker_store_invariants_and_shared_2mib_bitmap_budget() {
    let tmp = TempDir::new("prop");
    let store = StickerStore::open(&tmp.0).unwrap();

    // Deterministic LCG property test over 120 randomized CRUD operations.
    let mut rng: u64 = 0x5eed_cafe_1234_5678;
    let mut next_u64 = || {
        rng = rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        rng
    };

    let mut live_ids: Vec<i64> = Vec::new();
    let mut pack_seq = 0usize;

    for step in 0..120usize {
        let op = (next_u64() >> 32) % 6;
        match op {
            0 | 1 => {
                // Import unique or duplicate PNG/GIF
                let seed = ((next_u64() >> 24) % 40) as u8;
                #[cfg(target_os = "macos")]
                let data = if seed == 0 {
                    sample_gif89a()
                } else {
                    sample_png(seed)
                };
                #[cfg(not(target_os = "macos"))]
                let data = sample_png(seed);
                let packs = store.list_packs().unwrap();
                let pid = packs[(next_u64() as usize) % packs.len()].id;
                let res = store
                    .import_bytes(&data, Some(pid), Some(&format!("tag_{step}")))
                    .unwrap();
                if res.is_added() {
                    live_ids.push(res.item().id);
                }
            }
            2 => {
                // Create a new pack
                pack_seq += 1;
                let _ = store.create_pack(&format!("分组_{pack_seq}"));
            }
            3 if !live_ids.is_empty() => {
                // Move sticker to another pack
                let sid = live_ids[(next_u64() as usize) % live_ids.len()];
                let packs = store.list_packs().unwrap();
                let pid = packs[(next_u64() as usize) % packs.len()].id;
                store.move_to_pack(sid, pid).unwrap();
            }
            4 => {
                // Delete a pack (must never delete the last pack and must never lose stickers)
                let packs = store.list_packs().unwrap();
                let before_total = store.total_count();
                let target = packs[(next_u64() as usize) % packs.len()].id;
                if packs.len() <= 1 {
                    assert!(store.delete_pack(target).is_err());
                } else {
                    store.delete_pack(target).unwrap();
                    assert_eq!(store.total_count(), before_total);
                }
            }
            5 if !live_ids.is_empty() => {
                // Delete a sticker and verify files are removed immediately
                let idx = (next_u64() as usize) % live_ids.len();
                let sid = live_ids.swap_remove(idx);
                assert!(store.delete_sticker(sid).unwrap());
            }
            _ => {}
        }

        // Assert invariants on every single step:
        let packs = store.list_packs().unwrap();
        assert!(!packs.is_empty(), "must always retain at least one pack");
        let sum_pack_counts: usize = packs.iter().map(|p| p.count).sum();
        let total = store.total_count();
        assert_eq!(sum_pack_counts, total);
        assert_eq!(total, live_ids.len());
    }

    // Verify exact 1:1 parity between DB rows and files on disk (zero orphan files).
    let root = store.root_dir();
    let blob_files = fs::read_dir(root.join("blobs")).unwrap().count();
    let thumb_files = fs::read_dir(root.join("thumbs")).unwrap().count();
    assert_eq!(blob_files, live_ids.len());
    assert_eq!(thumb_files, live_ids.len());

    // Batch move, batch label update, and batch delete invariants.
    let batch_pack = store.create_pack("批量分组").unwrap();
    let mut batch_ids = Vec::new();
    for seed in 200..204u8 {
        let added = store.import_bytes(&sample_png(seed), None, None).unwrap();
        batch_ids.push(added.item().id);
    }
    assert_eq!(
        store.move_many_to_pack(&batch_ids, batch_pack.id).unwrap(),
        4
    );
    assert_eq!(store.update_many_labels(&batch_ids, "批量标签").unwrap(), 4);
    let moved_page = store
        .query_page(StickerPackFilter::Pack(batch_pack.id), "批量标签", 0, 20)
        .unwrap();
    assert_eq!(moved_page.total_count, 4);
    assert_eq!(store.delete_many_stickers(&batch_ids).unwrap(), 4);
    assert_eq!(
        store
            .query_page(StickerPackFilter::Pack(batch_pack.id), "", 0, 20)
            .unwrap()
            .total_count,
        0
    );
    assert_eq!(
        fs::read_dir(root.join("blobs")).unwrap().count(),
        live_ids.len()
    );
    assert_eq!(
        fs::read_dir(root.join("thumbs")).unwrap().count(),
        live_ids.len()
    );

    // Shared 2 MiB BoundedBitmapCache invariant: interleaved positive history IDs and negative
    // sticker IDs must never collide and must never exceed IMAGE_MEMORY_CACHE_BUDGET_BYTES.
    let mut cache = BoundedBitmapCache::default();
    let gen = cache.generation();
    let big_rgba = vec![200u8; 192 * 192 * 4]; // 147,456 B per thumbnail
    let big_png = encode_rgba_png(192, 192, &big_rgba).unwrap();
    for id in 1i64..=30 {
        let hist_bmp = decode_png_to_bitmap_bounded(&big_png).unwrap();
        let sticker_bmp = decode_png_to_bitmap_bounded(&big_png).unwrap();
        assert_ne!((id, THUMB_MAX_PX), sticker_thumb_cache_key(id));
        cache.insert_if_current(gen, (id, THUMB_MAX_PX), hist_bmp);
        assert!(cache.used_bytes() <= IMAGE_MEMORY_CACHE_BUDGET_BYTES);
        cache.insert_if_current(gen, sticker_thumb_cache_key(id), sticker_bmp);
        assert!(cache.used_bytes() <= IMAGE_MEMORY_CACHE_BUDGET_BYTES);
    }
    assert!(cache.used_bytes() > 0);
    cache.reset_generation();
    assert_eq!(cache.used_bytes(), 0);
}
