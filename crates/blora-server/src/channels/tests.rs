// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Integration tests for IM channels using local mock HTTP/WS servers and ScriptedProvider.

use super::adapter::{AdapterRunContext, ChannelAdapter, ChannelEvent, ChannelState, ChatTarget};
use super::manager::ChannelManager;
use super::platforms::feishu::ws_proto::{Frame, Header};
use super::platforms::feishu::{FeishuAdapter, api as feishu_api};
use super::platforms::wecom::WeComAdapter;
use super::platforms::weixin::{QrPoll, WeixinAdapter, poll_qr_status};
use crate::AppState;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{Request, StatusCode};
use axum::routing::{delete, get, post, put};
use base64::Engine;
use blora_model::{Completion, ToolCall};
use blora_runtime::{ProviderSource, Runtime, RuntimeConfig};
use blora_types::channels::{ChannelConfig, ChannelStore, PairingApproveOutcome};
use blora_types::{Mode, SessionId};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};
use tower::ServiceExt;
use tungstenite::Message as WsMessage;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn test_app_state(workspace: PathBuf, runtime: Arc<Runtime>) -> AppState {
    AppState {
        runtime,
        workspace,
        cancels: Arc::new(Mutex::new(HashMap::new())),
        require_auth: false,
        passport: None,
        device_attempts: Arc::new(Mutex::new(HashMap::new())),
        passport_sessions: Arc::new(Mutex::new(HashMap::new())),
        clients: Arc::new(Mutex::new(HashMap::new())),
        run_admission: Arc::new(Mutex::new(())),
        shutdown: None,
        control_token: None,
        daemon_mode: false,
        desktop_tickets: Arc::default(),
        desktop_sessions: Arc::default(),
        stopping: Arc::new(AtomicBool::new(false)),
        maintenance: Arc::new(AtomicBool::new(false)),
        maintenance_file: None,
        connector: crate::connector::ConnectorManager::from_env(false),
        network: Default::default(),
    }
}

fn scripted_runtime(
    db_path: PathBuf,
    provider: Arc<blora_model_test::ScriptedProvider>,
) -> Arc<Runtime> {
    let mut config = RuntimeConfig::legacy();
    config.provider = ProviderSource::Explicit(provider);
    let store = blora_storage::SqliteStore::open(db_path).expect("open sqlite store");
    Arc::new(Runtime::with_config(store, config))
}

async fn spawn_http_mock(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock http");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

async fn wait_until<F, Fut>(timeout: Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if cond().await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn bb_webhook_body(guid: &str, text: &str, chat_guid: &str, sender: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "type": "new-message",
        "data": {
            "guid": guid,
            "text": text,
            "isFromMe": false,
            "handle": {"address": sender},
            "chats": [{"guid": chat_guid, "style": 45}]
        }
    }))
    .unwrap()
}

// ---------------------------------------------------------------------------
// 1. BlueBubbles full E2E: pairing -> Mode::Agent run -> approval -> /approve -> /new
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BbMockState {
    webhooks: Mutex<Vec<(String, String)>>,
    deleted_webhooks: Mutex<Vec<String>>,
    next_webhook_id: AtomicUsize,
    sent: Mutex<Vec<(String, String)>>,
}

async fn bb_ping() -> Json<Value> {
    Json(json!({"status": 200, "data": "pong"}))
}

async fn bb_info() -> Json<Value> {
    Json(json!({"status": 200, "data": {"private_api": false, "helper_connected": false}}))
}

async fn bb_list_webhooks(State(s): State<Arc<BbMockState>>) -> Json<Value> {
    let list: Vec<Value> = s
        .webhooks
        .lock()
        .unwrap()
        .iter()
        .map(|(id, url)| json!({"id": id, "url": url}))
        .collect();
    Json(json!({"status": 200, "data": list}))
}

async fn bb_create_webhook(
    State(s): State<Arc<BbMockState>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let id = format!(
        "wh-{}",
        s.next_webhook_id.fetch_add(1, Ordering::SeqCst) + 1
    );
    s.webhooks.lock().unwrap().push((id.clone(), url));
    Json(json!({"status": 200, "data": {"id": id}}))
}

async fn bb_delete_webhook(
    State(s): State<Arc<BbMockState>>,
    AxumPath(id): AxumPath<String>,
) -> Json<Value> {
    s.webhooks.lock().unwrap().retain(|(wid, _)| wid != &id);
    s.deleted_webhooks.lock().unwrap().push(id.clone());
    Json(json!({"status": 200, "data": null}))
}

async fn bb_send_text(State(s): State<Arc<BbMockState>>, Json(body): Json<Value>) -> Json<Value> {
    let guid = body
        .get("chatGuid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let msg = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    s.sent.lock().unwrap().push((guid, msg));
    Json(json!({"status": 200, "data": {"guid": "sent-guid"}}))
}

fn test_bb_router(mock: Arc<BbMockState>) -> Router {
    Router::new()
        .route("/api/v1/ping", get(bb_ping))
        .route("/api/v1/server/info", get(bb_info))
        .route(
            "/api/v1/webhook",
            get(bb_list_webhooks).post(bb_create_webhook),
        )
        .route("/api/v1/webhook/{id}", delete(bb_delete_webhook))
        .route("/api/v1/message/text", post(bb_send_text))
        .fallback(|| async { Json(json!({"status": 200, "data": {}})) })
        .with_state(mock)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bluebubbles_pairing_agent_approval_and_session_commands_e2e() {
    let dir = tempfile::tempdir().unwrap();
    let ws_path = dir.path().join("ws");
    std::fs::create_dir_all(&ws_path).unwrap();

    let bb_mock = Arc::new(BbMockState::default());
    bb_mock.webhooks.lock().unwrap().push((
        "stale-1".to_owned(),
        "http://old-host/webhooks/bluebubbles/bb-1/oldtoken?password=leaked".to_owned(),
    ));
    let (mock_base, mock_task) = spawn_http_mock(test_bb_router(bb_mock.clone())).await;

    let provider = Arc::new(blora_model_test::ScriptedProvider::new());
    provider.push(Completion {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_im_write_1".to_owned(),
            name: "write_file".to_owned(),
            arguments: json!({"path": "from_im.txt", "contents": "im-approved-content"})
                .to_string(),
        }],
        finish_reason: "tool_calls".to_owned(),
        ..Completion::default()
    });
    provider.push(Completion {
        text: "IM_FINAL_REPLY_OK 文件已写入。".to_owned(),
        finish_reason: "stop".to_owned(),
        ..Completion::default()
    });

    let runtime = scripted_runtime(dir.path().join("state.sqlite"), provider);
    let mut state = test_app_state(ws_path.clone(), runtime.clone());
    state.daemon_mode = true;
    state.control_token = Some("ctl-secret-1".to_owned());

    let password = "bb-pass-123";
    let mut cfg = ChannelConfig::new("bluebubbles", "bb-1");
    cfg.enabled = true;
    cfg.server_url = Some(mock_base.clone());
    cfg.password = Some(password.to_owned());
    cfg.permission_mode = "default".to_owned();
    cfg.workspace = Some(ws_path.to_string_lossy().to_string());
    cfg.validate(true).unwrap();

    let mgr = ChannelManager::new(
        dir.path().join("channels"),
        ws_path.clone(),
        mock_base.clone(),
    );
    mgr.store.save(&cfg).unwrap();
    mgr.start_all(state.clone()).await;

    let token = super::platforms::bluebubbles::webhook_token(password);
    let expected_cb = format!("{mock_base}/webhooks/bluebubbles/bb-1/{token}");

    assert!(
        wait_until(Duration::from_secs(10), || async {
            mgr.status_info("bb-1")
                .await
                .map(|s| s.state == "online")
                .unwrap_or(false)
        })
        .await,
        "bluebubbles channel did not come online"
    );

    // Stale webhook with plaintext password removed, our callback registered.
    {
        let hooks = bb_mock.webhooks.lock().unwrap();
        assert_eq!(
            hooks.len(),
            1,
            "expected single registered webhook: {hooks:?}"
        );
        assert_eq!(hooks[0].1, expected_cb);
        assert!(!hooks[0].0.is_empty());
        let deleted = bb_mock.deleted_webhooks.lock().unwrap();
        assert!(deleted.iter().any(|id| id == "stale-1"));
    }

    // Invalid token rejected.
    let bad = mgr
        .handle_bluebubbles_webhook(
            "bb-1",
            "wrong-token",
            &bb_webhook_body("m0", "hi", "iMessage;-;+15550001", "+15550001"),
        )
        .await;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    // Unpaired user -> pairing code reply.
    let ok = mgr
        .handle_bluebubbles_webhook(
            "bb-1",
            &token,
            &bb_webhook_body("m1", "你好", "iMessage;-;+15550001", "+15550001"),
        )
        .await;
    assert_eq!(ok.status(), StatusCode::OK);

    assert!(
        wait_until(Duration::from_secs(10), || async {
            bb_mock
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|(g, m)| g == "iMessage;-;+15550001" && m.contains("配对码"))
        })
        .await,
        "pairing prompt not sent: {:?}",
        bb_mock.sent.lock().unwrap()
    );
    let code = {
        let sent = bb_mock.sent.lock().unwrap();
        let joined = sent
            .iter()
            .map(|(_, m)| m.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        joined
            .split(|c: char| !alphabet.contains(c))
            .find(|w| w.len() == 8)
            .map(str::to_owned)
            .expect("extract 8-char pairing code from replies")
    };
    let approved = mgr
        .pairing
        .approve_with_code("bb-1", &code, now_ms())
        .unwrap();
    assert!(matches!(approved, PairingApproveOutcome::Approved { .. }));

    // Approved user triggers write_file tool call -> approval prompt, file NOT yet written.
    mgr.handle_bluebubbles_webhook(
        "bb-1",
        &token,
        &bb_webhook_body(
            "m2",
            "WRITE_FILE 请写入测试文件",
            "iMessage;-;+15550001",
            "+15550001",
        ),
    )
    .await;

    assert!(
        wait_until(Duration::from_secs(15), || async {
            bb_mock
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|(_, m)| m.contains("工具调用审批") && m.contains("/approve"))
        })
        .await,
        "approval prompt not received: {:?}",
        bb_mock.sent.lock().unwrap()
    );
    assert!(
        !ws_path.join("from_im.txt").exists(),
        "write_file must not run before approval"
    );

    let session_key = "im:bb-1:dm:iMessage;-;+15550001";
    let sid_str = mgr.sessions.get(session_key).expect("session mapped");
    let sid = SessionId::parse(&sid_str).expect("valid session id");
    let projection = runtime.show_session(&sid).expect("projection");
    assert!(
        projection
            .session
            .as_ref()
            .is_some_and(|s| s.mode == Mode::Agent),
        "IM session must run in Agent mode"
    );

    // /approve command resolves pending tool approval -> run completes and sends final reply.
    mgr.handle_bluebubbles_webhook(
        "bb-1",
        &token,
        &bb_webhook_body("m3", "/approve", "iMessage;-;+15550001", "+15550001"),
    )
    .await;

    assert!(
        wait_until(Duration::from_secs(20), || async {
            bb_mock
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|(_, m)| m.contains("IM_FINAL_REPLY_OK"))
        })
        .await,
        "final reply not received: {:?}",
        bb_mock.sent.lock().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(ws_path.join("from_im.txt")).unwrap(),
        "im-approved-content"
    );

    // /status and /new control commands.
    mgr.handle_bluebubbles_webhook(
        "bb-1",
        &token,
        &bb_webhook_body("m4", "/status", "iMessage;-;+15550001", "+15550001"),
    )
    .await;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            bb_mock
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|(_, m)| m.contains("权限模式"))
        })
        .await
    );

    mgr.handle_bluebubbles_webhook(
        "bb-1",
        &token,
        &bb_webhook_body("m5", "/new", "iMessage;-;+15550001", "+15550001"),
    )
    .await;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            bb_mock
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|(_, m)| m.contains("已开始新会话"))
        })
        .await
    );
    assert!(mgr.sessions.get(session_key).is_none());

    // Graceful stop unregisters our webhook from BlueBubbles.
    tokio::time::timeout(Duration::from_secs(15), mgr.stop_all())
        .await
        .expect("stop_all timed out");
    assert!(bb_mock.webhooks.lock().unwrap().is_empty());

    mock_task.abort();
}

// ---------------------------------------------------------------------------
// 2. HTTP management auth (Bearer required in daemon mode) + webhook HMAC & body limit
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn management_api_requires_bearer_and_webhook_checks_hmac_and_body_limit() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = scripted_runtime(
        dir.path().join("state.sqlite"),
        Arc::new(blora_model_test::ScriptedProvider::new()),
    );
    let mut state = test_app_state(dir.path().to_path_buf(), runtime);
    state.daemon_mode = true;
    state.control_token = Some("ctl-tok-xyz".to_owned());

    let mut cfg = ChannelConfig::new("bluebubbles", "bb-auth");
    cfg.enabled = true;
    cfg.server_url = Some("http://127.0.0.1:59999".to_owned());
    cfg.password = Some("super-secret-password".to_owned());

    let mgr = ChannelManager::new(
        dir.path().join("channels"),
        dir.path().to_path_buf(),
        "http://127.0.0.1:9".to_owned(),
    );
    mgr.store.save(&cfg).unwrap();
    // Issue a pending pairing request without starting any workers.
    let issue = mgr
        .pairing
        .issue_or_existing(&cfg, "+15559999", None, now_ms())
        .unwrap();
    let code = match issue {
        blora_types::channels::PairingIssue::Issued { code, .. } => code,
        other => panic!("expected issued code, got {other:?}"),
    };

    let app = crate::app_routes::build(state, None, Some(mgr.clone()));

    // 1) Unauthenticated management request rejected with 401.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/channels")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2) Authorized management request returns redacted config (no plaintext password).
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/channels")
                .header("authorization", "Bearer ctl-tok-xyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let raw_str = String::from_utf8(raw.to_vec()).unwrap();
    assert!(!raw_str.contains("super-secret-password"));
    let body_json: Value = serde_json::from_str(&raw_str).unwrap();
    assert_eq!(body_json["channels"][0]["config"]["id"], json!("bb-auth"));

    // 3) Pairing approve endpoint works via HTTP and approves pending user.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/channels/pairing/approve")
                .header("authorization", "Bearer ctl-tok-xyz")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"channelId": "bb-auth", "code": code}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(mgr.pairing.is_approved("bb-auth", "+15559999"));

    // 4) Webhook without Bearer works only with valid HMAC token.
    let token = super::platforms::bluebubbles::webhook_token("super-secret-password");
    let body = bb_webhook_body("wx-ev-1", "hello", "iMessage;-;+15559999", "+15559999");
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/webhooks/bluebubbles/bb-auth/{token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("cache-control").unwrap(), "no-store");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/webhooks/bluebubbles/bb-auth/wrong-hmac")
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 5) Oversized body (>1MB) rejected.
    let big = vec![b'a'; 2 * 1024 * 1024];
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/webhooks/bluebubbles/bb-auth/{token}"))
                .header("content-type", "application/json")
                .body(Body::from(big))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

// ---------------------------------------------------------------------------
// 3. WeCom AI Bot mock WebSocket: subscribe -> callback -> passive respond with req_id
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wecom_mock_ws_subscribe_callback_and_passive_reply() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();

    let (done_tx, done_rx) = oneshot::channel::<Result<String, String>>();
    let done_slot = Arc::new(Mutex::new(Some(done_tx)));

    let server_thread = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(_) => {
                    if Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut ws = tungstenite::accept(stream).expect("ws accept");

            // 1. Subscribe handshake.
            let sub_text = loop {
                match ws.read() {
                    Ok(WsMessage::Text(t)) => break t.to_string(),
                    Ok(_) => continue,
                    Err(e) => panic!("expected subscribe frame: {e}"),
                }
            };
            let sub_v: Value = serde_json::from_str(&sub_text).unwrap();
            assert_eq!(sub_v["cmd"], json!("aibot_subscribe"));
            assert_eq!(sub_v["body"]["bot_id"], json!("bot_1"));
            assert_eq!(sub_v["body"]["secret"], json!("sec_1"));
            let sub_req = sub_v["headers"]["req_id"].as_str().unwrap().to_owned();
            ws.send(WsMessage::Text(
                json!({"headers": {"req_id": sub_req}, "errcode": 0})
                    .to_string()
                    .into(),
            ))
            .unwrap();

            // 2. Push inbound message callback.
            ws.send(WsMessage::Text(
                json!({
                    "cmd": "aibot_msg_callback",
                    "headers": {"req_id": "cb_req_99"},
                    "body": {
                        "msgid": "wc-m1",
                        "chatid": "wc_user_1",
                        "chattype": "single",
                        "msgtype": "text",
                        "text": {"content": "企微你好"},
                        "from": {"userid": "zhangsan"}
                    }
                })
                .to_string()
                .into(),
            ))
            .unwrap();

            // 3. Read outbound aibot_respond_msg and ack it.
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                match ws.read() {
                    Ok(WsMessage::Text(t)) => {
                        let v: Value = serde_json::from_str(&t).unwrap();
                        if v["cmd"] == json!("aibot_respond_msg") {
                            assert_eq!(v["headers"]["req_id"], json!("cb_req_99"));
                            assert_eq!(v["body"]["markdown"]["content"], json!("企微回复内容"));
                            ws.send(WsMessage::Text(
                                json!({"headers": {"req_id": "cb_req_99"}, "errcode": 0})
                                    .to_string()
                                    .into(),
                            ))
                            .unwrap();
                            return "ok".to_owned();
                        }
                    }
                    Ok(_) => continue,
                    Err(tungstenite::Error::Io(e))
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(e) => panic!("ws read failed: {e}"),
                }
            }
            panic!("did not receive aibot_respond_msg in time");
        }));
        if let Ok(mut sender) = done_slot.lock() {
            if let Some(tx) = sender.take() {
                let _ = tx.send(match result {
                    Ok(s) => Ok(s),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                            .unwrap_or_else(|| "mock thread panicked".to_owned());
                        Err(msg)
                    }
                });
            }
        }
    });

    let mut cfg = ChannelConfig::new("wecom", "wc-1");
    cfg.bot_id = Some("bot_1".to_owned());
    cfg.secret = Some("sec_1".to_owned());
    cfg.websocket_url = Some(format!("ws://127.0.0.1:{ws_port}"));

    let adapter = Arc::new(WeComAdapter::new(&cfg));
    let (in_tx, mut in_rx) = mpsc::channel::<ChannelEvent>(16);
    let (stop_tx, stop_rx) = watch::channel(false);
    let run_handle = {
        let adapter = adapter.clone();
        tokio::spawn(async move {
            adapter
                .run(AdapterRunContext {
                    channel_id: "wc-1".to_owned(),
                    daemon_base: "http://127.0.0.1:9".to_owned(),
                    inbound: in_tx,
                    stop: stop_rx,
                    status: Arc::new(|_: ChannelState, _: Option<String>| {}),
                })
                .await
        })
    };

    let msg = tokio::time::timeout(Duration::from_secs(10), in_rx.recv())
        .await
        .expect("timed out waiting for wecom inbound")
        .expect("channel closed");
    let ChannelEvent::Message(msg) = msg else {
        panic!("expected Message event");
    };
    assert_eq!(msg.text, "企微你好");
    assert_eq!(msg.chat_id, "wc_user_1");
    assert_eq!(msg.reply_to_message_id.as_deref(), Some("cb_req_99"));

    let receipt = adapter
        .send_text(&msg.target(), "企微回复内容", None)
        .await
        .expect("send_text succeeded");
    assert_eq!(receipt.message_id.as_deref(), Some("cb_req_99"));

    let server_res = tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .expect("server mock timeout")
        .expect("done channel")
        .expect("mock server assertions failed");
    assert_eq!(server_res, "ok");

    stop_tx.send(true).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), run_handle).await;
    let _ = server_thread.join();
}

// ---------------------------------------------------------------------------
// 4. Feishu mock REST + WS: bootstrap -> event ACK -> card ACK data -> reply fallback & edit
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FeishuMockState {
    token_calls: AtomicUsize,
    replies: Mutex<Vec<(String, Value)>>,
    creates: Mutex<Vec<Value>>,
    updates: Mutex<Vec<(String, Value)>>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn feishu_mock_rest_ws_event_card_ack_and_reply_fallback() {
    // Bind WS listener first so HTTP bootstrap can return its port.
    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    ws_listener.set_nonblocking(true).unwrap();

    let fs_state = Arc::new(FeishuMockState::default());

    let token_route_state = fs_state.clone();
    let app = Router::new()
        .route(
            "/callback/ws/endpoint",
            post(move || {
                let url = format!("ws://127.0.0.1:{ws_port}/ws?device_id=dev1&service_id=42");
                async move {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "URL": url,
                            "ClientConfig": {"PingInterval": 2, "ReconnectInterval": 1, "ReconnectNonce": 1}
                        }
                    }))
                }
            }),
        )
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(move || {
                let st = token_route_state.clone();
                async move {
                    st.token_calls.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"code": 0, "tenant_access_token": "tok-feishu-1", "expire": 7200}))
                }
            }),
        )
        .route(
            "/open-apis/bot/v3/info",
            get(|| async {
                Json(json!({"code": 0, "bot": {"open_id": "ou_bot_self", "app_name": "BloraBot"}}))
            }),
        )
        .route(
            "/open-apis/im/v1/messages/{mid}/reply",
            post(
                |State(st): State<Arc<FeishuMockState>>, AxumPath(mid): AxumPath<String>, Json(body): Json<Value>| async move {
                    st.replies.lock().unwrap().push((mid.clone(), body));
                    if mid == "om_missing_anchor" {
                        Json(json!({"code": 99992354, "msg": "message not exist"}))
                    } else {
                        Json(json!({"code": 0, "data": {"message_id": "om_reply_new_1"}}))
                    }
                },
            ),
        )
        .route(
            "/open-apis/im/v1/messages",
            post(
                |State(st): State<Arc<FeishuMockState>>, Query(q): Query<HashMap<String, String>>, Json(body): Json<Value>| async move {
                    let mut rec = body;
                    rec["query_receive_id_type"] = json!(q.get("receive_id_type").cloned().unwrap_or_default());
                    st.creates.lock().unwrap().push(rec);
                    Json(json!({"code": 0, "data": {"message_id": "om_create_1"}}))
                },
            ),
        )
        .route(
            "/open-apis/im/v1/messages/{mid}",
            put(
                |State(st): State<Arc<FeishuMockState>>, AxumPath(mid): AxumPath<String>, Json(body): Json<Value>| async move {
                    st.updates.lock().unwrap().push((mid, body));
                    Json(json!({"code": 0}))
                },
            ),
        )
        .with_state(fs_state.clone());
    let (http_base, http_task) = spawn_http_mock(app).await;

    let (ws_done_tx, ws_done_rx) = oneshot::channel::<Result<(), String>>();
    let ws_done_slot = Arc::new(Mutex::new(Some(ws_done_tx)));

    let ws_thread = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match ws_listener.accept() {
                Ok((s, _)) => break s,
                _ => {
                    if Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut ws = tungstenite::accept(stream).expect("feishu ws accept");

            let event_body = json!({
                "schema": "2.0",
                "header": {"event_id": "ev_1", "event_type": "im.message.receive_v1"},
                "event": {
                    "sender": {"sender_type": "user", "sender_id": {"open_id": "ou_user_1"}},
                    "message": {
                        "message_id": "om_inbound_1",
                        "chat_id": "oc_chat_1",
                        "chat_type": "p2p",
                        "message_type": "text",
                        "content": "{\"text\":\"你好飞书\"}"
                    }
                }
            });
            let event_frame = Frame {
                seq_id: 123,
                log_id: 456,
                service: 42,
                method: 1,
                headers: vec![
                    Header {
                        key: "type".into(),
                        value: "event".into(),
                    },
                    Header {
                        key: "message_id".into(),
                        value: "m-frame-1".into(),
                    },
                    Header {
                        key: "sum".into(),
                        value: "1".into(),
                    },
                    Header {
                        key: "seq".into(),
                        value: "0".into(),
                    },
                ],
                payload: serde_json::to_vec(&event_body).unwrap(),
                ..Frame::default()
            };
            ws.send(WsMessage::Binary(event_frame.encode().into()))
                .unwrap();

            // Wait for ACK for seq_id=123 (respond to control ping along the way).
            let ack1 = read_until_ack(&mut ws, 123).expect("ack for event 123");
            let payload: Value = serde_json::from_slice(&ack1.payload).unwrap();
            assert_eq!(payload["code"], json!(200));
            assert!(payload.get("data").is_none());

            // Push card action trigger.
            let card_body = json!({
                "open_message_id": "om_card_msg",
                "operator": {"open_id": "ou_user_1"},
                "action": {
                    "value": {"action": "approval", "approval_id": "appr_card_1", "allow": true}
                }
            });
            let card_frame = Frame {
                seq_id: 124,
                log_id: 457,
                service: 42,
                method: 1,
                headers: vec![Header {
                    key: "type".into(),
                    value: "card".into(),
                }],
                payload: serde_json::to_vec(&card_body).unwrap(),
                ..Frame::default()
            };
            ws.send(WsMessage::Binary(card_frame.encode().into()))
                .unwrap();

            let ack2 = read_until_ack(&mut ws, 124).expect("ack for card 124");
            let payload2: Value = serde_json::from_slice(&ack2.payload).unwrap();
            assert_eq!(payload2["code"], json!(200));
            let b64 = payload2["data"]
                .as_str()
                .expect("base64 card response data");
            let decoded_bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .expect("base64 decode");
            let inner: Value = serde_json::from_slice(&decoded_bytes).unwrap();
            assert_eq!(inner["toast"]["type"], json!("success"));
            assert_eq!(inner["card"]["type"], json!("raw"));
        }));
        if let Some(sender) = ws_done_slot.lock().unwrap().take() {
            let _ = sender.send(match result {
                Ok(()) => Ok(()),
                Err(payload) => Err(payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "feishu ws mock panicked".to_owned())),
            });
        }
        // Close connection after notifying test; test sets stop immediately.
    });

    let mut cfg = ChannelConfig::new("feishu", "fs-1");
    cfg.app_id = Some("cli_mock_feishu".to_owned());
    cfg.app_secret = Some("app_secret_mock".to_owned());
    let adapter = Arc::new(FeishuAdapter::new_with_domain_base(&cfg, &http_base));

    let (in_tx, mut in_rx) = mpsc::channel::<ChannelEvent>(16);
    let (stop_tx, stop_rx) = watch::channel(false);
    let run_handle = {
        let adapter = adapter.clone();
        tokio::spawn(async move {
            adapter
                .run(AdapterRunContext {
                    channel_id: "fs-1".to_owned(),
                    daemon_base: http_base.clone(),
                    inbound: in_tx,
                    stop: stop_rx,
                    status: Arc::new(|_: ChannelState, _: Option<String>| {}),
                })
                .await
        })
    };

    let ev1 = tokio::time::timeout(Duration::from_secs(10), in_rx.recv())
        .await
        .expect("timeout waiting feishu message")
        .expect("inbound closed");
    let ChannelEvent::Message(msg) = ev1 else {
        panic!("expected message event, got {ev1:?}");
    };
    assert_eq!(msg.text, "你好飞书");
    assert_eq!(msg.chat_id, "oc_chat_1");
    assert_eq!(msg.user_id, "ou_user_1");

    let ev2 = tokio::time::timeout(Duration::from_secs(10), in_rx.recv())
        .await
        .expect("timeout waiting feishu approval decision")
        .expect("inbound closed");
    let ChannelEvent::ApprovalDecision {
        approval_id,
        user_id,
        allow,
        ..
    } = ev2
    else {
        panic!("expected ApprovalDecision event, got {ev2:?}");
    };
    assert_eq!(approval_id, "appr_card_1");
    assert_eq!(user_id, "ou_user_1");
    assert!(allow);

    tokio::time::timeout(Duration::from_secs(5), ws_done_rx)
        .await
        .expect("ws mock timeout")
        .expect("ws done channel")
        .expect("ws mock assertion failed");
    ws_thread.join().unwrap();

    // REST reply fallback on missing anchor (99992354) -> create.
    let target_missing = ChatTarget {
        chat_id: "oc_chat_1".to_owned(),
        thread_id: None,
        reply_anchor_message_id: Some("om_missing_anchor".to_owned()),
    };
    let receipt = adapter
        .send_text(&target_missing, "纯文本回复测试", None)
        .await
        .expect("send_text with missing anchor falls back to create");
    assert_eq!(receipt.message_id.as_deref(), Some("om_create_1"));

    {
        let replies = fs_state.replies.lock().unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, "om_missing_anchor");
        let creates = fs_state.creates.lock().unwrap();
        assert_eq!(creates.len(), 1);
        assert_eq!(creates[0]["receive_id"], json!("oc_chat_1"));
        assert_eq!(creates[0]["query_receive_id_type"], json!("chat_id"));
        assert_eq!(creates[0]["msg_type"], json!("text"));
    }

    // Markdown -> post reply to valid anchor.
    let target_ok = ChatTarget {
        chat_id: "oc_chat_1".to_owned(),
        thread_id: None,
        reply_anchor_message_id: Some("om_valid_anchor".to_owned()),
    };
    adapter
        .send_text(&target_ok, "**加粗** 内容", None)
        .await
        .expect("markdown post reply");
    {
        let replies = fs_state.replies.lock().unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[1].0, "om_valid_anchor");
        assert_eq!(replies[1].1["msg_type"], json!("post"));
    }

    // edit_text -> PUT /open-apis/im/v1/messages/{mid}
    adapter
        .edit_text(&target_ok, "om_reply_new_1", "更新后的文本", true)
        .await
        .expect("edit_text succeeds");
    {
        let updates = fs_state.updates.lock().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, "om_reply_new_1");
    }

    // tenant_access_token cached across all REST calls.
    assert_eq!(fs_state.token_calls.load(Ordering::SeqCst), 1);

    stop_tx.send(true).unwrap();
    let run_res = tokio::time::timeout(Duration::from_secs(5), run_handle).await;
    assert!(run_res.is_ok(), "feishu run loop should stop promptly");
    http_task.abort();
}

fn read_until_ack<S: std::io::Read + std::io::Write>(
    ws: &mut tungstenite::WebSocket<S>,
    seq_id: u64,
) -> Option<Frame> {
    loop {
        match ws.read() {
            Ok(WsMessage::Binary(bytes)) => {
                let frame = Frame::decode(&bytes).ok()?;
                if frame.seq_id == seq_id && frame.method == 1 {
                    return Some(frame);
                }
            }
            Ok(WsMessage::Ping(b)) => {
                let _ = ws.send(WsMessage::Pong(b));
            }
            Ok(_) => continue,
            Err(_) => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Feishu onboarding mock: init/begin/poll state machine & lark brand detection
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn feishu_onboarding_mock_begin_poll_and_lark_domain() {
    let polls = Arc::new(AtomicUsize::new(0));
    let actions = Arc::new(Mutex::new(Vec::<String>::new()));
    type OnboardState = (Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>);
    let app = Router::new()
        .route(
            "/oauth/v1/app/registration",
            post(
                |State((polls, actions)): State<OnboardState>, body: String| async move {
                    let action = body
                        .split('&')
                        .find_map(|kv| kv.strip_prefix("action="))
                        .unwrap_or("")
                        .to_owned();
                    actions.lock().unwrap().push(action.clone());
                    match action.as_str() {
                        "init" => Json(json!({"code": 0})),
                        "begin" => Json(json!({
                            "code": 0,
                            "data": {
                                "device_code": "dc-mock-123",
                                "verification_uri_complete": "https://accounts.feishu.cn/page?confirm=xyz",
                                "interval": 2,
                                "expire_in": 300
                            }
                        })),
                        "poll" => {
                            let n = polls.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                Json(json!({"error": "authorization_pending"}))
                            } else {
                                Json(json!({
                                    "client_id": "cli_lark_app",
                                    "client_secret": "secret_lark_val",
                                    "user_info": {"tenant_brand": "lark", "open_id": "ou_owner_1"}
                                }))
                            }
                        }
                        _ => Json(json!({"error": "invalid_action"})),
                    }
                },
            ),
        )
        .with_state((polls, actions.clone()));
    let (base, handle) = spawn_http_mock(app).await;

    let base_c = base.clone();
    let begin = tokio::task::spawn_blocking(move || feishu_api::onboard_begin(&base_c))
        .await
        .unwrap()
        .expect("onboard_begin ok");
    assert_eq!(begin.device_code, "dc-mock-123");
    assert_eq!(
        begin.verification_url,
        "https://accounts.feishu.cn/page?confirm=xyz"
    );
    assert_eq!(begin.interval_secs, 2);
    assert_eq!(begin.expire_secs, 300);

    let base_c = base.clone();
    let p1 = tokio::task::spawn_blocking(move || feishu_api::onboard_poll(&base_c, "dc-mock-123"))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(p1, feishu_api::OnboardPoll::Pending));

    let p2 = tokio::task::spawn_blocking(move || feishu_api::onboard_poll(&base, "dc-mock-123"))
        .await
        .unwrap()
        .unwrap();
    match p2 {
        feishu_api::OnboardPoll::Confirmed {
            app_id,
            app_secret,
            domain,
            open_id,
        } => {
            assert_eq!(app_id, "cli_lark_app");
            assert_eq!(app_secret, "secret_lark_val");
            assert_eq!(domain, "lark");
            assert_eq!(open_id.as_deref(), Some("ou_owner_1"));
        }
        feishu_api::OnboardPoll::Pending => panic!("expected Confirmed on second poll"),
    }

    assert_eq!(
        actions.lock().unwrap().as_slice(),
        ["init", "begin", "poll", "poll"]
    );
    handle.abort();
}

// ---------------------------------------------------------------------------
// 6. Weixin mock: context_token -14 fallback & cleanup, QR status state machine
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn weixin_mock_context_token_fallback_and_qr_states() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(ChannelStore::new(dir.path().join("channels")));

    #[derive(Default)]
    struct WxMock {
        sent: Mutex<Vec<Value>>,
        headers_ok: Mutex<bool>,
    }
    let wx = Arc::new(WxMock::default());

    let app = Router::new()
        .route(
            "/ilink/bot/sendmessage",
            post(
                |State(wx): State<Arc<WxMock>>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let auth_type = headers
                        .get("authorizationtype")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let uin = headers.get("x-wechat-uin").is_some();
                    *wx.headers_ok.lock().unwrap() |=
                        auth == "Bearer wx-bot-token" && auth_type == "ilink_bot_token" && uin;
                    wx.sent.lock().unwrap().push(body.clone());
                    if body.pointer("/msg/context_token").is_some() {
                        Json(json!({"ret": -14, "errmsg": "context expired"}))
                    } else {
                        Json(json!({"ret": 0}))
                    }
                },
            ),
        )
        .route(
            "/ilink/bot/get_qrcode_status",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let token = q.get("qrcode").map(String::as_str).unwrap_or("");
                match token {
                    "qr-wait" => Json(json!({"status": "wait"})),
                    "qr-scanned" => Json(json!({"status": "scaned"})),
                    "qr-redirect" => Json(json!({
                        "status": "scaned_but_redirect",
                        "redirect_host": "https://redirect-sh01.weixin.qq.com"
                    })),
                    "qr-expired" => Json(json!({"status": "expired"})),
                    "qr-confirmed" => Json(json!({
                        "status": "confirmed",
                        "ilink_bot_id": "bot_acct_1",
                        "bot_token": "fresh_bot_token",
                        "baseurl": "https://ilinkai.weixin.qq.com",
                        "ilink_user_id": "wx_owner_99"
                    })),
                    _ => Json(json!({"status": "wait"})),
                }
            }),
        )
        .with_state(wx.clone());
    let (base, http_task) = spawn_http_mock(app).await;

    // Seed persisted context token before adapter construction.
    let mut seed = HashMap::new();
    seed.insert("wx_user_1".to_owned(), "stale-ctx-token".to_owned());
    store.save_state("wx-1", "ctx-tokens", &seed).unwrap();

    let mut cfg = ChannelConfig::new("weixin", "wx-1");
    cfg.account_id = Some("wx_bot_acct".to_owned());
    cfg.token = Some("wx-bot-token".to_owned());
    cfg.base_url = Some(base.clone());

    let adapter = WeixinAdapter::new(&cfg, store.clone());
    let target = ChatTarget {
        chat_id: "wx_user_1".to_owned(),
        thread_id: None,
        reply_anchor_message_id: None,
    };
    adapter
        .send_text(&target, "微信第一条测试", None)
        .await
        .expect("weixin send_text fallback should succeed");

    {
        let sent = wx.sent.lock().unwrap();
        assert_eq!(
            sent.len(),
            2,
            "expected initial send + fallback retry: {sent:?}"
        );
        assert_eq!(sent[0]["msg"]["context_token"], json!("stale-ctx-token"));
        assert!(sent[1]["msg"].get("context_token").is_none());
        assert_eq!(sent[0]["msg"]["to_user_id"], json!("wx_user_1"));
        assert_eq!(sent[0]["base_info"]["channel_version"], json!("2.2.0"));
    }
    assert!(*wx.headers_ok.lock().unwrap());
    let persisted: HashMap<String, String> = store
        .load_state("wx-1", "ctx-tokens")
        .unwrap()
        .unwrap_or_default();
    assert!(!persisted.contains_key("wx_user_1"));

    // QR status polling states.
    let base_for_qr = base.clone();
    let qr_results = tokio::task::spawn_blocking(move || {
        vec![
            poll_qr_status(&base_for_qr, "qr-wait").unwrap(),
            poll_qr_status(&base_for_qr, "qr-scanned").unwrap(),
            poll_qr_status(&base_for_qr, "qr-redirect").unwrap(),
            poll_qr_status(&base_for_qr, "qr-expired").unwrap(),
            poll_qr_status(&base_for_qr, "qr-confirmed").unwrap(),
        ]
    })
    .await
    .unwrap();
    assert!(matches!(qr_results[0].0, QrPoll::Wait));
    assert!(matches!(qr_results[1].0, QrPoll::Scanned));
    assert!(matches!(qr_results[2].0, QrPoll::Scanned));
    assert_eq!(qr_results[2].1, "https://redirect-sh01.weixin.qq.com");
    assert!(matches!(qr_results[3].0, QrPoll::Expired));
    match &qr_results[4].0 {
        QrPoll::Confirmed {
            account_id,
            token,
            user_id,
            ..
        } => {
            assert_eq!(account_id, "bot_acct_1");
            assert_eq!(token, "fresh_bot_token");
            assert_eq!(user_id.as_deref(), Some("wx_owner_99"));
        }
        _ => panic!("expected QrPoll::Confirmed"),
    }

    http_task.abort();
}

#[tokio::test]
async fn web_settings_static_assets_are_served_and_linked_in_index() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = scripted_runtime(
        dir.path().join("state.sqlite"),
        Arc::new(blora_model_test::ScriptedProvider::new()),
    );
    let state = test_app_state(dir.path().to_path_buf(), runtime);
    let app = crate::app_routes::build(state, None, None);

    let js = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ba-settings.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(js.status(), StatusCode::OK);
    let js_body = String::from_utf8(
        to_bytes(js.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(js_body.contains("window.BloraSettings"));

    let css = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ba-settings.css")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(css.status(), StatusCode::OK);

    let index = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(index.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(index.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("/ba-settings.js"));
    assert!(html.contains("/ba-settings.css"));
    assert!(html.contains("id=\"baSettingsBtn\""));
}
