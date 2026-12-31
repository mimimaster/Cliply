use std::ffi::{c_void, OsString};
use std::fs;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpui::raw_window_handle::RawWindowHandle;
use cpui::Waker;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, TRUE,
    WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, DeleteObject, GetMonitorInfoW, MonitorFromPoint, BITMAPINFOHEADER, BI_BITFIELDS,
    BI_RGB, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, OpenProcess,
    QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL, VK_LMENU,
    VK_LSHIFT, VK_MENU, VK_RMENU, VK_RSHIFT, VK_SHIFT, VK_V,
};
use windows_sys::Win32::UI::Shell::{
    DragQueryFileW, ShellExecuteW, Shell_NotifyIconW, DROPFILES, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage,
    GWL_EXSTYLE, HICON, ICONINFO, MF_SEPARATOR, MF_STRING, MSG, SW_SHOWNORMAL, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONUP,
    WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
};

use crate::contracts::{
    now_ms, AppSettings, CapturePayload, CaptureSnapshot, IngestRejectReason, ItemDetail, ItemKind,
    SourceApp, ThemeMode, MAX_IMAGE_DIMENSION, THUMB_MAX_PX,
};
use crate::media::{decode_png_to_rgba_bounded, encode_rgba_png, make_thumb_png_from_rgba};
use crate::platform::{PollOutcome, TrayEvent};
use crate::storage::is_valid_png_dimensions;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

const DWMSBT_MAINWINDOW: i32 = 2; // Mica
const DWMSBT_TRANSIENTWINDOW: i32 = 3; // Acrylic
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;

const SELF_WRITE_FORMAT: &str = "Cliply.SelfWrite";
const PNG_FORMAT: &str = "PNG";
const RTF_FORMAT: &str = "Rich Text Format";
const HTML_FORMAT: &str = "HTML Format";
const EXCLUDE_MONITOR_FORMAT: &str = "ExcludeClipboardContentFromMonitorProcessing";
const CAN_INCLUDE_HISTORY_FORMAT: &str = "CanIncludeInClipboardHistory";

const RUN_REG_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_REG_VALUE: &str = "Cliply";

const WM_TRAY_CALLBACK: u32 = WM_APP + 42;
const CMD_OPEN_PICKER: usize = 1001;
const CMD_OPEN_MANAGER: usize = 1002;
const CMD_TOGGLE_PAUSE: usize = 1003;
const CMD_IGNORE_NEXT: usize = 1004;
const CMD_CLEAR_UNPINNED: usize = 1005;
const CMD_QUIT: usize = 1006;
const CMD_OPEN_UPDATE: usize = 1007;

fn to_wide_null(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

fn register_format(name: &str) -> u32 {
    let wide = to_wide_null(name);
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Option<Self> {
        for _ in 0..5 {
            if unsafe { OpenClipboard(null_mut()) } != 0 {
                return Some(Self);
            }
            thread::sleep(Duration::from_millis(8));
        }
        None
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

pub fn release_memory_pressure() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

pub fn wait_for_process_exit(pid: u32, max_wait_ms: u64) {
    const STILL_ACTIVE: u32 = 259;
    let deadline = std::time::Instant::now() + Duration::from_millis(max_wait_ms);
    while std::time::Instant::now() < deadline {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return;
        }
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        unsafe {
            CloseHandle(handle);
        }
        if ok == 0 || code != STILL_ACTIVE {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn current_change_count() -> i64 {
    unsafe { GetClipboardSequenceNumber() as i64 }
}

pub fn frontmost_hwnd() -> Option<isize> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        None
    } else {
        Some(hwnd as isize)
    }
}

pub fn frontmost_other_hwnd() -> Option<isize> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    let self_pid = unsafe { GetCurrentProcessId() };
    (pid != 0 && pid != self_pid).then_some(hwnd as isize)
}

pub fn activate_hwnd(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    unsafe { SetForegroundWindow(hwnd_raw as HWND) != 0 }
}

pub fn frontmost_app_info() -> SourceApp {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return SourceApp {
            bundle_id: None,
            name: None,
        };
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 {
        return SourceApp {
            bundle_id: None,
            name: None,
        };
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return SourceApp {
            bundle_id: None,
            name: None,
        };
    }
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 || len == 0 {
        return SourceApp {
            bundle_id: None,
            name: None,
        };
    }
    let full = OsString::from_wide(&buf[..len as usize]);
    let path = Path::new(&full);
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned());
    SourceApp {
        bundle_id: file_name,
        name: stem,
    }
}

pub fn post_ctrl_v() -> bool {
    let make_key = |vk: u16, up: bool| -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    };
    // Release potentially held Shift/Alt modifiers first, then synthesize Ctrl+V.
    let inputs = [
        make_key(VK_SHIFT, true),
        make_key(VK_LSHIFT, true),
        make_key(VK_RSHIFT, true),
        make_key(VK_MENU, true),
        make_key(VK_LMENU, true),
        make_key(VK_RMENU, true),
        make_key(VK_CONTROL, false),
        make_key(VK_V, false),
        make_key(VK_V, true),
        make_key(VK_CONTROL, true),
    ];
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    sent == inputs.len() as u32
}

pub fn picker_origin(width: f64, height: f64, saved: Option<(f32, f32)>) -> (f32, f32) {
    let margin = 12.0;
    if let Some((sx, sy)) = saved {
        let pt = POINT {
            x: (sx as f64 + width * 0.5) as i32,
            y: (sy as f64 + height * 0.5) as i32,
        };
        let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        if !monitor.is_null() {
            let mut info: MONITORINFO = unsafe { zeroed() };
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
                let work: RECT = info.rcWork;
                let x = (sx as f64)
                    .min(work.right as f64 - width - margin)
                    .max(work.left as f64 + margin);
                let y = (sy as f64)
                    .min(work.bottom as f64 - height - margin)
                    .max(work.top as f64 + margin);
                return (x as f32, y as f32);
            }
        }
        return (sx, sy);
    }

    let anchor = cursor_screen_point().unwrap_or((300, 220));
    let pt = POINT {
        x: anchor.0,
        y: anchor.1,
    };
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return (320.0, 140.0);
    }
    let mut info: MONITORINFO = unsafe { zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return (320.0, 140.0);
    }
    let work: RECT = info.rcWork;
    let work_w = (work.right - work.left) as f64;
    let work_h = (work.bottom - work.top) as f64;
    let x = (work.left as f64 + (work_w - width) * 0.5)
        .min(work.right as f64 - width - margin)
        .max(work.left as f64 + margin);
    let y = (work.top as f64 + ((work_h - height) * 0.20).max(24.0))
        .min(work.bottom as f64 - height - margin)
        .max(work.top as f64 + margin);
    (x as f32, y as f32)
}

pub fn window_origin(handle: RawWindowHandle) -> Option<(f32, f32)> {
    let RawWindowHandle::Win32(win32) = handle else {
        return None;
    };
    let hwnd = win32.hwnd.get() as HWND;
    let mut rect: RECT = unsafe { zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
        Some((rect.left as f32, rect.top as f32))
    } else {
        None
    }
}

fn cursor_screen_point() -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } != 0 {
        Some((pt.x, pt.y))
    } else {
        None
    }
}

unsafe fn apply_win_theme_mode(hwnd: HWND, theme_mode: ThemeMode) {
    let dark: Option<i32> = match theme_mode {
        ThemeMode::System => None,
        ThemeMode::Light => Some(0),
        ThemeMode::Dark => Some(1),
    };
    if let Some(val) = dark {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&val as *const i32).cast(),
            size_of::<i32>() as u32,
        );
    }
}

pub fn set_window_appearance(handle: RawWindowHandle, theme_mode: ThemeMode) {
    let RawWindowHandle::Win32(win32) = handle else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;
    unsafe {
        apply_win_theme_mode(hwnd, theme_mode);
    }
}

pub fn set_window_opacity(_handle: RawWindowHandle, _glass: bool, _opacity: f32) {}

pub fn configure_picker_window(
    handle: RawWindowHandle,
    glass: bool,
    _opacity: f32,
    theme_mode: ThemeMode,
) {
    let RawWindowHandle::Win32(win32) = handle else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;
    unsafe {
        // Keep picker out of taskbar & Alt+Tab switcher.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW as isize);
        apply_win_theme_mode(hwnd, theme_mode);

        // Rounded corners on Windows 11.
        let corner: i32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&corner as *const i32).cast(),
            size_of::<i32>() as u32,
        );

        if glass {
            let backdrop: i32 = DWMSBT_TRANSIENTWINDOW;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                (&backdrop as *const i32).cast(),
                size_of::<i32>() as u32,
            );
        }
    }
}

pub fn configure_manager_window(
    handle: RawWindowHandle,
    glass: bool,
    _opacity: f32,
    theme_mode: ThemeMode,
) {
    let RawWindowHandle::Win32(win32) = handle else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;
    unsafe {
        apply_win_theme_mode(hwnd, theme_mode);
        if glass {
            let backdrop: i32 = DWMSBT_MAINWINDOW;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                (&backdrop as *const i32).cast(),
                size_of::<i32>() as u32,
            );
        }
    }
}

pub fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    is_valid_png_dimensions(bytes)
}

pub fn make_thumbnail_png(bytes: &[u8], max_px: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let (w, h, rgba) = decode_png_to_rgba_bounded(bytes)?;
    let thumb_png = make_thumb_png_from_rgba(w, h, &rgba, max_px)?;
    let (tw, th) = is_valid_png_dimensions(&thumb_png)?;
    Ok((thumb_png, tw, th))
}

pub fn make_thumbnail_png_from_file(
    path: &Path,
    max_px: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    let bytes = fs::read(path).map_err(|e| format!("读取图片原件失败: {e}"))?;
    make_thumbnail_png(&bytes, max_px)
}

fn read_global_bytes(format: u32, max_bytes: usize) -> Option<Vec<u8>> {
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    let size = unsafe { GlobalSize(handle) };
    if size == 0 || size > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(handle) };
    if ptr.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) };
    let out = slice.to_vec();
    unsafe {
        GlobalUnlock(handle);
    }
    Some(out)
}

fn read_clipboard_dword(format: u32) -> Option<u32> {
    let bytes = read_global_bytes(format, 64)?;
    if bytes.len() >= 4 {
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else {
        None
    }
}

fn read_clipboard_format_names() -> Vec<String> {
    let mut names = Vec::new();
    let mut fmt: u32 = 0;
    let mut buf = [0u16; 256];
    loop {
        fmt = unsafe { EnumClipboardFormats(fmt) };
        if fmt == 0 {
            break;
        }
        let len = unsafe { GetClipboardFormatNameW(fmt, buf.as_mut_ptr(), buf.len() as i32) };
        if len > 0 {
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
    }
    names
}

fn read_clipboard_unicode_text(max_bytes: usize) -> Option<String> {
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    let size = unsafe { GlobalSize(handle) };
    if size < 2 || size > max_bytes.saturating_mul(2) {
        return None;
    }
    let ptr = unsafe { GlobalLock(handle) };
    if ptr.is_null() {
        return None;
    }
    let units = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), size / 2) };
    let nul_pos = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..nul_pos]);
    unsafe {
        GlobalUnlock(handle);
    }
    Some(text)
}

fn read_clipboard_hdrop() -> Vec<String> {
    let handle = unsafe { GetClipboardData(CF_HDROP) };
    if handle.is_null() {
        return Vec::new();
    }
    let count = unsafe { DragQueryFileW(handle, u32::MAX, null_mut(), 0) };
    let mut paths = Vec::with_capacity(count as usize);
    for i in 0..count {
        let len = unsafe { DragQueryFileW(handle, i, null_mut(), 0) };
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = unsafe { DragQueryFileW(handle, i, buf.as_mut_ptr(), buf.len() as u32) };
        if copied > 0 {
            let p = String::from_utf16_lossy(&buf[..copied as usize]);
            if !p.is_empty() && !paths.contains(&p) {
                paths.push(p);
            }
        }
    }
    paths
}

struct NormalizedDibImage {
    png: Vec<u8>,
    width: u32,
    height: u32,
    thumb: Option<Vec<u8>>,
}

fn dib_to_png_and_thumb(dib: &[u8]) -> Option<NormalizedDibImage> {
    if dib.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    if hdr_size < 40 || hdr_size > dib.len() {
        return None;
    }
    let width_i32 = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
    let height_i32 = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
    let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
    let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);

    if width_i32 <= 0 || height_i32 == 0 {
        return None;
    }
    let w = width_i32 as u32;
    let top_down = height_i32 < 0;
    let h = height_i32.unsigned_abs();
    if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
        return None;
    }
    if bit_count != 24 && bit_count != 32 {
        return None;
    }
    if compression != BI_RGB && compression != BI_BITFIELDS {
        return None;
    }

    // BI_BITFIELDS with 40-byte BITMAPINFOHEADER stores 3x u32 masks immediately after header.
    let pixel_offset = if compression == BI_BITFIELDS && hdr_size == 40 {
        hdr_size + 12
    } else {
        hdr_size
    };
    let bpp = (bit_count / 8) as usize;
    let row_stride = ((w as usize).checked_mul(bpp)? + 3) & !3;
    let required = pixel_offset.checked_add(row_stride.checked_mul(h as usize)?)?;
    if dib.len() < required {
        return None;
    }

    let pixel_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let mut rgba = vec![0u8; pixel_bytes];
    let mut any_non_zero_alpha = false;

    for y in 0..h as usize {
        let src_y = if top_down { y } else { (h as usize - 1) - y };
        let src_row =
            &dib[pixel_offset + src_y * row_stride..pixel_offset + (src_y + 1) * row_stride];
        let dst_row = &mut rgba[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
        for x in 0..w as usize {
            let si = x * bpp;
            let di = x * 4;
            dst_row[di] = src_row[si + 2]; // R
            dst_row[di + 1] = src_row[si + 1]; // G
            dst_row[di + 2] = src_row[si]; // B
            let a = if bpp == 4 { src_row[si + 3] } else { 255 };
            if bpp == 4 && a != 0 {
                any_non_zero_alpha = true;
            }
            dst_row[di + 3] = a;
        }
    }
    // Many Win32 GDI screenshots emit 32bpp DIBs with all-zero alpha bytes; treat as opaque.
    if bpp == 4 && !any_non_zero_alpha {
        for chunk in rgba.as_chunks_mut::<4>().0 {
            chunk[3] = 255;
        }
    }

    crate::media::global_decode_counter().record_full();
    let png = encode_rgba_png(w, h, &rgba).ok()?;
    let thumb = make_thumb_png_from_rgba(w, h, &rgba, THUMB_MAX_PX).ok();
    Some(NormalizedDibImage {
        png,
        width: w,
        height: h,
        thumb,
    })
}

fn rgba_to_dib_32(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let pixel_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if rgba.len() != pixel_bytes {
        return None;
    }
    let hdr_size = size_of::<BITMAPINFOHEADER>();
    let mut out = vec![0u8; hdr_size + pixel_bytes];
    let hdr = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: w as i32,
        biHeight: h as i32, // bottom-up DIB for maximum Win32 app compatibility
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: pixel_bytes as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    unsafe {
        std::ptr::copy_nonoverlapping(
            (&hdr as *const BITMAPINFOHEADER).cast::<u8>(),
            out.as_mut_ptr(),
            hdr_size,
        );
    }
    for y in 0..h as usize {
        let src_y = (h as usize - 1) - y;
        let src_row = &rgba[src_y * (w as usize) * 4..(src_y + 1) * (w as usize) * 4];
        let dst_row =
            &mut out[hdr_size + y * (w as usize) * 4..hdr_size + (y + 1) * (w as usize) * 4];
        for x in 0..w as usize {
            let i = x * 4;
            dst_row[i] = src_row[i + 2]; // B
            dst_row[i + 1] = src_row[i + 1]; // G
            dst_row[i + 2] = src_row[i]; // R
            dst_row[i + 3] = src_row[i + 3]; // A
        }
    }
    Some(out)
}

pub fn poll_pasteboard(
    last_seen: &mut i64,
    settings: &AppSettings,
    policy_epoch: u64,
    ignore_next_once: &mut bool,
) -> PollOutcome {
    let seq = current_change_count();
    if seq == *last_seen {
        return PollOutcome::Unchanged;
    }
    *last_seen = seq;

    if settings.paused {
        return PollOutcome::Rejected(IngestRejectReason::Paused);
    }

    let Some(_guard) = ClipboardGuard::open() else {
        return PollOutcome::Unchanged;
    };

    let self_fmt = register_format(SELF_WRITE_FORMAT);
    if self_fmt != 0 && unsafe { IsClipboardFormatAvailable(self_fmt) } != 0 {
        return PollOutcome::Rejected(IngestRejectReason::SelfWrite);
    }

    if *ignore_next_once {
        *ignore_next_once = false;
        return PollOutcome::Rejected(IngestRejectReason::Paused);
    }

    // Check Windows privacy clipboard formats BEFORE reading payload.
    let exclude_fmt = register_format(EXCLUDE_MONITOR_FORMAT);
    if exclude_fmt != 0 && unsafe { IsClipboardFormatAvailable(exclude_fmt) } != 0 {
        return PollOutcome::Rejected(IngestRejectReason::IgnoredUti);
    }
    let can_hist_fmt = register_format(CAN_INCLUDE_HISTORY_FORMAT);
    if can_hist_fmt != 0
        && unsafe { IsClipboardFormatAvailable(can_hist_fmt) } != 0
        && read_clipboard_dword(can_hist_fmt) == Some(0)
    {
        return PollOutcome::Rejected(IngestRejectReason::IgnoredUti);
    }

    let format_names = read_clipboard_format_names();
    if format_names.iter().any(|name| {
        !name.eq_ignore_ascii_case(CAN_INCLUDE_HISTORY_FORMAT) && settings.is_uti_ignored(name)
    }) {
        return PollOutcome::Rejected(IngestRejectReason::IgnoredUti);
    }

    let source = frontmost_app_info();
    if let Some(ref exe) = source.bundle_id {
        if settings.is_bundle_ignored(exe) {
            return PollOutcome::Rejected(IngestRejectReason::IgnoredSource);
        }
    }

    let max_bytes = settings.max_item_bytes() as usize;
    let observed_at_ms = now_ms();
    let png_fmt = register_format(PNG_FORMAT);

    let payload = if unsafe { IsClipboardFormatAvailable(CF_HDROP) } != 0 {
        if !settings.save_files {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        let paths = read_clipboard_hdrop();
        if paths.is_empty() {
            return PollOutcome::Unchanged;
        }
        CapturePayload::Files { paths }
    } else if (png_fmt != 0 && unsafe { IsClipboardFormatAvailable(png_fmt) } != 0)
        || unsafe { IsClipboardFormatAvailable(CF_DIBV5) } != 0
        || unsafe { IsClipboardFormatAvailable(CF_DIB) } != 0
    {
        if !settings.save_images {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        if png_fmt != 0 && unsafe { IsClipboardFormatAvailable(png_fmt) } != 0 {
            let Some(png) = read_global_bytes(png_fmt, max_bytes) else {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            };
            let Ok((w, h)) = is_valid_png_dimensions(&png) else {
                return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
            };
            if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
                return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
            }
            let thumb_png = make_thumbnail_png(&png, THUMB_MAX_PX)
                .ok()
                .map(|(t, _, _)| t);
            CapturePayload::Image {
                png,
                width: w,
                height: h,
                thumb_png,
            }
        } else {
            let dib_fmt = if unsafe { IsClipboardFormatAvailable(CF_DIBV5) } != 0 {
                CF_DIBV5
            } else {
                CF_DIB
            };
            let Some(dib) = read_global_bytes(dib_fmt, max_bytes.saturating_mul(4)) else {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            };
            let Some(NormalizedDibImage {
                png,
                width: w,
                height: h,
                thumb: thumb_png,
            }) = dib_to_png_and_thumb(&dib)
            else {
                return PollOutcome::Rejected(IngestRejectReason::InvalidImage);
            };
            if png.len() > max_bytes {
                return PollOutcome::Rejected(IngestRejectReason::TooLarge);
            }
            CapturePayload::Image {
                png,
                width: w,
                height: h,
                thumb_png,
            }
        }
    } else if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } != 0 {
        if !settings.save_text {
            return PollOutcome::Rejected(IngestRejectReason::DisabledBySettings);
        }
        let Some(plain) = read_clipboard_unicode_text(max_bytes) else {
            return PollOutcome::Rejected(IngestRejectReason::TooLarge);
        };
        if plain.is_empty() {
            return PollOutcome::Unchanged;
        }
        let rtf_fmt = register_format(RTF_FORMAT);
        let html_fmt = register_format(HTML_FORMAT);
        let rtf = if rtf_fmt != 0 && unsafe { IsClipboardFormatAvailable(rtf_fmt) } != 0 {
            read_global_bytes(rtf_fmt, max_bytes)
        } else {
            None
        };
        let html = if html_fmt != 0 && unsafe { IsClipboardFormatAvailable(html_fmt) } != 0 {
            read_global_bytes(html_fmt, max_bytes)
        } else {
            None
        };
        let total =
            plain.len() + rtf.as_ref().map_or(0, Vec::len) + html.as_ref().map_or(0, Vec::len);
        if total > max_bytes {
            return PollOutcome::Rejected(IngestRejectReason::TooLarge);
        }
        CapturePayload::Text { plain, rtf, html }
    } else {
        return PollOutcome::Unchanged;
    };

    if current_change_count() != seq {
        return PollOutcome::Unchanged;
    }

    PollOutcome::Captured(CaptureSnapshot {
        change_count: seq,
        observed_at_ms,
        source,
        payload,
        policy_epoch,
    })
}

fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<(), String> {
    if format == 0 || bytes.is_empty() {
        return Err("无效的剪贴板格式或空数据".to_string());
    }
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()) };
    if hmem.is_null() {
        return Err("分配剪贴板内存失败".to_string());
    }
    let ptr = unsafe { GlobalLock(hmem) };
    if ptr.is_null() {
        unsafe {
            GlobalFree(hmem);
        }
        return Err("锁定剪贴板内存失败".to_string());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        GlobalUnlock(hmem);
    }
    if unsafe { SetClipboardData(format, hmem) }.is_null() {
        unsafe {
            GlobalFree(hmem);
        }
        return Err(format!("写入剪贴板失败 (err={})", unsafe {
            GetLastError()
        }));
    }
    Ok(())
}

pub fn write_item_to_pasteboard(detail: &ItemDetail, plain_only: bool) -> Result<i64, String> {
    // Prepare payload BEFORE opening & emptying clipboard so missing files never clobber clipboard.
    enum PreparedWrite {
        Text {
            utf16_bytes: Vec<u8>,
            rtf: Option<Vec<u8>>,
            html: Option<Vec<u8>>,
        },
        Image {
            png: Vec<u8>,
            dib: Option<Vec<u8>>,
        },
        Files {
            hdrop: Vec<u8>,
        },
    }

    let prepared = match detail.summary.kind {
        ItemKind::Text | ItemKind::Link => {
            let text = detail.text.as_deref().unwrap_or("");
            let wide = to_wide_null(text);
            let mut utf16_bytes = Vec::with_capacity(wide.len() * 2);
            for unit in wide {
                utf16_bytes.extend_from_slice(&unit.to_le_bytes());
            }
            PreparedWrite::Text {
                utf16_bytes,
                rtf: (!plain_only).then(|| detail.rtf_bytes.clone()).flatten(),
                html: (!plain_only).then(|| detail.html_bytes.clone()).flatten(),
            }
        }
        ItemKind::Image => {
            let Some(ref blob_path) = detail.image_blob_path else {
                return Err("图片原件不存在".to_string());
            };
            let png = fs::read(blob_path).map_err(|_| "图片原件已移除或不可读".to_string())?;
            let dib = decode_png_to_rgba_bounded(&png)
                .ok()
                .and_then(|(w, h, rgba)| rgba_to_dib_32(w, h, &rgba));
            PreparedWrite::Image { png, dib }
        }
        ItemKind::File => {
            if detail.file_paths.is_empty() {
                return Err("文件路径列表为空".to_string());
            }
            if plain_only {
                let joined = detail.file_paths.join("\r\n");
                let wide = to_wide_null(&joined);
                let mut utf16_bytes = Vec::with_capacity(wide.len() * 2);
                for unit in wide {
                    utf16_bytes.extend_from_slice(&unit.to_le_bytes());
                }
                PreparedWrite::Text {
                    utf16_bytes,
                    rtf: None,
                    html: None,
                }
            } else {
                let mut wide_list: Vec<u16> = Vec::new();
                for path in &detail.file_paths {
                    wide_list.extend(path.encode_utf16());
                    wide_list.push(0);
                }
                wide_list.push(0); // double NUL terminator

                let hdr_size = size_of::<DROPFILES>();
                let mut buf = vec![0u8; hdr_size + wide_list.len() * 2];
                let df = DROPFILES {
                    pFiles: hdr_size as u32,
                    pt: POINT { x: 0, y: 0 },
                    fNC: 0,
                    fWide: TRUE,
                };
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (&df as *const DROPFILES).cast::<u8>(),
                        buf.as_mut_ptr(),
                        hdr_size,
                    );
                }
                for (i, unit) in wide_list.iter().enumerate() {
                    let b = unit.to_le_bytes();
                    buf[hdr_size + i * 2] = b[0];
                    buf[hdr_size + i * 2 + 1] = b[1];
                }
                PreparedWrite::Files { hdrop: buf }
            }
        }
    };

    let Some(_guard) = ClipboardGuard::open() else {
        return Err("无法打开 Windows 剪贴板（可能正被其他程序占用）".to_string());
    };
    if unsafe { EmptyClipboard() } == 0 {
        return Err("清空 Windows 剪贴板失败".to_string());
    }

    let self_fmt = register_format(SELF_WRITE_FORMAT);
    if self_fmt != 0 {
        let _ = set_clipboard_bytes(self_fmt, b"1");
    }

    match prepared {
        PreparedWrite::Text {
            utf16_bytes,
            rtf,
            html,
        } => {
            set_clipboard_bytes(CF_UNICODETEXT, &utf16_bytes)?;
            if let Some(bytes) = rtf {
                let fmt = register_format(RTF_FORMAT);
                if fmt != 0 {
                    let _ = set_clipboard_bytes(fmt, &bytes);
                }
            }
            if let Some(bytes) = html {
                let fmt = register_format(HTML_FORMAT);
                if fmt != 0 {
                    let _ = set_clipboard_bytes(fmt, &bytes);
                }
            }
        }
        PreparedWrite::Image { png, dib } => {
            let png_fmt = register_format(PNG_FORMAT);
            if png_fmt != 0 {
                set_clipboard_bytes(png_fmt, &png)?;
            }
            if let Some(dib_bytes) = dib {
                let _ = set_clipboard_bytes(CF_DIB, &dib_bytes);
            }
        }
        PreparedWrite::Files { hdrop } => {
            set_clipboard_bytes(CF_HDROP, &hdrop)?;
        }
    }

    let seq = current_change_count();
    release_memory_pressure();
    Ok(seq)
}

pub fn save_png_dialog(default_name: &str) -> Option<String> {
    let mut file_buf = vec![0u16; 1024];
    let init = to_wide_null(default_name);
    let copy_len = init.len().min(file_buf.len() - 1);
    file_buf[..copy_len].copy_from_slice(&init[..copy_len]);

    let filter = to_wide_null("PNG 图片 (*.png)\0*.png\0所有文件 (*.*)\0*.*\0");
    let def_ext = to_wide_null("png");
    let title = to_wide_null("保存剪贴板图片");

    let mut ofn: OPENFILENAMEW = unsafe { zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrDefExt = def_ext.as_ptr();
    ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST;

    if unsafe { GetSaveFileNameW(&mut ofn) } != 0 {
        let nul = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        let path = String::from_utf16_lossy(&file_buf[..nul]);
        (!path.is_empty()).then_some(path)
    } else {
        None
    }
}

pub fn reveal_in_finder(path: &Path) -> bool {
    Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .is_ok()
}

pub fn open_path(path: &Path) -> bool {
    let op = to_wide_null("open");
    let target = to_wide_null(&path.to_string_lossy());
    let res = unsafe {
        ShellExecuteW(
            null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    (res as isize) > 32
}

pub fn is_launch_at_login() -> bool {
    let subkey = to_wide_null(RUN_REG_SUBKEY);
    let val_name = to_wide_null(RUN_REG_VALUE);
    let mut hkey = null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
        return false;
    }
    let exists = unsafe {
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    } == 0;
    unsafe {
        RegCloseKey(hkey);
    }
    exists
}

pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    let subkey = to_wide_null(RUN_REG_SUBKEY);
    let val_name = to_wide_null(RUN_REG_VALUE);
    let mut hkey = null_mut();
    let open_rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_rc != 0 {
        return Err(format!("打开注册表启动项失败 (code={open_rc})"));
    }

    let rc = if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("获取可执行文件路径失败: {e}"))?;
        let quoted = format!("\"{}\"", exe.display());
        let wide = to_wide_null(&quoted);
        unsafe {
            RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                wide.as_ptr().cast::<u8>(),
                (wide.len() * 2) as u32,
            )
        }
    } else {
        let del = unsafe { RegDeleteValueW(hkey, val_name.as_ptr()) };
        if del == 2 {
            0
        } else {
            del
        } // ERROR_FILE_NOT_FOUND -> already disabled
    };

    unsafe {
        RegCloseKey(hkey);
    }
    if rc != 0 {
        return Err(format!("更新开机启动项失败 (code={rc})"));
    }
    Ok(())
}

pub fn process_footprint_bytes() -> Option<u64> {
    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { zeroed() };
    counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            counters.cb,
        )
    };
    (ok != 0 && counters.PrivateUsage > 0).then_some(counters.PrivateUsage as u64)
}

// ---------------------------------------------------------------------------
// Native Win32 system tray icon (Shell_NotifyIconW on a lightweight thread)
// ---------------------------------------------------------------------------

struct TrayShared {
    events: Mutex<Vec<TrayEvent>>,
    paused: AtomicBool,
    ignore_next: AtomicBool,
    update_version: Mutex<Option<String>>,
    waker: Waker,
}

static TRAY_SHARED: Mutex<Option<Arc<TrayShared>>> = Mutex::new(None);

pub struct WinTray {
    shared: Arc<TrayShared>,
    hwnd: Arc<Mutex<isize>>,
}

impl WinTray {
    pub fn install(waker: Waker, paused: bool, ignore_next: bool) -> Result<Self, String> {
        let shared = Arc::new(TrayShared {
            events: Mutex::new(Vec::new()),
            paused: AtomicBool::new(paused),
            ignore_next: AtomicBool::new(ignore_next),
            update_version: Mutex::new(None),
            waker,
        });
        if let Ok(mut slot) = TRAY_SHARED.lock() {
            *slot = Some(Arc::clone(&shared));
        }

        let hwnd_holder = Arc::new(Mutex::new(0isize));
        let hwnd_out = Arc::clone(&hwnd_holder);

        thread::Builder::new()
            .name("cliply-tray".to_string())
            .stack_size(128 * 1024)
            .spawn(move || {
                run_tray_loop(hwnd_out);
            })
            .map_err(|e| format!("启动系统托盘线程失败: {e}"))?;

        Ok(Self {
            shared,
            hwnd: hwnd_holder,
        })
    }

    pub fn update_menu(&self, paused: bool, ignore_next: bool, update_version: Option<&str>) {
        self.shared.paused.store(paused, Ordering::Release);
        self.shared
            .ignore_next
            .store(ignore_next, Ordering::Release);
        if let Ok(mut guard) = self.shared.update_version.lock() {
            *guard = update_version.map(ToOwned::to_owned);
        }
    }

    pub fn drain_events(&self) -> Vec<TrayEvent> {
        self.shared
            .events
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }
}

impl Drop for WinTray {
    fn drop(&mut self) {
        if let Ok(guard) = self.hwnd.lock() {
            if *guard != 0 {
                unsafe {
                    PostMessageW(*guard as HWND, WM_CLOSE, 0, 0);
                }
            }
        }
    }
}

fn push_tray_event(ev: TrayEvent) {
    if let Ok(slot) = TRAY_SHARED.lock() {
        if let Some(shared) = slot.as_ref() {
            if let Ok(mut q) = shared.events.lock() {
                q.push(ev);
            }
            shared.waker.wake();
        }
    }
}

fn create_minimal_tray_icon() -> HICON {
    let size = 16i32;
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    let mut set_px = |x: i32, y: i32, r: u8, g: u8, b: u8, a: u8| {
        if (0..size).contains(&x) && (0..size).contains(&y) {
            let idx = ((y * size + x) * 4) as usize;
            bgra[idx] = b;
            bgra[idx + 1] = g;
            bgra[idx + 2] = r;
            bgra[idx + 3] = a;
        }
    };
    // Minimalist monochrome clipboard outline (matches macOS menu bar line-art aesthetic).
    for x in 3..=12 {
        set_px(x, 3, 240, 240, 240, 255);
        set_px(x, 14, 240, 240, 240, 255);
    }
    for y in 3..=14 {
        set_px(3, y, 240, 240, 240, 255);
        set_px(12, y, 240, 240, 240, 255);
    }
    for x in 6..=9 {
        set_px(x, 1, 226, 90, 61, 255);
        set_px(x, 2, 226, 90, 61, 255);
    }
    for x in 5..=10 {
        set_px(x, 7, 240, 240, 240, 220);
        set_px(x, 10, 240, 240, 240, 220);
    }

    let mask_bytes = vec![0u8; ((size * size) / 8) as usize];
    unsafe {
        let hbm_color = CreateBitmap(size, size, 1, 32, bgra.as_ptr().cast::<c_void>());
        let hbm_mask = CreateBitmap(size, size, 1, 1, mask_bytes.as_ptr().cast::<c_void>());
        let ii = ICONINFO {
            fIcon: TRUE,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&ii);
        if !hbm_color.is_null() {
            DeleteObject(hbm_color);
        }
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask);
        }
        icon
    }
}

fn show_tray_context_menu(hwnd: HWND) {
    let (paused, ignore_next, update_version) = TRAY_SHARED
        .lock()
        .ok()
        .and_then(|s| {
            s.as_ref().map(|st| {
                (
                    st.paused.load(Ordering::Acquire),
                    st.ignore_next.load(Ordering::Acquire),
                    st.update_version.lock().ok().and_then(|g| g.clone()),
                )
            })
        })
        .unwrap_or((false, false, None));

    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let add = |id: usize, text: &str| {
            let w = to_wide_null(text);
            AppendMenuW(menu, MF_STRING, id, w.as_ptr());
        };
        if let Some(ref ver) = update_version {
            add(CMD_OPEN_UPDATE, &format!("发现新版本 v{ver}…"));
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        }
        add(CMD_OPEN_PICKER, "打开快选剪贴板");
        add(CMD_OPEN_MANAGER, "打开管理面板…");
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(
            CMD_TOGGLE_PAUSE,
            if paused {
                "恢复记录"
            } else {
                "暂停记录"
            },
        );
        add(
            CMD_IGNORE_NEXT,
            if ignore_next {
                "取消忽略下次复制"
            } else {
                "忽略下一次复制"
            },
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(CMD_CLEAR_UNPINNED, "清空全部非置顶");
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(CMD_QUIT, "退出 Cliply");

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        ) as usize;
        DestroyMenu(menu);

        match cmd {
            CMD_OPEN_UPDATE => push_tray_event(TrayEvent::OpenUpdate),
            CMD_OPEN_PICKER => push_tray_event(TrayEvent::OpenPicker),
            CMD_OPEN_MANAGER => push_tray_event(TrayEvent::OpenManager),
            CMD_TOGGLE_PAUSE => push_tray_event(TrayEvent::TogglePause),
            CMD_IGNORE_NEXT => push_tray_event(TrayEvent::IgnoreNextCopy),
            CMD_CLEAR_UNPINNED => push_tray_event(TrayEvent::ClearAllUnpinned),
            CMD_QUIT => push_tray_event(TrayEvent::Quit),
            _ => {}
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_CALLBACK => {
            let ev = (lparam & 0xffff) as u32;
            if ev == WM_LBUTTONUP {
                push_tray_event(TrayEvent::OpenPicker);
            } else if ev == WM_RBUTTONUP {
                show_tray_context_menu(hwnd);
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_tray_loop(hwnd_holder: Arc<Mutex<isize>>) {
    let class_name = to_wide_null("CliplyTrayWindowClass");
    let title = to_wide_null("Cliply");
    let hinstance: HMODULE = unsafe { GetModuleHandleW(null()) };

    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(tray_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    if let Ok(mut guard) = hwnd_holder.lock() {
        *guard = hwnd as isize;
    }

    let icon = create_minimal_tray_icon();
    let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = icon;
    let tip = to_wide_null("Cliply 剪贴板");
    let copy_len = tip.len().min(nid.szTip.len());
    nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

    unsafe {
        Shell_NotifyIconW(NIM_ADD, &nid);
    }

    let mut msg: MSG = unsafe { zeroed() };
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &nid);
        if !icon.is_null() {
            DestroyIcon(icon);
        }
    }
}
