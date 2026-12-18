//! Streaming line-by-line planner loop (`BrainRunner`) driving a `Session` with an independent `Decider`.

use std::ops::ControlFlow;
use std::time::Instant;

use autogui_core::{ActLine, PointStrategy, Session};
use autogui_protocol::{CommandResult, ErrorCode, Mode, Platform, SessionState};
use serde::Serialize;

use crate::decider::{DecideAnswer, DecideQuestion, Decider};
use crate::provider::{BrainError, PlanRequest, Provider};
use crate::sse::PlanEvent;

/// Runtime configuration for `BrainRunner::run`.
#[derive(Debug, Clone)]
pub struct RunConfig {
    pub max_turns: u32,
    pub max_commands_per_turn: usize,
    pub include_image: bool,
    pub max_ax_elements: u32,
    pub verify_roi: bool,
    pub app_notes: Vec<String>,
    /// Optional platform override (defaults to current host OS).
    pub platform: Platform,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            max_turns: 6,
            max_commands_per_turn: 12,
            include_image: true,
            max_ax_elements: 64,
            verify_roi: true,
            app_notes: Vec::new(),
            platform: current_platform(),
        }
    }
}

fn current_platform() -> Platform {
    #[cfg(target_os = "macos")]
    {
        Platform::Macos
    }
    #[cfg(target_os = "linux")]
    {
        Platform::Linux
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Platform::Windows
    }
}

/// One streamed event handled during a run (for structured JSON output & debugging).
#[derive(Debug, Clone, Serialize)]
pub struct ExecutedStep {
    pub turn: u32,
    pub cmd_id: String,
    pub dsl: String,
    pub result: CommandResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decider_risk: Option<DecideAnswer>,
}

/// Complete outcome of a `BrainRunner::run` execution.
#[derive(Debug, Clone, Serialize)]
pub struct RunOutcome {
    pub ok: bool,
    pub task: String,
    pub provider: String,
    pub decider: String,
    pub mode: Mode,
    pub turns: u32,
    pub commands: Vec<ExecutedStep>,
    pub says: Vec<String>,
    pub notes: Vec<String>,
    pub done_summary: Option<String>,
    pub stop_reason: Option<String>,
    pub ttfa_ms: Option<f64>,
    pub total_ms: f64,
    pub state: SessionState,
}

/// Coordinates `Session`, streaming `Provider`, and fast `Decider`.
pub struct BrainRunner<'a> {
    provider: &'a dyn Provider,
    decider: &'a dyn Decider,
    config: RunConfig,
}

impl<'a> BrainRunner<'a> {
    pub fn new(provider: &'a dyn Provider, decider: &'a dyn Decider, config: RunConfig) -> Self {
        Self { provider, decider, config }
    }

    pub fn run(&self, session: &mut Session, task: &str) -> Result<RunOutcome, BrainError> {
        let task = task.trim();
        if task.is_empty() {
            return Err(BrainError::new("task text must not be empty"));
        }

        let started = Instant::now();
        let mut commands: Vec<ExecutedStep> = Vec::new();
        let mut says: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut history: Vec<String> = Vec::new();
        let mut done_summary: Option<String> = None;
        let mut stop_reason: Option<String> = None;
        let mut ttfa_ms: Option<f64> = None;
        let mut cmd_seq: u64 = 0;
        let mut turns_completed: u32 = 0;
        let max_turns = self.config.max_turns.clamp(1, 32);

        for turn in 1..=max_turns {
            turns_completed = turn;
            let state = session.state();
            if state.paused {
                stop_reason = Some(state.pause_reason.unwrap_or_else(|| "session paused".into()));
                break;
            }

            let obs = session
                .observe(self.config.include_image, true, self.config.max_ax_elements as usize, turn == 1)
                .map_err(|e| BrainError::new(format!("observe failed ({}): {}", e.code.as_str(), e.message)))?;
            let ax_elements = obs.ax.map(|a| a.elements).unwrap_or_default();
            let target_app = obs
                .state
                .bound_process
                .as_ref()
                .map(|b| format!("{} (pid {})", b.exe_name(), b.pid));

            let req = PlanRequest {
                task: task.to_string(),
                platform: self.config.platform,
                mode: obs.state.mode,
                turn,
                target_app,
                frame_jpeg: obs.frame.map(|f| f.jpeg),
                ax_elements: ax_elements.clone(),
                history: history.clone(),
                app_notes: self.config.app_notes.clone(),
            };

            let mut turn_commands: usize = 0;
            let mut turn_done: Option<String> = None;
            let mut turn_last_error: Option<String> = None;
            let mut abort_entire_run: Option<String> = None;
            let mut need_fresh_turn = false;

            self.provider.stream_plan(&req, &mut |ev| match ev {
                PlanEvent::Note(n) => {
                    notes.push(n);
                    ControlFlow::Continue(())
                }
                PlanEvent::Say(s) => {
                    says.push(s.clone());
                    history.push(format!("say: {s}"));
                    ControlFlow::Continue(())
                }
                PlanEvent::Done(summary) => {
                    turn_done = Some(summary);
                    ControlFlow::Break(())
                }
                PlanEvent::Point { target } => {
                    let pt = session.point(&target, PointStrategy::Auto);
                    if let Some(best) = pt.candidates.first() {
                        history.push(format!(
                            "point \"{target}\" -> ({}, {}) via {} (ref={:?}, name={:?})",
                            best.x, best.y, best.source, best.ref_id, best.name
                        ));
                    } else {
                        history.push(format!("point \"{target}\" -> not found ({})", pt.notes.join("; ")));
                    }
                    need_fresh_turn = true;
                    ControlFlow::Break(())
                }
                PlanEvent::DslLine(dsl) => {
                    if turn_commands >= self.config.max_commands_per_turn {
                        history.push("turn command cap reached; observing fresh state".into());
                        need_fresh_turn = true;
                        return ControlFlow::Break(());
                    }
                    turn_commands += 1;
                    cmd_seq += 1;
                    let cmd_id = format!("b{turn}-{cmd_seq}");

                    // Consult the fast independent Decider for advisory risk telemetry (cannot weaken Safety Gate).
                    let target_name = extract_ref_id(&dsl)
                        .and_then(|id| ax_elements.iter().find(|e| e.ref_id == id))
                        .and_then(|e| e.name.clone());
                    let risk_answer = self.decider.decide(&DecideQuestion::IsActionRisky {
                        dsl: dsl.clone(),
                        target_name,
                    });

                    let outcome = session.act(
                        vec![ActLine { cmd_id: cmd_id.clone(), dsl: dsl.clone() }],
                        self.config.verify_roi,
                        true,
                    );
                    if ttfa_ms.is_none() {
                        ttfa_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                    }

                    if let Some(res) = outcome.results.into_iter().next() {
                        let ok = res.ok;
                        let err_code = res.error_code;
                        let err_msg = res.message.clone();
                        history.push(format!(
                            "cmd `{dsl}` -> ok={ok} via={:?} roi={:?} err={:?}",
                            res.via, res.roi_changed, err_code
                        ));
                        commands.push(ExecutedStep {
                            turn,
                            cmd_id,
                            dsl,
                            result: res,
                            decider_risk: Some(risk_answer),
                        });

                        if !ok {
                            let code_str = err_code.map(|c| c.as_str()).unwrap_or("error").to_string();
                            turn_last_error = Some(code_str.clone());

                            // Human rejection / stop / missing approval UI stops the whole run immediately.
                            if is_terminal_stop_error(err_code) {
                                abort_entire_run = Some(format!(
                                    "{code_str}: {}",
                                    err_msg.unwrap_or_else(|| "stopped".into())
                                ));
                                return ControlFlow::Break(());
                            }

                            // Otherwise ask Decider whether remaining streamed lines are stale.
                            let stale = self.decider.decide(&DecideQuestion::IsPlanStale {
                                task: task.to_string(),
                                error_code: code_str,
                                detail: err_msg.unwrap_or_default(),
                            });
                            if stale.verdict {
                                need_fresh_turn = true;
                                return ControlFlow::Break(());
                            }
                        }
                    }
                    ControlFlow::Continue(())
                }
            })?;

            if let Some(reason) = abort_entire_run {
                stop_reason = Some(reason);
                break;
            }

            if let Some(summary) = turn_done {
                let done_check = self.decider.decide(&DecideQuestion::IsTaskDone {
                    task: task.to_string(),
                    summary: summary.clone(),
                    commands_run: commands.len(),
                    last_error: turn_last_error.clone(),
                });
                if done_check.verdict || turn == max_turns {
                    done_summary = Some(summary);
                    break;
                }
                history.push(format!("decider: task not done yet ({}); continue", done_check.reason));
                continue;
            }

            if !need_fresh_turn && turn_commands == 0 {
                stop_reason = Some("planner emitted no commands or done directive".into());
                break;
            }
        }

        let final_state = session.state();
        let ok = stop_reason.is_none() && (done_summary.is_some() || !commands.is_empty());
        Ok(RunOutcome {
            ok,
            task: task.to_string(),
            provider: self.provider.spec().to_string(),
            decider: self.decider.name().to_string(),
            mode: final_state.mode,
            turns: turns_completed,
            commands,
            says,
            notes,
            done_summary,
            stop_reason,
            ttfa_ms,
            total_ms: started.elapsed().as_secs_f64() * 1000.0,
            state: final_state,
        })
    }
}

fn is_terminal_stop_error(code: Option<ErrorCode>) -> bool {
    matches!(
        code,
        Some(
            ErrorCode::KillSwitch
                | ErrorCode::UserTakeover
                | ErrorCode::ApprovalCanceled
                | ErrorCode::ApprovalTimeout
                | ErrorCode::NoApprovalUi
                | ErrorCode::DriveConsentRequired
                | ErrorCode::BackgroundRequiresPrivate
                | ErrorCode::ElevatedWindowBlocked
        )
    )
}

fn extract_ref_id(dsl: &str) -> Option<u32> {
    for tok in dsl.split_whitespace() {
        if let Some(rest) = tok.strip_prefix('#') {
            if let Ok(id) = rest.parse::<u32>() {
                return Some(id);
            }
        }
    }
    None
}
