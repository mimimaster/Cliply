use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use cpui::raw_window_handle::RawWindowHandle;
use cpui::{Bitmap, Waker};
use cpui_desktop::{Tray, TrayEvent as CpuiTrayEvent, TrayItem, TrayMenu};
use sha2::{Digest, Sha256};
use x11rb::connection::Connection;
use x11rb::protocol::xfixes::{self, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt as _, CreateWindowAux,
    EventMask, InputFocus, PropMode, Property, SelectionNotifyEvent, Window, WindowClass,
    CLIENT_MESSAGE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

use crate::contracts::{
    now_ms, AppSettings, CapturePayload, CaptureSnapshot, IngestRejectReason, ItemDetail, ItemKind,
    SourceApp, ThemeMode, APP_ID, MAX_IMAGE_DIMENSION, SELF_WRITE_UTI, THUMB_MAX_PX,
};
use crate::media::{decode_png_to_rgba_bounded, make_thumb_png_from_rgba};
use crate::platform::{PollOutcome, TrayEvent};
use crate::storage::is_valid_png_dimensions;

const MAX_INCR_CHUNK: usize = 128 * 1024;
const DIRECT_TRANSFER_LIMIT: usize = 200 * 1024;
const MAX_RICH_BYTES: usize = 4 * 1024 * 1024;
const MAX_THUMB_FILE_BYTES: u64 = 32 * 1024 * 1024;
const CLIPBOARD_IO_TIMEOUT: Duration = Duration::from_millis(600);

const XK_SHIFT_L: u32 = 0xffe1;
const XK_SHIFT_R: u32 = 0xffe2;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_ALT_L: u32 = 0xffe9;
const XK_ALT_R: u32 = 0xffea;
const XK_V_LOWER: u32 = 0x0076;

const AUTOSTART_DESKTOP_NAME: &str = "cliply.desktop";

// ---------------------------------------------------------------------------
// Session & Environment Detection
// ---------------------------------------------------------------------------

pub fn is_wayland_session() -> bool {
    env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

fn has_x11_display() -> bool {
    env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

fn command_exists(name: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

fn use_wayland_clipboard() -> bool {
    static USE_WL: OnceLock<bool> = OnceLock::new();
    *USE_WL.get_or_init(|| {
        is_wayland_session() && command_exists("wl-paste") && command_exists("wl-copy")
    })
}

pub fn ax_is_trusted() -> bool {
    !is_wayland_session() && has_x11_display()
}

pub fn release_memory_pressure() {
    #[cfg(target_env = "gnu")]
    unsafe {
        let _ = libc::malloc_trim(0);
    }
}

// ---------------------------------------------------------------------------
// System Tray (cpui-desktop StatusNotifierItem)
// ---------------------------------------------------------------------------

pub struct LinuxTray {
    tray: Tray,
}

impl LinuxTray {
    pub fn install(waker: Waker, paused: bool, ignore_next: bool) -> Result<Self, String> {
        let icon = create_minimal_tray_bitmap()?;
        let tray = Tray::new(APP_ID, &icon).map_err(|e| format!("初始化 Linux 托盘失败: {e}"))?;
        tray.wake_with(waker);
        tray.set_tooltip("Cliply 剪贴板");
        tray.set_menu(&build_tray_menu(paused, ignore_next, None));
        Ok(Self { tray })
    }

    pub fn update_menu(&self, paused: bool, ignore_next: bool, update_version: Option<&str>) {
        self.tray
            .set_menu(&build_tray_menu(paused, ignore_next, update_version));
    }

    pub fn drain_events(&self) -> Vec<TrayEvent> {
        self.tray
            .events()
            .filter_map(|ev| match ev {
                CpuiTrayEvent::Clicked => Some(TrayEvent::OpenPicker),
                CpuiTrayEvent::Menu(id) => match id.as_str() {
                    "picker" => Some(TrayEvent::OpenPicker),
                    "manager" => Some(TrayEvent::OpenManager),
                    "update" => Some(TrayEvent::OpenUpdate),
                    "toggle_pause" => Some(TrayEvent::TogglePause),
                    "ignore_next" => Some(TrayEvent::IgnoreNextCopy),
                    "clear_unpinned" => Some(TrayEvent::ClearAllUnpinned),
                    "quit" => Some(TrayEvent::Quit),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }
}

fn build_tray_menu(paused: bool, ignore_next: bool, update_version: Option<&str>) -> TrayMenu {
    let mut menu = TrayMenu::new();
    if let Some(ver) = update_version {
        menu = menu
            .item(TrayItem::new("update", format!("发现新版本 v{ver}…")))
            .separator();
    }
    menu.item(TrayItem::new("picker", "打开快选剪贴板"))
        .item(TrayItem::new("manager", "打开管理面板…"))
        .separator()
        .item(TrayItem::new(
            "toggle_pause",
            if paused {
                "恢复记录"
            } else {
                "暂停记录"
            },
        ))
        .item(TrayItem::new(
            "ignore_next",
            if ignore_next {
                "取消忽略下次复制"
            } else {
                "忽略下一次复制"
            },
        ))
        .separator()
        .item(TrayItem::new("clear_unpinned", "清空全部非收藏"))
        .separator()
        .item(TrayItem::new("quit", "退出 Cliply"))
}

fn create_minimal_tray_bitmap() -> Result<Bitmap, String> {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    let mut set_px = |x: usize, y: usize, r: u8, g: u8, b: u8, a: u8| {
        if x < size && y < size {
            let idx = (y * size + x) * 4;
            if let Some(px) = rgba.get_mut(idx..idx + 4) {
                px.copy_from_slice(&[r, g, b, a]);
            }
        }
    };
    // 2px crisp clipboard outline (monochrome light ink + vermilion top clip).
    for x in 6..=25 {
        for t in 0..2 {
            set_px(x, 6 + t, 240, 240, 240, 255);
            set_px(x, 27 + t, 240, 240, 240, 255);
        }
    }
    for y in 6..=28 {
        for t in 0..2 {
            set_px(6 + t, y, 240, 240, 240, 255);
            set_px(24 + t, y, 240, 240, 240, 255);
        }
    }
    for x in 12..=19 {
        for y in 3..=6 {
            set_px(x, y, 226, 90, 61, 255);
        }
    }
    for x in 10..=21 {
        for t in 0..2 {
            set_px(x, 14 + t, 240, 240, 240, 220);
            set_px(x, 20 + t, 240, 240, 240, 220);
        }
    }
    Bitmap::from_rgba(size as u32, size as u32, rgba)
        .ok_or_else(|| "构造托盘图标位图失败".to_string())
}

// ---------------------------------------------------------------------------
// X11 Atoms & Background Clipboard Engine (Selection Watcher + Owner)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ClipAtoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    incr: Atom,
    utf8_string: Atom,
    string: Atom,
    text_plain_utf8: Atom,
    text_plain: Atom,
    text_html: Atom,
    text_rtf: Atom,
    image_png: Atom,
    uri_list: Atom,
    self_write: Atom,
    wakeup: Atom,
    cliply_prop: Atom,
    net_active_window: Atom,
    net_wm_pid: Atom,
    net_wm_state: Atom,
    net_wm_state_above: Atom,
    net_wm_state_skip_taskbar: Atom,
    net_wm_state_skip_pager: Atom,
    wm_class: Atom,
}

impl ClipAtoms {
    fn intern(conn: &RustConnection) -> Result<Self, String> {
        let get = |name: &str| -> Result<Atom, String> {
            conn.intern_atom(false, name.as_bytes())
                .map_err(|e| format!("intern_atom({name}) 失败: {e}"))?
                .reply()
                .map(|r| r.atom)
                .map_err(|e| format!("intern_atom({name}) 响应失败: {e}"))
        };
        Ok(Self {
            clipboard: get("CLIPBOARD")?,
            targets: get("TARGETS")?,
            timestamp: get("TIMESTAMP")?,
            incr: get("INCR")?,
            utf8_string: get("UTF8_STRING")?,
            string: Atom::from(AtomEnum::STRING),
            text_plain_utf8: get("text/plain;charset=utf-8")?,
            text_plain: get("text/plain")?,
            text_html: get("text/html")?,
            text_rtf: get("text/rtf")?,
            image_png: get("image/png")?,
            uri_list: get("text/uri-list")?,
            self_write: get(SELF_WRITE_UTI)?,
            wakeup: get("CLIPLY_OWNER_WAKEUP")?,
            cliply_prop: get("CLIPLY_SELECTION_DATA")?,
            net_active_window: get("_NET_ACTIVE_WINDOW")?,
            net_wm_pid: get("_NET_WM_PID")?,
            net_wm_state: get("_NET_WM_STATE")?,
            net_wm_state_above: get("_NET_WM_STATE_ABOVE")?,
            net_wm_state_skip_taskbar: get("_NET_WM_STATE_SKIP_TASKBAR")?,
            net_wm_state_skip_pager: get("_NET_WM_STATE_SKIP_PAGER")?,
            wm_class: Atom::from(AtomEnum::WM_CLASS),
        })
    }
}

#[derive(Default)]
struct OwnedClipboard {
    entries: HashMap<Atom, Arc<[u8]>>,
    timestamp: u32,
}

struct IncrTransfer {
    property: Atom,
    target: Atom,
    data: Arc<[u8]>,
    offset: usize,
    started_at: Instant,
}

const INCR_TRANSFER_TTL: Duration = Duration::from_secs(10);

#[derive(Default)]
struct ClaimStatus {
    seq: u64,
    ok: bool,
    change_count: i64,
}

struct X11ClipboardEngine {
    change_count: AtomicI64,
    owner_window: Window,
    wakeup_atom: Atom,
    owned: Mutex<Option<OwnedClipboard>>,
    claim_requested: AtomicU64,
    claim_done: (Mutex<ClaimStatus>, Condvar),
}

static X11_ENGINE: OnceLock<Option<Arc<X11ClipboardEngine>>> = OnceLock::new();

fn x11_engine() -> Option<&'static Arc<X11ClipboardEngine>> {
    if !has_x11_display() {
        return None;
    }
    X11_ENGINE.get_or_init(start_x11_engine).as_ref()
}

fn start_x11_engine() -> Option<Arc<X11ClipboardEngine>> {
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    let atoms = ClipAtoms::intern(&conn).ok()?;

    let owner_window = conn.generate_id().ok()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        owner_window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()?;

    // Subscribe to CLIPBOARD owner changes via XFixes.
    let _ = xfixes::query_version(&conn, 5, 0)
        .ok()
        .and_then(|c| c.reply().ok());
    let _ = xfixes::select_selection_input(
        &conn,
        root,
        atoms.clipboard,
        SelectionEventMask::SET_SELECTION_OWNER,
    );
    let _ = conn.sync();

    let engine = Arc::new(X11ClipboardEngine {
        change_count: AtomicI64::new(1),
        owner_window,
        wakeup_atom: atoms.wakeup,
        owned: Mutex::new(None),
        claim_requested: AtomicU64::new(0),
        claim_done: (Mutex::new(ClaimStatus::default()), Condvar::new()),
    });

    let thread_engine = Arc::clone(&engine);
    let _ = thread::Builder::new()
        .name("cliply-x11-clip".to_string())
        .stack_size(256 * 1024)
        .spawn(move || {
            run_x11_owner_loop(conn, atoms, thread_engine);
        });

    Some(engine)
}

fn run_x11_owner_loop(conn: RustConnection, atoms: ClipAtoms, engine: Arc<X11ClipboardEngine>) {
    let mut incr_transfers: HashMap<(Window, Atom), IncrTransfer> = HashMap::new();

    while let Ok(ev) = conn.wait_for_event() {
        match ev {
            Event::XfixesSelectionNotify(sev) => {
                if sev.selection == atoms.clipboard && sev.owner != engine.owner_window {
                    engine.change_count.fetch_add(1, Ordering::AcqRel);
                }
            }
            Event::ClientMessage(msg) => {
                if msg.window == engine.owner_window && msg.type_ == engine.wakeup_atom {
                    let words = msg.data.as_data32();
                    let msg_seq = u64::from(words[0]) | (u64::from(words[1]) << 32);
                    let req_seq = if msg_seq > 0 {
                        msg_seq
                    } else {
                        engine.claim_requested.load(Ordering::Acquire)
                    };
                    let set_ok = conn
                        .set_selection_owner(engine.owner_window, atoms.clipboard, CURRENT_TIME)
                        .is_ok();
                    // Roundtrip guarantees X server has committed ownership and confirms we own CLIPBOARD.
                    let owner_confirmed = set_ok
                        && conn
                            .get_selection_owner(atoms.clipboard)
                            .ok()
                            .and_then(|c| c.reply().ok())
                            .is_some_and(|r| r.owner == engine.owner_window);
                    let next_count = if owner_confirmed {
                        engine.change_count.fetch_add(1, Ordering::AcqRel) + 1
                    } else {
                        engine.change_count.load(Ordering::Acquire)
                    };
                    let (lock, cvar) = &engine.claim_done;
                    if let Ok(mut status) = lock.lock() {
                        if status.seq < req_seq {
                            status.seq = req_seq;
                            status.ok = owner_confirmed;
                            status.change_count = next_count;
                        }
                        cvar.notify_all();
                    }
                }
            }
            Event::SelectionClear(clear) => {
                if clear.selection == atoms.clipboard {
                    if let Ok(mut guard) = engine.owned.lock() {
                        *guard = None;
                    }
                    incr_transfers.clear();
                    release_memory_pressure();
                }
            }
            Event::SelectionRequest(req) => {
                if req.selection != atoms.clipboard {
                    continue;
                }
                let prop = if req.property == NONE {
                    req.target
                } else {
                    req.property
                };
                let mut reply_prop = NONE;

                if let Ok(guard) = engine.owned.lock() {
                    if let Some(owned) = guard.as_ref() {
                        if req.target == atoms.targets {
                            let mut supported = vec![atoms.targets, atoms.timestamp];
                            for &k in owned.entries.keys() {
                                if !supported.contains(&k) {
                                    supported.push(k);
                                }
                            }
                            if conn
                                .change_property32(
                                    PropMode::REPLACE,
                                    req.requestor,
                                    prop,
                                    AtomEnum::ATOM,
                                    &supported,
                                )
                                .is_ok()
                            {
                                reply_prop = prop;
                            }
                        } else if req.target == atoms.timestamp {
                            if conn
                                .change_property32(
                                    PropMode::REPLACE,
                                    req.requestor,
                                    prop,
                                    AtomEnum::INTEGER,
                                    &[owned.timestamp],
                                )
                                .is_ok()
                            {
                                reply_prop = prop;
                            }
                        } else if let Some(data) = owned.entries.get(&req.target) {
                            if data.len() <= DIRECT_TRANSFER_LIMIT {
                                if conn
                                    .change_property8(
                                        PropMode::REPLACE,
                                        req.requestor,
                                        prop,
                                        req.target,
                                        data,
                                    )
                                    .is_ok()
                                {
                                    reply_prop = prop;
                                }
                            } else {
                                // Large payload: initiate X11 INCR transfer.
                                let _ = conn.change_window_attributes(
                                    req.requestor,
                                    &x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
                                        .event_mask(EventMask::PROPERTY_CHANGE),
                                );
                                let total_len = u32::try_from(data.len()).unwrap_or(u32::MAX);
                                if conn
                                    .change_property32(
                                        PropMode::REPLACE,
                                        req.requestor,
                                        prop,
                                        atoms.incr,
                                        &[total_len],
                                    )
                                    .is_ok()
                                {
                                    // Prune stale INCR transfers from crashed/abandoned requestors.
                                    let now = Instant::now();
                                    incr_transfers.retain(|_, t| {
                                        now.saturating_duration_since(t.started_at)
                                            < INCR_TRANSFER_TTL
                                    });
                                    incr_transfers.insert(
                                        (req.requestor, prop),
                                        IncrTransfer {
                                            property: prop,
                                            target: req.target,
                                            data: Arc::clone(data),
                                            offset: 0,
                                            started_at: now,
                                        },
                                    );
                                    reply_prop = prop;
                                }
                            }
                        }
                    }
                }

                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property: reply_prop,
                };
                let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                let _ = conn.flush();
            }
            Event::PropertyNotify(pev) if pev.state == Property::DELETE => {
                let key = (pev.window, pev.atom);
                let mut finished = false;
                if let Some(xfer) = incr_transfers.get_mut(&key) {
                    if xfer.offset >= xfer.data.len() {
                        let _ = conn.change_property8(
                            PropMode::REPLACE,
                            pev.window,
                            xfer.property,
                            xfer.target,
                            &[],
                        );
                        finished = true;
                    } else {
                        let end = (xfer.offset + MAX_INCR_CHUNK).min(xfer.data.len());
                        if let Some(chunk) = xfer.data.get(xfer.offset..end) {
                            let _ = conn.change_property8(
                                PropMode::REPLACE,
                                pev.window,
                                xfer.property,
                                xfer.target,
                                chunk,
                            );
                        }
                        xfer.offset = end;
                    }
                    let _ = conn.flush();
                }
                if finished {
                    incr_transfers.remove(&key);
                }
            }
            _ => {}
        }
    }
}

fn wake_x11_owner(engine: &X11ClipboardEngine, target_seq: u64) -> Result<(), String> {
    let (conn, _) = RustConnection::connect(None).map_err(|e| format!("连接 X11 失败: {e}"))?;
    let low = (target_seq & 0xffff_ffff) as u32;
    let high = (target_seq >> 32) as u32;
    let msg = ClientMessageEvent {
        response_type: CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window: engine.owner_window,
        type_: engine.wakeup_atom,
        data: ClientMessageData::from([low, high, 0, 0, 0]),
    };
    conn.send_event(false, engine.owner_window, EventMask::NO_EVENT, msg)
        .map_err(|e| format!("唤醒 X11 剪贴板守护线程失败: {e}"))?;
    conn.sync().map_err(|e| format!("同步 X11 连接失败: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Wayland Clipboard Watcher & Helpers (wl-paste / wl-copy)
// ---------------------------------------------------------------------------

struct WaylandWatchState {
    change_count: AtomicI64,
    last_self_hash: Mutex<Option<[u8; 32]>>,
}

static WL_STATE: OnceLock<Arc<WaylandWatchState>> = OnceLock::new();

fn wl_state() -> &'static Arc<WaylandWatchState> {
    WL_STATE.get_or_init(|| {
        let state = Arc::new(WaylandWatchState {
            change_count: AtomicI64::new(1),
            last_self_hash: Mutex::new(None),
        });
        let bg = Arc::clone(&state);
        let _ = thread::Builder::new()
            .name("cliply-wl-watch".to_string())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut backoff_ms = 500u64;
                loop {
                    let started_at = Instant::now();
                    let mut child = match Command::new("wl-paste")
                        .args(["--watch", "printf", "1\\n"])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(c) => c,
                        Err(_) => return,
                    };
                    if let Some(stdout) = child.stdout.take() {
                        let reader = BufReader::new(stdout);
                        for line in reader.lines() {
                            if line.is_err() {
                                break;
                            }
                            bg.change_count.fetch_add(1, Ordering::AcqRel);
                        }
                    }
                    let _ = child.wait();
                    // Reset backoff if watcher stayed alive cleanly for >10s; otherwise back off up to 5s.
                    if started_at.elapsed() >= Duration::from_secs(10) {
                        backoff_ms = 500;
                    } else {
                        backoff_ms = (backoff_ms * 2).min(5000);
                    }
                    thread::sleep(Duration::from_millis(backoff_ms));
                }
            });
        state
    })
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

// ---------------------------------------------------------------------------
// Public Clipboard Polling & Writing
// ---------------------------------------------------------------------------

pub fn current_change_count() -> i64 {
    if use_wayland_clipboard() {
        wl_state().change_count.load(Ordering::Acquire)
    } else if let Some(engine) = x11_engine() {
        engine.change_count.load(Ordering::Acquire)
    } else {
        0
    }
}

pub fn poll_pasteboard(
    last_seen: &mut i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    let current = current_change_count();
    if current == 0 || current == *last_seen {
        return PollOutcome::Unchanged;
    }
    *last_seen = current;

    if settings.paused {
        return PollOutcome::Rejected(IngestRejectReason::Paused);
    }

    if use_wayland_clipboard() {
        poll_wayland_clipboard(current, settings, policy_epoch, ignore_next_once)
    } else {
        poll_x11_clipboard(current, settings, policy_epoch, ignore_next_once)
    }
}

fn poll_x11_clipboard(
    change_count: i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    let Some(engine) = x11_engine() else {
        return PollOutcome::Unchanged;
    };
    let Ok((conn, screen_num)) = RustConnection::connect(None) else {
        return PollOutcome::Unchanged;
    };
    let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
        return PollOutcome::Unchanged;
    };
    let Ok(atoms) = ClipAtoms::intern(&conn) else {
        return PollOutcome::Unchanged;
    };

    let owner = match conn
        .get_selection_owner(atoms.clipboard)
        .ok()
        .and_then(|c| c.reply().ok())
    {
        Some(r) => r.owner,
        None => return PollOutcome::Unchanged,
    };
    if owner == NONE {
        return PollOutcome::Unchanged;
    }
    if owner == engine.owner_window {
        return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
    }

    let Ok(requestor) = conn.generate_id() else {
        return PollOutcome::Unchanged;
    };
    if conn
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            requestor,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .is_err()
    {
        return PollOutcome::Unchanged;
    }

    let outcome = read_x11_clipboard_inner(
        &conn,
        requestor,
        &atoms,
        change_count,
        settings,
        policy_epoch,
        ignore_next_once,
    );
    let _ = conn.destroy_window(requestor);
    let _ = conn.flush();
    outcome
}

fn read_x11_clipboard_inner(
    conn: &RustConnection,
    requestor: Window,
    atoms: &ClipAtoms,
    change_count: i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    let targets = x11_fetch_targets(conn, requestor, atoms);
    if targets.is_empty() {
        return PollOutcome::Unchanged;
    }

    if targets.contains(&atoms.self_write) {
        return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
    }

    for &t in &targets {
        if let Some(name) = x11_atom_name(conn, t) {
            if name == SELF_WRITE_UTI {
                return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
            }
            if settings.is_uti_ignored(&name) {
                return PollOutcome::Rejected(IngestRejectReason::IgnoredUti);
            }
        }
    }

    if *ignore_next_once {
        *ignore_next_once = false;
        return PollOutcome::Rejected(IngestRejectReason::Paused);
    }

    let source = frontmost_app_info();
    if let Some(ref bid) = source.bundle_id {
        if settings.is_bundle_ignored(bid) {
            return PollOutcome::Rejected(IngestRejectReason::IgnoredSource);
        }
    }
    if let Some(ref name) = source.name {
        if settings.is_bundle_ignored(name) {
            return PollOutcome::Rejected(IngestRejectReason::IgnoredSource);
        }
    }

    let max_bytes = usize::try_from(settings.max_item_bytes()).unwrap_or(20 * 1024 * 1024);

    // 1. Files (`text/uri-list`)
    if targets.contains(&atoms.uri_list) {
        if !settings.save_files {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        if let Ok(raw) = x11_fetch_target(conn, requestor, atoms, atoms.uri_list, max_bytes) {
            let paths = parse_uri_list(&raw);
            if !paths.is_empty() {
                return PollOutcome::Captured(CaptureSnapshot {
                    change_count,
                    observed_at_ms: now_ms(),
                    source,
                    payload: CapturePayload::Files { paths },
                    policy_epoch,
                });
            }
        }
    }

    // 2. Images (`image/png`)
    if targets.contains(&atoms.image_png) {
        if !settings.save_images {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        match x11_fetch_target(conn, requestor, atoms, atoms.image_png, max_bytes) {
            Ok(png_bytes) => {
                if png_bytes.is_empty() {
                    return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
                }
                if (png_bytes.len() as u64) > settings.max_item_bytes() {
                    return PollOutcome::Rejected(IngestRejectReason::TooLarge);
                }
                let Ok((w, h)) = is_valid_png_dimensions(&png_bytes) else {
                    return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
                };
                if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
                    return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
                }
                let thumb_png = make_thumbnail_png(&png_bytes, THUMB_MAX_PX)
                    .ok()
                    .map(|(t, _, _)| t);
                return PollOutcome::Captured(CaptureSnapshot {
                    change_count,
                    observed_at_ms: now_ms(),
                    source,
                    payload: CapturePayload::Image {
                        png: png_bytes,
                        width: w,
                        height: h,
                        thumb_png,
                    },
                    policy_epoch,
                });
            }
            Err(FetchErr::TooLarge) => return PollOutcome::Rejected(IngestRejectReason::TooLarge),
            Err(FetchErr::Other) => {}
        }
    }

    // 3. Text (`UTF8_STRING` -> `text/plain;charset=utf-8` -> `text/plain` -> `STRING`)
    let text_target = [
        atoms.utf8_string,
        atoms.text_plain_utf8,
        atoms.text_plain,
        atoms.string,
    ]
    .into_iter()
    .find(|t| targets.contains(t));

    if let Some(target_atom) = text_target {
        if !settings.save_text {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        match x11_fetch_target(conn, requestor, atoms, target_atom, max_bytes) {
            Ok(raw) => {
                let plain = String::from_utf8_lossy(&raw).into_owned();
                if plain.is_empty() {
                    return PollOutcome::Unchanged;
                }
                let rich_limit = max_bytes.min(MAX_RICH_BYTES);
                let rtf = if targets.contains(&atoms.text_rtf) {
                    x11_fetch_target(conn, requestor, atoms, atoms.text_rtf, rich_limit).ok()
                } else {
                    None
                };
                let html = if targets.contains(&atoms.text_html) {
                    x11_fetch_target(conn, requestor, atoms, atoms.text_html, rich_limit).ok()
                } else {
                    None
                };
                return PollOutcome::Captured(CaptureSnapshot {
                    change_count,
                    observed_at_ms: now_ms(),
                    source,
                    payload: CapturePayload::Text { plain, rtf, html },
                    policy_epoch,
                });
            }
            Err(FetchErr::TooLarge) => return PollOutcome::Rejected(IngestRejectReason::TooLarge),
            Err(FetchErr::Other) => {}
        }
    }

    PollOutcome::Unchanged
}

enum FetchErr {
    TooLarge,
    Other,
}

fn x11_atom_name(conn: &RustConnection, atom: Atom) -> Option<String> {
    let reply = conn.get_atom_name(atom).ok()?.reply().ok()?;
    String::from_utf8(reply.name).ok()
}

fn x11_fetch_targets(conn: &RustConnection, requestor: Window, atoms: &ClipAtoms) -> Vec<Atom> {
    let _ = conn.delete_property(requestor, atoms.cliply_prop);
    if conn
        .convert_selection(
            requestor,
            atoms.clipboard,
            atoms.targets,
            atoms.cliply_prop,
            CURRENT_TIME,
        )
        .is_err()
        || conn.flush().is_err()
    {
        return Vec::new();
    }

    let deadline = Instant::now() + CLIPBOARD_IO_TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            return Vec::new();
        }
        match conn.poll_for_event() {
            Ok(Some(Event::SelectionNotify(ev)))
                if ev.requestor == requestor && ev.selection == atoms.clipboard =>
            {
                if ev.property == NONE {
                    return Vec::new();
                }
                let Ok(cookie) =
                    conn.get_property(true, requestor, ev.property, AtomEnum::ANY, 0, 1024)
                else {
                    return Vec::new();
                };
                let Ok(reply) = cookie.reply() else {
                    return Vec::new();
                };
                return reply
                    .value32()
                    .map(|iter| iter.collect())
                    .unwrap_or_default();
            }
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => return Vec::new(),
        }
    }
}

fn x11_fetch_target(
    conn: &RustConnection,
    requestor: Window,
    atoms: &ClipAtoms,
    target: Atom,
    max_bytes: usize,
) -> Result<Vec<u8>, FetchErr> {
    let _ = conn.delete_property(requestor, atoms.cliply_prop);
    conn.convert_selection(
        requestor,
        atoms.clipboard,
        target,
        atoms.cliply_prop,
        CURRENT_TIME,
    )
    .map_err(|_| FetchErr::Other)?;
    conn.flush().map_err(|_| FetchErr::Other)?;

    let deadline = Instant::now() + CLIPBOARD_IO_TIMEOUT;
    let prop = loop {
        if Instant::now() >= deadline {
            return Err(FetchErr::Other);
        }
        match conn.poll_for_event() {
            Ok(Some(Event::SelectionNotify(ev)))
                if ev.requestor == requestor
                    && ev.selection == atoms.clipboard
                    && ev.target == target =>
            {
                if ev.property == NONE {
                    return Err(FetchErr::Other);
                }
                break ev.property;
            }
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => return Err(FetchErr::Other),
        }
    };

    let long_len = u32::try_from((max_bytes / 4).saturating_add(64)).unwrap_or(u32::MAX / 4);
    let reply = conn
        .get_property(true, requestor, prop, AtomEnum::ANY, 0, long_len)
        .map_err(|_| FetchErr::Other)?
        .reply()
        .map_err(|_| FetchErr::Other)?;

    if reply.type_ != atoms.incr {
        if reply.bytes_after > 0 || reply.value.len() > max_bytes {
            return Err(FetchErr::TooLarge);
        }
        return Ok(reply.value);
    }

    // INCR incremental transfer.
    let mut out = Vec::new();
    let incr_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if Instant::now() >= incr_deadline {
            return Err(FetchErr::Other);
        }
        match conn.poll_for_event() {
            Ok(Some(Event::PropertyNotify(ev)))
                if ev.window == requestor && ev.atom == prop && ev.state == Property::NEW_VALUE =>
            {
                let chunk = conn
                    .get_property(true, requestor, prop, AtomEnum::ANY, 0, long_len)
                    .map_err(|_| FetchErr::Other)?
                    .reply()
                    .map_err(|_| FetchErr::Other)?;
                if chunk.value.is_empty() {
                    return Ok(out);
                }
                if out.len().saturating_add(chunk.value.len()) > max_bytes {
                    return Err(FetchErr::TooLarge);
                }
                out.extend_from_slice(&chunk.value);
            }
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(4)),
            Err(_) => return Err(FetchErr::Other),
        }
    }
}

fn poll_wayland_clipboard(
    change_count: i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    let types_out = match run_wl_paste_args_bounded(&["--list-types"], 64 * 1024) {
        Ok(o) => o,
        Err(_) => return PollOutcome::Unchanged,
    };
    let types_str = String::from_utf8_lossy(&types_out);
    let types: Vec<&str> = types_str
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if types.is_empty() {
        return PollOutcome::Unchanged;
    }

    for &t in &types {
        if t == SELF_WRITE_UTI {
            return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
        }
        if settings.is_uti_ignored(t) {
            return PollOutcome::Rejected(IngestRejectReason::IgnoredUti);
        }
    }

    if *ignore_next_once {
        *ignore_next_once = false;
        return PollOutcome::Rejected(IngestRejectReason::Paused);
    }

    let max_bytes = usize::try_from(settings.max_item_bytes()).unwrap_or(20 * 1024 * 1024);
    let source = SourceApp {
        bundle_id: None,
        name: None,
    };

    if types.contains(&"text/uri-list") {
        if !settings.save_files {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        if let Ok(raw) = run_wl_paste_bounded("text/uri-list", max_bytes) {
            if is_wayland_self_write(&raw) {
                return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
            }
            let paths = parse_uri_list(&raw);
            if !paths.is_empty() {
                return PollOutcome::Captured(CaptureSnapshot {
                    change_count,
                    observed_at_ms: now_ms(),
                    source,
                    payload: CapturePayload::Files { paths },
                    policy_epoch,
                });
            }
        }
    }

    if types.contains(&"image/png") {
        if !settings.save_images {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        match run_wl_paste_bounded("image/png", max_bytes) {
            Ok(png_bytes) => {
                if is_wayland_self_write(&png_bytes) {
                    return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
                }
                let Ok((w, h)) = is_valid_png_dimensions(&png_bytes) else {
                    return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
                };
                if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
                    return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
                }
                let thumb_png = make_thumbnail_png(&png_bytes, THUMB_MAX_PX)
                    .ok()
                    .map(|(t, _, _)| t);
                return PollOutcome::Captured(CaptureSnapshot {
                    change_count,
                    observed_at_ms: now_ms(),
                    source,
                    payload: CapturePayload::Image {
                        png: png_bytes,
                        width: w,
                        height: h,
                        thumb_png,
                    },
                    policy_epoch,
                });
            }
            Err(FetchErr::TooLarge) => return PollOutcome::Rejected(IngestRejectReason::TooLarge),
            Err(FetchErr::Other) => {}
        }
    }

    let text_mime = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
        .into_iter()
        .find(|m| types.contains(m));

    if let Some(mime) = text_mime {
        if !settings.save_text {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        match run_wl_paste_bounded(mime, max_bytes) {
            Ok(raw) => {
                if is_wayland_self_write(&raw) {
                    return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
                }
                let plain = String::from_utf8_lossy(&raw).into_owned();
                if plain.is_empty() {
                    return PollOutcome::Unchanged;
                }
                let rich_limit = max_bytes.min(MAX_RICH_BYTES);
                let html = if types.contains(&"text/html") {
                    run_wl_paste_bounded("text/html", rich_limit).ok()
                } else {
                    None
                };
                let rtf = if types.contains(&"text/rtf") {
                    run_wl_paste_bounded("text/rtf", rich_limit).ok()
                } else {
                    None
                };
                return PollOutcome::Captured(CaptureSnapshot {
                    change_count,
                    observed_at_ms: now_ms(),
                    source,
                    payload: CapturePayload::Text { plain, rtf, html },
                    policy_epoch,
                });
            }
            Err(FetchErr::TooLarge) => return PollOutcome::Rejected(IngestRejectReason::TooLarge),
            Err(FetchErr::Other) => {}
        }
    }

    PollOutcome::Unchanged
}

fn run_wl_paste_bounded(mime: &str, max_bytes: usize) -> Result<Vec<u8>, FetchErr> {
    run_wl_paste_args_bounded(&["--no-newline", "--type", mime], max_bytes)
}

fn run_wl_paste_args_bounded(args: &[&str], max_bytes: usize) -> Result<Vec<u8>, FetchErr> {
    let mut child = Command::new("wl-paste")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FetchErr::Other)?;
    let stdout = child.stdout.take().ok_or(FetchErr::Other)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let read_limit = (max_bytes as u64).saturating_add(1);
    let _ = thread::Builder::new()
        .name("cliply-wl-read".to_string())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut out = Vec::new();
            let res = stdout.take(read_limit).read_to_end(&mut out).map(|_| out);
            let _ = tx.send(res);
        });

    let out = match rx.recv_timeout(CLIPBOARD_IO_TIMEOUT) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) | Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(FetchErr::Other);
        }
    };
    if out.len() > max_bytes {
        let _ = child.kill();
        let _ = child.wait();
        return Err(FetchErr::TooLarge);
    }
    let deadline = Instant::now() + CLIPBOARD_IO_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(FetchErr::Other);
                }
                return Ok(out);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(FetchErr::Other);
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return Err(FetchErr::Other),
        }
    }
}

fn is_wayland_self_write(bytes: &[u8]) -> bool {
    let h = sha256_bytes(bytes);
    if let Ok(mut guard) = wl_state().last_self_hash.lock() {
        if guard.as_ref() == Some(&h) {
            *guard = None;
            return true;
        }
    }
    false
}

pub fn write_item_to_pasteboard(detail: &ItemDetail, plain_only: bool) -> Result<i64, String> {
    if use_wayland_clipboard() {
        write_wayland_clipboard(detail, plain_only)
    } else {
        write_x11_clipboard(detail, plain_only)
    }
}

fn write_x11_clipboard(detail: &ItemDetail, plain_only: bool) -> Result<i64, String> {
    let engine = x11_engine().ok_or_else(|| "无法连接到 X11 显示服务器".to_string())?;
    let (conn, _) = RustConnection::connect(None).map_err(|e| format!("连接 X11 失败: {e}"))?;
    let atoms = ClipAtoms::intern(&conn)?;

    let mut entries: HashMap<Atom, Arc<[u8]>> = HashMap::new();
    entries.insert(atoms.self_write, Arc::from(&b"1"[..]));

    match detail.summary.kind {
        ItemKind::Text | ItemKind::Link => {
            let text = detail
                .text
                .as_deref()
                .ok_or_else(|| "文本内容为空".to_string())?;
            let bytes: Arc<[u8]> = Arc::from(text.as_bytes());
            entries.insert(atoms.utf8_string, Arc::clone(&bytes));
            entries.insert(atoms.text_plain_utf8, Arc::clone(&bytes));
            entries.insert(atoms.text_plain, Arc::clone(&bytes));
            entries.insert(atoms.string, bytes);
            if !plain_only {
                if let Some(ref rtf) = detail.rtf_bytes {
                    entries.insert(atoms.text_rtf, Arc::from(rtf.as_slice()));
                }
                if let Some(ref html) = detail.html_bytes {
                    entries.insert(atoms.text_html, Arc::from(html.as_slice()));
                }
            }
        }
        ItemKind::Image => {
            let path = detail
                .image_blob_path
                .as_deref()
                .ok_or_else(|| "图片文件缺失".to_string())?;
            let png = fs::read(path).map_err(|e| format!("读取图片原图失败: {e}"))?;
            entries.insert(atoms.image_png, Arc::from(png));
        }
        ItemKind::File => {
            if detail.file_paths.is_empty() {
                return Err("文件路径列表为空".to_string());
            }
            if plain_only {
                let text: Arc<[u8]> = Arc::from(detail.file_paths.join("\n").into_bytes());
                entries.insert(atoms.utf8_string, Arc::clone(&text));
                entries.insert(atoms.text_plain_utf8, Arc::clone(&text));
                entries.insert(atoms.text_plain, text);
            } else {
                let uri_list: Arc<[u8]> =
                    Arc::from(encode_uri_list(&detail.file_paths).into_bytes());
                let plain: Arc<[u8]> = Arc::from(detail.file_paths.join("\n").into_bytes());
                entries.insert(atoms.uri_list, uri_list);
                entries.insert(atoms.utf8_string, Arc::clone(&plain));
                entries.insert(atoms.text_plain_utf8, plain);
            }
        }
    }

    {
        let mut guard = engine
            .owned
            .lock()
            .map_err(|_| "剪贴板状态锁异常".to_string())?;
        *guard = Some(OwnedClipboard {
            entries,
            timestamp: (now_ms() & 0xffff_ffff) as u32,
        });
    }

    let target_seq = engine.claim_requested.fetch_add(1, Ordering::AcqRel) + 1;
    wake_x11_owner(engine, target_seq)?;
    let (lock, cvar) = &engine.claim_done;
    let guard = lock
        .lock()
        .map_err(|_| "等待 X11 剪贴板写入确认失败".to_string())?;
    let (status, timeout) = cvar
        .wait_timeout_while(guard, CLIPBOARD_IO_TIMEOUT, |s| s.seq < target_seq)
        .map_err(|_| "等待 X11 剪贴板写入确认锁异常".to_string())?;
    if timeout.timed_out() || status.seq < target_seq || !status.ok {
        return Err("X11 剪贴板写入未获确认，已取消粘贴".to_string());
    }
    Ok(status.change_count)
}

fn write_wayland_clipboard(detail: &ItemDetail, plain_only: bool) -> Result<i64, String> {
    let (mime, payload): (&str, Vec<u8>) = match detail.summary.kind {
        ItemKind::Text | ItemKind::Link => {
            let text = detail
                .text
                .as_deref()
                .ok_or_else(|| "文本内容为空".to_string())?;
            ("text/plain;charset=utf-8", text.as_bytes().to_vec())
        }
        ItemKind::Image => {
            let path = detail
                .image_blob_path
                .as_deref()
                .ok_or_else(|| "图片文件缺失".to_string())?;
            let png = fs::read(path).map_err(|e| format!("读取图片原图失败: {e}"))?;
            ("image/png", png)
        }
        ItemKind::File => {
            if detail.file_paths.is_empty() {
                return Err("文件路径列表为空".to_string());
            }
            if plain_only {
                (
                    "text/plain;charset=utf-8",
                    detail.file_paths.join("\n").into_bytes(),
                )
            } else {
                (
                    "text/uri-list",
                    encode_uri_list(&detail.file_paths).into_bytes(),
                )
            }
        }
    };

    if let Ok(mut guard) = wl_state().last_self_hash.lock() {
        *guard = Some(sha256_bytes(&payload));
    }

    let mut child = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 wl-copy 失败: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = thread::Builder::new()
            .name("cliply-wl-write".to_string())
            .stack_size(128 * 1024)
            .spawn(move || {
                let _ = tx.send(stdin.write_all(&payload));
            });
        match rx.recv_timeout(CLIPBOARD_IO_TIMEOUT) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("写入 wl-copy 失败: {e}"));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("写入 wl-copy 超时".to_string());
            }
        }
    }
    let deadline = Instant::now() + CLIPBOARD_IO_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("等待 wl-copy 完成超时".to_string());
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("等待 wl-copy 完成失败: {e}")),
        }
    };
    if !status.success() {
        return Err("wl-copy 写入剪贴板失败".to_string());
    }
    Ok(wl_state().change_count.fetch_add(1, Ordering::AcqRel) + 1)
}

// ---------------------------------------------------------------------------
// URI List Helpers (`text/uri-list`)
// ---------------------------------------------------------------------------

fn parse_uri_list(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("file://") {
            let path_part = if let Some(stripped) = rest.strip_prefix("localhost") {
                stripped
            } else {
                rest
            };
            let decoded = percent_decode(path_part);
            if !decoded.is_empty() && Path::new(&decoded).exists() {
                out.push(decoded);
            }
        }
    }
    out
}

fn encode_uri_list(paths: &[String]) -> String {
    let mut out = String::new();
    for p in paths {
        out.push_str("file://");
        for b in p.as_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(*b as char)
                }
                other => {
                    let _ = std::fmt::Write::write_fmt(&mut out, format_args!("%{other:02X}"));
                }
            }
        }
        out.push_str("\r\n");
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Active Window, Focus Restoration, and Ctrl+V Auto-Paste (X11)
// ---------------------------------------------------------------------------

pub fn frontmost_window() -> Option<u32> {
    if is_wayland_session() || !has_x11_display() {
        return None;
    }
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    let atom = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let reply = conn
        .get_property(false, root, atom, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let win = reply.value32()?.next()?;
    (win != NONE).then_some(win)
}

pub fn frontmost_other_window() -> Option<u32> {
    let win = frontmost_window()?;
    let (conn, _) = RustConnection::connect(None).ok()?;
    let pid_atom = conn
        .intern_atom(false, b"_NET_WM_PID")
        .ok()?
        .reply()
        .ok()?
        .atom;
    if let Ok(reply) = conn
        .get_property(false, win, pid_atom, AtomEnum::CARDINAL, 0, 1)
        .ok()
        .and_then(|c| c.reply().ok())
        .ok_or(())
    {
        if let Some(pid) = reply.value32().and_then(|mut it| it.next()) {
            if pid == std::process::id() {
                return None;
            }
        }
    }
    Some(win)
}

pub fn activate_window(win: u32) -> bool {
    if win == NONE || is_wayland_session() || !has_x11_display() {
        return false;
    }
    let Ok((conn, screen_num)) = RustConnection::connect(None) else {
        return false;
    };
    let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
        return false;
    };
    let Ok(atoms) = ClipAtoms::intern(&conn) else {
        return false;
    };
    let msg = ClientMessageEvent {
        response_type: CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window: win,
        type_: atoms.net_active_window,
        data: ClientMessageData::from([2u32, CURRENT_TIME, 0, 0, 0]),
    };
    let sent = conn
        .send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        )
        .is_ok();
    let _ = conn.set_input_focus(InputFocus::PARENT, win, CURRENT_TIME);
    let _ = conn.flush();
    sent
}

pub fn frontmost_app_info() -> SourceApp {
    let empty = SourceApp {
        bundle_id: None,
        name: None,
    };
    let Some(win) = frontmost_window() else {
        return empty;
    };
    let Ok((conn, _)) = RustConnection::connect(None) else {
        return empty;
    };
    let Ok(atoms) = ClipAtoms::intern(&conn) else {
        return empty;
    };

    let mut bundle_id: Option<String> = None;
    let mut name: Option<String> = None;

    if let Ok(reply) = conn
        .get_property(false, win, atoms.wm_class, AtomEnum::STRING, 0, 256)
        .ok()
        .and_then(|c| c.reply().ok())
        .ok_or(())
    {
        let parts: Vec<String> = reply
            .value
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if let Some(inst) = parts.first() {
            bundle_id = Some(inst.clone());
        }
        if let Some(cls) = parts.get(1) {
            name = Some(cls.clone());
        } else if let Some(inst) = parts.first() {
            name = Some(inst.clone());
        }
    }

    if bundle_id.is_none() {
        if let Ok(reply) = conn
            .get_property(false, win, atoms.net_wm_pid, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .ok_or(())
        {
            if let Some(pid) = reply.value32().and_then(|mut it| it.next()) {
                if let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) {
                    let trimmed = comm.trim().to_string();
                    if !trimmed.is_empty() {
                        bundle_id = Some(trimmed.clone());
                        if name.is_none() {
                            name = Some(trimmed);
                        }
                    }
                }
            }
        }
    }

    SourceApp { bundle_id, name }
}

pub fn post_ctrl_v() -> bool {
    if !ax_is_trusted() {
        return false;
    }
    let Ok((conn, _)) = RustConnection::connect(None) else {
        return false;
    };
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    if max_kc < min_kc {
        return false;
    }
    let count = max_kc.saturating_sub(min_kc).saturating_add(1);
    let Ok(mapping) = conn
        .get_keyboard_mapping(min_kc, count)
        .ok()
        .and_then(|c| c.reply().ok())
        .ok_or(())
    else {
        return false;
    };
    let per = usize::from(mapping.keysyms_per_keycode);
    if per == 0 {
        return false;
    }

    let find_keycode = |target_ks: u32| -> Option<u8> {
        for (idx, chunk) in mapping.keysyms.chunks(per).enumerate() {
            if chunk.contains(&target_ks) {
                return u8::try_from(usize::from(min_kc).saturating_add(idx)).ok();
            }
        }
        None
    };

    let (Some(ctrl_kc), Some(v_kc)) = (find_keycode(XK_CONTROL_L), find_keycode(XK_V_LOWER)) else {
        return false;
    };

    // Release potentially held Shift/Alt modifiers first.
    for ks in [XK_SHIFT_L, XK_SHIFT_R, XK_ALT_L, XK_ALT_R] {
        if let Some(kc) = find_keycode(ks) {
            let _ = conn.xtest_fake_input(KEY_RELEASE_EVENT, kc, CURRENT_TIME, NONE, 0, 0, 0);
        }
    }

    let ok = conn
        .xtest_fake_input(KEY_PRESS_EVENT, ctrl_kc, CURRENT_TIME, NONE, 0, 0, 0)
        .is_ok()
        && conn
            .xtest_fake_input(KEY_PRESS_EVENT, v_kc, CURRENT_TIME, NONE, 0, 0, 0)
            .is_ok()
        && conn
            .xtest_fake_input(KEY_RELEASE_EVENT, v_kc, CURRENT_TIME, NONE, 0, 0, 0)
            .is_ok()
        && conn
            .xtest_fake_input(KEY_RELEASE_EVENT, ctrl_kc, CURRENT_TIME, NONE, 0, 0, 0)
            .is_ok()
        && conn.flush().is_ok();
    ok
}

// ---------------------------------------------------------------------------
// Window Positioning & Native Hints
// ---------------------------------------------------------------------------

pub fn picker_origin(width: f64, height: f64, saved: Option<(f32, f32)>) -> (f32, f32) {
    let margin = 12.0;
    if let Ok((conn, screen_num)) = RustConnection::connect(None) {
        if let Some(screen) = conn.setup().roots.get(screen_num) {
            let sw = f64::from(screen.width_in_pixels);
            let sh = f64::from(screen.height_in_pixels);
            if let Some((sx, sy)) = saved {
                let x = f64::from(sx).min(sw - width - margin).max(margin);
                let y = f64::from(sy).min(sh - height - margin).max(margin);
                return (x as f32, y as f32);
            }
            let x = ((sw - width) * 0.5).min(sw - width - margin).max(margin);
            let y = ((sh - height) * 0.20)
                .max(24.0)
                .min(sh - height - margin)
                .max(margin);
            return (x as f32, y as f32);
        }
    }
    saved.unwrap_or((320.0, 140.0))
}

fn x11_window_from_handle(handle: RawWindowHandle) -> Option<Window> {
    match handle {
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    }
}

pub fn window_origin(handle: RawWindowHandle) -> Option<(f32, f32)> {
    let win = x11_window_from_handle(handle)?;
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    let reply = conn
        .translate_coordinates(win, root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    Some((f32::from(reply.dst_x), f32::from(reply.dst_y)))
}

pub fn set_window_appearance(_handle: RawWindowHandle, _theme_mode: ThemeMode) {}

pub fn set_window_opacity(_handle: RawWindowHandle, _glass: bool, _opacity: f32) {}

pub fn configure_picker_window(
    handle: RawWindowHandle,
    _glass: bool,
    _opacity: f32,
    _theme_mode: ThemeMode,
) {
    let Some(win) = x11_window_from_handle(handle) else {
        return;
    };
    let Ok((conn, screen_num)) = RustConnection::connect(None) else {
        return;
    };
    let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
        return;
    };
    let Ok(atoms) = ClipAtoms::intern(&conn) else {
        return;
    };
    // Floating utility behavior: always on top, skip taskbar and pager.
    let states = [
        atoms.net_wm_state_above,
        atoms.net_wm_state_skip_taskbar,
        atoms.net_wm_state_skip_pager,
    ];
    let _ = conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.net_wm_state,
        AtomEnum::ATOM,
        &states,
    );
    // Also send EWMH client messages in case the window is already mapped.
    for state_atom in states {
        let msg = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: win,
            type_: atoms.net_wm_state,
            data: ClientMessageData::from([1u32, state_atom, 0, 1, 0]),
        };
        let _ = conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        );
    }
    let _ = conn.flush();
}

pub fn configure_manager_window(
    _handle: RawWindowHandle,
    _glass: bool,
    _opacity: f32,
    _theme_mode: ThemeMode,
) {
}

// ---------------------------------------------------------------------------
// Images & Thumbnails (Pure Rust bounded PNG path)
// ---------------------------------------------------------------------------

pub fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    is_valid_png_dimensions(bytes)
}

pub fn make_thumbnail_png(bytes: &[u8], max_px: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let (w, h, rgba) = decode_png_to_rgba_bounded(bytes)?;
    let thumb = make_thumb_png_from_rgba(w, h, &rgba, max_px)?;
    Ok((thumb, w, h))
}

pub fn make_thumbnail_png_from_file(
    path: &Path,
    max_px: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    let meta = fs::metadata(path).map_err(|e| format!("读取图片元信息失败: {e}"))?;
    if meta.len() > MAX_THUMB_FILE_BYTES {
        return Err(format!("图片文件过大 ({} bytes)", meta.len()));
    }
    let bytes = fs::read(path).map_err(|e| format!("读取图片文件失败: {e}"))?;
    make_thumbnail_png(&bytes, max_px)
}

// ---------------------------------------------------------------------------
// File Dialog, File Manager, Autostart (XDG), Memory Footprint
// ---------------------------------------------------------------------------

pub fn save_png_dialog(default_name: &str) -> Option<String> {
    if command_exists("zenity") {
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                "--title=保存剪贴板图片",
                &format!("--filename={default_name}"),
                "--file-filter=PNG 图片 (*.png) | *.png",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (!s.is_empty()).then_some(s);
        }
        return None;
    }
    if command_exists("kdialog") {
        let out = Command::new("kdialog")
            .args([
                "--getsavefilename",
                default_name,
                "image/png",
                "--title",
                "保存剪贴板图片",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (!s.is_empty()).then_some(s);
        }
    }
    None
}

pub fn reveal_in_finder(path: &Path) -> bool {
    if command_exists("dbus-send") {
        let uri = format!("file://{}", path.display());
        let ok = Command::new("dbus-send")
            .args([
                "--session",
                "--dest=org.freedesktop.FileManager1",
                "--type=method_call",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1.ShowItems",
                &format!("array:string:{uri}"),
                "string:",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return true;
        }
    }
    let target = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    open_path(target)
}

pub fn open_path(path: &Path) -> bool {
    Command::new("xdg-open")
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn autostart_desktop_path() -> Option<PathBuf> {
    if let Some(cfg) = env::var_os("XDG_CONFIG_HOME") {
        if !cfg.is_empty() {
            return Some(
                PathBuf::from(cfg)
                    .join("autostart")
                    .join(AUTOSTART_DESKTOP_NAME),
            );
        }
    }
    env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join(".config")
            .join("autostart")
            .join(AUTOSTART_DESKTOP_NAME)
    })
}

pub fn is_launch_at_login() -> bool {
    autostart_desktop_path().is_some_and(|p| p.exists())
}

pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    let path =
        autostart_desktop_path().ok_or_else(|| "无法定位 ~/.config/autostart 目录".to_string())?;
    if !enabled {
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("删除开机自启项失败: {e}"))?;
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建 autostart 目录失败: {e}"))?;
    }
    let exe = env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=Cliply\nComment=Lightweight native clipboard manager\nExec=\"{}\"\nIcon=cliply\nTerminal=false\nCategories=Utility;\nX-GNOME-Autostart-enabled=true\n",
        exe.display()
    );
    fs::write(&path, content).map_err(|e| format!("写入开机自启配置失败: {e}"))?;
    Ok(())
}

pub fn process_footprint_bytes() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_and_uri_roundtrip() {
        let sample = vec!["/tmp/hello world.png".to_string()];
        let encoded = encode_uri_list(&sample);
        assert_eq!(encoded, "file:///tmp/hello%20world.png\r\n");
        assert_eq!(
            percent_decode("/tmp/hello%20world.png"),
            "/tmp/hello world.png"
        );
    }

    #[test]
    fn process_footprint_reads_proc_self_status() {
        let bytes = process_footprint_bytes();
        assert!(bytes.is_some_and(|b| b > 0));
    }

    #[test]
    fn x11_clipboard_write_back_roundtrip_when_display_available() {
        if is_wayland_session() || !has_x11_display() || !command_exists("xclip") {
            return;
        }
        use crate::contracts::ItemSummary;
        let expected = "Cliply X11 写回剪贴板往返验证 2026";
        let detail = ItemDetail {
            summary: ItemSummary {
                id: 1,
                kind: ItemKind::Text,
                title: expected.to_string(),
                subtitle: String::new(),
                source_name: None,
                source_bundle_id: None,
                pinned: false,
                byte_size: expected.len() as u64,
                width: None,
                height: None,
                content_hash: String::new(),
                thumb_path: None,
                created_at_ms: 0,
                last_used_at_ms: 0,
                has_rich_format: false,
                file_count: 0,
            },
            text: Some(expected.to_string()),
            rtf_bytes: None,
            html_bytes: None,
            image_blob_path: None,
            file_paths: Vec::new(),
            missing_files: Vec::new(),
        };
        let seq = write_item_to_pasteboard(&detail, true).expect("write to x11 clipboard");
        assert!(seq > 0);
        let out = Command::new("xclip")
            .args(["-o", "-selection", "clipboard", "-t", "UTF8_STRING"])
            .output()
            .expect("invoke xclip -o");
        assert!(
            out.status.success(),
            "xclip failed: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
    }
}
