use cpui::raw_window_handle::HasWindowHandle;
use cpui::{Bitmap, Key, Shortcut, Style, Ui};
use cpui_icons::IconName;

use crate::contracts::{FilterKind, ItemDetail, ItemKind, ItemSummary, THUMB_MAX_PX};
use crate::media::BoundedBitmapCache;
use crate::platform;
use crate::ui::shared::{
    empty_state, filter_bar, format_bytes, icon_for_kind, row_meta_line, status_banner,
};
use crate::ui::theme::{palette_for, InkPalette};

pub const PICKER_WIDTH: f64 = 380.0;
pub const PICKER_HEIGHT: f64 = 468.0;

pub enum PickerAction {
    None,
    QueryChanged,
    Paste {
        id: i64,
        plain_only: bool,
        force_copy_only: bool,
    },
    ToggleAutoPaste,
    TogglePreferPlain,
    RequestAccessibility,
    TogglePin {
        id: i64,
    },
    Delete {
        id: i64,
    },
    OpenManager,
    RequestPreview {
        id: i64,
    },
    RequestThumb {
        id: i64,
    },
    Close,
}

pub struct PickerState {
    pub query: String,
    pub filter: FilterKind,
    pub items: Vec<ItemSummary>,
    pub total_count: usize,
    pub selected_index: usize,
    pub show_preview: bool,
    pub preview_detail: Option<ItemDetail>,
    pub preview_bitmap: Option<Bitmap>,
    pub configured: bool,
    pub was_focused_once: bool,
    pub status_hint: Option<String>,
    pub last_revision: u64,
    pub last_query_text: String,
    pub last_filter: FilterKind,
    pub scroll_pending: bool,
}

impl Default for PickerState {
    fn default() -> Self {
        Self::new()
    }
}

pub struct PickerViewContext<'a> {
    pub paused: bool,
    pub ignore_next: bool,
    pub auto_paste: bool,
    pub prefer_plain: bool,
    pub ax_trusted: bool,
    pub quota_warning: Option<&'a str>,
}

impl PickerState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            filter: FilterKind::All,
            items: Vec::new(),
            total_count: 0,
            selected_index: 0,
            show_preview: false,
            preview_detail: None,
            preview_bitmap: None,
            configured: false,
            was_focused_once: false,
            status_hint: None,
            last_revision: 0,
            last_query_text: String::new(),
            last_filter: FilterKind::All,
            scroll_pending: false,
        }
    }

    pub fn selected_id(&self) -> Option<i64> {
        self.items.get(self.selected_index).map(|i| i.id)
    }

    pub fn apply_page(&mut self, items: Vec<ItemSummary>, total_count: usize, revision: u64) {
        let prev_id = self.selected_id();
        self.items = items;
        self.total_count = total_count;
        self.last_revision = revision;
        if let Some(pid) = prev_id {
            if let Some(pos) = self.items.iter().position(|i| i.id == pid) {
                self.selected_index = pos;
                return;
            }
        }
        if self.selected_index >= self.items.len() {
            self.selected_index = self.items.len().saturating_sub(1);
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui<'_>,
        thumbs: &mut BoundedBitmapCache,
        ctx: PickerViewContext<'_>,
    ) -> PickerAction {
        let PickerViewContext {
            paused,
            ignore_next,
            auto_paste,
            prefer_plain,
            ax_trusted,
            quota_warning,
        } = ctx;
        if !self.configured {
            if let Ok(handle) = ui.window_handle() {
                platform::configure_picker_window(handle.as_raw());
                self.configured = true;
            }
        }

        // Auto-close when the picker loses focus after having gained focus once.
        let win_focused = ui.window_focused();
        if win_focused {
            self.was_focused_once = true;
        } else if self.was_focused_once {
            return PickerAction::Close;
        }

        let is_dark = ui.theme().is_dark();
        let p = palette_for(is_dark);
        let composing = !ui.input().preedit.is_empty();
        let mut action = PickerAction::None;
        let mut thumb_requests: Vec<i64> = Vec::new();

        ui.column()
            .style(Style::column().fill().bg(p.s2))
            .children(|ui| {
                // 1. Search band (s3 elevated tonal surface, zero outer card/border)
                let search_focused = ui
                    .row()
                    .style(
                        Style::row()
                            .w_fill()
                            .items_center()
                            .gap(8.0)
                            .px(12.0)
                            .py(10.0)
                            .bg(p.s3),
                    )
                    .children(|ui| {
                        ui.icon(IconName::Search).size(15.0).text_color(p.t3);
                        let resp = ui
                            .text_input(&mut self.query)
                            .placeholder("搜索剪贴板历史…")
                            .unframed()
                            .autofocus()
                            .w_fill()
                            .response();
                        if resp.changed() {
                            action = PickerAction::QueryChanged;
                        }
                        if !self.query.is_empty()
                            && ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("清除搜索")
                                .clicked()
                        {
                            self.query.clear();
                            action = PickerAction::QueryChanged;
                        }
                        if ui
                            .button("")
                            .icon(IconName::Settings)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("打开管理面板 (⌘,)")
                            .clicked()
                        {
                            action = PickerAction::OpenManager;
                        }
                        resp.focused()
                    });

                // 2. Filter strip (s2 base tone, pure background separation)
                ui.column()
                    .style(Style::column().w_fill().px(10.0).py(6.0).gap(6.0).bg(p.s2))
                    .children(|ui| {
                        if filter_bar(ui, &mut self.filter) {
                            action = PickerAction::QueryChanged;
                        }
                        if paused {
                            status_banner(ui, p, IconName::Pause, "已暂停记录新复制内容", false);
                        } else if ignore_next {
                            status_banner(ui, p, IconName::EyeOff, "将忽略下一次外部复制", false);
                        }
                        if let Some(warn) = quota_warning {
                            status_banner(ui, p, IconName::Warning, warn, true);
                        }
                        if auto_paste && !ax_trusted {
                            ui.row()
                                .style(
                                    Style::row()
                                        .w_fill()
                                        .items_center()
                                        .justify_between()
                                        .gap(6.0)
                                        .px(10.0)
                                        .py(5.0)
                                        .bg(p.zhu_wash)
                                        .rounded(6.0),
                                )
                                .children(|ui| {
                                    ui.row()
                                        .style(Style::row().items_center().gap(6.0))
                                        .children(|ui| {
                                            ui.icon(IconName::Info).size(13.0).text_color(p.zhu);
                                            ui.text("未授辅助功能：回车将复制")
                                                .text_sm()
                                                .text_color(p.zhu);
                                        });
                                    ui.row()
                                        .style(Style::row().items_center().gap(4.0))
                                        .children(|ui| {
                                            if ui.button("去授权").ghost().small().clicked() {
                                                action = PickerAction::RequestAccessibility;
                                            }
                                            if ui.button("改用仅复制").ghost().small().clicked()
                                            {
                                                action = PickerAction::ToggleAutoPaste;
                                            }
                                        });
                                });
                        }
                    });

                // 3. Body: virtual list or lightweight preview overlay
                let count = self.items.len();
                let list_resp = if count == 0 {
                    let hint = if self.query.is_empty() {
                        "复制文本、图片或文件后将自动出现在这里"
                    } else {
                        "换个关键词或切换分类试试"
                    };
                    empty_state(ui, p, IconName::Clipboard, "暂无剪贴板记录", hint);
                    None
                } else {
                    let selected_index = self.selected_index;
                    let mut clicked_row: Option<(usize, bool)> = None;
                    let mut pin_clicked: Option<i64> = None;
                    let resp = ui
                        .list(count)
                        .row_height(52.0)
                        .fill()
                        .row_key(|row| self.items.get(row).map_or(row as i64, |i| i.id))
                        .show(|ui, row| {
                            let Some(item) = self.items.get(row) else {
                                return;
                            };
                            let is_selected = row == selected_index;
                            let thumb_bmp = if item.kind == ItemKind::Image {
                                let key = (item.id, THUMB_MAX_PX);
                                match thumbs.get(key) {
                                    Some(bmp) => Some(bmp),
                                    None => {
                                        if item.thumb_path.is_some() {
                                            thumb_requests.push(item.id);
                                        }
                                        None
                                    }
                                }
                            } else {
                                None
                            };
                            let (row_action, resp) = render_picker_row(
                                ui,
                                p,
                                item,
                                row,
                                is_selected,
                                thumb_bmp.as_ref(),
                            );
                            if row_action {
                                pin_clicked = Some(item.id);
                            } else if resp.double_clicked() || resp.clicked() {
                                clicked_row = Some((row, ui.input().shift));
                            }
                        });
                    if let Some(pid) = pin_clicked {
                        action = PickerAction::TogglePin { id: pid };
                    } else if let Some((row, shift)) = clicked_row {
                        self.selected_index = row;
                        if let Some(item) = self.items.get(row) {
                            action = PickerAction::Paste {
                                id: item.id,
                                plain_only: shift || prefer_plain,
                                force_copy_only: false,
                            };
                        }
                    }
                    Some(resp)
                };

                if self.scroll_pending {
                    self.scroll_pending = false;
                    if let Some(resp) = list_resp.as_ref() {
                        ui.scroll_to_row(resp, self.selected_index);
                    }
                }

                // 4. Optional lightweight preview drawer (flat s3 tone, zero borders)
                if self.show_preview {
                    if let Some(item) = self.items.get(self.selected_index) {
                        ui.column()
                            .style(
                                Style::column()
                                    .w_fill()
                                    .max_h(168.0)
                                    .p(10.0)
                                    .gap(6.0)
                                    .bg(p.s3),
                            )
                            .children(|ui| {
                                ui.row()
                                    .style(Style::row().w_fill().items_center().justify_between())
                                    .children(|ui| {
                                        ui.text(item.kind.label_zh())
                                            .text_sm()
                                            .font_medium()
                                            .text_color(p.zhu);
                                        ui.text(format_bytes(item.byte_size))
                                            .text_sm()
                                            .text_color(p.t3);
                                    });
                                match item.kind {
                                    ItemKind::Image => {
                                        if let Some(ref bmp) = self.preview_bitmap {
                                            ui.image(bmp).size(340.0, 124.0);
                                        } else {
                                            ui.text("正在加载预览…").text_sm().text_color(p.t3);
                                        }
                                    }
                                    ItemKind::File => {
                                        if let Some(ref detail) = self.preview_detail {
                                            ui.scroll().h(112.0).children(|ui| {
                                                for fp in &detail.file_paths {
                                                    ui.text(fp.as_str()).text_sm().text_color(p.t2);
                                                }
                                            });
                                        }
                                    }
                                    ItemKind::Text | ItemKind::Link => {
                                        let preview_text = self
                                            .preview_detail
                                            .as_ref()
                                            .and_then(|d| d.text.as_deref())
                                            .unwrap_or(item.title.as_str());
                                        ui.scroll().h(116.0).children(|ui| {
                                            ui.text(preview_text).text_sm().text_color(p.t1);
                                        });
                                    }
                                }
                            });
                    }
                }

                // 5. Minimal footer hint bar (s1 grounded band)
                ui.row()
                    .style(
                        Style::row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .px(10.0)
                            .py(5.0)
                            .gap(6.0)
                            .bg(p.s1),
                    )
                    .children(|ui| {
                        let left = if let Some(ref msg) = self.status_hint {
                            msg.as_str()
                        } else if auto_paste && ax_trusted {
                            "↵ 粘贴 · ⇧↵ 纯文本 · ⌥↵ 复制"
                        } else {
                            "↵ 复制 · ⇧↵ 纯文本"
                        };
                        ui.text(left).text_sm().text_color(p.t3);
                        ui.row()
                            .style(Style::row().items_center().gap(4.0))
                            .children(|ui| {
                                let mode_label = if auto_paste {
                                    "自动粘贴"
                                } else {
                                    "仅复制"
                                };
                                if ui
                                    .button(mode_label)
                                    .ghost()
                                    .small()
                                    .tooltip("切换粘贴模式 (⌘M)")
                                    .clicked()
                                {
                                    action = PickerAction::ToggleAutoPaste;
                                }
                                let fmt_label = if prefer_plain {
                                    "纯文本"
                                } else {
                                    "原格式"
                                };
                                if ui
                                    .button(fmt_label)
                                    .ghost()
                                    .small()
                                    .tooltip("切换默认纯文本 (⌘T)")
                                    .clicked()
                                {
                                    action = PickerAction::TogglePreferPlain;
                                }
                                ui.text(format!("{} 条", self.total_count))
                                    .text_sm()
                                    .text_color(p.t3);
                            });
                    });

                // Keyboard bindings (strictly skipped during active IME composition)
                if !composing && matches!(action, PickerAction::None) {
                    const FILTERS: [FilterKind; 5] = [
                        FilterKind::All,
                        FilterKind::Text,
                        FilterKind::Image,
                        FilterKind::File,
                        FilterKind::Pinned,
                    ];
                    if ui.shortcut_pressed(Shortcut::command(',')) {
                        action = PickerAction::OpenManager;
                    } else if ui.shortcut_pressed(Shortcut::command('m')) {
                        action = PickerAction::ToggleAutoPaste;
                    } else if ui.shortcut_pressed(Shortcut::command('t')) {
                        action = PickerAction::TogglePreferPlain;
                    } else if ui.shortcut_pressed(Shortcut::command(Key::Left))
                        || ui.shortcut_pressed(Shortcut::new(Key::Tab).ctrl().shift())
                    {
                        let idx = FILTERS.iter().position(|f| *f == self.filter).unwrap_or(0);
                        self.filter = FILTERS[(idx + FILTERS.len() - 1) % FILTERS.len()];
                        self.selected_index = 0;
                        action = PickerAction::QueryChanged;
                    } else if ui.shortcut_pressed(Shortcut::command(Key::Right))
                        || ui.shortcut_pressed(Shortcut::new(Key::Tab).ctrl())
                    {
                        let idx = FILTERS.iter().position(|f| *f == self.filter).unwrap_or(0);
                        self.filter = FILTERS[(idx + 1) % FILTERS.len()];
                        self.selected_index = 0;
                        action = PickerAction::QueryChanged;
                    } else if ui.key_pressed(Key::Escape) {
                        if self.show_preview {
                            self.show_preview = false;
                            self.preview_bitmap = None;
                            self.preview_detail = None;
                        } else {
                            action = PickerAction::Close;
                        }
                    } else if ui.key_pressed(Key::Down) {
                        if !self.items.is_empty() {
                            self.selected_index =
                                (self.selected_index + 1).min(self.items.len() - 1);
                            self.scroll_pending = true;
                            if self.show_preview {
                                if let Some(id) = self.selected_id() {
                                    action = PickerAction::RequestPreview { id };
                                }
                            }
                        }
                    } else if ui.key_pressed(Key::Up) {
                        if !self.items.is_empty() {
                            self.selected_index = self.selected_index.saturating_sub(1);
                            self.scroll_pending = true;
                            if self.show_preview {
                                if let Some(id) = self.selected_id() {
                                    action = PickerAction::RequestPreview { id };
                                }
                            }
                        }
                    } else if ui.shortcut_pressed(Shortcut::command('p')) {
                        if let Some(id) = self.selected_id() {
                            action = PickerAction::TogglePin { id };
                        }
                    } else if ui.shortcut_pressed(Shortcut::command(Key::Space).alt())
                        || (!search_focused && ui.key_pressed(Key::Space))
                        || ui.key_pressed(Key::Tab)
                    {
                        self.show_preview = !self.show_preview;
                        if self.show_preview {
                            if let Some(id) = self.selected_id() {
                                action = PickerAction::RequestPreview { id };
                            }
                        } else {
                            self.preview_bitmap = None;
                            self.preview_detail = None;
                        }
                    } else if ui.shortcut_pressed(Shortcut::command(Key::Backspace))
                        || ui.shortcut_pressed(Shortcut::command(Key::Delete))
                    {
                        if let Some(id) = self.selected_id() {
                            action = PickerAction::Delete { id };
                        }
                    } else if ui.shortcut_pressed(Shortcut::new(Key::Enter).alt()) {
                        if let Some(id) = self.selected_id() {
                            action = PickerAction::Paste {
                                id,
                                plain_only: ui.input().shift || prefer_plain,
                                force_copy_only: true,
                            };
                        }
                    } else if ui.shortcut_pressed(Shortcut::new(Key::Enter).shift()) {
                        if let Some(id) = self.selected_id() {
                            action = PickerAction::Paste {
                                id,
                                plain_only: true,
                                force_copy_only: false,
                            };
                        }
                    } else if ui.key_pressed(Key::Enter) {
                        if let Some(id) = self.selected_id() {
                            action = PickerAction::Paste {
                                id,
                                plain_only: ui.input().shift || prefer_plain,
                                force_copy_only: false,
                            };
                        }
                    } else {
                        for n in 1..=9u8 {
                            let ch = (b'0' + n) as char;
                            if ui.shortcut_pressed(Shortcut::command(ch).alt()) {
                                if let Some(item) = self.items.get((n - 1) as usize) {
                                    action = PickerAction::Paste {
                                        id: item.id,
                                        plain_only: prefer_plain,
                                        force_copy_only: true,
                                    };
                                }
                                break;
                            } else if ui.shortcut_pressed(Shortcut::command(ch).shift()) {
                                if let Some(item) = self.items.get((n - 1) as usize) {
                                    action = PickerAction::Paste {
                                        id: item.id,
                                        plain_only: true,
                                        force_copy_only: false,
                                    };
                                }
                                break;
                            } else if ui.shortcut_pressed(Shortcut::command(ch)) {
                                if let Some(item) = self.items.get((n - 1) as usize) {
                                    action = PickerAction::Paste {
                                        id: item.id,
                                        plain_only: prefer_plain,
                                        force_copy_only: false,
                                    };
                                }
                                break;
                            }
                        }
                    }
                }
            });

        if matches!(action, PickerAction::None) {
            if let Some(id) = thumb_requests.into_iter().next() {
                return PickerAction::RequestThumb { id };
            }
        }
        action
    }
}

fn render_picker_row(
    ui: &mut Ui<'_>,
    p: InkPalette,
    item: &ItemSummary,
    row: usize,
    selected: bool,
    thumb: Option<&Bitmap>,
) -> (bool, cpui::Response) {
    let base_bg = if selected { p.zhu_wash } else { p.s2 };
    let mut pin_toggled = false;
    let (_, resp) = ui
        .row()
        .style(
            Style::row()
                .w_fill()
                .h(50.0)
                .items_center()
                .gap(10.0)
                .px(12.0)
                .bg(base_bg)
                .rounded(0.0),
        )
        .hover(move |s| s.bg(if selected { p.zhu_wash } else { p.hover_wash }))
        .children_with_response(|ui| {
            // Left visual: compact thumbnail for images, clean monochrome icon otherwise.
            if let Some(bmp) = thumb {
                ui.image(bmp).size(34.0, 34.0);
            } else {
                ui.row()
                    .style(
                        Style::row()
                            .w(30.0)
                            .h(30.0)
                            .items_center()
                            .justify_center()
                            .rounded(6.0)
                            .bg(if selected { p.s3.alpha(0.75) } else { p.s1 }),
                    )
                    .children(|ui| {
                        ui.icon(icon_for_kind(item.kind))
                            .size(15.0)
                            .text_color(if selected { p.zhu } else { p.t2 });
                    });
            }

            // Middle content: title + quiet metadata line
            ui.column()
                .style(Style::column().w_fill().gap(2.0))
                .children(|ui| {
                    ui.text(item.title.as_str()).text_color(p.t1).truncate();
                    ui.text(row_meta_line(item))
                        .text_sm()
                        .text_color(p.t3)
                        .truncate();
                });

            // Right indicators: pin icon button + Cmd+1..9 shortcut hint
            if item.pinned {
                if ui
                    .button("")
                    .icon(IconName::Pin)
                    .icon_only()
                    .ghost()
                    .small()
                    .tooltip("取消置顶 (⌘P)")
                    .clicked()
                {
                    pin_toggled = true;
                }
            } else if row < 9 {
                ui.text(format!("⌘{}", row + 1))
                    .text_sm()
                    .text_color(if selected { p.zhu } else { p.t3 });
            }
        });
    (pin_toggled, resp)
}
