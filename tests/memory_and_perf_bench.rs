use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cliply::contracts::{
    now_ms, AppSettings, CapturePayload, CaptureSnapshot, FilterKind, IngestOutcome, QueryRequest,
    SourceApp, THUMB_MAX_PX,
};
use cliply::media::{
    decode_png_to_bitmap_bounded, global_decode_counter, make_thumb_png_from_rgba,
    BoundedBitmapCache,
};
use cliply::platform::process_footprint_bytes;
use cliply::storage::ClipboardStore;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cliply_bench_{}_{}_{}",
        name,
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn synthetic_rgba(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            buf[idx] = ((x.wrapping_mul(3) + seed * 17) & 0xff) as u8;
            buf[idx + 1] = ((y.wrapping_mul(5) + seed * 29) & 0xff) as u8;
            buf[idx + 2] = ((x ^ y ^ seed) & 0xff) as u8;
            buf[idx + 3] = 255;
        }
    }
    buf
}

fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    if samples.is_empty() {
        return 0.0;
    }
    let idx = ((samples.len() as f64 * p).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len() - 1);
    samples[idx]
}

#[test]
#[ignore]
fn v1_synthetic_200_images_and_1000_texts_perf_and_memory() {
    let dir = temp_dir("v1");
    let store = ClipboardStore::open(&dir).expect("open temp store");
    let settings = AppSettings {
        max_items: 2000,
        max_disk_mb: 2048,
        retention_days: 365,
        ..Default::default()
    };
    store.update_settings(settings).expect("update settings");

    let fp_initial = process_footprint_bytes().unwrap_or(0);
    let epoch = store.policy_epoch();

    // 1. Ingest 1,000 unique texts (mixed Chinese + English)
    let t_text = Instant::now();
    for i in 0..1000usize {
        let plain = format!(
            "第 {i} 条剪贴板记录 Cliply perf sample 测试关键词_{}",
            i % 25
        );
        let snap = CaptureSnapshot {
            change_count: i as i64 + 1,
            observed_at_ms: now_ms(),
            source: SourceApp {
                bundle_id: Some("com.apple.TextEdit".to_string()),
                name: Some("文本编辑".to_string()),
            },
            payload: CapturePayload::Text {
                plain,
                rtf: None,
                html: None,
            },
            policy_epoch: epoch,
        };
        assert!(matches!(
            store.ingest(snap, epoch).unwrap(),
            IngestOutcome::Inserted { .. }
        ));
    }
    let text_ingest_ms = t_text.elapsed().as_secs_f64() * 1000.0;

    // 2. Ingest 200 distinct Retina-aspect synthetic screenshots (encoded PNG + 192px thumb)
    let t_img = Instant::now();
    let img_w = 1280u32;
    let img_h = 800u32;
    let mut first_image_ids = Vec::new();
    for i in 0..200u32 {
        let rgba = synthetic_rgba(img_w, img_h, i + 1);
        let png = cliply::media::encode_rgba_png(img_w, img_h, &rgba).expect("encode png");
        let thumb_png =
            make_thumb_png_from_rgba(img_w, img_h, &rgba, THUMB_MAX_PX).expect("make thumb");
        drop(rgba);
        let snap = CaptureSnapshot {
            change_count: 2000 + i as i64,
            observed_at_ms: now_ms(),
            source: SourceApp {
                bundle_id: Some("app.sniply.desktop".to_string()),
                name: Some("Sniply".to_string()),
            },
            payload: CapturePayload::Image {
                png,
                width: img_w,
                height: img_h,
                thumb_png: Some(thumb_png),
            },
            policy_epoch: epoch,
        };
        if let IngestOutcome::Inserted { id, .. } = store.ingest(snap, epoch).unwrap() {
            first_image_ids.push(id);
        }
    }
    let img_ingest_ms = t_img.elapsed().as_secs_f64() * 1000.0;
    let fp_after_ingest = process_footprint_bytes().unwrap_or(0);

    // 3. Query latency across 100 mixed Chinese/English queries (no image decoding)
    let mut query_ms = Vec::with_capacity(100);
    let queries = [
        "测试",
        "关键词_7",
        "Cliply",
        "第 50",
        "记录",
        "sample",
        "88",
        "",
    ];
    for i in 0..100usize {
        let filter = if i % 5 == 0 {
            FilterKind::Image
        } else {
            FilterKind::All
        };
        let q = if filter == FilterKind::Image {
            String::new()
        } else {
            queries[i % queries.len()].to_string()
        };
        let t0 = Instant::now();
        let page = store
            .query(&QueryRequest {
                request_id: i as u64 + 1,
                text: q,
                filter,
                offset: 0,
                limit: 100,
            })
            .expect("query");
        query_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        if filter == FilterKind::Image {
            assert_eq!(page.total_count, 200);
        }
    }
    let q_p50 = percentile_ms(&mut query_ms.clone(), 0.50);
    let q_p95 = percentile_ms(&mut query_ms.clone(), 0.95);
    let q_max = query_ms.iter().copied().fold(0.0f64, f64::max);

    // 4. Populate bounded thumbnail cache using the REAL global decode counter
    let counter = global_decode_counter();
    counter.reset();
    let mut cache = BoundedBitmapCache::default();
    let gen = cache.generation();
    for id in first_image_ids.iter().take(200) {
        let detail = store.detail_preview(*id).unwrap().unwrap();
        let thumb_rel = detail.summary.thumb_path.expect("thumb present");
        let thumb_bytes = store.read_thumb_bytes(&thumb_rel).expect("read thumb");
        let bmp = decode_png_to_bitmap_bounded(&thumb_bytes).expect("decode thumb");
        cache.insert_if_current(gen, (*id, THUMB_MAX_PX), bmp);
        assert!(cache.used_bytes() <= cliply::contracts::IMAGE_MEMORY_CACHE_BUDGET_BYTES);
    }
    assert_eq!(counter.thumb_decodes(), 200);
    assert_eq!(counter.full_image_decodes(), 0);
    let fp_with_cache = process_footprint_bytes().unwrap_or(0);

    // Measure O(1) stats latency across 50 iterations (no directory traversal!)
    let mut stats_us = Vec::with_capacity(50);
    let mut stats = store.stats().expect("stats");
    for _ in 0..50 {
        let t0 = Instant::now();
        stats = store.stats().expect("stats");
        stats_us.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
    }
    let stats_p50_us = percentile_ms(&mut stats_us.clone(), 0.50);
    let stats_p95_us = percentile_ms(&mut stats_us.clone(), 0.95);

    // 5. Simulate window close -> reset generation, shrink SQLite & hint malloc zones
    cache.reset_generation();
    store.shrink_memory();
    cliply::platform::release_memory_pressure();
    assert_eq!(cache.used_bytes(), 0);
    assert_eq!(cache.len(), 0);
    std::thread::sleep(Duration::from_millis(200));
    let fp_after_clear = process_footprint_bytes().unwrap_or(0);

    println!(
        "STATS total={} images={} texts={} blobs={:.2}MiB thumbs={:.2}MiB db={:.2}MiB (stats p50={stats_p50_us:.1}us p95={stats_p95_us:.1}us)",
        stats.total_items,
        stats.image_items,
        stats.text_items,
        stats.blobs_bytes as f64 / 1_048_576.0,
        stats.thumbs_bytes as f64 / 1_048_576.0,
        stats.db_bytes as f64 / 1_048_576.0
    );
    println!("INGEST text_1000={text_ingest_ms:.1}ms image_200={img_ingest_ms:.1}ms");
    println!("QUERY_MS p50={q_p50:.2} p95={q_p95:.2} max={q_max:.2}");
    println!(
        "DECODES thumb={} full_image={}",
        counter.thumb_decodes(),
        counter.full_image_decodes()
    );
    println!(
        "FOOTPRINT_MIB initial={:.2} after_ingest={:.2} with_cache={:.2} after_clear={:.2}",
        fp_initial as f64 / 1_048_576.0,
        fp_after_ingest as f64 / 1_048_576.0,
        fp_with_cache as f64 / 1_048_576.0,
        fp_after_clear as f64 / 1_048_576.0
    );

    assert_eq!(stats.total_items, 1200);
    assert_eq!(stats.image_items, 200);
    assert_eq!(stats.text_items, 1000);
    assert!(q_p95 <= 30.0, "query p95 exceeded 30 ms: {q_p95:.2} ms");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore]
fn v013_stress_large_text_100mb_images_and_100k_items() {
    // 1. 19.5 MiB single-line + 1/5/15 MiB multi-line text -> verify zero FTS5 bloat
    let dir = temp_dir("v013_stress");
    let store = ClipboardStore::open(&dir).expect("open store");
    store
        .update_settings(AppSettings {
            max_items: 100_000,
            max_disk_mb: 2048,
            max_item_mb: 20,
            retention_days: 365,
            ..Default::default()
        })
        .unwrap();
    let epoch = store.policy_epoch();

    let fp_start = process_footprint_bytes().unwrap_or(0);
    for (idx, target_len) in [1_000_000usize, 5_000_000, 15_000_000, 19_500_000]
        .into_iter()
        .enumerate()
    {
        let mut s = String::with_capacity(target_len);
        s.push_str(&format!("CLIPLY_STRESS_{idx}_HEAD "));
        let chunk = if idx == 3 {
            "single_line_no_newline_0123456789abcdef_"
        } else {
            "multi_line_payload_cliply_0123456789abcdef\n"
        };
        while s.len() + chunk.len() < target_len {
            s.push_str(chunk);
        }
        let snap = CaptureSnapshot {
            change_count: idx as i64 + 1,
            observed_at_ms: now_ms(),
            source: SourceApp {
                bundle_id: Some("com.apple.Terminal".to_string()),
                name: Some("Terminal".to_string()),
            },
            payload: CapturePayload::Text {
                plain: s,
                rtf: None,
                html: None,
            },
            policy_epoch: epoch,
        };
        assert!(matches!(
            store.ingest(snap, epoch).unwrap(),
            IngestOutcome::Inserted { .. }
        ));
        store.shrink_memory();
        cliply::platform::release_memory_pressure();
    }
    let stats_text = store.stats().unwrap();
    let fp_after_texts = process_footprint_bytes().unwrap_or(0);
    println!(
        "LARGE_TEXTS(40.5MB) db={:.2}MiB blobs={:.2}MiB total={:.2}MiB fp={:.2}MiB",
        stats_text.db_bytes as f64 / 1_048_576.0,
        stats_text.blobs_bytes as f64 / 1_048_576.0,
        stats_text.total_disk_bytes() as f64 / 1_048_576.0,
        fp_after_texts as f64 / 1_048_576.0
    );
    assert!(
        stats_text.db_bytes < 10 * 1024 * 1024,
        "40.5MB texts bloated DB to {:.2} MiB",
        stats_text.db_bytes as f64 / 1_048_576.0
    );

    // 2. 22 unique large images (~100 MB raw RGBA / high-entropy PNG) -> check steady-state footprint
    let mut total_png_bytes = 0usize;
    for i in 0..22u32 {
        let (w, h) = if i < 10 { (1920, 1080) } else { (2560, 1440) };
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut state: u32 = 0x9e37_79b9u32.wrapping_mul(i + 1);
        for px in rgba.as_chunks_mut::<4>().0 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            px[0] = (state >> 24) as u8;
            px[1] = (state >> 16) as u8;
            px[2] = (state >> 8) as u8;
            px[3] = 255;
        }
        let png = cliply::media::encode_rgba_png(w, h, &rgba).unwrap();
        drop(rgba);
        total_png_bytes += png.len();
        let thumb_png = cliply::platform::make_thumbnail_png(&png, THUMB_MAX_PX)
            .ok()
            .map(|(t, _, _)| t);
        let snap = CaptureSnapshot {
            change_count: 100 + i as i64,
            observed_at_ms: now_ms(),
            source: SourceApp {
                bundle_id: Some("com.apple.Preview".to_string()),
                name: Some("Preview".to_string()),
            },
            payload: CapturePayload::Image {
                png,
                width: w,
                height: h,
                thumb_png,
            },
            policy_epoch: epoch,
        };
        let _ = store.ingest(snap, epoch).unwrap();
        store.shrink_memory();
        cliply::platform::release_memory_pressure();
    }
    std::thread::sleep(Duration::from_millis(200));
    let fp_after_100mb_imgs = process_footprint_bytes().unwrap_or(0);
    println!(
        "LARGE_IMAGES(22 imgs, {:.2}MiB PNG) fp_start={:.2}MiB fp_steady={:.2}MiB",
        total_png_bytes as f64 / 1_048_576.0,
        fp_start as f64 / 1_048_576.0,
        fp_after_100mb_imgs as f64 / 1_048_576.0
    );

    // 3. Seed 100,000 rows directly & test O(1) ingest + FTS5 query latency
    let dir_100k = temp_dir("v013_100k");
    {
        let store_100k = ClipboardStore::open(&dir_100k).unwrap();
        store_100k
            .update_settings(AppSettings {
                max_items: 100_000,
                max_disk_mb: 4096,
                retention_days: 365,
                ..Default::default()
            })
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(dir_100k.join("cliply.db")).unwrap();
        conn.execute_batch("PRAGMA synchronous=OFF; BEGIN;")
            .unwrap();
        {
            let mut stmt = conn
                .prepare(
                    "INSERT INTO items (
                        kind, content_hash, title, subtitle, plain_text,
                        pinned, byte_size, file_count, has_rich_format,
                        created_at_ms, last_used_at_ms, blob_disk_bytes, thumb_disk_bytes
                    ) VALUES ('text', ?1, ?2, '', ?2, 0, ?3, 0, 0, ?4, ?4, 0, 0)",
                )
                .unwrap();
            let base = now_ms() - 200_000;
            for i in 0..100_000i64 {
                let text = if i == 50_000 {
                    "Cliply 10万条极限压测命中词_TARGET_NEEDLE_100K".to_string()
                } else {
                    format!("第 {i} 条历史记录 cliply extreme benchmark item_{i}")
                };
                let hash = format!("seedhash_{i:08}");
                let ts = base + i;
                stmt.execute(rusqlite::params![hash, text, text.len() as i64, ts])
                    .unwrap();
            }
        }
        conn.execute_batch("COMMIT;").unwrap();
    }
    let t_open = Instant::now();
    let store_100k = ClipboardStore::open(&dir_100k).unwrap();
    let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
    let epoch_100k = store_100k.policy_epoch();

    let t_page = Instant::now();
    let page0 = store_100k
        .query(&QueryRequest {
            request_id: 1,
            text: String::new(),
            filter: FilterKind::All,
            offset: 0,
            limit: 200,
        })
        .unwrap();
    let page_ms = t_page.elapsed().as_secs_f64() * 1000.0;

    let t_search = Instant::now();
    let hits = store_100k
        .query(&QueryRequest {
            request_id: 2,
            text: "TARGET_NEEDLE_100K".to_string(),
            filter: FilterKind::All,
            offset: 0,
            limit: 50,
        })
        .unwrap();
    let search_ms = t_search.elapsed().as_secs_f64() * 1000.0;

    let t_ingest = Instant::now();
    let res = store_100k
        .ingest(
            CaptureSnapshot {
                change_count: 999_999,
                observed_at_ms: now_ms(),
                source: SourceApp {
                    bundle_id: None,
                    name: None,
                },
                payload: CapturePayload::Text {
                    plain: "100k_new_live_paste_after_seed".to_string(),
                    rtf: None,
                    html: None,
                },
                policy_epoch: epoch_100k,
            },
            epoch_100k,
        )
        .unwrap();
    let ingest_100k_ms = t_ingest.elapsed().as_secs_f64() * 1000.0;
    let fp_100k = process_footprint_bytes().unwrap_or(0);

    println!(
        "EXTREME_100K total={} open={open_ms:.1}ms page0={page_ms:.1}ms fts_search={search_ms:.1}ms(hits={}) live_ingest={ingest_100k_ms:.1}ms({res:?}) fp={:.2}MiB",
        page0.total_count,
        hits.total_count,
        fp_100k as f64 / 1_048_576.0
    );
    assert_eq!(page0.total_count, 100_000);
    assert_eq!(hits.total_count, 1);
    assert!(matches!(res, IngestOutcome::Inserted { evicted: 1, .. }));

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir_100k);
}
