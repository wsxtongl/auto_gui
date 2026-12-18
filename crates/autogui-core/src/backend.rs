//! Platform abstraction implemented by `autogui-os-windows` (real) and `FakeBackend` (tests).

use std::fmt;

use autogui_dsl::{KeyCombo, MouseButton};
use autogui_protocol::{AxElement, CaptureScope, ErrorCode, Platform, ProcessIdentity, Rect, Via};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub pid: u32,
    pub hwnd: u64,
    pub title: String,
    /// Full executable path of the owning process.
    pub executable: String,
    pub start_time_ns: u64,
    pub rect: Rect,
    pub minimized: bool,
    pub cloaked: bool,
    pub can_background: bool,
}

impl WindowInfo {
    pub fn exe_name(&self) -> &str {
        self.executable.rsplit(['\\', '/']).next().unwrap_or(&self.executable)
    }

    pub fn identity(&self) -> ProcessIdentity {
        ProcessIdentity {
            pid: self.pid,
            start_time_ns: self.start_time_ns,
            executable: self.executable.clone(),
            window_title: Some(self.title.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundTarget {
    pub identity: ProcessIdentity,
    pub hwnd: u64,
    pub rect: Rect,
}

/// An AX node as seen by core: wire fields plus privacy metadata kept local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxNode {
    pub element: AxElement,
    pub is_password: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendError {
    pub code: ErrorCode,
    pub message: String,
}

impl BackendError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub fn backend(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::BackendError, message)
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for BackendError {}

#[derive(Debug, Clone)]
pub struct CaptureTarget {
    pub scope: CaptureScope,
    /// Present for `Private` scope.
    pub bound: Option<BoundTarget>,
}

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub dpi_scale: f64,
    /// Physical screen coordinate of the frame's top-left pixel.
    pub origin_x: i32,
    pub origin_y: i32,
    pub jpeg: Vec<u8>,
    pub password_masked: bool,
}

/// RGBA8 pixel block used for post-action ROI verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoiImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveAction {
    PressCombo { combo: KeyCombo },
    KeyDown { combo: KeyCombo },
    KeyUp { combo: KeyCombo },
    TypeText { text: String, replace: bool },
    Click { x: i32, y: i32, button: MouseButton },
    Move { x: i32, y: i32 },
    Drag { x1: i32, y1: i32, x2: i32, y2: i32, button: MouseButton, steps: u16 },
    MouseDown { x: Option<i32>, y: Option<i32>, button: MouseButton },
    MouseUp { button: MouseButton },
    Stroke { points: Vec<(i32, i32)>, button: MouseButton },
    Scroll { x: i32, y: i32, dx: i32, dy: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alert {
    DoubleEsc,
    UserTakeover,
    HookFailed,
}

/// A text line recognized by local OCR; `rect` is in physical screen pixels.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub rect: Rect,
}

/// Non-intrusive window placement policy enforced by Workspace Guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPlacement {
    /// Restore without activating if minimized/maximized and keep behind `anchor_hwnd` (or bottom).
    Behind { anchor_hwnd: Option<u64> },
    /// Tile target to the right half of the work area (un-maximized, no activate) and gently snap
    /// `anchor_hwnd` (e.g. Codex) to the left half if it would overlap or is maximized.
    SplitRight { anchor_hwnd: Option<u64> },
}

/// OS execution backend. Core never touches OS APIs directly.
pub trait OsBackend: Send {
    fn platform(&self) -> Platform;
    fn is_elevated(&self) -> bool;

    fn list_windows(&mut self, include_minimized: bool) -> Result<Vec<WindowInfo>, BackendError>;
    fn process_identity(&mut self, pid: u32) -> Result<Option<ProcessIdentity>, BackendError>;

    fn cursor_position(&mut self) -> Result<(i32, i32), BackendError>;
    fn foreground_window(&mut self) -> Result<Option<(u64, u32)>, BackendError>;
    /// `(hwnd, pid)` of the top-level window at the physical screen point.
    fn window_at_point(&mut self, x: i32, y: i32) -> Result<Option<(u64, u32)>, BackendError>;

    /// Enumerate accessibility elements of the bound window. Assigns `ref_id` 1..=N.
    fn enumerate_ax(&mut self, target: &BoundTarget, limit: usize) -> Result<Vec<AxNode>, BackendError>;
    fn invoke_element(&mut self, ref_id: u32) -> Result<Via, BackendError>;
    fn set_element_value(&mut self, ref_id: u32, text: &str) -> Result<Via, BackendError>;
    fn focus_element(&mut self, ref_id: u32) -> Result<Via, BackendError>;
    fn clear_ax(&mut self);

    /// Background wheel scroll delivered as a window message inside the bound target.
    fn post_window_scroll(&mut self, target: &BoundTarget, x: i32, y: i32, dx: i32, dy: i32) -> Result<Via, BackendError>;

    /// Drive-mode input (SendInput-like). Must honor abort alerts and release held keys on failure.
    fn drive(&mut self, action: &DriveAction) -> Result<(), BackendError>;

    fn capture(&mut self, target: &CaptureTarget, max_width: u32) -> Result<CapturedFrame, BackendError>;
    fn capture_roi(&mut self, target: &CaptureTarget, rect: Rect) -> Result<RoiImage, BackendError>;
    /// JPEG crop of `rect` (screen coordinates) shown to a human in the approval preview window.
    fn capture_preview(&mut self, target: &CaptureTarget, rect: Rect) -> Result<Vec<u8>, BackendError>;
    /// Local OCR over the target's current frame; lines are returned in screen coordinates.
    fn recognize_text(&mut self, target: &CaptureTarget) -> Result<Vec<OcrLine>, BackendError>;

    /// Check whether an element matching `role` (optional) and `name_contains` exists.
    /// MUST NOT mutate the cached AX generation or ref ids (unlike `enumerate_ax`).
    fn probe_element(
        &mut self,
        target: &BoundTarget,
        role: Option<&str>,
        name_contains: &str,
    ) -> Result<bool, BackendError>;

    /// Non-blocking poll of kill-switch / user-takeover / hook-failure alerts.
    fn drain_alerts(&mut self) -> Vec<Alert>;
    /// Release every held key/mouse button and return their labels.
    fn release_all(&mut self) -> Vec<String>;

    /// Apply non-intrusive Workspace Guard placement to `target_hwnd` without stealing focus.
    /// Returns the updated target rectangle if available.
    fn apply_window_placement(
        &mut self,
        _target_hwnd: u64,
        _placement: WindowPlacement,
    ) -> Result<Option<Rect>, BackendError> {
        Ok(None)
    }

    /// Best-effort restore of foreground keyboard focus back to `hwnd` when a background action
    /// inadvertently pulled the bound target window to the front.
    fn restore_foreground(&mut self, _hwnd: u64) -> Result<(), BackendError> {
        Ok(())
    }

    /// Current bounding rectangle of `hwnd` in physical screen pixels.
    fn window_rect(&mut self, _hwnd: u64) -> Result<Option<Rect>, BackendError> {
        Ok(None)
    }

    /// Whether `hwnd` is currently maximized (`IsZoomed` on Windows).
    fn is_window_maximized(&mut self, _hwnd: u64) -> Result<bool, BackendError> {
        Ok(false)
    }

    /// Update the Drive-mode pointer takeover threshold (pixels) at runtime.
    fn set_pointer_tolerance(&mut self, _tolerance_px: f64) {}
}
