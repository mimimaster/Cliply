use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::contracts::{now_ms, AppSettings, CapturePayload, ItemKind};
use crate::storage::blobs::BlobStore;
use crate::storage::db::{ClipboardDb, ImportItemOutcome, ImportRecordInput};
use crate::storage::is_valid_png_dimensions;

pub const EXCHANGE_SCHEMA_V1: &str = "cliply.exchange.v1";
pub const MAX_IMPORT_FILE_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_IMPORT_ITEMS: usize = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeDocument {
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub items: Vec<ExchangeItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeItem {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtf_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_paths: Option<Vec<String>>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ImportPreview {
    pub path: PathBuf,
    pub total_items: usize,
    pub text_count: usize,
    pub image_count: usize,
    pub file_count: usize,
    pub favorite_count: usize,
    pub duplicate_count: usize,
    pub skipped_count: usize,
    pub new_count: usize,
}

#[derive(Debug, Clone)]
pub struct ImportReport {
    pub imported: usize,
    pub duplicates: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone)]
pub struct ExportReport {
    pub exported: usize,
    pub skipped_images: usize,
}

pub fn preview_import(
    db: &ClipboardDb,
    path: &Path,
    settings: &AppSettings,
) -> Result<ImportPreview, String> {
    let doc = load_document(path)?;
    let base_dir = path.parent();
    let max_item_bytes = settings.max_item_bytes();
    let fallback_ts = now_ms();

    let mut seen_hashes = HashSet::new();
    let mut text_count = 0usize;
    let mut image_count = 0usize;
    let mut file_count = 0usize;
    let mut favorite_count = 0usize;
    let mut duplicate_count = 0usize;
    let mut skipped_count = 0usize;
    let mut new_count = 0usize;

    for item in &doc.items {
        let Ok(parsed) = parse_exchange_item(item, base_dir, max_item_bytes, fallback_ts) else {
            skipped_count += 1;
            continue;
        };
        let Ok((kind, hash)) = db.preview_import_hash(parsed.payload, settings) else {
            skipped_count += 1;
            continue;
        };
        if seen_hashes.contains(&hash) || db.has_content_hash(&hash)? {
            duplicate_count += 1;
            continue;
        }
        seen_hashes.insert(hash);
        new_count += 1;
        match kind {
            ItemKind::Text | ItemKind::Link => text_count += 1,
            ItemKind::Image => image_count += 1,
            ItemKind::File => file_count += 1,
        }
        if parsed.favorite {
            favorite_count += 1;
        }
    }

    Ok(ImportPreview {
        path: path.to_path_buf(),
        total_items: doc.items.len(),
        text_count,
        image_count,
        file_count,
        favorite_count,
        duplicate_count,
        skipped_count,
        new_count,
    })
}

pub fn execute_import(
    db: &mut ClipboardDb,
    blobs: &BlobStore,
    path: &Path,
    settings: &AppSettings,
) -> Result<ImportReport, String> {
    let doc = load_document(path)?;
    let base_dir = path.parent();
    let max_item_bytes = settings.max_item_bytes();
    let fallback_ts = now_ms();

    let mut imported = 0usize;
    let mut duplicates = 0usize;
    let mut skipped = 0usize;

    for item in &doc.items {
        let Ok(parsed) = parse_exchange_item(item, base_dir, max_item_bytes, fallback_ts) else {
            skipped += 1;
            continue;
        };
        match db.import_record(parsed, settings, blobs)? {
            ImportItemOutcome::Inserted => imported += 1,
            ImportItemOutcome::Duplicate => duplicates += 1,
            ImportItemOutcome::Skipped => skipped += 1,
        }
    }

    Ok(ImportReport {
        imported,
        duplicates,
        skipped,
    })
}

pub fn export_to_json(
    db: &ClipboardDb,
    blobs: &BlobStore,
    path: &Path,
    settings: &AppSettings,
    include_images: bool,
) -> Result<ExportReport, String> {
    let ids = db.list_all_item_ids()?;
    let max_item_bytes = settings.max_item_bytes();
    let mut items = Vec::with_capacity(ids.len());
    let mut skipped_images = 0usize;

    for id in ids {
        let Some(detail) = db.get_detail(id, blobs)? else {
            continue;
        };
        let s = detail.summary;
        match s.kind {
            ItemKind::Text | ItemKind::Link => {
                let Some(text) = detail.text else {
                    continue;
                };
                if text.is_empty() {
                    continue;
                }
                let html = detail
                    .html_bytes
                    .and_then(|b| String::from_utf8(b).ok())
                    .filter(|h| !h.is_empty());
                let rtf_base64 = detail
                    .rtf_bytes
                    .filter(|b| !b.is_empty())
                    .map(|b| BASE64_STANDARD.encode(b));
                items.push(ExchangeItem {
                    kind: s.kind.as_str().to_string(),
                    text: Some(text),
                    html,
                    rtf_base64,
                    image_base64: None,
                    image_path: None,
                    file_paths: None,
                    favorite: s.pinned,
                    source_app: s.source_name,
                    created_at_ms: Some(s.created_at_ms),
                    last_used_at_ms: Some(s.last_used_at_ms),
                });
            }
            ItemKind::Image => {
                if !include_images {
                    skipped_images += 1;
                    continue;
                }
                let Some(blob_path) = detail.image_blob_path else {
                    skipped_images += 1;
                    continue;
                };
                let Ok(bytes) = fs::read(&blob_path) else {
                    skipped_images += 1;
                    continue;
                };
                if bytes.is_empty() || bytes.len() as u64 > max_item_bytes {
                    skipped_images += 1;
                    continue;
                }
                items.push(ExchangeItem {
                    kind: "image".to_string(),
                    text: None,
                    html: None,
                    rtf_base64: None,
                    image_base64: Some(BASE64_STANDARD.encode(bytes)),
                    image_path: None,
                    file_paths: None,
                    favorite: s.pinned,
                    source_app: s.source_name,
                    created_at_ms: Some(s.created_at_ms),
                    last_used_at_ms: Some(s.last_used_at_ms),
                });
            }
            ItemKind::File => {
                if detail.file_paths.is_empty() {
                    continue;
                }
                items.push(ExchangeItem {
                    kind: "file".to_string(),
                    text: None,
                    html: None,
                    rtf_base64: None,
                    image_base64: None,
                    image_path: None,
                    file_paths: Some(detail.file_paths),
                    favorite: s.pinned,
                    source_app: s.source_name,
                    created_at_ms: Some(s.created_at_ms),
                    last_used_at_ms: Some(s.last_used_at_ms),
                });
            }
        }
    }

    let exported = items.len();
    let doc = ExchangeDocument {
        schema: EXCHANGE_SCHEMA_V1.to_string(),
        exported_at_ms: Some(now_ms()),
        source: Some("cliply".to_string()),
        items,
    };
    write_json_atomic(path, &doc)?;
    Ok(ExportReport {
        exported,
        skipped_images,
    })
}

pub fn write_template_json(path: &Path) -> Result<(), String> {
    let ts = now_ms();
    let doc = ExchangeDocument {
        schema: EXCHANGE_SCHEMA_V1.to_string(),
        exported_at_ms: Some(ts),
        source: Some("custom".to_string()),
        items: vec![
            ExchangeItem {
                kind: "text".to_string(),
                text: Some("常用文本示例（可修改或追加更多条目）".to_string()),
                html: None,
                rtf_base64: None,
                image_base64: None,
                image_path: None,
                file_paths: None,
                favorite: true,
                source_app: Some("Template".to_string()),
                created_at_ms: Some(ts),
                last_used_at_ms: Some(ts),
            },
            ExchangeItem {
                kind: "link".to_string(),
                text: Some("https://github.com".to_string()),
                html: None,
                rtf_base64: None,
                image_base64: None,
                image_path: None,
                file_paths: None,
                favorite: false,
                source_app: Some("Template".to_string()),
                created_at_ms: Some(ts.saturating_sub(1_000)),
                last_used_at_ms: Some(ts.saturating_sub(1_000)),
            },
        ],
    };
    write_json_atomic(path, &doc)
}

fn load_document(path: &Path) -> Result<ExchangeDocument, String> {
    let meta = fs::metadata(path).map_err(|err| format!("无法读取导入文件：{err}"))?;
    if !meta.is_file() {
        return Err("请选择有效的 JSON 文件".to_string());
    }
    if meta.len() > MAX_IMPORT_FILE_BYTES {
        return Err(format!(
            "导入文件超出上限（最大 {} MB）",
            MAX_IMPORT_FILE_BYTES / (1024 * 1024)
        ));
    }
    let raw = fs::read(path).map_err(|err| format!("读取导入文件失败：{err}"))?;
    let doc: ExchangeDocument =
        serde_json::from_slice(&raw).map_err(|err| format!("JSON 格式解析失败：{err}"))?;
    if doc.schema.trim() != EXCHANGE_SCHEMA_V1 {
        return Err(format!(
            "不支持的数据模板版本（期望 {}）",
            EXCHANGE_SCHEMA_V1
        ));
    }
    if doc.items.len() > MAX_IMPORT_ITEMS {
        return Err(format!(
            "单次导入条数超出上限（最多 {} 条，当前 {} 条）",
            MAX_IMPORT_ITEMS,
            doc.items.len()
        ));
    }
    Ok(doc)
}

fn parse_exchange_item(
    item: &ExchangeItem,
    base_dir: Option<&Path>,
    max_item_bytes: u64,
    fallback_ts: i64,
) -> Result<ImportRecordInput, String> {
    let created_at_ms = item.created_at_ms.filter(|&v| v > 0).unwrap_or(fallback_ts);
    let last_used_at_ms = item
        .last_used_at_ms
        .filter(|&v| v > 0)
        .unwrap_or(created_at_ms)
        .max(created_at_ms);
    let source_name = item
        .source_app
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let payload = match item.kind.trim().to_ascii_lowercase().as_str() {
        "text" | "link" => {
            let plain = item
                .text
                .clone()
                .filter(|t| !t.is_empty())
                .ok_or_else(|| "文本内容为空".to_string())?;
            let html = item
                .html
                .as_deref()
                .filter(|h| !h.is_empty())
                .map(|h| h.as_bytes().to_vec());
            let rtf = match item.rtf_base64.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(raw) => Some(decode_base64_payload(raw)?),
                None => None,
            };
            CapturePayload::Text { plain, rtf, html }
        }
        "image" => {
            let png = if let Some(b64) = item
                .image_base64
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                decode_base64_payload(b64)?
            } else if let Some(rel) = item.image_path.as_deref().filter(|s| !s.trim().is_empty()) {
                let dir = base_dir.ok_or_else(|| "无法解析相对图片路径".to_string())?;
                let resolved = resolve_safe_relative_image(dir, rel)?;
                let meta = fs::metadata(&resolved)
                    .map_err(|err| format!("读取图片文件元信息失败：{err}"))?;
                if meta.len() > max_item_bytes {
                    return Err("图片超出单条体积上限".to_string());
                }
                fs::read(&resolved).map_err(|err| format!("读取图片文件失败：{err}"))?
            } else {
                return Err("图片缺少内容或路径".to_string());
            };
            if png.len() as u64 > max_item_bytes {
                return Err("图片超出单条体积上限".to_string());
            }
            let (width, height) = is_valid_png_dimensions(&png)?;
            CapturePayload::Image {
                png,
                width,
                height,
                thumb_png: None,
            }
        }
        "file" => {
            let paths: Vec<String> = item
                .file_paths
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            if paths.is_empty() {
                return Err("文件列表为空".to_string());
            }
            CapturePayload::Files { paths }
        }
        _ => return Err("不支持的条目类型".to_string()),
    };

    Ok(ImportRecordInput {
        payload,
        favorite: item.favorite,
        source_name,
        created_at_ms,
        last_used_at_ms,
    })
}

fn decode_base64_payload(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    let encoded = if let Some(idx) = trimmed.find(";base64,") {
        &trimmed[idx + ";base64,".len()..]
    } else {
        trimmed
    };
    let compact: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
    BASE64_STANDARD
        .decode(compact)
        .map_err(|err| format!("Base64 解码失败：{err}"))
}

fn resolve_safe_relative_image(base_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("无效的相对路径".to_string());
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() {
        return Err("禁止使用绝对图片路径".to_string());
    }
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("图片路径不允许跳出导入目录".to_string());
            }
        }
    }
    let canon_base =
        fs::canonicalize(base_dir).map_err(|err| format!("无法规范化导入目录：{err}"))?;
    let candidate = base_dir.join(rel_path);
    let canon_target =
        fs::canonicalize(&candidate).map_err(|err| format!("图片文件不存在或无法访问：{err}"))?;
    if !canon_target.starts_with(&canon_base) || !canon_target.is_file() {
        return Err("图片路径超出导入目录边界".to_string());
    }
    Ok(canon_target)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|err| format!("序列化 JSON 失败：{err}"))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| format!("创建目标目录失败：{err}"))?;
        }
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cliply-export.json");
    let tmp_name = format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        now_ms().max(0)
    );
    let tmp_path = path
        .parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| PathBuf::from(&tmp_name));

    fs::write(&tmp_path, &bytes).map_err(|err| format!("写入文件失败：{err}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("保存文件失败：{err}"));
    }
    Ok(())
}
