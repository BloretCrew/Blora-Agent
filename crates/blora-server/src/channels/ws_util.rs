// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Blocking WebSocket client helper (rustls + tungstenite) shared by WS adapters.

use rustls::pki_types::ServerName;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare == "localhost"
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

pub(crate) enum WsStream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl WsStream {
    pub(crate) fn set_read_timeout(&self, timeout: Duration) {
        let _ = match self {
            Self::Plain(s) => s.set_read_timeout(Some(timeout)),
            Self::Tls(s) => s.sock.set_read_timeout(Some(timeout)),
        };
    }
}

impl Read for WsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for WsStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

fn connect_tcp(ws_url: &str, allow_plain_ws: bool) -> Result<WsStream, String> {
    let parsed = url::Url::parse(ws_url).map_err(|e| format!("URL 无效: {e}"))?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL 缺少主机名".to_owned())?
        .to_owned();
    let is_tls = match scheme {
        "wss" | "https" => true,
        "ws" | "http" if allow_plain_ws || is_loopback_host(&host) => false,
        "ws" | "http" => return Err("非回环地址必须使用加密连接（wss:// / https://）".to_owned()),
        _ => return Err(format!("不支持的 URL scheme: {scheme}")),
    };
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "URL 缺少端口".to_owned())?;
    let bare_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host)
        .to_owned();
    let addrs: Vec<_> = (bare_host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("解析主机失败 ({bare_host}:{port}): {e}"))?
        .collect();
    let mut last_err = None;
    let mut connected = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(15)) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }
    let tcp = connected.ok_or_else(|| {
        format!(
            "连接 {bare_host}:{port} 失败: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown".to_owned())
        )
    })?;
    tcp.set_read_timeout(Some(Duration::from_secs(15)))
        .map_err(|e| format!("设置超时失败: {e}"))?;
    tcp.set_write_timeout(Some(Duration::from_secs(15)))
        .map_err(|e| format!("设置超时失败: {e}"))?;

    if !is_tls {
        return Ok(WsStream::Plain(tcp));
    }

    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    let server_name = ServerName::try_from(bare_host.clone())
        .map_err(|e| format!("无效 TLS 主机名 ({bare_host}): {e}"))?;
    let tls_conn = rustls::ClientConnection::new(Arc::new(config), server_name)
        .map_err(|e| format!("初始化 TLS 失败: {e}"))?;
    Ok(WsStream::Tls(Box::new(rustls::StreamOwned::new(
        tls_conn, tcp,
    ))))
}

/// Connect a raw HTTP(S) stream for SSE/long-lived streaming requests.
pub(crate) fn connect_http_stream(url: &str) -> Result<WsStream, String> {
    connect_tcp(url, true)
}

pub(crate) fn connect_ws(
    ws_url: &str,
    extra_headers: &[(&str, &str)],
    max_bytes: usize,
) -> Result<WebSocket<WsStream>, String> {
    connect_ws_with_options(ws_url, extra_headers, max_bytes, false)
}

pub(crate) fn connect_ws_with_options(
    ws_url: &str,
    extra_headers: &[(&str, &str)],
    max_bytes: usize,
    allow_plain_ws: bool,
) -> Result<WebSocket<WsStream>, String> {
    let stream = connect_tcp(ws_url, allow_plain_ws)?;
    let mut request = ws_url
        .into_client_request()
        .map_err(|e| format!("构建握手请求失败: {e}"))?;
    for (key, value) in extra_headers {
        if let (Ok(name), Ok(val)) = (
            tungstenite::http::HeaderName::from_bytes(key.as_bytes()),
            tungstenite::http::HeaderValue::from_str(value),
        ) {
            request.headers_mut().insert(name, val);
        }
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(max_bytes))
        .max_frame_size(Some(max_bytes));
    let (ws, _resp) = tungstenite::client::client_with_config(request, stream, Some(config))
        .map_err(|err| format!("WebSocket 握手失败: {err}"))?;
    Ok(ws)
}

/// Set the read timeout on the underlying socket actually owned by `ws`.
pub(crate) fn set_ws_read_timeout(ws: &WebSocket<WsStream>, timeout: Duration) {
    ws.get_ref().set_read_timeout(timeout);
}

pub(crate) fn send_text<S: Read + Write>(ws: &mut WebSocket<S>, text: &str) -> Result<(), String> {
    ws.send(Message::Text(text.to_owned().into()))
        .map_err(|e| format!("WebSocket 发送失败: {e}"))
}

pub(crate) fn send_binary<S: Read + Write>(
    ws: &mut WebSocket<S>,
    bytes: Vec<u8>,
) -> Result<(), String> {
    ws.send(Message::Binary(bytes.into()))
        .map_err(|e| format!("WebSocket 发送失败: {e}"))
}

pub(crate) enum ReadOutcome {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Closed(String),
    Timeout,
}

pub(crate) fn read_message(ws: &mut WebSocket<WsStream>) -> ReadOutcome {
    match ws.read() {
        Ok(Message::Text(text)) => ReadOutcome::Text(text.to_string()),
        Ok(Message::Binary(bytes)) => ReadOutcome::Binary(bytes.to_vec()),
        Ok(Message::Ping(bytes)) => ReadOutcome::Ping(bytes.to_vec()),
        Ok(Message::Pong(_)) => ReadOutcome::Pong,
        Ok(Message::Close(frame)) => ReadOutcome::Closed(format!("{frame:?}")),
        Ok(_) => ReadOutcome::Pong,
        Err(tungstenite::Error::Io(err))
            if err.kind() == std::io::ErrorKind::WouldBlock
                || err.kind() == std::io::ErrorKind::TimedOut =>
        {
            ReadOutcome::Timeout
        }
        Err(err) => ReadOutcome::Closed(format!("{err}")),
    }
}

/// Synchronous sleep in small slices that checks a stop flag.
pub(crate) fn sleep_interruptible<F: Fn() -> bool>(duration: Duration, stopped: &F) {
    let start = std::time::Instant::now();
    while start.elapsed() < duration {
        if stopped() {
            return;
        }
        let remaining = duration.saturating_sub(start.elapsed());
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
}

pub(crate) fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub(crate) fn http_agent(timeout_secs: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10.min(timeout_secs)))
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(0)
        .build()
}

pub(crate) fn is_safe_base_url(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    if url.scheme() == "https" {
        return true;
    }
    if url.scheme() == "http" {
        return url.host_str().is_some_and(is_loopback_host);
    }
    false
}
