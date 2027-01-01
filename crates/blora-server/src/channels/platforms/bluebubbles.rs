// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! iMessage via BlueBubbles Server (REST sending + auto-registered webhook receiving).

use super::super::adapter::{
    AdapterError, AdapterRunContext, BoxFuture, ChannelAdapter, ChannelEvent, ChannelState,
    ChatTarget, ChatType, InboundMessage, SendReceipt, truncate,
};
use super::super::ws_util::{hex_lower, http_agent, urlencode};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use blora_types::channels::ChannelConfig;
use ring::hmac;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

pub(crate) fn webhook_token(password: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, password.as_bytes());
    let tag = hmac::sign(&key, b"bluebubbles-webhook");
    hex_lower(tag.as_ref())
}

pub(crate) fn verify_webhook_token(password: &str, token: &str) -> bool {
    let expected = webhook_token(password);
    let a = expected.as_bytes();
    let b = token.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn mask_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            if parsed.query_pairs().any(|(k, _)| k == "password") {
                let pairs: Vec<(String, String)> = parsed
                    .query_pairs()
                    .map(|(k, v)| {
                        if k == "password" {
                            (k.into_owned(), "***".to_owned())
                        } else {
                            (k.into_owned(), v.into_owned())
                        }
                    })
                    .collect();
                parsed.query_pairs_mut().clear().extend_pairs(pairs);
            }
            parsed.to_string()
        }
        Err(_) => "<invalid-url>".to_owned(),
    }
}

fn is_tapback(associated_type: Option<i64>) -> bool {
    matches!(associated_type, Some(2000..=2005 | 3000..=3005))
}

/// Parse a BlueBubbles `new-message` webhook body into an InboundMessage (pure).
pub(crate) fn parse_webhook(
    channel_id: &str,
    mention_patterns: &[String],
    body: &Value,
) -> Option<InboundMessage> {
    let event_type = body.get("type").and_then(Value::as_str)?;
    if event_type != "new-message" {
        return None;
    }
    let data = body.get("data")?;
    if data
        .get("isFromMe")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let assoc = data.get("associatedMessageType").and_then(Value::as_i64);
    if is_tapback(assoc) {
        return None;
    }
    let text = data
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if text.is_empty() {
        return None;
    }
    let chat = data
        .get("chats")
        .and_then(Value::as_array)
        .and_then(|c| c.first());
    let chat_guid = chat
        .and_then(|c| c.get("guid"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if chat_guid.is_empty() {
        return None;
    }
    let user_id = data
        .pointer("/handle/address")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let is_group = chat_guid.contains(";+;")
        || chat
            .and_then(|c| c.get("style"))
            .and_then(Value::as_i64)
            .is_some_and(|style| style == 43);
    let chat_type = if is_group {
        ChatType::Group
    } else {
        ChatType::Dm
    };
    let mentioned_bot = if is_group {
        let lower = text.to_lowercase();
        if mention_patterns.is_empty() {
            true
        } else {
            mention_patterns
                .iter()
                .any(|pattern| lower.contains(&pattern.to_lowercase()))
        }
    } else {
        true
    };
    let message_id = data
        .get("guid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    Some(InboundMessage {
        channel_id: channel_id.to_owned(),
        platform: "bluebubbles".to_owned(),
        chat_id: chat_guid,
        chat_type,
        thread_id: None,
        user_id,
        user_name: None,
        message_id,
        text,
        reply_to_message_id: None,
        mentioned_bot,
        sender_role: None,
        chat_name: None,
        chat_member_count: None,
        attachments: Vec::new(),
    })
}

/// Strip markdown formatting for iMessage (preserving bare URLs for link previews).
pub(crate) fn strip_markdown(text: &str) -> String {
    let mut out_lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            continue;
        }
        let mut content = line.to_owned();
        let leading = content.len() - trimmed.len();
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if hashes > 0 && hashes <= 6 && trimmed.chars().nth(hashes) == Some(' ') {
            content = format!("{}{}", &content[..leading], &trimmed[hashes + 1..]);
        }
        let mut converted = String::new();
        let mut rest = content.as_str();
        while let Some(open) = rest.find('[') {
            converted.push_str(&rest[..open]);
            let after_open = &rest[open + 1..];
            if let Some(close_rel) = after_open.find("](") {
                let label = &after_open[..close_rel];
                let after_mid = &after_open[close_rel + 2..];
                if let Some(end_rel) = after_mid.find(')') {
                    let url = &after_mid[..end_rel];
                    if label.trim().is_empty() || label == url {
                        converted.push_str(url);
                    } else {
                        converted.push_str(label);
                        converted.push_str(" (");
                        converted.push_str(url);
                        converted.push(')');
                    }
                    rest = &after_mid[end_rel + 1..];
                    continue;
                }
            }
            converted.push('[');
            rest = &rest[open + 1..];
        }
        converted.push_str(rest);
        let cleaned = converted
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        out_lines.push(cleaned);
    }
    out_lines.join("\n").trim().to_owned()
}

fn split_by_limit(text: &str, max_len: usize) -> Vec<String> {
    if text.chars().count() <= max_len {
        return vec![text.to_owned()];
    }
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for ch in text.chars() {
        if current_len >= max_len {
            parts.push(std::mem::take(&mut current));
            current_len = 0;
        }
        current.push(ch);
        current_len += 1;
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

/// Convert a long markdown reply into natural iMessage bubbles (no (1/3) suffixes).
pub(crate) fn format_bubbles(text: &str, max_len: usize) -> Vec<String> {
    let cleaned = strip_markdown(text);
    let paragraphs: Vec<&str> = cleaned
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if paragraphs.is_empty() {
        if !cleaned.is_empty() {
            return split_by_limit(&cleaned, max_len);
        }
        return Vec::new();
    }
    let mut bubbles = Vec::new();
    for para in paragraphs {
        bubbles.extend(split_by_limit(para, max_len));
    }
    bubbles
}

fn bb_post(server_url: &str, password: &str, path: &str, body: &Value) -> Result<Value, String> {
    let url = format!(
        "{}{}?password={}",
        server_url.trim_end_matches('/'),
        path,
        urlencode(password)
    );
    let resp = http_agent(20).post(&url).send_json(body.clone());
    parse_bb_response(resp, &url)
}

fn bb_request(method: &str, server_url: &str, password: &str, path: &str) -> Result<Value, String> {
    let url = format!(
        "{}{}?password={}",
        server_url.trim_end_matches('/'),
        path,
        urlencode(password)
    );
    let resp = http_agent(20).request(method, &url).call();
    parse_bb_response(resp, &url)
}

fn parse_bb_response(
    resp: Result<ureq::Response, ureq::Error>,
    url: &str,
) -> Result<Value, String> {
    let safe = mask_url(url);
    let response = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let body: String = r.into_string().unwrap_or_default();
            return Err(format!(
                "BlueBubbles HTTP {code} ({safe}): {}",
                truncate(&body, 200)
            ));
        }
        Err(err) => return Err(format!("BlueBubbles 请求失败 ({safe}): {err}")),
    };
    let value: Value = response
        .into_json()
        .map_err(|err| format!("BlueBubbles 响应解析失败 ({safe}): {err}"))?;
    if let Some(status) = value.get("status").and_then(Value::as_i64)
        && status >= 400
    {
        let msg = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(format!("BlueBubbles 返回错误 ({status}): {msg}"));
    }
    Ok(value)
}

fn bb_value_data_id(value: &Value) -> Option<String> {
    let data = value.get("data")?;
    if let Some(s) = data.as_str() {
        return Some(s.to_owned());
    }
    data.get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            data.get("id")
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
        })
}

fn ensure_webhook_registered(
    server_url: &str,
    password: &str,
    callback_url: &str,
) -> Result<(Option<String>, bool, bool), String> {
    bb_request("GET", server_url, password, "/api/v1/ping")?;
    let info = bb_request("GET", server_url, password, "/api/v1/server/info").unwrap_or_default();
    let data = info.get("data").cloned().unwrap_or(Value::Null);
    let private_api = data
        .get("private_api")
        .or_else(|| data.get("privateApi"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let helper = data
        .get("helper_connected")
        .or_else(|| data.get("helperConnected"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let channel_prefix = callback_url
        .find("/webhooks/bluebubbles/")
        .map(|pos| {
            let tail = &callback_url[pos..];
            let mut parts = tail.splitn(5, '/');
            // parts: ["", "webhooks", "bluebubbles", "<channel_id>", "<token>"]
            let cid = parts.nth(3).unwrap_or("");
            format!("/webhooks/bluebubbles/{cid}/")
        })
        .unwrap_or_else(|| "/webhooks/bluebubbles/".to_owned());
    let list = bb_request("GET", server_url, password, "/api/v1/webhook")?;
    let mut found_id = None;
    let mut ids_to_delete = Vec::new();
    if let Some(arr) = list.get("data").and_then(Value::as_array) {
        for item in arr {
            let url = item.get("url").and_then(Value::as_str).unwrap_or("");
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    item.get("id")
                        .and_then(Value::as_i64)
                        .map(|n| n.to_string())
                });
            if let Some(id) = id {
                if url == callback_url {
                    found_id = Some(id);
                } else if url.contains(&channel_prefix)
                    || (url.contains("password=") && url.contains("/webhooks/bluebubbles"))
                {
                    ids_to_delete.push(id);
                }
            }
        }
    }
    for id in ids_to_delete {
        let _ = bb_request(
            "DELETE",
            server_url,
            password,
            &format!("/api/v1/webhook/{}", urlencode(&id)),
        );
    }
    if let Some(id) = found_id {
        return Ok((Some(id), private_api, helper));
    }
    let created = bb_post(
        server_url,
        password,
        "/api/v1/webhook",
        &json!({"url": callback_url, "events": ["new-message"]}),
    )?;
    Ok((bb_value_data_id(&created), private_api, helper))
}

pub(crate) struct BlueBubblesAdapter {
    channel_id: String,
    cfg: ChannelConfig,
    server_url: String,
    password: String,
    mention_patterns: Vec<String>,
    private_api: AtomicBool,
    webhook_id: Mutex<Option<String>>,
    listener_handle: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl BlueBubblesAdapter {
    pub fn new(cfg: &ChannelConfig) -> Self {
        Self {
            channel_id: cfg.id.clone(),
            cfg: cfg.clone(),
            server_url: cfg.server_url.clone().unwrap_or_default(),
            password: cfg.password.clone().unwrap_or_default(),
            mention_patterns: cfg.mention_patterns.clone(),
            private_api: AtomicBool::new(false),
            webhook_id: Mutex::new(None),
            listener_handle: tokio::sync::Mutex::new(None),
        }
    }

    pub(crate) fn callback_url(&self, daemon_base: &str) -> String {
        let token = webhook_token(&self.password);
        let base = match self
            .cfg
            .webhook_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(base) => base.trim_end_matches('/').to_owned(),
            None => {
                if let Some(listen) = self.cfg.webhook_listen.as_deref().filter(|s| !s.is_empty()) {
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
        format!("{base}/webhooks/bluebubbles/{}/{}", self.channel_id, token)
    }
}

#[derive(Clone)]
pub(crate) struct BbHookState {
    pub channel_id: String,
    pub password: String,
    pub mention_patterns: Vec<String>,
    pub inbound: mpsc::Sender<ChannelEvent>,
}

async fn bb_webhook_handler(
    State(state): State<BbHookState>,
    Path((channel_id, token)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    if channel_id != state.channel_id || !verify_webhook_token(&state.password, &token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false}))).into_response();
    };
    if let Some(msg) = parse_webhook(&state.channel_id, &state.mention_patterns, &value) {
        let _ = state.inbound.send(ChannelEvent::Message(msg)).await;
    }
    (StatusCode::OK, Json(json!({"ok": true}))).into_response()
}

pub(crate) fn bb_webhook_router(state: BbHookState) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route(
            "/webhooks/bluebubbles/{channel_id}/{token}",
            post(bb_webhook_handler),
        )
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(axum::middleware::from_fn(no_store_header))
        .with_state(state)
}

async fn no_store_header(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(req).await;
    response.headers_mut().insert(
        header::HeaderName::from_static("cache-control"),
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

impl ChannelAdapter for BlueBubblesAdapter {
    fn max_message_length(&self) -> usize {
        4000
    }

    fn split_paragraphs(&self) -> bool {
        true
    }

    fn strip_markdown(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            ctx.set_status(ChannelState::Starting, None);
            if self.server_url.trim().is_empty() || self.password.trim().is_empty() {
                ctx.set_status(ChannelState::Error, Some("BlueBubbles 配置不完整".into()));
                return Err(AdapterError::fatal(
                    "BlueBubbles server_url / password 为空",
                ));
            }
            let server = self.server_url.clone();
            let password = self.password.clone();
            let callback_url = self.callback_url(&ctx.daemon_base);
            let reg = tokio::task::spawn_blocking(move || {
                ensure_webhook_registered(&server, &password, &callback_url)
            })
            .await;

            match reg {
                Ok(Ok((id, private_api, helper))) => {
                    *self.webhook_id.lock().unwrap_or_else(|e| e.into_inner()) = id;
                    self.private_api
                        .store(private_api && helper, Ordering::Relaxed);
                    ctx.set_status(ChannelState::Online, None);
                }
                Ok(Err(err)) => {
                    ctx.set_status(ChannelState::Error, Some(err.clone()));
                    if err.contains("401") || err.contains("403") {
                        return Err(AdapterError::fatal(err));
                    }
                    return Err(AdapterError::retryable(err));
                }
                Err(err) => return Err(AdapterError::retryable(format!("注册任务异常: {err}"))),
            }

            if let Some(listen_addr) = self
                .cfg
                .webhook_listen
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let listener = tokio::net::TcpListener::bind(listen_addr)
                    .await
                    .map_err(|e| {
                        AdapterError::retryable(format!(
                            "BlueBubbles 独立 webhook 监听绑定失败 ({listen_addr}): {e}"
                        ))
                    })?;
                let state = BbHookState {
                    channel_id: self.channel_id.clone(),
                    password: self.password.clone(),
                    mention_patterns: self.mention_patterns.clone(),
                    inbound: ctx.inbound.clone(),
                };
                let app = bb_webhook_router(state);
                let mut stop_rx = ctx.stop.clone();
                let handle = tokio::spawn(async move {
                    let _ = axum::serve(listener, app)
                        .with_graceful_shutdown(async move {
                            while !*stop_rx.borrow() {
                                if stop_rx.changed().await.is_err() {
                                    break;
                                }
                            }
                        })
                        .await;
                });
                *self.listener_handle.lock().await = Some(handle);
            }

            let mut stop = ctx.stop.clone();
            loop {
                if *stop.borrow() {
                    break;
                }
                tokio::select! {
                    changed = stop.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                }
            }
            self.shutdown().await;
            Ok(())
        })
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        _reply_to: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let server = self.server_url.clone();
        let password = self.password.clone();
        let chat_guid = target.chat_id.clone();
        let message = text.to_owned();
        Box::pin(async move {
            let result = tokio::task::spawn_blocking(move || {
                let temp_guid = format!("blora-{}", uuid::Uuid::new_v4().simple());
                if chat_guid.contains(';') {
                    return bb_post(
                        &server,
                        &password,
                        "/api/v1/message/text",
                        &json!({
                            "chatGuid": chat_guid,
                            "tempGuid": temp_guid,
                            "message": message,
                        }),
                    );
                }
                let query = bb_post(
                    &server,
                    &password,
                    "/api/v1/chat/query",
                    &json!({"chatIdentifier": chat_guid, "limit": 5}),
                );
                let existing_guid = query.ok().and_then(|v| {
                    let arr = v.get("data").and_then(Value::as_array)?;
                    let found = arr
                        .iter()
                        .find(|c| {
                            c.get("chatIdentifier").and_then(Value::as_str)
                                == Some(chat_guid.as_str())
                        })
                        .or_else(|| arr.first())?;
                    found.get("guid").and_then(Value::as_str).map(str::to_owned)
                });
                if let Some(guid) = existing_guid {
                    bb_post(
                        &server,
                        &password,
                        "/api/v1/message/text",
                        &json!({
                            "chatGuid": guid,
                            "tempGuid": temp_guid,
                            "message": message,
                        }),
                    )
                } else {
                    bb_post(
                        &server,
                        &password,
                        "/api/v1/chat/new",
                        &json!({
                            "addresses": [chat_guid],
                            "message": message,
                            "tempGuid": temp_guid,
                        }),
                    )
                }
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("BlueBubbles 发送任务异常: {e}")))?;
            match result {
                Ok(_) => Ok(SendReceipt::default()),
                Err(err) => Err(AdapterError::retryable(err)),
            }
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ChatTarget, typing: bool) -> BoxFuture<'a, ()> {
        let server = self.server_url.clone();
        let password = self.password.clone();
        let guid = urlencode(&target.chat_id);
        let private_api = self.private_api.load(Ordering::Relaxed);
        Box::pin(async move {
            if !private_api {
                return;
            }
            let method = if typing { "POST" } else { "DELETE" };
            let path = format!("/api/v1/chat/{guid}/typing");
            let _ =
                tokio::task::spawn_blocking(move || bb_request(method, &server, &password, &path))
                    .await;
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(handle) = self.listener_handle.lock().await.take() {
                handle.abort();
            }
            let id = self
                .webhook_id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(id) = id {
                let server = self.server_url.clone();
                let password = self.password.clone();
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    tokio::task::spawn_blocking(move || {
                        let _ = bb_request(
                            "DELETE",
                            &server,
                            &password,
                            &format!("/api/v1/webhook/{}", urlencode(&id)),
                        );
                    }),
                )
                .await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_token_verification() {
        let t = webhook_token("pw123");
        assert!(verify_webhook_token("pw123", &t));
        assert!(!verify_webhook_token("pw1234", &t));
        assert!(!verify_webhook_token("wrong", &t));
    }

    #[test]
    fn filters_self_tapback_and_preserves_group_guid() {
        let patterns = vec!["blora".to_owned()];
        let base = json!({
            "type": "new-message",
            "data": {
                "guid": "m-1",
                "text": "blora 你好",
                "isFromMe": false,
                "handle": {"address": "+15551234567"},
                "chats": [{"guid": "iMessage;+;chat123", "style": 43}]
            }
        });
        let msg = parse_webhook("bb1", &patterns, &base).unwrap();
        assert_eq!(msg.chat_id, "iMessage;+;chat123");
        assert_eq!(msg.chat_type, ChatType::Group);
        assert!(msg.mentioned_bot);

        let mut no_mention = base.clone();
        no_mention["data"]["text"] = json!("hello world");
        let m2 = parse_webhook("bb1", &patterns, &no_mention).unwrap();
        assert!(!m2.mentioned_bot);

        let mut from_me = base.clone();
        from_me["data"]["isFromMe"] = json!(true);
        assert!(parse_webhook("bb1", &patterns, &from_me).is_none());

        let mut tapback = base.clone();
        tapback["data"]["associatedMessageType"] = json!(2001);
        assert!(parse_webhook("bb1", &patterns, &tapback).is_none());
    }

    #[test]
    fn bubbles_strip_markdown_and_split_paragraphs() {
        let text = "# 标题\n\n**加粗** 和 `代码` 与 [链接](https://example.com)\n\n```rust\nlet x = 1;\n```\n\n第三段";
        let bubbles = format_bubbles(text, 4000);
        assert_eq!(bubbles.len(), 4);
        assert_eq!(bubbles[0], "标题");
        assert!(bubbles[1].contains("加粗 和 代码 与 链接 (https://example.com)"));
        assert_eq!(bubbles[2], "let x = 1;");
        assert_eq!(bubbles[3], "第三段");
    }
}
