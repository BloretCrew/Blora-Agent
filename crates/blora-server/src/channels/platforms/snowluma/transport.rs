// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! SnowLuma OneBot v11 transports: forward/reverse WebSocket, HTTP SSE, HTTP actions.

use super::super::super::adapter::{AdapterError, AdapterRunContext, ChannelState};
use super::super::super::ws_util::{
    ReadOutcome, connect_http_stream, connect_ws_with_options, read_message, send_text,
    set_read_timeout,
};
use super::SnowLumaShared;
use super::parse::is_onebot_event;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkRole {
    Api,
    Event,
    Universal,
}

impl LinkRole {
    pub(crate) fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "api" => Self::Api,
            "event" => Self::Event,
            _ => Self::Universal,
        }
    }

    pub(crate) fn supports_events(self) -> bool {
        matches!(self, Self::Event | Self::Universal)
    }

    pub(crate) fn supports_api(self) -> bool {
        matches!(self, Self::Api | Self::Universal)
    }
}

#[derive(Clone)]
pub(crate) enum OutboundSink {
    Blocking(std::sync::mpsc::Sender<String>),
    Async(tokio::sync::mpsc::UnboundedSender<String>),
}

impl OutboundSink {
    fn send(&self, frame: String) -> bool {
        match self {
            Self::Blocking(tx) => tx.send(frame).is_ok(),
            Self::Async(tx) => tx.send(frame).is_ok(),
        }
    }
}

pub(crate) struct WsLink {
    pub(crate) role: LinkRole,
    out: OutboundSink,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    closed: AtomicBool,
}

impl WsLink {
    pub(crate) fn new(role: LinkRole, out: OutboundSink) -> Self {
        Self {
            role,
            out,
            pending: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        }
    }

    pub(crate) fn send_frame(&self, frame: String) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        self.out.send(frame)
    }

    pub(crate) fn resolve(&self, echo: &str, value: Value) -> bool {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(echo);
        if let Some(tx) = sender {
            let _ = tx.send(value);
            true
        } else {
            false
        }
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub(crate) async fn call(&self, echo: &str, frame: String) -> Result<Value, AdapterError> {
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(echo.to_owned(), tx);
        if !self.send_frame(frame) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(echo);
            return Err(AdapterError::retryable("SnowLuma 连接已断开"));
        }
        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Err(AdapterError::retryable("SnowLuma 连接已断开")),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(echo);
                Err(AdapterError::retryable("SnowLuma 动作响应超时"))
            }
        }
    }
}

pub(crate) fn parse_action_response(value: Value) -> Result<Value, AdapterError> {
    let status = value.get("status").and_then(Value::as_str);
    let retcode = value.get("retcode").and_then(Value::as_i64).unwrap_or(0);
    let ok_status = status.is_none() || matches!(status, Some("ok") | Some("async"));
    if ok_status && retcode == 0 {
        return Ok(value.get("data").cloned().unwrap_or(Value::Null));
    }
    let wording = value
        .get("wording")
        .and_then(Value::as_str)
        .or_else(|| value.get("message").and_then(Value::as_str))
        .unwrap_or("action failed");
    Err(AdapterError::fatal(format!(
        "SnowLuma 动作失败（retcode={retcode}）: {wording}"
    )))
}

pub(crate) fn http_action(
    base_url: &str,
    access_token: &str,
    action: &str,
    params: Value,
) -> Result<Value, AdapterError> {
    let url = format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        action.trim_start_matches('/')
    );
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .redirects(2)
        .build();
    let req = agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {access_token}"));
    match req.send_json(params) {
        Ok(resp) => {
            let value: Value = resp
                .into_json()
                .map_err(|e| AdapterError::retryable(format!("解析 SnowLuma 响应失败: {e}")))?;
            parse_action_response(value)
        }
        Err(ureq::Error::Status(code, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("wording")
                        .or_else(|| v.get("message"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| text.chars().take(200).collect());
            if code == 401 || code == 403 {
                Err(AdapterError::fatal(format!(
                    "SnowLuma 鉴权失败（HTTP {code}）: {detail}"
                )))
            } else {
                Err(AdapterError::retryable(format!(
                    "SnowLuma HTTP 动作 {action} 失败（HTTP {code}）: {detail}"
                )))
            }
        }
        Err(err) => Err(AdapterError::retryable(format!(
            "SnowLuma HTTP 请求失败: {err}"
        ))),
    }
}

fn now() -> Instant {
    Instant::now()
}

pub(crate) fn run_forward_ws_blocking(
    shared: Arc<SnowLumaShared>,
    ctx: AdapterRunContext,
) -> Result<(), AdapterError> {
    let auth = format!("Bearer {}", shared.access_token);
    let conn = connect_ws_with_options(
        &shared.ws_url,
        &[("Authorization", auth.as_str())],
        100 * 1024 * 1024,
        true,
    )
    .map_err(|e| AdapterError::retryable(format!("连接 SnowLuma WebSocket 失败: {e}")))?;
    let mut ws = conn.ws;
    set_read_timeout(&conn.tcp, Duration::from_millis(100));
    let (out_tx, out_rx) = std::sync::mpsc::channel::<String>();
    let link = Arc::new(WsLink::new(
        LinkRole::Universal,
        OutboundSink::Blocking(out_tx),
    ));
    *shared
        .forward_link
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&link));
    shared.set_status(ChannelState::Online, None);
    tracing::info!(
        channel = %shared.channel_id,
        ws_url = %shared.ws_url,
        "SnowLuma 正向 WebSocket 已连接"
    );

    let mut last_inbound = now();
    let mut last_ping = now();
    let mut outcome: Result<(), AdapterError> = Ok(());
    loop {
        let stop_now = *ctx.stop.borrow() || ctx.stop.has_changed().is_err();
        if stop_now {
            let _ = ws.close(None);
            break;
        }
        while let Ok(frame) = out_rx.try_recv() {
            if let Err(err) = send_text(&mut ws, &frame) {
                outcome = Err(AdapterError::retryable(format!(
                    "SnowLuma WebSocket 发送失败: {err}"
                )));
                break;
            }
        }
        if outcome.is_err() {
            break;
        }
        if last_ping.elapsed() >= Duration::from_secs(25) {
            let _ = ws.send(tungstenite::Message::Ping(Vec::new().into()));
            last_ping = now();
            if last_inbound.elapsed() > Duration::from_secs(75) {
                outcome = Err(AdapterError::retryable(
                    "SnowLuma WebSocket 长时间无响应，准备重连",
                ));
                break;
            }
        }
        match read_message(&mut ws) {
            ReadOutcome::Text(text) => {
                last_inbound = now();
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if value.get("post_type").is_none()
                    && let Some(echo) = value.get("echo").and_then(Value::as_str).map(str::to_owned)
                {
                    link.resolve(&echo, value);
                } else if is_onebot_event(&value) {
                    shared.handle_event_blocking(value);
                }
            }
            ReadOutcome::Ping(bytes) => {
                last_inbound = now();
                let _ = ws.send(tungstenite::Message::Pong(bytes.into()));
            }
            ReadOutcome::Pong => {
                last_inbound = now();
            }
            ReadOutcome::Binary(_) | ReadOutcome::Timeout => {}
            ReadOutcome::Closed(reason) => {
                outcome = Err(AdapterError::retryable(format!(
                    "SnowLuma WebSocket 已断开: {reason}"
                )));
                break;
            }
        }
    }

    {
        let mut slot = shared
            .forward_link
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|l| Arc::ptr_eq(l, &link)) {
            *slot = None;
        }
    }
    link.close();
    if outcome.is_err() {
        shared.set_status(
            ChannelState::Reconnecting,
            Some("SnowLuma WebSocket 已断开，正在重连".to_owned()),
        );
    }
    outcome
}

pub(crate) async fn serve_reverse_ws(
    mut socket: WebSocket,
    shared: Arc<SnowLumaShared>,
    role: Option<String>,
) {
    let role = LinkRole::parse(role.as_deref());
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let link = Arc::new(WsLink::new(role, OutboundSink::Async(out_tx)));
    shared
        .reverse_links
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Arc::clone(&link));
    shared.set_status(ChannelState::Online, None);
    tracing::info!(
        channel = %shared.channel_id,
        role = ?role,
        "SnowLuma 反向 WebSocket 已连接"
    );

    let mut stop = shared
        .ctx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|ctx| ctx.stop.clone());
    let mut last_inbound = now();
    let mut ping_tick = tokio::time::interval(Duration::from_secs(25));
    ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = async {
                if let Some(stop) = stop.as_mut() {
                    let _ = stop.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => break,
            frame = out_rx.recv() => {
                let Some(frame) = frame else { break };
                if socket.send(AxumWsMessage::Text(frame.into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => {
                let Some(Ok(message)) = incoming else { break };
                last_inbound = now();
                match message {
                    AxumWsMessage::Text(text) => {
                        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                        if value.get("post_type").is_none()
                            && let Some(echo) = value.get("echo").and_then(Value::as_str).map(str::to_owned)
                        {
                            link.resolve(&echo, value);
                        } else if role.supports_events() && is_onebot_event(&value) {
                            shared.handle_event_async(value).await;
                        }
                    }
                    AxumWsMessage::Binary(_) => {}
                    AxumWsMessage::Ping(payload) => {
                        let _ = socket.send(AxumWsMessage::Pong(payload)).await;
                    }
                    AxumWsMessage::Pong(_) => {}
                    AxumWsMessage::Close(_) => break,
                }
            }
            _ = ping_tick.tick() => {
                if last_inbound.elapsed() > Duration::from_secs(90) {
                    break;
                }
                if socket.send(AxumWsMessage::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }

    {
        let mut links = shared
            .reverse_links
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        links.retain(|l| !Arc::ptr_eq(l, &link));
        let remaining = links.len();
        drop(links);
        if remaining == 0 {
            shared.set_status(
                ChannelState::Reconnecting,
                Some("SnowLuma 反向 WebSocket 已断开，等待重新连接".to_owned()),
            );
        }
    }
    link.close();
    tracing::info!(
        channel = %shared.channel_id,
        role = ?role,
        "SnowLuma 反向 WebSocket 已断开"
    );
}

struct ChunkedDecoder {
    state: ChunkState,
}

enum ChunkState {
    Size(String),
    Data(usize),
    Crlf(usize),
    Done,
}

impl ChunkedDecoder {
    fn new() -> Self {
        Self {
            state: ChunkState::Size(String::new()),
        }
    }

    fn feed(&mut self, mut input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        loop {
            match &mut self.state {
                ChunkState::Done => return Ok(()),
                ChunkState::Size(line) => {
                    let Some(pos) = input.iter().position(|b| *b == b'\n') else {
                        line.push_str(&String::from_utf8_lossy(input));
                        return Ok(());
                    };
                    line.push_str(&String::from_utf8_lossy(&input[..pos]));
                    input = &input[pos + 1..];
                    let raw = line.trim();
                    let hex = raw.split(';').next().unwrap_or("").trim();
                    let size = usize::from_str_radix(hex, 16)
                        .map_err(|_| format!("无效的 SSE chunk 大小: {raw}"))?;
                    *line = String::new();
                    if size == 0 {
                        self.state = ChunkState::Done;
                        return Ok(());
                    }
                    self.state = ChunkState::Data(size);
                }
                ChunkState::Data(remaining) => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    let take = (*remaining).min(input.len());
                    out.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    *remaining -= take;
                    if *remaining == 0 {
                        self.state = ChunkState::Crlf(2);
                    }
                }
                ChunkState::Crlf(remaining) => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    let take = (*remaining).min(input.len());
                    input = &input[take..];
                    *remaining -= take;
                    if *remaining == 0 {
                        self.state = ChunkState::Size(String::new());
                    }
                }
            }
        }
    }
}

struct SseParser {
    line: Vec<u8>,
    data: String,
    last_id: Option<String>,
}

impl SseParser {
    fn new() -> Self {
        Self {
            line: Vec::new(),
            data: String::new(),
            last_id: None,
        }
    }

    fn feed(&mut self, bytes: &[u8], mut on_event: impl FnMut(String, Option<String>)) {
        for &byte in bytes {
            if byte == b'\n' {
                let mut line = std::mem::take(&mut self.line);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                let line = String::from_utf8_lossy(&line).into_owned();
                if line.is_empty() {
                    if !self.data.is_empty() {
                        let mut data = std::mem::take(&mut self.data);
                        if data.ends_with('\n') {
                            data.pop();
                        }
                        on_event(data, self.last_id.clone());
                    }
                } else if let Some(rest) = line.strip_prefix("data:") {
                    let rest = rest.strip_prefix(' ').unwrap_or(rest);
                    self.data.push_str(rest);
                    self.data.push('\n');
                } else if let Some(rest) = line.strip_prefix("id:") {
                    let id = rest.trim();
                    if !id.is_empty() {
                        self.last_id = Some(id.to_owned());
                    }
                }
            } else {
                self.line.push(byte);
            }
        }
    }
}

fn parse_http_response_headers(raw: &[u8]) -> Result<(u16, HashMap<String, String>), String> {
    let text = String::from_utf8_lossy(raw);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("无效的 HTTP 响应状态行: {status_line}"))?;
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            headers.insert(key.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    Ok((status, headers))
}

pub(crate) fn run_sse_blocking(
    shared: Arc<SnowLumaShared>,
    ctx: AdapterRunContext,
) -> Result<(), AdapterError> {
    let base = shared.base_url.trim_end_matches('/');
    let url = format!("{base}/_events");
    let parsed = url::Url::parse(&url)
        .map_err(|e| AdapterError::fatal(format!("SnowLuma SSE 地址无效: {e}")))?;
    let (mut stream, tcp) = connect_http_stream(&url)
        .map_err(|e| AdapterError::retryable(format!("连接 SnowLuma SSE 失败: {e}")))?;
    set_read_timeout(&tcp, Duration::from_secs(15));
    let host_header = match parsed.port() {
        Some(port) => format!("{}:{port}", parsed.host_str().unwrap_or("127.0.0.1")),
        None => parsed.host_str().unwrap_or("127.0.0.1").to_owned(),
    };
    let mut path = parsed.path().to_owned();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }
    let mut request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n",
        shared.access_token
    );
    if let Some(cursor) = shared
        .sse_cursor
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        request.push_str(&format!("Last-Event-ID: {cursor}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|e| AdapterError::retryable(format!("发送 SnowLuma SSE 请求失败: {e}")))?;

    let mut header_buf = Vec::new();
    let mut one = [0u8; 1];
    loop {
        if *ctx.stop.borrow() || ctx.stop.has_changed().is_err() {
            return Ok(());
        }
        match stream.read(&mut one) {
            Ok(0) => {
                return Err(AdapterError::retryable("SnowLuma SSE 连接在响应头前关闭"));
            }
            Ok(_) => {
                header_buf.push(one[0]);
                if header_buf.ends_with(b"\r\n\r\n") {
                    break;
                }
                if header_buf.len() > 64 * 1024 {
                    return Err(AdapterError::fatal("SnowLuma SSE 响应头过大"));
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(err) => {
                return Err(AdapterError::retryable(format!(
                    "读取 SnowLuma SSE 响应头失败: {err}"
                )));
            }
        }
    }
    let (status, headers) =
        parse_http_response_headers(&header_buf).map_err(AdapterError::retryable)?;
    if status == 400 || status == 409 {
        *shared.sse_cursor.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Err(AdapterError::retryable(format!(
            "SnowLuma SSE 重放游标失效（HTTP {status}），将重新订阅"
        )));
    }
    if status == 401 || status == 403 {
        return Err(AdapterError::fatal(format!(
            "SnowLuma SSE 鉴权失败（HTTP {status}），请检查 accessToken"
        )));
    }
    if status != 200 {
        return Err(AdapterError::retryable(format!(
            "SnowLuma SSE 返回异常状态 HTTP {status}"
        )));
    }
    let chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    set_read_timeout(&tcp, Duration::from_millis(200));
    shared.set_status(ChannelState::Online, None);
    tracing::info!(channel = %shared.channel_id, url = %url, "SnowLuma HTTP SSE 已连接");

    let mut decoder = ChunkedDecoder::new();
    let mut parser = SseParser::new();
    let mut last_inbound = now();
    let mut buf = [0u8; 8192];
    loop {
        if *ctx.stop.borrow() || ctx.stop.has_changed().is_err() {
            return Ok(());
        }
        match stream.read(&mut buf) {
            Ok(0) => {
                return Err(AdapterError::retryable("SnowLuma SSE 连接已关闭"));
            }
            Ok(n) => {
                last_inbound = now();
                let mut decoded = Vec::new();
                if chunked {
                    decoder
                        .feed(&buf[..n], &mut decoded)
                        .map_err(AdapterError::retryable)?;
                } else {
                    decoded.extend_from_slice(&buf[..n]);
                }
                if !decoded.is_empty() {
                    parser.feed(&decoded, |data, id| {
                        if let Some(id) = id {
                            *shared.sse_cursor.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
                        }
                        if let Ok(value) = serde_json::from_str::<Value>(&data) {
                            if is_onebot_event(&value) {
                                shared.handle_event_blocking(value);
                            }
                        }
                    });
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                if last_inbound.elapsed() > Duration::from_secs(60) {
                    return Err(AdapterError::retryable("SnowLuma SSE 心跳超时"));
                }
            }
            Err(err) => {
                return Err(AdapterError::retryable(format!(
                    "SnowLuma SSE 读取失败: {err}"
                )));
            }
        }
    }
}

pub(crate) async fn run_http_webhook_loop(
    shared: Arc<SnowLumaShared>,
    mut ctx: AdapterRunContext,
) -> Result<(), AdapterError> {
    shared.set_status(ChannelState::Starting, None);
    let mut failures = 0u32;
    loop {
        if *ctx.stop.borrow() || ctx.stop.has_changed().is_err() {
            return Ok(());
        }
        match shared.call_action("get_status", json!({})).await {
            Ok(_) => {
                failures = 0;
                shared.set_status(ChannelState::Online, None);
            }
            Err(err) if err.message.contains("鉴权失败") => {
                shared.set_status(ChannelState::Error, Some(err.message.clone()));
                return Err(err);
            }
            Err(err) => {
                failures += 1;
                shared.set_status(ChannelState::Reconnecting, Some(err.message.clone()));
                if failures >= 3 {
                    return Err(AdapterError::retryable(err.message));
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(15)) => {}
            changed = ctx.stop.changed() => {
                if changed.is_err() || *ctx.stop.borrow() {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_action_responses() {
        assert_eq!(
            parse_action_response(json!({"status": "ok", "retcode": 0, "data": {"x": 1}})).unwrap(),
            json!({"x": 1})
        );
        let err = parse_action_response(
            json!({"status": "failed", "retcode": 1200, "wording": "bad thing"}),
        )
        .unwrap_err();
        assert!(err.message.contains("bad thing"));
    }

    #[test]
    fn decodes_chunked_sse_frames() {
        let mut decoder = ChunkedDecoder::new();
        let mut out = Vec::new();
        decoder
            .feed(b"f\r\ndata: {\"a\":1}\n\n\r\n0\r\n\r\n", &mut out)
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "data: {\"a\":1}\n\n");
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        parser.feed(
            b"id: ep:1\ndata: {\"post_type\":\"meta_event\"}\n\n",
            |data, id| events.push((data, id)),
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "{\"post_type\":\"meta_event\"}");
        assert_eq!(events[0].1.as_deref(), Some("ep:1"));
    }
}
