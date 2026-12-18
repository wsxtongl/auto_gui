use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use autogui_core::{
    ActLine, Alert, ApprovalHub, ClockRecorder, FakeBackend, FakeElement, FakeState, OcrLine, PointStrategy, Session,
    SessionConfig, StepKind, VlmConfig, WorkflowStep,
};
use autogui_protocol::{
    CaptureScope, Decision, ErrorCode, Mode, Pattern, Rect, RiskCategory, SessionBind, StopSource, Via,
};

fn line(id: &str, dsl: &str) -> ActLine {
    ActLine { cmd_id: id.to_string(), dsl: dsl.to_string() }
}

fn bind_req(app: &str, mode: Mode) -> SessionBind {
    SessionBind {
        capture_scope: CaptureScope::Private,
        target_app: Some(app.to_string()),
        target_pid: None,
        mode: Some(mode),
    }
}

/// Background thread that answers `count` confirmations with `decision`.
fn approve_n(hub: Arc<ApprovalHub>, count: usize, decision: Decision) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut handled = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        while handled < count {
            assert!(Instant::now() < deadline, "approver timed out waiting for confirmations");
            let pending = hub.pending();
            if let Some(req) = pending.first() {
                if hub.reply(&req.confirm_id, decision) {
                    handled += 1;
                }
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
    })
}

fn shared_of(fake: &FakeBackend) -> Arc<std::sync::Mutex<FakeState>> {
    fake.shared()
}

fn background_session(hub: Option<Arc<ApprovalHub>>) -> (Session, Arc<std::sync::Mutex<FakeState>>) {
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    let cfg = SessionConfig::new()
        .mode(Mode::Background)
        .capture_scope(CaptureScope::Private)
        .approval_hub(hub)
        .roi_delays_ms([0, 0]);
    let mut s = Session::new(Box::new(fake), cfg);
    let st = s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();
    assert_eq!(st.bound_process.as_ref().unwrap().pid, 4242);
    (s, shared)
}

#[test]
fn dry_run_is_default_and_never_injects() {
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    let mut s = Session::new(Box::new(fake), SessionConfig::new().roi_delays_ms([0, 0]));
    assert_eq!(s.state().mode, Mode::DryRun);

    let st = s.bind(bind_req("FixtureApp.exe", Mode::DryRun)).unwrap();
    assert_eq!(st.bound_process.as_ref().unwrap().pid, 4242);
    let obs = s.observe(true, true, 64, true).unwrap();
    assert_eq!(obs.ax.as_ref().unwrap().elements.len(), 7);
    assert!(obs.frame.is_some());

    let out = s.act(
        vec![line("c1", "type #1 \"hello\""), line("c2", "press #3"), line("c3", "click 200 250")],
        true,
        true,
    );
    assert!(out.results.iter().all(|r| r.ok));
    assert!(out.results.iter().all(|r| r.via == Via::DryRun));
    assert!(out.results[1].message.as_deref().unwrap().contains("would require confirmation"));
    let st = shared.lock().unwrap();
    assert!(st.drive_log.is_empty());
    assert!(st.invoked.is_empty());
    assert!(st.values.is_empty());
}

#[test]
fn windows_terminal_cannot_be_bound() {
    let fake = FakeBackend::new();
    let mut s = Session::new(Box::new(fake), SessionConfig::new());
    let err = s.bind(bind_req("WindowsTerminal.exe", Mode::DryRun)).unwrap_err();
    assert_eq!(err.code, ErrorCode::WindowNotBindable);
    // It is also advertised as not background-capable.
    let wins = s.list_windows(false).unwrap();
    let term = wins.iter().find(|w| w.exe_name() == "WindowsTerminal.exe").unwrap();
    assert!(!term.can_background);
}

#[test]
fn background_full_flow_is_focus_and_cursor_neutral() {
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    let obs = s.observe(true, true, 64, true).unwrap();
    assert_eq!(obs.state.mode, Mode::Background);
    assert_eq!(obs.ax.as_ref().unwrap().elements.len(), 7);
    assert_eq!(obs.frame.as_ref().unwrap().meta.width, 800);
    assert!(obs.frame.as_ref().unwrap().meta.password_masked);

    let approver = approve_n(hub.clone(), 1, Decision::AllowOnce);
    let out = s.act(
        vec![line("c1", "type #1 \"Ada Lovelace\""), line("c2", "press #3")],
        true,
        true,
    );
    approver.join().unwrap();

    assert_eq!(out.results.len(), 2);
    assert!(out.results[0].ok, "{:?}", out.results[0]);
    assert_eq!(out.results[0].via, Via::AxValue);
    assert!(out.results[1].ok, "{:?}", out.results[1]);
    assert_eq!(out.results[1].via, Via::AxInvoke);
    assert_eq!(out.results[1].roi_changed, Some(true));
    assert_ne!(out.results[1].error_code, Some(ErrorCode::RoiUnchangedAbort));

    let st = shared.lock().unwrap();
    assert_eq!(st.values.get(&1).map(String::as_str), Some("Ada Lovelace"));
    assert_eq!(st.invoked, vec![3]);
    assert!(st.drive_log.is_empty(), "background mode must not use SendInput");
    assert_eq!(st.cursor, (1500, 900), "cursor must not move");
    assert_eq!(st.foreground, Some((0x1002, 5150)), "foreground window must not change");
}

#[test]
fn password_fields_are_blocked_and_never_leak() {
    const SENTINEL: &str = "SENTINEL-PW-42";
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    let obs = s.observe(true, true, 64, true).unwrap();
    let ax_json = serde_json::to_string(obs.ax.as_ref().unwrap()).unwrap();
    assert_eq!(shared.lock().unwrap().values.len(), 0, "AX enumeration must not read values");

    for (id, dsl) in [
        ("c1", format!("type #2 \"{SENTINEL}\"")),
        ("c2", "press #2".to_string()),
        ("c3", "click #2".to_string()),
        ("c4", "focus #2".to_string()),
    ] {
        let out = s.act(vec![line(id, &dsl)], true, true);
        let r = &out.results[0];
        assert!(!r.ok, "{dsl} should be denied");
        assert_eq!(r.error_code, Some(ErrorCode::PasswordFieldBlocked), "{dsl}");
        assert_eq!(r.via, Via::Denied);
    }
    let out = s.act(vec![line("c5", "type #2 \"x\"")], true, true);
    assert!(!out.results[0].ok);

    let st = shared.lock().unwrap();
    assert!(st.values.is_empty(), "password value must never be stored");
    assert!(st.invoked.is_empty());
    assert!(!format!("{:?}", *st).contains(SENTINEL));
    assert!(!ax_json.contains(SENTINEL));
}

#[test]
fn no_approval_ui_fails_closed() {
    let (mut s, shared) = background_session(None);
    s.observe(false, true, 64, true).unwrap();
    let out = s.act(vec![line("c1", "press #3")], true, true);
    let r = &out.results[0];
    assert!(!r.ok);
    assert_eq!(r.via, Via::Denied);
    assert_eq!(r.error_code, Some(ErrorCode::NoApprovalUi));
    assert!(shared.lock().unwrap().invoked.is_empty());
}

#[test]
fn approval_timeout_never_executes() {
    let hub = ApprovalHub::new();
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    let cfg = SessionConfig::new()
        .mode(Mode::Background)
        .capture_scope(CaptureScope::Private)
        .approval_hub(Some(hub))
        .approval_timeout_ms(60)
        .roi_delays_ms([0, 0]);
    let mut s = Session::new(Box::new(fake), cfg);
    s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();
    s.observe(false, true, 64, true).unwrap();

    let start = Instant::now();
    let out = s.act(vec![line("c1", "press #3"), line("c2", "type #1 \"after\"")], true, true);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(out.results[0].error_code, Some(ErrorCode::ApprovalTimeout));
    assert_eq!(out.results[0].via, Via::Canceled);
    assert_eq!(out.results[1].via, Via::Skipped);
    assert_eq!(out.results[1].error_code, Some(ErrorCode::ApprovalTimeout));
    let st = shared.lock().unwrap();
    assert!(st.invoked.is_empty());
    assert!(st.values.is_empty());
}

#[test]
fn human_cancel_aborts_batch() {
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    s.observe(false, true, 64, true).unwrap();

    let approver = approve_n(hub.clone(), 1, Decision::Cancel);
    let out = s.act(vec![line("c1", "press #4"), line("c2", "type #1 \"after\"")], true, true);
    approver.join().unwrap();
    assert_eq!(out.results[0].error_code, Some(ErrorCode::ApprovalCanceled));
    assert_eq!(out.results[1].via, Via::Skipped);
    let st = shared.lock().unwrap();
    assert!(st.invoked.is_empty());
    assert!(st.values.is_empty());
}

#[test]
fn high_risk_names_map_to_risk_categories_in_confirm_request() {
    use autogui_protocol::ConfirmRequest;

    fn capture_confirm(hub: Arc<ApprovalHub>, dsl: &str) -> ConfirmRequest {
        let fake = FakeBackend::new();
        let cfg = SessionConfig::new()
            .mode(Mode::Background)
            .capture_scope(CaptureScope::Private)
            .approval_hub(Some(hub.clone()))
            .roi_delays_ms([0, 0]);
        let mut s = Session::new(Box::new(fake), cfg);
        s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();
        s.observe(false, true, 64, true).unwrap();
        let h2 = hub.clone();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(req) = h2.pending().into_iter().next() {
                    let _ = h2.reply(&req.confirm_id, Decision::Cancel);
                    return req;
                }
                assert!(Instant::now() < deadline, "no confirm request arrived");
                thread::sleep(Duration::from_millis(2));
            }
        });
        let out = s.act(vec![line("c1", dsl)], true, true);
        assert_eq!(out.results[0].error_code, Some(ErrorCode::ApprovalCanceled));
        handle.join().unwrap()
    }

    let hub = ApprovalHub::new();
    let save = capture_confirm(hub.clone(), "press #3");
    assert_eq!(save.risk_category, RiskCategory::NumberedClick);
    assert!(save.summary.contains("press #3"));
    assert!(save.target_app.unwrap().contains("FixtureApp.exe"));
    assert!(save.target_rect.is_some());

    assert_eq!(capture_confirm(hub.clone(), "press #4").risk_category, RiskCategory::SendMessage);
    assert_eq!(capture_confirm(hub.clone(), "press #5").risk_category, RiskCategory::Delete);
}

#[test]
fn roi_unchanged_aborts_remaining_steps() {
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    s.observe(false, true, 64, true).unwrap();

    let approver = approve_n(hub.clone(), 1, Decision::AllowOnce);
    let out = s.act(
        vec![line("c1", "press #6"), line("c2", "type #1 \"must not run\"")],
        true,
        true,
    );
    approver.join().unwrap();

    let r0 = &out.results[0];
    assert!(!r0.ok);
    assert_eq!(r0.roi_changed, Some(false));
    assert_eq!(r0.error_code, Some(ErrorCode::RoiUnchangedAbort));
    let r1 = &out.results[1];
    assert_eq!(r1.via, Via::Skipped);
    assert_eq!(r1.error_code, Some(ErrorCode::RoiUnchangedAbort));
    let st = shared.lock().unwrap();
    assert_eq!(st.invoked, vec![6]);
    assert!(st.values.is_empty(), "dependent type step must not run after unchanged ROI");
}

#[test]
fn verify_roi_false_does_not_abort() {
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    s.observe(false, true, 64, true).unwrap();

    let approver = approve_n(hub.clone(), 1, Decision::AllowOnce);
    let out = s.act(vec![line("c1", "press #6"), line("c2", "type #1 \"ok\"")], false, true);
    approver.join().unwrap();
    assert!(out.results[0].ok);
    assert_eq!(out.results[0].roi_changed, None);
    assert!(out.results[1].ok);
    assert_eq!(shared.lock().unwrap().values.get(&1).map(String::as_str), Some("ok"));
}

#[test]
fn background_scroll_uses_window_message_only_inside_target() {
    let (mut s, shared) = background_session(None);
    s.observe(false, true, 64, true).unwrap();

    let out = s.act(vec![line("c1", "scroll 300 300 0 -120")], true, true);
    assert!(out.results[0].ok, "{:?}", out.results[0]);
    assert_eq!(out.results[0].via, Via::WindowMsg);
    assert_eq!(shared.lock().unwrap().scrolls, vec![(0x1001, 300, 300, 0, -120)]);

    // Point inside Notepad's window (not the bound target).
    let out = s.act(vec![line("c2", "scroll 1500 200 0 -120")], true, true);
    assert!(!out.results[0].ok);
    assert_eq!(out.results[0].error_code, Some(ErrorCode::OffTargetWindow));
    assert_eq!(shared.lock().unwrap().scrolls.len(), 1);
}

#[test]
fn drive_mode_requires_consent_and_uses_send_input() {
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    let mut s = Session::new(Box::new(fake), SessionConfig::new().roi_delays_ms([0, 0]));
    let err = s.bind(bind_req("FixtureApp.exe", Mode::Drive)).unwrap_err();
    assert_eq!(err.code, ErrorCode::DriveConsentRequired);

    let fake = FakeBackend::new();
    let shared2 = shared_of(&fake);
    let mut s = Session::new(
        Box::new(fake),
        SessionConfig::new().drive_consent(true).roi_delays_ms([0, 0]),
    );
    let st = s.bind(bind_req("FixtureApp.exe", Mode::Drive)).unwrap();
    assert_eq!(st.mode, Mode::Drive);

    let out = s.act(
        vec![
            line("c1", "click 200 250"),
            line("c2", "type \"hello\""),
            line("c3", "press ctrl+s"),
            line("c4", "keydown ctrl"),
            line("c5", "press win+r"),
        ],
        false,
        true,
    );
    assert!(out.results[0].ok && out.results[0].via == Via::SendInput, "{:?}", out.results[0]);
    assert!(out.results[1].ok && out.results[1].via == Via::SendInput);
    assert!(out.results[2].ok && out.results[2].via == Via::SendInput);
    assert!(out.results[3].ok);
    // win+r is a high-risk shortcut: requires human approval, none available here.
    assert_eq!(out.results[4].error_code, Some(ErrorCode::NoApprovalUi));

    let st = shared2.lock().unwrap();
    assert_eq!(st.cursor, (200, 250));
    assert_eq!(st.held.held(), vec!["ctrl".to_string()]);
    assert!(matches!(st.drive_log[0], autogui_core::DriveAction::Click { x: 200, y: 250, .. }));
    let _ = shared;
}

#[test]
fn double_esc_kill_switch_pauses_and_releases_keys() {
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    s.observe(false, true, 64, true).unwrap();
    {
        let mut st = shared.lock().unwrap();
        st.alerts.push_back(Alert::DoubleEsc);
        st.held.key_down("ctrl");
        st.held.key_down("a");
    }
    let out = s.act(vec![line("c1", "type #1 \"x\""), line("c2", "type #1 \"y\"")], true, true);
    assert_eq!(out.results[0].error_code, Some(ErrorCode::KillSwitch));
    assert_eq!(out.results[0].via, Via::Canceled);
    assert_eq!(out.results[1].via, Via::Skipped);
    assert!(out.state.paused);
    assert!(out.state.pause_reason.unwrap().contains("double-Esc"));
    {
        let st = shared.lock().unwrap();
        assert!(st.held.is_empty(), "held keys must be released on kill switch");
        assert!(st.values.is_empty());
    }
    // While paused, further actions are refused without touching the OS.
    let out = s.act(vec![line("c3", "type #1 \"z\"")], true, true);
    assert_eq!(out.results[0].error_code, Some(ErrorCode::KillSwitch));
    // Re-binding (explicit re-authorization) clears the pause.
    let st = s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();
    assert!(!st.paused);
}

#[test]
fn stop_cancels_pending_approval_and_releases_held_keys() {
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    s.observe(false, true, 64, true).unwrap();
    shared.lock().unwrap().held.key_down("shift");
    let stop = s.stop(StopSource::McpStop);
    assert_eq!(stop.released_keys, vec!["shift".to_string()]);
    assert_eq!(stop.cancelled_approvals, 0);
    assert!(stop.state.paused);
    assert!(stop.state.pause_reason.unwrap().contains("gui_stop"));
    assert!(shared.lock().unwrap().held.is_empty());
    let _ = hub;
}

#[test]
fn user_takeover_during_drive_aborts() {
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    let mut s = Session::new(
        Box::new(fake),
        SessionConfig::new().drive_consent(true).roi_delays_ms([0, 0]),
    );
    s.bind(bind_req("FixtureApp.exe", Mode::Drive)).unwrap();
    shared.lock().unwrap().next_drive_error = Some(ErrorCode::UserTakeover);

    let out = s.act(vec![line("c1", "click 10 10"), line("c2", "move 20 20")], false, true);
    assert_eq!(out.results[0].error_code, Some(ErrorCode::UserTakeover));
    assert_eq!(out.results[0].via, Via::Canceled);
    assert_eq!(out.results[1].via, Via::Skipped);
    assert!(out.state.paused);
    assert_eq!(out.state.pause_reason.as_deref(), Some("paused: user takeover during drive input"));
}

#[test]
fn private_capture_fails_closed_when_bound_process_exits() {
    let (mut s, shared) = background_session(None);
    assert!(s.observe(true, false, 64, true).is_ok());
    shared.lock().unwrap().dead_pids.push(4242);
    shared.lock().unwrap().next_capture_error = Some(ErrorCode::BadCommand); // must not be reached

    let err = s.observe(true, true, 64, true).unwrap_err();
    assert_eq!(err.code, ErrorCode::NoTargetApp);
    assert!(err.message.contains("fail-closed"));
    assert!(s.state().bound_process.is_none());
    // AX cache was cleared with the binding.
    let out = s.act(vec![line("c1", "type #1 \"x\"")], true, true);
    assert_eq!(out.results[0].error_code, Some(ErrorCode::StaleTarget));
}

#[test]
fn observe_is_change_gated_and_force_fresh_overrides() {
    let (mut s, _shared) = background_session(None);
    let first = s.observe(true, true, 64, false).unwrap();
    assert!(first.frame.is_some());
    assert!(!first.unchanged);
    let second = s.observe(true, false, 64, false).unwrap();
    assert!(second.frame.is_none());
    assert!(second.unchanged);
    let forced = s.observe(true, false, 64, true).unwrap();
    assert!(forced.frame.is_some());
    assert!(forced.unchanged);

    // A visible change (background AX value write bumps the simulated frame) yields a new frame.
    let out = s.act(vec![line("c1", "type #1 \"changed\"")], true, true);
    assert!(out.results[0].ok);
    let third = s.observe(true, false, 64, false).unwrap();
    assert!(third.frame.is_some());
    assert!(!third.unchanged);
    assert_eq!(third.frame.unwrap().meta.seq, 3);
}

#[test]
fn ax_query_filters_without_breaking_ref_ids() {
    let (mut s, _shared) = background_session(None);
    let found = s.ax_query(Some("button"), Some("send"), 10).unwrap();
    assert_eq!(found.elements.len(), 1);
    assert_eq!(found.elements[0].name.as_deref(), Some("Send message"));
    assert_eq!(found.elements[0].ref_id, 4);
    assert_eq!(found.generation, 1);

    let all_buttons = s.ax_query(Some("Button"), None, 2).unwrap();
    assert_eq!(all_buttons.elements.len(), 2);

    let disabled = s.ax_query(None, Some("disabled"), 10).unwrap();
    assert_eq!(disabled.elements.len(), 1);
    assert!(!disabled.elements[0].enabled);
    // Acting on a disabled element is denied by the gate.
    let out = s.act(vec![line("c1", "type #7 \"x\"")], true, true);
    assert_eq!(out.results[0].error_code, Some(ErrorCode::ElementDisabled));
}

#[test]
fn guide_mode_is_read_only() {
    let fake = FakeBackend::new();
    let mut s = Session::new(Box::new(fake), SessionConfig::new().roi_delays_ms([0, 0]));
    let st = s.bind(bind_req("FixtureApp.exe", Mode::Guide)).unwrap();
    assert_eq!(st.mode, Mode::Guide);
    let obs = s.observe(false, true, 64, true).unwrap();
    assert_eq!(obs.ax.unwrap().elements.len(), 7);
    let out = s.act(
        vec![line("c1", "type #1 \"x\""), line("c2", "press #3"), line("c3", "wait 5"), line("c4", "move 1 1")],
        true,
        true,
    );
    assert_eq!(out.results[0].error_code, Some(ErrorCode::ModeDenied));
    assert_eq!(out.results[1].error_code, Some(ErrorCode::ModeDenied));
    assert!(out.results[2].ok);
    assert_eq!(out.results[2].via, Via::Wait);
    assert_eq!(out.results[3].error_code, Some(ErrorCode::ModeDenied));
}

#[test]
fn bad_commands_are_rejected_without_os_dispatch() {
    let (mut s, shared) = background_session(None);
    let out = s.act(
        vec![line("c1", "exec calc.exe"), line("c2", "type \"ok\"")],
        true,
        true,
    );
    assert_eq!(out.results[0].error_code, Some(ErrorCode::BadCommand));
    assert_eq!(out.results[0].via, Via::Denied);
    // Focused typing needs drive mode in background.
    assert_eq!(out.results[1].error_code, Some(ErrorCode::ModeDenied));
    let st = shared.lock().unwrap();
    assert!(st.drive_log.is_empty());
    assert!(st.values.is_empty());
}

#[test]
fn clock_reports_are_recorded_as_jsonl() {
    let dir = std::env::temp_dir().join(format!("autogui-session-clocks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let fake = FakeBackend::new();
    let cfg = SessionConfig::new()
        .mode(Mode::Background)
        .capture_scope(CaptureScope::Private)
        .roi_delays_ms([0, 0])
        .clock_recorder(ClockRecorder::new(Some(dir.clone())));
    let mut s = Session::new(Box::new(fake), cfg);
    s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();
    s.observe(false, true, 64, true).unwrap();
    let out = s.act(vec![line("cli-1", "type #1 \"abc\"")], true, true);
    assert!(out.results[0].ok);
    assert_eq!(out.clocks.len(), 1);
    assert_eq!(out.clocks[0].cmd_id, "cli-1");

    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files.len(), 1);
    let content = std::fs::read_to_string(&files[0]).unwrap();
    let v: serde_json::Value = serde_json::from_str(content.lines().next().unwrap()).unwrap();
    assert_eq!(v["cmd_id"], "cli-1");
    for key in ["observe_ms", "transport_ms", "infer_ms", "gate_ms", "dispatch_ms", "feedback_ms"] {
        assert!(v.get(key).is_some(), "missing {key}");
    }
    assert!(v["gate_ms"].as_f64().unwrap() >= 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn binding_accepts_pid_and_rejects_unknown_targets() {
    let fake = FakeBackend::new();
    let mut s = Session::new(Box::new(fake), SessionConfig::new());
    let req = SessionBind {
        capture_scope: CaptureScope::Private,
        target_app: None,
        target_pid: Some(5150),
        mode: Some(Mode::DryRun),
    };
    let st = s.bind(req).unwrap();
    assert_eq!(st.bound_process.unwrap().exe_name(), "notepad.exe");

    let err = s.bind(bind_req("does-not-exist.exe", Mode::DryRun)).unwrap_err();
    assert_eq!(err.code, ErrorCode::NoTargetApp);
    assert!(err.message.contains("FixtureApp.exe"));

    let err = s
        .bind(SessionBind {
            capture_scope: CaptureScope::Private,
            target_app: None,
            target_pid: Some(999_999),
            mode: Some(Mode::DryRun),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NoTargetApp);

    // Background + non-private scope is refused.
    let err = s
        .bind(SessionBind {
            capture_scope: CaptureScope::Screen,
            target_app: None,
            target_pid: None,
            mode: Some(Mode::Background),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::BackgroundRequiresPrivate);
}

// ---- M2: workflows, overlay annotations, numbered badges, point localization, approval preview ----

fn params_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn workflows_run_with_params_assertions_and_failures() {
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    let dir = std::env::temp_dir().join(format!("autogui-wf-session-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("workflows.json");
    let cfg = SessionConfig::new()
        .mode(Mode::Background)
        .capture_scope(CaptureScope::Private)
        .roi_delays_ms([0, 0])
        .workflow_path(Some(path));
    let mut s = Session::new(Box::new(fake), cfg);
    s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();

    s.workflow_save(
        "greet",
        vec![
            WorkflowStep { kind: StepKind::Dsl, expr: r#"type #1 "Hello {{name}}""#.into() },
            WorkflowStep { kind: StepKind::Expect, expr: r#"role=Button name~="Save""#.into() },
            WorkflowStep { kind: StepKind::WaitFor, expr: r#"role=Edit name~="Full name" timeout_ms=400"#.into() },
            WorkflowStep { kind: StepKind::SleepMs, expr: "1".into() },
        ],
    )
    .unwrap();
    assert_eq!(s.workflow_list().len(), 1);

    let out = s.workflow_run("greet", &params_of(&[("name", "Ada \"The\" \\ Lovelace")]));
    assert!(out.ok, "{:?}", out);
    assert_eq!(out.failed_step, None);
    assert_eq!(out.steps.len(), 4);
    assert_eq!(out.steps[0].rendered, r#"type #1 "Hello Ada \"The\" \\ Lovelace""#);
    assert_eq!(out.steps[0].command.as_ref().unwrap().via, Via::AxValue);
    assert_eq!(shared.lock().unwrap().values.get(&1).map(String::as_str), Some("Hello Ada \"The\" \\ Lovelace"));

    // Injection attempt stays data: the quote is escaped inside the string, never a new command.
    s.workflow_save(
        "evil",
        vec![WorkflowStep { kind: StepKind::Dsl, expr: r#"type #1 "{{v}}""#.into() }],
    )
    .unwrap();
    let out = s.workflow_run("evil", &params_of(&[("v", "x\" ; press #3")]));
    assert!(out.ok, "{:?}", out);
    {
        let st = shared.lock().unwrap();
        assert_eq!(st.values.get(&1).map(String::as_str), Some("x\" ; press #3"));
        assert!(st.invoked.is_empty(), "injected press must never run");
    }
    // Control characters are rejected during preparation; nothing executes.
    let out = s.workflow_run("evil", &params_of(&[("v", "a\npress #3")]));
    assert!(!out.ok);
    assert!(out.error.unwrap().contains("control characters"));

    // wait_for times out with assertion_failed and stops before dependent steps.
    s.workflow_save(
        "missing",
        vec![
            WorkflowStep { kind: StepKind::WaitFor, expr: r#"name~="No such thing" timeout_ms=80"#.into() },
            WorkflowStep { kind: StepKind::Dsl, expr: r#"type #1 "must not run""#.into() },
        ],
    )
    .unwrap();
    let start = Instant::now();
    let out = s.workflow_run("missing", &BTreeMap::new());
    assert!(start.elapsed() >= Duration::from_millis(60));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(!out.ok);
    assert_eq!(out.failed_step, Some(0));
    assert_eq!(out.steps.len(), 1);
    assert_eq!(out.steps[0].error_code, Some(ErrorCode::AssertionFailed));
    assert_eq!(
        shared.lock().unwrap().values.get(&1).map(String::as_str),
        Some("x\" ; press #3"),
        "dependent step must not run after failed wait_for"
    );

    // Unknown workflow and placeholder outside quotes fail preparation with zero steps.
    let out = s.workflow_run("nope", &BTreeMap::new());
    assert!(!out.ok);
    assert!(out.steps.is_empty());
    assert!(out.error.unwrap().contains("not found"));

    s.workflow_save("bare", vec![WorkflowStep { kind: StepKind::Dsl, expr: "type #1 {{v}}".into() }]).unwrap();
    let out = s.workflow_run("bare", &params_of(&[("v", "x")]));
    assert!(!out.ok);
    assert!(out.error.unwrap().contains("inside a double-quoted string"));

    assert!(!s.workflow_delete("nope").unwrap());
    assert!(s.workflow_delete("evil").unwrap());
    assert!(s.workflow_list().iter().all(|w| w.name != "evil"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn annotations_and_numbered_badges() {
    let (mut s, _shared) = background_session(None);
    s.observe(false, true, 64, true).unwrap();
    assert!(s.overlay_items().is_empty());

    let out = s
        .annotate("box", Some("save"), Some(Rect::new(150, 240, 90, 30)), Some("Click Save"), Some("#22c55e"), false)
        .unwrap();
    assert_eq!(out.affected, 1);
    assert_eq!(out.active_count, 1);
    assert_eq!(out.item.as_ref().unwrap().draw_id, "save");
    s.annotate("circle", None, Some(Rect::new(150, 200, 240, 28)), None, None, true).unwrap();
    // Same draw_id replaces instead of duplicating.
    s.annotate("arrow", Some("save"), Some(Rect::new(10, 10, 40, 40)), None, Some("#ff0"), false).unwrap();
    assert_eq!(s.overlay_items().len(), 2);
    let err = s.annotate("label", Some("x"), Some(Rect::new(1, 2, 3, 4)), None, Some("red;"), false).unwrap_err();
    assert_eq!(err.code, ErrorCode::BadCommand);
    assert_eq!(s.overlay_items().len(), 2);
    let cleared = s.annotate("clear", None, None, None, None, false).unwrap();
    assert_eq!(cleared.affected, 1, "keep item survives clear");
    assert_eq!(cleared.active_count, 1);
    let remaining = s.overlay_items();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].op, "circle");
    let circle_id = remaining[0].draw_id.clone();
    let erased = s.annotate("erase", Some(&circle_id), None, None, None, false).unwrap();
    assert_eq!(erased.affected, 1);
    assert_eq!(erased.active_count, 0);
    assert!(s.overlay_items().is_empty());

    // Numbered badges: interactive, enabled, non-password, reading order.
    let badges = s.show_numbers(20_000).unwrap();
    let refs: Vec<u32> = badges.iter().map(|b| b.ref_id).collect();
    assert_eq!(refs, vec![1, 3, 4, 5, 6]);
    assert!(!refs.contains(&2), "password field must never get a badge");
    assert!(!refs.contains(&7), "disabled element must not get a badge");
    assert_eq!(
        badges.iter().map(|b| b.number).collect::<Vec<_>>(),
        vec![1, 3, 4, 5, 6],
        "badge number equals AX ref id so press #N targets the badged control"
    );
    assert_eq!(s.active_numbers().len(), 5);
    assert!(s.numbers_remaining_ms() <= 20_000);
    s.hide_numbers();
    assert!(s.active_numbers().is_empty());
}

#[test]
fn numbered_badges_skip_overlaps_cap_at_48_and_expire() {
    let mut elements = vec![
        FakeElement::new("Button", "A", Rect::new(100, 100, 100, 40), vec![Pattern::Invoke]),
        FakeElement::new("Button", "B", Rect::new(110, 110, 50, 20), vec![Pattern::Invoke]),
        FakeElement::new("Button", "C", Rect::new(300, 100, 100, 40), vec![Pattern::Invoke]),
        FakeElement::new("Edit", "Secret", Rect::new(100, 200, 100, 30), vec![Pattern::Value]).password(),
        FakeElement::new("Button", "Off", Rect::new(100, 300, 100, 30), vec![Pattern::Invoke]).disabled(),
        FakeElement::new("Text", "Label", Rect::new(100, 400, 100, 30), vec![]),
    ];
    for i in 0..50 {
        elements.push(FakeElement::new(
            "Button",
            &format!("B{i}"),
            Rect::new(100, 500 + i * 30, 100, 24),
            vec![Pattern::Invoke],
        ));
    }
    let fake = FakeBackend::new().with_elements(elements);
    let mut s = Session::new(Box::new(fake), SessionConfig::new().roi_delays_ms([0, 0]));
    s.bind(bind_req("FixtureApp.exe", Mode::DryRun)).unwrap();

    let badges = s.show_numbers(20_000).unwrap();
    assert_eq!(badges.len(), 48, "capped at 48 badges");
    let refs: Vec<u32> = badges.iter().map(|b| b.ref_id).collect();
    // A(1) and C(3) fit; overlapping B(2), password(4), disabled(5) and non-interactive(6) are skipped.
    assert_eq!(&refs[..2], &[1, 3]);
    for skipped in [2, 4, 5, 6] {
        assert!(!refs.contains(&skipped), "ref {skipped} must not get a badge");
    }
    for (i, b) in badges.iter().enumerate() {
        assert_eq!(b.number, b.ref_id);
        for other in &badges[..i] {
            assert!(!b.rect.intersects(&other.rect), "badges must not overlap");
        }
    }

    // Short TTL expires on its own.
    assert_eq!(s.show_numbers(25).unwrap().len(), 48);
    thread::sleep(Duration::from_millis(60));
    assert!(s.active_numbers().is_empty());
    assert_eq!(s.numbers_remaining_ms(), 0);
}

fn spawn_ollama_stub(reply: &'static str) -> (u16, thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = std::io::Read::read(&mut stream, &mut tmp).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                if buf.len() >= pos + 4 + len {
                    break;
                }
            }
        }
        let request = String::from_utf8_lossy(&buf).to_string();
        assert!(request.contains("POST /api/chat"), "{request}");
        assert!(request.contains("\"images\""), "expected base64 image in VLM request");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            reply.len(),
            reply
        );
        let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
    });
    (port, handle)
}

#[test]
fn point_hybrid_ax_ocr_and_local_vlm() {
    let (port, stub) = spawn_ollama_stub(r#"{"message":{"role":"assistant","content":"{\"x\":50,\"y\":60}"}}"#);
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    shared.lock().unwrap().ocr_lines = vec![OcrLine { text: "Apply changes".into(), rect: Rect::new(300, 400, 120, 24) }];
    let cfg = SessionConfig::new()
        .mode(Mode::Background)
        .capture_scope(CaptureScope::Private)
        .roi_delays_ms([0, 0])
        .vlm(Some(VlmConfig {
            base_url: format!("http://127.0.0.1:{port}"),
            model: "qwen3-vl:2b".into(),
            timeout_ms: 3000,
        }));
    let mut s = Session::new(Box::new(fake), cfg);
    s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();

    // Stage 1: AX.
    let r = s.point("Save", PointStrategy::Auto);
    assert!(r.found);
    assert_eq!(r.candidates[0].source, "ax");
    assert_eq!(r.candidates[0].ref_id, Some(3));
    assert_eq!((r.candidates[0].x, r.candidates[0].y), (195, 255));

    // Stage 2: OCR fallback when AX has no match.
    let r = s.point("Apply", PointStrategy::Auto);
    assert!(r.found, "{:?}", r);
    assert_eq!(r.candidates[0].source, "ocr");
    assert_eq!((r.candidates[0].x, r.candidates[0].y), (360, 412));
    assert!(r.notes.iter().any(|n| n.starts_with("ax: no element matched")));

    // ax_only skips OCR and VLM.
    let r = s.point("Apply", PointStrategy::AxOnly);
    assert!(!r.found);
    assert!(r.notes.iter().any(|n| n.starts_with("ax: no element matched")));

    // Stage 3: local Ollama-compatible VLM stub (loopback only) returns frame-local coords.
    let r = s.point("Purple button", PointStrategy::Auto);
    stub.join().unwrap();
    assert!(r.found, "{:?}", r);
    assert_eq!(r.candidates[0].source, "vlm");
    // Frame origin (100,100) + (50,60).
    assert_eq!((r.candidates[0].x, r.candidates[0].y), (150, 160));
    assert!(r.notes.iter().any(|n| n.contains("vlm model=qwen3-vl:2b")));

    // Point resolution never clicks or injects input.
    let st = shared.lock().unwrap();
    assert!(st.drive_log.is_empty());
    assert!(st.invoked.is_empty());
    assert!(st.values.is_empty());
}

#[test]
fn point_vlm_rejects_non_loopback_endpoint() {
    let fake = FakeBackend::new();
    let cfg = SessionConfig::new()
        .mode(Mode::Background)
        .capture_scope(CaptureScope::Private)
        .roi_delays_ms([0, 0])
        .vlm(Some(VlmConfig {
            base_url: "http://192.168.1.50:11434".into(),
            model: "m".into(),
            timeout_ms: 500,
        }));
    let mut s = Session::new(Box::new(fake), cfg);
    s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();
    let r = s.point("Purple button", PointStrategy::Vlm);
    assert!(!r.found);
    assert!(
        r.notes.iter().any(|n| n.contains("vlm_unavailable") && n.contains("non-loopback")),
        "{:?}",
        r.notes
    );
}

#[test]
fn approval_pending_carries_preview_crop_and_cancel_aborts() {
    let hub = ApprovalHub::new();
    let fake = FakeBackend::new();
    let shared = shared_of(&fake);
    let cfg = SessionConfig::new()
        .mode(Mode::Background)
        .capture_scope(CaptureScope::Private)
        .approval_hub(Some(hub.clone()))
        .approval_timeout_ms(2000)
        .roi_delays_ms([0, 0]);
    let mut s = Session::new(Box::new(fake), cfg);
    s.bind(bind_req("FixtureApp.exe", Mode::Background)).unwrap();
    s.observe(false, true, 64, true).unwrap();

    let join = thread::spawn(move || {
        let out = s.act(vec![line("c1", "press #3"), line("c2", "type #1 \"after\"")], true, true);
        (out, s)
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pending = hub.pending_full();
        if let Some(p) = pending.first() {
            assert_eq!(p.request.risk_category, RiskCategory::NumberedClick);
            let preview = p.preview_jpeg.as_ref().expect("preview crop attached");
            assert!(preview.starts_with(b"FAKEJPEGPREVIEW"), "{:?}", String::from_utf8_lossy(preview));
            assert!(p.remaining_ms > 0 && p.remaining_ms <= 2000);
            assert!(hub.reply(&p.request.confirm_id, Decision::Cancel));
            break;
        }
        assert!(Instant::now() < deadline, "approval never became pending");
        thread::sleep(Duration::from_millis(2));
    }
    let (out, _s) = join.join().unwrap();
    assert_eq!(out.results[0].error_code, Some(ErrorCode::ApprovalCanceled));
    assert_eq!(out.results[1].via, Via::Skipped);
    assert!(hub.pending_full().is_empty());
    let st = shared.lock().unwrap();
    assert!(st.invoked.is_empty());
    assert!(st.values.is_empty());
}

#[test]
fn approval_focus_lost_never_approves() {
    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    s.observe(false, true, 64, true).unwrap();
    let join = thread::spawn(move || s.act(vec![line("c1", "press #3")], true, true));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(p) = hub.pending_full().first() {
            assert!(hub.reply(&p.request.confirm_id, Decision::FocusLost));
            break;
        }
        assert!(Instant::now() < deadline, "approval never became pending");
        thread::sleep(Duration::from_millis(2));
    }
    let out = join.join().unwrap();
    assert_eq!(out.results[0].error_code, Some(ErrorCode::ApprovalCanceled));
    assert_eq!(out.results[0].via, Via::Canceled);
    let st = shared.lock().unwrap();
    assert!(st.invoked.is_empty(), "focus loss must never approve the action");
}

#[test]
fn activity_feed_records_actions() {
    let (mut s, _shared) = background_session(None);
    s.observe(false, true, 64, true).unwrap();
    let out = s.act(vec![line("c1", "type #1 \"Ada\"")], true, true);
    assert!(out.results[0].ok);
    s.annotate("box", Some("b1"), Some(Rect::new(1, 2, 3, 4)), Some("hi"), None, false).unwrap();
    s.workflow_save("wf", vec![WorkflowStep { kind: StepKind::SleepMs, expr: "1".into() }]).unwrap();
    let out = s.workflow_run("wf", &BTreeMap::new());
    assert!(out.ok);
    s.show_numbers(1000).unwrap();
    s.stop(StopSource::McpStop);

    let acts = s.activity();
    assert!(acts.iter().any(|a| a.kind == "bind"));
    assert!(acts.iter().any(|a| a.kind == "act" && a.text.contains("ax-value")), "{:?}", acts);
    assert!(acts.iter().any(|a| a.kind == "overlay" && a.text.contains("box b1")));
    assert!(acts.iter().any(|a| a.kind == "workflow" && a.text.contains("saved 'wf'")));
    assert!(acts.iter().any(|a| a.kind == "workflow" && a.text.contains("run 'wf'")));
    assert!(acts.iter().any(|a| a.kind == "numbers"));
    assert!(acts.iter().any(|a| a.kind == "stop"));
}

#[test]
fn drive_drag_stroke_and_consent_toggle_release_held_mouse() {
    let (mut s, shared) = background_session(None);
    // In background mode, drag/stroke are denied.
    let bg = s.act(vec![line("c1", "drag 100 100 300 200")], false, true);
    assert_eq!(bg.results[0].error_code, Some(ErrorCode::ModeDenied));

    // Cannot bind Drive while consent is OFF.
    assert!(!s.drive_consent());
    let denied = s.bind(bind_req("FixtureApp.exe", Mode::Drive));
    assert_eq!(denied.unwrap_err().code, ErrorCode::DriveConsentRequired);

    // Local human flips Allow Drive ON -> binding Drive and running drag/stroke/mousedown succeed.
    s.set_drive_consent(true);
    assert!(s.drive_consent());
    let st = s.bind(bind_req("FixtureApp.exe", Mode::Drive)).unwrap();
    assert_eq!(st.mode, Mode::Drive);

    let out = s.act(
        vec![
            line("c1", "drag 100 100 300 220 left 8"),
            line("c2", "stroke 300 220 340 240 380 210"),
            line("c3", "mousedown 380 210 left"),
        ],
        false,
        true,
    );
    assert!(out.results.iter().all(|r| r.ok), "{:?}", out.results);
    assert_eq!(shared.lock().unwrap().cursor, (380, 210));
    assert_eq!(shared.lock().unwrap().held.held(), vec!["mouse:left"]);

    // Revoking Drive consent immediately releases held mouse button and downgrades to Background.
    let downgraded = s.set_drive_consent(false);
    assert!(!s.drive_consent());
    assert_eq!(downgraded.mode, Mode::Background);
    assert!(shared.lock().unwrap().held.is_empty(), "held mouse button must be released when Drive is disabled");
}

#[test]
fn workspace_guard_behind_split_focus_restore_and_minimized_bind() {
    use autogui_core::{WindowInfo, WindowPlacement};
    use autogui_protocol::WorkspaceGuard;

    let mut fake = FakeBackend::new();
    let shared = shared_of(&fake);
    // Replace windows with a minimized browser + active Codex window (0x1002).
    fake = fake.with_windows(vec![
        WindowInfo {
            pid: 4242,
            hwnd: 0x1001,
            title: "Example - Edge".into(),
            executable: "C:\\Program Files\\Edge\\msedge.exe".into(),
            start_time_ns: 1_700_000_000_000_000_000,
            rect: Rect::new(100, 100, 800, 600),
            minimized: true,
            cloaked: false,
            can_background: false,
        },
        WindowInfo {
            pid: 5150,
            hwnd: 0x1002,
            title: "Codex".into(),
            executable: "C:\\Apps\\Codex.exe".into(),
            start_time_ns: 1_700_000_000_000_000_500,
            rect: Rect::new(0, 0, 960, 1040),
            minimized: false,
            cloaked: false,
            can_background: true,
        },
    ]);
    let elements = vec![
        FakeElement::new("Edit", "Address bar", Rect::new(150, 160, 240, 28), vec![Pattern::Value, Pattern::Focus]),
        FakeElement::new("Button", "Maximize", Rect::new(850, 105, 30, 30), vec![Pattern::Invoke]),
    ];
    fake = fake.with_elements(elements);
    shared.lock().unwrap().foreground = Some((0x1002, 5150));

    let mut s = Session::new(
        Box::new(fake),
        SessionConfig::new().mode(Mode::Background).capture_scope(CaptureScope::Private).roi_delays_ms([0, 0]),
    );
    assert_eq!(s.workspace_guard(), WorkspaceGuard::Behind);

    // 1. Binding a minimized browser silently restores it behind Codex without stealing focus.
    let st = s.bind(bind_req("msedge.exe", Mode::Background)).unwrap();
    assert_eq!(st.mode, Mode::Background);
    assert_eq!(st.bound_process.as_ref().map(|b| b.pid), Some(4242));
    {
        let st = shared.lock().unwrap();
        assert_eq!(st.placements, vec![(0x1001, WindowPlacement::Behind { anchor_hwnd: Some(0x1002) })]);
    }

    // 2. Pressing "Maximize" button is blocked while Workspace Guard is active.
    s.observe(false, true, 64, true).unwrap();
    let max_out = s.act(vec![line("c1", "press #2")], false, true);
    assert_eq!(max_out.results[0].error_code, Some(ErrorCode::ModeDenied));

    // 3. If a background action steals focus to the target (0x1001), Session restores focus to Codex (0x1002).
    shared.lock().unwrap().steal_foreground_on_ax = Some((0x1001, 4242));
    let focus_out = s.act(vec![line("c2", "focus #1")], false, true);
    assert!(focus_out.results[0].ok);
    {
        let st = shared.lock().unwrap();
        assert_eq!(st.restored_foregrounds, vec![0x1002]);
        assert_eq!(st.foreground, Some((0x1002, 5150)));
    }

    // 4. Switching to Split immediately applies SplitRight placement with Codex as anchor.
    assert_eq!(s.set_workspace_guard(WorkspaceGuard::Split), WorkspaceGuard::Split);
    {
        let st = shared.lock().unwrap();
        assert_eq!(
            st.placements.last().copied(),
            Some((0x1001, WindowPlacement::SplitRight { anchor_hwnd: Some(0x1002) }))
        );
    }

    // 5. If target maximizes externally, observe() un-maximizes it back into SplitRight.
    shared.lock().unwrap().maximized_hwnds.push(0x1001);
    let placements_before = shared.lock().unwrap().placements.len();
    s.observe(false, true, 64, true).unwrap();
    {
        let st = shared.lock().unwrap();
        assert_eq!(st.placements.len(), placements_before + 1);
        assert!(st.maximized_hwnds.is_empty());
    }

    // 6. Switching to Off disables anti-maximize gate (allows Drive Win+Up / F11).
    s.set_drive_consent(true);
    s.bind(bind_req("msedge.exe", Mode::Drive)).unwrap();
    let blocked_f11 = s.act(vec![line("c3", "press f11")], false, true);
    assert_eq!(blocked_f11.results[0].error_code, Some(ErrorCode::ModeDenied));
    assert_eq!(s.set_workspace_guard(WorkspaceGuard::Off), WorkspaceGuard::Off);
    let allowed_f11 = s.act(vec![line("c4", "press f11")], false, true);
    assert!(allowed_f11.results[0].ok);
}

#[test]
fn custom_approval_policy_updates_live_on_session() {
    use autogui_protocol::ApprovalPolicy;

    let (mut s, shared) = background_session(None);
    s.observe(false, true, 64, true).unwrap();

    // Default strict policy requires approval for Save (#3) and Send message (#4) -> fails closed without UI.
    let out = s.act(vec![line("c1", "press #3")], false, true);
    assert_eq!(out.results[0].error_code, Some(ErrorCode::NoApprovalUi));

    // Switch to Balanced: Save (#3) and Send message (#4) run directly, Delete file (#5) still requires approval.
    let mut policy = ApprovalPolicy::balanced();
    policy.custom_confirm_keywords = vec!["Save".into()];
    s.set_approval_policy(policy);

    let send_out = s.act(vec![line("c2", "press #4")], false, true);
    assert!(send_out.results[0].ok, "balanced policy should allow Send message without popup: {:?}", send_out.results);
    assert_eq!(shared.lock().unwrap().invoked, vec![4]);

    let save_out = s.act(vec![line("c3", "press #3")], false, true);
    assert_eq!(
        save_out.results[0].error_code,
        Some(ErrorCode::NoApprovalUi),
        "custom_confirm_keywords should force confirmation on Save"
    );

    let del_out = s.act(vec![line("c4", "press #5")], false, true);
    assert_eq!(del_out.results[0].error_code, Some(ErrorCode::NoApprovalUi));

    // Custom allow keyword exempts Delete file (#5), while password (#2) stays hard-denied.
    let mut allow_del = ApprovalPolicy::balanced();
    allow_del.custom_allow_keywords = vec!["Delete file".into(), "Password".into()];
    s.set_approval_policy(allow_del);
    let del_ok = s.act(vec![line("c5", "press #5")], false, true);
    assert!(del_ok.results[0].ok);
    let pw_denied = s.act(vec![line("c6", "press #2")], false, true);
    assert_eq!(pw_denied.results[0].error_code, Some(ErrorCode::PasswordFieldBlocked));
}

#[test]
fn app_rules_workspace_override_and_popup_suggested_rule_safety() {
    use autogui_core::WindowPlacement;
    use autogui_protocol::{AppRule, ApprovalPolicy, RuleAction, RuleMatcher, WorkspaceGuard};

    let hub = ApprovalHub::new();
    let (mut s, shared) = background_session(Some(hub.clone()));
    s.observe(false, true, 64, true).unwrap();

    // 1. Per-app workspace override: global is Behind, rule sets FixtureApp.exe -> Split.
    let mut policy = ApprovalPolicy::strict();
    policy.app_rules.push(AppRule {
        id: "r-split".into(),
        enabled: true,
        app: "FixtureApp.exe".into(),
        title_contains: String::new(),
        matcher: RuleMatcher::ControlName,
        keyword: "Save".into(),
        action: RuleAction::Allow,
        workspace_guard: Some(WorkspaceGuard::Split),
    });
    s.set_approval_policy(policy);
    assert_eq!(
        shared.lock().unwrap().placements.last().copied(),
        Some((0x1001, WindowPlacement::SplitRight { anchor_hwnd: Some(0x1002) }))
    );
    // Window geometry changed from Behind -> Split, so refresh AX before acting.
    s.observe(false, true, 64, true).unwrap();
    // "Save" (#3) now executes without popup via the per-app Allow rule.
    let save_out = s.act(vec![line("c1", "press #3")], false, true);
    assert!(save_out.results[0].ok);

    // 2. Send message (#4) still prompts, and attaches a safe suggested_rule (Send -> Allow).
    let join = thread::spawn(move || {
        let out = s.act(vec![line("c2", "press #4")], false, true);
        (out, s)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(p) = hub.pending_full().first() {
            let sr = p.suggested_rule.as_ref().expect("Send should suggest a safe app rule");
            assert_eq!(sr.app, "FixtureApp.exe");
            assert_eq!(sr.matcher, RuleMatcher::Send);
            assert_eq!(sr.action, RuleAction::Allow);
            assert!(hub.reply(&p.request.confirm_id, Decision::Cancel));
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    let (_out, mut s) = join.join().unwrap();

    // 3. Delete file (#5) prompts with suggested_rule = None (never one-click permanently allowlisted).
    let join = thread::spawn(move || s.act(vec![line("c3", "press #5")], false, true));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(p) = hub.pending_full().first() {
            assert!(p.suggested_rule.is_none(), "Delete must never offer a one-click remember rule");
            assert!(hub.reply(&p.request.confirm_id, Decision::Cancel));
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    let _ = join.join().unwrap();
}
