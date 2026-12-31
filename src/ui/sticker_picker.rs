use std::collections::HashSet;

use cpui::raw_window_handle::HasWindowHandle;
use cpui::{Color, Key, Shortcut, Style, Ui};
use cpui_icons::IconName;

use crate::contracts::{PanelStyle, ThemeMode, MAX_WINDOW_OPACITY, MIN_WINDOW_OPACITY};
use crate::media::{decode_png_to_bitmap_bounded, BoundedBitmapCache};
use crate::platform;
use crate::storage::stickers::{
    sticker_thumb_cache_key, StickerFormat, StickerItem, StickerPack, StickerPackFilter,
    StickerPage, StickerStore,
};
use crate::ui::theme::{palette_for_style, InkPalette};

pub const STICKER_PICKER_WIDTH: f64 = 456.0;
pub const STICKER_PICKER_HEIGHT: f64 = 446.0;
pub const STICKER_GRID_COLS: usize = 5;
pub const STICKER_GRID_ROWS: usize = 4;
pub const STICKER_PAGE_SIZE: usize = STICKER_GRID_COLS * STICKER_GRID_ROWS;

pub enum StickerPickerAction {
    None,
    Paste { id: i64, force_copy_only: bool },
    OpenStickerManager,
    Close,
}

pub struct StickerPickerState {
    pub query: String,
    pub last_query: String,
    pub filter: StickerPackFilter,
    pub packs: Vec<StickerPack>,
    pub page_data: StickerPage,
    pub page_index: usize,
    pub selected_index: usize,
    pub failed_thumbs: HashSet<i64>,
    pub configured: bool,
    pub was_focused_once: bool,
    pub opened_origin: Option<(f32, f32)>,
    pub last_origin: Option<(f32, f32)>,
    pub status_hint: Option<String>,
}

impl Default for StickerPickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl StickerPickerState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            last_query: String::new(),
            filter: StickerPackFilter::All,
            packs: Vec::new(),
            page_data: StickerPage::default(),
            page_index: 0,
            selected_index: 0,
            failed_thumbs: HashSet::new(),
            configured: false,
            was_focused_once: false,
            opened_origin: None,
            last_origin: None,
            status_hint: None,
        }
    }

    pub fn reload(&mut self, store: &StickerStore, thumbs: &mut BoundedBitmapCache) {
        self.packs = store.list_packs().unwrap_or_default();
        if let StickerPackFilter::Pack(pid) = self.filter {
            if !self.packs.iter().any(|p| p.id == pid) {
                self.filter = StickerPackFilter::All;
                self.page_index = 0;
            }
        }
        match store.query_page(self.filter, &self.query, self.page_index, STICKER_PAGE_SIZE) {
            Ok(data) => {
                self.page_index = data.page;
                self.page_data = data;
                if self.selected_index >= self.page_data.items.len() {
                    self.selected_index = self.page_data.items.len().saturating_sub(1);
                }
                self.preload_current_page_thumbs(store, thumbs);
            }
            Err(err) => {
                self.status_hint = Some(err);
            }
        }
        self.last_query = self.query.clone();
    }

    fn preload_current_page_thumbs(
        &mut self,
        store: &StickerStore,
        thumbs: &mut BoundedBitmapCache,
    ) {
        // Share the global 2 MiB BoundedBitmapCache across history & stickers via disjoint negative keys.
        let gen = thumbs.generation();
        for item in &self.page_data.items {
            let key = sticker_thumb_cache_key(item.id);
            if thumbs.get(key).is_some() || self.failed_thumbs.contains(&item.id) {
                continue;
            }
            match store
                .read_thumb_bytes(&item.thumb_rel)
                .and_then(|bytes| decode_png_to_bitmap_bounded(&bytes))
            {
                Ok(bmp) => {
                    thumbs.insert_if_current(gen, key, bmp);
                }
                Err(_) => {
                    self.failed_thumbs.insert(item.id);
                }
            }
        }
    }

    fn tab_filters(&self) -> Vec<(StickerPackFilter, String)> {
        let mut tabs = Vec::with_capacity(self.packs.len() + 2);
        tabs.push((StickerPackFilter::Frequent, "常用".to_string()));
        tabs.push((StickerPackFilter::All, "全部".to_string()));
        for pack in &self.packs {
            tabs.push((StickerPackFilter::Pack(pack.id), pack.name.clone()));
        }
        tabs
    }

    fn cycle_tab(
        &mut self,
        forward: bool,
        store: &StickerStore,
        thumbs: &mut BoundedBitmapCache,
    ) {
        let tabs = self.tab_filters();
        if tabs.is_empty() {
            return;
        }
        let cur = tabs
            .iter()
            .position(|(f, _)| *f == self.filter)
            .unwrap_or(0);
        let next = if forward {
            (cur + 1) % tabs.len()
        } else {
            (cur + tabs.len() - 1) % tabs.len()
        };
        self.filter = tabs[next].0;
        self.page_index = 0;
        self.selected_index = 0;
        self.reload(store, thumbs);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut Ui<'_>,
        store: &StickerStore,
        thumbs: &mut BoundedBitmapCache,
        panel_style: PanelStyle,
        theme_mode: ThemeMode,
        window_opacity: u8,
        auto_paste: bool,
        esc_dismiss_flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        waker: Option<&cpui::Waker>,
    ) -> StickerPickerAction {
        let is_glass = panel_style == PanelStyle::LiquidGlass;
        let effective_mode = if panel_style == PanelStyle::PureWhite {
            ThemeMode::Light
        } else {
            theme_mode
        };
        let opacity =
            f32::from(window_opacity.clamp(MIN_WINDOW_OPACITY, MAX_WINDOW_OPACITY)) / 100.0;
        let is_translucent = is_glass || window_opacity < MAX_WINDOW_OPACITY;
        let panel_bg =
            if panel_style != PanelStyle::LiquidGlass && window_opacity < MAX_WINDOW_OPACITY {
                p_solid_panel_bg(ui.theme().is_dark(), panel_style, opacity)
            } else {
                palette_for_style(ui.theme().is_dark(), panel_style, opacity).s1
            };
        if let Ok(handle) = ui.window_handle() {
            if !self.configured {
                platform::configure_picker_window(
                    handle.as_raw(),
                    is_glass,
                    opacity,
                    effective_mode,
                );
                if let Some(w) = waker {
                    platform::install_sticker_esc_dismiss(
                        handle.as_raw(),
                        std::sync::Arc::clone(esc_dismiss_flag),
                        w.clone(),
                    );
                }
                self.configured = true;
            }
            if let Some(origin) = platform::window_origin(handle.as_raw()) {
                self.last_origin = Some(origin);
            }
        }

        let win_focused = ui.window_focused();
        if win_focused {
            self.was_focused_once = true;
        } else if self.was_focused_once {
            return StickerPickerAction::Close;
        }

        let p = palette_for_style(ui.theme().is_dark(), panel_style, opacity);
        let composing = !ui.input().preedit.is_empty();
        let mut action = StickerPickerAction::None;
        let mut need_reload = false;

        if !composing {
            let shortcuts = ui.input().shortcuts.clone();
            let has_sc = |sc: Shortcut| shortcuts.contains(&sc);
            let is_shift_enter = has_sc(Shortcut::new(Key::Enter).shift()) || ui.input().shift;

            if ui.take_key(Key::Escape) {
                return StickerPickerAction::Close;
            } else if has_sc(Shortcut::new(Key::Tab).ctrl().shift()) {
                self.cycle_tab(false, store, thumbs);
            } else if has_sc(Shortcut::new(Key::Tab).ctrl()) {
                self.cycle_tab(true, store, thumbs);
            } else if ui.take_key(Key::PageUp) {
                if self.page_index > 0 {
                    self.page_index -= 1;
                    self.selected_index = 0;
                    need_reload = true;
                }
            } else if ui.take_key(Key::PageDown) {
                if self.page_index + 1 < self.page_data.total_pages {
                    self.page_index += 1;
                    self.selected_index = 0;
                    need_reload = true;
                }
            } else if !self.page_data.items.is_empty() {
                let len = self.page_data.items.len();
                if ui.take_key(Key::Right) {
                    if self.selected_index + 1 < len {
                        self.selected_index += 1;
                    } else if self.page_index + 1 < self.page_data.total_pages {
                        self.page_index += 1;
                        self.selected_index = 0;
                        need_reload = true;
                    }
                } else if ui.take_key(Key::Left) {
                    if self.selected_index > 0 {
                        self.selected_index -= 1;
                    } else if self.page_index > 0 {
                        self.page_index -= 1;
                        self.selected_index = STICKER_PAGE_SIZE - 1;
                        need_reload = true;
                    }
                } else if ui.take_key(Key::Down) {
                    let next = self.selected_index + STICKER_GRID_COLS;
                    if next < len {
                        self.selected_index = next;
                    }
                } else if ui.take_key(Key::Up) {
                    if self.selected_index >= STICKER_GRID_COLS {
                        self.selected_index -= STICKER_GRID_COLS;
                    }
                } else if ui.take_key(Key::Enter) {
                    if let Some(item) = self.page_data.items.get(self.selected_index) {
                        action = StickerPickerAction::Paste {
                            id: item.id,
                            force_copy_only: is_shift_enter,
                        };
                    }
                }
            }
        }

        if need_reload {
            self.reload(store, thumbs);
        }

        let items_snapshot: Vec<StickerItem> = self.page_data.items.clone();
        let total_count = self.page_data.total_count;
        let total_pages = self.page_data.total_pages.max(1);
        let cur_page = self.page_index;
        let selected_idx = self.selected_index;
        let tabs = self.tab_filters();

        let mut clicked_sticker: Option<i64> = None;
        let mut switch_filter: Option<StickerPackFilter> = None;
        let mut next_page: Option<usize> = None;

        let inner_bg = panel_bg;

        ui.column()
            .style(
                Style::column()
                    .fill()
                    .p(12.0)
                    .gap(8.0)
                    .bg(p.s2)
                    .rounded(if is_translucent { 14.0 } else { 12.0 }),
            )
            .children(|ui| {
                // 1. Top search bar + manage button
                ui.row()
                    .style(Style::row().w_fill().items_center().gap(6.0))
                    .children(|ui| {
                        ui.icon(IconName::Smile).size(15.0).text_color(p.zhu);
                        ui.text_input(&mut self.query)
                            .placeholder("搜索表情备注或标签…")
                            .autofocus()
                            .w_fill();
                        if ui
                            .button("管理")
                            .icon(IconName::FolderPlus)
                            .ghost()
                            .small()
                            .tooltip("打开表情包管理与导入页面")
                            .clicked()
                        {
                            action = StickerPickerAction::OpenStickerManager;
                        }
                    });

                if let Some(ref hint) = self.status_hint {
                    ui.text(hint.as_str()).text_sm().text_color(p.danger);
                }

                // 2. IM-style 5x4 sticker grid
                ui.column()
                    .style(
                        Style::column()
                            .fill()
                            .p(6.0)
                            .gap(6.0)
                            .bg(inner_bg)
                            .rounded(10.0),
                    )
                    .children(|ui| {
                        if items_snapshot.is_empty() {
                            ui.column()
                                .style(
                                    Style::column()
                                        .fill()
                                        .items_center()
                                        .justify_center()
                                        .gap(6.0),
                                )
                                .children(|ui| {
                                    ui.icon(IconName::Smile).size(26.0).text_color(p.t3);
                                    let empty_msg = if self.filter == StickerPackFilter::Frequent
                                        && self.query.trim().is_empty()
                                    {
                                        "还没有常用表情，点击任意表情使用后会出现在这里"
                                    } else if !self.query.trim().is_empty() {
                                        "没有找到匹配的表情"
                                    } else {
                                        "暂无表情 · 可在网页右键收藏或点击右上角「管理」导入"
                                    };
                                    ui.text(empty_msg).text_sm().text_color(p.t3);
                                });
                        } else {
                            for row_idx in 0..STICKER_GRID_ROWS {
                                let start = row_idx * STICKER_GRID_COLS;
                                if start >= items_snapshot.len() {
                                    break;
                                }
                                ui.row()
                                    .style(Style::row().w_fill().gap(6.0).items_center())
                                    .children(|ui| {
                                        for col_idx in 0..STICKER_GRID_COLS {
                                            let idx = start + col_idx;
                                            let Some(item) = items_snapshot.get(idx) else {
                                                break;
                                            };
                                            let is_sel = idx == selected_idx;
                                            let bmp = thumbs.get(sticker_thumb_cache_key(item.id));
                                            let tile_bg = if is_sel {
                                                p.zhu_wash
                                            } else if is_translucent {
                                                Color::hex(0x000000).alpha(0.0)
                                            } else {
                                                p.s2
                                            };
                                            let hover_bg =
                                                if is_sel { p.zhu_wash } else { p.hover_wash };
                                            let (_, resp) = ui
                                                .column()
                                                .style(
                                                    Style::column()
                                                        .w(78.0)
                                                        .h(74.0)
                                                        .p(4.0)
                                                        .items_center()
                                                        .justify_center()
                                                        .rounded(8.0)
                                                        .bg(tile_bg),
                                                )
                                                .hover(move |s| s.bg(hover_bg))
                                                .children_with_response(|ui| {
                                                    if let Some(bmp) = bmp {
                                                        ui.image(&bmp).size(62.0, 54.0);
                                                    } else {
                                                        ui.icon(IconName::Image)
                                                            .size(22.0)
                                                            .text_color(p.t3);
                                                    }
                                                    if item.format == StickerFormat::Gif {
                                                        ui.text("GIF")
                                                            .text_sm()
                                                            .font_semibold()
                                                            .text_color(p.zhu);
                                                    }
                                                });
                                            if resp.hovered() {
                                                self.selected_index = idx;
                                            }
                                            if resp.clicked() {
                                                clicked_sticker = Some(item.id);
                                            }
                                        }
                                    });
                            }
                        }
                    });

                // 3. Pagination & selected hint bar
                ui.row()
                    .style(
                        Style::row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(6.0),
                    )
                    .children(|ui| {
                        let meta_text = if let Some(sel) = items_snapshot.get(selected_idx) {
                            let fmt = if sel.format.is_gif() {
                                "GIF 动图"
                            } else {
                                "PNG"
                            };
                            if sel.label.is_empty() {
                                format!(
                                    "{fmt} · {}×{} · {}",
                                    sel.width,
                                    sel.height,
                                    if auto_paste {
                                        "点击直接贴图"
                                    } else {
                                        "点击复制"
                                    }
                                )
                            } else {
                                format!("{} · {fmt}", sel.label)
                            }
                        } else {
                            format!("共 {total_count} 张")
                        };
                        ui.text(meta_text).text_sm().text_color(p.t3);

                        ui.row()
                            .style(Style::row().items_center().gap(4.0))
                            .children(|ui| {
                                if ui
                                    .button("")
                                    .icon(IconName::ChevronLeft)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("上一页 (PageUp)")
                                    .clicked()
                                    && cur_page > 0
                                {
                                    next_page = Some(cur_page - 1);
                                }
                                ui.text(format!("{} / {}", cur_page + 1, total_pages))
                                    .text_sm()
                                    .text_color(p.t2);
                                if ui
                                    .button("")
                                    .icon(IconName::ChevronRight)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("下一页 (PageDown)")
                                    .clicked()
                                    && cur_page + 1 < total_pages
                                {
                                    next_page = Some(cur_page + 1);
                                }
                            });
                    });

                // 4. Bottom IM-style Pack Tabs strip
                render_pack_tabs(
                    ui,
                    p,
                    inner_bg,
                    is_translucent,
                    &tabs,
                    self.filter,
                    &mut switch_filter,
                );
            });

        if let Some(id) = clicked_sticker {
            return StickerPickerAction::Paste {
                id,
                force_copy_only: false,
            };
        }
        if let Some(f) = switch_filter {
            self.filter = f;
            self.page_index = 0;
            self.selected_index = 0;
            self.reload(store, thumbs);
        } else if let Some(pg) = next_page {
            self.page_index = pg;
            self.selected_index = 0;
            self.reload(store, thumbs);
        } else if self.query != self.last_query {
            self.page_index = 0;
            self.selected_index = 0;
            self.reload(store, thumbs);
        }

        action
    }
}

fn p_solid_panel_bg(is_dark: bool, style: PanelStyle, opacity: f32) -> Color {
    palette_for_style(is_dark, style, opacity).hover_wash
}

fn render_pack_tabs(
    ui: &mut Ui<'_>,
    p: InkPalette,
    strip_bg: Color,
    is_translucent: bool,
    tabs: &[(StickerPackFilter, String)],
    current: StickerPackFilter,
    out_switch: &mut Option<StickerPackFilter>,
) {
    ui.row()
        .style(
            Style::row()
                .w_fill()
                .items_center()
                .gap(4.0)
                .p(4.0)
                .bg(strip_bg)
                .rounded(8.0),
        )
        .children(|ui| {
            for (filter, name) in tabs.iter().take(7) {
                let active = *filter == current;
                let bg = if active {
                    p.zhu_wash
                } else if is_translucent {
                    Color::hex(0x000000).alpha(0.0)
                } else {
                    strip_bg
                };
                let hover_bg = if active { p.zhu_wash } else { p.hover_wash };
                let (_, resp) = ui
                    .row()
                    .style(
                        Style::row()
                            .items_center()
                            .px(8.0)
                            .py(4.0)
                            .rounded(6.0)
                            .bg(bg),
                    )
                    .hover(move |s| s.bg(hover_bg))
                    .children_with_response(|ui| {
                        ui.text(name.as_str())
                            .text_sm()
                            .text_color(if active { p.zhu } else { p.t2 })
                            .when(active, |t| t.font_medium());
                    });
                if resp.clicked() {
                    *out_switch = Some(*filter);
                }
            }
        });
}
