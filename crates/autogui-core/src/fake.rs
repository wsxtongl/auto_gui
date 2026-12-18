//! Deterministic in-memory backend used by all offline tests.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use autogui_protocol::{AxElement, CaptureScope, ErrorCode, Pattern, Platform, ProcessIdentity, Rect, Via};
use autogui_safety::combo_labels;

use crate::backend::{
    Alert, AxNode, BackendError, BoundTarget, CaptureTarget, CapturedFrame, DriveAction, OcrLine, OsBackend, RoiImage,
    WindowInfo, WindowPlacement,
};

#[derive(Debug, Clone)]
pub struct FakeElement {
    pub role: String,
    pub name: String,
    pub rect: Rect,
    pub enabled: bool,
    pub is_password: bool,
    pub patterns: Vec<Pattern>,
    /// Whether acting on this element changes the simulated pixels (ROI feedback).
    pub visual_effect: bool,
}

impl FakeElement {
    pub fn new(role: &str, name: &str, rect: Rect, patterns: Vec<Pattern>) -> Self {
        Self {
            role: role.into(),
            name: name.into(),
            rect,
            enabled: true,
            is_password: false,
            patterns,
            visual_effect: true,
        }
    }

    pub fn password(mut self) -> Self {
        self.is_password = true;
        self
    }

    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    pub fn no_visual_effect(mut self) -> Self {
        self.visual_effect = false;
        self
    }
}

#[derive(Debug, Default)]
pub struct FakeState {
    pub cursor: (i32, i32),
    pub foreground: Option<(u64, u32)>,
    pub frame_serial: u32,
    pub held: autogui_safety::HeldState,
    pub drive_log: Vec<DriveAction>,
    pub invoked: Vec<u32>,
    pub values: HashMap<u32, String>,
    pub alerts: VecDeque<Alert>,
    /// `(hwnd, x, y, dx, dy)` for background window-message scrolls.
    pub scrolls: Vec<(u64, i32, i32, i32, i32)>,
    pub ax_enumerations: u32,
    /// If set, the next `drive` call fails with this error code.
    pub next_drive_error: Option<ErrorCode>,
    /// If set, the next `capture` call fails with this error code.
    pub next_capture_error: Option<ErrorCode>,
    /// PIDs simulated as exited (removed from window/process queries).
    pub dead_pids: Vec<u32>,
    /// Lines returned by the simulated local OCR engine (screen coordinates).
    pub ocr_lines: Vec<OcrLine>,
    /// Recorded Workspace Guard placement requests `(target_hwnd, placement)`.
    pub placements: Vec<(u64, WindowPlacement)>,
    /// Recorded foreground restorations.
    pub restored_foregrounds: Vec<u64>,
    /// HWNDs simulated as currently maximized.
    pub maximized_hwnds: Vec<u64>,
    /// When set, `invoke_element` / `focus_element` simulates stealing foreground to this `(hwnd, pid)`.
    pub steal_foreground_on_ax: Option<(u64, u32)>,
}

pub struct FakeBackend {
    shared: Arc<Mutex<FakeState>>,
    windows: Vec<WindowInfo>,
    elements: Vec<FakeElement>,
    ax_refs: HashMap<u32, FakeElement>,
    generation: u32,
    elevated: bool,
}

impl Default for FakeBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeBackend {
    pub fn new() -> Self {
        let windows = vec![
            WindowInfo {
                pid: 4242,
                hwnd: 0x1001,
                title: "AutoGUI Fixture".into(),
                executable: "C:\\Apps\\FixtureApp.exe".into(),
                start_time_ns: 1_700_000_000_000_000_000,
                rect: Rect::new(100, 100, 800, 600),
                minimized: false,
                cloaked: false,
                can_background: true,
            },
            WindowInfo {
                pid: 5150,
                hwnd: 0x1002,
                title: "Untitled - Notepad".into(),
                executable: "C:\\Windows\\System32\\notepad.exe".into(),
                start_time_ns: 1_700_000_000_000_000_500,
                rect: Rect::new(950, 100, 600, 400),
                minimized: false,
                cloaked: false,
                can_background: true,
            },
            WindowInfo {
                pid: 6262,
                hwnd: 0x1003,
                title: "Terminal".into(),
                executable: "C:\\Program Files\\WindowsApps\\Microsoft.WindowsTerminal\\WindowsTerminal.exe".into(),
                start_time_ns: 1_700_000_000_000_000_900,
                rect: Rect::new(300, 750, 700, 250),
                minimized: false,
                cloaked: false,
                can_background: true,
            },
        ];
        let elements = vec![
            FakeElement::new("Edit", "Full name", Rect::new(150, 160, 240, 28), vec![Pattern::Value, Pattern::Focus]),
            FakeElement::new("Edit", "Password", Rect::new(150, 200, 240, 28), vec![Pattern::Value, Pattern::Focus])
                .password(),
            FakeElement::new("Button", "Save", Rect::new(150, 240, 90, 30), vec![Pattern::Invoke]),
            FakeElement::new("Button", "Send message", Rect::new(250, 240, 130, 30), vec![Pattern::Invoke]),
            FakeElement::new("Button", "Delete file", Rect::new(390, 240, 110, 30), vec![Pattern::Invoke]),
            FakeElement::new("Button", "No visual effect", Rect::new(150, 290, 140, 30), vec![Pattern::Invoke])
                .no_visual_effect(),
            FakeElement::new("Edit", "Disabled field", Rect::new(150, 330, 240, 28), vec![Pattern::Value]).disabled(),
        ];
        Self {
            shared: Arc::new(Mutex::new(FakeState {
                cursor: (1500, 900),
                foreground: Some((0x1002, 5150)),
                ..Default::default()
            })),
            windows,
            elements,
            ax_refs: HashMap::new(),
            generation: 0,
            elevated: false,
        }
    }

    /// Shared handle for tests to inspect simulated state.
    pub fn shared(&self) -> Arc<Mutex<FakeState>> {
        self.shared.clone()
    }

    pub fn with_windows(mut self, windows: Vec<WindowInfo>) -> Self {
        self.windows = windows;
        self
    }

    pub fn with_elements(mut self, elements: Vec<FakeElement>) -> Self {
        self.elements = elements;
        self
    }

    pub fn elevated(mut self, yes: bool) -> Self {
        self.elevated = yes;
        self
    }

    fn ax_index(&self, ref_id: u32) -> Result<FakeElement, BackendError> {
        let el = self
            .ax_refs
            .get(&ref_id)
            .cloned()
            .ok_or_else(|| BackendError::new(ErrorCode::StaleTarget, format!("element #{ref_id} is stale")))?;
        if el.is_password {
            return Err(BackendError::new(ErrorCode::PasswordFieldBlocked, format!("element #{ref_id} is a password field")));
        }
        if !el.enabled {
            return Err(BackendError::new(ErrorCode::ElementDisabled, format!("element #{ref_id} is disabled")));
        }
        Ok(el)
    }
}

impl OsBackend for FakeBackend {
    fn platform(&self) -> Platform {
        Platform::Windows
    }

    fn is_elevated(&self) -> bool {
        self.elevated
    }

    fn list_windows(&mut self, include_minimized: bool) -> Result<Vec<WindowInfo>, BackendError> {
        let dead = self.shared.lock().unwrap().dead_pids.clone();
        Ok(self
            .windows
            .iter()
            .filter(|w| (include_minimized || !w.minimized) && !dead.contains(&w.pid))
            .cloned()
            .collect())
    }

    fn process_identity(&mut self, pid: u32) -> Result<Option<ProcessIdentity>, BackendError> {
        if self.shared.lock().unwrap().dead_pids.contains(&pid) {
            return Ok(None);
        }
        Ok(self.windows.iter().find(|w| w.pid == pid).map(WindowInfo::identity))
    }

    fn cursor_position(&mut self) -> Result<(i32, i32), BackendError> {
        Ok(self.shared.lock().unwrap().cursor)
    }

    fn foreground_window(&mut self) -> Result<Option<(u64, u32)>, BackendError> {
        Ok(self.shared.lock().unwrap().foreground)
    }

    fn window_at_point(&mut self, x: i32, y: i32) -> Result<Option<(u64, u32)>, BackendError> {
        Ok(self.windows.iter().rev().find(|w| w.rect.contains(x, y)).map(|w| (w.hwnd, w.pid)))
    }

    fn enumerate_ax(&mut self, _target: &BoundTarget, limit: usize) -> Result<Vec<AxNode>, BackendError> {
        self.generation += 1;
        self.ax_refs.clear();
        let mut out = Vec::new();
        for (i, spec) in self.elements.iter().enumerate() {
            let ref_id = (i + 1) as u32;
            let element = AxElement {
                ref_id,
                role: spec.role.clone(),
                name: Some(spec.name.clone()),
                rect: spec.rect,
                enabled: spec.enabled,
                patterns: spec.patterns.clone(),
            };
            self.ax_refs.insert(ref_id, spec.clone());
            if out.len() < limit {
                out.push(AxNode { element, is_password: spec.is_password });
            }
        }
        let mut st = self.shared.lock().unwrap();
        st.ax_enumerations += 1;
        Ok(out)
    }

    fn invoke_element(&mut self, ref_id: u32) -> Result<Via, BackendError> {
        let el = self.ax_index(ref_id)?;
        let mut st = self.shared.lock().unwrap();
        st.invoked.push(ref_id);
        if let Some(fg) = st.steal_foreground_on_ax {
            st.foreground = Some(fg);
        }
        if el.visual_effect {
            st.frame_serial = st.frame_serial.wrapping_add(1);
        }
        let via = if el.patterns.contains(&Pattern::Toggle) && !el.patterns.contains(&Pattern::Invoke) {
            Via::AxToggle
        } else {
            Via::AxInvoke
        };
        Ok(via)
    }

    fn set_element_value(&mut self, ref_id: u32, text: &str) -> Result<Via, BackendError> {
        let el = self.ax_index(ref_id)?;
        if !el.patterns.contains(&Pattern::Value) {
            return Err(BackendError::new(ErrorCode::BadCommand, format!("element #{ref_id} has no value pattern")));
        }
        let mut st = self.shared.lock().unwrap();
        st.values.insert(ref_id, text.to_string());
        if el.visual_effect {
            st.frame_serial = st.frame_serial.wrapping_add(1);
        }
        Ok(Via::AxValue)
    }

    fn focus_element(&mut self, ref_id: u32) -> Result<Via, BackendError> {
        let _ = self.ax_index(ref_id)?;
        let mut st = self.shared.lock().unwrap();
        if let Some(fg) = st.steal_foreground_on_ax {
            st.foreground = Some(fg);
        }
        Ok(Via::AxFocus)
    }

    fn clear_ax(&mut self) {
        self.ax_refs.clear();
    }

    fn post_window_scroll(
        &mut self,
        target: &BoundTarget,
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    ) -> Result<Via, BackendError> {
        let mut st = self.shared.lock().unwrap();
        st.scrolls.push((target.hwnd, x, y, dx, dy));
        st.frame_serial = st.frame_serial.wrapping_add(1);
        Ok(Via::WindowMsg)
    }

    fn drive(&mut self, action: &DriveAction) -> Result<(), BackendError> {
        let mut st = self.shared.lock().unwrap();
        if let Some(code) = st.next_drive_error.take() {
            return Err(BackendError::new(code, "injected drive failure"));
        }
        st.drive_log.push(action.clone());
        match action {
            DriveAction::Move { x, y } => st.cursor = (*x, *y),
            DriveAction::Click { x, y, .. } => st.cursor = (*x, *y),
            DriveAction::Drag { x2, y2, .. } => st.cursor = (*x2, *y2),
            DriveAction::MouseDown { x, y, button } => {
                if let (Some(x), Some(y)) = (x, y) {
                    st.cursor = (*x, *y);
                }
                st.held.key_down(&format!("mouse:{}", button.as_str()));
            }
            DriveAction::MouseUp { button } => {
                st.held.key_up(&format!("mouse:{}", button.as_str()));
            }
            DriveAction::Stroke { points, .. } => {
                if let Some(&(x, y)) = points.last() {
                    st.cursor = (x, y);
                }
            }
            DriveAction::Scroll { x, y, .. } => st.cursor = (*x, *y),
            DriveAction::KeyDown { combo } => {
                for label in combo_labels(combo) {
                    st.held.key_down(&label);
                }
            }
            DriveAction::KeyUp { combo } => {
                for label in combo_labels(combo) {
                    st.held.key_up(&label);
                }
            }
            DriveAction::PressCombo { .. } | DriveAction::TypeText { .. } => {}
        }
        Ok(())
    }

    fn capture(&mut self, target: &CaptureTarget, _max_width: u32) -> Result<CapturedFrame, BackendError> {
        let mut st = self.shared.lock().unwrap();
        if let Some(code) = st.next_capture_error.take() {
            return Err(BackendError::new(code, "injected capture failure"));
        }
        let (width, height, origin_x, origin_y, masked) = match (&target.scope, &target.bound) {
            (CaptureScope::Private, Some(b)) => (b.rect.width.max(1) as u32, b.rect.height.max(1) as u32, b.rect.x, b.rect.y, true),
            (CaptureScope::Private, None) => {
                return Err(BackendError::new(ErrorCode::NoTargetApp, "private capture requires a bound target"))
            }
            (CaptureScope::Screen, _) => (1920, 1080, 0, 0, false),
        };
        let jpeg = format!("FAKEJPEG serial={} size={}x{}", st.frame_serial, width, height).into_bytes();
        Ok(CapturedFrame { width, height, dpi_scale: 1.0, origin_x, origin_y, jpeg, password_masked: masked })
    }

    fn capture_roi(&mut self, _target: &CaptureTarget, rect: Rect) -> Result<RoiImage, BackendError> {
        if rect.is_empty() {
            return Err(BackendError::backend("ROI rect is empty"));
        }
        let st = self.shared.lock().unwrap();
        // Alternating brightness per visual change so any effect flips the ROI.
        let value: u8 = if st.frame_serial.is_multiple_of(2) { 40 } else { 200 };
        let width = rect.width as u32;
        let height = rect.height as u32;
        let pixels = vec![value; (width * height * 4) as usize];
        Ok(RoiImage { width, height, pixels })
    }

    fn capture_preview(&mut self, _target: &CaptureTarget, rect: Rect) -> Result<Vec<u8>, BackendError> {
        if rect.is_empty() {
            return Err(BackendError::backend("preview rect is empty"));
        }
        let st = self.shared.lock().unwrap();
        Ok(format!("FAKEJPEGPREVIEW serial={} rect={}x{}", st.frame_serial, rect.width, rect.height).into_bytes())
    }

    fn recognize_text(&mut self, _target: &CaptureTarget) -> Result<Vec<OcrLine>, BackendError> {
        Ok(self.shared.lock().unwrap().ocr_lines.clone())
    }

    fn probe_element(&mut self, _target: &BoundTarget, role: Option<&str>, name_contains: &str) -> Result<bool, BackendError> {
        let needle = name_contains.trim().to_lowercase();
        let role_filter = role.map(|r| r.trim().to_lowercase()).filter(|r| !r.is_empty());
        if needle.is_empty() && role_filter.is_none() {
            return Ok(false);
        }
        Ok(self.elements.iter().any(|e| {
            if let Some(rf) = &role_filter {
                if e.role.to_lowercase() != *rf {
                    return false;
                }
            }
            needle.is_empty() || e.name.to_lowercase().contains(&needle)
        }))
    }

    fn drain_alerts(&mut self) -> Vec<Alert> {
        let mut st = self.shared.lock().unwrap();
        st.alerts.drain(..).collect()
    }

    fn release_all(&mut self) -> Vec<String> {
        self.shared.lock().unwrap().held.release_all()
    }

    fn apply_window_placement(
        &mut self,
        target_hwnd: u64,
        placement: WindowPlacement,
    ) -> Result<Option<Rect>, BackendError> {
        let mut st = self.shared.lock().unwrap();
        st.placements.push((target_hwnd, placement));
        st.maximized_hwnds.retain(|&h| h != target_hwnd);
        drop(st);
        if let Some(w) = self.windows.iter_mut().find(|w| w.hwnd == target_hwnd) {
            w.minimized = false;
            w.can_background = true;
            if let WindowPlacement::SplitRight { .. } = placement {
                w.rect = Rect::new(960, 0, 960, 1040);
            }
            return Ok(Some(w.rect));
        }
        Ok(None)
    }

    fn restore_foreground(&mut self, hwnd: u64) -> Result<(), BackendError> {
        let pid = self.windows.iter().find(|w| w.hwnd == hwnd).map(|w| w.pid).unwrap_or(0);
        let mut st = self.shared.lock().unwrap();
        st.restored_foregrounds.push(hwnd);
        st.foreground = Some((hwnd, pid));
        Ok(())
    }

    fn window_rect(&mut self, hwnd: u64) -> Result<Option<Rect>, BackendError> {
        Ok(self.windows.iter().find(|w| w.hwnd == hwnd).map(|w| w.rect))
    }

    fn is_window_maximized(&mut self, hwnd: u64) -> Result<bool, BackendError> {
        Ok(self.shared.lock().unwrap().maximized_hwnds.contains(&hwnd))
    }
}
