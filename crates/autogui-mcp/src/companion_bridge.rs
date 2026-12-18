//! Discovery file and transparent `stdio -> loopback HTTP` bridge so external agents like
//! Codex CLI (`autogui mcp`) automatically share a running `autogui-companion` session
//! (live tray status, visual approval popup with JPEG crop, and transparent overlay).

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use autogui_protocol::{now_ms, SessionBind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::server::Server;
use crate::transport::dispatch_line;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompanionEndpoint {
    pub addr: String,
    pub token: String,
    pub pid: u32,
    pub started_ms: f64,
}

pub fn default_companion_file() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(dir) => PathBuf::from(dir).join("AutoGUI").join("companion.json"),
        None => std::env::temp_dir().join("AutoGUI").join("companion.json"),
    }
}

/// Generate a 256-bit (64 hex chars) per-process loopback bearer token.
pub fn generate_bearer_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut out = String::with_capacity(64);
    for i in 0..4u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::SeqCst));
        h.write_u64(i);
        h.write_u64(now_ms().to_bits());
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

pub fn write_companion_info(path: &Path, info: &CompanionEndpoint) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
    }
    let text = serde_json::to_string_pretty(info).map_err(|e| format!("serialize companion info: {e}"))?;
    fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn read_companion_info(path: &Path) -> Result<CompanionEndpoint, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let info: CompanionEndpoint =
        serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
    let sock: SocketAddr = info
        .addr
        .parse()
        .map_err(|e| format!("invalid companion addr '{}': {e}", info.addr))?;
    if !sock.ip().is_loopback() {
        return Err("companion discovery file refused: addr must be loopback".into());
    }
    if info.token.len() < 16 {
        return Err("companion discovery file refused: token too short".into());
    }
    Ok(info)
}

/// Remove `path` only when it still belongs to `pid` (avoids clobbering a newer companion).
pub fn remove_companion_info_if_owner(path: &Path, pid: u32) {
    if let Ok(info) = read_companion_info(path) {
        if info.pid == pid {
            let _ = fs::remove_file(path);
        }
    }
}

/// Send one raw JSON-RPC payload to the companion's loopback `POST /mcp` endpoint.
/// Returns `Ok(Some(body))` for HTTP 200 and `Ok(None)` for HTTP 202 (notification).
pub fn post_mcp_rpc(info: &CompanionEndpoint, body: &str, timeout: Duration) -> Result<Option<String>, String> {
    let sock: SocketAddr = info
        .addr
        .parse()
        .map_err(|e| format!("invalid companion addr '{}': {e}", info.addr))?;
    if !sock.ip().is_loopback() {
        return Err("refusing non-loopback companion addr".into());
    }
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(2))
        .map_err(|e| format!("connect companion at {}: {e}", info.addr))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let body_bytes = body.as_bytes();
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        info.addr,
        info.token,
        body_bytes.len()
    );
    stream.write_all(head.as_bytes()).map_err(|e| format!("write header: {e}"))?;
    stream.write_all(body_bytes).map_err(|e| format!("write body: {e}"))?;
    stream.flush().map_err(|e| format!("flush request: {e}"))?;

    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).map_err(|e| format!("read companion response: {e}"))?;
    let sep = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response from companion".to_string())?;
    let head_str = String::from_utf8_lossy(&resp[..sep]);
    let status: u16 = head_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "malformed HTTP status line from companion".to_string())?;
    let resp_body = String::from_utf8_lossy(&resp[sep + 4..]).trim().to_string();

    match status {
        200 => Ok(Some(resp_body)),
        202 => Ok(None),
        other => Err(format!("companion returned HTTP {other}: {resp_body}")),
    }
}

/// Fast liveness check (`ping`) against a discovered companion.
pub fn probe_companion(info: &CompanionEndpoint) -> bool {
    let ping = r#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#;
    matches!(post_mcp_rpc(info, ping, Duration::from_millis(1500)), Ok(Some(_)))
}

/// Discover a live companion from `path`; returns `None` if absent or stale.
pub fn discover_live_companion(path: &Path) -> Option<CompanionEndpoint> {
    let info = read_companion_info(path).ok()?;
    if probe_companion(&info) {
        Some(info)
    } else {
        None
    }
}

/// Forward an optional initial bind request to the companion before starting the stdio loop.
pub fn send_initial_bind(info: &CompanionEndpoint, req: &SessionBind) -> Result<(), String> {
    let mut args = json!({
        "mode": req.mode.unwrap_or(autogui_protocol::Mode::DryRun).as_str(),
        "capture_scope": match req.capture_scope {
            autogui_protocol::CaptureScope::Private => "private",
            autogui_protocol::CaptureScope::Screen => "screen",
        },
    });
    if let Some(app) = &req.target_app {
        args["target_app"] = json!(app);
    }
    if let Some(pid) = req.target_pid {
        args["target_pid"] = json!(pid);
    }
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": "bridge-init-bind",
        "method": "tools/call",
        "params": { "name": "gui_bind_session", "arguments": args }
    })
    .to_string();
    let Some(body) = post_mcp_rpc(info, &rpc, Duration::from_secs(10))? else {
        return Err("companion returned empty response to initial bind".into());
    };
    let parsed: Value = serde_json::from_str(&body).map_err(|e| format!("parse bind response: {e}"))?;
    if parsed.pointer("/result/isError").and_then(Value::as_bool) == Some(true) {
        let msg = parsed
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or(&body);
        return Err(msg.to_string());
    }
    if let Some(err) = parsed.get("error") {
        return Err(err.to_string());
    }
    Ok(())
}

/// Run a transparent `stdio <-> companion HTTP` MCP bridge over arbitrary `BufRead`/`Write` streams.
pub fn bridge_streams<R: BufRead, W: Write>(
    info: &CompanionEndpoint,
    reader: R,
    mut writer: W,
) -> Result<(), String> {
    // Long read timeout (95 s) so human approvals (up to 60 s) + ROI checks never drop the bridge.
    let rpc_timeout = Duration::from_secs(95);
    for line in reader.lines() {
        let line = line.map_err(|e| format!("read stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match post_mcp_rpc(info, trimmed, rpc_timeout) {
            Ok(Some(resp)) => {
                writeln!(writer, "{resp}").map_err(|e| format!("write stdout: {e}"))?;
                writer.flush().map_err(|e| format!("flush stdout: {e}"))?;
            }
            Ok(None) => {}
            Err(e) => {
                // If the client sent a request with an `id`, return a JSON-RPC server error so it
                // fails cleanly instead of hanging forever.
                if let Ok(req) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(id) = req.get("id") {
                        let err_resp = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32001, "message": format!("companion bridge error: {e}") }
                        });
                        writeln!(writer, "{err_resp}").map_err(|we| format!("write stdout: {we}"))?;
                        writer.flush().map_err(|we| format!("flush stdout: {we}"))?;
                        continue;
                    }
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Run the transparent `stdio <-> companion HTTP` MCP bridge on process stdin/stdout.
pub fn bridge_stdio_to_companion(info: &CompanionEndpoint) -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let out = std::io::BufWriter::new(stdout.lock());
    bridge_streams(info, stdin.lock(), out)
}

/// Dynamic stdio MCP router that transparently attaches to `AutoGUI Companion` whenever it
/// becomes available (even if Codex started first and the user opened Companion later, or
/// restarted Companion mid-session), and falls back to a lazily-constructed standalone `Server`
/// whenever no live Companion is present.
pub struct DynamicStdioBridge<F>
where
    F: FnMut() -> Result<Server, String>,
{
    companion_file: PathBuf,
    initial_bind: Option<SessionBind>,
    make_standalone: F,
    standalone: Option<Server>,
    active: Option<CompanionEndpoint>,
    last_mtime: Option<SystemTime>,
    saved_initialize: Option<String>,
    /// Set to `true` once `saved_initialize` has been replayed to `active`.
    active_initialized: bool,
}

impl<F> DynamicStdioBridge<F>
where
    F: FnMut() -> Result<Server, String>,
{
    pub fn new(companion_file: PathBuf, initial_bind: Option<SessionBind>, make_standalone: F) -> Self {
        Self {
            companion_file,
            initial_bind,
            make_standalone,
            standalone: None,
            active: None,
            last_mtime: None,
            saved_initialize: None,
            active_initialized: false,
        }
    }

    /// Refresh the live companion endpoint if `companion.json` appeared, changed, or vanished.
    fn refresh_companion(&mut self) {
        let meta_mtime = fs::metadata(&self.companion_file).and_then(|m| m.modified()).ok();
        match (meta_mtime, self.last_mtime, &self.active) {
            (None, _, _) => {
                if self.active.take().is_some() {
                    self.active_initialized = false;
                    eprintln!("autogui: companion exited; falling back to standalone MCP");
                }
                self.last_mtime = None;
            }
            (Some(mt), Some(prev), Some(_)) if mt == prev => {
                // Discovery file unchanged and we already have a cached live endpoint.
            }
            (Some(mt), _, _) => {
                self.last_mtime = Some(mt);
                let prev_key = self.active.as_ref().map(|c| (c.pid, c.addr.clone()));
                match discover_live_companion(&self.companion_file) {
                    Some(info) => {
                        let new_key = (info.pid, info.addr.clone());
                        if prev_key.as_ref() != Some(&new_key) {
                            eprintln!(
                                "autogui: bridged stdio MCP -> running companion at http://{}/mcp (pid {}, visual approvals + overlay active)",
                                info.addr, info.pid
                            );
                            self.active_initialized = false;
                            if let Some(req) = &self.initial_bind {
                                let _ = send_initial_bind(&info, req);
                            }
                            self.active = Some(info);
                        }
                    }
                    None => {
                        if self.active.take().is_some() {
                            self.active_initialized = false;
                            eprintln!("autogui: companion unreachable; falling back to standalone MCP");
                        }
                    }
                }
            }
        }
    }

    fn ensure_standalone(&mut self) -> Result<&mut Server, String> {
        if self.standalone.is_none() {
            let mut srv = (self.make_standalone)()?;
            // Replay initialize if this standalone fallback was created after a Companion exited.
            if let Some(init_line) = &self.saved_initialize {
                let _ = dispatch_line(&mut srv, init_line);
            }
            self.standalone = Some(srv);
        }
        Ok(self.standalone.as_mut().unwrap())
    }

    fn handle_one_line(&mut self, trimmed: &str) -> Result<Option<String>, String> {
        let parsed = serde_json::from_str::<Value>(trimmed).ok();
        let is_init = parsed
            .as_ref()
            .and_then(|v| v.get("method"))
            .and_then(Value::as_str)
            == Some("initialize");
        if is_init {
            self.saved_initialize = Some(trimmed.to_string());
        }

        self.refresh_companion();

        let rpc_timeout = Duration::from_secs(95);
        if let Some(info) = self.active.clone() {
            // If we just attached mid-session (not on `initialize`), replay the saved `initialize`
            // so the Companion immediately displays the connected agent name (e.g. codex-mcp-client).
            if !self.active_initialized && !is_init {
                if let Some(init_line) = &self.saved_initialize {
                    let _ = post_mcp_rpc(&info, init_line, Duration::from_secs(5));
                }
                self.active_initialized = true;
            }
            match post_mcp_rpc(&info, trimmed, rpc_timeout) {
                Ok(resp) => {
                    if is_init {
                        self.active_initialized = true;
                    }
                    return Ok(resp);
                }
                Err(_) => {
                    // Companion may have just restarted or closed; re-probe once before falling back.
                    self.active = None;
                    self.active_initialized = false;
                    self.last_mtime = None;
                    self.refresh_companion();
                    if let Some(rebound) = self.active.clone() {
                        if !is_init {
                            if let Some(init_line) = &self.saved_initialize {
                                let _ = post_mcp_rpc(&rebound, init_line, Duration::from_secs(5));
                            }
                            self.active_initialized = true;
                        }
                        if let Ok(resp) = post_mcp_rpc(&rebound, trimmed, rpc_timeout) {
                            if is_init {
                                self.active_initialized = true;
                            }
                            return Ok(resp);
                        }
                        self.active = None;
                        self.active_initialized = false;
                    }
                }
            }
        }

        // No live Companion: handle on the local standalone server (never escalates Drive consent).
        let srv = self.ensure_standalone()?;
        Ok(dispatch_line(srv, trimmed).map(|v| v.to_string()))
    }

    pub fn run_streams<R: BufRead, W: Write>(&mut self, reader: R, mut writer: W) -> Result<(), String> {
        for line in reader.lines() {
            let line = line.map_err(|e| format!("read stdin: {e}"))?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(resp) = self.handle_one_line(trimmed)? {
                writeln!(writer, "{resp}").map_err(|e| format!("write stdout: {e}"))?;
                writer.flush().map_err(|e| format!("flush stdout: {e}"))?;
            }
        }
        Ok(())
    }

    pub fn run_stdio(&mut self) -> Result<(), String> {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let out = std::io::BufWriter::new(stdout.lock());
        self.run_streams(stdin.lock(), out)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use autogui_core::{FakeBackend, Session, SessionConfig};
    use autogui_protocol::Mode;

    use super::*;
    use crate::server::Server;
    use crate::transport::{bind_http_listener, serve_http_listener};

    #[test]
    fn discovery_probe_and_stdio_bridge_roundtrip() {
        let token = generate_bearer_token();
        assert_eq!(token.len(), 64);

        let (listener, local_addr) = bind_http_listener("127.0.0.1:0", &token).unwrap();
        let session = Arc::new(Mutex::new(Session::new(
            Box::new(FakeBackend::new()),
            SessionConfig::new().mode(Mode::DryRun).roi_delays_ms([0, 0]),
        )));
        let server_token = token.clone();
        thread::spawn(move || {
            let mut server = Server::from_shared(session);
            let _ = serve_http_listener(&mut server, listener, &server_token);
        });

        let path = std::env::temp_dir().join(format!("autogui-bridge-test-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        let endpoint = CompanionEndpoint {
            addr: local_addr.to_string(),
            token: token.clone(),
            pid: std::process::id(),
            started_ms: now_ms(),
        };
        write_companion_info(&path, &endpoint).unwrap();

        let live = discover_live_companion(&path).expect("companion should be discovered");
        assert_eq!(live.addr, endpoint.addr);

        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"codex-bridge\",\"version\":\"1\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"gui_list_windows\",\"arguments\":{}}}\n"
        );
        let mut out_bytes = Vec::new();
        bridge_streams(&live, Cursor::new(input.as_bytes()), &mut out_bytes).unwrap();
        let out_str = String::from_utf8(out_bytes).unwrap();
        let lines: Vec<Value> = out_str.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 3, "notification produces no stdout line, 3 requests produce 3 responses");
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["id"], 2);
        assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), crate::server::IMPLEMENTED_TOOLS.len());
        assert_eq!(lines[2]["id"], 3);
        assert_eq!(lines[2]["result"]["isError"], false);

        remove_companion_info_if_owner(&path, std::process::id());
        assert!(!path.exists());
    }

    #[test]
    fn non_loopback_companion_discovery_is_refused() {
        let path = std::env::temp_dir().join(format!("autogui-bridge-bad-{}.json", std::process::id()));
        let bad = CompanionEndpoint {
            addr: "192.168.1.50:8766".into(),
            token: "0123456789abcdef0123456789abcdef".into(),
            pid: 999,
            started_ms: 1.0,
        };
        write_companion_info(&path, &bad).unwrap();
        assert!(read_companion_info(&path).is_err());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn dynamic_bridge_attaches_mid_session_when_companion_starts_later() {
        let path = std::env::temp_dir().join(format!("autogui-dyn-bridge-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);

        // Standalone server has drive_consent = false; Companion (started later) has drive_consent = true.
        let mut bridge = DynamicStdioBridge::new(path.clone(), None, || {
            let session = Session::new(
                Box::new(FakeBackend::new()),
                SessionConfig::new().mode(Mode::DryRun).drive_consent(false).roi_delays_ms([0, 0]),
            );
            Ok(Server::new(session))
        });

        // Step 1: Companion NOT running yet -> initialize & drive bind run standalone (drive denied).
        let init_line = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"codex-late-attach","version":"1"}}}"#;
        let init_resp: Value = serde_json::from_str(&bridge.handle_one_line(init_line).unwrap().unwrap()).unwrap();
        assert_eq!(init_resp["id"], 1);

        let bind_drive = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"gui_bind_session","arguments":{"mode":"drive","capture_scope":"private","target_app":"FixtureApp.exe"}}}"#;
        let denied_resp: Value = serde_json::from_str(&bridge.handle_one_line(bind_drive).unwrap().unwrap()).unwrap();
        assert_eq!(denied_resp["result"]["isError"], true);
        assert!(denied_resp["result"]["content"][0]["text"].as_str().unwrap().contains("drive_consent_required"));

        // Step 2: Now Companion starts mid-session with Allow Drive = ON and writes companion.json.
        let token = generate_bearer_token();
        let (listener, local_addr) = bind_http_listener("127.0.0.1:0", &token).unwrap();
        let comp_session = Arc::new(Mutex::new(Session::new(
            Box::new(FakeBackend::new()),
            SessionConfig::new().mode(Mode::DryRun).drive_consent(true).roi_delays_ms([0, 0]),
        )));
        let comp_session_check = comp_session.clone();
        let server_token = token.clone();
        thread::spawn(move || {
            let mut server = Server::from_shared(comp_session);
            let _ = serve_http_listener(&mut server, listener, &server_token);
        });
        write_companion_info(
            &path,
            &CompanionEndpoint {
                addr: local_addr.to_string(),
                token,
                pid: std::process::id(),
                started_ms: now_ms(),
            },
        )
        .unwrap();

        // Step 3: Next request from Codex auto-attaches to Companion, replays `initialize`, and binds Drive!
        let allowed_resp: Value = serde_json::from_str(&bridge.handle_one_line(bind_drive).unwrap().unwrap()).unwrap();
        assert_eq!(allowed_resp["result"]["isError"], false, "resp={allowed_resp}");
        let payload: Value = serde_json::from_str(allowed_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["state"]["mode"], "drive");
        assert_eq!(
            comp_session_check.lock().unwrap().state().active_agent.as_deref(),
            Some("codex-late-attach"),
            "saved initialize must be replayed so Companion shows connected agent"
        );

        // Step 4: Companion exits (file removed) -> next request cleanly falls back to standalone (drive denied).
        let _ = fs::remove_file(&path);
        let fallback_resp: Value = serde_json::from_str(&bridge.handle_one_line(bind_drive).unwrap().unwrap()).unwrap();
        assert_eq!(fallback_resp["result"]["isError"], true);
    }
}
