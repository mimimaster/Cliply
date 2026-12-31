use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use cpui::raw_window_handle::RawWindowHandle;
use cpui::Waker;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{
    define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy, NSEventMask,
    NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuItem, NSPasteboard,
    NSPasteboardTypeHTML, NSPasteboardTypePNG, NSPasteboardTypeRTF, NSPasteboardTypeString,
    NSPasteboardTypeTIFF, NSRunningApplication, NSStatusBar, NSStatusItem, NSStatusWindowLevel,
    NSVariableStatusItemLength, NSView, NSWindow, NSWindowCollectionBehavior, NSWorkspace,
};
use objc2_foundation::{NSArray, NSData, NSSize, NSString, NSURL};

use crate::contracts::{
    now_ms, AppSettings, CapturePayload, CaptureSnapshot, IngestRejectReason, ItemDetail, ItemKind,
    SourceApp, ThemeMode, MAX_IMAGE_DIMENSION, SELF_WRITE_UTI, THUMB_MAX_PX,
};
use crate::platform::{PollOutcome, TrayEvent};

const ACCESSIBILITY_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const LAUNCH_AGENT_LABEL: &str = "app.cliply.desktop";

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(object: *const c_void);
}

extern "C" {
    fn cliply_free_buffer(ptr: *mut u8);
    fn cliply_disable_autofill();
    fn cliply_release_memory_pressure();
    fn cliply_ax_is_trusted() -> c_int;
    fn cliply_ax_request_trust() -> c_int;
    fn cliply_post_cmd_v() -> c_int;
    fn cliply_imageio_make_thumbnail(
        bytes: *const u8,
        len: usize,
        max_px: u32,
        out_png: *mut *mut u8,
        out_len: *mut usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> c_int;
    fn cliply_imageio_make_thumbnail_from_file(
        path: *const c_char,
        max_px: u32,
        out_png: *mut *mut u8,
        out_len: *mut usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> c_int;
    fn cliply_imageio_image_size(
        bytes: *const u8,
        len: usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> c_int;
    fn cliply_imageio_convert_to_png(
        bytes: *const u8,
        len: usize,
        max_dim: u32,
        out_png: *mut *mut u8,
        out_len: *mut usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> c_int;
    fn cliply_convert_video_to_gif(
        bytes: *const u8,
        len: usize,
        max_dim: u32,
        fps: u32,
        max_duration_sec: f64,
        out_gif: *mut *mut u8,
        out_len: *mut usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> c_int;
    fn cliply_enable_first_mouse(ns_view_ptr: *mut c_void);
    fn cliply_save_png_panel(
        default_name: *const c_char,
        out_path: *mut c_char,
        out_cap: usize,
    ) -> c_int;
    fn cliply_reveal_in_finder(path: *const c_char) -> c_int;
    fn cliply_open_path(path: *const c_char) -> c_int;
    fn cliply_center_picker_origin(
        anchor_x: f64,
        anchor_y: f64,
        win_w: f64,
        win_h: f64,
        out_x: *mut f64,
        out_y: *mut f64,
    );
    fn cliply_clamp_picker_origin(
        origin_x: f64,
        origin_y: f64,
        win_w: f64,
        win_h: f64,
        out_x: *mut f64,
        out_y: *mut f64,
    );
    fn cliply_window_origin_top_left(
        ns_view_ptr: *mut c_void,
        out_x: *mut f64,
        out_y: *mut f64,
    ) -> c_int;
    fn cliply_write_lazy_image_to_pasteboard(
        blob_path: *const c_char,
        self_marker_uti: *const c_char,
        out_change_count: *mut i64,
    ) -> c_int;
    fn cliply_write_gif_to_pasteboard(
        blob_path: *const c_char,
        self_marker_uti: *const c_char,
        out_change_count: *mut i64,
    ) -> c_int;
    fn cliply_set_window_appearance(ns_view_ptr: *mut c_void, theme_mode: c_int);
    fn cliply_apply_window_material(
        ns_view_ptr: *mut c_void,
        enable_glass: c_int,
        corner_radius: f64,
        opacity: f64,
    );
    fn cliply_set_window_opacity(ns_view_ptr: *mut c_void, enable_glass: c_int, opacity: f64);
    fn cliply_install_sticker_esc_dismiss(
        ns_view_ptr: *mut c_void,
        cb: extern "C" fn(*mut c_void),
        ctx: *mut c_void,
    );
    fn cliply_uninstall_sticker_esc_dismiss();
}

pub fn disable_autofill() {
    unsafe { cliply_disable_autofill() };
}

pub fn release_memory_pressure() {
    unsafe { cliply_release_memory_pressure() };
}

pub fn set_accessory_activation_policy() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

pub fn current_change_count() -> i64 {
    NSPasteboard::generalPasteboard().changeCount() as i64
}

pub fn frontmost_app_info() -> SourceApp {
    let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return SourceApp {
            bundle_id: None,
            name: None,
        };
    };
    SourceApp {
        bundle_id: app.bundleIdentifier().map(|s| s.to_string()),
        name: app.localizedName().map(|s| s.to_string()),
    }
}

pub fn frontmost_pid() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier())
}

pub fn frontmost_other_app() -> Option<i32> {
    let front = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let pid = front.processIdentifier();
    let self_pid = NSRunningApplication::currentApplication().processIdentifier();
    (pid != self_pid).then_some(pid)
}

pub fn activate_app(pid: i32) -> bool {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return false;
    };
    #[allow(deprecated)]
    app.activateWithOptions(NSApplicationActivationOptions::empty())
}

pub fn ax_is_trusted() -> bool {
    unsafe { cliply_ax_is_trusted() != 0 }
}

pub fn ax_request_trust() -> bool {
    unsafe { cliply_ax_request_trust() != 0 }
}

pub fn open_accessibility_settings() {
    let _ = Command::new("open").arg(ACCESSIBILITY_SETTINGS_URL).spawn();
}

pub fn post_cmd_v() -> bool {
    unsafe { cliply_post_cmd_v() != 0 }
}

fn mouse_global_points() -> Option<(f64, f64)> {
    unsafe {
        let ev = CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return None;
        }
        let loc = CGEventGetLocation(ev);
        CFRelease(ev.cast_const());
        Some((loc.x, loc.y))
    }
}

pub fn picker_origin(width: f64, height: f64, saved: Option<(f32, f32)>) -> (f32, f32) {
    if let Some((sx, sy)) = saved {
        let (mut ox, mut oy) = (sx as f64, sy as f64);
        unsafe {
            cliply_clamp_picker_origin(sx as f64, sy as f64, width, height, &mut ox, &mut oy);
        }
        return (ox as f32, oy as f32);
    }
    let anchor = mouse_global_points().unwrap_or((520.0, 260.0));
    let (mut ox, mut oy) = (anchor.0, anchor.1);
    unsafe {
        cliply_center_picker_origin(anchor.0, anchor.1, width, height, &mut ox, &mut oy);
    }
    (ox as f32, oy as f32)
}

pub fn window_origin(handle: RawWindowHandle) -> Option<(f32, f32)> {
    let RawWindowHandle::AppKit(appkit) = handle else {
        return None;
    };
    let (mut x, mut y) = (0.0f64, 0.0f64);
    let ok = unsafe { cliply_window_origin_top_left(appkit.ns_view.as_ptr(), &mut x, &mut y) };
    (ok != 0).then_some((x as f32, y as f32))
}

fn theme_mode_code(mode: ThemeMode) -> c_int {
    match mode {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    }
}

pub fn set_window_appearance(handle: RawWindowHandle, theme_mode: ThemeMode) {
    let RawWindowHandle::AppKit(appkit) = handle else {
        return;
    };
    unsafe {
        cliply_set_window_appearance(appkit.ns_view.as_ptr(), theme_mode_code(theme_mode));
    }
}

pub fn set_window_opacity(handle: RawWindowHandle, glass: bool, opacity: f32) {
    let RawWindowHandle::AppKit(appkit) = handle else {
        return;
    };
    unsafe {
        cliply_set_window_opacity(
            appkit.ns_view.as_ptr(),
            c_int::from(glass),
            f64::from(opacity),
        );
    }
}

struct StickerEscCtx {
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    waker: cpui::Waker,
}

static STICKER_ESC_CTX: std::sync::Mutex<Option<Box<StickerEscCtx>>> = std::sync::Mutex::new(None);

extern "C" fn on_sticker_esc_key(raw_ctx: *mut c_void) {
    if raw_ctx.is_null() {
        return;
    }
    // SAFETY: `raw_ctx` points to the Box owned by `STICKER_ESC_CTX` on the main AppKit thread,
    // uninstalled before the Box is ever replaced or dropped.
    let ctx = unsafe { &*(raw_ctx as *const StickerEscCtx) };
    ctx.flag.store(true, std::sync::atomic::Ordering::Release);
    ctx.waker.wake();
}

pub fn install_sticker_esc_dismiss(
    handle: RawWindowHandle,
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    waker: cpui::Waker,
) {
    let RawWindowHandle::AppKit(appkit) = handle else {
        return;
    };
    let mut guard = match STICKER_ESC_CTX.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    unsafe { cliply_uninstall_sticker_esc_dismiss() };
    let boxed = Box::new(StickerEscCtx { flag, waker });
    let ptr = (&*boxed as *const StickerEscCtx) as *mut c_void;
    *guard = Some(boxed);
    unsafe {
        cliply_install_sticker_esc_dismiss(appkit.ns_view.as_ptr(), on_sticker_esc_key, ptr);
    }
}

pub fn uninstall_sticker_esc_dismiss() {
    let mut guard = match STICKER_ESC_CTX.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    unsafe { cliply_uninstall_sticker_esc_dismiss() };
    *guard = None;
}

pub fn configure_picker_window(
    handle: RawWindowHandle,
    glass: bool,
    opacity: f32,
    theme_mode: ThemeMode,
) {
    let RawWindowHandle::AppKit(appkit) = handle else {
        return;
    };
    let view_ptr = appkit.ns_view.as_ptr();
    unsafe {
        cliply_enable_first_mouse(view_ptr);
        cliply_set_window_appearance(view_ptr, theme_mode_code(theme_mode));
        let view = &*(view_ptr as *const NSView);
        let Some(window): Option<Retained<NSWindow>> = view.window() else {
            return;
        };
        window.setLevel(NSStatusWindowLevel);
        window.setMovableByWindowBackground(true);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::Transient,
        );
        cliply_apply_window_material(view_ptr, c_int::from(glass), 14.0, f64::from(opacity));
    }
}

pub fn configure_manager_window(
    handle: RawWindowHandle,
    glass: bool,
    opacity: f32,
    theme_mode: ThemeMode,
) {
    let RawWindowHandle::AppKit(appkit) = handle else {
        return;
    };
    let view_ptr = appkit.ns_view.as_ptr();
    unsafe {
        cliply_enable_first_mouse(view_ptr);
        cliply_set_window_appearance(view_ptr, theme_mode_code(theme_mode));
        cliply_apply_window_material(view_ptr, c_int::from(glass), 0.0, f64::from(opacity));
    }
}

pub fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    let (mut w, mut h) = (0u32, 0u32);
    let rc = unsafe { cliply_imageio_image_size(bytes.as_ptr(), bytes.len(), &mut w, &mut h) };
    if rc == 0 {
        Ok((w, h))
    } else {
        Err("failed to read image dimensions".to_string())
    }
}

pub fn make_thumbnail_png(bytes: &[u8], max_px: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let (mut out_w, mut out_h) = (0u32, 0u32);
    let rc = unsafe {
        cliply_imageio_make_thumbnail(
            bytes.as_ptr(),
            bytes.len(),
            max_px,
            &mut out_ptr,
            &mut out_len,
            &mut out_w,
            &mut out_h,
        )
    };
    if rc != 0 || out_ptr.is_null() || out_len == 0 {
        if !out_ptr.is_null() {
            unsafe { cliply_free_buffer(out_ptr) };
        }
        return Err("ImageIO thumbnail generation failed".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
    let png = slice.to_vec();
    unsafe { cliply_free_buffer(out_ptr) };
    Ok((png, out_w, out_h))
}

pub fn make_thumbnail_png_from_file(
    path: &Path,
    max_px: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    let c_path = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| "图片路径含非法字符".to_string())?;
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let (mut out_w, mut out_h) = (0u32, 0u32);
    let rc = unsafe {
        cliply_imageio_make_thumbnail_from_file(
            c_path.as_ptr(),
            max_px,
            &mut out_ptr,
            &mut out_len,
            &mut out_w,
            &mut out_h,
        )
    };
    if rc != 0 || out_ptr.is_null() || out_len == 0 {
        if !out_ptr.is_null() {
            unsafe { cliply_free_buffer(out_ptr) };
        }
        return Err("ImageIO file thumbnail generation failed".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
    let png = slice.to_vec();
    unsafe { cliply_free_buffer(out_ptr) };
    Ok((png, out_w, out_h))
}

pub fn convert_to_png(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    crate::media::global_decode_counter().record_full();
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let (mut out_w, mut out_h) = (0u32, 0u32);
    let rc = unsafe {
        cliply_imageio_convert_to_png(
            bytes.as_ptr(),
            bytes.len(),
            MAX_IMAGE_DIMENSION,
            &mut out_ptr,
            &mut out_len,
            &mut out_w,
            &mut out_h,
        )
    };
    if rc != 0 || out_ptr.is_null() || out_len == 0 {
        if !out_ptr.is_null() {
            unsafe { cliply_free_buffer(out_ptr) };
        }
        return Err("ImageIO PNG normalization failed".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
    let png = slice.to_vec();
    unsafe { cliply_free_buffer(out_ptr) };
    Ok((png, out_w, out_h))
}

pub fn convert_video_to_gif(
    bytes: &[u8],
    max_dim: u32,
    fps: u32,
    max_duration_sec: f64,
) -> Result<(Vec<u8>, u32, u32), String> {
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let (mut out_w, mut out_h) = (0u32, 0u32);
    let rc = unsafe {
        cliply_convert_video_to_gif(
            bytes.as_ptr(),
            bytes.len(),
            max_dim,
            fps,
            max_duration_sec,
            &mut out_ptr,
            &mut out_len,
            &mut out_w,
            &mut out_h,
        )
    };
    if rc != 0 || out_ptr.is_null() || out_len == 0 {
        if !out_ptr.is_null() {
            unsafe { cliply_free_buffer(out_ptr) };
        }
        return Err(format!("视频转 GIF 失败（错误码 {rc}）"));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
    let gif = slice.to_vec();
    unsafe { cliply_free_buffer(out_ptr) };
    Ok((gif, out_w, out_h))
}

fn read_pasteboard_types(pb: &NSPasteboard) -> Vec<String> {
    pb.types()
        .map(|arr| {
            let count = arr.count();
            let mut types = Vec::with_capacity(count);
            for i in 0..count {
                let s = arr.objectAtIndex(i);
                types.push(s.to_string());
            }
            types
        })
        .unwrap_or_default()
}

fn read_pasteboard_file_urls(pb: &NSPasteboard) -> Vec<String> {
    let Some(items) = pb.pasteboardItems() else {
        return Vec::new();
    };
    let file_uti = NSString::from_str("public.file-url");
    let mut paths = Vec::new();
    for i in 0..items.count() {
        let item = items.objectAtIndex(i);
        if let Some(url_str) = item.stringForType(&file_uti) {
            let raw = url_str.to_string();
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(&raw)) {
                if let Some(path) = url.path() {
                    let p = path.to_string();
                    if !p.is_empty() && !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            }
        }
    }
    paths
}

pub fn poll_pasteboard(
    last_seen: &mut i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    // Wrap the entire polling turn in an autoreleasepool because `cliply-poller` runs on a
    // dedicated Rust thread without an NSRunLoop; otherwise autoreleased `NSPasteboard` `NSData`
    // and `NSString` buffers accumulate indefinitely until thread exit.
    objc2::rc::autoreleasepool(|_| {
        poll_pasteboard_inner(last_seen, settings, policy_epoch, ignore_next_once)
    })
}

fn poll_pasteboard_inner(
    last_seen: &mut i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    let pb = NSPasteboard::generalPasteboard();
    let count = pb.changeCount() as i64;
    if count == *last_seen {
        return PollOutcome::Unchanged;
    }
    *last_seen = count;

    // 1. Check pause & read types BEFORE consuming ignore_next_once or reading payload bytes.
    if settings.paused {
        return PollOutcome::Rejected(IngestRejectReason::Paused);
    }

    let types = read_pasteboard_types(&pb);
    if types.is_empty() {
        return PollOutcome::Unchanged;
    }

    // 2. Always ignore our own writes BEFORE consuming ignore_next_once, so copying history
    // inside Cliply never accidentally burns the user's one-shot external ignore shield.
    if types.iter().any(|t| t == SELF_WRITE_UTI) {
        return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
    }

    if *ignore_next_once {
        *ignore_next_once = false;
        return PollOutcome::Rejected(IngestRejectReason::Paused);
    }

    // 3. Check ignored source app BEFORE reading payload.
    let source = frontmost_app_info();
    if let Some(ref bid) = source.bundle_id {
        if settings.is_bundle_ignored(bid) {
            return PollOutcome::Rejected(IngestRejectReason::IgnoredSource);
        }
    }

    // 4. Check confidential/transient/custom ignored UTIs BEFORE reading payload.
    if types.iter().any(|t| settings.is_uti_ignored(t)) {
        return PollOutcome::Rejected(IngestRejectReason::IgnoredUti);
    }

    let max_bytes = settings.max_item_bytes();
    let observed_at_ms = now_ms();

    // 5. Read in priority order: Files -> Image -> Text.
    let payload = if types.iter().any(|t| t == "public.file-url") {
        if !settings.save_files {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        let paths = read_pasteboard_file_urls(&pb);
        if paths.is_empty() {
            return PollOutcome::Unchanged;
        }
        CapturePayload::Files { paths }
    } else if types
        .iter()
        .any(|t| t == "public.png" || t == "public.tiff")
    {
        if !settings.save_images {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        let (png_type, tiff_type) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
        let (png_bytes, width, height) = if let Some(data) = pb.dataForType(png_type) {
            let len = data.len();
            if len == 0 || (len as u64) > max_bytes {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            }
            let bytes = data.to_vec();
            let Ok((w, h)) = image_dimensions(&bytes) else {
                return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
            };
            if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
                return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
            }
            (bytes, w, h)
        } else if let Some(data) = pb.dataForType(tiff_type) {
            let len = data.len();
            if len == 0 || (len as u64) > max_bytes.saturating_mul(2) {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            }
            let tiff_bytes = data.to_vec();
            let Ok((png, w, h)) = convert_to_png(&tiff_bytes) else {
                return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
            };
            if (png.len() as u64) > max_bytes {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            }
            (png, w, h)
        } else {
            return PollOutcome::Unchanged;
        };

        let thumb_png = make_thumbnail_png(&png_bytes, THUMB_MAX_PX)
            .ok()
            .map(|(t, _, _)| t);
        CapturePayload::Image {
            png: png_bytes,
            width,
            height,
            thumb_png,
        }
    } else {
        if !settings.save_text {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        let (str_type, rtf_type, html_type) = unsafe {
            (
                NSPasteboardTypeString,
                NSPasteboardTypeRTF,
                NSPasteboardTypeHTML,
            )
        };
        // Check raw byte length BEFORE decoding NSString or copying RTF/HTML so oversized
        // pastes (> max_item_bytes) are rejected immediately without allocating Rust Strings.
        // Err(None) => Unchanged, Err(Some(reason)) => Rejected(reason).
        let read_ns_string_checked = || -> Result<String, Option<IngestRejectReason>> {
            let Some(plain_ns) = pb.stringForType(str_type) else {
                return Err(None);
            };
            // Fast pre-check: UTF-16 code units <= UTF-8 byte length.
            if (plain_ns.len() as u64) > max_bytes {
                return Err(Some(IngestRejectReason::TooLarge));
            }
            let s = plain_ns.to_string();
            if s.is_empty() {
                return Err(None);
            }
            if (s.len() as u64) > max_bytes {
                return Err(Some(IngestRejectReason::TooLarge));
            }
            Ok(s)
        };

        let plain = if let Some(raw_str_data) = pb.dataForType(str_type) {
            let len = raw_str_data.len();
            if len == 0 {
                return PollOutcome::Unchanged;
            }
            if (len as u64) > max_bytes {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            }
            let bytes = raw_str_data.to_vec();
            let looks_utf16_bom =
                bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
            if !looks_utf16_bom {
                match String::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(_) => match read_ns_string_checked() {
                        Ok(s) => s,
                        Err(Some(reason)) => return PollOutcome::Rejected(reason),
                        Err(None) => return PollOutcome::Unchanged,
                    },
                }
            } else {
                match read_ns_string_checked() {
                    Ok(s) => s,
                    Err(Some(reason)) => return PollOutcome::Rejected(reason),
                    Err(None) => return PollOutcome::Unchanged,
                }
            }
        } else {
            match read_ns_string_checked() {
                Ok(s) => s,
                Err(Some(reason)) => return PollOutcome::Rejected(reason),
                Err(None) => return PollOutcome::Unchanged,
            }
        };

        let mut total_size = plain.len() as u64;
        let rtf = if let Some(d) = pb.dataForType(rtf_type) {
            let next = total_size.saturating_add(d.len() as u64);
            if next > max_bytes {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            }
            total_size = next;
            Some(d.to_vec())
        } else {
            None
        };
        let html = if let Some(d) = pb.dataForType(html_type) {
            let next = total_size.saturating_add(d.len() as u64);
            if next > max_bytes {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            }
            Some(d.to_vec())
        } else {
            None
        };
        CapturePayload::Text { plain, rtf, html }
    };

    // 6. Consistency check: discard half-read snapshot if clipboard changed mid-read.
    let count_after = pb.changeCount() as i64;
    if count_after != count {
        return PollOutcome::Unchanged;
    }

    PollOutcome::Captured(CaptureSnapshot {
        change_count: count,
        observed_at_ms,
        source,
        payload,
        policy_epoch,
    })
}

pub fn write_item_to_pasteboard(detail: &ItemDetail, plain_only: bool) -> Result<i64, String> {
    match detail.summary.kind {
        ItemKind::Image => {
            // Validate & open read-only fd inside native helper BEFORE clearing the pasteboard
            // so a missing blob never destroys the user's current clipboard contents.
            let Some(ref blob_path) = detail.image_blob_path else {
                return Err("图片原件不存在".to_string());
            };
            let c_path = CString::new(blob_path.to_string_lossy().as_bytes())
                .map_err(|_| "图片路径含非法字符".to_string())?;
            let c_marker =
                CString::new(SELF_WRITE_UTI).map_err(|_| "内部标记含非法字符".to_string())?;
            let mut change_count: i64 = 0;
            let ok = unsafe {
                cliply_write_lazy_image_to_pasteboard(
                    c_path.as_ptr(),
                    c_marker.as_ptr(),
                    &mut change_count,
                )
            };
            if ok == 0 {
                return Err("延迟写入剪贴板图片失败（原件可能已移除）".to_string());
            }
            Ok(change_count)
        }
        ItemKind::Text | ItemKind::Link => {
            let pb = NSPasteboard::generalPasteboard();
            pb.clearContents();
            let self_marker = NSString::from_str(SELF_WRITE_UTI);
            let self_data = NSData::with_bytes(b"1");
            pb.setData_forType(Some(&self_data), &self_marker);

            let text = detail.text.as_deref().unwrap_or("");
            let str_type = unsafe { NSPasteboardTypeString };
            let ns_text = NSString::from_str(text);
            if !pb.setString_forType(&ns_text, str_type) {
                return Err("写入剪贴板文本失败".to_string());
            }
            if !plain_only {
                if let Some(ref rtf) = detail.rtf_bytes {
                    let rtf_type = unsafe { NSPasteboardTypeRTF };
                    let data = NSData::with_bytes(rtf);
                    pb.setData_forType(Some(&data), rtf_type);
                }
                if let Some(ref html) = detail.html_bytes {
                    let html_type = unsafe { NSPasteboardTypeHTML };
                    let data = NSData::with_bytes(html);
                    pb.setData_forType(Some(&data), html_type);
                }
            }
            Ok(pb.changeCount() as i64)
        }
        ItemKind::File => {
            if detail.file_paths.is_empty() {
                return Err("文件路径列表为空".to_string());
            }
            let pb = NSPasteboard::generalPasteboard();
            pb.clearContents();
            let self_marker = NSString::from_str(SELF_WRITE_UTI);
            let self_data = NSData::with_bytes(b"1");
            pb.setData_forType(Some(&self_data), &self_marker);

            if plain_only {
                let joined = detail.file_paths.join("\n");
                let str_type = unsafe { NSPasteboardTypeString };
                let ns_text = NSString::from_str(&joined);
                if !pb.setString_forType(&ns_text, str_type) {
                    return Err("写入文件路径失败".to_string());
                }
            } else {
                let mut urls = Vec::with_capacity(detail.file_paths.len());
                for path in &detail.file_paths {
                    let ns_path = NSString::from_str(path);
                    urls.push(NSURL::fileURLWithPath(&ns_path));
                }
                let refs: Vec<&NSURL> = urls.iter().map(|u| u.as_ref()).collect();
                let url_arr = NSArray::from_slice(&refs);
                let any_arr: &NSArray<
                    objc2::runtime::ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>,
                > = unsafe { &*(Retained::as_ptr(&url_arr) as *const _) };
                if !pb.writeObjects(any_arr) {
                    return Err("写入文件对象失败".to_string());
                }
                // Re-stamp self-write marker since writeObjects appends objects.
                let marker = NSString::from_str(SELF_WRITE_UTI);
                let marker_data = NSData::with_bytes(b"1");
                pb.setData_forType(Some(&marker_data), &marker);
            }
            Ok(pb.changeCount() as i64)
        }
    }
}

/// Writes a sticker file (static PNG or animated GIF) directly to the macOS general pasteboard
/// with Cliply's self-write marker so our clipboard history poller ignores it.
pub fn write_sticker_to_pasteboard(blob_path: &Path, is_gif: bool) -> Result<i64, String> {
    let c_path = CString::new(blob_path.to_string_lossy().as_bytes())
        .map_err(|_| "表情包路径含非法字符".to_string())?;
    let c_marker = CString::new(SELF_WRITE_UTI).map_err(|_| "内部标记含非法字符".to_string())?;
    let mut change_count: i64 = 0;
    let ok = unsafe {
        if is_gif {
            cliply_write_gif_to_pasteboard(c_path.as_ptr(), c_marker.as_ptr(), &mut change_count)
        } else {
            cliply_write_lazy_image_to_pasteboard(
                c_path.as_ptr(),
                c_marker.as_ptr(),
                &mut change_count,
            )
        }
    };
    if ok == 0 {
        return Err("写入表情包图片到剪贴板失败（文件可能已移除）".to_string());
    }
    Ok(change_count)
}

/// Reads the current macOS clipboard image bytes (preserving animated GIF when present,
/// or reading a copied local image file URL) for one-key quick saving to stickers.
/// Strictly checks `MAX_STICKER_BYTES` BEFORE reading files or copying NSData into Rust RAM.
pub fn read_current_clipboard_image() -> Result<Option<super::ClipboardImageBytes>, String> {
    let max_bytes = crate::storage::stickers::MAX_STICKER_BYTES;
    objc2::rc::autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        // 1. Prefer raw animated GIF if present on pasteboard
        let gif_type = NSString::from_str("com.compuserve.gif");
        if let Some(data) = pb.dataForType(&gif_type) {
            if data.len() > max_bytes {
                return Err("图片体积超过 20 MB 上限".to_string());
            }
            let bytes = data.to_vec();
            if !bytes.is_empty() {
                return Ok(Some((bytes, None)));
            }
        }
        // 2. Check copied local image/video file URL (bounded metadata check before read)
        let paths = read_pasteboard_file_urls(&pb);
        for raw_path in paths {
            let p = Path::new(&raw_path);
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(
                ext.as_str(),
                "gif"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "webp"
                    | "heic"
                    | "bmp"
                    | "tif"
                    | "tiff"
                    | "mp4"
                    | "mov"
                    | "m4v"
            ) {
                let bytes = crate::storage::stickers::read_bounded_sticker_file(p)?;
                let label = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                return Ok(Some((bytes, label)));
            }
        }
        // 3. Fallback to PNG / TIFF image data on pasteboard
        let png_type = unsafe { NSPasteboardTypePNG };
        if let Some(data) = pb.dataForType(png_type) {
            if data.len() > max_bytes {
                return Err("图片体积超过 20 MB 上限".to_string());
            }
            let bytes = data.to_vec();
            if !bytes.is_empty() {
                return Ok(Some((bytes, None)));
            }
        }
        let tiff_type = unsafe { NSPasteboardTypeTIFF };
        if let Some(data) = pb.dataForType(tiff_type) {
            if data.len() > max_bytes {
                return Err("图片体积超过 20 MB 上限".to_string());
            }
            let bytes = data.to_vec();
            if !bytes.is_empty() {
                return Ok(Some((bytes, None)));
            }
        }
        Ok(None)
    })
}

/// Shows a macOS user notification without interpolating arbitrary text into AppleScript source.
pub fn show_sticker_notification(message: &str) {
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 1 of argv) with title \"Cliply 表情包\"",
            "-e",
            "end run",
            "--",
            message,
        ])
        .spawn();
}

pub fn save_png_dialog(default_name: &str) -> Option<String> {
    let c_name = CString::new(default_name).ok()?;
    let mut buf = vec![0u8; 4096];
    let ok = unsafe { cliply_save_png_panel(c_name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if ok == 0 {
        return None;
    }
    let path = unsafe { CStr::from_ptr(buf.as_ptr().cast()) }
        .to_string_lossy()
        .into_owned();
    (!path.is_empty()).then_some(path)
}

pub fn reveal_in_finder(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) else {
        return false;
    };
    unsafe { cliply_reveal_in_finder(c_path.as_ptr()) != 0 }
}

pub fn open_path(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) else {
        return false;
    };
    unsafe { cliply_open_path(c_path.as_ptr()) != 0 }
}

fn launch_agent_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LAUNCH_AGENT_LABEL}.plist")),
    )
}

pub fn is_launch_at_login() -> bool {
    launch_agent_path().is_some_and(|p| p.exists())
}

pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    let Some(plist_path) = launch_agent_path() else {
        return Err("无法确定用户目录".to_string());
    };
    if !enabled {
        if plist_path.exists() {
            fs::remove_file(&plist_path).map_err(|e| format!("移除启动项失败: {e}"))?;
        }
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| format!("获取可执行文件路径失败: {e}"))?;
    let exe_str = exe.to_string_lossy();
    let escaped = exe_str
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{escaped}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    );
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建 LaunchAgents 目录失败: {e}"))?;
    }
    fs::write(&plist_path, plist.as_bytes()).map_err(|e| format!("写入启动项失败: {e}"))?;
    let _ = fs::set_permissions(&plist_path, fs::Permissions::from_mode(0o600));
    Ok(())
}

pub fn process_footprint_bytes() -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct TaskVmInfo {
        virtual_size: u64,
        region_count: i32,
        page_size: i32,
        resident_size: u64,
        resident_size_peak: u64,
        device: u64,
        device_peak: u64,
        internal: u64,
        internal_peak: u64,
        external: u64,
        external_peak: u64,
        reusable: u64,
        reusable_peak: u64,
        purgeable_volatile_pmap: u64,
        purgeable_volatile_resident: u64,
        purgeable_volatile_virtual: u64,
        compressed: u64,
        compressed_peak: u64,
        compressed_lifetime: u64,
        phys_footprint: u64,
        min_address: u64,
        max_address: u64,
        ledger_phys_footprint_peak: i64,
        ledger_purgeable_nonvolatile: i64,
        ledger_purgeable_novolatile_compressed: i64,
        ledger_purgeable_volatile: i64,
        ledger_purgeable_volatile_compressed: i64,
        ledger_tag_network_nonvolatile: i64,
        ledger_tag_network_nonvolatile_compressed: i64,
        ledger_tag_network_volatile: i64,
        ledger_tag_network_volatile_compressed: i64,
        ledger_tag_media_footprint: i64,
        ledger_tag_media_footprint_compressed: i64,
        ledger_tag_media_nofootprint: i64,
        ledger_tag_media_nofootprint_compressed: i64,
        ledger_tag_graphics_footprint: i64,
        ledger_tag_graphics_footprint_compressed: i64,
        ledger_tag_graphics_nofootprint: i64,
        ledger_tag_graphics_nofootprint_compressed: i64,
        ledger_tag_neural_footprint: i64,
        ledger_tag_neural_footprint_compressed: i64,
        ledger_tag_neural_nofootprint: i64,
        ledger_tag_neural_nofootprint_compressed: i64,
        limit_bytes_remaining: u64,
        decompressions: i32,
        ledger_swapins: i64,
        ledger_tag_phys_footprint_peak: i64,
        ledger_iokit_mapped: u64,
        ledger_wired_mem: u64,
        ledger_neural_footprint: u64,
        ledger_internal: u64,
        ledger_internal_compressed: u64,
    }
    const TASK_VM_INFO: u32 = 22;
    const TASK_VM_INFO_COUNT: u32 =
        (std::mem::size_of::<TaskVmInfo>() / std::mem::size_of::<i32>()) as u32;
    extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut TaskVmInfo,
            task_info_out_cnt: *mut u32,
        ) -> i32;
    }
    let mut info = TaskVmInfo::default();
    let mut count = TASK_VM_INFO_COUNT;
    let kr = unsafe { task_info(mach_task_self(), TASK_VM_INFO, &mut info, &mut count) };
    (kr == 0 && info.phys_footprint > 0).then_some(info.phys_footprint)
}

// ---------------------------------------------------------------------------
// Minimal line-art menu bar icon & NSStatusItem
// ---------------------------------------------------------------------------

fn make_tray_icon_rgba(size: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (size * size * 4) as usize];
    let mut put = |x: u32, y: u32, a: u8| {
        if x < size && y < size {
            let idx = ((y * size + x) * 4) as usize;
            buf[idx] = 0;
            buf[idx + 1] = 0;
            buf[idx + 2] = 0;
            buf[idx + 3] = buf[idx + 3].max(a);
        }
    };
    let s = size as i32;
    let stroke = 2;
    // Outer clean clipboard body (rounded-ish simple stroke)
    let left = 7;
    let right = s - 8;
    let top = 7;
    let bottom = s - 5;
    for x in left..=right {
        for t in 0..stroke {
            put(x as u32, (top + t) as u32, 235);
            put(x as u32, (bottom - t) as u32, 235);
        }
    }
    for y in top..=bottom {
        for t in 0..stroke {
            put((left + t) as u32, y as u32, 235);
            put((right - t) as u32, y as u32, 235);
        }
    }
    // Minimal top clip bar
    for x in (s / 2 - 4)..=(s / 2 + 4) {
        for t in 0..stroke {
            put(x as u32, (top - 3 + t) as u32, 235);
        }
    }
    // Two clean inner lines representing text history
    for x in (left + 4)..=(right - 4) {
        put(x as u32, (top + 7) as u32, 200);
        put(x as u32, (top + 8) as u32, 200);
    }
    for x in (left + 4)..=(right - 8) {
        put(x as u32, (top + 12) as u32, 200);
        put(x as u32, (top + 13) as u32, 200);
    }
    buf
}

fn encode_rgba_png_local(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| format!("png header: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("png write: {e}"))?;
    }
    Ok(out)
}

struct TrayIvars {
    events: Arc<Mutex<Vec<TrayEvent>>>,
    waker: Waker,
    status_item: RefCell<Option<Retained<NSStatusItem>>>,
    menu: RefCell<Option<Retained<NSMenu>>>,
    mtm: MainThreadMarker,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CliplyTrayTarget"]
    #[ivars = TrayIvars]
    struct TrayTarget;

    unsafe impl NSObjectProtocol for TrayTarget {}

    impl TrayTarget {
        #[unsafe(method(onStatusClick:))]
        fn on_status_click(&self, _sender: &AnyObject) {
            let app = NSApplication::sharedApplication(self.ivars().mtm);
            let is_right_or_ctrl = app.currentEvent().is_some_and(|ev| {
                let ty = ev.r#type();
                let mods = ev.modifierFlags();
                ty == NSEventType::RightMouseUp
                    || ty == NSEventType::RightMouseDown
                    || mods.contains(NSEventModifierFlags::Control)
            });
            if is_right_or_ctrl {
                if let (Some(item), Some(menu)) = (
                    self.ivars().status_item.borrow().as_ref(),
                    self.ivars().menu.borrow().as_ref(),
                ) {
                    #[allow(deprecated)]
                    item.popUpStatusItemMenu(menu);
                }
                return;
            }
            if let Ok(mut queue) = self.ivars().events.lock() {
                queue.push(TrayEvent::OpenPicker);
            }
            self.ivars().waker.wake();
        }

        #[unsafe(method(onMenuItem:))]
        fn on_menu_item(&self, sender: &NSMenuItem) {
            let Some(obj) = sender.representedObject() else {
                return;
            };
            let ns_str = unsafe { &*(Retained::as_ptr(&obj) as *const NSString) };
            let ev = match ns_str.to_string().as_str() {
                "picker" => Some(TrayEvent::OpenPicker),
                "manager" => Some(TrayEvent::OpenManager),
                "update" => Some(TrayEvent::OpenUpdate),
                "pause" => Some(TrayEvent::TogglePause),
                "ignore-next" => Some(TrayEvent::IgnoreNextCopy),
                "clear" => Some(TrayEvent::ClearAllUnpinned),
                "quit" => Some(TrayEvent::Quit),
                _ => None,
            };
            if let Some(ev) = ev {
                if let Ok(mut queue) = self.ivars().events.lock() {
                    queue.push(ev);
                }
                self.ivars().waker.wake();
            }
        }
    }
);

pub struct MacTray {
    events: Arc<Mutex<Vec<TrayEvent>>>,
    item: Retained<NSStatusItem>,
    target: Retained<TrayTarget>,
    mtm: MainThreadMarker,
}

impl MacTray {
    pub fn install(waker: Waker, paused: bool, ignore_next: bool) -> Result<Self, String> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| "macOS tray must be created on the main thread".to_string())?;
        let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::default();

        let status_bar = NSStatusBar::systemStatusBar();
        let item = status_bar.statusItemWithLength(NSVariableStatusItemLength);

        let rgba = make_tray_icon_rgba(32);
        let png = encode_rgba_png_local(32, 32, &rgba)?;
        let data = NSData::with_bytes(&png);
        let image = NSImage::initWithData(NSImage::alloc(), &data)
            .ok_or_else(|| "failed to build tray NSImage".to_string())?;
        image.setSize(NSSize::new(18.0, 18.0));
        image.setTemplate(true);

        let target_alloc = mtm.alloc::<TrayTarget>().set_ivars(TrayIvars {
            events: Arc::clone(&events),
            waker,
            status_item: RefCell::new(Some(item.clone())),
            menu: RefCell::new(None),
            mtm,
        });
        let target: Retained<TrayTarget> = unsafe { msg_send![super(target_alloc), init] };

        let menu = build_menu(mtm, &target, paused, ignore_next, None);
        *target.ivars().menu.borrow_mut() = Some(menu);

        if let Some(button) = item.button(mtm) {
            button.setImage(Some(&image));
            let tip = NSString::from_str("Cliply");
            button.setToolTip(Some(&tip));
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(onStatusClick:)));
                button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
            }
        }

        Ok(Self {
            events,
            item,
            target,
            mtm,
        })
    }

    pub fn update_menu(&self, paused: bool, ignore_next: bool, update_version: Option<&str>) {
        let menu = build_menu(self.mtm, &self.target, paused, ignore_next, update_version);
        *self.target.ivars().menu.borrow_mut() = Some(menu);
    }

    pub fn drain_events(&self) -> Vec<TrayEvent> {
        let Ok(mut guard) = self.events.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut *guard)
    }
}

impl Drop for MacTray {
    fn drop(&mut self) {
        let status_bar = NSStatusBar::systemStatusBar();
        status_bar.removeStatusItem(&self.item);
    }
}

fn build_menu(
    mtm: MainThreadMarker,
    target: &TrayTarget,
    paused: bool,
    ignore_next: bool,
    update_version: Option<&str>,
) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    let add_item = |id: &str, title: &str| unsafe {
        let title_ns = NSString::from_str(title);
        let key_eq = NSString::from_str("");
        let item = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &title_ns,
            Some(sel!(onMenuItem:)),
            &key_eq,
        );
        let id_ns = NSString::from_str(id);
        let obj: *const AnyObject = Retained::as_ptr(&id_ns).cast();
        let non_null = NonNull::new(obj.cast_mut());
        item.setTarget(Some(target));
        if let Some(nn) = non_null {
            item.setRepresentedObject(Some(nn.as_ref()));
        }
        menu.addItem(&item);
    };

    if let Some(ver) = update_version {
        add_item("update", &format!("发现新版本 v{ver}…"));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    add_item("picker", "打开快选剪贴板");
    add_item("manager", "打开管理面板…");
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_item(
        "pause",
        if paused {
            "恢复记录"
        } else {
            "暂停记录"
        },
    );
    add_item(
        "ignore-next",
        if ignore_next {
            "取消忽略下次复制"
        } else {
            "忽略下一次复制"
        },
    );
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_item("clear", "清空历史（保留收藏）");
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_item("quit", "退出 Cliply");
    menu
}
