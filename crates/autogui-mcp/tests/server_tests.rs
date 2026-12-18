use std::sync::Arc;

use autogui_core::{ApprovalHub, FakeBackend, Session, SessionConfig};
use autogui_mcp::Server;
use autogui_protocol::{CaptureScope, FastBrainConfig, FastBrainFormat, Mode, ThinkingMode};
use serde_json::{json, Value};

fn test_server(hub: Option<Arc<ApprovalHub>>) -> Server {
    let cfg = SessionConfig::new()
        .mode(Mode::DryRun)
        .capture_scope(CaptureScope::Private)
        .approval_hub(hub)
        .roi_delays_ms([0, 0]);
    Server::new(Session::new(Box::new(FakeBackend::new()), cfg))
}

fn rpc(server: &mut Server, id: u64, method: &str, params: Value) -> Value {
    let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
    if !params.is_null() {
        msg["params"] = params;
    }
    server.handle(&msg).expect("response for request with id")
}

fn call(server: &mut Server, name: &str, args: Value) -> Value {
    let resp = rpc(server, 1, "tools/call", json!({ "name": name, "arguments": args }));
    resp["result"].clone()
}

fn text_payload(result: &Value) -> Value {
    let text = result["content"][0]["text"].as_str().expect("text content");
    serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw": text }))
}

#[test]
fn initialize_and_tools_list() {
    let mut s = test_server(None);
    let init = rpc(
        &mut s,
        1,
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "autogui");

    // Notification without id gets no response.
    assert!(s.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
    // Unknown negotiated version falls back to the newest supported one.
    let init2 = rpc(&mut s, 2, "initialize", json!({ "protocolVersion": "1999-01-01" }));
    assert_eq!(init2["result"]["protocolVersion"], "2025-06-18");

    let list = rpc(&mut s, 3, "tools/list", Value::Null);
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec![
            "gui_list_windows",
            "gui_bind_session",
            "gui_observe",
            "gui_ax_query",
            "gui_act",
            "gui_point",
            "gui_annotate",
            "gui_workflow",
            "gui_fast_run",
            "gui_stop"
        ]
    );
    for t in list["result"]["tools"].as_array().unwrap() {
        assert!(t["description"].is_string());
        assert_eq!(t["inputSchema"]["type"], "object");
    }

    let ping = rpc(&mut s, 4, "ping", Value::Null);
    assert_eq!(ping["result"], json!({}));
    let unknown = rpc(&mut s, 5, "resources/list", Value::Null);
    assert_eq!(unknown["error"]["code"], -32601);
}

#[test]
fn unknown_tool_and_bad_arguments() {
    let mut s = test_server(None);
    let resp = rpc(&mut s, 1, "tools/call", json!({ "name": "gui_crash", "arguments": {} }));
    assert_eq!(resp["error"]["code"], -32602);

    let bad = call(&mut s, "gui_act", json!({ "lines": [] }));
    assert_eq!(bad["isError"], true);
    assert!(bad["content"][0]["text"].as_str().unwrap().contains("invalid_arguments"));

    let unknown_field = call(&mut s, "gui_list_windows", json!({ "bogus": true }));
    assert_eq!(unknown_field["isError"], true);

    let bad_range = call(&mut s, "gui_observe", json!({ "max_ax_elements": 999 }));
    assert_eq!(bad_range["isError"], true);

    let not_object = call(&mut s, "gui_stop", json!("nope"));
    assert_eq!(not_object["isError"], true);

    let too_many = call(&mut s, "gui_act", json!({ "lines": vec!["wait 1"; 17] }));
    assert_eq!(too_many["isError"], true);
}

#[test]
fn dry_run_flow_over_mcp() {
    let mut s = test_server(None);

    let windows = call(&mut s, "gui_list_windows", json!({}));
    assert_eq!(windows["isError"], false);
    let w = text_payload(&windows);
    assert!(w["windows"].as_array().unwrap().iter().any(|x| x["title"] == "AutoGUI Fixture" && x["can_background"] == true));

    let bind = call(&mut s, "gui_bind_session", json!({ "mode": "dry-run", "target_app": "FixtureApp.exe" }));
    assert_eq!(bind["isError"], false, "{bind}");
    let b = text_payload(&bind);
    assert_eq!(b["state"]["bound_process"]["pid"], 4242);
    assert_eq!(b["state"]["mode"], "dry-run");

    // Binding the terminal is refused with a structured error code.
    let term = call(&mut s, "gui_bind_session", json!({ "mode": "dry-run", "target_app": "WindowsTerminal.exe" }));
    assert_eq!(term["isError"], true);
    assert_eq!(text_payload(&term)["error_code"], "window_not_bindable");
    // Re-bind the fixture for the rest of the test.
    call(&mut s, "gui_bind_session", json!({ "mode": "dry-run", "target_app": "FixtureApp.exe" }));

    let obs = call(&mut s, "gui_observe", json!({ "include_image": true, "include_ax": true }));
    assert_eq!(obs["isError"], false);
    let content = obs["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "text + image");
    let payload = text_payload(&obs);
    assert_eq!(payload["ax"]["elements"].as_array().unwrap().len(), 7);
    assert_eq!(payload["frame"]["password_masked"], true);
    assert_eq!(payload["frame"]["included"], true);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/jpeg");
    assert!(content[1]["data"].as_str().unwrap().starts_with("RkFLRUpQRUc")); // base64("FAKEJPEG...")

    let q = call(&mut s, "gui_ax_query", json!({ "role": "Button", "name_contains": "save" }));
    let qp = text_payload(&q);
    assert_eq!(qp["elements"].as_array().unwrap().len(), 1);
    let save_ref = qp["elements"][0]["ref_id"].as_u64().unwrap();

    let act = call(&mut s, "gui_act", json!({ "lines": [format!("press #{save_ref}"), "type #1 \"hello\"".to_string()] }));
    assert_eq!(act["isError"], false);
    let ap = text_payload(&act);
    assert_eq!(ap["results"][0]["via"], "dry-run");
    assert_eq!(ap["results"][0]["ok"], true);
    assert!(ap["results"][0]["message"].as_str().unwrap().contains("would require confirmation"));
    assert_eq!(ap["results"][1]["via"], "dry-run");
    assert_eq!(ap["clocks"].as_array().unwrap().len(), 2);
    assert_eq!(ap["clocks"][0]["cmd_id"], "c1");

    // Dry-run never needs approval even when a hub exists without any human reply.
    let stop = call(&mut s, "gui_stop", json!({}));
    assert_eq!(stop["isError"], false);
    assert_eq!(text_payload(&stop)["state"]["paused"], true);
    let after = call(&mut s, "gui_act", json!({ "lines": ["type #1 \"x\""] }));
    assert_eq!(text_payload(&after)["results"][0]["error_code"], "kill_switch");
}

#[test]
fn background_without_approval_ui_fails_closed() {
    let mut s = test_server(None);
    let bind = call(&mut s, "gui_bind_session", json!({ "mode": "background", "target_app": "FixtureApp.exe" }));
    assert_eq!(bind["isError"], false, "{bind}");
    let obs = call(&mut s, "gui_observe", json!({ "include_image": false, "include_ax": true }));
    let elements = text_payload(&obs)["ax"]["elements"].as_array().unwrap().clone();
    let save_ref = elements.iter().find(|e| e["name"] == "Save").unwrap()["ref_id"].as_u64().unwrap();

    let act = call(&mut s, "gui_act", json!({ "lines": [format!("press #{save_ref}")] }));
    let r = &text_payload(&act)["results"][0];
    assert_eq!(r["ok"], false);
    assert_eq!(r["error_code"], "no_approval_ui");

    // Non-interactive AX value writes still work in background mode.
    let ok = call(&mut s, "gui_act", json!({ "lines": ["type #1 \"Ada\""] }));
    let okp = text_payload(&ok);
    assert_eq!(okp["results"][0]["ok"], true);
    assert_eq!(okp["results"][0]["via"], "ax-value");

    // Password fields are blocked with a specific error code.
    let pw = call(&mut s, "gui_act", json!({ "lines": ["type #2 \"SENTINEL\""] }));
    let r = &text_payload(&pw)["results"][0];
    assert_eq!(r["error_code"], "password_field_blocked");

    // Switching to drive without daemon consent fails.
    let drive = call(&mut s, "gui_bind_session", json!({ "mode": "drive", "target_app": "FixtureApp.exe" }));
    assert_eq!(drive["isError"], true);
    assert_eq!(text_payload(&drive)["error_code"], "drive_consent_required");
}

#[test]
fn point_annotate_and_workflow_over_mcp() {
    let mut s = test_server(None);
    let bind = call(&mut s, "gui_bind_session", json!({ "mode": "background", "target_app": "FixtureApp.exe" }));
    assert_eq!(bind["isError"], false, "{bind}");

    // gui_point resolves via AX and never clicks.
    let p = call(&mut s, "gui_point", json!({ "target": "Save" }));
    assert_eq!(p["isError"], false, "{p}");
    let pp = text_payload(&p);
    assert_eq!(pp["found"], true);
    assert_eq!(pp["strategy"], "auto");
    assert_eq!(pp["candidates"][0]["source"], "ax");
    assert_eq!(pp["candidates"][0]["ref_id"], 3);
    assert_eq!(pp["candidates"][0]["x"], 195);
    assert_eq!(pp["candidates"][0]["y"], 255);

    // Missing target reports found=false with notes rather than an error.
    let miss = text_payload(&call(&mut s, "gui_point", json!({ "target": "Nonexistent widget", "strategy": "ax_only" })));
    assert_eq!(miss["found"], false);
    assert!(miss["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("ax: no element matched")));

    let bad_strategy = call(&mut s, "gui_point", json!({ "target": "Save", "strategy": "magic" }));
    assert_eq!(bad_strategy["isError"], true);
    let empty_target = call(&mut s, "gui_point", json!({ "target": "  " }));
    assert_eq!(empty_target["isError"], true);

    // gui_annotate draws, replaces, erases and clears overlay items.
    let boxed = call(
        &mut s,
        "gui_annotate",
        json!({ "op": "box", "draw_id": "save-box", "rect": [150, 240, 90, 30], "text": "Click Save", "color": "#22c55e" }),
    );
    assert_eq!(boxed["isError"], false, "{boxed}");
    let bp = text_payload(&boxed);
    assert_eq!(bp["ok"], true);
    assert_eq!(bp["outcome"]["item"]["draw_id"], "save-box");
    assert_eq!(bp["outcome"]["active_count"], 1);
    let arrow = text_payload(&call(&mut s, "gui_annotate", json!({ "op": "arrow", "rect": [10, 10, 50, 50] })));
    assert_eq!(arrow["outcome"]["active_count"], 2);
    let erase = text_payload(&call(&mut s, "gui_annotate", json!({ "op": "erase", "draw_id": "save-box" })));
    assert_eq!(erase["outcome"]["affected"], 1);
    assert_eq!(erase["outcome"]["active_count"], 1);
    let clear = text_payload(&call(&mut s, "gui_annotate", json!({ "op": "clear" })));
    assert_eq!(clear["outcome"]["active_count"], 0);
    let bad_color = call(&mut s, "gui_annotate", json!({ "op": "label", "rect": [0, 0, 10, 10], "color": "red;}" }));
    assert_eq!(bad_color["isError"], true);
    assert_eq!(text_payload(&bad_color)["error_code"], "bad_command");
    let bad_rect = call(&mut s, "gui_annotate", json!({ "op": "box", "rect": [1, 2, 3] }));
    assert_eq!(bad_rect["isError"], true);

    // gui_workflow: save -> list -> run (params + assertions) -> delete.
    let save = call(
        &mut s,
        "gui_workflow",
        json!({
            "action": "save",
            "name": "fill-name",
            "steps": [
                { "kind": "dsl", "expr": "type #1 \"Hello {{name}}\"" },
                { "kind": "expect", "expr": "role=Button name~=\"Save\"" },
                { "kind": "wait_for", "expr": "name~=\"Full name\" timeout_ms=500" },
                { "kind": "sleep_ms", "expr": "1" }
            ]
        }),
    );
    assert_eq!(save["isError"], false, "{save}");
    let list = text_payload(&call(&mut s, "gui_workflow", json!({ "action": "list" })));
    assert_eq!(list["workflows"][0]["name"], "fill-name");

    let run = call(&mut s, "gui_workflow", json!({ "action": "run", "name": "fill-name", "params": { "name": "Ada" } }));
    assert_eq!(run["isError"], false, "{run}");
    let rp = text_payload(&run);
    assert_eq!(rp["ok"], true, "{rp}");
    assert_eq!(rp["steps"].as_array().unwrap().len(), 4);
    assert_eq!(rp["steps"][0]["rendered"], "type #1 \"Hello Ada\"");
    assert_eq!(rp["steps"][0]["command"]["via"], "ax-value");
    assert_eq!(rp["steps"][1]["ok"], true);
    assert_eq!(rp["steps"][2]["ok"], true);

    // Missing param fails before any step runs.
    let missing = text_payload(&call(&mut s, "gui_workflow", json!({ "action": "run", "name": "fill-name", "params": {} })));
    assert_eq!(missing["ok"], false);
    assert!(missing["error"].as_str().unwrap().contains("missing workflow param 'name'"));
    assert!(missing["steps"].as_array().unwrap().is_empty());

    // A placeholder outside quotes is rejected at run time and never executed.
    let _ = call(
        &mut s,
        "gui_workflow",
        json!({ "action": "save", "name": "bad-inject", "steps": [{ "kind": "dsl", "expr": "type #1 {{v}}" }] }),
    );
    let injected = text_payload(&call(
        &mut s,
        "gui_workflow",
        json!({ "action": "run", "name": "bad-inject", "params": { "v": "\" ; press #3" } }),
    ));
    assert_eq!(injected["ok"], false);
    assert!(injected["error"].as_str().unwrap().contains("inside a double-quoted string"));

    let del = text_payload(&call(&mut s, "gui_workflow", json!({ "action": "delete", "name": "fill-name" })));
    assert_eq!(del["ok"], true);
    assert_eq!(del["deleted"], true);
    let after = text_payload(&call(&mut s, "gui_workflow", json!({ "action": "list" })));
    assert_eq!(after["workflows"].as_array().unwrap().len(), 1);

    let bad_action = call(&mut s, "gui_workflow", json!({ "action": "explode" }));
    assert_eq!(bad_action["isError"], true);
    let bad_kind = call(&mut s, "gui_workflow", json!({ "action": "save", "name": "x", "steps": [{ "kind": "shell", "expr": "x" }] }));
    assert_eq!(bad_kind["isError"], true);
    let no_steps = call(&mut s, "gui_workflow", json!({ "action": "save", "name": "x" }));
    assert_eq!(no_steps["isError"], true);
}

#[test]
fn gui_fast_run_refuses_when_disabled_and_runs_opencode_go_when_enabled() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let mut s = test_server(None);
    let _ = call(&mut s, "gui_bind_session", json!({ "mode": "background", "target_app": "FixtureApp.exe" }));

    // Disabled by default -> fail closed with helpful error code.
    let disabled = call(&mut s, "gui_fast_run", json!({ "task": "Type hello" }));
    assert_eq!(disabled["isError"], true);
    assert_eq!(text_payload(&disabled)["error_code"], "fast_brain_disabled");

    // Local mock OpenCode Go SSE server.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            let _ = reader.read_line(&mut req_line);
            let mut headers = String::new();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = rest.trim().parse().unwrap_or(0);
                }
                headers.push_str(&line);
            }
            let mut body_bytes = vec![0u8; content_len];
            if content_len > 0 {
                let _ = reader.read_exact(&mut body_bytes);
            }
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"type #1 \\\"Fast DeepSeek\\\"\\n\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"done \\\"Typed fast\\\"\\n\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                sse.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
            return (headers, String::from_utf8_lossy(&body_bytes).to_string());
        }
        (String::new(), String::new())
    });

    s.set_fast_brain(FastBrainConfig {
        enabled: true,
        format: FastBrainFormat::OpencodeGo,
        base_url: format!("http://{addr}/v1"),
        model: "deepseek-v4.1-flash".into(),
        api_key: "oc-go-test-token".into(),
        thinking: ThinkingMode::Off,
        include_image: true,
        max_turns: 4,
        ..FastBrainConfig::default()
    });

    let res = call(&mut s, "gui_fast_run", json!({ "task": "Type Fast DeepSeek into Full name" }));
    assert_eq!(res["isError"], false, "{res}");
    let payload = text_payload(&res);
    assert_eq!(payload["ok"], true, "{payload}");
    assert_eq!(payload["format"], "opencode_go");
    assert_eq!(payload["thinking"], "off");
    assert_eq!(payload["done_summary"], "Typed fast");
    assert_eq!(payload["commands"].as_array().unwrap().len(), 1);
    assert_eq!(payload["commands"][0]["result"]["via"], "ax-value");

    let (headers, body_str) = srv.join().unwrap();
    let lower_h = headers.to_ascii_lowercase();
    assert!(lower_h.contains("x-opencode-session: autogui-sess-"), "headers={headers}");
    assert!(lower_h.contains("x-opencode-client: cli"), "headers={headers}");
    let body: Value = serde_json::from_str(&body_str).unwrap();
    assert_eq!(body["model"], "deepseek-v4.1-flash");
    assert_eq!(body["thinking"]["type"], "disabled");
}
