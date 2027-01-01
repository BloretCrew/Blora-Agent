// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! WeChat personal account via Tencent iLink Bot API (HTTPS long-polling, QR login).

use super::super::adapter::{
    AdapterError, AdapterRunContext, BoxFuture, ChannelAdapter, ChannelEvent, ChannelState,
    ChatTarget, ChatType, InboundMessage, SendReceipt, truncate,
};
use super::super::ws_util::urlencode;
use base64::Engine as _;
use blora_types::channels::{ChannelConfig, ChannelStore};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CLIENT_VERSION: &str = "131584"; // (2 << 16) | (2 << 8) | 0

struct ILinkRespError {
    ret: Option<i64>,
    errcode: Option<i64>,
    errmsg: String,
}

impl ILinkRespError {
    fn code(&self) -> Option<i64> {
        self.ret.or(self.errcode)
    }

    fn is_session_expired(&self) -> bool {
        if self.code() == Some(-14) {
            return true;
        }
        if self.code() == Some(-2) {
            let lower = self.errmsg.to_ascii_lowercase();
            return lower.contains("session")
                || lower.contains("expired")
                || lower.contains("invalid token");
        }
        false
    }

    fn is_context_session_error(&self) -> bool {
        if self.is_session_expired() {
            return true;
        }
        if self.code() == Some(-2) {
            let lower = self.errmsg.to_ascii_lowercase();
            return lower.contains("context")
                || lower.contains("prepare")
                || lower.contains("token");
        }
        false
    }

    fn is_prepare_not_ready(&self) -> bool {
        self.code() == Some(-2) && self.errmsg.to_ascii_lowercase().contains("prepare failed")
    }
}

fn ilink_headers(req: ureq::Request, token: &str) -> ureq::Request {
    let mut builder = req
        .set("Content-Type", "application/json")
        .set("iLink-App-Id", "bot")
        .set("iLink-App-ClientVersion", CLIENT_VERSION);
    if !token.is_empty() {
        let uin_num = u32::from_le_bytes(
            *uuid::Uuid::new_v4()
                .as_bytes()
                .first_chunk::<4>()
                .unwrap_or(&[1, 2, 3, 4]),
        );
        let uin_b64 = base64::engine::general_purpose::STANDARD.encode(uin_num.to_string());
        builder = builder
            .set("AuthorizationType", "ilink_bot_token")
            .set("Authorization", &format!("Bearer {token}"))
            .set("X-WECHAT-UIN", &uin_b64);
    }
    builder
}

fn post_ilink(
    base_url: &str,
    token: &str,
    endpoint: &str,
    mut body: Value,
    timeout_secs: u64,
) -> Result<Value, ILinkRespError> {
    if let Some(obj) = body.as_object_mut() {
        obj.entry("base_info".to_owned())
            .or_insert_with(|| json!({"channel_version": "2.2.0"}));
    }
    let url = format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        endpoint.trim_start_matches('/')
    );
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(0)
        .build();
    let req = ilink_headers(agent.post(&url), token);
    let resp = req.send_json(body);
    match resp {
        Ok(r) => {
            let value: Value = r.into_json().map_err(|e| ILinkRespError {
                ret: None,
                errcode: None,
                errmsg: format!("响应解析失败: {e}"),
            })?;
            let ret = value.get("ret").and_then(Value::as_i64);
            let errcode = value.get("errcode").and_then(Value::as_i64);
            if ret.is_some_and(|c| c != 0) || errcode.is_some_and(|c| c != 0) {
                return Err(ILinkRespError {
                    ret,
                    errcode,
                    errmsg: value
                        .get("errmsg")
                        .or_else(|| value.get("msg"))
                        .and_then(Value::as_str)
                        .unwrap_or("ilink error")
                        .to_owned(),
                });
            }
            Ok(value)
        }
        Err(ureq::Error::Status(code, r)) => {
            let text: String = r.into_string().unwrap_or_default();
            if let Ok(value) = serde_json::from_str::<Value>(&text)
                && (value.get("ret").is_some() || value.get("errcode").is_some())
            {
                return Err(ILinkRespError {
                    ret: value.get("ret").and_then(Value::as_i64),
                    errcode: value.get("errcode").and_then(Value::as_i64),
                    errmsg: value
                        .get("errmsg")
                        .and_then(Value::as_str)
                        .unwrap_or("ilink http error")
                        .to_owned(),
                });
            }
            Err(ILinkRespError {
                ret: None,
                errcode: None,
                errmsg: format!("HTTP {code}: {}", truncate(&text, 160)),
            })
        }
        Err(err) => Err(ILinkRespError {
            ret: None,
            errcode: None,
            errmsg: format!("网络错误: {err}"),
        }),
    }
}

// ---------------------------------------------------------------------------
// QR login helpers (used by api.rs background login tasks)
// ---------------------------------------------------------------------------

pub(crate) struct QrCodeInfo {
    pub qr_token: String,
    pub qr_url: String,
}

pub(crate) fn fetch_qr_code(base_url: &str) -> Result<QrCodeInfo, String> {
    let url = format!(
        "{}/ilink/bot/get_bot_qrcode?bot_type=3",
        base_url.trim_end_matches('/')
    );
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirects(0)
        .build();
    let resp = ilink_headers(agent.get(&url), "")
        .call()
        .map_err(|e| format!("获取微信登录二维码失败: {e}"))?;
    let value: Value = resp
        .into_json()
        .map_err(|e| format!("解析二维码响应失败: {e}"))?;
    let qr_token = value
        .get("qrcode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if qr_token.is_empty() {
        return Err("二维码接口未返回 qrcode".to_owned());
    }
    // Must encode qrcode_img_content (liteapp URL), never bare hex.
    let qr_url = value
        .get("qrcode_img_content")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&qr_token)
        .to_owned();
    Ok(QrCodeInfo { qr_token, qr_url })
}

pub(crate) enum QrPoll {
    Wait,
    Scanned,
    Expired,
    Confirmed {
        account_id: String,
        token: String,
        base_url: String,
        user_id: Option<String>,
    },
}

pub(crate) fn poll_qr_status(
    current_base: &str,
    qr_token: &str,
) -> Result<(QrPoll, String), String> {
    let url = format!(
        "{}/ilink/bot/get_qrcode_status?qrcode={}",
        current_base.trim_end_matches('/'),
        urlencode(qr_token)
    );
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(35))
        .redirects(0)
        .build();
    let resp = ilink_headers(agent.get(&url), "")
        .call()
        .map_err(|e| format!("轮询扫码状态失败: {e}"))?;
    let value: Value = resp
        .into_json()
        .map_err(|e| format!("解析扫码状态失败: {e}"))?;
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("wait");
    let next_base = current_base.to_owned();
    match status {
        "scaned" => Ok((QrPoll::Scanned, next_base)),
        "scaned_but_redirect" => {
            let host = value
                .get("redirect_host")
                .and_then(Value::as_str)
                .unwrap_or("");
            let next = if host.is_empty() {
                next_base
            } else if host.starts_with("http://") || host.starts_with("https://") {
                host.trim_end_matches('/').to_owned()
            } else {
                format!("https://{}", host.trim_end_matches('/'))
            };
            Ok((QrPoll::Scanned, next))
        }
        "expired" => Ok((QrPoll::Expired, next_base)),
        "confirmed" => {
            let account_id = value
                .get("ilink_bot_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let token = value
                .get("bot_token")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if account_id.is_empty() || token.is_empty() {
                return Err("扫码确认响应缺少 ilink_bot_id 或 bot_token".to_owned());
            }
            let returned_base = value
                .get("baseurl")
                .or_else(|| value.get("base_url"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| next_base.clone());
            let user_id = value
                .get("ilink_user_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok((
                QrPoll::Confirmed {
                    account_id,
                    token,
                    base_url: returned_base,
                    user_id,
                },
                next_base,
            ))
        }
        _ => Ok((QrPoll::Wait, next_base)),
    }
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

pub(crate) struct WeixinAdapter {
    channel_id: String,
    account_id: String,
    token: String,
    base_url: String,
    split_multiline: bool,
    store: Arc<ChannelStore>,
    tokens: Arc<Mutex<HashMap<String, String>>>,
    tickets: Arc<Mutex<HashMap<String, (String, Instant)>>>,
    send_gate: tokio::sync::Mutex<()>,
    last_send_at: Mutex<Option<Instant>>,
}

impl WeixinAdapter {
    pub fn new(cfg: &ChannelConfig, store: Arc<ChannelStore>) -> Self {
        let tokens = store
            .load_state::<HashMap<String, String>>(&cfg.id, "ctx-tokens")
            .ok()
            .flatten()
            .unwrap_or_default();
        Self {
            channel_id: cfg.id.clone(),
            account_id: cfg.account_id.clone().unwrap_or_default(),
            token: cfg.token.clone().unwrap_or_default(),
            base_url: cfg.weixin_base_url(),
            split_multiline: cfg.split_multiline,
            store,
            tokens: Arc::new(Mutex::new(tokens)),
            tickets: Arc::new(Mutex::new(HashMap::new())),
            send_gate: tokio::sync::Mutex::new(()),
            last_send_at: Mutex::new(None),
        }
    }

    fn save_context_token(&self, user_id: &str, token: &str) {
        let mut map = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(user_id).map(String::as_str) != Some(token) {
            map.insert(user_id.to_owned(), token.to_owned());
            let _ = self.store.save_state(&self.channel_id, "ctx-tokens", &*map);
        }
    }

    fn remove_context_token(&self, user_id: &str) {
        let mut map = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        if map.remove(user_id).is_some() {
            let _ = self.store.save_state(&self.channel_id, "ctx-tokens", &*map);
        }
    }

    fn context_token(&self, user_id: &str) -> Option<String> {
        self.tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(user_id)
            .cloned()
    }

    fn parse_inbound_msg(&self, msg: &Value) -> Option<InboundMessage> {
        let from_user = msg
            .get("from_user_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if from_user.is_empty() || from_user == self.account_id {
            return None;
        }
        // Skip bot-originated messages (message_type == 2 marks bot messages in iLink).
        if msg.get("message_type").and_then(Value::as_i64) == Some(2)
            || msg.get("msg_type").and_then(Value::as_i64) == Some(2)
        {
            return None;
        }
        let mut texts = Vec::new();
        if let Some(items) = msg.get("item_list").and_then(Value::as_array) {
            for item in items {
                if item.get("type").and_then(Value::as_i64) == Some(1)
                    && let Some(t) = item
                        .get("text_item")
                        .and_then(|ti| ti.get("text"))
                        .and_then(Value::as_str)
                {
                    texts.push(t.to_owned());
                }
            }
        }
        let text = texts.join("\n").trim().to_owned();
        if text.is_empty() {
            return None;
        }
        let message_id = msg
            .get("message_id")
            .or_else(|| msg.get("msg_id"))
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            })
            .unwrap_or_else(|| format!("wx-{}", uuid::Uuid::new_v4().simple()));
        let chat_id = msg
            .get("group_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(from_user)
            .to_owned();
        let chat_type = if chat_id != from_user {
            ChatType::Group
        } else {
            ChatType::Dm
        };
        Some(InboundMessage {
            channel_id: self.channel_id.clone(),
            platform: "weixin".to_owned(),
            chat_id,
            chat_type,
            thread_id: None,
            user_id: from_user.to_owned(),
            user_name: None,
            message_id,
            text,
            reply_to_message_id: None,
            mentioned_bot: true,
            sender_role: None,
            chat_name: None,
            chat_member_count: None,
            attachments: Vec::new(),
        })
    }

    async fn run_poll_loop(&self, ctx: &AdapterRunContext) -> Result<(), AdapterError> {
        let mut cursor = self.store.load_cursor(&self.account_id);
        let mut fail_count: u32 = 0;
        loop {
            if *ctx.stop.borrow() {
                return Ok(());
            }
            let poll_base = self.base_url.clone();
            let token = self.token.clone();
            let cur = cursor.clone();
            let result = tokio::task::spawn_blocking(move || {
                post_ilink(
                    &poll_base,
                    &token,
                    "ilink/bot/getupdates",
                    json!({"get_updates_buf": cur}),
                    45,
                )
            })
            .await;

            let response = match result {
                Ok(Ok(value)) => {
                    fail_count = 0;
                    ctx.set_status(ChannelState::Online, None);
                    value
                }
                Ok(Err(err)) => {
                    if err.is_session_expired() {
                        ctx.set_status(
                            ChannelState::Error,
                            Some("微信登录状态已失效，请重新扫码".to_owned()),
                        );
                        return Err(AdapterError::expired(format!(
                            "iLink 会话失效 (code {:?}): {}",
                            err.code(),
                            err.errmsg
                        )));
                    }
                    fail_count += 1;
                    let delay = if fail_count <= 2 { 2 } else { 30 };
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    continue;
                }
                Err(err) => {
                    fail_count += 1;
                    tracing::warn!(channel = %self.channel_id, error = %err, "weixin poll join error");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };

            let msgs = response
                .get("msgs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut inbound_batch = Vec::new();
            for raw in &msgs {
                // Persist context_token even if the message itself has no text.
                let from_user = raw
                    .get("from_user_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !from_user.is_empty()
                    && let Some(ct) = raw.get("context_token").and_then(Value::as_str)
                    && !ct.is_empty()
                {
                    self.save_context_token(from_user, ct);
                }
                if let Some(inbound) = self.parse_inbound_msg(raw) {
                    inbound_batch.push(inbound);
                }
            }

            // Dispatch BEFORE advancing and persisting cursor so messages are never lost on shutdown.
            for msg in inbound_batch {
                if ctx.inbound.send(ChannelEvent::Message(msg)).await.is_err() {
                    return Ok(());
                }
            }

            let next_buf = response
                .get("get_updates_buf")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !next_buf.is_empty() && next_buf != cursor {
                cursor = next_buf.to_owned();
                let _ = self.store.save_cursor(&self.account_id, &cursor);
            }
        }
    }

    fn do_send_message(&self, chat_id: &str, text: &str) -> Result<(), AdapterError> {
        let base_url = &self.base_url;
        let token = &self.token;
        let ctx_token = self.context_token(chat_id);

        for attempt in 0..5 {
            let build_body = |with_ctx: Option<&str>| {
                let mut msg = Map::new();
                msg.insert("from_user_id".into(), json!(""));
                msg.insert("to_user_id".into(), json!(chat_id));
                msg.insert(
                    "client_id".into(),
                    json!(format!("blora-weixin-{}", uuid::Uuid::new_v4().simple())),
                );
                msg.insert("message_type".into(), json!(2));
                msg.insert("message_state".into(), json!(2));
                msg.insert(
                    "item_list".into(),
                    json!([{"type": 1, "text_item": {"text": text}}]),
                );
                if let Some(ct) = with_ctx {
                    msg.insert("context_token".into(), json!(ct));
                }
                json!({"msg": Value::Object(msg)})
            };

            match post_ilink(
                base_url,
                token,
                "ilink/bot/sendmessage",
                build_body(ctx_token.as_deref()),
                20,
            ) {
                Ok(_) => return Ok(()),
                Err(err) => {
                    if ctx_token.is_some() && err.is_context_session_error() {
                        // Fallback: retry once without context_token.
                        match post_ilink(
                            base_url,
                            token,
                            "ilink/bot/sendmessage",
                            build_body(None),
                            20,
                        ) {
                            Ok(_) => {
                                self.remove_context_token(chat_id);
                                return Ok(());
                            }
                            Err(retry_err) => {
                                if retry_err.is_session_expired() {
                                    self.remove_context_token(chat_id);
                                    return Err(AdapterError::expired(format!(
                                        "微信会话失效: {}",
                                        retry_err.errmsg
                                    )));
                                }
                                if retry_err.is_prepare_not_ready() {
                                    return Err(AdapterError::fatal(
                                        "微信 bot 会话窗口尚未建立，请先给对方发条消息后再重试（iLink 主动发消息限制）",
                                    ));
                                }
                                if retry_err.code() != Some(-2) {
                                    return Err(AdapterError::retryable(format!(
                                        "微信发送失败: {}",
                                        retry_err.errmsg
                                    )));
                                }
                                // Fall through to rate-limit retry handling below.
                                if attempt >= 3 {
                                    return Err(AdapterError::retryable(
                                        "微信发送限流，请稍后重试".to_owned(),
                                    ));
                                }
                            }
                        }
                    } else if err.is_session_expired() {
                        return Err(AdapterError::expired(format!(
                            "微信登录状态失效，请重新扫码 ({})",
                            err.errmsg
                        )));
                    } else if err.code() != Some(-2) {
                        return Err(AdapterError::retryable(format!(
                            "微信发送失败: {}",
                            err.errmsg
                        )));
                    } else if attempt >= 3 {
                        return Err(AdapterError::retryable(
                            "微信发送被限流，请稍后重试".to_owned(),
                        ));
                    }
                    let backoff = 2u64.pow(attempt + 1).min(30);
                    std::thread::sleep(Duration::from_secs(backoff));
                }
            }
        }
        Err(AdapterError::retryable("微信发送多次重试仍失败".to_owned()))
    }

    fn typing_ticket_fetch(
        base: &str,
        token: &str,
        user_id: &str,
        context_token: Option<String>,
        tickets: &Arc<Mutex<HashMap<String, (String, Instant)>>>,
    ) -> Option<String> {
        let resp = post_ilink(
            base,
            token,
            "ilink/bot/getconfig",
            json!({
                "ilink_user_id": user_id,
                "context_token": context_token,
            }),
            15,
        )
        .ok()?;
        let ticket = resp
            .get("typing_ticket")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())?
            .to_owned();
        tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(user_id.to_owned(), (ticket.clone(), Instant::now()));
        Some(ticket)
    }
}

impl ChannelAdapter for WeixinAdapter {
    fn max_message_length(&self) -> usize {
        1800
    }

    fn run<'a>(&'a self, ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            if self.token.is_empty() || self.account_id.is_empty() {
                ctx.set_status(
                    ChannelState::Error,
                    Some("缺少 token 或 accountId".to_owned()),
                );
                return Err(AdapterError::fatal("微信凭据为空，请先扫码登录"));
            }
            ctx.set_status(ChannelState::Starting, None);
            self.run_poll_loop(&ctx).await
        })
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        _reply_to: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let chat_id = target.chat_id.clone();
        let text = text.to_owned();
        Box::pin(async move {
            let _guard = self.send_gate.lock().await;
            // Global serial pacing (~1.5s between text bubbles).
            let sleep_dur = {
                let last = self.last_send_at.lock().unwrap_or_else(|e| e.into_inner());
                last.and_then(|last_at| {
                    let elapsed = last_at.elapsed();
                    if elapsed < Duration::from_millis(1500) {
                        Some(Duration::from_millis(1500) - elapsed)
                    } else {
                        None
                    }
                })
            };
            if let Some(d) = sleep_dur {
                tokio::time::sleep(d).await;
            }
            *self.last_send_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            if self.split_multiline {
                let lines: Vec<&str> = text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                if lines.len() > 1 {
                    for (idx, line) in lines.iter().enumerate() {
                        if idx > 0 {
                            tokio::time::sleep(Duration::from_millis(1500)).await;
                        }
                        self.do_send_message(&chat_id, line)?;
                    }
                    return Ok(SendReceipt::default());
                }
            }
            self.do_send_message(&chat_id, &text)?;
            Ok(SendReceipt::default())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ChatTarget, typing: bool) -> BoxFuture<'a, ()> {
        let base = self.base_url.clone();
        let token = self.token.clone();
        let user_id = target.chat_id.clone();
        let cached_ticket = {
            let cache = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
            cache.get(&user_id).and_then(|(t, at)| {
                if at.elapsed() < Duration::from_secs(600) {
                    Some(t.clone())
                } else {
                    None
                }
            })
        };
        let context_token = self.context_token(&user_id);
        let tickets = self.tickets.clone();
        Box::pin(async move {
            let ticket = match cached_ticket {
                Some(t) => Some(t),
                None => {
                    let (b, tok, uid, ct, tickets_arc) = (
                        base.clone(),
                        token.clone(),
                        user_id.clone(),
                        context_token.clone(),
                        tickets.clone(),
                    );
                    tokio::task::spawn_blocking(move || {
                        Self::typing_ticket_fetch(&b, &tok, &uid, ct, &tickets_arc)
                    })
                    .await
                    .ok()
                    .flatten()
                }
            };
            if let Some(ticket) = ticket {
                let (b, tok, uid) = (base.clone(), token.clone(), user_id.clone());
                let status = if typing { 1 } else { 2 };
                let _ = tokio::task::spawn_blocking(move || {
                    post_ilink(
                        &b,
                        &tok,
                        "ilink/bot/sendtyping",
                        json!({
                            "ilink_user_id": uid,
                            "typing_ticket": ticket,
                            "status": status,
                        }),
                        10,
                    )
                })
                .await;
            }
        })
    }
}
