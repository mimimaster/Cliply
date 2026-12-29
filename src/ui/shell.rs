use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpui::{App, AppControl, Bitmap, Options, Shortcut, Ui, Waker, Window};
use cpui_desktop::{Event as HotkeyEvent, GlobalShortcuts};

use crate::contracts::{
    AppSettings, ClearScope, IngestOutcome, IngestRejectReason, ItemDetail, PanelStyle,
    PasteTarget, QueryRequest, TrayClickAction, APP_ID, PREVIEW_MAX_PX, THUMB_MAX_PX,
};
use crate::media::{decode_png_to_bitmap_bounded, BoundedBitmapCache};
use crate::platform::{self, PlatformTray, PollOutcome, TrayEvent};
use crate::storage::ClipboardStore;
use crate::ui::manager::{ManagerAction, ManagerState, ManagerTab, MANAGER_HEIGHT, MANAGER_WIDTH};
use crate::ui::picker::{
    PickerAction, PickerState, PickerViewContext, PICKER_HEIGHT, PICKER_WIDTH,
};
use crate::ui::theme::themes_for_style;

const PICKER_LIMIT: usize = 200;
const MANAGER_LIMIT: usize = 400;

fn picker_window() -> Window {
    Window::named("picker")
}

fn manager_window() -> Window {
    Window::named("manager")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeyKind {
    Picker,
    Manager,
}

enum BgEvent {
    RevisionChanged,
    QuotaWarning(String),
    ThumbDecoded {
        generation: u64,
        item_id: i64,
        max_px: u32,
        bitmap: Bitmap,
    },
    PreviewDecoded {
        generation: u64,
        item_id: i64,
        bitmap: Bitmap,
        for_manager: bool,
    },
    MenuDirty,
}

pub struct CliplyApp {
    store: ClipboardStore,
    shared_settings: Arc<Mutex<AppSettings>>,
    ignore_next_once: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    poller_started: bool,
    tray: Option<PlatformTray>,
    shortcuts: Option<GlobalShortcuts>,
    registered_picker_chord: Option<String>,
    registered_manager_chord: Option<String>,
    picker_chord_id: Option<Shortcut>,
    manager_chord_id: Option<Shortcut>,
    picker: Option<PickerState>,
    manager: Option<ManagerState>,
    paste_target: PasteTarget,
    thumbs: BoundedBitmapCache,
    inflight_thumbs: HashSet<(u64, i64)>,
    pending_open_picker: bool,
    pending_open_manager: bool,
    pending_reopen_manager_tab: Option<ManagerTab>,
    quota_warning: Option<String>,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    waker: Option<Waker>,
    initialized: bool,
}

impl CliplyApp {
    pub fn new(store: ClipboardStore) -> Self {
        let initial_settings = store.settings();
        let (tx, rx) = mpsc::channel();
        Self {
            store,
            shared_settings: Arc::new(Mutex::new(initial_settings)),
            ignore_next_once: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(true)),
            poller_started: false,
            tray: None,
            shortcuts: None,
            registered_picker_chord: None,
            registered_manager_chord: None,
            picker_chord_id: None,
            manager_chord_id: None,
            picker: None,
            manager: None,
            paste_target: PasteTarget::None,
            thumbs: BoundedBitmapCache::default(),
            inflight_thumbs: HashSet::new(),
            pending_open_picker: false,
            pending_open_manager: false,
            pending_reopen_manager_tab: None,
            quota_warning: None,
            tx,
            rx,
            waker: None,
            initialized: false,
        }
    }

    fn start_poller(&mut self, waker: Waker) {
        if self.poller_started {
            return;
        }
        self.poller_started = true;
        let store = self.store.clone();
        let shared_settings = Arc::clone(&self.shared_settings);
        let ignore_next = Arc::clone(&self.ignore_next_once);
        let running = Arc::clone(&self.running);
        let tx = self.tx.clone();

        thread::spawn(move || {
            let mut last_seen = platform::current_change_count();
            while running.load(Ordering::Relaxed) {
                let settings = shared_settings
                    .lock()
                    .map(|s| s.clone())
                    .unwrap_or_default();
                let interval = Duration::from_millis(settings.poll_interval_ms.clamp(100, 2000));
                let epoch = store.policy_epoch();
                let mut ignore_flag = ignore_next.load(Ordering::Acquire);
                let prev_ignore = ignore_flag;

                match platform::poll_pasteboard(&mut last_seen, &settings, epoch, &mut ignore_flag)
                {
                    PollOutcome::Unchanged => {}
                    PollOutcome::Rejected(reason) => {
                        if prev_ignore && !ignore_flag {
                            ignore_next.store(false, Ordering::Release);
                            let _ = tx.send(BgEvent::MenuDirty);
                            waker.wake();
                        }
                        if reason == IngestRejectReason::QuotaBlockedByPinned {
                            let _ = tx.send(BgEvent::QuotaWarning(reason.message_zh().to_string()));
                            waker.wake();
                        }
                    }
                    PollOutcome::Captured(snapshot) => {
                        if prev_ignore && !ignore_flag {
                            ignore_next.store(false, Ordering::Release);
                            let _ = tx.send(BgEvent::MenuDirty);
                        }
                        match store.ingest(snapshot, epoch) {
                            Ok(
                                IngestOutcome::Inserted { .. } | IngestOutcome::Deduplicated { .. },
                            ) => {
                                let _ = tx.send(BgEvent::RevisionChanged);
                                waker.wake();
                            }
                            Ok(IngestOutcome::Rejected {
                                reason: IngestRejectReason::QuotaBlockedByPinned,
                            }) => {
                                let _ = tx.send(BgEvent::QuotaWarning(
                                    IngestRejectReason::QuotaBlockedByPinned
                                        .message_zh()
                                        .to_string(),
                                ));
                                waker.wake();
                            }
                            Ok(IngestOutcome::Rejected { .. }) => {}
                            Err(err) => {
                                eprintln!("[cliply] ingest failed: {err}");
                            }
                        }
                    }
                }
                thread::sleep(interval);
            }
        });
    }

    fn sync_shortcuts(&mut self, waker: &Waker) {
        let settings = self.store.settings();
        if self.shortcuts.is_none() {
            match GlobalShortcuts::new(APP_ID) {
                Ok(s) => {
                    s.wake_with(waker.clone());
                    self.shortcuts = Some(s);
                }
                Err(err) => {
                    eprintln!("[cliply] global shortcuts unavailable: {err}");
                    return;
                }
            }
        }
        let Some(shortcuts) = self.shortcuts.as_ref() else {
            return;
        };

        if self.registered_picker_chord.as_deref() != Some(settings.picker_shortcut.as_str()) {
            if let Some(new_chord) = Shortcut::parse(&settings.picker_shortcut) {
                let prev_chord = self.picker_chord_id.take();
                if let Some(old) = prev_chord {
                    shortcuts.unregister(old);
                }
                if let Err(err) = shortcuts.register(new_chord, "Open Cliply quick picker") {
                    eprintln!("[cliply] picker hotkey rejected ({new_chord}): {err}");
                    if let Some(old) = prev_chord {
                        let _ = shortcuts.register(old, "Open Cliply quick picker");
                        self.picker_chord_id = Some(old);
                    }
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some(format!("快选快捷键 {new_chord} 已被占用"));
                    }
                } else {
                    self.registered_picker_chord = Some(settings.picker_shortcut.clone());
                    self.picker_chord_id = Some(new_chord);
                }
            }
        }
        if self.registered_manager_chord.as_deref() != Some(settings.manager_shortcut.as_str()) {
            if let Some(new_chord) = Shortcut::parse(&settings.manager_shortcut) {
                let prev_chord = self.manager_chord_id.take();
                if let Some(old) = prev_chord {
                    shortcuts.unregister(old);
                }
                if let Err(err) = shortcuts.register(new_chord, "Open Cliply manager window") {
                    eprintln!("[cliply] manager hotkey rejected ({new_chord}): {err}");
                    if let Some(old) = prev_chord {
                        let _ = shortcuts.register(old, "Open Cliply manager window");
                        self.manager_chord_id = Some(old);
                    }
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some(format!("管理面板快捷键 {new_chord} 已被占用"));
                    }
                } else {
                    self.registered_manager_chord = Some(settings.manager_shortcut.clone());
                    self.manager_chord_id = Some(new_chord);
                }
            }
        }
    }

    fn match_hotkey(&self, chord: &Shortcut) -> Option<HotkeyKind> {
        if self.picker_chord_id.as_ref() == Some(chord) {
            return Some(HotkeyKind::Picker);
        }
        if self.manager_chord_id.as_ref() == Some(chord) {
            return Some(HotkeyKind::Manager);
        }
        None
    }

    fn refresh_picker(&mut self) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let req = QueryRequest {
            request_id: picker.last_revision.wrapping_add(1),
            text: picker.query.clone(),
            filter: picker.filter,
            offset: 0,
            limit: PICKER_LIMIT,
        };
        if let Ok(page) = self.store.query(&req) {
            picker.last_query_text = picker.query.clone();
            picker.last_filter = picker.filter;
            picker.apply_page(page.items, page.total_count, page.revision);
        }
    }

    fn refresh_manager(&mut self) {
        let Some(manager) = self.manager.as_mut() else {
            return;
        };
        let req = QueryRequest {
            request_id: manager.last_revision.wrapping_add(1),
            text: manager.query.clone(),
            filter: manager.filter,
            offset: 0,
            limit: MANAGER_LIMIT,
        };
        if let Ok(page) = self.store.query(&req) {
            manager.apply_page(page.items, page.total_count, page.revision);
        }
        if let Ok(stats) = self.store.stats() {
            manager.stats = stats;
        }
    }

    fn open_picker(&mut self, app: &mut AppControl<'_>) {
        self.paste_target = platform::record_paste_target();
        let state = PickerState::new();
        self.picker = Some(state);
        self.refresh_picker();
        let style = self.store.settings().panel_style;
        let is_glass = style == PanelStyle::LiquidGlass;
        let (light, dark) = themes_for_style(style);
        let (ox, oy) = platform::picker_origin(PICKER_WIDTH, PICKER_HEIGHT);
        app.open_window(
            picker_window(),
            Options::new("Cliply")
                .decorations(false)
                .transparent(is_glass)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .focused(true)
                .position(ox, oy)
                .size(PICKER_WIDTH as f32, PICKER_HEIGHT as f32)
                .themes(light, dark),
        );
    }

    fn close_picker(&mut self, app: Option<&mut AppControl<'_>>) {
        self.picker = None;
        if let Some(ctrl) = app {
            ctrl.close_window(picker_window());
        }
        if self.manager.is_none() {
            self.release_image_cache();
        }
    }

    fn open_manager(&mut self, app: &mut AppControl<'_>) {
        let style = self.store.settings().panel_style;
        let is_glass = style == PanelStyle::LiquidGlass;
        let (light, dark) = themes_for_style(style);
        if self.manager.is_some() {
            app.open_window(
                manager_window(),
                Options::new("Cliply — 管理面板")
                    .transparent(is_glass)
                    .size(MANAGER_WIDTH as f32, MANAGER_HEIGHT as f32)
                    .min_size(720.0, 480.0)
                    .focused(true)
                    .themes(light, dark),
            );
            return;
        }
        let settings = self.store.settings();
        let stats = self.store.stats().unwrap_or_default();
        self.manager = Some(ManagerState::new(settings, stats));
        self.refresh_manager();
        if let Some(id) = self.manager.as_ref().and_then(|m| m.selected_id) {
            self.load_manager_detail(id);
        }
        app.open_window(
            manager_window(),
            Options::new("Cliply — 管理面板")
                .transparent(is_glass)
                .size(MANAGER_WIDTH as f32, MANAGER_HEIGHT as f32)
                .min_size(720.0, 480.0)
                .focused(true)
                .themes(light, dark),
        );
    }

    fn close_manager(&mut self, app: Option<&mut AppControl<'_>>) {
        self.manager = None;
        if let Some(ctrl) = app {
            ctrl.close_window(manager_window());
        }
        if self.picker.is_none() {
            self.release_image_cache();
        }
    }

    fn release_image_cache(&mut self) {
        self.thumbs.reset_generation();
        self.inflight_thumbs.clear();
    }

    fn schedule_thumb_decode(&mut self, item_id: i64) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let generation = self.thumbs.generation();
        if !self.inflight_thumbs.insert((generation, item_id)) {
            return;
        }
        let store = self.store.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let Ok(Some(detail)) = store.detail(item_id) else {
                return;
            };
            let png_bytes = if let Some(ref thumb_rel) = detail.summary.thumb_path {
                store.read_thumb_bytes(thumb_rel).ok()
            } else {
                None
            };
            let bytes = match png_bytes {
                Some(b) => b,
                None => {
                    let Some(ref blob_path) = detail.image_blob_path else {
                        return;
                    };
                    let Ok(orig) = std::fs::read(blob_path) else {
                        return;
                    };
                    let Ok((thumb, _, _)) = platform::make_thumbnail_png(&orig, THUMB_MAX_PX)
                    else {
                        return;
                    };
                    let _ = store.update_thumb(item_id, &thumb);
                    thumb
                }
            };
            if let Ok(bitmap) = decode_png_to_bitmap_bounded(&bytes) {
                let _ = tx.send(BgEvent::ThumbDecoded {
                    generation,
                    item_id,
                    max_px: THUMB_MAX_PX,
                    bitmap,
                });
                waker.wake();
            }
        });
    }

    fn schedule_preview_decode(&self, detail: &ItemDetail, for_manager: bool) {
        let Some(ref blob_path) = detail.image_blob_path else {
            return;
        };
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let blob_path = blob_path.clone();
        let item_id = detail.summary.id;
        let tx = self.tx.clone();
        let generation = self.thumbs.generation();

        thread::spawn(move || {
            let Ok(orig) = std::fs::read(&blob_path) else {
                return;
            };
            // Always decode downsampled via ImageIO so full 4K/5K PNG never sits in RAM.
            let Ok((preview_png, _, _)) = platform::make_thumbnail_png(&orig, PREVIEW_MAX_PX)
            else {
                return;
            };
            if let Ok(bitmap) = decode_png_to_bitmap_bounded(&preview_png) {
                let _ = tx.send(BgEvent::PreviewDecoded {
                    generation,
                    item_id,
                    bitmap,
                    for_manager,
                });
                waker.wake();
            }
        });
    }

    fn load_manager_detail(&mut self, item_id: i64) {
        let Ok(Some(detail)) = self.store.detail(item_id) else {
            return;
        };
        let is_img = detail.summary.kind == crate::contracts::ItemKind::Image;
        if let Some(m) = self.manager.as_mut() {
            m.preview_bitmap = None;
            m.detail = Some(detail.clone());
        }
        if is_img {
            self.schedule_preview_decode(&detail, true);
        }
    }

    fn load_picker_preview(&mut self, item_id: i64) {
        let Ok(Some(detail)) = self.store.detail(item_id) else {
            return;
        };
        let is_img = detail.summary.kind == crate::contracts::ItemKind::Image;
        if let Some(p) = self.picker.as_mut() {
            p.preview_bitmap = None;
            p.preview_detail = Some(detail.clone());
        }
        if is_img {
            self.schedule_preview_decode(&detail, false);
        }
    }

    fn handle_paste(&mut self, id: i64, plain_only: bool, force_copy_only: bool) {
        let Ok(Some(detail)) = self.store.detail(id) else {
            return;
        };
        if let Err(err) = platform::write_item_to_pasteboard(&detail, plain_only) {
            eprintln!("[cliply] write pasteboard failed: {err}");
            return;
        }
        let target = self.paste_target;
        let auto_paste = self.store.settings().auto_paste && !force_copy_only;
        let trusted = platform::ax_is_trusted();

        // Update recency in DB without blocking UI.
        let _ = self.store.touch_item(id);

        if auto_paste && trusted && target != PasteTarget::None {
            thread::spawn(move || {
                let _ = platform::activate_target(target);
                let deadline = Instant::now() + Duration::from_millis(120);
                while Instant::now() < deadline {
                    if platform::frontmost_matches(target) {
                        thread::sleep(Duration::from_millis(18));
                        if platform::frontmost_matches(target) {
                            let _ = platform::post_cmd_v();
                        }
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            });
        } else if target != PasteTarget::None {
            let _ = platform::activate_target(target);
        }
    }

    fn apply_settings(&mut self, mut next: AppSettings) {
        let prev = self.store.settings();
        next.sanitize();
        if next.launch_at_login != prev.launch_at_login {
            if let Err(err) = platform::set_launch_at_login(next.launch_at_login) {
                eprintln!("[cliply] launch at login error: {err}");
            }
        }
        let rules_changed = next.paused != prev.paused
            || next.ignored_bundle_ids != prev.ignored_bundle_ids
            || next.ignored_utis != prev.ignored_utis;
        if rules_changed {
            self.store.bump_policy_epoch();
        }
        if let Ok(next) = self.store.update_settings(next.clone()) {
            let style_changed = next.panel_style != prev.panel_style;
            if let Ok(mut guard) = self.shared_settings.lock() {
                *guard = next.clone();
            }
            if let Some(tray) = self.tray.as_ref() {
                tray.update_menu(next.paused, self.ignore_next_once.load(Ordering::Acquire));
            }
            if let Some(waker) = self.waker.clone() {
                self.sync_shortcuts(&waker);
            }
            if let Some(m) = self.manager.as_mut() {
                m.pending_eviction_preview = self
                    .store
                    .estimate_eviction(next.max_items, next.retention_days, next.max_disk_mb)
                    .ok();
                m.toast_message = Some(if style_changed {
                    "已切换面板外观".to_string()
                } else {
                    "设置已保存".to_string()
                });
                if style_changed {
                    self.pending_reopen_manager_tab = Some(m.tab);
                }
            }
        }
    }

    fn toggle_pause(&mut self) {
        let mut s = self.store.settings();
        s.paused = !s.paused;
        self.apply_settings(s);
        if let Some(m) = self.manager.as_mut() {
            m.settings_draft = self.store.settings();
        }
    }
}

impl App for CliplyApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        self.waker = Some(app.waker());

        if !self.initialized {
            self.initialized = true;
            platform::set_dockless_background_mode();
            let s = self.store.settings();
            match PlatformTray::install(app.waker(), s.paused, false) {
                Ok(tray) => self.tray = Some(tray),
                Err(err) => eprintln!("[cliply] tray unavailable: {err}"),
            }
            self.sync_shortcuts(&app.waker());
            self.start_poller(app.waker());
        }

        // 1. Drain tray events
        if let Some(tray) = self.tray.as_ref() {
            let events = tray.drain_events();
            for ev in events {
                match ev {
                    TrayEvent::OpenPicker => match self.store.settings().tray_click {
                        TrayClickAction::Picker => self.open_picker(app),
                        TrayClickAction::Manager => self.open_manager(app),
                    },
                    TrayEvent::OpenManager => self.open_manager(app),
                    TrayEvent::TogglePause => self.toggle_pause(),
                    TrayEvent::IgnoreNextCopy => {
                        let next = !self.ignore_next_once.load(Ordering::Acquire);
                        self.ignore_next_once.store(next, Ordering::Release);
                        if let Some(t) = self.tray.as_ref() {
                            t.update_menu(self.store.settings().paused, next);
                        }
                    }
                    TrayEvent::ClearAllUnpinned => {
                        let _ = self.store.clear(ClearScope::AllUnpinned);
                        self.refresh_picker();
                        self.refresh_manager();
                    }
                    TrayEvent::Quit => {
                        self.running.store(false, Ordering::Release);
                        app.quit();
                        return;
                    }
                }
            }
        }

        // 2. Drain global hotkey events
        let mut hk_picker = false;
        let mut hk_manager = false;
        if let Some(shortcuts) = self.shortcuts.as_ref() {
            for ev in shortcuts.events() {
                if let HotkeyEvent::Pressed(chord) = ev {
                    match self.match_hotkey(&chord) {
                        Some(HotkeyKind::Picker) => hk_picker = true,
                        Some(HotkeyKind::Manager) => hk_manager = true,
                        None => {}
                    }
                }
            }
        }
        if hk_picker {
            if self.picker.is_some() {
                self.close_picker(Some(app));
            } else {
                self.open_picker(app);
            }
        }
        if hk_manager {
            if self.manager.is_some() {
                self.close_manager(Some(app));
            } else {
                self.open_manager(app);
            }
        }

        // 3. Drain background worker events
        let mut need_refresh = false;
        for ev in self.rx.try_iter().collect::<Vec<_>>() {
            match ev {
                BgEvent::RevisionChanged => {
                    need_refresh = true;
                    self.quota_warning = None;
                }
                BgEvent::QuotaWarning(msg) => {
                    self.quota_warning = Some(msg);
                }
                BgEvent::ThumbDecoded {
                    generation,
                    item_id,
                    max_px,
                    bitmap,
                } => {
                    self.inflight_thumbs.remove(&(generation, item_id));
                    if generation == self.thumbs.generation() {
                        self.thumbs
                            .insert_if_current(generation, (item_id, max_px), bitmap);
                    }
                }
                BgEvent::PreviewDecoded {
                    generation,
                    item_id,
                    bitmap,
                    for_manager,
                } => {
                    if generation == self.thumbs.generation() {
                        if for_manager {
                            if let Some(m) = self.manager.as_mut() {
                                if m.selected_id == Some(item_id) {
                                    m.preview_bitmap = Some(bitmap);
                                }
                            }
                        } else if let Some(p) = self.picker.as_mut() {
                            if p.selected_id() == Some(item_id) {
                                p.preview_bitmap = Some(bitmap);
                            }
                        }
                    }
                }
                BgEvent::MenuDirty => {
                    if let Some(t) = self.tray.as_ref() {
                        t.update_menu(
                            self.store.settings().paused,
                            self.ignore_next_once.load(Ordering::Acquire),
                        );
                    }
                }
            }
        }
        if need_refresh {
            self.refresh_picker();
            self.refresh_manager();
        }

        if let Some(tab) = self.pending_reopen_manager_tab.take() {
            self.close_manager(Some(app));
            self.open_manager(app);
            if let Some(m) = self.manager.as_mut() {
                m.tab = tab;
                m.toast_message = Some("已切换面板外观".to_string());
            }
        }
        if self.pending_open_manager {
            self.pending_open_manager = false;
            self.open_manager(app);
        }
        if self.pending_open_picker {
            self.pending_open_picker = false;
            self.open_picker(app);
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        let win = ui.window();

        if win == picker_window() {
            let settings = self.store.settings();
            let paused = settings.paused;
            let auto_paste = settings.auto_paste;
            let prefer_plain = settings.prefer_plain_text;
            let panel_style = settings.panel_style;
            let ignore_next = self.ignore_next_once.load(Ordering::Acquire);
            let ax_trusted = platform::ax_is_trusted();
            let quota_warn = self.quota_warning.clone();

            let action = match self.picker.as_mut() {
                Some(picker) => picker.ui(
                    ui,
                    &mut self.thumbs,
                    PickerViewContext {
                        paused,
                        ignore_next,
                        auto_paste,
                        prefer_plain,
                        ax_trusted,
                        panel_style,
                        quota_warning: quota_warn.as_deref(),
                    },
                ),
                None => {
                    ui.close_window();
                    return;
                }
            };

            match action {
                PickerAction::None => {}
                PickerAction::QueryChanged => self.refresh_picker(),
                PickerAction::Paste {
                    id,
                    plain_only,
                    force_copy_only,
                } => {
                    self.handle_paste(id, plain_only, force_copy_only);
                    self.close_picker(None);
                    ui.close_window();
                }
                PickerAction::ToggleAutoPaste => {
                    let mut next = self.store.settings();
                    next.auto_paste = !next.auto_paste;
                    let enabled = next.auto_paste;
                    self.apply_settings(next);
                    if let Some(m) = self.manager.as_mut() {
                        m.settings_draft = self.store.settings();
                    }
                    if let Some(p) = self.picker.as_mut() {
                        p.status_hint = Some(if enabled {
                            "已切换：自动粘贴".to_string()
                        } else {
                            "已切换：仅复制".to_string()
                        });
                    }
                }
                PickerAction::TogglePreferPlain => {
                    let mut next = self.store.settings();
                    next.prefer_plain_text = !next.prefer_plain_text;
                    let plain = next.prefer_plain_text;
                    self.apply_settings(next);
                    if let Some(m) = self.manager.as_mut() {
                        m.settings_draft = self.store.settings();
                    }
                    if let Some(p) = self.picker.as_mut() {
                        p.status_hint = Some(if plain {
                            "已切换：默认纯文本".to_string()
                        } else {
                            "已切换：保留原格式".to_string()
                        });
                    }
                }
                PickerAction::RequestAccessibility => {
                    let _ = platform::ax_request_trust();
                    platform::open_accessibility_settings();
                    self.close_picker(None);
                    ui.close_window();
                }
                PickerAction::TogglePin { id } => {
                    let _ = self.store.toggle_pin(id);
                    self.refresh_picker();
                    self.refresh_manager();
                }
                PickerAction::Delete { id } => {
                    let _ = self.store.delete(id);
                    self.refresh_picker();
                    self.refresh_manager();
                }
                PickerAction::OpenManager => {
                    self.pending_open_manager = true;
                    self.close_picker(None);
                    ui.close_window();
                }
                PickerAction::RequestPreview { id } => self.load_picker_preview(id),
                PickerAction::RequestThumb { id } => self.schedule_thumb_decode(id),
                PickerAction::Close => {
                    self.close_picker(None);
                    ui.close_window();
                }
            }
            return;
        }

        if win == manager_window() {
            let ax_trusted = platform::ax_is_trusted();
            let quota_warn = self.quota_warning.clone();
            let action = match self.manager.as_mut() {
                Some(manager) => {
                    manager.ui(ui, &mut self.thumbs, ax_trusted, quota_warn.as_deref())
                }
                None => {
                    ui.close_window();
                    return;
                }
            };

            match action {
                ManagerAction::None => {}
                ManagerAction::QueryChanged => self.refresh_manager(),
                ManagerAction::SelectItem { id } => self.load_manager_detail(id),
                ManagerAction::Copy { id, plain_only } => {
                    if let Ok(Some(detail)) = self.store.detail(id) {
                        if platform::write_item_to_pasteboard(&detail, plain_only).is_ok() {
                            if let Some(m) = self.manager.as_mut() {
                                m.toast_message = Some(
                                    if plain_only {
                                        "已复制纯文本"
                                    } else {
                                        "已复制到剪贴板"
                                    }
                                    .to_string(),
                                );
                            }
                        }
                    }
                }
                ManagerAction::TogglePin { id } => {
                    let _ = self.store.toggle_pin(id);
                    self.refresh_manager();
                    self.refresh_picker();
                    self.load_manager_detail(id);
                }
                ManagerAction::Delete { id } => {
                    let _ = self.store.delete(id);
                    self.refresh_manager();
                    self.refresh_picker();
                }
                ManagerAction::SaveImage { id } => {
                    if let Ok(Some(detail)) = self.store.detail(id) {
                        if let Some(ref src) = detail.image_blob_path {
                            let default_name = format!("cliply-{id}.png");
                            if let Some(dest) = platform::save_png_dialog(&default_name) {
                                let res = std::fs::copy(src, Path::new(&dest));
                                if let Some(m) = self.manager.as_mut() {
                                    m.toast_message = Some(if res.is_ok() {
                                        "图片已保存".to_string()
                                    } else {
                                        "图片保存失败".to_string()
                                    });
                                }
                            }
                        }
                    }
                }
                ManagerAction::RevealFile { path } => {
                    let _ = platform::reveal_in_finder(Path::new(&path));
                }
                ManagerAction::ClearScope { scope } => {
                    let _ = self.store.clear(scope);
                    self.refresh_manager();
                    self.refresh_picker();
                    if let Some(m) = self.manager.as_mut() {
                        m.detail = None;
                        m.preview_bitmap = None;
                        m.toast_message = Some(format!("已清理{}（已保留置顶）", scope.label_zh()));
                    }
                }
                ManagerAction::PurgeThumbs => {
                    if let Ok(bytes) = self.store.purge_thumbs() {
                        self.release_image_cache();
                        self.refresh_manager();
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message =
                                Some(format!("已清理缩略图缓存（{} KB）", bytes / 1024));
                        }
                    }
                }
                ManagerAction::OpenDataDir => {
                    let _ = platform::open_path(self.store.data_dir());
                }
                ManagerAction::UpdateSettings(next) => self.apply_settings(next),
                ManagerAction::RequestAccessibility => {
                    let _ = platform::ax_request_trust();
                }
                ManagerAction::OpenAccessibilitySettings => {
                    platform::open_accessibility_settings();
                }
                ManagerAction::TogglePause => self.toggle_pause(),
                ManagerAction::RequestThumb { id } => self.schedule_thumb_decode(id),
            }
        }
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if window == picker_window() {
            self.close_picker(None);
        } else if window == manager_window() {
            self.close_manager(None);
        }
        true
    }
}

pub fn run_app() -> Result<(), cpui::Error> {
    let store = match ClipboardStore::open_default() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("[cliply] failed to open data store: {err}");
            return Ok(());
        }
    };
    let (light, dark) = themes_for_style(store.settings().panel_style);
    let options = Options::new("Cliply").app_id(APP_ID).themes(light, dark);
    cpui::run_in_background(options, CliplyApp::new(store))
}
