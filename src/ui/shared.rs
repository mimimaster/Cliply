use cpui::{Style, Ui};
use cpui_icons::IconName;

use crate::contracts::{now_ms, FilterKind, ItemKind, ItemSummary};
use crate::ui::theme::InkPalette;

pub fn icon_for_kind(kind: ItemKind) -> IconName {
    match kind {
        ItemKind::Text => IconName::Text,
        ItemKind::Link => IconName::Link,
        ItemKind::Image => IconName::Image,
        ItemKind::File => IconName::File,
    }
}

pub fn format_relative_time(ts_ms: i64) -> String {
    let diff_s = ((now_ms() - ts_ms).max(0)) / 1000;
    if diff_s < 10 {
        "刚刚".to_string()
    } else if diff_s < 60 {
        format!("{diff_s}秒前")
    } else if diff_s < 3600 {
        format!("{}分钟前", diff_s / 60)
    } else if diff_s < 86_400 {
        format!("{}小时前", diff_s / 3600)
    } else {
        format!("{}天前", diff_s / 86_400)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn row_meta_line(item: &ItemSummary) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if let Some(ref src) = item.source_name {
        if !src.is_empty() {
            parts.push(src.clone());
        }
    }
    match item.kind {
        ItemKind::Image => {
            if let (Some(w), Some(h)) = (item.width, item.height) {
                parts.push(format!("{w}×{h}"));
            }
            parts.push(format_bytes(item.byte_size));
        }
        ItemKind::File => {
            if item.file_count > 1 {
                parts.push(format!("{} 个文件", item.file_count));
            } else {
                parts.push("文件引用".to_string());
            }
        }
        ItemKind::Text | ItemKind::Link => {
            if item.has_rich_format {
                parts.push("含格式".to_string());
            }
        }
    }
    parts.push(format_relative_time(item.last_used_at_ms));
    parts.join(" · ")
}

/// Renders the shared minimal segmented filter bar using CPUI's built-in widget.
pub fn filter_bar(ui: &mut Ui<'_>, filter: &mut FilterKind) -> bool {
    ui.segmented(filter).small().w_fill().children(|g| {
        g.item(FilterKind::All, FilterKind::All.label_zh());
        g.item(FilterKind::Text, FilterKind::Text.label_zh());
        g.item(FilterKind::Image, FilterKind::Image.label_zh());
        g.item(FilterKind::File, FilterKind::File.label_zh());
        g.item(FilterKind::Pinned, FilterKind::Pinned.label_zh());
    })
}

/// Subtle tonal empty state without borders or nested cards.
pub fn empty_state(ui: &mut Ui<'_>, p: InkPalette, icon: IconName, title: &str, hint: &str) {
    ui.column()
        .style(
            Style::column()
                .fill()
                .items_center()
                .justify_center()
                .gap(6.0)
                .p(20.0),
        )
        .children(|ui| {
            ui.icon(icon).size(22.0).text_color(p.t3);
            ui.text(title).text_color(p.t2).font_medium();
            if !hint.is_empty() {
                ui.text(hint).text_sm().text_color(p.t3);
            }
        });
}

/// Subtle tonal status banner for transient warnings (paused, quota full, etc.).
pub fn status_banner(ui: &mut Ui<'_>, p: InkPalette, icon: IconName, text: &str, danger: bool) {
    let bg = if danger { p.danger_wash } else { p.zhu_wash };
    let fg = if danger { p.danger } else { p.zhu };
    ui.row()
        .style(
            Style::row()
                .w_fill()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(5.0)
                .bg(bg)
                .rounded(6.0),
        )
        .children(|ui| {
            ui.icon(icon).size(13.0).text_color(fg);
            ui.text(text).text_sm().text_color(fg);
        });
}
