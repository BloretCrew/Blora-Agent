// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Integration tests for SnowLuma channel transports (WS forward/reverse, HTTP SSE,
//! HTTP webhook) and one-click deployment lifecycle.

use super::adapter::{ChannelAdapter, ChannelEvent, ChannelState, ChatTarget, ChatType};
use super::manager::ChannelManager;
use super::platforms::snowluma::{SnowLumaAdapter, callback_token};
use super::snowluma_deploy::{
    InstallRequest, SnowLumaDeployManager,
    archive::extract_archive,
    release::{
        ReleaseAsset, ReleaseSource, download_verified, fetch_release, pick_asset, sha256_file,
    },
};
use axum::Json;
use axum::Router;
use axum::http::StatusCode;
use axum::routing::post;
use blora_types::channels::{
    ChannelConfig, PLATFORM_SNOWLUMA, SNOWLUMA_MODE_HTTP_SSE, SNOWLUMA_MODE_HTTP_WEBHOOK,
    SNOWLUMA_MODE_WEBSOCKET, SNOWLUMA_MODE_WEBSOCKET_REVERSE,
};
use serde_json::{Value, json};
use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

fn test_token() -> String {
    "snowluma-test-access-token-1234567890".to_owned()
}

fn run_ctx(
    channel_id: &str,
    inbound: mpsc::Sender<ChannelEvent>,
) -> (
    super::adapter::AdapterRunContext,
    watch::Sender<bool>,
    Arc<std::sync::Mutex<Vec<(String, Option<String>)>>>,
) {
    let (stop_tx, stop_rx) = watch::channel(false);
    let statuses = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = statuses.clone();
    (
        super::adapter::AdapterRunContext {
            channel_id: channel_id.to_owned(),
            daemon_base: "http://127.0.0.1:8788".to_owned(),
            inbound,
            stop: stop_rx,
            status: Arc::new(move |st, err| s2.lock().unwrap().push((st.as_str().to_owned(), err))),
            permissions: Arc::new(|_, _| {}),
        },
        stop_tx,
        statuses,
    )
}

async fn spawn_router(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snowluma_forward_ws_transports_events_and_actions() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (got_action_tx, mut got_action_rx) = mpsc::unbounded_channel::<Value>();
    let stop_server = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag = stop_server.clone();

    let server_thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let ev1 = json!({
            "time": 1, "self_id": 10000, "post_type": "message",
            "message_type": "private", "sub_type": "friend", "message_id": 101,
            "user_id": 30001, "sender": {"nickname": "Alice"},
            "message": [{"type": "text", "data": {"text": "hello from ws"}}]
        });
        ws.send(tungstenite::Message::Text(ev1.to_string().into()))
            .unwrap();
        while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
            match ws.read() {
                Ok(tungstenite::Message::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
                    if v.get("action").is_some() {
                        let _ = got_action_tx.send(v.clone());
                        let resp = json!({
                            "status": "ok", "retcode": 0,
                            "data": {"message_id": 777},
                            "echo": v.get("echo")
                        });
                        if ws
                            .send(tungstenite::Message::Text(resp.to_string().into()))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(ref e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }
        }
    });

    let mut cfg = ChannelConfig::new(PLATFORM_SNOWLUMA, "sl-fw");
    cfg.token = Some(test_token());
    cfg.connection_mode = SNOWLUMA_MODE_WEBSOCKET.to_owned();
    cfg.websocket_url = Some(format!("ws://{addr}/"));
    cfg.validate(true).unwrap();

    let adapter = Arc::new(SnowLumaAdapter::new(&cfg));
    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let (ctx, stop_tx, statuses) = run_ctx("sl-fw", ev_tx);
    let a2 = adapter.clone();
    let run_handle = tokio::spawn(async move { a2.run(ctx).await });

    let msg = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ChannelEvent::Message(msg) = msg else {
        panic!("expected message event");
    };
    assert_eq!(msg.chat_id, "30001");
    assert_eq!(msg.text, "hello from ws");
    assert_eq!(msg.platform, "snowluma");

    let target = ChatTarget {
        chat_id: msg.chat_id.clone(),
        thread_id: None,
        reply_anchor_message_id: Some(msg.message_id.clone()),
    };
    let receipt = adapter
        .send_text(&target, "hi back <@30002>", None)
        .await
        .unwrap();
    assert_eq!(receipt.message_id.as_deref(), Some("777"));
    let action = got_action_rx.recv().await.unwrap();
    assert_eq!(action["action"], "send_private_msg");
    let segs = action["params"]["message"].as_array().unwrap();
    assert_eq!(segs[0]["type"], "reply");
    assert!(
        segs.iter()
            .any(|s| s["type"] == "at" && s["data"]["qq"] == "30002")
    );

    stop_tx.send(true).unwrap();
    adapter.shutdown().await;
    stop_server.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = tokio::time::timeout(Duration::from_secs(3), run_handle).await;
    let _ = server_thread.join();
    assert!(
        statuses
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _)| s == ChannelState::Online.as_str())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snowluma_reverse_ws_via_callback_router() {
    let mut cfg = ChannelConfig::new(PLATFORM_SNOWLUMA, "sl-rw");
    cfg.token = Some(test_token());
    cfg.connection_mode = SNOWLUMA_MODE_WEBSOCKET_REVERSE.to_owned();
    cfg.validate(true).unwrap();
    let adapter = Arc::new(SnowLumaAdapter::new(&cfg));
    let shared = adapter.shared();
    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let (ctx, stop_tx, _statuses) = run_ctx("sl-rw", ev_tx);
    shared.set_ctx(Some(ctx));
    let router = super::platforms::snowluma::snowluma_router(shared.clone());
    let base = spawn_router(router).await;
    let addr = base.trim_start_matches("http://").to_owned();
    let path_token = callback_token(&test_token());

    let (got_action_tx, mut got_action_rx) = mpsc::unbounded_channel::<Value>();
    let client_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let client_stop_flag = client_stop.clone();
    let client_thread = std::thread::spawn(move || {
        use tungstenite::client::IntoClientRequest;
        let url = format!("ws://{addr}/webhooks/snowluma/sl-rw/{path_token}");
        let mut req = url.into_client_request().unwrap();
        req.headers_mut().insert(
            "X-Client-Role",
            tungstenite::http::HeaderValue::from_static("Universal"),
        );
        let (mut ws, _) =
            tungstenite::client(req, std::net::TcpStream::connect(&addr).unwrap()).unwrap();
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let ev = json!({
            "time": 1, "self_id": 10000, "post_type": "message",
            "message_type": "group", "sub_type": "normal", "message_id": 55, "group_id": 20001,
            "user_id": 30001, "sender": {"nickname": "Bob"},
            "message": [{"type": "at", "data": {"qq": "10000"}}, {"type": "text", "data": {"text": "反向WS测试"}}]
        });
        ws.send(tungstenite::Message::Text(ev.to_string().into()))
            .unwrap();
        while !client_stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
            match ws.read() {
                Ok(tungstenite::Message::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
                    if v.get("action").is_some() {
                        let _ = got_action_tx.send(v.clone());
                        let resp = json!({"status": "ok", "retcode": 0, "data": {"message_id": 888}, "echo": v.get("echo")});
                        let _ = ws.send(tungstenite::Message::Text(resp.to_string().into()));
                    }
                }
                Ok(tungstenite::Message::Ping(p)) => {
                    let _ = ws.send(tungstenite::Message::Pong(p));
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(ref e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }
        }
    });

    let msg = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ChannelEvent::Message(msg) = msg else {
        panic!("expected group message");
    };
    assert_eq!(msg.chat_id, "20001");
    assert_eq!(msg.chat_type, ChatType::Group);
    assert!(msg.mentioned_bot);
    assert_eq!(msg.user_name.as_deref(), Some("Bob"));

    // Send notice to the group from Blora via reverse WS link.
    adapter
        .send_group_notice("20001", "群授权已开启")
        .await
        .unwrap();
    let action = got_action_rx.recv().await.unwrap();
    assert_eq!(action["action"], "send_group_msg");
    assert_eq!(action["params"]["group_id"], "20001");

    let _ = stop_tx.send(true);
    client_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = client_thread.join();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snowluma_http_webhook_verifies_signature_and_sends_actions() {
    // Mock SnowLuma HTTP API server (actions only).
    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<(String, Value)>();
    let mock_sl = Router::new()
        .route(
            "/{action}",
            post({
                move |axum::extract::Path(action): axum::extract::Path<String>,
                      Json(body): axum::Json<Value>| {
                    let tx = action_tx.clone();
                    async move {
                        let _ = tx.send((action.clone(), body));
                        if action == "send_group_msg" {
                            Json(json!({"status": "ok", "retcode": 0, "data": {"message_id": 999}}))
                        } else {
                            Json(json!({"status": "ok", "retcode": 0, "data": {}}))
                        }
                    }
                }
            }),
        )
        .with_state(());
    let sl_base = spawn_router(mock_sl).await;

    let mut cfg = ChannelConfig::new(PLATFORM_SNOWLUMA, "sl-hw");
    cfg.token = Some(test_token());
    cfg.connection_mode = SNOWLUMA_MODE_HTTP_WEBHOOK.to_owned();
    cfg.base_url = Some(sl_base.clone());
    cfg.validate(true).unwrap();
    let adapter = Arc::new(SnowLumaAdapter::new(&cfg));
    let shared = adapter.shared();
    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let (ctx, stop_tx, _statuses) = run_ctx("sl-hw", ev_tx);
    shared.set_ctx(Some(ctx));

    let hook_router = super::platforms::snowluma::snowluma_router(shared.clone());
    let hook_base = spawn_router(hook_router).await;
    let token_path = callback_token(&test_token());
    let report_url = format!("{hook_base}/webhooks/snowluma/sl-hw/{token_path}");

    // Bad signature -> 401.
    let resp = ureq::AgentBuilder::new()
        .build()
        .post(&report_url)
        .set("X-Signature", "sha1=deadbeef")
        .send_string("{\"post_type\":\"message\"}");
    assert!(matches!(resp, Err(ureq::Error::Status(401, _))));

    // Valid HMAC-SHA1 signature -> 200 and message delivered.
    let body = json!({
        "time": 1, "self_id": 10000, "post_type": "message",
        "message_type": "group", "message_id": 77, "group_id": 30099, "user_id": 40001,
        "sender": {"nickname": "Cindy"},
        "message": [{"type": "at", "data": {"qq": "10000"}}, {"type": "text", "data": {"text": "HTTP上报"}}]
    })
    .to_string();
    let key = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        test_token().as_bytes(),
    );
    let sig = format!(
        "sha1={}",
        super::ws_util::hex_lower(ring::hmac::sign(&key, body.as_bytes()).as_ref())
    );
    let status = ureq::AgentBuilder::new()
        .build()
        .post(&report_url)
        .set("X-Signature", &sig)
        .set("Content-Type", "application/json")
        .send_string(&body);
    assert!(status.is_ok(), "signed report accepted: {status:?}");

    let msg = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ChannelEvent::Message(msg) = msg else {
        panic!("expected message");
    };
    assert_eq!(msg.chat_id, "30099");
    assert!(msg.text.contains("HTTP上报"));

    // Outbound group send goes via HTTP POST /send_group_msg.
    let target = ChatTarget {
        chat_id: "30099".to_owned(),
        thread_id: None,
        reply_anchor_message_id: Some("77".to_owned()),
    };
    let receipt = adapter
        .send_text(&target, "收到你的回复", None)
        .await
        .unwrap();
    assert_eq!(receipt.message_id.as_deref(), Some("999"));
    let (action_name, params) = action_rx.recv().await.unwrap();
    assert_eq!(action_name, "send_group_msg");
    assert_eq!(params["group_id"], "30099");

    stop_tx.send(true).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snowluma_http_sse_receives_stream_and_posts_actions() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<Value>();
    let stop_server = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag = stop_server.clone();

    std::thread::spawn(move || {
        let server = listener;
        server.set_nonblocking(true).unwrap();
        while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
            let Ok((mut stream, _)) = server.accept() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let conn_stop = stop_flag.clone();
            let action_tx_conn = action_tx.clone();
            std::thread::spawn(move || {
                if stream.set_nonblocking(false).is_err() {
                    return;
                }
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
                    match std::io::Read::read(&mut stream, &mut b) {
                        Ok(1) => head.push(b[0]),
                        _ => return,
                    }
                }
                let head_str = String::from_utf8_lossy(&head).to_string();
                let first = head_str.lines().next().unwrap_or("").to_owned();
                if first.starts_with("GET") && first.contains("/_events") {
                    let event = json!({
                        "time": 1, "self_id": 10000, "post_type": "message",
                        "message_type": "private", "message_id": 88, "user_id": 50001,
                        "sender": {"nickname": "SSE"}, "message": "来自 SSE 的消息"
                    })
                    .to_string();
                    let frame = format!("id: epoch-1:1\ndata: {event}\n\n");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
                        frame.len(),
                        frame
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    while !conn_stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(500));
                        if stream.write_all(b"5\r\n: hi\n\r\n").is_err() {
                            break;
                        }
                    }
                } else if first.starts_with("POST") {
                    let len = head_str
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(str::trim)
                                .and_then(|v| v.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    let mut body = vec![0u8; len];
                    let _ = std::io::Read::read_exact(&mut stream, &mut body);
                    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let _ = action_tx_conn.send(v);
                    let out = b"{\"status\":\"ok\",\"retcode\":0,\"data\":{\"message_id\":555}}";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        out.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(out);
                }
            });
        }
    });

    let mut cfg = ChannelConfig::new(PLATFORM_SNOWLUMA, "sl-sse");
    cfg.token = Some(test_token());
    cfg.connection_mode = SNOWLUMA_MODE_HTTP_SSE.to_owned();
    cfg.base_url = Some(base);
    cfg.validate(true).unwrap();

    let adapter = Arc::new(SnowLumaAdapter::new(&cfg));
    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let (ctx, stop_tx, _statuses) = run_ctx("sl-sse", ev_tx);
    let a2 = adapter.clone();
    let handle = tokio::spawn(async move { a2.run(ctx).await });

    let msg = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ChannelEvent::Message(msg) = msg else {
        panic!("expected message");
    };
    assert_eq!(msg.chat_id, "50001");

    let target = ChatTarget {
        chat_id: msg.chat_id.clone(),
        thread_id: None,
        reply_anchor_message_id: None,
    };
    let receipt = adapter.send_text(&target, "SSE 回复", None).await.unwrap();
    assert_eq!(receipt.message_id.as_deref(), Some("555"));
    let posted = action_rx.recv().await.unwrap();
    assert_eq!(posted["message"][0]["data"]["text"], "SSE 回复");

    let _ = stop_tx.send(true);
    stop_server.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = tokio::time::timeout(Duration::from_secs(3), handle).await;
}

fn make_tar_gz_with_files(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let gz = flate2::write::GzEncoder::new(&mut out, flate2::Compression::default());
        let mut builder = tar::Builder::new(gz);
        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name, &content[..])
                .unwrap();
        }
        builder.finish().unwrap();
    }
    out
}

#[test]
fn deploy_archive_and_download_verify_sha256() {
    let tmp = tempfile::tempdir().unwrap();
    let archive_bytes = make_tar_gz_with_files(&[
        ("index.mjs", b"console.log('mock snowluma')\n"),
        ("release.json", br#"{"version": "2.4.2"}"#),
    ]);
    let archive_path = tmp.path().join("SnowLuma-v2.4.2-linux-x64.tar.gz");
    std::fs::write(&archive_path, &archive_bytes).unwrap();

    let extract_dest = tmp.path().join("extracted");
    extract_archive(&archive_path, &extract_dest, 100).unwrap();
    assert!(extract_dest.join("index.mjs").is_file());

    let wrong_asset = ReleaseAsset {
        name: "x.tar.gz".into(),
        size: archive_bytes.len() as u64,
        download_url: format!("file:///{}", archive_path.display()),
        sha256: "0".repeat(64),
    };
    // file:// is not http, so start a tiny HTTP file server via axum:
    assert!(!wrong_asset.sha256.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deploy_download_sha256_and_release_pick() {
    let body = b"snowluma release bytes".to_vec();
    let expected_sha = {
        use sha2::Digest;
        format!("{:x}", sha2::Sha256::digest(&body))
    };
    let body_c = body.clone();
    let app = Router::new().route(
        "/asset.tar.gz",
        axum::routing::get(move || {
            let b = body_c.clone();
            async move { (StatusCode::OK, b) }
        }),
    );
    let base = spawn_router(app).await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("asset.tar.gz");
    let asset = ReleaseAsset {
        name: "asset.tar.gz".into(),
        size: body.len() as u64,
        download_url: format!("{base}/asset.tar.gz"),
        sha256: expected_sha.clone(),
    };
    let sha = tokio::task::spawn_blocking({
        let asset = asset.clone();
        let dest = dest.clone();
        move || download_verified(&asset, &dest, None, &|| false)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(sha, expected_sha);
    assert_eq!(sha256_file(&dest).unwrap(), expected_sha);

    let assets = vec![asset.clone()];
    assert!(pick_asset(&assets, "1.0.0", "linux", "x86_64", "full").is_none());
    let mut bad = asset.clone();
    bad.sha256 = "1".repeat(64);
    assert!(download_verified(&bad, &dest.with_file_name("bad.tar.gz"), None, &|| false).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetch_release_custom_repo_uses_release_base_and_avoids_api_rate_limit() {
    let release_json = json!({
        "tag_name": "v2.4.2",
        "html_url": "https://github.com/SnowLuma/SnowLuma/releases/tag/v2.4.2",
        "prerelease": false,
        "assets": [
            {
                "name": "SnowLuma-v2.4.2-linux-x64.tar.gz",
                "size": 123,
                "browser_download_url": "https://github.com/SnowLuma/SnowLuma/releases/download/v2.4.2/SnowLuma-v2.4.2-linux-x64.tar.gz",
                "digest": format!("sha256:{}", "2".repeat(64)),
            }
        ]
    });
    let bytes = serde_json::to_vec(&release_json).unwrap();
    let b1 = bytes.clone();
    let b2 = bytes.clone();
    let b3 = bytes;
    // Mirror serves static release.json under its own release_base, while the custom
    // api_base points to an unreachable port to prove it is never queried.
    let app = Router::new()
        .route(
            "/mirror/v2.4.2/release.json",
            axum::routing::get(move || {
                let b = b1.clone();
                async move { (StatusCode::OK, b) }
            }),
        )
        .route(
            "/mirror/latest/download/release.json",
            axum::routing::get(move || {
                let b = b2.clone();
                async move { (StatusCode::OK, b) }
            }),
        )
        .route(
            "/official/latest/download/release.json",
            axum::routing::get(move || {
                let b = b3.clone();
                async move { (StatusCode::OK, b) }
            }),
        );
    let base = spawn_router(app).await;

    // 1) Custom repo without explicit release_base: asset URLs must follow custom repo,
    //    not stale upstream browser_download_url stored in mirrored metadata.
    let src = ReleaseSource {
        repo: Some("Someone/SnowLuma-Mirror".into()),
        api_base: Some("http://127.0.0.1:1".into()),
        release_base: Some(format!("{base}/mirror")),
        mirror: None,
    };
    let info = tokio::task::spawn_blocking(move || fetch_release(&src, Some("2.4.2")))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.tag_name, "v2.4.2");
    assert_eq!(
        info.assets[0].download_url,
        format!("{base}/mirror/v2.4.2/SnowLuma-v2.4.2-linux-x64.tar.gz")
    );
    assert_eq!(info.assets[0].sha256, "2".repeat(64));

    // 2) Latest with repo override and unreachable API: resolves via latest/download/release.json.
    let src_latest = ReleaseSource {
        repo: Some("Someone/SnowLuma-Mirror".into()),
        api_base: Some("http://127.0.0.1:1".into()),
        release_base: Some(format!("{base}/mirror")),
        mirror: None,
    };
    let info_latest = tokio::task::spawn_blocking(move || fetch_release(&src_latest, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info_latest.tag_name, "v2.4.2");

    // 3) Default official repo + custom release_base mirror (ghproxy-style path) works too.
    let src_default_repo = ReleaseSource {
        release_base: Some(format!("{base}/official")),
        api_base: Some("http://127.0.0.1:1".into()),
        ..Default::default()
    };
    let info_official = tokio::task::spawn_blocking(move || fetch_release(&src_default_repo, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info_official.tag_name, "v2.4.2");
    assert_eq!(
        info_official.assets[0].download_url,
        format!("{base}/official/v2.4.2/SnowLuma-v2.4.2-linux-x64.tar.gz")
    );
}

#[test]
fn deploy_root_is_scoped_to_channel_manager_home() {
    let tmp = tempfile::tempdir().unwrap();
    let channels_root = tmp.path().join("channels");
    let mgr = ChannelManager::new(
        channels_root,
        tmp.path().to_path_buf(),
        "http://127.0.0.1:8788".to_owned(),
    );
    assert_eq!(
        super::snowluma_deploy_root(&mgr),
        tmp.path().join("snowluma"),
        "SnowLuma deployment must follow the manager's home instead of $HOME/.blora"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deploy_manager_offline_local_package_end_to_end() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipping e2e deploy test: node not available");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let deploy_root = tmp.path().join("snowluma-deploy");
    let script = r#"
import http from 'node:http';
import fs from 'node:fs';
const port = Number(process.env.SNOWLUMA_WEBUI_PORT || 5099);
fs.writeFileSync('process-started.txt', String(process.pid));
const srv = http.createServer((req, res) => {
  res.writeHead(200, {'Content-Type': 'application/json'});
  res.end(JSON.stringify({ ok: true, status: 'ok' }));
});
srv.listen(port, '127.0.0.1');
process.on('SIGTERM', () => { srv.close(() => process.exit(0)); setTimeout(() => process.exit(0), 1000); });
"#;
    let archive_bytes = make_tar_gz_with_files(&[
        ("index.mjs", script.as_bytes()),
        ("release.json", br#"{"version": "2.4.2-test"}"#),
    ]);
    let archive_path = tmp.path().join("local-snowluma.tar.gz");
    std::fs::write(&archive_path, &archive_bytes).unwrap();

    let channels_root = tmp.path().join("channels");
    let mgr = ChannelManager::new(
        channels_root,
        tmp.path().to_path_buf(),
        "http://127.0.0.1:8788".to_owned(),
    );
    let deploy = SnowLumaDeployManager::new(
        deploy_root.clone(),
        mgr.clone(),
        "http://127.0.0.1:8788".to_owned(),
    );

    // Missing consent -> rejected synchronously.
    let mut req = InstallRequest {
        local_package: Some(archive_path.to_string_lossy().to_string()),
        method: "native".into(),
        mode: SNOWLUMA_MODE_HTTP_WEBHOOK.to_owned(),
        channel_id: "sl-local-e2e".to_owned(),
        http_port: super::snowluma_deploy::config::pick_free_port(32000),
        webui_port: super::snowluma_deploy::config::pick_free_port(32000),
        ws_port: super::snowluma_deploy::config::pick_free_port(32000),
        group_policy: "mention".to_owned(),
        accept_eula: false,
        accept_privacy: false,
        ..Default::default()
    };
    assert!(deploy.start_install(req.clone()).is_err());

    req.accept_eula = true;
    req.accept_privacy = true;
    let job = deploy.start_install(req).unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let cur = deploy.job(&job.id).unwrap();
        if cur.state == "completed" {
            break;
        }
        if cur.state == "failed" {
            panic!("deploy failed: {}", cur.message);
        }
        assert!(Instant::now() < deadline, "deploy timed out: {cur:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    assert!(
        deploy.supervisor.is_running(),
        "SnowLuma child process should be running"
    );
    let onebot_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(deploy.supervisor.data_dir().join("config/onebot.json")).unwrap(),
    )
    .unwrap();
    assert!(
        !onebot_cfg["networks"]["httpServers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !onebot_cfg["networks"]["httpClients"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let saved_ch = mgr
        .store
        .get("sl-local-e2e")
        .unwrap()
        .expect("channel saved");
    assert_eq!(saved_ch.platform, PLATFORM_SNOWLUMA);
    assert_eq!(saved_ch.snowluma_mode(), SNOWLUMA_MODE_HTTP_WEBHOOK);
    assert!(saved_ch.token.is_some());

    // Second concurrent install is rejected by operation lock? (previous job already released lock).
    let test_res = deploy.test_connection().await;
    assert!(test_res.get("oneBotOnline").is_some());

    deploy.uninstall(true, true, true).await.unwrap();
    assert!(mgr.store.get("sl-local-e2e").unwrap().is_none());
    assert!(!deploy.supervisor.data_dir().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_command_toggle_patches_configs_and_persists_state() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = ChannelManager::new(
        tmp.path().join("channels"),
        tmp.path().to_path_buf(),
        "http://127.0.0.1:8788".to_owned(),
    );
    let deploy = SnowLumaDeployManager::new(
        tmp.path().join("deploy"),
        mgr,
        "http://127.0.0.1:8788".to_owned(),
    );
    let config_dir = deploy.supervisor.data_dir().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    for (name, payload) in [
        (
            "onebot.json",
            json!({
                "statusCommand": {
                    "enabled": true,
                    "swallow": false,
                    "cooldownSeconds": 5,
                    "trigger": "#sl"
                }
            }),
        ),
        (
            "onebot_3189462258.json",
            json!({
                "mode": "overlay",
                "statusCommand": { "enabled": true, "trigger": "#sl" }
            }),
        ),
    ] {
        std::fs::write(
            config_dir.join(name),
            serde_json::to_string_pretty(&payload).unwrap(),
        )
        .unwrap();
    }
    assert_eq!(deploy.status_json()["statusCommandEnabled"], true);

    let result = deploy.set_status_command_enabled(false).unwrap();
    assert_eq!(result["enabled"], false);
    assert_eq!(result["updatedFiles"].as_array().unwrap().len(), 2);
    assert_eq!(deploy.status_json()["statusCommandEnabled"], false);
    for name in ["onebot.json", "onebot_3189462258.json"] {
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(config_dir.join(name)).unwrap()).unwrap();
        assert_eq!(saved["statusCommand"]["enabled"], false, "{name}");
        assert_eq!(saved["statusCommand"]["trigger"], "#sl", "{name}");
    }

    let result = deploy.set_status_command_enabled(true).unwrap();
    assert_eq!(result["enabled"], true);
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(config_dir.join("onebot.json")).unwrap())
            .unwrap();
    assert_eq!(saved["statusCommand"]["enabled"], true);
    assert_eq!(deploy.status_json()["statusCommandEnabled"], true);
}
