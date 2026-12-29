#[cfg(target_os = "macos")]
mod macos;

use std::path::Path;

use crate::contracts::{AppSettings, CaptureSnapshot, IngestRejectReason, ItemDetail, PasteTarget};
use cpui::raw_window_handle::RawWindowHandle;
#[cfg(not(target_os = "macos"))]
use cpui::Waker;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    OpenPicker,
    OpenManager,
    TogglePause,
    IgnoreNextCopy,
    ClearAllUnpinned,
    Quit,
}

#[derive(Debug, Clone)]
pub enum PollOutcome {
    Unchanged,
    Captured(CaptureSnapshot),
    Rejected(IngestRejectReason),
}

#[cfg(target_os = "macos")]
pub use macos::MacTray as PlatformTray;

#[cfg(not(target_os = "macos"))]
pub struct PlatformTray;

#[cfg(not(target_os = "macos"))]
impl PlatformTray {
    pub fn install(_waker: Waker, _paused: bool, _ignore_next: bool) -> Result<Self, String> {
        Err("tray is only supported on macOS".to_string())
    }
    pub fn update_menu(&self, _paused: bool, _ignore_next: bool) {}
    pub fn drain_events(&self) -> Vec<TrayEvent> {
        Vec::new()
    }
}

pub fn disable_autofill() {
    #[cfg(target_os = "macos")]
    macos::disable_autofill();
}

pub fn release_memory_pressure() {
    #[cfg(target_os = "macos")]
    macos::release_memory_pressure();
}

pub fn set_dockless_background_mode() {
    #[cfg(target_os = "macos")]
    macos::set_accessory_activation_policy();
}

pub fn current_change_count() -> i64 {
    #[cfg(target_os = "macos")]
    {
        macos::current_change_count()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

pub fn poll_pasteboard(
    last_seen: &mut i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    #[cfg(target_os = "macos")]
    {
        macos::poll_pasteboard(last_seen, settings, policy_epoch, ignore_next_once)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (last_seen, settings, policy_epoch, ignore_next_once);
        PollOutcome::Unchanged
    }
}

pub fn write_item_to_pasteboard(detail: &ItemDetail, plain_only: bool) -> Result<i64, String> {
    #[cfg(target_os = "macos")]
    {
        macos::write_item_to_pasteboard(detail, plain_only)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (detail, plain_only);
        Err("unsupported platform".to_string())
    }
}

pub fn record_paste_target() -> PasteTarget {
    #[cfg(target_os = "macos")]
    {
        macos::frontmost_other_app()
            .map(PasteTarget::MacPid)
            .unwrap_or(PasteTarget::None)
    }
    #[cfg(not(target_os = "macos"))]
    {
        PasteTarget::None
    }
}

pub fn activate_target(target: PasteTarget) -> bool {
    #[cfg(target_os = "macos")]
    {
        match target {
            PasteTarget::MacPid(pid) => macos::activate_app(pid),
            PasteTarget::None => false,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = target;
        false
    }
}

pub fn frontmost_matches(target: PasteTarget) -> bool {
    #[cfg(target_os = "macos")]
    {
        match target {
            PasteTarget::MacPid(pid) => macos::frontmost_pid() == Some(pid),
            PasteTarget::None => false,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = target;
        false
    }
}

pub fn ax_is_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::ax_is_trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn ax_request_trust() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::ax_request_trust()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn open_accessibility_settings() {
    #[cfg(target_os = "macos")]
    macos::open_accessibility_settings();
}

pub fn post_cmd_v() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::post_cmd_v()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn picker_origin(width: f64, height: f64) -> (f32, f32) {
    #[cfg(target_os = "macos")]
    {
        macos::picker_origin(width, height)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (width, height);
        (240.0, 180.0)
    }
}

pub fn configure_picker_window(handle: RawWindowHandle, glass: bool) {
    #[cfg(target_os = "macos")]
    macos::configure_picker_window(handle, glass);
    #[cfg(not(target_os = "macos"))]
    let _ = (handle, glass);
}

pub fn configure_manager_window(handle: RawWindowHandle, glass: bool) {
    #[cfg(target_os = "macos")]
    macos::configure_manager_window(handle, glass);
    #[cfg(not(target_os = "macos"))]
    let _ = (handle, glass);
}

pub fn make_thumbnail_png(bytes: &[u8], max_px: u32) -> Result<(Vec<u8>, u32, u32), String> {
    #[cfg(target_os = "macos")]
    {
        macos::make_thumbnail_png(bytes, max_px)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bytes, max_px);
        Err("ImageIO unavailable".to_string())
    }
}

pub fn make_thumbnail_png_from_file(
    path: &Path,
    max_px: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    #[cfg(target_os = "macos")]
    {
        macos::make_thumbnail_png_from_file(path, max_px)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, max_px);
        Err("ImageIO unavailable".to_string())
    }
}

pub fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    #[cfg(target_os = "macos")]
    {
        macos::image_dimensions(bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bytes;
        Err("ImageIO unavailable".to_string())
    }
}

pub fn save_png_dialog(default_name: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos::save_png_dialog(default_name)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = default_name;
        None
    }
}

pub fn reveal_in_finder(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::reveal_in_finder(path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

pub fn open_path(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::open_path(path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos::set_launch_at_login(enabled)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = enabled;
        Ok(())
    }
}

pub fn is_launch_at_login() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_launch_at_login()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn process_footprint_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        macos::process_footprint_bytes()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn frontmost_app_bundle_id() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos::frontmost_app_info().bundle_id
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}
