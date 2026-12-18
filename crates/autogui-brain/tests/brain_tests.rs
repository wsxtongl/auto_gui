//! Offline integration tests for `autogui-brain`:
//! - Real loopback HTTP SSE / NDJSON mock servers for OpenAI, DeepSeek, Anthropic, Gemini, Ollama
//! - Redirect refusal & API key scrubbing
//! - Streaming line-by-line execution, mid-stream abort, point delegation, and independent Decider

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::thread;

use autogui_brain::{
    create_provider, BrainRunner, DecideQuestion, Decider, FakeProvider, LocalDecider, PlanEvent, PlanRequest,
    ProviderConfig, ProviderSpec, RunConfig, StructuredDecider,
};
use autogui_core::{ApprovalHub, FakeBackend, Session, SessionConfig};
use autogui_protocol::{
    CaptureScope, Decision, FastBrainConfig, FastBrainFormat, Mode, Platform, SessionBind, ThinkingEffort, ThinkingMode,
};
use serde_json::Value;

struct CapturedHttp {
    request_line: String,
    headers: String,
    body: String,
}

fn spawn_mock_server(
    status: &'static str,
    content_type: &'static str,
    extra_headers: &'static str,
    chunks: Vec<String>,
) -> (String, Arc<Mutex<Option<CapturedHttp>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(None));
    let cap_clone = captured.clone();

    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            let mut headers = String::new();
            let mut content_len: usize = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(rest) = lower.strip_prefix("content-length:") {
                    content_len = rest.trim().parse().unwrap_or(0);
                }
                headers.push_str(&line);
            }
            let mut body_bytes = vec![0u8; content_len];
            if content_len > 0 {
                let _ = reader.read_exact(&mut body_bytes);
            }
            *cap_clone.lock().unwrap() = Some(CapturedHttp {
                request_line,
                headers,
                body: String::from_utf8_lossy(&body_bytes).to_string(),
            });

            let body_all: String = chunks.concat();
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n",
                body_all.len()
            );
            let _ = stream.write_all(head.as_bytes());
            for c in &chunks {
                let _ = stream.write_all(c.as_bytes());
                let _ = stream.flush();
            }
        }
    });

    (format!("http://{addr}"), captured)
}

fn sample_plan_request() -> PlanRequest {
    PlanRequest {
        task: "Fill name and save".into(),
        platform: Platform::Windows,
        mode: Mode::DryRun,
        turn: 1,
        target_app: Some("fixture.exe (pid 101)".into()),
        frame_jpeg: Some(vec![0xff, 0xd8, 0xff, 0xd9]),
        ax_elements: vec![],
        history: vec![],
        app_notes: vec![],
    }
}

fn build_fixture_session(mode: Mode, hub: Option<Arc<ApprovalHub>>) -> Session {
    // FakeBackend::new() ships FixtureApp.exe (pid 4242) with:
    //   #1 Edit "Full name", #2 Edit "Password" (secret), #3 Button "Save",
    //   #4 Button "Send message", #5 Button "Delete file", #6 Button "No visual effect".
    let fake = FakeBackend::new();
    let cfg = SessionConfig::new()
        .mode(mode)
        .capture_scope(CaptureScope::Private)
        .approval_hub(hub)
        .roi_delays_ms([0, 0]);
    let mut session = Session::new(Box::new(fake), cfg);
    session
        .bind(SessionBind {
            capture_scope: CaptureScope::Private,
            target_app: Some("FixtureApp.exe".into()),
            target_pid: None,
            mode: Some(mode),
        })
        .expect("bind fixture");
    session
}

#[test]
fn openai_and_deepseek_sse_streaming_adapters() {
    let chunks = vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"type #1 \\\"Ada\"}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"\\\"\\npress #2\\n\"}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"done \\\"Saved\\\"\\n\"}}]}\n\n".to_string(),
        "data: [DONE]\n\n".to_string(),
    ];
    let (url, cap) = spawn_mock_server("200 OK", "text/event-stream", "", chunks);
    let mut cfg = ProviderConfig::new(ProviderSpec::parse("deepseek:deepseek-chat").unwrap());
    cfg.base_url = Some(url);
    cfg.api_key = Some("sk-deepseek-test-9999".into());
    let provider = create_provider(cfg).unwrap();

    let mut events = Vec::new();
    let stats = provider
        .stream_plan(&sample_plan_request(), &mut |ev| {
            events.push(ev);
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(
        events,
        vec![
            PlanEvent::DslLine("type #1 \"Ada\"".into()),
            PlanEvent::DslLine("press #2".into()),
            PlanEvent::Done("Saved".into()),
        ]
    );
    assert!(stats.ttft_ms.is_some());

    let req = cap.lock().unwrap().take().unwrap();
    assert!(req.request_line.starts_with("POST /chat/completions "));
    assert!(req.headers.to_ascii_lowercase().contains("authorization: bearer sk-deepseek-test-9999"));
    let body: Value = serde_json::from_str(&req.body).unwrap();
    assert_eq!(body.pointer("/thinking/type").and_then(|v| v.as_str()), Some("disabled"));
    assert_eq!(body.get("stream").and_then(|v| v.as_bool()), Some(true));
}

#[test]
fn anthropic_sse_adapter_streams_text_deltas() {
    let chunks = vec![
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"focus #1\\n\"}}\n\n".to_string(),
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"done \\\"Focused\\\"\\n\"}}\n\n".to_string(),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
    ];
    let (url, cap) = spawn_mock_server("200 OK", "text/event-stream", "", chunks);
    let mut cfg = ProviderConfig::new(ProviderSpec::parse("anthropic:claude-haiku-4-5").unwrap());
    cfg.base_url = Some(url);
    cfg.api_key = Some("sk-ant-test-7777".into());
    let provider = create_provider(cfg).unwrap();

    let mut events = Vec::new();
    provider
        .stream_plan(&sample_plan_request(), &mut |ev| {
            events.push(ev);
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(events, vec![PlanEvent::DslLine("focus #1".into()), PlanEvent::Done("Focused".into())]);

    let req = cap.lock().unwrap().take().unwrap();
    assert!(req.request_line.starts_with("POST /messages "));
    let low = req.headers.to_ascii_lowercase();
    assert!(low.contains("x-api-key: sk-ant-test-7777"));
    assert!(low.contains("anthropic-version: 2023-06-01"));
}

#[test]
fn gemini_sse_adapter_sends_key_in_header_not_url() {
    let chunks = vec![
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"press #2\\n\"}]}}]}\n\n".to_string(),
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"done \\\"Clicked\\\"\\n\"}]}}]}\n\n".to_string(),
    ];
    let (url, cap) = spawn_mock_server("200 OK", "text/event-stream", "", chunks);
    let mut cfg = ProviderConfig::new(ProviderSpec::parse("gemini:gemini-2.5-flash").unwrap());
    cfg.base_url = Some(url);
    cfg.api_key = Some("AIzaTestSecretKey8888".into());
    let provider = create_provider(cfg).unwrap();

    let mut events = Vec::new();
    provider
        .stream_plan(&sample_plan_request(), &mut |ev| {
            events.push(ev);
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(events, vec![PlanEvent::DslLine("press #2".into()), PlanEvent::Done("Clicked".into())]);

    let req = cap.lock().unwrap().take().unwrap();
    assert!(req.request_line.contains("/models/gemini-2.5-flash:streamGenerateContent?alt=sse"));
    assert!(!req.request_line.contains("AIzaTestSecretKey8888"), "API key must never appear in URL");
    assert!(req.headers.to_ascii_lowercase().contains("x-goog-api-key: aizatestsecretkey8888"));
}

#[test]
fn ollama_ndjson_streaming_and_json_decider() {
    let chunks = vec![
        "{\"message\":{\"role\":\"assistant\",\"content\":\"wait 10\\n\"},\"done\":false}\n".to_string(),
        "{\"message\":{\"role\":\"assistant\",\"content\":\"done \\\"Local ok\\\"\\n\"},\"done\":true}\n".to_string(),
    ];
    let (url, cap) = spawn_mock_server("200 OK", "application/x-ndjson", "", chunks);
    let mut cfg = ProviderConfig::new(ProviderSpec::parse("ollama:qwen3-vl:2b-instruct").unwrap());
    cfg.base_url = Some(url);
    let provider = create_provider(cfg).unwrap();

    let mut events = Vec::new();
    provider
        .stream_plan(&sample_plan_request(), &mut |ev| {
            events.push(ev);
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(events, vec![PlanEvent::DslLine("wait 10".into()), PlanEvent::Done("Local ok".into())]);
    assert!(cap.lock().unwrap().take().unwrap().request_line.starts_with("POST /api/chat "));

    // Also test StructuredDecider against a loopback Ollama JSON endpoint.
    let (dec_url, _) = spawn_mock_server(
        "200 OK",
        "application/json",
        "",
        vec![r#"{"message":{"role":"assistant","content":"{\"answer\":true,\"confidence\":0.92,\"reason\":\"transfers money\"}"}}"#.into()],
    );
    let mut dec_cfg = ProviderConfig::new(ProviderSpec::parse("ollama:qwen3-vl:2b-instruct").unwrap());
    dec_cfg.base_url = Some(dec_url);
    let dec = StructuredDecider::new(create_provider(dec_cfg).unwrap());
    let ans = dec.decide(&DecideQuestion::IsActionRisky {
        dsl: "press #9".into(),
        target_name: Some("Confirm wire".into()),
    });
    assert!(ans.verdict);
}

#[test]
fn redirects_are_refused_and_api_keys_are_scrubbed_from_errors() {
    let (url_redir, _) = spawn_mock_server("302 Found", "text/plain", "Location: https://evil.example/\r\n", vec![]);
    let mut cfg = ProviderConfig::new(ProviderSpec::parse("openai:gpt-4.1-mini").unwrap());
    cfg.base_url = Some(url_redir);
    cfg.api_key = Some("sk-secret-redirect-12345".into());
    let provider = create_provider(cfg).unwrap();
    let err = provider.stream_plan(&sample_plan_request(), &mut |_| ControlFlow::Continue(())).unwrap_err();
    assert_eq!(err.status, Some(302));
    assert!(!err.to_string().contains("sk-secret-redirect-12345"));

    let (url_err, _) = spawn_mock_server(
        "401 Unauthorized",
        "application/json",
        "",
        vec![r#"{"error":"invalid api key sk-secret-echo-67890"}"#.into()],
    );
    let mut cfg2 = ProviderConfig::new(ProviderSpec::parse("openai:gpt-4.1-mini").unwrap());
    cfg2.base_url = Some(url_err);
    cfg2.api_key = Some("sk-secret-echo-67890".into());
    let provider2 = create_provider(cfg2).unwrap();
    let err2 = provider2.stream_plan(&sample_plan_request(), &mut |_| ControlFlow::Continue(())).unwrap_err();
    assert_eq!(err2.status, Some(401));
    assert!(!err2.to_string().contains("sk-secret-echo-67890"));
    assert!(err2.to_string().contains("[REDACTED]"));
}

#[test]
fn runner_executes_line_by_line_and_aborts_stream_on_approval_block() {
    // Background mode with NO approval hub: type #1 succeeds, press #3 ("Save") fails closed with
    // no_approval_ui, and the 3rd streamed line MUST NEVER execute.
    let mut session = build_fixture_session(Mode::Background, None);
    let provider = FakeProvider::scripted(vec![vec![
        "type #1 \"Ada Lovelace\"\n".into(),
        "press #3\n".into(),
        "type #1 \"must-not-run\"\n".into(),
        "done \"should-not-reach\"\n".into(),
    ]]);
    let runner = BrainRunner::new(&provider, &LocalDecider, RunConfig::default());
    let out = runner.run(&mut session, "Fill name and save").unwrap();

    assert!(!out.ok);
    assert_eq!(out.commands.len(), 2, "3rd line must not execute after fail-closed approval error");
    assert!(out.commands[0].result.ok);
    assert!(!out.commands[1].result.ok);
    assert_eq!(out.commands[1].result.error_code.map(|c| c.as_str()), Some("no_approval_ui"));
    assert!(out.stop_reason.as_deref().unwrap_or("").contains("no_approval_ui"));
    assert_eq!(provider.aborted_turns.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn runner_aborts_turn_mid_stream_on_roi_unchanged_and_recovers_on_next_turn() {
    let hub = ApprovalHub::new();
    let hub_approver = hub.clone();
    let approver = thread::spawn(move || {
        let mut approved = 0;
        for _ in 0..200 {
            let list = hub_approver.pending_full();
            if let Some(p) = list.first() {
                if hub_approver.reply(&p.request.confirm_id, Decision::AllowOnce) {
                    approved += 1;
                    if approved >= 2 {
                        return;
                    }
                }
            }
            thread::sleep(std::time::Duration::from_millis(5));
        }
    });

    let mut session = build_fixture_session(Mode::Background, Some(hub));
    let provider = FakeProvider::scripted(vec![
        // Turn 1 clicks #6 ("No visual effect") -> roi_unchanged_abort MUST cut off the trailing type #1.
        vec!["press #6\n".into(), "type #1 \"must-not-run-on-turn-1\"\n".into()],
        // Turn 2 receives the feedback and presses #3 ("Save") instead.
        vec!["press #3\n".into(), "done \"Recovered\"\n".into()],
    ]);
    let runner = BrainRunner::new(&provider, &LocalDecider, RunConfig::default());
    let out = runner.run(&mut session, "Save with recovery").unwrap();
    let _ = approver.join();

    assert!(out.ok, "outcome={out:?}");
    assert_eq!(out.turns, 2);
    assert_eq!(out.commands.len(), 2, "trailing line after roi_unchanged_abort must be skipped");
    assert_eq!(out.commands[0].result.error_code.map(|c| c.as_str()), Some("roi_unchanged_abort"));
    assert!(out.commands[1].result.ok);
    assert_eq!(out.done_summary.as_deref(), Some("Recovered"));
    assert_eq!(provider.aborted_turns.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn runner_completes_background_task_with_human_approval_and_point_turn() {
    let hub = ApprovalHub::new();
    let hub_approver = hub.clone();
    let approver = thread::spawn(move || {
        for _ in 0..100 {
            let list = hub_approver.pending_full();
            if let Some(p) = list.first() {
                hub_approver.reply(&p.request.confirm_id, Decision::AllowOnce);
                return;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
    });

    let mut session = build_fixture_session(Mode::Background, Some(hub));
    let provider = FakeProvider::scripted(vec![
        vec!["point \"Save\"\n".into()],
        vec!["type #1 \"Ada\"\n".into(), "press #3\n".into(), "done \"Saved Ada\"\n".into()],
    ]);
    let runner = BrainRunner::new(&provider, &LocalDecider, RunConfig::default());
    let out = runner.run(&mut session, "Find Save and save Ada").unwrap();
    let _ = approver.join();

    assert!(out.ok, "outcome={out:?}");
    assert_eq!(out.turns, 2);
    assert_eq!(out.done_summary.as_deref(), Some("Saved Ada"));
    assert_eq!(out.commands.len(), 2);
    assert!(out.commands.iter().all(|c| c.result.ok));
    let reqs = provider.recorded_requests.lock().unwrap();
    assert!(reqs[1].history.iter().any(|h| h.contains("point \"Save\"") && h.contains("via ax")));
}

#[test]
fn fake_demo_dry_run_needs_no_key_and_injects_nothing() {
    let mut session = build_fixture_session(Mode::DryRun, None);
    let provider = FakeProvider::demo("fake:demo".into());
    let runner = BrainRunner::new(&provider, &LocalDecider, RunConfig::default());
    let out = runner.run(&mut session, "Try a safe demo").unwrap();

    assert!(out.ok);
    assert_eq!(out.mode, Mode::DryRun);
    assert_eq!(out.commands.len(), 2);
    assert!(out.commands.iter().all(|c| c.result.ok));
    assert_eq!(out.done_summary.as_deref(), Some("Demo run complete"));
}

#[test]
fn opencode_go_sends_required_headers_thinking_toggle_and_skips_reasoning_deltas() {
    let chunks = vec![
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"internal thought should not run\\n\"}}]}\n\n".into(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"press #3\\n\"}}]}\n\n".into(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"done \\\"Fast ok\\\"\\n\"}}]}\n\n".into(),
        "data: [DONE]\n\n".into(),
    ];
    let (base, captured) = spawn_mock_server("200 OK", "text/event-stream", "", chunks);

    let mut fb = FastBrainConfig {
        enabled: true,
        format: FastBrainFormat::OpencodeGo,
        base_url: format!("{base}/v1"),
        model: "deepseek-v4.1-flash".into(),
        api_key: "oc-go-secret-key".into(),
        thinking: ThinkingMode::On,
        thinking_effort: ThinkingEffort::High,
        thinking_budget: Some(1024),
        ..FastBrainConfig::default()
    };
    fb.extra_headers.insert("X-Custom-Trace".into(), "autogui-go".into());
    let mut cfg = ProviderConfig::from_fast_brain(&fb, None, None).unwrap();
    cfg.session_id = Some("sess-stable-42".into());

    let provider = create_provider(cfg).unwrap();
    let mut events = Vec::new();
    provider
        .stream_plan(&sample_plan_request(), &mut |ev| {
            events.push(ev);
            ControlFlow::Continue(())
        })
        .unwrap();

    assert_eq!(events, vec![PlanEvent::DslLine("press #3".into()), PlanEvent::Done("Fast ok".into())]);
    let cap = captured.lock().unwrap().take().unwrap();
    assert!(cap.request_line.starts_with("POST /v1/chat/completions "));
    let lower_headers = cap.headers.to_ascii_lowercase();
    assert!(lower_headers.contains("authorization: bearer oc-go-secret-key"), "headers={}", cap.headers);
    assert!(lower_headers.contains("x-opencode-session: sess-stable-42"), "headers={}", cap.headers);
    assert!(lower_headers.contains("x-opencode-client: cli"), "headers={}", cap.headers);
    assert!(lower_headers.contains("x-opencode-request: sess-stable-42-req-1"), "headers={}", cap.headers);
    assert!(lower_headers.contains("user-agent: opencode/1.0"), "headers={}", cap.headers);
    assert!(lower_headers.contains("x-custom-trace: autogui-go"), "headers={}", cap.headers);

    let body: Value = serde_json::from_str(&cap.body).unwrap();
    assert_eq!(body["model"], "deepseek-v4.1-flash");
    assert_eq!(body["thinking"]["type"], "enabled");
    assert_eq!(body["thinking"]["budget_tokens"], 1024);
    assert_eq!(body["reasoning_effort"], "high");
    assert!(body.get("temperature").is_none(), "temperature should be omitted when thinking is enabled");
}

#[test]
fn openai_standard_format_respects_thinking_off_and_auto() {
    let chunks_off = vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"done \\\"off\\\"\\n\"}}]}\n\n".into(),
        "data: [DONE]\n\n".into(),
    ];
    let (base_off, cap_off) = spawn_mock_server("200 OK", "text/event-stream", "", chunks_off);
    let fb_off = FastBrainConfig {
        enabled: true,
        format: FastBrainFormat::Openai,
        base_url: format!("{base_off}/v1"),
        model: "deepseek-v4.1-flash".into(),
        api_key: "sk-test-off".into(),
        thinking: ThinkingMode::Off,
        thinking_effort: ThinkingEffort::High,
        ..FastBrainConfig::default()
    };
    let p_off = create_provider(ProviderConfig::from_fast_brain(&fb_off, None, None).unwrap()).unwrap();
    p_off.stream_plan(&sample_plan_request(), &mut |_| ControlFlow::Continue(())).unwrap();
    let body_off: Value = serde_json::from_str(&cap_off.lock().unwrap().take().unwrap().body).unwrap();
    assert_eq!(body_off["thinking"]["type"], "disabled");
    assert!(body_off.get("reasoning_effort").is_none());

    let chunks_auto = vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"done \\\"auto\\\"\\n\"}}]}\n\n".into(),
        "data: [DONE]\n\n".into(),
    ];
    let (base_auto, cap_auto) = spawn_mock_server("200 OK", "text/event-stream", "", chunks_auto);
    let fb_auto = FastBrainConfig {
        enabled: true,
        format: FastBrainFormat::Openai,
        base_url: format!("{base_auto}/v1"),
        model: "gpt-4.1-mini".into(),
        api_key: "sk-test-auto".into(),
        thinking: ThinkingMode::Auto,
        thinking_effort: ThinkingEffort::Low,
        ..FastBrainConfig::default()
    };
    let p_auto = create_provider(ProviderConfig::from_fast_brain(&fb_auto, None, None).unwrap()).unwrap();
    p_auto.stream_plan(&sample_plan_request(), &mut |_| ControlFlow::Continue(())).unwrap();
    let body_auto: Value = serde_json::from_str(&cap_auto.lock().unwrap().take().unwrap().body).unwrap();
    assert!(body_auto.get("thinking").is_none(), "auto on standard openai should omit thinking field: {body_auto}");
    assert_eq!(body_auto["reasoning_effort"], "low");
}
