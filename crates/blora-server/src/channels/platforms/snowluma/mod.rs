// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! SnowLuma (OneBot v11) channel adapter.
//!
//! Supports all four SnowLuma network modes: forward WebSocket (`wsServers`),
//! reverse WebSocket (`wsClients`), HTTP actions with SSE events (`httpServers`
//! + `enableSse`), and HTTP actions with webhook event reports (`httpClients`).

pub(crate) mod outbound;
pub(crate) mod parse;
pub(crate) mod transport;

use super::super::adapter::{
    AdapterError, AdapterRunContext, BoxFuture, ChannelAdapter, ChannelEvent, ChannelState,
    ChatTarget, ChatType, SendOptions, SendReceipt, chunk_text,
};
use super::super::ws_util::hex_lower;
use axum::response::IntoResponse;
use blora_types::channels::{
    ChannelConfig, SNOWLUMA_MODE_HTTP_SSE, SNOWLUMA_MODE_HTTP_WEBHOOK, SNOWLUMA_MODE_WEBSOCKET,
    SNOWLUMA_MODE_WEBSOCKET_REVERSE,
};
use outbound::{MAX_IMAGE_BYTES, MAX_MEDIA_BYTES, OutPart, parse_rich_parts, resolve_local_media};
use parse::{ParsedMessage, parse_message_event, value_to_id};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use transport::{WsLink, run_forward_ws_blocking, run_http_webhook_loop, run_sse_blocking};

const MAX_MESSAGE_LENGTH: usize = 3000;
const SEEN_CAP: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TargetInfo {
    Group {
        group_id: String,
    },
    Private {
        user_id: String,
        temp_group: Option<String>,
    },
}

#[derive(Default)]
struct SeenSet {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl SeenSet {
    fn remember(&mut self, key: String) -> bool {
        if !self.set.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > SEEN_CAP {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

pub(crate) struct SnowLumaShared {
    pub(crate) channel_id: String,
    pub(crate) access_token: String,
    pub(crate) mode: String,
    pub(crate) base_url: String,
    pub(crate) ws_url: String,
    pub(crate) http_base_configured: bool,
    pub(crate) ctx: Mutex<Option<AdapterRunContext>>,
    pub(crate) forward_link: Mutex<Option<Arc<WsLink>>>,
    pub(crate) reverse_links: Mutex<Vec<Arc<WsLink>>>,
    seen: Mutex<SeenSet>,
    targets: Mutex<HashMap<String, TargetInfo>>,
    names: Mutex<HashMap<String, (Option<String>, Instant)>>,
    self_id: Mutex<Option<String>>,
    last_typing: Mutex<HashMap<String, Instant>>,
    action_seq: AtomicU64,
    pub(crate) sse_cursor: Mutex<Option<String>>,
    closed: AtomicBool,
}

impl SnowLumaShared {
    pub(crate) fn new(cfg: &ChannelConfig) -> Self {
        Self {
            channel_id: cfg.id.clone(),
            access_token: cfg.token.clone().unwrap_or_default().trim().to_owned(),
            mode: cfg.snowluma_mode(),
            base_url: cfg.snowluma_http_base(),
            ws_url: cfg.snowluma_ws_url(),
            http_base_configured: cfg
                .base_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            ctx: Mutex::new(None),
            forward_link: Mutex::new(None),
            reverse_links: Mutex::new(Vec::new()),
            seen: Mutex::new(SeenSet::default()),
            targets: Mutex::new(HashMap::new()),
            names: Mutex::new(HashMap::new()),
            self_id: Mutex::new(None),
            last_typing: Mutex::new(HashMap::new()),
            action_seq: AtomicU64::new(1),
            sse_cursor: Mutex::new(None),
            closed: AtomicBool::new(false),
        }
    }

    pub(crate) fn set_ctx(&self, ctx: Option<AdapterRunContext>) {
        *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = ctx;
    }

    pub(crate) fn set_status(&self, state: ChannelState, error: Option<String>) {
        if let Some(ctx) = self.ctx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            ctx.set_status(state, error);
        }
    }

    fn remember_seen(&self, key: String) -> bool {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remember(key)
    }

    fn record_target(&self, chat_id: &str, target: TargetInfo) {
        self.targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id.to_owned(), target);
    }

    pub(crate) fn target(&self, chat_id: &str) -> Option<TargetInfo> {
        self.targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(chat_id)
            .cloned()
    }

    fn note_self_id(&self, self_id: Option<String>) {
        if let Some(self_id) = self_id {
            *self.self_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(self_id);
        }
    }

    fn build_event(&self, value: &Value) -> Option<ChannelEvent> {
        let post_type = value.get("post_type").and_then(serde_json::Value::as_str)?;
        match post_type {
            "message" => {
                let parsed: ParsedMessage = parse_message_event(&self.channel_id, value)?;
                self.note_self_id(parsed.self_id.clone());
                if !self.remember_seen(parsed.dedup_key.clone()) {
                    return None;
                }
                let msg = parsed.message;
                match msg.chat_type {
                    ChatType::Group => self.record_target(
                        &msg.chat_id,
                        TargetInfo::Group {
                            group_id: msg.chat_id.clone(),
                        },
                    ),
                    ChatType::Dm => self.record_target(
                        &msg.chat_id,
                        TargetInfo::Private {
                            user_id: msg.user_id.clone(),
                            temp_group: parsed.temp_group_id.clone(),
                        },
                    ),
                }
                if msg.chat_type == ChatType::Group && !msg.mentioned_bot {
                    Some(ChannelEvent::GroupObserved(msg))
                } else {
                    Some(ChannelEvent::Message(msg))
                }
            }
            "notice" => {
                let notice_type = value
                    .get("notice_type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let sub_type = value
                    .get("sub_type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if notice_type == "bot_offline" {
                    tracing::warn!(
                        channel = %self.channel_id,
                        notice_type,
                        sub_type,
                        tag = value.get("tag").and_then(serde_json::Value::as_str).unwrap_or(""),
                        message = value.get("message").and_then(serde_json::Value::as_str).unwrap_or(""),
                        "SnowLuma 上报机器人账号离线"
                    );
                } else if notice_type == "group_recall" {
                    let group_id = value.get("group_id").and_then(value_to_id);
                    let message_id = value.get("message_id").and_then(value_to_id);
                    let operator_id = value.get("operator_id").and_then(value_to_id);
                    tracing::info!(
                        channel = %self.channel_id,
                        group_id = group_id.as_deref().unwrap_or(""),
                        message_id = message_id.as_deref().unwrap_or(""),
                        operator_id = operator_id.as_deref().unwrap_or(""),
                        "SnowLuma 群消息撤回通知"
                    );
                    if let (Some(group_id), Some(message_id)) = (group_id, message_id) {
                        return Some(ChannelEvent::MessageRecalled {
                            channel_id: self.channel_id.clone(),
                            group_id,
                            message_id,
                            operator_id,
                        });
                    }
                } else {
                    tracing::info!(
                        channel = %self.channel_id,
                        notice_type,
                        sub_type,
                        group_id = value.get("group_id").and_then(value_to_id).unwrap_or_default(),
                        user_id = value.get("user_id").and_then(value_to_id).unwrap_or_default(),
                        operator_id = value.get("operator_id").and_then(value_to_id).unwrap_or_default(),
                        "SnowLuma 通知事件"
                    );
                }
                None
            }
            "request" => {
                tracing::info!(
                    channel = %self.channel_id,
                    request_type = value.get("request_type").and_then(serde_json::Value::as_str).unwrap_or(""),
                    sub_type = value.get("sub_type").and_then(serde_json::Value::as_str).unwrap_or(""),
                    user_id = value.get("user_id").and_then(value_to_id).unwrap_or_default(),
                    group_id = value.get("group_id").and_then(value_to_id).unwrap_or_default(),
                    comment = value.get("comment").and_then(serde_json::Value::as_str).unwrap_or(""),
                    "SnowLuma 请求事件"
                );
                None
            }
            "meta_event" => {
                tracing::debug!(
                    channel = %self.channel_id,
                    meta_event_type = value
                        .get("meta_event_type")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(""),
                    sub_type = value.get("sub_type").and_then(serde_json::Value::as_str).unwrap_or(""),
                    "SnowLuma 元事件"
                );
                None
            }
            _ => None,
        }
    }

    pub(crate) fn handle_event_blocking(&self, value: Value) {
        let Some(event) = self.build_event(&value) else {
            return;
        };
        let ctx = self.ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(ctx) = ctx {
            let _ = ctx.inbound.blocking_send(event);
        }
    }

    pub(crate) async fn handle_event_async(&self, value: Value) {
        let Some(event) = self.build_event(&value) else {
            return;
        };
        let ctx = self.ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(ctx) = ctx {
            let _ = tokio::time::timeout(Duration::from_secs(5), ctx.inbound.send(event)).await;
        }
    }

    async fn ws_call(
        &self,
        link: &Arc<WsLink>,
        action: &str,
        params: Value,
    ) -> Result<Value, AdapterError> {
        let seq = self.action_seq.fetch_add(1, Ordering::Relaxed);
        let echo = format!("blora-{}-{seq}", self.channel_id);
        let frame = json!({
            "action": action,
            "params": params,
            "echo": echo,
        })
        .to_string();
        let response = link.call(&echo, frame).await?;
        transport::parse_action_response(response)
    }

    pub(crate) async fn call_action(
        self: &Arc<Self>,
        action: &str,
        params: Value,
    ) -> Result<Value, AdapterError> {
        match self.mode.as_str() {
            SNOWLUMA_MODE_WEBSOCKET => {
                let link = self
                    .forward_link
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .ok_or_else(|| AdapterError::retryable("SnowLuma WebSocket 未连接"))?;
                self.ws_call(&link, action, params).await
            }
            SNOWLUMA_MODE_WEBSOCKET_REVERSE => {
                let links: Vec<Arc<WsLink>> = {
                    let guard = self.reverse_links.lock().unwrap_or_else(|e| e.into_inner());
                    guard
                        .iter()
                        .rev()
                        .filter(|link| link.role.supports_api())
                        .cloned()
                        .collect()
                };
                let mut last_err: Option<AdapterError> = None;
                for link in links {
                    match self.ws_call(&link, action, params.clone()).await {
                        Ok(value) => return Ok(value),
                        Err(err) => last_err = Some(err),
                    }
                }
                if let Some(err) = last_err.filter(|_| !self.http_base_configured) {
                    return Err(err);
                }
                if self.http_base_configured {
                    let base = self.base_url.clone();
                    let token = self.access_token.clone();
                    let action = action.to_owned();
                    return tokio::task::spawn_blocking(move || {
                        transport::http_action(&base, &token, &action, params)
                    })
                    .await
                    .map_err(|e| AdapterError::retryable(format!("SnowLuma 动作任务异常: {e}")))?;
                }
                Err(AdapterError::retryable(
                    "SnowLuma 反向 WebSocket 未连接或角色不支持动作（请将 SnowLuma wsClients.role 设为 Universal 或 Api）",
                ))
            }
            SNOWLUMA_MODE_HTTP_SSE | SNOWLUMA_MODE_HTTP_WEBHOOK => {
                let base = self.base_url.clone();
                let token = self.access_token.clone();
                let action = action.to_owned();
                tokio::task::spawn_blocking(move || {
                    transport::http_action(&base, &token, &action, params)
                })
                .await
                .map_err(|e| AdapterError::retryable(format!("SnowLuma 动作任务异常: {e}")))?
            }
            other => Err(AdapterError::fatal(format!(
                "未知 SnowLuma 连接模式: {other}"
            ))),
        }
    }

    fn close_links(&self) {
        if let Some(link) = self
            .forward_link
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            link.close();
        }
        let mut links = self.reverse_links.lock().unwrap_or_else(|e| e.into_inner());
        for link in links.drain(..) {
            link.close();
        }
    }
}

#[derive(Default)]
pub(crate) struct SnowLumaRegistry {
    inner: Mutex<HashMap<String, Weak<SnowLumaShared>>>,
}

impl SnowLumaRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn register(&self, channel_id: &str, shared: &Arc<SnowLumaShared>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel_id.to_owned(), Arc::downgrade(shared));
    }

    pub(crate) fn lookup(&self, channel_id: &str) -> Option<Arc<SnowLumaShared>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(channel_id)
            .and_then(Weak::upgrade)
    }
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

pub(crate) fn callback_token(access_token: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, access_token.as_bytes());
    let tag = ring::hmac::sign(&key, b"snowluma-webhook");
    hex_lower(tag.as_ref())
}

pub(crate) fn verify_callback_token(access_token: &str, token: &str) -> bool {
    if access_token.is_empty() || token.is_empty() {
        return false;
    }
    let expected = callback_token(access_token);
    constant_time_eq(expected.as_bytes(), token.as_bytes())
}

pub(crate) fn verify_http_signature(access_token: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(header) = header else {
        return true;
    };
    let Some(expected_sig) = header.trim().strip_prefix("sha1=") else {
        return false;
    };
    if access_token.is_empty() {
        return false;
    }
    let key = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        access_token.as_bytes(),
    );
    let tag = ring::hmac::sign(&key, body);
    let actual = hex_lower(tag.as_ref());
    constant_time_eq(
        actual.as_bytes(),
        expected_sig.trim().to_ascii_lowercase().as_bytes(),
    )
}

pub(crate) fn callback_url(cfg: &ChannelConfig, channel_id: &str, daemon_base: &str) -> String {
    let base = match cfg
        .webhook_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(base) => base.trim_end_matches('/').to_owned(),
        None => {
            if let Some(listen) = cfg
                .webhook_listen
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let port = listen
                    .rsplit(':')
                    .next()
                    .and_then(|p| p.parse::<u16>().ok())
                    .unwrap_or(0);
                format!("http://127.0.0.1:{port}")
            } else {
                daemon_base.trim_end_matches('/').to_owned()
            }
        }
    };
    let access_token = cfg.token.clone().unwrap_or_default();
    format!(
        "{base}/webhooks/snowluma/{channel_id}/{}",
        callback_token(access_token.trim())
    )
}

pub(crate) async fn handle_http_report(
    shared: &Arc<SnowLumaShared>,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> axum::response::Response {
    let signature = headers.get("x-signature").and_then(|v| v.to_str().ok());
    if !verify_http_signature(&shared.access_token, body, signature) {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error": "invalid signature"})),
        )
            .into_response();
    }
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": "invalid json"})),
        )
            .into_response();
    };
    shared.handle_event_async(value).await;
    axum::http::StatusCode::OK.into_response()
}

pub(crate) fn snowluma_router(shared: Arc<SnowLumaShared>) -> axum::Router {
    use axum::extract::ws::WebSocketUpgrade;
    use axum::extract::{DefaultBodyLimit, Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;

    async fn ws_handler(
        State(shared): State<Arc<SnowLumaShared>>,
        Path((channel_id, token)): Path<(String, String)>,
        headers: HeaderMap,
        ws: WebSocketUpgrade,
    ) -> axum::response::Response {
        if channel_id != shared.channel_id || !verify_callback_token(&shared.access_token, &token) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let role = headers
            .get("x-client-role")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        ws.on_upgrade(move |socket| transport::serve_reverse_ws(socket, shared, role))
    }

    async fn http_handler(
        State(shared): State<Arc<SnowLumaShared>>,
        Path((channel_id, token)): Path<(String, String)>,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> axum::response::Response {
        if channel_id != shared.channel_id || !verify_callback_token(&shared.access_token, &token) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        handle_http_report(&shared, &headers, &body).await
    }

    axum::Router::new()
        .route(
            "/webhooks/snowluma/{channel_id}/{token}",
            get(ws_handler).post(http_handler),
        )
        .route("/webhooks/health", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .with_state(shared)
}

pub(crate) struct SnowLumaAdapter {
    cfg: ChannelConfig,
    shared: Arc<SnowLumaShared>,
}

impl SnowLumaAdapter {
    pub(crate) fn new(cfg: &ChannelConfig) -> Self {
        let shared = Arc::new(SnowLumaShared::new(cfg));
        Self {
            cfg: cfg.clone(),
            shared,
        }
    }

    pub(crate) fn shared(&self) -> Arc<SnowLumaShared> {
        Arc::clone(&self.shared)
    }

    async fn start_optional_listener(
        &self,
    ) -> Result<Option<tokio::task::JoinHandle<()>>, AdapterError> {
        let Some(addr) = self
            .cfg
            .webhook_listen
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| {
            AdapterError::retryable(format!("SnowLuma 独立回调监听绑定失败 ({addr}): {e}"))
        })?;
        let router = snowluma_router(Arc::clone(&self.shared));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Some(handle))
    }

    async fn send_segments(
        &self,
        kind: &TargetInfo,
        segments: Vec<Value>,
    ) -> Result<SendReceipt, AdapterError> {
        if segments.is_empty() {
            return Ok(SendReceipt::default());
        }
        let (action, params) = match kind {
            TargetInfo::Group { group_id } => (
                "send_group_msg",
                json!({
                    "group_id": group_id,
                    "message": segments,
                    "auto_escape": false,
                }),
            ),
            TargetInfo::Private {
                user_id,
                temp_group,
            } => {
                let mut params = json!({
                    "user_id": user_id,
                    "message": segments,
                    "auto_escape": false,
                });
                if let Some(group_id) = temp_group {
                    params["group_id"] = json!(group_id);
                }
                ("send_private_msg", params)
            }
        };
        let data = self.shared.call_action(action, params).await?;
        let message_id = data
            .get("message_id")
            .and_then(value_to_id)
            .or_else(|| data.as_str().map(str::to_owned));
        Ok(SendReceipt {
            message_id,
            ..SendReceipt::default()
        })
    }

    async fn send_plain_text(
        &self,
        kind: &TargetInfo,
        text: &str,
        anchor: Option<&str>,
        receipt: &mut SendReceipt,
        first_sent: &mut bool,
        last_error: &mut Option<AdapterError>,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        for chunk in chunk_text(trimmed, MAX_MESSAGE_LENGTH) {
            let mut segments = Vec::new();
            if !*first_sent && let Some(anchor) = anchor {
                segments.push(json!({"type": "reply", "data": {"id": anchor}}));
            }
            segments.push(json!({"type": "text", "data": {"text": chunk}}));
            match self.send_segments(kind, segments).await {
                Ok(source) => {
                    merge_receipt(receipt, source);
                    *first_sent = true;
                }
                Err(err) => {
                    *last_error = Some(err);
                    break;
                }
            }
        }
    }

    async fn flush_pending(
        &self,
        kind: &TargetInfo,
        pending: &mut Vec<Value>,
        pending_chars: &mut usize,
        anchor: Option<&str>,
        receipt: &mut SendReceipt,
        first_sent: &mut bool,
        last_error: &mut Option<AdapterError>,
    ) {
        if pending.is_empty() {
            return;
        }
        let mut segments = std::mem::take(pending);
        *pending_chars = 0;
        if !*first_sent && let Some(anchor) = anchor {
            segments.insert(0, json!({"type": "reply", "data": {"id": anchor}}));
        }
        match self.send_segments(kind, segments).await {
            Ok(source) => {
                merge_receipt(receipt, source);
                *first_sent = true;
            }
            Err(err) => *last_error = Some(err),
        }
    }

    async fn send_media_message(
        &self,
        kind: &TargetInfo,
        mut segments: Vec<Value>,
        anchor: Option<&str>,
        receipt: &mut SendReceipt,
        first_sent: &mut bool,
        last_error: &mut Option<AdapterError>,
    ) -> bool {
        if !*first_sent && let Some(anchor) = anchor {
            segments.insert(0, json!({"type": "reply", "data": {"id": anchor}}));
        }
        match self.send_segments(kind, segments).await {
            Ok(source) => {
                merge_receipt(receipt, source);
                *first_sent = true;
                true
            }
            Err(err) => {
                *last_error = Some(err);
                false
            }
        }
    }

    async fn send_rich(
        &self,
        target: &ChatTarget,
        text: &str,
        reply_to: Option<&str>,
        options: &SendOptions,
        forced_kind: Option<TargetInfo>,
    ) -> Result<SendReceipt, AdapterError> {
        let kind = forced_kind
            .or_else(|| self.shared.target(&target.chat_id))
            .unwrap_or_else(|| TargetInfo::Private {
                user_id: target.chat_id.clone(),
                temp_group: None,
            });
        let anchor = reply_to
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                target
                    .reply_anchor_message_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
            });
        let parts = parse_rich_parts(text, options.allow_at_all);
        let mut receipt = SendReceipt::default();
        let mut first_sent = false;
        let mut last_error: Option<AdapterError> = None;
        let mut pending: Vec<Value> = Vec::new();
        let mut pending_chars = 0usize;

        for part in parts {
            match part {
                OutPart::Text(t) => {
                    for chunk in chunk_text(&t, MAX_MESSAGE_LENGTH) {
                        let len = chunk.chars().count();
                        if pending_chars > 0 && pending_chars + len > MAX_MESSAGE_LENGTH {
                            self.flush_pending(
                                &kind,
                                &mut pending,
                                &mut pending_chars,
                                anchor.as_deref(),
                                &mut receipt,
                                &mut first_sent,
                                &mut last_error,
                            )
                            .await;
                        }
                        pending.push(json!({"type": "text", "data": {"text": chunk}}));
                        pending_chars += len;
                        if pending_chars >= MAX_MESSAGE_LENGTH {
                            self.flush_pending(
                                &kind,
                                &mut pending,
                                &mut pending_chars,
                                anchor.as_deref(),
                                &mut receipt,
                                &mut first_sent,
                                &mut last_error,
                            )
                            .await;
                        }
                    }
                }
                OutPart::At(qq) => {
                    pending.push(json!({"type": "at", "data": {"qq": qq}}));
                }
                OutPart::AtAll => {
                    pending.push(json!({"type": "at", "data": {"qq": "all"}}));
                }
                OutPart::Image { alt, src } => {
                    self.flush_pending(
                        &kind,
                        &mut pending,
                        &mut pending_chars,
                        anchor.as_deref(),
                        &mut receipt,
                        &mut first_sent,
                        &mut last_error,
                    )
                    .await;
                    let segment = if src.starts_with("http://") || src.starts_with("https://") {
                        Ok(json!({
                            "type": "image",
                            "data": {
                                "file": src,
                                "url": src,
                                "summary": alt,
                            }
                        }))
                    } else {
                        resolve_local_media(options.workspace.as_deref(), &src, MAX_IMAGE_BYTES)
                            .map(|(bytes, _name)| {
                                use base64::Engine as _;
                                let encoded =
                                    base64::engine::general_purpose::STANDARD.encode(&bytes);
                                json!({
                                    "type": "image",
                                    "data": {
                                        "file": format!("base64://{encoded}"),
                                        "summary": alt,
                                    }
                                })
                            })
                    };
                    match segment {
                        Ok(seg) => {
                            let ok = self
                                .send_media_message(
                                    &kind,
                                    vec![seg],
                                    anchor.as_deref(),
                                    &mut receipt,
                                    &mut first_sent,
                                    &mut last_error,
                                )
                                .await;
                            if !ok {
                                receipt
                                    .failures
                                    .push("图片发送失败，已降级为文本".to_owned());
                                let fallback =
                                    if src.starts_with("http://") || src.starts_with("https://") {
                                        if alt.trim().is_empty() {
                                            src.clone()
                                        } else {
                                            format!("[图片: {alt}] {src}")
                                        }
                                    } else if alt.trim().is_empty() {
                                        format!("[图片] {src}")
                                    } else {
                                        format!("[图片: {alt}] {src}")
                                    };
                                self.send_plain_text(
                                    &kind,
                                    &fallback,
                                    anchor.as_deref(),
                                    &mut receipt,
                                    &mut first_sent,
                                    &mut last_error,
                                )
                                .await;
                            }
                        }
                        Err(err) => {
                            receipt
                                .failures
                                .push(format!("图片无法读取，已保留为文本: {err}"));
                            let fallback = if alt.trim().is_empty() {
                                format!("![图片]({src})")
                            } else {
                                format!("![{alt}]({src})")
                            };
                            self.send_plain_text(
                                &kind,
                                &fallback,
                                anchor.as_deref(),
                                &mut receipt,
                                &mut first_sent,
                                &mut last_error,
                            )
                            .await;
                        }
                    }
                }
                OutPart::Record { name, src } | OutPart::Video { name, src } => {
                    let is_record = matches!(
                        parse_rich_parts(&format!("[{name}]({src})"), options.allow_at_all).first(),
                        Some(OutPart::Record { .. })
                    );
                    self.flush_pending(
                        &kind,
                        &mut pending,
                        &mut pending_chars,
                        anchor.as_deref(),
                        &mut receipt,
                        &mut first_sent,
                        &mut last_error,
                    )
                    .await;
                    let source = if src.starts_with("http://") || src.starts_with("https://") {
                        Ok(src.clone())
                    } else {
                        resolve_local_media(options.workspace.as_deref(), &src, MAX_MEDIA_BYTES)
                            .map(|(bytes, _)| {
                                use base64::Engine as _;
                                format!(
                                    "base64://{}",
                                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                                )
                            })
                    };
                    let seg_type = if is_record { "record" } else { "video" };
                    match source {
                        Ok(file) => {
                            let ok = self
                                .send_media_message(
                                    &kind,
                                    vec![json!({
                                        "type": seg_type,
                                        "data": {"file": file},
                                    })],
                                    anchor.as_deref(),
                                    &mut receipt,
                                    &mut first_sent,
                                    &mut last_error,
                                )
                                .await;
                            if !ok {
                                receipt
                                    .failures
                                    .push(format!("{seg_type} 发送失败，已降级为文本"));
                                let label = if is_record { "语音" } else { "视频" };
                                let fallback = if name.trim().is_empty() {
                                    format!("[{label}] {src}")
                                } else {
                                    format!("[{label}: {name}] {src}")
                                };
                                self.send_plain_text(
                                    &kind,
                                    &fallback,
                                    anchor.as_deref(),
                                    &mut receipt,
                                    &mut first_sent,
                                    &mut last_error,
                                )
                                .await;
                            }
                        }
                        Err(err) => {
                            receipt
                                .failures
                                .push(format!("媒体无法读取，已保留为文本: {err}"));
                            let label = if is_record { "语音" } else { "视频" };
                            self.send_plain_text(
                                &kind,
                                &format!("[{label}] {src}"),
                                anchor.as_deref(),
                                &mut receipt,
                                &mut first_sent,
                                &mut last_error,
                            )
                            .await;
                        }
                    }
                }
                OutPart::File { name, src } => {
                    self.flush_pending(
                        &kind,
                        &mut pending,
                        &mut pending_chars,
                        anchor.as_deref(),
                        &mut receipt,
                        &mut first_sent,
                        &mut last_error,
                    )
                    .await;
                    match resolve_local_media(options.workspace.as_deref(), &src, MAX_MEDIA_BYTES) {
                        Ok((bytes, resolved_name)) => {
                            use base64::Engine as _;
                            let display_name = if name.trim().is_empty() {
                                resolved_name.clone()
                            } else {
                                name.clone()
                            };
                            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            let file = format!("base64://{encoded}");
                            let (action, params) = match &kind {
                                TargetInfo::Group { group_id } => (
                                    "upload_group_file",
                                    json!({
                                        "group_id": group_id,
                                        "file": file,
                                        "name": display_name,
                                        "upload_file": true,
                                    }),
                                ),
                                TargetInfo::Private { user_id, .. } => (
                                    "upload_private_file",
                                    json!({
                                        "user_id": user_id,
                                        "file": file,
                                        "name": display_name,
                                        "upload_file": true,
                                    }),
                                ),
                            };
                            match self.shared.call_action(action, params).await {
                                Ok(data) => {
                                    if let Some(file_id) = data.get("file_id").and_then(value_to_id)
                                    {
                                        receipt.message_id = Some(file_id);
                                    }
                                    first_sent = true;
                                }
                                Err(err) => {
                                    receipt.failures.push(format!(
                                        "文件发送失败，已降级为文本: {}",
                                        err.message
                                    ));
                                    self.send_plain_text(
                                        &kind,
                                        &format!("[文件: {display_name}] {src}"),
                                        anchor.as_deref(),
                                        &mut receipt,
                                        &mut first_sent,
                                        &mut last_error,
                                    )
                                    .await;
                                }
                            }
                        }
                        Err(err) => {
                            receipt
                                .failures
                                .push(format!("文件无法读取，已保留为文本: {err}"));
                            self.send_plain_text(
                                &kind,
                                &format!("[{name}]({src})"),
                                anchor.as_deref(),
                                &mut receipt,
                                &mut first_sent,
                                &mut last_error,
                            )
                            .await;
                        }
                    }
                }
            }
        }
        self.flush_pending(
            &kind,
            &mut pending,
            &mut pending_chars,
            anchor.as_deref(),
            &mut receipt,
            &mut first_sent,
            &mut last_error,
        )
        .await;

        if first_sent || receipt.message_id.is_some() {
            Ok(receipt)
        } else if let Some(err) = last_error {
            Err(err)
        } else {
            Ok(receipt)
        }
    }
}

fn merge_receipt(target: &mut SendReceipt, source: SendReceipt) {
    if source.message_id.is_some() {
        target.message_id = source.message_id;
    }
    target.degraded.extend(source.degraded);
    target.failures.extend(source.failures);
}

impl ChannelAdapter for SnowLumaAdapter {
    fn max_message_length(&self) -> usize {
        MAX_MESSAGE_LENGTH
    }

    fn supports_editing(&self) -> bool {
        false
    }

    fn split_paragraphs(&self) -> bool {
        false
    }

    fn strip_markdown(&self) -> bool {
        false
    }

    fn run<'a>(&'a self, ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>> {
        let cfg = self.cfg.clone();
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            if let Err(err) = cfg.validate(true) {
                ctx.set_status(ChannelState::Error, Some(err.clone()));
                return Err(AdapterError::fatal(err));
            }
            shared.closed.store(false, Ordering::Relaxed);
            shared.set_ctx(Some(ctx.clone()));
            ctx.set_status(ChannelState::Starting, None);
            let mode = cfg.snowluma_mode();
            let result = match mode.as_str() {
                SNOWLUMA_MODE_WEBSOCKET => {
                    let shared_for_task = Arc::clone(&shared);
                    tokio::task::spawn_blocking(move || {
                        run_forward_ws_blocking(shared_for_task, ctx)
                    })
                    .await
                    .map_err(|e| {
                        AdapterError::retryable(format!("SnowLuma WS 工作线程异常: {e}"))
                    })?
                }
                SNOWLUMA_MODE_WEBSOCKET_REVERSE => {
                    let listener = self.start_optional_listener().await?;
                    let callback = callback_url(&cfg, &cfg.id, &ctx.daemon_base);
                    let ws_url = if let Some(rest) = callback.strip_prefix("https://") {
                        format!("wss://{rest}")
                    } else if let Some(rest) = callback.strip_prefix("http://") {
                        format!("ws://{rest}")
                    } else {
                        callback.clone()
                    };
                    shared.set_status(
                        ChannelState::Reconnecting,
                        Some(format!("等待 SnowLuma 反向 WebSocket 连接：{ws_url}")),
                    );
                    let mut stop = ctx.stop.clone();
                    loop {
                        if *stop.borrow() {
                            break;
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                            changed = stop.changed() => {
                                if changed.is_err() || *stop.borrow() {
                                    break;
                                }
                            }
                        }
                    }
                    if let Some(handle) = listener {
                        handle.abort();
                    }
                    Ok(())
                }
                SNOWLUMA_MODE_HTTP_SSE => {
                    let shared_for_task = Arc::clone(&shared);
                    tokio::task::spawn_blocking(move || run_sse_blocking(shared_for_task, ctx))
                        .await
                        .map_err(|e| {
                            AdapterError::retryable(format!("SnowLuma SSE 工作线程异常: {e}"))
                        })?
                }
                SNOWLUMA_MODE_HTTP_WEBHOOK => {
                    let listener = self.start_optional_listener().await?;
                    let result = run_http_webhook_loop(Arc::clone(&shared), ctx).await;
                    if let Some(handle) = listener {
                        handle.abort();
                    }
                    result
                }
                other => Err(AdapterError::fatal(format!(
                    "未知 SnowLuma 连接模式: {other}"
                ))),
            };
            shared.set_ctx(None);
            result
        })
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        Box::pin(async move {
            self.send_rich(target, text, reply_to, &SendOptions::default(), None)
                .await
        })
    }

    fn send_text_with_options<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
        options: &'a SendOptions,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        Box::pin(async move { self.send_rich(target, text, reply_to, options, None).await })
    }

    fn send_group_notice<'a>(
        &'a self,
        group_id: &'a str,
        text: &'a str,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let target = ChatTarget {
            chat_id: group_id.to_owned(),
            thread_id: None,
            reply_anchor_message_id: None,
        };
        let text = text.to_owned();
        Box::pin(async move {
            let kind = TargetInfo::Group {
                group_id: group_id.to_owned(),
            };
            self.send_rich(&target, &text, None, &SendOptions::default(), Some(kind))
                .await
        })
    }

    fn recall_message<'a>(
        &'a self,
        _target: &'a ChatTarget,
        message_id: &'a str,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        let message_id = message_id.trim().to_owned();
        Box::pin(async move {
            if message_id.is_empty() {
                return Err(AdapterError::fatal("message_id 不能为空"));
            }
            let id_value = match message_id.parse::<i64>() {
                Ok(value) => json!(value),
                Err(_) => json!(message_id),
            };
            self.shared
                .call_action("delete_msg", json!({ "message_id": id_value }))
                .await?;
            Ok(())
        })
    }

    fn fetch_user_name<'a>(
        &'a self,
        chat_id: &'a str,
        user_id: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        let user_id = user_id.trim().to_owned();
        let chat_id = chat_id.trim().to_owned();
        Box::pin(async move {
            if user_id.is_empty() {
                return None;
            }
            {
                let cache = self.shared.names.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((name, at)) = cache.get(&user_id) {
                    let ttl = if name.is_some() {
                        Duration::from_secs(12 * 3600)
                    } else {
                        Duration::from_secs(5 * 60)
                    };
                    if at.elapsed() < ttl {
                        return name.clone();
                    }
                }
            }
            let mut resolved = self
                .shared
                .call_action("get_stranger_info", json!({"user_id": user_id}))
                .await
                .ok()
                .and_then(|v| {
                    v.get("nickname")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                });
            if resolved.is_none() && !chat_id.is_empty() && chat_id != user_id {
                resolved = self
                    .shared
                    .call_action(
                        "get_group_member_info",
                        json!({"group_id": chat_id, "user_id": user_id}),
                    )
                    .await
                    .ok()
                    .and_then(|v| {
                        v.get("card")
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| v.get("nickname").and_then(serde_json::Value::as_str))
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                    });
            }
            let mut cache = self.shared.names.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(user_id, (resolved.clone(), Instant::now()));
            resolved
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ChatTarget, typing: bool) -> BoxFuture<'a, ()> {
        if !typing {
            return Box::pin(async {});
        }
        let Some(TargetInfo::Private { user_id, .. }) = self.shared.target(&target.chat_id) else {
            return Box::pin(async {});
        };
        {
            let mut last = self
                .shared
                .last_typing
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(at) = last.get(&target.chat_id)
                && at.elapsed() < Duration::from_secs(4)
            {
                return Box::pin(async {});
            }
            last.insert(target.chat_id.clone(), Instant::now());
        }
        Box::pin(async move {
            let _ = self
                .shared
                .call_action(
                    "set_input_status",
                    json!({"user_id": user_id, "event_type": 1}),
                )
                .await;
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.shared.closed.store(true, Ordering::Relaxed);
            self.shared.close_links();
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_token_and_signature_round_trip() {
        let token = callback_token("secret-token-1234567890");
        assert!(verify_callback_token("secret-token-1234567890", &token));
        assert!(!verify_callback_token("secret-token-1234567890", "bad"));

        let body = br#"{"post_type":"meta_event"}"#;
        let key = ring::hmac::Key::new(
            ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            b"secret-token-1234567890",
        );
        let sig = format!("sha1={}", hex_lower(ring::hmac::sign(&key, body).as_ref()));
        assert!(verify_http_signature(
            "secret-token-1234567890",
            body,
            Some(&sig)
        ));
        assert!(!verify_http_signature(
            "secret-token-1234567890",
            body,
            Some("sha1=deadbeef")
        ));
        assert!(verify_http_signature("secret-token-1234567890", body, None));
    }

    #[test]
    fn builds_callback_url_from_config() {
        let mut cfg = ChannelConfig::new("snowluma", "sl-1");
        cfg.token = Some("abc12345678901234567890".to_owned());
        let url = callback_url(&cfg, "sl-1", "http://127.0.0.1:8788");
        assert!(url.starts_with("http://127.0.0.1:8788/webhooks/snowluma/sl-1/"));
    }
}
