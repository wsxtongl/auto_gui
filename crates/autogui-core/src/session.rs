//! Session state machine: binding, modes, AX cache, safety gate, approvals, ROI verification, clocks.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use autogui_dsl::{parse_line, Command};
use autogui_protocol::{
    now_ms, AppRule, ApprovalPolicy, AxElement, AxElements, CaptureScope, ClockReport, CommandResult, ConfirmRequest,
    Decision, ErrorCode, FrameMeta, Mode, Pattern, PointerTolerance, ProcessIdentity, Rect, RiskCategory, RuleAction,
    RuleMatcher, SessionBind, SessionState, StopSource, Via, WorkspaceGuard,
};
use autogui_safety::{evaluate, GateContext, SafetyVerdict};
use serde::{Deserialize, Serialize};

use crate::approval::ApprovalHub;
use crate::backend::{
    Alert, AxNode, BackendError, BoundTarget, CaptureTarget, DriveAction, OsBackend, RoiImage, WindowInfo,
    WindowPlacement,
};
use crate::clocks::ClockRecorder;
use crate::overlay::{AnnotateOutcome, NumberBadge, OverlayItem, OverlayState, MAX_NUMBERED_BADGES};
use crate::point::{self, PointResult, PointStrategy, VlmConfig};
use crate::roi::{roi_changed, roi_rect_around, ROI_SIZE};
use crate::workflow::{
    parse_assertion, parse_sleep_ms, substitute_params, StepKind, Workflow, WorkflowRunOutcome, WorkflowStep,
    WorkflowStepResult, WorkflowStore, WORKFLOW_WAIT_DEFAULT_MS,
};

pub struct SessionConfig {
    pub mode: Mode,
    pub capture_scope: CaptureScope,
    pub drive_consent: bool,
    pub workspace_guard: WorkspaceGuard,
    pub approval_policy: ApprovalPolicy,
    pub pointer_tolerance: PointerTolerance,
    pub approval_hub: Option<Arc<ApprovalHub>>,
    /// Milestones (ms after dispatch) at which the ROI is re-sampled.
    pub roi_delays_ms: [u64; 2],
    pub roi_size: i32,
    pub max_frame_width: u32,
    /// How long a human has to answer a confirmation before it expires as cancelled.
    pub approval_timeout_ms: u32,
    pub clock_recorder: ClockRecorder,
    pub active_agent: Option<String>,
    /// Persistence path for local workflows (`None` keeps them in memory only).
    pub workflow_path: Option<PathBuf>,
    /// Local VLM pointer lane configuration (`None` disables the VLM stage).
    pub vlm: Option<VlmConfig>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            mode: Mode::DryRun,
            capture_scope: CaptureScope::Private,
            drive_consent: false,
            workspace_guard: WorkspaceGuard::Behind,
            approval_policy: ApprovalPolicy::strict(),
            pointer_tolerance: PointerTolerance::Standard,
            approval_hub: None,
            roi_delays_ms: [150, 450],
            roi_size: ROI_SIZE,
            max_frame_width: 1920,
            approval_timeout_ms: 20_000,
            clock_recorder: ClockRecorder::disabled(),
            active_agent: None,
            workflow_path: None,
            vlm: None,
        }
    }
}

impl SessionConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    pub fn capture_scope(mut self, scope: CaptureScope) -> Self {
        self.capture_scope = scope;
        self
    }

    pub fn drive_consent(mut self, yes: bool) -> Self {
        self.drive_consent = yes;
        self
    }

    pub fn workspace_guard(mut self, guard: WorkspaceGuard) -> Self {
        self.workspace_guard = guard;
        self
    }

    pub fn approval_policy(mut self, policy: ApprovalPolicy) -> Self {
        self.approval_policy = policy.normalized();
        self
    }

    pub fn approval_hub(mut self, hub: Option<Arc<ApprovalHub>>) -> Self {
        self.approval_hub = hub;
        self
    }

    pub fn roi_delays_ms(mut self, delays: [u64; 2]) -> Self {
        self.roi_delays_ms = delays;
        self
    }

    pub fn approval_timeout_ms(mut self, ms: u32) -> Self {
        self.approval_timeout_ms = ms.clamp(50, 60_000);
        self
    }

    pub fn clock_recorder(mut self, recorder: ClockRecorder) -> Self {
        self.clock_recorder = recorder;
        self
    }

    pub fn active_agent(mut self, agent: Option<String>) -> Self {
        self.active_agent = agent;
        self
    }

    pub fn pointer_tolerance(mut self, tolerance: PointerTolerance) -> Self {
        self.pointer_tolerance = tolerance;
        self
    }

    pub fn workflow_path(mut self, path: Option<PathBuf>) -> Self {
        self.workflow_path = path;
        self
    }

    pub fn vlm(mut self, vlm: Option<VlmConfig>) -> Self {
        self.vlm = vlm;
        self
    }
}

/// One line in the companion activity feed (recent actions of connected agents).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityEntry {
    pub at: f64,
    pub kind: String,
    pub text: String,
}

struct NumberedState {
    badges: Vec<NumberBadge>,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
pub struct ObserveFrame {
    pub meta: FrameMeta,
    pub jpeg: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ObserveResult {
    pub state: SessionState,
    pub frame: Option<ObserveFrame>,
    pub ax: Option<AxElements>,
    pub unchanged: bool,
}

#[derive(Debug, Clone)]
pub struct ActLine {
    pub cmd_id: String,
    pub dsl: String,
}

#[derive(Debug, Clone)]
pub struct ActOutcome {
    pub results: Vec<CommandResult>,
    pub clocks: Vec<ClockReport>,
    pub state: SessionState,
}

#[derive(Debug, Clone)]
pub struct StopOutcome {
    pub cancelled_approvals: usize,
    pub released_keys: Vec<String>,
    pub state: SessionState,
}

pub struct Session {
    backend: Box<dyn OsBackend>,
    config: SessionConfig,
    mode: Mode,
    capture_scope: CaptureScope,
    bound: Option<BoundTarget>,
    user_anchor_hwnd: Option<u64>,
    paused: Option<(ErrorCode, String)>,
    generation: u32,
    ax_nodes: HashMap<u32, AxNode>,
    ax_owner: Option<ProcessIdentity>,
    frame_seq: u32,
    last_frame_hash: Option<u64>,
    confirm_seq: u64,
    workflows: WorkflowStore,
    overlay: OverlayState,
    numbers: Option<NumberedState>,
    activity: VecDeque<ActivityEntry>,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn is_unbindable_exe(exe_name: &str) -> bool {
    exe_name.eq_ignore_ascii_case("WindowsTerminal.exe")
}

fn category_label(category: RiskCategory) -> &'static str {
    match category {
        RiskCategory::SendMessage => "sending a message / submitting",
        RiskCategory::Delete => "delete",
        RiskCategory::Payment => "payment / purchase",
        RiskCategory::Credential => "credential",
        RiskCategory::NumberedClick => "element action",
        RiskCategory::Shortcut => "high-risk shortcut",
        RiskCategory::DriveAction => "drive action",
    }
}

struct ExecResult {
    ok: bool,
    via: Via,
    error_code: Option<ErrorCode>,
    message: Option<String>,
    roi_changed: Option<bool>,
    /// Set when the batch must abort after this line.
    abort: Option<ErrorCode>,
}

impl ExecResult {
    fn ok(via: Via) -> Self {
        Self { ok: true, via, error_code: None, message: None, roi_changed: None, abort: None }
    }

    fn failed(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { ok: false, via: Via::Denied, error_code: Some(code), message: Some(message.into()), roi_changed: None, abort: None }
    }

    fn from_backend(err: BackendError) -> Self {
        Self::failed(err.code, err.message)
    }
}

impl Session {
    pub fn new(backend: Box<dyn OsBackend>, config: SessionConfig) -> Self {
        let mode = config.mode;
        let capture_scope = config.capture_scope;
        let workflows = WorkflowStore::load(config.workflow_path.clone());
        Self {
            backend,
            config,
            mode,
            capture_scope,
            bound: None,
            user_anchor_hwnd: None,
            paused: None,
            generation: 0,
            ax_nodes: HashMap::new(),
            ax_owner: None,
            frame_seq: 0,
            last_frame_hash: None,
            confirm_seq: 0,
            workflows,
            overlay: OverlayState::default(),
            numbers: None,
            activity: VecDeque::new(),
        }
    }

    pub(crate) fn push_activity(&mut self, kind: &str, text: impl Into<String>) {
        let mut text: String = text.into();
        if text.chars().count() > 240 {
            text = text.chars().take(239).collect::<String>() + "…";
        }
        self.activity.push_back(ActivityEntry { at: now_ms(), kind: kind.to_string(), text });
        while self.activity.len() > 64 {
            self.activity.pop_front();
        }
    }

    /// Recent agent actions, oldest first (at most 64 entries).
    pub fn activity(&self) -> Vec<ActivityEntry> {
        self.activity.iter().cloned().collect()
    }

    pub fn state(&self) -> SessionState {
        SessionState {
            mode: self.mode,
            capture_scope: self.capture_scope,
            paused: self.paused.is_some(),
            bound_process: if self.capture_scope == CaptureScope::Private {
                self.bound.as_ref().map(|b| b.identity.clone())
            } else {
                None
            },
            pause_reason: self.paused.as_ref().map(|(_, reason)| reason.clone()),
            active_agent: self.config.active_agent.clone(),
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether the local human has explicitly consented to Drive mode (`SendInput`).
    /// Never modifiable by external MCP/LLM clients.
    pub fn drive_consent(&self) -> bool {
        self.config.drive_consent
    }

    /// Active non-intrusive Workspace Guard policy (`behind` | `split` | `off`).
    /// Controlled strictly by the local human (never lowered by external MCP/LLM clients).
    pub fn workspace_guard(&self) -> WorkspaceGuard {
        self.config.workspace_guard
    }

    /// Local human toggle for Workspace Guard (`behind` | `split` | `off`).
    /// When enabled and a private target is bound, immediately applies the requested layout.
    pub fn set_workspace_guard(&mut self, guard: WorkspaceGuard) -> WorkspaceGuard {
        self.config.workspace_guard = guard;
        let effective = self.effective_workspace_guard();
        if effective.is_active() {
            if let Some((bound_hwnd, old_rect)) = self.bound.as_ref().map(|b| (b.hwnd, b.rect)) {
                let anchor = self.record_user_anchor(Some(bound_hwnd));
                if let Some(rect) = self.apply_workspace_guard_mode(bound_hwnd, effective, anchor) {
                    if let Some(b) = self.bound.as_mut() {
                        b.rect = rect;
                    }
                    if rect != old_rect {
                        self.clear_ax_cache();
                    }
                }
            }
        }
        self.push_activity("guard", format!("workspace guard set to {}", guard.as_str()));
        guard
    }

    /// Active local human-configured approval policy. Never modifiable by MCP/LLM clients.
    pub fn approval_policy(&self) -> ApprovalPolicy {
        self.config.approval_policy.clone()
    }

    /// Update the local approval policy (called only from trusted local Companion UI).
    /// Re-applies layout only if the effective per-app Workspace Guard actually changed.
    pub fn set_approval_policy(&mut self, policy: ApprovalPolicy) -> ApprovalPolicy {
        let prev_guard = self.effective_workspace_guard();
        let clean = policy.normalized();
        self.config.approval_policy = clean.clone();
        let next_guard = self.effective_workspace_guard();
        if next_guard != prev_guard && next_guard.is_active() {
            if let Some((bound_hwnd, old_rect)) = self.bound.as_ref().map(|b| (b.hwnd, b.rect)) {
                let anchor = self.record_user_anchor(Some(bound_hwnd));
                if let Some(rect) = self.apply_workspace_guard_mode(bound_hwnd, next_guard, anchor) {
                    if let Some(b) = self.bound.as_mut() {
                        b.rect = rect;
                    }
                    if rect != old_rect {
                        self.clear_ax_cache();
                    }
                }
            }
        }
        self.push_activity(
            "settings",
            format!(
                "approval policy updated (rules={} click={} send={} del={} pay={} keys={})",
                clean.app_rules.len(),
                clean.confirm_normal_click,
                clean.confirm_send,
                clean.confirm_delete,
                clean.confirm_payment,
                clean.confirm_shortcuts
            ),
        );
        clean
    }

    fn effective_workspace_guard_for(&self, app_exe: Option<&str>, window_title: Option<&str>) -> WorkspaceGuard {
        self.config
            .approval_policy
            .workspace_guard_for(app_exe, window_title)
            .unwrap_or(self.config.workspace_guard)
    }

    fn effective_workspace_guard(&self) -> WorkspaceGuard {
        let exe = self.bound.as_ref().map(|b| b.identity.exe_name());
        let title = self.bound.as_ref().and_then(|b| b.identity.window_title.as_deref());
        self.effective_workspace_guard_for(exe, title)
    }

    pub fn approval_timeout_ms(&self) -> u32 {
        self.config.approval_timeout_ms
    }

    pub fn set_approval_timeout_ms(&mut self, ms: u32) -> u32 {
        let clamped = ms.clamp(3_000, 60_000);
        self.config.approval_timeout_ms = clamped;
        clamped
    }

    pub fn set_pointer_tolerance(&mut self, tolerance: PointerTolerance) -> PointerTolerance {
        self.config.pointer_tolerance = tolerance;
        self.backend.set_pointer_tolerance(tolerance.max_px());
        tolerance
    }

    fn record_user_anchor(&mut self, target_hwnd: Option<u64>) -> Option<u64> {
        let own_pid = std::process::id();
        if let Ok(Some((fg_hwnd, fg_pid))) = self.backend.foreground_window() {
            if fg_hwnd != 0 && fg_pid != own_pid && Some(fg_hwnd) != target_hwnd {
                self.user_anchor_hwnd = Some(fg_hwnd);
                return Some(fg_hwnd);
            }
        }
        self.user_anchor_hwnd.filter(|&h| h != 0 && Some(h) != target_hwnd)
    }

    fn apply_workspace_guard_mode(
        &mut self,
        target_hwnd: u64,
        guard: WorkspaceGuard,
        anchor_hwnd: Option<u64>,
    ) -> Option<Rect> {
        let placement = match guard {
            WorkspaceGuard::Off => return None,
            WorkspaceGuard::Behind => WindowPlacement::Behind { anchor_hwnd },
            WorkspaceGuard::Split => WindowPlacement::SplitRight { anchor_hwnd },
        };
        self.backend.apply_window_placement(target_hwnd, placement).ok().flatten()
    }

    /// Local human toggle for Drive mode consent (called only by trusted Companion tray/UI).
    /// Disabling consent while currently in `Mode::Drive` immediately releases all held input
    /// and downgrades the session back to `Background` (if private bound) or `DryRun`.
    pub fn set_drive_consent(&mut self, enabled: bool) -> SessionState {
        self.config.drive_consent = enabled;
        if !enabled && self.mode == Mode::Drive {
            let released = self.backend.release_all();
            self.mode = if self.capture_scope == CaptureScope::Private && self.bound.is_some() {
                Mode::Background
            } else {
                Mode::DryRun
            };
            self.push_activity(
                "drive",
                format!(
                    "drive consent disabled -> mode={} (released {} held)",
                    self.mode.as_str(),
                    released.len()
                ),
            );
        } else {
            self.push_activity(
                "drive",
                if enabled {
                    "drive consent enabled by local human"
                } else {
                    "drive consent disabled by local human"
                },
            );
        }
        self.state()
    }

    /// Record which external agent is connected (set from the MCP `initialize` client info).
    pub fn set_active_agent(&mut self, agent: Option<String>) {
        self.config.active_agent = agent;
    }

    pub fn capture_scope(&self) -> CaptureScope {
        self.capture_scope
    }

    pub fn pointer_tolerance(&self) -> PointerTolerance {
        self.config.pointer_tolerance
    }

    pub fn list_windows(&mut self, include_minimized: bool) -> Result<Vec<WindowInfo>, BackendError> {
        let mut windows = self.backend.list_windows(include_minimized)?;
        for w in &mut windows {
            if w.cloaked || is_unbindable_exe(w.exe_name()) {
                w.can_background = false;
            }
        }
        Ok(windows)
    }

    fn clear_ax_cache(&mut self) {
        self.ax_nodes.clear();
        self.ax_owner = None;
        self.backend.clear_ax();
    }

    /// Switch mode / bind the session to a target app. Clears a previous stop-pause.
    pub fn bind(&mut self, req: SessionBind) -> Result<SessionState, BackendError> {
        let desired_mode = req.mode.unwrap_or(self.mode);
        let scope = req.capture_scope;

        if desired_mode == Mode::Drive && !self.config.drive_consent {
            return Err(BackendError::new(
                ErrorCode::DriveConsentRequired,
                "drive mode requires explicit local consent (start the daemon with --allow-drive)",
            ));
        }
        if desired_mode == Mode::Background && scope != CaptureScope::Private {
            return Err(BackendError::new(
                ErrorCode::BackgroundRequiresPrivate,
                "background mode requires capture_scope=private",
            ));
        }

        let wants_target = scope == CaptureScope::Private || desired_mode == Mode::Background;
        let mut new_bound: Option<BoundTarget> = None;
        let mut applied_guard = false;

        if wants_target {
            let wins = self.backend.list_windows(false)?;
            let selected = match self.select_window(&wins, req.target_app.as_deref(), req.target_pid) {
                Ok(sel) => sel,
                Err(err)
                    if err.code == ErrorCode::NoTargetApp
                        && (req.target_app.is_some() || req.target_pid.is_some()) =>
                {
                    // If the requested window was minimized, silently restore it under Workspace
                    // Guard (un-maximized, no focus theft) so agents never need to spawn a new
                    // fullscreen browser window over the user's workspace.
                    let all_wins = self.backend.list_windows(true)?;
                    match self.select_window(&all_wins, req.target_app.as_deref(), req.target_pid)? {
                        Some(mut win) if win.minimized && !win.cloaked && !is_unbindable_exe(win.exe_name()) => {
                            let guard = self.effective_workspace_guard_for(Some(win.exe_name()), Some(&win.title));
                            if guard.is_active() {
                                let anchor = self.record_user_anchor(Some(win.hwnd));
                                if let Some(rect) = self.apply_workspace_guard_mode(win.hwnd, guard, anchor) {
                                    win.rect = rect;
                                }
                                applied_guard = true;
                                win.minimized = false;
                                win.can_background = true;
                                Some(win)
                            } else {
                                return Err(err);
                            }
                        }
                        other => other,
                    }
                }
                Err(err) => return Err(err),
            };
            match selected {
                Some(win) => {
                    if is_unbindable_exe(win.exe_name()) {
                        return Err(BackendError::new(
                            ErrorCode::WindowNotBindable,
                            "WindowsTerminal.exe cannot be bound in private mode (multi-tab context leakage)",
                        ));
                    }
                    if desired_mode == Mode::Background && !win.can_background {
                        return Err(BackendError::new(
                            ErrorCode::ModeDenied,
                            format!("'{}' cannot be operated in background mode; use screen scope with dry-run/guide", win.exe_name()),
                        ));
                    }
                    let mut identity = self.backend.process_identity(win.pid)?.ok_or_else(|| {
                        BackendError::new(ErrorCode::NoTargetApp, format!("process {} no longer exists", win.pid))
                    })?;
                    identity.window_title = Some(win.title.clone());
                    new_bound = Some(BoundTarget { identity, hwnd: win.hwnd, rect: win.rect });
                }
                None => {
                    // `None` means "keep the existing bound target" (verified alive in select_window).
                    if desired_mode == Mode::Background && self.bound.is_none() {
                        return Err(BackendError::new(
                            ErrorCode::NoTargetApp,
                            "background mode requires a bound target (pass target_app or target_pid)",
                        ));
                    }
                }
            }
        }

        self.mode = desired_mode;
        self.capture_scope = scope;
        self.bound = if scope == CaptureScope::Private { new_bound.or_else(|| self.bound.clone()) } else { None };
        let effective_guard = self.effective_workspace_guard();
        if !applied_guard && effective_guard.is_active() {
            if let Some(bound_hwnd) = self.bound.as_ref().map(|b| b.hwnd) {
                let anchor = self.record_user_anchor(Some(bound_hwnd));
                if let Some(rect) = self.apply_workspace_guard_mode(bound_hwnd, effective_guard, anchor) {
                    if let Some(b) = self.bound.as_mut() {
                        b.rect = rect;
                    }
                }
            }
        }
        self.paused = None;
        self.clear_ax_cache();
        self.last_frame_hash = None;
        let bind_text = match &self.bound {
            Some(b) => format!(
                "bound {} (pid {}) mode={} scope={:?}",
                b.identity.exe_name(),
                b.identity.pid,
                self.mode.as_str(),
                self.capture_scope
            ),
            None => format!("mode={} scope={:?} (unbound)", self.mode.as_str(), self.capture_scope),
        };
        self.push_activity("bind", bind_text);
        Ok(self.state())
    }

    /// Resolve the window targeted by assertions/observations without touching the AX generation.
    fn assertion_target(&mut self) -> Result<BoundTarget, BackendError> {
        match self.capture_scope {
            CaptureScope::Private => {
                self.ensure_bound_alive()?;
                self.bound.clone().ok_or_else(|| BackendError::new(ErrorCode::NoTargetApp, "private scope has no bound target"))
            }
            CaptureScope::Screen => {
                let (hwnd, pid) = self
                    .backend
                    .foreground_window()?
                    .ok_or_else(|| BackendError::new(ErrorCode::NoTargetApp, "no foreground window to inspect"))?;
                let wins = self.backend.list_windows(true)?;
                let win = wins.iter().find(|w| w.hwnd == hwnd).cloned().ok_or_else(|| {
                    BackendError::new(ErrorCode::NoTargetApp, "foreground window is not enumerable")
                })?;
                let mut identity = self.backend.process_identity(pid)?.unwrap_or_else(|| win.identity());
                identity.window_title = Some(win.title.clone());
                Ok(BoundTarget { identity, hwnd: win.hwnd, rect: win.rect })
            }
        }
    }

    fn select_window(
        &mut self,
        wins: &[WindowInfo],
        target_app: Option<&str>,
        target_pid: Option<u32>,
    ) -> Result<Option<WindowInfo>, BackendError> {
        if let Some(pid) = target_pid {
            if let Some(w) = wins.iter().find(|w| w.pid == pid) {
                return Ok(Some(w.clone()));
            }
            return match self.backend.process_identity(pid)? {
                Some(_) => Err(BackendError::new(
                    ErrorCode::NoTargetApp,
                    format!("process {pid} exists but has no visible top-level window"),
                )),
                None => Err(BackendError::new(ErrorCode::NoTargetApp, format!("no running process with pid {pid}"))),
            };
        }

        if let Some(app) = target_app.map(str::trim).filter(|s| !s.is_empty()) {
            let app_lower = app.to_lowercase();
            let app_exe = if app_lower.ends_with(".exe") { app_lower.clone() } else { format!("{app_lower}.exe") };
            let exact: Vec<&WindowInfo> = wins
                .iter()
                .filter(|w| w.exe_name().eq_ignore_ascii_case(&app_exe) || w.executable.eq_ignore_ascii_case(app))
                .collect();
            if let Some(w) = exact.first() {
                return Ok(Some((*w).clone()));
            }
            let by_title: Vec<&WindowInfo> = wins
                .iter()
                .filter(|w| w.title.to_lowercase().contains(&app_lower))
                .collect();
            if let Some(w) = by_title.first() {
                return Ok(Some((*w).clone()));
            }
            let candidates: Vec<String> = wins
                .iter()
                .take(8)
                .map(|w| format!("{} (pid {}, \"{}\")", w.exe_name(), w.pid, w.title))
                .collect();
            return Err(BackendError::new(
                ErrorCode::NoTargetApp,
                format!("no visible window matches '{app}'; candidates: {}", candidates.join("; ")),
            ));
        }

        // No explicit target: keep the current bound if alive, else bind the foreground window.
        if let Some(b) = &self.bound {
            if let Ok(Some(id)) = self.backend.process_identity(b.identity.pid) {
                if id.start_time_ns == b.identity.start_time_ns {
                    return Ok(None);
                }
            }
        }
        if let Some((hwnd, pid)) = self.backend.foreground_window()? {
            if let Some(w) = wins.iter().find(|w| w.hwnd == hwnd || w.pid == pid) {
                return Ok(Some(w.clone()));
            }
        }
        Err(BackendError::new(ErrorCode::NoTargetApp, "no foreground window available to bind"))
    }

    /// Fail-closed check that the bound process instance is still alive.
    fn ensure_bound_alive(&mut self) -> Result<(), BackendError> {
        if self.capture_scope != CaptureScope::Private {
            return Ok(());
        }
        let Some(bound) = self.bound.clone() else {
            return Err(BackendError::new(ErrorCode::NoTargetApp, "private scope has no bound target"));
        };
        let id = self.backend.process_identity(bound.identity.pid)?;
        let alive = matches!(&id, Some(cur) if cur.start_time_ns == bound.identity.start_time_ns);
        if !alive {
            self.bound = None;
            self.clear_ax_cache();
            return Err(BackendError::new(
                ErrorCode::NoTargetApp,
                "bound process exited or its PID was reused; capture stopped (fail-closed)",
            ));
        }
        Ok(())
    }

    fn target_for_capture(&self) -> CaptureTarget {
        CaptureTarget {
            scope: self.capture_scope,
            bound: if self.capture_scope == CaptureScope::Private { self.bound.clone() } else { None },
        }
    }

    fn refresh_ax(&mut self, limit: usize) -> Result<AxElements, BackendError> {
        let target = self.assertion_target()?;
        let nodes = self.backend.enumerate_ax(&target, limit.clamp(1, 256))?;
        self.generation = self.generation.wrapping_add(1);
        self.ax_nodes = nodes.iter().map(|n| (n.element.ref_id, n.clone())).collect();
        self.ax_owner = Some(target.identity.clone());
        let elements: Vec<AxElement> = nodes.into_iter().map(|n| n.element).collect();
        Ok(AxElements { generation: self.generation, owner: Some(target.identity), elements })
    }

    /// Capture the latest frame (change-gated unless `force_fresh`) and/or the AX table.
    pub fn observe(
        &mut self,
        include_image: bool,
        include_ax: bool,
        max_ax: usize,
        force_fresh: bool,
    ) -> Result<ObserveResult, BackendError> {
        self.poll_alert();
        if self.capture_scope == CaptureScope::Private && (include_image || include_ax) {
            self.ensure_bound_alive()?;
            let effective_guard = self.effective_workspace_guard();
            if let Some(bound_hwnd) = self.bound.as_ref().map(|b| b.hwnd) {
                let anchor = self.record_user_anchor(Some(bound_hwnd));
                if effective_guard.is_active()
                    && self.backend.is_window_maximized(bound_hwnd).unwrap_or(false)
                {
                    if let Some(rect) = self.apply_workspace_guard_mode(bound_hwnd, effective_guard, anchor) {
                        if let Some(b) = self.bound.as_mut() {
                            b.rect = rect;
                        }
                    }
                } else if let Ok(Some(rect)) = self.backend.window_rect(bound_hwnd) {
                    if let Some(b) = self.bound.as_mut() {
                        b.rect = rect;
                    }
                }
            }
        }
        let ax = if include_ax { Some(self.refresh_ax(max_ax)?) } else { None };
        let mut frame = None;
        let mut unchanged = false;
        if include_image {
            let target = self.target_for_capture();
            let cap = self.backend.capture(&target, self.config.max_frame_width)?;
            let hash = fnv1a(&cap.jpeg);
            let changed = self.last_frame_hash.map(|h| h != hash).unwrap_or(true);
            unchanged = !changed;
            if force_fresh || changed {
                self.last_frame_hash = Some(hash);
                self.frame_seq = self.frame_seq.wrapping_add(1);
                let meta = FrameMeta {
                    seq: self.frame_seq,
                    width: cap.width,
                    height: cap.height,
                    dpi_scale: cap.dpi_scale,
                    capture_scope: self.capture_scope,
                    changed: Some(changed),
                    password_masked: cap.password_masked,
                    owner: if self.capture_scope == CaptureScope::Private {
                        self.bound.as_ref().map(|b| b.identity.clone())
                    } else {
                        None
                    },
                };
                frame = Some(ObserveFrame { meta, jpeg: cap.jpeg });
            }
        }
        Ok(ObserveResult { state: self.state(), frame, ax, unchanged })
    }

    /// Search the AX tree without transferring a screenshot. Refreshes the generation.
    pub fn ax_query(
        &mut self,
        role: Option<&str>,
        name_contains: Option<&str>,
        max_results: usize,
    ) -> Result<AxElements, BackendError> {
        let max_results = max_results.clamp(1, 64);
        let all = self.refresh_ax(256)?;
        let role_filter = role.map(|r| r.trim().to_lowercase()).filter(|r| !r.is_empty());
        let needle = name_contains.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        let elements: Vec<AxElement> = all
            .elements
            .into_iter()
            .filter(|e| {
                if let Some(rf) = &role_filter {
                    if e.role.to_lowercase() != *rf {
                        return false;
                    }
                }
                if let Some(n) = &needle {
                    let matched = e.name.as_ref().map(|name| name.to_lowercase().contains(n)).unwrap_or(false);
                    if !matched {
                        return false;
                    }
                }
                true
            })
            .take(max_results)
            .collect();
        Ok(AxElements { generation: all.generation, owner: all.owner, elements })
    }

    fn poll_alert(&mut self) -> Option<Alert> {
        let alerts = self.backend.drain_alerts();
        if alerts.is_empty() {
            return None;
        }
        let alert = if alerts.contains(&Alert::DoubleEsc) {
            Alert::DoubleEsc
        } else if alerts.contains(&Alert::HookFailed) {
            Alert::HookFailed
        } else {
            Alert::UserTakeover
        };
        let (code, reason) = alert_pause(alert);
        self.pause(code, reason);
        Some(alert)
    }

    fn pause(&mut self, code: ErrorCode, reason: impl Into<String>) {
        self.paused = Some((code, reason.into()));
        if let Some(hub) = &self.config.approval_hub {
            hub.cancel_all(Decision::Cancel);
        }
        self.backend.release_all();
    }

    /// Immediate stop: cancel approvals, release all held keys/buttons and pause the session
    /// until `bind` is called again.
    pub fn stop(&mut self, source: StopSource) -> StopOutcome {
        let (code, reason) = match source {
            StopSource::UserTakeover => (ErrorCode::UserTakeover, "stopped: user takeover"),
            StopSource::HookFailure => (ErrorCode::HookFailed, "stopped: input hook failure"),
            StopSource::DoubleEsc => (ErrorCode::KillSwitch, "stopped: double-Esc kill switch"),
            StopSource::TrayButton => (ErrorCode::KillSwitch, "stopped: tray stop button"),
            StopSource::McpStop => (ErrorCode::KillSwitch, "stopped: gui_stop"),
        };
        let cancelled = self.config.approval_hub.as_ref().map(|h| h.cancel_all(Decision::Cancel)).unwrap_or(0);
        let released = self.backend.release_all();
        self.paused = Some((code, reason.to_string()));
        self.push_activity("stop", format!("{reason} (released {} held keys)", released.len()));
        StopOutcome { cancelled_approvals: cancelled, released_keys: released, state: self.state() }
    }

    // ---- Overlay annotations ----

    #[allow(clippy::too_many_arguments)]
    pub fn annotate(
        &mut self,
        op: &str,
        draw_id: Option<&str>,
        rect: Option<Rect>,
        text: Option<&str>,
        color: Option<&str>,
        keep: bool,
    ) -> Result<AnnotateOutcome, BackendError> {
        let outcome = self.overlay.apply(op, draw_id, rect, text, color, keep)?;
        let label = outcome
            .item
            .as_ref()
            .map(|i| format!("{} {}", i.op, i.draw_id))
            .unwrap_or_else(|| format!("{op} ({} affected)", outcome.affected));
        self.push_activity("overlay", format!("{label} — {} active", outcome.active_count));
        Ok(outcome)
    }

    pub fn overlay_items(&self) -> Vec<OverlayItem> {
        self.overlay.items()
    }

    // ---- Numbered badges (numbered.show / numbered.hide) ----

    /// Build non-overlapping numbered badges for interactive controls and show them for `ttl_ms`
    /// (clamped to 1..=60000; the companion uses the default 20 s). Password fields are excluded.
    pub fn show_numbers(&mut self, ttl_ms: u64) -> Result<Vec<NumberBadge>, BackendError> {
        let ttl = ttl_ms.clamp(1, 60_000);
        if self.ax_nodes.is_empty() {
            let _ = self.refresh_ax(256)?;
        }
        let mut candidates: Vec<&AxNode> = self
            .ax_nodes
            .values()
            .filter(|n| {
                !n.is_password
                    && n.element.enabled
                    && n.element.rect.width > 2
                    && n.element.rect.height > 2
                    && n.element.patterns.iter().any(|p| {
                        matches!(p, Pattern::Invoke | Pattern::Toggle | Pattern::Select | Pattern::Expand | Pattern::Value)
                    })
            })
            .collect();
        // Reading order: top-to-bottom, left-to-right, stable by ref id.
        candidates.sort_by_key(|n| (n.element.rect.y, n.element.rect.x, n.element.ref_id));
        let mut badges: Vec<NumberBadge> = Vec::new();
        for node in candidates {
            if badges.len() >= MAX_NUMBERED_BADGES {
                break;
            }
            let rect = node.element.rect;
            if badges.iter().any(|b| b.rect.intersects(&rect)) {
                continue;
            }
            badges.push(NumberBadge {
                // The rendered number is the AX ref id, so `press #N` on the badge's number
                // always refers to exactly the control the badge sits on.
                number: node.element.ref_id,
                ref_id: node.element.ref_id,
                rect,
                role: node.element.role.clone(),
                name: node.element.name.clone(),
            });
        }
        self.numbers = Some(NumberedState { badges: badges.clone(), expires_at: Instant::now() + Duration::from_millis(ttl) });
        self.push_activity("numbers", format!("showing {} numbered badges for {ttl} ms", badges.len()));
        Ok(badges)
    }

    /// Active badges; expired sets return empty.
    pub fn active_numbers(&self) -> Vec<NumberBadge> {
        match &self.numbers {
            Some(st) if Instant::now() < st.expires_at => st.badges.clone(),
            _ => Vec::new(),
        }
    }

    pub fn numbers_remaining_ms(&self) -> u64 {
        match &self.numbers {
            Some(st) => st.expires_at.saturating_duration_since(Instant::now()).as_millis() as u64,
            None => 0,
        }
    }

    pub fn hide_numbers(&mut self) {
        if self.numbers.take().is_some() {
            self.push_activity("numbers", "hidden");
        }
    }

    // ---- Hybrid point localization (never clicks) ----

    /// Resolve a natural-language target via AX -> local OCR -> optional local VLM.
    pub fn point(&mut self, target: &str, strategy: PointStrategy) -> PointResult {
        let target = target.trim().to_string();
        let mut notes: Vec<String> = Vec::new();
        let mut candidates: Vec<point::PointCandidate> = Vec::new();

        // Stage 1: accessibility tree.
        if matches!(strategy, PointStrategy::Auto | PointStrategy::AxOnly) {
            match self.ax_query(None, None, 256) {
                Ok(ax) => {
                    candidates = point::ax_candidates(&ax.elements, &target);
                    if candidates.is_empty() {
                        notes.push(format!("ax: no element matched ({} elements scanned)", ax.elements.len()));
                    }
                }
                Err(e) => notes.push(format!("ax_unavailable: {} ({})", e.code.as_str(), e.message)),
            }
        }
        let has_candidates = !candidates.is_empty();

        // Stage 2: local OCR.
        if !has_candidates && matches!(strategy, PointStrategy::Auto | PointStrategy::OcrOnly) {
            let mut target_ok = self.capture_scope == CaptureScope::Screen;
            if !target_ok {
                match self.ensure_bound_alive() {
                    Ok(()) => target_ok = true,
                    Err(e) => notes.push(format!("ocr_unavailable: {} ({})", e.code.as_str(), e.message)),
                }
            }
            if target_ok {
                let target_cap = self.target_for_capture();
                match self.backend.recognize_text(&target_cap) {
                    Ok(lines) => {
                        candidates = point::ocr_candidates(&lines, &target);
                        if candidates.is_empty() {
                            notes.push(format!("ocr: no line matched ({} lines scanned)", lines.len()));
                        }
                    }
                    Err(e) => notes.push(format!("ocr_unavailable: {}", e.message)),
                }
            }
        }
        let has_candidates = !candidates.is_empty();

        // Stage 3: optional local VLM pointer lane (Ollama).
        if !has_candidates && matches!(strategy, PointStrategy::Auto | PointStrategy::Vlm) {
            match self.config.vlm.clone() {
                None => notes.push("vlm_not_configured".into()),
                Some(cfg) => {
                    if self.capture_scope == CaptureScope::Private {
                        let _ = self.ensure_bound_alive();
                    }
                    let target_cap = self.target_for_capture();
                    match self.backend.capture(&target_cap, 0) {
                        Ok(frame) => match point::vlm_candidate(&cfg, &frame, &target) {
                            Ok(Some(c)) => {
                                notes.push(format!("vlm model={}", cfg.model));
                                candidates.push(c);
                            }
                            Ok(None) => notes.push(format!("vlm: model {} did not find the target", cfg.model)),
                            Err(e) => notes.push(format!("vlm_unavailable: {e}")),
                        },
                        Err(e) => notes.push(format!("vlm_unavailable: capture failed: {}", e.message)),
                    }
                }
            }
        }

        let found = !candidates.is_empty();
        if !found && !notes.iter().any(|n| n.starts_with("vlm")) && matches!(strategy, PointStrategy::Auto) {
            notes.push("no candidates from ax, ocr or vlm".into());
        }
        PointResult { target, strategy, found, candidates, notes }
    }

    // ---- Local workflows ----

    pub fn workflow_list(&self) -> Vec<Workflow> {
        self.workflows.list()
    }

    pub fn workflow_save(&mut self, name: &str, steps: Vec<WorkflowStep>) -> Result<Workflow, BackendError> {
        let wf = self.workflows.save(name, steps)?;
        self.push_activity("workflow", format!("saved '{}' ({} steps)", wf.name, wf.steps.len()));
        Ok(wf)
    }

    pub fn workflow_delete(&mut self, name: &str) -> Result<bool, BackendError> {
        let deleted = self.workflows.delete(name)?;
        if deleted {
            self.push_activity("workflow", format!("deleted '{name}'"));
        }
        Ok(deleted)
    }

    /// Run a stored workflow. All steps are validated and parameter-substituted *before* anything
    /// executes; a failing step stops the workflow and reports the failure.
    pub fn workflow_run(&mut self, name: &str, params: &BTreeMap<String, String>) -> WorkflowRunOutcome {
        let Some(wf) = self.workflows.get(name) else {
            return self.workflow_prepare_failure(name, format!("workflow '{name}' not found"));
        };
        // Prepare (render + parse) every step up front.
        enum Prepared {
            Dsl(String),
            WaitFor(crate::workflow::Assertion),
            Expect(crate::workflow::Assertion),
            Sleep(u64),
        }
        let mut prepared: Vec<(WorkflowStep, String, Prepared)> = Vec::with_capacity(wf.steps.len());
        for (i, step) in wf.steps.iter().enumerate() {
            let rendered = match substitute_params(&step.expr, params) {
                Ok(r) => r,
                Err(e) => return self.workflow_prepare_failure(name, format!("step {i}: {}", e.message)),
            };
            let parsed = match step.kind {
                StepKind::Dsl => {
                    if let Err(e) = parse_line(&rendered) {
                        return self.workflow_prepare_failure(name, format!("step {i}: {e}"));
                    }
                    Prepared::Dsl(rendered.clone())
                }
                StepKind::WaitFor => match parse_assertion(&rendered) {
                    Ok(a) => Prepared::WaitFor(a),
                    Err(e) => return self.workflow_prepare_failure(name, format!("step {i}: {}", e.message)),
                },
                StepKind::Expect => match parse_assertion(&rendered) {
                    Ok(a) => Prepared::Expect(a),
                    Err(e) => return self.workflow_prepare_failure(name, format!("step {i}: {}", e.message)),
                },
                StepKind::SleepMs => match parse_sleep_ms(&rendered) {
                    Ok(ms) => Prepared::Sleep(ms),
                    Err(e) => return self.workflow_prepare_failure(name, format!("step {i}: {}", e.message)),
                },
            };
            prepared.push((step.clone(), rendered, parsed));
        }

        let mut results: Vec<WorkflowStepResult> = Vec::new();
        let mut failed_step: Option<usize> = None;
        let mut ok = true;

        // Refresh element refs so `#N` references resolve against the current AX tree.
        let _ = self.refresh_ax(256);

        for (i, (step, rendered, parsed)) in prepared.into_iter().enumerate() {
            match parsed {
                Prepared::Dsl(dsl) => {
                    let out = self.act(vec![ActLine { cmd_id: format!("wf-{name}-{i}"), dsl }], true, true);
                    let result = out.results.into_iter().next();
                    let step_ok = result.as_ref().map(|r| r.ok).unwrap_or(false);
                    let (code, message) = match &result {
                        Some(r) if !r.ok => (r.error_code, r.message.clone()),
                        _ => (None, None),
                    };
                    results.push(WorkflowStepResult {
                        index: i,
                        kind: step.kind,
                        rendered,
                        ok: step_ok,
                        command: result,
                        error_code: code,
                        message,
                    });
                    if !step_ok {
                        ok = false;
                        failed_step = Some(i);
                        break;
                    }
                }
                Prepared::WaitFor(a) | Prepared::Expect(a) => {
                    let is_wait = step.kind == StepKind::WaitFor;
                    let (step_ok, code, message) = self.run_assertion(&a, is_wait);
                    results.push(WorkflowStepResult {
                        index: i,
                        kind: step.kind,
                        rendered,
                        ok: step_ok,
                        command: None,
                        error_code: code,
                        message,
                    });
                    if !step_ok {
                        ok = false;
                        failed_step = Some(i);
                        break;
                    }
                }
                Prepared::Sleep(ms) => {
                    std::thread::sleep(Duration::from_millis(ms));
                    results.push(WorkflowStepResult {
                        index: i,
                        kind: step.kind,
                        rendered,
                        ok: true,
                        command: None,
                        error_code: None,
                        message: None,
                    });
                }
            }
        }

        self.push_activity(
            "workflow",
            format!(
                "run '{name}' → {} ({} steps{})",
                if ok { "ok" } else { "failed" },
                results.len(),
                failed_step.map(|i| format!(", failed at {i}")).unwrap_or_default()
            ),
        );
        WorkflowRunOutcome { name: name.to_string(), ok, steps: results, failed_step, error: None, state: self.state() }
    }

    fn workflow_prepare_failure(&mut self, name: &str, message: String) -> WorkflowRunOutcome {
        self.push_activity("workflow", format!("run '{name}' → failed: {message}"));
        WorkflowRunOutcome {
            name: name.to_string(),
            ok: false,
            steps: Vec::new(),
            failed_step: Some(0),
            error: Some(message),
            state: self.state(),
        }
    }

    fn run_assertion(&mut self, a: &crate::workflow::Assertion, wait: bool) -> (bool, Option<ErrorCode>, Option<String>) {
        let target = match self.assertion_target() {
            Ok(t) => t,
            Err(e) => return (false, Some(e.code), Some(e.message)),
        };
        let name_contains = a.name_contains.clone().unwrap_or_default();
        let role = a.role.as_deref();
        let deadline = Instant::now() + Duration::from_millis(if wait { a.timeout_ms.unwrap_or(WORKFLOW_WAIT_DEFAULT_MS) } else { 1 });
        loop {
            match self.backend.probe_element(&target, role, &name_contains) {
                Ok(true) => return (true, None, None),
                Ok(false) => {}
                Err(e) => return (false, Some(e.code), Some(e.message)),
            }
            if !wait || Instant::now() >= deadline {
                let desc = format!(
                    "{} not found: role={} name~=\"{}\"",
                    if wait { "wait_for timed out" } else { "expect failed" },
                    role.unwrap_or("*"),
                    name_contains
                );
                return (false, Some(ErrorCode::AssertionFailed), Some(desc));
            }
            std::thread::sleep(Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    fn roi_snapshot(&mut self, x: i32, y: i32) -> Option<(RoiImage, Rect)> {
        let clip = if self.capture_scope == CaptureScope::Private {
            self.bound.as_ref().map(|b| b.rect)
        } else {
            None
        };
        let rect = roi_rect_around(x, y, self.config.roi_size, clip);
        if rect.is_empty() {
            return None;
        }
        let target = self.target_for_capture();
        self.backend.capture_roi(&target, rect).ok().map(|img| (img, rect))
    }

    fn verify_roi_after(&mut self, before: &RoiImage, rect: Rect) -> (Option<bool>, f64) {
        let target = self.target_for_capture();
        let start = Instant::now();
        let mut any_changed = false;
        let mut captured_any = false;
        for delay in self.config.roi_delays_ms {
            let elapsed = ms_since(start);
            let wait = (delay as f64 - elapsed).max(0.0);
            if wait > 0.0 {
                std::thread::sleep(Duration::from_millis(wait.ceil() as u64));
            }
            if let Ok(after) = self.backend.capture_roi(&target, rect) {
                captured_any = true;
                if roi_changed(before, &after) {
                    any_changed = true;
                    break;
                }
            }
        }
        (if captured_any { Some(any_changed) } else { None }, ms_since(start))
    }

    fn approval_preview(&mut self, req: &ConfirmRequest) -> Option<Vec<u8>> {
        let clip = if self.capture_scope == CaptureScope::Private {
            self.bound.as_ref().map(|b| b.rect)
        } else {
            None
        };
        let bound_rect = self.bound.as_ref().map(|b| b.rect);
        let rect = preview_rect(req, clip, bound_rect)?;
        let target = self.target_for_capture();
        self.backend.capture_preview(&target, rect).ok()
    }

    fn build_confirm(
        &mut self,
        cmd_id: &str,
        cmd: &Command,
        category: RiskCategory,
        node: &Option<AxNode>,
    ) -> ConfirmRequest {
        self.confirm_seq += 1;
        let confirm_id = format!("cfm-{:x}-{}", (now_ms() as u64), self.confirm_seq);
        let target_app = self.bound.as_ref().map(|b| {
            format!(
                "{} — {}",
                b.identity.exe_name(),
                b.identity.window_title.clone().unwrap_or_default()
            )
        });
        let target_rect = node.as_ref().map(|n| n.element.rect).or_else(|| match cmd {
            Command::Click { x, y, .. } => Some(Rect::new(x - 48, y - 48, 96, 96)),
            Command::Drag { x2, y2, .. } => Some(Rect::new(x2 - 48, y2 - 48, 96, 96)),
            Command::Stroke { points, .. } => points.last().map(|(x, y)| Rect::new(x - 48, y - 48, 96, 96)),
            _ => None,
        });
        let mut summary = format!("{} [{}]", cmd.label(), category_label(category));
        if summary.chars().count() > 300 {
            summary = summary.chars().take(300).collect();
        }
        ConfirmRequest {
            confirm_id,
            cmd_id: cmd_id.to_string(),
            summary,
            risk_category: category,
            target_app,
            target_rect,
            preview_media_seq: None,
            expires_ms: self.config.approval_timeout_ms,
        }
    }

    /// Build a safe one-click "remember for this app" rule suggestion for the approval popup.
    /// Intentionally returns `None` for Payment, Delete, Credential, and Shortcuts so a single
    /// popup click can never permanently allowlist irreversible destructive/financial actions.
    fn build_suggested_rule(&self, category: RiskCategory, node: &Option<AxNode>) -> Option<AppRule> {
        let exe = self.bound.as_ref()?.identity.exe_name().trim().to_string();
        if exe.is_empty() {
            return None;
        }
        let (matcher, keyword) = match category {
            RiskCategory::SendMessage => (RuleMatcher::Send, String::new()),
            RiskCategory::NumberedClick => {
                let name = node
                    .as_ref()
                    .and_then(|n| n.element.name.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(48).collect::<String>());
                match name {
                    Some(kw) => (RuleMatcher::ControlName, kw),
                    None => (RuleMatcher::AnyClick, String::new()),
                }
            }
            _ => return None,
        };
        Some(AppRule {
            id: format!("rem-{:x}", now_ms() as u64),
            enabled: true,
            app: exe,
            title_contains: String::new(),
            matcher,
            keyword,
            action: RuleAction::Allow,
            workspace_guard: None,
        })
    }

    /// Execute a batch of DSL lines through parse -> safety gate -> (approval) -> dispatch -> ROI.
    pub fn act(&mut self, lines: Vec<ActLine>, verify_roi: bool, abort_on_unchanged: bool) -> ActOutcome {
        let mut results = Vec::with_capacity(lines.len());
        let mut clocks = Vec::with_capacity(lines.len());
        let mut abort: Option<(ErrorCode, String)> = None;
        let bound_hwnd_before = self.bound.as_ref().map(|b| b.hwnd);
        let pre_fg = self.backend.foreground_window().ok().flatten();
        let _ = self.record_user_anchor(bound_hwnd_before);

        for line in &lines {
            if let Some((code, msg)) = &abort {
                results.push(CommandResult::failed(
                    &line.cmd_id,
                    Via::Skipped,
                    *code,
                    format!("skipped: {msg}"),
                    now_ms(),
                ));
                continue;
            }
            if let Some(alert) = self.poll_alert() {
                let (code, msg) = alert_pause(alert);
                abort = Some((code, msg.clone()));
                results.push(CommandResult::failed(&line.cmd_id, Via::Canceled, code, msg, now_ms()));
                continue;
            }
            if let Some((code, reason)) = self.paused.clone() {
                abort = Some((code, reason.clone()));
                results.push(CommandResult::failed(&line.cmd_id, Via::Denied, code, reason, now_ms()));
                continue;
            }

            let mut clock = ClockReport {
                cmd_id: line.cmd_id.clone(),
                observe_ms: 0.0,
                transport_ms: 0.0,
                infer_ms: 0.0,
                gate_ms: 0.0,
                approval_wait_ms: None,
                dispatch_ms: 0.0,
                feedback_ms: 0.0,
            };

            let cmd = match parse_line(&line.dsl) {
                Ok(c) => c,
                Err(e) => {
                    results.push(CommandResult::failed(
                        &line.cmd_id,
                        Via::Denied,
                        ErrorCode::BadCommand,
                        e.to_string(),
                        now_ms(),
                    ));
                    self.record_clock(&clock);
                    clocks.push(clock);
                    continue;
                }
            };

            // ---- Safety gate ----
            let t_gate = Instant::now();
            let target_node: Option<AxNode> = cmd
                .element_ref()
                .filter(|_| self.mode != Mode::Guide)
                .and_then(|r| self.ax_nodes.get(&r).cloned());
            let effective_guard = self.effective_workspace_guard();
            let mut ctx = GateContext::new(self.mode, self.capture_scope, self.config.drive_consent);
            ctx.prevent_maximize = effective_guard.is_active();
            ctx.approval_policy = self.config.approval_policy.clone();
            ctx.target_app_exe = self.bound.as_ref().map(|b| b.identity.exe_name());
            ctx.target_window_title = self.bound.as_ref().and_then(|b| b.identity.window_title.as_deref());
            ctx.bound = self.bound.is_some();
            ctx.target_element = target_node.as_ref().map(|n| &n.element);
            ctx.target_is_password = target_node.as_ref().map(|n| n.is_password).unwrap_or(false);
            ctx.target_enabled = target_node.as_ref().map(|n| n.element.enabled).unwrap_or(true);
            if let Command::Scroll { x, y, .. } = &cmd {
                if self.mode == Mode::Background {
                    if let Some(b) = &self.bound {
                        ctx.point_in_target = match self.backend.window_at_point(*x, *y) {
                            Ok(Some((_, pid))) => Some(pid == b.identity.pid),
                            _ => Some(false),
                        };
                    }
                }
            }
            let verdict = evaluate(&cmd, &ctx);
            clock.gate_ms = ms_since(t_gate);

            let category = match verdict {
                SafetyVerdict::Deny { code, reason } => {
                    results.push(CommandResult::failed(&line.cmd_id, Via::Denied, code, reason, now_ms()));
                    self.record_clock(&clock);
                    clocks.push(clock);
                    continue;
                }
                SafetyVerdict::RequireConfirm(category) => {
                    if self.mode == Mode::DryRun {
                        let mut r = CommandResult::ok(&line.cmd_id, Via::DryRun, now_ms());
                        r.message = Some(format!("dry-run: would require confirmation ({})", category_label(category)));
                        results.push(r);
                        self.record_clock(&clock);
                        clocks.push(clock);
                        continue;
                    }
                    Some(category)
                }
                SafetyVerdict::Allow => None,
            };

            if let Some(category) = category {
                let t_appr = Instant::now();
                let Some(hub) = self.config.approval_hub.clone() else {
                    clock.approval_wait_ms = Some(0.0);
                    results.push(CommandResult::failed(
                        &line.cmd_id,
                        Via::Denied,
                        ErrorCode::NoApprovalUi,
                        format!(
                            "human approval required ({}) but no approval UI is available; approve via local console or switch mode",
                            category_label(category)
                        ),
                        now_ms(),
                    ));
                    self.record_clock(&clock);
                    clocks.push(clock);
                    continue;
                };
                let req = self.build_confirm(&line.cmd_id, &cmd, category, &target_node);
                let suggested = self.build_suggested_rule(category, &target_node);
                clock.approval_wait_ms = Some(0.0);
                let preview = self.approval_preview(&req);
                let decision = hub.request_with_context(req, preview, suggested);
                let waited = ms_since(t_appr);
                clock.approval_wait_ms = Some(waited);
                clock.gate_ms += waited;
                match decision {
                    Decision::AllowOnce => {}
                    Decision::Cancel | Decision::FocusLost => {
                        let msg = "human declined the action".to_string();
                        results.push(CommandResult::failed(
                            &line.cmd_id,
                            Via::Canceled,
                            ErrorCode::ApprovalCanceled,
                            msg.clone(),
                            now_ms(),
                        ));
                        abort = Some((ErrorCode::ApprovalCanceled, msg));
                        self.record_clock(&clock);
                        clocks.push(clock);
                        continue;
                    }
                    Decision::Expired => {
                        let msg = "approval expired without consent (never auto-approved)".to_string();
                        results.push(CommandResult::failed(
                            &line.cmd_id,
                            Via::Canceled,
                            ErrorCode::ApprovalTimeout,
                            msg.clone(),
                            now_ms(),
                        ));
                        abort = Some((ErrorCode::ApprovalTimeout, msg));
                        self.record_clock(&clock);
                        clocks.push(clock);
                        continue;
                    }
                }
            }

            // ---- Dispatch ----
            let (exec, dispatch_ms, feedback_ms) = self.dispatch(&cmd, &target_node, verify_roi);
            clock.dispatch_ms = dispatch_ms;
            clock.feedback_ms = feedback_ms;

            // Enforce Workspace Guard after each dispatched action:
            // 1. Un-maximize the target if an action caused it to maximize.
            // 2. In Background mode, restore keyboard focus to the user's active window (e.g. Codex)
            //    if a UIA action / fallback SetFocus accidentally pulled the target to the front.
            let effective_guard = self.effective_workspace_guard();
            if effective_guard.is_active() {
                if let Some(bound_hwnd) = self.bound.as_ref().map(|b| b.hwnd) {
                    let zoomed = self.backend.is_window_maximized(bound_hwnd).unwrap_or(false);
                    let stole_focus = self.mode == Mode::Background
                        && matches!(
                            (pre_fg, self.backend.foreground_window().ok().flatten()),
                            (Some((prev_hwnd, _)), Some((cur_hwnd, _)))
                                if prev_hwnd != bound_hwnd && cur_hwnd == bound_hwnd
                        );
                    if zoomed || stole_focus {
                        let anchor = pre_fg
                            .map(|(h, _)| h)
                            .filter(|&h| h != bound_hwnd)
                            .or(self.user_anchor_hwnd);
                        if let Some(rect) = self.apply_workspace_guard_mode(bound_hwnd, effective_guard, anchor) {
                            if let Some(b) = self.bound.as_mut() {
                                b.rect = rect;
                            }
                        }
                        if stole_focus {
                            if let Some((prev_hwnd, _)) = pre_fg {
                                let _ = self.backend.restore_foreground(prev_hwnd);
                            }
                        }
                    }
                }
            }

            let mut result = if exec.ok {
                let mut r = CommandResult::ok(&line.cmd_id, exec.via, now_ms());
                r.roi_changed = exec.roi_changed;
                r.message = exec.message.clone();
                r
            } else {
                let mut r = CommandResult::failed(
                    &line.cmd_id,
                    exec.via,
                    exec.error_code.unwrap_or(ErrorCode::BackendError),
                    exec.message.clone().unwrap_or_default(),
                    now_ms(),
                );
                r.roi_changed = exec.roi_changed;
                r
            };
            // ROI returned false while `ok` is true only if flag set explicitly; keep consistent.
            if exec.roi_changed == Some(false) {
                result.ok = false;
                if result.error_code.is_none() {
                    result.error_code = Some(ErrorCode::RoiUnchangedAbort);
                }
                if result.message.is_none() {
                    result.message = Some("no visible change in ROI after action".into());
                }
            }

            results.push(result);
            self.record_clock(&clock);
            clocks.push(clock);

            if let Some(code) = exec.abort {
                if abort_on_unchanged || code != ErrorCode::RoiUnchangedAbort {
                    abort = Some((
                        code,
                        format!("aborted after '{}': {}", line.dsl, code.as_str()),
                    ));
                }
            }
            if let Some(alert) = self.poll_alert() {
                let (code, msg) = alert_pause(alert);
                abort = Some((code, msg));
            }
        }

        for (line, result) in lines.iter().zip(results.iter()) {
            let trimmed = line.dsl.trim();
            let mut dsl: String = trimmed.chars().take(80).collect();
            if trimmed.chars().count() > 80 {
                dsl.push('…');
            }
            let detail = if result.ok {
                format!("ok via {}", via_label(result.via))
            } else {
                format!(
                    "failed {} via {}",
                    result.error_code.map(|c| c.as_str()).unwrap_or("error"),
                    via_label(result.via)
                )
            };
            self.push_activity("act", format!("{dsl} → {detail}"));
        }

        ActOutcome { results, clocks, state: self.state() }
    }

    fn record_clock(&self, clock: &ClockReport) {
        let _ = self.config.clock_recorder.record(clock);
    }

    /// Dispatch a gated command to the OS backend. Returns `(result, dispatch_ms, feedback_ms)`.
    fn dispatch(&mut self, cmd: &Command, node: &Option<AxNode>, verify_roi: bool) -> (ExecResult, f64, f64) {
        if self.mode == Mode::DryRun {
            let mut r = ExecResult::ok(Via::DryRun);
            r.message = Some("dry-run: no OS input injected".into());
            return (r, 0.0, 0.0);
        }

        match cmd {
            Command::Wait { ms } => {
                let t = Instant::now();
                std::thread::sleep(Duration::from_millis(*ms));
                (ExecResult::ok(Via::Wait), ms_since(t), 0.0)
            }
            Command::PressElement { .. } | Command::ClickElement { .. } => {
                let Some(node) = node else {
                    return (ExecResult::failed(ErrorCode::StaleTarget, "element reference not found"), 0.0, 0.0);
                };
                let (cx, cy) = node.element.rect.center();
                let before = if verify_roi { self.roi_snapshot(cx, cy) } else { None };
                let t = Instant::now();
                let res = self.backend.invoke_element(node.element.ref_id);
                let dispatch_ms = ms_since(t);
                match res {
                    Err(e) => (ExecResult::from_backend(e), dispatch_ms, 0.0),
                    Ok(via) => {
                        let (roi, feedback_ms) = match before {
                            Some((img, rect)) => self.verify_roi_after(&img, rect),
                            None => (None, 0.0),
                        };
                        let mut r = ExecResult::ok(via);
                        r.roi_changed = roi;
                        if roi == Some(false) {
                            r.abort = Some(ErrorCode::RoiUnchangedAbort);
                            r.message = Some(format!(
                                "element #{} was invoked but its ROI stayed unchanged; remaining steps aborted",
                                node.element.ref_id
                            ));
                        }
                        (r, dispatch_ms, feedback_ms)
                    }
                }
            }
            Command::TypeElement { ref_id, text } => {
                let t = Instant::now();
                let res = self.backend.set_element_value(*ref_id, text);
                let dispatch_ms = ms_since(t);
                match res {
                    Ok(via) => (ExecResult::ok(via), dispatch_ms, 0.0),
                    Err(e) => (ExecResult::from_backend(e), dispatch_ms, 0.0),
                }
            }
            Command::FocusElement { ref_id } => {
                let t = Instant::now();
                let res = self.backend.focus_element(*ref_id);
                let dispatch_ms = ms_since(t);
                match res {
                    Ok(via) => (ExecResult::ok(via), dispatch_ms, 0.0),
                    Err(e) => (ExecResult::from_backend(e), dispatch_ms, 0.0),
                }
            }
            Command::PressKey { combo } => {
                let resume = self.resume_drive_input(DriveAction::PressCombo { combo: combo.clone() });
                match resume {
                    Err(e) => {
                        let r = self.drive_failure(e);
                        (r, 0.0, 0.0)
                    }
                    Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
                }
            }
            Command::TypeText { text, replace } => {
                match self.resume_drive_input(DriveAction::TypeText { text: text.clone(), replace: *replace }) {
                    Err(e) => {
                        let r = self.drive_failure(e);
                        (r, 0.0, 0.0)
                    }
                    Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
                }
            }
            Command::Click { x, y, button } => {
                let before = if verify_roi { self.roi_snapshot(*x, *y) } else { None };
                match self.resume_drive_input(DriveAction::Click { x: *x, y: *y, button: *button }) {
                    Err(e) => {
                        let r = self.drive_failure(e);
                        (r, 0.0, 0.0)
                    }
                    Ok(t) => {
                        let dispatch_ms = ms_since(t);
                        let (roi, feedback_ms) = match before {
                            Some((img, rect)) => self.verify_roi_after(&img, rect),
                            None => (None, 0.0),
                        };
                        let mut r = ExecResult::ok(Via::SendInput);
                        r.roi_changed = roi;
                        if roi == Some(false) {
                            r.abort = Some(ErrorCode::RoiUnchangedAbort);
                            r.message = Some("clicked but the ROI stayed unchanged; remaining steps aborted".into());
                        }
                        (r, dispatch_ms, feedback_ms)
                    }
                }
            }
            Command::Move { x, y } => match self.resume_drive_input(DriveAction::Move { x: *x, y: *y }) {
                Err(e) => {
                    let r = self.drive_failure(e);
                    (r, 0.0, 0.0)
                }
                Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
            },
            Command::Drag { x1, y1, x2, y2, button, steps } => {
                match self.resume_drive_input(DriveAction::Drag {
                    x1: *x1,
                    y1: *y1,
                    x2: *x2,
                    y2: *y2,
                    button: *button,
                    steps: *steps,
                }) {
                    Err(e) => {
                        let r = self.drive_failure(e);
                        (r, 0.0, 0.0)
                    }
                    Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
                }
            }
            Command::MouseDown { x, y, button } => {
                match self.resume_drive_input(DriveAction::MouseDown { x: *x, y: *y, button: *button }) {
                    Err(e) => {
                        let r = self.drive_failure(e);
                        (r, 0.0, 0.0)
                    }
                    Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
                }
            }
            Command::MouseUp { button } => match self.resume_drive_input(DriveAction::MouseUp { button: *button }) {
                Err(e) => {
                    let r = self.drive_failure(e);
                    (r, 0.0, 0.0)
                }
                Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
            },
            Command::Stroke { points, button } => {
                match self.resume_drive_input(DriveAction::Stroke { points: points.clone(), button: *button }) {
                    Err(e) => {
                        let r = self.drive_failure(e);
                        (r, 0.0, 0.0)
                    }
                    Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
                }
            }
            Command::Scroll { x, y, dx, dy } => {
                let t = Instant::now();
                let res = if self.mode == Mode::Background {
                    let Some(bound) = self.bound.clone() else {
                        return (ExecResult::failed(ErrorCode::NoTargetApp, "no bound target for background scroll"), 0.0, 0.0);
                    };
                    self.backend.post_window_scroll(&bound, *x, *y, *dx, *dy)
                } else {
                    match self.resume_drive_input(DriveAction::Scroll { x: *x, y: *y, dx: *dx, dy: *dy }) {
                        Ok(_) => Ok(Via::SendInput),
                        Err(e) => Err(e),
                    }
                };
                let dispatch_ms = ms_since(t);
                match res {
                    Ok(via) => (ExecResult::ok(via), dispatch_ms, 0.0),
                    Err(e) => (self.drive_failure(e), dispatch_ms, 0.0),
                }
            }
            Command::KeyDown { combo } => match self.resume_drive_input(DriveAction::KeyDown { combo: combo.clone() }) {
                Err(e) => {
                    let r = self.drive_failure(e);
                    (r, 0.0, 0.0)
                }
                Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
            },
            Command::KeyUp { combo } => match self.resume_drive_input(DriveAction::KeyUp { combo: combo.clone() }) {
                Err(e) => {
                    let r = self.drive_failure(e);
                    (r, 0.0, 0.0)
                }
                Ok(t) => (ExecResult::ok(Via::SendInput), ms_since(t), 0.0),
            },
        }
    }

    fn resume_drive_input(&mut self, action: DriveAction) -> Result<Instant, BackendError> {
        let t = Instant::now();
        self.backend.drive(&action)?;
        Ok(t)
    }

    fn drive_failure(&mut self, err: BackendError) -> ExecResult {
        match err.code {
            ErrorCode::UserTakeover => {
                self.pause(ErrorCode::UserTakeover, "paused: user takeover during drive input");
                let mut r = ExecResult::from_backend(err);
                r.via = Via::Canceled;
                r.abort = Some(ErrorCode::UserTakeover);
                r
            }
            ErrorCode::KillSwitch => {
                self.pause(ErrorCode::KillSwitch, "stopped: kill switch during drive input");
                let mut r = ExecResult::from_backend(err);
                r.via = Via::Canceled;
                r.abort = Some(ErrorCode::KillSwitch);
                r
            }
            ErrorCode::HookFailed => {
                self.pause(ErrorCode::HookFailed, "stopped: input hook failure");
                let mut r = ExecResult::from_backend(err);
                r.via = Via::Canceled;
                r.abort = Some(ErrorCode::HookFailed);
                r
            }
            _ => ExecResult::from_backend(err),
        }
    }
}

fn via_label(v: Via) -> &'static str {
    match v {
        Via::AxInvoke => "ax-invoke",
        Via::AxValue => "ax-value",
        Via::AxFocus => "ax-focus",
        Via::AxToggle => "ax-toggle",
        Via::WindowMsg => "window-msg",
        Via::SendInput => "send-input",
        Via::DryRun => "dry-run",
        Via::Overlay => "overlay",
        Via::Wait => "wait",
        Via::Denied => "denied",
        Via::Canceled => "canceled",
        Via::Skipped => "skipped",
    }
}

/// Capture a small JPEG preview around the confirmation target for the human approval window.
fn preview_rect(req: &ConfirmRequest, clip: Option<Rect>, bound_rect: Option<Rect>) -> Option<Rect> {
    match req.target_rect {
        Some(r) => {
            const W: i32 = 280;
            const H: i32 = 160;
            let (cx, cy) = r.center();
            let mut pr = Rect::new(cx - W / 2, cy - H / 2, W, H);
            if let Some(c) = clip {
                let left = pr.x.max(c.x);
                let top = pr.y.max(c.y);
                let right = pr.right().min(c.right());
                let bottom = pr.bottom().min(c.bottom());
                if right > left && bottom > top {
                    pr = Rect::new(left, top, right - left, bottom - top);
                } else {
                    return None;
                }
            }
            if pr.is_empty() {
                None
            } else {
                Some(pr)
            }
        }
        None => bound_rect.filter(|r| !r.is_empty()),
    }
}

fn alert_pause(alert: Alert) -> (ErrorCode, String) {
    match alert {
        Alert::DoubleEsc => (ErrorCode::KillSwitch, "stopped: double-Esc kill switch".into()),
        Alert::UserTakeover => (ErrorCode::UserTakeover, "paused: user took over the pointer/keyboard".into()),
        Alert::HookFailed => (ErrorCode::HookFailed, "stopped: input hook failed (fail-closed)".into()),
    }
}
