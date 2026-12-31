use std::path::PathBuf;

use cpui::raw_window_handle::HasWindowHandle;
use cpui::{Bitmap, Color, FileDialog, Key, KeyCode, Shortcut, Style, Ui};
use cpui_icons::IconName;

use crate::contracts::{
    AppSettings, ClearScope, CustomFontEntry, FilterKind, ItemDetail, ItemKind, ItemSummary,
    PanelStyle, StorageStats, SyncProvider, SyncRuntimeSnapshot, ThemeMode, TrayClickAction,
    MAX_WINDOW_OPACITY, MIN_WINDOW_OPACITY, THUMB_MAX_PX, WINDOW_OPACITY_STEP,
};
use crate::media::BoundedBitmapCache;
use crate::platform;
use crate::sync::engine::{SyncNotice, SyncNoticeTone};
use crate::ui::shared::{
    empty_state, filter_bar, format_bytes, format_relative_time, icon_for_kind, row_meta_line,
    status_banner,
};
use crate::ui::theme::{palette_for_style, InkPalette};
use crate::update::{UpdateCheckState, CURRENT_VERSION};

pub const MANAGER_WIDTH: f64 = 860.0;
pub const MANAGER_HEIGHT: f64 = 580.0;
pub const SIDEBAR_WIDTH: f64 = 188.0;
pub const TOP_BAR_MIN_HEIGHT: f32 = 44.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingShortcut {
    Picker,
    Manager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ManagerTab {
    #[default]
    History,
    Storage,
    Settings,
    Privacy,
    Sync,
}

impl ManagerTab {
    pub fn title_zh(self) -> &'static str {
        match self {
            Self::History => "历史与置顶",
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
    RevealFile { path: String },
    ClearScope { scope: ClearScope },
    PurgeThumbs,
    OpenDataDir,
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
    pub recording_shortcut: Option<RecordingShortcut>,
    pub opacity_dragging: bool,
    pub configured: bool,
    pub toast_message: Option<String>,
    pub sync_toast: Option<SyncNotice>,
    pub last_revision: u64,
}

impl ManagerState {
    pub fn new(
        settings: AppSettings,
        stats: StorageStats,
        custom_fonts: Vec<CustomFontEntry>,
        sync_status: SyncRuntimeSnapshot,
        update_state: UpdateCheckState,
    ) -> Self {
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
            recording_shortcut: None,
            opacity_dragging: false,
            configured: false,
            toast_message: None,
            sync_toast: None,
            last_revision: 0,
        }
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
            UpdateCheckState::Available(info) => {
                self.settings_draft.skipped_update_version.as_deref() != Some(info.version.as_str())
            }
            _ => false,
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui<'_>,
        thumbs: &mut BoundedBitmapCache,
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
                    self.settings_draft.theme_mode,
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
                        let other = match target {
                            RecordingShortcut::Picker => &self.settings_draft.manager_shortcut,
                            RecordingShortcut::Manager => &self.settings_draft.picker_shortcut,
                        };
                        if other.eq_ignore_ascii_case(&text) {
                            self.toast_message = Some("两个全局快捷键不能相同".to_string());
                        } else {
                            match target {
                                RecordingShortcut::Picker => {
                                    self.settings_draft.picker_shortcut = text;
                                }
                                RecordingShortcut::Manager => {
                                    self.settings_draft.manager_shortcut = text;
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
            } else if ui.shortcut_pressed(Shortcut::command('1')) {
                self.tab = ManagerTab::History;
            } else if ui.shortcut_pressed(Shortcut::command('2')) {
                self.tab = ManagerTab::Storage;
            } else if ui.shortcut_pressed(Shortcut::command('3')) {
                self.tab = ManagerTab::Settings;
            } else if ui.shortcut_pressed(Shortcut::command('4')) {
                self.tab = ManagerTab::Privacy;
            } else if ui.shortcut_pressed(Shortcut::command('5')) {
                self.tab = ManagerTab::Sync;
            } else if ui.key_pressed(Key::Escape) {
                self.pending_clear_scope = None;
                self.pending_clear_cloud_confirm = false;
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
        let collapsed = self.settings_draft.sidebar_collapsed;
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
                                    .gap(4.0)
                                    .pl(bar.left.max(12.0))
                                    .pr(4.0),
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
                                ui.icon(IconName::Clipboard).size(14.0).text_color(p.zhu);
                                ui.text("Cliply").font_semibold().text_color(p.t1).truncate();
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
                                    "历史与置顶",
                                    "⌘1",
                                    None,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Storage,
                                    IconName::HardDrive,
                                    "存储与清理",
                                    "⌘2",
                                    None,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Settings,
                                    IconName::Settings,
                                    "设置",
                                    "⌘3",
                                    settings_badge,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Privacy,
                                    IconName::ShieldCheck,
                                    "隐私与权限",
                                    "⌘4",
                                    None,
                                );
                                nav_item(
                                    ui,
                                    p,
                                    &mut self.tab,
                                    ManagerTab::Sync,
                                    IconName::Cloud,
                                    "数据同步",
                                    "⌘5",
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
                                            .w(310.0)
                                            .h_fill()
                                            .pb(top_bar_pad_b)
                                            .items_center()
                                            .gap(6.0)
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
                                                .size(14.0)
                                                .text_color(p.zhu);
                                            ui.text("Cliply").font_semibold().text_color(p.t1);
                                            ui.text("·").text_color(p.t3);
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
                                    .style(Style::row().items_center().gap(6.0))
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
                                                .size(14.0)
                                                .text_color(p.zhu);
                                            ui.text("Cliply").font_semibold().text_color(p.t1);
                                            ui.text("·").text_color(p.t3);
                                        }
                                        ui.text(self.tab.title_zh())
                                            .font_medium()
                                            .text_color(p.t1);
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

        // Middle list column (s2)
        ui.column()
            .style(
                Style::column()
                    .w(310.0)
                    .h_fill()
                    .px(12.0)
                    .pt(4.0)
                    .pb(12.0)
                    .gap(8.0)
                    .bg(p.s2),
            )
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
                                        .tooltip("清理近 5 分钟非置顶")
                                        .clicked()
                                    {
                                        self.pending_clear_scope = Some(ClearScope::Last5Minutes);
                                    }
                                    if ui
                                        .button("15分")
                                        .ghost()
                                        .small()
                                        .tooltip("清理近 15 分钟非置顶")
                                        .clicked()
                                    {
                                        self.pending_clear_scope = Some(ClearScope::Last15Minutes);
                                    }
                                    if ui
                                        .button("清空")
                                        .ghost()
                                        .small()
                                        .tooltip("清空全部非置顶")
                                        .clicked()
                                    {
                                        self.pending_clear_scope = Some(ClearScope::AllUnpinned);
                                    }
                                });
                        }
                    });

                // Virtual list
                if self.items.is_empty() {
                    empty_state(
                        ui,
                        p,
                        IconName::Clipboard,
                        "没有匹配记录",
                        "复制内容后会自动收录",
                    );
                } else {
                    let selected_id = self.selected_id;
                    let mut picked: Option<i64> = None;
                    ui.list(self.items.len())
                        .row_height(56.0)
                        .fill()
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
                                        ui.icon(IconName::Pin).size(12.0).text_color(p.zhu);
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
                            if self.settings_draft.show_image_preview {
                                if let Some(ref bmp) = self.preview_bitmap {
                                    ui.image(bmp).size(320.0, 320.0);
                                } else {
                                    ui.text("正在加载预览…").text_sm().text_color(p.t3);
                                }
                            } else {
                                ui.column()
                                    .style(
                                        Style::column()
                                            .fill()
                                            .items_center()
                                            .justify_center()
                                            .gap(8.0),
                                    )
                                    .children(|ui| {
                                        ui.icon(IconName::EyeOff).size(26.0).text_color(p.t3);
                                        ui.text("图片预览已关闭").text_sm().text_color(p.t3);
                                    });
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

                // Bottom action strip
                ui.row()
                    .style(Style::row().w_fill().items_center().gap(8.0))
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
                        let pin_text = if s.pinned { "取消置顶" } else { "置顶" };
                        let pin_icon = if s.pinned {
                            IconName::PinOff
                        } else {
                            IconName::Pin
                        };
                        if ui.button(pin_text).icon(pin_icon).ghost().small().clicked() {
                            action = ManagerAction::TogglePin { id: s.id };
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
                        ui.spacer();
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
                                .tooltip("从本机与所有同步设备删除该置顶记录")
                                .clicked()
                        {
                            action = ManagerAction::DeleteEverywhere { id: s.id };
                        }
                        if ui
                            .button("删除")
                            .icon(IconName::Trash)
                            .danger()
                            .small()
                            .tooltip("仅从本机删除")
                            .clicked()
                        {
                            action = ManagerAction::Delete { id: s.id };
                        }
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

    fn render_storage_tab(&mut self, ui: &mut Ui<'_>, p: InkPalette) -> ManagerAction {
        #[allow(unused_mut)]
        let mut action = ManagerAction::None;
        let mut dirty = false;
        let card_bg = group_card_bg(
            p,
            self.settings_draft.panel_style,
            self.settings_draft.window_opacity,
        );

        ui.column()
            .style(Style::column().fill().px(24.0).pt(8.0).pb(24.0).gap(18.0).bg(p.s3))
            .children(|ui| {
                // Clean tonal stats row (no bordered cards)
                ui.row()
                    .style(Style::row().w_fill().gap(12.0))
                    .children(|ui| {
                        stat_tile(ui, p, card_bg, "总记录", format!("{} 条", self.stats.total_items));
                        stat_tile(ui, p, card_bg, "置顶保护", format!("{} 条", self.stats.pinned_items));
                        stat_tile(ui, p, card_bg, "图片数量", format!("{} 张", self.stats.image_items));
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
                                ui.text("非置顶最大条数").text_color(p.t1);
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

                // Maintenance actions
                ui.row()
                    .style(Style::row().w_fill().items_center().gap(10.0))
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
            .style(Style::column().fill().px(24.0).pt(8.0).pb(24.0).gap(16.0).bg(p.s3))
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
                                    .items_center()
                                    .justify_between()
                                    .gap(10.0),
                            )
                            .children(|ui| {
                                ui.text("面板外观").text_color(p.t1);
                                let mut style = self.settings_draft.panel_style;
                                if ui.segmented(&mut style).small().children(|g| {
                                    g.item(PanelStyle::Inkstone, "纯净实色");
                                    g.item(
                                        PanelStyle::LiquidGlass,
                                        if cfg!(target_os = "macos") {
                                            "macOS 液态玻璃"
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
                            .switch(&mut self.settings_draft.show_image_preview, "显示图片预览")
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
                                        UpdateCheckState::Failed(err) => {
                                            ui.text(err.as_str()).text_sm().text_color(p.danger);
                                        }
                                    }
                                });
                                if matches!(update_state, UpdateCheckState::Checking) {
                                    ui.text("检查中…").text_sm().text_color(p.t3);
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
                            ui.row()
                                .style(
                                    Style::row()
                                        .w_fill()
                                        .p(10.0)
                                        .items_center()
                                        .justify_between()
                                        .gap(10.0)
                                        .bg(p.s3)
                                        .rounded(8.0),
                                )
                                .children(|ui| {
                                    ui.column().style(Style::column().gap(2.0)).children(|ui| {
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
                                        .style(Style::row().items_center().gap(6.0))
                                        .children(|ui| {
                                            if !is_skipped
                                                && ui.button("跳过此版本").ghost().small().clicked()
                                            {
                                                action = ManagerAction::SkipUpdateVersion(
                                                    info.version.clone(),
                                                );
                                            }
                                            if ui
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
            .style(Style::column().fill().px(24.0).pt(8.0).pb(24.0).gap(16.0).bg(p.s3))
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
                                    "同步置顶文本与链接",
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
        parts.push(format!("置顶 {}", snap.synced_pinned_count));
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
    let display = Shortcut::parse(value)
        .map(|s| s.to_string())
        .unwrap_or_else(|| value.clone());
    let btn_label = if is_recording {
        "按下组合键… (Esc 取消)".to_string()
    } else {
        display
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
                        .text_color(if is_recording { p.zhu } else { p.t1 });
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
                    .tooltip("恢复默认快捷键")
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

fn group_card_bg(p: InkPalette, style: PanelStyle, opacity: u8) -> Color {
    if style == PanelStyle::Inkstone && opacity < MAX_WINDOW_OPACITY {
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
