//! Deterministic local Safety Gate, Held-key tracking and kill-switch detection.
//!
//! None of these rules can be overridden by an LLM: every command reaching the OS
//! backend must pass through [`evaluate`].

use std::time::{Duration, Instant};

use autogui_dsl::{Command, Key, KeyCombo, Modifier, NamedKey};
use autogui_protocol::{
    ApprovalPolicy, CaptureScope, ErrorCode, Mode, RiskCategory, RuleAction, RuleMatcher,
};

#[derive(Debug, Clone)]
pub struct GateContext<'a> {
    pub mode: Mode,
    pub capture_scope: CaptureScope,
    pub drive_consent: bool,
    /// When true (Workspace Guard active), block maximize/fullscreen buttons and shortcuts.
    pub prevent_maximize: bool,
    /// Local human-configured approval policy (defaults to strict / fail-closed).
    pub approval_policy: ApprovalPolicy,
    /// Bound target executable file name (e.g. `"WeChat.exe"`) for per-app rules.
    pub target_app_exe: Option<&'a str>,
    /// Bound target window title (e.g. `"收银台 - Edge"`) for per-window rules.
    pub target_window_title: Option<&'a str>,
    /// Whether a private target process/window is currently bound.
    pub bound: bool,
    /// For coordinate commands in background mode: whether the point belongs to the bound target.
    pub point_in_target: Option<bool>,
    /// Metadata for the element referenced by the command, if it exists in the current AX generation.
    pub target_element: Option<&'a autogui_protocol::AxElement>,
    pub target_is_password: bool,
    pub target_enabled: bool,
}

impl<'a> GateContext<'a> {
    pub fn new(mode: Mode, capture_scope: CaptureScope, drive_consent: bool) -> Self {
        Self {
            mode,
            capture_scope,
            drive_consent,
            prevent_maximize: false,
            approval_policy: ApprovalPolicy::strict(),
            target_app_exe: None,
            target_window_title: None,
            bound: false,
            point_in_target: None,
            target_element: None,
            target_is_password: false,
            target_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyVerdict {
    Allow,
    RequireConfirm(RiskCategory),
    Deny { code: ErrorCode, reason: String },
}

impl SafetyVerdict {
    pub fn deny(code: ErrorCode, reason: impl Into<String>) -> Self {
        SafetyVerdict::Deny { code, reason: reason.into() }
    }
}

/// Classify a human-readable element name into a high-risk category, if any.
/// Order matters: the most severe category wins.
pub fn classify_element_name(name: Option<&str>) -> Option<RiskCategory> {
    let lower = name?.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    const PAYMENT: &[&str] = &[
        "pay", "buy", "purchase", "checkout", "place order", "transfer", "donate", "支付", "付款",
        "购买", "下单", "转账", "充值",
    ];
    const DELETE: &[&str] = &[
        "delete", "remove", "erase", "trash", "format", "reset", "删除", "移除", "清空", "格式化",
    ];
    const SEND: &[&str] = &[
        "send", "submit", "publish", "reply", "share", "tweet", "post", "发送", "提交", "发布",
        "回复", "转发",
    ];
    let has = |list: &[&str]| list.iter().any(|w| lower.contains(w));
    if has(PAYMENT) {
        Some(RiskCategory::Payment)
    } else if has(DELETE) {
        Some(RiskCategory::Delete)
    } else if has(SEND) {
        Some(RiskCategory::SendMessage)
    } else {
        None
    }
}

fn matches_any_keyword(name: Option<&str>, keywords: &[String]) -> bool {
    if keywords.is_empty() {
        return false;
    }
    let Some(raw) = name else { return false };
    let lower = raw.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    keywords.iter().any(|k| {
        let kw = k.trim().to_lowercase();
        !kw.is_empty() && lower.contains(&kw)
    })
}

/// Detect window maximize / fullscreen UI controls that would cover the user's active workspace.
pub fn is_maximize_control(role: &str, name: Option<&str>) -> bool {
    let role_lower = role.trim().to_ascii_lowercase();
    if !matches!(role_lower.as_str(), "button" | "menuitem" | "splitbutton") {
        return false;
    }
    let Some(raw) = name else { return false };
    let lower = raw.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    // Avoid blocking "Exit full screen" / "退出全屏" / "Restore".
    if lower.contains("exit") || lower.contains("退出") || lower.contains("unmaximize") || lower.contains("取消全屏") {
        return false;
    }
    lower == "maximize"
        || lower == "最大化"
        || lower.starts_with("maximize ")
        || lower.starts_with("最大化")
        || lower == "full screen"
        || lower == "fullscreen"
        || lower == "全屏"
        || lower.contains("enter full screen")
        || lower.contains("enter fullscreen")
        || lower.contains("进入全屏")
        || lower.contains("全屏显示")
}

fn is_maximize_combo(combo: &KeyCombo) -> bool {
    match combo.key.as_ref() {
        // Win+Up maximizes the active window on Windows.
        Some(Key::Named(NamedKey::Up)) if combo.has_modifier(Modifier::Win) => true,
        // F11 toggles browser fullscreen.
        Some(Key::Named(NamedKey::F(11))) if combo.modifiers.is_empty() => true,
        _ => false,
    }
}

/// Evaluate a parsed command against the safety policy for the given session state.
pub fn evaluate(cmd: &Command, ctx: &GateContext<'_>) -> SafetyVerdict {
    if matches!(cmd, Command::Wait { .. }) {
        return SafetyVerdict::Allow;
    }

    if ctx.mode == Mode::Guide {
        return SafetyVerdict::deny(ErrorCode::ModeDenied, "guide mode is read-only; input commands are rejected");
    }

    let background = ctx.mode == Mode::Background;
    let drive = ctx.mode == Mode::Drive;

    if drive && !ctx.drive_consent {
        return SafetyVerdict::deny(
            ErrorCode::DriveConsentRequired,
            "drive mode requires explicit local consent (start with --allow-drive)",
        );
    }

    // Element-targeted commands: shared checks first.
    if let Some(ref_id) = cmd.element_ref() {
        if ctx.target_element.is_none() {
            return SafetyVerdict::deny(
                ErrorCode::StaleTarget,
                format!("element #{ref_id} is not in the current AX generation"),
            );
        }
        if ctx.target_is_password {
            return SafetyVerdict::deny(
                ErrorCode::PasswordFieldBlocked,
                format!("element #{ref_id} is a password field"),
            );
        }
        if !ctx.target_enabled {
            return SafetyVerdict::deny(ErrorCode::ElementDisabled, format!("element #{ref_id} is disabled"));
        }
        if background {
            if !ctx.bound {
                return SafetyVerdict::deny(ErrorCode::NoTargetApp, "background mode requires a bound private target");
            }
            if ctx.capture_scope != CaptureScope::Private {
                return SafetyVerdict::deny(
                    ErrorCode::BackgroundRequiresPrivate,
                    "background mode requires private capture scope",
                );
            }
        }
    }

    match cmd {
        Command::Wait { .. } => SafetyVerdict::Allow,
        Command::PressElement { .. } | Command::ClickElement { .. } => {
            if ctx.prevent_maximize {
                if let Some(el) = ctx.target_element {
                    if is_maximize_control(&el.role, el.name.as_deref()) {
                        return SafetyVerdict::deny(
                            ErrorCode::ModeDenied,
                            "workspace guard blocks maximizing/fullscreening the target window (switch Workspace Guard to Off in Companion if intended)",
                        );
                    }
                }
            }
            let name = ctx.target_element.and_then(|e| e.name.as_deref());
            let policy = &ctx.approval_policy;
            let classified = classify_element_name(name);
            // 1. Ordered per-app / per-window rules (first matching enabled rule wins).
            if let Some(verdict) = eval_app_rules_for_click(ctx, name, classified) {
                return verdict;
            }
            // 2. Legacy global custom confirm keywords always require confirmation.
            if matches_any_keyword(name, &policy.custom_confirm_keywords) {
                return SafetyVerdict::RequireConfirm(classified.unwrap_or(RiskCategory::NumberedClick));
            }
            // 3. Legacy global custom allowlist exempts matching controls from confirmation
            //    (password fields and anti-maximize were already enforced above).
            if matches_any_keyword(name, &policy.custom_allow_keywords) {
                return SafetyVerdict::Allow;
            }
            // 4. Built-in risk categories and ordinary element clicks follow the global default policy.
            match classified {
                Some(RiskCategory::Payment) => {
                    if policy.confirm_payment {
                        SafetyVerdict::RequireConfirm(RiskCategory::Payment)
                    } else {
                        SafetyVerdict::Allow
                    }
                }
                Some(RiskCategory::Delete) => {
                    if policy.confirm_delete {
                        SafetyVerdict::RequireConfirm(RiskCategory::Delete)
                    } else {
                        SafetyVerdict::Allow
                    }
                }
                Some(RiskCategory::SendMessage) => {
                    if policy.confirm_send {
                        SafetyVerdict::RequireConfirm(RiskCategory::SendMessage)
                    } else {
                        SafetyVerdict::Allow
                    }
                }
                Some(other) => SafetyVerdict::RequireConfirm(other),
                None => {
                    if policy.confirm_normal_click {
                        SafetyVerdict::RequireConfirm(RiskCategory::NumberedClick)
                    } else {
                        SafetyVerdict::Allow
                    }
                }
            }
        }
        Command::TypeElement { .. } => SafetyVerdict::Allow,
        Command::FocusElement { .. } => SafetyVerdict::Allow,

        Command::Scroll { .. } => {
            if background {
                if !ctx.bound {
                    return SafetyVerdict::deny(ErrorCode::NoTargetApp, "background scroll requires a bound target");
                }
                if ctx.capture_scope != CaptureScope::Private {
                    return SafetyVerdict::deny(
                        ErrorCode::BackgroundRequiresPrivate,
                        "background scroll requires private capture scope",
                    );
                }
                if ctx.point_in_target != Some(true) {
                    return SafetyVerdict::deny(
                        ErrorCode::OffTargetWindow,
                        "scroll coordinates are not inside the bound target window",
                    );
                }
                SafetyVerdict::Allow
            } else {
                SafetyVerdict::Allow
            }
        }
        Command::Click { .. }
        | Command::Move { .. }
        | Command::Drag { .. }
        | Command::MouseDown { .. }
        | Command::MouseUp { .. }
        | Command::Stroke { .. } => {
            if background {
                return SafetyVerdict::deny(
                    ErrorCode::ModeDenied,
                    "coordinate pointer input requires drive mode; enable Allow Drive mode in the companion tray/panel or use press #N in background mode",
                );
            }
            SafetyVerdict::Allow
        }
        Command::TypeText { .. } => {
            if background {
                return SafetyVerdict::deny(
                    ErrorCode::ModeDenied,
                    "focused typing requires drive mode; use type #N \"...\" in background mode",
                );
            }
            SafetyVerdict::Allow
        }
        Command::PressKey { combo } => {
            if background {
                return SafetyVerdict::deny(
                    ErrorCode::ModeDenied,
                    "key input requires drive mode; use press #N in background mode",
                );
            }
            if ctx.prevent_maximize && is_maximize_combo(combo) {
                return SafetyVerdict::deny(
                    ErrorCode::ModeDenied,
                    "workspace guard blocks maximize/fullscreen shortcuts (Win+Up, F11)",
                );
            }
            classify_combo(combo, ctx)
        }
        Command::KeyDown { combo } | Command::KeyUp { combo } => {
            if background {
                return SafetyVerdict::deny(ErrorCode::ModeDenied, "key input requires drive mode");
            }
            if ctx.prevent_maximize && is_maximize_combo(combo) {
                return SafetyVerdict::deny(
                    ErrorCode::ModeDenied,
                    "workspace guard blocks maximize/fullscreen shortcuts (Win+Up, F11)",
                );
            }
            classify_combo(combo, ctx)
        }
    }
}

fn eval_app_rules_for_click(
    ctx: &GateContext<'_>,
    name: Option<&str>,
    classified: Option<RiskCategory>,
) -> Option<SafetyVerdict> {
    let name_lower = name.map(|s| s.trim().to_lowercase()).unwrap_or_default();
    for rule in &ctx.approval_policy.app_rules {
        if !rule.matches_target(ctx.target_app_exe, ctx.target_window_title) {
            continue;
        }
        let matched = match rule.matcher {
            RuleMatcher::AnyClick => true,
            RuleMatcher::Send => classified == Some(RiskCategory::SendMessage),
            RuleMatcher::Delete => classified == Some(RiskCategory::Delete),
            RuleMatcher::Payment => classified == Some(RiskCategory::Payment),
            RuleMatcher::ControlName => {
                let kw = rule.keyword.trim().to_lowercase();
                !kw.is_empty() && !name_lower.is_empty() && name_lower.contains(&kw)
            }
            RuleMatcher::Shortcut => false,
        };
        if !matched {
            continue;
        }
        let category = classified.unwrap_or(RiskCategory::NumberedClick);
        return Some(match rule.action {
            RuleAction::Allow => SafetyVerdict::Allow,
            RuleAction::Confirm => SafetyVerdict::RequireConfirm(category),
            RuleAction::Deny => SafetyVerdict::deny(
                ErrorCode::ModeDenied,
                format!("blocked by local app rule '{}' ({})", rule.id, rule.app),
            ),
        });
    }
    None
}

fn eval_app_rules_for_shortcut(ctx: &GateContext<'_>, is_delete_shortcut: bool) -> Option<SafetyVerdict> {
    for rule in &ctx.approval_policy.app_rules {
        if !rule.matches_target(ctx.target_app_exe, ctx.target_window_title) {
            continue;
        }
        let matched = match rule.matcher {
            RuleMatcher::Shortcut => true,
            RuleMatcher::Delete => is_delete_shortcut,
            _ => false,
        };
        if !matched {
            continue;
        }
        let category = if is_delete_shortcut {
            RiskCategory::Delete
        } else {
            RiskCategory::Shortcut
        };
        return Some(match rule.action {
            RuleAction::Allow => SafetyVerdict::Allow,
            RuleAction::Confirm => SafetyVerdict::RequireConfirm(category),
            RuleAction::Deny => SafetyVerdict::deny(
                ErrorCode::ModeDenied,
                format!("blocked by local app rule '{}' ({})", rule.id, rule.app),
            ),
        });
    }
    None
}

fn classify_combo(combo: &KeyCombo, ctx: &GateContext<'_>) -> SafetyVerdict {
    let policy = &ctx.approval_policy;
    let key = combo.key.as_ref();
    let is_named = |n: NamedKey| matches!(key, Some(Key::Named(k)) if *k == n);

    if is_named(NamedKey::Delete) && combo.has_modifier(Modifier::Ctrl) && combo.has_modifier(Modifier::Alt) {
        return SafetyVerdict::deny(ErrorCode::ModeDenied, "ctrl+alt+delete cannot be injected");
    }
    if is_named(NamedKey::Delete) && combo.has_modifier(Modifier::Shift) {
        if let Some(v) = eval_app_rules_for_shortcut(ctx, true) {
            return v;
        }
        return if policy.confirm_delete {
            SafetyVerdict::RequireConfirm(RiskCategory::Delete)
        } else {
            SafetyVerdict::Allow
        };
    }
    let is_risky_shortcut = (is_named(NamedKey::F(4)) && combo.has_modifier(Modifier::Alt))
        || combo.has_modifier(Modifier::Win)
        || (is_named(NamedKey::Escape) && combo.has_modifier(Modifier::Ctrl) && combo.has_modifier(Modifier::Shift));
    if is_risky_shortcut {
        if let Some(v) = eval_app_rules_for_shortcut(ctx, false) {
            return v;
        }
        return if policy.confirm_shortcuts {
            SafetyVerdict::RequireConfirm(RiskCategory::Shortcut)
        } else {
            SafetyVerdict::Allow
        };
    }
    SafetyVerdict::Allow
}

/// Labels of the keys represented by a combo (modifiers first, then the main key).
/// For a hold-combo with `key: None` only modifiers are returned.
pub fn combo_labels(combo: &KeyCombo) -> Vec<String> {
    let mut out: Vec<String> = combo.modifiers.iter().map(|m| m.as_str().to_string()).collect();
    if let Some(k) = &combo.key {
        out.push(k.as_str());
    }
    out
}

/// Tracks keys/buttons currently held down so they can always be released on abort.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeldState {
    keys: Vec<String>,
}

const MAX_HELD: usize = 32;

impl HeldState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a key as held. Returns `true` if it was newly added.
    pub fn key_down(&mut self, name: &str) -> bool {
        if name.is_empty() || self.keys.iter().any(|k| k == name) {
            return false;
        }
        if self.keys.len() >= MAX_HELD {
            return false;
        }
        self.keys.push(name.to_string());
        true
    }

    /// Remove a held key. Returns `true` if it was held.
    pub fn key_up(&mut self, name: &str) -> bool {
        if let Some(pos) = self.keys.iter().position(|k| k == name) {
            self.keys.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn held(&self) -> Vec<String> {
        self.keys.clone()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Clear all held state and return everything that must be released.
    pub fn release_all(&mut self) -> Vec<String> {
        std::mem::take(&mut self.keys)
    }
}

/// Detects a double-Esc (two genuine key-downs within `window`, default 1s).
#[derive(Debug, Clone)]
pub struct KillSwitchDetector {
    window: Duration,
    last_esc: Option<Instant>,
}

impl Default for KillSwitchDetector {
    fn default() -> Self {
        Self::new(Duration::from_secs(1))
    }
}

impl KillSwitchDetector {
    pub fn new(window: Duration) -> Self {
        Self { window, last_esc: None }
    }

    /// Feed a key-down event. Injected events (our own `SendInput`) never trigger the kill switch.
    pub fn on_key_down(&mut self, key_label: &str, injected: bool, now: Instant) -> bool {
        if injected || !key_label.eq_ignore_ascii_case("esc") {
            return false;
        }
        let triggered = match self.last_esc {
            Some(prev) => now.saturating_duration_since(prev) <= self.window,
            None => false,
        };
        self.last_esc = if triggered { None } else { Some(now) };
        triggered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use autogui_dsl::parse_line;
    use autogui_protocol::{AxElement, Pattern, Rect};

    fn element(name: &str) -> AxElement {
        AxElement {
            ref_id: 1,
            role: "Button".into(),
            name: Some(name.into()),
            rect: Rect::new(0, 0, 10, 10),
            enabled: true,
            patterns: vec![Pattern::Invoke],
        }
    }

    fn ctx_with<'a>(mode: Mode, el: Option<&'a AxElement>) -> GateContext<'a> {
        let mut ctx = GateContext::new(mode, CaptureScope::Private, true);
        ctx.bound = true;
        ctx.target_element = el;
        ctx.target_is_password = false;
        ctx.target_enabled = el.map(|e| e.enabled).unwrap_or(true);
        ctx
    }

    #[test]
    fn guide_rejects_all_input() {
        let el = element("OK");
        let ctx = ctx_with(Mode::Guide, Some(&el));
        assert!(matches!(evaluate(&parse_line("press #1").unwrap(), &ctx), SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }));
        assert!(matches!(evaluate(&parse_line("move 1 1").unwrap(), &ctx), SafetyVerdict::Deny { .. }));
        assert_eq!(evaluate(&parse_line("wait 10").unwrap(), &ctx), SafetyVerdict::Allow);
    }

    #[test]
    fn drive_requires_consent() {
        let mut ctx = ctx_with(Mode::Drive, None);
        ctx.drive_consent = false;
        let v = evaluate(&parse_line("click 10 10").unwrap(), &ctx);
        assert!(matches!(v, SafetyVerdict::Deny { code: ErrorCode::DriveConsentRequired, .. }));
        ctx.drive_consent = true;
        assert_eq!(evaluate(&parse_line("click 10 10").unwrap(), &ctx), SafetyVerdict::Allow);
    }

    #[test]
    fn background_requires_private_bound_target() {
        let el = element("Save");
        let mut ctx = ctx_with(Mode::Background, Some(&el));
        ctx.capture_scope = CaptureScope::Screen;
        let v = evaluate(&parse_line("type #1 \"x\"").unwrap(), &ctx);
        assert!(matches!(v, SafetyVerdict::Deny { code: ErrorCode::BackgroundRequiresPrivate, .. }));

        let mut ctx = ctx_with(Mode::Background, Some(&el));
        ctx.bound = false;
        assert!(matches!(
            evaluate(&parse_line("press #1").unwrap(), &ctx),
            SafetyVerdict::Deny { code: ErrorCode::NoTargetApp, .. }
        ));

        let ctx = ctx_with(Mode::Background, Some(&el));
        let v = evaluate(&parse_line("click 10 10").unwrap(), &ctx);
        assert!(matches!(v, SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }));
    }

    #[test]
    fn element_actions_require_confirm_and_prioritize_risk() {
        let save = element("Save file");
        let ctx = ctx_with(Mode::Background, Some(&save));
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &ctx),
            SafetyVerdict::RequireConfirm(RiskCategory::NumberedClick)
        );
        assert_eq!(evaluate(&parse_line("type #1 \"hello\"").unwrap(), &ctx), SafetyVerdict::Allow);
        assert_eq!(evaluate(&parse_line("focus #1").unwrap(), &ctx), SafetyVerdict::Allow);

        let send = element("Send message");
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &ctx_with(Mode::Background, Some(&send))),
            SafetyVerdict::RequireConfirm(RiskCategory::SendMessage)
        );
        let delete = element("Delete permanently");
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &ctx_with(Mode::Background, Some(&delete))),
            SafetyVerdict::RequireConfirm(RiskCategory::Delete)
        );
        let pay = element("Pay now");
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &ctx_with(Mode::Background, Some(&pay))),
            SafetyVerdict::RequireConfirm(RiskCategory::Payment)
        );
        let zh_send = element("发送消息");
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &ctx_with(Mode::Background, Some(&zh_send))),
            SafetyVerdict::RequireConfirm(RiskCategory::SendMessage)
        );
    }

    #[test]
    fn password_fields_are_always_denied() {
        let el = element("Password");
        for line in ["press #1", "click #1", "focus #1", "type #1 \"x\""] {
            let mut ctx = ctx_with(Mode::Background, Some(&el));
            ctx.target_is_password = true;
            let v = evaluate(&parse_line(line).unwrap(), &ctx);
            assert!(
                matches!(v, SafetyVerdict::Deny { code: ErrorCode::PasswordFieldBlocked, .. }),
                "{line} -> {v:?}"
            );
        }
    }

    #[test]
    fn stale_and_disabled_targets_are_denied() {
        let el = element("OK");
        let ctx = ctx_with(Mode::Background, None);
        assert!(matches!(
            evaluate(&parse_line("press #1").unwrap(), &ctx),
            SafetyVerdict::Deny { code: ErrorCode::StaleTarget, .. }
        ));
        let mut disabled = el.clone();
        disabled.enabled = false;
        let ctx = ctx_with(Mode::Background, Some(&disabled));
        assert!(matches!(
            evaluate(&parse_line("press #1").unwrap(), &ctx),
            SafetyVerdict::Deny { code: ErrorCode::ElementDisabled, .. }
        ));
    }

    #[test]
    fn high_risk_shortcuts_need_confirmation() {
        let ctx = ctx_with(Mode::Drive, None);
        assert_eq!(
            evaluate(&parse_line("press shift+delete").unwrap(), &ctx),
            SafetyVerdict::RequireConfirm(RiskCategory::Delete)
        );
        assert_eq!(
            evaluate(&parse_line("press alt+f4").unwrap(), &ctx),
            SafetyVerdict::RequireConfirm(RiskCategory::Shortcut)
        );
        assert_eq!(
            evaluate(&parse_line("press win+r").unwrap(), &ctx),
            SafetyVerdict::RequireConfirm(RiskCategory::Shortcut)
        );
        assert_eq!(evaluate(&parse_line("press ctrl+s").unwrap(), &ctx), SafetyVerdict::Allow);
        assert_eq!(evaluate(&parse_line("press enter").unwrap(), &ctx), SafetyVerdict::Allow);
        assert!(matches!(
            evaluate(&parse_line("press ctrl+alt+delete").unwrap(), &ctx),
            SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }
        ));
    }

    #[test]
    fn background_scroll_checks_target_ownership() {
        let ctx = GateContext::new(Mode::Background, CaptureScope::Private, true);
        let mut ctx = ctx;
        ctx.bound = true;
        let cmd = parse_line("scroll 100 100 0 -100").unwrap();
        assert!(matches!(
            evaluate(&cmd, &ctx),
            SafetyVerdict::Deny { code: ErrorCode::OffTargetWindow, .. }
        ));
        ctx.point_in_target = Some(false);
        assert!(matches!(
            evaluate(&cmd, &ctx),
            SafetyVerdict::Deny { code: ErrorCode::OffTargetWindow, .. }
        ));
        ctx.point_in_target = Some(true);
        assert_eq!(evaluate(&cmd, &ctx), SafetyVerdict::Allow);
    }

    #[test]
    fn held_state_tracks_and_releases() {
        let mut held = HeldState::new();
        assert!(held.key_down("ctrl"));
        assert!(!held.key_down("ctrl"));
        assert!(held.key_down("shift"));
        assert_eq!(held.held(), vec!["ctrl".to_string(), "shift".to_string()]);
        assert!(held.key_up("ctrl"));
        assert!(!held.key_up("ctrl"));
        assert_eq!(held.release_all(), vec!["shift".to_string()]);
        assert!(held.is_empty());
    }

    #[test]
    fn double_esc_requires_two_genuine_presses_within_window() {
        let mut det = KillSwitchDetector::new(Duration::from_secs(1));
        let t0 = Instant::now();
        // Injected events never count.
        assert!(!det.on_key_down("esc", true, t0));
        // First genuine press: armed, not triggered.
        assert!(!det.on_key_down("esc", false, t0 + Duration::from_millis(100)));
        // Second genuine press 200ms later: triggers.
        assert!(det.on_key_down("esc", false, t0 + Duration::from_millis(300)));
        // Resets after trigger: the next press arms again.
        assert!(!det.on_key_down("esc", false, t0 + Duration::from_millis(900)));
        // Too slow (1.6s later): does not trigger, re-arms instead.
        assert!(!det.on_key_down("esc", false, t0 + Duration::from_millis(2500)));
        assert!(!det.on_key_down("a", false, t0 + Duration::from_millis(2550)));
        // Another Esc 100ms after the previous one triggers again.
        assert!(det.on_key_down("esc", false, t0 + Duration::from_millis(2600)));
    }

    #[test]
    fn combo_labels_lists_modifiers_and_key() {
        let cmd = parse_line("keydown ctrl+shift+a").unwrap();
        match cmd {
            Command::KeyDown { combo } => assert_eq!(combo_labels(&combo), vec!["ctrl", "shift", "a"]),
            _ => panic!(),
        }
    }

    #[test]
    fn workspace_guard_blocks_maximize_controls_and_shortcuts() {
        let max_btn = element("Maximize");
        let zh_max = element("最大化");
        let exit_fs = element("Exit full screen");
        let mut ctx = ctx_with(Mode::Background, Some(&max_btn));
        ctx.prevent_maximize = true;
        assert!(matches!(
            evaluate(&parse_line("press #1").unwrap(), &ctx),
            SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }
        ));
        ctx.target_element = Some(&zh_max);
        assert!(matches!(
            evaluate(&parse_line("press #1").unwrap(), &ctx),
            SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }
        ));
        // Exiting full screen is still allowed (requires normal confirm).
        ctx.target_element = Some(&exit_fs);
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &ctx),
            SafetyVerdict::RequireConfirm(RiskCategory::NumberedClick)
        );
        // Drive shortcuts Win+Up and F11 blocked when prevent_maximize is active.
        let mut drive_ctx = ctx_with(Mode::Drive, None);
        drive_ctx.prevent_maximize = true;
        assert!(matches!(
            evaluate(&parse_line("press win+up").unwrap(), &drive_ctx),
            SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }
        ));
        assert!(matches!(
            evaluate(&parse_line("press f11").unwrap(), &drive_ctx),
            SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }
        ));
        // Allowed when Workspace Guard is off.
        drive_ctx.prevent_maximize = false;
        assert_eq!(evaluate(&parse_line("press f11").unwrap(), &drive_ctx), SafetyVerdict::Allow);
    }

    #[test]
    fn custom_approval_policy_controls_categories_and_keywords() {
        let normal = element("Open tab");
        let send = element("发送");
        let delete = element("删除文件");
        let pay = element("立即支付");
        let custom = element("导出客户数据");
        let allow_del = element("移除草稿");
        let pw = element("Password");

        let mut policy = ApprovalPolicy::balanced();
        policy.custom_confirm_keywords = vec!["导出客户".into()];
        policy.custom_allow_keywords = vec!["移除草稿".into()];

        fn make_ctx<'a>(el: &'a AxElement, policy: &ApprovalPolicy, is_pw: bool) -> GateContext<'a> {
            let mut c = ctx_with(Mode::Background, Some(el));
            c.approval_policy = policy.clone();
            c.target_is_password = is_pw;
            c
        }

        // Balanced allows ordinary clicks and WeChat "发送".
        assert_eq!(evaluate(&parse_line("press #1").unwrap(), &make_ctx(&normal, &policy, false)), SafetyVerdict::Allow);
        assert_eq!(evaluate(&parse_line("press #1").unwrap(), &make_ctx(&send, &policy, false)), SafetyVerdict::Allow);
        // Balanced still confirms Delete & Payment.
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &make_ctx(&delete, &policy, false)),
            SafetyVerdict::RequireConfirm(RiskCategory::Delete)
        );
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &make_ctx(&pay, &policy, false)),
            SafetyVerdict::RequireConfirm(RiskCategory::Payment)
        );
        // Custom confirm keyword triggers confirmation even when normal clicks are allowed.
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &make_ctx(&custom, &policy, false)),
            SafetyVerdict::RequireConfirm(RiskCategory::NumberedClick)
        );
        // Custom allow keyword exempts a matching delete-like button.
        assert_eq!(evaluate(&parse_line("press #1").unwrap(), &make_ctx(&allow_del, &policy, false)), SafetyVerdict::Allow);
        // Password fields are ALWAYS denied, even if listed in custom_allow_keywords.
        let mut pw_ctx = make_ctx(&pw, &policy, true);
        pw_ctx.approval_policy.custom_allow_keywords.push("password".into());
        assert!(matches!(
            evaluate(&parse_line("press #1").unwrap(), &pw_ctx),
            SafetyVerdict::Deny { code: ErrorCode::PasswordFieldBlocked, .. }
        ));
    }

    #[test]
    fn per_app_and_window_title_rules_override_global_defaults() {
        use autogui_protocol::AppRule;

        let send_btn = element("发送");
        let link_btn = element("查看详情");
        let pay_btn = element("立即支付");

        let mut policy = ApprovalPolicy::strict();
        policy.app_rules = vec![
            // Rule 1: WeChat Send -> Allow
            AppRule {
                id: "r-wechat".into(),
                enabled: true,
                app: "WeChat.exe".into(),
                title_contains: String::new(),
                matcher: RuleMatcher::Send,
                keyword: String::new(),
                action: RuleAction::Allow,
                workspace_guard: None,
            },
            // Rule 2: Browser checkout page -> Confirm any click (higher priority than Rule 3)
            AppRule {
                id: "r-edge-pay".into(),
                enabled: true,
                app: "msedge.exe".into(),
                title_contains: "收银台".into(),
                matcher: RuleMatcher::AnyClick,
                keyword: String::new(),
                action: RuleAction::Confirm,
                workspace_guard: None,
            },
            // Rule 3: Browser ordinary browsing -> Allow any click
            AppRule {
                id: "r-edge-any".into(),
                enabled: true,
                app: "msedge.exe".into(),
                title_contains: String::new(),
                matcher: RuleMatcher::AnyClick,
                keyword: String::new(),
                action: RuleAction::Allow,
                workspace_guard: None,
            },
            // Rule 4: Explicit Deny on a sensitive app
            AppRule {
                id: "r-deny-pay".into(),
                enabled: true,
                app: "Finance.exe".into(),
                title_contains: String::new(),
                matcher: RuleMatcher::Payment,
                keyword: String::new(),
                action: RuleAction::Deny,
                workspace_guard: None,
            },
        ];

        // WeChat Send is allowed, even though global policy is strict.
        let mut wx = ctx_with(Mode::Background, Some(&send_btn));
        wx.approval_policy = policy.clone();
        wx.target_app_exe = Some("WeChat.exe");
        wx.target_window_title = Some("微信");
        assert_eq!(evaluate(&parse_line("press #1").unwrap(), &wx), SafetyVerdict::Allow);

        // Outlook Send still hits global strict default -> Confirm.
        let mut mail = ctx_with(Mode::Background, Some(&send_btn));
        mail.approval_policy = policy.clone();
        mail.target_app_exe = Some("OUTLOOK.EXE");
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &mail),
            SafetyVerdict::RequireConfirm(RiskCategory::SendMessage)
        );

        // Edge normal page -> Allow; Edge "收银台" page -> Confirm (Rule 2 precedes Rule 3).
        let mut edge_ok = ctx_with(Mode::Background, Some(&link_btn));
        edge_ok.approval_policy = policy.clone();
        edge_ok.target_app_exe = Some("msedge.exe");
        edge_ok.target_window_title = Some("GitHub - Edge");
        assert_eq!(evaluate(&parse_line("press #1").unwrap(), &edge_ok), SafetyVerdict::Allow);

        edge_ok.target_window_title = Some("支付宝收银台 - Edge");
        assert_eq!(
            evaluate(&parse_line("press #1").unwrap(), &edge_ok),
            SafetyVerdict::RequireConfirm(RiskCategory::NumberedClick)
        );

        // Finance.exe payment -> Deny.
        let mut fin = ctx_with(Mode::Background, Some(&pay_btn));
        fin.approval_policy = policy;
        fin.target_app_exe = Some("Finance.exe");
        assert!(matches!(
            evaluate(&parse_line("press #1").unwrap(), &fin),
            SafetyVerdict::Deny { code: ErrorCode::ModeDenied, .. }
        ));
    }
}
