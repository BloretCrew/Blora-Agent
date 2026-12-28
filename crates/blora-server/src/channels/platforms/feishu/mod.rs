// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Feishu / Lark adapter: WebSocket long connection, streaming edits, interactive approval cards.

pub(crate) mod api;
pub(crate) mod ws_proto;

use super::super::adapter::{
    AdapterError, AdapterRunContext, ApprovalPrompt, BoxFuture, ChannelAdapter, ChannelEvent,
    ChannelState, ChatTarget, ChatType, InboundMessage, SendReceipt, chunk_text, truncate,
};
use super::super::ws_util::{ReadOutcome, connect_ws, read_message, send_binary, set_read_timeout};
use api::{FeishuApi, FeishuApiError};
use base64::Engine as _;
use blora_types::channels::ChannelConfig;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tungstenite::Message;
use ws_proto::{Frame, Header};

fn app_id_locks() -> &'static Mutex<HashMap<String, u64>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn acquire_app_id(app_id: &str) -> bool {
    let mut map = app_id_locks().lock().unwrap_or_else(|e| e.into_inner());
    if map.contains_key(app_id) {
        return false;
    }
    map.insert(app_id.to_owned(), 1);
    true
}

fn release_app_id(app_id: &str) {
    app_id_locks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(app_id);
}

struct AppIdGuard(String);

impl Drop for AppIdGuard {
    fn drop(&mut self) {
        release_app_id(&self.0);
    }
}

pub(crate) fn looks_like_markdown(text: &str) -> bool {
    text.contains("```")
        || text.contains('`')
        || text.contains("**")
        || text.contains("\n#")
        || text.starts_with("# ")
        || text.contains("\n- ")
        || text.contains("](http")
        || text.contains("|---")
}

pub(crate) fn text_to_post(text: &str) -> String {
    // Split into lines to keep paragraphs well-formed with md tag.
    let paragraphs: Vec<Value> = text
        .split('\n')
        .map(|line| json!([{"tag": "md", "text": line}]))
        .collect();
    json!({"zh_cn": {"content": paragraphs}}).to_string()
}

fn plain_text_content(text: &str) -> String {
    json!({"text": text}).to_string()
}

fn strip_md_basic(text: &str) -> String {
    text.replace("```rust", "")
        .replace("```", "")
        .replace("**", "")
        .replace('`', "")
}

pub(crate) fn parse_post_text(value: &Value) -> String {
    let content = value
        .get("content")
        .or_else(|| value.pointer("/zh_cn/content"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut lines = Vec::new();
    for row in content {
        if let Some(arr) = row.as_array() {
            let mut line = String::new();
            for node in arr {
                let tag = node.get("tag").and_then(Value::as_str).unwrap_or("");
                let text = node.get("text").and_then(Value::as_str).unwrap_or("");
                match tag {
                    "text" | "md" => line.push_str(text),
                    "a" => {
                        let href = node.get("href").and_then(Value::as_str).unwrap_or("");
                        if text.is_empty() {
                            line.push_str(href);
                        } else if href.is_empty() {
                            line.push_str(text);
                        } else {
                            line.push_str(&format!("{text} ({href})"));
                        }
                    }
                    "at" => {
                        let user_id = node.get("user_id").and_then(Value::as_str).unwrap_or("");
                        if !user_id.is_empty() {
                            line.push_str(&format!("@{user_id}"));
                        }
                    }
                    _ => {
                        if !text.is_empty() {
                            line.push_str(text);
                        }
                    }
                }
            }
            if !line.trim().is_empty() {
                lines.push(line);
            }
        }
    }
    let title = value
        .get("title")
        .or_else(|| value.pointer("/zh_cn/title"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if title.is_empty() {
        lines.join("\n")
    } else {
        format!("{title}\n{}", lines.join("\n"))
    }
}

/// Parse `im.message.receive_v1` envelope into InboundMessage (pure).
pub(crate) fn parse_receive_event(
    channel_id: &str,
    bot_open_id: &str,
    body: &Value,
) -> Option<InboundMessage> {
    let envelope = body.get("event").unwrap_or(body);
    let sender = envelope.get("sender")?;
    let sender_type = sender
        .get("sender_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    if sender_type == "app" {
        return None;
    }
    let user_id = sender
        .pointer("/sender_id/open_id")
        .or_else(|| sender.pointer("/sender_id/user_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if user_id.is_empty() {
        return None;
    }
    let msg = envelope.get("message")?;
    let chat_id = msg.get("chat_id").and_then(Value::as_str)?.to_owned();
    let chat_type = if msg.get("chat_type").and_then(Value::as_str) == Some("p2p") {
        ChatType::Dm
    } else {
        ChatType::Group
    };
    let message_id = msg
        .get("message_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let thread_id = msg
        .get("thread_id")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty() && *t != "0")
        .map(str::to_owned);
    let msg_type = msg
        .get("message_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let content_raw = msg.get("content").and_then(Value::as_str).unwrap_or("{}");
    let content_json: Value = serde_json::from_str(content_raw).unwrap_or(Value::Null);

    let mut text = match msg_type {
        "text" => content_json
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "post" => parse_post_text(&content_json),
        _ => return None,
    };

    let mentions = msg
        .get("mentions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut mentioned_bot = chat_type == ChatType::Dm;
    let mut bot_keys = Vec::new();
    for mention in &mentions {
        let key = mention.get("key").and_then(Value::as_str).unwrap_or("");
        let open_id = mention
            .pointer("/id/open_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !bot_open_id.is_empty() && open_id == bot_open_id {
            mentioned_bot = true;
            if !key.is_empty() {
                bot_keys.push(key.to_owned());
            }
        }
    }
    // In group chats without explicit bot mention, drop mention placeholders for non-bot users? Keep them readable as @name.
    for m in &mentions {
        let key = m.get("key").and_then(Value::as_str).unwrap_or("");
        let name = m.get("name").and_then(Value::as_str).unwrap_or("");
        if !bot_keys.iter().any(|bk| bk == key) && !key.is_empty() && !name.is_empty() {
            text = text.replace(key, &format!("@{name}"));
        }
    }
    for key in &bot_keys {
        text = text.replace(key.as_str(), "");
    }
    // Also replace @_all if bot mentioned all? Keep @_all untouched.
    let text = text.trim().to_owned();
    if text.is_empty() {
        return None;
    }

    let anchor = msg
        .get("root_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            msg.get("parent_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_owned);

    Some(InboundMessage {
        channel_id: channel_id.to_owned(),
        platform: "feishu".to_owned(),
        chat_id,
        chat_type,
        thread_id,
        user_id,
        user_name: None,
        message_id,
        text,
        reply_to_message_id: anchor,
        mentioned_bot,
        sender_role: None,
        chat_name: None,
        chat_member_count: None,
    })
}

// ---------------------------------------------------------------------------
// Approval cards & card action callbacks
// ---------------------------------------------------------------------------

pub(crate) fn build_approval_card(prompt: &ApprovalPrompt, channel_id: &str) -> Value {
    let mut content = format!(
        "**能力**：{}\n**内容**：\n{}",
        prompt.capability,
        truncate(&prompt.summary, 1500)
    );
    if let Some(note) = prompt
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        content.push_str("\n\n");
        content.push_str(note);
    }
    json!({
        "config": {"wide_screen_mode": true},
        "header": {
            "title": {"tag": "plain_text", "content": format!("🔐 工具调用审批 · {}", &prompt.approval_id[..prompt.approval_id.len().min(8)])},
            "template": "blue"
        },
        "elements": [
            {
                "tag": "div",
                "text": {
                    "tag": "lark_md",
                    "content": content
                }
            },
            {
                "tag": "action",
                "actions": [
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "批准"},
                        "type": "primary",
                        "value": {"action": "approval", "approval_id": prompt.approval_id, "channel_id": channel_id, "allow": true}
                    },
                    {
                        "tag": "button",
                        "text": {"tag": "plain_text", "content": "拒绝"},
                        "type": "danger",
                        "value": {"action": "approval", "approval_id": prompt.approval_id, "channel_id": channel_id, "allow": false}
                    }
                ]
            }
        ]
    })
}

pub(crate) fn build_terminal_card(title: &str, template: &str, body_text: &str) -> Value {
    json!({
        "config": {"wide_screen_mode": true},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": template
        },
        "elements": [
            {"tag": "div", "text": {"tag": "lark_md", "content": body_text}}
        ]
    })
}

/// Extract a button approval action from a card callback payload (supports legacy and v2 envelopes).
pub(crate) fn parse_card_approval_action(
    body: &Value,
) -> Option<(String, String, bool, Option<String>)> {
    let action = body
        .pointer("/action")
        .or_else(|| body.pointer("/event/action"))?;
    let value = action.get("value")?;
    let value_owned;
    let value_obj = if let Some(s) = value.as_str() {
        value_owned = serde_json::from_str::<Value>(s).unwrap_or(Value::Null);
        &value_owned
    } else {
        value
    };
    if value_obj.get("action").and_then(Value::as_str) != Some("approval") {
        return None;
    }
    let approval_id = value_obj
        .get("approval_id")
        .and_then(Value::as_str)?
        .to_owned();
    let allow = value_obj
        .get("allow")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let user_id = body
        .pointer("/operator/open_id")
        .or_else(|| body.pointer("/event/operator/open_id"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let message_id = body
        .get("open_message_id")
        .and_then(Value::as_str)
        .or_else(|| {
            body.pointer("/context/open_message_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            body.pointer("/event/context/open_message_id")
                .and_then(Value::as_str)
        })
        .map(str::to_owned);
    Some((approval_id, user_id, allow, message_id))
}

fn build_ack_frame(req: &Frame, inner_response: Option<&Value>) -> Frame {
    let mut resp_payload = json!({"code": 200});
    if let Some(inner) = inner_response {
        let json_str = serde_json::to_string(inner).unwrap_or_default();
        let b64 = base64::engine::general_purpose::STANDARD.encode(json_str);
        resp_payload["data"] = json!(b64);
    }
    let mut headers = req.headers.clone();
    headers.push(Header {
        key: "biz_rt".into(),
        value: "0".into(),
    });
    Frame {
        seq_id: req.seq_id,
        log_id: req.log_id,
        service: req.service,
        method: req.method,
        headers,
        payload_encoding: String::new(),
        payload_type: String::new(),
        payload: serde_json::to_vec(&resp_payload).unwrap_or_default(),
        log_id_new: String::new(),
    }
}

fn build_ping_frame(service_id: u64) -> Frame {
    Frame {
        seq_id: 0,
        log_id: 0,
        service: service_id as i32,
        method: 0,
        headers: vec![Header {
            key: "type".into(),
            value: "ping".into(),
        }],
        payload_encoding: String::new(),
        payload_type: String::new(),
        payload: Vec::new(),
        log_id_new: String::new(),
    }
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

pub(crate) struct FeishuAdapter {
    channel_id: String,
    cfg: ChannelConfig,
    api: FeishuApi,
    bot_open_id: Arc<Mutex<String>>,
}

impl FeishuAdapter {
    pub fn new(cfg: &ChannelConfig) -> Self {
        let api = FeishuApi::new(
            &cfg.feishu_open_base(),
            cfg.app_id.as_deref().unwrap_or(""),
            cfg.app_secret.as_deref().unwrap_or(""),
        );
        Self {
            channel_id: cfg.id.clone(),
            cfg: cfg.clone(),
            api,
            bot_open_id: Arc::new(Mutex::new(String::new())),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_domain_base(cfg: &ChannelConfig, domain_base: &str) -> Self {
        let api = FeishuApi::new(
            domain_base,
            cfg.app_id.as_deref().unwrap_or(""),
            cfg.app_secret.as_deref().unwrap_or(""),
        );
        Self {
            channel_id: cfg.id.clone(),
            cfg: cfg.clone(),
            api,
            bot_open_id: Arc::new(Mutex::new(String::new())),
        }
    }

    fn send_api_text(
        api: &FeishuApi,
        target: &ChatTarget,
        msg_type: &str,
        content: &str,
        plain_fallback: &str,
    ) -> Result<String, FeishuApiError> {
        let uuid_key = format!("blora-{}", uuid::Uuid::new_v4().simple());
        let mut last_err: Option<FeishuApiError> = None;

        for attempt in 0..4 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(500u64 * (1 << (attempt - 1))));
            }
            // Pick target method: thread -> anchor reply; anchor present -> reply; else create.
            let result: Result<String, FeishuApiError> = if let Some(thread_id) = &target.thread_id
            {
                let anchor = target
                    .reply_anchor_message_id
                    .clone()
                    .or_else(|| api.find_thread_anchor(thread_id));
                if let Some(anchor_id) = anchor {
                    match api.reply_message(&anchor_id, msg_type, content, true, &uuid_key) {
                        Ok(id) => Ok(id),
                        Err(err) if err.is_reply_missing_target() => {
                            let anchor2 = api.find_thread_anchor(thread_id);
                            if let Some(a2) = anchor2 {
                                api.reply_message(&a2, msg_type, content, true, &uuid_key)
                            } else {
                                Self::create_message(api, target, msg_type, content, &uuid_key)
                            }
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    Self::create_message(api, target, msg_type, content, &uuid_key)
                }
            } else if let Some(anchor) = target
                .reply_anchor_message_id
                .as_deref()
                .filter(|id| id.starts_with("om_"))
            {
                match api.reply_message(anchor, msg_type, content, false, &uuid_key) {
                    Ok(id) => Ok(id),
                    Err(err) if err.is_reply_missing_target() => {
                        Self::create_message(api, target, msg_type, content, &uuid_key)
                    }
                    Err(err) => Err(err),
                }
            } else {
                Self::create_message(api, target, msg_type, content, &uuid_key)
            };

            match result {
                Ok(message_id) => return Ok(message_id),
                Err(err) => {
                    if msg_type == "post" {
                        match Self::send_plain_text_fallback(api, target, plain_fallback, &uuid_key)
                        {
                            Ok(()) => return Ok(String::new()),
                            Err(text_err) => {
                                if text_err.is_rate_limited()
                                    || matches!(text_err, FeishuApiError::Retryable(_))
                                {
                                    last_err = Some(text_err);
                                    continue;
                                }
                                return Err(text_err);
                            }
                        }
                    }
                    if err.is_rate_limited() || matches!(err, FeishuApiError::Retryable(_)) {
                        last_err = Some(err);
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| FeishuApiError::Retryable("飞书发送重试耗尽".to_owned())))
    }

    fn create_message(
        api: &FeishuApi,
        target: &ChatTarget,
        msg_type: &str,
        content: &str,
        uuid_key: &str,
    ) -> Result<String, FeishuApiError> {
        let receive_id_type = if target.chat_id.starts_with("ou_") {
            "open_id"
        } else {
            "chat_id"
        };
        api.send_message(
            receive_id_type,
            &target.chat_id,
            msg_type,
            content,
            uuid_key,
        )
    }

    fn send_plain_text_fallback(
        api: &FeishuApi,
        target: &ChatTarget,
        text: &str,
        uuid_key: &str,
    ) -> Result<(), FeishuApiError> {
        let content = plain_text_content(text);
        if let Some(anchor) = target.reply_anchor_message_id.as_deref() {
            api.reply_message(
                anchor,
                "text",
                &content,
                target.thread_id.is_some(),
                uuid_key,
            )?;
        } else {
            Self::create_message(api, target, "text", &content, uuid_key)?;
        }
        Ok(())
    }

    fn run_ws_blocking(
        api: FeishuApi,
        channel_id: String,
        require_mention: bool,
        bot_open_id_arc: Arc<Mutex<String>>,
        inbound: tokio::sync::mpsc::Sender<ChannelEvent>,
        stop: tokio::sync::watch::Receiver<bool>,
        on_online: Arc<dyn Fn() + Send + Sync>,
        on_reconnect: Arc<dyn Fn(Option<String>) + Send + Sync>,
    ) -> Result<(), AdapterError> {
        let mut backoff_idx = 0usize;
        let backoffs = [2u64, 5, 10, 30, 60];
        let mut fragments: FragmentBuffer = HashMap::new();

        loop {
            if *stop.borrow() {
                return Ok(());
            }
            let (ws_url, client_cfg) = match api.bootstrap_ws_endpoint(&[]) {
                Ok(pair) => pair,
                Err(err) => {
                    on_reconnect(Some(err.clone()));
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                }
            };
            let mut ws_cfg = client_cfg.clone();
            let connected = connect_ws(&ws_url, &[], 4 * 1024 * 1024);
            let mut conn = match connected {
                Ok(c) => c,
                Err(err) => {
                    on_reconnect(Some(format!("WS 握手失败: {err}")));
                    let delay = backoffs[backoff_idx.min(backoffs.len() - 1)];
                    backoff_idx = (backoff_idx + 1).min(backoffs.len() - 1);
                    std::thread::sleep(Duration::from_secs(delay));
                    continue;
                }
            };
            backoff_idx = 0;
            set_read_timeout(&conn.tcp, Duration::from_millis(200));
            on_online();

            let mut last_ping = Instant::now();
            let mut last_recv = Instant::now();
            let mut last_ping_interval = Duration::from_secs(ws_cfg.ping_interval_secs.max(1));

            let session_error: Option<String> = loop {
                if *stop.borrow() {
                    let _ = conn.ws.close(None);
                    return Ok(());
                }

                if last_ping.elapsed() >= last_ping_interval {
                    let ping = build_ping_frame(ws_cfg.service_id);
                    if let Err(err) = send_binary(&mut conn.ws, ping.encode()) {
                        break Some(err);
                    }
                    last_ping = Instant::now();
                }

                match read_message(&mut conn.ws) {
                    ReadOutcome::Timeout => {
                        // Reconnect if no inbound traffic for too long (missed pongs).
                        if last_recv.elapsed()
                            > Duration::from_secs(
                                ws_cfg.ping_interval_secs.saturating_mul(3).max(60) + 30,
                            )
                        {
                            break Some("长时间未收到服务端心跳响应".to_owned());
                        }
                        continue;
                    }
                    ReadOutcome::Pong => {
                        last_recv = Instant::now();
                        continue;
                    }
                    ReadOutcome::Ping(bytes) => {
                        last_recv = Instant::now();
                        let _ = conn.ws.send(Message::Pong(bytes.into()));
                        continue;
                    }
                    ReadOutcome::Closed(reason) => {
                        break Some(format!("连接关闭: {reason}"));
                    }
                    ReadOutcome::Text(text) => {
                        last_recv = Instant::now();
                        // Control text frames are uncommon; ignore.
                        let _ = text;
                        continue;
                    }
                    ReadOutcome::Binary(bytes) => {
                        last_recv = Instant::now();
                        let frame = match Frame::decode(&bytes) {
                            Ok(f) => f,
                            Err(_) => continue,
                        };
                        if frame.method == 0 {
                            let htype = frame.header("type").unwrap_or("");
                            if htype == "ping" {
                                // Respond with pong control frame.
                                let mut pong = frame.clone();
                                pong.headers = vec![Header {
                                    key: "type".into(),
                                    value: "pong".into(),
                                }];
                                let _ = send_binary(&mut conn.ws, pong.encode());
                            } else if htype == "pong" && !frame.payload.is_empty() {
                                if let Ok(pong) = serde_json::from_slice::<Value>(&frame.payload) {
                                    if let Some(v) =
                                        pong.get("PingInterval").and_then(Value::as_u64)
                                    {
                                        if v > 0 {
                                            ws_cfg.ping_interval_secs = v;
                                            last_ping_interval = Duration::from_secs(v);
                                        }
                                    }
                                    if let Some(v) =
                                        pong.get("ReconnectInterval").and_then(Value::as_u64)
                                    {
                                        ws_cfg.reconnect_interval_secs = v;
                                    }
                                    if let Some(v) =
                                        pong.get("ReconnectNonce").and_then(Value::as_u64)
                                    {
                                        ws_cfg.reconnect_nonce_secs = v;
                                    }
                                }
                            }
                            continue;
                        }

                        // Data frames: method == 1
                        let htype = frame.header("type").unwrap_or("").to_owned();
                        let message_id = frame.header("message_id").unwrap_or("").to_owned();
                        let sum = frame
                            .header("sum")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(1);
                        let seq = frame
                            .header("seq")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);

                        let merged = if sum <= 1 {
                            Some(frame.payload.clone())
                        } else if !message_id.is_empty() && seq < sum && sum <= 100 {
                            let entry = fragments
                                .entry(message_id.clone())
                                .or_insert_with(|| (vec![None; sum], Instant::now()));
                            if entry.0.len() == sum {
                                entry.0[seq] = Some(frame.payload.clone());
                            }
                            if entry.0.iter().all(Option::is_some) {
                                let mut out = Vec::new();
                                for part in entry.0.drain(..).flatten() {
                                    out.extend_from_slice(&part);
                                }
                                fragments.remove(&message_id);
                                Some(out)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        fragments.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(30));

                        let Some(merged_payload) = merged else {
                            // Incomplete fragment: do not ACK yet.
                            continue;
                        };

                        let body_json: Value = match serde_json::from_slice(&merged_payload) {
                            Ok(v) => v,
                            Err(_) => {
                                let ack = build_ack_frame(&frame, None);
                                let _ = send_binary(&mut conn.ws, ack.encode());
                                continue;
                            }
                        };

                        let mut sync_response: Option<Value> = None;

                        // Handle card action triggers (either type=card or card.action.trigger event type).
                        let event_type = body_json
                            .pointer("/header/event_type")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let is_card = htype == "card"
                            || event_type == "card.action.trigger"
                            || body_json.pointer("/action/value").is_some();

                        if is_card {
                            if let Some((approval_id, user_id, allow, _msg_id)) =
                                parse_card_approval_action(&body_json)
                            {
                                // Synchronous card update to all clients; async execution in dispatcher.
                                let title = if allow {
                                    "✅ 已批准"
                                } else {
                                    "🚫 已拒绝"
                                };
                                let template = if allow { "green" } else { "red" };
                                let card = build_terminal_card(
                                    title,
                                    template,
                                    &format!("审批 `{approval_id}` 已提交（操作人：`{user_id}`）"),
                                );
                                let ack_data = json!({
                                    "toast": {"type": "success", "content": title},
                                    "card": {"type": "raw", "data": card}
                                });
                                sync_response = Some(ack_data);
                                let _ = inbound.blocking_send(ChannelEvent::ApprovalDecision {
                                    channel_id: channel_id.clone(),
                                    approval_id,
                                    user_id,
                                    allow,
                                });
                            }
                        } else if (htype == "event" || event_type == "im.message.receive_v1")
                            && (event_type.is_empty() || event_type == "im.message.receive_v1")
                        {
                            let bot_id = bot_open_id_arc
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            if let Some(msg) = parse_receive_event(&channel_id, &bot_id, &body_json)
                            {
                                // Note: event-level mention filtering by require_mention is done in dispatcher/authz too,
                                // but adapter can pre-filter group non-mentions if needed. Pass mentioned_bot to dispatcher.
                                if !(require_mention
                                    && msg.chat_type == ChatType::Group
                                    && !msg.mentioned_bot)
                                {
                                    let _ = inbound.blocking_send(ChannelEvent::Message(msg));
                                }
                            }
                        }

                        let ack = build_ack_frame(&frame, sync_response.as_ref());
                        if let Err(err) = send_binary(&mut conn.ws, ack.encode()) {
                            break Some(err);
                        }
                    }
                }
            };

            if *stop.borrow() {
                return Ok(());
            }
            let reason = session_error.unwrap_or_else(|| "连接断开".to_owned());
            let jitter_ms = (uuid::Uuid::new_v4().as_u128()
                % ((ws_cfg.reconnect_nonce_secs.max(1) * 1000) as u128))
                as u64;
            let sleep_ms = (ws_cfg.reconnect_interval_secs * 1000).min(30_000) + jitter_ms;
            on_reconnect(Some(format!("{reason}，{sleep_ms}ms 后重连")));
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(sleep_ms) {
                if *stop.borrow() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

type FragmentBuffer = HashMap<String, (Vec<Option<Vec<u8>>>, Instant)>;

impl ChannelAdapter for FeishuAdapter {
    fn max_message_length(&self) -> usize {
        8000
    }

    fn supports_editing(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            if !acquire_app_id(&self.api.app_id) {
                let msg = format!(
                    "飞书 app_id {} 已在本进程另一个渠道实例中使用",
                    self.api.app_id
                );
                ctx.set_status(ChannelState::Error, Some(msg.clone()));
                return Err(AdapterError::fatal(msg));
            }
            let _guard = AppIdGuard(self.api.app_id.clone());
            if self.api.app_id.is_empty() || self.api.app_secret.is_empty() {
                ctx.set_status(ChannelState::Error, Some("缺少 appId 或 appSecret".into()));
                return Err(AdapterError::fatal("飞书 appId/appSecret 为空"));
            }
            ctx.set_status(ChannelState::Starting, None);
            let api = self.api.clone();
            let bot_id = api.bot_open_id().map_err(AdapterError::fatal)?;
            *self.bot_open_id.lock().unwrap_or_else(|e| e.into_inner()) = bot_id;

            let channel_id = self.channel_id.clone();
            let require_mention = self.cfg.require_mention;
            let bot_arc = self.bot_open_id.clone();
            let inbound = ctx.inbound.clone();
            let stop = ctx.stop.clone();
            let status_cb = ctx.status.clone();
            let on_online = Arc::new(move || {
                status_cb(ChannelState::Online, None);
            });
            let status_cb2 = ctx.status.clone();
            let on_reconnect = Arc::new(move |err: Option<String>| {
                status_cb2(ChannelState::Reconnecting, err);
            });

            tokio::task::spawn_blocking(move || {
                Self::run_ws_blocking(
                    api,
                    channel_id,
                    require_mention,
                    bot_arc,
                    inbound,
                    stop,
                    on_online,
                    on_reconnect,
                )
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("飞书 WS 线程异常: {e}")))?
        })
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let api = self.api.clone();
        let mut t = target.clone();
        if let Some(override_anchor) = reply_to {
            t.reply_anchor_message_id = Some(override_anchor.to_owned());
        }
        let max_len = self.max_message_length();
        let text_owned = text.to_owned();
        Box::pin(async move {
            let chunks = chunk_text(&text_owned, max_len);
            tokio::task::spawn_blocking(move || {
                let mut last_mid: Option<String> = None;
                for chunk in &chunks {
                    if looks_like_markdown(chunk) {
                        let post = text_to_post(chunk);
                        if let Ok(id) = FeishuAdapter::send_api_text(&api, &t, "post", &post, chunk)
                        {
                            if !id.is_empty() {
                                last_mid = Some(id);
                            }
                            continue;
                        }
                    }
                    let content = plain_text_content(chunk);
                    let id = FeishuAdapter::send_api_text(&api, &t, "text", &content, chunk)
                        .map_err(|err| AdapterError::retryable(err.to_string()))?;
                    if !id.is_empty() {
                        last_mid = Some(id);
                    }
                }
                Ok(SendReceipt {
                    message_id: last_mid,
                    ..SendReceipt::default()
                })
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("发送任务异常: {e}")))?
        })
    }

    fn edit_text<'a>(
        &'a self,
        _target: &'a ChatTarget,
        message_id: &'a str,
        text: &'a str,
        _finalize: bool,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        let api = self.api.clone();
        let mid = message_id.to_owned();
        let content_text = text.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                if looks_like_markdown(&content_text) {
                    let post = text_to_post(&content_text);
                    if api.update_message(&mid, "post", &post).is_ok() {
                        return Ok(());
                    }
                }
                let plain = strip_md_basic(&content_text);
                api.update_message(&mid, "text", &plain_text_content(&plain))
                    .map_err(|e| AdapterError::retryable(e.to_string()))
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("编辑任务异常: {e}")))?
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ChatTarget,
        prompt: &'a ApprovalPrompt,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let api = self.api.clone();
        let card = build_approval_card(prompt, &self.channel_id);
        let t = target.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let id = FeishuAdapter::send_api_text(
                    &api,
                    &t,
                    "interactive",
                    &card.to_string(),
                    "审批卡片",
                )
                .map_err(|e| AdapterError::retryable(e.to_string()))?;
                Ok(SendReceipt {
                    message_id: if id.is_empty() { None } else { Some(id) },
                    ..SendReceipt::default()
                })
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("发送审批卡片异常: {e}")))?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_group_mention_and_strips_bot_key() {
        let body = json!({
            "schema": "2.0",
            "header": {"event_id": "e1", "event_type": "im.message.receive_v1"},
            "event": {
                "sender": {"sender_type": "user", "sender_id": {"open_id": "ou_user"}},
                "message": {
                    "message_id": "om_msg1",
                    "root_id": "om_root",
                    "chat_id": "oc_group1",
                    "chat_type": "group",
                    "thread_id": "omt_123",
                    "message_type": "text",
                    "content": "{\"text\":\"@_user_1 帮我看下代码\"}",
                    "mentions": [{"key": "@_user_1", "id": {"open_id": "ou_bot"}, "name": "Blora"}]
                }
            }
        });
        let msg = parse_receive_event("f1", "ou_bot", &body).unwrap();
        assert_eq!(msg.text, "帮我看下代码");
        assert!(msg.mentioned_bot);
        assert_eq!(msg.chat_type, ChatType::Group);
        assert_eq!(msg.thread_id.as_deref(), Some("omt_123"));
        assert_eq!(msg.reply_to_message_id.as_deref(), Some("om_root"));

        let mut app_sender = body.clone();
        app_sender["event"]["sender"]["sender_type"] = json!("app");
        assert!(parse_receive_event("f1", "ou_bot", &app_sender).is_none());
    }

    #[test]
    fn post_text_parsing_and_ack_frame_roundtrip() {
        let post = json!({"zh_cn": {"content": [
            [{"tag": "text", "text": "第一段 "}, {"tag": "a", "text": "链接", "href": "https://x.test"}],
            [{"tag": "at", "user_id": "ou_u"}, {"tag": "text", "text": " 结尾"}]
        ]}});
        let parsed = parse_post_text(&post);
        assert!(parsed.contains("第一段 链接 (https://x.test)"));
        assert!(parsed.contains("@ou_u 结尾"));

        let req = Frame {
            seq_id: 42,
            log_id: 99,
            service: 7,
            method: 1,
            headers: vec![Header {
                key: "type".into(),
                value: "card".into(),
            }],
            payload: b"{}".to_vec(),
            ..Default::default()
        };
        let ack = build_ack_frame(&req, None);
        let decoded = Frame::decode(&ack.encode()).unwrap();
        assert_eq!(decoded.seq_id, 42);
        assert_eq!(decoded.log_id, 99);
        let v: Value = serde_json::from_slice(&decoded.payload).unwrap();
        assert_eq!(v["code"], 200);

        let inner = json!({"card": {"type": "raw"}});
        let ack2 = build_ack_frame(&req, Some(&inner));
        let decoded2 = Frame::decode(&ack2.encode()).unwrap();
        let v2: Value = serde_json::from_slice(&decoded2.payload).unwrap();
        let b64 = v2["data"].as_str().unwrap();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        let parsed: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(parsed["card"]["type"], "raw");
    }
}
