//! `autogui` unified CLI: MCP server, diagnostics, fixture app and approval console client.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use autogui_brain::{
    create_decider, create_provider, provider_env_status, BrainRunner, DeciderSpec, ProviderConfig, ProviderSpec,
    RunConfig,
};
use autogui_core::{
    load_clock_reports, summarize_clocks, ApprovalHub, ClockRecorder, OsBackend, PointStrategy, Session, SessionConfig,
    StageStats, VlmConfig,
};
use autogui_mcp::{
    default_approval_file, default_companion_file, discover_live_companion, fetch_pending, read_console_info,
    reply_approval, serve_http, serve_stdio, start_approval_console, DynamicStdioBridge, Server,
};
use autogui_protocol::{
    CaptureScope, Decision, FastBrainConfig, Mode, PointerTolerance, SessionBind, ThinkingEffort, ThinkingMode,
};
use serde_json::json;

const USAGE: &str = "\
autogui - safe desktop GUI agent base for Codex / Claude Code / Cursor (MCP)

USAGE:
  autogui mcp [OPTIONS]                 Run MCP server (auto-bridges to running Companion over stdio)
  autogui run [OPTIONS]                 Run the built-in streaming planner + decider
  autogui replay [PATH] [--limit N] [--json]    Inspect six-clocks JSONL latency table
  autogui bench [OPTIONS]               Measure local capture, AX and OCR latency (no model/input)
  autogui doctor [--capture-test]       Print environment diagnostics as JSON
  autogui list-windows [--include-minimized]
  autogui fixture-app [--title T] [--sentinel S]
  autogui pending [--approval-file PATH]        List pending human approvals
  autogui approve <confirm_id> [--decision allow_once|cancel] [--approval-file PATH]

RUN OPTIONS:
  --text <TASK>                           Task prompt (required)
  --provider <vendor:model>               Planner provider (default: fake:demo; supports openai, anthropic, gemini, openrouter, deepseek, opencode-go, ollama, lmstudio, openai-compatible, fake)
  --decider <local|structured:v:m>        Fast decider backend (default: local)
  --base-url <URL>                        Explicit base URL override for the planner provider
  --key-env <ENV_VAR>                     Custom environment variable name holding the API key
  --thinking <off|on|auto>                Thinking mode for DeepSeek/OpenCode Go/compatible models (default: auto)
  --thinking-effort <auto|low|medium|high|max> Reasoning/thinking effort level (default: auto)
  --thinking-budget <N>                   Optional thinking token budget when --thinking on
  --header <Name: Value>                  Extra HTTP header (repeatable, e.g. for OpenCode Go or custom gateways)
  --mode dry-run|background|drive|guide   Operating mode (default: dry-run)
  --private <APP|TITLE> | --pid <PID>     Bind a target window in private scope
  --screen                                Use screen capture scope instead of private
  --allow-drive                           Explicit local consent for drive mode
  --max-turns <N>                         Max planner turns (default: 6)
  --no-image                              Omit screenshots (AX-only planning)
  --no-verify-roi                         Skip post-click ROI pixel verification
  --no-approval                           Disable local approval console (high-risk actions fail closed)
  --runs-dir <DIR>                        Six-clocks JSONL directory
  --approval-file <PATH>                  Approval console discovery file

MCP OPTIONS:
  --mode dry-run|background|drive|guide   Operating mode (default: dry-run)
  --private <APP|TITLE>                   Bind a target app/window in private scope
  --pid <PID>                             Bind a target process id
  --screen                                Use screen capture scope instead of private
  --allow-drive                           Explicit local consent for drive mode (SendInput)
  --tolerance sensitive|standard|controller   Pointer takeover tolerance (default: standard)
  --http <127.0.0.1:PORT>                 Serve loopback HTTP (requires AUTOGUI_MCP_TOKEN)
  --standalone                            Do not bridge to a running AutoGUI Companion
  --companion-file <PATH>                 Companion discovery file (default: %LOCALAPPDATA%\\AutoGUI\\companion.json)
  --no-approval                           Disable the local approval console (high-risk actions fail closed)
  --runs-dir <DIR>                        Six-clocks JSONL directory (default: %LOCALAPPDATA%\\AutoGUI\\runs)
  --approval-file <PATH>                  Approval console discovery file
  --workflows-file <PATH>                 Local workflows store (default: %LOCALAPPDATA%\\AutoGUI\\workflows.json)

  VLM pointer lane (gui_point stage 3) reads AUTOGUI_OLLAMA_URL (loopback only, default http://127.0.0.1:11434),
  AUTOGUI_VLM_MODEL (default qwen3-vl:2b-instruct) and AUTOGUI_VLM_TIMEOUT_MS.
";

fn default_runs_dir() -> PathBuf {
    data_dir().join("runs")
}

fn default_workflows_file() -> PathBuf {
    data_dir().join("workflows.json")
}

fn data_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(dir) => PathBuf::from(dir).join("AutoGUI"),
        None => std::env::temp_dir().join("AutoGUI"),
    }
}

fn parse_mode(s: &str) -> Result<Mode, String> {
    Mode::parse(s).ok_or_else(|| format!("invalid mode '{s}' (expected dry-run|background|drive|guide)"))
}

fn parse_tolerance(s: &str) -> Result<PointerTolerance, String> {
    match s {
        "sensitive" => Ok(PointerTolerance::Sensitive),
        "standard" => Ok(PointerTolerance::Standard),
        "controller" => Ok(PointerTolerance::Controller),
        other => Err(format!("invalid tolerance '{other}' (expected sensitive|standard|controller)")),
    }
}

#[cfg(windows)]
fn build_backend(tolerance: PointerTolerance) -> Result<Box<dyn OsBackend>, String> {
    autogui_os_windows::WindowsBackend::new(tolerance.max_px())
        .map(|b| Box::new(b) as Box<dyn OsBackend>)
        .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn build_backend(_tolerance: PointerTolerance) -> Result<Box<dyn OsBackend>, String> {
    Err("no OS backend is available for this platform in M1 (Windows first)".into())
}

#[derive(Clone)]
struct McpOpts {
    mode: Mode,
    mode_explicit: bool,
    private: Option<String>,
    pid: Option<u32>,
    screen: bool,
    allow_drive: bool,
    tolerance: PointerTolerance,
    http: Option<String>,
    standalone: bool,
    companion_file: PathBuf,
    no_approval: bool,
    runs_dir: PathBuf,
    approval_file: PathBuf,
    workflows_file: PathBuf,
}

fn parse_mcp_opts(args: &[String]) -> Result<McpOpts, String> {
    let mut mode: Option<Mode> = None;
    let mut private = None;
    let mut pid = None;
    let mut screen = false;
    let mut allow_drive = false;
    let mut tolerance = PointerTolerance::Standard;
    let mut http = None;
    let mut standalone = false;
    let mut companion_file = default_companion_file();
    let mut no_approval = false;
    let mut runs_dir = default_runs_dir();
    let mut approval_file = default_approval_file();
    let mut workflows_file = default_workflows_file();

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let mut value = |flag: &str| -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("{flag} requires a value"))
        };
        match flag {
            "--mode" => mode = Some(parse_mode(&value("--mode")?)?),
            "--private" => private = Some(value("--private")?),
            "--pid" => {
                let raw = value("--pid")?;
                let p: u32 = raw.parse().map_err(|_| format!("invalid --pid '{raw}'"))?;
                if p == 0 {
                    return Err("--pid must be >= 1".into());
                }
                pid = Some(p);
            }
            "--screen" => screen = true,
            "--allow-drive" => allow_drive = true,
            "--tolerance" => tolerance = parse_tolerance(&value("--tolerance")?)?,
            "--http" => http = Some(value("--http")?),
            "--standalone" => standalone = true,
            "--companion-file" => companion_file = PathBuf::from(value("--companion-file")?),
            "--no-approval" => no_approval = true,
            "--runs-dir" => runs_dir = PathBuf::from(value("--runs-dir")?),
            "--approval-file" => approval_file = PathBuf::from(value("--approval-file")?),
            "--workflows-file" => workflows_file = PathBuf::from(value("--workflows-file")?),
            other => return Err(format!("unknown mcp option '{other}'")),
        }
        i += 1;
    }

    Ok(McpOpts {
        mode_explicit: mode.is_some(),
        mode: mode.unwrap_or(Mode::DryRun),
        private,
        pid,
        screen,
        allow_drive,
        tolerance,
        http,
        standalone,
        companion_file,
        no_approval,
        runs_dir,
        approval_file,
        workflows_file,
    })
}

fn load_fast_brain_from_settings() -> FastBrainConfig {
    let path = std::env::var("AUTOGUI_SETTINGS_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("settings.json"));
    let Ok(raw) = std::fs::read_to_string(path) else {
        return FastBrainConfig::default();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return FastBrainConfig::default();
    };
    val.get("fast_brain")
        .and_then(|v| serde_json::from_value::<FastBrainConfig>(v.clone()).ok())
        .map(FastBrainConfig::normalized)
        .unwrap_or_default()
}

fn build_standalone_mcp_server(opts: &McpOpts, scope: CaptureScope) -> Result<Server, String> {
    let approval_hub = if opts.no_approval {
        None
    } else {
        let hub = ApprovalHub::new();
        match start_approval_console(hub.clone(), &opts.approval_file) {
            Ok(info) => {
                eprintln!(
                    "autogui: approval console on 127.0.0.1:{} (list: `autogui pending`, approve: `autogui approve <confirm_id>`)",
                    info.port
                );
                Some(hub)
            }
            Err(e) => {
                eprintln!("autogui: approval console unavailable ({e}); high-risk actions will fail closed");
                None
            }
        }
    };

    let backend = build_backend(opts.tolerance).map_err(|e| format!("failed to initialize OS backend: {e}"))?;
    let cfg = SessionConfig::new()
        .mode(opts.mode)
        .capture_scope(scope)
        .drive_consent(opts.allow_drive)
        .pointer_tolerance(opts.tolerance)
        .approval_hub(approval_hub)
        .clock_recorder(ClockRecorder::new(Some(opts.runs_dir.clone())))
        .workflow_path(Some(opts.workflows_file.clone()))
        .vlm(Some(VlmConfig::from_env()))
        .active_agent(Some("mcp".into()));
    let mut session = Session::new(backend, cfg);

    if opts.private.is_some() || opts.pid.is_some() {
        let req = SessionBind {
            capture_scope: scope,
            target_app: opts.private.clone(),
            target_pid: opts.pid,
            mode: Some(opts.mode),
        };
        match session.bind(req) {
            Ok(state) => {
                if let Some(b) = &state.bound_process {
                    eprintln!(
                        "autogui: bound to {} (pid {}) mode={} scope={:?}",
                        b.exe_name(),
                        b.pid,
                        state.mode.as_str(),
                        state.capture_scope
                    );
                }
            }
            Err(e) => return Err(format!("initial bind failed: {e}")),
        }
    } else {
        eprintln!("autogui: mode={} scope={:?} (no initial target bound)", opts.mode.as_str(), scope);
    }
    let fast_brain = Arc::new(Mutex::new(load_fast_brain_from_settings()));
    Ok(Server::with_fast_brain(Arc::new(Mutex::new(session)), fast_brain))
}

fn cmd_mcp(args: &[String]) -> i32 {
    let opts = match parse_mcp_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };
    if opts.mode == Mode::Drive && !opts.allow_drive {
        eprintln!("autogui: drive mode requires explicit local consent (pass --allow-drive)");
        return 2;
    }
    let scope = if opts.screen { CaptureScope::Screen } else { CaptureScope::Private };

    // Dynamic stdio bridge: automatically attaches to AutoGUI Companion whenever it is running
    // (including if Companion is launched or restarted AFTER Codex started `autogui mcp`),
    // and lazily falls back to a standalone server whenever Companion is absent.
    if opts.http.is_none() && !opts.standalone {
        let initial_bind = if opts.private.is_some() || opts.pid.is_some() || opts.mode_explicit {
            Some(SessionBind {
                capture_scope: scope,
                target_app: opts.private.clone(),
                target_pid: opts.pid,
                mode: Some(opts.mode),
            })
        } else {
            None
        };
        let opts_fallback = opts.clone();
        let mut bridge = DynamicStdioBridge::new(opts.companion_file.clone(), initial_bind, move || {
            build_standalone_mcp_server(&opts_fallback, scope)
        });
        return match bridge.run_stdio() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("autogui: MCP bridge error: {e}");
                1
            }
        };
    }

    let mut server = match build_standalone_mcp_server(&opts, scope) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };
    let result = match &opts.http {
        Some(addr) => match std::env::var("AUTOGUI_MCP_TOKEN") {
            Ok(token) => serve_http(&mut server, addr, &token),
            Err(_) => Err("--http requires the AUTOGUI_MCP_TOKEN environment variable (>= 16 chars)".into()),
        },
        None => serve_stdio(&mut server),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("autogui: MCP server error: {e}");
            1
        }
    }
}

fn cmd_doctor(args: &[String]) -> i32 {
    let capture_test = args.iter().any(|a| a == "--capture-test");
    let tolerance = PointerTolerance::Standard;
    let backend = match build_backend(tolerance) {
        Ok(b) => b,
        Err(e) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "ok": false, "platform": "windows", "error": e })).unwrap()
            );
            return 1;
        }
    };
    let elevated = backend.is_elevated();
    let mut session = Session::new(
        backend,
        SessionConfig::new().mode(Mode::DryRun).capture_scope(CaptureScope::Screen),
    );
    let windows = session.list_windows(false);
    let (windows_ok, window_count) = match &windows {
        Ok(w) => (true, w.len()),
        Err(_) => (false, 0),
    };
    let providers_map: serde_json::Map<String, serde_json::Value> = provider_env_status()
        .into_iter()
        .map(|(vendor, var, set)| (vendor.to_string(), json!({ "env": var, "configured": set })))
        .collect();
    let companion = discover_live_companion(&default_companion_file());
    let mut report = json!({
        "ok": windows_ok,
        "version": env!("CARGO_PKG_VERSION"),
        "platform": "windows",
        "elevated": elevated,
        "input_hooks": "installed",
        "windows_visible": window_count,
        "companion_running": companion.is_some(),
        "companion_addr": companion.as_ref().map(|c| c.addr.as_str()),
        "companion_file": default_companion_file().display().to_string(),
        "approval_file": default_approval_file().display().to_string(),
        "runs_dir": default_runs_dir().display().to_string(),
        "providers": providers_map,
    });
    if let Err(e) = &windows {
        report["windows_error"] = json!(e.message);
    }
    if capture_test {
        match session.observe(true, false, 4, true) {
            Ok(obs) => match obs.frame {
                Some(f) => {
                    report["capture"] = json!({
                        "ok": true,
                        "width": f.meta.width,
                        "height": f.meta.height,
                        "dpi_scale": f.meta.dpi_scale,
                        "jpeg_bytes": f.jpeg.len(),
                    })
                }
                None => report["capture"] = json!({ "ok": false, "error": "no frame returned" }),
            },
            Err(e) => report["capture"] = json!({ "ok": false, "error": e.message, "error_code": e.code.as_str() }),
        }
    }
    let ok = report["ok"].as_bool().unwrap_or(false)
        && report
            .get("capture")
            .and_then(|c| c.get("ok"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
    report["ok"] = json!(ok);
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if ok {
        0
    } else {
        1
    }
}

fn cmd_list_windows(args: &[String]) -> i32 {
    let include_minimized = args.iter().any(|a| a == "--include-minimized");
    let backend = match build_backend(PointerTolerance::Standard) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 1;
        }
    };
    let mut session = Session::new(
        backend,
        SessionConfig::new().mode(Mode::DryRun).capture_scope(CaptureScope::Private),
    );
    match session.list_windows(include_minimized) {
        Ok(windows) => {
            let items: Vec<_> = windows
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
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&json!({ "windows": items })).unwrap());
            0
        }
        Err(e) => {
            eprintln!("autogui: list_windows failed: {e}");
            1
        }
    }
}

fn cmd_fixture_app(args: &[String]) -> i32 {
    let mut title = "AutoGUI Fixture".to_string();
    let mut sentinel = "SentinelPass!123".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--title" => {
                i += 1;
                match args.get(i) {
                    Some(v) => title = v.clone(),
                    None => {
                        eprintln!("autogui: --title requires a value");
                        return 2;
                    }
                }
            }
            "--sentinel" => {
                i += 1;
                match args.get(i) {
                    Some(v) => sentinel = v.clone(),
                    None => {
                        eprintln!("autogui: --sentinel requires a value");
                        return 2;
                    }
                }
            }
            other => {
                eprintln!("autogui: unknown fixture-app option '{other}'");
                return 2;
            }
        }
        i += 1;
    }
    #[cfg(windows)]
    {
        match autogui_os_windows::fixture::run_fixture(&title, &sentinel) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("autogui: fixture-app failed: {e}");
                1
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (title, sentinel);
        eprintln!("autogui: fixture-app is only available on Windows");
        1
    }
}

fn read_approval_file(args: &[String]) -> Result<PathBuf, String> {
    let mut path = default_approval_file();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--approval-file" {
            i += 1;
            path = PathBuf::from(args.get(i).ok_or_else(|| "--approval-file requires a value".to_string())?);
        }
        i += 1;
    }
    Ok(path)
}

fn cmd_pending(args: &[String]) -> i32 {
    let path: PathBuf = match read_approval_file(args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };
    let info = match read_console_info(&path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("autogui: no approval console info ({e}); is `autogui mcp` running?");
            return 1;
        }
    };
    match fetch_pending(&info) {
        Ok(pending) => {
            println!("{}", serde_json::to_string_pretty(&json!({ "pending": pending })).unwrap());
            if pending.is_empty() {
                eprintln!("autogui: no pending approvals");
            } else {
                for p in &pending {
                    eprintln!(
                        "autogui: pending {} [{}] {} (expires in <= {} ms) -> `autogui approve {}`",
                        p.confirm_id,
                        p.risk_category.as_str(),
                        p.summary,
                        p.expires_ms,
                        p.confirm_id
                    );
                }
            }
            0
        }
        Err(e) => {
            eprintln!("autogui: {e}");
            1
        }
    }
}

fn cmd_approve(args: &[String]) -> i32 {
    let mut confirm_id: Option<String> = None;
    let mut decision = Decision::AllowOnce;
    let mut path = default_approval_file();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--approval-file" => {
                i += 1;
                match args.get(i) {
                    Some(v) => path = PathBuf::from(v),
                    None => {
                        eprintln!("autogui: --approval-file requires a value");
                        return 2;
                    }
                }
            }
            "--decision" => {
                i += 1;
                match args.get(i).map(String::as_str) {
                    Some("allow_once") => decision = Decision::AllowOnce,
                    Some("cancel") => decision = Decision::Cancel,
                    _ => {
                        eprintln!("autogui: --decision must be allow_once or cancel");
                        return 2;
                    }
                }
            }
            other if other.starts_with("--") => {
                eprintln!("autogui: unknown option '{other}'");
                return 2;
            }
            other => {
                if confirm_id.is_none() {
                    confirm_id = Some(other.to_string());
                } else {
                    eprintln!("autogui: unexpected argument '{other}'");
                    return 2;
                }
            }
        }
        i += 1;
    }
    let Some(confirm_id) = confirm_id else {
        eprintln!("autogui: approve requires <confirm_id>");
        return 2;
    };
    let info = match read_console_info(&path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("autogui: cannot read approval console info: {e}");
            return 1;
        }
    };
    match reply_approval(&info, &confirm_id, decision) {
        Ok(true) => {
            println!(
                "{}",
                json!({ "ok": true, "confirm_id": confirm_id, "decision": if decision == Decision::AllowOnce { "allow_once" } else { "cancel" } })
            );
            0
        }
        Ok(false) => {
            println!("{}", json!({ "ok": false, "confirm_id": confirm_id, "error": "not_pending" }));
            1
        }
        Err(e) => {
            eprintln!("autogui: {e}");
            1
        }
    }
}

struct RunOpts {
    text: String,
    provider: String,
    decider: String,
    base_url: Option<String>,
    key_env: Option<String>,
    thinking: ThinkingMode,
    thinking_effort: ThinkingEffort,
    thinking_budget: Option<u32>,
    extra_headers: BTreeMap<String, String>,
    mode: Mode,
    private: Option<String>,
    pid: Option<u32>,
    screen: bool,
    allow_drive: bool,
    tolerance: PointerTolerance,
    max_turns: u32,
    include_image: bool,
    verify_roi: bool,
    no_approval: bool,
    runs_dir: PathBuf,
    approval_file: PathBuf,
    workflows_file: PathBuf,
}

fn parse_run_opts(args: &[String]) -> Result<RunOpts, String> {
    let mut text = None;
    let mut provider = "fake:demo".to_string();
    let mut decider = "local".to_string();
    let mut base_url = None;
    let mut key_env = None;
    let mut thinking = ThinkingMode::Auto;
    let mut thinking_effort = ThinkingEffort::Auto;
    let mut thinking_budget = None;
    let mut extra_headers = BTreeMap::new();
    let mut mode = Mode::DryRun;
    let mut private = None;
    let mut pid = None;
    let mut screen = false;
    let mut allow_drive = false;
    let mut tolerance = PointerTolerance::Standard;
    let mut max_turns: u32 = 6;
    let mut include_image = true;
    let mut verify_roi = true;
    let mut no_approval = false;
    let mut runs_dir = default_runs_dir();
    let mut approval_file = default_approval_file();
    let mut workflows_file = default_workflows_file();

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let mut value = |flag: &str| -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("{flag} requires a value"))
        };
        match flag {
            "--text" => text = Some(value("--text")?),
            "--provider" => provider = value("--provider")?,
            "--decider" => decider = value("--decider")?,
            "--base-url" => base_url = Some(value("--base-url")?),
            "--key-env" => key_env = Some(value("--key-env")?),
            "--thinking" => {
                let raw = value("--thinking")?;
                thinking = ThinkingMode::parse(&raw)
                    .ok_or_else(|| format!("invalid --thinking '{raw}' (expected off|on|auto)"))?;
            }
            "--thinking-effort" => {
                let raw = value("--thinking-effort")?;
                thinking_effort = ThinkingEffort::parse(&raw)
                    .ok_or_else(|| format!("invalid --thinking-effort '{raw}' (expected auto|low|medium|high|max)"))?;
            }
            "--thinking-budget" => {
                let raw = value("--thinking-budget")?;
                let b: u32 = raw.parse().map_err(|_| format!("invalid --thinking-budget '{raw}'"))?;
                thinking_budget = Some(b.clamp(64, 32_768));
            }
            "--header" => {
                let raw = value("--header")?;
                let (k, v) = raw
                    .split_once(':')
                    .ok_or_else(|| format!("invalid --header '{raw}' (expected 'Name: Value')"))?;
                let name = k.trim().to_string();
                let val = v.trim().to_string();
                if name.is_empty() || val.is_empty() {
                    return Err(format!("invalid --header '{raw}' (name and value must be non-empty)"));
                }
                extra_headers.insert(name, val);
            }
            "--mode" => mode = parse_mode(&value("--mode")?)?,
            "--dry-run" => mode = Mode::DryRun,
            "--private" => private = Some(value("--private")?),
            "--pid" => {
                let raw = value("--pid")?;
                let p: u32 = raw.parse().map_err(|_| format!("invalid --pid '{raw}'"))?;
                if p == 0 {
                    return Err("--pid must be >= 1".into());
                }
                pid = Some(p);
            }
            "--screen" => screen = true,
            "--allow-drive" => allow_drive = true,
            "--tolerance" => tolerance = parse_tolerance(&value("--tolerance")?)?,
            "--max-turns" => {
                let raw = value("--max-turns")?;
                max_turns = raw.parse::<u32>().map_err(|_| format!("invalid --max-turns '{raw}'"))?.clamp(1, 32);
            }
            "--no-image" => include_image = false,
            "--no-verify-roi" => verify_roi = false,
            "--no-approval" => no_approval = true,
            "--runs-dir" => runs_dir = PathBuf::from(value("--runs-dir")?),
            "--approval-file" => approval_file = PathBuf::from(value("--approval-file")?),
            "--workflows-file" => workflows_file = PathBuf::from(value("--workflows-file")?),
            other => return Err(format!("unknown run option '{other}'")),
        }
        i += 1;
    }

    let text = text
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "run requires --text <TASK>".to_string())?;
    Ok(RunOpts {
        text,
        provider,
        decider,
        base_url,
        key_env,
        thinking,
        thinking_effort,
        thinking_budget,
        extra_headers,
        mode,
        private,
        pid,
        screen,
        allow_drive,
        tolerance,
        max_turns,
        include_image,
        verify_roi,
        no_approval,
        runs_dir,
        approval_file,
        workflows_file,
    })
}

fn cmd_run(args: &[String]) -> i32 {
    let opts = match parse_run_opts(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };
    if opts.mode == Mode::Drive && !opts.allow_drive {
        eprintln!("autogui: drive mode requires explicit local consent (pass --allow-drive)");
        return 2;
    }
    let pspec = match ProviderSpec::parse(&opts.provider) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };
    let dspec = match DeciderSpec::parse(&opts.decider) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };
    let mut pcfg = ProviderConfig::new(pspec);
    pcfg.base_url = opts.base_url.clone();
    pcfg.key_env = opts.key_env.clone();
    pcfg.thinking = opts.thinking;
    pcfg.thinking_effort = opts.thinking_effort;
    pcfg.thinking_budget = opts.thinking_budget;
    pcfg.extra_headers = opts.extra_headers.clone();
    let provider = match create_provider(pcfg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };
    let decider = match create_decider(dspec, None, None) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 2;
        }
    };

    let scope = if opts.screen { CaptureScope::Screen } else { CaptureScope::Private };
    let approval_hub = if opts.no_approval || opts.mode == Mode::DryRun || opts.mode == Mode::Guide {
        None
    } else {
        let hub = ApprovalHub::new();
        match start_approval_console(hub.clone(), &opts.approval_file) {
            Ok(info) => {
                eprintln!(
                    "autogui: approval console on 127.0.0.1:{} (`autogui pending` / `autogui approve <id>`)",
                    info.port
                );
                Some(hub)
            }
            Err(e) => {
                eprintln!("autogui: approval console unavailable ({e}); high-risk actions will fail closed");
                None
            }
        }
    };

    let backend = match build_backend(opts.tolerance) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("autogui: failed to initialize OS backend: {e}");
            return 1;
        }
    };
    let cfg = SessionConfig::new()
        .mode(opts.mode)
        .capture_scope(scope)
        .drive_consent(opts.allow_drive)
        .pointer_tolerance(opts.tolerance)
        .approval_hub(approval_hub)
        .clock_recorder(ClockRecorder::new(Some(opts.runs_dir.clone())))
        .workflow_path(Some(opts.workflows_file.clone()))
        .vlm(Some(VlmConfig::from_env()))
        .active_agent(Some(format!("brain:{}", provider.spec())));
    let mut session = Session::new(backend, cfg);

    if opts.private.is_some() || opts.pid.is_some() || scope == CaptureScope::Screen {
        if let Err(e) = session.bind(SessionBind {
            capture_scope: scope,
            target_app: opts.private.clone(),
            target_pid: opts.pid,
            mode: Some(opts.mode),
        }) {
            eprintln!("autogui: bind failed: {e}");
            return 2;
        }
    }

    let runner = BrainRunner::new(
        provider.as_ref(),
        decider.as_ref(),
        RunConfig {
            max_turns: opts.max_turns,
            include_image: opts.include_image,
            verify_roi: opts.verify_roi,
            ..RunConfig::default()
        },
    );
    match runner.run(&mut session, &opts.text) {
        Ok(outcome) => {
            println!("{}", serde_json::to_string_pretty(&outcome).unwrap());
            if outcome.ok { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("autogui: run failed: {e}");
            1
        }
    }
}

fn cmd_replay(args: &[String]) -> i32 {
    let mut target: Option<PathBuf> = None;
    let mut limit: usize = 30;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--limit" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<usize>().ok()) {
                    Some(n) if n > 0 => limit = n,
                    _ => {
                        eprintln!("autogui: --limit requires a positive integer");
                        return 2;
                    }
                }
            }
            other if other.starts_with("--") => {
                eprintln!("autogui: unknown replay option '{other}'");
                return 2;
            }
            other => {
                if target.is_none() {
                    target = Some(PathBuf::from(other));
                } else {
                    eprintln!("autogui: unexpected replay argument '{other}'");
                    return 2;
                }
            }
        }
        i += 1;
    }
    let path = target.unwrap_or_else(default_runs_dir);
    let (file, reports) = match load_clock_reports(&path) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("autogui: {e}");
            return 1;
        }
    };
    let summary = summarize_clocks(file.display().to_string(), &reports);
    if as_json {
        let tail_start = reports.len().saturating_sub(limit);
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "summary": summary,
                "recent": &reports[tail_start..],
            }))
            .unwrap()
        );
        return 0;
    }

    println!("Clock file: {} ({} records)", summary.source, summary.total_records);
    println!(
        "{:<10} {:>8} {:>8} {:>8} {:>8} {:>10} {:>9} {:>9}",
        "cmd_id", "obs_ms", "xport", "infer", "gate", "approve", "dispatch", "feedback"
    );
    let tail_start = reports.len().saturating_sub(limit);
    for r in &reports[tail_start..] {
        let appr = r
            .approval_wait_ms
            .map(|v| format!("{v:.1}"))
            .unwrap_or_else(|| "-".into());
        println!(
            "{:<10} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>10} {:>9.1} {:>9.1}",
            r.cmd_id, r.observe_ms, r.transport_ms, r.infer_ms, r.gate_ms, appr, r.dispatch_ms, r.feedback_ms
        );
    }
    println!();
    println!("{:<22} {:>6} {:>9} {:>9} {:>9}", "stage", "count", "p50_ms", "p95_ms", "max_ms");
    let rows: [(&str, &Option<StageStats>); 8] = [
        ("observe", &summary.observe),
        ("transport", &summary.transport),
        ("infer", &summary.infer),
        ("gate", &summary.gate),
        ("approval_wait", &summary.approval_wait),
        ("dispatch", &summary.dispatch),
        ("feedback", &summary.feedback),
        ("total_excl_approval", &summary.total_excl_approval),
    ];
    for (name, st) in rows {
        if let Some(s) = st {
            println!("{:<22} {:>6} {:>9.2} {:>9.2} {:>9.2}", name, s.count, s.p50_ms, s.p95_ms, s.max_ms);
        }
    }
    0
}

fn cmd_bench(args: &[String]) -> i32 {
    let mut private: Option<String> = None;
    let mut pid: Option<u32> = None;
    let mut screen = false;
    let mut runs: usize = 5;
    let mut run_ocr = true;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let mut value = |flag: &str| -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("{flag} requires a value"))
        };
        let res: Result<(), String> = match flag {
            "--private" => value("--private").map(|v| private = Some(v)),
            "--pid" => value("--pid").and_then(|raw| {
                let p = raw.parse::<u32>().map_err(|_| format!("invalid --pid '{raw}'"))?;
                if p == 0 {
                    return Err("--pid must be >= 1".into());
                }
                pid = Some(p);
                Ok(())
            }),
            "--screen" => {
                screen = true;
                Ok(())
            }
            "--runs" => value("--runs").and_then(|raw| {
                let n = raw.parse::<usize>().map_err(|_| format!("invalid --runs '{raw}'"))?;
                runs = n.clamp(1, 50);
                Ok(())
            }),
            "--no-ocr" => {
                run_ocr = false;
                Ok(())
            }
            other => Err(format!("unknown bench option '{other}'")),
        };
        if let Err(e) = res {
            eprintln!("autogui: {e}");
            return 2;
        }
        i += 1;
    }

    let backend = match build_backend(PointerTolerance::Standard) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("autogui: failed to initialize OS backend: {e}");
            return 1;
        }
    };
    let scope = if screen || (private.is_none() && pid.is_none()) {
        CaptureScope::Screen
    } else {
        CaptureScope::Private
    };
    let mut session = Session::new(
        backend,
        SessionConfig::new().mode(Mode::DryRun).capture_scope(scope),
    );
    if private.is_some() || pid.is_some() || scope == CaptureScope::Screen {
        if let Err(e) = session.bind(SessionBind {
            capture_scope: scope,
            target_app: private.clone(),
            target_pid: pid,
            mode: Some(Mode::DryRun),
        }) {
            eprintln!("autogui: bench bind failed: {e}");
            return 2;
        }
    }

    let mut list_ms = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t = Instant::now();
        if session.list_windows(false).is_ok() {
            list_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }

    let mut ax_ms = Vec::with_capacity(runs);
    let mut last_ax_count = 0usize;
    if scope == CaptureScope::Private {
        for _ in 0..runs {
            let t = Instant::now();
            if let Ok(obs) = session.observe(false, true, 64, true) {
                ax_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                last_ax_count = obs.ax.map(|a| a.elements.len()).unwrap_or(0);
            }
        }
    }

    // Warm up WGC session once, then measure steady-state captures separately from cold start.
    let cold_t = Instant::now();
    let cold_capture = session.observe(true, false, 4, true);
    let cold_capture_ms = cold_t.elapsed().as_secs_f64() * 1000.0;
    let mut last_jpeg_bytes = cold_capture
        .as_ref()
        .ok()
        .and_then(|o| o.frame.as_ref().map(|f| f.jpeg.len()))
        .unwrap_or(0);
    let mut capture_ms = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t = Instant::now();
        if let Ok(obs) = session.observe(true, false, 4, true) {
            capture_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            if let Some(f) = obs.frame {
                last_jpeg_bytes = f.jpeg.len();
            }
        }
    }

    let mut ocr_ms = Vec::new();
    if run_ocr {
        for _ in 0..runs.min(3) {
            let t = Instant::now();
            let _ = session.point("Save", PointStrategy::OcrOnly);
            ocr_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "ok": !capture_ms.is_empty(),
            "scope": match scope { CaptureScope::Private => "private", CaptureScope::Screen => "screen" },
            "target": session.state().bound_process.as_ref().map(|b| format!("{} (pid {})", b.exe_name(), b.pid)),
            "runs": runs,
            "cold_capture_ms": (cold_capture_ms * 100.0).round() / 100.0,
            "last_jpeg_bytes": last_jpeg_bytes,
            "last_ax_elements": last_ax_count,
            "list_windows": StageStats::from_samples(&list_ms),
            "enumerate_ax": StageStats::from_samples(&ax_ms),
            "capture_jpeg_warm": StageStats::from_samples(&capture_ms),
            "ocr_local": StageStats::from_samples(&ocr_ms),
        }))
        .unwrap()
    );
    if capture_ms.is_empty() { 1 } else { 0 }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("help") | Some("--help") | Some("-h") => {
            println!("{USAGE}");
            0
        }
        Some("--version") | Some("-V") => {
            println!("autogui {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("mcp") => cmd_mcp(&args[1..]),
        Some("run") => cmd_run(&args[1..]),
        Some("replay") => cmd_replay(&args[1..]),
        Some("bench") => cmd_bench(&args[1..]),
        Some("doctor") => cmd_doctor(&args[1..]),
        Some("list-windows") => cmd_list_windows(&args[1..]),
        Some("fixture-app") => cmd_fixture_app(&args[1..]),
        Some("pending") => cmd_pending(&args[1..]),
        Some("approve") => cmd_approve(&args[1..]),
        Some(other) => {
            eprintln!("autogui: unknown command '{other}'\n\n{USAGE}");
            2
        }
    };
    std::process::exit(code);
}
