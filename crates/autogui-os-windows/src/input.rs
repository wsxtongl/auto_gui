//! Drive-mode input injection (`SendInput`) + low-level hooks for kill switch / user takeover.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use autogui_core::{Alert, BackendError, DriveAction};
use autogui_dsl::{Key, KeyCombo, Modifier, MouseButton, NamedKey};
use autogui_protocol::ErrorCode;
use autogui_safety::{combo_labels, HeldState, KillSwitchDetector};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, VkKeyScanW, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, GetSystemMetrics, SetWindowsHookExW, TranslateMessage,
    KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, SYSTEM_METRICS_INDEX, WH_KEYBOARD_LL, WH_MOUSE_LL, HHOOK,
};

/// Our own injected events carry this tag in `dwExtraInfo`; hooks ignore them.
pub const EVENT_TAG: usize = 0x4155_544F_4755_4931; // "AUTOGUI1"

pub const CHAR_THROTTLE: Duration = Duration::from_millis(15);

const FLAG_KILL: u8 = 1;
const FLAG_TAKEOVER: u8 = 2;
const FLAG_HOOK: u8 = 4;

fn alert_bit(alert: Alert) -> u8 {
    match alert {
        Alert::DoubleEsc => FLAG_KILL,
        Alert::UserTakeover => FLAG_TAKEOVER,
        Alert::HookFailed => FLAG_HOOK,
    }
}

struct HookShared {
    tx: Mutex<Sender<Alert>>,
    pending: AtomicU8,
    drive_active: AtomicBool,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    tolerance: AtomicU32,
    kill: Mutex<KillSwitchDetector>,
}

static HOOK_SHARED: OnceLock<Arc<HookShared>> = OnceLock::new();

fn report(shared: &HookShared, alert: Alert) {
    let bit = alert_bit(alert);
    if shared.pending.fetch_or(bit, Ordering::SeqCst) & bit == 0 {
        if let Ok(tx) = shared.tx.lock() {
            let _ = tx.send(alert);
        }
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(shared) = HOOK_SHARED.get() {
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            // LLKHF_INJECTED = 0x10
            let injected = (info.flags.0 & 0x10) != 0 || info.dwExtraInfo == EVENT_TAG;
            let is_down = matches!(wparam.0 as u32, 0x0100 | 0x0104);
            if !injected && is_down {
                if info.vkCode == 0x1B {
                    let triggered = shared
                        .kill
                        .lock()
                        .map(|mut k| k.on_key_down("esc", false, Instant::now()))
                        .unwrap_or(false);
                    if triggered {
                        report(shared, Alert::DoubleEsc);
                    }
                } else if shared.drive_active.load(Ordering::SeqCst) {
                    report(shared, Alert::UserTakeover);
                }
            }
        }
    }
    unsafe { CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(shared) = HOOK_SHARED.get() {
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            // LLMHF_INJECTED = 0x01
            let injected = (info.flags & 0x01) != 0 || info.dwExtraInfo == EVENT_TAG;
            if !injected && shared.drive_active.load(Ordering::SeqCst) {
                let msg = wparam.0 as u32;
                let mut takeover = matches!(msg, 0x0201 | 0x0204 | 0x0207 | 0x020B);
                if msg == 0x0200 {
                    let dx = (info.pt.x - shared.anchor_x.load(Ordering::SeqCst)) as f64;
                    let dy = (info.pt.y - shared.anchor_y.load(Ordering::SeqCst)) as f64;
                    let tol = shared.tolerance.load(Ordering::SeqCst) as f64;
                    if (dx * dx + dy * dy).sqrt() > tol {
                        takeover = true;
                    }
                }
                if takeover {
                    report(shared, Alert::UserTakeover);
                }
            }
        }
    }
    unsafe { CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam) }
}

fn hook_thread(shared: Arc<HookShared>, ready: Sender<Result<(), String>>) {
    let module = unsafe { GetModuleHandleW(None) }.unwrap_or(windows::Win32::Foundation::HMODULE(std::ptr::null_mut()));
    let kb = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) };
    let ms = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
    match (kb, ms) {
        (Ok(_kb_hook), Ok(_ms_hook)) => {
            let _ = ready.send(Ok(()));
            let mut msg = MSG::default();
            let null_hwnd = HWND(std::ptr::null_mut());
            loop {
                let r = unsafe { GetMessageW(&mut msg, null_hwnd, 0, 0) };
                if r.0 <= 0 {
                    break;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            report(&shared, Alert::HookFailed);
        }
        (kb_res, ms_res) => {
            let msg = format!(
                "failed to install low-level hooks: keyboard={:?} mouse={:?}",
                kb_res.err(),
                ms_res.err()
            );
            let _ = ready.send(Err(msg));
            report(&shared, Alert::HookFailed);
        }
    }
}

fn modifier_vk(m: Modifier) -> u16 {
    match m {
        Modifier::Ctrl => 0x11,
        Modifier::Alt => 0x12,
        Modifier::Shift => 0x10,
        Modifier::Win => 0x5B,
    }
}

/// `(virtual_key, is_extended, needs_shift)` for a DSL key on the current keyboard layout.
fn key_to_vk(key: &Key) -> Result<(u16, bool, bool), BackendError> {
    match key {
        Key::Char(c) => {
            let res = unsafe { VkKeyScanW(*c as u16) };
            if res == -1 {
                return Err(BackendError::new(
                    ErrorCode::BadCommand,
                    format!("key '{c}' cannot be typed on the current keyboard layout"),
                ));
            }
            let vk = (res & 0xFF) as u16;
            let shift = ((res >> 8) & 1) != 0;
            Ok((vk, false, shift))
        }
        Key::Named(n) => {
            let (vk, ext) = match n {
                NamedKey::Enter => (0x0D, false),
                NamedKey::Escape => (0x1B, false),
                NamedKey::Tab => (0x09, false),
                NamedKey::Space => (0x20, false),
                NamedKey::Backspace => (0x08, false),
                NamedKey::Delete => (0x2E, true),
                NamedKey::Insert => (0x2D, true),
                NamedKey::Up => (0x26, true),
                NamedKey::Down => (0x28, true),
                NamedKey::Left => (0x25, true),
                NamedKey::Right => (0x27, true),
                NamedKey::Home => (0x24, true),
                NamedKey::End => (0x23, true),
                NamedKey::PageUp => (0x21, true),
                NamedKey::PageDown => (0x22, true),
                NamedKey::F(n) => (0x6F + *n as u16, false), // F1 = 0x70
            };
            Ok((vk, ext, false))
        }
    }
}

fn label_to_vk(label: &str) -> Option<u16> {
    let lower = label.to_ascii_lowercase();
    let vk = match lower.as_str() {
        "ctrl" => 0x11,
        "alt" => 0x12,
        "shift" => 0x10,
        "win" => 0x5B,
        "enter" => 0x0D,
        "esc" => 0x1B,
        "tab" => 0x09,
        "space" => 0x20,
        "backspace" => 0x08,
        "delete" => 0x2E,
        "insert" => 0x2D,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        other => {
            if let Some(rest) = other.strip_prefix('f') {
                if let Ok(n) = rest.parse::<u16>() {
                    if (1..=24).contains(&n) {
                        return Some(0x6F + n);
                    }
                }
            }
            let mut chars = other.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            let res = unsafe { VkKeyScanW(c as u16) };
            if res == -1 {
                return None;
            }
            return Some((res & 0xFF) as u16);
        }
    };
    Some(vk)
}

fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: KEYBD_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: EVENT_TAG,
            },
        },
    }
}

fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: MOUSE_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: EVENT_TAG,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), BackendError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        let err = unsafe { windows::Win32::Foundation::GetLastError() };
        return Err(BackendError::new(
            ErrorCode::BackendError,
            format!(
                "SendInput injected {sent}/{} events (last_error={}, input_size={}, uipi_or_desktop?)",
                inputs.len(),
                err.0,
                std::mem::size_of::<INPUT>()
            ),
        ));
    }
    Ok(())
}

fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SYSTEM_METRICS_INDEX(76)), // SM_XVIRTUALSCREEN
            GetSystemMetrics(SYSTEM_METRICS_INDEX(77)), // SM_YVIRTUALSCREEN
            GetSystemMetrics(SYSTEM_METRICS_INDEX(78)), // SM_CXVIRTUALSCREEN
            GetSystemMetrics(SYSTEM_METRICS_INDEX(79)), // SM_CYVIRTUALSCREEN
        )
    }
}

fn abs_coords(x: i32, y: i32) -> (i32, i32) {
    let (vx, vy, vw, vh) = virtual_screen();
    let w = (vw - 1).max(1) as f64;
    let h = (vh - 1).max(1) as f64;
    let nx = (((x - vx) as f64) * 65535.0 / w).round() as i32;
    let ny = (((y - vy) as f64) * 65535.0 / h).round() as i32;
    (nx.clamp(0, 65535), ny.clamp(0, 65535))
}

fn key_flags(extended: bool, up: bool) -> u32 {
    let mut f = 0u32;
    if extended {
        f |= KEYEVENTF_EXTENDEDKEY.0;
    }
    if up {
        f |= KEYEVENTF_KEYUP.0;
    }
    f
}

pub struct InputEngine {
    shared: Arc<HookShared>,
    rx: Receiver<Alert>,
    held: HeldState,
}

impl InputEngine {
    pub fn new(tolerance_px: f64) -> Result<Self, BackendError> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(HookShared {
            tx: Mutex::new(tx),
            pending: AtomicU8::new(0),
            drive_active: AtomicBool::new(false),
            anchor_x: AtomicI32::new(0),
            anchor_y: AtomicI32::new(0),
            tolerance: AtomicU32::new(tolerance_px.round().max(1.0) as u32),
            kill: Mutex::new(KillSwitchDetector::default()),
        });
        HOOK_SHARED
            .set(shared.clone())
            .map_err(|_| BackendError::new(ErrorCode::HookFailed, "input hooks already installed"))?;
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("autogui-hooks".into())
            .spawn(move || hook_thread(thread_shared, ready_tx))
            .map_err(|e| BackendError::new(ErrorCode::HookFailed, format!("spawn hook thread: {e}")))?;
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self { shared, rx, held: HeldState::new() }),
            Ok(Err(msg)) => Err(BackendError::new(ErrorCode::HookFailed, msg)),
            Err(_) => Err(BackendError::new(ErrorCode::HookFailed, "input hook thread did not become ready")),
        }
    }

    pub fn set_tolerance(&self, tolerance_px: f64) {
        self.shared.tolerance.store(tolerance_px.round().max(1.0) as u32, Ordering::SeqCst);
    }

    pub fn drive(&mut self, action: &DriveAction) -> Result<(), BackendError> {
        self.check_abort()?;
        if let Ok((cx, cy)) = self.cursor() {
            self.shared.anchor_x.store(cx, Ordering::SeqCst);
            self.shared.anchor_y.store(cy, Ordering::SeqCst);
        }
        self.shared.drive_active.store(true, Ordering::SeqCst);
        let result = self.perform(action);
        self.shared.drive_active.store(false, Ordering::SeqCst);
        if result.is_err() {
            let _ = self.release_all();
        }
        result
    }

    fn cursor(&self) -> Result<(i32, i32), BackendError> {
        crate::winlist::cursor_position()
    }

    fn check_abort(&self) -> Result<(), BackendError> {
        let p = self.shared.pending.load(Ordering::SeqCst);
        if p & FLAG_KILL != 0 {
            return Err(BackendError::new(ErrorCode::KillSwitch, "double-Esc kill switch active"));
        }
        if p & FLAG_HOOK != 0 {
            return Err(BackendError::new(ErrorCode::HookFailed, "input hook failed"));
        }
        if p & FLAG_TAKEOVER != 0 {
            return Err(BackendError::new(ErrorCode::UserTakeover, "real user input detected during drive input"));
        }
        Ok(())
    }

    fn perform(&mut self, action: &DriveAction) -> Result<(), BackendError> {
        match action {
            DriveAction::PressCombo { combo } => self.press_combo(combo),
            DriveAction::KeyDown { combo } => {
                for label in combo_labels(combo) {
                    let vk = label_to_vk(&label)
                        .ok_or_else(|| BackendError::new(ErrorCode::BadCommand, format!("unknown key '{label}'")))?;
                    let ext = matches!(label.as_str(), "delete" | "insert" | "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown");
                    self.check_abort()?;
                    send_inputs(&[key_input(vk, scan_for(vk), key_flags(ext, false))])?;
                    self.held.key_down(&label);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            }
            DriveAction::KeyUp { combo } => {
                let mut labels = combo_labels(combo);
                labels.reverse();
                for label in labels {
                    if let Some(vk) = label_to_vk(&label) {
                        let ext = matches!(label.as_str(), "delete" | "insert" | "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown");
                        send_inputs(&[key_input(vk, scan_for(vk), key_flags(ext, true))])?;
                    }
                    self.held.key_up(&label);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            }
            DriveAction::TypeText { text, replace } => self.type_text(text, *replace),
            DriveAction::Click { x, y, button } => {
                self.check_abort()?;
                self.move_to(*x, *y)?;
                std::thread::sleep(Duration::from_millis(12));
                self.check_abort()?;
                let (down, up) = match button {
                    MouseButton::Left => (MOUSEEVENTF_LEFTDOWN.0, MOUSEEVENTF_LEFTUP.0),
                    MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN.0, MOUSEEVENTF_RIGHTUP.0),
                    MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN.0, MOUSEEVENTF_MIDDLEUP.0),
                };
                send_inputs(&[mouse_input(0, 0, 0, down)])?;
                std::thread::sleep(Duration::from_millis(15));
                send_inputs(&[mouse_input(0, 0, 0, up)])?;
                Ok(())
            }
            DriveAction::Move { x, y } => self.move_to(*x, *y),
            DriveAction::Drag { x1, y1, x2, y2, button, steps } => self.drag(*x1, *y1, *x2, *y2, *button, *steps),
            DriveAction::MouseDown { x, y, button } => self.mouse_down(*x, *y, *button),
            DriveAction::MouseUp { button } => self.mouse_up(*button),
            DriveAction::Stroke { points, button } => self.stroke(points, *button),
            DriveAction::Scroll { x, y, dx, dy } => {
                self.check_abort()?;
                self.move_to(*x, *y)?;
                std::thread::sleep(Duration::from_millis(12));
                self.check_abort()?;
                if *dy != 0 {
                    send_inputs(&[mouse_input(0, 0, *dy as u32, MOUSEEVENTF_WHEEL.0)])?;
                }
                if *dx != 0 {
                    send_inputs(&[mouse_input(0, 0, *dx as u32, MOUSEEVENTF_HWHEEL.0)])?;
                }
                Ok(())
            }
        }
    }

    fn move_to(&self, x: i32, y: i32) -> Result<(), BackendError> {
        let (nx, ny) = abs_coords(x, y);
        let flags = MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_ABSOLUTE.0 | MOUSEEVENTF_VIRTUALDESK.0;
        send_inputs(&[mouse_input(nx, ny, 0, flags)])?;
        // Keep the takeover anchor synced with our own injected pointer position so real
        // human movement (> tolerance) triggers immediate takeover without false positives.
        self.shared.anchor_x.store(x, Ordering::SeqCst);
        self.shared.anchor_y.store(y, Ordering::SeqCst);
        Ok(())
    }

    fn mouse_flags(button: MouseButton) -> (u32, u32) {
        match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN.0, MOUSEEVENTF_LEFTUP.0),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN.0, MOUSEEVENTF_RIGHTUP.0),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN.0, MOUSEEVENTF_MIDDLEUP.0),
        }
    }

    fn mouse_down(&mut self, x: Option<i32>, y: Option<i32>, button: MouseButton) -> Result<(), BackendError> {
        self.check_abort()?;
        if let (Some(x), Some(y)) = (x, y) {
            self.move_to(x, y)?;
            std::thread::sleep(Duration::from_millis(10));
            self.check_abort()?;
        }
        let (down, _) = Self::mouse_flags(button);
        send_inputs(&[mouse_input(0, 0, 0, down)])?;
        self.held.key_down(&format!("mouse:{}", button.as_str()));
        Ok(())
    }

    fn mouse_up(&mut self, button: MouseButton) -> Result<(), BackendError> {
        let (_, up) = Self::mouse_flags(button);
        send_inputs(&[mouse_input(0, 0, 0, up)])?;
        self.held.key_up(&format!("mouse:{}", button.as_str()));
        Ok(())
    }

    fn drag(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, button: MouseButton, steps: u16) -> Result<(), BackendError> {
        let steps = steps.clamp(1, 64) as i32;
        self.mouse_down(Some(x1), Some(y1), button)?;
        let res = (|| -> Result<(), BackendError> {
            std::thread::sleep(Duration::from_millis(12));
            for i in 1..=steps {
                self.check_abort()?;
                let t = i as f64 / steps as f64;
                let cx = (x1 as f64 + (x2 - x1) as f64 * t).round() as i32;
                let cy = (y1 as f64 + (y2 - y1) as f64 * t).round() as i32;
                self.move_to(cx, cy)?;
                std::thread::sleep(Duration::from_millis(10));
            }
            self.check_abort()?;
            Ok(())
        })();
        // Always release the mouse button, even if aborted mid-drag.
        let up_res = self.mouse_up(button);
        res.and(up_res)
    }

    fn stroke(&mut self, points: &[(i32, i32)], button: MouseButton) -> Result<(), BackendError> {
        let Some(&(x0, y0)) = points.first() else {
            return Err(BackendError::new(ErrorCode::BadCommand, "stroke requires at least 2 points"));
        };
        self.mouse_down(Some(x0), Some(y0), button)?;
        let res = (|| -> Result<(), BackendError> {
            std::thread::sleep(Duration::from_millis(12));
            for seg in points.windows(2) {
                let (ax, ay) = seg[0];
                let (bx, by) = seg[1];
                let dist = (((bx - ax) as f64).hypot((by - ay) as f64)).round() as i32;
                let sub_steps = (dist / 16).clamp(1, 16);
                for s in 1..=sub_steps {
                    self.check_abort()?;
                    let t = s as f64 / sub_steps as f64;
                    let cx = (ax as f64 + (bx - ax) as f64 * t).round() as i32;
                    let cy = (ay as f64 + (by - ay) as f64 * t).round() as i32;
                    self.move_to(cx, cy)?;
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
            self.check_abort()?;
            Ok(())
        })();
        let up_res = self.mouse_up(button);
        res.and(up_res)
    }

    fn press_combo(&mut self, combo: &KeyCombo) -> Result<(), BackendError> {
        let key = combo
            .key
            .as_ref()
            .ok_or_else(|| BackendError::new(ErrorCode::BadCommand, "press requires a key"))?;
        let (key_vk, key_ext, needs_shift) = key_to_vk(key)?;
        let mut mods: Vec<(Modifier, u16, String)> = combo
            .modifiers
            .iter()
            .map(|m| (*m, modifier_vk(*m), m.as_str().to_string()))
            .collect();
        if needs_shift && !combo.modifiers.contains(&Modifier::Shift) {
            mods.push((Modifier::Shift, 0x10, "shift".to_string()));
        }
        // Modifiers down (ctrl, alt, shift, win order).
        let mut held_here: Vec<String> = Vec::new();
        for (_, vk, label) in &mods {
            self.check_abort()?;
            send_inputs(&[key_input(*vk, scan_for(*vk), 0)])?;
            self.held.key_down(label);
            held_here.push(label.clone());
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut result = Ok(());
        if let Err(e) = self.check_abort() {
            result = Err(e);
        } else {
            let down = key_input(key_vk, scan_for(key_vk), key_flags(key_ext, false));
            let up = key_input(key_vk, scan_for(key_vk), key_flags(key_ext, true));
            if let Err(e) = send_inputs(&[down]) {
                result = Err(e);
            } else {
                std::thread::sleep(Duration::from_millis(10));
                if let Err(e) = send_inputs(&[up]) {
                    result = Err(e);
                }
            }
        }
        // Always release modifiers we pressed.
        for label in held_here.iter().rev() {
            if let Some(vk) = label_to_vk(label) {
                let _ = send_inputs(&[key_input(vk, scan_for(vk), key_flags(false, true))]);
            }
            self.held.key_up(label);
            std::thread::sleep(Duration::from_millis(5));
        }
        result
    }

    fn type_text(&mut self, text: &str, replace: bool) -> Result<(), BackendError> {
        if replace {
            let select_all = KeyCombo { modifiers: vec![Modifier::Ctrl], key: Some(Key::Char('a')) };
            self.press_combo(&select_all)?;
        }
        for c in text.chars() {
            self.check_abort()?;
            match c {
                '\n' => self.press_combo(&KeyCombo { modifiers: vec![], key: Some(Key::Named(NamedKey::Enter)) })?,
                '\t' => self.press_combo(&KeyCombo { modifiers: vec![], key: Some(Key::Named(NamedKey::Tab)) })?,
                other => {
                    let mut units = [0u16; 2];
                    for unit in other.encode_utf16(&mut units) {
                        let down = key_input(0, *unit, KEYEVENTF_UNICODE.0);
                        let up = key_input(0, *unit, KEYEVENTF_UNICODE.0 | KEYEVENTF_KEYUP.0);
                        send_inputs(&[down, up])?;
                    }
                }
            }
            // 15ms per-character throttle (avoids burst drops in Win11 Notepad and friends).
            std::thread::sleep(CHAR_THROTTLE);
        }
        Ok(())
    }

    pub fn drain_alerts(&mut self) -> Vec<Alert> {
        let alerts: Vec<Alert> = self.rx.try_iter().collect();
        let mut bits = 0u8;
        for a in &alerts {
            bits |= alert_bit(*a);
        }
        if bits != 0 {
            self.shared.pending.fetch_and(!bits, Ordering::SeqCst);
        }
        alerts
    }

    pub fn release_all(&mut self) -> Vec<String> {
        let held = self.held.release_all();
        for label in held.iter().rev() {
            if let Some(vk) = label_to_vk(label) {
                let ext = matches!(
                    label.as_str(),
                    "delete" | "insert" | "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown"
                );
                let _ = send_inputs(&[key_input(vk, scan_for(vk), key_flags(ext, true))]);
            }
        }
        for (down, up) in [
            (MOUSEEVENTF_LEFTDOWN.0, MOUSEEVENTF_LEFTUP.0),
            (MOUSEEVENTF_RIGHTDOWN.0, MOUSEEVENTF_RIGHTUP.0),
            (MOUSEEVENTF_MIDDLEDOWN.0, MOUSEEVENTF_MIDDLEUP.0),
        ] {
            let _ = down;
            let _ = send_inputs(&[mouse_input(0, 0, 0, up)]);
        }
        held
    }
}

fn scan_for(vk: u16) -> u16 {
    unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 }
}
