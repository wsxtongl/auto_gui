//! AutoGUI Companion (Tauri v2): tray + status bar, independent approval preview popup
//! (timeout or focus loss = cancel) and a transparent click-through overlay for
//! `gui_annotate` drawings and numbered control badges.
//!
//! The companion embeds the same `autogui-core` session used by the CLI. External agents
//! connect over loopback MCP HTTP (`POST /mcp`, Bearer token) when `AUTOGUI_MCP_TOKEN` is set.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use autogui_brain::{probe_fast_brain, FastBrainProbe};
use autogui_core::overlay::DEFAULT_NUMBERED_TTL_MS;
use autogui_core::{
    base64_encode, ActivityEntry, ApprovalHub, ClockRecorder, NumberBadge, OsBackend, OverlayItem, PendingConfirm,
    Session, SessionConfig, VlmConfig,
};
use autogui_mcp::{
    bind_http_listener, default_companion_file, generate_bearer_token, remove_companion_info_if_owner,
    serve_http_listener, write_companion_info, CompanionEndpoint, Server,
};
use autogui_protocol::{
    now_ms, AppRule, ApprovalPolicy, CaptureScope, Decision, FastBrainConfig, Mode, PointerTolerance, RuleMatcher,
    SessionBind, SessionState, StopSource, WorkspaceGuard,
};
use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

struct ActiveApproval {
    confirm_id: String,
    /// Set once the popup has rendered the request and been shown + focused.
    shown: bool,
    /// Optional safe one-click rule remembered only if the user explicitly clicks "Remember".
    suggested_rule: Option<AppRule>,
}

/// Persistent local-human settings saved to `%LOCALAPPDATA%\AutoGUI\settings.json`.
/// Drive consent is intentionally NOT persisted here (always requires explicit opt-in per run).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct CompanionSettings {
    /// UI language: `"zh"` (default, Simplified Chinese) or `"en"`.
    pub language: String,
    pub approval_policy: ApprovalPolicy,
    pub workspace_guard: WorkspaceGuard,
    pub approval_timeout_ms: u32,
    pub pointer_tolerance: PointerTolerance,
    pub fast_brain: FastBrainConfig,
}

impl Default for CompanionSettings {
    fn default() -> Self {
        Self {
            language: "zh".into(),
            approval_policy: ApprovalPolicy::strict(),
            workspace_guard: WorkspaceGuard::Behind,
            approval_timeout_ms: 20_000,
            pointer_tolerance: PointerTolerance::Standard,
            fast_brain: FastBrainConfig::default(),
        }
    }
}

fn normalize_lang(raw: &str) -> String {
    if raw.trim().eq_ignore_ascii_case("en") {
        "en".into()
    } else {
        "zh".into()
    }
}

impl CompanionSettings {
    fn normalized(mut self) -> Self {
        self.language = normalize_lang(&self.language);
        self.approval_policy = self.approval_policy.normalized();
        self.approval_timeout_ms = self.approval_timeout_ms.clamp(3_000, 60_000);
        self.fast_brain = self.fast_brain.normalized();
        self
    }

    fn is_en(&self) -> bool {
        self.language == "en"
    }
}

fn default_settings_file() -> PathBuf {
    std::env::var("AUTOGUI_SETTINGS_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("settings.json"))
}

fn load_settings(path: &std::path::Path) -> CompanionSettings {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<CompanionSettings>(&raw)
            .map(CompanionSettings::normalized)
            .unwrap_or_default(),
        Err(_) => CompanionSettings::default(),
    }
}

fn save_settings(path: &std::path::Path, settings: &CompanionSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create settings dir: {e}"))?;
        }
    }
    let json = serde_json::to_string_pretty(settings).map_err(|e| format!("serialize settings: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    std::fs::write(path, json).map_err(|e| format!("write settings: {e}"))
}

#[derive(Serialize)]
struct SettingsView {
    settings: CompanionSettings,
    settings_file: String,
}

struct TrayItems {
    show: MenuItem<tauri::Wry>,
    numbers: MenuItem<tauri::Wry>,
    drive: MenuItem<tauri::Wry>,
    guard: MenuItem<tauri::Wry>,
    stop: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

struct Inner {
    session: Arc<Mutex<Session>>,
    fast_brain: Arc<Mutex<FastBrainConfig>>,
    hub: Arc<ApprovalHub>,
    active: Option<ActiveApproval>,
    approval_creating: bool,
    approval_ui_ready: bool,
    overlay_creating: bool,
    overlay_closing: bool,
    overlay_ui_ready: bool,
    drive_consent: bool,
    workspace_guard: WorkspaceGuard,
    tray_items: Option<TrayItems>,
    settings: CompanionSettings,
    settings_file: PathBuf,
    mcp_addr: Option<String>,
    companion_file: PathBuf,
    quitting: bool,
    log_path: Option<PathBuf>,
}

struct Companion(Mutex<Inner>);

impl Companion {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// ---------------------------------------------------------------------------
// Companion log (AUTOGUI_COMPANION_LOG): append-only, one line per event.
// ---------------------------------------------------------------------------

fn unix_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn log_inner(inner: &Inner, event: &str, detail: &str) {
    let Some(path) = &inner.log_path else { return };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let clean: String = detail.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).take(400).collect();
        let _ = writeln!(file, "{} {} {}", unix_ms(), event, clean);
    }
}

fn log(state: &Companion, event: &str, detail: &str) {
    let inner = state.lock();
    log_inner(&inner, event, detail);
}

// ---------------------------------------------------------------------------
// Payloads sent to the webviews
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct ApprovalView {
    confirm_id: String,
    cmd_id: String,
    summary: String,
    risk_category: String,
    target_app: Option<String>,
    target_rect: Option<[i32; 4]>,
    expires_in_ms: u64,
    preview_data_url: Option<String>,
    language: String,
    remember_rule_desc: Option<String>,
}

fn describe_rule_for_popup(rule: &AppRule, language: &str) -> String {
    let is_en = language == "en";
    let what = match rule.matcher {
        RuleMatcher::Send => if is_en { "Send/Reply".into() } else { "发送类消息".into() },
        RuleMatcher::ControlName => {
            if is_en {
                format!("Button \"{}\"", rule.keyword)
            } else {
                format!("按钮「{}」", rule.keyword)
            }
        }
        RuleMatcher::AnyClick => if is_en { "Any click".into() } else { "所有点击".into() },
        RuleMatcher::Delete => if is_en { "Delete".into() } else { "删除类".into() },
        RuleMatcher::Payment => if is_en { "Payment".into() } else { "支付类".into() },
        RuleMatcher::Shortcut => if is_en { "Shortcut".into() } else { "高危快捷键".into() },
    };
    if is_en {
        format!("{} · {} → Allow", rule.app, what)
    } else {
        format!("{} · {} → 自动放行", rule.app, what)
    }
}

impl ApprovalView {
    fn from_pending(p: &PendingConfirm, language: &str) -> Self {
        Self {
            confirm_id: p.request.confirm_id.clone(),
            cmd_id: p.request.cmd_id.clone(),
            summary: p.request.summary.clone(),
            risk_category: p.request.risk_category.as_str().to_string(),
            target_app: p.request.target_app.clone(),
            target_rect: p.request.target_rect.map(|r| [r.x, r.y, r.width, r.height]),
            expires_in_ms: p.remaining_ms,
            preview_data_url: p
                .preview_jpeg
                .as_ref()
                .map(|jpeg| format!("data:image/jpeg;base64,{}", base64_encode(jpeg))),
            language: language.to_string(),
            remember_rule_desc: p.suggested_rule.as_ref().map(|r| describe_rule_for_popup(r, language)),
        }
    }
}

#[derive(Serialize)]
struct OverlayView {
    items: Vec<OverlayItem>,
    numbers: Vec<NumberBadge>,
    remaining_ms: u64,
    origin_x: i32,
    origin_y: i32,
}

#[derive(Serialize)]
struct CompanionSnapshot {
    state: SessionState,
    language: String,
    drive_consent: bool,
    workspace_guard: WorkspaceGuard,
    activity: Vec<ActivityEntry>,
    overlay_count: usize,
    numbers: Vec<NumberBadge>,
    numbers_remaining_ms: u64,
    approval_pending: bool,
    mcp: Option<String>,
    log_file: Option<String>,
}

#[derive(Serialize)]
struct ApprovalReply {
    confirm_id: String,
    decision: String,
}

#[derive(Serialize)]
struct StopReply {
    state: SessionState,
    cancelled_approvals: usize,
    released_keys: Vec<String>,
}

fn decision_str(d: Decision) -> &'static str {
    match d {
        Decision::AllowOnce => "allow_once",
        Decision::Cancel => "cancel",
        Decision::Expired => "expired",
        Decision::FocusLost => "focus_lost",
    }
}

/// Run a closure on a short-lived worker thread initialized for COM MTA. Backend/UIA calls
/// happen there so the tao UI thread stays STA.
fn on_mta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let join = std::thread::Builder::new()
        .name("autogui-mta-worker".into())
        .spawn(move || {
            #[cfg(windows)]
            autogui_os_windows::init_thread_com();
            f()
        })
        .map_err(|e| format!("spawn worker thread: {e}"))?;
    join.join().map_err(|_| "worker thread panicked".to_string())
}

// ---------------------------------------------------------------------------
// Commands (UI -> Rust)
// ---------------------------------------------------------------------------

#[tauri::command]
fn companion_state(state: State<'_, Companion>) -> Option<CompanionSnapshot> {
    let (session, mcp, approval_pending, log_file, cached_drive, cached_guard, language) = {
        let inner = state.lock();
        (
            inner.session.clone(),
            inner.mcp_addr.clone(),
            inner.active.is_some(),
            inner.log_path.as_ref().map(|p| p.display().to_string()),
            inner.drive_consent,
            inner.workspace_guard,
            inner.settings.language.clone(),
        )
    };
    // Never block the UI thread on a session that is mid-action (e.g. waiting for approval).
    let s = session.try_lock().ok()?;
    Some(CompanionSnapshot {
        state: s.state(),
        language,
        drive_consent: s.drive_consent() && cached_drive,
        workspace_guard: if s.workspace_guard() == cached_guard { cached_guard } else { s.workspace_guard() },
        activity: s.activity(),
        overlay_count: s.overlay_items().len(),
        numbers: s.active_numbers(),
        numbers_remaining_ms: s.numbers_remaining_ms(),
        approval_pending,
        mcp,
        log_file,
    })
}

/// Local human-only toggle for Drive mode (`SendInput`). Only callable from the `main` panel.
#[tauri::command]
async fn companion_set_drive_consent(
    window: WebviewWindow,
    app: AppHandle,
    enabled: bool,
) -> Result<bool, String> {
    if window.label() != "main" {
        return Err("only the main companion window may change Drive mode consent".into());
    }
    set_drive_consent_now(&app, enabled, "panel")
}

/// Local human-only selector for Workspace Guard (`behind` | `split` | `off`).
#[tauri::command]
async fn companion_set_workspace_guard(
    window: WebviewWindow,
    app: AppHandle,
    guard: String,
) -> Result<WorkspaceGuard, String> {
    if window.label() != "main" {
        return Err("only the main companion window may change Workspace Guard".into());
    }
    let parsed = WorkspaceGuard::parse(&guard)
        .ok_or_else(|| format!("invalid workspace guard '{guard}' (behind|split|off)"))?;
    set_workspace_guard_now(&app, parsed, "panel")
}

/// Read local human settings (approval policy, workspace guard, timeout, takeover tolerance).
#[tauri::command]
fn companion_get_settings(window: WebviewWindow, state: State<'_, Companion>) -> Result<SettingsView, String> {
    if window.label() != "main" {
        return Err("only the main companion window may read settings".into());
    }
    let inner = state.lock();
    Ok(SettingsView {
        settings: inner.settings.clone(),
        settings_file: inner.settings_file.display().to_string(),
    })
}

/// Apply and persist local human settings. Never callable from approval/overlay or MCP clients.
#[tauri::command]
async fn companion_save_settings(
    window: WebviewWindow,
    app: AppHandle,
    settings: CompanionSettings,
) -> Result<SettingsView, String> {
    if window.label() != "main" {
        return Err("only the main companion window may update settings".into());
    }
    apply_settings_now(&app, settings, "panel")
}

/// Reset local human settings to safe defaults and persist.
#[tauri::command]
async fn companion_reset_settings(window: WebviewWindow, app: AppHandle) -> Result<SettingsView, String> {
    if window.label() != "main" {
        return Err("only the main companion window may reset settings".into());
    }
    apply_settings_now(&app, CompanionSettings::default(), "reset")
}

/// Probe the configured fast multimodal brain connectivity without logging secrets.
#[tauri::command]
async fn companion_test_fast_brain(window: WebviewWindow, config: FastBrainConfig) -> Result<FastBrainProbe, String> {
    if window.label() != "main" {
        return Err("only the main companion window may test fast model connectivity".into());
    }
    let clean = config.normalized();
    on_mta(move || probe_fast_brain(&clean))
}

/// Called by the approval page once its JS is running. Returns any pending confirmation so
/// the page can render even if it missed the `approval://show` event.
#[tauri::command]
fn approval_client_ready(window: WebviewWindow, state: State<'_, Companion>) -> Option<ApprovalView> {
    if window.label() != "approval" {
        return None;
    }
    let (hub, active_id, language) = {
        let mut inner = state.lock();
        inner.approval_ui_ready = true;
        inner.approval_creating = false;
        (
            inner.hub.clone(),
            inner.active.as_ref().map(|a| a.confirm_id.clone()),
            inner.settings.language.clone(),
        )
    };
    let id = active_id?;
    let pending = hub.pending_full().into_iter().find(|p| p.request.confirm_id == id)?;
    Some(ApprovalView::from_pending(&pending, &language))
}

/// Called by the approval page after it rendered the request: show + focus the popup.
#[tauri::command]
fn approval_ready(window: WebviewWindow, state: State<'_, Companion>) {
    if window.label() != "approval" {
        return;
    }
    let confirm_id = {
        let mut inner = state.lock();
        match inner.active.as_mut() {
            Some(a) => {
                a.shown = true;
                a.confirm_id.clone()
            }
            None => return,
        }
    };
    let _ = window.set_always_on_top(true);
    let _ = window.show();
    let _ = window.set_focus();
    log(&state, "approval-shown", &format!("confirm_id={confirm_id}"));
}

/// The only way a confirmation is answered. Fail-closed rules:
/// - only the `approval` window may call it;
/// - the confirmation must be the active, shown one;
/// - an `allow_once` only counts while this popup holds keyboard focus; otherwise it is
///   downgraded to `FocusLost` (= cancel).
#[tauri::command]
fn approval_decide(
    window: WebviewWindow,
    state: State<'_, Companion>,
    decision: String,
    remember: Option<bool>,
) -> Result<ApprovalReply, String> {
    if window.label() != "approval" {
        return Err("only the approval window may answer confirmations".into());
    }
    let requested = match decision.as_str() {
        "allow_once" => Decision::AllowOnce,
        "cancel" => Decision::Cancel,
        _ => return Err("decision must be allow_once or cancel".into()),
    };
    let (hub, confirm_id, shown, suggested_rule) = {
        let inner = state.lock();
        match &inner.active {
            Some(a) => (inner.hub.clone(), a.confirm_id.clone(), a.shown, a.suggested_rule.clone()),
            None => return Err("no active confirmation".into()),
        }
    };
    if !shown {
        return Err("confirmation is not active".into());
    }
    let focused = window.is_focused().unwrap_or(false);
    let effective = if requested == Decision::AllowOnce && !focused {
        Decision::FocusLost
    } else {
        requested
    };
    if !hub.reply(&confirm_id, effective) {
        return Err("confirmation already expired or answered".into());
    }
    // If the user explicitly clicked "Always allow in this app" in the focused popup and the
    // action had a safe suggested rule, persist the new AppRule and sync it to Session.
    let remembered = if effective == Decision::AllowOnce && remember == Some(true) {
        if let Some(rule) = suggested_rule {
            let (session, new_policy, new_settings, settings_file) = {
                let mut inner = state.lock();
                inner.settings.approval_policy.app_rules.retain(|r| !r.same_scope(&rule));
                inner.settings.approval_policy.app_rules.insert(0, rule.clone());
                inner.settings = inner.settings.clone().normalized();
                (
                    inner.session.clone(),
                    inner.settings.approval_policy.clone(),
                    inner.settings.clone(),
                    inner.settings_file.clone(),
                )
            };
            let _ = save_settings(&settings_file, &new_settings);
            std::thread::spawn(move || {
                #[cfg(windows)]
                autogui_os_windows::init_thread_com();
                let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
                s.set_approval_policy(new_policy);
            });
            log(
                &state,
                "approval-rule-remembered",
                &format!("app={} matcher={:?} keyword={}", rule.app, rule.matcher, rule.keyword),
            );
            true
        } else {
            false
        }
    } else {
        false
    };
    log(
        &state,
        "approval-decision",
        &format!(
            "confirm_id={confirm_id} requested={} effective={} focused={focused} remembered={remembered}",
            decision_str(requested),
            decision_str(effective)
        ),
    );
    Ok(ApprovalReply { confirm_id, decision: decision_str(effective).to_string() })
}

/// Fallback from the popup's `blur` listener (the native `Focused(false)` event is primary).
#[tauri::command]
fn approval_focus_lost(window: WebviewWindow, app: AppHandle) {
    if window.label() != "approval" {
        return;
    }
    handle_approval_focus_lost(&app);
}

#[tauri::command]
async fn companion_stop(app: AppHandle) -> Result<StopReply, String> {
    let (cancelled_approvals, released_keys, state) = stop_now(&app, "companion")?;
    Ok(StopReply { state, cancelled_approvals, released_keys })
}

#[tauri::command]
async fn numbered_show(app: AppHandle) -> Result<Vec<NumberBadge>, String> {
    let session = app.state::<Companion>().lock().session.clone();
    let badges = on_mta(move || {
        let mut s = session
            .try_lock()
            .map_err(|_| "session is busy (approval pending or action in progress)".to_string())?;
        s.show_numbers(DEFAULT_NUMBERED_TTL_MS).map_err(|e| e.message)
    })??;
    log(&app.state::<Companion>(), "numbers-shown", &format!("count={}", badges.len()));
    Ok(badges)
}

#[tauri::command]
fn numbered_hide(state: State<'_, Companion>) {
    let session = state.lock().session.clone();
    if let Ok(mut s) = session.try_lock() {
        s.hide_numbers();
    }
    drop(session);
}

#[tauri::command]
fn overlay_state(app: AppHandle, state: State<'_, Companion>) -> Option<OverlayView> {
    let session = state.lock().session.clone();
    let (items, numbers, remaining_ms) = {
        let s = session.try_lock().ok()?;
        (s.overlay_items(), s.active_numbers(), s.numbers_remaining_ms())
    };
    let (origin_x, origin_y) = primary_origin(&app);
    Some(OverlayView { items, numbers, remaining_ms, origin_x, origin_y })
}

#[tauri::command]
fn overlay_ready(window: WebviewWindow, state: State<'_, Companion>) {
    if window.label() != "overlay" {
        return;
    }
    {
        let mut inner = state.lock();
        inner.overlay_ui_ready = true;
        inner.overlay_creating = false;
    }
    // Click-through: mouse events pass through the overlay to whatever is underneath.
    let _ = window.set_ignore_cursor_events(true);
    let _ = window.show();
    log(&state, "overlay-shown", "");
}

/// Diagnostics from the local UI pages (never trusted for approvals).
#[tauri::command]
fn ui_log(window: WebviewWindow, state: State<'_, Companion>, event: String, detail: Option<String>) {
    let ev: String = event
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(48)
        .collect();
    if ev.is_empty() {
        return;
    }
    let detail: String = detail
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    log(&state, &format!("ui.{}.{}", window.label(), ev), &detail);
}

// ---------------------------------------------------------------------------
// Approval focus-loss rule (native window event + JS blur fallback)
// ---------------------------------------------------------------------------

fn handle_approval_focus_lost(app: &AppHandle) {
    let state = app.state::<Companion>();
    let (hub, confirm_id) = {
        let inner = state.lock();
        let Some(a) = inner.active.as_ref() else { return };
        if !a.shown {
            return;
        }
        (inner.hub.clone(), a.confirm_id.clone())
    };
    // Focus loss answers the pending confirmation with FocusLost, which the session maps
    // to `approval_canceled` — it can never approve.
    let replied = hub.reply(&confirm_id, Decision::FocusLost);
    log(&state, "approval-focus-lost", &format!("confirm_id={confirm_id} replied={replied}"));
}

// ---------------------------------------------------------------------------
// Window helpers (creation/show/destroy marshalled onto the main thread)
// ---------------------------------------------------------------------------

fn monitor_geometry(app: &AppHandle) -> ((i32, i32), (u32, u32), f64) {
    match app.primary_monitor() {
        Ok(Some(m)) => {
            let p = m.position();
            let s = m.size();
            ((p.x, p.y), (s.width, s.height), m.scale_factor())
        }
        _ => ((0, 0), (1920, 1080), 1.0),
    }
}

fn primary_origin(app: &AppHandle) -> (i32, i32) {
    monitor_geometry(app).0
}

/// Debug-only WebView2 remote debugging hook for the companion E2E test harness.
/// Compiled out of release builds so shipped binaries have no CDP endpoint.
#[cfg(debug_assertions)]
fn debug_browser_args() -> Option<String> {
    std::env::var("AUTOGUI_DEBUG_PORT")
        .ok()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()))
        .map(|p| format!("--remote-debugging-port={p}"))
}

fn ensure_approval_window(app: &AppHandle) {
    let state = app.state::<Companion>();
    {
        let mut inner = state.lock();
        if inner.approval_creating || inner.approval_ui_ready {
            return;
        }
        inner.approval_creating = true;
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let created = if handle.get_webview_window("approval").is_some() {
            Ok(())
        } else {
            #[allow(unused_mut)]
            let mut builder = WebviewWindowBuilder::new(&handle, "approval", WebviewUrl::App("approval.html".into()))
                .title("AutoGUI — 操作确认")
                .inner_size(440.0, 650.0)
                .resizable(false)
                .decorations(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .focused(false)
                .visible(false)
                .center();
            #[cfg(debug_assertions)]
            if let Some(args) = debug_browser_args() {
                builder = builder.additional_browser_args(&args);
            }
            builder.build().map(|_| ()).map_err(|e| e.to_string())
        };
        let state = handle.state::<Companion>();
        let mut inner = state.lock();
        match created {
            Ok(()) => {
                inner.approval_creating = false;
                log_inner(&inner, "approval-window-created", "");
            }
            Err(e) => {
                // Keep approval_creating=true so the coordinator does not retry in a tight loop.
                log_inner(&inner, "approval-window-error", &e);
            }
        }
    });
}

fn destroy_approval_window(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window("approval") {
            let _ = win.destroy();
        }
    });
}

fn ensure_overlay_window(app: &AppHandle) {
    let state = app.state::<Companion>();
    {
        let mut inner = state.lock();
        if inner.overlay_creating || inner.overlay_closing || inner.overlay_ui_ready {
            return;
        }
        inner.overlay_creating = true;
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let result = if handle.get_webview_window("overlay").is_some() {
            Ok(false)
        } else {
            let (origin, size, scale) = monitor_geometry(&handle);
            let logical_w = (size.0 as f64 / scale).max(1.0);
            let logical_h = (size.1 as f64 / scale).max(1.0);
            let logical_x = origin.0 as f64 / scale;
            let logical_y = origin.1 as f64 / scale;
            #[allow(unused_mut)]
            let mut builder = WebviewWindowBuilder::new(&handle, "overlay", WebviewUrl::App("overlay.html".into()))
                .title("AutoGUI Overlay")
                .inner_size(logical_w, logical_h)
                .position(logical_x, logical_y)
                .resizable(false)
                .decorations(false)
                .transparent(true)
                .always_on_top(true)
                .skip_taskbar(true)
                .shadow(false)
                .focused(false)
                .visible(false);
            #[cfg(debug_assertions)]
            if let Some(args) = debug_browser_args() {
                builder = builder.additional_browser_args(&args);
            }
            builder.build().map(|_| true).map_err(|e| e.to_string())
        };
        let state = handle.state::<Companion>();
        let mut inner = state.lock();
        inner.overlay_creating = false;
        match result {
            Ok(true) => log_inner(&inner, "overlay-window-created", ""),
            Ok(false) => {}
            Err(e) => log_inner(&inner, "overlay-window-error", &e),
        }
    });
}

fn destroy_overlay_window(app: &AppHandle) {
    let state = app.state::<Companion>();
    {
        let mut inner = state.lock();
        if inner.overlay_closing {
            return;
        }
        inner.overlay_closing = true;
        inner.overlay_creating = false;
        inner.overlay_ui_ready = false;
        log_inner(&inner, "overlay-closed", "");
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window("overlay") {
            let _ = win.destroy();
        }
        let state = handle.state::<Companion>();
        state.lock().overlay_closing = false;
    });
}

// ---------------------------------------------------------------------------
// Background coordinator: approval popup lifecycle, overlay lifecycle, tray tooltip
// ---------------------------------------------------------------------------

fn spawn_coordinator(app: AppHandle) {
    std::thread::spawn(move || {
        let mut tick: u64 = 0;
        let mut last_status = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(40));
            tick += 1;

            // ---- Approval popup ----
            let state = app.state::<Companion>();
            let (hub, active_id) = {
                let inner = state.lock();
                (inner.hub.clone(), inner.active.as_ref().map(|a| a.confirm_id.clone()))
            };
            let pending = hub.pending_full();
            match active_id {
                Some(id) => {
                    if !pending.iter().any(|p| p.request.confirm_id == id) {
                        // Answered (decision), cancelled (stop), or expired (timeout): tear down.
                        let mut inner = state.lock();
                        if inner.active.as_ref().map(|a| a.confirm_id.as_str()) == Some(id.as_str()) {
                            inner.active = None;
                            inner.approval_ui_ready = false;
                            inner.approval_creating = false;
                            log_inner(&inner, "approval-closed", &format!("confirm_id={id}"));
                            drop(inner);
                            destroy_approval_window(&app);
                        }
                    }
                }
                None => {
                    if let Some(p) = pending.first() {
                        let (view, exists, ui_ready) = {
                            let mut inner = state.lock();
                            let view = ApprovalView::from_pending(p, &inner.settings.language);
                            inner.active = Some(ActiveApproval {
                                confirm_id: view.confirm_id.clone(),
                                shown: false,
                                suggested_rule: p.suggested_rule.clone(),
                            });
                            (
                                view,
                                app.get_webview_window("approval").is_some(),
                                inner.approval_ui_ready,
                            )
                        };
                        log(
                            &state,
                            "approval-pending",
                            &format!(
                                "confirm_id={} risk={} preview={} timeout_ms={}",
                                view.confirm_id,
                                view.risk_category,
                                view.preview_data_url.is_some(),
                                view.expires_in_ms
                            ),
                        );
                        if !exists {
                            ensure_approval_window(&app);
                        }
                        if exists && ui_ready {
                            if let Some(win) = app.get_webview_window("approval") {
                                let _ = win.emit("approval://show", view);
                            }
                        }
                    }
                }
            }

            // ---- Overlay lifecycle ----
            // try_lock: an in-flight act may hold the session mutex while waiting for approval;
            // the coordinator must never block on it (approval coordination is time-critical).
            let session = state.lock().session.clone();
            let has_content = match session.try_lock() {
                Ok(s) => Some(!s.overlay_items().is_empty() || !s.active_numbers().is_empty()),
                Err(_) => None,
            };
            if let Some(has_content) = has_content {
                if has_content {
                    if app.get_webview_window("overlay").is_none() {
                        ensure_overlay_window(&app);
                    }
                } else if app.get_webview_window("overlay").is_some() {
                    destroy_overlay_window(&app);
                }
            }

            // ---- Tray tooltip + status log (throttled) ----
            if tick.is_multiple_of(6) {
                let sig = match session.try_lock() {
                    Ok(s) => {
                        let st = s.state();
                        let target = st
                            .bound_process
                            .as_ref()
                            .map(|b| {
                                let exe = b.executable.rsplit(['\\', '/']).next().unwrap_or(&b.executable);
                                format!("{exe}({})", b.pid)
                            })
                            .unwrap_or_else(|| "none".into());
                        Some(format!(
                            "agent={} mode={} target={} paused={} scope={}",
                            st.active_agent.as_deref().unwrap_or("none"),
                            st.mode.as_str(),
                            target,
                            st.paused,
                            match st.capture_scope {
                                CaptureScope::Private => "private",
                                CaptureScope::Screen => "screen",
                            }
                        ))
                    }
                    Err(_) => None,
                };
                if let Some(sig) = sig {
                    if sig != last_status {
                        last_status = sig.clone();
                        log(&state, "status", &sig);
                        let short: String = sig.chars().take(120).collect();
                        if let Some(tray) = app.tray_by_id("main") {
                            let _ = tray.set_tooltip(Some(format!("AutoGUI · {short}")));
                        }
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Tray menu actions
// ---------------------------------------------------------------------------

fn create_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window("main") {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            return;
        }
        #[allow(unused_mut)]
        let mut main_builder = WebviewWindowBuilder::new(&handle, "main", WebviewUrl::App("index.html".into()))
            .title("AutoGUI Companion")
            .inner_size(440.0, 680.0)
            .resizable(false)
            .center()
            .visible(true);
        #[cfg(debug_assertions)]
        if let Some(args) = debug_browser_args() {
            main_builder = main_builder.additional_browser_args(&args);
        }
        if let Err(e) = main_builder.build() {
            log(&handle.state::<Companion>(), "main-window-error", &e.to_string());
        }
    });
}

fn show_main(app: &AppHandle) {
    create_main_window(app);
}

/// Shared by the STOP button and tray menu: cancel pending approvals first (unblocks an
/// in-flight `act` that holds the session mutex while waiting for a human), then stop the
/// session to release held keys / pause.
fn stop_now(app: &AppHandle, source: &str) -> Result<(usize, Vec<String>, SessionState), String> {
    let state = app.state::<Companion>();
    let (session, hub) = {
        let inner = state.lock();
        (inner.session.clone(), inner.hub.clone())
    };
    let pre_cancelled = hub.cancel_all(Decision::Cancel);
    let worker_session = session.clone();
    let out = on_mta(move || {
        let mut s = worker_session.lock().unwrap_or_else(|e| e.into_inner());
        s.stop(StopSource::TrayButton)
    })?;
    let cancelled = pre_cancelled.max(out.cancelled_approvals);
    log(
        &state,
        "stop",
        &format!("source={source} cancelled={cancelled} released={}", out.released_keys.len()),
    );
    Ok((cancelled, out.released_keys, out.state))
}

fn stop_session(app: &AppHandle, source: &str) {
    if let Err(e) = stop_now(app, source) {
        log(&app.state::<Companion>(), "stop-error", &e);
    }
}

fn tray_show_numbers(app: &AppHandle) {
    let state = app.state::<Companion>();
    let session = state.lock().session.clone();
    let result = match on_mta(move || {
        let mut s = session.try_lock().map_err(|_| "session is busy".to_string())?;
        s.show_numbers(DEFAULT_NUMBERED_TTL_MS).map(|b| b.len()).map_err(|e| e.message)
    }) {
        Ok(Ok(count)) => Ok(count),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e),
    };
    match result {
        Ok(count) => log(&state, "numbers-shown", &format!("count={count} source=tray")),
        Err(e) => log(&state, "numbers-error", &e),
    }
}

fn drive_menu_label(enabled: bool, is_en: bool) -> &'static str {
    match (is_en, enabled) {
        (true, true) => "Allow Drive mode: ON (click to disable)",
        (true, false) => "Allow Drive mode: OFF (click to enable)",
        (false, true) => "允许键鼠接管 (Drive)：开（点击关闭）",
        (false, false) => "允许键鼠接管 (Drive)：关（点击开启）",
    }
}

fn guard_menu_label(guard: WorkspaceGuard, is_en: bool) -> &'static str {
    match (is_en, guard) {
        (true, WorkspaceGuard::Behind) => "Workspace Guard: Behind (click to cycle)",
        (true, WorkspaceGuard::Split) => "Workspace Guard: Split (click to cycle)",
        (true, WorkspaceGuard::Off) => "Workspace Guard: Off (click to cycle)",
        (false, WorkspaceGuard::Behind) => "工作区防遮挡：后台压底（点击切换）",
        (false, WorkspaceGuard::Split) => "工作区防遮挡：左右分屏（点击切换）",
        (false, WorkspaceGuard::Off) => "工作区防遮挡：已关闭（点击切换）",
    }
}

fn refresh_tray_labels(state: &Companion) {
    let inner = state.lock();
    let Some(items) = &inner.tray_items else { return };
    let is_en = inner.settings.is_en();
    let _ = items.show.set_text(if is_en { "Show Companion" } else { "显示伴侣面板" });
    let _ = items.numbers.set_text(if is_en { "Show Numbers (20 s)" } else { "显示控件编号 (20 秒)" });
    let _ = items.drive.set_text(drive_menu_label(inner.drive_consent, is_en));
    let _ = items.guard.set_text(guard_menu_label(inner.workspace_guard, is_en));
    let _ = items.stop.set_text(if is_en { "Stop (release input)" } else { "紧急停止（释放按键）" });
    let _ = items.quit.set_text(if is_en { "Quit" } else { "退出" });
}

fn set_drive_consent_now(app: &AppHandle, enabled: bool, source: &str) -> Result<bool, String> {
    let state = app.state::<Companion>();
    let (session, hub) = {
        let mut inner = state.lock();
        inner.drive_consent = enabled;
        (inner.session.clone(), inner.hub.clone())
    };
    if !enabled {
        // Unblock any pending approval immediately when revoking Drive consent.
        hub.cancel_all(Decision::Cancel);
    }
    let worker_session = session.clone();
    on_mta(move || {
        let mut s = worker_session.lock().unwrap_or_else(|e| e.into_inner());
        s.set_drive_consent(enabled)
    })?;
    refresh_tray_labels(&state);
    log(&state, "drive-consent", &format!("enabled={enabled} source={source}"));
    Ok(enabled)
}

fn tray_toggle_drive(app: &AppHandle) {
    let next = !app.state::<Companion>().lock().drive_consent;
    if let Err(e) = set_drive_consent_now(app, next, "tray") {
        log(&app.state::<Companion>(), "drive-consent-error", &e);
    }
}

fn set_workspace_guard_now(
    app: &AppHandle,
    guard: WorkspaceGuard,
    source: &str,
) -> Result<WorkspaceGuard, String> {
    let state = app.state::<Companion>();
    let (session, settings_snapshot, settings_file) = {
        let mut inner = state.lock();
        inner.workspace_guard = guard;
        inner.settings.workspace_guard = guard;
        (inner.session.clone(), inner.settings.clone(), inner.settings_file.clone())
    };
    let worker_session = session.clone();
    on_mta(move || {
        let mut s = worker_session.lock().unwrap_or_else(|e| e.into_inner());
        s.set_workspace_guard(guard)
    })?;
    let _ = save_settings(&settings_file, &settings_snapshot);
    refresh_tray_labels(&state);
    log(&state, "workspace-guard", &format!("mode={} source={source}", guard.as_str()));
    Ok(guard)
}

fn apply_settings_now(
    app: &AppHandle,
    settings: CompanionSettings,
    source: &str,
) -> Result<SettingsView, String> {
    let clean = settings.normalized();
    let state = app.state::<Companion>();
    let (session, fast_brain_handle, settings_file) = {
        let mut inner = state.lock();
        inner.settings = clean.clone();
        inner.workspace_guard = clean.workspace_guard;
        (inner.session.clone(), inner.fast_brain.clone(), inner.settings_file.clone())
    };
    *fast_brain_handle.lock().unwrap_or_else(|e| e.into_inner()) = clean.fast_brain.clone();
    let applied_settings = clean.clone();
    on_mta(move || {
        let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
        s.set_approval_policy(applied_settings.approval_policy);
        s.set_workspace_guard(applied_settings.workspace_guard);
        s.set_approval_timeout_ms(applied_settings.approval_timeout_ms);
        s.set_pointer_tolerance(applied_settings.pointer_tolerance);
    })?;
    save_settings(&settings_file, &clean)?;
    refresh_tray_labels(&state);
    log(
        &state,
        "settings-saved",
        &format!(
            "source={source} lang={} guard={} click={} send={} del={} pay={} keys={} timeout={}ms",
            clean.language,
            clean.workspace_guard.as_str(),
            clean.approval_policy.confirm_normal_click,
            clean.approval_policy.confirm_send,
            clean.approval_policy.confirm_delete,
            clean.approval_policy.confirm_payment,
            clean.approval_policy.confirm_shortcuts,
            clean.approval_timeout_ms
        ),
    );
    Ok(SettingsView { settings: clean, settings_file: settings_file.display().to_string() })
}

fn tray_cycle_guard(app: &AppHandle) {
    let next = app.state::<Companion>().lock().workspace_guard.cycle();
    if let Err(e) = set_workspace_guard_now(app, next, "tray") {
        log(&app.state::<Companion>(), "workspace-guard-error", &e);
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let (initial_drive, initial_guard, is_en) = {
        let state = app.state::<Companion>();
        let inner = state.lock();
        (inner.drive_consent, inner.workspace_guard, inner.settings.is_en())
    };
    let show = MenuItem::with_id(app, "show", if is_en { "Show Companion" } else { "显示伴侣面板" }, true, None::<&str>)?;
    let numbers = MenuItem::with_id(app, "numbers", if is_en { "Show Numbers (20 s)" } else { "显示控件编号 (20 秒)" }, true, None::<&str>)?;
    let toggle_drive = MenuItem::with_id(app, "toggle_drive", drive_menu_label(initial_drive, is_en), true, None::<&str>)?;
    let cycle_guard = MenuItem::with_id(app, "cycle_guard", guard_menu_label(initial_guard, is_en), true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", if is_en { "Stop (release input)" } else { "紧急停止（释放按键）" }, true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", if is_en { "Quit" } else { "退出" }, true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &numbers, &toggle_drive, &cycle_guard, &stop, &sep, &quit])?;
    {
        let state = app.state::<Companion>();
        let mut inner = state.lock();
        inner.tray_items = Some(TrayItems {
            show,
            numbers,
            drive: toggle_drive,
            guard: cycle_guard,
            stop,
            quit,
        });
    }

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("AutoGUI Companion")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "numbers" => tray_show_numbers(app),
            "toggle_drive" => tray_toggle_drive(app),
            "cycle_guard" => tray_cycle_guard(app),
            "stop" => stop_session(app, "tray"),
            "quit" => {
                stop_session(app, "quit");
                {
                    let state = app.state::<Companion>();
                    state.lock().quitting = true;
                    log(&state, "quit", "");
                }
                app.exit(0);
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Session bootstrap
// ---------------------------------------------------------------------------

fn data_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(dir) => PathBuf::from(dir).join("AutoGUI"),
        None => std::env::temp_dir().join("AutoGUI"),
    }
}

fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref().map(str::trim),
        Some("1") | Some("true") | Some("TRUE") | Some("yes")
    )
}

fn build_session(
    hub: Arc<ApprovalHub>,
    settings: &CompanionSettings,
) -> Result<(Session, Vec<String>), String> {
    let mut notes: Vec<String> = Vec::new();
    let mode = match std::env::var("AUTOGUI_MODE") {
        Ok(v) if !v.trim().is_empty() => Mode::parse(v.trim())
            .ok_or_else(|| format!("invalid AUTOGUI_MODE '{}' (dry-run|background|drive|guide)", v.trim()))?,
        _ => Mode::DryRun,
    };
    let screen = env_flag("AUTOGUI_SCREEN")
        || matches!(std::env::var("AUTOGUI_PRIVATE").ok().as_deref().map(str::trim), Some("0") | Some("false"));
    let scope = if screen { CaptureScope::Screen } else { CaptureScope::Private };
    let allow_drive = env_flag("AUTOGUI_ALLOW_DRIVE");
    let workspace_guard = match std::env::var("AUTOGUI_WORKSPACE_GUARD") {
        Ok(v) if !v.trim().is_empty() => WorkspaceGuard::parse(&v)
            .ok_or_else(|| format!("invalid AUTOGUI_WORKSPACE_GUARD '{}' (behind|split|off)", v.trim()))?,
        _ => settings.workspace_guard,
    };
    let timeout_ms = std::env::var("AUTOGUI_APPROVAL_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(settings.approval_timeout_ms);
    let runs_dir = std::env::var("AUTOGUI_RUNS_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("runs"));
    let cfg = SessionConfig::new()
        .mode(mode)
        .capture_scope(scope)
        .drive_consent(allow_drive)
        .workspace_guard(workspace_guard)
        .approval_policy(settings.approval_policy.clone())
        .pointer_tolerance(settings.pointer_tolerance)
        .approval_hub(Some(hub))
        .approval_timeout_ms(timeout_ms)
        .clock_recorder(ClockRecorder::new(Some(runs_dir)))
        .workflow_path(Some(data_dir().join("workflows.json")))
        .vlm(Some(VlmConfig::from_env()));

    // Build the Windows backend on a dedicated MTA thread that stays alive: tao needs the
    // main thread to remain STA (OleInitialize), while UIA/WinRT live in the process MTA.
    // Keeping one MTA thread parked keeps that COM apartment (and its UIA object) valid.
    #[cfg(windows)]
    let backend: Box<dyn OsBackend> = {
        let max_px = settings.pointer_tolerance.max_px();
        let (tx, rx) = std::sync::mpsc::channel::<Result<autogui_os_windows::WindowsBackend, String>>();
        std::thread::Builder::new()
            .name("autogui-com-owner".into())
            .spawn(move || {
                autogui_os_windows::init_thread_com();
                let built = autogui_os_windows::WindowsBackend::new(max_px).map_err(|e| e.to_string());
                let keep_alive = built.is_ok();
                let _ = tx.send(built);
                if keep_alive {
                    loop {
                        std::thread::park();
                    }
                }
            })
            .map_err(|e| format!("spawn backend init thread: {e}"))?;
        let built = rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| "backend init thread did not respond".to_string())??;
        Box::new(built)
    };
    #[cfg(not(windows))]
    let backend: Box<dyn OsBackend> = return Err("the companion shell requires the Windows backend in M2".into());

    let mut session = Session::new(backend, cfg);
    let target = std::env::var("AUTOGUI_TARGET").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let pid = std::env::var("AUTOGUI_PID").ok().and_then(|s| s.trim().parse::<u32>().ok());
    if target.is_some() || pid.is_some() {
        match session.bind(SessionBind {
            capture_scope: scope,
            target_app: target,
            target_pid: pid,
            mode: Some(mode),
        }) {
            Ok(st) => notes.push(format!(
                "pid={} mode={}",
                st.bound_process.as_ref().map(|b| b.pid).unwrap_or(0),
                st.mode.as_str()
            )),
            Err(e) => notes.push(format!("failed {}: {}", e.code.as_str(), e.message)),
        }
    }
    Ok((session, notes))
}

fn start_mcp_server(
    app: &AppHandle,
    session: Arc<Mutex<Session>>,
    fast_brain: Arc<Mutex<FastBrainConfig>>,
    companion_file: PathBuf,
) -> Option<String> {
    let explicit_token = std::env::var("AUTOGUI_MCP_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| t.len() >= 16);
    let explicit_addr = std::env::var("AUTOGUI_MCP_ADDR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let token = explicit_token.clone().unwrap_or_else(generate_bearer_token);
    let bind_addr = explicit_addr.unwrap_or_else(|| {
        if explicit_token.is_some() {
            "127.0.0.1:8766".into()
        } else {
            "127.0.0.1:0".into()
        }
    });

    let (listener, local_addr) = match bind_http_listener(&bind_addr, &token) {
        Ok(pair) => pair,
        Err(e) => {
            log(&app.state::<Companion>(), "mcp-error", &e);
            return None;
        }
    };
    let addr_str = local_addr.to_string();
    let label = format!("http://{addr_str}/mcp");

    let endpoint = CompanionEndpoint {
        addr: addr_str.clone(),
        token: token.clone(),
        pid: std::process::id(),
        started_ms: now_ms(),
    };
    if let Err(e) = write_companion_info(&companion_file, &endpoint) {
        log(&app.state::<Companion>(), "companion-file-error", &e);
    }

    let mut server = Server::with_fast_brain(session, fast_brain);
    let app_for_thread = app.clone();
    std::thread::spawn(move || {
        #[cfg(windows)]
        autogui_os_windows::init_thread_com();
        {
            let state = app_for_thread.state::<Companion>();
            let inner = state.lock();
            log_inner(&inner, "mcp-start", &format!("addr={addr_str}"));
        }
        if let Err(e) = serve_http_listener(&mut server, listener, &token) {
            let state = app_for_thread.state::<Companion>();
            let inner = state.lock();
            log_inner(&inner, "mcp-error", &e);
        }
    });
    Some(label)
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() {
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            companion_state,
            companion_set_drive_consent,
            companion_set_workspace_guard,
            companion_get_settings,
            companion_save_settings,
            companion_reset_settings,
            companion_test_fast_brain,
            approval_client_ready,
            approval_ready,
            approval_decide,
            approval_focus_lost,
            companion_stop,
            numbered_show,
            numbered_hide,
            overlay_state,
            overlay_ready,
            ui_log
        ])
        .setup(|app| {
            let hub = ApprovalHub::new();
            let settings_file = default_settings_file();
            let mut settings = load_settings(&settings_file);
            if let Ok(lang) = std::env::var("AUTOGUI_LANG") {
                if !lang.trim().is_empty() {
                    settings.language = normalize_lang(&lang);
                }
            }
            let (session, notes) =
                build_session(hub.clone(), &settings).map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
            let initial_drive_consent = session.drive_consent();
            let initial_workspace_guard = session.workspace_guard();
            settings.workspace_guard = initial_workspace_guard;
            settings.approval_timeout_ms = session.approval_timeout_ms();
            let session = Arc::new(Mutex::new(session));
            let log_path = std::env::var("AUTOGUI_COMPANION_LOG")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let companion_file = std::env::var("AUTOGUI_COMPANION_FILE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(default_companion_file);
            let fast_brain = Arc::new(Mutex::new(settings.fast_brain.clone()));
            app.manage(Companion(Mutex::new(Inner {
                session: session.clone(),
                fast_brain: fast_brain.clone(),
                hub: hub.clone(),
                active: None,
                approval_creating: false,
                approval_ui_ready: false,
                overlay_creating: false,
                overlay_closing: false,
                overlay_ui_ready: false,
                drive_consent: initial_drive_consent,
                workspace_guard: initial_workspace_guard,
                tray_items: None,
                settings,
                settings_file,
                mcp_addr: None,
                companion_file: companion_file.clone(),
                quitting: false,
                log_path,
            })));

            {
                let state = app.state::<Companion>();
                log(&state, "start", &format!("version={}", env!("CARGO_PKG_VERSION")));
                for n in &notes {
                    log(&state, "bind", n);
                }
            }
            let mcp = start_mcp_server(app.handle(), session.clone(), fast_brain, companion_file);
            if let Some(addr) = mcp {
                app.state::<Companion>().lock().mcp_addr = Some(addr);
            }
            build_tray(app)?;
            let start_in_tray = env_flag("AUTOGUI_START_IN_TRAY")
                || std::env::args().any(|a| a == "--tray" || a == "--start-in-tray");
            if !start_in_tray {
                #[allow(unused_mut)]
                let mut main_builder = WebviewWindowBuilder::new(app.handle(), "main", WebviewUrl::App("index.html".into()))
                    .title("AutoGUI Companion")
                    .inner_size(440.0, 680.0)
                    .resizable(false)
                    .center()
                    .visible(true);
                #[cfg(debug_assertions)]
                if let Some(args) = debug_browser_args() {
                    main_builder = main_builder.additional_browser_args(&args);
                }
                main_builder.build()?;
            } else {
                log(&app.state::<Companion>(), "start-in-tray", "main WebView deferred for low memory");
            }
            spawn_coordinator(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { .. } => {
                // Closing `main` destroys its WebView2 so idle tray memory stays ~30 MB;
                // RunEvent::ExitRequested keeps the tray process alive until Quit is chosen.
                if window.label() == "main" {
                    log(&window.app_handle().state::<Companion>(), "main-closed-to-tray", "");
                }
            }
            WindowEvent::Focused(false) if window.label() == "approval" => {
                handle_approval_focus_lost(window.app_handle());
            }
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("failed to build AutoGUI companion");

    app.run(|app, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            if !app.state::<Companion>().lock().quitting {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            // Final safety net: remove discovery file, cancel approvals and release held keys.
            let state = app.state::<Companion>();
            let (hub, session, companion_file) = {
                let inner = state.lock();
                (inner.hub.clone(), inner.session.clone(), inner.companion_file.clone())
            };
            remove_companion_info_if_owner(&companion_file, std::process::id());
            hub.cancel_all(Decision::Cancel);
            let _ = session.lock().unwrap_or_else(|e| e.into_inner()).stop(StopSource::TrayButton);
        }
        _ => {}
    });
}
