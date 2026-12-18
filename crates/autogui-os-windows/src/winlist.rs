//! Win32 window / process / pointer helpers.

use std::ffi::c_void;

use autogui_core::{BackendError, WindowInfo, WindowPlacement};
use autogui_protocol::{ErrorCode, Platform, ProcessIdentity, Rect};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, FILETIME, HANDLE, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, GetProcessTimes, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, IsZoomed, SetForegroundWindow, SetWindowPlacement, SetWindowPos, ShowWindow,
    WindowFromPoint, GWL_EXSTYLE, HWND_BOTTOM, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW,
};

pub const PROCESS_CREATION_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;

/// Must be called before creating any windows (idempotent; errors ignored if already set).
pub fn enable_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn hwnd_of(raw: u64) -> HWND {
    HWND(raw as usize as *mut c_void)
}

fn wide_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn filetime_to_unix_ns(ft: FILETIME) -> u64 {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    ticks.saturating_sub(PROCESS_CREATION_UNIX_EPOCH_100NS).saturating_mul(100)
}

/// `(pid, creation_time_ns, executable_full_path)` for a live process.
fn process_info(pid: u32) -> Option<(u64, String)> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut created = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let times_ok = GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user).is_ok();
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let name_ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(handle);
        if !times_ok {
            return None;
        }
        let exe = if name_ok {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        Some((filetime_to_unix_ns(created), exe))
    }
}

pub fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    let (start_time_ns, executable) = process_info(pid)?;
    Some(ProcessIdentity { pid, start_time_ns, executable, window_title: None })
}

pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok();
        ok && cloaked != 0
    }
}

pub fn window_rect_raw(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            // Fall back to DWM extended frame bounds when GetWindowRect fails.
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut c_void,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_err()
            {
                return None;
            }
        }
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return None;
        }
        Some(rect)
    }
}

fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

fn window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

/// Hidden / system shell windows that should never be offered to agents.
fn is_system_window(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "WorkerW" | "Windows.UI.Core.CoreWindow"
            | "ApplicationFrameWindow_Shell" | "ForegroundStaging" | "MultitaskingViewFrame" | "TaskListThumbnailWnd"
    ) || class.is_empty()
}

pub fn list_windows(include_minimized: bool) -> Result<Vec<WindowInfo>, BackendError> {
    struct EnumCtx {
        hwnds: Vec<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx);
        ctx.hwnds.push(hwnd);
        BOOL(1)
    }

    let mut ctx = EnumCtx { hwnds: Vec::new() };
    unsafe {
        EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut EnumCtx as isize))
            .map_err(|e| BackendError::new(ErrorCode::BackendError, format!("EnumWindows failed: {e}")))?;
    }

    let own_pid = std::process::id();
    let mut out = Vec::new();
    for hwnd in ctx.hwnds {
        if !unsafe { IsWindowVisible(hwnd).as_bool() } {
            continue;
        }
        let class = window_class(hwnd);
        if is_system_window(&class) {
            continue;
        }
        let rect = match window_rect_raw(hwnd) {
            Some(r) => r,
            None => continue,
        };
        let minimized = unsafe { IsIconic(hwnd).as_bool() };
        let cloaked = is_cloaked(hwnd);
        let title = window_title(hwnd);
        if title.is_empty() && minimized {
            continue;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
        }
        if pid == 0 {
            continue;
        }
        let Some((start_time_ns, executable)) = process_info(pid) else {
            continue;
        };
        // Our own GUI windows (fixture app / future shell) are not agent targets.
        if pid == own_pid {
            continue;
        }
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if ex_style & WS_EX_TOOLWINDOW.0 != 0 && title.is_empty() {
            continue;
        }
        if cloaked {
            continue;
        }
        if minimized && !include_minimized {
            continue;
        }
        out.push(WindowInfo {
            pid,
            hwnd: hwnd.0 as usize as u64,
            title,
            executable,
            start_time_ns,
            rect: Rect::new(rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top),
            minimized,
            cloaked,
            can_background: !minimized,
        });
    }
    Ok(out)
}

pub fn foreground_window() -> Option<(u64, u32)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
        Some((hwnd.0 as usize as u64, pid))
    }
}

pub fn window_at_point(x: i32, y: i32) -> Option<(u64, u32)> {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
        Some((hwnd.0 as usize as u64, pid))
    }
}

pub fn cursor_position() -> Result<(i32, i32), BackendError> {
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).map_err(|e| BackendError::new(ErrorCode::BackendError, format!("GetCursorPos: {e}")))?;
        Ok((pt.x, pt.y))
    }
}

pub fn primary_platform() -> Platform {
    Platform::Windows
}

pub fn window_rect(hwnd_raw: u64) -> Option<Rect> {
    let r = window_rect_raw(hwnd_of(hwnd_raw))?;
    Some(Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top))
}

pub fn is_window_maximized(hwnd_raw: u64) -> bool {
    let hwnd = hwnd_of(hwnd_raw);
    unsafe { IsWindow(hwnd).as_bool() && IsZoomed(hwnd).as_bool() }
}

fn monitor_work_area(hwnd: HWND) -> Rect {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_invalid() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                let r = info.rcWork;
                if r.right > r.left && r.bottom > r.top {
                    return Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
                }
            }
        }
    }
    Rect::new(0, 0, 1920, 1040)
}

fn valid_anchor(anchor_raw: Option<u64>, target_raw: u64) -> Option<HWND> {
    let raw = anchor_raw?;
    if raw == 0 || raw == target_raw {
        return None;
    }
    let hwnd = hwnd_of(raw);
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
    }
    let class = window_class(hwnd);
    if is_system_window(&class) {
        return None;
    }
    Some(hwnd)
}

fn rect_covers_most_of_work(rect: &RECT, work: Rect) -> bool {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    w >= (work.width * 92) / 100 && h >= (work.height * 92) / 100
}

fn default_unmaximized_rect(work: Rect) -> RECT {
    let w = ((work.width * 55) / 100).clamp(480, work.width);
    let h = ((work.height * 90) / 100).clamp(360, work.height);
    let left = work.right() - w - 16.min((work.width - w).max(0));
    let top = work.y + ((work.height - h) / 2).max(0);
    RECT { left, top, right: left + w, bottom: top + h }
}

fn unmaximize_no_activate(hwnd: HWND, fallback_rect: RECT) {
    unsafe {
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut wp).is_ok() {
            wp.flags.0 &= !WPF_RESTORETOMAXIMIZED.0;
            wp.showCmd = SW_SHOWNOACTIVATE.0 as u32;
            let nr = wp.rcNormalPosition;
            let nr_empty = nr.right <= nr.left || nr.bottom <= nr.top;
            let work = monitor_work_area(hwnd);
            if nr_empty || rect_covers_most_of_work(&nr, work) {
                wp.rcNormalPosition = fallback_rect;
            }
            let _ = SetWindowPlacement(hwnd, &wp);
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// Apply Workspace Guard placement (`Behind` or `SplitRight`) without stealing focus from
/// the user's active window.
pub fn apply_window_placement(target_raw: u64, placement: WindowPlacement) -> Result<Option<Rect>, BackendError> {
    let target = hwnd_of(target_raw);
    if !unsafe { IsWindow(target).as_bool() } {
        return Ok(None);
    }
    match placement {
        WindowPlacement::Behind { anchor_hwnd } => {
            let anchor = valid_anchor(anchor_hwnd, target_raw);
            let work = monitor_work_area(anchor.unwrap_or(target));
            let minimized = unsafe { IsIconic(target).as_bool() };
            let maximized = unsafe { IsZoomed(target).as_bool() };
            let fallback = default_unmaximized_rect(work);
            let insert_after = anchor.unwrap_or(HWND_BOTTOM);

            if minimized || maximized {
                unmaximize_no_activate(target, fallback);
            }
            if let Some(cur) = window_rect_raw(target) {
                if rect_covers_most_of_work(&cur, work) {
                    let _ = unsafe {
                        SetWindowPos(
                            target,
                            insert_after,
                            fallback.left,
                            fallback.top,
                            fallback.right - fallback.left,
                            fallback.bottom - fallback.top,
                            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                        )
                    };
                    return Ok(window_rect(target_raw));
                }
            }
            let _ = unsafe {
                SetWindowPos(
                    target,
                    insert_after,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            };
            Ok(window_rect(target_raw))
        }
        WindowPlacement::SplitRight { anchor_hwnd } => {
            let anchor = valid_anchor(anchor_hwnd, target_raw);
            let work = monitor_work_area(anchor.unwrap_or(target));
            let half_w = (work.width / 2).max(320);
            let left_rect = Rect::new(work.x, work.y, half_w, work.height);
            let right_rect = Rect::new(work.x + half_w, work.y, (work.width - half_w).max(320), work.height);

            // Gently tile the user's active window (e.g. Codex) to the left half only if it
            // is maximized or intrudes significantly into the right half.
            if let Some(ah) = anchor {
                let anchor_zoomed = unsafe { IsZoomed(ah).as_bool() };
                let anchor_overlaps = window_rect_raw(ah)
                    .map(|r| r.right > right_rect.x + 80)
                    .unwrap_or(false);
                if anchor_zoomed || anchor_overlaps {
                    let is_fg = unsafe { GetForegroundWindow() == ah };
                    if anchor_zoomed {
                        let mut wp = WINDOWPLACEMENT {
                            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                            ..Default::default()
                        };
                        if unsafe { GetWindowPlacement(ah, &mut wp).is_ok() } {
                            wp.flags.0 &= !WPF_RESTORETOMAXIMIZED.0;
                            wp.rcNormalPosition = RECT {
                                left: left_rect.x,
                                top: left_rect.y,
                                right: left_rect.right(),
                                bottom: left_rect.bottom(),
                            };
                            wp.showCmd = if is_fg { SW_SHOWNORMAL.0 as u32 } else { SW_SHOWNOACTIVATE.0 as u32 };
                            let _ = unsafe { SetWindowPlacement(ah, &wp) };
                        }
                    }
                    let flags = if is_fg { SWP_NOACTIVATE } else { SWP_NOACTIVATE | SWP_NOZORDER };
                    let _ = unsafe {
                        SetWindowPos(
                            ah,
                            HWND_TOP,
                            left_rect.x,
                            left_rect.y,
                            left_rect.width,
                            left_rect.height,
                            flags,
                        )
                    };
                }
            }

            // Place target cleanly in the right half without stealing focus.
            let right_win = RECT {
                left: right_rect.x,
                top: right_rect.y,
                right: right_rect.right(),
                bottom: right_rect.bottom(),
            };
            if unsafe { IsIconic(target).as_bool() || IsZoomed(target).as_bool() } {
                unmaximize_no_activate(target, right_win);
            }
            let insert_after = anchor.unwrap_or(HWND_BOTTOM);
            let _ = unsafe {
                SetWindowPos(
                    target,
                    insert_after,
                    right_rect.x,
                    right_rect.y,
                    right_rect.width,
                    right_rect.height,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            };
            Ok(window_rect(target_raw))
        }
    }
}

/// Best-effort restore of foreground focus back to `hwnd_raw` when a background action
/// accidentally caused the target window to steal focus.
pub fn restore_foreground(hwnd_raw: u64) -> Result<(), BackendError> {
    if hwnd_raw == 0 {
        return Ok(());
    }
    let hwnd = hwnd_of(hwnd_raw);
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return Ok(());
        }
        let cur_fg = GetForegroundWindow();
        if cur_fg == hwnd {
            return Ok(());
        }
        let our_tid = GetCurrentThreadId();
        let fg_tid = if !cur_fg.0.is_null() {
            GetWindowThreadProcessId(cur_fg, None)
        } else {
            0
        };
        let attached = fg_tid != 0 && fg_tid != our_tid && AttachThreadInput(our_tid, fg_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(our_tid, fg_tid, false);
        }
    }
    Ok(())
}

/// window text helper used by fixture app / tests.
pub fn hwnd_text(hwnd: HWND) -> String {
    window_title(hwnd)
}

pub fn class_name_of(hwnd: HWND) -> String {
    window_class(hwnd)
}

#[allow(dead_code)]
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[allow(dead_code)]
pub fn pcwstr(buf: &[u16]) -> PCWSTR {
    PCWSTR(buf.as_ptr())
}

#[allow(dead_code)]
pub fn string_from_wide(buf: &[u16]) -> String {
    wide_to_string(buf)
}
