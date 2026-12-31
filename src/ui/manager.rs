use std::collections::HashSet;
use std::path::PathBuf;

use cpui::raw_window_handle::HasWindowHandle;
use cpui::{Bitmap, Color, FileDialog, Key, KeyCode, Shortcut, Style, Ui};
use cpui_icons::IconName;

use crate::contracts::{
    AppSettings, ClearScope, CustomFontEntry, FilterKind, ItemDetail, ItemKind, ItemSummary,
    PanelStyle, StorageStats, SyncProvider, SyncRuntimeSnapshot, ThemeMode, TrayClickAction,
    MAX_WINDOW_OPACITY, MIN_WINDOW_OPACITY, THUMB_MAX_PX, WINDOW_OPACITY_STEP,
};
use crate::media::{decode_png_to_bitmap_bounded, BoundedBitmapCache};
use crate::platform;
use crate::storage::exchange::ImportPreview;
use crate::storage::stickers::{
    sticker_thumb_cache_key, StickerFormat, StickerPack, StickerPackFilter, StickerPage,
    StickerStore,
};
use crate::sync::engine::{SyncNotice, SyncNoticeTone};
use crate::ui::shared::{
    empty_state, filter_bar, format_bytes, format_relative_time, icon_for_kind, row_meta_line,
    status_banner,
};
use crate::ui::theme::{palette_for_style, InkPalette};
use crate::update::{UpdateCheckState, UpdateInstallStage, CURRENT_VERSION};

pub const MANAGER_WIDTH: f64 = 860.0;
pub const MANAGER_HEIGHT: f64 = 580.0;
pub const SIDEBAR_WIDTH: f64 = 188.0;
pub const TOP_BAR_MIN_HEIGHT: f32 = 44.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingShortcut {
    Picker,
    Manager,
    StickerPicker,
    QuickSaveSticker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ManagerTab {
    #[default]
    History,
    Stickers,
    Storage,
    Settings,
    Privacy,
    Sync,
}

impl ManagerTab {
    pub fn title_zh(self) -> &'static str {
        match self {
            Self::History => "历史与收藏",
            Self::Stickers => "表情包",
            Self::Storage => "存储与清理",
            Self::Settings => "设置",
            Self::Privacy => "隐私与权限",
            Self::Sync => "数据同步",
        }
    }
}

pub enum ManagerAction {
    None,
    QueryChanged,
    SelectItem { id: i64 },
    Copy { id: i64, plain_only: bool },
    TogglePin { id: i64 },
    Delete { id: i64 },
    DeleteEverywhere { id: i64 },
    SaveImage { id: i64 },
    SaveHistoryImageAsSticker { id: i64 },
    ImportStickerFromClipboard,
    CopySticker { id: i64 },
    OpenStickerPicker,
    RevealFile { path: String },
    ClearScope { scope: ClearScope },
    PurgeThumbs,
    OpenDataDir,
    PreviewExchangeImport(PathBuf),
    ConfirmExchangeImport(PathBuf),
    ExportExchange { path: PathBuf, include_images: bool },
    SaveExchangeTemplate(PathBuf),
    CompleteOnboarding,
    UpdateSettings(Box<AppSettings>),
    PreviewOpacity(u8),
    ToggleSidebar,
    ImportFont(PathBuf),
    DeleteFont(String),
    RequestAccessibility,
    OpenAccessibilitySettings,
    TogglePause,
    RequestThumbs(Vec<i64>),
    LoadMore,
    SyncConnectGoogle,
    SyncDisconnectGoogle,
    SyncNow,
    SyncEnablePassword(String),
    SyncDisablePassword,
    SyncClearCloud,
    CheckUpdates,
    StartUpdateInstall,
    CancelUpdateInstall,
    OpenUpdateRelease(String),
    SkipUpdateVersion(String),
}

pub struct ManagerState {
    pub tab: ManagerTab,
    pub query: String,
    pub filter: FilterKind,
    pub items: Vec<ItemSummary>,
    pub total_count: usize,
    pub selected_id: Option<i64>,
    pub detail: Option<ItemDetail>,
    pub preview_bitmap: Option<Bitmap>,
    pub stats: StorageStats,
    pub settings_draft: AppSettings,
    pub custom_fonts: Vec<CustomFontEntry>,
    pub sync_status: SyncRuntimeSnapshot,
    pub update_state: UpdateCheckState,
    pub sync_pwd_editing: bool,
    pub sync_pwd_input_1: String,
    pub sync_pwd_input_2: String,
    pub pending_clear_cloud_confirm: bool,
    pub new_bundle_id: String,
    pub new_uti: String,
    pub pending_clear_scope: Option<ClearScope>,
    pub pending_eviction_preview: Option<usize>,
    pub pending_import_preview: Option<ImportPreview>,
    pub export_include_images: bool,
    pub onboarding_mode: bool,
    pub onboarding_step: u8,
    pub recording_shortcut: Option<RecordingShortcut>,
    pub opacity_dragging: bool,
    pub configured: bool,
    pub toast_message: Option<String>,
    pub sync_toast: Option<SyncNotice>,
    pub last_revision: u64,
    // Local personal sticker library state
    pub sticker_filter: StickerPackFilter,
    pub sticker_query: String,
    pub sticker_last_query: String,
    pub sticker_page_idx: usize,
    pub sticker_page_size: usize,
    pub sticker_packs: Vec<StickerPack>,
    pub sticker_page: StickerPage,
    pub sticker_selected_id: Option<i64>,
    pub sticker_batch_mode: bool,
    pub sticker_selected_ids: HashSet<i64>,
    pub sticker_batch_pack_id: Option<i64>,
    pub sticker_batch_label_draft: String,
    pub sticker_batch_delete_confirm: bool,
    pub sticker_label_draft: String,
    pub new_pack_name: String,
    pub rename_pack_draft: String,
    pub sticker_total_count: usize,
    pub sticker_loaded: bool,
    pub sticker_failed_thumbs: HashSet<i64>,
    pub sticker_thumbs_gen: u64,
}

impl ManagerState {
    pub fn new(
        settings: AppSettings,
        stats: StorageStats,
        custom_fonts: Vec<CustomFontEntry>,
        sync_status: SyncRuntimeSnapshot,
        update_state: UpdateCheckState,
    ) -> Self {
        let onboarding_mode = !settings.onboarding_completed;
        Self {
            tab: ManagerTab::History,
            query: String::new(),
            filter: FilterKind::All,
            items: Vec::new(),
            total_count: 0,
            selected_id: None,
            detail: None,
            preview_bitmap: None,
            stats,
            settings_draft: settings,
            custom_fonts,
            sync_status,
            update_state,
            sync_pwd_editing: false,
            sync_pwd_input_1: String::new(),
            sync_pwd_input_2: String::new(),
            pending_clear_cloud_confirm: false,
            new_bundle_id: String::new(),
            new_uti: String::new(),
            pending_clear_scope: None,
            pending_eviction_preview: None,
            pending_import_preview: None,
            export_include_images: true,
            onboarding_mode,
            onboarding_step: 0,
            recording_shortcut: None,
            opacity_dragging: false,
            configured: false,
            toast_message: None,
            sync_toast: None,
            last_revision: 0,
            sticker_filter: StickerPackFilter::All,
            sticker_query: String::new(),
            sticker_last_query: String::new(),
            sticker_page_idx: 0,
            sticker_page_size: 20,
            sticker_packs: Vec::new(),
            sticker_page: StickerPage::default(),
            sticker_selected_id: None,
            sticker_batch_mode: false,
            sticker_selected_ids: HashSet::new(),
            sticker_batch_pack_id: None,
            sticker_batch_label_draft: String::new(),
            sticker_batch_delete_confirm: false,
            sticker_label_draft: String::new(),
            new_pack_name: String::new(),
            rename_pack_draft: String::new(),
            sticker_total_count: 0,
            sticker_loaded: false,
            sticker_failed_thumbs: HashSet::new(),
            sticker_thumbs_gen: 0,
        }
    }

    fn ensure_sticker_page_thumbs(
        &mut self,
        stickers: &StickerStore,
        thumbs: &mut BoundedBitmapCache,
    ) {
        let gen = thumbs.generation();
        if self.sticker_thumbs_gen != gen {
            self.sticker_failed_thumbs.clear();
            self.sticker_thumbs_gen = gen;
        }
        for item in &self.sticker_page.items {
            let key = sticker_thumb_cache_key(item.id);
            if thumbs.get(key).is_some() || self.sticker_failed_thumbs.contains(&item.id) {
                continue;
            }
            match stickers
                .read_thumb_bytes(&item.thumb_rel)
                .and_then(|b| decode_png_to_bitmap_bounded(&b))
            {
                Ok(bmp) => {
                    thumbs.insert_if_current(gen, key, bmp);
                }
                Err(_) => {
                    self.sticker_failed_thumbs.insert(item.id);
                }
            }
        }
    }

    pub fn reload_stickers(&mut self, stickers: &StickerStore, thumbs: &mut BoundedBitmapCache) {
        self.sticker_loaded = true;
        self.sticker_packs = stickers.list_packs().unwrap_or_default();
        self.sticker_total_count = self.sticker_packs.iter().map(|p| p.count).sum();
        if let Some(pid) = self.sticker_batch_pack_id {
            if !self.sticker_packs.iter().any(|p| p.id == pid) {
                self.sticker_batch_pack_id = self.sticker_packs.first().map(|p| p.id);
            }
        } else {
            self.sticker_batch_pack_id = self.sticker_packs.first().map(|p| p.id);
        }
        if let StickerPackFilter::Pack(pid) = self.sticker_filter {
            if let Some(pack) = self.sticker_packs.iter().find(|p| p.id == pid) {
                self.rename_pack_draft = pack.name.clone();
            } else {
                self.sticker_filter = StickerPackFilter::All;
                self.sticker_page_idx = 0;
                self.rename_pack_draft.clear();
            }
        }
        let page_size = self.sticker_page_size.max(1);
        if let Ok(page) = stickers.query_page(
            self.sticker_filter,
            &self.sticker_query,
            self.sticker_page_idx,
            page_size,
        ) {
            self.sticker_page_idx = page.page;
            self.sticker_page = page;
            self.sticker_failed_thumbs.clear();
            self.ensure_sticker_page_thumbs(stickers, thumbs);
            if let Some(sel_id) = self.sticker_selected_id {
                if let Some(found) = self.sticker_page.items.iter().find(|i| i.id == sel_id) {
                    self.sticker_label_draft = found.label.clone();
                } else {
                    self.sticker_selected_id = self.sticker_page.items.first().map(|i| i.id);
                    self.sticker_label_draft = self
                        .sticker_page
                        .items
                        .first()
                        .map(|i| i.label.clone())
                        .unwrap_or_default();
                }
            } else if let Some(first) = self.sticker_page.items.first() {
                self.sticker_selected_id = Some(first.id);
                self.sticker_label_draft = first.label.clone();
            }
        }
        self.sticker_last_query = self.sticker_query.clone();
    }

    pub fn apply_page(&mut self, items: Vec<ItemSummary>, total_count: usize, revision: u64) {
        self.items = items;
        if self.items.is_empty() {
            self.items.shrink_to_fit();
        }
        self.total_count = total_count;
        self.last_revision = revision;
        if let Some(sel) = self.selected_id {
            if !self.items.iter().any(|i| i.id == sel) {
                self.selected_id = self.items.first().map(|i| i.id);
                self.detail = None;
                self.preview_bitmap = None;
            }
        } else {
            self.selected_id = self.items.first().map(|i| i.id);
        }
    }

    pub fn append_page(&mut self, mut more: Vec<ItemSummary>, total_count: usize, revision: u64) {
        self.total_count = total_count;
        self.last_revision = revision;
        for item in more.drain(..) {
            if !self.items.iter().any(|existing| existing.id == item.id) {
                self.items.push(item);
            }
        }
    }

    fn has_visible_update(&self) -> bool {
        match &self.update_state {
            UpdateCheckState::Available(info) | UpdateCheckState::Installing { info, .. } => {
                self.settings_draft.skipped_update_version.as_deref() != Some(info.version.as_str())
            }
            _ => false,
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui<'_>,
        thumbs: &mut BoundedBitmapCache,
        stickers: Option<&StickerStore>,
        ax_trusted: bool,
        disk_warning: Option<&str>,
    ) -> ManagerAction {
        let is_glass = self.settings_draft.panel_style == PanelStyle::LiquidGlass;
        let opacity = self.settings_draft.opacity_factor();
        #[cfg(target_os = "windows")]
        let is_translucent = self.settings_draft.uses_transparent_window();
        if !self.configured {
            if let Ok(handle) = ui.window_handle() {
                platform::configure_manager_window(
                    handle.as_raw(),
                    is_glass,
                    opacity,
                    self.settings_draft.effective_theme_mode(),
                );
                self.configured = true;
            }
        }
        let p = palette_for_style(
            ui.theme().is_dark(),
            self.settings_draft.panel_style,
            opacity,
        );
        let composing = !ui.input().preedit.is_empty();
        #[allow(unused_mut)]
        let mut action = ManagerAction::None;

        // Shortcut recording takes priority over tab switching when active.
        if !composing {
            if let Some(target) = self.recording_shortcut {
                let captured = ui.input().shortcuts.first().copied();
                if let Some(sc) = captured {
                    let is_bare_esc = sc.key == KeyCode::Named(Key::Escape)
                        && !sc.mods.cmd
                        && !sc.mods.ctrl
                        && !sc.mods.alt
                        && !sc.mods.shift;
                    if is_bare_esc {
                        self.recording_shortcut = None;
                    } else if !(sc.mods.cmd || sc.mods.ctrl || sc.mods.alt) {
                        self.toast_message = Some("全局快捷键需包含 ⌘ / ⌃ / ⌥ 修饰键".to_string());
                    } else if let Some(text) = sc.to_text() {
                        let others = [
                            (
                                RecordingShortcut::Picker,
                                &self.settings_draft.picker_shortcut,
                            ),
                            (
                                RecordingShortcut::Manager,
                                &self.settings_draft.manager_shortcut,
                            ),
                            (
                                RecordingShortcut::StickerPicker,
                                &self.settings_draft.sticker_shortcut,
                            ),
                            (
                                RecordingShortcut::QuickSaveSticker,
                                &self.settings_draft.quick_save_sticker_shortcut,
                            ),
                        ];
                        let conflict = others.iter().any(|(k, v)| {
                            *k != target && !v.trim().is_empty() && v.eq_ignore_ascii_case(&text)
                        });
                        if conflict {
                            self.toast_message =
                                Some("该快捷键与其他功能冲突，请换一个".to_string());
                        } else {
                            match target {
                                RecordingShortcut::Picker => {
                                    self.settings_draft.picker_shortcut = text;
                                }
                                RecordingShortcut::Manager => {
                                    self.settings_draft.manager_shortcut = text;
                                }
                                RecordingShortcut::StickerPicker => {
                                    self.settings_draft.sticker_shortcut = text;
                                }
                                RecordingShortcut::QuickSaveSticker => {
                                    self.settings_draft.quick_save_sticker_shortcut = text;
                                }
                            }
                            self.recording_shortcut = None;
                            self.toast_message = Some(format!("已更新快捷键：{sc}"));
                            action = ManagerAction::UpdateSettings(Box::new(
                                self.settings_draft.clone(),
                            ));
                        }
                    } else {
                        self.toast_message = Some("不支持该按键组合，请换一个".to_string());
                    }
                }
            } else if !self.onboarding_mode && ui.shortcut_pressed(Shortcut::command('1')) {
                self.tab = ManagerTab::History;
            } else if !self.onboarding_mode && ui.shortcut_pressed(Shortcut::command('2')) {
                self.tab = if cfg!(target_os = "macos") {
                    ManagerTab::Stickers
                } else {
                    ManagerTab::Storage
                };
            } else if !self.onboarding_mode && ui.shortcut_pressed(Shortcut::command('3')) {
                self.tab = if cfg!(target_os = "macos") {
                    ManagerTab::Storage
                } else {
                    ManagerTab::Settings
                };
            } else if !self.onboarding_mode && ui.shortcut_pressed(Shortcut::command('4')) {
                self.tab = if cfg!(target_os = "macos") {
                    ManagerTab::Settings
                } else {
                    ManagerTab::Privacy
                };
            } else if !self.onboarding_mode && ui.shortcut_pressed(Shortcut::command('5')) {
                self.tab = if cfg!(target_os = "macos") {
                    ManagerTab::Privacy
                } else {
                    ManagerTab::Sync
                };
            } else if !self.onboarding_mode
                && cfg!(target_os = "macos")
                && ui.shortcut_pressed(Shortcut::command('6'))
            {
                self.tab = ManagerTab::Sync;
            } else if ui.key_pressed(Key::Escape) {
                self.pending_clear_scope = None;
                self.pending_clear_cloud_confirm = false;
                self.pending_import_preview = None;
                self.sticker_batch_delete_confirm = false;
                if self.tab == ManagerTab::Stickers && self.sticker_batch_mode {
                    self.sticker_batch_mode = false;
                    self.sticker_selected_ids.clear();
                }
            }
        }

        if let Some(msg) = self.toast_message.take() {
            let _ = ui.toast(msg);
        }
        if let Some(notice) = self.sync_toast.take() {
            let t = ui.toast(notice.message).key("cliply-sync");
            let _ = match notice.tone {
                SyncNoticeTone::Info => t,
                SyncNoticeTone::Success => t.success(),
                SyncNoticeTone::Error => t.danger(),
            };
        }

        let bar = ui.title_bar_insets();
        let top_bar_h = bar.height.max(TOP_BAR_MIN_HEIGHT);
        let top_bar_pad_b = if bar.height > 0.0 {
            (top_bar_h - bar.height).max(0.0)
        } else {
            0.0
        };
        if self.onboarding_mode {
            let onboard_action = self.render_onboarding(
                ui,
                p,
                ax_trusted,
                bar.left,
                bar.right,
                top_bar_h,
                top_bar_pad_b,
            );
            return if matches!(action, ManagerAction::None) {
                onboard_action
            } else {
                action
            };
        }
        let collapsed = self.settings_draft.sidebar_collapsed;
        let (win_w, _) = ui.window_size();
        let content_w = if collapsed {
            win_w
        } else {
            (win_w - SIDEBAR_WIDTH as f32).max(360.0)
        };
        let history_list_w = history_list_width(content_w);
        let pause_label = if self.settings_draft.paused {
            "恢复记录"
        } else {
            "暂停记录"
        };
        let pause_icon = if self.settings_draft.paused {
            IconName::Play
        } else {
            IconName::Pause
        };

        ui.row().style(Style::row().fill()).children(|ui| {
            // Left collapsible navigation rail (s1 tonal surface, zero borders)
            if !collapsed {
                ui.column()
                    .style(Style::column().w(SIDEBAR_WIDTH).h_fill().bg(p.s1))
                    .children(|ui| {
                        // Single-layer integrated title bar aligned with macOS traffic lights
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .h(top_bar_h)
                                    .pb(top_bar_pad_b)
                                    .items_center()
                                    .justify_between()
                                    .pl(bar.left.max(14.0))
                                    .pr(14.0),
                            )
                            .drag_window()
                            .children(|ui| {
                                if ui
                                    .button("收起侧边栏")
                                    .icon(IconName::Sidebar)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("收起侧边栏")
                                    .clicked()
                                {
                                    self.settings_draft.sidebar_collapsed = true;
                                    action = ManagerAction::ToggleSidebar;
                                }
                                ui.icon(IconName::Clipboard).size(15.0).text_color(p.zhu);
                            });

                        ui.column()
                            .style(
                                Style::column()
                                    .w_fill()
                                    .h_fill()
                                    .px(14.0)
                                    .pt(4.0)
                                    .pb(14.0)
                                    .gap(6.0),
                            )
                            .children(|ui| {
                                let settings_badge = self.has_visible_update().then_some("新");
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::History,
                                    IconName::Clock,
                                    "历史与收藏",
                                    "⌘1",
                                    None,
                                );
                                #[cfg(target_os = "macos")]
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Stickers,
                                    IconName::Smile,
                                    "表情包",
                                    "⌘2",
                                    None,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Storage,
                                    IconName::HardDrive,
                                    "存储与清理",
                                    if cfg!(target_os = "macos") {
                                        "⌘3"
                                    } else {
                                        "⌘2"
                                    },
                                    None,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Settings,
                                    IconName::Settings,
                                    "设置",
                                    if cfg!(target_os = "macos") {
                                        "⌘4"
                                    } else {
                                        "⌘3"
                                    },
                                    settings_badge,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Privacy,
                                    IconName::ShieldCheck,
                                    "隐私与权限",
                                    if cfg!(target_os = "macos") {
                                        "⌘5"
                                    } else {
                                        "⌘4"
                                    },
                                    None,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Sync,
                                    IconName::Cloud,
                                    "数据同步",
                                    if cfg!(target_os = "macos") {
                                        "⌘6"
                                    } else {
                                        "⌘5"
                                    },
                                    None,
                                );
                                ui.spacer();

                                if ui
                                    .button(pause_label)
                                    .icon(pause_icon)
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    action = ManagerAction::TogglePause;
                                }
                            });
                    });
            }

            // Main content region (unified top bar + active tab view)
            ui.column()
                .style(Style::column().w_fill().h_fill())
                .children(|ui| {
                    if self.tab == ManagerTab::History {
                        // Match split s2 list / s3 detail tones seamlessly across the top bar.
                        ui.row()
                            .style(Style::row().w_fill().h(top_bar_h))
                            .children(|ui| {
                                ui.row()
                                    .style(
                                        Style::row()
                                            .w(history_list_w)
                                            .h_fill()
                                            .pb(top_bar_pad_b)
                                            .items_center()
                                            .gap(8.0)
                                            .pl(if collapsed { bar.left.max(14.0) } else { 14.0 })
                                            .pr(10.0)
                                            .bg(p.s2),
                                    )
                                    .drag_window()
                                    .children(|ui| {
                                        if collapsed {
                                            if ui
                                                .button("展开侧边栏")
                                                .icon(IconName::SidebarCollapsed)
                                                .icon_only()
                                                .ghost()
                                                .small()
                                                .tooltip("展开侧边栏")
                                                .clicked()
                                            {
                                                self.settings_draft.sidebar_collapsed = false;
                                                action = ManagerAction::ToggleSidebar;
                                            }
                                            ui.icon(IconName::Clipboard)
                                                .size(15.0)
                                                .text_color(p.zhu);
                                        }
                                        ui.text(self.tab.title_zh())
                                            .font_medium()
                                            .text_color(p.t1)
                                            .truncate();
                                    });
                                ui.row()
                                    .style(
                                        Style::row()
                                            .w_fill()
                                            .h_fill()
                                            .pb(top_bar_pad_b)
                                            .items_center()
                                            .justify_end()
                                            .gap(4.0)
                                            .pl(16.0)
                                            .pr(bar.right.max(16.0))
                                            .bg(p.s3),
                                    )
                                    .drag_window()
                                    .children(|ui| {
                                        if collapsed
                                            && ui
                                                .button(pause_label)
                                                .icon(pause_icon)
                                                .ghost()
                                                .small()
                                                .clicked()
                                        {
                                            action = ManagerAction::TogglePause;
                                        }
                                        #[cfg(target_os = "windows")]
                                        if is_translucent {
                                            render_win_caption_buttons(ui);
                                        }
                                    });
                            });
                    } else {
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .h(top_bar_h)
                                    .pb(top_bar_pad_b)
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0)
                                    .pl(if collapsed { bar.left.max(14.0) } else { 20.0 })
                                    .pr(bar.right.max(16.0))
                                    .bg(p.s3),
                            )
                            .drag_window()
                            .children(|ui| {
                                ui.row()
                                    .style(Style::row().items_center().gap(8.0))
                                    .children(|ui| {
                                        if collapsed {
                                            if ui
                                                .button("展开侧边栏")
                                                .icon(IconName::SidebarCollapsed)
                                                .icon_only()
                                                .ghost()
                                                .small()
                                                .tooltip("展开侧边栏")
                                                .clicked()
                                            {
                                                self.settings_draft.sidebar_collapsed = false;
                                                action = ManagerAction::ToggleSidebar;
                                            }
                                            ui.icon(IconName::Clipboard)
                                                .size(15.0)
                                                .text_color(p.zhu);
                                        }
                                        ui.text(self.tab.title_zh()).font_medium().text_color(p.t1);
                                    });
                                ui.row()
                                    .style(Style::row().items_center().gap(4.0))
                                    .children(|ui| {
                                        if collapsed
                                            && ui
                                                .button(pause_label)
                                                .icon(pause_icon)
                                                .ghost()
                                                .small()
                                                .clicked()
                                        {
                                            action = ManagerAction::TogglePause;
                                        }
                                        #[cfg(target_os = "windows")]
                                        if is_translucent {
                                            render_win_caption_buttons(ui);
                                        }
                                    });
                            });
                    }

                    let tab_action = match self.tab {
                        ManagerTab::History => {
                            let mut a = ManagerAction::None;
                            ui.row().style(Style::row().fill()).children(|ui| {
                                a = self.render_history_tab(ui, p, thumbs, disk_warning);
                            });
                            a
                        }
                        ManagerTab::Stickers => {
                            if let Some(store) = stickers {
                                self.render_stickers_tab(ui, p, thumbs, store)
                            } else {
                                ui.column()
                                    .style(Style::column().fill().bg(p.s3))
                                    .children(|ui| {
                                        empty_state(
                                            ui,
                                            p,
                                            IconName::Smile,
                                            "本地表情包不可用",
                                            "无法初始化表情包目录或当前平台不支持表情包",
                                        );
                                    });
                                ManagerAction::None
                            }
                        }
                        ManagerTab::Storage => self.render_storage_tab(ui, p),
                        ManagerTab::Settings => self.render_settings_tab(ui, p),
                        ManagerTab::Privacy => self.render_privacy_tab(ui, p, ax_trusted),
                        ManagerTab::Sync => self.render_sync_tab(ui, p),
                    };
                    if matches!(action, ManagerAction::None)
                        && !matches!(tab_action, ManagerAction::None)
                    {
                        action = tab_action;
                    }
                });
        });

        action
    }

    fn render_history_tab(
        &mut self,
        ui: &mut Ui<'_>,
        p: InkPalette,
        thumbs: &mut BoundedBitmapCache,
        disk_warning: Option<&str>,
    ) -> ManagerAction {
        #[allow(unused_mut)]
        let mut action = ManagerAction::None;
        let mut thumb_reqs: Vec<i64> = Vec::new();
        let mut need_load_more = false;

        // Intercept Up/Down BEFORE the history search `text_input` claims editing keys.
        if ui.input().preedit.is_empty() && !self.items.is_empty() {
            let cur_idx = self
                .selected_id
                .and_then(|id| self.items.iter().position(|i| i.id == id))
                .unwrap_or(0);
            if ui.take_key(Key::Down) {
                let next_idx = (cur_idx + 1).min(self.items.len() - 1);
                if let Some(item) = self.items.get(next_idx) {
                    if self.selected_id != Some(item.id) {
                        self.selected_id = Some(item.id);
                        action = ManagerAction::SelectItem { id: item.id };
                    }
                }
            } else if ui.take_key(Key::Up) {
                let next_idx = cur_idx.saturating_sub(1);
                if let Some(item) = self.items.get(next_idx) {
                    if self.selected_id != Some(item.id) {
                        self.selected_id = Some(item.id);
                        action = ManagerAction::SelectItem { id: item.id };
                    }
                }
            }
        }

        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );
        let (win_w, _) = ui.window_size();
        let content_w = if self.settings_draft.sidebar_collapsed {
            win_w
        } else {
            (win_w - SIDEBAR_WIDTH as f32).max(360.0)
        };
        let list_w = history_list_width(content_w);
        let detail_preview_sz = (content_w - list_w - 68.0).clamp(160.0, 320.0);

        // Middle list column (s2): horizontal padding lives on the header & inside `ui.list`
        // so the list's pinned right scrollbar sits cleanly in the outer 12px margin without
        // overlapping row pin icons.
        ui.column()
            .style(Style::column().w(list_w).h_fill().pt(4.0).gap(8.0).bg(p.s2))
            .children(|ui| {
                ui.column()
                    .style(Style::column().w_fill().px(12.0).gap(8.0))
                    .children(|ui| {
                        // Search row
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .gap(6.0)
                                    .px(10.0)
                                    .py(6.0)
                                    .bg(p.s3)
                                    .rounded(8.0),
                            )
                            .children(|ui| {
                                ui.icon(IconName::Search).size(14.0).text_color(p.t3);
                                let resp = ui
                                    .text_input(&mut self.query)
                                    .placeholder("搜索历史内容…")
                                    .unframed()
                                    .w_fill()
                                    .response();
                                if resp.changed() {
                                    action = ManagerAction::QueryChanged;
                                }
                            });

                        if filter_bar(ui, &mut self.filter) {
                            action = ManagerAction::QueryChanged;
                        }

                        if let Some(warn) = disk_warning {
                            status_banner(ui, p, IconName::Warning, warn, true);
                        }

                        // Batch clear bar (inline confirmation, zero nested modals)
                        ui.row()
                            .style(Style::row().w_fill().items_center().justify_between())
                            .children(|ui| {
                                ui.text(format!("{} 条结果", self.total_count))
                                    .text_sm()
                                    .text_color(p.t3);
                                if let Some(scope) = self.pending_clear_scope {
                                    ui.row()
                                        .style(Style::row().items_center().gap(4.0))
                                        .children(|ui| {
                                            if ui
                                                .button(format!("确认清{}", scope.label_zh()))
                                                .danger()
                                                .small()
                                                .clicked()
                                            {
                                                self.pending_clear_scope = None;
                                                action = ManagerAction::ClearScope { scope };
                                            }
                                            if ui.button("取消").ghost().small().clicked() {
                                                self.pending_clear_scope = None;
                                            }
                                        });
                                } else {
                                    ui.row()
                                        .style(Style::row().items_center().gap(2.0))
                                        .children(|ui| {
                                            if ui
                                                .button("5分")
                                                .ghost()
                                                .small()
                                                .tooltip("清理近 5 分钟非收藏")
                                                .clicked()
                                            {
                                                self.pending_clear_scope =
                                                    Some(ClearScope::Last5Minutes);
                                            }
                                            if ui
                                                .button("15分")
                                                .ghost()
                                                .small()
                                                .tooltip("清理近 15 分钟非收藏")
                                                .clicked()
                                            {
                                                self.pending_clear_scope =
                                                    Some(ClearScope::Last15Minutes);
                                            }
                                            if ui
                                                .button("清空")
                                                .ghost()
                                                .small()
                                                .tooltip("清空全部非收藏")
                                                .clicked()
                                            {
                                                self.pending_clear_scope =
                                                    Some(ClearScope::AllUnpinned);
                                            }
                                        });
                                }
                            });
                    });

                // Virtual list (full column width so scrollbar renders in the outer 12px gutter)
                if self.items.is_empty() {
                    ui.column()
                        .style(Style::column().fill().px(12.0).pb(12.0))
                        .children(|ui| {
                            empty_state(
                                ui,
                                p,
                                IconName::Clipboard,
                                "没有匹配记录",
                                "复制内容后会自动收录",
                            );
                        });
                } else {
                    let selected_id = self.selected_id;
                    let mut picked: Option<i64> = None;
                    ui.list(self.items.len())
                        .row_height(56.0)
                        .style(Style::column().fill().px(12.0).pb(12.0))
                        .row_key(|row| self.items.get(row).map_or(row as i64, |i| i.id))
                        .show(|ui, row| {
                            let Some(item) = self.items.get(row) else {
                                return;
                            };
                            if row + 16 >= self.items.len() && self.items.len() < self.total_count {
                                need_load_more = true;
                            }
                            let active = selected_id == Some(item.id);
                            let thumb_bmp = if item.kind == ItemKind::Image
                                && self.settings_draft.show_image_preview
                            {
                                match thumbs.get((item.id, THUMB_MAX_PX)) {
                                    Some(b) => Some(b),
                                    None => {
                                        if !thumb_reqs.contains(&item.id) {
                                            thumb_reqs.push(item.id);
                                        }
                                        None
                                    }
                                }
                            } else {
                                None
                            };
                            let (_, resp) = ui
                                .row()
                                .style(
                                    Style::row()
                                        .w_fill()
                                        .h(52.0)
                                        .items_center()
                                        .gap(10.0)
                                        .px(10.0)
                                        .rounded(8.0)
                                        .bg(if active {
                                            p.zhu_wash
                                        } else if self.settings_draft.uses_transparent_window() {
                                            Color::hex(0x000000).alpha(0.0)
                                        } else {
                                            p.s2
                                        }),
                                )
                                .hover(move |s| {
                                    s.bg(if active { p.zhu_wash } else { p.hover_wash })
                                })
                                .children_with_response(|ui| {
                                    if let Some(ref bmp) = thumb_bmp {
                                        ui.image(bmp).size(34.0, 34.0);
                                    } else {
                                        ui.icon(icon_for_kind(item.kind))
                                            .size(15.0)
                                            .text_color(if active { p.zhu } else { p.t2 });
                                    }
                                    ui.column()
                                        .style(Style::column().w_fill().gap(2.0))
                                        .children(|ui| {
                                            ui.text(item.title.as_str())
                                                .text_color(p.t1)
                                                .truncate();
                                            ui.text(row_meta_line(item))
                                                .text_sm()
                                                .text_color(p.t3)
                                                .truncate();
                                        });
                                    if item.pinned {
                                        ui.icon(IconName::Star).size(12.0).text_color(p.zhu);
                                    }
                                });
                            if resp.clicked() {
                                picked = Some(item.id);
                            }
                        });
                    if let Some(id) = picked {
                        self.selected_id = Some(id);
                        action = ManagerAction::SelectItem { id };
                    }
                }
            });

        // Right detail preview column (s3 elevated tonal surface, zero outer card)
        ui.column()
            .style(Style::column().w_fill().h_fill().p(20.0).gap(14.0).bg(p.s3))
            .children(|ui| {
                let Some(ref detail) = self.detail else {
                    empty_state(
                        ui,
                        p,
                        IconName::Eye,
                        "选择一条记录查看详情",
                        "预览按需解码，关闭窗口即刻释放内存",
                    );
                    return;
                };
                let s = &detail.summary;

                // Header metadata + actions
                ui.row()
                    .style(Style::row().w_fill().items_center().justify_between())
                    .children(|ui| {
                        ui.row()
                            .style(Style::row().items_center().gap(8.0))
                            .children(|ui| {
                                ui.icon(icon_for_kind(s.kind)).size(16.0).text_color(p.zhu);
                                ui.text(s.kind.label_zh()).font_semibold().text_color(p.t1);
                                if let Some(ref src) = s.source_name {
                                    ui.text(src.as_str()).text_sm().text_color(p.t3);
                                }
                            });
                        ui.text(format_bytes(s.byte_size))
                            .text_sm()
                            .text_color(p.t3);
                    });

                // Content preview area
                ui.column()
                    .style(Style::column().fill().p(14.0).rounded(10.0).bg(card_bg))
                    .children(|ui| match s.kind {
                        ItemKind::Image => {
                            if let (Some(w), Some(h)) = (s.width, s.height) {
                                ui.text(format!("{w} × {h} px")).text_sm().text_color(p.t3);
                            }
                            if let Some(ref bmp) = self.preview_bitmap {
                                ui.image(bmp).size(detail_preview_sz, detail_preview_sz);
                            } else {
                                ui.text("正在加载预览…").text_sm().text_color(p.t3);
                            }
                        }
                        ItemKind::File => {
                            ui.scroll().fill().children(|ui| {
                                for fp in &detail.file_paths {
                                    let missing = detail.missing_files.contains(fp);
                                    ui.row()
                                        .style(
                                            Style::row()
                                                .w_fill()
                                                .items_center()
                                                .justify_between()
                                                .py(4.0)
                                                .gap(8.0),
                                        )
                                        .children(|ui| {
                                            ui.text(fp.as_str())
                                                .text_sm()
                                                .text_color(if missing { p.danger } else { p.t1 })
                                                .truncate();
                                            if missing {
                                                ui.text("已失效").text_sm().text_color(p.danger);
                                            } else if ui
                                                .button(if cfg!(target_os = "macos") {
                                                    "在 Finder 中显示"
                                                } else {
                                                    "在资源管理器中显示"
                                                })
                                                .ghost()
                                                .small()
                                                .clicked()
                                            {
                                                action =
                                                    ManagerAction::RevealFile { path: fp.clone() };
                                            }
                                        });
                                }
                            });
                        }
                        ItemKind::Text | ItemKind::Link => {
                            let body = detail.text.as_deref().unwrap_or("");
                            ui.scroll().fill().children(|ui| {
                                ui.text(body).text_color(p.t1);
                            });
                        }
                    });

                // Bottom action strip (responsive wrap: left primary/utility actions, right destructive actions)
                ui.row()
                    .style(
                        Style::row()
                            .w_fill()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_x(8.0)
                            .gap_y(6.0),
                    )
                    .children(|ui| {
                        ui.row()
                            .style(Style::row().flex_wrap().items_center().gap(6.0))
                            .children(|ui| {
                                if ui
                                    .button("复制")
                                    .icon(IconName::Copy)
                                    .primary()
                                    .small()
                                    .clicked()
                                {
                                    action = ManagerAction::Copy {
                                        id: s.id,
                                        plain_only: false,
                                    };
                                }
                                if matches!(s.kind, ItemKind::Text | ItemKind::Link)
                                    && ui.button("纯文本复制").small().clicked()
                                {
                                    action = ManagerAction::Copy {
                                        id: s.id,
                                        plain_only: true,
                                    };
                                }
                                let fav_text = if s.pinned { "取消收藏" } else { "收藏" };
                                if ui
                                    .button(fav_text)
                                    .icon(IconName::Star)
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    action = ManagerAction::TogglePin { id: s.id };
                                }
                                #[cfg(target_os = "macos")]
                                if s.kind == ItemKind::Image
                                    && ui
                                        .button("存为表情")
                                        .icon(IconName::Smile)
                                        .ghost()
                                        .small()
                                        .tooltip("加入本地表情包库")
                                        .clicked()
                                {
                                    action = ManagerAction::SaveHistoryImageAsSticker { id: s.id };
                                }
                                if s.kind == ItemKind::Image
                                    && ui
                                        .button("另存为…")
                                        .icon(IconName::Save)
                                        .ghost()
                                        .small()
                                        .clicked()
                                {
                                    action = ManagerAction::SaveImage { id: s.id };
                                }
                            });
                        ui.row()
                            .style(Style::row().flex_wrap().items_center().gap(6.0))
                            .children(|ui| {
                                if s.pinned
                                    && self.settings_draft.sync.provider.is_enabled()
                                    && !self.settings_draft.sync.paused
                                    && self.sync_status.connected
                                    && !self.sync_status.needs_password_unlock
                                    && matches!(s.kind, ItemKind::Text | ItemKind::Link)
                                    && ui
                                        .button("全端删除")
                                        .icon(IconName::Cloud)
                                        .ghost()
                                        .small()
                                        .tooltip("从本机与所有同步设备删除该收藏记录")
                                        .clicked()
                                {
                                    action = ManagerAction::DeleteEverywhere { id: s.id };
                                }
                                if ui
                                    .button("删除")
                                    .icon(IconName::Trash)
                                    .icon_only()
                                    .danger()
                                    .small()
                                    .tooltip("仅从本机删除")
                                    .clicked()
                                {
                                    action = ManagerAction::Delete { id: s.id };
                                }
                            });
                    });
            });

        if matches!(action, ManagerAction::None) {
            if need_load_more {
                return ManagerAction::LoadMore;
            }
            if !thumb_reqs.is_empty() {
                return ManagerAction::RequestThumbs(thumb_reqs);
            }
        }
        action
    }

    fn render_stickers_tab(
        &mut self,
        ui: &mut Ui<'_>,
        p: InkPalette,
        thumbs: &mut BoundedBitmapCache,
        stickers: &StickerStore,
    ) -> ManagerAction {
        let (win_w, win_h) = ui.window_size();
        let content_w = if self.settings_draft.sidebar_collapsed {
            win_w
        } else {
            (win_w - SIDEBAR_WIDTH as f32).max(360.0)
        };
        let outer_pad = if content_w < 600.0 { 14.0 } else { 20.0 };
        let inner_w = (content_w - outer_pad * 2.0).max(320.0);
        let compact = inner_w < 580.0;
        let detail_w = if inner_w >= 760.0 {
            216.0
        } else if inner_w >= 580.0 {
            192.0
        } else {
            172.0
        };
        let grid_inner_w = (inner_w - detail_w - 12.0 - 20.0).max(200.0);
        let cols = ((grid_inner_w + 8.0) / 76.0).floor().clamp(3.0, 8.0) as usize;
        let avail_grid_h = (win_h - 248.0).max(160.0);
        let rows = (avail_grid_h / 82.0).floor().clamp(2.0, 6.0) as usize;
        let desired_page_size = cols * rows;

        if !self.sticker_loaded || self.sticker_page_size != desired_page_size {
            self.sticker_page_size = desired_page_size;
            self.reload_stickers(stickers, thumbs);
        } else {
            self.ensure_sticker_page_thumbs(stickers, thumbs);
        }

        let mut action = ManagerAction::None;
        let mut need_reload = false;

        let mut import_paths: Vec<PathBuf> = Vec::new();
        if let Some(paths) = ui.file_dialog_result("import_stickers") {
            import_paths.extend(paths.iter().cloned());
        }
        if !ui.input().dropped.is_empty() {
            import_paths.extend(ui.input().dropped.iter().cloned());
        }
        if !import_paths.is_empty() {
            let target_pack = match self.sticker_filter {
                StickerPackFilter::Pack(pid) => Some(pid),
                _ => None,
            };
            let mut added = 0usize;
            let mut dup = 0usize;
            let mut failed = 0usize;
            for path in import_paths {
                match stickers.import_file(&path, target_pack, None) {
                    Ok(res) if res.is_added() => added += 1,
                    Ok(_) => dup += 1,
                    Err(_) => failed += 1,
                }
            }
            self.toast_message = Some(if added > 0 && dup > 0 {
                format!("已导入 {added} 张表情（跳过 {dup} 张重复）")
            } else if added > 0 && failed > 0 {
                format!("已导入 {added} 张表情（{failed} 个文件跳过）")
            } else if added > 0 {
                format!("已导入 {added} 张表情")
            } else if dup > 0 {
                "所选图片已在表情包中".to_string()
            } else {
                "未能导入所选文件（仅支持 PNG/JPG/GIF/WebP/MP4，≤ 20 MB）".to_string()
            });
            need_reload = true;
        }

        let packs_snap = self.sticker_packs.clone();
        let items_snap = self.sticker_page.items.clone();
        let total_pages = self.sticker_page.total_pages.max(1);
        let cur_page = self.sticker_page_idx;
        let batch_active = self.sticker_batch_mode || !self.sticker_selected_ids.is_empty();
        let selected_count = self.sticker_selected_ids.len();
        let cmd_held = ui.input().command;
        let selected_item = self
            .sticker_selected_id
            .and_then(|sid| items_snap.iter().find(|i| i.id == sid).cloned());

        let mut switch_filter: Option<StickerPackFilter> = None;
        let mut create_pack_name: Option<String> = None;
        let mut rename_pack_req: Option<(i64, String)> = None;
        let mut delete_pack_req: Option<i64> = None;
        let mut select_sticker: Option<(i64, String)> = None;
        let mut toggle_batch_id: Option<i64> = None;
        let mut toggle_batch_mode = false;
        let mut select_all_page = false;
        let mut clear_batch_selection = false;
        let mut batch_move_pack_req: Option<i64> = None;
        let mut batch_label_req: Option<String> = None;
        let mut batch_delete_exec = false;
        let mut save_label_req: Option<(i64, String)> = None;
        let mut move_pack_req: Option<(i64, i64)> = None;
        let mut delete_sticker_req: Option<i64> = None;
        let mut next_page: Option<usize> = None;
        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );
        let detail_preview_sz = (detail_w - 32.0)
            .min((win_h - 392.0).max(72.0))
            .clamp(72.0, 140.0);

        ui.column()
            .style(
                Style::column()
                    .fill()
                    .px(outer_pad)
                    .pt(8.0)
                    .pb(outer_pad)
                    .gap(10.0)
                    .bg(p.s3),
            )
            .children(|ui| {
                // Responsive toolbar row (wraps cleanly at narrow widths; no redundant title)
                ui.row()
                    .style(
                        Style::row()
                            .w_fill()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_x(8.0)
                            .gap_y(6.0),
                    )
                    .children(|ui| {
                        ui.text(if batch_active {
                            format!("已选 {selected_count} / 共 {} 张", self.sticker_total_count)
                        } else {
                            format!("共 {} 张", self.sticker_total_count)
                        })
                        .text_sm()
                        .text_color(if batch_active {
                            p.zhu
                        } else {
                            p.t3
                        });

                        ui.row()
                            .style(Style::row().flex_wrap().items_center().gap(6.0))
                            .children(|ui| {
                                let batch_btn = ui
                                    .button(if batch_active { "完成" } else { "批量" })
                                    .icon(IconName::SquareCheck);
                                let batch_clicked = if batch_active {
                                    batch_btn
                                        .primary()
                                        .small()
                                        .tooltip("退出批量多选")
                                        .clicked()
                                } else {
                                    batch_btn
                                        .ghost()
                                        .small()
                                        .tooltip(
                                            "批量多选移动分组、设标签或删除（也可按住 ⌘ 点击多选）",
                                        )
                                        .clicked()
                                };
                                if batch_clicked {
                                    toggle_batch_mode = true;
                                }
                                if ui
                                    .button("表情面板")
                                    .icon(IconName::Smile)
                                    .ghost()
                                    .small()
                                    .tooltip("唤起表情快选面板")
                                    .clicked()
                                {
                                    action = ManagerAction::OpenStickerPicker;
                                }
                                if ui
                                    .button("剪贴板收图")
                                    .icon(IconName::Clipboard)
                                    .ghost()
                                    .small()
                                    .tooltip("从当前剪贴板导入图片或 GIF")
                                    .clicked()
                                {
                                    action = ManagerAction::ImportStickerFromClipboard;
                                }
                                if ui
                                    .button("导入…")
                                    .icon(IconName::Upload)
                                    .primary()
                                    .small()
                                    .tooltip("批量选择本地图片/GIF 导入（也支持直接拖入窗口）")
                                    .clicked()
                                {
                                    ui.show_file_dialog(
                                        "import_stickers",
                                        FileDialog::open_files()
                                            .title("选择表情图片或 GIF 动图")
                                            .filter(
                                                "图片与 GIF",
                                                &[
                                                    "png", "jpg", "jpeg", "gif", "webp", "heic",
                                                    "bmp", "mp4", "mov", "m4v",
                                                ],
                                            ),
                                    );
                                }
                            });
                    });

                // Responsive search + create pack row
                ui.row()
                    .style(
                        Style::row()
                            .w_fill()
                            .flex_wrap()
                            .items_center()
                            .gap_x(8.0)
                            .gap_y(6.0),
                    )
                    .children(|ui| {
                        ui.column()
                            .style(Style::column().w_fill().min_w(160.0))
                            .children(|ui| {
                                ui.text_input(&mut self.sticker_query)
                                    .placeholder("搜索表情备注或标签…")
                                    .w_fill();
                            });
                        ui.row()
                            .style(Style::row().items_center().gap(6.0))
                            .children(|ui| {
                                ui.text_input(&mut self.new_pack_name)
                                    .placeholder("新分组…")
                                    .w(if compact { 108.0 } else { 132.0 });
                                if ui
                                    .button("新建")
                                    .icon(IconName::Plus)
                                    .small()
                                    .tooltip("新建分组")
                                    .clicked()
                                {
                                    let name = self.new_pack_name.trim().to_string();
                                    if !name.is_empty() {
                                        create_pack_name = Some(name);
                                    }
                                }
                            });
                    });

                // Wrapping pack selector pills
                ui.row()
                    .style(Style::row().w_fill().flex_wrap().items_center().gap(6.0))
                    .children(|ui| {
                        let mut pills: Vec<(StickerPackFilter, String)> =
                            vec![(StickerPackFilter::All, "全部".to_string())];
                        for pack in &packs_snap {
                            pills.push((
                                StickerPackFilter::Pack(pack.id),
                                format!("{} ({})", pack.name, pack.count),
                            ));
                        }
                        for (flt, title) in pills {
                            let active = self.sticker_filter == flt;
                            let bg = if active { p.zhu_wash } else { card_bg };
                            let hover_bg = if active { p.zhu_wash } else { p.hover_wash };
                            let (_, resp) = ui
                                .row()
                                .style(Style::row().px(10.0).py(5.0).rounded(7.0).bg(bg))
                                .hover(move |s| s.bg(hover_bg))
                                .children_with_response(|ui| {
                                    ui.text(title)
                                        .text_sm()
                                        .text_color(if active { p.zhu } else { p.t2 })
                                        .when(active, |t| t.font_medium());
                                });
                            if resp.clicked() {
                                switch_filter = Some(flt);
                            }
                        }
                    });

                // Selected pack rename/delete bar (wraps cleanly)
                if let StickerPackFilter::Pack(pid) = self.sticker_filter {
                    ui.row()
                        .style(
                            Style::row()
                                .w_fill()
                                .flex_wrap()
                                .items_center()
                                .gap(8.0)
                                .px(10.0)
                                .py(6.0)
                                .bg(card_bg)
                                .rounded(8.0),
                        )
                        .children(|ui| {
                            ui.text("当前分组：").text_sm().text_color(p.t3);
                            ui.text_input(&mut self.rename_pack_draft).w(if compact {
                                120.0
                            } else {
                                164.0
                            });
                            if ui.button("改名").small().clicked() {
                                rename_pack_req = Some((pid, self.rename_pack_draft.clone()));
                            }
                            ui.spacer();
                            if packs_snap.len() > 1
                                && ui
                                    .button("删除分组")
                                    .icon(IconName::Trash)
                                    .danger()
                                    .small()
                                    .tooltip("组内表情会自动移入其他分组，不会丢失")
                                    .clicked()
                            {
                                delete_pack_req = Some(pid);
                            }
                        });
                }

                // Body: responsive cols×rows sticker grid + right detail / batch editor
                ui.row()
                    .style(Style::row().fill().gap(12.0))
                    .children(|ui| {
                        // Left grid + pagination
                        ui.column()
                            .style(
                                Style::column()
                                    .fill()
                                    .p(10.0)
                                    .gap(8.0)
                                    .bg(card_bg)
                                    .rounded(10.0),
                            )
                            .children(|ui| {
                                if items_snap.is_empty() {
                                    empty_state(
                                        ui,
                                        p,
                                        IconName::Smile,
                                        "还没有表情包",
                                        "点击右上角「导入…」、拖入图片或从剪贴板收图",
                                    );
                                } else {
                                    for row_idx in 0..rows {
                                        let start = row_idx * cols;
                                        if start >= items_snap.len() {
                                            break;
                                        }
                                        ui.row().style(Style::row().w_fill().gap(8.0)).children(
                                            |ui| {
                                                for col_idx in 0..cols {
                                                    let Some(item) =
                                                        items_snap.get(start + col_idx)
                                                    else {
                                                        // Keep column alignment uniform on trailing partial row.
                                                        ui.column()
                                                            .style(Style::column().w_fill().h(74.0))
                                                            .children(|_| {});
                                                        continue;
                                                    };
                                                    let is_batch_sel = self
                                                        .sticker_selected_ids
                                                        .contains(&item.id);
                                                    let is_sel = if batch_active {
                                                        is_batch_sel
                                                    } else {
                                                        self.sticker_selected_id == Some(item.id)
                                                    };
                                                    let bg = if is_sel { p.zhu_wash } else { p.s1 };
                                                    let hover_bg = if is_sel {
                                                        p.zhu_wash
                                                    } else {
                                                        p.hover_wash
                                                    };
                                                    let bmp = thumbs
                                                        .get(sticker_thumb_cache_key(item.id));
                                                    let (_, resp) = ui
                                                        .column()
                                                        .style(
                                                            Style::column()
                                                                .w_fill()
                                                                .h(74.0)
                                                                .p(4.0)
                                                                .items_center()
                                                                .justify_center()
                                                                .rounded(8.0)
                                                                .bg(bg),
                                                        )
                                                        .hover(move |s| s.bg(hover_bg))
                                                        .children_with_response(|ui| {
                                                            if let Some(bmp) = bmp {
                                                                ui.image(&bmp).size(52.0, 50.0);
                                                            } else {
                                                                ui.icon(IconName::Image)
                                                                    .size(20.0)
                                                                    .text_color(p.t3);
                                                            }
                                                            ui.row()
                                                                .style(
                                                                    Style::row()
                                                                        .items_center()
                                                                        .gap(3.0),
                                                                )
                                                                .children(|ui| {
                                                                    if batch_active && is_batch_sel
                                                                    {
                                                                        ui.icon(IconName::Check)
                                                                            .size(11.0)
                                                                            .text_color(p.zhu);
                                                                    }
                                                                    if item.format
                                                                        == StickerFormat::Gif
                                                                    {
                                                                        ui.text("GIF")
                                                                            .text_sm()
                                                                            .font_semibold()
                                                                            .text_color(p.zhu);
                                                                    }
                                                                });
                                                        });
                                                    if resp.clicked() {
                                                        if batch_active || cmd_held {
                                                            toggle_batch_id = Some(item.id);
                                                        } else {
                                                            select_sticker =
                                                                Some((item.id, item.label.clone()));
                                                        }
                                                    }
                                                }
                                            },
                                        );
                                    }
                                }

                                ui.spacer();
                                ui.row()
                                    .style(
                                        Style::row()
                                            .w_fill()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_between()
                                            .gap(6.0),
                                    )
                                    .children(|ui| {
                                        ui.text(format!(
                                            "本页 {} / 共 {} 张",
                                            items_snap.len(),
                                            self.sticker_page.total_count
                                        ))
                                        .text_sm()
                                        .text_color(p.t3);
                                        ui.row()
                                            .style(Style::row().items_center().gap(4.0))
                                            .children(|ui| {
                                                if ui.button("上一页").ghost().small().clicked()
                                                    && cur_page > 0
                                                {
                                                    next_page = Some(cur_page - 1);
                                                }
                                                ui.text(format!(
                                                    "{} / {}",
                                                    cur_page + 1,
                                                    total_pages
                                                ))
                                                .text_sm()
                                                .text_color(p.t2);
                                                if ui.button("下一页").ghost().small().clicked()
                                                    && cur_page + 1 < total_pages
                                                {
                                                    next_page = Some(cur_page + 1);
                                                }
                                            });
                                    });
                            });

                        // Right detail / batch panel (responsive width + vertical scroll on short windows)
                        ui.scroll()
                            .style(
                                Style::column()
                                    .w(detail_w)
                                    .h_fill()
                                    .p(12.0)
                                    .gap(8.0)
                                    .bg(card_bg)
                                    .rounded(10.0),
                            )
                            .children(|ui| {
                                if batch_active {
                                    ui.text(format!("批量处理（已选 {selected_count} 张）"))
                                        .font_medium()
                                        .text_color(p.t1);
                                    ui.row()
                                        .style(Style::row().w_fill().flex_wrap().gap(6.0))
                                        .children(|ui| {
                                            if ui.button("全选本页").ghost().small().clicked() {
                                                select_all_page = true;
                                            }
                                            if selected_count > 0
                                                && ui.button("清空已选").ghost().small().clicked()
                                            {
                                                clear_batch_selection = true;
                                            }
                                        });

                                    if selected_count > 0 {
                                        ui.text("批量移动分组").text_sm().text_color(p.t2);
                                        let mut target_pack = self
                                            .sticker_batch_pack_id
                                            .or_else(|| packs_snap.first().map(|pk| pk.id))
                                            .unwrap_or(0);
                                        let pack_opts: Vec<(i64, &str)> = packs_snap
                                            .iter()
                                            .map(|pk| (pk.id, pk.name.as_str()))
                                            .collect();
                                        if !pack_opts.is_empty()
                                            && ui.select(&mut target_pack, &pack_opts).changed()
                                        {
                                            self.sticker_batch_pack_id = Some(target_pack);
                                        }
                                        if ui.button("移入所选分组").small().clicked()
                                            && target_pack != 0
                                        {
                                            batch_move_pack_req = Some(target_pack);
                                        }

                                        ui.text("批量备注 / 标签").text_sm().text_color(p.t2);
                                        ui.text_input(&mut self.sticker_batch_label_draft)
                                            .placeholder("统一搜索关键词…")
                                            .w_fill();
                                        if ui.button("应用备注").small().clicked() {
                                            batch_label_req =
                                                Some(self.sticker_batch_label_draft.clone());
                                        }

                                        ui.spacer();
                                        if self.sticker_batch_delete_confirm {
                                            ui.row()
                                                .style(Style::row().w_fill().flex_wrap().gap(6.0))
                                                .children(|ui| {
                                                    if ui
                                                        .button(format!(
                                                            "确认删除 {selected_count} 张"
                                                        ))
                                                        .danger()
                                                        .small()
                                                        .clicked()
                                                    {
                                                        batch_delete_exec = true;
                                                    }
                                                    if ui.button("取消").ghost().small().clicked()
                                                    {
                                                        self.sticker_batch_delete_confirm = false;
                                                    }
                                                });
                                        } else if ui
                                            .button(format!("批量删除 ({selected_count})"))
                                            .icon(IconName::Trash)
                                            .danger()
                                            .small()
                                            .clicked()
                                        {
                                            self.sticker_batch_delete_confirm = true;
                                        }
                                    } else {
                                        ui.text("点击左侧图片多选，或点上方「全选本页」")
                                            .text_sm()
                                            .text_color(p.t3);
                                    }
                                } else if let Some(sel) = selected_item {
                                    if let Some(bmp) = thumbs.get(sticker_thumb_cache_key(sel.id)) {
                                        ui.row()
                                            .style(Style::row().w_fill().justify_center())
                                            .children(|ui| {
                                                ui.image(&bmp)
                                                    .size(detail_preview_sz, detail_preview_sz);
                                            });
                                    }
                                    ui.text(format!(
                                        "{} · {}×{} · {}",
                                        if sel.format.is_gif() {
                                            "GIF 动图"
                                        } else {
                                            "PNG"
                                        },
                                        sel.width,
                                        sel.height,
                                        format_bytes(sel.byte_size)
                                    ))
                                    .text_sm()
                                    .text_color(p.t3);

                                    ui.text("备注 / 搜索词").text_sm().text_color(p.t2);
                                    ui.text_input(&mut self.sticker_label_draft)
                                        .placeholder("如：猫猫 震惊 哈哈")
                                        .w_fill();
                                    if ui.button("保存备注").small().clicked() {
                                        save_label_req =
                                            Some((sel.id, self.sticker_label_draft.clone()));
                                    }

                                    ui.text("所属分组").text_sm().text_color(p.t2);
                                    let mut cur_pack = sel.pack_id;
                                    let pack_opts: Vec<(i64, &str)> = packs_snap
                                        .iter()
                                        .map(|pk| (pk.id, pk.name.as_str()))
                                        .collect();
                                    if ui.select(&mut cur_pack, &pack_opts).changed() {
                                        move_pack_req = Some((sel.id, cur_pack));
                                    }

                                    ui.spacer();
                                    ui.row()
                                        .style(Style::row().w_fill().gap(6.0))
                                        .children(|ui| {
                                            if ui
                                                .button("复制")
                                                .icon(IconName::Copy)
                                                .small()
                                                .clicked()
                                            {
                                                action = ManagerAction::CopySticker { id: sel.id };
                                            }
                                            if ui
                                                .button("删除")
                                                .icon(IconName::Trash)
                                                .danger()
                                                .small()
                                                .clicked()
                                            {
                                                delete_sticker_req = Some(sel.id);
                                            }
                                        });
                                } else {
                                    ui.text("点击左侧图片查看详情，或按住 ⌘ 多选批量处理")
                                        .text_sm()
                                        .text_color(p.t3);
                                }
                            });
                    });
            });

        if toggle_batch_mode {
            if batch_active {
                self.sticker_batch_mode = false;
                self.sticker_selected_ids.clear();
                self.sticker_batch_delete_confirm = false;
            } else {
                self.sticker_batch_mode = true;
                self.sticker_batch_delete_confirm = false;
            }
        }
        if let Some(id) = toggle_batch_id {
            self.sticker_batch_mode = true;
            self.sticker_batch_delete_confirm = false;
            if !self.sticker_selected_ids.remove(&id) {
                self.sticker_selected_ids.insert(id);
            }
        }
        if select_all_page {
            self.sticker_batch_mode = true;
            self.sticker_batch_delete_confirm = false;
            for item in &items_snap {
                self.sticker_selected_ids.insert(item.id);
            }
        }
        if clear_batch_selection {
            self.sticker_selected_ids.clear();
            self.sticker_batch_delete_confirm = false;
        }
        if let Some(pack_id) = batch_move_pack_req {
            let ids: Vec<i64> = self.sticker_selected_ids.iter().copied().collect();
            match stickers.move_many_to_pack(&ids, pack_id) {
                Ok(n) => {
                    self.sticker_selected_ids.clear();
                    self.sticker_batch_delete_confirm = false;
                    self.toast_message = Some(format!("已移动 {n} 张表情到所选分组"));
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }
        if let Some(label) = batch_label_req {
            let ids: Vec<i64> = self.sticker_selected_ids.iter().copied().collect();
            match stickers.update_many_labels(&ids, &label) {
                Ok(n) => {
                    self.sticker_batch_label_draft.clear();
                    self.toast_message = Some(format!("已更新 {n} 张表情的备注"));
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }
        if batch_delete_exec {
            let ids: Vec<i64> = self.sticker_selected_ids.iter().copied().collect();
            match stickers.delete_many_stickers(&ids) {
                Ok(n) => {
                    for id in &ids {
                        thumbs.remove_item(-*id);
                    }
                    self.sticker_selected_ids.clear();
                    self.sticker_batch_delete_confirm = false;
                    self.sticker_selected_id = None;
                    self.toast_message = Some(format!("已批量删除 {n} 张表情"));
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }

        if let Some(name) = create_pack_name {
            match stickers.create_pack(&name) {
                Ok(pack) => {
                    self.new_pack_name.clear();
                    self.sticker_filter = StickerPackFilter::Pack(pack.id);
                    self.sticker_page_idx = 0;
                    self.toast_message = Some(format!("已创建分组「{}」", pack.name));
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }
        if let Some((pid, new_name)) = rename_pack_req {
            match stickers.rename_pack(pid, &new_name) {
                Ok(()) => {
                    self.toast_message = Some("分组已重命名".to_string());
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }
        if let Some(pid) = delete_pack_req {
            match stickers.delete_pack(pid) {
                Ok(()) => {
                    self.sticker_filter = StickerPackFilter::All;
                    self.sticker_page_idx = 0;
                    self.toast_message = Some("已删除分组（表情已移入其他分组）".to_string());
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }
        if let Some((sid, lbl)) = select_sticker {
            self.sticker_selected_id = Some(sid);
            self.sticker_label_draft = lbl;
        }
        if let Some((sid, lbl)) = save_label_req {
            match stickers.update_label(sid, &lbl) {
                Ok(()) => {
                    self.toast_message = Some("备注已保存".to_string());
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }
        if let Some((sid, pid)) = move_pack_req {
            match stickers.move_to_pack(sid, pid) {
                Ok(()) => {
                    self.toast_message = Some("已切换分组".to_string());
                    need_reload = true;
                }
                Err(err) => self.toast_message = Some(err),
            }
        }
        if let Some(sid) = delete_sticker_req {
            match stickers.delete_sticker(sid) {
                Ok(true) => {
                    thumbs.remove_item(-sid);
                    self.sticker_selected_id = None;
                    self.toast_message = Some("已删除该表情".to_string());
                    need_reload = true;
                }
                Ok(false) => {}
                Err(err) => self.toast_message = Some(err),
            }
        }
        if let Some(flt) = switch_filter {
            self.sticker_filter = flt;
            self.sticker_page_idx = 0;
            need_reload = true;
        }
        if let Some(pg) = next_page {
            self.sticker_page_idx = pg;
            need_reload = true;
        }
        if self.sticker_query != self.sticker_last_query {
            self.sticker_page_idx = 0;
            need_reload = true;
        }
        if need_reload {
            self.reload_stickers(stickers, thumbs);
        }

        action
    }

    fn render_storage_tab(&mut self, ui: &mut Ui<'_>, p: InkPalette) -> ManagerAction {
        #[allow(unused_mut)]
        let mut action = ManagerAction::None;
        let mut dirty = false;
        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );

        if let Some([path, ..]) = ui.file_dialog_result("import_exchange_json") {
            action = ManagerAction::PreviewExchangeImport(path.clone());
        }
        if let Some([path, ..]) = ui.file_dialog_result("export_exchange_json") {
            action = ManagerAction::ExportExchange {
                path: path.clone(),
                include_images: self.export_include_images,
            };
        }
        if let Some([path, ..]) = ui.file_dialog_result("save_exchange_template") {
            action = ManagerAction::SaveExchangeTemplate(path.clone());
        }

        ui.scroll()
            .fill()
            .style(
                Style::column()
                    .fill()
                    .px(24.0)
                    .pt(8.0)
                    .pb(24.0)
                    .gap(18.0)
                    .bg(p.s3),
            )
            .children(|ui| {
                // Clean tonal stats row (no bordered cards)
                ui.row()
                    .style(Style::row().w_fill().gap(12.0))
                    .children(|ui| {
                        stat_tile(
                            ui,
                            p,
                            card_bg,
                            "总记录",
                            format!("{} 条", self.stats.total_items),
                        );
                        stat_tile(
                            ui,
                            p,
                            card_bg,
                            "收藏保护",
                            format!("{} 条", self.stats.pinned_items),
                        );
                        stat_tile(
                            ui,
                            p,
                            card_bg,
                            "图片数量",
                            format!("{} 张", self.stats.image_items),
                        );
                        stat_tile(
                            ui,
                            p,
                            card_bg,
                            "总磁盘占用",
                            format_bytes(self.stats.total_disk_bytes()),
                        );
                    });

                // Capture type switches
                ui.column()
                    .style(
                        Style::column()
                            .w_fill()
                            .p(14.0)
                            .gap(10.0)
                            .bg(card_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        ui.text("采集内容").font_medium().text_color(p.t2);
                        if ui
                            .switch(&mut self.settings_draft.save_text, "文本与链接")
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui
                            .switch(&mut self.settings_draft.save_images, "图片与截图")
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui
                            .switch(&mut self.settings_draft.save_files, "文件引用")
                            .changed()
                        {
                            dirty = true;
                        }
                    });

                // Quota limits
                ui.column()
                    .style(
                        Style::column()
                            .w_fill()
                            .p(14.0)
                            .gap(10.0)
                            .bg(card_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        ui.text("容量上限").font_medium().text_color(p.t2);
                        ui.row()
                            .style(Style::row().w_fill().items_center().justify_between())
                            .children(|ui| {
                                ui.text("非收藏最大条数").text_color(p.t1);
                                let mut v = self.settings_draft.max_items;
                                let mut item_opts: Vec<(usize, String)> = vec![
                                    (100, "100 条".to_string()),
                                    (500, "500 条".to_string()),
                                    (2000, "2000 条".to_string()),
                                    (10_000, "10000 条".to_string()),
                                    (100_000, "10 万条".to_string()),
                                ];
                                if !item_opts.iter().any(|(val, _)| *val == v) {
                                    item_opts.push((v, format!("{v} 条")));
                                    item_opts.sort_by_key(|(val, _)| *val);
                                }
                                let item_refs: Vec<(usize, &str)> = item_opts
                                    .iter()
                                    .map(|(val, l)| (*val, l.as_str()))
                                    .collect();
                                if ui.select(&mut v, &item_refs).changed() {
                                    self.settings_draft.max_items = v;
                                    dirty = true;
                                }
                            });
                        ui.row()
                            .style(Style::row().w_fill().items_center().justify_between())
                            .children(|ui| {
                                ui.text("保留天数").text_color(p.t1);
                                let mut d = self.settings_draft.retention_days;
                                if ui
                                    .select(
                                        &mut d,
                                        &[
                                            (7, "7 天"),
                                            (14, "14 天"),
                                            (30, "30 天"),
                                            (90, "90 天"),
                                            (365, "365 天"),
                                        ],
                                    )
                                    .changed()
                                {
                                    self.settings_draft.retention_days = d;
                                    dirty = true;
                                }
                            });
                        ui.row()
                            .style(Style::row().w_fill().items_center().justify_between())
                            .children(|ui| {
                                ui.text("总磁盘上限").text_color(p.t1);
                                let mut mb = self.settings_draft.max_disk_mb;
                                let mut disk_opts: Vec<(u64, String)> = vec![
                                    (128, "128 MB".to_string()),
                                    (512, "512 MB".to_string()),
                                    (1024, "1 GB".to_string()),
                                    (4096, "4 GB".to_string()),
                                    (10240, "10 GB".to_string()),
                                ];
                                if !disk_opts.iter().any(|(val, _)| *val == mb) {
                                    let label = if mb >= 1024 && mb.is_multiple_of(1024) {
                                        format!("{} GB", mb / 1024)
                                    } else {
                                        format!("{mb} MB")
                                    };
                                    disk_opts.push((mb, label));
                                    disk_opts.sort_by_key(|(val, _)| *val);
                                }
                                let disk_refs: Vec<(u64, &str)> = disk_opts
                                    .iter()
                                    .map(|(val, l)| (*val, l.as_str()))
                                    .collect();
                                if ui.select(&mut mb, &disk_refs).changed() {
                                    self.settings_draft.max_disk_mb = mb;
                                    dirty = true;
                                }
                            });
                        ui.row()
                            .style(Style::row().w_fill().items_center().justify_between())
                            .children(|ui| {
                                ui.text("单条大小上限").text_color(p.t1);
                                let mut item_mb = self.settings_draft.max_item_mb;
                                if ui
                                    .select(
                                        &mut item_mb,
                                        &[(5, "5 MB"), (10, "10 MB"), (20, "20 MB"), (50, "50 MB")],
                                    )
                                    .changed()
                                {
                                    self.settings_draft.max_item_mb = item_mb;
                                    dirty = true;
                                }
                            });
                        if let Some(evict_n) = self.pending_eviction_preview {
                            if evict_n > 0 {
                                status_banner(
                                    ui,
                                    p,
                                    IconName::Info,
                                    &format!("当前配额预计清理 {evict_n} 条旧记录"),
                                    false,
                                );
                            }
                        }
                    });

                // Data import & export (cliply.exchange.v1 JSON)
                let mut clear_import_preview = false;
                let mut confirm_import_path: Option<PathBuf> = None;
                ui.column()
                    .style(
                        Style::column()
                            .w_fill()
                            .p(14.0)
                            .gap(10.0)
                            .bg(card_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        ui.text("导入与导出").font_medium().text_color(p.t2);
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.row()
                                    .style(Style::row().flex_wrap().items_center().gap(8.0))
                                    .children(|ui| {
                                        if ui
                                            .button("导入数据")
                                            .icon(IconName::Upload)
                                            .small()
                                            .clicked()
                                        {
                                            ui.show_file_dialog(
                                                "import_exchange_json",
                                                FileDialog::open_file()
                                                    .title("选择 Cliply 通用数据文件")
                                                    .filter("JSON 文件", &["json"]),
                                            );
                                        }
                                        if ui
                                            .button("导出备份")
                                            .icon(IconName::Download)
                                            .small()
                                            .clicked()
                                        {
                                            ui.show_file_dialog(
                                                "export_exchange_json",
                                                FileDialog::save_file()
                                                    .title("导出 Cliply 备份")
                                                    .file_name("cliply-backup.json")
                                                    .filter("JSON 文件", &["json"]),
                                            );
                                        }
                                        if ui
                                            .button("保存模板")
                                            .icon(IconName::FileJson)
                                            .ghost()
                                            .small()
                                            .clicked()
                                        {
                                            ui.show_file_dialog(
                                                "save_exchange_template",
                                                FileDialog::save_file()
                                                    .title("保存通用导入模板")
                                                    .file_name("cliply-template.json")
                                                    .filter("JSON 文件", &["json"]),
                                            );
                                        }
                                    });
                                let _ = ui.switch(&mut self.export_include_images, "导出包含图片");
                            });

                        if let Some(ref preview) = self.pending_import_preview {
                            render_import_preview_strip(
                                ui,
                                p,
                                preview,
                                &mut confirm_import_path,
                                &mut clear_import_preview,
                            );
                        }
                    });
                if clear_import_preview {
                    self.pending_import_preview = None;
                } else if let Some(path) = confirm_import_path {
                    action = ManagerAction::ConfirmExchangeImport(path);
                }

                // Maintenance actions
                ui.row()
                    .style(
                        Style::row()
                            .w_fill()
                            .flex_wrap()
                            .items_center()
                            .gap_x(10.0)
                            .gap_y(6.0),
                    )
                    .children(|ui| {
                        if ui
                            .button("清理缩略图缓存")
                            .icon(IconName::Refresh)
                            .small()
                            .clicked()
                        {
                            action = ManagerAction::PurgeThumbs;
                        }
                        if ui
                            .button("打开数据目录")
                            .icon(IconName::FolderOpen)
                            .ghost()
                            .small()
                            .clicked()
                        {
                            action = ManagerAction::OpenDataDir;
                        }
                        ui.text(format!(
                            "原件 {} · 缩略图 {} · 数据库 {}",
                            format_bytes(self.stats.blobs_bytes),
                            format_bytes(self.stats.thumbs_bytes),
                            format_bytes(self.stats.db_bytes),
                        ))
                        .text_sm()
                        .text_color(p.t3);
                    });
            });

        if !matches!(action, ManagerAction::None) {
            return action;
        }
        if dirty {
            return ManagerAction::UpdateSettings(Box::new(self.settings_draft.clone()));
        }
        action
    }

    #[allow(clippy::too_many_arguments)]
    fn render_onboarding(
        &mut self,
        ui: &mut Ui<'_>,
        p: InkPalette,
        ax_trusted: bool,
        bar_left: f32,
        bar_right: f32,
        top_bar_h: f32,
        top_bar_pad_b: f32,
    ) -> ManagerAction {
        let mut action = ManagerAction::None;
        let mut dirty = false;
        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );
        #[cfg(target_os = "windows")]
        let is_translucent = self.settings_draft.uses_transparent_window();

        if let Some([path, ..]) = ui.file_dialog_result("onboarding_import_json") {
            action = ManagerAction::PreviewExchangeImport(path.clone());
        }
        if let Some([path, ..]) = ui.file_dialog_result("onboarding_save_template") {
            action = ManagerAction::SaveExchangeTemplate(path.clone());
        }

        let step = self.onboarding_step.min(2);
        let mut clear_import_preview = false;
        let mut confirm_import_path: Option<PathBuf> = None;

        ui.column()
            .style(Style::column().fill().bg(p.s3))
            .children(|ui| {
                // Integrated draggable title bar
                ui.row()
                    .style(
                        Style::row()
                            .w_fill()
                            .h(top_bar_h)
                            .pb(top_bar_pad_b)
                            .items_center()
                            .justify_between()
                            .pl(bar_left.max(16.0))
                            .pr(bar_right.max(16.0))
                            .bg(p.s3),
                    )
                    .drag_window()
                    .children(|ui| {
                        ui.row()
                            .style(Style::row().items_center().gap(8.0))
                            .children(|ui| {
                                ui.icon(IconName::Clipboard).size(15.0).text_color(p.zhu);
                                ui.text("Cliply").font_medium().text_color(p.t1);
                            });
                        ui.row()
                            .style(Style::row().items_center().gap(6.0))
                            .children(|ui| {
                                ui.text(format!("{} / 3", step + 1))
                                    .text_sm()
                                    .text_color(p.t3);
                                #[cfg(target_os = "windows")]
                                if is_translucent {
                                    render_win_caption_buttons(ui);
                                }
                            });
                    });

                // Centered onboarding content
                ui.column()
                    .style(
                        Style::column()
                            .fill()
                            .items_center()
                            .justify_center()
                            .px(32.0)
                            .pb(28.0),
                    )
                    .children(|ui| {
                        ui.column()
                            .style(Style::column().w(480.0).gap(16.0))
                            .children(|ui| {
                                let step_title = match step {
                                    0 => "快速就绪",
                                    1 => "基础偏好",
                                    _ => "导入已有数据",
                                };
                                ui.text(step_title)
                                    .font_semibold()
                                    .text_color(p.t1);

                                ui.column()
                                    .style(
                                        Style::column()
                                            .w_fill()
                                            .p(18.0)
                                            .gap(12.0)
                                            .bg(card_bg)
                                            .rounded(12.0),
                                    )
                                    .children(|ui| match step {
                                        0 => {
                                            #[cfg(target_os = "macos")]
                                            ui.row()
                                                .style(
                                                    Style::row()
                                                        .w_fill()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap(8.0),
                                                )
                                                .children(|ui| {
                                                    ui.row()
                                                        .style(Style::row().items_center().gap(6.0))
                                                        .children(|ui| {
                                                            ui.icon(if ax_trusted {
                                                                IconName::ShieldCheck
                                                            } else {
                                                                IconName::Lock
                                                            })
                                                            .size(15.0)
                                                            .text_color(if ax_trusted {
                                                                p.pine
                                                            } else {
                                                                p.zhu
                                                            });
                                                            ui.text(if ax_trusted {
                                                                "辅助功能已授权"
                                                            } else {
                                                                "辅助功能未授权"
                                                            })
                                                            .text_color(p.t1);
                                                        });
                                                    if !ax_trusted {
                                                        ui.row()
                                                            .style(Style::row().gap(6.0))
                                                            .children(|ui| {
                                                                if ui
                                                                    .button("请求授权")
                                                                    .small()
                                                                    .clicked()
                                                                {
                                                                    action = ManagerAction::RequestAccessibility;
                                                                }
                                                                if ui
                                                                    .button("打开设置")
                                                                    .ghost()
                                                                    .small()
                                                                    .clicked()
                                                                {
                                                                    action = ManagerAction::OpenAccessibilitySettings;
                                                                }
                                                            });
                                                    }
                                                });
                                            #[cfg(not(target_os = "macos"))]
                                            {
                                                let _ = ax_trusted;
                                            }
                                            ui.row()
                                                .style(
                                                    Style::row()
                                                        .w_fill()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap(10.0),
                                                )
                                                .children(|ui| {
                                                    ui.text("快选弹窗").text_color(p.t1);
                                                    if shortcut_recorder(
                                                        ui,
                                                        p,
                                                        &mut self.recording_shortcut,
                                                        RecordingShortcut::Picker,
                                                        &mut self.settings_draft.picker_shortcut,
                                                        "mod-shift-v",
                                                    ) {
                                                        dirty = true;
                                                    }
                                                });
                                        }
                                        1 => {
                                            if ui
                                                .switch(
                                                    &mut self.settings_draft.launch_at_login,
                                                    "登录时自动启动",
                                                )
                                                .changed()
                                            {
                                                dirty = true;
                                            }
                                            if ui
                                                .switch(
                                                    &mut self.settings_draft.show_image_preview,
                                                    "列表显示图片预览",
                                                )
                                                .changed()
                                            {
                                                dirty = true;
                                            }
                                            if ui
                                                .switch(
                                                    &mut self.settings_draft.auto_paste,
                                                    "回车自动粘贴",
                                                )
                                                .changed()
                                            {
                                                dirty = true;
                                            }
                                        }
                                        _ => {
                                            ui.row()
                                                .style(Style::row().w_fill().items_center().gap(8.0))
                                                .children(|ui| {
                                                    if ui
                                                        .button("选择 JSON 文件")
                                                        .icon(IconName::Upload)
                                                        .primary()
                                                        .small()
                                                        .clicked()
                                                    {
                                                        ui.show_file_dialog(
                                                            "onboarding_import_json",
                                                            FileDialog::open_file()
                                                                .title("选择 Cliply 通用数据文件")
                                                                .filter("JSON 文件", &["json"]),
                                                        );
                                                    }
                                                    if ui
                                                        .button("保存模板")
                                                        .icon(IconName::FileJson)
                                                        .ghost()
                                                        .small()
                                                        .clicked()
                                                    {
                                                        ui.show_file_dialog(
                                                            "onboarding_save_template",
                                                            FileDialog::save_file()
                                                                .title("保存通用导入模板")
                                                                .file_name("cliply-template.json")
                                                                .filter("JSON 文件", &["json"]),
                                                        );
                                                    }
                                                });
                                            if let Some(ref preview) = self.pending_import_preview {
                                                render_import_preview_strip(
                                                    ui,
                                                    p,
                                                    preview,
                                                    &mut confirm_import_path,
                                                    &mut clear_import_preview,
                                                );
                                            }
                                        }
                                    });

                                ui.row()
                                    .style(
                                        Style::row()
                                            .w_fill()
                                            .items_center()
                                            .justify_between()
                                            .gap(8.0),
                                    )
                                    .children(|ui| {
                                        if ui.button("跳过").ghost().small().clicked() {
                                            action = ManagerAction::CompleteOnboarding;
                                        }
                                        ui.row()
                                            .style(Style::row().items_center().gap(8.0))
                                            .children(|ui| {
                                                if step > 0
                                                    && ui
                                                        .button("上一步")
                                                        .ghost()
                                                        .small()
                                                        .clicked()
                                                {
                                                    self.onboarding_step = step - 1;
                                                }
                                                if step < 2 {
                                                    if ui
                                                        .button("下一步")
                                                        .primary()
                                                        .small()
                                                        .clicked()
                                                    {
                                                        self.onboarding_step = step + 1;
                                                    }
                                                } else if ui
                                                    .button("开始使用")
                                                    .primary()
                                                    .small()
                                                    .clicked()
                                                {
                                                    action = ManagerAction::CompleteOnboarding;
                                                }
                                            });
                                    });
                            });
                    });
            });

        if clear_import_preview {
            self.pending_import_preview = None;
        } else if let Some(path) = confirm_import_path {
            action = ManagerAction::ConfirmExchangeImport(path);
        }

        if !matches!(action, ManagerAction::None) {
            return action;
        }
        if dirty {
            return ManagerAction::UpdateSettings(Box::new(self.settings_draft.clone()));
        }
        action
    }

    fn render_settings_tab(&mut self, ui: &mut Ui<'_>, p: InkPalette) -> ManagerAction {
        let mut action = ManagerAction::None;
        let mut dirty = false;
        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );

        if let Some([path, ..]) = ui.file_dialog_result("upload_custom_font") {
            action = ManagerAction::ImportFont(path.clone());
        }

        ui.scroll()
            .fill()
            .style(
                Style::column()
                    .fill()
                    .px(24.0)
                    .pt(8.0)
                    .pb(24.0)
                    .gap(16.0)
                    .bg(p.s3),
            )
            .children(|ui| {
                // Appearance & font
                ui.column()
                    .style(
                        Style::column()
                            .w_fill()
                            .p(14.0)
                            .gap(10.0)
                            .bg(card_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        ui.text("外观与显示").font_medium().text_color(p.t2);
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("面板外观").text_color(p.t1);
                                let mut style = self.settings_draft.panel_style;
                                if ui.segmented(&mut style).small().children(|g| {
                                    g.item(PanelStyle::Inkstone, "砚石实色");
                                    g.item(PanelStyle::PureWhite, "纯净白");
                                    g.item(
                                        PanelStyle::LiquidGlass,
                                        if cfg!(target_os = "macos") {
                                            "液态玻璃"
                                        } else if cfg!(target_os = "linux") {
                                            "半透明通透"
                                        } else {
                                            "毛玻璃通透"
                                        },
                                    );
                                }) {
                                    self.settings_draft.panel_style = style;
                                    dirty = true;
                                }
                            });
                        if self.settings_draft.panel_style != PanelStyle::PureWhite {
                            ui.row()
                                .style(
                                    Style::row()
                                        .w_fill()
                                        .items_center()
                                        .justify_between()
                                        .gap(10.0),
                                )
                                .children(|ui| {
                                    ui.text("主题颜色").text_color(p.t1);
                                    let mut mode = self.settings_draft.theme_mode;
                                    if ui.segmented(&mut mode).small().children(|g| {
                                        g.item(ThemeMode::System, "跟随系统");
                                        g.item(ThemeMode::Light, "浅色");
                                        g.item(ThemeMode::Dark, "深色");
                                    }) {
                                        self.settings_draft.theme_mode = mode;
                                        dirty = true;
                                    }
                                });
                        }
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("不透明度").text_color(p.t1);
                                ui.row()
                                    .style(Style::row().items_center().gap(10.0))
                                    .children(|ui| {
                                        let slider_resp = ui
                                            .slider(
                                                &mut self.settings_draft.window_opacity,
                                                MIN_WINDOW_OPACITY..=MAX_WINDOW_OPACITY,
                                            )
                                            .step(WINDOW_OPACITY_STEP)
                                            .w(160.0)
                                            .response();
                                        if slider_resp.changed() && slider_resp.pressed() {
                                            self.opacity_dragging = true;
                                            action = ManagerAction::PreviewOpacity(
                                                self.settings_draft.window_opacity,
                                            );
                                        } else if (slider_resp.released() && self.opacity_dragging)
                                            || (slider_resp.changed() && !slider_resp.pressed())
                                        {
                                            self.opacity_dragging = false;
                                            dirty = true;
                                        } else if slider_resp.released() {
                                            self.opacity_dragging = false;
                                        }
                                        ui.row()
                                            .style(Style::row().w(38.0).justify_end())
                                            .children(|ui| {
                                                ui.text(format!(
                                                    "{}%",
                                                    self.settings_draft.window_opacity
                                                ))
                                                .text_sm()
                                                .text_color(p.t2);
                                            });
                                    });
                            });
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("界面字体").text_color(p.t1);
                                ui.row()
                                    .style(Style::row().items_center().gap(6.0))
                                    .children(|ui| {
                                        let mut font_items: Vec<(String, String)> =
                                            vec![(String::new(), "系统默认".to_string())];
                                        for entry in &self.custom_fonts {
                                            font_items.push((
                                                entry.file_name.clone(),
                                                entry.display_name.clone(),
                                            ));
                                        }
                                        let mut selected = self
                                            .settings_draft
                                            .custom_font
                                            .clone()
                                            .unwrap_or_default();
                                        if !selected.is_empty()
                                            && !font_items.iter().any(|(v, _)| v == &selected)
                                        {
                                            font_items.push((selected.clone(), selected.clone()));
                                        }
                                        let refs: Vec<(String, &str)> = font_items
                                            .iter()
                                            .map(|(v, l)| (v.clone(), l.as_str()))
                                            .collect();
                                        if ui.select(&mut selected, &refs).changed() {
                                            self.settings_draft.custom_font =
                                                (!selected.is_empty()).then_some(selected);
                                            dirty = true;
                                        }
                                        if ui
                                            .button("上传字体")
                                            .icon(IconName::Upload)
                                            .small()
                                            .clicked()
                                        {
                                            ui.show_file_dialog(
                                                "upload_custom_font",
                                                FileDialog::open_file()
                                                    .title("选择字体文件")
                                                    .filter("字体文件", &["ttf", "otf", "ttc"]),
                                            );
                                        }
                                        if let Some(cur) = self.settings_draft.custom_font.clone() {
                                            if ui
                                                .button("")
                                                .icon(IconName::Trash)
                                                .icon_only()
                                                .ghost()
                                                .small()
                                                .tooltip("删除当前字体")
                                                .clicked()
                                            {
                                                action = ManagerAction::DeleteFont(cur);
                                            }
                                        }
                                    });
                            });
                        if ui
                            .switch(
                                &mut self.settings_draft.show_image_preview,
                                "列表显示图片预览",
                            )
                            .changed()
                        {
                            dirty = true;
                        }
                    });

                // Shortcuts & behavior
                ui.column()
                    .style(
                        Style::column()
                            .w_fill()
                            .p(14.0)
                            .gap(10.0)
                            .bg(card_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        ui.text("快捷键与行为").font_medium().text_color(p.t2);
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("快选弹窗").text_color(p.t1);
                                if shortcut_recorder(
                                    ui,
                                    p,
                                    &mut self.recording_shortcut,
                                    RecordingShortcut::Picker,
                                    &mut self.settings_draft.picker_shortcut,
                                    "mod-shift-v",
                                ) {
                                    dirty = true;
                                }
                            });
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("管理面板").text_color(p.t1);
                                if shortcut_recorder(
                                    ui,
                                    p,
                                    &mut self.recording_shortcut,
                                    RecordingShortcut::Manager,
                                    &mut self.settings_draft.manager_shortcut,
                                    "mod-alt-v",
                                ) {
                                    dirty = true;
                                }
                            });
                        #[cfg(target_os = "macos")]
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("表情面板").text_color(p.t1);
                                if shortcut_recorder(
                                    ui,
                                    p,
                                    &mut self.recording_shortcut,
                                    RecordingShortcut::StickerPicker,
                                    &mut self.settings_draft.sticker_shortcut,
                                    "mod-shift-e",
                                ) {
                                    dirty = true;
                                }
                            });
                        #[cfg(target_os = "macos")]
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("秒收剪贴板图片为表情").text_color(p.t1);
                                if shortcut_recorder(
                                    ui,
                                    p,
                                    &mut self.recording_shortcut,
                                    RecordingShortcut::QuickSaveSticker,
                                    &mut self.settings_draft.quick_save_sticker_shortcut,
                                    "",
                                ) {
                                    dirty = true;
                                }
                            });
                        ui.row()
                            .style(Style::row().w_fill().items_center().justify_between())
                            .children(|ui| {
                                ui.text("托盘点击").text_color(p.t1);
                                let mut act = self.settings_draft.tray_click;
                                if ui
                                    .select(
                                        &mut act,
                                        &[
                                            (TrayClickAction::Picker, "打开快选弹窗"),
                                            (TrayClickAction::Manager, "打开管理面板"),
                                        ],
                                    )
                                    .changed()
                                {
                                    self.settings_draft.tray_click = act;
                                    dirty = true;
                                }
                            });
                        if ui
                            .switch(&mut self.settings_draft.auto_paste, "回车自动粘贴")
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui
                            .switch(&mut self.settings_draft.prefer_plain_text, "默认纯文本粘贴")
                            .changed()
                        {
                            dirty = true;
                        }
                        if ui
                            .switch(&mut self.settings_draft.launch_at_login, "登录时自动启动")
                            .changed()
                        {
                            dirty = true;
                        }
                    });

                // About & software updates
                let update_state = self.update_state.clone();
                let skipped_ver = self.settings_draft.skipped_update_version.clone();
                ui.column()
                    .style(
                        Style::column()
                            .w_fill()
                            .p(14.0)
                            .gap(10.0)
                            .bg(card_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        ui.text("关于与更新").font_medium().text_color(p.t2);
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.column().style(Style::column().gap(2.0)).children(|ui| {
                                    ui.text(format!("Cliply v{CURRENT_VERSION}"))
                                        .font_medium()
                                        .text_color(p.t1);
                                    match &update_state {
                                        UpdateCheckState::Idle => {
                                            ui.text("通过 GitHub Releases 检查更新")
                                                .text_sm()
                                                .text_color(p.t3);
                                        }
                                        UpdateCheckState::Checking => {
                                            ui.text("正在检查新版本…").text_sm().text_color(p.t2);
                                        }
                                        UpdateCheckState::UpToDate { checked_at_ms } => {
                                            ui.text(format!(
                                                "已是最新版本 · {}",
                                                format_relative_time(*checked_at_ms)
                                            ))
                                            .text_sm()
                                            .text_color(p.pine);
                                        }
                                        UpdateCheckState::Available(info) => {
                                            let skipped = skipped_ver.as_deref()
                                                == Some(info.version.as_str());
                                            let status = if skipped {
                                                format!("发现新版本 v{}（已跳过）", info.version)
                                            } else {
                                                format!("发现新版本 v{}", info.version)
                                            };
                                            ui.text(status).text_sm().text_color(if skipped {
                                                p.t3
                                            } else {
                                                p.zhu
                                            });
                                        }
                                        UpdateCheckState::Installing { info, stage } => {
                                            let status = match *stage {
                                                UpdateInstallStage::Downloading {
                                                    downloaded,
                                                    total,
                                                } => {
                                                    if total > 0 {
                                                        let pct = ((downloaded as f64
                                                            / total as f64)
                                                            * 100.0)
                                                            .clamp(0.0, 100.0);
                                                        format!(
                                                            "正在下载 v{} · {} / {} ({pct:.0}%)",
                                                            info.version,
                                                            format_bytes(downloaded),
                                                            format_bytes(total),
                                                        )
                                                    } else {
                                                        format!(
                                                            "正在下载 v{} · {}",
                                                            info.version,
                                                            format_bytes(downloaded),
                                                        )
                                                    }
                                                }
                                                UpdateInstallStage::Verifying => {
                                                    format!("正在校验 v{} 完整性…", info.version)
                                                }
                                                UpdateInstallStage::Installing => {
                                                    format!("正在准备安装 v{}…", info.version)
                                                }
                                                UpdateInstallStage::Restarting => {
                                                    format!("正在替换并重启到 v{}…", info.version)
                                                }
                                            };
                                            ui.text(status).text_sm().text_color(p.zhu);
                                        }
                                        UpdateCheckState::Failed(err) => {
                                            ui.text(err.as_str()).text_sm().text_color(p.danger);
                                        }
                                    }
                                });
                                if matches!(update_state, UpdateCheckState::Checking) {
                                    ui.text("检查中…").text_sm().text_color(p.t3);
                                } else if matches!(
                                    update_state,
                                    UpdateCheckState::Installing { .. }
                                ) {
                                    ui.text("更新中…").text_sm().text_color(p.t3);
                                } else if ui
                                    .button("检查更新")
                                    .icon(IconName::Refresh)
                                    .small()
                                    .clicked()
                                {
                                    action = ManagerAction::CheckUpdates;
                                }
                            });

                        if ui
                            .switch(
                                &mut self.settings_draft.auto_check_updates,
                                "启动时自动检查更新（每 24 小时）",
                            )
                            .changed()
                        {
                            dirty = true;
                        }

                        if let UpdateCheckState::Available(info) = &update_state {
                            let is_skipped = skipped_ver.as_deref() == Some(info.version.as_str());
                            let can_in_app = info.supports_in_app_update();
                            ui.row()
                                .style(
                                    Style::row()
                                        .w_fill()
                                        .flex_wrap()
                                        .p(10.0)
                                        .items_center()
                                        .justify_between()
                                        .gap(10.0)
                                        .bg(p.s3)
                                        .rounded(8.0),
                                )
                                .children(|ui| {
                                    ui.column()
                                        .style(Style::column().min_w(180.0).gap(2.0))
                                        .children(|ui| {
                                            ui.text(format!("新版本 {}", info.tag_name))
                                                .font_medium()
                                                .text_color(p.t1);
                                            if !info.summary.is_empty() {
                                                ui.text(info.summary.as_str())
                                                    .text_sm()
                                                    .text_color(p.t2);
                                            }
                                        });
                                    ui.row()
                                        .style(Style::row().flex_wrap().items_center().gap(6.0))
                                        .children(|ui| {
                                            if !is_skipped
                                                && ui.button("跳过此版本").ghost().small().clicked()
                                            {
                                                action = ManagerAction::SkipUpdateVersion(
                                                    info.version.clone(),
                                                );
                                            }
                                            if can_in_app {
                                                if ui
                                                    .button("浏览器下载")
                                                    .icon(IconName::ExternalLink)
                                                    .icon_only()
                                                    .ghost()
                                                    .small()
                                                    .clicked()
                                                {
                                                    action = ManagerAction::OpenUpdateRelease(
                                                        info.release_url.clone(),
                                                    );
                                                }
                                                if ui
                                                    .button("立即更新")
                                                    .icon(IconName::Download)
                                                    .primary()
                                                    .small()
                                                    .clicked()
                                                {
                                                    action = ManagerAction::StartUpdateInstall;
                                                }
                                            } else if ui
                                                .button("前往下载")
                                                .icon(IconName::ExternalLink)
                                                .primary()
                                                .small()
                                                .clicked()
                                            {
                                                action = ManagerAction::OpenUpdateRelease(
                                                    info.release_url.clone(),
                                                );
                                            }
                                        });
                                });
                        } else if let UpdateCheckState::Installing { info, stage } = &update_state {
                            let progress_fraction: Option<f64> = match *stage {
                                UpdateInstallStage::Downloading { downloaded, total }
                                    if total > 0 =>
                                {
                                    Some((downloaded as f64 / total as f64).clamp(0.0, 1.0))
                                }
                                UpdateInstallStage::Downloading { .. }
                                | UpdateInstallStage::Verifying
                                | UpdateInstallStage::Installing
                                | UpdateInstallStage::Restarting => None,
                            };
                            let can_cancel = matches!(
                                stage,
                                UpdateInstallStage::Downloading { .. }
                                    | UpdateInstallStage::Verifying
                            );
                            ui.column()
                                .style(
                                    Style::column()
                                        .w_fill()
                                        .p(10.0)
                                        .gap(8.0)
                                        .bg(p.s3)
                                        .rounded(8.0),
                                )
                                .children(|ui| {
                                    ui.row()
                                        .style(
                                            Style::row()
                                                .w_fill()
                                                .items_center()
                                                .justify_between()
                                                .gap(8.0),
                                        )
                                        .children(|ui| {
                                            ui.text(format!("正在更新至 {}", info.tag_name))
                                                .font_medium()
                                                .text_color(p.t1);
                                            if can_cancel
                                                && ui
                                                    .button("取消")
                                                    .icon(IconName::Close)
                                                    .ghost()
                                                    .small()
                                                    .clicked()
                                            {
                                                action = ManagerAction::CancelUpdateInstall;
                                            }
                                        });
                                    let _ = ui.progress(progress_fraction);
                                });
                        }
                    });
            });

        if !matches!(action, ManagerAction::None) {
            return action;
        }
        if dirty {
            return ManagerAction::UpdateSettings(Box::new(self.settings_draft.clone()));
        }
        ManagerAction::None
    }

    fn render_privacy_tab(
        &mut self,
        ui: &mut Ui<'_>,
        p: InkPalette,
        ax_trusted: bool,
    ) -> ManagerAction {
        #[allow(unused_mut)]
        let mut action = ManagerAction::None;
        let mut dirty = false;
        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );

        ui.scroll()
            .fill()
            .style(Style::column().fill().px(24.0).pt(8.0).pb(24.0).gap(16.0).bg(p.s3))
            .children(|ui| {
                // Accessibility / auto-paste status
                ui.column()
                    .style(Style::column().w_fill().p(14.0).gap(8.0).bg(card_bg).rounded(10.0))
                    .children(|ui| {
                        #[cfg(target_os = "macos")]
                        ui.row()
                            .style(Style::row().w_fill().items_center().justify_between())
                            .children(|ui| {
                                ui.row()
                                    .style(Style::row().items_center().gap(6.0))
                                    .children(|ui| {
                                        ui.icon(if ax_trusted {
                                            IconName::ShieldCheck
                                        } else {
                                            IconName::Lock
                                        })
                                        .size(15.0)
                                        .text_color(if ax_trusted { p.pine } else { p.zhu });
                                        ui.text(if ax_trusted {
                                            "辅助功能已授权"
                                        } else {
                                            "辅助功能未授权"
                                        })
                                        .text_color(p.t1);
                                    });
                                if !ax_trusted {
                                    ui.row().style(Style::row().gap(6.0)).children(|ui| {
                                        if ui.button("请求授权").small().clicked() {
                                            action = ManagerAction::RequestAccessibility;
                                        }
                                        if ui.button("打开设置").ghost().small().clicked() {
                                            action = ManagerAction::OpenAccessibilitySettings;
                                        }
                                    });
                                }
                            });
                        #[cfg(target_os = "linux")]
                        {
                            ui.row()
                                .style(Style::row().items_center().gap(6.0))
                                .children(|ui| {
                                    ui.icon(if ax_trusted {
                                        IconName::ShieldCheck
                                    } else {
                                        IconName::Info
                                    })
                                    .size(15.0)
                                    .text_color(if ax_trusted { p.pine } else { p.zhu });
                                    ui.text(if ax_trusted {
                                        "X11 自动粘贴就绪"
                                    } else {
                                        "Wayland 仅复制模式"
                                    })
                                    .text_color(p.t1);
                                });
                        }
                        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                        {
                            let _ = ax_trusted;
                            ui.row()
                                .style(Style::row().items_center().gap(6.0))
                                .children(|ui| {
                                    ui.icon(IconName::ShieldCheck)
                                        .size(15.0)
                                        .text_color(p.pine);
                                    ui.text("自动粘贴就绪").text_color(p.t1);
                                });
                        }
                    });

                // Ignored apps
                ui.column()
                    .style(Style::column().w_fill().p(14.0).gap(8.0).bg(card_bg).rounded(10.0))
                    .children(|ui| {
                        ui.text("忽略应用").font_medium().text_color(p.t2);
                        ui.row()
                            .style(Style::row().w_fill().gap(8.0))
                            .children(|ui| {
                                ui.text_input(&mut self.new_bundle_id)
                                    .placeholder("如 com.example.app")
                                    .w_fill();
                                if ui.button("添加").small().clicked() {
                                    let val = self.new_bundle_id.trim().to_string();
                                    if !val.is_empty()
                                        && !self.settings_draft.ignored_bundle_ids.contains(&val)
                                    {
                                        self.settings_draft.ignored_bundle_ids.push(val);
                                        self.new_bundle_id.clear();
                                        dirty = true;
                                    }
                                }
                            });
                        let mut remove_idx: Option<usize> = None;
                        for (idx, bid) in self.settings_draft.ignored_bundle_ids.iter().enumerate() {
                            ui.row()
                                .style(Style::row().w_fill().items_center().justify_between().py(2.0))
                                .children(|ui| {
                                    ui.text(bid.as_str()).text_sm().text_color(p.t2);
                                    if ui
                                        .button("移除应用")
                                        .icon(IconName::Close)
                                        .icon_only()
                                        .ghost()
                                        .small()
                                        .tooltip("移除")
                                        .clicked()
                                    {
                                        remove_idx = Some(idx);
                                    }
                                });
                        }
                        if let Some(i) = remove_idx {
                            self.settings_draft.ignored_bundle_ids.remove(i);
                            dirty = true;
                        }
                    });

                // Ignored UTIs
                ui.column()
                    .style(Style::column().w_fill().p(14.0).gap(8.0).bg(card_bg).rounded(10.0))
                    .children(|ui| {
                        ui.text("忽略剪贴板类型")
                            .font_medium()
                            .text_color(p.t2);
                        ui.row()
                            .style(Style::row().w_fill().gap(8.0))
                            .children(|ui| {
                                ui.text_input(&mut self.new_uti)
                                    .placeholder("如 org.nspasteboard.ConcealedType")
                                    .w_fill();
                                if ui.button("添加").small().clicked() {
                                    let val = self.new_uti.trim().to_string();
                                    if !val.is_empty()
                                        && !self.settings_draft.ignored_utis.contains(&val)
                                    {
                                        self.settings_draft.ignored_utis.push(val);
                                        self.new_uti.clear();
                                        dirty = true;
                                    }
                                }
                            });
                        let mut remove_uti: Option<usize> = None;
                        for (idx, uti) in self.settings_draft.ignored_utis.iter().enumerate() {
                            ui.row()
                                .style(Style::row().w_fill().items_center().justify_between().py(2.0))
                                .children(|ui| {
                                    ui.text(uti.as_str()).text_sm().text_color(p.t2);
                                    if ui
                                        .button("移除剪贴板类型")
                                        .icon(IconName::Close)
                                        .icon_only()
                                        .ghost()
                                        .small()
                                        .tooltip("移除")
                                        .clicked()
                                    {
                                        remove_uti = Some(idx);
                                    }
                                });
                        }
                        if let Some(i) = remove_uti {
                            self.settings_draft.ignored_utis.remove(i);
                            dirty = true;
                        }
                        ui.text("提示：无标准敏感标记的普通文本无法自动识别为密码，请配合“暂停记录”或“忽略下一次复制”。")
                            .text_sm()
                            .text_color(p.t3);
                    });
            });

        if dirty {
            return ManagerAction::UpdateSettings(Box::new(self.settings_draft.clone()));
        }
        action
    }

    fn render_sync_tab(&mut self, ui: &mut Ui<'_>, p: InkPalette) -> ManagerAction {
        let mut action = ManagerAction::None;
        let mut dirty = false;
        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );

        let provider = self.settings_draft.sync.provider;
        let same_provider = self.sync_status.provider == provider;
        let is_connected = provider.is_enabled() && same_provider && self.sync_status.connected;
        if same_provider && self.sync_status.needs_password_unlock && !self.sync_pwd_editing {
            self.sync_pwd_editing = true;
        }

        ui.scroll()
            .fill()
            .style(
                Style::column()
                    .fill()
                    .px(24.0)
                    .pt(8.0)
                    .pb(24.0)
                    .gap(16.0)
                    .bg(p.s3),
            )
            .children(|ui| {
                // Card 1: Service selector & Account row
                ui.column()
                    .style(
                        Style::column()
                            .w_fill()
                            .p(14.0)
                            .gap(12.0)
                            .bg(card_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("同步服务").text_color(p.t1);
                                let mut prov = self.settings_draft.sync.provider;
                                if ui
                                    .select(
                                        &mut prov,
                                        &[
                                            (
                                                SyncProvider::LocalOnly,
                                                SyncProvider::LocalOnly.label_zh(),
                                            ),
                                            (
                                                SyncProvider::GoogleDrive,
                                                SyncProvider::GoogleDrive.label_zh(),
                                            ),
                                            (SyncProvider::ICloud, SyncProvider::ICloud.label_zh()),
                                        ],
                                    )
                                    .changed()
                                {
                                    self.settings_draft.sync.provider = prov;
                                    self.sync_status = SyncRuntimeSnapshot {
                                        provider: prov,
                                        ..Default::default()
                                    };
                                    self.sync_pwd_editing = false;
                                    self.sync_pwd_input_1.clear();
                                    self.sync_pwd_input_2.clear();
                                    self.pending_clear_cloud_confirm = false;
                                    dirty = true;
                                }
                            });

                        match provider {
                            SyncProvider::LocalOnly => {}
                            SyncProvider::GoogleDrive => {
                                if !is_connected {
                                    ui.row()
                                        .style(
                                            Style::row()
                                                .w_fill()
                                                .items_center()
                                                .justify_between()
                                                .gap(10.0),
                                        )
                                        .children(|ui| {
                                            let hint = if self.sync_status.authorizing {
                                                "正在等待浏览器完成授权…"
                                            } else {
                                                "未登录 Google 账号"
                                            };
                                            ui.text(hint).text_sm().text_color(p.t2);
                                            if !self.sync_status.authorizing
                                                && ui
                                                    .button("登录 Google 账号")
                                                    .icon(IconName::Cloud)
                                                    .primary()
                                                    .small()
                                                    .clicked()
                                            {
                                                action = ManagerAction::SyncConnectGoogle;
                                            }
                                        });
                                } else {
                                    let account_name = self
                                        .sync_status
                                        .account_label
                                        .as_deref()
                                        .unwrap_or("Google Drive");
                                    let (status_line, status_color) = sync_status_subtitle(
                                        self.settings_draft.sync.paused,
                                        &self.sync_status,
                                        p,
                                    );
                                    ui.row()
                                        .style(
                                            Style::row()
                                                .w_fill()
                                                .items_center()
                                                .justify_between()
                                                .gap(10.0),
                                        )
                                        .children(|ui| {
                                            ui.column().style(Style::column().gap(2.0)).children(
                                                |ui| {
                                                    ui.text(account_name)
                                                        .font_medium()
                                                        .text_color(p.t1);
                                                    ui.text(status_line)
                                                        .text_sm()
                                                        .text_color(status_color);
                                                },
                                            );
                                            ui.row()
                                                .style(Style::row().items_center().gap(6.0))
                                                .children(|ui| {
                                                    let sync_label = if self.sync_status.syncing {
                                                        "同步中…"
                                                    } else {
                                                        "立即同步"
                                                    };
                                                    if !self.sync_status.syncing
                                                        && ui
                                                            .button(sync_label)
                                                            .icon(IconName::Refresh)
                                                            .small()
                                                            .clicked()
                                                    {
                                                        action = ManagerAction::SyncNow;
                                                    } else if self.sync_status.syncing {
                                                        ui.text(sync_label)
                                                            .text_sm()
                                                            .text_color(p.t3);
                                                    }
                                                    if ui.button("退出").ghost().small().clicked()
                                                    {
                                                        action =
                                                            ManagerAction::SyncDisconnectGoogle;
                                                    }
                                                });
                                        });
                                }
                            }
                            SyncProvider::ICloud => {
                                if !is_connected {
                                    if same_provider {
                                        if let Some(err) = self.sync_status.last_error.as_deref() {
                                            ui.text(err).text_sm().text_color(p.danger);
                                        } else {
                                            ui.text("正在检测本机 iCloud 状态…")
                                                .text_sm()
                                                .text_color(p.t3);
                                        }
                                    } else {
                                        ui.text("正在检测本机 iCloud 状态…")
                                            .text_sm()
                                            .text_color(p.t3);
                                    }
                                } else {
                                    let (status_line, status_color) = sync_status_subtitle(
                                        self.settings_draft.sync.paused,
                                        &self.sync_status,
                                        p,
                                    );
                                    ui.row()
                                        .style(
                                            Style::row()
                                                .w_fill()
                                                .items_center()
                                                .justify_between()
                                                .gap(10.0),
                                        )
                                        .children(|ui| {
                                            ui.column().style(Style::column().gap(2.0)).children(
                                                |ui| {
                                                    ui.text("本机 iCloud")
                                                        .font_medium()
                                                        .text_color(p.t1);
                                                    ui.text(status_line)
                                                        .text_sm()
                                                        .text_color(status_color);
                                                },
                                            );
                                            if self.sync_status.syncing {
                                                ui.text("同步中…").text_sm().text_color(p.t3);
                                            } else if ui
                                                .button("立即同步")
                                                .icon(IconName::Refresh)
                                                .small()
                                                .clicked()
                                            {
                                                action = ManagerAction::SyncNow;
                                            }
                                        });
                                }
                            }
                        }

                        if !is_connected && same_provider {
                            if let Some(ref err) = self.sync_status.last_error {
                                if provider != SyncProvider::ICloud {
                                    ui.text(err.as_str()).text_sm().text_color(p.danger);
                                }
                            }
                        }
                    });

                if is_connected {
                    // Card 2: Sync scope (3 clean switches + pause)
                    ui.column()
                        .style(
                            Style::column()
                                .w_fill()
                                .p(14.0)
                                .gap(10.0)
                                .bg(card_bg)
                                .rounded(10.0),
                        )
                        .children(|ui| {
                            if ui
                                .switch(
                                    &mut self.settings_draft.sync.sync_pinned,
                                    "同步收藏文本与链接",
                                )
                                .changed()
                            {
                                dirty = true;
                            }
                            if ui
                                .switch(
                                    &mut self.settings_draft.sync.sync_history,
                                    "同步最近文本与链接（最近 200 条，单条 ≤ 128 KB）",
                                )
                                .changed()
                            {
                                dirty = true;
                            }
                            if ui
                                .switch(
                                    &mut self.settings_draft.sync.sync_images,
                                    "同步最近图片（最近 50 张，单张 ≤ 4 MB）",
                                )
                                .changed()
                            {
                                dirty = true;
                            }
                            if ui
                                .switch(&mut self.settings_draft.sync.paused, "暂停云同步")
                                .changed()
                            {
                                dirty = true;
                            }
                        });

                    // Card 3: Optional sync password protection (Scheme 1)
                    ui.column()
                        .style(
                            Style::column()
                                .w_fill()
                                .p(14.0)
                                .gap(10.0)
                                .bg(card_bg)
                                .rounded(10.0),
                        )
                        .children(|ui| {
                            ui.row()
                                .style(
                                    Style::row()
                                        .w_fill()
                                        .items_center()
                                        .justify_between()
                                        .gap(8.0),
                                )
                                .children(|ui| {
                                    let mut pwd_on = self.sync_status.password_enabled
                                        || self.settings_draft.sync.password_protected
                                        || self.sync_pwd_editing;
                                    if ui.switch(&mut pwd_on, "同步密码保护").changed() {
                                        if pwd_on {
                                            self.sync_pwd_editing = true;
                                        } else if self.sync_status.password_enabled
                                            || self.settings_draft.sync.password_protected
                                        {
                                            self.sync_pwd_editing = false;
                                            self.sync_pwd_input_1.clear();
                                            self.sync_pwd_input_2.clear();
                                            action = ManagerAction::SyncDisablePassword;
                                        } else {
                                            self.sync_pwd_editing = false;
                                            self.sync_pwd_input_1.clear();
                                            self.sync_pwd_input_2.clear();
                                        }
                                    }
                                    if self.sync_status.password_enabled && !self.sync_pwd_editing {
                                        ui.row()
                                            .style(Style::row().items_center().gap(8.0))
                                            .children(|ui| {
                                                ui.text("已开启").text_sm().text_color(p.pine);
                                                if ui.button("修改密码").ghost().small().clicked()
                                                {
                                                    self.sync_pwd_editing = true;
                                                }
                                            });
                                    }
                                });

                            if self.sync_pwd_editing {
                                ui.row()
                                    .style(Style::row().w_fill().gap(8.0))
                                    .children(|ui| {
                                        ui.text_input(&mut self.sync_pwd_input_1)
                                            .password()
                                            .placeholder("输入同步密码（至少 6 位）")
                                            .w_fill();
                                        ui.text_input(&mut self.sync_pwd_input_2)
                                            .password()
                                            .placeholder("再次确认密码")
                                            .w_fill();
                                    });
                                ui.row()
                                    .style(
                                        Style::row()
                                            .w_fill()
                                            .items_center()
                                            .justify_between()
                                            .gap(8.0),
                                    )
                                    .children(|ui| {
                                        ui.text("换设备登录同一账号后输入此密码即可解锁")
                                            .text_sm()
                                            .text_color(p.t3);
                                        ui.row().style(Style::row().gap(6.0)).children(|ui| {
                                            if ui.button("取消").ghost().small().clicked() {
                                                self.sync_pwd_editing = false;
                                                self.sync_pwd_input_1.clear();
                                                self.sync_pwd_input_2.clear();
                                            }
                                            if ui.button("启用加密").primary().small().clicked()
                                            {
                                                let p1 = self.sync_pwd_input_1.clone();
                                                let p2 = self.sync_pwd_input_2.clone();
                                                if p1.chars().count() < 6 {
                                                    self.toast_message =
                                                        Some("同步密码至少需要 6 位".to_string());
                                                } else if p1 != p2 {
                                                    self.toast_message =
                                                        Some("两次输入的密码不一致".to_string());
                                                } else {
                                                    action = ManagerAction::SyncEnablePassword(p1);
                                                }
                                            }
                                        });
                                    });
                            }
                        });

                    if let Some(ref err) = self.sync_status.last_error {
                        ui.text(err.as_str()).text_sm().text_color(p.danger);
                    }

                    // Footer danger row (clean right-aligned link expanding to confirmation strip)
                    if self.pending_clear_cloud_confirm {
                        ui.row()
                            .style(
                                Style::row()
                                    .w_fill()
                                    .p(12.0)
                                    .items_center()
                                    .justify_between()
                                    .bg(card_bg)
                                    .rounded(10.0),
                            )
                            .children(|ui| {
                                ui.text("确认清除云端同步数据？（保留本机全部记录）")
                                    .text_sm()
                                    .text_color(p.danger);
                                ui.row().style(Style::row().gap(6.0)).children(|ui| {
                                    if ui.button("取消").ghost().small().clicked() {
                                        self.pending_clear_cloud_confirm = false;
                                    }
                                    if ui.button("确认清除").danger().small().clicked() {
                                        self.pending_clear_cloud_confirm = false;
                                        action = ManagerAction::SyncClearCloud;
                                    }
                                });
                            });
                    } else {
                        ui.row()
                            .style(Style::row().w_fill().justify_end())
                            .children(|ui| {
                                if ui.button("清除云端同步数据…").ghost().small().clicked()
                                {
                                    self.pending_clear_cloud_confirm = true;
                                }
                            });
                    }
                }
            });

        if dirty {
            return ManagerAction::UpdateSettings(Box::new(self.settings_draft.clone()));
        }
        action
    }
}

fn sync_counts_summary(snap: &SyncRuntimeSnapshot) -> String {
    let total = snap.total_synced_count();
    if total == 0 {
        return "0 条".to_string();
    }
    let mut parts = Vec::with_capacity(3);
    if snap.synced_pinned_count > 0 {
        parts.push(format!("收藏 {}", snap.synced_pinned_count));
    }
    if snap.synced_history_count > 0 {
        parts.push(format!("文本 {}", snap.synced_history_count));
    }
    if snap.synced_images_count > 0 {
        parts.push(format!("图片 {}", snap.synced_images_count));
    }
    format!("共 {total} 条（{}）", parts.join(" · "))
}

fn sync_status_subtitle(
    paused: bool,
    snap: &SyncRuntimeSnapshot,
    p: InkPalette,
) -> (String, Color) {
    if snap.syncing {
        return ("正在同步…".to_string(), p.t2);
    }
    if snap.last_error.is_some() {
        return ("同步异常".to_string(), p.danger);
    }
    let summary = sync_counts_summary(snap);
    if paused {
        return (format!("已暂停 · {summary}"), p.t3);
    }
    if snap.pending_ops > 0 {
        return (
            format!("待同步 {} 条 · {summary}", snap.pending_ops),
            p.pine,
        );
    }
    if let Some(ts) = snap.last_sync_at_ms {
        return (
            format!("已同步 · {} · {summary}", format_relative_time(ts)),
            p.pine,
        );
    }
    (format!("已连接 · {summary}"), p.pine)
}

#[allow(clippy::too_many_arguments)]
fn nav_item(
    ui: &mut Ui<'_>,
    p: InkPalette,
    current: &mut ManagerTab,
    target: ManagerTab,
    icon: IconName,
    label: &str,
    hint: &str,
    badge: Option<&str>,
) {
    let active = *current == target;
    let (_, resp) = ui
        .row()
        .style(
            Style::row()
                .w_fill()
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .rounded(7.0)
                .bg(if active {
                    p.zhu_wash
                } else {
                    Color::hex(0x000000).alpha(0.0)
                }),
        )
        .hover(move |s| s.bg(if active { p.zhu_wash } else { p.hover_wash }))
        .children_with_response(|ui| {
            ui.icon(icon)
                .size(15.0)
                .text_color(if active { p.zhu } else { p.t2 });
            ui.text(label)
                .text_color(if active { p.t1 } else { p.t2 })
                .when(active, |t| t.font_medium());
            ui.spacer();
            if let Some(tag) = badge {
                ui.text(tag).text_sm().font_semibold().text_color(p.zhu);
            } else {
                ui.text(hint).text_sm().text_color(p.t3);
            }
        });
    if resp.clicked() {
        *current = target;
    }
}

fn shortcut_recorder(
    ui: &mut Ui<'_>,
    p: InkPalette,
    recording: &mut Option<RecordingShortcut>,
    target: RecordingShortcut,
    value: &mut String,
    default_value: &str,
) -> bool {
    let is_recording = *recording == Some(target);
    let mut reset = false;
    let display = if value.trim().is_empty() {
        "未设置".to_string()
    } else {
        Shortcut::parse(value)
            .map(|s| s.to_string())
            .unwrap_or_else(|| value.clone())
    };
    let btn_label = if is_recording {
        "按下组合键… (Esc 取消)".to_string()
    } else {
        display
    };
    let reset_tooltip = if default_value.is_empty() {
        "清除快捷键"
    } else {
        "恢复默认快捷键"
    };
    ui.row()
        .style(Style::row().items_center().gap(4.0))
        .children(|ui| {
            let (_, resp) = ui
                .row()
                .style(
                    Style::row()
                        .items_center()
                        .px(10.0)
                        .py(5.0)
                        .rounded(6.0)
                        .bg(if is_recording { p.zhu_wash } else { p.s3 }),
                )
                .hover(move |s| {
                    s.bg(if is_recording {
                        p.zhu_wash
                    } else {
                        p.hover_wash
                    })
                })
                .children_with_response(|ui| {
                    ui.text(btn_label.as_str())
                        .text_sm()
                        .text_color(if is_recording {
                            p.zhu
                        } else if value.trim().is_empty() {
                            p.t3
                        } else {
                            p.t1
                        });
                });
            if resp.clicked() {
                *recording = if is_recording { None } else { Some(target) };
            }
            if value.as_str() != default_value
                && ui
                    .button("")
                    .icon(IconName::Refresh)
                    .icon_only()
                    .ghost()
                    .small()
                    .tooltip(reset_tooltip)
                    .clicked()
            {
                *value = default_value.to_string();
                *recording = None;
                reset = true;
            }
        });
    reset
}

#[cfg(target_os = "windows")]
fn render_win_caption_buttons(ui: &mut Ui<'_>) {
    if ui
        .button("最小化")
        .icon(IconName::Minus)
        .icon_only()
        .ghost()
        .small()
        .tooltip("最小化")
        .clicked()
    {
        ui.minimize_window();
    }
    let maximized = ui.window_maximized();
    let (max_label, max_icon) = if maximized {
        ("还原", IconName::WindowRestore)
    } else {
        ("最大化", IconName::WindowMaximize)
    };
    if ui
        .button(max_label)
        .icon(max_icon)
        .icon_only()
        .ghost()
        .small()
        .tooltip(max_label)
        .clicked()
    {
        ui.set_window_maximized(!maximized);
    }
    if ui
        .button("关闭窗口")
        .icon(IconName::Close)
        .icon_only()
        .ghost()
        .small()
        .tooltip("关闭窗口")
        .clicked()
    {
        ui.close_window();
    }
}

fn history_list_width(content_w: f32) -> f32 {
    if content_w < 600.0 {
        248.0
    } else {
        310.0
    }
}

fn group_card_bg(p: InkPalette, style: PanelStyle, opacity: u8) -> Color {
    if style != PanelStyle::LiquidGlass && opacity < MAX_WINDOW_OPACITY {
        p.hover_wash
    } else {
        p.s2
    }
}

fn stat_tile(ui: &mut Ui<'_>, p: InkPalette, card_bg: Color, label: &str, value: String) {
    ui.column()
        .style(
            Style::column()
                .w_fill()
                .p(12.0)
                .gap(4.0)
                .rounded(10.0)
                .bg(card_bg),
        )
        .children(|ui| {
            ui.text(label).text_sm().text_color(p.t3);
            ui.text(value).font_semibold().text_color(p.t1);
        });
}

fn render_import_preview_strip(
    ui: &mut Ui<'_>,
    p: InkPalette,
    preview: &ImportPreview,
    confirm_path: &mut Option<PathBuf>,
    cancel: &mut bool,
) {
    let file_name = preview
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("导入文件");
    let summary = format!(
        "{file_name} · 新增 {}（文本 {} / 图片 {} / 文件 {}，收藏 {}）· 重复 {} · 跳过 {}",
        preview.new_count,
        preview.text_count,
        preview.image_count,
        preview.file_count,
        preview.favorite_count,
        preview.duplicate_count,
        preview.skipped_count,
    );
    ui.row()
        .style(
            Style::row()
                .w_fill()
                .flex_wrap()
                .p(10.0)
                .items_center()
                .justify_between()
                .gap_x(10.0)
                .gap_y(6.0)
                .bg(p.s3)
                .rounded(8.0),
        )
        .children(|ui| {
            ui.text(summary).text_sm().text_color(p.t2);
            ui.row()
                .style(Style::row().items_center().gap(6.0))
                .children(|ui| {
                    if ui.button("取消").ghost().small().clicked() {
                        *cancel = true;
                    }
                    if preview.total_items > 0 && ui.button("确认导入").primary().small().clicked()
                    {
                        *confirm_path = Some(preview.path.clone());
                    }
                });
        });
}
