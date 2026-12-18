//! AutoGUI wire protocol types (aligned with `protocol/v1/schema.json`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_WS_URL: &str = "ws://127.0.0.1:8765/v1/session";
pub const MEDIA_HEADER_STRUCT: &str = ">BdI";
pub const MEDIA_HEADER_BYTES: usize = 13;

pub const MEDIA_KIND_SCREEN_FRAME: u8 = 1;
pub const MEDIA_KIND_AUDIO_IN: u8 = 2;
pub const MEDIA_KIND_VOICE_OUT: u8 = 3;
pub const MEDIA_KIND_ROI_PREVIEW: u8 = 4;

pub mod kinds {
    pub const SESSION_CREATE: &str = "session.create";
    pub const SESSION_CREATED: &str = "session.created";
    pub const SESSION_BIND: &str = "session.bind";
    pub const SESSION_STATE: &str = "session.state";
    pub const MEDIA_FRAME_META: &str = "media.frame.meta";
    pub const AX_QUERY: &str = "ax.query";
    pub const AX_ELEMENTS: &str = "ax.elements";
    pub const NUMBERED_SHOW: &str = "numbered.show";
    pub const NUMBERED_HIDE: &str = "numbered.hide";
    pub const COMMAND_BATCH: &str = "command.batch";
    pub const COMMAND_RESULTS: &str = "command.results";
    pub const INPUT_NACK: &str = "input.nack";
    pub const CONFIRM_REQUEST: &str = "confirm.request";
    pub const CONFIRM_REPLY: &str = "confirm.reply";
    pub const OVERLAY_DRAW: &str = "overlay.draw";
    pub const OVERLAY_EVENT: &str = "overlay.event";
    pub const WORKFLOW_SET: &str = "workflow.set";
    pub const WORKFLOW_RUN: &str = "workflow.run";
    pub const CLOCK_REPORT: &str = "clock.report";
    pub const STOP_TRIGGER: &str = "stop.trigger";
    pub const ERROR: &str = "error";
}

/// Every `type` value allowed by the v1 schema.
pub const ENVELOPE_KINDS: &[&str] = &[
    kinds::SESSION_CREATE,
    kinds::SESSION_CREATED,
    kinds::SESSION_BIND,
    kinds::SESSION_STATE,
    kinds::MEDIA_FRAME_META,
    kinds::AX_QUERY,
    kinds::AX_ELEMENTS,
    kinds::NUMBERED_SHOW,
    kinds::NUMBERED_HIDE,
    kinds::COMMAND_BATCH,
    kinds::COMMAND_RESULTS,
    kinds::INPUT_NACK,
    kinds::CONFIRM_REQUEST,
    kinds::CONFIRM_REPLY,
    kinds::OVERLAY_DRAW,
    kinds::OVERLAY_EVENT,
    kinds::WORKFLOW_SET,
    kinds::WORKFLOW_RUN,
    kinds::CLOCK_REPORT,
    kinds::STOP_TRIGGER,
    kinds::ERROR,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub ts: f64,
    pub data: Value,
}

impl Envelope {
    pub fn new(kind: &str, id: &str, session: Option<&str>, data: Value, ts: f64) -> Self {
        Self {
            kind: kind.to_string(),
            id: id.to_string(),
            session: session.map(str::to_string),
            ts,
            data,
        }
    }

    pub fn is_known_kind(&self) -> bool {
        ENVELOPE_KINDS.contains(&self.kind.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    #[serde(rename = "windows")]
    Windows,
    #[serde(rename = "macos")]
    Macos,
    #[serde(rename = "linux")]
    Linux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    DryRun,
    Background,
    Drive,
    Guide,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::DryRun => "dry-run",
            Mode::Background => "background",
            Mode::Drive => "drive",
            Mode::Guide => "guide",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "dry-run" => Some(Mode::DryRun),
            "background" => Some(Mode::Background),
            "drive" => Some(Mode::Drive),
            "guide" => Some(Mode::Guide),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureScope {
    Private,
    Screen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PointerTolerance {
    Sensitive,
    #[default]
    Standard,
    Controller,
}

impl PointerTolerance {
    /// Maximum real user pointer movement (px) before user takeover is reported.
    pub fn max_px(&self) -> f64 {
        match self {
            PointerTolerance::Sensitive => 5.0,
            PointerTolerance::Standard => 10.0,
            PointerTolerance::Controller => 16.0,
        }
    }
}

/// Non-intrusive window layout & focus protection for the user's active workspace (e.g. Codex).
/// Strictly controlled by the local human (never lowered by external MCP/LLM clients).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceGuard {
    /// Keep bound target un-maximized behind the user's active window and restore focus if stolen.
    #[default]
    Behind,
    /// Tile user's active window to the left half and bound target to the right half (never maximize).
    Split,
    /// Disable automatic window layout and anti-maximize protection.
    Off,
}

impl WorkspaceGuard {
    pub fn as_str(&self) -> &'static str {
        match self {
            WorkspaceGuard::Behind => "behind",
            WorkspaceGuard::Split => "split",
            WorkspaceGuard::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "behind" => Some(WorkspaceGuard::Behind),
            "split" => Some(WorkspaceGuard::Split),
            "off" => Some(WorkspaceGuard::Off),
            _ => None,
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            WorkspaceGuard::Behind => WorkspaceGuard::Split,
            WorkspaceGuard::Split => WorkspaceGuard::Off,
            WorkspaceGuard::Off => WorkspaceGuard::Behind,
        }
    }

    pub fn is_active(self) -> bool {
        !matches!(self, WorkspaceGuard::Off)
    }
}

/// What an app-level rule matches within the target application/window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatcher {
    /// Any element click / press inside this app/window.
    #[default]
    AnyClick,
    /// Send / reply / submit / publish controls (`send_message`).
    Send,
    /// Delete / remove / clear / format controls (`delete`) and `Shift+Delete`.
    Delete,
    /// Payment / transfer / purchase controls (`payment`).
    Payment,
    /// Element controls whose name contains `keyword` (case-insensitive).
    ControlName,
    /// High-risk system shortcuts (`Alt+F4`, `Win+*`, `Ctrl+Shift+Esc`, `Shift+Delete`).
    Shortcut,
}

/// Decision enforced when an `AppRule` matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    /// Execute without prompting (never overrides password fields, Ctrl+Alt+Delete, or anti-maximize).
    Allow,
    /// Always require explicit human confirmation popup.
    #[default]
    Confirm,
    /// Hard-deny the matched action with `mode_denied`.
    Deny,
}

/// Per-application / per-window permission & optional workspace layout override.
/// Evaluated top-to-bottom; the first matching enabled rule takes precedence over global defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRule {
    pub id: String,
    pub enabled: bool,
    /// Executable file name (case-insensitive, e.g. `"WeChat.exe"`), or `"*"` / empty for any app.
    pub app: String,
    /// Optional case-insensitive substring match on the bound window title (e.g. `"收银台"`).
    pub title_contains: String,
    pub matcher: RuleMatcher,
    /// Used when `matcher == RuleMatcher::ControlName` (case-insensitive substring match).
    pub keyword: String,
    pub action: RuleAction,
    /// Optional per-app Workspace Guard override (e.g. `Split` for Paint 3D).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_guard: Option<WorkspaceGuard>,
}

impl Default for AppRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            enabled: true,
            app: "*".into(),
            title_contains: String::new(),
            matcher: RuleMatcher::AnyClick,
            keyword: String::new(),
            action: RuleAction::Confirm,
            workspace_guard: None,
        }
    }
}

impl AppRule {
    pub fn matches_target(&self, app_exe: Option<&str>, window_title: Option<&str>) -> bool {
        if !self.enabled {
            return false;
        }
        let app_filter = self.app.trim();
        if !app_filter.is_empty() && app_filter != "*" {
            let Some(exe) = app_exe.map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            let exe_base = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
            let want = app_filter.rsplit(['\\', '/']).next().unwrap_or(app_filter);
            let want_exe = if want.to_ascii_lowercase().ends_with(".exe") {
                want.to_string()
            } else {
                format!("{want}.exe")
            };
            if !exe_base.eq_ignore_ascii_case(want) && !exe_base.eq_ignore_ascii_case(&want_exe) {
                return false;
            }
        }
        let title_filter = self.title_contains.trim();
        if !title_filter.is_empty() {
            let Some(title) = window_title else {
                return false;
            };
            if !title.to_lowercase().contains(&title_filter.to_lowercase()) {
                return false;
            }
        }
        true
    }

    pub fn normalized(mut self, fallback_id: String) -> Self {
        let clean_str = |s: String, cap: usize| -> String {
            s.trim().chars().filter(|c| !c.is_control()).take(cap).collect()
        };
        self.id = clean_str(self.id, 48);
        if self.id.is_empty() {
            self.id = fallback_id;
        }
        self.app = clean_str(self.app, 128);
        if self.app.is_empty() {
            self.app = "*".into();
        }
        self.title_contains = clean_str(self.title_contains, 128);
        self.keyword = clean_str(self.keyword, 64);
        self
    }

    /// Logical equivalence ignoring `id`, `enabled`, and `action` (used for deduplicating remembered rules).
    pub fn same_scope(&self, other: &Self) -> bool {
        self.app.eq_ignore_ascii_case(&other.app)
            && self.title_contains.eq_ignore_ascii_case(&other.title_contains)
            && self.matcher == other.matcher
            && self.keyword.eq_ignore_ascii_case(&other.keyword)
    }
}

/// Local human-configured approval rules for the Safety Gate.
/// Password fields (`IsPassword == true`) and `Ctrl+Alt+Delete` are ALWAYS hard-denied
/// regardless of this policy. External MCP/LLM clients cannot weaken this policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApprovalPolicy {
    /// Require human confirmation for ordinary `#N` element clicks (`numbered_click`).
    pub confirm_normal_click: bool,
    /// Require human confirmation for Send / Reply / Submit / Publish controls (`send_message`).
    pub confirm_send: bool,
    /// Require human confirmation for Delete / Remove / Clear / Format controls & `Shift+Delete`.
    pub confirm_delete: bool,
    /// Require human confirmation for Payment / Transfer / Purchase controls (`payment`).
    pub confirm_payment: bool,
    /// Require human confirmation for high-risk shortcuts (`Alt+F4`, `Win+*`, `Ctrl+Shift+Esc`).
    pub confirm_shortcuts: bool,
    /// Extra case-insensitive element-name keywords that always require confirmation.
    pub custom_confirm_keywords: Vec<String>,
    /// Case-insensitive element-name keywords explicitly exempted from confirmation
    /// (still never bypasses password fields or anti-maximize protection).
    pub custom_allow_keywords: Vec<String>,
    /// Ordered per-app / per-window rules; first matching enabled rule overrides global defaults.
    pub app_rules: Vec<AppRule>,
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl ApprovalPolicy {
    /// Fail-closed default: confirm every `#N` click, risky categories, and risky shortcuts.
    pub fn strict() -> Self {
        Self {
            confirm_normal_click: true,
            confirm_send: true,
            confirm_delete: true,
            confirm_payment: true,
            confirm_shortcuts: true,
            custom_confirm_keywords: Vec::new(),
            custom_allow_keywords: Vec::new(),
            app_rules: Vec::new(),
        }
    }

    /// Daily ergonomic preset: allow ordinary clicks and Send/Reply (e.g. WeChat),
    /// while still confirming Payment, Delete, and high-risk shortcuts.
    pub fn balanced() -> Self {
        Self {
            confirm_normal_click: false,
            confirm_send: false,
            confirm_delete: true,
            confirm_payment: true,
            confirm_shortcuts: true,
            custom_confirm_keywords: Vec::new(),
            custom_allow_keywords: Vec::new(),
            app_rules: Vec::new(),
        }
    }

    /// First enabled matching rule's per-app Workspace Guard override, if any.
    pub fn workspace_guard_for(&self, app_exe: Option<&str>, window_title: Option<&str>) -> Option<WorkspaceGuard> {
        self.app_rules
            .iter()
            .find(|r| r.workspace_guard.is_some() && r.matches_target(app_exe, window_title))
            .and_then(|r| r.workspace_guard)
    }

    /// Sanitize keyword and rule lists (trim, drop empty, cap length & count).
    pub fn normalized(mut self) -> Self {
        fn clean(list: Vec<String>) -> Vec<String> {
            let mut out = Vec::new();
            for item in list {
                let t: String = item.trim().chars().filter(|c| !c.is_control()).take(64).collect();
                if !t.is_empty() && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(&t)) {
                    out.push(t);
                    if out.len() >= 64 {
                        break;
                    }
                }
            }
            out
        }
        self.custom_confirm_keywords = clean(self.custom_confirm_keywords);
        self.custom_allow_keywords = clean(self.custom_allow_keywords);
        let mut rules = Vec::new();
        for (i, rule) in self.app_rules.into_iter().take(128).enumerate() {
            let r = rule.normalized(format!("rule-{}", i + 1));
            if r.matcher == RuleMatcher::ControlName && r.keyword.is_empty() {
                continue;
            }
            rules.push(r);
        }
        self.app_rules = rules;
        self
    }
}

/// `[x, y, width, height]` in physical frame pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "[i32; 4]", into = "[i32; 4]")]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }
}

impl From<[i32; 4]> for Rect {
    fn from(v: [i32; 4]) -> Self {
        Rect::new(v[0], v[1], v[2], v[3])
    }
}

impl From<Rect> for [i32; 4] {
    fn from(r: Rect) -> Self {
        [r.x, r.y, r.width, r.height]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_time_ns: u64,
    pub executable: String,
    #[serde(default)]
    pub window_title: Option<String>,
}

impl ProcessIdentity {
    /// File name part of the executable (e.g. `notepad.exe`).
    pub fn exe_name(&self) -> &str {
        self.executable
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&self.executable)
    }

    pub fn same_instance(&self, pid: u32, start_time_ns: u64) -> bool {
        self.pid == pid && self.start_time_ns == start_time_ns
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pattern {
    Invoke,
    Toggle,
    Select,
    Expand,
    Value,
    Focus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxElement {
    pub ref_id: u32,
    pub role: String,
    #[serde(default)]
    pub name: Option<String>,
    pub rect: Rect,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<Pattern>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Via {
    AxInvoke,
    AxValue,
    AxFocus,
    AxToggle,
    WindowMsg,
    SendInput,
    DryRun,
    Overlay,
    Wait,
    Denied,
    Canceled,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    StaleTarget,
    NoTargetApp,
    OffTargetWindow,
    PasswordFieldBlocked,
    ElementDisabled,
    BackgroundRequiresPrivate,
    DriveConsentRequired,
    UserTakeover,
    KillSwitch,
    ApprovalCanceled,
    ApprovalTimeout,
    NoApprovalUi,
    RoiUnchangedAbort,
    BadCommand,
    ElevatedWindowBlocked,
    ModeDenied,
    WindowNotBindable,
    HookFailed,
    BackendError,
    AssertionFailed,
}

impl ErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ErrorCode::StaleTarget => "stale_target",
            ErrorCode::NoTargetApp => "no_target_app",
            ErrorCode::OffTargetWindow => "off_target_window",
            ErrorCode::PasswordFieldBlocked => "password_field_blocked",
            ErrorCode::ElementDisabled => "element_disabled",
            ErrorCode::BackgroundRequiresPrivate => "background_requires_private",
            ErrorCode::DriveConsentRequired => "drive_consent_required",
            ErrorCode::UserTakeover => "user_takeover",
            ErrorCode::KillSwitch => "kill_switch",
            ErrorCode::ApprovalCanceled => "approval_canceled",
            ErrorCode::ApprovalTimeout => "approval_timeout",
            ErrorCode::NoApprovalUi => "no_approval_ui",
            ErrorCode::RoiUnchangedAbort => "roi_unchanged_abort",
            ErrorCode::BadCommand => "bad_command",
            ErrorCode::ElevatedWindowBlocked => "elevated_window_blocked",
            ErrorCode::ModeDenied => "mode_denied",
            ErrorCode::WindowNotBindable => "window_not_bindable",
            ErrorCode::HookFailed => "hook_failed",
            ErrorCode::BackendError => "backend_error",
            ErrorCode::AssertionFailed => "assertion_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandLine {
    pub cmd_id: String,
    pub dsl: String,
    #[serde(default)]
    pub element_ref: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandBatch {
    pub batch_id: String,
    pub origin: String,
    #[serde(default = "default_true")]
    pub verify_roi: bool,
    #[serde(default = "default_true")]
    pub abort_on_unchanged: bool,
    pub lines: Vec<CommandLine>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandResult {
    pub cmd_id: String,
    pub ok: bool,
    pub via: Via,
    pub at: f64,
    #[serde(default)]
    pub roi_changed: Option<bool>,
    #[serde(default)]
    pub error_code: Option<ErrorCode>,
    #[serde(default)]
    pub message: Option<String>,
}

impl CommandResult {
    pub fn ok(cmd_id: &str, via: Via, at: f64) -> Self {
        Self {
            cmd_id: cmd_id.to_string(),
            ok: true,
            via,
            at,
            roi_changed: None,
            error_code: None,
            message: None,
        }
    }

    pub fn failed(cmd_id: &str, via: Via, code: ErrorCode, message: impl Into<String>, at: f64) -> Self {
        Self {
            cmd_id: cmd_id.to_string(),
            ok: false,
            via,
            at,
            roi_changed: None,
            error_code: Some(code),
            message: Some(message.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandResults {
    pub batch_id: String,
    pub results: Vec<CommandResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskCategory {
    SendMessage,
    Delete,
    Payment,
    Credential,
    NumberedClick,
    Shortcut,
    DriveAction,
}

impl RiskCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            RiskCategory::SendMessage => "send_message",
            RiskCategory::Delete => "delete",
            RiskCategory::Payment => "payment",
            RiskCategory::Credential => "credential",
            RiskCategory::NumberedClick => "numbered_click",
            RiskCategory::Shortcut => "shortcut",
            RiskCategory::DriveAction => "drive_action",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    AllowOnce,
    Cancel,
    Expired,
    FocusLost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRequest {
    pub confirm_id: String,
    pub cmd_id: String,
    pub summary: String,
    pub risk_category: RiskCategory,
    #[serde(default)]
    pub target_app: Option<String>,
    #[serde(default)]
    pub target_rect: Option<Rect>,
    #[serde(default)]
    pub preview_media_seq: Option<u32>,
    pub expires_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmReply {
    pub confirm_id: String,
    pub decision: Decision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputNack {
    pub reason: String,
    pub released_keys: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSource {
    DoubleEsc,
    UserTakeover,
    TrayButton,
    McpStop,
    HookFailure,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockReport {
    pub cmd_id: String,
    pub observe_ms: f64,
    pub transport_ms: f64,
    pub infer_ms: f64,
    pub gate_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_wait_ms: Option<f64>,
    pub dispatch_ms: f64,
    pub feedback_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBind {
    pub capture_scope: CaptureScope,
    #[serde(default)]
    pub target_app: Option<String>,
    #[serde(default)]
    pub target_pid: Option<u32>,
    #[serde(default)]
    pub mode: Option<Mode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionState {
    pub mode: Mode,
    pub capture_scope: CaptureScope,
    pub paused: bool,
    #[serde(default)]
    pub bound_process: Option<ProcessIdentity>,
    #[serde(default)]
    pub pause_reason: Option<String>,
    #[serde(default)]
    pub active_agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameMeta {
    pub seq: u32,
    pub width: u32,
    pub height: u32,
    pub dpi_scale: f64,
    pub capture_scope: CaptureScope,
    #[serde(default)]
    pub changed: Option<bool>,
    pub password_masked: bool,
    #[serde(default)]
    pub owner: Option<ProcessIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxQuery {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub name_contains: Option<String>,
    #[serde(default = "default_ax_max")]
    pub max_results: usize,
}

fn default_ax_max() -> usize {
    48
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxElements {
    pub generation: u32,
    #[serde(default)]
    pub owner: Option<ProcessIdentity>,
    pub elements: Vec<AxElement>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorPayload {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    HeaderTooShort,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtocolError::HeaderTooShort => write!(f, "media frame header must be at least {MEDIA_HEADER_BYTES} bytes"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// 13-byte big-endian binary media frame header (`>BdI`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameHeader {
    pub kind: u8,
    pub ts: f64,
    pub seq: u32,
}

impl FrameHeader {
    pub fn encode(&self) -> [u8; MEDIA_HEADER_BYTES] {
        let mut out = [0u8; MEDIA_HEADER_BYTES];
        out[0] = self.kind;
        out[1..9].copy_from_slice(&self.ts.to_be_bytes());
        out[9..13].copy_from_slice(&self.seq.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() < MEDIA_HEADER_BYTES {
            return Err(ProtocolError::HeaderTooShort);
        }
        let kind = bytes[0];
        let ts = f64::from_be_bytes(bytes[1..9].try_into().expect("8 bytes"));
        let seq = u32::from_be_bytes(bytes[9..13].try_into().expect("4 bytes"));
        Ok(Self { kind, ts, seq })
    }
}

/// Wire format preset for the optional local fast-executor brain (`gui_fast_run`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FastBrainFormat {
    /// Standard OpenAI `/chat/completions` format (official OpenAI or any compatible gateway).
    #[default]
    Openai,
    /// OpenCode Go subscription endpoint (`https://opencode.ai/zen/go/v1`) with required routing headers.
    OpencodeGo,
    /// DeepSeek official OpenAI-compatible endpoint (`https://api.deepseek.com/v1`).
    Deepseek,
}

impl FastBrainFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::OpencodeGo => "opencode_go",
            Self::Deepseek => "deepseek",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai-compatible" | "custom" => Some(Self::Openai),
            "opencode_go" | "opencode-go" | "opencode" => Some(Self::OpencodeGo),
            "deepseek" => Some(Self::Deepseek),
            _ => None,
        }
    }

    pub fn default_base_url(&self) -> &'static str {
        match self {
            Self::Openai => "https://api.openai.com/v1",
            Self::OpencodeGo => "https://opencode.ai/zen/go/v1",
            Self::Deepseek => "https://api.deepseek.com/v1",
        }
    }

    pub fn default_key_env(&self) -> &'static str {
        match self {
            Self::Openai => "OPENAI_API_KEY",
            Self::OpencodeGo => "OPENCODE_API_KEY",
            Self::Deepseek => "DEEPSEEK_API_KEY",
        }
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            Self::Openai => "deepseek-v4.1-flash",
            Self::OpencodeGo => "deepseek-v4.1-flash",
            Self::Deepseek => "deepseek-flash",
        }
    }
}

/// Thinking / chain-of-thought control for multimodal fast models (e.g. DeepSeek-V4.1-Flash).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingMode {
    /// Explicitly send `thinking: { type: "disabled" }` for lowest latency.
    #[default]
    Off,
    /// Explicitly send `thinking: { type: "enabled" }` (with optional token budget).
    On,
    /// Omit explicit `thinking` field (let upstream default apply; safest for strict OpenAI models).
    Auto,
}

impl ThinkingMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Auto => "auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "false" | "0" => Some(Self::Off),
            "on" | "enabled" | "true" | "1" => Some(Self::On),
            "auto" | "default" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// Thinking / reasoning effort level (`reasoning_effort` in OpenAI / DeepSeek / OpenCode Go).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingEffort {
    /// Omit explicit `reasoning_effort` (let upstream default apply).
    #[default]
    Auto,
    Low,
    Medium,
    High,
    Max,
}

impl ThinkingEffort {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" | "" => Some(Self::Auto),
            "low" | "minimal" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "max" | "xhigh" | "ultra" => Some(Self::Max),
            _ => None,
        }
    }
}

/// Local human-only configuration for the multimodal fast-executor brain (`gui_fast_run`).
/// Never writable by MCP clients and never echoed with secrets back to MCP or logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FastBrainConfig {
    pub enabled: bool,
    pub format: FastBrainFormat,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub key_env: String,
    pub thinking: ThinkingMode,
    pub thinking_effort: ThinkingEffort,
    pub thinking_budget: Option<u32>,
    pub include_image: bool,
    pub max_turns: u32,
    pub extra_headers: BTreeMap<String, String>,
}

impl Default for FastBrainConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            format: FastBrainFormat::Openai,
            base_url: FastBrainFormat::Openai.default_base_url().to_string(),
            model: "deepseek-v4.1-flash".to_string(),
            api_key: String::new(),
            key_env: FastBrainFormat::Openai.default_key_env().to_string(),
            thinking: ThinkingMode::Off,
            thinking_effort: ThinkingEffort::Medium,
            thinking_budget: None,
            include_image: true,
            max_turns: 8,
            extra_headers: BTreeMap::new(),
        }
    }
}

impl FastBrainConfig {
    pub fn normalized(mut self) -> Self {
        self.base_url = self.base_url.trim().trim_end_matches('/').to_string();
        if self.base_url.is_empty() {
            self.base_url = self.format.default_base_url().to_string();
        }
        self.model = self.model.trim().chars().filter(|c| !c.is_control()).collect();
        self.api_key = self.api_key.trim().chars().filter(|c| !c.is_control()).collect();
        self.key_env = self.key_env.trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if self.key_env.is_empty() {
            self.key_env = self.format.default_key_env().to_string();
        }
        self.thinking_budget = self.thinking_budget.filter(|&b| b > 0).map(|b| b.clamp(64, 32_768));
        self.max_turns = self.max_turns.clamp(1, 20);
        let mut clean_headers = BTreeMap::new();
        for (k, v) in self.extra_headers {
            let name: String = k
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .collect();
            let val: String = v.trim().chars().filter(|c| !c.is_control()).collect();
            if !name.is_empty() && !val.is_empty() && clean_headers.len() < 16 {
                clean_headers.insert(name, val);
            }
        }
        self.extra_headers = clean_headers;
        self
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_roundtrip() {
        let h = FrameHeader { kind: MEDIA_KIND_SCREEN_FRAME, ts: 1734567890123.456, seq: 42 };
        let bytes = h.encode();
        assert_eq!(bytes.len(), 13);
        let decoded = FrameHeader::decode(&bytes).unwrap();
        assert_eq!(decoded, h);
        assert!(FrameHeader::decode(&bytes[..12]).is_err());
    }

    #[test]
    fn rect_serializes_as_array() {
        let r = Rect::new(1, 2, 3, 4);
        assert_eq!(serde_json::to_string(&r).unwrap(), "[1,2,3,4]");
        let back: Rect = serde_json::from_str("[1,2,3,4]").unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn protocol_enums_match_schema() {
        let schema: Value = serde_json::from_str(include_str!("../../../protocol/v1/schema.json")).unwrap();
        let defs = &schema["$defs"];

        let schema_kinds: Vec<String> = defs["Envelope"]["properties"]["type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(schema_kinds, ENVELOPE_KINDS.iter().map(|s| s.to_string()).collect::<Vec<_>>());

        let branched: Vec<String> = defs["Envelope"]["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["if"]["properties"]["type"]["const"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(branched, schema_kinds);

        let schema_modes: Vec<String> = defs["Mode"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        for m in [Mode::DryRun, Mode::Background, Mode::Drive, Mode::Guide] {
            assert!(schema_modes.contains(&m.as_str().to_string()), "mode {m:?} missing in schema");
        }

        let schema_codes: Vec<String> = defs["CommandResult"]["properties"]["error_code"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        for c in [
            ErrorCode::StaleTarget,
            ErrorCode::NoTargetApp,
            ErrorCode::OffTargetWindow,
            ErrorCode::PasswordFieldBlocked,
            ErrorCode::ElementDisabled,
            ErrorCode::BackgroundRequiresPrivate,
            ErrorCode::DriveConsentRequired,
            ErrorCode::UserTakeover,
            ErrorCode::KillSwitch,
            ErrorCode::ApprovalCanceled,
            ErrorCode::ApprovalTimeout,
            ErrorCode::NoApprovalUi,
            ErrorCode::RoiUnchangedAbort,
            ErrorCode::BadCommand,
            ErrorCode::ElevatedWindowBlocked,
            ErrorCode::ModeDenied,
            ErrorCode::WindowNotBindable,
            ErrorCode::HookFailed,
            ErrorCode::BackendError,
            ErrorCode::AssertionFailed,
        ] {
            assert!(schema_codes.contains(&c.as_str().to_string()), "error code {c:?} missing in schema");
        }
    }

    #[test]
    fn command_result_omits_nulls() {
        let r = CommandResult::ok("c1", Via::DryRun, 1.5);
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("error_code").is_none() || v["error_code"].is_null());
        let parsed: CommandResult = serde_json::from_value(serde_json::json!({
            "cmd_id": "c1", "ok": true, "via": "dry-run", "at": 1.5, "error_code": null, "message": null, "roi_changed": null
        }))
        .unwrap();
        assert!(parsed.ok);
    }
}
