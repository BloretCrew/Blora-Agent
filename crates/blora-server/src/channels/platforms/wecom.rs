// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! WeCom (企业微信) AI Bot over official WebSocket long connection.

use super::super::adapter::{
    AdapterError, AdapterRunContext, BoxFuture, ChannelAdapter, ChannelEvent, ChannelState,
    ChatTarget, ChatType, InboundMessage, SendReceipt,
};
use super::super::ws_util::{
    ReadOutcome, connect_ws, read_message, send_text, set_ws_read_timeout, sleep_interruptible,
};
use blora_types::channels::ChannelConfig;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

struct OutboundCmd {
    chat_id: String,
    prefer_callback_req_id: Option<String>,
    text: String,
    respond: oneshot::Sender<Result<SendReceipt, AdapterError>>,
}

pub(crate) struct WeComAdapter {
    ws_url: String,
    bot_id: String,
    secret: String,
    out_tx: Arc<Mutex<Option<std_mpsc::Sender<OutboundCmd>>>>,
    last_callback: Arc<Mutex<HashMap<String, (String, Instant)>>>,
}

impl WeComAdapter {
    pub fn new(cfg: &ChannelConfig) -> Self {
        Self {
            ws_url: cfg.wecom_websocket_url(),
            bot_id: cfg.bot_id.clone().unwrap_or_default(),
            secret: cfg.secret.clone().unwrap_or_default(),
            out_tx: Arc::new(Mutex::new(None)),
            last_callback: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// Parse an aibot_msg_callback frame into InboundMessage (pure).
/// callback `req_id` is placed in `reply_to_message_id` so `ChatTarget.reply_anchor_message_id`
/// carries it for passive `aibot_respond_msg` replies.
pub(crate) fn parse_wecom_frame(
    channel_id: &str,
    bot_id: &str,
    v: &Value,
) -> Option<InboundMessage> {
    let cmd = v.get("cmd").and_then(Value::as_str)?;
    if cmd != "aibot_msg_callback" && cmd != "aibot_callback" {
        return None;
    }
    let body = v.get("body")?;
    let req_id = v
        .pointer("/headers/req_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let msgtype = body
        .get("msgtype")
        .and_then(Value::as_str)
        .unwrap_or("text");
    let text = if msgtype == "text" {
        body.pointer("/text/content")
            .and_then(Value::as_str)
            .unwrap_or("")
    } else {
        body.get("content").and_then(Value::as_str).unwrap_or("")
    }
    .trim()
    .to_owned();
    if text.is_empty() {
        return None;
    }
    let user_id = body
        .pointer("/from/userid")
        .or_else(|| body.get("userid"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if user_id.is_empty() || (!bot_id.is_empty() && user_id == bot_id) {
        return None;
    }
    let chatid = body
        .get("chatid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&user_id)
        .to_owned();
    let chat_type = if body.get("chattype").and_then(Value::as_str) == Some("group") {
        ChatType::Group
    } else {
        ChatType::Dm
    };
    let msgid = body
        .get("msgid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mentioned_bot = chat_type == ChatType::Dm
        || body
            .get("is_at_bot")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || body
            .get("mentioned_bot")
            .and_then(Value::as_bool)
            .unwrap_or(false);

    Some(InboundMessage {
        channel_id: channel_id.to_owned(),
        platform: "wecom".to_owned(),
        chat_id: chatid,
        chat_type,
        thread_id: None,
        user_id,
        user_name: None,
        message_id: if msgid.is_empty() {
            format!("wc-{}", uuid::Uuid::new_v4().simple())
        } else {
            msgid
        },
        text,
        reply_to_message_id: if req_id.is_empty() {
            None
        } else {
            Some(req_id)
        },
        mentioned_bot,
        sender_role: None,
        chat_name: None,
        chat_member_count: None,
        attachments: Vec::new(),
    })
}

struct PendingSend {
    is_proactive: bool,
    chat_id: String,
    text: String,
    sent_at: Instant,
    respond: oneshot::Sender<Result<SendReceipt, AdapterError>>,
}

fn enqueue_proactive<S: std::io::Read + std::io::Write>(
    ws: &mut tungstenite::WebSocket<S>,
    chat_id: &str,
    text: &str,
) -> Result<String, AdapterError> {
    let req_id = format!("req-{}", uuid::Uuid::new_v4().simple());
    let frame = json!({
        "cmd": "aibot_send_msg",
        "headers": {"req_id": req_id},
        "body": {
            "chatid": chat_id,
            "msgtype": "markdown",
            "markdown": {"content": text}
        }
    });
    send_text(ws, &frame.to_string()).map_err(AdapterError::retryable)?;
    Ok(req_id)
}

fn run_session_blocking(
    channel_id: &str,
    ws_url: &str,
    bot_id: &str,
    secret: &str,
    inbound: &tokio::sync::mpsc::Sender<ChannelEvent>,
    stop: &tokio::sync::watch::Receiver<bool>,
    cmd_rx: &mut std_mpsc::Receiver<OutboundCmd>,
    last_callback: &Arc<Mutex<HashMap<String, (String, Instant)>>>,
    on_online: &dyn Fn(),
    on_reconnect: &dyn Fn(Option<String>),
) -> Result<(), AdapterError> {
    let mut ws = connect_ws(ws_url, &[], 4 * 1024 * 1024).map_err(AdapterError::retryable)?;
    set_ws_read_timeout(&ws, Duration::from_millis(80));

    let sub_req_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
    let sub = json!({
        "cmd": "aibot_subscribe",
        "headers": {"req_id": sub_req_id},
        "body": {
            "bot_id": bot_id,
            "secret": secret,
            "device_id": format!("blora-{}", uuid::Uuid::new_v4().simple()),
        }
    });
    send_text(&mut ws, &sub.to_string()).map_err(AdapterError::retryable)?;

    let sub_deadline = Instant::now() + Duration::from_secs(15);
    let mut subscribed = false;
    let mut last_ping = Instant::now();

    while Instant::now() < sub_deadline && !subscribed {
        if *stop.borrow() {
            return Ok(());
        }
        match read_message(&mut ws) {
            ReadOutcome::Text(text) => {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    let hdr_req = v
                        .pointer("/headers/req_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if hdr_req == sub_req_id {
                        let errcode = v.get("errcode").and_then(Value::as_i64).unwrap_or(0);
                        if errcode == 0 {
                            subscribed = true;
                        } else {
                            let errmsg = v
                                .get("errmsg")
                                .and_then(Value::as_str)
                                .unwrap_or("subscribe failed");
                            return Err(AdapterError::fatal(format!(
                                "企微订阅失败 (errcode={errcode}): {errmsg}（请检查 bot_id/secret 或是否有其他实例占用连接）"
                            )));
                        }
                    }
                }
            }
            ReadOutcome::Timeout => continue,
            ReadOutcome::Ping(bytes) => {
                let _ = ws.send(tungstenite::Message::Pong(bytes.into()));
            }
            ReadOutcome::Closed(reason) => {
                on_reconnect(Some(reason.clone()));
                return Err(AdapterError::retryable(format!(
                    "订阅阶段连接关闭: {reason}"
                )));
            }
            _ => {}
        }
    }
    if !subscribed {
        return Err(AdapterError::retryable("企微订阅握手超时".to_owned()));
    }
    on_online();

    let mut pending_by_req: HashMap<String, VecDeque<PendingSend>> = HashMap::new();
    let mut out_queue: VecDeque<OutboundCmd> = VecDeque::new();
    let mut last_sent_per_chat: HashMap<String, Instant> = HashMap::new();

    loop {
        if *stop.borrow() {
            for queue in pending_by_req.values_mut() {
                for p in queue.drain(..) {
                    let _ = p.respond.send(Err(AdapterError::retryable("渠道停止")));
                }
            }
            let _ = ws.close(None);
            return Ok(());
        }

        while let Ok(cmd) = cmd_rx.try_recv() {
            out_queue.push_back(cmd);
        }

        if last_ping.elapsed() >= Duration::from_secs(30) {
            let ping = json!({
                "cmd": "ping",
                "headers": {"req_id": format!("ping-{}", uuid::Uuid::new_v4().simple())}
            });
            if send_text(&mut ws, &ping.to_string()).is_err() {
                on_reconnect(Some("心跳发送失败".to_owned()));
                return Err(AdapterError::retryable("发送心跳失败".to_owned()));
            }
            last_ping = Instant::now();
        }

        // Timeout stale unacknowledged commands (5s) -> passive falls back to proactive, proactive errors out.
        let expired_reqs: Vec<String> = pending_by_req
            .iter()
            .filter(|(_, q)| {
                q.iter()
                    .any(|p| p.sent_at.elapsed() > Duration::from_secs(5))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for req in expired_reqs {
            if let Some(mut queue) = pending_by_req.remove(&req) {
                for p in queue.drain(..) {
                    if !p.is_proactive {
                        match enqueue_proactive(&mut ws, &p.chat_id, &p.text) {
                            Ok(new_req) => {
                                pending_by_req
                                    .entry(new_req)
                                    .or_default()
                                    .push_back(PendingSend {
                                        is_proactive: true,
                                        chat_id: p.chat_id.clone(),
                                        text: p.text.clone(),
                                        sent_at: Instant::now(),
                                        respond: p.respond,
                                    });
                            }
                            Err(err) => {
                                let _ = p.respond.send(Err(err));
                            }
                        }
                    } else {
                        let _ = p.respond.send(Err(AdapterError::retryable(
                            "企微消息发送确认超时".to_owned(),
                        )));
                    }
                }
            }
        }

        // Rate limit: 30 msgs/min per chat -> >=2.05s spacing per chat.
        let should_send = out_queue
            .front()
            .map(|next| {
                last_sent_per_chat
                    .get(&next.chat_id)
                    .map(|t| t.elapsed() >= Duration::from_millis(2050))
                    .unwrap_or(true)
            })
            .unwrap_or(false);

        if should_send {
            let cmd = out_queue.pop_front().unwrap();
            last_sent_per_chat.insert(cmd.chat_id.clone(), Instant::now());
            let callback_req = cmd.prefer_callback_req_id.clone().or_else(|| {
                last_callback
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cmd.chat_id)
                    .and_then(|(rid, at)| {
                        if at.elapsed() < Duration::from_secs(240) {
                            Some(rid.clone())
                        } else {
                            None
                        }
                    })
            });

            let mut respond_slot = Some(cmd.respond);
            let mut sent_ok = false;
            if let Some(cb_req) = callback_req {
                let frame = json!({
                    "cmd": "aibot_respond_msg",
                    "headers": {"req_id": cb_req},
                    "body": {
                        "msgtype": "markdown",
                        "markdown": {"content": cmd.text}
                    }
                });
                if send_text(&mut ws, &frame.to_string()).is_ok() {
                    pending_by_req
                        .entry(cb_req)
                        .or_default()
                        .push_back(PendingSend {
                            is_proactive: false,
                            chat_id: cmd.chat_id.clone(),
                            text: cmd.text.clone(),
                            sent_at: Instant::now(),
                            respond: respond_slot.take().unwrap(),
                        });
                    sent_ok = true;
                }
            }

            if !sent_ok {
                match enqueue_proactive(&mut ws, &cmd.chat_id, &cmd.text) {
                    Ok(new_req) => {
                        pending_by_req
                            .entry(new_req)
                            .or_default()
                            .push_back(PendingSend {
                                is_proactive: true,
                                chat_id: cmd.chat_id,
                                text: cmd.text,
                                sent_at: Instant::now(),
                                respond: respond_slot.take().unwrap(),
                            });
                    }
                    Err(err) => {
                        if let Some(r) = respond_slot.take() {
                            let _ = r.send(Err(err));
                        }
                    }
                }
            }
        }

        match read_message(&mut ws) {
            ReadOutcome::Timeout => continue,
            ReadOutcome::Pong => continue,
            ReadOutcome::Ping(bytes) => {
                let _ = ws.send(tungstenite::Message::Pong(bytes.into()));
                continue;
            }
            ReadOutcome::Closed(reason) => {
                for (_, mut list) in pending_by_req.drain() {
                    while let Some(p) = list.pop_front() {
                        let _ = p.respond.send(Err(AdapterError::retryable(format!(
                            "连接断开，消息未确认: {reason}"
                        ))));
                    }
                }
                let lower = reason.to_lowercase();
                if lower.contains("kick") || reason.contains("互踢") || lower.contains("another")
                {
                    return Err(AdapterError::fatal(format!(
                        "企微连接被服务端踢下线（凭证可能在其他实例在线），已停止自动重连: {reason}"
                    )));
                }
                on_reconnect(Some(format!("连接断开: {reason}")));
                return Err(AdapterError::retryable(format!("连接断开: {reason}")));
            }
            ReadOutcome::Text(text) => handle_text_frame(
                &text,
                channel_id,
                bot_id,
                &mut ws,
                inbound,
                last_callback,
                &mut pending_by_req,
            ),
            ReadOutcome::Binary(bytes) => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    handle_text_frame(
                        text,
                        channel_id,
                        bot_id,
                        &mut ws,
                        inbound,
                        last_callback,
                        &mut pending_by_req,
                    );
                }
            }
        }
    }
}

fn handle_text_frame(
    text: &str,
    channel_id: &str,
    bot_id: &str,
    ws: &mut tungstenite::WebSocket<impl std::io::Read + std::io::Write>,
    inbound: &tokio::sync::mpsc::Sender<ChannelEvent>,
    last_callback: &Arc<Mutex<HashMap<String, (String, Instant)>>>,
    pending_by_req: &mut HashMap<String, VecDeque<PendingSend>>,
) {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if let Some(msg) = parse_wecom_frame(channel_id, bot_id, &v) {
        if let Some(anchor) = &msg.reply_to_message_id {
            last_callback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(msg.chat_id.clone(), (anchor.clone(), Instant::now()));
        }
        let _ = inbound.blocking_send(ChannelEvent::Message(msg));
        return;
    }

    let hdr_req = v
        .pointer("/headers/req_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if hdr_req.is_empty() {
        return;
    }
    if let Some(p) = pending_by_req.get_mut(&hdr_req).and_then(|q| q.pop_front()) {
        if pending_by_req.get(&hdr_req).is_some_and(|q| q.is_empty()) {
            pending_by_req.remove(&hdr_req);
        }
        let errcode = v.get("errcode").and_then(Value::as_i64).unwrap_or(0);
        if errcode == 0 {
            let _ = p.respond.send(Ok(SendReceipt {
                message_id: Some(hdr_req),
                ..SendReceipt::default()
            }));
        } else if !p.is_proactive {
            match enqueue_proactive(ws, &p.chat_id, &p.text) {
                Ok(new_req) => {
                    pending_by_req
                        .entry(new_req)
                        .or_default()
                        .push_back(PendingSend {
                            is_proactive: true,
                            chat_id: p.chat_id.clone(),
                            text: p.text.clone(),
                            sent_at: Instant::now(),
                            respond: p.respond,
                        });
                }
                Err(err) => {
                    let _ = p.respond.send(Err(err));
                }
            }
        } else {
            let errmsg = v
                .get("errmsg")
                .and_then(Value::as_str)
                .unwrap_or("send error");
            let _ = p.respond.send(Err(AdapterError::retryable(format!(
                "企微发送失败 (errcode={errcode}): {errmsg}"
            ))));
        }
    }
}

impl ChannelAdapter for WeComAdapter {
    fn max_message_length(&self) -> usize {
        4000
    }

    fn run<'a>(&'a self, ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            if self.bot_id.is_empty() || self.secret.is_empty() {
                ctx.set_status(ChannelState::Error, Some("缺少 botId 或 secret".into()));
                return Err(AdapterError::fatal("企微 bot_id/secret 为空"));
            }
            ctx.set_status(ChannelState::Starting, None);
            let (cmd_tx, mut cmd_rx) = std_mpsc::channel::<OutboundCmd>();
            *self.out_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(cmd_tx);

            let ws_url = self.ws_url.clone();
            let bot_id = self.bot_id.clone();
            let secret = self.secret.clone();
            let last_callback = self.last_callback.clone();
            let channel_id = ctx.channel_id.clone();
            let inbound = ctx.inbound.clone();
            let stop = ctx.stop.clone();
            let status_online = ctx.status.clone();
            let status_reconn = ctx.status.clone();

            let res = tokio::task::spawn_blocking(move || {
                let mut backoff_idx = 0usize;
                let backoffs = [2u64, 5, 10, 30, 60];
                loop {
                    if *stop.borrow() {
                        return Ok(());
                    }
                    let on_online = || status_online(ChannelState::Online, None);
                    let on_reconnect = |err: Option<String>| {
                        status_reconn(ChannelState::Reconnecting, err);
                    };
                    let res = run_session_blocking(
                        &channel_id,
                        &ws_url,
                        &bot_id,
                        &secret,
                        &inbound,
                        &stop,
                        &mut cmd_rx,
                        &last_callback,
                        &on_online,
                        &on_reconnect,
                    );
                    if *stop.borrow() {
                        return Ok(());
                    }
                    match res {
                        Ok(()) => return Ok(()),
                        Err(err) if err.session_expired || !err.retryable => {
                            status_reconn(ChannelState::Error, Some(err.message.clone()));
                            return Err(err);
                        }
                        Err(err) => {
                            let delay = backoffs[backoff_idx.min(backoffs.len() - 1)];
                            backoff_idx = (backoff_idx + 1).min(backoffs.len() - 1);
                            status_reconn(ChannelState::Reconnecting, Some(err.message.clone()));
                            sleep_interruptible(Duration::from_secs(delay), &|| *stop.borrow());
                        }
                    }
                }
            })
            .await;
            *self.out_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
            res.map_err(|e| AdapterError::retryable(format!("企微 WS 线程异常: {e}")))?
        })
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let tx = self
            .out_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let chat_id = target.chat_id.clone();
        let prefer_cb = reply_to
            .map(str::to_owned)
            .or_else(|| target.reply_anchor_message_id.clone());
        let text = text.to_owned();
        Box::pin(async move {
            let Some(tx) = tx else {
                return Err(AdapterError::retryable(
                    "企微 WebSocket 尚未连接".to_owned(),
                ));
            };
            let (respond_tx, respond_rx) = oneshot::channel();
            tx.send(OutboundCmd {
                chat_id,
                prefer_callback_req_id: prefer_cb,
                text,
                respond: respond_tx,
            })
            .map_err(|_| AdapterError::retryable("企微发送队列已关闭".to_owned()))?;
            match tokio::time::timeout(Duration::from_secs(20), respond_rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(AdapterError::retryable("企微发送任务已取消".to_owned())),
                Err(_) => Err(AdapterError::retryable("企微发送超时（20s）".to_owned())),
            }
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            *self.out_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_callback() {
        let v = json!({
            "cmd": "aibot_msg_callback",
            "headers": {"req_id": "cb-req-1"},
            "body": {
                "msgid": "m1",
                "chatid": "wc_user_1",
                "chattype": "single",
                "msgtype": "text",
                "text": {"content": "你好"},
                "from": {"userid": "zhangsan"}
            }
        });
        let m = parse_wecom_frame("wc1", "botid", &v).unwrap();
        assert_eq!(m.text, "你好");
        assert_eq!(m.chat_id, "wc_user_1");
        assert_eq!(m.chat_type, ChatType::Dm);
        assert_eq!(m.reply_to_message_id.as_deref(), Some("cb-req-1"));
        assert_eq!(
            m.target().reply_anchor_message_id.as_deref(),
            Some("cb-req-1")
        );

        let bot_echo = {
            let mut v2 = v.clone();
            v2["body"]["from"]["userid"] = json!("botid");
            v2
        };
        assert!(parse_wecom_frame("wc1", "botid", &bot_echo).is_none());
    }
}
