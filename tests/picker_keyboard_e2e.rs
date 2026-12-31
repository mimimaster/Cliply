use cliply::contracts::{
    AppSettings, FilterKind, ItemKind, ItemSummary, PanelStyle, StorageStats, SyncRuntimeSnapshot,
    ThemeMode, DEFAULT_WINDOW_OPACITY, IMAGE_MEMORY_CACHE_BUDGET_BYTES,
};
use cliply::media::BoundedBitmapCache;
use cliply::storage::stickers::StickerStore;
use cliply::ui::manager::{ManagerAction, ManagerState, ManagerTab, MANAGER_HEIGHT, MANAGER_WIDTH};
use cliply::ui::picker::{
    PickerAction, PickerState, PickerViewContext, PICKER_HEIGHT, PICKER_WIDTH,
};
use cliply::ui::sticker_picker::{StickerPickerState, STICKER_PICKER_HEIGHT, STICKER_PICKER_WIDTH};
use cliply::update::UpdateCheckState;
use cpui::{App, Context, Key, Offscreen, Shortcut, Theme, TitleBarInsets, Ui};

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
    panel_style: PanelStyle,
    window_opacity: u8,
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
                panel_style: self.panel_style,
                theme_mode: ThemeMode::System,
                window_opacity: self.window_opacity,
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
        panel_style: PanelStyle::Inkstone,
        window_opacity: DEFAULT_WINDOW_OPACITY,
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

    // Switching to FilterKind::Image must keep the bottom preview drawer closed by default;
    // pressing Space manually toggles it open and Esc closes it.
    app.picker.show_preview = false;
    app.picker.filter = FilterKind::Text;
    ctx.input.push_shortcut(Shortcut::command(Key::Right));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.picker.filter, FilterKind::Image);
    assert!(!app.picker.show_preview);

    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(app.picker.show_preview);

    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(!app.picker.show_preview);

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
        panel_style: PanelStyle::Inkstone,
        window_opacity: DEFAULT_WINDOW_OPACITY,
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

    // Space on selected image row still opens explicit on-demand detail preview even when list thumbnails are hidden.
    app.actions.clear();
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(app.picker.show_preview);
    assert!(app
        .actions
        .iter()
        .any(|a| matches!(a, PickerAction::RequestPreview { id: 10 })));

    // Close preview drawer before checking FilterKind::Image switch.
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(!app.picker.show_preview);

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

struct ManagerHarness {
    manager: ManagerState,
    thumbs: BoundedBitmapCache,
    stickers: Option<StickerStore>,
    actions: Vec<ManagerAction>,
}

impl App for ManagerHarness {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let act = self
            .manager
            .ui(ui, &mut self.thumbs, self.stickers.as_ref(), true, None);
        if !matches!(act, ManagerAction::None) {
            self.actions.push(act);
        }
    }
}

#[test]
fn manager_sidebar_toggle_survives_thumb_requests_and_opacity_slider_commits() {
    let mut target = Offscreen::new(MANAGER_WIDTH as f32, MANAGER_HEIGHT as f32, 1.0).unwrap();
    let mut ctx = Context::new(Theme::light());
    ctx.set_title_bar_insets(TitleBarInsets::new(78.0, 0.0, 28.0));
    let tmp_stickers = std::env::temp_dir().join(format!(
        "cliply_e2e_stickers_{}_{}",
        std::process::id(),
        cliply::contracts::now_ms()
    ));
    let stickers = StickerStore::open(&tmp_stickers).expect("open temp sticker store");

    let settings = AppSettings {
        panel_style: PanelStyle::Inkstone,
        window_opacity: 75,
        sidebar_collapsed: false,
        ..Default::default()
    };
    let mut manager = ManagerState::new(
        settings,
        StorageStats::default(),
        Vec::new(),
        SyncRuntimeSnapshot::default(),
        UpdateCheckState::Idle,
    );
    // Include an uncached image row so History emits `RequestThumbs` on normal frames.
    manager.apply_page(
        vec![
            sample_item(10, ItemKind::Image, "待解码截图"),
            sample_item(11, ItemKind::Text, "第一条剪贴板文本"),
        ],
        2,
        1,
    );

    let mut app = ManagerHarness {
        manager,
        thumbs: BoundedBitmapCache::default(),
        stickers: Some(stickers),
        actions: Vec::new(),
    };
    ctx.frame(&mut target, &mut app);
    assert!(
        app.actions
            .iter()
            .any(|a| matches!(a, ManagerAction::RequestThumbs(ids) if ids.contains(&10))),
        "Uncached image row in History should emit RequestThumbs on idle frame"
    );

    // Click the collapse sidebar button in the integrated title bar (x in [78, 104], y in [1, 27]).
    // ToggleSidebar must NOT be overwritten by History's RequestThumbs in the same frame.
    app.actions.clear();
    ctx.input.pointer = Some((91.0, 14.0));
    ctx.input.pressed = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert!(app.manager.settings_draft.sidebar_collapsed);
    assert!(
        app.actions
            .iter()
            .any(|a| matches!(a, ManagerAction::ToggleSidebar)),
        "Clicking collapse button must emit ToggleSidebar even when RequestThumbs is pending"
    );

    // Switch through all tabs while collapsed.
    for tab in [
        ManagerTab::History,
        ManagerTab::Stickers,
        ManagerTab::Storage,
        ManagerTab::Settings,
        ManagerTab::Privacy,
        ManagerTab::Sync,
    ] {
        app.manager.tab = tab;
        ctx.frame(&mut target, &mut app);
    }

    // Click the expand sidebar button at the same aligned slot and verify round-trip.
    app.manager.tab = ManagerTab::History;
    ctx.frame(&mut target, &mut app);
    app.actions.clear();
    ctx.input.pointer = Some((91.0, 14.0));
    ctx.input.pressed = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert!(!app.manager.settings_draft.sidebar_collapsed);
    assert!(app
        .actions
        .iter()
        .any(|a| matches!(a, ManagerAction::ToggleSidebar)));

    // Tab into the opacity slider in Settings and nudge it with Left arrow: must step by 5 and commit UpdateSettings.
    app.manager.settings_draft.sidebar_collapsed = true;
    app.manager.tab = ManagerTab::Settings;
    ctx.input.pointer = None;
    ctx.frame(&mut target, &mut app);
    let mut committed_opacity = None;
    for _ in 0..16 {
        app.actions.clear();
        ctx.input.push_key(Key::Tab);
        ctx.frame(&mut target, &mut app);
        app.actions.clear();
        ctx.input.push_key(Key::Left);
        ctx.frame(&mut target, &mut app);
        if app.manager.settings_draft.window_opacity < 75 {
            committed_opacity = app.actions.iter().find_map(|a| match a {
                ManagerAction::UpdateSettings(s) => Some(s.window_opacity),
                _ => None,
            });
            break;
        }
    }
    assert_eq!(
        committed_opacity,
        Some(70),
        "Keyboard adjustment on opacity slider must decrement by step 5 and emit UpdateSettings"
    );

    // Exercise LiquidGlass and Inkstone translucent rendering across manager and picker.
    app.manager.settings_draft.panel_style = PanelStyle::LiquidGlass;
    app.manager.settings_draft.window_opacity = 55;
    app.manager.settings_draft.sidebar_collapsed = false;
    ctx.frame(&mut target, &mut app);

    let mut picker_target = Offscreen::new(PICKER_WIDTH as f32, PICKER_HEIGHT as f32, 1.0).unwrap();
    let mut picker_ctx = Context::new(Theme::dark());
    let mut picker_app = PickerHarness {
        picker: PickerState::new(),
        thumbs: BoundedBitmapCache::default(),
        show_image_preview: true,
        panel_style: PanelStyle::LiquidGlass,
        window_opacity: 55,
        actions: Vec::new(),
    };
    picker_app
        .picker
        .apply_page(vec![sample_item(2, ItemKind::Text, "半透明快选验证")], 1, 1);
    picker_ctx.frame(&mut picker_target, &mut picker_app);

    picker_app.panel_style = PanelStyle::Inkstone;
    picker_app.window_opacity = 70;
    picker_ctx.frame(&mut picker_target, &mut picker_app);

    // Exercise lazy None sticker fallback in ManagerState without panicking.
    let owned_stickers = app.stickers.take().unwrap();
    app.manager.tab = ManagerTab::Stickers;
    ctx.frame(&mut target, &mut app);

    // Exercise StickerPickerState across Inkstone translucent & LiquidGlass using shared 2 MiB cache.
    struct StickerHarness {
        picker: StickerPickerState,
        stickers: StickerStore,
        thumbs: BoundedBitmapCache,
        style: PanelStyle,
        opacity: u8,
        esc_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }
    impl App for StickerHarness {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            let _ = self.picker.ui(
                ui,
                &self.stickers,
                &mut self.thumbs,
                self.style,
                ThemeMode::System,
                self.opacity,
                true,
                &self.esc_flag,
                None,
            );
        }
    }
    let mut sp_target = Offscreen::new(
        STICKER_PICKER_WIDTH as f32,
        STICKER_PICKER_HEIGHT as f32,
        1.0,
    )
    .unwrap();
    let mut sp_ctx = Context::new(Theme::dark());
    let mut sp_thumbs = BoundedBitmapCache::default();
    let mut sp_state = StickerPickerState::new();
    sp_state.reload(&owned_stickers, &mut sp_thumbs);
    let mut sp_app = StickerHarness {
        picker: sp_state,
        stickers: owned_stickers,
        thumbs: sp_thumbs,
        style: PanelStyle::Inkstone,
        opacity: 65,
        esc_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    sp_ctx.frame(&mut sp_target, &mut sp_app);
    sp_app.style = PanelStyle::LiquidGlass;
    sp_app.opacity = 60;
    sp_ctx.frame(&mut sp_target, &mut sp_app);
    assert!(sp_app.thumbs.used_bytes() <= IMAGE_MEMORY_CACHE_BUDGET_BYTES);

    let _ = std::fs::remove_dir_all(&tmp_stickers);
}
