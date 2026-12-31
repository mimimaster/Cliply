use std::io::{self, Read, Write};
use std::path::Path;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::platform::instance::{try_notify_running_instance, InstanceCommand};
use crate::storage::default_data_dir;
use crate::storage::stickers::{StickerImportResult, StickerStore};

const MAX_NATIVE_MSG_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct NativeRequest {
    action: String,
    #[serde(default)]
    data_b64: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    pack_name: Option<String>,
    #[serde(default)]
    pack_id: Option<i64>,
}

#[derive(Debug, Serialize)]
struct NativeResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    packs: Option<Vec<crate::storage::stickers::StickerPack>>,
}

/// Checks CLI arguments for one-shot sticker subcommands (`--add-sticker` or `--native-messaging`).
/// Returns `Some(exit_code)` when handled so `run_app()` exits immediately without opening GUI.
pub fn try_handle_cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "--native-messaging") {
        let code = match run_native_messaging() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("[cliply-native] {err}");
                1
            }
        };
        return Some(code);
    }

    if let Some(pos) = args.iter().position(|a| a == "--add-sticker") {
        let code = match run_add_sticker_cli(&args[pos + 1..]) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("[cliply-sticker] {err}");
                1
            }
        };
        return Some(code);
    }

    None
}

fn run_add_sticker_cli(rest: &[String]) -> Result<(), String> {
    let mut pack_name: Option<String> = None;
    let mut label: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--pack" => {
                if let Some(v) = rest.get(i + 1) {
                    pack_name = Some(v.clone());
                    i += 2;
                    continue;
                }
            }
            "--label" => {
                if let Some(v) = rest.get(i + 1) {
                    label = Some(v.clone());
                    i += 2;
                    continue;
                }
            }
            other if !other.starts_with("--") => {
                files.push(other.to_string());
            }
            _ => {}
        }
        i += 1;
    }

    if files.is_empty() {
        return Err("请至少提供一个图片文件路径".to_string());
    }

    let data_dir = default_data_dir();
    let store = StickerStore::open(&data_dir)?;
    let pack_id = match pack_name.as_deref() {
        Some(name) if !name.trim().is_empty() => Some(store.find_or_create_pack_by_name(name)?.id),
        _ => None,
    };

    let mut added = 0usize;
    let mut dup = 0usize;
    for path_str in &files {
        let p = Path::new(path_str);
        match store.import_file(p, pack_id, label.as_deref()) {
            Ok(StickerImportResult::Added(_)) => added += 1,
            Ok(StickerImportResult::Duplicate(_)) => dup += 1,
            Err(err) => {
                eprintln!("[cliply-sticker] 跳过 {}: {err}", p.display());
            }
        }
    }

    let _ = try_notify_running_instance(&data_dir, InstanceCommand::ReloadStickers);
    println!("added={added} duplicate={dup}");

    #[cfg(target_os = "macos")]
    {
        let summary = if added > 0 && dup > 0 {
            format!("已加入 {added} 张表情（跳过 {dup} 张重复）")
        } else if added > 0 {
            format!("已加入 {added} 张表情到 Cliply 表情包")
        } else if dup > 0 {
            "所选图片已在 Cliply 表情包中".to_string()
        } else {
            "未能导入所选文件（仅支持常见图片/GIF）".to_string()
        };
        let script = format!(
            "display notification \"{}\" with title \"Cliply 表情包\"",
            summary.replace('"', "\\\"")
        );
        let _ = std::process::Command::new("/usr/bin/osascript")
            .args(["-e", &script])
            .spawn();
    }

    Ok(())
}

fn read_native_message(stdin: &mut impl Read) -> Result<Option<Vec<u8>>, String> {
    let mut len_buf = [0u8; 4];
    match stdin.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(format!("读取原生消息长度失败: {err}")),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_NATIVE_MSG_BYTES {
        return Err(format!("原生消息体积超限: {len}"));
    }
    let mut body = vec![0u8; len];
    stdin
        .read_exact(&mut body)
        .map_err(|e| format!("读取原生消息体失败: {e}"))?;
    Ok(Some(body))
}

fn write_native_message(stdout: &mut impl Write, resp: &NativeResponse) -> Result<(), String> {
    let bytes = serde_json::to_vec(resp).map_err(|e| format!("序列化响应失败: {e}"))?;
    let len = (bytes.len() as u32).to_le_bytes();
    stdout
        .write_all(&len)
        .and_then(|()| stdout.write_all(&bytes))
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("写出原生消息失败: {e}"))
}

fn run_native_messaging() -> Result<(), String> {
    let data_dir = default_data_dir();
    let store = StickerStore::open(&data_dir)?;
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    while let Some(raw) = read_native_message(&mut stdin)? {
        let resp = match serde_json::from_slice::<NativeRequest>(&raw) {
            Err(err) => NativeResponse {
                ok: false,
                status: None,
                id: None,
                format: None,
                error: Some(format!("请求 JSON 无效: {err}")),
                packs: None,
            },
            Ok(req) => handle_native_request(&store, &data_dir, req),
        };
        write_native_message(&mut stdout, &resp)?;
    }
    Ok(())
}

fn handle_native_request(
    store: &StickerStore,
    data_dir: &Path,
    req: NativeRequest,
) -> NativeResponse {
    match req.action.as_str() {
        "ping" => NativeResponse {
            ok: true,
            status: Some("pong".to_string()),
            id: None,
            format: None,
            error: None,
            packs: None,
        },
        "list_packs" => match store.list_packs() {
            Ok(packs) => NativeResponse {
                ok: true,
                status: Some("ok".to_string()),
                id: None,
                format: None,
                error: None,
                packs: Some(packs),
            },
            Err(err) => NativeResponse {
                ok: false,
                status: None,
                id: None,
                format: None,
                error: Some(err),
                packs: None,
            },
        },
        "add_sticker" => {
            let Some(b64) = req.data_b64.as_deref() else {
                return NativeResponse {
                    ok: false,
                    status: None,
                    id: None,
                    format: None,
                    error: Some("缺少图片数据 data_b64".to_string()),
                    packs: None,
                };
            };
            let decoded = match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
                Ok(b) => b,
                Err(err) => {
                    return NativeResponse {
                        ok: false,
                        status: None,
                        id: None,
                        format: None,
                        error: Some(format!("Base64 解码失败: {err}")),
                        packs: None,
                    };
                }
            };
            let pack_id = match (req.pack_id, req.pack_name.as_deref()) {
                (Some(pid), _) => Some(pid),
                (None, Some(name)) if !name.trim().is_empty() => {
                    match store.find_or_create_pack_by_name(name) {
                        Ok(p) => Some(p.id),
                        Err(_) => None,
                    }
                }
                _ => None,
            };
            match store.import_bytes(&decoded, pack_id, req.label.as_deref()) {
                Ok(res) => {
                    let _ = try_notify_running_instance(data_dir, InstanceCommand::ReloadStickers);
                    let item = res.item();
                    NativeResponse {
                        ok: true,
                        status: Some(
                            if res.is_added() { "added" } else { "duplicate" }.to_string(),
                        ),
                        id: Some(item.id),
                        format: Some(item.format.as_str().to_string()),
                        error: None,
                        packs: None,
                    }
                }
                Err(err) => NativeResponse {
                    ok: false,
                    status: None,
                    id: None,
                    format: None,
                    error: Some(err),
                    packs: None,
                },
            }
        }
        other => NativeResponse {
            ok: false,
            status: None,
            id: None,
            format: None,
            error: Some(format!("未知动作: {other}")),
            packs: None,
        },
    }
}
