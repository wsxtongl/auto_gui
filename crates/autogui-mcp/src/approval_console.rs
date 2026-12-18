//! Loopback approval console for headless MCP mode (M1 stand-in for the Tauri approval window).
//!
//! The console is a local HTTP endpoint protected by a per-process bearer token written to
//! `%LOCALAPPDATA%\AutoGUI\approval.json`. A human lists pending requests with `autogui pending`
//! and explicitly approves one with `autogui approve <confirm_id>`; nothing is approved automatically.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use autogui_core::ApprovalHub;
use autogui_protocol::{now_ms, ConfirmRequest, Decision};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleInfo {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub started_ms: f64,
}

pub fn default_approval_file() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(dir) => PathBuf::from(dir).join("AutoGUI").join("approval.json"),
        None => std::env::temp_dir().join("AutoGUI").join("approval.json"),
    }
}

fn random_token() -> String {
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

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    }
}

fn respond(stream: &mut TcpStream, status: u16, value: &Value) {
    let body = value.to_string();
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reason_phrase(status),
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn handle_conn(stream: &mut TcpStream, hub: &Arc<ApprovalHub>, token: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return,
        }
        if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            respond(stream, 431, &json!({ "error": "headers_too_large" }));
            return;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut request_parts = lines.next().unwrap_or("").split_whitespace();
    let method = request_parts.next().unwrap_or("").to_string();
    let path = request_parts.next().unwrap_or("").to_string();
    let mut content_length = 0usize;
    let mut authorized = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let value = v.trim();
            if key == "content-length" {
                content_length = value.parse().unwrap_or(usize::MAX);
            } else if key == "authorization" {
                if let Some(t) = value.strip_prefix("Bearer ") {
                    authorized = constant_time_eq(t.as_bytes(), token.as_bytes());
                }
            }
        }
    }
    if !authorized {
        respond(stream, 401, &json!({ "error": "unauthorized" }));
        return;
    }
    if content_length > 64 * 1024 {
        respond(stream, 413, &json!({ "error": "payload_too_large" }));
        return;
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&tmp[..n]),
            Err(_) => break,
        }
    }
    let body = &body[..body.len().min(content_length)];

    match (method.as_str(), path.as_str()) {
        ("GET", "/v1/approvals/pending") => {
            respond(stream, 200, &json!({ "pending": hub.pending() }));
        }
        ("POST", p) if p.starts_with("/v1/approvals/") => {
            let id = &p["/v1/approvals/".len()..];
            let decision = serde_json::from_slice::<Value>(body)
                .ok()
                .and_then(|v| v.get("decision").and_then(Value::as_str).map(str::to_string));
            let mapped = match decision.as_deref() {
                Some("allow_once") => Some(Decision::AllowOnce),
                Some("cancel") => Some(Decision::Cancel),
                _ => None,
            };
            let Some(decision) = mapped else {
                respond(stream, 400, &json!({ "ok": false, "error": "decision must be allow_once or cancel" }));
                return;
            };
            if id.is_empty() {
                respond(stream, 400, &json!({ "ok": false, "error": "missing confirm_id" }));
                return;
            }
            if hub.reply(id, decision) {
                respond(stream, 200, &json!({ "ok": true }));
            } else {
                respond(stream, 404, &json!({ "ok": false, "error": "not_pending" }));
            }
        }
        (_, p) if p.starts_with("/v1/approvals/") => {
            respond(stream, 405, &json!({ "error": "method_not_allowed" }));
        }
        _ => respond(stream, 404, &json!({ "error": "not_found" })),
    }
}

/// Start the loopback approval console and publish its port/token to `info_path`.
pub fn start_approval_console(hub: Arc<ApprovalHub>, info_path: &Path) -> Result<ConsoleInfo, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("bind approval console: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("approval console local_addr: {e}"))?
        .port();
    let info = ConsoleInfo { port, token: random_token(), pid: std::process::id(), started_ms: now_ms() };
    if let Some(parent) = info_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(&info).map_err(|e| format!("serialize console info: {e}"))?;
    fs::write(info_path, text).map_err(|e| format!("write {}: {e}", info_path.display()))?;

    let token = info.token.clone();
    let hub = hub.clone();
    thread::Builder::new()
        .name("autogui-approvals".into())
        .spawn(move || {
            for mut stream in listener.incoming().flatten() {
                handle_conn(&mut stream, &hub, &token);
            }
        })
        .map_err(|e| format!("spawn approval console thread: {e}"))?;
    Ok(info)
}

pub fn read_console_info(path: &Path) -> Result<ConsoleInfo, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))
}

fn http_client(port: u16, method: &str, path: &str, token: &str, body: Option<&str>) -> Result<(u16, String), String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|e| format!("connect approval console on 127.0.0.1:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let body_bytes = body.unwrap_or("").as_bytes();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    stream.write_all(req.as_bytes()).map_err(|e| format!("write request: {e}"))?;
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).map_err(|e| format!("write body: {e}"))?;
    }
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).map_err(|e| format!("read response: {e}"))?;
    let text = String::from_utf8_lossy(&resp).to_string();
    let (head, body) = text.split_once("\r\n\r\n").ok_or_else(|| "malformed HTTP response".to_string())?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "malformed HTTP status line".to_string())?;
    Ok((status, body.to_string()))
}

pub fn fetch_pending(info: &ConsoleInfo) -> Result<Vec<ConfirmRequest>, String> {
    let (status, body) = http_client(info.port, "GET", "/v1/approvals/pending", &info.token, None)?;
    if status != 200 {
        return Err(format!("approval console returned HTTP {status}: {body}"));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| format!("parse pending response: {e}"))?;
    serde_json::from_value(v.get("pending").cloned().unwrap_or_else(|| json!([])))
        .map_err(|e| format!("parse pending list: {e}"))
}

/// Send an explicit human decision for one pending confirmation. Returns `false` if it is no longer pending.
pub fn reply_approval(info: &ConsoleInfo, confirm_id: &str, decision: Decision) -> Result<bool, String> {
    if confirm_id.is_empty()
        || !confirm_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("invalid confirm_id".into());
    }
    let decision_str = match decision {
        Decision::AllowOnce => "allow_once",
        Decision::Cancel => "cancel",
        _ => return Err("decision must be allow_once or cancel".into()),
    };
    let body = json!({ "decision": decision_str }).to_string();
    let path = format!("/v1/approvals/{confirm_id}");
    let (status, resp) = http_client(info.port, "POST", &path, &info.token, Some(&body))?;
    match status {
        200 => Ok(true),
        404 => Ok(false),
        other => Err(format!("approval console returned HTTP {other}: {resp}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use autogui_protocol::RiskCategory;

    fn req(id: &str) -> ConfirmRequest {
        ConfirmRequest {
            confirm_id: id.into(),
            cmd_id: "c1".into(),
            summary: "press #3 [element action]".into(),
            risk_category: RiskCategory::NumberedClick,
            target_app: Some("FixtureApp.exe".into()),
            target_rect: None,
            preview_media_seq: None,
            expires_ms: 5000,
        }
    }

    fn temp_info_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("autogui-console-test-{tag}-{}.json", std::process::id()))
    }

    #[test]
    fn console_lists_and_approves_pending_request() {
        let hub = ApprovalHub::new();
        let path = temp_info_path("ok");
        let _ = fs::remove_file(&path);
        let info = start_approval_console(hub.clone(), &path).unwrap();
        let read_back = read_console_info(&path).unwrap();
        assert_eq!(read_back.port, info.port);
        assert_eq!(read_back.token, info.token);

        // Wrong token is rejected.
        let bad = ConsoleInfo { token: "wrong".into(), ..read_back.clone() };
        assert!(fetch_pending(&bad).is_err());

        let h2 = hub.clone();
        let handle = thread::spawn(move || h2.request(req("cfm-test-1")));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let pending = fetch_pending(&read_back).unwrap();
            if let Some(first) = pending.first() {
                assert_eq!(first.confirm_id, "cfm-test-1");
                assert!(reply_approval(&read_back, "cfm-test-1", Decision::AllowOnce).unwrap());
                break;
            }
            assert!(std::time::Instant::now() < deadline, "request never became pending");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(handle.join().unwrap(), Decision::AllowOnce);
        // Replying again reports it is no longer pending.
        assert!(!reply_approval(&read_back, "cfm-test-1", Decision::AllowOnce).unwrap());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reply_rejects_unknown_decision_and_bad_id() {
        let hub = ApprovalHub::new();
        let path = temp_info_path("bad");
        let info = start_approval_console(hub, &path).unwrap();
        assert!(reply_approval(&info, "cfm-x", Decision::Expired).is_err());
        assert!(reply_approval(&info, "../etc", Decision::Cancel).is_err());
        assert!(!reply_approval(&info, "cfm-unknown", Decision::Cancel).unwrap());
        let _ = fs::remove_file(&path);
    }
}
