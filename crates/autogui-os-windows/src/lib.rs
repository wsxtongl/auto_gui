#![cfg(windows)]
//! Windows native backend (WGC + COM UIA + SendInput + low-level hooks + FixtureApp).

pub mod capture;
pub mod fixture;
pub mod input;
pub mod ocr;
pub mod uia;
pub mod winlist;

use autogui_core::{
    Alert, AxNode, BackendError, BoundTarget, CaptureTarget, CapturedFrame, DriveAction, OcrLine, OsBackend, RoiImage,
    WindowInfo, WindowPlacement,
};
use autogui_protocol::{CaptureScope, ErrorCode, Platform, ProcessIdentity, Rect, Via};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_MOUSEHWHEEL: u32 = 0x020E;

/// Initialize COM as multi-threaded on the current thread. Needed on worker threads that
/// touch the backend (UIA/WinRT); a no-op error is ignored when the thread is already STA.
pub fn init_thread_com() {
    let _ = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
    };
}

pub struct WindowsBackend {
    input: input::InputEngine,
    uia: uia::UiaEngine,
    capture: capture::CaptureEngine,
    elevated: bool,
}

// SAFETY: the backend is always owned by a `Session` behind a mutex, so all COM/D3D calls are
// serialized. COM is initialized as MTA and the D3D11 device is free-threaded.
unsafe impl Send for WindowsBackend {}

impl WindowsBackend {
    pub fn new(pointer_tolerance_px: f64) -> Result<Self, BackendError> {
        winlist::enable_dpi_awareness();
        let input = input::InputEngine::new(pointer_tolerance_px)?;
        let uia = uia::UiaEngine::new()?;
        let elevated = winlist::is_process_elevated();
        Ok(Self { input, uia, capture: capture::CaptureEngine::new(), elevated })
    }
}

impl OsBackend for WindowsBackend {
    fn platform(&self) -> Platform {
        Platform::Windows
    }

    fn is_elevated(&self) -> bool {
        self.elevated
    }

    fn list_windows(&mut self, include_minimized: bool) -> Result<Vec<WindowInfo>, BackendError> {
        winlist::list_windows(include_minimized)
    }

    fn process_identity(&mut self, pid: u32) -> Result<Option<ProcessIdentity>, BackendError> {
        Ok(winlist::process_identity(pid))
    }

    fn cursor_position(&mut self) -> Result<(i32, i32), BackendError> {
        winlist::cursor_position()
    }

    fn foreground_window(&mut self) -> Result<Option<(u64, u32)>, BackendError> {
        Ok(winlist::foreground_window())
    }

    fn window_at_point(&mut self, x: i32, y: i32) -> Result<Option<(u64, u32)>, BackendError> {
        Ok(winlist::window_at_point(x, y))
    }

    fn enumerate_ax(&mut self, target: &BoundTarget, limit: usize) -> Result<Vec<AxNode>, BackendError> {
        self.uia.enumerate(target.hwnd, limit)
    }

    fn invoke_element(&mut self, ref_id: u32) -> Result<Via, BackendError> {
        self.uia.invoke(ref_id)
    }

    fn set_element_value(&mut self, ref_id: u32, text: &str) -> Result<Via, BackendError> {
        self.uia.set_value(ref_id, text)
    }

    fn focus_element(&mut self, ref_id: u32) -> Result<Via, BackendError> {
        self.uia.focus(ref_id)
    }

    fn clear_ax(&mut self) {
        self.uia.clear();
    }

    fn post_window_scroll(
        &mut self,
        target: &BoundTarget,
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    ) -> Result<Via, BackendError> {
        let hwnd = winlist::hwnd_of(target.hwnd);
        let lparam = LPARAM((((y as i16 as u16 as u32) << 16) | (x as i16 as u16 as u32)) as isize);
        let post = |msg: u32, delta: i32| -> Result<(), BackendError> {
            let wparam = WPARAM(((delta as i16 as u16) as usize) << 16);
            unsafe { PostMessageW(hwnd, msg, wparam, lparam) }
                .map_err(|e| BackendError::new(ErrorCode::BackendError, format!("PostMessageW(scroll): {e}")))
        };
        if dy != 0 {
            post(WM_MOUSEWHEEL, dy)?;
        }
        if dx != 0 {
            post(WM_MOUSEHWHEEL, dx)?;
        }
        Ok(Via::WindowMsg)
    }

    fn drive(&mut self, action: &DriveAction) -> Result<(), BackendError> {
        self.input.drive(action)
    }

    fn capture(&mut self, target: &CaptureTarget, max_width: u32) -> Result<CapturedFrame, BackendError> {
        match (target.scope, &target.bound) {
            (CaptureScope::Private, Some(bound)) => {
                // Fail-closed: locate password fields and black them out before encoding.
                let password_rects = self.uia.scan_password_rects(bound.hwnd)?;
                let origin = (bound.rect.x, bound.rect.y);
                let (jpeg, width, height) =
                    self.capture.capture_jpeg(Some(bound.hwnd), max_width, origin, &password_rects)?;
                let dpi = unsafe { GetDpiForWindow(winlist::hwnd_of(bound.hwnd)) };
                Ok(CapturedFrame {
                    width,
                    height,
                    dpi_scale: if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 },
                    origin_x: origin.0,
                    origin_y: origin.1,
                    jpeg,
                    password_masked: true,
                })
            }
            (CaptureScope::Private, None) => {
                Err(BackendError::new(ErrorCode::NoTargetApp, "private capture requires a bound target"))
            }
            (CaptureScope::Screen, _) => {
                let (jpeg, width, height) = self.capture.capture_jpeg(None, max_width, (0, 0), &[])?;
                let dpi = unsafe { GetDpiForSystem() };
                Ok(CapturedFrame {
                    width,
                    height,
                    dpi_scale: if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 },
                    origin_x: 0,
                    origin_y: 0,
                    jpeg,
                    password_masked: false,
                })
            }
        }
    }

    fn capture_roi(&mut self, target: &CaptureTarget, rect: Rect) -> Result<RoiImage, BackendError> {
        match (target.scope, &target.bound) {
            (CaptureScope::Private, Some(bound)) => {
                self.capture.capture_region(Some(bound.hwnd), (bound.rect.x, bound.rect.y), rect)
            }
            (CaptureScope::Private, None) => {
                Err(BackendError::new(ErrorCode::NoTargetApp, "private ROI capture requires a bound target"))
            }
            (CaptureScope::Screen, _) => self.capture.capture_region(None, (0, 0), rect),
        }
    }

    fn capture_preview(&mut self, target: &CaptureTarget, rect: Rect) -> Result<Vec<u8>, BackendError> {
        let img = match (target.scope, &target.bound) {
            (CaptureScope::Private, Some(bound)) => {
                self.capture.capture_region(Some(bound.hwnd), (bound.rect.x, bound.rect.y), rect)?
            }
            (CaptureScope::Private, None) => {
                return Err(BackendError::new(ErrorCode::NoTargetApp, "private preview requires a bound target"))
            }
            (CaptureScope::Screen, _) => self.capture.capture_region(None, (0, 0), rect)?,
        };
        capture::encode_roi_jpeg(&img)
    }

    fn recognize_text(&mut self, target: &CaptureTarget) -> Result<Vec<OcrLine>, BackendError> {
        let (hwnd, origin) = match (target.scope, &target.bound) {
            (CaptureScope::Private, Some(bound)) => (Some(bound.hwnd), (bound.rect.x, bound.rect.y)),
            (CaptureScope::Private, None) => {
                return Err(BackendError::new(ErrorCode::NoTargetApp, "private OCR requires a bound target"))
            }
            (CaptureScope::Screen, _) => (None, (0, 0)),
        };
        let (bgra, width, height) = self.capture.grab_bgra(hwnd)?;
        let mut lines = ocr::recognize_bgra(&bgra, width, height)?;
        for line in &mut lines {
            line.rect = Rect::new(line.rect.x + origin.0, line.rect.y + origin.1, line.rect.width, line.rect.height);
        }
        Ok(lines)
    }

    fn probe_element(
        &mut self,
        target: &BoundTarget,
        role: Option<&str>,
        name_contains: &str,
    ) -> Result<bool, BackendError> {
        self.uia.probe_element(target.hwnd, role, name_contains)
    }

    fn drain_alerts(&mut self) -> Vec<Alert> {
        self.input.drain_alerts()
    }

    fn release_all(&mut self) -> Vec<String> {
        self.input.release_all()
    }

    fn apply_window_placement(
        &mut self,
        target_hwnd: u64,
        placement: WindowPlacement,
    ) -> Result<Option<Rect>, BackendError> {
        winlist::apply_window_placement(target_hwnd, placement)
    }

    fn restore_foreground(&mut self, hwnd: u64) -> Result<(), BackendError> {
        winlist::restore_foreground(hwnd)
    }

    fn window_rect(&mut self, hwnd: u64) -> Result<Option<Rect>, BackendError> {
        Ok(winlist::window_rect(hwnd))
    }

    fn is_window_maximized(&mut self, hwnd: u64) -> Result<bool, BackendError> {
        Ok(winlist::is_window_maximized(hwnd))
    }

    fn set_pointer_tolerance(&mut self, tolerance_px: f64) {
        self.input.set_tolerance(tolerance_px);
    }
}
