// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_browser::service::service;
use blora_browser::types::{BrowserRequest, Locator, VisualOp};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn locator_from(descriptor: &serde_json::Value) -> Locator {
    serde_json::from_value(descriptor["locator"].clone()).expect("locator")
}

fn run_tool(
    session: &blora_browser::BrowserSession,
    request: BrowserRequest,
) -> blora_types::Result<blora_browser::BrowserOutput> {
    tokio::task::block_in_place(|| session.tool_action(&request))
}

fn fixture_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
    let addr = listener.local_addr().expect("fixture addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let page = include_str!("fixtures/page.html").to_owned();
    std::thread::spawn(move || {
        while !stop_thread.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]);
                    if request.starts_with("GET /missing") {
                        let response = "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing";
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }
                    let body = page.clone();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}/"), stop)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_browser_controls_page_and_applies_visual_edits() {
    if blora_browser::cdp::find_browser().is_none() {
        eprintln!("skipping smoke test: no Chrome/Chromium found (set BLORA_BROWSER)");
        return;
    }
    let (url, stop) = fixture_server();
    let (private_url, private_stop) = fixture_server();
    let workspace = tempfile::tempdir().expect("tempdir");
    let session_id = format!(
        "smoke-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let session = service().for_session(&session_id, workspace.path());
    let opened = session.open(&url, true).await.expect("open fixture");
    assert!(opened.get("url").is_some(), "{opened}");
    let blocked = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(format!(
                "fetch(\"{private_url}\").then(() => \"allowed\").catch(() => \"blocked\")"
            )),
            ..BrowserRequest::default()
        },
    )
    .expect("subresource policy")
    .text;
    assert!(
        blocked.contains("blocked"),
        "proxy should block unlisted private origin: {blocked}"
    );
    let initial_tabs = run_tool(
        &session,
        BrowserRequest {
            action: "tab".to_owned(),
            params: Some(json!({"op": "list"})),
            ..BrowserRequest::default()
        },
    )
    .expect("tab list")
    .text;
    let initial_tabs: serde_json::Value = serde_json::from_str(&initial_tabs).expect("tabs json");
    assert_eq!(initial_tabs.as_array().map(Vec::len), Some(1));
    let original_tab = initial_tabs[0]["tab_id"]
        .as_str()
        .expect("original tab id")
        .to_owned();
    let created = run_tool(
        &session,
        BrowserRequest {
            action: "tab".to_owned(),
            params: Some(json!({"op": "new", "url": url})),
            ..BrowserRequest::default()
        },
    )
    .expect("tab new")
    .text;
    let created: serde_json::Value = serde_json::from_str(&created).expect("new tab json");
    assert_eq!(created["tabs"].as_array().map(Vec::len), Some(2));
    let new_tab = created["tab_id"].as_str().expect("new tab id").to_owned();
    run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some("console.log('new-tab-only-log')".to_owned()),
            ..BrowserRequest::default()
        },
    )
    .expect("new tab log");
    std::thread::sleep(Duration::from_millis(150));
    let new_tab_diag = session
        .diagnostics(None, Some(50), None)
        .await
        .expect("new tab diagnostics");
    assert!(new_tab_diag.to_string().contains("new-tab-only-log"));
    run_tool(
        &session,
        BrowserRequest {
            action: "tab".to_owned(),
            params: Some(json!({"op": "switch", "tab_id": original_tab})),
            ..BrowserRequest::default()
        },
    )
    .expect("tab switch");
    let switched = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some("location.href".to_owned()),
            ..BrowserRequest::default()
        },
    )
    .expect("tab url")
    .text;
    assert!(switched.contains(&url), "{switched}");
    let original_diag = session
        .diagnostics(None, Some(50), None)
        .await
        .expect("original tab diagnostics");
    assert!(!original_diag.to_string().contains("new-tab-only-log"));
    run_tool(
        &session,
        BrowserRequest {
            action: "tab".to_owned(),
            params: Some(json!({"op": "close", "tab_id": new_tab})),
            ..BrowserRequest::default()
        },
    )
    .expect("tab close");

    let snapshot = run_tool(
        &session,
        BrowserRequest {
            action: "snapshot".to_owned(),
            ..BrowserRequest::default()
        },
    )
    .expect("snapshot")
    .text;
    assert!(snapshot.contains("Log in"), "{snapshot}");
    let login_ref = snapshot
        .lines()
        .find(|line| line.contains("button \"Log in\""))
        .and_then(|line| line.split('[').nth(1))
        .and_then(|line| line.split(']').next())
        .map(str::to_owned)
        .expect("login ref");

    run_tool(
        &session,
        BrowserRequest {
            action: "click".to_owned(),
            reference: Some(login_ref),
            ..BrowserRequest::default()
        },
    )
    .expect("click login");
    let status = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some("document.getElementById('status').textContent".to_owned()),
            ..BrowserRequest::default()
        },
    )
    .expect("evaluate")
    .text;
    assert!(status.contains("Logged in"), "{status}");

    let rect = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "JSON.stringify(document.getElementById('login').getBoundingClientRect())"
                    .to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("rect")
    .text;
    let rect: serde_json::Value = serde_json::from_str(&rect).expect("rect json");
    let x = rect["x"].as_f64().unwrap_or(0.0) + rect["width"].as_f64().unwrap_or(0.0) / 2.0;
    let y = rect["y"].as_f64().unwrap_or(0.0) + rect["height"].as_f64().unwrap_or(0.0) / 2.0;
    let descriptor = session.probe(x, y, false).await.expect("probe");
    assert!(!descriptor.is_null(), "descriptor missing");
    let locator: Locator = serde_json::from_value(descriptor["locator"].clone()).expect("locator");

    let op = VisualOp {
        id: String::new(),
        seq: 0,
        page_key: String::new(),
        actor: "human".to_owned(),
        created_at: 0,
        kind: "style.set".to_owned(),
        target: locator,
        data: json!({"property": "background-color", "value": "rgb(249, 115, 22)"}),
        before: serde_json::Value::Null,
        after: serde_json::Value::Null,
        status: "draft".to_owned(),
        note: None,
        source_hint: None,
    };
    let applied = session.apply_op(op).await.expect("apply op");
    let op_id = applied["op"]["id"].as_str().expect("op id").to_owned();
    let color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('login')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("color")
    .text;
    assert!(color.contains("249"), "{color}");

    session.undo(op_id.clone()).await.expect("undo");
    let color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('login')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("color after undo")
    .text;
    assert!(color.contains("37"), "expected original blue, got {color}");

    let attr_op = session
        .apply_op(VisualOp {
            id: String::new(),
            seq: 0,
            page_key: String::new(),
            actor: "human".to_owned(),
            created_at: 0,
            kind: "attr.set".to_owned(),
            target: locator_from(&descriptor),
            data: json!({"name": "data-test-attr", "value": "ok"}),
            before: serde_json::Value::Null,
            after: serde_json::Value::Null,
            status: "draft".to_owned(),
            note: None,
            source_hint: None,
        })
        .await
        .expect("apply attr op");
    assert_eq!(attr_op["op"]["status"], "draft");
    let attr = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "document.getElementById('login').getAttribute('data-test-attr')".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("attr value")
    .text;
    assert!(attr.contains("ok"), "{attr}");

    let applied = session
        .apply_op(VisualOp {
            id: String::new(),
            seq: 0,
            page_key: String::new(),
            actor: "human".to_owned(),
            created_at: 0,
            kind: "style.set".to_owned(),
            target: locator_from(&descriptor),
            data: json!({"property": "background-color", "value": "rgb(249, 115, 22)"}),
            before: serde_json::Value::Null,
            after: serde_json::Value::Null,
            status: "draft".to_owned(),
            note: None,
            source_hint: None,
        })
        .await
        .expect("apply op again");
    let applied_id = applied["op"]["id"].as_str().expect("op id").to_owned();
    run_tool(
        &session,
        BrowserRequest {
            action: "reload".to_owned(),
            ..BrowserRequest::default()
        },
    )
    .expect("reload");
    let color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('login')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("color after reload")
    .text;
    assert!(
        color.contains("249"),
        "patch should hydrate after reload, got {color}"
    );
    session
        .ack_ops(vec![applied_id], "applied".to_owned(), None)
        .await
        .expect("ack applied");
    let color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('login')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("color after ack")
    .text;
    assert!(
        color.contains("37"),
        "ack should clear preview patch, got {color}"
    );

    let scoped = session
        .apply_op(VisualOp {
            id: String::new(),
            seq: 0,
            page_key: String::new(),
            actor: "human".to_owned(),
            created_at: 0,
            kind: "style.set".to_owned(),
            target: locator_from(&descriptor),
            data: json!({
                "property": "background-color",
                "value": "rgb(16, 185, 129)",
                "scope": "current",
                "viewport_width": 1280
            }),
            before: serde_json::Value::Null,
            after: serde_json::Value::Null,
            status: "draft".to_owned(),
            note: None,
            source_hint: None,
        })
        .await
        .expect("apply scoped op");
    assert_eq!(scoped["op"]["status"], "draft");
    let color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('login')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("scoped color")
    .text;
    assert!(color.contains("16"), "{color}");
    session
        .set_viewport(blora_browser::Viewport {
            width: 800,
            height: 600,
            device_scale: 1.0,
            mobile: false,
        })
        .await
        .expect("narrow viewport");
    session.reapply_edits().await.expect("reapply narrow");
    let color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('login')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("narrow color")
    .text;
    assert!(
        color.contains("37"),
        "scoped patch should skip narrow viewport: {color}"
    );
    session
        .set_viewport(blora_browser::Viewport {
            width: 1280,
            height: 800,
            device_scale: 1.0,
            mobile: false,
        })
        .await
        .expect("restore viewport");
    session.reapply_edits().await.expect("reapply wide");
    let color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('login')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("wide color")
    .text;
    assert!(
        color.contains("16"),
        "scoped patch should apply at original viewport: {color}"
    );

    let screenshot = run_tool(
        &session,
        BrowserRequest {
            action: "screenshot".to_owned(),
            ..BrowserRequest::default()
        },
    )
    .expect("screenshot");
    assert!(screenshot.image.is_some_and(|bytes| bytes.len() > 100));

    let trace = session.trace(None, Some(20), None).await.expect("trace");
    let text = trace.to_string();
    assert!(text.contains("click") || text.contains("点击"), "{text}");

    run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                r#"console.log('hello-log'); console.log('token=abc123'); console.error('hello-error'); setTimeout(() => { throw new Error('boom-exception'); }, 0); fetch('/missing').then(r => r.status)"#
                    .to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("emit diagnostics");
    run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                r#"(() => { const f = document.createElement('iframe'); f.srcdoc = "<script>console.log('iframe-log');setTimeout(function(){throw new Error('iframe-boom')},0)<\/script>"; document.body.appendChild(f); return 'ok'; })()"#
                    .to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("emit iframe diagnostics");
    std::thread::sleep(Duration::from_millis(500));
    let console = run_tool(
        &session,
        BrowserRequest {
            action: "console".to_owned(),
            limit: Some(100),
            ..BrowserRequest::default()
        },
    )
    .expect("console")
    .text;
    assert!(console.contains("hello-log"), "{console}");
    assert!(console.contains("hello-error"), "{console}");
    assert!(console.contains("boom-exception"), "{console}");
    assert!(console.contains("404"), "{console}");
    assert!(console.contains("[redacted]"), "{console}");
    assert!(!console.contains("abc123"), "{console}");
    assert!(console.contains("iframe-log"), "{console}");
    assert!(console.contains("iframe-boom"), "{console}");
    assert!(console.contains("iframe"), "{console}");
    let parsed: serde_json::Value = serde_json::from_str(&console).expect("console json");
    assert!(
        parsed["logs"]
            .as_array()
            .is_some_and(|logs| logs.len() >= 3),
        "{console}"
    );

    let performance = run_tool(
        &session,
        BrowserRequest {
            action: "performance".to_owned(),
            ..BrowserRequest::default()
        },
    )
    .expect("performance")
    .text;
    let parsed: serde_json::Value = serde_json::from_str(&performance).expect("performance json");
    assert!(
        parsed["performance"]["metrics"]
            .as_object()
            .is_some_and(|metrics| !metrics.is_empty()),
        "{performance}"
    );
    assert!(
        parsed["performance"]["timings"].is_object(),
        "{performance}"
    );

    let diagnostics = run_tool(
        &session,
        BrowserRequest {
            action: "diagnostics".to_owned(),
            kinds: Some(vec![
                "logs".to_owned(),
                "performance".to_owned(),
                "network".to_owned(),
            ]),
            ..BrowserRequest::default()
        },
    )
    .expect("diagnostics")
    .text;
    let parsed: serde_json::Value = serde_json::from_str(&diagnostics).expect("diagnostics json");
    assert!(
        parsed["network"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "{diagnostics}"
    );

    let shadow = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                r#"(() => { const host = document.createElement('div'); host.id = 'shadow-host'; document.body.appendChild(host); const root = host.attachShadow({ mode: 'open' }); root.innerHTML = '<button id="shadow-btn" style="display:block;width:120px;height:32px;background:rgb(37, 99, 235);color:white">Shadow</button>'; const r = root.getElementById('shadow-btn').getBoundingClientRect(); return JSON.stringify({x: r.x + r.width / 2, y: r.y + r.height / 2}); })()"#
                    .to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("shadow fixture")
    .text;
    let shadow: serde_json::Value = serde_json::from_str(&shadow).expect("shadow rect");
    let shadow_descriptor = session
        .probe(
            shadow["x"].as_f64().unwrap_or(0.0),
            shadow["y"].as_f64().unwrap_or(0.0),
            false,
        )
        .await
        .expect("probe shadow");
    assert_eq!(shadow_descriptor["tag"], "button", "{shadow_descriptor}");
    assert!(
        shadow_descriptor["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Shadow"),
        "{shadow_descriptor}"
    );
    let shadow_op = session
        .apply_op(VisualOp {
            id: String::new(),
            seq: 0,
            page_key: String::new(),
            actor: "human".to_owned(),
            created_at: 0,
            kind: "style.set".to_owned(),
            target: locator_from(&shadow_descriptor),
            data: json!({"property": "background-color", "value": "rgb(249, 115, 22)"}),
            before: serde_json::Value::Null,
            after: serde_json::Value::Null,
            status: "draft".to_owned(),
            note: None,
            source_hint: None,
        })
        .await
        .expect("apply shadow op");
    assert_eq!(shadow_op["op"]["status"], "draft");
    let shadow_color = run_tool(
        &session,
        BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some(
                "getComputedStyle(document.getElementById('shadow-host').shadowRoot.getElementById('shadow-btn')).backgroundColor".to_owned(),
            ),
            ..BrowserRequest::default()
        },
    )
    .expect("shadow color")
    .text;
    assert!(
        shadow_color.contains("249"),
        "shadow patch should apply: {shadow_color}"
    );

    session.close().await.expect("close");
    stop.store(true, Ordering::SeqCst);
    private_stop.store(true, Ordering::SeqCst);
}
