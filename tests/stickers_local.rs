use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use cliply::media::encode_rgba_png;
use cliply::storage::stickers::{
    StickerFormat, StickerImportResult, StickerPackFilter, StickerStore,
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
    for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
        px[0] = seed.wrapping_add(i as u8);
        px[1] = seed.wrapping_mul(3);
        px[2] = 180;
        px[3] = 255;
    }
    encode_rgba_png(16, 16, &rgba).unwrap()
}

/// Minimal valid 1x1 GIF89a (losslessly preserved by StickerStore).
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

    // Import GIF89a -> preserved byte-for-byte
    let gif = sample_gif89a();
    let gif_res = store.import_bytes(&gif, None, Some("动图 开心")).unwrap();
    assert!(gif_res.is_added());
    let gif_item = gif_res.item().clone();
    assert_eq!(gif_item.format, StickerFormat::Gif);
    assert_eq!(fs::read(store.blob_path(&gif_item.blob_rel)).unwrap(), gif);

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
    store.record_use(gif_item.id).unwrap();
    store.record_use(gif_item.id).unwrap();
    store.record_use(png_item.id).unwrap();
    let freq = store
        .query_page(StickerPackFilter::Frequent, "", 0, 20)
        .unwrap();
    assert_eq!(freq.total_count, 2);
    assert_eq!(freq.items[0].id, gif_item.id);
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
    assert!(store.delete_sticker(gif_item.id).unwrap());
    assert!(!store.blob_path(&gif_item.blob_rel).exists());
}
