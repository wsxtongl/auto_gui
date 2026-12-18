//! Hybrid target localization: AX tree -> local OCR -> optional local VLM pointer lane (Ollama).
//! Point resolution never clicks; it only returns candidate coordinates.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use autogui_protocol::Rect;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::{CapturedFrame, OcrLine};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointStrategy {
    Auto,
    AxOnly,
    OcrOnly,
    Vlm,
}

impl PointStrategy {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(PointStrategy::Auto),
            "ax_only" => Some(PointStrategy::AxOnly),
            "ocr_only" => Some(PointStrategy::OcrOnly),
            "vlm" => Some(PointStrategy::Vlm),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            PointStrategy::Auto => "auto",
            PointStrategy::AxOnly => "ax_only",
            PointStrategy::OcrOnly => "ocr_only",
            PointStrategy::Vlm => "vlm",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointCandidate {
    pub source: String,
    pub x: i32,
    pub y: i32,
    #[serde(default)]
    pub rect: Option<Rect>,
    #[serde(default)]
    pub ref_id: Option<u32>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointResult {
    pub target: String,
    pub strategy: PointStrategy,
    pub found: bool,
    pub candidates: Vec<PointCandidate>,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Ollama-compatible local VLM configuration. Only loopback base URLs are accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VlmConfig {
    pub base_url: String,
    pub model: String,
    pub timeout_ms: u64,
}

impl VlmConfig {
    pub fn local_default() -> Self {
        Self { base_url: "http://127.0.0.1:11434".into(), model: "qwen3-vl:2b-instruct".into(), timeout_ms: 8_000 }
    }

    pub fn from_env() -> Self {
        let mut c = Self::local_default();
        if let Ok(u) = std::env::var("AUTOGUI_OLLAMA_URL") {
            if !u.trim().is_empty() {
                c.base_url = u.trim().to_string();
            }
        }
        if let Ok(m) = std::env::var("AUTOGUI_VLM_MODEL") {
            if !m.trim().is_empty() {
                c.model = m.trim().to_string();
            }
        }
        if let Ok(t) = std::env::var("AUTOGUI_VLM_TIMEOUT_MS") {
            if let Ok(ms) = t.parse::<u64>() {
                c.timeout_ms = ms.clamp(500, 60_000);
            }
        }
        c
    }
}

/// Standard base64 (RFC 4648) with padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Score how well a UI label matches a natural-language target (None if not a match).
pub fn score_text(text: &str, target: &str) -> Option<f64> {
    let t = text.trim().to_lowercase();
    let q = target.trim().to_lowercase();
    if t.is_empty() || q.is_empty() {
        return None;
    }
    if t == q {
        return Some(1.0);
    }
    if t.starts_with(&q) {
        return Some(0.9);
    }
    if t.contains(&q) {
        return Some(0.78);
    }
    let tokens: Vec<&str> = q.split_whitespace().filter(|s| !s.is_empty()).collect();
    if !tokens.is_empty() && tokens.iter().all(|tok| t.contains(tok)) {
        return Some(0.65);
    }
    if t.chars().count() >= 3 && q.contains(&t) {
        return Some(0.6);
    }
    None
}

pub fn ax_candidates(elements: &[autogui_protocol::AxElement], target: &str) -> Vec<PointCandidate> {
    let mut out: Vec<(f64, u32, PointCandidate)> = Vec::new();
    for e in elements {
        let Some(name) = e.name.as_deref() else { continue };
        let Some(score) = score_text(name, target) else { continue };
        let (x, y) = e.rect.center();
        out.push((
            score,
            e.ref_id,
            PointCandidate {
                source: "ax".into(),
                x,
                y,
                rect: Some(e.rect),
                ref_id: Some(e.ref_id),
                role: Some(e.role.clone()),
                name: Some(name.to_string()),
                text: None,
                confidence: Some(score),
            },
        ));
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    out.into_iter().take(5).map(|(_, _, c)| c).collect()
}

pub fn ocr_candidates(lines: &[OcrLine], target: &str) -> Vec<PointCandidate> {
    let mut out: Vec<(f64, PointCandidate)> = Vec::new();
    for line in lines {
        let Some(score) = score_text(&line.text, target) else { continue };
        let (x, y) = line.rect.center();
        out.push((
            score,
            PointCandidate {
                source: "ocr".into(),
                x,
                y,
                rect: Some(line.rect),
                ref_id: None,
                role: None,
                name: None,
                text: Some(line.text.clone()),
                confidence: Some(score),
            },
        ));
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    out.into_iter().take(5).map(|(_, c)| c).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackEndpoint {
    pub host_header: String,
    pub connect_host: String,
    pub port: u16,
}

/// Accept only `http://127.0.0.1[:port]`, `http://localhost[:port]` or `http://[::1][:port]`.
pub fn parse_loopback_http_url(base_url: &str) -> Result<LoopbackEndpoint, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| "only plain http:// loopback URLs are supported".to_string())?;
    if rest.contains('@') || rest.contains('/') || rest.contains('?') || rest.contains('#') {
        return Err("URL must be a bare loopback origin (no credentials, path or query)".into());
    }
    let (host, port) = if let Some(after) = rest.strip_prefix("[::1]") {
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| "invalid port".to_string())?
        } else if after.is_empty() {
            80
        } else {
            return Err("invalid loopback host".into());
        };
        ("[::1]".to_string(), port)
    } else if let Some((h, p)) = rest.rsplit_once(':') {
        let port: u16 = p.parse().map_err(|_| "invalid port".to_string())?;
        (h.to_ascii_lowercase(), port)
    } else {
        (rest.to_ascii_lowercase(), 80)
    };
    let connect_host = match host.as_str() {
        "127.0.0.1" => "127.0.0.1".to_string(),
        "localhost" => "127.0.0.1".to_string(),
        "[::1]" => "[::1]".to_string(),
        other => return Err(format!("non-loopback VLM host '{other}' is not allowed")),
    };
    Ok(LoopbackEndpoint { host_header: rest.to_string(), connect_host, port })
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n").ok_or("malformed chunked body")?;
        let size_str = std::str::from_utf8(&data[..line_end]).map_err(|_| "invalid chunk size")?;
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| "invalid chunk size")?;
        data = &data[line_end + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size + 2 {
            return Err("truncated chunked body".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    Ok(out)
}

fn http_post_json(cfg: &VlmConfig, path: &str, body: &str) -> Result<String, String> {
    let ep = parse_loopback_http_url(&cfg.base_url)?;
    let timeout = Duration::from_millis(cfg.timeout_ms);
    let addrs: Vec<_> = (ep.connect_host.as_str(), ep.port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve VLM endpoint: {e}"))?
        .collect();
    let addr = addrs.first().ok_or_else(|| "VLM endpoint did not resolve".to_string())?;
    if !addr.ip().is_loopback() {
        return Err("VLM endpoint resolved to a non-loopback address".into());
    }
    let mut stream = TcpStream::connect_timeout(addr, timeout).map_err(|e| format!("connect VLM endpoint: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        ep.host_header,
        body.len()
    );
    stream.write_all(request.as_bytes()).map_err(|e| format!("write VLM request: {e}"))?;
    stream.write_all(body.as_bytes()).map_err(|e| format!("write VLM body: {e}"))?;
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).map_err(|e| format!("read VLM response: {e}"))?;
    let split = resp.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| "malformed VLM HTTP response".to_string())?;
    let head = String::from_utf8_lossy(&resp[..split]).to_string();
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "malformed VLM HTTP status line".to_string())?;
    let chunked = head.to_ascii_lowercase().lines().any(|l| {
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let raw_body = &resp[split + 4..];
    let body_bytes = if chunked { decode_chunked(raw_body)? } else { raw_body.to_vec() };
    let body_text = String::from_utf8(body_bytes).map_err(|_| "VLM response is not UTF-8".to_string())?;
    if status != 200 {
        return Err(format!("VLM endpoint returned HTTP {status}: {}", body_text.chars().take(200).collect::<String>()));
    }
    Ok(body_text)
}

fn parse_point_json(content: &str) -> Result<Option<(i64, i64)>, String> {
    let trimmed = content.trim();
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => {
            // Tolerate code fences / prose around a single JSON object.
            let start = trimmed.find('{').ok_or_else(|| "VLM reply contained no JSON object".to_string())?;
            let end = trimmed.rfind('}').ok_or_else(|| "VLM reply contained no JSON object".to_string())?;
            if end <= start {
                return Err("VLM reply contained no JSON object".into());
            }
            serde_json::from_str(&trimmed[start..=end]).map_err(|e| format!("invalid VLM JSON: {e}"))?
        }
    };
    match (value.get("x").and_then(Value::as_i64), value.get("y").and_then(Value::as_i64)) {
        (Some(x), Some(y)) => Ok(Some((x, y))),
        _ => Ok(None),
    }
}

/// Ask a local Ollama vision model for the target's pixel center in the frame
/// (origin = frame's top-left screen coordinate). Returns screen coordinates.
pub fn vlm_candidate(cfg: &VlmConfig, frame: &CapturedFrame, target: &str) -> Result<Option<PointCandidate>, String> {
    let target_json = serde_json::to_string(target).unwrap_or_else(|_| "\"\"".into());
    let prompt = format!(
        "You are a GUI grounding model. The image is {}x{} pixels. Locate the UI element described as: {}. Reply with ONLY JSON of the form {{\"x\": <integer>, \"y\": <integer>}} giving the pixel center of that element in image coordinates, or {{\"x\": null, \"y\": null}} if it is not visible.",
        frame.width, frame.height, target_json
    );
    let body = serde_json::json!({
        "model": cfg.model,
        "stream": false,
        "format": "json",
        "messages": [ { "role": "user", "content": prompt, "images": [ base64_encode(&frame.jpeg) ] } ]
    })
    .to_string();
    let resp_text = http_post_json(cfg, "/api/chat", &body)?;
    let resp: Value = serde_json::from_str(&resp_text).map_err(|e| format!("invalid Ollama response: {e}"))?;
    let content = resp
        .pointer("/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| "Ollama response missing message.content".to_string())?;
    let Some((x, y)) = parse_point_json(content)? else {
        return Ok(None);
    };
    if x < 0 || y < 0 || x >= frame.width as i64 || y >= frame.height as i64 {
        return Err(format!("VLM returned out-of-frame point ({x},{y}) for {}x{} image", frame.width, frame.height));
    }
    Ok(Some(PointCandidate {
        source: "vlm".into(),
        x: frame.origin_x + x as i32,
        y: frame.origin_y + y as i32,
        rect: None,
        ref_id: None,
        role: None,
        name: None,
        text: None,
        confidence: Some(0.5),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0u8, 255, 1]), "AP8B");
    }

    #[test]
    fn scoring_prefers_exact_matches() {
        assert_eq!(score_text("Save", "save"), Some(1.0));
        assert_eq!(score_text("Save as", "save"), Some(0.9));
        assert_eq!(score_text("Save file", "save"), Some(0.9));
        assert!(score_text("Save", "Save button").unwrap() >= 0.6);
        assert!(score_text("Apply button", "apply button").unwrap() >= 0.9);
        assert_eq!(score_text("Cancel", "Delete"), None);
        assert_eq!(score_text("", "x"), None);
    }

    #[test]
    fn loopback_url_validation() {
        let ep = parse_loopback_http_url("http://127.0.0.1:11434").unwrap();
        assert_eq!((ep.connect_host.as_str(), ep.port), ("127.0.0.1", 11434));
        let ep = parse_loopback_http_url("http://localhost:8080/").unwrap();
        assert_eq!((ep.connect_host.as_str(), ep.port), ("127.0.0.1", 8080));
        let ep = parse_loopback_http_url("http://[::1]:11434").unwrap();
        assert_eq!((ep.connect_host.as_str(), ep.port), ("[::1]", 11434));
        for bad in [
            "https://127.0.0.1:11434",
            "http://192.168.1.5:11434",
            "http://evil.example.com:11434",
            "http://user:pass@127.0.0.1:11434",
            "http://127.0.0.1:11434/api/chat",
            "http://127.0.0.1.evil.com:11434",
            "ftp://127.0.0.1",
        ] {
            assert!(parse_loopback_http_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn vlm_point_json_parsing() {
        assert_eq!(parse_point_json(r#"{"x": 12, "y": 34}"#).unwrap(), Some((12, 34)));
        assert_eq!(parse_point_json(r#"{"x": null, "y": null}"#).unwrap(), None);
        assert_eq!(parse_point_json("```json\n{\"x\": 5, \"y\": 6}\n```").unwrap(), Some((5, 6)));
        assert!(parse_point_json("no json here").is_err());
    }

    #[test]
    fn chunked_decoding() {
        let data = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(data).unwrap(), b"Wikipedia");
    }
}
