//! MCP transports: newline-delimited JSON-RPC over stdio, and loopback HTTP + Bearer token.

use std::io::{BufRead, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use serde_json::{json, Value};

use crate::server::Server;

fn parse_error_response(message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": message } })
}

pub(crate) fn dispatch_line(server: &mut Server, line: &str) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(parse_error_response(format!("parse error: {e}"))),
    };
    if let Some(batch) = msg.as_array() {
        let responses: Vec<Value> = batch.iter().filter_map(|m| server.handle(m)).collect();
        if responses.is_empty() {
            None
        } else {
            Some(Value::Array(responses))
        }
    } else {
        server.handle(&msg)
    }
}

/// Serve MCP over stdin/stdout (one JSON-RPC message per line). stdout carries protocol only.
pub fn serve_stdio(server: &mut Server) -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("read stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = dispatch_line(server, trimmed) {
            writeln!(out, "{resp}").map_err(|e| format!("write stdout: {e}"))?;
            out.flush().map_err(|e| format!("flush stdout: {e}"))?;
        }
    }
    Ok(())
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    }
}

fn respond(stream: &mut TcpStream, status: u16, value: Option<&Value>) {
    let body = value.map(|v| v.to_string()).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reason_phrase(status),
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body.as_bytes());
    }
    let _ = stream.flush();
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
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

fn handle_http_conn(server: &mut Server, stream: &mut TcpStream, token: &str) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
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
            respond(stream, 431, Some(&json!({ "error": "headers_too_large" })));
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
        respond(stream, 401, Some(&json!({ "error": "unauthorized" })));
        return;
    }
    if !matches!((method.as_str(), path.as_str()), ("POST", "/mcp")) {
        let status = if path == "/mcp" { 405 } else { 404 };
        respond(stream, status, Some(&json!({ "error": "not_found_or_method" })));
        return;
    }
    if content_length > 1024 * 1024 {
        respond(stream, 413, Some(&json!({ "error": "payload_too_large" })));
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
    let text = match std::str::from_utf8(body) {
        Ok(t) => t,
        Err(_) => {
            respond(stream, 400, Some(&parse_error_response("invalid UTF-8 body".into())));
            return;
        }
    };
    match dispatch_line(server, text.trim()) {
        Some(resp) => respond(stream, 200, Some(&resp)),
        None => respond(stream, 202, None),
    }
}

/// Validate loopback address + token and bind a TCP listener (supports port 0 for ephemeral ports).
pub fn bind_http_listener(addr: &str, token: &str) -> Result<(TcpListener, SocketAddr), String> {
    if token.len() < 16 {
        return Err("AUTOGUI_MCP_TOKEN must be set to a token of at least 16 characters".into());
    }
    let sock: SocketAddr = addr.parse().map_err(|e| format!("invalid --http address '{addr}': {e}"))?;
    if !sock.ip().is_loopback() {
        return Err("MCP HTTP transport may only bind to a loopback address (127.0.0.1 or ::1)".into());
    }
    let listener = TcpListener::bind(sock).map_err(|e| format!("bind {sock}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    Ok((listener, local))
}

/// Serve MCP over an already-bound loopback TCP listener.
pub fn serve_http_listener(server: &mut Server, listener: TcpListener, token: &str) -> Result<(), String> {
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    eprintln!("autogui-mcp: listening on http://{local}/mcp (loopback + Bearer token)");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(90)));
        handle_http_conn(server, &mut stream, token);
    }
    Ok(())
}

/// Serve MCP over loopback HTTP (POST /mcp) with `Authorization: Bearer <token>`.
pub fn serve_http(server: &mut Server, addr: &str, token: &str) -> Result<(), String> {
    let (listener, _) = bind_http_listener(addr, token)?;
    serve_http_listener(server, listener, token)
}
