//! MCP JSON-RPC server: initialize, tools/list, tools/call over a shared `Session`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use autogui_brain::{create_provider, BrainRunner, LocalDecider, ProviderConfig, RunConfig};
use autogui_core::{base64_encode, ActLine, PointStrategy, Session, StepKind, WorkflowStep, MAX_WORKFLOW_STEPS};
use autogui_protocol::{
    AxElements, CaptureScope, FastBrainConfig, Mode, Rect, SessionBind, StopSource, ThinkingEffort, ThinkingMode,
};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SERVER_NAME: &str = "autogui";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Tools implemented in AutoGUI MCP (10 tools: 9 core + `gui_fast_run` local fast multimodal executor).
pub const IMPLEMENTED_TOOLS: &[&str] = &[
    "gui_list_windows",
    "gui_bind_session",
    "gui_observe",
    "gui_ax_query",
    "gui_act",
    "gui_point",
    "gui_annotate",
    "gui_workflow",
    "gui_fast_run",
    "gui_stop",
];

pub struct Server {
    session: Arc<Mutex<Session>>,
    fast_brain: Arc<Mutex<FastBrainConfig>>,
    tools: Vec<Value>,
    batch_seq: u64,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct ListWindowsArgs {
    include_minimized: bool,
}

fn default_private() -> CaptureScope {
    CaptureScope::Private
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindArgs {
    mode: Mode,
    #[serde(default = "default_private")]
    capture_scope: CaptureScope,
    #[serde(default)]
    target_app: Option<String>,
    #[serde(default)]
    target_pid: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct ObserveArgs {
    include_image: bool,
    include_ax: bool,
    max_ax_elements: u32,
    force_fresh: bool,
}

impl Default for ObserveArgs {
    fn default() -> Self {
        Self { include_image: true, include_ax: true, max_ax_elements: 64, force_fresh: false }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AxQueryArgs {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    name_contains: Option<String>,
    #[serde(default = "default_max_results")]
    max_results: u32,
}

fn default_max_results() -> u32 {
    24
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActArgs {
    lines: Vec<String>,
    #[serde(default = "default_true")]
    verify_roi: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PointArgs {
    target: String,
    #[serde(default = "default_strategy")]
    strategy: String,
}

fn default_strategy() -> String {
    "auto".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnnotateArgs {
    op: String,
    #[serde(default)]
    draw_id: Option<String>,
    #[serde(default)]
    rect: Option<Vec<i64>>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    keep: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowStepArg {
    kind: String,
    expr: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowArgs {
    action: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    params: Option<BTreeMap<String, String>>,
    #[serde(default)]
    steps: Option<Vec<WorkflowStepArg>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FastRunArgs {
    task: String,
    #[serde(default)]
    max_turns: Option<u32>,
    #[serde(default)]
    include_image: Option<bool>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    thinking_effort: Option<String>,
    #[serde(default = "default_true")]
    verify_roi: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {}

fn tool_ok(text: String) -> Value {
    json!({ "content": [ { "type": "text", "text": text } ], "isError": false })
}

fn tool_err(code: &str, message: impl AsRef<str>) -> Value {
    let payload = json!({ "error_code": code, "message": message.as_ref() }).to_string();
    json!({ "content": [ { "type": "text", "text": payload } ], "isError": true })
}

fn backend_err(err: autogui_core::BackendError) -> Value {
    tool_err(err.code.as_str(), err.message)
}

fn invalid_args(message: impl AsRef<str>) -> Value {
    tool_err("invalid_arguments", message)
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn parse_args<T: for<'de> Deserialize<'de>>(args: &Value) -> Result<T, Value> {
    if !args.is_object() {
        return Err(invalid_args("arguments must be a JSON object"));
    }
    serde_json::from_value::<T>(args.clone()).map_err(|e| invalid_args(e.to_string()))
}

fn ax_to_value(ax: &AxElements) -> Value {
    let mut elements = Vec::with_capacity(ax.elements.len());
    for e in &ax.elements {
        elements.push(json!({
            "ref_id": e.ref_id,
            "role": e.role,
            "name": e.name,
            "rect": [e.rect.x, e.rect.y, e.rect.width, e.rect.height],
            "enabled": e.enabled,
            "patterns": e.patterns,
        }));
    }
    json!({
        "generation": ax.generation,
        "owner": ax.owner,
        "elements": elements,
    })
}

fn parse_step_kind(s: &str) -> Option<StepKind> {
    match s {
        "dsl" => Some(StepKind::Dsl),
        "wait_for" => Some(StepKind::WaitFor),
        "expect" => Some(StepKind::Expect),
        "sleep_ms" => Some(StepKind::SleepMs),
        _ => None,
    }
}

impl Server {
    pub fn new(session: Session) -> Self {
        Self::from_shared(Arc::new(Mutex::new(session)))
    }

    /// Share a session between the MCP server and an in-process companion UI / daemon.
    pub fn from_shared(session: Arc<Mutex<Session>>) -> Self {
        Self::with_fast_brain(session, Arc::new(Mutex::new(FastBrainConfig::default())))
    }

    /// Share both a `Session` and live-editable `FastBrainConfig` (used by Companion & CLI).
    pub fn with_fast_brain(session: Arc<Mutex<Session>>, fast_brain: Arc<Mutex<FastBrainConfig>>) -> Self {
        let contract: Value =
            serde_json::from_str(include_str!("../../../protocol/v1/mcp-tools.json")).expect("valid mcp-tools.json");
        let tools = contract["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter(|t| t["name"].as_str().map(|n| IMPLEMENTED_TOOLS.contains(&n)).unwrap_or(false))
            .cloned()
            .collect();
        Self { session, fast_brain, tools, batch_seq: 0 }
    }

    pub fn shared(&self) -> Arc<Mutex<Session>> {
        self.session.clone()
    }

    pub fn fast_brain_handle(&self) -> Arc<Mutex<FastBrainConfig>> {
        self.fast_brain.clone()
    }

    pub fn set_fast_brain(&self, cfg: FastBrainConfig) {
        *self.fast_brain.lock().unwrap_or_else(|e| e.into_inner()) = cfg.normalized();
    }

    fn lock(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Handle one JSON-RPC message. Returns `None` for notifications (no response).
    pub fn handle(&mut self, msg: &Value) -> Option<Value> {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        if method.is_empty() {
            return match id {
                Some(id) if !id.is_null() => Some(jsonrpc_error(id, -32600, "invalid request: missing method")),
                _ => None,
            };
        }
        // Messages without an id are notifications and must not receive a response.
        let id = id.filter(|v| !v.is_null())?;

        match method {
            "initialize" => {
                // Remember the connecting agent so companion UIs can show who is driving.
                if let Some(name) = msg.pointer("/params/clientInfo/name").and_then(Value::as_str) {
                    let name: String = name.trim().chars().take(48).collect();
                    if !name.is_empty() {
                        self.lock().set_active_agent(Some(name));
                    }
                }
                let requested = msg
                    .pointer("/params/protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);
                let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                    requested
                } else {
                    SUPPORTED_PROTOCOL_VERSIONS[0]
                };
                Some(jsonrpc_result(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
                        "instructions": "AutoGUI desktop control. Default mode is dry-run. Call gui_list_windows, gui_bind_session, gui_observe, then gui_act. For multi-step sub-tasks on a bound window, you may call gui_fast_run to delegate the observe-act-verify loop to AutoGUI's local fast multimodal executor (if enabled by the user in AutoGUI Companion Settings -> Fast Model) instead of round-tripping every step. Prefer background mode (#N element actions + background scroll) over drive mode for browsers and standard desktop apps so you never steal the user's mouse or keyboard focus. Workspace Guard is active by default (behind or split): NEVER maximize or fullscreen the target window, NEVER press Maximize/Win+Up/F11, and NEVER spawn a shell browser window over the user's chat when an existing browser window (even minimized) can be bound via gui_bind_session (which restores it silently without stealing focus). Drive mode (requires local human 'Allow Drive mode' consent in tray/panel or --allow-drive) supports click, move, drag X1 Y1 X2 Y2, stroke X1 Y1 X2 Y2 ..., mousedown/mouseup, type and press; human mouse/key input or double-Esc immediately stops and releases all held keys/buttons. High-risk actions require explicit human approval; they fail closed without it. gui_point never clicks; gui_annotate only draws overlay hints."
                    }),
                ))
            }
            "ping" => Some(jsonrpc_result(id, json!({}))),
            "tools/list" => Some(jsonrpc_result(id, json!({ "tools": self.tools }))),
            "tools/call" => {
                let name = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
                if !self.tools.iter().any(|t| t["name"].as_str() == Some(name)) {
                    return Some(jsonrpc_error(id, -32602, &format!("unknown tool '{name}'")));
                }
                let args = msg.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
                let result = self.call_tool(name, &args);
                Some(jsonrpc_result(id, result))
            }
            other => Some(jsonrpc_error(id, -32601, &format!("method not found: {other}"))),
        }
    }

    pub fn call_tool(&mut self, name: &str, args: &Value) -> Value {
        match name {
            "gui_list_windows" => self.tool_list_windows(args),
            "gui_bind_session" => self.tool_bind_session(args),
            "gui_observe" => self.tool_observe(args),
            "gui_ax_query" => self.tool_ax_query(args),
            "gui_act" => self.tool_act(args),
            "gui_point" => self.tool_point(args),
            "gui_annotate" => self.tool_annotate(args),
            "gui_workflow" => self.tool_workflow(args),
            "gui_fast_run" => self.tool_fast_run(args),
            "gui_stop" => self.tool_stop(args),
            other => tool_err("unsupported", format!("tool '{other}' is not implemented")),
        }
    }

    fn tool_list_windows(&mut self, args: &Value) -> Value {
        let a: ListWindowsArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        match self.lock().list_windows(a.include_minimized) {
            Ok(windows) => {
                let items: Vec<Value> = windows
                    .iter()
                    .map(|w| {
                        json!({
                            "pid": w.pid,
                            "hwnd": w.hwnd,
                            "title": w.title,
                            "executable": w.executable,
                            "exe_name": w.exe_name(),
                            "rect": [w.rect.x, w.rect.y, w.rect.width, w.rect.height],
                            "minimized": w.minimized,
                            "can_background": w.can_background,
                            "start_time_ns": w.start_time_ns,
                        })
                    })
                    .collect();
                tool_ok(json!({ "windows": items }).to_string())
            }
            Err(e) => backend_err(e),
        }
    }

    fn tool_bind_session(&mut self, args: &Value) -> Value {
        let a: BindArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if a.target_pid == Some(0) {
            return invalid_args("target_pid must be >= 1");
        }
        if let Some(app) = &a.target_app {
            if app.chars().count() > 256 {
                return invalid_args("target_app is too long");
            }
        }
        let req = SessionBind {
            capture_scope: a.capture_scope,
            target_app: a.target_app,
            target_pid: a.target_pid,
            mode: Some(a.mode),
        };
        let (res, guard) = {
            let mut s = self.lock();
            let res = s.bind(req);
            let guard = s.workspace_guard();
            (res, guard)
        };
        match res {
            Ok(state) => tool_ok(json!({ "ok": true, "state": state, "workspace_guard": guard }).to_string()),
            Err(e) => backend_err(e),
        }
    }

    fn tool_observe(&mut self, args: &Value) -> Value {
        let a: ObserveArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if a.max_ax_elements == 0 || a.max_ax_elements > 128 {
            return invalid_args("max_ax_elements must be in 1..=128");
        }
        let (obs, guard) = {
            let mut s = self.lock();
            let obs = match s.observe(a.include_image, a.include_ax, a.max_ax_elements as usize, a.force_fresh) {
                Ok(obs) => obs,
                Err(e) => return backend_err(e),
            };
            (obs, s.workspace_guard())
        };
        let mut content: Vec<Value> = Vec::new();
        let mut frame_meta = Value::Null;
        let mut image = None;
        if let Some(f) = &obs.frame {
            frame_meta = json!({
                "seq": f.meta.seq,
                "width": f.meta.width,
                "height": f.meta.height,
                "dpi_scale": f.meta.dpi_scale,
                "changed": f.meta.changed,
                "password_masked": f.meta.password_masked,
                "owner": f.meta.owner,
                "included": true,
            });
            image = Some(base64_encode(&f.jpeg));
        }
        let mut payload = json!({
            "state": obs.state,
            "workspace_guard": guard,
            "unchanged": obs.unchanged,
            "frame": frame_meta,
        });
        if let Some(ax) = &obs.ax {
            payload["ax"] = ax_to_value(ax);
        }
        content.push(json!({ "type": "text", "text": payload.to_string() }));
        if let Some(data) = image {
            content.push(json!({ "type": "image", "data": data, "mimeType": "image/jpeg" }));
        }
        json!({ "content": content, "isError": false })
    }

    fn tool_ax_query(&mut self, args: &Value) -> Value {
        let a: AxQueryArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if a.max_results == 0 || a.max_results > 64 {
            return invalid_args("max_results must be in 1..=64");
        }
        if let Some(r) = &a.role {
            if r.chars().count() > 64 {
                return invalid_args("role is too long");
            }
        }
        if let Some(n) = &a.name_contains {
            if n.chars().count() > 200 {
                return invalid_args("name_contains is too long");
            }
        }
        match self.lock().ax_query(a.role.as_deref(), a.name_contains.as_deref(), a.max_results as usize) {
            Ok(ax) => tool_ok(ax_to_value(&ax).to_string()),
            Err(e) => backend_err(e),
        }
    }

    fn tool_act(&mut self, args: &Value) -> Value {
        let a: ActArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if a.lines.is_empty() || a.lines.len() > 16 {
            return invalid_args("lines must contain 1..=16 entries");
        }
        for (i, l) in a.lines.iter().enumerate() {
            if l.trim().is_empty() || l.chars().count() > 1200 {
                return invalid_args(format!("lines[{i}] must be 1..=1200 characters"));
            }
        }
        self.batch_seq += 1;
        let batch_id = format!("batch-{}", self.batch_seq);
        let lines: Vec<ActLine> = a
            .lines
            .iter()
            .enumerate()
            .map(|(i, dsl)| ActLine { cmd_id: format!("c{}", i + 1), dsl: dsl.clone() })
            .collect();
        let outcome = self.lock().act(lines, a.verify_roi, true);
        let payload = json!({
            "batch_id": batch_id,
            "results": outcome.results,
            "clocks": outcome.clocks,
            "state": outcome.state,
        });
        tool_ok(payload.to_string())
    }

    fn tool_point(&mut self, args: &Value) -> Value {
        let a: PointArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let target = a.target.trim();
        if target.is_empty() || target.chars().count() > 240 {
            return invalid_args("target must be 1..=240 characters");
        }
        let Some(strategy) = PointStrategy::parse(&a.strategy) else {
            return invalid_args("strategy must be auto|ax_only|ocr_only|vlm");
        };
        let result = self.lock().point(target, strategy);
        match serde_json::to_value(&result) {
            Ok(v) => tool_ok(v.to_string()),
            Err(e) => tool_err("backend_error", format!("serialize point result: {e}")),
        }
    }

    fn tool_annotate(&mut self, args: &Value) -> Value {
        let a: AnnotateArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let rect = match &a.rect {
            None => None,
            Some(v) => {
                if v.len() != 4 {
                    return invalid_args("rect must be an array of 4 integers [x, y, width, height]");
                }
                let mut r = [0i32; 4];
                for (i, val) in v.iter().enumerate() {
                    match i32::try_from(*val) {
                        Ok(x) => r[i] = x,
                        Err(_) => return invalid_args("rect values must fit in 32-bit integers"),
                    }
                }
                Some(Rect::new(r[0], r[1], r[2], r[3]))
            }
        };
        let outcome = match self.lock().annotate(
            &a.op,
            a.draw_id.as_deref(),
            rect,
            a.text.as_deref(),
            a.color.as_deref(),
            a.keep,
        ) {
            Ok(o) => o,
            Err(e) => return backend_err(e),
        };
        match serde_json::to_value(&outcome) {
            Ok(v) => tool_ok(json!({ "ok": true, "outcome": v }).to_string()),
            Err(e) => tool_err("backend_error", format!("serialize annotate outcome: {e}")),
        }
    }

    fn tool_workflow(&mut self, args: &Value) -> Value {
        let a: WorkflowArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        match a.action.trim().to_ascii_lowercase().as_str() {
            "list" => {
                let workflows = self.lock().workflow_list();
                match serde_json::to_value(&workflows) {
                    Ok(v) => tool_ok(json!({ "workflows": v }).to_string()),
                    Err(e) => tool_err("backend_error", format!("serialize workflows: {e}")),
                }
            }
            "save" => {
                let Some(name) = a.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return invalid_args("save requires 'name'");
                };
                let Some(raw_steps) = a.steps.as_ref() else {
                    return invalid_args("save requires 'steps'");
                };
                if raw_steps.is_empty() || raw_steps.len() > MAX_WORKFLOW_STEPS {
                    return invalid_args("steps must contain 1..=16 entries");
                }
                let mut steps = Vec::with_capacity(raw_steps.len());
                for (i, s) in raw_steps.iter().enumerate() {
                    let Some(kind) = parse_step_kind(s.kind.trim()) else {
                        return invalid_args(format!(
                            "steps[{i}].kind must be dsl|wait_for|expect|sleep_ms"
                        ));
                    };
                    steps.push(WorkflowStep { kind, expr: s.expr.clone() });
                }
                match self.lock().workflow_save(name, steps) {
                    Ok(wf) => tool_ok(json!({ "ok": true, "workflow": wf }).to_string()),
                    Err(e) => backend_err(e),
                }
            }
            "run" => {
                let Some(name) = a.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return invalid_args("run requires 'name'");
                };
                let params = a.params.unwrap_or_default();
                let outcome = self.lock().workflow_run(name, &params);
                match serde_json::to_value(&outcome) {
                    Ok(v) => tool_ok(v.to_string()),
                    Err(e) => tool_err("backend_error", format!("serialize workflow outcome: {e}")),
                }
            }
            "delete" => {
                let Some(name) = a.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return invalid_args("delete requires 'name'");
                };
                match self.lock().workflow_delete(name) {
                    Ok(deleted) => tool_ok(json!({ "ok": true, "name": name, "deleted": deleted }).to_string()),
                    Err(e) => backend_err(e),
                }
            }
            other => invalid_args(format!("action must be list|save|run|delete, got '{other}'")),
        }
    }

    fn tool_fast_run(&mut self, args: &Value) -> Value {
        let a: FastRunArgs = match parse_args(args) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let task = a.task.trim();
        if task.is_empty() || task.len() > 2000 {
            return invalid_args("task must be 1..=2000 characters");
        }
        let thinking_override = match a.thinking.as_deref() {
            None => None,
            Some(raw) => match ThinkingMode::parse(raw) {
                Some(m) => Some(m),
                None => return invalid_args(format!("thinking must be off|on|auto, got '{raw}'")),
            },
        };
        let effort_override = match a.thinking_effort.as_deref() {
            None => None,
            Some(raw) => match ThinkingEffort::parse(raw) {
                Some(e) => Some(e),
                None => return invalid_args(format!("thinking_effort must be auto|low|medium|high|max, got '{raw}'")),
            },
        };
        if let Some(mt) = a.max_turns {
            if !(1..=20).contains(&mt) {
                return invalid_args("max_turns must be between 1 and 20");
            }
        }

        let fb = self.fast_brain.lock().unwrap_or_else(|e| e.into_inner()).clone().normalized();
        if !fb.enabled {
            return tool_err(
                "fast_brain_disabled",
                "Local fast model is disabled. Ask the user to enable and configure it in AutoGUI Companion (Settings -> Fast Model), or fall back to gui_observe + gui_act.",
            );
        }

        let pcfg = match ProviderConfig::from_fast_brain(&fb, thinking_override, effort_override) {
            Ok(c) => c,
            Err(e) => return tool_err("fast_brain_not_configured", e),
        };
        let effective_thinking = pcfg.thinking;
        let effective_effort = pcfg.thinking_effort;
        let provider = match create_provider(pcfg) {
            Ok(p) => p,
            Err(e) => return tool_err("fast_brain_not_configured", e.to_string()),
        };

        let run_cfg = RunConfig {
            max_turns: a.max_turns.unwrap_or(fb.max_turns).clamp(1, 20),
            include_image: a.include_image.unwrap_or(fb.include_image),
            verify_roi: a.verify_roi,
            ..RunConfig::default()
        };

        let mut session = self.lock();
        let runner = BrainRunner::new(provider.as_ref(), &LocalDecider, run_cfg);
        match runner.run(&mut session, task) {
            Ok(outcome) => tool_ok(
                json!({
                    "ok": outcome.ok,
                    "provider": outcome.provider,
                    "format": fb.format.as_str(),
                    "thinking": effective_thinking.as_str(),
                    "thinking_effort": effective_effort.as_str(),
                    "mode": outcome.mode,
                    "turns": outcome.turns,
                    "commands": outcome.commands,
                    "says": outcome.says,
                    "done_summary": outcome.done_summary,
                    "stop_reason": outcome.stop_reason,
                    "ttfa_ms": outcome.ttfa_ms,
                    "total_ms": outcome.total_ms,
                    "state": outcome.state,
                })
                .to_string(),
            ),
            Err(e) => tool_err("fast_brain_error", e.to_string()),
        }
    }

    fn tool_stop(&mut self, args: &Value) -> Value {
        if let Err(e) = parse_args::<StopArgs>(args) {
            return e;
        }
        let out = self.lock().stop(StopSource::McpStop);
        tool_ok(
            json!({
                "ok": true,
                "cancelled_approvals": out.cancelled_approvals,
                "released_keys": out.released_keys,
                "state": out.state,
            })
            .to_string(),
        )
    }
}
