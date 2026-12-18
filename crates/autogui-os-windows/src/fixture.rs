//! Win32 FixtureApp: a plain Win32 window with text field, password field, buttons and a status label.
//! Used by E2E tests to verify background accessibility control, password isolation and ROI feedback.

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{UpdateWindow, COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowTextW, LoadCursorW,
    PostQuitMessage, RegisterClassW, SetWindowTextW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    ES_AUTOHSCROLL, ES_PASSWORD, HMENU, IDC_ARROW, MSG, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND,
    WM_DESTROY, WNDCLASSW, WS_BORDER, WS_CHILD, WS_DISABLED, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_TABSTOP,
    WS_VISIBLE, HICON,
};

pub const DEFAULT_SENTINEL: &str = "SentinelPass!123";
pub const FIXTURE_TITLE: &str = "AutoGUI Fixture";
const CLASS_NAME: &str = "AutoGUIFixtureWnd";

const ID_NAME_EDIT: usize = 101;
const ID_PASSWORD_EDIT: usize = 102;
const ID_SAVE_BUTTON: usize = 103;
const ID_SEND_BUTTON: usize = 104;
const ID_DELETE_BUTTON: usize = 105;
const ID_STATUS: usize = 106;
const ID_DISABLED_EDIT: usize = 107;
const ID_NOOP_BUTTON: usize = 108;

const BN_CLICKED: u32 = 0;

static NAME_HWND: AtomicIsize = AtomicIsize::new(0);
static STATUS_HWND: AtomicIsize = AtomicIsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn null_hwnd() -> HWND {
    HWND(std::ptr::null_mut())
}

fn hwnd_from_atomic(v: isize) -> HWND {
    HWND(v as *mut c_void)
}

unsafe fn set_text(hwnd: HWND, text: &str) {
    let buf = wide(text);
    let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(buf.as_ptr())) };
}

unsafe fn get_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if notify == BN_CLICKED && matches!(id, ID_SAVE_BUTTON | ID_SEND_BUTTON | ID_DELETE_BUTTON) {
                let name = unsafe { get_text(hwnd_from_atomic(NAME_HWND.load(Ordering::SeqCst))) };
                let status = match id {
                    ID_SAVE_BUTTON => format!("Status: Saved '{name}'"),
                    ID_SEND_BUTTON => format!("Status: Sent '{name}'"),
                    _ => format!("Status: Delete requested '{name}'"),
                };
                unsafe { set_text(hwnd_from_atomic(STATUS_HWND.load(Ordering::SeqCst)), &status) };
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Create the fixture window and run its message loop (blocks until closed).
pub fn run_fixture(title: &str, sentinel: &str) -> Result<(), String> {
    crate::winlist::enable_dpi_awareness();
    let module = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinstance = HINSTANCE(module.0);
    let class_buf = wide(CLASS_NAME);
    let cursor = unsafe { LoadCursorW(HINSTANCE(std::ptr::null_mut()), IDC_ARROW) }
        .map_err(|e| format!("LoadCursorW: {e}"))?;
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: HICON(std::ptr::null_mut()),
        hCursor: cursor,
        hbrBackground: HBRUSH((COLOR_WINDOW.0 as usize + 1) as *mut c_void),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(class_buf.as_ptr()),
    };
    if unsafe { RegisterClassW(&wc) } == 0 {
        return Err("RegisterClassW failed".into());
    }

    let title_buf = wide(title);
    // Opt-in topmost mode for drive-mode tests so real clicks cannot land on another window.
    let ex_style = if std::env::var_os("AUTOGUI_FIXTURE_TOPMOST").is_some() {
        WINDOW_EX_STYLE(WS_EX_TOPMOST.0)
    } else {
        WINDOW_EX_STYLE(0)
    };
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_buf.as_ptr()),
            PCWSTR(title_buf.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            140,
            120,
            460,
            480,
            null_hwnd(),
            HMENU(std::ptr::null_mut()),
            hinstance,
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW: {e}"))?;

    let mk = |class: PCWSTR, text: &str, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: usize| -> Result<HWND, String> {
        let buf = wide(text);
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(buf.as_ptr()),
                style,
                x,
                y,
                w,
                h,
                hwnd,
                HMENU(id as *mut c_void),
                hinstance,
                None,
            )
        }
        .map_err(|e| format!("CreateWindowExW child {id}: {e}"))
    };

    let base_edit = WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    let label_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0);
    let button_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0);

    mk(w!("STATIC"), "Full name:", label_style, 20, 18, 90, 22, 1000)?;
    let name = mk(w!("EDIT"), "", WINDOW_STYLE(base_edit), 120, 16, 280, 24, ID_NAME_EDIT)?;
    mk(w!("STATIC"), "Password:", label_style, 20, 52, 90, 22, 1001)?;
    let password = mk(
        w!("EDIT"),
        "",
        WINDOW_STYLE(base_edit | ES_PASSWORD as u32),
        120,
        50,
        280,
        24,
        ID_PASSWORD_EDIT,
    )?;
    mk(w!("BUTTON"), "Save", button_style, 20, 92, 100, 30, ID_SAVE_BUTTON)?;
    mk(w!("BUTTON"), "Send message", button_style, 130, 92, 130, 30, ID_SEND_BUTTON)?;
    mk(w!("BUTTON"), "Delete file", button_style, 270, 92, 120, 30, ID_DELETE_BUTTON)?;
    let status = mk(w!("STATIC"), "Status: ready", label_style, 20, 140, 400, 24, ID_STATUS)?;
    mk(
        w!("EDIT"),
        "Disabled field",
        WINDOW_STYLE(base_edit | WS_DISABLED.0),
        120,
        176,
        280,
        24,
        ID_DISABLED_EDIT,
    )?;
    // Invoking this large button deliberately changes nothing on screen (ROI-unchanged test).
    // It is much larger than the 96x96 ROI so a late focus ring on its border stays outside the sample.
    mk(
        w!("BUTTON"),
        "No effect",
        button_style,
        20,
        270,
        380,
        130,
        ID_NOOP_BUTTON,
    )?;

    NAME_HWND.store(name.0 as isize, Ordering::SeqCst);
    STATUS_HWND.store(status.0 as isize, Ordering::SeqCst);
    unsafe {
        // Pre-fill the password field with the sentinel; it must never appear in AX output or logs.
        set_text(password, sentinel);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = UpdateWindow(hwnd);
    }

    use std::io::Write;
    println!("FIXTURE_READY pid={} hwnd={}", std::process::id(), hwnd.0 as usize);
    let _ = std::io::stdout().flush();

    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, null_hwnd(), 0, 0) };
        if r.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
