// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Daemon network exposure and access-token settings endpoints.

use super::*;
use crate::auth_policy::{constant_time_eq, cookie_value, daemon_control_authorized};
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use blora_types::daemon_network::{
    DaemonListenScope, DaemonNetworkConfig, daemon_access_token_preview,
    ensure_daemon_access_token, generate_daemon_access_token, load_daemon_network_config,
    network_config_exists, read_daemon_access_token, save_daemon_network_config,
    write_daemon_access_token,
};

pub(crate) const LAN_SESSION_COOKIE: &str = "blora_lan_session";
const LAN_SESSION_LIFETIME_SECS: u64 = 12 * 60 * 60;
const PAIRING_LIFETIME: Duration = Duration::from_secs(5 * 60);
pub(crate) const MAX_AUTH_FAILURES: u32 = 20;
pub(crate) const AUTH_FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// 32 unambiguous symbols divide 256 evenly, avoiding modulo bias.
const PAIRING_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub(crate) struct PairingEntry {
    pub code: String,
    pub expires_at: std::time::Instant,
}

pub(crate) struct LanSessionEntry {
    pub expires_at: std::time::Instant,
    pub peer: Option<std::net::IpAddr>,
}

/// Runtime state for daemon network exposure and bearer authentication.
#[derive(Default)]
pub(crate) struct DaemonNetworkRuntime {
    pub home: Option<PathBuf>,
    pub bind: Option<SocketAddr>,
    pub config: DaemonNetworkConfig,
    pub access_token: Option<String>,
    pub failed_auth: HashMap<std::net::IpAddr, (u32, std::time::Instant)>,
    pub pairing: Option<PairingEntry>,
    pub lan_sessions: HashMap<String, LanSessionEntry>,
}

impl DaemonNetworkRuntime {
    pub(crate) fn bearer_authorized(&self, control_token: Option<&str>, supplied: &str) -> bool {
        let control_ok = control_token.is_some_and(|expected| constant_time_eq(expected, supplied));
        let access_ok = self.config.auth_required
            && self
                .access_token
                .as_deref()
                .is_some_and(|expected| constant_time_eq(expected, supplied));
        control_ok || access_ok
    }

    pub fn prune_expired(&mut self) {
        let now = std::time::Instant::now();
        if self
            .pairing
            .as_ref()
            .is_some_and(|entry| entry.expires_at <= now)
        {
            self.pairing = None;
        }
        self.lan_sessions
            .retain(|_, session| session.expires_at > now);
        self.failed_auth
            .retain(|_, (_, first)| now.duration_since(*first) < AUTH_FAILURE_WINDOW);
    }

    pub(crate) fn session_authorized(&self, session: &str) -> bool {
        !session.is_empty()
            && self
                .lan_sessions
                .get(session)
                .is_some_and(|entry| entry.expires_at > std::time::Instant::now())
    }

    pub fn rate_limited(&self, peer: std::net::IpAddr) -> bool {
        self.config.rate_limit
            && self.failed_auth.get(&peer).is_some_and(|(count, first)| {
                first.elapsed() < AUTH_FAILURE_WINDOW && *count > MAX_AUTH_FAILURES
            })
    }

    pub fn record_failure(&mut self, peer: std::net::IpAddr) -> bool {
        let now = std::time::Instant::now();
        self.failed_auth
            .retain(|_, (_, first)| now.duration_since(*first) < AUTH_FAILURE_WINDOW);
        let entry = self.failed_auth.entry(peer).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.0 > MAX_AUTH_FAILURES
    }
}

pub(crate) fn record_auth_failure(state: &AppState, peer: std::net::IpAddr) -> bool {
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !runtime.config.rate_limit {
        return false;
    }
    runtime.record_failure(peer)
}

pub(crate) fn lan_session_authorized(state: &AppState, headers: &HttpHeaderMap) -> bool {
    let Some(session) = cookie_value(headers, LAN_SESSION_COOKIE) else {
        return false;
    };
    let runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.session_authorized(&session)
}

fn generate_pairing_code() -> String {
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    let bytes: Vec<u8> = a
        .as_bytes()
        .iter()
        .chain(b.as_bytes().iter())
        .copied()
        .collect();
    let raw: String = bytes[..12]
        .iter()
        .map(|byte| PAIRING_ALPHABET[usize::from(*byte) % PAIRING_ALPHABET.len()] as char)
        .collect();
    format!("{}-{}-{}", &raw[..4], &raw[4..8], &raw[8..12])
}

fn normalize_pairing(input: &str) -> String {
    input
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_uppercase())
        .collect()
}

#[derive(Deserialize)]
pub(super) struct NetworkUpdateBody {
    version: u64,
    listen_scope: Option<DaemonListenScope>,
    port: Option<u16>,
    auth_required: Option<bool>,
    rate_limit: Option<bool>,
    #[serde(default)]
    rotate_token: bool,
}

fn same_bind(active: SocketAddr, config: &DaemonNetworkConfig) -> bool {
    match config.listen_scope {
        DaemonListenScope::Loopback => {
            active.ip().is_loopback() && (config.port == 0 || active.port() == config.port)
        }
        DaemonListenScope::Lan => active.ip().is_unspecified() && active.port() == config.port,
    }
}

pub(crate) fn runtime_config_for_start(
    home: Option<&FsPath>,
    bind: SocketAddr,
) -> Result<(DaemonNetworkConfig, Option<String>), String> {
    let Some(home) = home else {
        return Ok((DaemonNetworkConfig::default(), None));
    };
    let exists = network_config_exists(home).map_err(|error| error.to_string())?;
    let config = if exists {
        load_daemon_network_config(home).map_err(|error| error.to_string())?
    } else {
        // No saved settings yet: report the ephemeral loopback mode actually
        // in effect instead of implying a fixed port.
        let mut config = DaemonNetworkConfig::default();
        if bind.ip().is_loopback() {
            config.port = 0;
        }
        config
    };
    let token = read_daemon_access_token(home).map_err(|error| error.to_string())?;
    Ok((config, token))
}

fn network_view(runtime: &DaemonNetworkRuntime) -> Value {
    let config = &runtime.config;
    let restart_required = runtime
        .bind
        .is_some_and(|active| !same_bind(active, config));
    let token = runtime.access_token.as_deref();
    let now = std::time::Instant::now();
    let pairing = runtime
        .pairing
        .as_ref()
        .filter(|entry| entry.expires_at > now)
        .map(|entry| {
            json!({
                "code": entry.code,
                "expires_in": entry.expires_at.saturating_duration_since(now).as_secs(),
            })
        });
    let sessions: Vec<Value> = runtime
        .lan_sessions
        .values()
        .filter(|session| session.expires_at > now)
        .take(32)
        .map(|session| {
            json!({
                "peer": session.peer.map(|peer| peer.to_string()),
                "expires_in": session.expires_at.saturating_duration_since(now).as_secs(),
            })
        })
        .collect();
    let mut failing_ip_count = 0usize;
    let mut recent_failures = 0u32;
    let mut blocked_ips = Vec::new();
    for (ip, (count, first)) in &runtime.failed_auth {
        if now.duration_since(*first) >= AUTH_FAILURE_WINDOW {
            continue;
        }
        failing_ip_count += 1;
        recent_failures = recent_failures.saturating_add(*count);
        if *count > MAX_AUTH_FAILURES {
            blocked_ips.push(ip.to_string());
        }
    }
    json!({
        "version": config.version,
        "listen_scope": config.listen_scope.as_str(),
        "port": config.port,
        "auth_required": config.auth_required,
        "rate_limit": config.rate_limit,
        "token": token,
        "token_preview": token.map(daemon_access_token_preview),
        "active_bind": runtime.bind.map(|bind| bind.to_string()),
        "restart_required": restart_required,
        "lan_urls": config.lan_urls(),
        "login_path": "/lan-login",
        "pairing": pairing,
        "lan_session_count": sessions.len(),
        "lan_sessions": sessions,
        "failing_ip_count": failing_ip_count,
        "recent_failures": recent_failures,
        "blocked_ips": blocked_ips,
    })
}

pub(super) async fn read(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.prune_expired();
    Ok(Json(network_view(&runtime)))
}

pub(super) async fn update(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<NetworkUpdateBody>,
) -> Result<Json<Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if body.version != runtime.config.version {
        return Err(ApiError::conflict(
            "network settings changed; reload before saving",
        ));
    }
    let mut config = runtime.config.clone();
    if let Some(scope) = body.listen_scope {
        config.listen_scope = scope;
    }
    if let Some(port) = body.port {
        config.port = port;
    }
    if let Some(auth_required) = body.auth_required {
        config.auth_required = auth_required;
    }
    if let Some(rate_limit) = body.rate_limit {
        config.rate_limit = rate_limit;
    }
    config
        .validate()
        .map_err(|error| ApiError(format!("invalid network settings: {error}")))?;
    config.version = runtime.config.version.saturating_add(1);
    let needs_token = config.auth_required || config.listen_scope.is_lan();
    let mut access_token = runtime.access_token.clone();
    if body.rotate_token {
        let token = generate_daemon_access_token();
        if let Some(home) = runtime.home.as_ref() {
            write_daemon_access_token(home, &token).map_err(|error| {
                ApiError::internal(&format!("cannot persist access token: {error}"))
            })?;
        }
        access_token = Some(token);
    } else if needs_token && access_token.is_none() {
        let token = runtime
            .home
            .as_ref()
            .map(|home| ensure_daemon_access_token(home))
            .transpose()
            .map_err(|error| ApiError::internal(&format!("cannot persist access token: {error}")))?
            .unwrap_or_else(generate_daemon_access_token);
        access_token = Some(token);
    }
    if let Some(home) = runtime.home.as_ref() {
        save_daemon_network_config(home, &config).map_err(|error| {
            ApiError::internal(&format!("cannot persist network settings: {error}"))
        })?;
    }
    let revoke_sessions = body.rotate_token || config.auth_required != runtime.config.auth_required;
    runtime.config = config;
    runtime.access_token = access_token;
    runtime.failed_auth.clear();
    if revoke_sessions {
        runtime.lan_sessions.clear();
        runtime.pairing = None;
    }
    runtime.prune_expired();
    Ok(Json(network_view(&runtime)))
}

fn require_local_control(state: &AppState, headers: &HttpHeaderMap) -> Result<(), ApiError> {
    if !daemon_control_authorized(state, headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

pub(super) async fn create_pairing(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_control(&state, &headers)?;
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !runtime.config.auth_required {
        return Err(ApiError("请先开启访问鉴权后再生成登录配对码".to_owned()));
    }
    runtime.prune_expired();
    runtime.pairing = Some(PairingEntry {
        code: generate_pairing_code(),
        expires_at: std::time::Instant::now() + PAIRING_LIFETIME,
    });
    Ok(Json(network_view(&runtime)))
}

pub(super) async fn revoke_sessions(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_control(&state, &headers)?;
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.lan_sessions.clear();
    runtime.pairing = None;
    Ok(Json(network_view(&runtime)))
}

pub(super) async fn clear_failures(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_control(&state, &headers)?;
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.failed_auth.clear();
    runtime.prune_expired();
    Ok(Json(network_view(&runtime)))
}

fn login_html(error: Option<&str>, retry_after: Option<u64>) -> String {
    let banner = match error {
        Some("invalid") => {
            "<div class=\"err\">配对码无效、已过期或已被使用，请核对后重试。</div>".to_owned()
        }
        Some("auth") => {
            "<div class=\"err\">该 daemon 当前未开启访问令牌鉴权，局域网登录不可用。</div>"
                .to_owned()
        }
        Some("rate") => format!(
            "<div class=\"err\">失败次数过多，请稍后重试{}。</div>",
            retry_after
                .map(|secs| format!("（约 {secs} 秒后）"))
                .unwrap_or_default()
        ),
        _ => String::new(),
    };
    format!(
        r##"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Blora Agent · 局域网访问登录</title>
<style>
:root {{ color-scheme: dark; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", sans-serif; }}
body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; background: #111318; color: #e8ecf3; }}
main {{ width: min(420px, calc(100vw - 32px)); padding: 28px; border-radius: 18px; background: rgba(31,36,48,.88); border: 1px solid rgba(255,255,255,.08); box-shadow: 0 20px 60px rgba(0,0,0,.45); }}
h1 {{ margin: 0 0 8px; font-size: 20px; }} p {{ color: #a7b0c2; font-size: 13px; line-height: 1.6; }}
label {{ display: block; font-size: 13px; margin: 18px 0 8px; color: #c7d0df; }}
input {{ width: 100%; box-sizing: border-box; padding: 12px 14px; font-size: 16px; border-radius: 10px; border: 1px solid rgba(255,255,255,.16); background: #141820; color: #fff; }}
button {{ margin-top: 16px; width: 100%; padding: 12px; border: 0; border-radius: 10px; font-size: 15px; font-weight: 600; background: #7c9cff; color: #0d1220; cursor: pointer; }}
.err {{ margin-top: 14px; padding: 10px 12px; border-radius: 8px; background: rgba(255,99,112,.14); color: #ff9aa5; font-size: 13px; }}
.small {{ margin-top: 14px; font-size: 12px; color: #8892a6; }}
</style></head><body><main>
<h1>Blora Agent 局域网登录</h1>
<p>本机正在以令牌鉴权模式提供局域网服务。请在下方输入本机 TUI「设置 → 网络」生成的一次性登录配对码，或访问令牌（bld_…）。</p>
{banner}
<form method="post" action="/api/lan-login" autocomplete="off">
<label for="code">登录配对码或访问令牌</label>
<input id="code" name="code" type="password" required autofocus maxlength="256" autocapitalize="characters" spellcheck="false">
<button type="submit">登录并进入 Blora</button>
</form>
<div class="small">会话使用 HttpOnly Cookie 保存，12 小时后过期。本机用户可随时在「设置 → 网络」撤销全部局域网会话。</div>
</main></body></html>"##
    )
}

fn html_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'"),
        ],
        Html(html),
    )
        .into_response()
}

pub(super) async fn login_page(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !state.daemon_mode {
        return StatusCode::NOT_FOUND.into_response();
    }
    if lan_session_authorized(&state, &headers) || crate::desktop_auth::authorized(&state, &headers)
    {
        return Redirect::temporary("/").into_response();
    }
    let error = query.get("error").map(String::as_str);
    html_response(StatusCode::OK, login_html(error, None))
}

fn extract_login_code(content_type: &str, bytes: &[u8]) -> String {
    if content_type.starts_with("application/json") {
        serde_json::from_slice::<Value>(bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("code")
                    .or_else(|| value.get("token"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    } else {
        url::form_urlencoded::parse(bytes)
            .find_map(|(key, value)| (key == "code" || key == "token").then(|| value.into_owned()))
            .unwrap_or_default()
    }
}

pub(super) async fn login(
    State(state): State<AppState>,
    request: axum::http::Request<axum::body::Body>,
) -> Response {
    if !state.daemon_mode {
        return StatusCode::NOT_FOUND.into_response();
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = match axum::body::to_bytes(request.into_body(), 16 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return html_response(StatusCode::BAD_REQUEST, login_html(Some("invalid"), None)),
    };
    let candidate = extract_login_code(&content_type, &body);
    let candidate = candidate.trim();

    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.prune_expired();
    if let Some(peer_ip) = peer
        && runtime.rate_limited(peer_ip)
    {
        return html_response(
            StatusCode::TOO_MANY_REQUESTS,
            login_html(Some("rate"), Some(60)),
        );
    }
    if !runtime.config.auth_required {
        return html_response(StatusCode::FORBIDDEN, login_html(Some("auth"), None));
    }
    let token_ok = runtime
        .access_token
        .as_deref()
        .is_some_and(|expected| !candidate.is_empty() && constant_time_eq(expected, candidate));
    let pairing_ok = !token_ok
        && !candidate.is_empty()
        && runtime.pairing.as_ref().is_some_and(|entry| {
            constant_time_eq(
                &normalize_pairing(&entry.code),
                &normalize_pairing(candidate),
            )
        });
    if token_ok || pairing_ok {
        if pairing_ok {
            runtime.pairing = None;
        }
        let session = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        runtime.lan_sessions.insert(
            session.clone(),
            LanSessionEntry {
                expires_at: std::time::Instant::now()
                    + Duration::from_secs(LAN_SESSION_LIFETIME_SECS),
                peer,
            },
        );
        if let Some(peer_ip) = peer {
            runtime.failed_auth.remove(&peer_ip);
        }
        let cookie = format!(
            "{LAN_SESSION_COOKIE}={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={LAN_SESSION_LIFETIME_SECS}"
        );
        let mut response = Redirect::to("/").into_response();
        *response.status_mut() = StatusCode::SEE_OTHER;
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("session id is hex"),
        );
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    let limited = peer.is_some_and(|peer_ip| runtime.record_failure(peer_ip));
    let status = if limited {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::UNAUTHORIZED
    };
    html_response(
        status,
        login_html(
            Some(if limited { "rate" } else { "invalid" }),
            limited.then_some(60),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};
    use std::path::Path;

    fn headers(token: &str) -> HttpHeaderMap {
        HttpHeaderMap::from_iter([(
            HeaderName::from_static("x-blora-daemon-control"),
            HeaderValue::from_str(token).unwrap(),
        )])
    }

    fn state(home: &Path, bind: SocketAddr) -> AppState {
        let runtime = Arc::new(blora_runtime::Runtime::from_store(
            Arc::new(blora_storage::SqliteStore::open_in_memory().unwrap()),
            blora_runtime::RuntimeConfig::legacy(),
        ));
        AppState {
            runtime,
            workspace: home.to_path_buf(),
            cancels: Arc::default(),
            require_auth: false,
            passport: None,
            device_attempts: Arc::default(),
            passport_sessions: Arc::default(),
            clients: Arc::default(),
            run_admission: Arc::default(),
            shutdown: None,
            control_token: Some("control".into()),
            daemon_mode: true,
            desktop_tickets: Arc::default(),
            desktop_sessions: Arc::default(),
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance_file: None,
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Arc::new(Mutex::new(DaemonNetworkRuntime {
                home: Some(home.to_path_buf()),
                bind: Some(bind),
                config: DaemonNetworkConfig::default(),
                access_token: None,
                failed_auth: HashMap::new(),
                pairing: None,
                lan_sessions: HashMap::new(),
            })),
        }
    }

    fn body(value: Value) -> Json<NetworkUpdateBody> {
        Json(serde_json::from_value(value).unwrap())
    }

    #[test]
    fn same_bind_treats_zero_port_as_current_ephemeral_loopback() {
        let mut config = DaemonNetworkConfig::default();
        config.port = 0;
        assert!(same_bind("127.0.0.1:43210".parse().unwrap(), &config));
        assert!(!same_bind("0.0.0.0:43210".parse().unwrap(), &config));
        config.port = 8787;
        assert!(same_bind("127.0.0.1:8787".parse().unwrap(), &config));
        assert!(!same_bind("127.0.0.1:9000".parse().unwrap(), &config));
        config.listen_scope = DaemonListenScope::Lan;
        assert!(same_bind("0.0.0.0:8787".parse().unwrap(), &config));
        assert!(!same_bind("127.0.0.1:8787".parse().unwrap(), &config));
    }

    #[test]
    fn runtime_bearer_accepts_control_or_access_token_only() {
        let runtime = DaemonNetworkRuntime {
            access_token: Some("bld_access".to_owned()),
            ..Default::default()
        };
        assert!(runtime.bearer_authorized(Some("control"), "control"));
        assert!(runtime.bearer_authorized(Some("control"), "bld_access"));
        assert!(!runtime.bearer_authorized(Some("control"), "wrong"));
        assert!(!runtime.bearer_authorized(Some("control"), ""));
        let disabled = DaemonNetworkRuntime {
            config: DaemonNetworkConfig {
                auth_required: false,
                ..Default::default()
            },
            access_token: Some("bld_access".to_owned()),
            ..Default::default()
        };
        assert!(!disabled.bearer_authorized(Some("control"), "bld_access"));
        assert!(disabled.bearer_authorized(Some("control"), "control"));
    }

    #[test]
    fn runtime_config_without_file_reports_ephemeral_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let (config, token) =
            runtime_config_for_start(Some(dir.path()), "127.0.0.1:43210".parse().unwrap()).unwrap();
        assert_eq!(config.version, 0);
        assert_eq!(config.listen_scope, DaemonListenScope::Loopback);
        assert_eq!(config.port, 0);
        assert!(token.is_none());
    }

    #[tokio::test]
    async fn network_settings_require_control_auth_and_validate_updates() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        assert!(
            read(State(state.clone()), headers("wrong"))
                .await
                .unwrap_err()
                .0
                .contains("unauthorized")
        );
        let initial = read(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        assert_eq!(initial["version"], 0);
        assert_eq!(initial["listen_scope"], "loopback");
        assert_eq!(initial["port"], 8787);
        assert_eq!(initial["token"], serde_json::Value::Null);
        assert_eq!(initial["restart_required"], false);

        let invalid = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 8787,
                "auth_required": false, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(invalid.0.contains("鉴权"));
        let no_port = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 0,
                "auth_required": true, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(no_port.0.contains("端口"));

        let updated = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 9000,
                "auth_required": true, "rate_limit": false, "rotate_token": false
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(updated["version"], 1);
        assert_eq!(updated["listen_scope"], "lan");
        assert_eq!(updated["port"], 9000);
        assert_eq!(updated["rate_limit"], false);
        assert_eq!(updated["restart_required"], true);
        let token = updated["token"].as_str().unwrap().to_owned();
        assert!(token.starts_with("bld_"));
        assert_ne!(updated["token_preview"], token);
        assert_eq!(load_daemon_network_config(dir.path()).unwrap().version, 1);
        assert_eq!(
            read_daemon_access_token(dir.path()).unwrap().as_deref(),
            Some(token.as_str())
        );

        let conflict = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "loopback", "port": 8787,
                "auth_required": true, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(conflict.0.starts_with("conflict:"));

        let rotated = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 1, "listen_scope": "lan", "port": 9000,
                "auth_required": true, "rate_limit": false, "rotate_token": true
            })),
        )
        .await
        .unwrap()
        .0;
        let new_token = rotated["token"].as_str().unwrap().to_owned();
        assert_ne!(new_token, token);
        let network = state
            .network
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!network.bearer_authorized(Some("control"), &token));
        assert!(network.bearer_authorized(Some("control"), &new_token));
        assert!(network.bearer_authorized(Some("control"), "control"));
    }

    #[tokio::test]
    async fn network_control_endpoint_is_local_daemon_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        state.daemon_mode = false;
        assert!(read(State(state), headers("control")).await.is_err());
    }

    #[tokio::test]
    async fn access_token_authorizes_api_and_rate_limits_failures() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        {
            let mut network = state
                .network
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            network.access_token = Some("bld_test_token".to_owned());
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = crate::app_routes::build(state.clone(), None);
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let request = |path: &'static str, bearer: Option<&'static str>| {
            tokio::task::spawn_blocking(move || {
                let mut request = ureq::get(&format!("http://{addr}{path}"));
                if let Some(token) = bearer {
                    request = request.set("Authorization", &format!("Bearer {token}"));
                }
                match request.call() {
                    Ok(response) => response.status(),
                    Err(ureq::Error::Status(status, _)) => status,
                    Err(error) => panic!("request failed: {error}"),
                }
            })
        };
        assert_eq!(request("/api/tui/preferences", None).await.unwrap(), 401);
        assert_eq!(
            request("/api/tui/preferences", Some("control"))
                .await
                .unwrap(),
            200
        );
        assert_eq!(
            request("/api/tui/preferences", Some("bld_test_token"))
                .await
                .unwrap(),
            200
        );
        for _ in 0..20 {
            assert_eq!(
                request("/api/tui/preferences", Some("wrong"))
                    .await
                    .unwrap(),
                401
            );
        }
        assert_eq!(
            request("/api/tui/preferences", Some("wrong"))
                .await
                .unwrap(),
            429
        );
        server.abort();
    }

    #[test]
    fn pairing_codes_are_grouped_and_normalized() {
        let code = generate_pairing_code();
        assert_eq!(code.len(), 14);
        assert_eq!(code.matches('-').count(), 2);
        let compact = code.replace('-', "");
        assert_eq!(compact.len(), 12);
        assert_eq!(normalize_pairing(&compact.to_lowercase()), compact);
    }

    #[tokio::test]
    async fn lan_browser_pairing_login_cookie_sessions_and_controls() {
        use axum::{body::Body, extract::ConnectInfo, http::Request};
        use tower::ServiceExt;

        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path(), "0.0.0.0:8787".parse().unwrap());
        {
            let mut network = state
                .network
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            network.access_token = Some("bld_lan_test_token".to_owned());
            network.config.listen_scope = DaemonListenScope::Lan;
            network.config.auth_required = true;
            network.config.rate_limit = true;
        }
        state.daemon_mode = true;

        let call = |req: Request<Body>| {
            let router = crate::app(state.clone());
            async move { router.oneshot(req).await.unwrap() }
        };
        let remote_peer = |port: u16| format!("192.0.2.50:{port}").parse::<SocketAddr>().unwrap();

        // Unauthenticated remote browser navigation to `/` redirects to login.
        let response = call(
            Request::builder()
                .uri("/")
                .header("host", "192.0.2.50:8787")
                .header("accept", "text/html")
                .extension(ConnectInfo(remote_peer(5000)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[header::LOCATION], "/lan-login");

        let response = call(
            Request::builder()
                .uri("/lan-login")
                .header("host", "192.0.2.50:8787")
                .extension(ConnectInfo(remote_peer(5000)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&html).contains("/api/lan-login"));

        // Pairing endpoint requires the local control token.
        assert!(
            create_pairing(State(state.clone()), headers("bad"))
                .await
                .is_err()
        );

        // Cross-origin form submission is rejected by Origin verification.
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://evil.example")
                .header("content-type", "application/x-www-form-urlencoded")
                .extension(ConnectInfo(remote_peer(5001)))
                .body(Body::from("code=x"))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // Issue a pairing code via the control endpoint.
        let view = create_pairing(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        let code = view["pairing"]["code"].as_str().unwrap().to_owned();
        assert!(view["pairing"]["expires_in"].as_u64().unwrap() <= 300);

        // Exchange a lowercase / dashless pairing code for an HttpOnly session cookie.
        let form = format!("code={}", code.replace('-', "").to_lowercase());
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/x-www-form-urlencoded")
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::from(form))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], "/");
        let set_cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        let cookie_pair = set_cookie.split(';').next().unwrap().to_owned();

        // Session cookie authorizes `/` and `/api/*` without a bearer token.
        let response = call(
            Request::builder()
                .uri("/api/tui/preferences")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair)
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = call(
            Request::builder()
                .uri("/")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair)
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        // The pairing code is single-use.
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(remote_peer(5003)))
                .body(Body::from(json!({"code": code}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // Full access token can also log in a browser via JSON.
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(remote_peer(5004)))
                .body(Body::from(
                    json!({"code": "bld_lan_test_token"}).to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        // Rotate token revokes active LAN sessions and clears pairings.
        let version = read(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0["version"]
            .as_u64()
            .unwrap();
        let rotated = update(
            State(state.clone()),
            headers("control"),
            body(json!({"version": version, "rotate_token": true})),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(rotated["lan_session_count"], 0);
        assert_eq!(rotated["pairing"], Value::Null);
        let response = call(
            Request::builder()
                .uri("/api/tui/preferences")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair)
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // Brute-force attempts from a single IP get rate limited, then clearable.
        let peer = ConnectInfo("192.0.2.99:6000".parse::<SocketAddr>().unwrap());
        for attempt in 1..=20 {
            let response = call(
                Request::builder()
                    .method("POST")
                    .uri("/api/lan-login")
                    .header("host", "192.0.2.50:8787")
                    .header("origin", "http://192.0.2.50:8787")
                    .header("content-type", "application/json")
                    .extension(peer)
                    .body(Body::from(
                        json!({"code": format!("wrong-{attempt}")}).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {attempt}"
            );
        }
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(
                    "192.0.2.99:6001".parse::<SocketAddr>().unwrap(),
                ))
                .body(Body::from(json!({"code": "wrong-21"}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        let view = clear_failures(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        assert_eq!(view["recent_failures"], 0);
        assert_eq!(view["blocked_ips"].as_array().unwrap().len(), 0);

        // New login with fresh access token works, and explicit revoke kills it.
        let token = rotated["token"].as_str().unwrap();
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(remote_peer(6002)))
                .body(Body::from(json!({"code": token}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let set_cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_owned();
        let cookie_pair2 = set_cookie.split(';').next().unwrap().to_owned();
        let revoked = revoke_sessions(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        assert_eq!(revoked["lan_session_count"], 0);
        let response = call(
            Request::builder()
                .uri("/api/tui/preferences")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair2)
                .extension(ConnectInfo(remote_peer(6002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
