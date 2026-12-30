// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Per-browser loopback HTTP proxy that enforces the session network policy
//! for top-level requests and subresources, including localhost requests.

use crate::policy::{is_metadata_host, private_host, validate_url_with_policy};
use crate::state::SessionShared;
use blora_types::{BloraError, Result};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

pub struct BrowserProxy {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl BrowserProxy {
    pub fn start(shared: Arc<Mutex<SessionShared>>) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|error| BloraError::Exec(format!("browser proxy bind: {error}")))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| BloraError::Exec(format!("browser proxy nonblocking: {error}")))?;
        let addr = listener
            .local_addr()
            .map_err(|error| BloraError::Exec(format!("browser proxy address: {error}")))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handle = std::thread::Builder::new()
            .name("blora-browser-proxy".to_owned())
            .spawn(move || accept_loop(listener, stop_thread, shared))
            .map_err(|error| BloraError::Exec(format!("browser proxy thread: {error}")))?;
        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the nonblocking accept loop immediately.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BrowserProxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(listener: TcpListener, stop: Arc<AtomicBool>, shared: Arc<Mutex<SessionShared>>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let shared = shared.clone();
                let _ = std::thread::Builder::new()
                    .name("blora-browser-proxy-conn".to_owned())
                    .spawn(move || {
                        let _ = handle_client(stream, shared);
                    });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
}

fn handle_client(mut client: TcpStream, shared: Arc<Mutex<SessionShared>>) -> std::io::Result<()> {
    let _ = client.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = client.set_write_timeout(Some(Duration::from_secs(30)));
    let mut buffer = Vec::with_capacity(4096);
    let header_end = read_header(&mut client, &mut buffer)?;
    let Some(header_end) = header_end else {
        return Ok(());
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();
    if method.is_empty() || target.is_empty() {
        let _ = write_simple(&mut client, 400, "Bad Request", "invalid proxy request");
        return Ok(());
    }
    let headers: Vec<String> = lines
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = split_host_port(&target, 443) else {
            let _ = write_simple(&mut client, 400, "Bad Request", "invalid CONNECT target");
            return Ok(());
        };
        let ips = match resolve_allowed(&host, port, "https", &shared) {
            Ok(ips) => ips,
            Err(message) => {
                let _ = write_simple(&mut client, 403, "Forbidden", &message);
                return Ok(());
            }
        };
        let upstream = match connect_any(&ips, port) {
            Ok(stream) => stream,
            Err(error) => {
                let _ = write_simple(&mut client, 502, "Bad Gateway", &error.to_string());
                return Ok(());
            }
        };
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        client.flush()?;
        tunnel(client, upstream);
        return Ok(());
    }

    let url = match parse_proxy_target(&target, &headers, &method) {
        Some(url) => url,
        None => {
            let _ = write_simple(&mut client, 400, "Bad Request", "invalid proxy URL");
            return Ok(());
        }
    };
    let host = url.host_str().unwrap_or_default().to_string();
    let port = url.port_or_known_default().unwrap_or(80);
    let scheme = url.scheme().to_string();
    let ips = match resolve_allowed(&host, port, &scheme, &shared) {
        Ok(ips) => ips,
        Err(message) => {
            let _ = write_simple(&mut client, 403, "Forbidden", &message);
            return Ok(());
        }
    };

    let body = read_body(&mut client, &buffer, &headers)?;
    let mut upstream = match connect_any(&ips, port) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = write_simple(&mut client, 502, "Bad Gateway", &error.to_string());
            return Ok(());
        }
    };
    let _ = upstream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = upstream.set_write_timeout(Some(Duration::from_secs(60)));

    let mut path = url.path().to_owned();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    let mut forwarded = format!("{method} {path} {version}\r\n");
    let mut has_host = false;
    for header in &headers {
        let lower = header.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:")
            || lower.starts_with("connection:")
            || lower.starts_with("keep-alive:")
        {
            continue;
        }
        if lower.starts_with("host:") {
            has_host = true;
        }
        forwarded.push_str(header);
        forwarded.push_str("\r\n");
    }
    if !has_host {
        let host_header = if url.port().is_some() {
            format!("{}:{}", host, port)
        } else {
            host.clone()
        };
        forwarded.push_str(&format!("Host: {host_header}\r\n"));
    }
    forwarded.push_str("Connection: close\r\n\r\n");
    upstream.write_all(forwarded.as_bytes())?;
    if !body.is_empty() {
        upstream.write_all(&body)?;
    }
    upstream.flush()?;
    let mut response = Vec::new();
    let _ = upstream.read_to_end(&mut response);
    client.write_all(&response)?;
    client.flush()?;
    Ok(())
}

fn parse_proxy_target(target: &str, headers: &[String], method: &str) -> Option<url::Url> {
    if let Ok(url) = url::Url::parse(target) {
        if matches!(url.scheme(), "http" | "https") {
            return Some(url);
        }
    }
    let host = headers.iter().find_map(|header| {
        let lower = header.to_ascii_lowercase();
        lower
            .starts_with("host:")
            .then(|| header[5..].trim().to_owned())
    })?;
    let scheme = if method.eq_ignore_ascii_case("CONNECT") {
        "https"
    } else {
        "http"
    };
    let path = if target.starts_with('/') { target } else { "/" };
    url::Url::parse(&format!("{scheme}://{host}{path}")).ok()
}

fn resolve_allowed(
    host: &str,
    port: u16,
    scheme: &str,
    shared: &Arc<Mutex<SessionShared>>,
) -> std::result::Result<Vec<IpAddr>, String> {
    let bare_host = host.trim_matches(['[', ']']);
    if is_metadata_host(bare_host) {
        return Err(format!("browser proxy refuses metadata host: {bare_host}"));
    }
    let allowed_private = shared
        .lock()
        .map(|shared| shared.allowed_private_origins.clone())
        .unwrap_or_default();
    let origin_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let candidate = format!("{scheme}://{origin_host}:{port}/");
    validate_url_with_policy(&candidate, false, &allowed_private)
        .map_err(|error| error.to_string())?;
    let allow_private = std::env::var("BLORA_BROWSER_ALLOW_PRIVATE").is_ok()
        || allowed_private.iter().any(|origin| {
            origin == &format!("{scheme}://{}:{}", host.trim_matches(['[', ']']), port)
        });
    let addrs: Vec<SocketAddr> = (bare_host, port)
        .to_socket_addrs()
        .map_err(|error| format!("resolve {bare_host}: {error}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("browser proxy could not resolve {bare_host}"));
    }
    let mut ips = Vec::new();
    for addr in addrs {
        let ip = addr.ip();
        if blocked_ip(ip, allow_private) {
            return Err(format!(
                "browser proxy refuses {} address: {ip}",
                if private_host(bare_host) {
                    "private"
                } else {
                    "restricted"
                }
            ));
        }
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    Ok(ips)
}

fn blocked_ip(ip: IpAddr, allow_private: bool) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let metadata = ip == std::net::Ipv4Addr::new(169, 254, 169, 254);
            if metadata || ip.is_link_local() || ip.is_unspecified() {
                return true;
            }
            if !allow_private && (ip.is_loopback() || ip.is_private()) {
                return true;
            }
            false
        }
        IpAddr::V6(ip) => {
            if ip.is_loopback() && allow_private {
                return false;
            }
            if ip.is_unspecified()
                || ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
            {
                return !allow_private;
            }
            false
        }
    }
}

fn connect_any(ips: &[IpAddr], port: u16) -> std::io::Result<TcpStream> {
    let mut last = None;
    for ip in ips {
        match TcpStream::connect_timeout(&SocketAddr::new(*ip, port), Duration::from_secs(10)) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no address")))
}

fn read_header(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> std::io::Result<Option<usize>> {
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(position) = find_header_end(buffer) {
            return Ok(Some(position));
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(std::io::Error::other("proxy header too large"));
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

fn read_body(
    stream: &mut TcpStream,
    buffer: &[u8],
    headers: &[String],
) -> std::io::Result<Vec<u8>> {
    let content_length = headers
        .iter()
        .find_map(|header| {
            let lower = header.to_ascii_lowercase();
            lower
                .starts_with("content-length:")
                .then(|| header[15..].trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0)
        .min(MAX_BODY_BYTES);
    let header_end = find_header_end(buffer).unwrap_or(buffer.len());
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let mut chunk = [0u8; 8192];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Ok(body)
}

fn tunnel(mut client: TcpStream, upstream: TcpStream) {
    let _ = client.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = upstream.set_read_timeout(Some(Duration::from_secs(120)));
    let client_reader = match client.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };
    let upstream_reader = match upstream.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };
    let upload = std::thread::spawn(move || {
        let mut reader = client_reader;
        let mut writer = upstream;
        let _ = std::io::copy(&mut reader, &mut writer);
        let _ = writer.shutdown(std::net::Shutdown::Write);
    });
    let mut reader = upstream_reader;
    let _ = std::io::copy(&mut reader, &mut client);
    let _ = client.shutdown(std::net::Shutdown::Both);
    let _ = upload.join();
}

fn split_host_port(target: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = target.strip_prefix('[') {
        let (host, remainder) = rest.split_once(']')?;
        let port = remainder
            .strip_prefix(':')
            .and_then(|port| port.parse().ok())
            .unwrap_or(default_port);
        return Some((format!("[{host}]"), port));
    }
    if let Some((host, port)) = target.rsplit_once(':') {
        if let Ok(port) = port.parse::<u16>() {
            return Some((host.to_owned(), port));
        }
    }
    Some((target.to_owned(), default_port))
}

fn write_simple(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_host_port_handles_ipv6() {
        assert_eq!(
            split_host_port("[::1]:8443", 443),
            Some(("[::1]".to_owned(), 8443))
        );
        assert_eq!(
            split_host_port("example.com", 443),
            Some(("example.com".to_owned(), 443))
        );
    }

    #[test]
    fn proxy_blocks_metadata_and_private_targets() {
        let shared = Arc::new(Mutex::new(SessionShared::new(
            "proxy-test",
            std::path::PathBuf::from("."),
        )));
        let mut proxy = BrowserProxy::start(shared).expect("proxy");
        for target in [
            "http://169.254.169.254/latest/meta-data",
            "http://127.0.0.1:9/private",
        ] {
            let mut stream = TcpStream::connect(proxy.addr()).expect("connect proxy");
            let request =
                format!("GET {target} HTTP/1.1\r\nHost: example\r\nConnection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).expect("write");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read");
            assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        }
        proxy.shutdown();
    }

    #[test]
    fn blocked_ip_rejects_metadata_and_private_unless_allowed() {
        assert!(blocked_ip(
            IpAddr::V4(std::net::Ipv4Addr::new(169, 254, 169, 254)),
            true
        ));
        assert!(blocked_ip(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), false));
        assert!(!blocked_ip(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), true));
        assert!(!blocked_ip(
            IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 215, 14)),
            false
        ));
    }
}
