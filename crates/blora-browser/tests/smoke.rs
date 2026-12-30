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

    run_tool(&session, BrowserRequest {
            action: "evaluate".to_owned(),
            expression: Some("console.log('hello-log'); console.error('hello-error'); setTimeout(() => { throw new Error('boom-exception'); }, 0); fetch('/missing').then(r => r.status)".to_owned()),
            ..BrowserRequest::default()
        })
        .expect("emit diagnostics");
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

    session.close().await.expect("close");
    stop.store(true, Ordering::SeqCst);
}
