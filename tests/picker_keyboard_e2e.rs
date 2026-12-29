use cliply::contracts::{FilterKind, ItemKind, ItemSummary, PanelStyle, ThemeMode};
use cliply::media::BoundedBitmapCache;
use cliply::ui::picker::{
    PickerAction, PickerState, PickerViewContext, PICKER_HEIGHT, PICKER_WIDTH,
};
use cpui::{App, Context, Key, Offscreen, Shortcut, Theme, Ui};

fn sample_item(id: i64, kind: ItemKind, title: &str) -> ItemSummary {
    ItemSummary {
        id,
        kind,
        title: title.to_string(),
        subtitle: String::new(),
        source_name: Some("Sniply".to_string()),
        source_bundle_id: Some("app.sniply.desktop".to_string()),
        pinned: false,
        byte_size: 128_000,
        width: (kind == ItemKind::Image).then_some(1280),
        height: (kind == ItemKind::Image).then_some(800),
        content_hash: format!("hash-{id}"),
        thumb_path: None,
        created_at_ms: 1_700_000_000_000 + id,
        last_used_at_ms: 1_700_000_000_000 + id,
        has_rich_format: false,
        file_count: 0,
    }
}

struct PickerHarness {
    picker: PickerState,
    thumbs: BoundedBitmapCache,
    show_image_preview: bool,
    actions: Vec<PickerAction>,
}

impl App for PickerHarness {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let act = self.picker.ui(
            ui,
            &mut self.thumbs,
            PickerViewContext {
                paused: false,
                ignore_next: false,
                auto_paste: true,
                prefer_plain: false,
                show_image_preview: self.show_image_preview,
                ax_trusted: true,
                panel_style: PanelStyle::Inkstone,
                theme_mode: ThemeMode::System,
                quota_warning: None,
            },
        );
        if !matches!(act, PickerAction::None) {
            self.actions.push(act);
        }
    }
}

#[test]
fn picker_arrows_enter_filter_and_space_work_while_search_input_autofocused() {
    let mut target = Offscreen::new(PICKER_WIDTH as f32, PICKER_HEIGHT as f32, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut picker = PickerState::new();
    picker.apply_page(
        vec![
            sample_item(10, ItemKind::Image, "图片 1280×800 A"),
            sample_item(20, ItemKind::Image, "图片 1280×800 B"),
            sample_item(30, ItemKind::Text, "第三条文本"),
        ],
        3,
        1,
    );
    let mut app = PickerHarness {
        picker,
        thumbs: BoundedBitmapCache::default(),
        show_image_preview: true,
        actions: Vec::new(),
    };

    // Frame 1: search input claims autofocus.
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.selected_index, 0);

    // Down -> 1 (must not be swallowed by TextInput).
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.selected_index, 1);

    // Down -> 2, Up -> 1.
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.selected_index, 2);

    ctx.input.push_key(Key::Up);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.selected_index, 1);

    // Space when query is empty toggles preview.
    app.actions.clear();
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(app.picker.show_preview);
    assert!(app
        .actions
        .iter()
        .any(|a| matches!(a, PickerAction::RequestPreview { id: 20 })));
    app.actions.clear();

    // Enter triggers Paste on selected item 20.
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert!(app.actions.iter().any(|a| matches!(
        a,
        PickerAction::Paste {
            id: 20,
            plain_only: false,
            force_copy_only: false
        }
    )));
    app.actions.clear();

    // Cmd+Right cycles filter All -> Text.
    ctx.input.push_shortcut(Shortcut::command(Key::Right));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.filter, FilterKind::Text);
    assert!(app
        .actions
        .iter()
        .any(|a| matches!(a, PickerAction::QueryChanged)));
    app.actions.clear();

    // When query is non-empty, Space must NOT toggle preview (goes to search box).
    app.picker.query = "abc".to_string();
    let prev_preview = app.picker.show_preview;
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.show_preview, prev_preview);

    // When query is non-empty, Option+Backspace must NOT emit Delete (keeps word-deletion editing).
    app.actions.clear();
    ctx.input.push_shortcut(Shortcut::new(Key::Backspace).alt());
    ctx.frame(&mut target, &mut app);
    assert!(
        !app.actions
            .iter()
            .any(|a| matches!(a, PickerAction::Delete { .. })),
        "Option+Backspace must never delete clipboard history while search query is non-empty"
    );

    // When query is empty and selected item is pinned, Cmd+Backspace must protect it instead of deleting.
    app.picker.query.clear();
    app.picker.filter = FilterKind::All;
    app.picker.items[0].pinned = true;
    app.picker.selected_index = 0;
    app.actions.clear();
    ctx.input.push_shortcut(Shortcut::command(Key::Backspace));
    ctx.frame(&mut target, &mut app);
    assert!(
        !app.actions
            .iter()
            .any(|a| matches!(a, PickerAction::Delete { .. })),
        "Pinned item must be protected from quick keyboard deletion"
    );
    assert!(app.picker.status_hint.is_some());

    // Image item with `thumb_path: None` (after thumb purge) must still request thumbnail rebuild.
    app.actions.clear();
    ctx.frame(&mut target, &mut app);
    assert!(
        app.actions
            .iter()
            .any(|a| matches!(a, PickerAction::RequestThumbs(ids) if ids.contains(&10))),
        "Image rows without thumb_path must still trigger on-demand thumbnail rebuild"
    );

    // Switching to FilterKind::Image must auto-open preview, and switching away auto-closes it.
    app.picker.show_preview = false;
    app.picker.preview_auto_opened = false;
    app.picker.filter = FilterKind::Text;
    ctx.input.push_shortcut(Shortcut::command(Key::Right));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.filter, FilterKind::Image);
    assert!(app.picker.show_preview);
    assert!(app.picker.preview_auto_opened);

    ctx.input.push_shortcut(Shortcut::command(Key::Right));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.filter, FilterKind::File);
    assert!(!app.picker.show_preview);
    assert!(!app.picker.preview_auto_opened);

    // Clearing list via apply_page must drop preview state immediately.
    app.picker.show_preview = true;
    app.picker.apply_page(Vec::new(), 0, 2);
    assert!(app.picker.preview_bitmap.is_none());
    assert!(app.picker.preview_detail.is_none());
}

#[test]
fn picker_respects_disabled_image_preview() {
    let mut target = Offscreen::new(PICKER_WIDTH as f32, PICKER_HEIGHT as f32, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut picker = PickerState::new();
    picker.apply_page(
        vec![
            sample_item(10, ItemKind::Image, "图片 1280×800 A"),
            sample_item(30, ItemKind::Text, "一段普通文本"),
        ],
        2,
        1,
    );
    let mut app = PickerHarness {
        picker,
        thumbs: BoundedBitmapCache::default(),
        show_image_preview: false,
        actions: Vec::new(),
    };

    // Frame 1: disabled image preview must not request thumbnails.
    ctx.frame(&mut target, &mut app);
    assert!(
        !app.actions
            .iter()
            .any(|a| matches!(a, PickerAction::RequestThumbs(_))),
        "Thumbnail decodes must be skipped when image preview is disabled"
    );

    // Space on selected image row must not open image preview.
    app.actions.clear();
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(!app.picker.show_preview);
    assert!(!app
        .actions
        .iter()
        .any(|a| matches!(a, PickerAction::RequestPreview { .. })));

    // Switching to FilterKind::Image must not auto-open preview when disabled.
    app.picker.filter = FilterKind::Text;
    ctx.input.push_shortcut(Shortcut::command(Key::Right));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.filter, FilterKind::Image);
    assert!(!app.picker.show_preview);

    // Space on a text item must still open text preview.
    app.picker.filter = FilterKind::All;
    app.picker.selected_index = 1;
    app.actions.clear();
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(app.picker.show_preview);
    assert!(app
        .actions
        .iter()
        .any(|a| matches!(a, PickerAction::RequestPreview { id: 30 })));
}
