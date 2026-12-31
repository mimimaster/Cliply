pub mod instance;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use std::path::Path;

use crate::contracts::{
    AppSettings, CaptureSnapshot, IngestRejectReason, ItemDetail, PasteTarget, ThemeMode,
};
use cpui::raw_window_handle::RawWindowHandle;
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
use cpui::Waker;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    OpenPicker,
    OpenManager,
    OpenUpdate,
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

#[cfg(target_os = "windows")]
pub use windows::WinTray as PlatformTray;

#[cfg(target_os = "linux")]
pub use linux::LinuxTray as PlatformTray;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub struct PlatformTray;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
impl PlatformTray {
    pub fn install(_waker: Waker, _paused: bool, _ignore_next: bool) -> Result<Self, String> {
        Err("tray is supported on macOS, Windows and Linux".to_string())
    }
    pub fn update_menu(&self, _paused: bool, _ignore_next: bool, _update_version: Option<&str>) {}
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
    #[cfg(target_os = "windows")]
    windows::release_memory_pressure();
    #[cfg(target_os = "linux")]
    linux::release_memory_pressure();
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
    #[cfg(target_os = "windows")]
    {
        windows::current_change_count()
    }
    #[cfg(target_os = "linux")]
    {
        linux::current_change_count()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::poll_pasteboard(last_seen, settings, policy_epoch, ignore_next_once)
    }
    #[cfg(target_os = "linux")]
    {
        linux::poll_pasteboard(last_seen, settings, policy_epoch, ignore_next_once)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::write_item_to_pasteboard(detail, plain_only)
    }
    #[cfg(target_os = "linux")]
    {
        linux::write_item_to_pasteboard(detail, plain_only)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::frontmost_other_hwnd()
            .map(PasteTarget::WinHwnd)
            .unwrap_or(PasteTarget::None)
    }
    #[cfg(target_os = "linux")]
    {
        linux::frontmost_other_window()
            .map(PasteTarget::X11Window)
            .unwrap_or(PasteTarget::None)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        match target {
            PasteTarget::WinHwnd(hwnd) => windows::activate_hwnd(hwnd),
            PasteTarget::None => false,
        }
    }
    #[cfg(target_os = "linux")]
    {
        match target {
            PasteTarget::X11Window(win) => linux::activate_window(win),
            PasteTarget::None => false,
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        match target {
            PasteTarget::WinHwnd(hwnd) => windows::frontmost_hwnd() == Some(hwnd),
            PasteTarget::None => false,
        }
    }
    #[cfg(target_os = "linux")]
    {
        match target {
            PasteTarget::X11Window(win) => linux::frontmost_window() == Some(win),
            PasteTarget::None => false,
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux::ax_is_trusted()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn ax_request_trust() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::ax_request_trust()
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux::ax_is_trusted()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::post_ctrl_v()
    }
    #[cfg(target_os = "linux")]
    {
        linux::post_ctrl_v()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn picker_origin(width: f64, height: f64, saved: Option<(f32, f32)>) -> (f32, f32) {
    #[cfg(target_os = "macos")]
    {
        macos::picker_origin(width, height, saved)
    }
    #[cfg(target_os = "windows")]
    {
        windows::picker_origin(width, height, saved)
    }
    #[cfg(target_os = "linux")]
    {
        linux::picker_origin(width, height, saved)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (width, height);
        saved.unwrap_or((240.0, 180.0))
    }
}

pub fn window_origin(handle: RawWindowHandle) -> Option<(f32, f32)> {
    #[cfg(target_os = "macos")]
    {
        macos::window_origin(handle)
    }
    #[cfg(target_os = "windows")]
    {
        windows::window_origin(handle)
    }
    #[cfg(target_os = "linux")]
    {
        linux::window_origin(handle)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = handle;
        None
    }
}

pub fn set_window_appearance(handle: RawWindowHandle, theme_mode: ThemeMode) {
    #[cfg(target_os = "macos")]
    macos::set_window_appearance(handle, theme_mode);
    #[cfg(target_os = "windows")]
    windows::set_window_appearance(handle, theme_mode);
    #[cfg(target_os = "linux")]
    linux::set_window_appearance(handle, theme_mode);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let _ = (handle, theme_mode);
}

pub fn set_window_opacity(handle: RawWindowHandle, glass: bool, opacity: f32) {
    #[cfg(target_os = "macos")]
    macos::set_window_opacity(handle, glass, opacity);
    #[cfg(target_os = "windows")]
    windows::set_window_opacity(handle, glass, opacity);
    #[cfg(target_os = "linux")]
    linux::set_window_opacity(handle, glass, opacity);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let _ = (handle, glass, opacity);
}

pub fn install_sticker_esc_dismiss(
    handle: RawWindowHandle,
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    waker: cpui::Waker,
) {
    #[cfg(target_os = "macos")]
    macos::install_sticker_esc_dismiss(handle, flag, waker);
    #[cfg(not(target_os = "macos"))]
    let _ = (handle, flag, waker);
}

pub fn uninstall_sticker_esc_dismiss() {
    #[cfg(target_os = "macos")]
    macos::uninstall_sticker_esc_dismiss();
}

pub fn configure_picker_window(
    handle: RawWindowHandle,
    glass: bool,
    opacity: f32,
    theme_mode: ThemeMode,
) {
    #[cfg(target_os = "macos")]
    macos::configure_picker_window(handle, glass, opacity, theme_mode);
    #[cfg(target_os = "windows")]
    windows::configure_picker_window(handle, glass, opacity, theme_mode);
    #[cfg(target_os = "linux")]
    linux::configure_picker_window(handle, glass, opacity, theme_mode);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let _ = (handle, glass, opacity, theme_mode);
}

pub fn configure_manager_window(
    handle: RawWindowHandle,
    glass: bool,
    opacity: f32,
    theme_mode: ThemeMode,
) {
    #[cfg(target_os = "macos")]
    macos::configure_manager_window(handle, glass, opacity, theme_mode);
    #[cfg(target_os = "windows")]
    windows::configure_manager_window(handle, glass, opacity, theme_mode);
    #[cfg(target_os = "linux")]
    linux::configure_manager_window(handle, glass, opacity, theme_mode);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let _ = (handle, glass, opacity, theme_mode);
}

pub fn make_thumbnail_png(bytes: &[u8], max_px: u32) -> Result<(Vec<u8>, u32, u32), String> {
    #[cfg(target_os = "macos")]
    {
        macos::make_thumbnail_png(bytes, max_px)
    }
    #[cfg(target_os = "windows")]
    {
        windows::make_thumbnail_png(bytes, max_px)
    }
    #[cfg(target_os = "linux")]
    {
        linux::make_thumbnail_png(bytes, max_px)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (bytes, max_px);
        Err("thumbnail backend unavailable".to_string())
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
    #[cfg(target_os = "windows")]
    {
        windows::make_thumbnail_png_from_file(path, max_px)
    }
    #[cfg(target_os = "linux")]
    {
        linux::make_thumbnail_png_from_file(path, max_px)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (path, max_px);
        Err("thumbnail backend unavailable".to_string())
    }
}

pub fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    #[cfg(target_os = "macos")]
    {
        macos::image_dimensions(bytes)
    }
    #[cfg(target_os = "windows")]
    {
        windows::image_dimensions(bytes)
    }
    #[cfg(target_os = "linux")]
    {
        linux::image_dimensions(bytes)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = bytes;
        Err("image backend unavailable".to_string())
    }
}

pub fn save_png_dialog(default_name: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos::save_png_dialog(default_name)
    }
    #[cfg(target_os = "windows")]
    {
        windows::save_png_dialog(default_name)
    }
    #[cfg(target_os = "linux")]
    {
        linux::save_png_dialog(default_name)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::reveal_in_finder(path)
    }
    #[cfg(target_os = "linux")]
    {
        linux::reveal_in_finder(path)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::open_path(path)
    }
    #[cfg(target_os = "linux")]
    {
        linux::open_path(path)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::set_launch_at_login(enabled)
    }
    #[cfg(target_os = "linux")]
    {
        linux::set_launch_at_login(enabled)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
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
    #[cfg(target_os = "windows")]
    {
        windows::is_launch_at_login()
    }
    #[cfg(target_os = "linux")]
    {
        linux::is_launch_at_login()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn process_footprint_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        macos::process_footprint_bytes()
    }
    #[cfg(target_os = "windows")]
    {
        windows::process_footprint_bytes()
    }
    #[cfg(target_os = "linux")]
    {
        linux::process_footprint_bytes()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

pub fn frontmost_app_bundle_id() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos::frontmost_app_info().bundle_id
    }
    #[cfg(target_os = "windows")]
    {
        windows::frontmost_app_info().bundle_id
    }
    #[cfg(target_os = "linux")]
    {
        linux::frontmost_app_info().bundle_id
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

/// Waits briefly for a previous Cliply instance (`pid`) to finish exiting during a font-change
/// hot-relaunch so global shortcuts and tray icons never race between old and new processes.
pub fn wait_for_process_exit(pid: u32, max_wait_ms: u64) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(max_wait_ms.min(5000));
        while std::time::Instant::now() < deadline {
            let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            if !alive {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    #[cfg(target_os = "windows")]
    {
        windows::wait_for_process_exit(pid, max_wait_ms.min(5000));
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        std::thread::sleep(std::time::Duration::from_millis(max_wait_ms.min(150)));
    }
}

pub fn write_sticker_to_pasteboard(blob_path: &Path, is_gif: bool) -> Result<i64, String> {
    #[cfg(target_os = "macos")]
    {
        macos::write_sticker_to_pasteboard(blob_path, is_gif)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (blob_path, is_gif);
        Err("当前平台暂不支持表情包粘贴".to_string())
    }
}

pub type ClipboardImageBytes = (Vec<u8>, Option<String>);

pub fn read_current_clipboard_image() -> Result<Option<ClipboardImageBytes>, String> {
    #[cfg(target_os = "macos")]
    {
        macos::read_current_clipboard_image()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(None)
    }
}

pub fn convert_image_to_png(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    #[cfg(target_os = "macos")]
    {
        macos::convert_to_png(bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let (w, h) = crate::storage::is_valid_png_dimensions(bytes)?;
        Ok((bytes.to_vec(), w, h))
    }
}

pub fn convert_video_to_gif(
    bytes: &[u8],
    max_dim: u32,
    fps: u32,
    max_duration_sec: f64,
) -> Result<(Vec<u8>, u32, u32), String> {
    #[cfg(target_os = "macos")]
    {
        macos::convert_video_to_gif(bytes, max_dim, fps, max_duration_sec)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bytes, max_dim, fps, max_duration_sec);
        Err("当前平台暂不支持视频转 GIF".to_string())
    }
}

pub fn show_sticker_notification(message: &str) {
    #[cfg(target_os = "macos")]
    macos::show_sticker_notification(message);
    #[cfg(not(target_os = "macos"))]
    let _ = message;
}

/// Opens an external HTTPS or localhost OAuth URL in the user's default browser.
pub fn open_url(url: &str) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://127.0.0.1:")) {
        return Err("拒绝打开非安全的授权链接".to_string());
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("无法打开默认浏览器: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("无法打开默认浏览器: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()
            .map_err(|e| format!("无法打开默认浏览器: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = url;
        Err("当前平台不支持打开浏览器".to_string())
    }
}
