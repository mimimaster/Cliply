use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpui::raw_window_handle::HasWindowHandle;
use cpui::{App, AppControl, Bitmap, FontSet, FontSpec, Options, Shortcut, Ui, Waker, Window};
use cpui_desktop::{Event as HotkeyEvent, GlobalShortcuts};

use crate::contracts::{
    now_ms, AppSettings, ClearScope, IngestOutcome, IngestRejectReason, ItemDetail, PanelStyle,
    PasteTarget, QueryRequest, TrayClickAction, APP_ID, MAX_WINDOW_OPACITY, MIN_WINDOW_OPACITY,
    PREVIEW_MAX_PX, THUMB_MAX_PX,
};
use crate::media::{decode_png_to_bitmap_bounded, BoundedBitmapCache};
use crate::platform::instance::{
    acquire_single_instance, AcquireOutcome, InstanceCommand, SingleInstanceGuard,
};
use crate::platform::{self, PlatformTray, PollOutcome, TrayEvent};
use crate::storage::stickers::StickerStore;
use crate::storage::ClipboardStore;
use crate::sync::engine::{SyncController, SyncControllerEvent, SyncNotice, SyncNoticeTone};
use crate::ui::manager::{ManagerAction, ManagerState, ManagerTab, MANAGER_HEIGHT, MANAGER_WIDTH};
use crate::ui::picker::{
    PickerAction, PickerState, PickerViewContext, PICKER_HEIGHT, PICKER_WIDTH,
};
use crate::ui::sticker_picker::{
    StickerPickerAction, StickerPickerState, STICKER_PICKER_HEIGHT, STICKER_PICKER_WIDTH,
};
use crate::ui::theme::themes_for_appearance;
use crate::update::{
    self, PreparedUpdate, UpdateCheckState, UpdateInfo, UpdateInstallError, UpdateInstallStage,
    CURRENT_VERSION,
};

const PICKER_PAGE_SIZE: usize = 200;
const MANAGER_PAGE_SIZE: usize = 200;
const MAX_QUEUED_THUMBS: usize = 64;

fn picker_window() -> Window {
    Window::named("picker")
}

fn manager_window() -> Window {
    Window::named("manager")
}

fn sticker_picker_window() -> Window {
    Window::named("stickers")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeyKind {
    Picker,
    Manager,
    StickerPicker,
    QuickSaveSticker,
}

enum BgEvent {
    RevisionChanged(Option<i64>),
    QuotaWarning(String),
    ThumbFinished {
        generation: u64,
        item_id: i64,
        max_px: u32,
        bitmap: Option<Bitmap>,
    },
    PreviewDecoded {
        generation: u64,
        item_id: i64,
        bitmap: Bitmap,
        for_manager: bool,
    },
    MenuDirty,
    RemoteCommand(InstanceCommand),
    Sync(SyncControllerEvent),
    UpdateChecked {
        manual: bool,
        checked_at_ms: i64,
        result: Result<Option<UpdateInfo>, String>,
    },
    UpdateInstallProgress {
        stage: UpdateInstallStage,
    },
    UpdateInstallReady {
        info: UpdateInfo,
        result: Result<PreparedUpdate, UpdateInstallError>,
    },
    StickerImported {
        notify_os: bool,
        result: Result<String, String>,
    },
}

struct SettingsApplyOutcome {
    saved: bool,
    style_changed: bool,
    reopen_manager: bool,
    appearance_changed: bool,
    font_changed: bool,
}

struct PreviewJob {
    generation: u64,
    item_id: i64,
    blob_path: PathBuf,
    for_manager: bool,
}

struct ThumbJob {
    generation: u64,
    item_id: i64,
}

struct MediaQueue {
    generation: u64,
    stopped: bool,
    latest_preview: Option<PreviewJob>,
    thumbs: VecDeque<ThumbJob>,
}

/// Single bounded background worker for thumbnail and preview decoding.
/// Eliminates unbounded per-keystroke `thread::spawn` storms and cancels stale work before disk I/O.
struct MediaWorker {
    state: Arc<(Mutex<MediaQueue>, Condvar)>,
}

impl MediaWorker {
    fn start(store: ClipboardStore, tx: Sender<BgEvent>, waker: Waker) -> Self {
        let state = Arc::new((
            Mutex::new(MediaQueue {
                generation: 0,
                stopped: false,
                latest_preview: None,
                thumbs: VecDeque::new(),
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let builder = thread::Builder::new()
            .name("cliply-media".to_string())
            .stack_size(256 * 1024);
        let _ = builder.spawn(move || {
            let (lock, cvar) = &*worker_state;
            loop {
                enum WorkItem {
                    Preview(PreviewJob),
                    Thumb(ThumbJob),
                }

                let work = {
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    loop {
                        if guard.stopped {
                            return;
                        }
                        if let Some(p) = guard.latest_preview.take() {
                            if p.generation == guard.generation {
                                break WorkItem::Preview(p);
                            }
                            continue;
                        }
                        if let Some(t) = guard.thumbs.pop_front() {
                            if t.generation == guard.generation {
                                break WorkItem::Thumb(t);
                            }
                            continue;
                        }
                        guard = match cvar.wait(guard) {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                    }
                };

                let is_current = |gen: u64| -> bool {
                    lock.lock()
                        .map(|g| !g.stopped && g.generation == gen)
                        .unwrap_or(false)
                };

                match work {
                    WorkItem::Preview(job) => {
                        if !is_current(job.generation) {
                            continue;
                        }
                        // Decode downsampled directly from file URL via ImageIO: 0 bytes of full PNG in Rust heap.
                        let Ok((preview_png, _, _)) =
                            platform::make_thumbnail_png_from_file(&job.blob_path, PREVIEW_MAX_PX)
                        else {
                            continue;
                        };
                        if !is_current(job.generation) {
                            continue;
                        }
                        if let Ok(bitmap) = decode_png_to_bitmap_bounded(&preview_png) {
                            if is_current(job.generation) {
                                let _ = tx.send(BgEvent::PreviewDecoded {
                                    generation: job.generation,
                                    item_id: job.item_id,
                                    bitmap,
                                    for_manager: job.for_manager,
                                });
                                waker.wake();
                            }
                        }
                    }
                    WorkItem::Thumb(job) => {
                        if !is_current(job.generation) {
                            continue;
                        }
                        let bitmap = decode_or_rebuild_thumb(&store, job.item_id);
                        let _ = tx.send(BgEvent::ThumbFinished {
                            generation: job.generation,
                            item_id: job.item_id,
                            max_px: THUMB_MAX_PX,
                            bitmap,
                        });
                        waker.wake();
                    }
                }
            }
        });
        Self { state }
    }

    fn set_generation(&self, generation: u64) {
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.generation = generation;
            guard.latest_preview = None;
            guard.thumbs.clear();
            cvar.notify_one();
        }
    }

    fn enqueue_preview(&self, job: PreviewJob) {
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.latest_preview = Some(job);
            cvar.notify_one();
        }
    }

    fn enqueue_thumb(&self, generation: u64, item_id: i64) -> bool {
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            if guard.generation != generation || guard.thumbs.len() >= MAX_QUEUED_THUMBS {
                return false;
            }
            if guard
                .thumbs
                .iter()
                .any(|j| j.generation == generation && j.item_id == item_id)
            {
                return false;
            }
            guard.thumbs.push_back(ThumbJob {
                generation,
                item_id,
            });
            cvar.notify_one();
            return true;
        }
        false
    }

    fn stop(&self) {
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.stopped = true;
            guard.latest_preview = None;
            guard.thumbs.clear();
            cvar.notify_all();
        }
    }
}

fn decode_or_rebuild_thumb(store: &ClipboardStore, item_id: i64) -> Option<Bitmap> {
    let detail = store.detail_preview(item_id).ok()??;
    let png_bytes = detail
        .summary
        .thumb_path
        .as_deref()
        .and_then(|rel| store.read_thumb_bytes(rel).ok());

    let bytes = match png_bytes {
        Some(b) => b,
        None => {
            let blob_path = detail.image_blob_path.as_ref()?;
            // Direct URL downsampling via ImageIO: never reads full multi-MB PNG into Rust heap.
            let (thumb, _, _) =
                platform::make_thumbnail_png_from_file(blob_path, THUMB_MAX_PX).ok()?;
            let _ = store.update_thumb(item_id, &thumb);
            thumb
        }
    };
    decode_png_to_bitmap_bounded(&bytes).ok()
}

pub struct CliplyApp {
    store: ClipboardStore,
    stickers: Option<StickerStore>,
    shared_settings: Arc<Mutex<AppSettings>>,
    ignore_next_once: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    poller_started: bool,
    tray: Option<PlatformTray>,
    shortcuts: Option<GlobalShortcuts>,
    registered_picker_chord: Option<String>,
    registered_manager_chord: Option<String>,
    #[cfg(target_os = "macos")]
    registered_sticker_chord: Option<String>,
    #[cfg(target_os = "macos")]
    registered_quick_save_sticker_chord: Option<String>,
    picker_chord_id: Option<Shortcut>,
    manager_chord_id: Option<Shortcut>,
    sticker_chord_id: Option<Shortcut>,
    quick_save_sticker_chord_id: Option<Shortcut>,
    picker: Option<PickerState>,
    sticker_picker: Option<StickerPickerState>,
    manager: Option<ManagerState>,
    saved_picker_origin: Option<(f32, f32)>,
    saved_sticker_origin: Option<(f32, f32)>,
    paste_target: PasteTarget,
    thumbs: BoundedBitmapCache,
    inflight_thumbs: HashSet<(u64, i64)>,
    failed_thumbs: HashSet<i64>,
    media_worker: Option<MediaWorker>,
    pending_open_picker: bool,
    pending_open_stickers: bool,
    sticker_esc_dismiss: Arc<AtomicBool>,
    pending_open_manager: bool,
    pending_open_manager_tab: Option<ManagerTab>,
    pending_reopen_manager_tab: Option<ManagerTab>,
    pending_reopen_manager_pos: Option<(f32, f32)>,
    pending_reopen_manager_size: Option<(f32, f32)>,
    pending_reopen_manager_toast: Option<String>,
    pending_relaunch_to_settings: bool,
    quota_warning: Option<String>,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    waker: Option<Waker>,
    initialized: bool,
    instance_guard: Option<SingleInstanceGuard>,
    /// Strictly lazy: stays `None` (zero allocations, zero secret-store hashing, zero threads)
    /// while `settings.sync.provider == SyncProvider::LocalOnly`.
    sync: Option<SyncController>,
    update_state: UpdateCheckState,
    update_checking: bool,
    update_installing: bool,
    update_cancel: Option<Arc<AtomicBool>>,
    pending_apply_update: Option<(UpdateInfo, PreparedUpdate)>,
}

impl CliplyApp {
    pub fn new(store: ClipboardStore, instance_guard: Option<SingleInstanceGuard>) -> Self {
        let initial_settings = store.settings();
        let (tx, rx) = mpsc::channel();
        Self {
            store,
            stickers: None,
            shared_settings: Arc::new(Mutex::new(initial_settings)),
            ignore_next_once: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(true)),
            poller_started: false,
            tray: None,
            shortcuts: None,
            registered_picker_chord: None,
            registered_manager_chord: None,
            #[cfg(target_os = "macos")]
            registered_sticker_chord: None,
            #[cfg(target_os = "macos")]
            registered_quick_save_sticker_chord: None,
            picker_chord_id: None,
            manager_chord_id: None,
            sticker_chord_id: None,
            quick_save_sticker_chord_id: None,
            picker: None,
            sticker_picker: None,
            manager: None,
            saved_picker_origin: None,
            saved_sticker_origin: None,
            paste_target: PasteTarget::None,
            thumbs: BoundedBitmapCache::default(),
            inflight_thumbs: HashSet::new(),
            failed_thumbs: HashSet::new(),
            media_worker: None,
            pending_open_picker: false,
            pending_open_stickers: false,
            sticker_esc_dismiss: Arc::new(AtomicBool::new(false)),
            pending_open_manager: false,
            pending_open_manager_tab: None,
            pending_reopen_manager_tab: None,
            pending_reopen_manager_pos: None,
            pending_reopen_manager_size: None,
            pending_reopen_manager_toast: None,
            pending_relaunch_to_settings: false,
            quota_warning: None,
            tx,
            rx,
            waker: None,
            initialized: false,
            instance_guard,
            sync: None,
            update_state: UpdateCheckState::Idle,
            update_checking: false,
            update_installing: false,
            update_cancel: None,
            pending_apply_update: None,
        }
    }

    fn visible_update_version(&self) -> Option<&str> {
        let skipped = self.store.settings().skipped_update_version;
        match &self.update_state {
            UpdateCheckState::Available(info) | UpdateCheckState::Installing { info, .. }
                if skipped.as_deref() != Some(info.version.as_str()) =>
            {
                Some(info.version.as_str())
            }
            _ => None,
        }
    }

    fn refresh_tray_menu(&self) {
        if let Some(tray) = self.tray.as_ref() {
            tray.update_menu(
                self.store.settings().paused,
                self.ignore_next_once.load(Ordering::Acquire),
                self.visible_update_version(),
            );
        }
    }

    fn trigger_update_check(&mut self, manual: bool, delay: Duration) {
        if self.update_checking || self.update_installing {
            return;
        }
        let Some(waker) = self.waker.clone() else {
            return;
        };
        self.update_checking = true;
        if manual {
            self.update_state = UpdateCheckState::Checking;
            if let Some(m) = self.manager.as_mut() {
                m.update_state = UpdateCheckState::Checking;
            }
        }
        let tx = self.tx.clone();
        let running = Arc::clone(&self.running);
        let api_url = update::resolve_release_api_url();
        let _ = thread::Builder::new()
            .name("cliply-update".to_string())
            .stack_size(128 * 1024)
            .spawn(move || {
                if !delay.is_zero() {
                    let deadline = Instant::now() + delay;
                    while Instant::now() < deadline {
                        if !running.load(Ordering::Acquire) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(250));
                    }
                }
                if !running.load(Ordering::Acquire) {
                    return;
                }
                let result = update::check_latest_release(&api_url, CURRENT_VERSION);
                let _ = tx.send(BgEvent::UpdateChecked {
                    manual,
                    checked_at_ms: now_ms(),
                    result,
                });
                waker.wake();
            });
    }

    fn trigger_update_install(&mut self) {
        if self.update_installing {
            return;
        }
        let info = match &self.update_state {
            UpdateCheckState::Available(info) => info.clone(),
            _ => return,
        };
        if !info.supports_in_app_update() {
            if let Err(err) = platform::open_url(&info.release_url) {
                if let Some(m) = self.manager.as_mut() {
                    m.toast_message = Some(format!("打开下载页失败：{err}"));
                }
            }
            return;
        }
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let total = info.asset.as_ref().map(|a| a.size).unwrap_or(0);
        let cancel = Arc::new(AtomicBool::new(false));
        self.update_installing = true;
        self.update_cancel = Some(Arc::clone(&cancel));
        self.update_state = UpdateCheckState::Installing {
            info: info.clone(),
            stage: UpdateInstallStage::Downloading {
                downloaded: 0,
                total,
            },
        };
        if let Some(m) = self.manager.as_mut() {
            m.update_state = self.update_state.clone();
        }
        let tx = self.tx.clone();
        let spawn_res = thread::Builder::new()
            .name("cliply-update-dl".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let tx_stage = tx.clone();
                let waker_stage = waker.clone();
                let result = update::download_and_prepare_update(&info, &cancel, move |stage| {
                    let _ = tx_stage.send(BgEvent::UpdateInstallProgress { stage });
                    waker_stage.wake();
                });
                let _ = tx.send(BgEvent::UpdateInstallReady { info, result });
                waker.wake();
            });
        if let Err(err) = spawn_res {
            self.update_installing = false;
            self.update_cancel = None;
            if let UpdateCheckState::Installing { info, .. } = self.update_state.clone() {
                self.update_state = UpdateCheckState::Available(info);
            }
            if let Some(m) = self.manager.as_mut() {
                m.update_state = self.update_state.clone();
                m.toast_message = Some(format!("启动更新线程失败：{err}"));
            }
        }
    }

    fn cancel_update_install(&mut self) {
        if let Some(flag) = self.update_cancel.as_ref() {
            flag.store(true, Ordering::Release);
            if let Some(m) = self.manager.as_mut() {
                m.toast_message = Some("正在取消更新下载…".to_string());
            }
        }
    }

    fn apply_prepared_update_and_quit(
        &mut self,
        app: &mut AppControl<'_>,
        info: UpdateInfo,
        prepared: PreparedUpdate,
    ) {
        self.update_state = UpdateCheckState::Installing {
            info: info.clone(),
            stage: UpdateInstallStage::Restarting,
        };
        if let Some(m) = self.manager.as_mut() {
            m.update_state = self.update_state.clone();
        }
        let prev_guard = self.instance_guard.take();
        drop(prev_guard);

        match update::apply_prepared_update_and_relaunch(prepared) {
            Ok(()) => {
                self.running.store(false, Ordering::Release);
                if let Some(mut ctrl) = self.sync.take() {
                    ctrl.stop_all();
                }
                if let Some(worker) = self.media_worker.as_ref() {
                    worker.stop();
                }
                self.tray = None;
                self.shortcuts = None;
                app.quit();
            }
            Err(err) => {
                if let Ok(AcquireOutcome::Primary(mut guard)) =
                    acquire_single_instance(self.store.data_dir(), None)
                {
                    let tx = self.tx.clone();
                    guard.start_listener(
                        move |cmd| {
                            let _ = tx.send(BgEvent::RemoteCommand(cmd));
                        },
                        app.waker(),
                    );
                    self.instance_guard = Some(guard);
                }
                self.update_installing = false;
                self.update_cancel = None;
                self.update_state = UpdateCheckState::Available(info);
                if let Some(m) = self.manager.as_mut() {
                    m.update_state = self.update_state.clone();
                    m.toast_message = Some(format!("安装更新失败：{err}"));
                }
            }
        }
    }

    fn ensure_sync_controller(&mut self) -> &mut SyncController {
        if self.sync.is_none() {
            let sync_tx = self.tx.clone();
            self.sync = Some(SyncController::new(self.store.clone(), move |ev| {
                let _ = sync_tx.send(BgEvent::Sync(ev));
            }));
        }
        self.sync
            .as_mut()
            .expect("sync controller just initialized")
    }

    fn sync_snapshot(&self) -> crate::contracts::SyncRuntimeSnapshot {
        self.sync
            .as_ref()
            .map(SyncController::snapshot)
            .unwrap_or_default()
    }

    fn reconcile_sync(&mut self, settings: &AppSettings, waker: Option<Waker>) {
        if !settings.sync.provider.is_enabled() {
            if let Some(mut ctrl) = self.sync.take() {
                ctrl.stop_all();
            }
            return;
        }
        self.ensure_sync_controller().reconcile(settings, waker);
    }

    fn ensure_media_worker(&mut self) -> Option<&MediaWorker> {
        if self.media_worker.is_none() {
            let waker = self.waker.clone()?;
            let worker = MediaWorker::start(self.store.clone(), self.tx.clone(), waker);
            worker.set_generation(self.thumbs.generation());
            self.media_worker = Some(worker);
        }
        self.media_worker.as_ref()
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

        let _ = thread::Builder::new()
            .name("cliply-poller".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut last_seen = platform::current_change_count();
                // Adaptive burst polling: stay at idle interval (0.0% CPU) when quiet, and drop
                // to 25ms for 1.5s right after any clipboard change to catch rapid scripted bursts.
                let mut burst_until: Option<Instant> = None;
                let mut had_large_in_burst = false;
                while running.load(Ordering::Relaxed) {
                    let settings = shared_settings
                        .lock()
                        .map(|s| s.clone())
                        .unwrap_or_default();
                    let idle_interval =
                        Duration::from_millis(settings.poll_interval_ms.clamp(100, 2000));
                    let epoch = store.policy_epoch();
                    let mut ignore_flag = ignore_next.load(Ordering::Acquire);
                    let prev_ignore = ignore_flag;

                    match platform::poll_pasteboard(
                        &mut last_seen,
                        &settings,
                        epoch,
                        &mut ignore_flag,
                    ) {
                        PollOutcome::Unchanged => {}
                        PollOutcome::Rejected(reason) => {
                            burst_until = Some(Instant::now() + Duration::from_millis(1500));
                            if prev_ignore && !ignore_flag {
                                ignore_next.store(false, Ordering::Release);
                                let _ = tx.send(BgEvent::MenuDirty);
                                waker.wake();
                            }
                            if reason == IngestRejectReason::TooLarge {
                                had_large_in_burst = true;
                                platform::release_memory_pressure();
                                let _ =
                                    tx.send(BgEvent::QuotaWarning(reason.message_zh().to_string()));
                                waker.wake();
                            }
                        }
                        PollOutcome::Captured(snapshot) => {
                            burst_until = Some(Instant::now() + Duration::from_millis(1500));
                            let is_large_payload = match &snapshot.payload {
                                crate::contracts::CapturePayload::Image { .. } => true,
                                crate::contracts::CapturePayload::Text { plain, rtf, html } => {
                                    plain.len()
                                        + rtf.as_ref().map_or(0, Vec::len)
                                        + html.as_ref().map_or(0, Vec::len)
                                        >= 256 * 1024
                                }
                                crate::contracts::CapturePayload::Files { .. } => false,
                            };
                            if is_large_payload {
                                had_large_in_burst = true;
                            }
                            if prev_ignore && !ignore_flag {
                                ignore_next.store(false, Ordering::Release);
                                let _ = tx.send(BgEvent::MenuDirty);
                            }
                            match store.ingest(snapshot, epoch) {
                                Ok(
                                    IngestOutcome::Inserted { id, .. }
                                    | IngestOutcome::Deduplicated { id, .. },
                                ) => {
                                    if is_large_payload {
                                        store.shrink_memory();
                                        platform::release_memory_pressure();
                                    }
                                    let _ = tx.send(BgEvent::RevisionChanged(Some(id)));
                                    waker.wake();
                                }
                                Ok(IngestOutcome::Rejected {
                                    reason: IngestRejectReason::QuotaBlockedByPinned,
                                }) => {
                                    if is_large_payload {
                                        platform::release_memory_pressure();
                                    }
                                    let _ = tx.send(BgEvent::QuotaWarning(
                                        IngestRejectReason::QuotaBlockedByPinned
                                            .message_zh()
                                            .to_string(),
                                    ));
                                    waker.wake();
                                }
                                Ok(IngestOutcome::Rejected { .. }) => {
                                    if is_large_payload {
                                        platform::release_memory_pressure();
                                    }
                                }
                                Err(err) => {
                                    if is_large_payload {
                                        platform::release_memory_pressure();
                                    }
                                    eprintln!("[cliply] ingest failed: {err}");
                                }
                            }
                        }
                    }

                    let sleep_for = match burst_until {
                        Some(deadline) if Instant::now() < deadline => {
                            Duration::from_millis(25).min(idle_interval)
                        }
                        _ => {
                            if burst_until.take().is_some() && had_large_in_burst {
                                had_large_in_burst = false;
                                store.shrink_memory();
                                platform::release_memory_pressure();
                            }
                            idle_interval
                        }
                    };
                    thread::sleep(sleep_for);
                }
            });
    }

    /// Synchronizes global shortcuts against `desired`, rolling back any rejected chord in
    /// `desired` to the previous working value so invalid shortcuts are never persisted.
    fn sync_shortcuts_for(
        &mut self,
        waker: &Waker,
        desired: &mut AppSettings,
        prev: &AppSettings,
    ) -> Option<String> {
        if self.shortcuts.is_none() {
            match GlobalShortcuts::new(APP_ID) {
                Ok(s) => {
                    s.wake_with(waker.clone());
                    self.shortcuts = Some(s);
                }
                Err(err) => {
                    eprintln!("[cliply] global shortcuts unavailable: {err}");
                    return None;
                }
            }
        }
        let shortcuts = self.shortcuts.as_ref()?;

        let mut warning: Option<String> = None;

        if self.registered_picker_chord.as_deref() != Some(desired.picker_shortcut.as_str()) {
            if let Some(new_chord) = Shortcut::parse(&desired.picker_shortcut) {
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
                    desired.picker_shortcut = prev.picker_shortcut.clone();
                    warning = Some(format!("快选快捷键 {new_chord} 已被占用，已保留原设置"));
                } else {
                    self.registered_picker_chord = Some(desired.picker_shortcut.clone());
                    self.picker_chord_id = Some(new_chord);
                }
            } else {
                desired.picker_shortcut = prev.picker_shortcut.clone();
                warning = Some("快选快捷键格式无效，已保留原设置".to_string());
            }
        }

        if self.registered_manager_chord.as_deref() != Some(desired.manager_shortcut.as_str()) {
            if let Some(new_chord) = Shortcut::parse(&desired.manager_shortcut) {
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
                    desired.manager_shortcut = prev.manager_shortcut.clone();
                    warning = Some(format!("管理面板快捷键 {new_chord} 已被占用，已保留原设置"));
                } else {
                    self.registered_manager_chord = Some(desired.manager_shortcut.clone());
                    self.manager_chord_id = Some(new_chord);
                }
            } else {
                desired.manager_shortcut = prev.manager_shortcut.clone();
                warning = Some("管理面板快捷键格式无效，已保留原设置".to_string());
            }
        }

        #[cfg(target_os = "macos")]
        {
            let desired_sticker = desired.sticker_shortcut.trim();
            if self.registered_sticker_chord.as_deref() != Some(desired_sticker) {
                if desired_sticker.is_empty() {
                    if let Some(old) = self.sticker_chord_id.take() {
                        shortcuts.unregister(old);
                    }
                    self.registered_sticker_chord = Some(String::new());
                } else if let Some(new_chord) = Shortcut::parse(desired_sticker) {
                    let prev_chord = self.sticker_chord_id.take();
                    if let Some(old) = prev_chord {
                        shortcuts.unregister(old);
                    }
                    if let Err(err) = shortcuts.register(new_chord, "Open Cliply sticker picker") {
                        eprintln!("[cliply] sticker hotkey rejected ({new_chord}): {err}");
                        if let Some(old) = prev_chord {
                            let _ = shortcuts.register(old, "Open Cliply sticker picker");
                            self.sticker_chord_id = Some(old);
                        }
                        desired.sticker_shortcut = prev.sticker_shortcut.clone();
                        warning =
                            Some(format!("表情面板快捷键 {new_chord} 已被占用，已保留原设置"));
                    } else {
                        self.registered_sticker_chord = Some(desired_sticker.to_string());
                        self.sticker_chord_id = Some(new_chord);
                    }
                } else {
                    desired.sticker_shortcut = prev.sticker_shortcut.clone();
                    warning = Some("表情面板快捷键格式无效，已保留原设置".to_string());
                }
            }

            let desired_quick = desired.quick_save_sticker_shortcut.trim();
            if self.registered_quick_save_sticker_chord.as_deref() != Some(desired_quick) {
                if desired_quick.is_empty() {
                    if let Some(old) = self.quick_save_sticker_chord_id.take() {
                        shortcuts.unregister(old);
                    }
                    self.registered_quick_save_sticker_chord = Some(String::new());
                } else if let Some(new_chord) = Shortcut::parse(desired_quick) {
                    let prev_chord = self.quick_save_sticker_chord_id.take();
                    if let Some(old) = prev_chord {
                        shortcuts.unregister(old);
                    }
                    if let Err(err) =
                        shortcuts.register(new_chord, "Save clipboard image as Cliply sticker")
                    {
                        eprintln!(
                            "[cliply] quick-save sticker hotkey rejected ({new_chord}): {err}"
                        );
                        if let Some(old) = prev_chord {
                            let _ =
                                shortcuts.register(old, "Save clipboard image as Cliply sticker");
                            self.quick_save_sticker_chord_id = Some(old);
                        }
                        desired.quick_save_sticker_shortcut =
                            prev.quick_save_sticker_shortcut.clone();
                        warning =
                            Some(format!("秒收表情快捷键 {new_chord} 已被占用，已保留原设置"));
                    } else {
                        self.registered_quick_save_sticker_chord = Some(desired_quick.to_string());
                        self.quick_save_sticker_chord_id = Some(new_chord);
                    }
                } else {
                    desired.quick_save_sticker_shortcut = prev.quick_save_sticker_shortcut.clone();
                    warning = Some("秒收表情快捷键格式无效，已保留原设置".to_string());
                }
            }
        }

        warning
    }

    fn match_hotkey(&self, chord: &Shortcut) -> Option<HotkeyKind> {
        if self.picker_chord_id.as_ref() == Some(chord) {
            return Some(HotkeyKind::Picker);
        }
        if self.manager_chord_id.as_ref() == Some(chord) {
            return Some(HotkeyKind::Manager);
        }
        if self.sticker_chord_id.as_ref() == Some(chord) {
            return Some(HotkeyKind::StickerPicker);
        }
        if self.quick_save_sticker_chord_id.as_ref() == Some(chord) {
            return Some(HotkeyKind::QuickSaveSticker);
        }
        None
    }

    fn refresh_picker(&mut self) {
        let req = {
            let Some(picker) = self.picker.as_ref() else {
                return;
            };
            QueryRequest {
                request_id: picker.last_revision.wrapping_add(1),
                text: picker.query.clone(),
                filter: picker.filter,
                offset: 0,
                limit: PICKER_PAGE_SIZE,
            }
        };
        let mut reload_preview_id = None;
        if let Ok(page) = self.store.query(&req) {
            if let Some(picker) = self.picker.as_mut() {
                picker.last_query_text = picker.query.clone();
                picker.last_filter = picker.filter;
                picker.apply_page(page.items, page.total_count, page.revision);
                if picker.show_preview {
                    let selected = picker.selected_id();
                    let cur_preview = picker.preview_detail.as_ref().map(|d| d.summary.id);
                    if selected != cur_preview {
                        picker.preview_detail = None;
                        picker.preview_bitmap = None;
                        reload_preview_id = selected;
                    }
                }
            }
        }
        if let Some(id) = reload_preview_id {
            self.load_picker_preview(id);
        }
    }

    fn load_more_picker(&mut self) {
        let req = {
            let Some(picker) = self.picker.as_ref() else {
                return;
            };
            if picker.items.len() >= picker.total_count {
                return;
            }
            QueryRequest {
                request_id: picker.last_revision.wrapping_add(1),
                text: picker.query.clone(),
                filter: picker.filter,
                offset: picker.items.len(),
                limit: PICKER_PAGE_SIZE,
            }
        };
        if let Ok(page) = self.store.query(&req) {
            if let Some(picker) = self.picker.as_mut() {
                picker.append_page(page.items, page.total_count, page.revision);
            }
        }
    }

    fn refresh_manager(&mut self) {
        let req = {
            let Some(manager) = self.manager.as_ref() else {
                return;
            };
            QueryRequest {
                request_id: manager.last_revision.wrapping_add(1),
                text: manager.query.clone(),
                filter: manager.filter,
                offset: 0,
                limit: MANAGER_PAGE_SIZE,
            }
        };
        let mut need_load_detail_id = None;
        if let Ok(page) = self.store.query(&req) {
            if let Some(manager) = self.manager.as_mut() {
                manager.apply_page(page.items, page.total_count, page.revision);
                if let Some(sel_id) = manager.selected_id {
                    let cur_detail_id = manager.detail.as_ref().map(|d| d.summary.id);
                    if cur_detail_id != Some(sel_id) {
                        need_load_detail_id = Some(sel_id);
                    }
                } else {
                    manager.detail = None;
                    manager.preview_bitmap = None;
                }
            }
        }
        if let Ok(stats) = self.store.stats() {
            if let Some(manager) = self.manager.as_mut() {
                manager.stats = stats;
            }
        }
        if let Some(id) = need_load_detail_id {
            self.load_manager_detail(id);
        }
    }

    fn load_more_manager(&mut self) {
        let req = {
            let Some(manager) = self.manager.as_ref() else {
                return;
            };
            if manager.items.len() >= manager.total_count {
                return;
            }
            QueryRequest {
                request_id: manager.last_revision.wrapping_add(1),
                text: manager.query.clone(),
                filter: manager.filter,
                offset: manager.items.len(),
                limit: MANAGER_PAGE_SIZE,
            }
        };
        if let Ok(page) = self.store.query(&req) {
            if let Some(manager) = self.manager.as_mut() {
                manager.append_page(page.items, page.total_count, page.revision);
            }
        }
    }

    fn open_picker(&mut self, app: &mut AppControl<'_>) {
        self.paste_target = platform::record_paste_target();
        self.failed_thumbs.clear();
        let settings = self.store.settings();
        let is_transparent = settings.uses_transparent_window();
        let (light, dark) = themes_for_appearance(
            settings.panel_style,
            settings.theme_mode,
            settings.opacity_factor(),
        );
        let (ox, oy) =
            platform::picker_origin(PICKER_WIDTH, PICKER_HEIGHT, self.saved_picker_origin);
        let mut state = PickerState::new();
        state.opened_origin = Some((ox, oy));
        self.picker = Some(state);
        self.refresh_picker();
        app.open_window(
            picker_window(),
            Options::new("Cliply")
                .decorations(false)
                .transparent(is_transparent)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .focused(true)
                .position(ox, oy)
                .size(PICKER_WIDTH as f32, PICKER_HEIGHT as f32)
                .themes(light, dark),
        );
        // Opening a new window from an inactive accessory app only makes it key inside
        // Cliply on macOS; it does not activate the application. Request focus explicitly so
        // global-hotkey summons receive keyboard input (arrows/Esc/typing) without a click.
        app.focus_window(picker_window());
    }

    fn close_picker(&mut self, app: Option<&mut AppControl<'_>>) {
        if let Some(picker) = self.picker.take() {
            if let (Some((ox, oy)), Some((lx, ly))) = (picker.opened_origin, picker.last_origin) {
                if (lx - ox).abs() > 2.0 || (ly - oy).abs() > 2.0 {
                    self.saved_picker_origin = Some((lx, ly));
                }
            }
        }
        if let Some(ctrl) = app {
            ctrl.close_window(picker_window());
        }
        if self.manager.is_none() {
            self.invalidate_media_state(true);
        }
    }

    fn manager_uses_transparent_window(settings: &AppSettings) -> bool {
        // On macOS and Linux, keep the manager window alpha-capable even at 100% Inkstone
        // so dragging opacity across 100% <-> <100% updates live without tearing down the window.
        // On Windows, `transparent(true)` removes system decorations, so keep solid 100% opaque.
        if cfg!(target_os = "windows") {
            settings.uses_transparent_window()
        } else {
            true
        }
    }

    fn manager_window_options(
        settings: &AppSettings,
        pos: Option<(f32, f32)>,
        size: Option<(f32, f32)>,
    ) -> Options {
        let is_transparent = Self::manager_uses_transparent_window(settings);
        let (light, dark) = themes_for_appearance(
            settings.panel_style,
            settings.theme_mode,
            settings.opacity_factor(),
        );
        let (w, h) = size.unwrap_or((MANAGER_WIDTH as f32, MANAGER_HEIGHT as f32));
        let mut opts = Options::new("Cliply")
            .integrated_title_bar(true)
            .transparent(is_transparent)
            .size(w.max(720.0), h.max(480.0))
            .min_size(720.0, 480.0)
            .focused(true)
            .themes(light, dark);
        if let Some((x, y)) = pos {
            opts = opts.position(x, y);
        }
        opts
    }

    /// Lazily opens `stickers.db` on first sticker access so users who never open stickers
    /// pay zero extra SQLite connections, directories, or page cache at startup/idle.
    fn ensure_stickers(&mut self) -> Result<StickerStore, String> {
        if let Some(ref store) = self.stickers {
            return Ok(store.clone());
        }
        let opened = StickerStore::open(self.store.data_dir())?;
        self.stickers = Some(opened.clone());
        Ok(opened)
    }

    fn open_sticker_picker(&mut self, app: &mut AppControl<'_>) {
        let Ok(stickers) = self.ensure_stickers() else {
            return;
        };
        self.sticker_esc_dismiss.store(false, Ordering::Release);
        self.paste_target = platform::record_paste_target();
        let settings = self.store.settings();
        let is_transparent = settings.uses_transparent_window();
        let (light, dark) = themes_for_appearance(
            settings.panel_style,
            settings.theme_mode,
            settings.opacity_factor(),
        );
        let (ox, oy) = platform::picker_origin(
            STICKER_PICKER_WIDTH,
            STICKER_PICKER_HEIGHT,
            self.saved_sticker_origin,
        );
        let mut state = StickerPickerState::new();
        state.opened_origin = Some((ox, oy));
        state.reload(&stickers, &mut self.thumbs);
        self.sticker_picker = Some(state);
        app.open_window(
            sticker_picker_window(),
            Options::new("Cliply — 表情包")
                .decorations(false)
                .transparent(is_transparent)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .focused(true)
                .position(ox, oy)
                .size(STICKER_PICKER_WIDTH as f32, STICKER_PICKER_HEIGHT as f32)
                .themes(light, dark),
        );
    }

    fn close_sticker_picker(&mut self, app: Option<&mut AppControl<'_>>) {
        platform::uninstall_sticker_esc_dismiss();
        self.sticker_esc_dismiss.store(false, Ordering::Release);
        if let Some(sp) = self.sticker_picker.take() {
            if let (Some((ox, oy)), Some((lx, ly))) = (sp.opened_origin, sp.last_origin) {
                if (lx - ox).abs() > 2.0 || (ly - oy).abs() > 2.0 {
                    self.saved_sticker_origin = Some((lx, ly));
                }
            }
        }
        if let Some(ctrl) = app {
            ctrl.close_window(sticker_picker_window());
        }
        if self.picker.is_none() && self.manager.is_none() {
            self.invalidate_media_state(true);
        } else {
            if let Some(s) = self.stickers.as_ref() {
                s.shrink_memory();
            }
            platform::release_memory_pressure();
        }
    }

    fn refresh_stickers_views(&mut self) {
        if self.sticker_picker.is_none() && !self.manager.as_ref().is_some_and(|m| m.sticker_loaded)
        {
            return;
        }
        let Ok(stickers) = self.ensure_stickers() else {
            return;
        };
        if let Some(sp) = self.sticker_picker.as_mut() {
            sp.reload(&stickers, &mut self.thumbs);
        }
        if let Some(m) = self.manager.as_mut() {
            if m.sticker_loaded {
                m.reload_stickers(&stickers, &mut self.thumbs);
            }
        }
    }

    fn handle_sticker_paste(&mut self, id: i64, force_copy_only: bool) -> Result<(), String> {
        let stickers = self.ensure_stickers()?;
        let item = stickers
            .get(id)?
            .ok_or_else(|| "该表情已不存在".to_string())?;
        let blob_path = stickers.blob_path(&item.blob_rel);
        let written_change_count =
            platform::write_sticker_to_pasteboard(&blob_path, item.format.is_gif())?;
        let _ = stickers.record_use(id);

        let target = self.paste_target;
        let auto_paste = self.store.settings().auto_paste && !force_copy_only;
        let trusted = platform::ax_is_trusted();

        if auto_paste && trusted && target != PasteTarget::None {
            let _ = thread::Builder::new()
                .name("cliply-sticker-paste".to_string())
                .stack_size(128 * 1024)
                .spawn(move || {
                    let _ = platform::activate_target(target);
                    let deadline = Instant::now() + Duration::from_millis(150);
                    while Instant::now() < deadline {
                        if platform::frontmost_matches(target) {
                            thread::sleep(Duration::from_millis(20));
                            if platform::frontmost_matches(target)
                                && platform::current_change_count() == written_change_count
                            {
                                let _ = platform::post_cmd_v();
                            }
                            return;
                        }
                        thread::sleep(Duration::from_millis(8));
                    }
                });
        }
        Ok(())
    }

    fn save_clipboard_image_as_sticker(&mut self, notify_os: bool) -> Result<String, String> {
        let clipboard_item = match platform::read_current_clipboard_image() {
            Ok(Some(v)) => v,
            Ok(None) => {
                let msg = "当前剪贴板中没有图片或 GIF".to_string();
                if notify_os {
                    platform::show_sticker_notification(&msg);
                }
                return Err(msg);
            }
            Err(err) => {
                if notify_os {
                    platform::show_sticker_notification(&err);
                }
                return Err(err);
            }
        };
        let stickers = match self.ensure_stickers() {
            Ok(s) => s,
            Err(err) => {
                if notify_os {
                    platform::show_sticker_notification(&err);
                }
                return Err(err);
            }
        };
        let (bytes, label) = clipboard_item;
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        // Run decoding / AVFoundation MP4-to-GIF transcoding off the CPUI main thread.
        let spawn_res = thread::Builder::new()
            .name("cliply-sticker-import".to_string())
            .spawn(move || {
                let result = stickers
                    .import_bytes(&bytes, None, label.as_deref())
                    .map(|res| {
                        if res.is_added() {
                            if res.item().format.is_gif() {
                                "已收藏 GIF 动图到表情包".to_string()
                            } else {
                                "已收藏图片到表情包".to_string()
                            }
                        } else {
                            "该图片已在表情包中".to_string()
                        }
                    });
                stickers.shrink_memory();
                platform::release_memory_pressure();
                let _ = tx.send(BgEvent::StickerImported { notify_os, result });
                if let Some(w) = waker {
                    w.wake();
                }
            });
        if let Err(err) = spawn_res {
            let msg = format!("后台导入表情失败：{err}");
            if notify_os {
                platform::show_sticker_notification(&msg);
            }
            return Err(msg);
        }
        Ok("正在收藏到表情包…".to_string())
    }

    fn save_history_image_as_sticker(&mut self, item_id: i64) -> Result<String, String> {
        let detail = self
            .store
            .detail_preview(item_id)?
            .ok_or_else(|| "该记录已不存在".to_string())?;
        let Some(ref blob_path) = detail.image_blob_path else {
            return Err("该记录不是图片或原件已清理".to_string());
        };
        let stickers = self.ensure_stickers()?;
        let res = stickers.import_file(blob_path, None, None)?;
        self.refresh_stickers_views();
        Ok(if res.is_added() {
            "已加入本地表情包".to_string()
        } else {
            "该图片已在表情包中".to_string()
        })
    }

    fn open_manager(&mut self, app: &mut AppControl<'_>) {
        self.failed_thumbs.clear();
        let settings = self.store.settings();
        let reopen_pos = self.pending_reopen_manager_pos.take();
        let reopen_size = self.pending_reopen_manager_size.take();
        let opts = Self::manager_window_options(&settings, reopen_pos, reopen_size);
        if self.manager.is_some() {
            app.open_window(manager_window(), opts);
            app.focus_window(manager_window());
            return;
        }
        let stats = self.store.stats().unwrap_or_default();
        let custom_fonts = self.store.list_custom_fonts();
        let sync_status = self.sync_snapshot();
        self.manager = Some(ManagerState::new(
            settings,
            stats,
            custom_fonts,
            sync_status,
            self.update_state.clone(),
        ));
        self.refresh_manager();
        app.open_window(manager_window(), opts);
        app.focus_window(manager_window());
    }

    fn close_manager(&mut self, app: Option<&mut AppControl<'_>>) {
        self.manager = None;
        if let Some(ctrl) = app {
            ctrl.close_window(manager_window());
        }
        if self.picker.is_none() {
            self.invalidate_media_state(true);
        }
    }

    /// Unified invalidation path for window close, clear history, and purge thumbs.
    /// Drops all cached bitmaps, previews, inflight queues, and hints OS/SQLite to reclaim pages.
    fn invalidate_media_state(&mut self, shrink_db: bool) {
        let next_gen = self.thumbs.reset_generation();
        self.inflight_thumbs.clear();
        self.failed_thumbs.clear();
        if let Some(worker) = self.media_worker.as_ref() {
            worker.set_generation(next_gen);
        }
        if let Some(p) = self.picker.as_mut() {
            p.preview_bitmap = None;
            p.preview_detail = None;
        }
        if let Some(m) = self.manager.as_mut() {
            m.preview_bitmap = None;
            m.detail = None;
        }
        if shrink_db {
            self.store.shrink_memory();
            if let Some(s) = self.stickers.as_ref() {
                s.shrink_memory();
            }
        }
        platform::release_memory_pressure();
    }

    fn schedule_thumb_decodes(&mut self, item_ids: Vec<i64>) {
        if !self.store.settings().show_image_preview {
            return;
        }
        let generation = self.thumbs.generation();
        let to_enqueue: Vec<i64> = item_ids
            .into_iter()
            .filter(|id| {
                !self.failed_thumbs.contains(id)
                    && !self.inflight_thumbs.contains(&(generation, *id))
            })
            .collect();
        if to_enqueue.is_empty() {
            return;
        }
        let Some(worker) = self.ensure_media_worker() else {
            return;
        };
        let mut accepted = Vec::new();
        for id in to_enqueue {
            if worker.enqueue_thumb(generation, id) {
                accepted.push(id);
            }
        }
        for id in accepted {
            self.inflight_thumbs.insert((generation, id));
        }
    }

    fn schedule_preview_decode(&mut self, detail: &ItemDetail, for_manager: bool) {
        let Some(ref blob_path) = detail.image_blob_path else {
            return;
        };
        let generation = self.thumbs.generation();
        let job = PreviewJob {
            generation,
            item_id: detail.summary.id,
            blob_path: blob_path.clone(),
            for_manager,
        };
        if let Some(worker) = self.ensure_media_worker() {
            worker.enqueue_preview(job);
        }
    }

    fn load_manager_detail(&mut self, item_id: i64) {
        let Ok(Some(detail)) = self.store.detail_preview(item_id) else {
            if let Some(m) = self.manager.as_mut() {
                m.preview_bitmap = None;
                m.detail = None;
            }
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
        let Ok(Some(detail)) = self.store.detail_preview(item_id) else {
            if let Some(p) = self.picker.as_mut() {
                p.preview_bitmap = None;
                p.preview_detail = None;
            }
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

    fn handle_paste(
        &mut self,
        id: i64,
        plain_only: bool,
        force_copy_only: bool,
    ) -> Result<(), String> {
        let detail = self
            .store
            .detail(id)
            .map_err(|e| format!("读取记录失败：{e}"))?
            .ok_or_else(|| "该记录已不存在".to_string())?;

        let written_change_count = platform::write_item_to_pasteboard(&detail, plain_only)?;
        let target = self.paste_target;
        let auto_paste = self.store.settings().auto_paste && !force_copy_only;
        let trusted = platform::ax_is_trusted();

        let _ = self.store.touch_item(id);

        if auto_paste && trusted && target != PasteTarget::None {
            let _ = thread::Builder::new()
                .name("cliply-paste".to_string())
                .stack_size(128 * 1024)
                .spawn(move || {
                    let _ = platform::activate_target(target);
                    let deadline = Instant::now() + Duration::from_millis(120);
                    while Instant::now() < deadline {
                        if platform::frontmost_matches(target) {
                            thread::sleep(Duration::from_millis(18));
                            // Verify both focus AND clipboard changeCount so we never paste stale external data.
                            if platform::frontmost_matches(target)
                                && platform::current_change_count() == written_change_count
                            {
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
        Ok(())
    }

    /// Local-only delete: deletes only from this machine and detaches sync mapping without
    /// propagating a remote delete to other devices.
    fn delete_item_and_refresh(&mut self, id: i64) {
        if let Ok(true) = self.store.delete(id) {
            if let Some(sync) = self.sync.as_ref() {
                sync.notify_local_only_deleted(id);
            }
        }
        self.finalize_deleted_item_ui(id);
    }

    /// Explicit "Delete Everywhere": deletes locally first; only after local delete succeeds
    /// enqueues a remote tombstone for synced devices.
    fn delete_item_everywhere_and_refresh(&mut self, id: i64) {
        match self.store.delete(id) {
            Ok(true) => {
                let notified = self
                    .sync
                    .as_ref()
                    .is_some_and(|sync| sync.notify_local_delete_everywhere(id));
                if let Some(m) = self.manager.as_mut() {
                    m.toast_message = Some(if notified {
                        "已从本机删除，并将同步从其他设备移除".to_string()
                    } else {
                        "已从本机删除（云同步未运行，未通知其他设备）".to_string()
                    });
                }
            }
            Ok(false) => {}
            Err(err) => {
                if let Some(m) = self.manager.as_mut() {
                    m.toast_message = Some(format!("删除失败：{err}"));
                }
                return;
            }
        }
        self.finalize_deleted_item_ui(id);
    }

    fn finalize_deleted_item_ui(&mut self, id: i64) {
        self.thumbs.remove_item(id);
        self.failed_thumbs.remove(&id);
        if let Some(p) = self.picker.as_mut() {
            if p.preview_detail.as_ref().map(|d| d.summary.id) == Some(id) {
                p.preview_detail = None;
                p.preview_bitmap = None;
            }
        }
        if let Some(m) = self.manager.as_mut() {
            if m.detail.as_ref().map(|d| d.summary.id) == Some(id) {
                m.detail = None;
                m.preview_bitmap = None;
            }
        }
        self.refresh_picker();
        self.refresh_manager();
    }

    fn clear_scope_and_refresh(&mut self, scope: ClearScope) -> Result<usize, String> {
        let res = self.store.clear(scope);
        self.invalidate_media_state(true);
        self.refresh_picker();
        self.refresh_manager();
        res
    }

    fn apply_settings(&mut self, next: AppSettings) -> SettingsApplyOutcome {
        self.apply_settings_inner(next, true)
    }

    fn apply_settings_inner(
        &mut self,
        mut next: AppSettings,
        show_toast: bool,
    ) -> SettingsApplyOutcome {
        let prev = self.store.settings();
        next.sanitize();
        let mut warning: Option<String> = None;

        if next.launch_at_login != prev.launch_at_login {
            if let Err(err) = platform::set_launch_at_login(next.launch_at_login) {
                eprintln!("[cliply] launch at login error: {err}");
                next.launch_at_login = prev.launch_at_login;
                warning = Some(format!("登录启动设置失败：{err}"));
            }
        }

        if let Some(waker) = self.waker.clone() {
            if let Some(hk_warn) = self.sync_shortcuts_for(&waker, &mut next, &prev) {
                warning = Some(hk_warn);
            }
        }

        let rules_changed = next.paused != prev.paused
            || next.ignored_bundle_ids != prev.ignored_bundle_ids
            || next.ignored_utis != prev.ignored_utis;
        if rules_changed {
            self.store.bump_policy_epoch();
        }

        match self.store.update_settings(next.clone()) {
            Ok(saved) => {
                let style_changed = saved.panel_style != prev.panel_style;
                let glass_changed = (saved.panel_style == PanelStyle::LiquidGlass)
                    != (prev.panel_style == PanelStyle::LiquidGlass);
                let transparency_changed = Self::manager_uses_transparent_window(&saved)
                    != Self::manager_uses_transparent_window(&prev);
                let reopen_manager = glass_changed || transparency_changed;
                let theme_changed = saved.theme_mode != prev.theme_mode;
                let opacity_changed = saved.window_opacity != prev.window_opacity;
                let appearance_changed = style_changed || theme_changed || opacity_changed;
                let font_changed = saved.custom_font != prev.custom_font;
                let tray_changed = saved.paused != prev.paused
                    || saved.skipped_update_version != prev.skipped_update_version;
                let quota_changed = saved.max_items != prev.max_items
                    || saved.retention_days != prev.retention_days
                    || saved.max_disk_mb != prev.max_disk_mb;
                let preview_disabled = prev.show_image_preview && !saved.show_image_preview;
                if let Ok(mut guard) = self.shared_settings.lock() {
                    *guard = saved.clone();
                }
                if tray_changed {
                    self.refresh_tray_menu();
                }
                if saved.sync != prev.sync {
                    self.reconcile_sync(&saved, self.waker.clone());
                }
                if preview_disabled {
                    let next_gen = self.thumbs.reset_generation();
                    self.inflight_thumbs.clear();
                    self.failed_thumbs.clear();
                    if let Some(worker) = self.media_worker.as_ref() {
                        worker.set_generation(next_gen);
                    }
                }
                let sync_snap = self.sync_snapshot();
                if let Some(m) = self.manager.as_mut() {
                    m.settings_draft = saved.clone();
                    m.sync_status = sync_snap;
                    if quota_changed {
                        m.pending_eviction_preview = self
                            .store
                            .estimate_eviction(
                                saved.max_items,
                                saved.retention_days,
                                saved.max_disk_mb,
                            )
                            .ok();
                    }
                    if let Some(warn) = warning {
                        m.toast_message = Some(warn);
                    } else if show_toast {
                        if style_changed || theme_changed {
                            m.toast_message = Some("已切换界面外观".to_string());
                        } else if font_changed {
                            m.toast_message = Some("正在应用字体…".to_string());
                        } else if !opacity_changed {
                            m.toast_message = Some("设置已保存".to_string());
                        }
                    }
                }
                SettingsApplyOutcome {
                    saved: true,
                    style_changed,
                    reopen_manager,
                    appearance_changed,
                    font_changed,
                }
            }
            Err(err) => {
                eprintln!("[cliply] save settings failed: {err}");
                if let Some(m) = self.manager.as_mut() {
                    m.settings_draft = prev;
                    m.toast_message = Some(format!("保存设置失败：{err}"));
                }
                SettingsApplyOutcome {
                    saved: false,
                    style_changed: false,
                    reopen_manager: false,
                    appearance_changed: false,
                    font_changed: false,
                }
            }
        }
    }

    fn relaunch_for_font_change(&mut self, app: &mut AppControl<'_>) {
        let Ok(exe) = std::env::current_exe() else {
            if let Some(m) = self.manager.as_mut() {
                m.toast_message = Some("字体已保存，重启后生效".to_string());
            }
            return;
        };
        let current_pid = std::process::id().to_string();
        // Release single-instance lock only right before spawning; if spawn fails, re-acquire
        // immediately without tearing down tray, shortcuts, or background workers.
        let prev_guard = self.instance_guard.take();
        drop(prev_guard);

        if std::process::Command::new(exe)
            .args(["--settings", "--wait-pid", &current_pid])
            .spawn()
            .is_ok()
        {
            self.running.store(false, Ordering::Release);
            if let Some(mut ctrl) = self.sync.take() {
                ctrl.stop_all();
            }
            if let Some(worker) = self.media_worker.as_ref() {
                worker.stop();
            }
            self.tray = None;
            self.shortcuts = None;
            app.quit();
        } else {
            if let Ok(AcquireOutcome::Primary(mut guard)) =
                acquire_single_instance(self.store.data_dir(), None)
            {
                let tx = self.tx.clone();
                guard.start_listener(
                    move |cmd| {
                        let _ = tx.send(BgEvent::RemoteCommand(cmd));
                    },
                    app.waker(),
                );
                self.instance_guard = Some(guard);
            }
            if let Some(m) = self.manager.as_mut() {
                m.toast_message = Some("字体已保存，重启后生效".to_string());
            }
        }
    }

    fn toggle_pause(&mut self) {
        let mut s = self.store.settings();
        s.paused = !s.paused;
        self.apply_settings(s);
    }
}

impl App for CliplyApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        self.waker = Some(app.waker());

        if !self.initialized {
            self.initialized = true;
            platform::set_dockless_background_mode();
            let mut s = self.store.settings();
            let prev = s.clone();
            match PlatformTray::install(app.waker(), s.paused, false) {
                Ok(tray) => self.tray = Some(tray),
                Err(err) => {
                    eprintln!("[cliply] tray unavailable: {err}");
                    #[cfg(target_os = "linux")]
                    if !self.pending_open_picker && !self.pending_open_manager {
                        self.pending_open_picker = true;
                    }
                }
            }
            let _ = self.sync_shortcuts_for(&app.waker(), &mut s, &prev);
            if let Some(guard) = self.instance_guard.as_mut() {
                let tx = self.tx.clone();
                guard.start_listener(
                    move |cmd| {
                        let _ = tx.send(BgEvent::RemoteCommand(cmd));
                    },
                    app.waker(),
                );
            }
            self.start_poller(app.waker());
            if s.sync.provider.is_enabled() {
                self.reconcile_sync(&s, Some(app.waker()));
            }
            if update::should_auto_check(s.auto_check_updates, s.last_update_check_ms, now_ms()) {
                self.trigger_update_check(false, Duration::from_secs(4));
            }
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
                    TrayEvent::OpenUpdate => {
                        self.pending_open_manager = true;
                        self.pending_open_manager_tab = Some(ManagerTab::Settings);
                    }
                    TrayEvent::TogglePause => self.toggle_pause(),
                    TrayEvent::IgnoreNextCopy => {
                        let next = !self.ignore_next_once.load(Ordering::Acquire);
                        self.ignore_next_once.store(next, Ordering::Release);
                        self.refresh_tray_menu();
                    }
                    TrayEvent::ClearAllUnpinned => {
                        let res = self.clear_scope_and_refresh(ClearScope::AllUnpinned);
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some(match res {
                                Ok(0) => "没有可清理的非收藏记录".to_string(),
                                Ok(n) => format!("已清理 {n} 条非收藏记录（已保留收藏）"),
                                Err(err) => err,
                            });
                        }
                    }
                    TrayEvent::Quit => {
                        if let Some(flag) = self.update_cancel.as_ref() {
                            flag.store(true, Ordering::Release);
                        }
                        self.running.store(false, Ordering::Release);
                        if let Some(mut ctrl) = self.sync.take() {
                            ctrl.stop_all();
                        }
                        if let Some(worker) = self.media_worker.as_ref() {
                            worker.stop();
                        }
                        app.quit();
                        return;
                    }
                }
            }
        }

        // 2. Drain global hotkey events
        let mut hk_picker = false;
        let mut hk_manager = false;
        let mut hk_stickers = false;
        let mut hk_quick_save = false;
        if let Some(shortcuts) = self.shortcuts.as_ref() {
            for ev in shortcuts.events() {
                if let HotkeyEvent::Pressed(chord) = ev {
                    match self.match_hotkey(&chord) {
                        Some(HotkeyKind::Picker) => hk_picker = true,
                        Some(HotkeyKind::Manager) => hk_manager = true,
                        Some(HotkeyKind::StickerPicker) => hk_stickers = true,
                        Some(HotkeyKind::QuickSaveSticker) => hk_quick_save = true,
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
        if hk_stickers {
            if self.sticker_picker.is_some() {
                self.close_sticker_picker(Some(app));
            } else {
                self.open_sticker_picker(app);
            }
        }
        if hk_quick_save {
            let _ = self.save_clipboard_image_as_sticker(true);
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
                BgEvent::RevisionChanged(captured_id) => {
                    need_refresh = true;
                    self.quota_warning = None;
                    if let (Some(id), Some(sync)) = (captured_id, self.sync.as_ref()) {
                        sync.notify_local_item_captured(id);
                    }
                }
                BgEvent::QuotaWarning(msg) => {
                    self.quota_warning = Some(msg);
                }
                BgEvent::ThumbFinished {
                    generation,
                    item_id,
                    max_px,
                    bitmap,
                } => {
                    self.inflight_thumbs.remove(&(generation, item_id));
                    if generation == self.thumbs.generation() {
                        match bitmap {
                            Some(bmp) => {
                                self.failed_thumbs.remove(&item_id);
                                self.thumbs
                                    .insert_if_current(generation, (item_id, max_px), bmp);
                            }
                            None => {
                                self.failed_thumbs.insert(item_id);
                            }
                        }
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
                    self.refresh_tray_menu();
                }
                BgEvent::RemoteCommand(cmd) => match cmd {
                    InstanceCommand::OpenPicker => self.pending_open_picker = true,
                    InstanceCommand::OpenStickers => self.pending_open_stickers = true,
                    InstanceCommand::ReloadStickers => self.refresh_stickers_views(),
                    InstanceCommand::OpenManager => self.pending_open_manager = true,
                    InstanceCommand::OpenSettings => {
                        self.pending_open_manager = true;
                        self.pending_open_manager_tab = Some(ManagerTab::Settings);
                    }
                },
                BgEvent::Sync(sync_ev) => {
                    let local_mutated = self
                        .sync
                        .as_mut()
                        .is_some_and(|ctrl| ctrl.apply_event(&sync_ev));
                    let current_settings = self.store.settings();
                    if matches!(
                        sync_ev,
                        SyncControllerEvent::AuthFinished { result: Ok(()), .. }
                    ) {
                        self.reconcile_sync(&current_settings, self.waker.clone());
                    }
                    let sync_snap = self.sync_snapshot();
                    if let Some(m) = self.manager.as_mut() {
                        m.sync_status = sync_snap;
                        match &sync_ev {
                            SyncControllerEvent::AuthFinished { result: Ok(()), .. } => {
                                m.toast_message = Some("已连接 Google Drive".to_string());
                            }
                            SyncControllerEvent::AuthFinished { result: Err(e), .. } => {
                                m.toast_message = Some(e.clone());
                            }
                            SyncControllerEvent::CloudCleared { result: Ok(n), .. } => {
                                m.sync_toast = Some(SyncNotice {
                                    tone: SyncNoticeTone::Success,
                                    message: format!("已清除云端 {n} 个同步分片（保留本机记录）"),
                                });
                            }
                            SyncControllerEvent::CloudCleared { result: Err(e), .. } => {
                                m.sync_toast = Some(SyncNotice {
                                    tone: SyncNoticeTone::Error,
                                    message: e.clone(),
                                });
                            }
                            SyncControllerEvent::StatusUpdated {
                                notice: Some(notice),
                                ..
                            } => {
                                m.sync_toast = Some(notice.clone());
                            }
                            SyncControllerEvent::StatusUpdated { notice: None, .. } => {}
                        }
                    }
                    if local_mutated {
                        need_refresh = true;
                    }
                }
                BgEvent::UpdateChecked {
                    manual,
                    checked_at_ms,
                    result,
                } => {
                    self.update_checking = false;
                    match result {
                        Ok(Some(info)) => {
                            let mut saved = self.store.settings();
                            saved.last_update_check_ms = Some(checked_at_ms);
                            if manual
                                && saved.skipped_update_version.as_deref()
                                    == Some(info.version.as_str())
                            {
                                saved.skipped_update_version = None;
                            }
                            if let Ok(updated) = self.store.update_settings(saved) {
                                if let Ok(mut guard) = self.shared_settings.lock() {
                                    *guard = updated.clone();
                                }
                                if let Some(m) = self.manager.as_mut() {
                                    m.settings_draft = updated;
                                }
                            }
                            let ver = info.version.clone();
                            self.update_state = UpdateCheckState::Available(info);
                            if let Some(m) = self.manager.as_mut() {
                                m.update_state = self.update_state.clone();
                                if manual {
                                    m.toast_message = Some(format!("发现新版本 v{ver}"));
                                }
                            }
                            self.refresh_tray_menu();
                        }
                        Ok(None) => {
                            let mut saved = self.store.settings();
                            saved.last_update_check_ms = Some(checked_at_ms);
                            if let Ok(updated) = self.store.update_settings(saved) {
                                if let Ok(mut guard) = self.shared_settings.lock() {
                                    *guard = updated.clone();
                                }
                                if let Some(m) = self.manager.as_mut() {
                                    m.settings_draft = updated;
                                }
                            }
                            self.update_state = UpdateCheckState::UpToDate { checked_at_ms };
                            if let Some(m) = self.manager.as_mut() {
                                m.update_state = self.update_state.clone();
                                if manual {
                                    m.toast_message =
                                        Some(format!("当前已是最新版本（v{CURRENT_VERSION}）"));
                                }
                            }
                            self.refresh_tray_menu();
                        }
                        Err(err) => {
                            if manual {
                                self.update_state = UpdateCheckState::Failed(err.clone());
                                if let Some(m) = self.manager.as_mut() {
                                    m.update_state = self.update_state.clone();
                                    m.toast_message = Some(format!("检查更新失败：{err}"));
                                }
                            } else {
                                // Persist attempt timestamp so failed automatic checks still honor the 24h throttle.
                                let mut saved = self.store.settings();
                                saved.last_update_check_ms = Some(checked_at_ms);
                                if let Ok(updated) = self.store.update_settings(saved) {
                                    if let Ok(mut guard) = self.shared_settings.lock() {
                                        *guard = updated.clone();
                                    }
                                    if let Some(m) = self.manager.as_mut() {
                                        m.settings_draft = updated;
                                    }
                                }
                            }
                        }
                    }
                }
                BgEvent::UpdateInstallProgress { stage } => {
                    if let UpdateCheckState::Installing { info, .. } = &self.update_state {
                        self.update_state = UpdateCheckState::Installing {
                            info: info.clone(),
                            stage,
                        };
                        if let Some(m) = self.manager.as_mut() {
                            m.update_state = self.update_state.clone();
                        }
                    }
                }
                BgEvent::UpdateInstallReady { info, result } => {
                    self.update_installing = false;
                    self.update_cancel = None;
                    match result {
                        Ok(prepared) => {
                            self.pending_apply_update = Some((info, prepared));
                        }
                        Err(UpdateInstallError::Cancelled) => {
                            self.update_state = UpdateCheckState::Available(info);
                            if let Some(m) = self.manager.as_mut() {
                                m.update_state = self.update_state.clone();
                                m.toast_message = Some("已取消更新下载".to_string());
                            }
                        }
                        Err(UpdateInstallError::Message(err)) => {
                            self.update_state = UpdateCheckState::Available(info);
                            if let Some(m) = self.manager.as_mut() {
                                m.update_state = self.update_state.clone();
                                m.toast_message = Some(format!("应用内更新失败：{err}"));
                            }
                        }
                    }
                }
                BgEvent::StickerImported { notify_os, result } => {
                    self.refresh_stickers_views();
                    let msg = match result {
                        Ok(m) | Err(m) => m,
                    };
                    if notify_os {
                        platform::show_sticker_notification(&msg);
                    }
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some(msg);
                    }
                }
            }
        }

        if need_refresh {
            self.refresh_picker();
            self.refresh_manager();
        }

        if let Some((info, prepared)) = self.pending_apply_update.take() {
            self.apply_prepared_update_and_quit(app, info, prepared);
            return;
        }

        if self.pending_relaunch_to_settings {
            self.pending_relaunch_to_settings = false;
            self.relaunch_for_font_change(app);
            return;
        }

        if self.pending_reopen_manager_tab.is_some() {
            if self.manager.is_some() {
                // Phase 1: close old window first (`cpui` applies `open` before `close` in one turn).
                self.close_manager(Some(app));
                app.waker().wake();
            } else if let Some(tab) = self.pending_reopen_manager_tab.take() {
                // Phase 2: open fresh window with updated `transparent`, `themes`, and `NSAppearance`.
                let toast = self.pending_reopen_manager_toast.take();
                self.open_manager(app);
                if let Some(m) = self.manager.as_mut() {
                    m.tab = tab;
                    if let Some(msg) = toast {
                        m.toast_message = Some(msg);
                    }
                }
            }
        }

        if self.pending_open_manager {
            self.pending_open_manager = false;
            let desired_tab = self.pending_open_manager_tab.take();
            self.open_manager(app);
            if let (Some(tab), Some(m)) = (desired_tab, self.manager.as_mut()) {
                m.onboarding_mode = false;
                m.tab = tab;
            }
        }
        if self.sticker_esc_dismiss.swap(false, Ordering::AcqRel) && self.sticker_picker.is_some() {
            let target = self.paste_target;
            self.close_sticker_picker(Some(app));
            if target != PasteTarget::None {
                let _ = platform::activate_target(target);
            }
        }

        if self.pending_open_picker {
            self.pending_open_picker = false;
            self.open_picker(app);
        }
        if self.pending_open_stickers {
            self.pending_open_stickers = false;
            self.open_sticker_picker(app);
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        let win = ui.window();

        if win == sticker_picker_window() {
            let settings = self.store.settings();
            let Ok(stickers) = self.ensure_stickers() else {
                self.close_sticker_picker(None);
                ui.close_window();
                return;
            };
            let action = match self.sticker_picker.as_mut() {
                Some(sp) => sp.ui(
                    ui,
                    &stickers,
                    &mut self.thumbs,
                    settings.panel_style,
                    settings.theme_mode,
                    settings.window_opacity,
                    settings.auto_paste,
                    &self.sticker_esc_dismiss,
                    self.waker.as_ref(),
                ),
                None => {
                    ui.close_window();
                    return;
                }
            };
            match action {
                StickerPickerAction::None => {}
                StickerPickerAction::Paste {
                    id,
                    force_copy_only,
                } => match self.handle_sticker_paste(id, force_copy_only) {
                    Ok(()) => {
                        self.close_sticker_picker(None);
                        ui.close_window();
                    }
                    Err(err) => {
                        if let Some(sp) = self.sticker_picker.as_mut() {
                            sp.status_hint = Some(err);
                        }
                    }
                },
                StickerPickerAction::OpenStickerManager => {
                    self.close_sticker_picker(None);
                    ui.close_window();
                    self.pending_open_manager = true;
                    self.pending_open_manager_tab = Some(ManagerTab::Stickers);
                    if let Some(w) = self.waker.as_ref() {
                        w.wake();
                    }
                }
                StickerPickerAction::Close => {
                    let target = self.paste_target;
                    self.close_sticker_picker(None);
                    ui.close_window();
                    if target != PasteTarget::None {
                        let _ = platform::activate_target(target);
                    }
                }
            }
            return;
        }

        if win == picker_window() {
            let settings = self.store.settings();
            let paused = settings.paused;
            let auto_paste = settings.auto_paste;
            let prefer_plain = settings.prefer_plain_text;
            let show_image_preview = settings.show_image_preview;
            let panel_style = settings.panel_style;
            let theme_mode = settings.theme_mode;
            let window_opacity = settings.window_opacity;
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
                        show_image_preview,
                        ax_trusted,
                        panel_style,
                        theme_mode,
                        window_opacity,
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
                PickerAction::LoadMore => self.load_more_picker(),
                PickerAction::Paste {
                    id,
                    plain_only,
                    force_copy_only,
                } => match self.handle_paste(id, plain_only, force_copy_only) {
                    Ok(()) => {
                        self.close_picker(None);
                        ui.close_window();
                    }
                    Err(err) => {
                        if let Some(p) = self.picker.as_mut() {
                            p.status_hint = Some(err);
                        }
                    }
                },
                PickerAction::ToggleAutoPaste => {
                    let mut next = self.store.settings();
                    next.auto_paste = !next.auto_paste;
                    let enabled = next.auto_paste;
                    self.apply_settings(next);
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
                    if let Some(p) = self.picker.as_mut() {
                        p.status_hint = Some(if plain {
                            "已切换：默认纯文本".to_string()
                        } else {
                            "已切换：保留原格式".to_string()
                        });
                    }
                }
                PickerAction::ToggleImagePreview => {
                    let mut next = self.store.settings();
                    next.show_image_preview = !next.show_image_preview;
                    let enabled = next.show_image_preview;
                    self.apply_settings(next);
                    if let Some(p) = self.picker.as_mut() {
                        p.status_hint = Some(if enabled {
                            "已开启：列表图片预览".to_string()
                        } else {
                            "已关闭：列表图片预览".to_string()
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
                    if let Ok(pinned) = self.store.toggle_pin(id) {
                        if let Some(sync) = self.sync.as_ref() {
                            sync.notify_local_pin_changed(id, pinned);
                        }
                    }
                    self.refresh_picker();
                    self.refresh_manager();
                }
                PickerAction::SaveAsSticker { id } => {
                    match self.save_history_image_as_sticker(id) {
                        Ok(msg) => {
                            if let Some(p) = self.picker.as_mut() {
                                p.status_hint = Some(msg);
                            }
                        }
                        Err(err) => {
                            if let Some(p) = self.picker.as_mut() {
                                p.status_hint = Some(err);
                            }
                        }
                    }
                }
                PickerAction::Delete { id } => self.delete_item_and_refresh(id),
                PickerAction::ClearUnpinned => {
                    let res = self.clear_scope_and_refresh(ClearScope::AllUnpinned);
                    if let Some(p) = self.picker.as_mut() {
                        p.status_hint = Some(match res {
                            Ok(0) => "没有可清空的非收藏记录".to_string(),
                            Ok(n) => format!("已清空 {n} 条（已保留收藏）"),
                            Err(err) => err,
                        });
                    }
                }
                PickerAction::OpenSettings => {
                    self.pending_open_manager = true;
                    self.pending_open_manager_tab = Some(ManagerTab::Settings);
                    self.close_picker(None);
                    ui.close_window();
                }
                PickerAction::RequestPreview { id } => self.load_picker_preview(id),
                PickerAction::RequestThumbs(ids) => self.schedule_thumb_decodes(ids),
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
            if self
                .manager
                .as_ref()
                .is_some_and(|m| m.tab == ManagerTab::Stickers)
            {
                let _ = self.ensure_stickers();
            }
            let stickers_ref = self.stickers.as_ref();
            let action = match self.manager.as_mut() {
                Some(manager) => manager.ui(
                    ui,
                    &mut self.thumbs,
                    stickers_ref,
                    ax_trusted,
                    quota_warn.as_deref(),
                ),
                None => {
                    ui.close_window();
                    return;
                }
            };

            match action {
                ManagerAction::None => {}
                ManagerAction::QueryChanged => self.refresh_manager(),
                ManagerAction::LoadMore => self.load_more_manager(),
                ManagerAction::SelectItem { id } => self.load_manager_detail(id),
                ManagerAction::Copy { id, plain_only } => match self.store.detail(id) {
                    Ok(Some(detail)) => {
                        match platform::write_item_to_pasteboard(&detail, plain_only) {
                            Ok(_) => {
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
                            Err(err) => {
                                if let Some(m) = self.manager.as_mut() {
                                    m.toast_message = Some(err);
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some("该记录已不存在".to_string());
                        }
                    }
                    Err(err) => {
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some(format!("读取记录失败：{err}"));
                        }
                    }
                },
                ManagerAction::TogglePin { id } => {
                    if let Ok(pinned) = self.store.toggle_pin(id) {
                        if let Some(sync) = self.sync.as_ref() {
                            sync.notify_local_pin_changed(id, pinned);
                        }
                    }
                    self.refresh_manager();
                    self.refresh_picker();
                    self.load_manager_detail(id);
                }
                ManagerAction::Delete { id } => self.delete_item_and_refresh(id),
                ManagerAction::DeleteEverywhere { id } => {
                    self.delete_item_everywhere_and_refresh(id);
                }
                ManagerAction::SaveImage { id } => {
                    if let Ok(Some(detail)) = self.store.detail_preview(id) {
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
                ManagerAction::SaveHistoryImageAsSticker { id } => {
                    let msg = match self.save_history_image_as_sticker(id) {
                        Ok(m) | Err(m) => m,
                    };
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some(msg);
                    }
                }
                ManagerAction::ImportStickerFromClipboard => {
                    let msg = match self.save_clipboard_image_as_sticker(false) {
                        Ok(m) | Err(m) => m,
                    };
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some(msg);
                    }
                }
                ManagerAction::CopySticker { id } => {
                    let msg = match self.ensure_stickers().and_then(|s| {
                        let item = s.get(id)?;
                        Ok((s, item))
                    }) {
                        Ok((stickers, Some(item))) => {
                            let blob_path = stickers.blob_path(&item.blob_rel);
                            match platform::write_sticker_to_pasteboard(
                                &blob_path,
                                item.format.is_gif(),
                            ) {
                                Ok(_) => {
                                    let _ = stickers.record_use(id);
                                    Some("已复制表情到剪贴板".to_string())
                                }
                                Err(e) => Some(e),
                            }
                        }
                        Ok((_, None)) => None,
                        Err(e) => Some(e),
                    };
                    if let (Some(msg), Some(m)) = (msg, self.manager.as_mut()) {
                        m.toast_message = Some(msg);
                    }
                }
                ManagerAction::OpenStickerPicker => {
                    self.pending_open_stickers = true;
                    if let Some(w) = self.waker.as_ref() {
                        w.wake();
                    }
                }
                ManagerAction::RevealFile { path } => {
                    let _ = platform::reveal_in_finder(Path::new(&path));
                }
                ManagerAction::ClearScope { scope } => {
                    let res = self.clear_scope_and_refresh(scope);
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some(match res {
                            Ok(0) => format!("{}内没有可清理的非收藏记录", scope.label_zh()),
                            Ok(n) => {
                                format!("已清理 {n} 条（{}，已保留收藏）", scope.label_zh())
                            }
                            Err(err) => err,
                        });
                    }
                }
                ManagerAction::PurgeThumbs => match self.store.purge_thumbs() {
                    Ok(bytes) => {
                        self.invalidate_media_state(false);
                        self.refresh_picker();
                        self.refresh_manager();
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message =
                                Some(format!("已清理缩略图缓存（{} KB）", bytes / 1024));
                        }
                    }
                    Err(err) => {
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some(format!("清理缩略图缓存失败：{err}"));
                        }
                    }
                },
                ManagerAction::OpenDataDir => {
                    let _ = platform::open_path(self.store.data_dir());
                }
                ManagerAction::PreviewExchangeImport(path) => {
                    match self.store.preview_exchange_import(&path) {
                        Ok(preview) => {
                            if let Some(m) = self.manager.as_mut() {
                                m.pending_import_preview = Some(preview);
                            }
                        }
                        Err(err) => {
                            if let Some(m) = self.manager.as_mut() {
                                m.pending_import_preview = None;
                                m.toast_message = Some(err);
                            }
                        }
                    }
                }
                ManagerAction::ConfirmExchangeImport(path) => {
                    match self.store.import_exchange_json(&path) {
                        Ok(report) => {
                            if let Some(m) = self.manager.as_mut() {
                                m.pending_import_preview = None;
                                m.toast_message = Some(format!(
                                    "导入完成：新增 {} 条，重复 {} 条，跳过 {} 条",
                                    report.imported, report.duplicates, report.skipped
                                ));
                            }
                            self.refresh_manager();
                            self.refresh_picker();
                        }
                        Err(err) => {
                            if let Some(m) = self.manager.as_mut() {
                                m.toast_message = Some(err);
                            }
                        }
                    }
                }
                ManagerAction::ExportExchange {
                    path,
                    include_images,
                } => match self.store.export_exchange_json(&path, include_images) {
                    Ok(report) => {
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some(if report.skipped_images > 0 {
                                format!(
                                    "已导出 {} 条记录（跳过 {} 张图片）",
                                    report.exported, report.skipped_images
                                )
                            } else {
                                format!("已导出 {} 条记录", report.exported)
                            });
                        }
                    }
                    Err(err) => {
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some(err);
                        }
                    }
                },
                ManagerAction::SaveExchangeTemplate(path) => {
                    let msg = match ClipboardStore::write_exchange_template(&path) {
                        Ok(()) => "已保存通用导入模板".to_string(),
                        Err(err) => err,
                    };
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some(msg);
                    }
                }
                ManagerAction::CompleteOnboarding => {
                    let mut next = self.store.settings();
                    next.onboarding_completed = true;
                    let _ = self.apply_settings_inner(next, false);
                    if let Some(m) = self.manager.as_mut() {
                        m.onboarding_mode = false;
                        m.pending_import_preview = None;
                        m.tab = ManagerTab::History;
                    }
                    self.refresh_manager();
                }
                ManagerAction::UpdateSettings(next) => {
                    let outcome = self.apply_settings(*next);
                    if outcome.font_changed {
                        self.pending_relaunch_to_settings = true;
                        if let Some(w) = self.waker.as_ref() {
                            w.wake();
                        }
                    } else if outcome.reopen_manager {
                        // Sync CPUI's shared Runner themes BEFORE closing so the newly opened
                        // window inherits the updated Theme (CPUI ignores `Options::themes` on
                        // secondary windows opened via `AppControl::open_window`).
                        let saved = self.store.settings();
                        let (light, dark) = themes_for_appearance(
                            saved.panel_style,
                            saved.theme_mode,
                            saved.opacity_factor(),
                        );
                        ui.set_themes(light, dark);
                        if let Some(tab) = self.manager.as_ref().map(|m| m.tab) {
                            self.pending_reopen_manager_tab = Some(tab);
                            self.pending_reopen_manager_pos = ui.window_position();
                            self.pending_reopen_manager_size = Some(ui.window_size());
                            self.pending_reopen_manager_toast =
                                outcome.style_changed.then(|| "已切换界面外观".to_string());
                        }
                        self.close_manager(None);
                        ui.close_window();
                        if let Some(w) = self.waker.as_ref() {
                            w.wake();
                        }
                    } else if outcome.appearance_changed {
                        let saved = self.store.settings();
                        let (light, dark) = themes_for_appearance(
                            saved.panel_style,
                            saved.theme_mode,
                            saved.opacity_factor(),
                        );
                        ui.set_themes(light, dark);
                        if let Ok(handle) = ui.window_handle() {
                            platform::set_window_appearance(
                                handle.as_raw(),
                                saved.effective_theme_mode(),
                            );
                            platform::set_window_opacity(
                                handle.as_raw(),
                                saved.panel_style == PanelStyle::LiquidGlass,
                                saved.opacity_factor(),
                            );
                        }
                    }
                }
                ManagerAction::PreviewOpacity(opacity) => {
                    let saved = self.store.settings();
                    if Self::manager_uses_transparent_window(&saved) {
                        let factor =
                            f32::from(opacity.clamp(MIN_WINDOW_OPACITY, MAX_WINDOW_OPACITY))
                                / 100.0;
                        let (light, dark) =
                            themes_for_appearance(saved.panel_style, saved.theme_mode, factor);
                        ui.set_themes(light, dark);
                        if let Ok(handle) = ui.window_handle() {
                            platform::set_window_opacity(
                                handle.as_raw(),
                                saved.panel_style == PanelStyle::LiquidGlass,
                                factor,
                            );
                        }
                    }
                }
                ManagerAction::ToggleSidebar => {
                    if let Some(collapsed) = self
                        .manager
                        .as_ref()
                        .map(|m| m.settings_draft.sidebar_collapsed)
                    {
                        let mut next = self.store.settings();
                        next.sidebar_collapsed = collapsed;
                        let _ = self.apply_settings_inner(next, false);
                    }
                }
                ManagerAction::ImportFont(path) => match self.store.import_custom_font(&path) {
                    Ok(entry) => {
                        let mut next = self.store.settings();
                        next.custom_font = Some(entry.file_name);
                        if let Some(m) = self.manager.as_mut() {
                            m.custom_fonts = self.store.list_custom_fonts();
                        }
                        let outcome = self.apply_settings(next);
                        if outcome.saved {
                            // Always hot-relaunch on successful save (including overwriting a
                            // same-named font file) so `FontSet` reloads updated bytes cleanly.
                            self.pending_relaunch_to_settings = true;
                            if let Some(w) = self.waker.as_ref() {
                                w.wake();
                            }
                        }
                    }
                    Err(err) => {
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some(err);
                        }
                    }
                },
                ManagerAction::DeleteFont(file_name) => {
                    match self.store.delete_custom_font(&file_name) {
                        Ok(()) => {
                            let mut next = self.store.settings();
                            let was_active =
                                next.custom_font.as_deref() == Some(file_name.as_str());
                            if was_active {
                                next.custom_font = None;
                            }
                            if let Some(m) = self.manager.as_mut() {
                                m.custom_fonts = self.store.list_custom_fonts();
                            }
                            if was_active {
                                let outcome = self.apply_settings(next);
                                if outcome.font_changed {
                                    self.pending_relaunch_to_settings = true;
                                    if let Some(w) = self.waker.as_ref() {
                                        w.wake();
                                    }
                                }
                            } else if let Some(m) = self.manager.as_mut() {
                                m.toast_message = Some("已删除字体".to_string());
                            }
                        }
                        Err(err) => {
                            if let Some(m) = self.manager.as_mut() {
                                m.toast_message = Some(err);
                            }
                        }
                    }
                }
                ManagerAction::RequestAccessibility => {
                    let _ = platform::ax_request_trust();
                }
                ManagerAction::OpenAccessibilitySettings => {
                    platform::open_accessibility_settings();
                }
                ManagerAction::TogglePause => self.toggle_pause(),
                ManagerAction::RequestThumbs(ids) => self.schedule_thumb_decodes(ids),
                ManagerAction::SyncConnectGoogle => {
                    let s = self.store.settings();
                    if let Some(waker) = self.waker.clone() {
                        let res = self
                            .ensure_sync_controller()
                            .start_google_connect(s.sync.google_client_id.as_deref(), waker);
                        let sync_snap = self.sync_snapshot();
                        if let Some(m) = self.manager.as_mut() {
                            m.sync_status = sync_snap;
                            m.toast_message = Some(match res {
                                Ok(()) => "请在浏览器中完成 Google 授权".to_string(),
                                Err(err) => err,
                            });
                        }
                    }
                }
                ManagerAction::SyncDisconnectGoogle => {
                    let res = self.ensure_sync_controller().disconnect_google();
                    let sync_snap = self.sync_snapshot();
                    if let Some(m) = self.manager.as_mut() {
                        m.sync_status = sync_snap;
                        m.sync_pwd_editing = false;
                        m.sync_pwd_input_1.clear();
                        m.sync_pwd_input_2.clear();
                        m.toast_message = Some(match res {
                            Ok(()) => "已退出 Google Drive（保留本机记录）".to_string(),
                            Err(err) => err,
                        });
                    }
                }
                ManagerAction::SyncNow => {
                    let s = self.store.settings();
                    if !s.sync.has_any_scope() {
                        if let Some(m) = self.manager.as_mut() {
                            m.sync_toast = Some(SyncNotice {
                                tone: SyncNoticeTone::Info,
                                message: "请至少开启一项同步范围".to_string(),
                            });
                        }
                    } else if s.sync.paused {
                        if let Some(m) = self.manager.as_mut() {
                            m.sync_toast = Some(SyncNotice {
                                tone: SyncNoticeTone::Info,
                                message: "云同步已暂停，请先取消暂停".to_string(),
                            });
                        }
                    } else if self
                        .sync
                        .as_ref()
                        .is_some_and(|sync| sync.trigger_sync_now())
                    {
                        if let Some(m) = self.manager.as_mut() {
                            m.sync_toast = Some(SyncNotice {
                                tone: SyncNoticeTone::Info,
                                message: "正在同步…".to_string(),
                            });
                        }
                    } else if let Some(m) = self.manager.as_mut() {
                        m.sync_toast = Some(SyncNotice {
                            tone: SyncNoticeTone::Error,
                            message: "同步服务尚未就绪".to_string(),
                        });
                    }
                }
                ManagerAction::SyncEnablePassword(passphrase) => {
                    let mut next = self.store.settings();
                    let provider = next.sync.provider;
                    let res = self
                        .ensure_sync_controller()
                        .set_sync_password(provider, &passphrase);
                    match res {
                        Ok(()) => {
                            next.sync.password_protected = true;
                            let _ = self.apply_settings(next.clone());
                            self.reconcile_sync(&next, self.waker.clone());
                            let sync_snap = self.sync_snapshot();
                            if let Some(m) = self.manager.as_mut() {
                                m.sync_status = sync_snap;
                                m.sync_pwd_editing = false;
                                m.sync_pwd_input_1.clear();
                                m.sync_pwd_input_2.clear();
                                m.toast_message = Some("已启用同步密码保护".to_string());
                            }
                        }
                        Err(err) => {
                            let sync_snap = self.sync_snapshot();
                            if let Some(m) = self.manager.as_mut() {
                                m.sync_status = sync_snap;
                                m.toast_message = Some(err);
                            }
                        }
                    }
                }
                ManagerAction::SyncDisablePassword => {
                    let mut next = self.store.settings();
                    let provider = next.sync.provider;
                    let res = self.ensure_sync_controller().clear_sync_password(provider);
                    match res {
                        Ok(()) => {
                            next.sync.password_protected = false;
                            let _ = self.apply_settings(next.clone());
                            self.reconcile_sync(&next, self.waker.clone());
                            let sync_snap = self.sync_snapshot();
                            if let Some(m) = self.manager.as_mut() {
                                m.sync_status = sync_snap;
                                m.toast_message = Some("已关闭同步密码保护".to_string());
                            }
                        }
                        Err(err) => {
                            if let Some(m) = self.manager.as_mut() {
                                m.toast_message = Some(err);
                            }
                        }
                    }
                }
                ManagerAction::SyncClearCloud => {
                    if let Some(sync) = self.sync.as_ref() {
                        sync.trigger_clear_cloud();
                    }
                    if let Some(m) = self.manager.as_mut() {
                        m.toast_message = Some("正在清除云端数据…".to_string());
                    }
                }
                ManagerAction::CheckUpdates => {
                    self.trigger_update_check(true, Duration::ZERO);
                }
                ManagerAction::StartUpdateInstall => {
                    self.trigger_update_install();
                }
                ManagerAction::CancelUpdateInstall => {
                    self.cancel_update_install();
                }
                ManagerAction::OpenUpdateRelease(url) => {
                    if let Err(err) = platform::open_url(&url) {
                        if let Some(m) = self.manager.as_mut() {
                            m.toast_message = Some(format!("打开下载页失败：{err}"));
                        }
                    }
                }
                ManagerAction::SkipUpdateVersion(ver) => {
                    let mut next = self.store.settings();
                    next.skipped_update_version = Some(ver.clone());
                    if let Ok(saved) = self.store.update_settings(next) {
                        if let Ok(mut guard) = self.shared_settings.lock() {
                            *guard = saved.clone();
                        }
                        if let Some(m) = self.manager.as_mut() {
                            m.settings_draft = saved;
                            m.toast_message = Some(format!("已跳过 v{ver} 更新提醒"));
                        }
                        self.refresh_tray_menu();
                    }
                }
            }
        }
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if window == picker_window() {
            self.close_picker(None);
        } else if window == sticker_picker_window() {
            self.close_sticker_picker(None);
        } else if window == manager_window() {
            self.close_manager(None);
        }
        true
    }
}

pub fn run_app() -> Result<(), cpui::Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = crate::sticker_cli::try_handle_cli(&args) {
        std::process::exit(code);
    }

    let mut i = 0;
    while i < args.len() {
        if args[i] == "--wait-pid" {
            if let Some(pid) = args.get(i + 1).and_then(|s| s.parse::<u32>().ok()) {
                platform::wait_for_process_exit(pid, 2500);
            }
            i += 2;
            continue;
        }
        i += 1;
    }

    let mut forward_cmd: Option<InstanceCommand> = None;
    for arg in &args {
        match arg.as_str() {
            "--picker" => forward_cmd = Some(InstanceCommand::OpenPicker),
            "--stickers" => forward_cmd = Some(InstanceCommand::OpenStickers),
            "--manager" => forward_cmd = Some(InstanceCommand::OpenManager),
            "--settings" => forward_cmd = Some(InstanceCommand::OpenSettings),
            _ => {}
        }
    }

    let data_dir = crate::storage::default_data_dir();
    let instance_guard = match acquire_single_instance(&data_dir, forward_cmd) {
        Ok(AcquireOutcome::Primary(guard)) => Some(guard),
        Ok(AcquireOutcome::ForwardedToExisting) => return Ok(()),
        Ok(AcquireOutcome::AlreadyRunning) => {
            eprintln!("[cliply] another instance is already running for this data directory");
            return Ok(());
        }
        Err(err) => {
            eprintln!("[cliply] failed to acquire single-instance lock: {err}");
            return Ok(());
        }
    };

    // Disable macOS heuristic AutoFill BEFORE AppKit / winit initializes to prevent
    // macOS from spawning the 12+ MiB companion "AutoFill (Cliply)" XPC process.
    platform::disable_autofill();

    let store = match ClipboardStore::open(&data_dir) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("[cliply] failed to open data store: {err}");
            return Ok(());
        }
    };
    let s = store.settings();
    let (light, dark) = themes_for_appearance(s.panel_style, s.theme_mode, s.opacity_factor());
    let mut options = Options::new("Cliply").app_id(APP_ID).themes(light, dark);
    if let Some(font_path) = s
        .custom_font
        .as_deref()
        .and_then(|f| store.custom_font_path(f))
    {
        let mut font_set = FontSet::default();
        font_set.ui = vec![FontSpec::Path(font_path)];
        options = options.fonts(font_set);
    }
    let mut app = CliplyApp::new(store, instance_guard);
    let mut explicit_window_arg = false;
    for arg in &args {
        match arg.as_str() {
            "--picker" => {
                app.pending_open_picker = true;
                explicit_window_arg = true;
            }
            "--stickers" => {
                app.pending_open_stickers = true;
                explicit_window_arg = true;
            }
            "--manager" => {
                app.pending_open_manager = true;
                explicit_window_arg = true;
            }
            "--settings" => {
                app.pending_open_manager = true;
                app.pending_open_manager_tab = Some(ManagerTab::Settings);
                explicit_window_arg = true;
            }
            _ => {}
        }
    }
    if !explicit_window_arg && !s.onboarding_completed {
        app.pending_open_manager = true;
    }
    cpui::run_in_background(options, app)
}
