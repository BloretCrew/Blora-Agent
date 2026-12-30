// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Desktop connection rules shared by every native shell.

#[cfg(feature = "host")]
mod host;
pub mod install;
pub mod lifecycle;
pub mod release;
pub mod service;
pub mod state_backup;

#[cfg(feature = "host")]
pub use host::run as run_host;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use url::Url;

const PROTOCOL_VERSION: u64 = 1;

#[derive(Debug, Deserialize)]
struct DiscoveryRecord {
    pid: u32,
    endpoint: String,
    protocol_version: u64,
    #[serde(default)]
    instance_id: Option<String>,
}

#[derive(Debug)]
pub struct LocalService {
    pub home: PathBuf,
    pub pid: u32,
    pub endpoint: Url,
    pub instance_id: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DesktopError {
    NotRunning,
    InvalidDiscovery,
    UnsupportedProtocol,
    Busy,
    Unavailable,
    Unauthorized,
    InvalidTicket,
}

impl std::fmt::Display for DesktopError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::NotRunning => "Blora 后台服务尚未运行",
            Self::InvalidDiscovery => "Blora 后台服务记录无效",
            Self::UnsupportedProtocol => "Blora 后台服务版本不兼容",
            Self::Busy => "Blora 后台服务仍有运行中的任务",
            Self::Unavailable => "无法连接 Blora 后台服务",
            Self::Unauthorized => "无法验证本机 Blora 后台服务",
            Self::InvalidTicket => "Blora 返回了无效的桌面登录地址",
        })
    }
}

impl std::error::Error for DesktopError {}

/// A desktop installation connects to the user's existing Blora home. It
/// never creates an independent runtime or a second home directory.
pub fn discover(home: &Path) -> Result<LocalService, DesktopError> {
    let discovery = home.join("daemon.json");
    let metadata = match std::fs::symlink_metadata(&discovery) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DesktopError::NotRunning);
        }
        Err(_) => return Err(DesktopError::InvalidDiscovery),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DesktopError::InvalidDiscovery);
    }
    let bytes = match std::fs::read(&discovery) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DesktopError::NotRunning);
        }
        Err(_) => return Err(DesktopError::InvalidDiscovery),
    };
    let record: DiscoveryRecord =
        serde_json::from_slice(&bytes).map_err(|_| DesktopError::InvalidDiscovery)?;
    if record.protocol_version != PROTOCOL_VERSION {
        return Err(DesktopError::UnsupportedProtocol);
    }
    let endpoint = Url::parse(&format!("http://{}", record.endpoint))
        .map_err(|_| DesktopError::InvalidDiscovery)?;
    if !is_local_origin(&endpoint) || endpoint.port().is_none() {
        return Err(DesktopError::InvalidDiscovery);
    }
    Ok(LocalService {
        home: home.to_path_buf(),
        pid: record.pid,
        endpoint,
        instance_id: record.instance_id,
    })
}

/// Ask the running daemon for a single-use URL. The daemon control token is
/// read only by the trusted shell and is never placed in the URL or document.
pub fn bootstrap_url(service: &LocalService) -> Result<Url, DesktopError> {
    service_ready(service)?;
    let token = control_token(service)?;
    let created = get_json(
        ureq::post(&service.root("/daemon/desktop/ticket")?).set("x-blora-daemon-control", &token),
    )?;
    let ticket = created["ticket"]
        .as_str()
        .filter(|ticket| !ticket.is_empty())
        .ok_or(DesktopError::InvalidTicket)?;
    let mut url = Url::parse(&service.root("/desktop/session")?)
        .map_err(|_| DesktopError::InvalidDiscovery)?;
    url.query_pairs_mut().append_pair("ticket", ticket);
    Ok(url)
}

/// The update helper can only open the gate after observing an idle service.
/// A failed persistence attempt leaves the previous state intact.
pub fn set_maintenance(service: &LocalService, enabled: bool) -> Result<(), DesktopError> {
    let health = get_json(ureq::get(&service.root("/health")?))?;
    if health["protocol_version"].as_u64() != Some(PROTOCOL_VERSION) {
        return Err(DesktopError::UnsupportedProtocol);
    }
    let token = control_token(service)?;
    let request = ureq::post(&service.root("/daemon/maintenance")?)
        .set("x-blora-daemon-control", &token)
        .send_json(serde_json::json!({"enabled": enabled}));
    request.map(|_| ()).map_err(map_maintenance_error)
}

/// Atomically mark an idle daemon as updating. The server checks duty and
/// writes the durable marker under the admission lock, so a task cannot pass
/// between the observation and the marker becoming visible.
pub fn begin_update(service: &LocalService) -> Result<(), DesktopError> {
    let token = control_token(service)?;
    let request = ureq::post(&service.root("/daemon/maintenance")?)
        .set("x-blora-daemon-control", &token)
        .send_json(serde_json::json!({"enabled": true, "require_idle": true}));
    request.map(|_| ()).map_err(map_maintenance_error)
}

fn map_maintenance_error(error: ureq::Error) -> DesktopError {
    match error {
        ureq::Error::Status(401 | 403, _) => DesktopError::Unauthorized,
        ureq::Error::Status(409, _) => DesktopError::Busy,
        _ => DesktopError::Unavailable,
    }
}

/// True only when the daemon has no running work and is already gated against
/// arrival of another run while the updater prepares replacement files.
pub fn maintenance_ready(service: &LocalService) -> Result<bool, DesktopError> {
    let status = daemon_status(service)?;
    Ok(status["active_runs"].as_array().is_none_or(Vec::is_empty)
        && status["active_agents"].as_array().is_none_or(Vec::is_empty)
        && status["interrupted_requests"]
            .as_array()
            .is_none_or(Vec::is_empty))
}

/// Read the daemon snapshot used by desktop notifications, status displays,
/// and maintenance checks. The control token authenticates the request but is
/// never returned to a WebView.
pub fn daemon_status(service: &LocalService) -> Result<serde_json::Value, DesktopError> {
    let token = control_token(service)?;
    let raw = get_json(
        ureq::get(&service.root("/daemon/status")?).set("x-blora-daemon-control", &token),
    )?;
    filter_daemon_status(service, &raw)
}

#[derive(Debug, Default, Deserialize)]
struct RawDaemonStatus {
    #[serde(default)]
    active_runs: Vec<String>,
    #[serde(default)]
    active_agents: Vec<String>,
    #[serde(default)]
    waiting_sessions: Vec<String>,
    #[serde(default)]
    active_sessions: Vec<RawSessionStatus>,
    #[serde(default)]
    interrupted_requests: Vec<RawInterruptedRequest>,
    #[serde(default)]
    maintenance: bool,
}

#[derive(Debug, Deserialize)]
struct RawSessionStatus {
    session_id: String,
    status: String,
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawInterruptedRequest {
    session_id: String,
    request_id: String,
    #[serde(default)]
    run_id: Option<String>,
}

fn filter_daemon_status(
    service: &LocalService,
    raw: &serde_json::Value,
) -> Result<serde_json::Value, DesktopError> {
    let parsed: RawDaemonStatus =
        serde_json::from_value(raw.clone()).map_err(|_| DesktopError::Unavailable)?;
    let active_runs = parsed
        .active_runs
        .into_iter()
        .filter(|id| valid_identifier(id, "ses_"))
        .collect::<Vec<_>>();
    let active_agents = parsed
        .active_agents
        .into_iter()
        .filter(|id| valid_identifier(id, "agt_"))
        .collect::<Vec<_>>();
    let waiting_sessions = parsed
        .waiting_sessions
        .into_iter()
        .filter(|id| valid_identifier(id, "ses_"))
        .collect::<Vec<_>>();
    let active_sessions = parsed
        .active_sessions
        .into_iter()
        .filter_map(|session| {
            if !valid_identifier(&session.session_id, "ses_") || !valid_status(&session.status) {
                return None;
            }
            let run_id = session.run_id.filter(|id| valid_identifier(id, "run_"));
            Some(serde_json::json!({
                "session_id": session.session_id,
                "status": session.status,
                "run_id": run_id,
            }))
        })
        .collect::<Vec<_>>();
    let interrupted_requests = parsed
        .interrupted_requests
        .into_iter()
        .filter_map(|request| {
            if !valid_identifier(&request.session_id, "ses_")
                || !valid_request_id(&request.request_id)
            {
                return None;
            }
            let run_id = request.run_id.filter(|id| valid_identifier(id, "run_"));
            Some(serde_json::json!({
                "session_id": request.session_id,
                "request_id": request.request_id,
                "run_id": run_id,
            }))
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({
        "endpoint": service.endpoint.as_str(),
        "pid": service.pid,
        "instance_id": service.instance_id,
        "maintenance": parsed.maintenance,
        "active_runs": active_runs,
        "active_agents": active_agents,
        "waiting_sessions": waiting_sessions,
        "active_sessions": active_sessions,
        "interrupted_requests": interrupted_requests,
    }))
}

fn valid_identifier(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 128
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    })
}

fn valid_status(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
}

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 250
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Verify the discovered daemon is currently serving the expected protocol and
/// instance without consuming a desktop ticket. This is used by service
/// start/update helpers while they wait for a replacement process.
pub fn service_ready(service: &LocalService) -> Result<(), DesktopError> {
    let health = get_json(ureq::get(&service.root("/health")?))?;
    if health["service"] != "blora-daemon" || health["status"] != "ready" {
        return Err(DesktopError::Unavailable);
    }
    if health["protocol_version"].as_u64() != Some(PROTOCOL_VERSION) {
        return Err(DesktopError::UnsupportedProtocol);
    }
    if health
        .get("instance_id")
        .map(serde_json::Value::as_str)
        .flatten()
        != service.instance_id.as_deref()
    {
        return Err(DesktopError::Unavailable);
    }
    Ok(())
}

const READY_POLL_MIN: Duration = Duration::from_millis(10);
const READY_POLL_MAX: Duration = Duration::from_millis(100);

fn next_ready_poll_delay(current: Duration) -> Duration {
    (current * 2).min(READY_POLL_MAX)
}

/// Poll discovery and health until a daemon accepts the expected protocol. This
/// is shared by the desktop launcher and installer/recovery paths so every
/// caller applies the same readiness deadline and identity check.
pub fn wait_for_ready(
    home: &Path,
    timeout: Duration,
    mut probe: impl FnMut(&LocalService) -> Result<(), DesktopError>,
) -> Result<LocalService, DesktopError> {
    let deadline = Instant::now() + timeout;
    let mut delay = READY_POLL_MIN;
    let mut last_error;
    loop {
        match discover(home) {
            Ok(service) => match probe(&service) {
                Ok(()) => return Ok(service),
                Err(error) => last_error = error,
            },
            Err(error) => last_error = error,
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(last_error);
        }
        std::thread::sleep(delay.min(deadline.saturating_duration_since(now)));
        delay = next_ready_poll_delay(delay);
    }
}

fn control_token(service: &LocalService) -> Result<String, DesktopError> {
    let path = service.home.join("daemon.control");
    let metadata = std::fs::symlink_metadata(&path).map_err(|_| DesktopError::Unauthorized)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DesktopError::Unauthorized);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(DesktopError::Unauthorized);
        }
    }
    let token = std::fs::read_to_string(path).map_err(|_| DesktopError::Unauthorized)?;
    let token = token.trim();
    if token.is_empty() {
        return Err(DesktopError::Unauthorized);
    }
    Ok(token.to_owned())
}

/// Native WebViews must stay on the daemon that issued their session. URL
/// ownership is decided before navigation, including for external redirects.
pub fn navigation_allowed(current_origin: &str, destination: &Url) -> bool {
    matches!(destination.scheme(), "http" | "https")
        && destination.origin().ascii_serialization() == current_origin
}

/// The bundled bootstrap document is the only local document allowed before a
/// daemon origin has been selected. Once a session exists, the WebView must
/// stay on that daemon origin.
pub fn navigation_allowed_with_origin(current_origin: Option<&str>, destination: &Url) -> bool {
    match current_origin {
        Some(origin) => navigation_allowed(origin, destination),
        None => is_bundled_app_url(destination),
    }
}

pub fn is_bundled_app_url(url: &Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        _ => false,
    }
}

pub fn is_local_origin(url: &Url) -> bool {
    url.scheme() == "http"
        && url.port().is_some()
        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

impl LocalService {
    fn root(&self, path: &str) -> Result<String, DesktopError> {
        self.endpoint
            .join(path)
            .map(String::from)
            .map_err(|_| DesktopError::InvalidDiscovery)
    }
}

fn get_json(request: ureq::Request) -> Result<serde_json::Value, DesktopError> {
    request
        .timeout(Duration::from_secs(2))
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(401 | 403, _) => DesktopError::Unauthorized,
            _ => DesktopError::Unavailable,
        })?
        .into_json()
        .map_err(|_| DesktopError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_stays_on_the_daemon_origin() {
        let origin = "http://127.0.0.1:8787";
        assert!(navigation_allowed(
            origin,
            &Url::parse("http://127.0.0.1:8787/#/settings").unwrap()
        ));
        assert!(!navigation_allowed(
            origin,
            &Url::parse("https://example.com/").unwrap()
        ));
        assert!(!navigation_allowed(
            origin,
            &Url::parse("http://127.0.0.1:8788/").unwrap()
        ));
    }

    #[test]
    fn discovery_rejects_network_addresses_and_missing_ports() {
        for endpoint in ["192.0.2.1:8787", "127.0.0.1", "localhost:80/path"] {
            let url = Url::parse(&format!("http://{endpoint}")).unwrap();
            assert!(!is_local_origin(&url), "{endpoint}");
        }
        assert!(is_local_origin(
            &Url::parse("http://127.0.0.1:8787").unwrap()
        ));
    }

    #[test]
    fn bootstrap_document_is_allowed_only_before_a_daemon_origin_is_selected() {
        let launch = Url::parse("tauri://localhost/index.html").unwrap();
        let remote = Url::parse("https://example.com/").unwrap();
        assert!(navigation_allowed_with_origin(None, &launch));
        assert!(!navigation_allowed_with_origin(None, &remote));
        assert!(!navigation_allowed_with_origin(
            Some("http://127.0.0.1:8787"),
            &launch
        ));
    }

    #[test]
    fn ready_polling_ramps_from_fast_start_to_steady_interval() {
        let mut delay = READY_POLL_MIN;
        let mut delays = Vec::new();
        for _ in 0..8 {
            delays.push(delay);
            delay = next_ready_poll_delay(delay);
        }
        assert_eq!(
            delays,
            vec![
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(40),
                Duration::from_millis(80),
                Duration::from_millis(100),
                Duration::from_millis(100),
                Duration::from_millis(100),
                Duration::from_millis(100),
            ]
        );
    }
}
