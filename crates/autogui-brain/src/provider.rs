//! Zero-SDK thin HTTP/SSE/NDJSON model adapters for OpenAI, Anthropic, Gemini, OpenRouter,
//! DeepSeek, Ollama, LM Studio, OpenAI-compatible gateways and deterministic FakeProvider.

use std::fmt;
use std::io::BufReader;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use autogui_core::base64_encode;
use autogui_protocol::{AxElement, Mode, Platform};
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::{json, Value};

use crate::spec::{scrub_secrets, ProviderConfig, ProviderSpec, Vendor};
use crate::sse::{LineAssembler, NdjsonReader, PlanEvent, SseEvent, SseReader};

/// Error returned by a provider or decider call (all API keys scrubbed).
#[derive(Debug, Clone)]
pub struct BrainError {
    pub message: String,
    pub status: Option<u16>,
}

impl BrainError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), status: None }
    }

    pub fn with_status(status: u16, message: impl Into<String>) -> Self {
        Self { message: message.into(), status: Some(status) }
    }
}

impl fmt::Display for BrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(code) => write!(f, "HTTP {code}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for BrainError {}

/// Context sent to a planner provider for one turn.
#[derive(Debug, Clone)]
pub struct PlanRequest {
    pub task: String,
    pub platform: Platform,
    pub mode: Mode,
    pub turn: u32,
    pub target_app: Option<String>,
    pub frame_jpeg: Option<Vec<u8>>,
    pub ax_elements: Vec<AxElement>,
    pub history: Vec<String>,
    pub app_notes: Vec<String>,
}

impl PlanRequest {
    pub fn system_prompt(&self) -> String {
        let primary_key = match self.platform {
            Platform::Macos => "cmd",
            Platform::Windows | Platform::Linux => "ctrl",
        };
        let mode_rules = match self.mode {
            Mode::Background => "Mode is BACKGROUND (bound target app only; never move the real mouse). Prefer element refs (`press #N`, `type #N \"text\"`, `focus #N`) and window-local `scroll`.",
            Mode::DryRun => "Mode is DRY-RUN (plan normal commands; nothing will be injected).",
            Mode::Guide => "Mode is GUIDE (read-only; explain with `say \"...\"` and `done \"...\"`, never emit input commands).",
            Mode::Drive => "Mode is DRIVE (real keyboard/mouse allowed when needed; still prefer `#N` element refs when available).",
        };
        format!(
            "You are AutoGUI, a streaming desktop computer-use planner on {:?} (primary modifier: {primary_key}).\n\
             {mode_rules}\n\
             Output ONE command per line with NO markdown fences and NO prose explanations. Each line executes the moment it finishes streaming.\n\
             Valid commands:\n\
               press #N                    (invoke/toggle/select accessibility element #N)\n\
               type #N \"text\"              (write text into element #N; never target password fields)\n\
               focus #N                    (focus element #N)\n\
               scroll X Y DX DY            (scroll at coordinates)\n\
               press KEY[+KEY]             (key or shortcut)\n\
               type \"text\"                 (drive mode only)\n\
               click X Y [left|right]      (drive mode only)\n\
               wait MS                     (pause)\n\
               point \"description\"         (locate an unlabeled control via OCR/VLM without clicking)\n\
               say \"short reply\"           (inform the user)\n\
               done \"summary\"              (finish the task)\n\
             Stop emitting lines once the next step needs fresh screen feedback or the task is complete.",
            self.platform
        )
    }

    pub fn user_prompt(&self) -> String {
        let mut out = format!("Task: {}\nTurn: {}\n", self.task, self.turn);
        if let Some(app) = &self.target_app {
            out.push_str(&format!("Bound app: {app}\n"));
        }
        if !self.app_notes.is_empty() {
            out.push_str("App notes:\n");
            for n in &self.app_notes {
                out.push_str(&format!("- {n}\n"));
            }
        }
        if !self.ax_elements.is_empty() {
            out.push_str("Accessibility elements (password values are never included):\n");
            for el in self.ax_elements.iter().take(64) {
                let name = el.name.as_deref().unwrap_or("");
                let dis = if el.enabled { "" } else { " [disabled]" };
                out.push_str(&format!(
                    "  #{} {} \"{}\" [{},{},{},{}]{dis}\n",
                    el.ref_id, el.role, name, el.rect.x, el.rect.y, el.rect.width, el.rect.height
                ));
            }
        }
        if !self.history.is_empty() {
            out.push_str("Recent feedback:\n");
            for h in self.history.iter().rev().take(12).rev() {
                out.push_str(&format!("- {h}\n"));
            }
        }
        out.push_str("Emit the next command line(s):");
        out
    }
}

/// Timing and volume statistics from one streaming planner turn.
#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub ttft_ms: Option<f64>,
    pub total_ms: f64,
    pub events_emitted: usize,
    pub aborted_early: bool,
}

/// Model-agnostic streaming provider trait.
pub trait Provider: Send + Sync {
    fn spec(&self) -> &str;

    /// Stream planner events line-by-line. Returning `ControlFlow::Break(())` from `on_event`
    /// aborts the HTTP stream immediately.
    fn stream_plan(
        &self,
        req: &PlanRequest,
        on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
    ) -> Result<StreamStats, BrainError>;

    /// Non-streaming strict JSON completion used by `StructuredDecider`.
    fn complete_json(
        &self,
        system: &str,
        user: &str,
        image_jpeg: Option<&[u8]>,
    ) -> Result<String, BrainError>;
}

/// Construct a boxed provider from a `ProviderConfig`.
pub fn create_provider(cfg: ProviderConfig) -> Result<Box<dyn Provider>, BrainError> {
    if cfg.spec.vendor == Vendor::Fake {
        return Ok(Box::new(FakeProvider::demo(cfg.spec.to_string())));
    }
    let base_url = cfg.resolve_base_url().map_err(BrainError::new)?;
    let api_key = cfg.resolve_api_key(&base_url).map_err(BrainError::new)?;
    let client = build_http_client(cfg.timeout_ms)?;
    let spec_str = cfg.spec.to_string();
    match cfg.spec.vendor {
        Vendor::OpenAi | Vendor::OpenRouter | Vendor::DeepSeek | Vendor::LmStudio | Vendor::OpenAiCompatible => {
            Ok(Box::new(OpenAiCompatProvider {
                spec: spec_str,
                vendor: cfg.spec.vendor,
                model: cfg.spec.model,
                base_url,
                api_key,
                client,
            }))
        }
        Vendor::Anthropic => Ok(Box::new(AnthropicProvider {
            spec: spec_str,
            model: cfg.spec.model,
            base_url,
            api_key,
            client,
        })),
        Vendor::Gemini => Ok(Box::new(GeminiProvider {
            spec: spec_str,
            model: cfg.spec.model,
            base_url,
            api_key,
            client,
        })),
        Vendor::Ollama => Ok(Box::new(OllamaProvider {
            spec: spec_str,
            model: cfg.spec.model,
            base_url,
            client,
        })),
        Vendor::Fake => unreachable!(),
    }
}

/// Build an HTTP client that NEVER follows redirects (prevents credential exfiltration).
fn build_http_client(timeout_ms: u64) -> Result<Client, BrainError> {
    Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_millis(timeout_ms.clamp(1_000, 300_000)))
        .user_agent(format!("AutoGUI/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| BrainError::new(format!("failed to initialize HTTP client: {e}")))
}

fn scrub_err(msg: String, api_key: Option<&str>) -> String {
    match api_key {
        Some(k) => scrub_secrets(&msg, &[k]),
        None => msg,
    }
}

fn read_error_body(resp: reqwest::blocking::Response, api_key: Option<&str>) -> BrainError {
    let status = resp.status().as_u16();
    let body = resp.text().unwrap_or_default();
    let trimmed: String = body.chars().take(500).collect();
    let clean = scrub_err(trimmed, api_key);
    BrainError::with_status(status, if clean.is_empty() { "upstream request failed".into() } else { clean })
}

fn push_delta(
    delta: &str,
    asm: &mut LineAssembler,
    started: Instant,
    stats: &mut StreamStats,
    on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
) -> bool {
    if delta.is_empty() {
        return false;
    }
    if stats.ttft_ms.is_none() {
        stats.ttft_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
    }
    for ev in asm.push(delta) {
        stats.events_emitted += 1;
        if on_event(ev).is_break() {
            stats.aborted_early = true;
            return true;
        }
    }
    false
}

fn flush_tail(
    asm: &mut LineAssembler,
    stats: &mut StreamStats,
    on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
) {
    if !stats.aborted_early {
        if let Some(ev) = asm.finish() {
            stats.events_emitted += 1;
            if on_event(ev).is_break() {
                stats.aborted_early = true;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 1. OpenAI-compatible SSE adapter (OpenAI, OpenRouter, DeepSeek, LM Studio, Custom)
// ---------------------------------------------------------------------------

struct OpenAiCompatProvider {
    spec: String,
    vendor: Vendor,
    model: String,
    base_url: String,
    api_key: Option<String>,
    client: Client,
}

impl OpenAiCompatProvider {
    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    fn build_messages(&self, system: &str, user: &str, image_jpeg: Option<&[u8]>) -> Value {
        let user_content = match image_jpeg {
            Some(jpeg) => json!([
                { "type": "text", "text": user },
                { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{}", base64_encode(jpeg)) } }
            ]),
            None => json!(user),
        };
        json!([
            { "role": "system", "content": system },
            { "role": "user", "content": user_content }
        ])
    }

    fn send(&self, body: &Value) -> Result<reqwest::blocking::Response, BrainError> {
        let mut req = self.client.post(self.endpoint()).header("Content-Type", "application/json");
        if let Some(k) = &self.api_key {
            req = req.bearer_auth(k);
        }
        if self.vendor == Vendor::OpenRouter {
            req = req.header("X-Title", "AutoGUI");
        }
        let resp = req
            .json(body)
            .send()
            .map_err(|e| BrainError::new(scrub_err(format!("request failed: {e}"), self.api_key.as_deref())))?;
        if !resp.status().is_success() {
            return Err(read_error_body(resp, self.api_key.as_deref()));
        }
        Ok(resp)
    }
}

impl Provider for OpenAiCompatProvider {
    fn spec(&self) -> &str {
        &self.spec
    }

    fn stream_plan(
        &self,
        req: &PlanRequest,
        on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
    ) -> Result<StreamStats, BrainError> {
        let started = Instant::now();
        let mut body = json!({
            "model": self.model,
            "stream": true,
            "temperature": 0.1,
            "messages": self.build_messages(&req.system_prompt(), &req.user_prompt(), req.frame_jpeg.as_deref()),
        });
        if self.vendor == Vendor::DeepSeek {
            // Keep thinking disabled for low-latency streaming computer-use actions.
            body["thinking"] = json!({ "type": "disabled" });
        }
        let resp = self.send(&body)?;
        let mut sse = SseReader::new(BufReader::new(resp));
        let mut asm = LineAssembler::new();
        let mut stats = StreamStats::default();

        while let Some(ev) = sse
            .next_event()
            .map_err(|e| BrainError::new(scrub_err(format!("stream read error: {e}"), self.api_key.as_deref())))?
        {
            match ev {
                SseEvent::Done => break,
                SseEvent::Data(data) => {
                    let Ok(val) = serde_json::from_str::<Value>(&data) else { continue };
                    let delta = val
                        .pointer("/choices/0/delta/content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if push_delta(delta, &mut asm, started, &mut stats, on_event) {
                        break;
                    }
                }
            }
        }
        flush_tail(&mut asm, &mut stats, on_event);
        stats.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(stats)
    }

    fn complete_json(
        &self,
        system: &str,
        user: &str,
        image_jpeg: Option<&[u8]>,
    ) -> Result<String, BrainError> {
        let mut body = json!({
            "model": self.model,
            "stream": false,
            "temperature": 0.0,
            "response_format": { "type": "json_object" },
            "messages": self.build_messages(system, user, image_jpeg),
        });
        if self.vendor == Vendor::DeepSeek {
            body["thinking"] = json!({ "type": "disabled" });
        }
        let resp = self.send(&body)?;
        let val: Value = resp
            .json()
            .map_err(|e| BrainError::new(scrub_err(format!("invalid JSON response: {e}"), self.api_key.as_deref())))?;
        let text = val
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| BrainError::new("response missing choices[0].message.content"))?;
        Ok(text.to_string())
    }
}

// ---------------------------------------------------------------------------
// 2. Anthropic Messages API SSE adapter
// ---------------------------------------------------------------------------

struct AnthropicProvider {
    spec: String,
    model: String,
    base_url: String,
    api_key: Option<String>,
    client: Client,
}

impl AnthropicProvider {
    fn build_user_content(user: &str, image_jpeg: Option<&[u8]>) -> Value {
        let mut blocks = Vec::new();
        if let Some(jpeg) = image_jpeg {
            blocks.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": "image/jpeg", "data": base64_encode(jpeg) }
            }));
        }
        blocks.push(json!({ "type": "text", "text": user }));
        Value::Array(blocks)
    }

    fn send(&self, body: &Value) -> Result<reqwest::blocking::Response, BrainError> {
        let mut req = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("Content-Type", "application/json")
            .header("anthropic-version", "2023-06-01");
        if let Some(k) = &self.api_key {
            req = req.header("x-api-key", k);
        }
        let resp = req
            .json(body)
            .send()
            .map_err(|e| BrainError::new(scrub_err(format!("anthropic request failed: {e}"), self.api_key.as_deref())))?;
        if !resp.status().is_success() {
            return Err(read_error_body(resp, self.api_key.as_deref()));
        }
        Ok(resp)
    }
}

impl Provider for AnthropicProvider {
    fn spec(&self) -> &str {
        &self.spec
    }

    fn stream_plan(
        &self,
        req: &PlanRequest,
        on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
    ) -> Result<StreamStats, BrainError> {
        let started = Instant::now();
        let body = json!({
            "model": self.model,
            "max_tokens": 1024,
            "temperature": 0.1,
            "stream": true,
            "system": req.system_prompt(),
            "messages": [{ "role": "user", "content": Self::build_user_content(&req.user_prompt(), req.frame_jpeg.as_deref()) }]
        });
        let resp = self.send(&body)?;
        let mut sse = SseReader::new(BufReader::new(resp));
        let mut asm = LineAssembler::new();
        let mut stats = StreamStats::default();

        while let Some(ev) = sse
            .next_event()
            .map_err(|e| BrainError::new(scrub_err(format!("anthropic stream error: {e}"), self.api_key.as_deref())))?
        {
            match ev {
                SseEvent::Done => break,
                SseEvent::Data(data) => {
                    let Ok(val) = serde_json::from_str::<Value>(&data) else { continue };
                    let kind = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if kind == "message_stop" {
                        break;
                    }
                    if kind == "content_block_delta"
                        && val.pointer("/delta/type").and_then(|v| v.as_str()) == Some("text_delta")
                    {
                        let delta = val.pointer("/delta/text").and_then(|v| v.as_str()).unwrap_or("");
                        if push_delta(delta, &mut asm, started, &mut stats, on_event) {
                            break;
                        }
                    }
                }
            }
        }
        flush_tail(&mut asm, &mut stats, on_event);
        stats.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(stats)
    }

    fn complete_json(
        &self,
        system: &str,
        user: &str,
        image_jpeg: Option<&[u8]>,
    ) -> Result<String, BrainError> {
        let body = json!({
            "model": self.model,
            "max_tokens": 512,
            "temperature": 0.0,
            "stream": false,
            "system": system,
            "messages": [{ "role": "user", "content": Self::build_user_content(user, image_jpeg) }]
        });
        let resp = self.send(&body)?;
        let val: Value = resp
            .json()
            .map_err(|e| BrainError::new(scrub_err(format!("anthropic JSON error: {e}"), self.api_key.as_deref())))?;
        let text = val
            .get("content")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.iter().find(|b| b.get("type").and_then(|t| t.as_str()) == Some("text")))
            .and_then(|b| b.get("text"))
            .and_then(|t| t.as_str())
            .ok_or_else(|| BrainError::new("anthropic response missing text content"))?;
        Ok(text.to_string())
    }
}

// ---------------------------------------------------------------------------
// 3. Google Gemini streamGenerateContent SSE adapter (key via header, never URL)
// ---------------------------------------------------------------------------

struct GeminiProvider {
    spec: String,
    model: String,
    base_url: String,
    api_key: Option<String>,
    client: Client,
}

impl GeminiProvider {
    fn build_body(system: &str, user: &str, image_jpeg: Option<&[u8]>, json_mode: bool) -> Value {
        let mut parts = vec![json!({ "text": user })];
        if let Some(jpeg) = image_jpeg {
            parts.push(json!({
                "inlineData": { "mimeType": "image/jpeg", "data": base64_encode(jpeg) }
            }));
        }
        let mut gen_cfg = json!({ "temperature": if json_mode { 0.0 } else { 0.1 } });
        if json_mode {
            gen_cfg["responseMimeType"] = json!("application/json");
        }
        json!({
            "systemInstruction": { "parts": [{ "text": system }] },
            "contents": [{ "role": "user", "parts": parts }],
            "generationConfig": gen_cfg,
        })
    }

    fn send(&self, url: &str, body: &Value) -> Result<reqwest::blocking::Response, BrainError> {
        let mut req = self.client.post(url).header("Content-Type", "application/json");
        if let Some(k) = &self.api_key {
            req = req.header("x-goog-api-key", k);
        }
        let resp = req
            .json(body)
            .send()
            .map_err(|e| BrainError::new(scrub_err(format!("gemini request failed: {e}"), self.api_key.as_deref())))?;
        if !resp.status().is_success() {
            return Err(read_error_body(resp, self.api_key.as_deref()));
        }
        Ok(resp)
    }

    fn extract_parts_text(val: &Value) -> String {
        let mut out = String::new();
        if let Some(parts) = val.pointer("/candidates/0/content/parts").and_then(|v| v.as_array()) {
            for p in parts {
                if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                    out.push_str(t);
                }
            }
        }
        out
    }
}

impl Provider for GeminiProvider {
    fn spec(&self) -> &str {
        &self.spec
    }

    fn stream_plan(
        &self,
        req: &PlanRequest,
        on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
    ) -> Result<StreamStats, BrainError> {
        let started = Instant::now();
        let url = format!("{}/models/{}:streamGenerateContent?alt=sse", self.base_url, self.model);
        let body = Self::build_body(&req.system_prompt(), &req.user_prompt(), req.frame_jpeg.as_deref(), false);
        let resp = self.send(&url, &body)?;
        let mut sse = SseReader::new(BufReader::new(resp));
        let mut asm = LineAssembler::new();
        let mut stats = StreamStats::default();

        while let Some(ev) = sse
            .next_event()
            .map_err(|e| BrainError::new(scrub_err(format!("gemini stream error: {e}"), self.api_key.as_deref())))?
        {
            match ev {
                SseEvent::Done => break,
                SseEvent::Data(data) => {
                    let Ok(val) = serde_json::from_str::<Value>(&data) else { continue };
                    let delta = Self::extract_parts_text(&val);
                    if push_delta(&delta, &mut asm, started, &mut stats, on_event) {
                        break;
                    }
                }
            }
        }
        flush_tail(&mut asm, &mut stats, on_event);
        stats.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(stats)
    }

    fn complete_json(
        &self,
        system: &str,
        user: &str,
        image_jpeg: Option<&[u8]>,
    ) -> Result<String, BrainError> {
        let url = format!("{}/models/{}:generateContent", self.base_url, self.model);
        let body = Self::build_body(system, user, image_jpeg, true);
        let resp = self.send(&url, &body)?;
        let val: Value = resp
            .json()
            .map_err(|e| BrainError::new(scrub_err(format!("gemini JSON error: {e}"), self.api_key.as_deref())))?;
        let text = Self::extract_parts_text(&val);
        if text.is_empty() {
            return Err(BrainError::new("gemini response contained no text parts"));
        }
        Ok(text)
    }
}

// ---------------------------------------------------------------------------
// 4. Ollama local /api/chat NDJSON streaming adapter
// ---------------------------------------------------------------------------

struct OllamaProvider {
    spec: String,
    model: String,
    base_url: String,
    client: Client,
}

impl OllamaProvider {
    fn build_messages(system: &str, user: &str, image_jpeg: Option<&[u8]>) -> Value {
        let mut user_msg = json!({ "role": "user", "content": user });
        if let Some(jpeg) = image_jpeg {
            user_msg["images"] = json!([base64_encode(jpeg)]);
        }
        json!([
            { "role": "system", "content": system },
            user_msg
        ])
    }

    fn send(&self, body: &Value) -> Result<reqwest::blocking::Response, BrainError> {
        let resp = self
            .client
            .post(format!("{}/api/chat", self.base_url))
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .map_err(|e| BrainError::new(format!("ollama request failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(read_error_body(resp, None));
        }
        Ok(resp)
    }
}

impl Provider for OllamaProvider {
    fn spec(&self) -> &str {
        &self.spec
    }

    fn stream_plan(
        &self,
        req: &PlanRequest,
        on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
    ) -> Result<StreamStats, BrainError> {
        let started = Instant::now();
        let body = json!({
            "model": self.model,
            "stream": true,
            "options": { "temperature": 0.1 },
            "messages": Self::build_messages(&req.system_prompt(), &req.user_prompt(), req.frame_jpeg.as_deref()),
        });
        let resp = self.send(&body)?;
        let mut ndjson = NdjsonReader::new(BufReader::new(resp));
        let mut asm = LineAssembler::new();
        let mut stats = StreamStats::default();

        while let Some(line) = ndjson.next_line().map_err(|e| BrainError::new(format!("ollama stream error: {e}")))? {
            let Ok(val) = serde_json::from_str::<Value>(&line) else { continue };
            let delta = val.pointer("/message/content").and_then(|v| v.as_str()).unwrap_or("");
            if push_delta(delta, &mut asm, started, &mut stats, on_event) {
                break;
            }
            if val.get("done").and_then(|v| v.as_bool()) == Some(true) {
                break;
            }
        }
        flush_tail(&mut asm, &mut stats, on_event);
        stats.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(stats)
    }

    fn complete_json(
        &self,
        system: &str,
        user: &str,
        image_jpeg: Option<&[u8]>,
    ) -> Result<String, BrainError> {
        let body = json!({
            "model": self.model,
            "stream": false,
            "format": "json",
            "options": { "temperature": 0.0 },
            "messages": Self::build_messages(system, user, image_jpeg),
        });
        let resp = self.send(&body)?;
        let val: Value = resp.json().map_err(|e| BrainError::new(format!("ollama JSON error: {e}")))?;
        let text = val
            .pointer("/message/content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| BrainError::new("ollama response missing message.content"))?;
        Ok(text.to_string())
    }
}

// ---------------------------------------------------------------------------
// 5. Offline deterministic FakeProvider (demo + scripted test turns)
// ---------------------------------------------------------------------------

enum FakeKind {
    Demo,
    Scripted { turns: Vec<Vec<String>>, json_replies: Vec<String> },
}

pub struct FakeProvider {
    spec: String,
    kind: FakeKind,
    turn_idx: AtomicUsize,
    json_idx: AtomicUsize,
    pub recorded_requests: Mutex<Vec<PlanRequest>>,
    pub aborted_turns: AtomicUsize,
}

impl FakeProvider {
    pub fn demo(spec: String) -> Self {
        Self {
            spec,
            kind: FakeKind::Demo,
            turn_idx: AtomicUsize::new(0),
            json_idx: AtomicUsize::new(0),
            recorded_requests: Mutex::new(Vec::new()),
            aborted_turns: AtomicUsize::new(0),
        }
    }

    /// Create a scripted provider where each turn is a list of streamed text chunks.
    pub fn scripted(turns: Vec<Vec<String>>) -> Self {
        Self {
            spec: "fake:scripted".into(),
            kind: FakeKind::Scripted { turns, json_replies: Vec::new() },
            turn_idx: AtomicUsize::new(0),
            json_idx: AtomicUsize::new(0),
            recorded_requests: Mutex::new(Vec::new()),
            aborted_turns: AtomicUsize::new(0),
        }
    }

    pub fn with_json_replies(mut self, replies: Vec<String>) -> Self {
        if let FakeKind::Scripted { ref mut json_replies, .. } = self.kind {
            *json_replies = replies;
        }
        self
    }

    fn demo_chunks(req: &PlanRequest) -> Vec<String> {
        if req.mode == Mode::Guide {
            return vec![
                "say \"Guide mode active: read-only demonstration\"\n".into(),
                "done \"Guide demo complete\"\n".into(),
            ];
        }
        let edit = req
            .ax_elements
            .iter()
            .find(|e| e.enabled && e.role.eq_ignore_ascii_case("Edit") && !e.name.as_deref().unwrap_or("").to_ascii_lowercase().contains("password"));
        let save = req
            .ax_elements
            .iter()
            .find(|e| e.enabled && e.role.eq_ignore_ascii_case("Button") && e.name.as_deref().unwrap_or("").eq_ignore_ascii_case("Save"));
        let mut chunks = vec!["note \"demo scripted plan\"\n".to_string()];
        if let Some(el) = edit {
            chunks.push(format!("type #{} \"AutoGUI Demo\"\n", el.ref_id));
        }
        if let Some(btn) = save {
            chunks.push(format!("press #{}\n", btn.ref_id));
        } else if edit.is_none() {
            chunks.push("wait 10\n".into());
        }
        chunks.push("done \"Demo run complete\"\n".into());
        chunks
    }
}

impl Provider for FakeProvider {
    fn spec(&self) -> &str {
        &self.spec
    }

    fn stream_plan(
        &self,
        req: &PlanRequest,
        on_event: &mut dyn FnMut(PlanEvent) -> ControlFlow<()>,
    ) -> Result<StreamStats, BrainError> {
        let started = Instant::now();
        self.recorded_requests.lock().unwrap_or_else(|e| e.into_inner()).push(req.clone());
        let chunks = match &self.kind {
            FakeKind::Demo => Self::demo_chunks(req),
            FakeKind::Scripted { turns, .. } => {
                let idx = self.turn_idx.fetch_add(1, Ordering::SeqCst);
                turns.get(idx).cloned().unwrap_or_else(|| vec!["done \"Script exhausted\"\n".into()])
            }
        };
        let mut asm = LineAssembler::new();
        let mut stats = StreamStats::default();
        for chunk in &chunks {
            if push_delta(chunk, &mut asm, started, &mut stats, on_event) {
                self.aborted_turns.fetch_add(1, Ordering::SeqCst);
                break;
            }
        }
        flush_tail(&mut asm, &mut stats, on_event);
        stats.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(stats)
    }

    fn complete_json(
        &self,
        _system: &str,
        _user: &str,
        _image_jpeg: Option<&[u8]>,
    ) -> Result<String, BrainError> {
        match &self.kind {
            FakeKind::Demo => Ok(r#"{"answer":true,"confidence":1.0,"reason":"demo"}"#.into()),
            FakeKind::Scripted { json_replies, .. } => {
                let idx = self.json_idx.fetch_add(1, Ordering::SeqCst);
                Ok(json_replies
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| r#"{"answer":false,"confidence":0.5,"reason":"default"}"#.into()))
            }
        }
    }
}

/// Convenience helper for parsing a `ProviderSpec` string directly into a `ProviderConfig`.
pub fn config_from_spec(raw: &str) -> Result<ProviderConfig, BrainError> {
    let spec = ProviderSpec::parse(raw).map_err(BrainError::new)?;
    Ok(ProviderConfig::new(spec))
}
