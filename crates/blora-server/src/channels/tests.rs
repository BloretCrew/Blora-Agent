// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Integration tests for IM channels using local mock HTTP/WS servers and ScriptedProvider.

use super::adapter::{
    AdapterRunContext, ChannelAdapter, ChannelEvent, ChannelState, ChatTarget, SendOptions,
};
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
use blora_types::channels::{
    ChannelConfig, ChannelStore, GroupSettingsPatch, PairingApproveOutcome,
};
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

/// Extract user-visible text from either plain `content` or Markdown `markdown.content`.
fn body_text(body: &Value) -> String {
    body.get("content")
        .and_then(Value::as_str)
        .or_else(|| {
            body.get("markdown")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_owned()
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
            stream.set_nonblocking(false).unwrap();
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
                    permissions: Arc::new(|_, _| {}),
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
            stream.set_nonblocking(false).unwrap();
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
                    permissions: Arc::new(|_, _| {}),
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

    let group_js = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ba-group.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(group_js.status(), StatusCode::OK);
    let group_js_body = String::from_utf8(
        to_bytes(group_js.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(group_js_body.contains("window.BloraGroup"));
    let group_css = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ba-group.css")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(group_css.status(), StatusCode::OK);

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
    assert!(html.contains("/ba-group.js"));
    assert!(html.contains("/ba-group.css"));
    assert!(html.contains("data-open-settings"));
}

// ---------------------------------------------------------------------------
// QQ 官方开放平台机器人（mock WS 网关 + mock REST OpenAPI）
// ---------------------------------------------------------------------------

struct QqWsMockHandle {
    commands: std::sync::mpsc::Sender<WsMessage>,
    stop: Arc<AtomicBool>,
    identifies: Arc<Mutex<Vec<Value>>>,
    heartbeats: Arc<AtomicUsize>,
    join: Option<std::thread::JoinHandle<()>>,
}

fn start_qq_ws_mock(ws_listener: std::net::TcpListener) -> QqWsMockHandle {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<WsMessage>();
    let stop = Arc::new(AtomicBool::new(false));
    let identifies = Arc::new(Mutex::new(Vec::new()));
    let heartbeats = Arc::new(AtomicUsize::new(0));

    let stop_c = stop.clone();
    let ids_c = identifies.clone();
    let hbs_c = heartbeats.clone();
    let join = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        let stream = loop {
            match ws_listener.accept() {
                Ok((s, _)) => break Some(s),
                Err(_) => {
                    if stop_c.load(Ordering::SeqCst) || Instant::now() > deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        let Some(stream) = stream else { return };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let Ok(mut ws) = tungstenite::accept(stream) else {
            return;
        };
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(60)))
            .unwrap();
        let _ = ws.send(WsMessage::Text(
            json!({"op": 10, "d": {"heartbeat_interval": 30000}})
                .to_string()
                .into(),
        ));

        while !stop_c.load(Ordering::SeqCst) {
            while let Ok(cmd) = cmd_rx.try_recv() {
                if ws.send(cmd).is_err() {
                    return;
                }
            }
            match ws.read() {
                Ok(WsMessage::Text(t)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        let op = v.get("op").and_then(Value::as_i64).unwrap_or(-1);
                        if op == 2 || op == 6 {
                            ids_c.lock().unwrap().push(v);
                            let reply = if op == 2 {
                                json!({"op":0,"s":1,"t":"READY","d":{"version":1,"session_id":"qq-sess-1","user":{"id":"bot1","bot":true},"shard":[0,1]}})
                            } else {
                                json!({"op":0,"s":2,"t":"RESUMED","d":""})
                            };
                            let _ = ws.send(WsMessage::Text(reply.to_string().into()));
                        } else if op == 1 {
                            hbs_c.fetch_add(1, Ordering::SeqCst);
                            let _ = ws.send(WsMessage::Text(json!({"op":11}).to_string().into()));
                        }
                    }
                }
                Ok(WsMessage::Close(_)) => break,
                Err(tungstenite::Error::Io(ref e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
                _ => {}
            }
        }
        let _ = ws.close(None);
    });

    QqWsMockHandle {
        commands: cmd_tx,
        stop,
        identifies,
        heartbeats,
        join: Some(join),
    }
}

impl Drop for QqWsMockHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl QqWsMockHandle {
    fn push_dispatch(&self, seq: i64, event_type: &str, d: Value) {
        self.commands
            .send(WsMessage::Text(
                json!({"op": 0, "s": seq, "t": event_type, "d": d})
                    .to_string()
                    .into(),
            ))
            .unwrap();
    }
}

struct QqWsIntentMockHandle {
    stop: Arc<AtomicBool>,
    identifies: Arc<Mutex<Vec<Value>>>,
    pending_dispatches: Arc<Mutex<Vec<(i64, String, Value)>>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl QqWsIntentMockHandle {
    fn push_dispatch(&self, seq: i64, event: &str, data: Value) {
        self.pending_dispatches
            .lock()
            .unwrap()
            .push((seq, event.to_owned(), data));
    }
}

/// Multi-connection mock gateway that rejects Identify requests containing any
/// intent outside `allowed_intents` with close code 4014.
fn start_qq_ws_intent_mock(
    ws_listener: std::net::TcpListener,
    allowed_intents: u64,
) -> QqWsIntentMockHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let identifies = Arc::new(Mutex::new(Vec::new()));
    let pending_dispatches = Arc::new(Mutex::new(Vec::new()));
    let stop_c = stop.clone();
    let ids_c = identifies.clone();
    let pending_c = pending_dispatches.clone();
    let join = std::thread::spawn(move || {
        ws_listener
            .set_nonblocking(true)
            .expect("set ws listener nonblocking");
        while !stop_c.load(Ordering::SeqCst) {
            match ws_listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_nonblocking(false)
                        .expect("set ws stream blocking");
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    let Ok(mut ws) = tungstenite::accept(stream) else {
                        continue;
                    };
                    ws.get_ref()
                        .set_read_timeout(Some(Duration::from_millis(60)))
                        .unwrap();
                    let _ = ws.send(WsMessage::Text(
                        json!({"op": 10, "d": {"heartbeat_interval": 30000}})
                            .to_string()
                            .into(),
                    ));
                    let mut ready = false;
                    while !stop_c.load(Ordering::SeqCst) {
                        if ready {
                            let batch: Vec<(i64, String, Value)> =
                                std::mem::take(&mut *pending_c.lock().unwrap());
                            for (seq, event, data) in batch {
                                let _ = ws.send(WsMessage::Text(
                                    json!({"op": 0, "s": seq, "t": event, "d": data})
                                        .to_string()
                                        .into(),
                                ));
                            }
                        }
                        match ws.read() {
                            Ok(WsMessage::Text(t)) => {
                                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                                    let op = v.get("op").and_then(Value::as_i64).unwrap_or(-1);
                                    if op == 2 {
                                        ids_c.lock().unwrap().push(v.clone());
                                        let intents = v
                                            .pointer("/d/intents")
                                            .and_then(Value::as_u64)
                                            .unwrap_or(0);
                                        if intents & !allowed_intents != 0 {
                                            let _ = ws.send(WsMessage::Close(Some(
                                                tungstenite::protocol::CloseFrame {
                                                    code: 4014.into(),
                                                    reason: "intent no permission".into(),
                                                },
                                            )));
                                            break;
                                        }
                                        let _ = ws.send(WsMessage::Text(
                                            json!({
                                                "op": 0, "s": 1, "t": "READY",
                                                "d": {
                                                    "version": 1,
                                                    "session_id": "qq-sess-intent",
                                                    "user": {"id": "bot1", "bot": true},
                                                    "shard": [0, 1]
                                                }
                                            })
                                            .to_string()
                                            .into(),
                                        ));
                                        ready = true;
                                    } else if op == 1 {
                                        let _ = ws.send(WsMessage::Text(
                                            json!({"op": 11}).to_string().into(),
                                        ));
                                    }
                                }
                            }
                            Ok(WsMessage::Close(_)) => break,
                            Err(tungstenite::Error::Io(ref e))
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                                ) => {}
                            Err(_) => break,
                            _ => {}
                        }
                    }
                    let _ = ws.close(None);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    if stop_c.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    });
    QqWsIntentMockHandle {
        stop,
        identifies,
        pending_dispatches,
        join: Some(join),
    }
}

impl Drop for QqWsIntentMockHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

struct QqMockHttpState {
    token_calls: AtomicUsize,
    gateway_calls: AtomicUsize,
    group_sends: Mutex<Vec<(String, String, Value)>>, // (group_openid, Authorization, body)
    user_sends: Mutex<Vec<(String, String, Value)>>,  // (user_openid, Authorization, body)
    interaction_acks: Mutex<Vec<(String, String, Value)>>, // (interaction_id, Authorization, body)
    group_uploads: Mutex<Vec<(String, Value)>>,       // (group_openid, body)
}

fn qq_mock_router(st: Arc<QqMockHttpState>, ws_port: u16) -> Router {
    let token_route_state = st.clone();
    let gateway_route_state = st.clone();
    Router::new()
        .route(
            "/app/getAppAccessToken",
            post(move || {
                let st = token_route_state.clone();
                async move {
                    let n = st.token_calls.fetch_add(1, Ordering::SeqCst) + 1;
                    // 官方文档 expires_in 示例为字符串 "7200"，这里特意用字符串测试兼容性。
                    Json(json!({"access_token": format!("tok-{n}"), "expires_in": "7200"}))
                }
            }),
        )
        .route(
            "/gateway",
            get(move || {
                let st = gateway_route_state.clone();
                async move {
                    st.gateway_calls.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"url": format!("ws://127.0.0.1:{ws_port}/websocket/")}))
                }
            }),
        )
        .route(
            "/v2/groups/{gid}/info",
            get(|AxumPath(gid): AxumPath<String>| async move {
                Json(json!({
                    "group_name": format!("测试群-{gid}"),
                    "group_member_num": 42,
                    "owner_openid": "OWNER_1"
                }))
            }),
        )
        .route(
            "/v2/groups/{gid}/bot_state",
            get(|AxumPath(gid): AxumPath<String>| async move {
                if gid.starts_with("G_NOMEM") {
                    return Json(json!({
                        "err_code": 11253,
                        "message": "应用无接口访问权限"
                    }));
                }
                Json(json!({
                    "member_openid": "BOT_OPEN_1",
                    "joined_at": "2026-12-01T00:00:00+08:00",
                    "allow_proactive_msg": !gid.starts_with("G_NOACT"),
                    "recv_msg_setting": if gid.starts_with("G_MENTION") { "only_mention" } else { "all" },
                    "member_role": if gid.starts_with("G_ADMIN") { "admin" } else { "member" },
                    "admin_permissions": [
                        {"permission": "remove_member", "group_authorized": gid.starts_with("G_ADMIN")},
                        {"permission": "recall_others_message", "group_authorized": false},
                        {"permission": "at_all_members", "group_authorized": false}
                    ]
                }))
            }),
        )
        .route(
            "/v2/groups/{gid}/messages",
            post(
                |State(st): State<Arc<QqMockHttpState>>,
                 AxumPath(gid): AxumPath<String>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    st.group_sends
                        .lock()
                        .unwrap()
                        .push((gid.clone(), auth.clone(), body.clone()));
                    let mid = body.get("msg_id").and_then(Value::as_str).unwrap_or("");
                    if auth == "QQBot tok-1" {
                        return Json(
                            json!({"err_code": 40011027, "message": "AccessToken 无效或过期"}),
                        );
                    }
                    if mid == "expired_anchor" {
                        return Json(
                            json!({"err_code": 40034005, "message": "回复消息msg_id已过期"}),
                        );
                    }
                    Json(json!({"id": "qq-out-group-1", "timestamp": "2026-12-27T12:00:00+08:00"}))
                },
            ),
        )
        .route(
            "/v2/groups/{gid}/files",
            post(
                |State(st): State<Arc<QqMockHttpState>>,
                 AxumPath(gid): AxumPath<String>,
                 Json(body): Json<Value>| async move {
                    st.group_uploads.lock().unwrap().push((gid, body));
                    Json(json!({"file_info": "FI_MOCK_1", "file_uuid": "FU_MOCK_1"}))
                },
            ),
        )
        .route(
            "/v2/users/{uid}/messages",
            post(
                |State(st): State<Arc<QqMockHttpState>>,
                 AxumPath(uid): AxumPath<String>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    st.user_sends
                        .lock()
                        .unwrap()
                        .push((uid.clone(), auth, body));
                    Json(json!({"id": "qq-out-user-1", "timestamp": "2026-12-27T12:00:00+08:00"}))
                },
            ),
        )
        .route(
            "/interactions/{iid}",
            put(
                |State(st): State<Arc<QqMockHttpState>>,
                 AxumPath(iid): AxumPath<String>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    st.interaction_acks.lock().unwrap().push((iid, auth, body));
                    Json(json!({}))
                },
            ),
        )
        .with_state(st)
}

#[tokio::test]
async fn qq_official_ws_gateway_token_refresh_and_msg_seq_idempotency() {
    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();

    let http_state = Arc::new(QqMockHttpState {
        token_calls: AtomicUsize::new(0),
        gateway_calls: AtomicUsize::new(0),
        group_sends: Mutex::new(Vec::new()),
        user_sends: Mutex::new(Vec::new()),
        interaction_acks: Mutex::new(Vec::new()),
        group_uploads: Mutex::new(Vec::new()),
    });
    let (http_base, http_task) = spawn_http_mock(qq_mock_router(http_state.clone(), ws_port)).await;
    let mut ws_mock = start_qq_ws_mock(ws_listener);

    let mut cfg = ChannelConfig::new("qq", "qq-proto");
    cfg.enabled = true;
    cfg.app_id = Some("102099887".to_owned());
    cfg.app_secret = Some("qq-client-secret".to_owned());
    cfg.base_url = Some(http_base.clone());
    cfg.validate(true).unwrap();

    let adapter = Arc::new(super::platforms::qq::QqAdapter::new(&cfg));
    let (in_tx, mut in_rx) = mpsc::channel(16);
    let (_stop_tx, stop_rx) = watch::channel(false);
    let statuses = Arc::new(Mutex::new(Vec::<String>::new()));
    let statuses_c = statuses.clone();
    let ctx = AdapterRunContext {
        channel_id: "qq-proto".to_owned(),
        daemon_base: http_base.clone(),
        inbound: in_tx,
        stop: stop_rx,
        status: Arc::new(move |s: ChannelState, _| {
            statuses_c.lock().unwrap().push(s.as_str().to_owned())
        }),
        permissions: Arc::new(|_, _| {}),
    };
    let run_adapter = adapter.clone();
    let run_handle = tokio::spawn(async move { run_adapter.run(ctx).await });

    assert!(
        wait_until(Duration::from_secs(8), || async {
            statuses.lock().unwrap().iter().any(|s| s == "online")
        })
        .await,
        "QQ WS never became online"
    );

    // Identify 使用官方 "QQBot {token}" 格式：基础 intent 1<<25 + 默认探测扩展 intent 1<<24/1<<26。
    {
        let ids = ws_mock.identifies.lock().unwrap();
        assert_eq!(ids.len(), 1, "expected 1 Identify frame: {ids:?}");
        assert_eq!(ids[0]["op"], json!(2));
        assert_eq!(ids[0]["d"]["token"], json!("QQBot tok-1"));
        assert_eq!(
            ids[0]["d"]["intents"],
            json!((1u64 << 25) | (1u64 << 24) | (1u64 << 26))
        );
    }

    // 群@消息、重复推送（同 msg_id + msg_idx）、机器人自己发的消息、单聊消息依次下发。
    let group_d = json!({
        "id": "MSG_G1",
        "group_openid": "G_OPEN_1",
        "content": " 你好群机器人 ",
        "message_type": 0,
        "author": {"id": "M1", "member_openid": "MEMBER_1", "member_nickname": "阿明", "member_role": "admin"},
        "message_scene": {"ext": ["msg_idx=GIDX1"]}
    });
    ws_mock.push_dispatch(2, "GROUP_AT_MESSAGE_CREATE", group_d.clone());
    ws_mock.push_dispatch(3, "GROUP_AT_MESSAGE_CREATE", group_d.clone());
    let mut self_bot = group_d;
    self_bot["id"] = json!("MSG_BOT");
    self_bot["author"]["bot"] = json!(true);
    ws_mock.push_dispatch(4, "GROUP_AT_MESSAGE_CREATE", self_bot);
    ws_mock.push_dispatch(
        5,
        "C2C_MESSAGE_CREATE",
        json!({
            "id": "MSG_C1",
            "content": "私聊消息测试",
            "message_type": 0,
            "author": {"user_openid": "U_OPEN_1", "username": "小红"}
        }),
    );

    let g_msg = match tokio::time::timeout(Duration::from_secs(5), in_rx.recv()).await {
        Ok(Some(ChannelEvent::Message(m))) => m,
        other => panic!("expected group message, got {other:?}"),
    };
    assert_eq!(g_msg.platform, "qq");
    assert_eq!(g_msg.chat_id, "G_OPEN_1");
    assert_eq!(g_msg.user_id, "MEMBER_1");
    assert_eq!(g_msg.text, "你好群机器人");
    assert_eq!(g_msg.sender_role.as_deref(), Some("admin"));
    assert_eq!(g_msg.chat_name.as_deref(), Some("测试群-G_OPEN_1"));
    assert_eq!(g_msg.chat_member_count, Some(42));

    let dm_msg = match tokio::time::timeout(Duration::from_secs(5), in_rx.recv()).await {
        Ok(Some(ChannelEvent::Message(m))) => m,
        other => panic!("expected DM message (dedup/filter failed?), got {other:?}"),
    };
    assert_eq!(dm_msg.chat_id, "U_OPEN_1");
    assert_eq!(dm_msg.chat_type, super::adapter::ChatType::Dm);
    assert_eq!(dm_msg.text, "私聊消息测试");
    assert!(
        tokio::time::timeout(Duration::from_millis(250), in_rx.recv())
            .await
            .is_err(),
        "duplicate or bot-self messages leaked through dedup filter"
    );

    // 互动回调（type=11 消息按钮）：自动 PUT 回应并转为入站消息。
    ws_mock.push_dispatch(
        6,
        "INTERACTION_CREATE",
        json!({
            "id": "INTERACTION_CREATE:IID_1",
            "type": 11,
            "scene": "group",
            "chat_type": 1,
            "timestamp": "2026-12-27T12:00:00+08:00",
            "group_openid": "G_OPEN_1",
            "group_member_openid": "MEMBER_1",
            "data": {
                "type": 11,
                "resolved": {
                    "button_data": "approve_task",
                    "button_id": "btn_ok",
                    "message_id": "MSG_G1"
                }
            }
        }),
    );
    let btn_msg = match tokio::time::timeout(Duration::from_secs(5), in_rx.recv()).await {
        Ok(Some(ChannelEvent::Message(m))) => m,
        other => panic!("expected button callback message, got {other:?}"),
    };
    assert_eq!(btn_msg.chat_id, "G_OPEN_1");
    assert_eq!(btn_msg.user_id, "MEMBER_1");
    assert_eq!(btn_msg.message_id, "IID_1");
    assert_eq!(btn_msg.reply_to_message_id.as_deref(), Some("IID_1"));
    assert!(btn_msg.text.contains("[按钮回调]"));
    assert!(btn_msg.text.contains("approve_task"));
    assert!(btn_msg.text.contains("button_id=btn_ok"));
    assert_eq!(btn_msg.chat_name.as_deref(), Some("测试群-G_OPEN_1"));
    {
        let acks = http_state.interaction_acks.lock().unwrap();
        assert_eq!(acks.len(), 1, "expected 1 interaction ack: {acks:?}");
        assert_eq!(acks[0].0, "IID_1");
        assert_eq!(acks[0].2["code"], json!(0));
    }

    // 第一次群回复遇到 40011027 -> 刷新 token (tok-2) 并用同一 msg_id + msg_seq 重试。
    adapter
        .send_text(&g_msg.target(), "第一段回复", None)
        .await
        .unwrap();
    adapter
        .send_text(&g_msg.target(), "第二段回复", None)
        .await
        .unwrap();

    {
        let sends = http_state.group_sends.lock().unwrap();
        let m1: Vec<_> = sends
            .iter()
            .filter(|(_, _, b)| b.get("msg_id").and_then(Value::as_str) == Some("MSG_G1"))
            .collect();
        assert_eq!(
            m1.len(),
            3,
            "expected 2 attempts for chunk1 + 1 for chunk2, got {m1:?}"
        );
        assert_eq!(m1[0].1, "QQBot tok-1");
        assert_eq!(m1[1].1, "QQBot tok-2");
        assert_eq!(m1[0].2["msg_seq"], json!(1));
        assert_eq!(
            m1[1].2["msg_seq"],
            json!(1),
            "idempotent retry must reuse msg_seq"
        );
        assert_eq!(m1[0].2["content"], m1[1].2["content"]);
        assert_eq!(
            m1[2].2["msg_seq"],
            json!(2),
            "next chunk must increment msg_seq"
        );
        assert_eq!(m1[2].2["msg_type"], json!(0));
        assert!(sends.iter().all(|(gid, _, _)| gid == "G_OPEN_1"));
    }
    assert_eq!(http_state.token_calls.load(Ordering::SeqCst), 2);
    assert_eq!(http_state.gateway_calls.load(Ordering::SeqCst), 1);

    // 富文本出站：Markdown + 工作区图片上传（msg_type=7）+ @全体成员开关 + 非法路径降级文本。
    let media_ws = tempfile::tempdir().unwrap();
    std::fs::write(media_ws.path().join("pic.png"), b"fake-png-bytes").unwrap();
    let media_opts = SendOptions {
        allow_at_all: false,
        workspace: Some(media_ws.path().to_path_buf()),
    };
    adapter
        .send_text_with_options(&g_msg.target(), "看图 ![图](pic.png)", None, &media_opts)
        .await
        .unwrap();
    {
        let uploads = http_state.group_uploads.lock().unwrap();
        assert_eq!(uploads.len(), 1, "expected one media upload: {uploads:?}");
        assert_eq!(uploads[0].0, "G_OPEN_1");
        assert_eq!(uploads[0].1["file_type"], json!(1));
        assert!(
            uploads[0].1["file_data"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        let sends = http_state.group_sends.lock().unwrap();
        let media_send = sends
            .iter()
            .rev()
            .find(|(_, _, b)| b["msg_type"] == json!(7))
            .expect("media message should be sent with msg_type=7");
        assert_eq!(media_send.2["media"]["file_info"], json!("FI_MOCK_1"));
    }

    // 图片/文件后的文本必须继续复用同一被动回复锚点，不能因 proactive 发送丢失。
    let after_media_target = ChatTarget {
        chat_id: "G_OPEN_1".to_owned(),
        thread_id: None,
        reply_anchor_message_id: Some("MSG_MEDIA_AFTER".to_owned()),
    };
    adapter
        .send_text_with_options(
            &after_media_target,
            "![图](pic.png) 图片后的说明",
            None,
            &media_opts,
        )
        .await
        .unwrap();
    {
        let sends = http_state.group_sends.lock().unwrap();
        let media = sends
            .iter()
            .rev()
            .find(|(_, _, b)| {
                b["msg_type"] == json!(7)
                    && b.get("msg_id").and_then(Value::as_str) == Some("MSG_MEDIA_AFTER")
            })
            .expect("media after text target should use passive anchor");
        assert_eq!(media.2["msg_seq"], json!(1));
        let after = sends
            .iter()
            .rev()
            .find(|(_, _, b)| body_text(&b).contains("图片后的说明"))
            .expect("text after media must not be dropped");
        assert_eq!(
            after.2["msg_id"],
            json!("MSG_MEDIA_AFTER"),
            "text after media must keep passive anchor"
        );
        assert_eq!(
            after.2["msg_seq"],
            json!(2),
            "text after media must increment passive msg_seq"
        );
    }

    // 默认不允许 @全体成员时，<@all> 被移除而不是渲染成 everyone。
    adapter
        .send_text_with_options(&g_msg.target(), "hi <@all>", None, &media_opts)
        .await
        .unwrap();
    {
        let sends = http_state.group_sends.lock().unwrap();
        let last = sends.last().expect("at-all send");
        assert_eq!(last.2["msg_type"], json!(2));
        let md = body_text(&last.2);
        assert!(
            !md.contains("everyone") && !md.contains("@全体成员"),
            "{md}"
        );
        assert!(md.contains("hi"));
    }

    // 越界/不存在的本地图片不读取，降级为文本发送且不触发上传。
    adapter
        .send_text_with_options(
            &g_msg.target(),
            "坏图 ![x](../outside.png)",
            None,
            &media_opts,
        )
        .await
        .unwrap();
    {
        assert_eq!(http_state.group_uploads.lock().unwrap().len(), 2);
        let sends = http_state.group_sends.lock().unwrap();
        let last = sends.last().expect("degraded image send");
        assert!(body_text(&last.2).contains("![x](../outside.png)"));
    }

    // 被动回复 msg_id 过期（40034005）-> 自动去 msg_id 转主动消息兜底。
    let expired_target = ChatTarget {
        chat_id: "G_OPEN_1".to_owned(),
        thread_id: None,
        reply_anchor_message_id: Some("expired_anchor".to_owned()),
    };
    adapter
        .send_text(&expired_target, "超时后的兜底回复", None)
        .await
        .unwrap();
    {
        let sends = http_state.group_sends.lock().unwrap();
        let last_two: Vec<_> = sends.iter().rev().take(2).collect();
        assert!(
            last_two[1].2.get("msg_id").is_some(),
            "first attempt should be passive"
        );
        assert!(
            last_two[0].2.get("msg_id").is_none(),
            "fallback must drop msg_id"
        );
        assert_eq!(last_two[0].2["content"], json!("超时后的兜底回复"));
    }

    // 单聊输入中状态 (msg_type=6 input_notify) 与文本回复 (msg_type=0)。
    adapter.send_typing(&dm_msg.target(), true).await;
    adapter
        .send_text(&dm_msg.target(), "单聊回复内容", None)
        .await
        .unwrap();
    {
        let users = http_state.user_sends.lock().unwrap();
        assert!(
            users
                .iter()
                .all(|(uid, auth, _)| uid == "U_OPEN_1" && auth == "QQBot tok-2")
        );
        assert!(
            users.iter().any(|(_, _, b)| b["msg_type"] == json!(6)
                && b["input_notify"]["input_type"] == json!(1))
        );
        assert!(users.iter().any(|(_, _, b)| b["msg_type"] == json!(0)
            && b["msg_id"] == json!("MSG_C1")
            && b["content"] == json!("单聊回复内容")));
    }

    assert!(
        ws_mock.heartbeats.load(Ordering::SeqCst) >= 1,
        "client must send heartbeats"
    );

    // 网关关闭码 4014（intent 无权限）：当前会话已订阅扩展 intent，应自动降级为可重试错误。
    let _ = ws_mock
        .commands
        .send(WsMessage::Close(Some(tungstenite::protocol::CloseFrame {
            code: 4014.into(),
            reason: "intent no permission".into(),
        })));
    let run_res = tokio::time::timeout(Duration::from_secs(5), run_handle)
        .await
        .expect("run should exit on 4014 close")
        .unwrap();
    let err = run_res.expect_err("4014 close must return Err");
    assert!(err.retryable, "extras should degrade gracefully: {err:?}");
    assert!(err.message.contains("4014") && err.message.contains("q.qq.com"));

    ws_mock.stop.store(true, Ordering::SeqCst);
    if let Some(j) = ws_mock.join.take() {
        let _ = j.join();
    }
    http_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qq_platform_permissions_surface_via_channel_manager_and_api() {
    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let http_state = Arc::new(QqMockHttpState {
        token_calls: AtomicUsize::new(0),
        gateway_calls: AtomicUsize::new(0),
        group_sends: Mutex::new(Vec::new()),
        user_sends: Mutex::new(Vec::new()),
        interaction_acks: Mutex::new(Vec::new()),
        group_uploads: Mutex::new(Vec::new()),
    });
    let (http_base, http_task) = spawn_http_mock(qq_mock_router(http_state, ws_port)).await;
    let mut ws_mock = start_qq_ws_intent_mock(ws_listener, (1u64 << 25) | (1u64 << 24));

    let dir = tempfile::tempdir().unwrap();
    let mgr = ChannelManager::new(
        dir.path().join("channels"),
        dir.path().to_path_buf(),
        "http://127.0.0.1:1".to_owned(),
    );
    let mut cfg = ChannelConfig::new("qq", "qq-perm");
    cfg.enabled = true;
    cfg.app_id = Some("102099887".to_owned());
    cfg.app_secret = Some("qq-client-secret".to_owned());
    cfg.base_url = Some(http_base.clone());
    mgr.store.save(&cfg).unwrap();
    mgr.groups
        .approve_group("qq-perm", "qq", "G_ADMIN", Some("all"), None, now_ms())
        .unwrap();
    mgr.groups
        .approve_group("qq-perm", "qq", "G_MENTION", Some("all"), None, now_ms())
        .unwrap();
    mgr.groups
        .approve_group("qq-perm", "qq", "G_NOACT", Some("all"), None, now_ms())
        .unwrap();
    mgr.groups
        .approve_group("qq-perm", "qq", "G_NOMEM", Some("all"), None, now_ms())
        .unwrap();
    mgr.start_channel(cfg.clone()).await;

    assert!(
        wait_until(Duration::from_secs(10), || async {
            let info = mgr.status_info("qq-perm").await;
            info.map(|i| !i.platform_permissions.is_empty())
                .unwrap_or(false)
        })
        .await,
        "expected platform permissions to populate"
    );

    // Trigger a full group message to update recv_scope for that group.
    ws_mock.push_dispatch(
        50,
        "GROUP_MESSAGE_CREATE",
        json!({
            "id": "MSG_FULL_1",
            "group_openid": "G_ADMIN",
            "content": "群全量消息",
            "author": {"member_openid": "M1", "member_role": "member"}
        }),
    );
    ws_mock.push_dispatch(
        51,
        "GROUP_BOT_RECV_SCOPE_CHANGE",
        json!({
            "group_openid": "G_MENTION",
            "recv_msg_setting": "only_mention"
        }),
    );

    assert!(
        wait_until(Duration::from_secs(5), || async {
            let Some(info) = mgr.status_info("qq-perm").await else {
                return false;
            };
            let has_denied_interaction = info.platform_permissions.iter().any(|p| {
                p.id == "qq.interaction_events"
                    && p.status == blora_types::channels::ChannelPermissionStatus::Unavailable
            });
            let g_admin_perms = info
                .group_permissions
                .get("G_ADMIN")
                .map(|list| {
                    list.iter().any(|p| {
                        p.id == "qq.group.recv_scope"
                            && p.status == blora_types::channels::ChannelPermissionStatus::Available
                    }) && list.iter().any(|p| {
                        p.id == "qq.group.admin.remove_member"
                            && p.status == blora_types::channels::ChannelPermissionStatus::Available
                    })
                })
                .unwrap_or(false);
            let others_synced = ["G_NOACT", "G_NOMEM"]
                .iter()
                .all(|id| info.group_permissions.get(*id).is_some());
            has_denied_interaction && g_admin_perms && others_synced
        })
        .await,
        "expected permission states to reflect negotiation and group bot_state"
    );

    let info = mgr.status_info("qq-perm").await.unwrap();
    let find = |id: &str| {
        info.platform_permissions
            .iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| panic!("missing permission {id}"))
    };
    use blora_types::channels::ChannelPermissionStatus as PStatus;
    assert_eq!(find("qq.group_base").status, PStatus::Available);
    assert_eq!(find("qq.group_member_events").status, PStatus::Available);
    assert_eq!(find("qq.interaction_events").status, PStatus::Unavailable);
    assert_eq!(find("qq.proactive_messages").status, PStatus::Available);
    assert!(
        info.group_permissions["G_NOACT"]
            .iter()
            .any(|p| { p.id == "qq.group.proactive" && p.status == PStatus::Unavailable })
    );
    assert!(
        info.group_permissions["G_NOMEM"]
            .iter()
            .any(|p| { p.id == "qq.group.join_request_approval" && p.status == PStatus::Unknown })
    );

    mgr.stop_channel("qq-perm").await;
    let _ = ws_mock.stop.store(true, Ordering::SeqCst);
    if let Some(j) = ws_mock.join.take() {
        let _ = j.join();
    }
    http_task.abort();
}

#[tokio::test]
async fn qq_extra_intents_degrade_to_base_when_platform_denies_permission() {
    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let http_state = Arc::new(QqMockHttpState {
        token_calls: AtomicUsize::new(0),
        gateway_calls: AtomicUsize::new(0),
        group_sends: Mutex::new(Vec::new()),
        user_sends: Mutex::new(Vec::new()),
        interaction_acks: Mutex::new(Vec::new()),
        group_uploads: Mutex::new(Vec::new()),
    });
    let (http_base, http_task) = spawn_http_mock(qq_mock_router(http_state.clone(), ws_port)).await;
    // 只允许基础 intent 1<<25 与 GROUP_MEMBER_EVENT 1<<24；INTERACTION 1<<26 未开通。
    let mut ws_mock = start_qq_ws_intent_mock(ws_listener, (1u64 << 25) | (1u64 << 24));

    let mut cfg = ChannelConfig::new("qq", "qq-intent-fallback");
    cfg.enabled = true;
    cfg.app_id = Some("102099887".to_owned());
    cfg.app_secret = Some("qq-client-secret".to_owned());
    cfg.base_url = Some(http_base.clone());
    cfg.validate(true).unwrap();

    let adapter = Arc::new(super::platforms::qq::QqAdapter::new(&cfg));
    let (in_tx, _in_rx) = mpsc::channel(8);
    let (stop_tx, stop_rx) = watch::channel(false);
    let statuses = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let statuses_c = statuses.clone();
    let adapter_c = adapter.clone();
    let http_base_c = http_base.clone();
    let run_handle = tokio::spawn(async move {
        for _ in 0..5 {
            let ctx = AdapterRunContext {
                channel_id: "qq-intent-fallback".to_owned(),
                daemon_base: http_base_c.clone(),
                inbound: in_tx.clone(),
                stop: stop_rx.clone(),
                status: Arc::new({
                    let statuses_c = statuses_c.clone();
                    move |state: ChannelState, err: Option<String>| {
                        statuses_c
                            .lock()
                            .unwrap()
                            .push((state.as_str().to_owned(), err));
                    }
                }),
                permissions: Arc::new(|_, _| {}),
            };
            match adapter_c.run(ctx).await {
                Ok(()) => return Ok(()),
                Err(err) if err.retryable => {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(super::adapter::AdapterError::retryable(
            "too many reconnect attempts".to_owned(),
        ))
    });

    assert!(
        wait_until(Duration::from_secs(8), || async {
            statuses.lock().unwrap().iter().any(|(s, _)| s == "online")
        })
        .await,
        "QQ WS never became online after downgrade; statuses={:?}",
        statuses.lock().unwrap()
    );

    {
        let ids = ws_mock.identifies.lock().unwrap();
        assert_eq!(ids.len(), 2, "expected 2 Identify frames: {ids:?}");
        assert_eq!(
            ids[0]["d"]["intents"],
            json!((1u64 << 25) | (1u64 << 24) | (1u64 << 26))
        );
        assert_eq!(
            ids[1]["d"]["intents"],
            json!((1u64 << 25) | (1u64 << 24)),
            "combined intents rejected -> probe lowest extra bit first"
        );
    }
    {
        let st = statuses.lock().unwrap();
        let (_, warning) = st
            .iter()
            .find(|(s, e)| s == "online" && e.is_some())
            .expect("online status should carry permission warning");
        let warning = warning.as_deref().unwrap();
        assert!(warning.contains("INTERACTION") && warning.contains("1<<26"));
        assert!(warning.contains("q.qq.com"));
        assert!(!warning.contains("GROUP_MEMBER_EVENT"));
    }

    let _ = stop_tx.send(true);
    let res = tokio::time::timeout(Duration::from_secs(5), run_handle)
        .await
        .expect("run loop should stop")
        .unwrap();
    assert!(res.is_ok(), "clean stop should return Ok: {res:?}");

    ws_mock.stop.store(true, Ordering::SeqCst);
    if let Some(j) = ws_mock.join.take() {
        let _ = j.join();
    }
    http_task.abort();
}

#[tokio::test]
async fn qq_full_agent_mode_pairing_group_mention_and_approval_e2e() {
    let dir = tempfile::tempdir().unwrap();
    let ws_path = dir.path().join("ws");
    std::fs::create_dir_all(&ws_path).unwrap();

    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let http_state = Arc::new(QqMockHttpState {
        token_calls: AtomicUsize::new(0),
        gateway_calls: AtomicUsize::new(0),
        group_sends: Mutex::new(Vec::new()),
        user_sends: Mutex::new(Vec::new()),
        interaction_acks: Mutex::new(Vec::new()),
        group_uploads: Mutex::new(Vec::new()),
    });
    let (http_base, http_task) = spawn_http_mock(qq_mock_router(http_state.clone(), ws_port)).await;
    let mut ws_mock = start_qq_ws_mock(ws_listener);

    let provider = Arc::new(blora_model_test::ScriptedProvider::new());
    provider.push(Completion {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_qq_write_1".to_owned(),
            name: "write_file".to_owned(),
            arguments: json!({"path": "qq_from_dm.txt", "contents": "qq-dm-approved"}).to_string(),
        }],
        finish_reason: "tool_calls".to_owned(),
        ..Completion::default()
    });
    provider.push(Completion {
        text: "QQ_DM_DONE_OK 私聊文件已写好。".to_owned(),
        finish_reason: "stop".to_owned(),
        ..Completion::default()
    });
    provider.push(Completion {
        text: "QQ_GROUP_OK 群聊回复成功。".to_owned(),
        finish_reason: "stop".to_owned(),
        ..Completion::default()
    });

    let runtime = scripted_runtime(dir.path().join("state.sqlite"), provider);
    let mut state = test_app_state(ws_path.clone(), runtime.clone());
    state.daemon_mode = true;
    state.control_token = Some("ctl-secret-1".to_owned());

    let mut cfg = ChannelConfig::new("qq", "qq-main");
    cfg.enabled = true;
    cfg.app_id = Some("102011223".to_owned());
    cfg.app_secret = Some("qq-e2e-secret".to_owned());
    cfg.base_url = Some(http_base.clone());
    cfg.permission_mode = "default".to_owned();
    cfg.group_policy = "mention".to_owned();
    cfg.workspace = Some(ws_path.to_string_lossy().to_string());
    cfg.validate(true).unwrap();

    let mgr = ChannelManager::new(
        dir.path().join("channels"),
        ws_path.clone(),
        http_base.clone(),
    );
    mgr.store.save(&cfg).unwrap();
    mgr.start_all(state.clone()).await;

    assert!(
        wait_until(Duration::from_secs(10), || async {
            mgr.status_info("qq-main")
                .await
                .map(|s| s.state == "online")
                .unwrap_or(false)
        })
        .await,
        "QQ channel did not become online"
    );

    // 1. 陌生用户 C2C 单聊 -> 发送 8 位配对码（被动回复携带 msg_id）。
    ws_mock.push_dispatch(
        10,
        "C2C_MESSAGE_CREATE",
        json!({
            "id": "DM_PAIR_1", "content": "你好，在吗", "message_type": 0,
            "author": {"user_openid": "U_STRANGER", "username": "路人"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .user_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| b["content"].as_str().unwrap_or("").contains("配对码"))
        })
        .await,
        "pairing prompt not sent to QQ user: {:?}",
        http_state.user_sends.lock().unwrap()
    );
    let code = {
        let users = http_state.user_sends.lock().unwrap();
        let joined: String = users
            .iter()
            .map(|(_, _, b)| b["content"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        joined
            .split(|c: char| !"ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(c))
            .find(|w| w.len() == 8)
            .map(str::to_owned)
            .expect("extract 8-char pairing code from QQ DM reply")
    };
    assert!(
        http_state
            .user_sends
            .lock()
            .unwrap()
            .iter()
            .any(|(uid, _, b)| uid == "U_STRANGER" && b["msg_id"] == json!("DM_PAIR_1"))
    );

    assert!(matches!(
        mgr.pairing
            .approve_with_code("qq-main", &code, now_ms())
            .unwrap(),
        PairingApproveOutcome::Approved { .. }
    ));

    // 2. 已授权用户私聊驱动 Agent 写文件 -> 默认权限需审批（QQ 内收到 /approve 提示）。
    ws_mock.push_dispatch(
        11,
        "C2C_MESSAGE_CREATE",
        json!({
            "id": "DM_TASK_1", "content": "请帮我写入文件", "message_type": 0,
            "author": {"user_openid": "U_STRANGER", "username": "路人"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(15), || async {
            http_state
                .user_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| b["content"].as_str().unwrap_or("").contains("工具调用审批"))
        })
        .await,
        "QQ approval prompt not sent: {:?}",
        http_state.user_sends.lock().unwrap()
    );
    assert!(!ws_path.join("qq_from_dm.txt").exists());

    let sid_str = mgr
        .sessions
        .get("im:qq-main:dm:U_STRANGER")
        .expect("DM session mapped");
    let sid = SessionId::parse(&sid_str).unwrap();
    let proj = runtime.show_session(&sid).unwrap();
    assert!(proj.session.as_ref().is_some_and(|s| s.mode == Mode::Agent));

    // 3. 回到私聊回复 /approve -> 工具执行、写文件成功并把最终回复发回私聊。
    //    先完成 DM 会话，再测群聊，避免共享 ScriptedProvider 的预置回复被另一会话消费。
    ws_mock.push_dispatch(
        12,
        "C2C_MESSAGE_CREATE",
        json!({
            "id": "DM_APPROVE_1", "content": "/approve", "message_type": 0,
            "author": {"user_openid": "U_STRANGER", "username": "路人"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(20), || async {
            http_state
                .user_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| {
                    b["content"]
                        .as_str()
                        .unwrap_or("")
                        .contains("QQ_DM_DONE_OK")
                })
        })
        .await,
        "QQ final DM reply not received: {:?}",
        http_state.user_sends.lock().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(ws_path.join("qq_from_dm.txt")).unwrap(),
        "qq-dm-approved"
    );

    // 4. 新群授权流程：先私聊已授权用户 U_STRANGER 在群里 @ 机器人 -> 登记待批并回复提示；此时其他成员不可用。
    ws_mock.push_dispatch(
        13,
        "GROUP_AT_MESSAGE_CREATE",
        json!({
            "id": "GRP_REQ_1", "group_openid": "G_TEAM_1", "content": " 申请开通群聊 ",
            "message_type": 0, "author": {"member_openid": "U_STRANGER", "username": "路人"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(10), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_TEAM_1" && body_text(b).contains("群聊授权申请"))
        })
        .await,
        "group pairing request notice not sent to group"
    );
    let gsnap = mgr.groups.snapshot(Some("qq-main"));
    assert_eq!(gsnap.pending.len(), 1);
    assert_eq!(gsnap.pending[0].group_id, "G_TEAM_1");
    assert_eq!(
        gsnap.pending[0].member_scope, "authorized",
        "default scope must be DM-authorized members only"
    );

    // 4b. 管理员批准群授权（不传 scope，保持默认 authorized）
    mgr.groups
        .approve_group("qq-main", "qq", "G_TEAM_1", None, None, now_ms())
        .unwrap();

    // 4c. 群内其他成员（未在私聊授权）在 authorized 群模式下对话 -> 被拒并提示（用唯一 msg_id 断言，避免匹配 4a 文案子串造成竞态）
    ws_mock.push_dispatch(14, "GROUP_AT_MESSAGE_CREATE", json!({
        "id": "GRP_STRANGER_1", "group_openid": "G_TEAM_1", "content": " 我也想问 ",
        "message_type": 0, "author": {"member_openid": "MEMBER_OTHER", "member_nickname": "群友"}
    }));
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| {
                    b.get("msg_id").and_then(Value::as_str) == Some("GRP_STRANGER_1")
                        && body_text(b).contains("本群已授权，但当前成员范围")
                })
        })
        .await,
        "unauthorized member in authorized-only group must get refusal: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    assert!(!ws_path.join("should_not_exist").exists());

    // 4e. 管理员把群成员范围切换为 "all"（所有人可用）后，群成员普通消息可以驱动 Agent
    let switched = mgr
        .groups
        .set_member_scope("qq-main", "G_TEAM_1", "all")
        .unwrap()
        .unwrap();
    assert_eq!(switched.member_scope, "all");
    ws_mock.push_dispatch(16, "GROUP_AT_MESSAGE_CREATE", json!({
        "id": "GRP_MSG_1", "group_openid": "G_TEAM_1", "content": " 群里问个问题 ",
        "message_type": 0, "author": {"member_openid": "MEMBER_OTHER", "member_nickname": "群友"}
    }));
    assert!(
        wait_until(Duration::from_secs(15), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_TEAM_1" && body_text(b).contains("QQ_GROUP_OK"))
        })
        .await,
        "QQ group reply not sent: {:?}, sessions={:?}, group_snap={:?}, lastEvents={:?}",
        http_state.group_sends.lock().unwrap(),
        std::fs::read_to_string(dir.path().join("channels/sessions.json")).unwrap_or_default(),
        mgr.groups.snapshot(Some("qq-main")),
        mgr.sessions
            .get("im:qq-main:group:G_TEAM_1:user:MEMBER_OTHER")
    );
    {
        let groups = http_state.group_sends.lock().unwrap();
        let reply = groups
            .iter()
            .find(|(g, _, b)| g == "G_TEAM_1" && body_text(b).contains("QQ_GROUP_OK"))
            .unwrap();
        assert!(reply.1 == "QQBot tok-1" || reply.1 == "QQBot tok-2");
        assert_eq!(reply.2["msg_type"], json!(0));
        assert_eq!(reply.2["msg_id"], json!("GRP_MSG_1"));
        assert!(reply.2["msg_seq"].as_u64().unwrap() >= 1);
    }

    // 4f. 即便群为 all（所有人可对话），未私聊授权的成员发送 /approve 也必须被拒绝（安全底线）
    ws_mock.push_dispatch(15, "GROUP_AT_MESSAGE_CREATE", json!({
        "id": "GRP_APPROVE_TRY", "group_openid": "G_TEAM_1", "content": " /approve ",
        "message_type": 0, "author": {"member_openid": "MEMBER_OTHER", "member_nickname": "群友"}
    }));
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| {
                    b.get("msg_id").and_then(Value::as_str) == Some("GRP_APPROVE_TRY")
                        && body_text(b)
                            .contains("工具审批（/approve /deny）仅限已通过私聊授权的用户")
                })
        })
        .await,
        "non-DM-authorized member must be blocked from /approve even in open group"
    );

    // 4g. 未私聊授权的成员在群里发送 /new 也必须被拒绝，防止清空会话上下文
    ws_mock.push_dispatch(16, "GROUP_AT_MESSAGE_CREATE", json!({
        "id": "GRP_NEW_TRY", "group_openid": "G_TEAM_1", "content": " /new ",
        "message_type": 0, "author": {"member_openid": "MEMBER_OTHER", "member_nickname": "群友"}
    }));
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| {
                    b.get("msg_id").and_then(Value::as_str) == Some("GRP_NEW_TRY")
                        && body_text(b)
                            .contains("开启新会话（/new /reset）仅限已通过私聊授权的用户")
                })
        })
        .await,
        "non-DM-authorized member must be blocked from /new in group"
    );

    // 4h. 群内 /help 展示群聊命令与权限说明（仅私聊已授权成员可审批/重置）
    ws_mock.push_dispatch(17, "GROUP_AT_MESSAGE_CREATE", json!({
        "id": "GRP_HELP_1", "group_openid": "G_TEAM_1", "content": " /help ",
        "message_type": 0, "author": {"member_openid": "MEMBER_OTHER", "member_nickname": "群友"}
    }));
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| {
                    b.get("msg_id").and_then(Value::as_str) == Some("GRP_HELP_1")
                        && body_text(b).contains("群聊内支持的命令")
                })
        })
        .await,
        "group /help should return group-tailored help: {:?}",
        http_state.group_sends.lock().unwrap()
    );

    // 4i. 私聊里发送 /group 给出指引（不再把私聊 chat_id 当群查询）
    ws_mock.push_dispatch(
        18,
        "C2C_MESSAGE_CREATE",
        json!({
            "id": "DM_GROUP_QUERY_1", "content": "/group", "message_type": 0,
            "author": {"user_openid": "U_STRANGER", "username": "路人"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .user_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, b)| {
                    b.get("msg_id").and_then(Value::as_str) == Some("DM_GROUP_QUERY_1")
                        && b["content"].as_str().unwrap_or("").contains("请在群聊内")
                })
        })
        .await,
        "DM /group should return guidance: {:?}",
        http_state.user_sends.lock().unwrap()
    );

    // 4j. 群授权变更通过管理 API 生效时，自动向群聊推送简短通知
    let api_app = Router::new()
        .merge(super::api::management_routes::<()>())
        .layer(axum::Extension(mgr.clone()));
    let scope_resp = api_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/channels/groups/scope")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"channelId": "qq-main", "groupId": "G_TEAM_1", "memberScope": "authorized"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(scope_resp.status(), StatusCode::OK);
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| {
                    g == "G_TEAM_1" && body_text(b).contains("切换为：仅私聊已授权成员可用")
                })
        })
        .await,
        "scope change notice not sent to group: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    let revoke_resp = api_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/channels/groups/revoke")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"channelId": "qq-main", "groupId": "G_TEAM_1"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoke_resp.status(), StatusCode::OK);
    assert!(!mgr.groups.is_group_approved("qq-main", "G_TEAM_1"));
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_TEAM_1" && body_text(b).contains("撤销本群授权"))
        })
        .await,
        "revoke notice not sent to group: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    let approve_resp = api_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/channels/groups")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"channelId": "qq-main", "groupId": "G_TEAM_1", "memberScope": "all"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);
    assert_eq!(
        mgr.groups.approved_scope("qq-main", "G_TEAM_1").as_deref(),
        Some("all")
    );
    assert!(
        wait_until(Duration::from_secs(8), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| {
                    let c = body_text(b);
                    g == "G_TEAM_1" && c.contains("已获管理员授权") && c.contains("所有人可用")
                })
        })
        .await,
        "approve notice not sent to group: {:?}",
        http_state.group_sends.lock().unwrap()
    );

    tokio::time::timeout(Duration::from_secs(10), mgr.stop_all())
        .await
        .expect("mgr.stop_all timed out");
    ws_mock.stop.store(true, Ordering::SeqCst);
    if let Some(j) = ws_mock.join.take() {
        let _ = j.join();
    }
    http_task.abort();
}

#[tokio::test]
async fn qq_group_observe_proactive_im_send_and_silent_e2e() {
    let dir = tempfile::tempdir().unwrap();
    let ws_path = dir.path().join("ws");
    std::fs::create_dir_all(&ws_path).unwrap();

    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let http_state = Arc::new(QqMockHttpState {
        token_calls: AtomicUsize::new(0),
        gateway_calls: AtomicUsize::new(0),
        group_sends: Mutex::new(Vec::new()),
        user_sends: Mutex::new(Vec::new()),
        interaction_acks: Mutex::new(Vec::new()),
        group_uploads: Mutex::new(Vec::new()),
    });
    let (http_base, http_task) = spawn_http_mock(qq_mock_router(http_state.clone(), ws_port)).await;
    let mut ws_mock = start_qq_ws_mock(ws_listener);

    let provider = Arc::new(blora_model_test::ScriptedProvider::new());
    provider.push(Completion {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_im_send_1".to_owned(),
            name: "im_send".to_owned(),
            arguments: json!({"content": "大家好 <@M1> <@all>"}).to_string(),
        }],
        finish_reason: "tool_calls".to_owned(),
        ..Completion::default()
    });
    provider.push(Completion {
        text: "FINAL_SHOULD_BE_SUPPRESSED".to_owned(),
        finish_reason: "stop".to_owned(),
        ..Completion::default()
    });
    provider.push(Completion {
        text: "[SILENT]".to_owned(),
        finish_reason: "stop".to_owned(),
        ..Completion::default()
    });
    provider.push(Completion {
        text: "PROACTIVE_FINAL_TEXT 主动回复".to_owned(),
        finish_reason: "stop".to_owned(),
        ..Completion::default()
    });

    let runtime = scripted_runtime(dir.path().join("state.sqlite"), provider);
    let mut state = test_app_state(ws_path.clone(), runtime.clone());
    state.daemon_mode = true;

    let mut cfg = ChannelConfig::new("qq", "qq-main");
    cfg.enabled = true;
    cfg.app_id = Some("102011223".to_owned());
    cfg.app_secret = Some("qq-e2e-secret".to_owned());
    cfg.base_url = Some(http_base.clone());
    cfg.permission_mode = "yolo".to_owned();
    cfg.group_policy = "mention".to_owned();
    cfg.workspace = Some(ws_path.to_string_lossy().to_string());
    cfg.validate(true).unwrap();

    let mgr = ChannelManager::new(
        dir.path().join("channels"),
        ws_path.clone(),
        http_base.clone(),
    );
    mgr.store.save(&cfg).unwrap();
    let now = now_ms();
    for (gid, patch) in [
        (
            "G_PROACTIVE",
            GroupSettingsPatch {
                group_mode: Some("proactive".to_owned()),
                wake_keywords: Some(vec!["总结".to_owned()]),
                proactive_min_interval_secs: Some(5),
                proactive_max_per_hour: Some(3),
                allow_at_all: Some(true),
                ..GroupSettingsPatch::default()
            },
        ),
        (
            "G_SILENT",
            GroupSettingsPatch {
                group_mode: Some("proactive".to_owned()),
                wake_keywords: Some(vec!["沉默".to_owned()]),
                proactive_min_interval_secs: Some(5),
                proactive_max_per_hour: Some(3),
                ..GroupSettingsPatch::default()
            },
        ),
        (
            "G_OBSERVE",
            GroupSettingsPatch {
                group_mode: Some("observe".to_owned()),
                ..GroupSettingsPatch::default()
            },
        ),
        (
            "G_FINAL",
            GroupSettingsPatch {
                group_mode: Some("proactive".to_owned()),
                wake_keywords: Some(vec!["直接回复".to_owned()]),
                proactive_min_interval_secs: Some(5),
                proactive_max_per_hour: Some(3),
                ..GroupSettingsPatch::default()
            },
        ),
    ] {
        mgr.groups
            .approve_group("qq-main", "qq", gid, Some("all"), None, now)
            .unwrap();
        mgr.groups
            .update_group_settings("qq-main", gid, patch)
            .unwrap();
    }

    mgr.start_all(state.clone()).await;
    assert!(
        wait_until(Duration::from_secs(10), || async {
            mgr.status_info("qq-main")
                .await
                .map(|s| s.state == "online")
                .unwrap_or(false)
        })
        .await,
        "QQ channel did not become online"
    );

    // 1. observe 群：非 @ 消息只进入时间线，不唤醒、不启动运行。
    ws_mock.push_dispatch(
        30,
        "GROUP_MESSAGE_CREATE",
        json!({
            "id": "OBS_1", "group_openid": "G_OBSERVE", "content": "观察消息一条",
            "message_type": 0,
            "author": {"member_openid": "M_OBS", "member_nickname": "观察者"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(8), || async {
            runtime
                .list_group_messages("qq-main", "G_OBSERVE", 10)
                .map(|rows| rows.iter().any(|r| r.message_id == "OBS_1"))
                .unwrap_or(false)
        })
        .await,
        "observe group message was not persisted to timeline"
    );
    assert!(
        mgr.sessions.get("im:qq-main:group:G_OBSERVE").is_none(),
        "observe-only group must not start a run or create a session"
    );
    assert!(
        !http_state
            .group_sends
            .lock()
            .unwrap()
            .iter()
            .any(|(g, _, _)| g == "G_OBSERVE"),
        "observe-only group must not send messages"
    );

    // 2. proactive 群命中关键词 -> 唤醒共享 Mode::Group 会话 -> im_send 富文本发送，
    //    且调用 im_send 后抑制最终文本。
    ws_mock.push_dispatch(
        31,
        "GROUP_MESSAGE_CREATE",
        json!({
            "id": "PRO_1", "group_openid": "G_PROACTIVE", "content": "请总结今天讨论",
            "message_type": 0,
            "author": {"member_openid": "M1", "member_nickname": "小明"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(20), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_PROACTIVE" && body_text(b).contains("大家好"))
        })
        .await,
        "im_send message was not delivered: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    {
        let sends = http_state.group_sends.lock().unwrap();
        let sent = sends
            .iter()
            .find(|(g, _, b)| g == "G_PROACTIVE" && body_text(b).contains("大家好"))
            .unwrap();
        assert_eq!(
            sent.2["msg_type"],
            json!(2),
            "mention content should use Markdown"
        );
        assert!(
            body_text(&sent.2).contains("<qqbot-at-user id=\"M1\" />"),
            "expected QQ markdown user mention: {:?}",
            sent.2
        );
        assert!(
            body_text(&sent.2).contains("<qqbot-at-everyone />"),
            "expected QQ markdown at-everyone when allowAtAll=true: {:?}",
            sent.2
        );
    }
    // Wait for the run to finish (wake log carries run_id once started), then ensure the
    // final assistant text was suppressed because im_send succeeded.
    assert!(
        wait_until(Duration::from_secs(10), || async {
            runtime
                .list_group_wake_logs(Some("qq-main"), Some("G_PROACTIVE"), 10)
                .map(|logs| {
                    logs.iter()
                        .any(|l| l.decision == "wake" && l.run_id.is_some())
                })
                .unwrap_or(false)
        })
        .await,
        "proactive wake log was not recorded"
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !http_state
            .group_sends
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, b)| body_text(b).contains("FINAL_SHOULD_BE_SUPPRESSED")),
        "final text must be suppressed after successful im_send"
    );
    let session_key = "im:qq-main:group:G_PROACTIVE";
    let sid_str = mgr
        .sessions
        .get(session_key)
        .expect("shared group session should be created at group level");
    let sid = SessionId::parse(&sid_str).unwrap();
    let proj = runtime.show_session(&sid).unwrap();
    assert!(
        proj.session.as_ref().is_some_and(|s| s.mode == Mode::Group),
        "proactive shared group session must use Mode::Group"
    );
    let wake_prompt = proj
        .transcript
        .iter()
        .find_map(|item| match item {
            blora_session::TranscriptItem::User { text, .. }
                if text.contains("<group-timeline>") && text.contains("请总结今天讨论") =>
            {
                Some(text.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "proactive prompt should include the unread group timeline: {:?}",
                proj.transcript
            )
        });
    // The proactive wake must expose the real triggering sender (not a fake
    // "群聊主动唤醒/system" identity) and mark the triggering line in the timeline.
    assert!(
        wake_prompt.contains("\"name\":\"小明\"") && wake_prompt.contains("\"id\":\"M1\""),
        "proactive <im-meta> must carry the real sender: {wake_prompt}"
    );
    assert!(
        wake_prompt.contains("【主动唤醒】小明（openid: M1）：请总结今天讨论"),
        "proactive prompt body must name the sender: {wake_prompt}"
    );
    assert!(
        wake_prompt.contains("[trigger]"),
        "triggering message must be marked [trigger] in the timeline: {wake_prompt}"
    );
    assert!(
        !wake_prompt.contains("群聊主动唤醒"),
        "proactive prompt must not use the fake system sender name: {wake_prompt}"
    );
    let msgs = runtime
        .list_group_messages("qq-main", "G_PROACTIVE", 10)
        .unwrap();
    assert!(
        msgs.iter()
            .any(|m| m.message_id == "PRO_1" && m.consumed_at.is_some()),
        "proactive timeline messages must be marked consumed: {msgs:?}"
    );
    let logs = runtime
        .list_group_wake_logs(Some("qq-main"), Some("G_PROACTIVE"), 10)
        .unwrap();
    assert!(
        logs.iter()
            .any(|l| l.trigger.contains("keyword:总结") && l.decision == "wake"),
        "expected keyword wake log: {logs:?}"
    );

    // 3. proactive 群返回 [SILENT] -> 不发送任何消息。
    ws_mock.push_dispatch(
        32,
        "GROUP_MESSAGE_CREATE",
        json!({
            "id": "SILENT_1", "group_openid": "G_SILENT", "content": "沉默处理一下",
            "message_type": 0,
            "author": {"member_openid": "M2", "member_nickname": "小红"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(20), || async {
            runtime
                .list_group_wake_logs(Some("qq-main"), Some("G_SILENT"), 10)
                .map(|logs| {
                    logs.iter()
                        .any(|l| l.decision == "wake" && l.run_id.is_some())
                })
                .unwrap_or(false)
        })
        .await,
        "silent group wake was not recorded"
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        !http_state
            .group_sends
            .lock()
            .unwrap()
            .iter()
            .any(|(g, _, _)| g == "G_SILENT"),
        "[SILENT] run must not send any message"
    );
    assert!(mgr.sessions.get("im:qq-main:group:G_SILENT").is_some());

    // 4. proactive 群未调用 im_send 时，最终文本照常发送且主动消息不带引用锚点。
    ws_mock.push_dispatch(
        33,
        "GROUP_MESSAGE_CREATE",
        json!({
            "id": "FINAL_1", "group_openid": "G_FINAL", "content": "直接回复一下",
            "message_type": 0,
            "author": {"member_openid": "M3", "member_nickname": "小刚"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(20), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_FINAL" && body_text(b).contains("PROACTIVE_FINAL_TEXT"))
        })
        .await,
        "proactive final text was not sent: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    {
        let sends = http_state.group_sends.lock().unwrap();
        let sent = sends
            .iter()
            .find(|(g, _, b)| g == "G_FINAL" && body_text(b).contains("PROACTIVE_FINAL_TEXT"))
            .unwrap();
        assert!(
            sent.2.get("msg_id").is_none(),
            "proactive final message must not carry a passive reply anchor: {:?}",
            sent.2
        );
        assert!(sent.2.get("msg_seq").is_none());
    }
    // Bot replies and im_send messages are persisted into the group timeline
    // as already-consumed rows so the UI sees a complete conversation without
    // feeding bot output back into the wake gate.
    assert!(
        wait_until(Duration::from_secs(5), || async {
            runtime
                .list_group_messages("qq-main", "G_FINAL", 20)
                .map(|rows| {
                    rows.iter().any(|r| {
                        r.content.contains("PROACTIVE_FINAL_TEXT") && r.consumed_at.is_some()
                    })
                })
                .unwrap_or(false)
        })
        .await,
        "proactive bot reply should be persisted in group timeline"
    );
    assert!(
        runtime
            .list_group_messages("qq-main", "G_PROACTIVE", 20)
            .unwrap()
            .iter()
            .any(|r| r.content.contains("大家好") && r.consumed_at.is_some()),
        "im_send message should be persisted in group timeline"
    );

    tokio::time::timeout(Duration::from_secs(10), mgr.stop_all())
        .await
        .expect("mgr.stop_all timed out");
    ws_mock.stop.store(true, Ordering::SeqCst);
    if let Some(j) = ws_mock.join.take() {
        let _ = j.join();
    }
    http_task.abort();
}

#[tokio::test]
async fn group_api_settings_timeline_logs_and_qq_status() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(blora_model_test::ScriptedProvider::new());
    let runtime = scripted_runtime(dir.path().join("state.sqlite"), provider);
    let mgr = ChannelManager::new(
        dir.path().join("channels"),
        dir.path().to_path_buf(),
        "http://127.0.0.1:1".to_owned(),
    );
    mgr.set_runtime(runtime.clone());
    let mut cfg = ChannelConfig::new("qq", "qq-main");
    cfg.enabled = false;
    cfg.app_id = Some("102011223".to_owned());
    cfg.app_secret = Some("qq-secret".to_owned());
    cfg.wake_classifier_provider = Some("openai".to_owned());
    cfg.wake_classifier_model = Some("mini".to_owned());
    cfg.timeline_retention_days = 14;
    cfg.timeline_max_messages_per_group = 1234;
    cfg.ark_template_id = Some("23".to_owned());
    mgr.store.save(&cfg).unwrap();
    mgr.groups
        .approve_group("qq-main", "qq", "G_API", Some("all"), None, now_ms())
        .unwrap();

    let now = chrono::Utc::now();
    runtime
        .insert_group_message(&blora_storage::GroupMessageRecord {
            seq: 0,
            id: "gm-api-1".to_owned(),
            channel_id: "qq-main".to_owned(),
            group_id: "G_API".to_owned(),
            message_id: "M_API_1".to_owned(),
            timestamp: now,
            sender_id: "U_API".to_owned(),
            sender_name: Some("接口测试".to_owned()),
            sender_role: Some("member".to_owned()),
            content: "接口时间线消息".to_owned(),
            mentions: vec![],
            reply_to_message_id: None,
            attachments: "[]".to_owned(),
            mentioned_bot: false,
            consumed_at: None,
            created_at: now,
            recalled_at: None,
        })
        .unwrap();
    runtime
        .insert_group_wake_log(&blora_storage::GroupWakeLogRecord {
            seq: 0,
            id: "gw-api-1".to_owned(),
            channel_id: "qq-main".to_owned(),
            group_id: "G_API".to_owned(),
            timestamp: now,
            trigger: "keyword:总结".to_owned(),
            decision: "wake".to_owned(),
            reason: "keyword:总结".to_owned(),
            run_id: Some("run-api-1".to_owned()),
            details: "{}".to_owned(),
        })
        .unwrap();

    let app = Router::new()
        .merge(super::api::management_routes::<()>())
        .layer(axum::Extension(mgr.clone()));

    // QQ 状态接口：离线时 online=false，并带全量消息权限诊断提示。
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/channels/qq/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let status_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(status_body["online"], json!(false));
    assert!(
        status_body["diagnostics"]["fullGroupMessageHint"]
            .as_str()
            .unwrap_or("")
            .contains("GROUP_MESSAGE_CREATE")
    );
    assert!(
        status_body["channels"][0]
            .get("platformPermissions")
            .is_some()
    );
    assert!(status_body["channels"][0].get("groupPermissions").is_some());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/channels/qq-main")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let channel_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert!(channel_body.get("platformPermissions").is_some());
    assert!(channel_body.get("groupPermissions").is_some());

    // 更新群设置。
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/channels/groups/settings")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "channelId": "qq-main",
                        "groupId": "G_API",
                        "groupMode": "observe",
                        "wakeKeywords": ["总结", "日报"],
                        "allowAtAll": true,
                        "quietHours": "23:00-08:00"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let settings_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(settings_body["groupMode"], json!("observe"));
    assert_eq!(settings_body["wakeKeywords"], json!(["总结", "日报"]));
    assert_eq!(settings_body["allowAtAll"], json!(true));
    assert_eq!(settings_body["quietHours"], json!("23:00-08:00"));

    // 群列表包含新设置字段。
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/channels/groups?channelId=qq-main")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let groups_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(groups_body["approved"][0]["groupMode"], json!("observe"));

    // 时间线分页接口。
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/channels/groups/timeline?channelId=qq-main&groupId=G_API&limit=10")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let timeline_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(timeline_body["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        timeline_body["messages"][0]["content"],
        json!("接口时间线消息")
    );

    // 按 sessionId 查询群时间线：创建绑定群作用域的会话。
    let group_sid = runtime
        .create_session(blora_storage::CreateSession {
            title: Some("QQ群 · G_API".to_owned()),
            workspace_path: dir.path().to_string_lossy().to_string(),
            mode: blora_types::Mode::Group,
            parent_session_id: None,
        })
        .unwrap();
    runtime
        .set_session_im_context(
            &group_sid,
            "im:qq-main:group:G_API",
            r#"{"platform":"qq","chat_type":"group","user_id":"u1"}"#,
        )
        .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/channels/groups/timeline?sessionId={group_sid}&limit=10"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let by_session_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(by_session_body["bound"], json!(true));
    assert_eq!(by_session_body["channelId"], json!("qq-main"));
    assert_eq!(by_session_body["groupId"], json!("G_API"));
    assert_eq!(by_session_body["messages"].as_array().unwrap().len(), 1);

    // 非群会话按 sessionId 查询返回 bound=false 空列表。
    let dm_sid = runtime
        .create_session(blora_storage::CreateSession {
            title: Some("普通会话".to_owned()),
            workspace_path: dir.path().to_string_lossy().to_string(),
            mode: blora_types::Mode::Agent,
            parent_session_id: None,
        })
        .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/channels/groups/timeline?sessionId={dm_sid}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let unbound_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(unbound_body["bound"], json!(false));
    assert_eq!(unbound_body["messages"].as_array().unwrap().len(), 0);

    // 唤醒日志接口。
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/channels/groups/wake-logs?channelId=qq-main&groupId=G_API&limit=10")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let logs_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(logs_body["logs"].as_array().unwrap().len(), 1);
    assert_eq!(logs_body["logs"][0]["decision"], json!("wake"));

    // 清空时间线接口。
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/channels/groups/timeline/clear")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"channelId": "qq-main", "groupId": "G_API"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let clear_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(clear_body["cleared"], json!(1));
    assert!(
        runtime
            .list_group_messages("qq-main", "G_API", 10)
            .unwrap()
            .is_empty()
    );

    // 更新渠道级 Group 设置：默认保留全部本地消息（不自动清理），并可切换自动清理。
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/channels/groups/channel-settings")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "channelId": "qq-main",
                        "timelineRetentionDays": 14,
                        "timelineMaxMessagesPerGroup": 1234,
                        "timelineAutoPrune": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let channel_settings_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(
        channel_settings_body["config"]["timelineAutoPrune"],
        json!(true),
        "unexpected response: {channel_settings_body}"
    );
    assert_eq!(
        channel_settings_body["config"]["timelineRetentionDays"],
        json!(14)
    );
    assert_eq!(
        channel_settings_body["config"]["timelineMaxMessagesPerGroup"],
        json!(1234)
    );

    // Old channel-update payloads that omit group settings must not reset them.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/channels/qq-main")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "id": "qq-main",
                        "platform": "qq",
                        "name": "QQ 主渠道",
                        "enabled": false,
                        "permissionMode": "auto",
                        "dmPolicy": "pairing",
                        "groupPolicy": "mention",
                        "allowAllUsers": false,
                        "allowedUsers": [],
                        "groupAllowedIds": [],
                        "requireMention": true,
                        "appId": "102011223",
                        "domain": "qq"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let stored = mgr.store.get("qq-main").unwrap().unwrap();
    assert_eq!(stored.wake_classifier_provider.as_deref(), Some("openai"));
    assert_eq!(stored.wake_classifier_model.as_deref(), Some("mini"));
    assert_eq!(stored.timeline_retention_days, 14);
    assert_eq!(stored.timeline_max_messages_per_group, 1234);
    assert!(stored.timeline_auto_prune);
    assert_eq!(stored.ark_template_id.as_deref(), Some("23"));
    assert_eq!(stored.app_secret.as_deref(), Some("qq-secret"));
}

#[derive(Default)]
struct GroupConcurrencyProvider {
    active: AtomicUsize,
    max_active: AtomicUsize,
}

impl GroupConcurrencyProvider {
    fn request_body(request: &blora_model::CompletionRequest) -> String {
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .and_then(|m| m.content.as_deref())
            .unwrap_or("");
        last_user
            .rsplit("</im-meta>\n")
            .next()
            .unwrap_or(last_user)
            .to_owned()
    }
}

impl blora_model::Provider for GroupConcurrencyProvider {
    fn name(&self) -> &str {
        "group-concurrency-test"
    }

    fn complete(
        &self,
        request: &blora_model::CompletionRequest,
        cancel: &blora_types::CancelToken,
        _on_event: &mut dyn FnMut(blora_model::StreamEvent) -> blora_types::Result<()>,
    ) -> blora_types::Result<Completion> {
        if cancel.is_cancelled() {
            return Err(blora_types::BloraError::Cancelled);
        }
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let body = Self::request_body(request);
        let has_tool_result = request.messages.iter().any(|m| m.role == "tool");
        let completion = if body.contains("NEEDS_APPROVAL") {
            if has_tool_result {
                Completion {
                    text: "APPROVAL_DONE_OK".to_owned(),
                    finish_reason: "stop".to_owned(),
                    ..Completion::default()
                }
            } else {
                Completion {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "call_group_approval_1".to_owned(),
                        name: "write_file".to_owned(),
                        arguments: json!({
                            "path": "group_approved.txt",
                            "contents": "approved-by-group"
                        })
                        .to_string(),
                    }],
                    finish_reason: "tool_calls".to_owned(),
                    ..Completion::default()
                }
            }
        } else if body.contains("MEDIA_CHECK") {
            let has_image = request
                .messages
                .iter()
                .any(|m| m.parts.iter().any(|part| part.is_image()));
            let has_local_file = request.messages.iter().any(|m| {
                let text = m.content.as_deref().unwrap_or("");
                text.contains("本地文件: .blora/attachments/im/")
                    && text.contains("附件 file report.txt")
            });
            Completion {
                text: if has_image && has_local_file {
                    "MEDIA_RECEIVED_OK".to_owned()
                } else {
                    format!("MEDIA_MISSING image={has_image} file={has_local_file}")
                },
                finish_reason: "stop".to_owned(),
                ..Completion::default()
            }
        } else {
            let (needle, reply) = if body.contains("PARALLEL_ALPHA") {
                ("PARALLEL_ALPHA", "ALPHA_REPLY_OK")
            } else if body.contains("PARALLEL_BETA") {
                ("PARALLEL_BETA", "BETA_REPLY_OK")
            } else if body.contains("AFTER_APPROVAL") {
                ("AFTER_APPROVAL", "AFTER_APPROVAL_OK")
            } else {
                ("", "FALLBACK_REPLY_OK")
            };
            if !needle.is_empty() {
                // Hold the call briefly so concurrent runs demonstrably overlap.
                std::thread::sleep(Duration::from_millis(350));
            }
            Completion {
                text: reply.to_owned(),
                finish_reason: "stop".to_owned(),
                ..Completion::default()
            }
        };
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(completion)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qq_group_parallel_mentions_and_approval_do_not_block_group() {
    let dir = tempfile::tempdir().unwrap();
    let ws_path = dir.path().join("ws");
    std::fs::create_dir_all(&ws_path).unwrap();

    let ws_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = ws_listener.local_addr().unwrap().port();
    let http_state = Arc::new(QqMockHttpState {
        token_calls: AtomicUsize::new(0),
        gateway_calls: AtomicUsize::new(0),
        group_sends: Mutex::new(Vec::new()),
        user_sends: Mutex::new(Vec::new()),
        interaction_acks: Mutex::new(Vec::new()),
        group_uploads: Mutex::new(Vec::new()),
    });
    let (http_base, http_task) = spawn_http_mock(qq_mock_router(http_state.clone(), ws_port)).await;
    let mut ws_mock = start_qq_ws_mock(ws_listener);

    let provider = Arc::new(GroupConcurrencyProvider::default());
    let mut config = RuntimeConfig::legacy();
    config.provider = ProviderSource::Explicit(provider.clone());
    let runtime = Arc::new(Runtime::with_config(
        blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap(),
        config,
    ));
    let mut state = test_app_state(ws_path.clone(), runtime.clone());
    state.daemon_mode = true;

    let mut cfg = ChannelConfig::new("qq", "qq-main");
    cfg.enabled = true;
    cfg.app_id = Some("102011223".to_owned());
    cfg.app_secret = Some("qq-e2e-secret".to_owned());
    cfg.base_url = Some(http_base.clone());
    cfg.permission_mode = "default".to_owned();
    cfg.group_policy = "mention".to_owned();
    cfg.workspace = Some(ws_path.to_string_lossy().to_string());
    cfg.allowed_users = vec!["U_APPROVER".to_owned()];
    cfg.validate(true).unwrap();

    let mgr = ChannelManager::new(
        dir.path().join("channels"),
        ws_path.clone(),
        http_base.clone(),
    );
    mgr.store.save(&cfg).unwrap();
    let now = now_ms();
    mgr.groups
        .approve_group("qq-main", "qq", "G_LANE", Some("all"), None, now)
        .unwrap();
    mgr.groups
        .update_group_settings(
            "qq-main",
            "G_LANE",
            GroupSettingsPatch {
                group_mode: Some("mention".to_owned()),
                ..GroupSettingsPatch::default()
            },
        )
        .unwrap();
    mgr.start_all(state.clone()).await;
    assert!(
        wait_until(Duration::from_secs(10), || async {
            mgr.status_info("qq-main")
                .await
                .map(|s| s.state == "online")
                .unwrap_or(false)
        })
        .await,
        "QQ channel did not become online"
    );

    // 1. Two members @ the bot simultaneously -> both runs execute in parallel.
    ws_mock.push_dispatch(
        20,
        "GROUP_AT_MESSAGE_CREATE",
        json!({
            "id": "LANE_A_1", "group_openid": "G_LANE", "content": " PARALLEL_ALPHA ",
            "message_type": 0, "author": {"member_openid": "M_ALPHA", "member_nickname": "甲"}
        }),
    );
    ws_mock.push_dispatch(
        21,
        "GROUP_AT_MESSAGE_CREATE",
        json!({
            "id": "LANE_B_1", "group_openid": "G_LANE", "content": " PARALLEL_BETA ",
            "message_type": 0, "author": {"member_openid": "M_BETA", "member_nickname": "乙"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(20), || async {
            let sends = http_state.group_sends.lock().unwrap();
            sends
                .iter()
                .any(|(g, _, b)| g == "G_LANE" && body_text(b).contains("ALPHA_REPLY_OK"))
                && sends
                    .iter()
                    .any(|(g, _, b)| g == "G_LANE" && body_text(b).contains("BETA_REPLY_OK"))
        })
        .await,
        "parallel group replies not both delivered: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    assert!(
        provider.max_active.load(Ordering::SeqCst) >= 2,
        "two group @ runs should overlap, max_active={}",
        provider.max_active.load(Ordering::SeqCst)
    );
    let base_sid = mgr
        .sessions
        .get("im:qq-main:group:G_LANE")
        .expect("visible group anchor session should exist");
    let alpha_sid = mgr
        .sessions
        .get("im:qq-main:group:G_LANE:lane:M_ALPHA")
        .expect("alpha lane session");
    let beta_sid = mgr
        .sessions
        .get("im:qq-main:group:G_LANE:lane:M_BETA")
        .expect("beta lane session");
    assert_ne!(alpha_sid, beta_sid);
    for sid_str in [base_sid, alpha_sid, beta_sid] {
        let sid = SessionId::parse(&sid_str).unwrap();
        let projection = runtime.show_session(&sid).unwrap();
        assert!(
            projection
                .session
                .as_ref()
                .is_some_and(|s| s.mode == Mode::Group),
            "group lane session must use Mode::Group"
        );
    }

    // 2. A tool approval pending in one member's run must not block other members.
    ws_mock.push_dispatch(
        22,
        "GROUP_AT_MESSAGE_CREATE",
        json!({
            "id": "LANE_C_1", "group_openid": "G_LANE", "content": " NEEDS_APPROVAL ",
            "message_type": 0, "author": {"member_openid": "M_GAMMA", "member_nickname": "丙"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(15), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_LANE" && body_text(b).contains("工具调用审批"))
        })
        .await,
        "group approval prompt not sent: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    assert!(!ws_path.join("group_approved.txt").exists());

    ws_mock.push_dispatch(
        23,
        "GROUP_AT_MESSAGE_CREATE",
        json!({
            "id": "LANE_D_1", "group_openid": "G_LANE", "content": " AFTER_APPROVAL ",
            "message_type": 0, "author": {"member_openid": "M_DELTA", "member_nickname": "丁"}
        }),
    );
    assert!(
        wait_until(Duration::from_secs(15), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_LANE" && body_text(b).contains("AFTER_APPROVAL_OK"))
        })
        .await,
        "another member's @ was blocked by pending approval: {:?}",
        http_state.group_sends.lock().unwrap()
    );
    assert!(
        !ws_path.join("group_approved.txt").exists(),
        "approval must still be pending while other member got a reply"
    );

    // 3. A privileged member approves the pending tool call -> that run resumes.
    ws_mock.push_dispatch(
    24,
    "GROUP_AT_MESSAGE_CREATE",
    json!({
        "id": "LANE_APPROVE_1", "group_openid": "G_LANE", "content": " /approve ",
        "message_type": 0, "author": {"member_openid": "U_APPROVER", "member_nickname": "管理员"}
    }),
);
    assert!(
        wait_until(Duration::from_secs(20), || async {
            ws_path.join("group_approved.txt").exists()
                && http_state
                    .group_sends
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(g, _, b)| g == "G_LANE" && body_text(b).contains("APPROVAL_DONE_OK"))
        })
        .await,
        "approval from group did not resume the lane run: sends={:?}",
        http_state.group_sends.lock().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(ws_path.join("group_approved.txt")).unwrap(),
        "approved-by-group"
    );

    // 4. Inbound QQ image + file attachments are downloaded into the workspace
    // and delivered to the model (image as a content part, file as a local path).
    let media_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let media_addr = media_listener.local_addr().unwrap();
    let media_task = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        for stream in media_listener.incoming().take(2) {
            let Ok(mut stream) = stream else {
                continue;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let (content_type, body): (&str, &[u8]) = if request.contains("report.txt") {
                ("text/plain", b"hello")
            } else {
                ("image/png", b"\x89PNG\r\n\x1a\nfake")
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });
    ws_mock.push_dispatch(
        25,
        "GROUP_AT_MESSAGE_CREATE",
        json!({
            "id": "LANE_MEDIA_1", "group_openid": "G_LANE", "content": " MEDIA_CHECK ",
            "message_type": 0,
            "author": {"member_openid": "M_MEDIA", "member_nickname": "媒体"},
            "attachments": [
                {
                    "content_type": "image/png", "filename": "pic.png",
                    "url": format!("http://{media_addr}/pic.png"), "size": 12
                },
                {
                    "content_type": "text/plain", "filename": "report.txt",
                    "url": format!("http://{media_addr}/report.txt"), "size": 5
                }
            ]
        }),
    );
    assert!(
        wait_until(Duration::from_secs(20), || async {
            http_state
                .group_sends
                .lock()
                .unwrap()
                .iter()
                .any(|(g, _, b)| g == "G_LANE" && body_text(b).contains("MEDIA_RECEIVED_OK"))
        })
        .await,
        "inbound QQ media was not delivered to the model: sends={:?}",
        http_state.group_sends.lock().unwrap()
    );
    let _ = media_task.join();

    tokio::time::timeout(Duration::from_secs(10), mgr.stop_all())
        .await
        .expect("mgr.stop_all timed out");
    ws_mock.stop.store(true, Ordering::SeqCst);
    if let Some(j) = ws_mock.join.take() {
        let _ = j.join();
    }
    http_task.abort();
}
