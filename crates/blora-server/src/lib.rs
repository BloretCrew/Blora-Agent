// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Local HTTP API. The Web UI only talks to this surface.

mod assets;
mod sdk;
mod session_json;
use session_json::SessionListItem;
pub(crate) use session_json::{SessionJson, TaskJson, task_json, to_json};
mod workbench;

pub use sdk::serve_sdk_gateway;

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap as HttpHeaderMap;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use blora_auth::PassportConfig;
use blora_runtime::{CancelToken, PermissionMode, RunOptions, Runtime};
use blora_session::{TranscriptItem, format_routing_switch, relative_zh};
use blora_storage::{CreateSession, CreateTask};
use blora_types::{AgentId, ApprovalId, Mode, RunId, SessionId, TaskId, TeamId, TeamTaskId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tower_http::cors::CorsLayer;

struct CancelMapCleanup {
    map: Arc<Mutex<HashMap<String, CancelToken>>>,
    id: String,
}

impl Drop for CancelMapCleanup {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

#[derive(Clone)]
struct AppState {
    runtime: Arc<Runtime>,
    workspace: PathBuf,
    cancels: Arc<Mutex<HashMap<String, CancelToken>>>,
    require_auth: bool,
    passport: Option<PassportConfig>,
    device_attempts: Arc<Mutex<HashMap<String, DeviceAttempt>>>,
    passport_sessions: Arc<Mutex<HashMap<String, (String, std::time::Instant)>>>,
    clients: Arc<Mutex<HashMap<String, ClientLease>>>,
    run_admission: Arc<Mutex<()>>,
    shutdown: Option<tokio::sync::watch::Sender<bool>>,
    control_token: Option<String>,
    daemon_mode: bool,
    stopping: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Clone)]
struct ClientLease {
    session_id: String,
    expires_at: std::time::Instant,
}

const CLIENT_LEASE_TTL: Duration = Duration::from_secs(30);
const MAX_EVENT_HISTORY_PAGE: usize = 2_000;

#[derive(Clone)]
struct DeviceAttempt {
    owner: String,
    device: blora_auth::DeviceCode,
    deadline: std::time::Instant,
    next_poll: std::time::Instant,
    interval: u64,
    polling: bool,
}

#[derive(Deserialize)]
struct CreateBody {
    title: Option<String>,
    workspace: Option<String>,
    mode: Option<String>,
}

#[derive(Deserialize)]
struct RunBody {
    prompt: String,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
    #[serde(default)]
    mock: bool,
    #[serde(default)]
    auto_approve: bool,
    /// `plan`, `ask`, `auto-edit`, or `yolo`. Overrides `auto_approve` when set.
    #[serde(default)]
    permission_mode: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    worktree: bool,
    /// Attachments already stored through the upload endpoint.
    #[serde(default)]
    attachments: Vec<blora_content::AttachmentRef>,
    /// Optional JSON schema for structured output.
    #[serde(default)]
    output_schema: Option<Value>,
}

#[derive(Deserialize)]
struct TaskBody {
    session_id: String,
    title: String,
    prompt: String,
    #[serde(default)]
    delay_seconds: u64,
    #[serde(default)]
    mock: bool,
    #[serde(default)]
    auto_approve: bool,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

pub async fn serve(
    runtime: Arc<Runtime>,
    bind: SocketAddr,
    workspace: PathBuf,
    require_auth: bool,
) -> Result<(), String> {
    serve_with_shutdown(
        runtime,
        bind,
        workspace,
        require_auth,
        std::future::pending(),
    )
    .await
}

pub async fn serve_with_shutdown<F>(
    runtime: Arc<Runtime>,
    bind: SocketAddr,
    workspace: PathBuf,
    require_auth: bool,
    shutdown: F,
) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|err| err.to_string())?;
    serve_inner(
        runtime,
        listener,
        workspace,
        require_auth,
        shutdown,
        None,
        None,
    )
    .await
}

pub async fn serve_with_listener_and_control<F>(
    runtime: Arc<Runtime>,
    listener: TcpListener,
    workspace: PathBuf,
    require_auth: bool,
    shutdown: F,
    control_token: String,
    instance_id: String,
) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    serve_inner(
        runtime,
        listener,
        workspace,
        require_auth,
        shutdown,
        Some(control_token),
        Some(instance_id),
    )
    .await
}

async fn serve_inner<F>(
    runtime: Arc<Runtime>,
    listener: TcpListener,
    workspace: PathBuf,
    require_auth: bool,
    shutdown: F,
    control_token: Option<String>,
    instance_id: Option<String>,
) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let tick_runtime = runtime.clone();
    let pump = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            let runtime = tick_runtime.clone();
            if tokio::task::spawn_blocking(move || runtime.pump())
                .await
                .is_err()
            {
                tracing::error!("runtime pump task panicked");
            }
        }
    });
    let bind = listener.local_addr().map_err(|err| err.to_string())?;
    if control_token.is_some() && !bind.ip().is_loopback() {
        pump.abort();
        let _ = pump.await;
        return Err("daemon control endpoint requires a loopback bind address".to_owned());
    }
    let state = AppState {
        runtime,
        workspace,
        cancels: Arc::new(Mutex::new(HashMap::new())),
        require_auth,
        passport: passport_config(),
        device_attempts: Arc::new(Mutex::new(HashMap::new())),
        passport_sessions: Arc::new(Mutex::new(HashMap::new())),
        clients: Arc::new(Mutex::new(HashMap::new())),
        run_admission: Arc::new(Mutex::new(())),
        shutdown: control_token.as_ref().map(|_| shutdown_tx.clone()),
        daemon_mode: control_token.is_some(),
        stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        control_token,
    };
    tracing::info!(
        "listening on {}",
        listener.local_addr().map_err(|err| err.to_string())?
    );
    let signal_state = state.clone();
    let combined_shutdown = async move {
        tokio::select! {
            _ = shutdown => {
                if signal_state.daemon_mode {
                    match drain_daemon(&signal_state, true).await {
                        Ok(()) => {}
                        Err(error) => {
                            tracing::error!(message = %error.0, "daemon signal drain did not complete");
                            if !signal_state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                                return;
                            }
                            let _ = shutdown_rx.wait_for(|stopping| *stopping).await;
                        }
                    }
                }
            },
            _ = async { let _ = shutdown_rx.wait_for(|stopping| *stopping).await; } => {},
        }
    };
    let router = app_with_instance(state, instance_id);
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(combined_shutdown)
        .await
        .map_err(|err| err.to_string());
    pump.abort();
    let _ = pump.await;
    result
}

#[cfg(test)]
fn app(state: AppState) -> Router {
    app_with_instance(state, None)
}

fn app_with_instance(state: AppState, instance_id: Option<String>) -> Router {
    Router::new()
        .merge(workbench::routes())
        .route("/health", get(move || health(instance_id.clone())))
        .route("/daemon/status", get(daemon_status))
        .route("/daemon/stop", post(daemon_stop))
        .route("/", get(assets::index))
        .route("/app.js", get(assets::app_js))
        .route("/imagine.js", get(assets::imagine_js))
        .route("/app.css", get(assets::app_css))
        .route("/thinking-orbs-host.js", get(assets::thinking_orbs_host))
        .route(
            "/vendor/thinking-orbs.engine.js",
            get(assets::thinking_orbs_engine),
        )
        .route("/vendor/{*path}", get(assets::vendor_asset))
        .route("/favicon.svg", get(assets::favicon))
        .route("/favicon.ico", get(assets::favicon))
        .route("/auth/start", get(passport_start))
        .route("/api/auth/url", get(passport_url))
        .route("/api/auth/device", get(passport_device))
        .route("/api/auth/device/poll", post(passport_device_poll))
        .route("/api/auth/device/cancel", post(passport_device_cancel))
        .route("/onboarding.js", get(assets::onboarding_js))
        .route("/auth/callback", get(passport_callback))
        .route("/api/auth/me", get(auth_me))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/search", get(search_session_page))
        .route("/api/sessions/previews", post(session_previews))
        .route("/api/sessions/{id}", get(show_session))
        .route("/api/sessions/{id}/mode", post(set_session_mode))
        .route("/api/sessions/{id}/permission", post(set_permission))
        .route("/api/sessions/{id}/goals", get(session_goals))
        .route("/api/goals/{id}", post(update_goal))
        .route("/api/sessions/{id}/workflows", get(session_workflows))
        .route("/api/sessions/{id}/teams", get(session_teams))
        .route("/api/teams/{id}/board", get(team_board))
        .route("/api/teams/{id}/tasks/{task}/move", post(move_team_task))
        .route("/api/processes", get(list_processes))
        .route("/api/processes/{id}/kill", post(kill_process))
        .route("/api/processes/{id}/output", get(process_output))
        .route("/api/mcp/servers", get(mcp_servers))
        .route("/api/sessions/{id}/images/{name}", get(session_image))
        .route("/api/sessions/{id}/attachments", post(upload_attachment))
        .route(
            "/api/sessions/{id}/attachments/{name}",
            get(session_attachment),
        )
        .route("/api/sessions/{id}/run", post(run_session))
        .route("/api/sessions/{id}/runs", post(start_session_run))
        .route(
            "/api/sessions/{id}/runs/{request_id}",
            get(session_run_status),
        )
        .route(
            "/api/sessions/{id}/runs/{request_id}/recovery-ack",
            post(acknowledge_interrupted_run),
        )
        .route(
            "/api/sessions/{id}/clients",
            get(session_clients).post(connect_session_client),
        )
        .route(
            "/api/sessions/{id}/clients/{client_id}",
            post(heartbeat_session_client).delete(disconnect_session_client),
        )
        .route(
            "/api/sessions/{id}/clients/{client_id}/leave",
            axum::routing::on(
                axum::routing::MethodFilter::DELETE,
                disconnect_and_count_session_clients,
            ),
        )
        .route(
            "/api/sessions/{id}/clients/{client_id}/exit",
            post(exit_session_client),
        )
        .route("/api/sessions/{id}/events", get(session_events))
        .route(
            "/api/sessions/{id}/events/history",
            get(session_event_history),
        )
        .route("/api/sessions/{id}/fork", post(fork_session))
        .route("/api/sessions/{id}/export", get(export_session))
        .route("/api/sessions/{id}/archive", post(archive_session))
        .route("/api/sessions/{id}/resume", post(resume_session))
        .route("/api/sessions/{id}/compact", post(compact_session))
        .route("/api/sessions/{id}/cancel", post(cancel_session))
        .route("/api/sessions/{id}/steer", post(steer_session))
        .route("/api/sessions/{id}/input", post(answer_input))
        .route("/api/agents/{id}/steer", post(steer_agent))
        .route("/api/agents/{id}/cancel", post(cancel_agent))
        .route("/api/agents/{id}/resume", post(resume_agent))
        .route("/api/usage", get(usage))
        .route("/api/usage/activity", get(usage_activity))
        .route("/api/plugins", get(plugins))
        .route("/api/artifacts", get(list_artifacts))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/{id}/cancel", post(cancel_task))
        .route("/api/tasks/{id}/pause", post(pause_task))
        .route("/api/tasks/{id}/resume", post(resume_task))
        .route("/api/tasks/pump", post(pump_tasks))
        .route("/api/approvals", get(list_approvals))
        .route("/api/approvals/{id}/resolve", post(resolve_approval))
        .route("/api/workspace", get(workspace_snapshot))
        .route("/api/workspace/list", get(workspace_list))
        .route(
            "/api/workspace/file",
            get(workspace_file).put(workbench::write_workspace_file),
        )
        .route("/api/settings", get(settings))
        .route(
            "/api/tui/preferences",
            get(tui_preferences).post(update_tui_preferences),
        )
        .route(
            "/api/sessions/{id}/tui/editor-workspace",
            get(session_editor_workspace).put(update_session_editor_workspace),
        )
        .route("/api/login", post(login))
        .route(
            "/api/marketplace",
            get(marketplace).post(install_market_plugin),
        )
        .route("/ws", get(ws_upgrade))
        .layer(CorsLayer::new())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            gateway_auth,
        ))
        .with_state(state)
}

/// Whether a `Host` header names the loopback interface.
///
/// Single-user mode trusts the local machine. The origin check below compares
/// `Origin` with `Host`, so a DNS-rebinding page can make both values carry an
/// attacker domain while the request still lands on `127.0.0.1`. Requiring the
/// `Host` to be a loopback literal closes that path: a rebound page reaches the
/// server with `Host: evil.example`, which is rejected before any handler runs.
fn host_is_loopback(host: &str) -> bool {
    let host = host.trim();
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|addr| addr.is_loopback())
}

async fn gateway_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = request.uri().path();
    if path.starts_with("/api/") || path == "/ws" {
        if !state.require_auth
            && !request
                .headers()
                .get(header::HOST)
                .and_then(|value| value.to_str().ok())
                .is_some_and(host_is_loopback)
        {
            return ApiError::forbidden().into_response();
        }
        if let Some(origin) = request.headers().get(header::ORIGIN) {
            let origin = origin.to_str().unwrap_or("");
            let host = request
                .headers()
                .get(header::HOST)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            if origin != format!("http://{host}") && origin != format!("https://{host}") {
                return ApiError::forbidden().into_response();
            }
        }
    }
    let public_api =
        path.starts_with("/api/auth/") || path == "/api/login" || path == "/api/settings";
    if path.starts_with("/daemon/") {
        return next.run(request).await;
    }
    if state.daemon_mode && (path.starts_with("/api/") || path == "/ws") {
        let supplied = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or_default();
        if !constant_time_eq(state.control_token.as_deref().unwrap_or_default(), supplied) {
            return ApiError::unauthorized().into_response();
        }
    }
    if state.require_auth && ((path.starts_with("/api/") && !public_api) || path == "/ws") {
        if let Err(err) = current_user(&state, request.headers()) {
            return err.into_response();
        }
    }
    next.run(request).await
}

fn constant_time_eq(expected: &str, supplied: &str) -> bool {
    expected.len() == supplied.len()
        && expected
            .bytes()
            .zip(supplied.bytes())
            .fold(0u8, |acc, (left, right)| acc | (left ^ right))
            == 0
}

fn daemon_control_authorized(state: &AppState, headers: &HttpHeaderMap) -> bool {
    let Some(expected) = state.control_token.as_deref() else {
        return false;
    };
    let supplied = headers
        .get("x-blora-daemon-control")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    constant_time_eq(expected, supplied)
}

async fn daemon_status(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    let mut active_runs = state
        .cancels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    active_runs.sort();
    let mut active_sessions = Vec::new();
    let mut waiting_sessions = Vec::new();
    let mut interrupted_requests = Vec::new();
    for session in state.runtime.list_sessions().map_err(ApiError::from)? {
        let id = session.id.as_str();
        if active_runs
            .binary_search_by(|active| active.as_str().cmp(id))
            .is_ok()
        {
            let projection = state
                .runtime
                .show_session(&session.id)
                .map_err(ApiError::from)?;
            let run = projection
                .runs
                .last()
                .filter(|run| !run.status.is_terminal());
            let status = run.map_or("starting_or_finalizing", |run| run.status.as_str());
            if matches!(status, "waiting_approval" | "waiting_input") {
                waiting_sessions.push(id.to_owned());
            }
            active_sessions.push(
                json!({"session_id": id, "status": status, "run_id": run.map(|run| &run.id)}),
            );
        }
        if state.daemon_mode {
            for request in state
                .runtime
                .list_run_requests(&session.id)
                .map_err(ApiError::from)?
            {
                if request.status == "interrupted" {
                    interrupted_requests.push(json!({"session_id": id, "request_id": request.request_id, "run_id": request.run_id}));
                }
            }
        }
    }
    Ok(Json(
        json!({"active_runs": active_runs, "waiting_sessions": waiting_sessions,
        "active_sessions": active_sessions, "interrupted_requests": interrupted_requests}),
    ))
}

#[derive(Deserialize)]
struct DaemonStopBody {
    #[serde(default)]
    stop_running: bool,
}

async fn daemon_stop(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<DaemonStopBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    drain_daemon(&state, body.stop_running).await?;
    Ok(Json(json!({"stopping": true})))
}

async fn drain_daemon(state: &AppState, stop_running: bool) -> Result<(), ApiError> {
    {
        let _admission = state
            .run_admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ApiError::conflict("daemon is already stopping"));
        }
        let active = state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        if !active.is_empty() && !stop_running {
            return Err(ApiError::conflict(format!(
                "daemon has active runs: {}",
                active.join(", ")
            )));
        }
        if stop_running {
            let tokens = state
                .cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .cloned()
                .collect::<Vec<_>>();
            for token in &tokens {
                token.cancel();
            }
        }
        state
            .stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if stop_running {
        let completed = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let active = state
                    .cancels
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                if active.is_empty() {
                    return Ok::<(), Vec<String>>(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        match completed {
            Ok(Ok(())) => {}
            _ => {
                state
                    .stopping
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                return Err(ApiError::conflict(
                    "cancel requested, but active runs did not stop within 30 seconds",
                ));
            }
        }
    }
    if let Some(shutdown) = &state.shutdown {
        shutdown.send_replace(true);
    }
    Ok(())
}

async fn health(instance_id: Option<String>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "service": "blora-daemon",
        "protocol_version": 1,
        "status": "ready",
        "instance_id": instance_id,
        "capabilities": ["sessions.read", "sessions.create", "sessions.search", "sessions.previews", "runs.mock", "runs.status", "events.history", "clients.lease", "daemon.atomic_stop", "runs.interrupted", "runs.recovery_checklist"],
    }))
}

fn passport_config() -> Option<PassportConfig> {
    match PassportConfig::from_env() {
        Ok(config) => Some(config),
        Err(err) => {
            tracing::debug!("Passport login unavailable: {err}");
            None
        }
    }
}

async fn passport_start(State(state): State<AppState>, headers: HttpHeaderMap) -> Response {
    let Some(config) = state.passport.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Passport login is not configured",
        )
            .into_response();
    };
    let callback_host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("127.0.0.1:8787");
    let scheme = if headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("https"))
    {
        "https"
    } else {
        "http"
    };
    let base =
        std::env::var("BLORA_PUBLIC_URL").unwrap_or_else(|_| format!("{scheme}://{callback_host}"));
    let url = config.authorize_url(&format!("{base}/auth/callback"));
    (
        [(
            header::LOCATION,
            HeaderValue::from_str(&url).unwrap_or_else(|_| HeaderValue::from_static("/")),
        )],
        StatusCode::FOUND,
    )
        .into_response()
}

async fn passport_device(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Response, ApiError> {
    let config = state
        .passport
        .clone()
        .ok_or_else(|| ApiError("Passport login is not configured".to_owned()))?;
    let supplied_owner = cookie_value(&headers, "blora_device_owner");
    let owner = {
        let attempts = state
            .device_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        supplied_owner
            .filter(|owner| attempts.values().any(|attempt| attempt.owner == *owner))
            .unwrap_or_else(|| SessionId::generate().to_string())
    };
    let device = tokio::task::spawn_blocking(move || config.request_device_code())
        .await
        .map_err(|err| ApiError(err.to_string()))?
        .map_err(|err| ApiError(err.to_string()))?;
    let id = SessionId::generate().to_string();
    let now = std::time::Instant::now();
    let interval = device.interval.max(1);
    let mut attempts = state
        .device_attempts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    attempts.retain(|_, attempt| attempt.deadline > now && attempt.owner != owner);
    if attempts.len() >= 128 {
        return Err(ApiError("Too many pending login attempts".to_owned()));
    }
    attempts.insert(
        id.clone(),
        DeviceAttempt {
            owner: owner.clone(),
            device: device.clone(),
            deadline: now
                .checked_add(Duration::from_secs(device.expires_in))
                .ok_or_else(|| ApiError("invalid device expiry".to_owned()))?,
            next_poll: now
                .checked_add(Duration::from_secs(interval))
                .ok_or_else(|| ApiError("invalid polling interval".to_owned()))?,
            interval,
            polling: false,
        },
    );
    let cookie = format!(
        "blora_device_owner={owner}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        device.expires_in
    );
    Ok(([(header::SET_COOKIE, HeaderValue::from_str(&cookie).map_err(|err| ApiError(err.to_string()))?),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(serde_json::json!({"attempt_id":id,"user_code":device.user_code,
            "verification_uri":device.verification_uri,"expires_in":device.expires_in,"interval":interval}))).into_response())
}

#[derive(Deserialize)]
struct DevicePollBody {
    attempt_id: String,
}

async fn passport_device_cancel(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<DevicePollBody>,
) -> Result<StatusCode, ApiError> {
    let owner = cookie_value(&headers, "blora_device_owner").ok_or_else(ApiError::unauthorized)?;
    let mut attempts = state
        .device_attempts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if attempts
        .get(&body.attempt_id)
        .is_some_and(|attempt| attempt.owner == owner)
    {
        attempts.remove(&body.attempt_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn passport_device_poll(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<DevicePollBody>,
) -> Result<Response, ApiError> {
    let owner = cookie_value(&headers, "blora_device_owner").ok_or_else(ApiError::unauthorized)?;
    let config = state
        .passport
        .clone()
        .ok_or_else(|| ApiError("Passport login is not configured".to_owned()))?;
    let device = {
        let mut attempts = state
            .device_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let attempt = attempts
            .get_mut(&body.attempt_id)
            .filter(|attempt| attempt.owner == owner)
            .ok_or_else(ApiError::unauthorized)?;
        let now = std::time::Instant::now();
        if now >= attempt.deadline {
            attempts.remove(&body.attempt_id);
            return Err(ApiError("expired_token".to_owned()));
        }
        if attempt.polling || now < attempt.next_poll {
            return Ok(
                Json(serde_json::json!({"status":"pending","interval":attempt.interval}))
                    .into_response(),
            );
        }
        attempt.polling = true;
        attempt.device.clone()
    };
    let result = tokio::task::spawn_blocking(move || config.poll_device_once(&device)).await;
    let mut attempts = state
        .device_attempts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let attempt = attempts
        .get_mut(&body.attempt_id)
        .filter(|attempt| attempt.owner == owner)
        .ok_or_else(|| ApiError("authentication cancelled".to_owned()))?;
    attempt.polling = false;
    if std::time::Instant::now() >= attempt.deadline {
        attempts.remove(&body.attempt_id);
        return Err(ApiError("expired_token".to_owned()));
    }
    let result = match result {
        Ok(result) => result,
        Err(err) => {
            attempts.remove(&body.attempt_id);
            return Err(ApiError(err.to_string()));
        }
    };
    match result {
        Ok(blora_auth::DevicePoll::Pending) | Ok(blora_auth::DevicePoll::SlowDown) => {
            let slow = matches!(result, Ok(blora_auth::DevicePoll::SlowDown));
            if slow {
                attempt.interval = attempt.interval.saturating_add(5);
            }
            attempt.next_poll = std::time::Instant::now()
                .checked_add(Duration::from_secs(attempt.interval))
                .unwrap_or(attempt.deadline);
            Ok(Json(serde_json::json!({"status":if slow {"slow_down"} else {"pending"},"interval":attempt.interval})).into_response())
        }
        Ok(blora_auth::DevicePoll::Authenticated(user)) => {
            // Keep the attempt lock until persistence completes so cancellation cannot race success.
            attempts.remove(&body.attempt_id);
            state
                .runtime
                .upsert_passport_user(
                    &user.username,
                    user.nickname.as_deref(),
                    user.avatar.as_deref(),
                    user.email.as_deref(),
                    user.apptoken.as_deref(),
                    user.refresh_token.as_deref(),
                    Some(passport_token_expiry(user.expires_in)?),
                )
                .map_err(ApiError::from)?;
            let cookie = passport_session_cookie(&state, &user.username);
            Ok(([(header::SET_COOKIE, HeaderValue::from_str(&cookie).map_err(|err| ApiError(err.to_string()))?)],
                Json(serde_json::json!({"status":"authenticated","authenticated":true,"username":user.username,"name":user.display_name()}))).into_response())
        }
        Err(err) => {
            attempts.remove(&body.attempt_id);
            Err(ApiError(err.to_string()))
        }
    }
}

async fn passport_url(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(config) = state.passport else {
        return Err(ApiError("Passport login is not configured".to_owned()));
    };
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("127.0.0.1:8787");
    let base = std::env::var("BLORA_PUBLIC_URL").unwrap_or_else(|_| format!("http://{host}"));
    let url = config.authorize_url(&format!("{base}/auth/callback"));
    Ok(Json(serde_json::json!({"url": url})))
}

async fn passport_callback(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    _headers: HttpHeaderMap,
) -> Response {
    let Some(config) = state.passport.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Passport login is not configured",
        )
            .into_response();
    };
    let Some(code) = query.get("code").cloned() else {
        return (
            StatusCode::BAD_REQUEST,
            "Passport did not return an authorization code",
        )
            .into_response();
    };
    let result = tokio::task::spawn_blocking(move || config.verify_code(&code)).await;
    let user = match result {
        Ok(Ok(user)) => user,
        Ok(Err(err)) => return (StatusCode::UNAUTHORIZED, err.to_string()).into_response(),
        Err(err) => return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    };
    if let Err(err) = state.runtime.upsert_passport_user(
        &user.username,
        user.nickname.as_deref(),
        user.avatar.as_deref(),
        user.email.as_deref(),
        user.apptoken.as_deref(),
        user.refresh_token.as_deref(),
        match user
            .expires_in
            .map(|secs| passport_token_expiry(Some(secs)))
            .transpose()
        {
            Ok(expiry) => expiry,
            Err(err) => return err.into_response(),
        },
    ) {
        return ApiError::from(err).into_response();
    }
    let cookie = passport_session_cookie(&state, &user.username);
    (
        [
            (header::LOCATION, HeaderValue::from_static("/")),
            (
                header::SET_COOKIE,
                HeaderValue::from_str(&cookie).unwrap_or_else(|_| HeaderValue::from_static("")),
            ),
        ],
        StatusCode::FOUND,
    )
        .into_response()
}

async fn auth_logout(State(state): State<AppState>, headers: HttpHeaderMap) -> Response {
    if let Some(session) = cookie_value(&headers, "blora_passport_user") {
        state
            .passport_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session);
    }
    if let Some(owner) = cookie_value(&headers, "blora_device_owner") {
        state
            .device_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, attempt| attempt.owner != owner);
    }
    (
        [(
            header::SET_COOKIE,
            HeaderValue::from_static(
                "blora_passport_user=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0",
            ),
        )],
        StatusCode::NO_CONTENT,
    )
        .into_response()
}

async fn auth_me(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let username =
        passport_session_username(&state, &headers).ok_or_else(ApiError::unauthorized)?;
    let user = state
        .runtime
        .user_by_passport_username(&username)
        .map_err(ApiError::from)?
        .ok_or_else(ApiError::unauthorized)?;
    let token_present = user
        .passport_app_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty());
    let refresh_soon = user
        .passport_token_expires_at
        .is_some_and(|expires| expires <= chrono::Utc::now() + chrono::Duration::minutes(2));
    let mut valid = token_present && !refresh_soon;
    if token_present && refresh_soon {
        if let (Some(config), Some(refresh)) = (
            state.passport.clone(),
            user.passport_refresh_token
                .clone()
                .filter(|token| !token.trim().is_empty()),
        ) {
            match tokio::task::spawn_blocking(move || config.refresh_access_token(&refresh)).await {
                Ok(Ok(refreshed)) => {
                    state
                        .runtime
                        .refresh_passport_token(
                            &username,
                            &refreshed.access_token,
                            refreshed.refresh_token.as_deref(),
                            Some(passport_token_expiry(refreshed.expires_in)?),
                        )
                        .map_err(ApiError::from)?;
                    valid = true;
                }
                Ok(Err(blora_auth::AuthError::Network(message))) => return Err(ApiError(message)),
                Err(err) => return Err(ApiError(err.to_string())),
                _ => {}
            }
        }
    }
    Ok(Json(
        serde_json::json!({"authenticated":true,"credentials_valid":valid,
        "id":user.id,"username":user.passport_username,"name":user.passport_nickname.unwrap_or(user.name),"avatar":user.passport_avatar}),
    ))
}

fn passport_token_expiry(seconds: Option<u64>) -> Result<chrono::DateTime<chrono::Utc>, ApiError> {
    let seconds = i64::try_from(seconds.unwrap_or(3600))
        .map_err(|_| ApiError("invalid token expiry".to_owned()))?;
    let duration = chrono::Duration::try_seconds(seconds)
        .ok_or_else(|| ApiError("invalid token expiry".to_owned()))?;
    chrono::Utc::now()
        .checked_add_signed(duration)
        .ok_or_else(|| ApiError("invalid token expiry".to_owned()))
}

fn passport_session_cookie(state: &AppState, username: &str) -> String {
    let session = SessionId::generate().to_string();
    let now = std::time::Instant::now();
    let mut sessions = state
        .passport_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sessions.retain(|_, (_, deadline)| *deadline > now);
    sessions.insert(
        session.clone(),
        (username.to_owned(), now + Duration::from_secs(2592000)),
    );
    format!("blora_passport_user={session}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000")
}

fn passport_session_username(state: &AppState, headers: &HttpHeaderMap) -> Option<String> {
    let session = cookie_value(headers, "blora_passport_user")?;
    let mut sessions = state
        .passport_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sessions.retain(|_, (_, deadline)| *deadline > std::time::Instant::now());
    sessions.get(&session).map(|(username, _)| username.clone())
}

fn cookie_value(headers: &HttpHeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            (key == name).then(|| value.to_owned())
        })
}

#[derive(Deserialize)]
struct SessionListQuery {
    q: Option<String>,
}

#[derive(Deserialize)]
struct SessionSearchQuery {
    q: String,
    #[serde(default = "default_session_search_limit")]
    limit: usize,
    cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct SearchCursor {
    query_hash: String,
    at: String,
    rowid: i64,
}

#[derive(Deserialize)]
struct SessionPreviewsBody {
    ids: Vec<String>,
}

fn default_session_search_limit() -> usize {
    20
}

async fn search_session_page(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<SessionSearchQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user = current_user(&state, &headers)?;
    if query.q.len() > 4096 {
        return Err(ApiError("search query is too long".to_owned()));
    }
    let query_hash = format!("{:x}", sha2::Sha256::digest(query.q.as_bytes()));
    if query
        .cursor
        .as_ref()
        .is_some_and(|cursor| cursor.len() > 2048)
    {
        return Err(ApiError("search cursor is too long".to_owned()));
    }
    let cursor = query
        .cursor
        .as_deref()
        .map(|cursor| {
            use base64::Engine;
            let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(cursor)
                .map_err(|_| ApiError("invalid search cursor".to_owned()))?;
            let cursor: SearchCursor = serde_json::from_slice(&decoded)
                .map_err(|_| ApiError("invalid search cursor".to_owned()))?;
            if cursor.query_hash != query_hash {
                return Err(ApiError("search cursor does not match query".to_owned()));
            }
            Ok((cursor.at, cursor.rowid))
        })
        .transpose()?;
    let limit = query.limit.clamp(1, 50);
    let user_id = user.as_ref().map(|user| user.id.as_str());
    let (hits, next) = state
        .runtime
        .session_search_page_for_user(&query.q, limit, user_id, cursor.as_ref())
        .map_err(ApiError::from)?;
    let hits = hits
        .into_iter()
        .filter(|hit| {
            SessionId::parse(&hit.session_id)
                .ok()
                .is_some_and(|session_id| ensure_session(&state, &headers, &session_id).is_ok())
        })
        .collect::<Vec<_>>();
    let next_cursor = next.map(|(at, rowid)| {
        use base64::Engine;
        let encoded = serde_json::to_vec(&SearchCursor {
            query_hash,
            at,
            rowid,
        })
        .unwrap_or_default();
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(encoded)
    });
    Ok(Json(
        serde_json::json!({"hits": hits, "next_cursor": next_cursor}),
    ))
}

async fn session_previews(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<SessionPreviewsBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    current_user(&state, &headers)?;
    if body.ids.len() > 50 || body.ids.iter().any(|id| id.len() > 200) {
        return Err(ApiError(
            "at most 50 session ids of at most 200 bytes are allowed".to_owned(),
        ));
    }
    let ids = body
        .ids
        .iter()
        .map(SessionId::parse)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)?;
    let previews = state
        .runtime
        .session_message_previews(&ids)
        .map_err(ApiError::from)?
        .into_iter()
        .filter(|(id, _, _)| ensure_session(&state, &headers, id).is_ok())
        .map(|(id, last_sequence, preview)| {
            serde_json::json!({"id": id, "last_sequence": last_sequence, "preview": preview})
        })
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({"previews": previews})))
}

async fn list_sessions(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<SessionListQuery>,
) -> Result<Json<Vec<SessionListItem>>, ApiError> {
    let user = current_user(&state, &headers)?;
    let user_id = user.as_ref().map(|item| item.id.as_str());
    let sessions = if let Some(q) = query.q.filter(|value| !value.trim().is_empty()) {
        state
            .runtime
            .search_sessions_for_user(&q, user_id)
            .map_err(ApiError::from)?
    } else {
        state
            .runtime
            .list_sessions_for_user(user_id)
            .map_err(ApiError::from)?
    };
    let out = sessions
        .into_iter()
        .filter(|session| ensure_session(&state, &headers, &session.id).is_ok())
        .map(|session| SessionListItem {
            id: session.id.to_string(),
            title: session.title,
            workspace_path: session.workspace_path,
            mode: session.mode.as_str().to_owned(),
            status: session.status.as_str().to_owned(),
            updated_at: session.updated_at.to_rfc3339(),
            last_sequence: session.last_sequence,
            run_status: state
                .daemon_mode
                .then(|| session.latest_run_status.clone())
                .flatten(),
        })
        .collect();
    Ok(Json(out))
}

async fn create_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<CreateBody>,
) -> Result<Json<SessionJson>, ApiError> {
    current_user(&state, &headers)?;
    let workspace = workbench::bounded_path(&state, body.workspace.as_deref().unwrap_or("."))?
        .display()
        .to_string();
    let mode = body
        .mode
        .as_deref()
        .map(Mode::parse)
        .transpose()
        .map_err(ApiError::from)?
        .unwrap_or(Mode::Code);
    let id = state
        .runtime
        .create_session(CreateSession {
            title: body.title,
            workspace_path: workspace,
            mode,
            parent_session_id: None,
        })
        .map_err(ApiError::from)?;
    if let Some(user) = current_user(&state, &headers)? {
        state
            .runtime
            .set_session_user(&id, &user.id)
            .map_err(ApiError::from)?;
    }
    to_json(&state, &id).map(Json)
}

#[derive(Deserialize)]
struct ModeBody {
    mode: String,
    expected_sequence: Option<u64>,
}

#[derive(Deserialize)]
struct PermissionBody {
    permission_mode: String,
    expected_sequence: Option<u64>,
}

#[derive(Debug)]
struct SessionEditError(Response);

impl From<ApiError> for SessionEditError {
    fn from(error: ApiError) -> Self {
        Self(error.into_response())
    }
}

impl From<blora_types::BloraError> for SessionEditError {
    fn from(error: blora_types::BloraError) -> Self {
        ApiError::from(error).into()
    }
}

impl IntoResponse for SessionEditError {
    fn into_response(self) -> Response {
        self.0
    }
}

fn session_edit_guard<'a>(
    state: &'a AppState,
    id: &SessionId,
    expected: Option<u64>,
) -> Result<std::sync::MutexGuard<'a, ()>, SessionEditError> {
    let guard = state
        .run_admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(ApiError::conflict("daemon is stopping").into());
    }
    if let Some(expected) = expected {
        let current = state.runtime.show_session(id)?;
        if current.last_sequence != expected {
            let run = current.runs.last().filter(|run| !run.status.is_terminal());
            return Err(SessionEditError((StatusCode::CONFLICT, Json(json!({
                "code": "stale_session_sequence",
                "session_id": id,
                "current_sequence": current.last_sequence,
                "current_state": current.session.as_ref().map(|session| session.status.as_str()),
                "run_id": run.map(|run| &run.id),
            }))).into_response()));
        }
    }
    Ok(guard)
}

async fn set_permission(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<PermissionBody>,
) -> Result<Json<Value>, SessionEditError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let mode = PermissionMode::parse(&body.permission_mode)
        .ok_or_else(|| ApiError(format!("unknown permission_mode: {}", body.permission_mode)))?;
    let _guard = session_edit_guard(&state, &session_id, body.expected_sequence)?;
    if body.expected_sequence.is_some() {
        workbench::idle(&state, &session_id)?;
    }
    state
        .runtime
        .set_permission_mode(&session_id, mode, "user")
        .map_err(ApiError::from)?;
    Ok(Json(json!({"permission_mode": mode.as_str()})))
}

async fn session_goals(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let goals = state
        .runtime
        .list_goals(&session_id)
        .map_err(ApiError::from)?;
    Ok(Json(json!({
        "goals": goals.iter().map(|goal| json!({
            "id": goal.id,
            "title": goal.title,
            "description": goal.description,
            "status": goal.status,
            "priority": goal.priority,
            "progress": goal.progress,
            "due_at": goal.due_at,
            "updated_at": goal.updated_at,
        })).collect::<Vec<_>>()
    })))
}

#[derive(Deserialize)]
struct UpdateGoalRequest {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    progress: Option<i64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    priority: Option<i64>,
}

async fn update_goal(
    State(state): State<AppState>,
    _headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateGoalRequest>,
) -> Result<Json<Value>, ApiError> {
    let goal_id = blora_types::GoalId::parse(&id).map_err(ApiError::from)?;
    let changed = state
        .runtime
        .update_goal_from_api(
            &goal_id,
            body.status.as_deref(),
            body.progress,
            body.title.as_deref(),
            body.priority,
        )
        .map_err(ApiError::from)?;
    if !changed {
        return Err(ApiError("goal not found".to_owned()));
    }
    Ok(Json(json!({ "updated": true })))
}

async fn session_workflows(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let workflows = state
        .runtime
        .list_workflows(&session_id)
        .map_err(ApiError::from)?;
    Ok(Json(json!({
        "workflows": workflows.iter().map(|workflow| {
            let (steps, run) = state
                .runtime
                .workflow_progress(&workflow.id)
                .unwrap_or_default();
            json!({
                "id": workflow.id,
                "name": workflow.name,
                "status": workflow.status,
                "updated_at": workflow.updated_at,
                "steps": steps,
                "current_step": run.as_ref().map_or(0, |run| run.current_step),
                "run_status": run.as_ref().map(|run| run.status.as_str()),
            })
        }).collect::<Vec<_>>()
    })))
}

async fn session_teams(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let workspace = state
        .runtime
        .show_session(&session_id)
        .map_err(ApiError::from)?
        .session
        .ok_or_else(|| ApiError("session missing".to_owned()))?
        .workspace_path;
    let teams = state
        .runtime
        .list_teams(&workspace)
        .map_err(ApiError::from)?;
    Ok(Json(json!({
        "teams": teams.iter().map(|team| json!({
            "id": team.id,
            "name": team.name,
            "description": team.description,
        })).collect::<Vec<_>>()
    })))
}

async fn team_board(
    State(state): State<AppState>,
    _headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let team_id = blora_types::TeamId::parse(&id).map_err(ApiError::from)?;
    let (columns, tasks) = state.runtime.team_board(&team_id).map_err(ApiError::from)?;
    Ok(Json(json!({
        "columns": columns.iter().map(|column| json!({
            "id": column.id,
            "name": column.name,
            "position": column.position,
            "wip_limit": column.wip_limit,
        })).collect::<Vec<_>>(),
        "tasks": tasks.iter().map(|task| json!({
            "id": task.id,
            "column_id": task.column_id,
            "title": task.title,
            "status": task.status,
            "priority": task.priority,
            "assignee": task.assignee_agent_id,
        })).collect::<Vec<_>>()
    })))
}

#[derive(Deserialize)]
struct MoveTeamTaskRequest {
    column_id: String,
}

async fn move_team_task(
    State(state): State<AppState>,
    _headers: HttpHeaderMap,
    Path((id, task)): Path<(String, String)>,
    Json(body): Json<MoveTeamTaskRequest>,
) -> Result<Json<Value>, ApiError> {
    let team_id = TeamId::parse(&id).map_err(ApiError::from)?;
    let task_id = TeamTaskId::parse(&task).map_err(ApiError::from)?;
    let task = state
        .runtime
        .move_team_task(&team_id, &task_id, &body.column_id)
        .map_err(ApiError::from)?;
    Ok(Json(json!({
        "task": {
            "id": task.id,
            "column_id": task.column_id,
            "title": task.title,
            "status": task.status,
            "priority": task.priority,
        }
    })))
}

async fn list_processes(
    State(_state): State<AppState>,
    _headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({
        "processes": blora_exec::process_infos().iter().map(|process| json!({
            "id": process.id,
            "pid": process.pid,
            "command": process.command,
            "status": process.status,
            "log_path": process.log_path,
        })).collect::<Vec<_>>()
    })))
}

async fn kill_process(
    State(_state): State<AppState>,
    _headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let message = blora_exec::kill_process(&id).map_err(ApiError::from)?;
    Ok(Json(json!({ "message": message })))
}

async fn process_output(
    State(_state): State<AppState>,
    _headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let info = blora_exec::process_infos()
        .into_iter()
        .find(|process| process.id == id || process.pid.to_string() == id)
        .ok_or_else(|| ApiError("process not found".to_owned()))?;
    let text = std::fs::read_to_string(&info.log_path).unwrap_or_default();
    let truncated = text.len() > 64 * 1024;
    let output: String = if truncated {
        text.chars().take(64 * 1024).collect()
    } else {
        text
    };
    Ok(Json(json!({
        "id": info.id,
        "status": info.status,
        "output": output,
        "truncated": truncated,
    })))
}

async fn mcp_servers(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let workspace = if let Some(session) = query.get("session") {
        let session_id = SessionId::parse(session).map_err(ApiError::from)?;
        ensure_session(&state, &headers, &session_id)?;
        state
            .runtime
            .show_session(&session_id)
            .map_err(ApiError::from)?
            .session
            .ok_or_else(|| ApiError("session missing".to_owned()))?
            .workspace_path
    } else {
        state.workspace.display().to_string()
    };
    let manager = blora_runtime::McpManager::load(FsPath::new(&workspace));
    let (servers, tools) = manager.map_or((Vec::new(), 0), |manager| {
        let servers = manager.server_names();
        let tools = manager.tool_declarations().len();
        (servers, tools)
    });
    Ok(Json(json!({"servers": servers, "tools": tools})))
}

async fn set_session_mode(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ModeBody>,
) -> Result<Json<SessionJson>, SessionEditError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let guard = session_edit_guard(&state, &session_id, body.expected_sequence)?;
    workbench::idle(&state, &session_id)?;
    let mode = Mode::parse(&body.mode).map_err(ApiError::from)?;
    state
        .runtime
        .set_session_mode(&session_id, mode)
        .map_err(ApiError::from)?;
    drop(guard);
    Ok(Json(to_json(&state, &session_id)?))
}

async fn session_image(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    if !image_name_ok(&name) {
        return Err(ApiError("image not found".to_owned()));
    }
    let projection = state
        .runtime
        .show_session(&session_id)
        .map_err(ApiError::from)?;
    let workspace = projection
        .session
        .as_ref()
        .map(|session| session.workspace_path.clone())
        .ok_or_else(|| ApiError("image not found".to_owned()))?;
    let path = FsPath::new(&workspace)
        .join(".blora")
        .join("images")
        .join(session_id.as_str())
        .join(&name);
    let path = path
        .canonicalize()
        .map_err(|_| ApiError("image not found".to_owned()))?;
    let workspace = FsPath::new(&workspace)
        .canonicalize()
        .map_err(|_| ApiError::forbidden())?;
    if !path.starts_with(workspace) {
        return Err(ApiError::forbidden());
    }
    let bytes = std::fs::read(&path).map_err(|_| ApiError("image not found".to_owned()))?;
    let mime = match name.rsplit('.').next() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "image/png",
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("image/png")),
    );
    Ok((headers, bytes).into_response())
}

fn image_name_ok(name: &str) -> bool {
    let Some((hash, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(ext, "png" | "jpg" | "jpeg" | "webp")
        && hash.len() == 64
        && hash.chars().all(|ch| ch.is_ascii_hexdigit())
}

#[derive(Deserialize)]
struct AttachmentBody {
    #[serde(default)]
    kind: Option<String>,
    mime: String,
    #[serde(default)]
    name: Option<String>,
    data: String,
}

async fn upload_attachment(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AttachmentBody>,
) -> Result<Json<blora_content::AttachmentRef>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let projection = state
        .runtime
        .show_session(&session_id)
        .map_err(ApiError::from)?;
    let workspace = projection
        .session
        .as_ref()
        .map(|session| session.workspace_path.clone())
        .ok_or_else(|| ApiError("session not found".to_owned()))?;
    let store = blora_exec::AttachmentStore::new(FsPath::new(&workspace));
    let reference = store
        .save_base64(
            session_id.as_str(),
            body.kind.as_deref().unwrap_or("file"),
            &body.mime,
            body.name.as_deref(),
            &body.data,
        )
        .map_err(ApiError::from)?;
    Ok(Json(reference))
}

async fn session_attachment(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    if !attachment_name_ok(&name) {
        return Err(ApiError("attachment not found".to_owned()));
    }
    let projection = state
        .runtime
        .show_session(&session_id)
        .map_err(ApiError::from)?;
    let workspace = projection
        .session
        .as_ref()
        .map(|session| session.workspace_path.clone())
        .ok_or_else(|| ApiError("attachment not found".to_owned()))?;
    let path = FsPath::new(&workspace)
        .join(".blora")
        .join("attachments")
        .join(session_id.as_str())
        .join(&name);
    let path = path
        .canonicalize()
        .map_err(|_| ApiError("attachment not found".to_owned()))?;
    let workspace = FsPath::new(&workspace)
        .canonicalize()
        .map_err(|_| ApiError::forbidden())?;
    if !path.starts_with(workspace) {
        return Err(ApiError::forbidden());
    }
    let bytes = std::fs::read(&path).map_err(|_| ApiError("attachment not found".to_owned()))?;
    let mime = attachment_mime(&name);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    Ok((headers, bytes).into_response())
}

fn attachment_name_ok(name: &str) -> bool {
    let Some((hash, ext)) = name.rsplit_once('.') else {
        return false;
    };
    hash.len() == 64
        && hash.chars().all(|ch| ch.is_ascii_hexdigit())
        && matches!(
            ext,
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "pdf" | "mp3" | "wav" | "mp4"
        )
}

fn attachment_mime(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

async fn show_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<SessionJson>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    to_json(&state, &session_id).map(Json)
}

#[derive(Serialize)]
struct ClientCount {
    session_id: String,
    clients: usize,
}
#[derive(Serialize)]
struct ClientId {
    client_id: String,
    lease_seconds: u64,
}

#[derive(Serialize)]
struct RunAccepted {
    session_id: String,
    request_id: String,
    status: String,
    run_id: Option<String>,
}

#[derive(Serialize)]
struct RunStatus {
    session_id: String,
    request_id: String,
    run_id: Option<String>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_replacement_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_guidance: Option<RecoveryGuidance>,
}

#[derive(Serialize)]
struct RecoveryGuidance {
    outcome: &'static str,
    automatic_replay: bool,
    checks: [&'static str; 3],
    next_step: &'static str,
    #[serde(default)]
    recorded_tools: Vec<RecordedToolEvidence>,
}

#[derive(Serialize)]
struct RecordedToolEvidence {
    sequence: u64,
    tool: Option<String>,
    event: &'static str,
    verification_focus: &'static str,
}

#[derive(Deserialize)]
struct RecoveryAckBody {
    client_id: String,
    replacement_request_id: String,
    history_reviewed: bool,
    tool_evidence_reviewed: bool,
    workspace_reviewed: bool,
    external_systems_reviewed: bool,
}

#[derive(Serialize)]
struct RecoveryAckResponse {
    acknowledged: bool,
    side_effects_verified: bool,
    sequence: u64,
    history_reviewed: bool,
    tool_evidence_reviewed: bool,
    workspace_reviewed: bool,
    external_systems_reviewed: bool,
}

async fn acknowledge_interrupted_run(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, request_id)): Path<(String, String)>,
    Json(body): Json<RecoveryAckBody>,
) -> Result<Json<RecoveryAckResponse>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    if body.replacement_request_id.trim().is_empty()
        || body.replacement_request_id == request_id
        || body.replacement_request_id.len() > 250
    {
        return Err(ApiError(
            "replacement_request_id must be non-empty, at most 250 bytes, and differ from the interrupted request"
                .to_owned(),
        ));
    }
    if !(body.history_reviewed
        && body.tool_evidence_reviewed
        && body.workspace_reviewed
        && body.external_systems_reviewed)
    {
        return Err(ApiError(
            "all recovery review checklist items must be explicitly confirmed".to_owned(),
        ));
    }
    let _admission = state
        .run_admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::Instant::now();
    let mut clients = state
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    clients.retain(|_, lease| lease.expires_at > now);
    if !clients
        .get(&body.client_id)
        .is_some_and(|lease| lease.session_id == id)
    {
        return Err(ApiError::not_found("client lease expired or unknown"));
    }
    drop(clients);

    let request = state
        .runtime
        .get_run_request(&session_id, &request_id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found("run request not found"))?;
    if request.status != "interrupted" {
        return Err(ApiError(format!(
            "recovery acknowledgment requires an interrupted request, got {}",
            request.status
        )));
    }
    let events = state.runtime.events(&session_id).map_err(ApiError::from)?;
    if let Some(event) = events.iter().find(|event| {
        event.event_type == "run.recovery.acknowledged" && event.payload["request_id"] == request_id
    }) {
        if event.payload["replacement_request_id"] != body.replacement_request_id
            || event.payload["history_reviewed"] != body.history_reviewed
            || event.payload["tool_evidence_reviewed"] != body.tool_evidence_reviewed
            || event.payload["workspace_reviewed"] != body.workspace_reviewed
            || event.payload["external_systems_reviewed"] != body.external_systems_reviewed
        {
            return Err(ApiError(
                "interrupted request already has a different recovery acknowledgment".to_owned(),
            ));
        }
        return Ok(Json(RecoveryAckResponse {
            acknowledged: true,
            side_effects_verified: false,
            sequence: event.sequence,
            history_reviewed: body.history_reviewed,
            tool_evidence_reviewed: body.tool_evidence_reviewed,
            workspace_reviewed: body.workspace_reviewed,
            external_systems_reviewed: body.external_systems_reviewed,
        }));
    }
    if events.iter().any(|event| {
        event.event_type == "run.recovery.acknowledged"
            && event.payload["replacement_request_id"] == body.replacement_request_id
    }) {
        return Err(ApiError(
            "replacement_request_id is already bound to another recovery acknowledgment".to_owned(),
        ));
    }
    if state
        .runtime
        .get_run_request(&session_id, &body.replacement_request_id)
        .map_err(ApiError::from)?
        .is_some()
    {
        return Err(ApiError(
            "replacement_request_id is already present in the run ledger".to_owned(),
        ));
    }
    state
        .runtime
        .append_event(
            &session_id,
            request
                .run_id
                .as_deref()
                .map(RunId::parse)
                .transpose()
                .map_err(ApiError::from)?
                .as_ref(),
            blora_events::KnownPayload::RunRecoveryAcknowledged(
                blora_events::RunRecoveryAcknowledged {
                    request_id,
                    replacement_request_id: body.replacement_request_id,
                    side_effects_verified: false,
                    history_reviewed: body.history_reviewed,
                    tool_evidence_reviewed: body.tool_evidence_reviewed,
                    workspace_reviewed: body.workspace_reviewed,
                    external_systems_reviewed: body.external_systems_reviewed,
                },
            ),
        )
        .map_err(ApiError::from)?;
    let sequence = state
        .runtime
        .last_sequence(&session_id)
        .map_err(ApiError::from)?;
    Ok(Json(RecoveryAckResponse {
        acknowledged: true,
        side_effects_verified: false,
        sequence,
        history_reviewed: body.history_reviewed,
        tool_evidence_reviewed: body.tool_evidence_reviewed,
        workspace_reviewed: body.workspace_reviewed,
        external_systems_reviewed: body.external_systems_reviewed,
    }))
}

fn recovery_verification_focus(tool: &str) -> &'static str {
    match tool {
        "write_file" | "apply_patch" => {
            "inspect the named workspace file and current diff; do not overwrite without review"
        }
        "shell" | "process" => {
            "inspect workspace state, processes, and any external systems the command may have touched"
        }
        "git_worktree" => {
            "inspect repository refs and worktree directories before retrying or removing anything"
        }
        "schedule_task" => "inspect queued/running task state before creating a replacement task",
        "git_commit" | "git_push" | "git_pull" => {
            "inspect repository history and remote state before retrying the Git operation"
        }
        _ => {
            "inspect the relevant workspace and external system; the recorded request does not prove its effect"
        }
    }
}

fn recorded_tool_evidence(
    events: &[blora_events::EventEnvelope],
    run_id: Option<&str>,
) -> Vec<RecordedToolEvidence> {
    let Some(run_id) = run_id else {
        return Vec::new();
    };
    let mut calls = HashMap::<String, String>::new();
    let mut evidence = Vec::new();
    for event in events.iter().filter(|event| {
        event
            .run_id
            .as_ref()
            .is_some_and(|id| id.as_str() == run_id)
    }) {
        let event_name = match event.event_type.as_str() {
            "tool.requested" => "requested",
            "tool.started" => "started",
            "tool.output" => "output_recorded",
            "tool.completed" => "completed",
            "tool.failed" => "failed",
            _ => continue,
        };
        let tool = event.payload["tool"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                event.payload["call_id"]
                    .as_str()
                    .and_then(|call_id| calls.get(call_id).cloned())
            });
        if event_name == "requested"
            && let (Some(call_id), Some(name)) = (
                event.payload["call_id"].as_str(),
                event.payload["tool"].as_str(),
            )
        {
            calls.insert(call_id.to_owned(), name.to_owned());
        }
        evidence.push(RecordedToolEvidence {
            sequence: event.sequence,
            verification_focus: recovery_verification_focus(tool.as_deref().unwrap_or("")),
            tool,
            event: event_name,
        });
        if evidence.len() >= 80 {
            break;
        }
    }
    evidence
}

async fn session_run_status(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, request_id)): Path<(String, String)>,
) -> Result<Json<RunStatus>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let record = state
        .runtime
        .get_run_request(&session_id, &request_id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found("run request not found"))?;
    let interrupted = record.status == "interrupted";
    let events = if interrupted {
        state.runtime.events(&session_id).map_err(ApiError::from)?
    } else {
        Vec::new()
    };
    let recovery_replacement_request_id = events
        .iter()
        .rev()
        .find(|event| {
            event.event_type == "run.recovery.acknowledged"
                && event.payload["request_id"] == request_id
        })
        .and_then(|event| {
            event.payload["replacement_request_id"]
                .as_str()
                .map(str::to_owned)
        });
    let recovery_guidance = interrupted.then(|| RecoveryGuidance {
        outcome: "unknown",
        automatic_replay: false,
        checks: [
            "canonical event history for the request/run",
            "tool request/output/completion details",
            "workspace changes and affected external systems",
        ],
        next_step: "only after explicit user review, start a new run with a new request_id",
        recorded_tools: recorded_tool_evidence(&events, record.run_id.as_deref()),
    });
    Ok(Json(RunStatus {
        session_id: id,
        request_id,
        run_id: record.run_id,
        status: record.status,
        recovery_replacement_request_id,
        recovery_guidance,
    }))
}

async fn connect_session_client(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ClientId>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let client_id = SessionId::generate().to_string();
    let mut clients = state
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::Instant::now();
    clients.retain(|_, lease| lease.expires_at > now);
    clients.insert(
        client_id.clone(),
        ClientLease {
            session_id: id,
            expires_at: now + CLIENT_LEASE_TTL,
        },
    );
    Ok(Json(ClientId {
        client_id,
        lease_seconds: CLIENT_LEASE_TTL.as_secs(),
    }))
}

#[derive(Deserialize)]
struct ResumeAgentBody {
    prompt: String,
    #[serde(default)]
    mock: bool,
    #[serde(default)]
    auto_approve: bool,
    #[serde(default)]
    confirmed: bool,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

async fn resume_agent(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ResumeAgentBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent_id = AgentId::parse(&id).map_err(ApiError::from)?;
    ensure_agent(&state, &headers, &agent_id)?;
    if body.auto_approve && !body.confirmed {
        return Err(ApiError(
            "confirmed: true is required for bypassPermissions".to_owned(),
        ));
    }
    let options = RunOptions {
        mock: body.mock,
        auto_approve: body.auto_approve,
        interactive: !body.auto_approve,
        provider: body.provider.unwrap_or_default(),
        model: body.model.unwrap_or_default(),
        ..RunOptions::default()
    };
    let resumed = state
        .runtime
        .resume_subagent(&agent_id, &body.prompt, &options)
        .map_err(ApiError::from)?;
    Ok(Json(
        serde_json::json!({ "agent_id": resumed, "resumed": true }),
    ))
}

async fn heartbeat_session_client(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, client_id)): Path<(String, String)>,
) -> Result<Json<ClientId>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let mut clients = state
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::Instant::now();
    clients.retain(|_, lease| lease.expires_at > now);
    let lease = clients
        .get_mut(&client_id)
        .filter(|lease| lease.session_id == id)
        .ok_or_else(|| ApiError("client lease expired or unknown".to_owned()))?;
    lease.expires_at = now + CLIENT_LEASE_TTL;
    Ok(Json(ClientId {
        client_id,
        lease_seconds: CLIENT_LEASE_TTL.as_secs(),
    }))
}

async fn disconnect_session_client(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, client_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let mut clients = state
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let removed = clients
        .get(&client_id)
        .is_some_and(|lease| lease.session_id == id);
    if removed {
        clients.remove(&client_id);
    }
    Ok(Json(serde_json::json!({"disconnected": removed})))
}

async fn disconnect_and_count_session_clients(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, client_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let now = std::time::Instant::now();
    let mut clients = state
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    clients.retain(|_, lease| lease.expires_at > now);
    let removed = clients
        .get(&client_id)
        .is_some_and(|lease| lease.session_id == id);
    if removed {
        clients.remove(&client_id);
    }
    let remaining = clients
        .values()
        .filter(|lease| lease.session_id == id)
        .count();
    Ok(Json(serde_json::json!({
        "disconnected": removed,
        "remaining_clients": remaining,
        "last_client": remaining == 0,
    })))
}

#[derive(Deserialize)]
struct ClientExitBody {
    decision: String,
}

async fn exit_session_client(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, client_id)): Path<(String, String)>,
    Json(body): Json<ClientExitBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    if !matches!(body.decision.as_str(), "stop" | "continue" | "cancel") {
        return Err(ApiError(
            "decision must be stop, continue, or cancel".to_owned(),
        ));
    }
    let _admission = state
        .run_admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::Instant::now();
    let mut clients = state
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    clients.retain(|_, lease| lease.expires_at > now);
    let Some(lease) = clients
        .get_mut(&client_id)
        .filter(|lease| lease.session_id == id)
    else {
        return Err(ApiError::not_found("client lease expired or unknown"));
    };
    if body.decision == "cancel" {
        lease.expires_at = now + CLIENT_LEASE_TTL;
        return Ok(Json(serde_json::json!({
            "exit_cancelled": true,
            "remaining_clients": clients.values().filter(|lease| lease.session_id == id).count(),
            "work_cancelled": false
        })));
    }
    clients.remove(&client_id);
    let remaining = clients
        .values()
        .filter(|lease| lease.session_id == id)
        .count();
    let mut work_cancelled = false;
    if body.decision == "stop" && remaining == 0 {
        if let Some(cancel) = state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
        {
            cancel.cancel();
            work_cancelled = true;
        }
    }
    Ok(Json(serde_json::json!({
        "exit_cancelled": false,
        "disconnected": true,
        "remaining_clients": remaining,
        "last_client": remaining == 0,
        "work_cancelled": work_cancelled
    })))
}

async fn session_clients(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ClientCount>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let mut clients = state
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    clients.retain(|_, lease| lease.expires_at > std::time::Instant::now());
    let count = clients
        .values()
        .filter(|lease| lease.session_id == id)
        .count();
    Ok(Json(ClientCount {
        session_id: id,
        clients: count,
    }))
}

async fn start_session_run(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RunBody>,
) -> Result<(StatusCode, Json<RunAccepted>), ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    if body.prompt.trim().is_empty() {
        return Err(ApiError("prompt is empty".to_owned()));
    }
    let user = current_user(&state, &headers)?;
    let subject = user
        .as_ref()
        .map_or("local", |user| user.id.as_str())
        .to_owned();
    let passport_user_token = user.and_then(|user| {
        let token = user
            .passport_app_token
            .filter(|token| !token.trim().is_empty())?;
        if user
            .passport_token_expires_at
            .is_some_and(|expires| expires <= chrono::Utc::now())
        {
            return None;
        }
        Some(token)
    });
    let permission = match body.permission_mode.as_deref() {
        None | Some("") => None,
        Some(text) => Some(
            PermissionMode::parse(text)
                .ok_or_else(|| ApiError(format!("unknown permission_mode: {text}")))?,
        ),
    };
    let auto_approve = permission.map_or(body.auto_approve, PermissionMode::auto_approve);
    if (body.auto_approve || permission == Some(PermissionMode::Yolo)) && !body.confirmed {
        return Err(ApiError(
            "confirmed: true is required for bypassPermissions".to_owned(),
        ));
    }
    let options = RunOptions {
        mock: body.mock
            || blora_model::should_auto_mock(
                body.provider.as_deref().unwrap_or(""),
                passport_user_token.as_deref(),
            ),
        auto_approve,
        interactive: !auto_approve,
        can_ask: true,
        provider: body.provider.unwrap_or_default(),
        model: body.model.unwrap_or_default(),
        worktree: body.worktree,
        passport_user_token,
        permission,
        attachments: body.attachments,
        output_schema: body.output_schema,
        ..RunOptions::default()
    };
    submit_run(
        state,
        session_id,
        body.prompt,
        body.request_id,
        options,
        Some(&subject),
    )
}

fn submit_run(
    state: AppState,
    session_id: SessionId,
    prompt: String,
    request_id: Option<String>,
    options: RunOptions,
    subject: Option<&str>,
) -> Result<(StatusCode, Json<RunAccepted>), ApiError> {
    let sdk_native_only = subject.is_none();
    let id = session_id.to_string();
    let request_id = request_id.unwrap_or_else(|| SessionId::generate().to_string());
    let request_key = format!("{id}:{request_id}");
    let _admission = state
        .run_admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(ApiError::conflict("daemon is stopping"));
    }
    if request_key.ends_with(':') || request_key.len() > 256 {
        return Err(ApiError(
            "request_id must not be empty or exceed 250 bytes".to_owned(),
        ));
    }
    let mut hasher = sha2::Sha256::new();
    if let Some(subject) = subject {
        hasher.update(
            serde_json::to_vec(&json!({
                "operation": "local.run.submit",
                "subject": subject,
                "prompt": prompt,
                "mock": options.mock,
                "interactive": options.interactive,
                "provider": options.provider,
                "model": options.model,
                "permission": options.permission_mode().as_str(),
                "worktree": options.worktree,
                "attachments": options.attachments,
                "output_schema": options.output_schema,
            }))
            .map_err(|error| ApiError(error.to_string()))?,
        );
    } else {
        hasher.update([u8::from(options.mock)]);
        hasher.update(prompt.as_bytes());
    }
    let prompt_hash = format!("{:x}", hasher.finalize());
    if let Some(record) = state
        .runtime
        .get_run_request(&session_id, &request_id)
        .map_err(ApiError::from)?
    {
        if record.prompt_hash != prompt_hash {
            return Err(ApiError::conflict(
                "request_id was already used with a different request or cannot be verified from the legacy ledger",
            ));
        }
        if record.status == "interrupted" {
            return Err(ApiError::conflict(
                "run request was interrupted by daemon shutdown; inspect session before retrying",
            ));
        }
        let status = format!("accepted:{}", record.status);
        return Ok((
            StatusCode::ACCEPTED,
            Json(RunAccepted {
                session_id: id,
                request_id,
                status,
                run_id: record.run_id,
            }),
        ));
    }
    let cancel = CancelToken::new();
    {
        let mut active = state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.contains_key(&id) {
            return Err(ApiError::conflict("session is running"));
        }
        active.insert(id.clone(), cancel.clone());
    }
    let inserted = match state
        .runtime
        .reserve_run_request(&session_id, &request_id, &prompt_hash)
    {
        Ok(inserted) => inserted,
        Err(error) => {
            state
                .cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            return Err(ApiError::from(error));
        }
    };
    if !inserted {
        state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
        return Err(ApiError::conflict("request_id was accepted concurrently"));
    }
    let runtime = state.runtime.clone();
    let cancels = state.cancels.clone();
    let request_id_for_task = request_id.clone();
    let id_for_task = id.clone();
    tokio::task::spawn_blocking(move || {
        let _cleanup = CancelMapCleanup {
            map: cancels,
            id: id_for_task,
        };
        let receiver = runtime.subscribe();
        let monitor_runtime = runtime.clone();
        let monitor_session = session_id.clone();
        let monitor_request_id = request_id_for_task.clone();
        let execution_id = RunId::generate();
        let monitor_run = execution_id.clone();
        let (monitor_stop, monitor_stop_rx) = std::sync::mpsc::channel::<()>();
        let monitor = std::thread::spawn(move || {
            loop {
                if monitor_stop_rx.try_recv().is_ok() {
                    break;
                }
                match receiver.recv_timeout(Duration::from_millis(50)) {
                    Ok(event)
                        if event.session_id == monitor_session
                            && event.run_id.as_ref() == Some(&monitor_run) =>
                    {
                        if event.event_type == "run.created" {
                            let _ = monitor_runtime.finish_run_request(
                                &monitor_session,
                                &monitor_request_id,
                                Some(monitor_run.as_str()),
                                "running",
                            );
                        }
                        if matches!(
                            event.event_type.as_str(),
                            "run.completed" | "run.failed" | "run.cancelled"
                        ) {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if sdk_native_only {
                // Never dispatch SDK traffic through an external harness.
                runtime.run_with_id(
                    &session_id,
                    execution_id.clone(),
                    &prompt,
                    &cancel,
                    &options,
                )
            } else {
                runtime.run_foreground_with_id(
                    &session_id,
                    execution_id.clone(),
                    &prompt,
                    &cancel,
                    &options,
                )
            }
        }));
        let _ = monitor_stop.send(());
        let _ = monitor.join();
        let terminal_status = match outcome {
            Ok(Ok(_)) if cancel.is_cancelled() => "cancelled",
            Ok(Err(blora_types::BloraError::Cancelled)) => "cancelled",
            Ok(Ok(_)) => "succeeded",
            Ok(Err(error)) => {
                tracing::warn!(session_id = %session_id, error = %error, "background run failed");
                "failed"
            }
            Err(_) => {
                tracing::error!(session_id = %session_id, "background run panicked");
                "failed"
            }
        };
        let run = runtime
            .show_session(&session_id)
            .ok()
            .and_then(|projection| {
                projection
                    .runs
                    .into_iter()
                    .find(|run| run.id == execution_id)
            });
        let terminal_status = match run.as_ref().map(|run| run.status) {
            Some(blora_types::RunStatus::Completed) => "succeeded",
            Some(blora_types::RunStatus::Failed) => "failed",
            Some(blora_types::RunStatus::Cancelled) => "cancelled",
            Some(_) => "interrupted",
            None => terminal_status,
        };
        if let Err(error) = runtime.finish_run_request(
            &session_id,
            &request_id_for_task,
            run.as_ref().map(|run| run.id.as_str()),
            terminal_status,
        ) {
            tracing::error!(session_id = %session_id, error = %error, "failed to persist terminal run request state");
        }
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(RunAccepted {
            session_id: id,
            request_id,
            status: "accepted".to_owned(),
            run_id: None,
        }),
    ))
}

async fn run_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RunBody>,
) -> Result<Json<SessionJson>, ApiError> {
    if state.daemon_mode {
        return Err(ApiError::conflict(
            "synchronous run submission is unavailable in daemon mode; use POST /runs",
        ));
    }
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    // Logged-in PassPort users run on the PassPort provider by default, so
    // they never fall back to the mock provider for lack of an API key.
    let passport_user_token = current_user(&state, &headers)?.and_then(|user| {
        let token = user
            .passport_app_token
            .filter(|token| !token.trim().is_empty())?;
        if user
            .passport_token_expires_at
            .is_some_and(|expires| expires <= chrono::Utc::now())
        {
            return None;
        }
        Some(token)
    });
    let runtime = state.runtime.clone();
    let prompt = body.prompt;
    let cancel = CancelToken::new();
    let provider = body.provider.unwrap_or_default();
    let permission = match body.permission_mode.as_deref() {
        None | Some("") => None,
        Some(text) => Some(
            PermissionMode::parse(text)
                .ok_or_else(|| ApiError(format!("unknown permission_mode: {text}")))?,
        ),
    };
    let auto_approve = permission.map_or(body.auto_approve, PermissionMode::auto_approve);
    if (body.auto_approve || permission == Some(PermissionMode::Yolo)) && !body.confirmed {
        return Err(ApiError(
            "confirmed: true is required for bypassPermissions".to_owned(),
        ));
    }
    let options = RunOptions {
        mock: body.mock || blora_model::should_auto_mock(&provider, passport_user_token.as_deref()),
        auto_approve,
        interactive: !auto_approve,
        can_ask: true,
        provider,
        model: body.model.unwrap_or_default(),
        worktree: body.worktree,
        passport_user_token,
        permission,
        attachments: body.attachments,
        output_schema: body.output_schema,
        ..RunOptions::default()
    };
    {
        let _admission = state
            .run_admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ApiError::conflict("daemon is stopping"));
        }
        let mut active = state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.contains_key(&id) {
            return Err(ApiError::conflict("session is running"));
        }
        active.insert(id.clone(), cancel.clone());
    }
    let result = tokio::task::spawn_blocking(move || {
        runtime.run_foreground(&session_id, &prompt, &cancel, &options)
    })
    .await;
    state
        .cancels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&id);
    result
        .map_err(|err| ApiError(err.to_string()))?
        .map_err(ApiError::from)?;
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    to_json(&state, &session_id).map(Json)
}

#[derive(Deserialize)]
struct EventHistoryQuery {
    #[serde(default)]
    after: u64,
    #[serde(default = "default_event_limit")]
    limit: usize,
}

fn default_event_limit() -> usize {
    500
}

#[derive(Serialize)]
struct EventHistoryPage {
    events: Vec<blora_events::EventEnvelope>,
    after: u64,
    next_after: u64,
    has_more: bool,
}

async fn session_event_history(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Query(query): Query<EventHistoryQuery>,
) -> Result<Json<EventHistoryPage>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let limit = query.limit.clamp(1, MAX_EVENT_HISTORY_PAGE);
    let mut events = state
        .runtime
        .events_after_limit(&session_id, query.after, limit.saturating_add(1))
        .map_err(ApiError::from)?;
    let has_more = events.len() > limit;
    if has_more {
        events.pop();
    }
    let next_after = events.last().map_or(query.after, |event| event.sequence);
    Ok(Json(EventHistoryPage {
        events,
        after: query.after,
        next_after,
        has_more,
    }))
}

#[derive(Deserialize)]
struct EventStreamQuery {
    after: Option<u64>,
}

async fn session_events(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Query(query): Query<EventStreamQuery>,
) -> Result<Sse<impl tokio_stream::Stream<Item = std::result::Result<Event, Infallible>>>, ApiError>
{
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let runtime = state.runtime.clone();
    let (tx, rx) = mpsc::channel::<std::result::Result<Event, Infallible>>(64);
    // Subscribe before the initial snapshot so nothing appended in between is lost.
    let receiver = runtime.subscribe();
    let shutdown = state.shutdown.as_ref().map(|sender| sender.subscribe());
    let stream = ReceiverStream::new(rx);
    tokio::task::spawn_blocking(move || {
        let send_frame = |frame| {
            if shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
                return false;
            }
            match tx.try_send(Ok(frame)) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Closed(_)) => false,
                Err(mpsc::error::TrySendError::Full(frame)) => {
                    if let Some(mut shutdown) = shutdown.clone() {
                        tokio::runtime::Handle::current().block_on(async {
                            tokio::select! {
                                biased;
                                _ = shutdown.wait_for(|stopping| *stopping) => false,
                                result = tx.send(frame) => result.is_ok(),
                            }
                        })
                    } else {
                        tx.blocking_send(frame).is_ok()
                    }
                }
            }
        };
        let make = |sequence: u64, kind: &str, status: Option<&str>, payload: serde_json::Value| {
            Event::default()
                .json_data(serde_json::json!({
                    "sequence": sequence,
                    "type": kind,
                    "status": status,
                    "payload": payload,
                }))
                .unwrap_or_else(|_| Event::default())
        };
        let Ok(mut projection) = runtime.show_session(&session_id) else {
            return;
        };
        let latest_sequence = projection.last_sequence;
        let requested_after = query.after;
        let mut cursor =
            requested_after.map_or(latest_sequence, |after| after.min(latest_sequence));
        let initial_payload = requested_after.map_or(serde_json::Value::Null, |after| {
            serde_json::json!({
                "after": cursor,
                "requested_after": after,
                "latest_sequence": latest_sequence,
                "cursor_reset": after > latest_sequence,
                "replaying": true
            })
        });
        if !send_frame(make(
            cursor,
            "snapshot",
            projection.runs.last().map(|run| run.status.as_str()),
            initial_payload,
        )) {
            return;
        }
        let mut send = |cursor: &mut u64, event: blora_events::EventEnvelope| {
            if event.sequence != *cursor + 1 {
                return false;
            }
            if event.sequence > projection.last_sequence && projection.apply(&event).is_err() {
                return false;
            }
            let payload = if event.event_type == "tool.output" {
                serde_json::Value::Null
            } else {
                event.payload
            };
            if !send_frame(make(
                event.sequence,
                &event.event_type,
                projection.runs.last().map(|run| run.status.as_str()),
                payload,
            )) {
                return false;
            }
            *cursor = event.sequence;
            true
        };
        let catch_up =
            |cursor: &mut u64,
             target: u64,
             send: &mut dyn FnMut(&mut u64, blora_events::EventEnvelope) -> bool| {
                while *cursor < target {
                    let limit = (target - *cursor).min(512) as usize;
                    let Ok(batch) = runtime.events_after_limit(&session_id, *cursor, limit) else {
                        return false;
                    };
                    if batch.is_empty() || !batch.into_iter().all(|event| send(cursor, event)) {
                        return false;
                    }
                }
                true
            };
        if !catch_up(&mut cursor, latest_sequence, &mut send) {
            return;
        }
        let mut checked = std::time::Instant::now();
        while !tx.is_closed() && !shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
            if checked.elapsed() >= Duration::from_secs(1) {
                checked = std::time::Instant::now();
                let Ok(latest) = runtime.last_sequence(&session_id) else {
                    return;
                };
                if latest > cursor {
                    if !catch_up(&mut cursor, latest, &mut send) {
                        return;
                    }
                } else if !send_frame(make(
                    cursor,
                    "heartbeat",
                    None,
                    serde_json::json!({"latest": cursor}),
                )) {
                    return;
                }
            }
            match receiver.recv_timeout(Duration::from_secs(1).saturating_sub(checked.elapsed())) {
                Ok(event) if event.session_id == session_id && event.sequence > cursor => {
                    let caught_up = if event.sequence == cursor + 1 {
                        send(&mut cursor, event)
                    } else {
                        catch_up(&mut cursor, event.sequence, &mut send)
                    };
                    if !caught_up {
                        return;
                    }
                }
                Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
struct TaskQuery {
    session: Option<String>,
}

async fn list_tasks(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<TaskQuery>,
) -> Result<Json<Vec<TaskJson>>, ApiError> {
    let session_id = query.session.as_deref().map(SessionId::parse).transpose()?;
    let tasks = state
        .runtime
        .list_tasks(session_id.as_ref())
        .map_err(ApiError::from)?;
    let tasks = tasks
        .into_iter()
        .filter(|row| ensure_session(&state, &headers, &row.session_id).is_ok())
        .collect::<Vec<_>>();
    Ok(Json(tasks.into_iter().map(task_json).collect()))
}

async fn create_task(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<TaskBody>,
) -> Result<Json<TaskJson>, ApiError> {
    ensure_session(&state, &headers, &SessionId::parse(&body.session_id)?)?;
    if body.auto_approve && !body.confirmed {
        return Err(ApiError(
            "confirmed: true is required for task auto approval".to_owned(),
        ));
    }
    let delay_until = if body.delay_seconds == 0 {
        None
    } else {
        Some(
            chrono::Utc::now()
                .checked_add_signed(
                    chrono::Duration::try_seconds(
                        i64::try_from(body.delay_seconds)
                            .map_err(|_| ApiError("invalid delay_seconds".to_owned()))?,
                    )
                    .ok_or_else(|| ApiError("invalid delay_seconds".to_owned()))?,
                )
                .ok_or_else(|| ApiError("invalid delay_seconds".to_owned()))?,
        )
    };
    let mock = body.mock
        || (std::env::var("BLORA_API_KEY").is_err() && std::env::var("OPENAI_API_KEY").is_err());
    let id = state
        .runtime
        .create_task(CreateTask {
            session_id: SessionId::parse(&body.session_id)?,
            title: body.title,
            prompt: body.prompt,
            delay_until,
            max_attempts: 3,
            auto_approve: body.auto_approve,
            mock,
            cron: body.cron,
        })
        .map_err(ApiError::from)?;
    Ok(Json(task_json(
        state.runtime.get_task(&id).map_err(ApiError::from)?,
    )))
}

async fn cancel_task(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let task = state.runtime.get_task(&TaskId::parse(&id)?)?;
    ensure_session(&state, &headers, &task.session_id)?;
    state
        .runtime
        .cancel_task(&TaskId::parse(&id)?)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "cancelled": id })))
}

#[derive(Deserialize)]
struct SteerBody {
    message: String,
}

fn ensure_agent(
    state: &AppState,
    headers: &HttpHeaderMap,
    agent_id: &AgentId,
) -> Result<blora_storage::AgentRecord, ApiError> {
    let agent = state
        .runtime
        .get_subagent(agent_id)
        .map_err(ApiError::from)?;
    ensure_session(state, headers, &agent.parent_session_id)?;
    Ok(agent)
}

async fn steer_agent(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SteerBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent_id = AgentId::parse(&id).map_err(ApiError::from)?;
    ensure_agent(&state, &headers, &agent_id)?;
    state
        .runtime
        .steer_subagent(&agent_id, &body.message)
        .map_err(ApiError::from)?;
    Ok(Json(json!({"queued": true, "agent_id": id})))
}

async fn cancel_agent(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent_id = AgentId::parse(&id).map_err(ApiError::from)?;
    ensure_agent(&state, &headers, &agent_id)?;
    state
        .runtime
        .cancel_subagent(&agent_id)
        .map_err(ApiError::from)?;
    Ok(Json(json!({"cancel_requested": id})))
}

async fn steer_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SteerBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    state
        .runtime
        .queue_steer(&session_id, &body.message)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "queued": true })))
}

#[derive(Deserialize)]
struct InputBody {
    request_id: String,
    /// Omit or send null to dismiss the question.
    #[serde(default)]
    answer: Option<String>,
}

/// Answer (or dismiss) the open `ask_user` question of a running session.
async fn answer_input(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<InputBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    if state.daemon_mode
        && !state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id.as_str())
    {
        return Err(ApiError::conflict(
            "run is not active; an interrupted question cannot be answered until recovery",
        ));
    }
    if body
        .answer
        .as_deref()
        .is_some_and(|text| text.chars().count() > 16_000)
    {
        return Err(ApiError("answer too long".to_owned()));
    }
    let runtime = state.runtime.clone();
    tokio::task::spawn_blocking(move || {
        runtime.answer_input(&session_id, &body.request_id, body.answer)
    })
    .await
    .map_err(|err| ApiError(err.to_string()))?
    .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "answered": true })))
}

async fn pump_tasks(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    if state.require_auth {
        return Err(ApiError::forbidden());
    }
    let runtime = state.runtime.clone();
    let finished = tokio::task::spawn_blocking(move || runtime.pump())
        .await
        .map_err(|err| ApiError(err.to_string()))?
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "pumped": finished.iter().map(ToString::to_string).collect::<Vec<_>>()
    })))
}

#[derive(Serialize)]
struct ApprovalJson {
    id: String,
    summary: String,
    status: String,
    session_id: String,
}

#[derive(Deserialize)]
struct ResolveBody {
    allow: bool,
}

async fn list_approvals(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<TaskQuery>,
) -> Result<Json<Vec<ApprovalJson>>, ApiError> {
    let rows = if let Some(session) = query.session {
        let session_id = SessionId::parse(&session)?;
        state
            .runtime
            .pending_approvals(&session_id)
            .map_err(ApiError::from)?
    } else {
        state
            .runtime
            .pending_approvals_all()
            .map_err(ApiError::from)?
    };
    let rows = rows
        .into_iter()
        .filter(|row| ensure_session(&state, &headers, &row.session_id).is_ok())
        .collect::<Vec<_>>();
    Ok(Json(
        rows.into_iter()
            .map(|row| ApprovalJson {
                id: row.id.to_string(),
                summary: row.summary,
                status: row.status,
                session_id: row.session_id.to_string(),
            })
            .collect(),
    ))
}

async fn resolve_approval(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ResolveBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let approval = state
        .runtime
        .pending_approvals_all()?
        .into_iter()
        .find(|row| row.id.as_str() == id)
        .ok_or_else(|| ApiError("approval not pending".to_owned()))?;
    ensure_session(&state, &headers, &approval.session_id)?;
    if state.daemon_mode
        && !state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(approval.session_id.as_str())
    {
        return Err(ApiError::conflict(
            "run is not active; approval cannot resume an interrupted run",
        ));
    }
    state
        .runtime
        .resolve_approval(&ApprovalId::parse(&id)?, body.allow)
        .map_err(ApiError::from)?;
    Ok(Json(
        serde_json::json!({ "resolved": id, "allow": body.allow }),
    ))
}

async fn compact_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_session(&state, &headers, &SessionId::parse(&id)?)?;
    let session_id = SessionId::parse(&id)?;
    let runtime = state.runtime.clone();
    let summary = tokio::task::spawn_blocking(move || runtime.compact(&session_id))
        .await
        .map_err(|err| ApiError(err.to_string()))?
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "summary": summary })))
}

async fn fork_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<SessionJson>, ApiError> {
    ensure_session(&state, &headers, &SessionId::parse(&id)?)?;
    let child = state
        .runtime
        .fork_session(&SessionId::parse(&id)?)
        .map_err(ApiError::from)?;
    if let Some(user) = current_user(&state, &headers)? {
        state.runtime.set_session_user(&child, &user.id)?;
    }
    to_json(&state, &child).map(Json)
}

async fn export_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_session(&state, &headers, &SessionId::parse(&id)?)?;
    state
        .runtime
        .export_session(&SessionId::parse(&id)?)
        .map(Json)
        .map_err(ApiError::from)
}

async fn archive_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_session(&state, &headers, &SessionId::parse(&id)?)?;
    state
        .runtime
        .archive_session(&SessionId::parse(&id)?)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "archived": id })))
}

async fn resume_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_session(&state, &headers, &SessionId::parse(&id)?)?;
    state
        .runtime
        .resume_session(&SessionId::parse(&id)?)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "resumed": id })))
}

async fn pause_task(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let task = state.runtime.get_task(&TaskId::parse(&id)?)?;
    ensure_session(&state, &headers, &task.session_id)?;
    state
        .runtime
        .pause_task(&TaskId::parse(&id)?)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "paused": id })))
}

async fn resume_task(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let task = state.runtime.get_task(&TaskId::parse(&id)?)?;
    ensure_session(&state, &headers, &task.session_id)?;
    state
        .runtime
        .resume_task(&TaskId::parse(&id)?)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "resumed": id })))
}

async fn workspace_snapshot(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<TaskQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let workspace = workbench::query_workspace(&state, &headers, query.session.as_deref())?;
    let info = state
        .runtime
        .workspace_info(&workspace)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "path": info.path,
        "files": info.files,
        "git_status": info.git_status,
        "git_diff": info.git_diff,
        "git_log": info.git_log,
        "git_branch": info.git_branch,
        "entries": info.entries,
    })))
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    session: Option<String>,
    #[serde(default)]
    editable: bool,
}

#[derive(Deserialize)]
struct WorkspaceListQuery {
    #[serde(default)]
    path: String,
    session: Option<String>,
}

async fn workspace_list(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<WorkspaceListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let workspace = workbench::query_workspace(&state, &headers, query.session.as_deref())?;
    let path = if query.path.trim().is_empty() {
        ".".to_owned()
    } else {
        query.path
    };
    let entries = state
        .runtime
        .list_workspace_entries(&workspace, &path)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "path": path,
        "entries": entries,
    })))
}

async fn workspace_file(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<FileQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let workspace = workbench::query_workspace(&state, &headers, query.session.as_deref())?;
    let contents = if query.editable {
        let target = workbench::workspace_file_target(&workspace, &query.path)?;
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            const MAX: usize = 2 * 1024 * 1024;
            let mut bytes = Vec::new();
            std::fs::File::open(target)
                .and_then(|file| file.take((MAX + 1) as u64).read_to_end(&mut bytes))
                .map_err(|_| ApiError("cannot read workspace file".to_owned()))?;
            if bytes.len() > MAX || bytes.contains(&0) {
                return Err(ApiError(
                    "editor requires a UTF-8 text file up to 2 MiB".to_owned(),
                ));
            }
            String::from_utf8(bytes).map_err(|_| ApiError("editor requires valid UTF-8".to_owned()))
        })
        .await
        .map_err(|_| ApiError("workspace read failed".to_owned()))??
    } else {
        state
            .runtime
            .read_workspace_file(&workspace, &query.path)
            .map_err(ApiError::from)?
    };
    let revision = format!("{:x}", sha2::Sha256::digest(contents.as_bytes()));
    Ok(Json(serde_json::json!({
        "path": query.path,
        "contents": contents,
        "revision": revision,
    })))
}

async fn list_artifacts(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<TaskQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = query.session.as_deref().map(SessionId::parse).transpose()?;
    let rows = state
        .runtime
        .list_artifacts(session_id.as_ref())
        .map_err(ApiError::from)?;
    let rows = rows
        .into_iter()
        .filter(|row| ensure_session(&state, &headers, &row.session_id).is_ok())
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({
        "artifacts": rows.into_iter().map(|row| serde_json::json!({
            "id": row.id.to_string(),
            "session_id": row.session_id.to_string(),
            "kind": row.kind,
            "path": row.path,
            "content": row.content.map(|text| {
                if text.len() > 2000 {
                    format!("{}…", &text[..2000])
                } else {
                    text
                }
            }),
            "created_at": row.created_at.to_rfc3339(),
        })).collect::<Vec<_>>(),
    })))
}

async fn cancel_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_session(&state, &headers, &SessionId::parse(&id)?)?;
    let found = state
        .cancels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&id)
        .cloned();
    if let Some(token) = found {
        token.cancel();
        Ok(Json(serde_json::json!({ "cancelled": id })))
    } else {
        Err(ApiError("no running turn for this session".to_owned()))
    }
}

async fn usage(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<TaskQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user = current_user(&state, &headers)?;
    let session_id = query.session.as_deref().map(SessionId::parse).transpose()?;
    if let Some(id) = &session_id {
        if let Some(user) = user.as_ref() {
            match state.runtime.session_user_id(id).map_err(ApiError::from)? {
                Some(owner) if owner != user.id => return Err(ApiError::forbidden()),
                None if state.require_auth => return Err(ApiError::forbidden()),
                _ => {}
            }
        }
        ensure_session(&state, &headers, id)?;
    } else if state.require_auth {
        return Err(ApiError("session query is required".to_owned()));
    }
    let totals = state
        .runtime
        .usage(session_id.as_ref())
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "input_tokens": totals.input_tokens,
        "output_tokens": totals.output_tokens,
        "cached_tokens": totals.cached_tokens,
    })))
}

const MAX_USAGE_ACTIVITY_ROWS: usize = 100_000;

#[derive(Deserialize)]
struct UsageActivityQuery {
    limit: Option<usize>,
}

#[derive(Serialize)]
struct UsageSampleJson {
    day: String,
    model: String,
    session_id: String,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
}

#[derive(Serialize)]
struct SessionSpanJson {
    id: String,
    created_at: String,
    updated_at: String,
}

async fn usage_activity(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<UsageActivityQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user = current_user(&state, &headers)?;
    let limit = query
        .limit
        .unwrap_or(MAX_USAGE_ACTIVITY_ROWS)
        .clamp(1, MAX_USAGE_ACTIVITY_ROWS);
    let activity = state
        .runtime
        .usage_activity_for_user(user.as_ref().map(|user| user.id.as_str()), limit + 1)
        .map_err(ApiError::from)?;
    let truncated = activity.samples.len() > limit || activity.sessions.len() > limit;
    if truncated {
        return Err(ApiError::payload_too_large(format!(
            "usage activity exceeds the requested {limit} row limit"
        )));
    }
    let samples = activity
        .samples
        .into_iter()
        .map(|sample| UsageSampleJson {
            day: sample.day.to_string(),
            model: sample.model,
            session_id: sample.session_id,
            input_tokens: sample.input_tokens,
            output_tokens: sample.output_tokens,
            cached_tokens: sample.cached_tokens,
        })
        .collect::<Vec<_>>();
    let sessions = activity
        .sessions
        .into_iter()
        .map(|session| SessionSpanJson {
            id: session.id,
            created_at: session.created_at.to_rfc3339(),
            updated_at: session.updated_at.to_rfc3339(),
        })
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({
        "truncated": false,
        "samples": samples,
        "sessions": sessions,
    })))
}

async fn plugins(State(state): State<AppState>) -> Json<serde_json::Value> {
    let plugins = state.runtime.list_plugins(&state.workspace);
    Json(serde_json::json!({
        "plugins": plugins.iter().map(|plugin| plugin.name.clone()).collect::<Vec<_>>(),
    }))
}

async fn tui_preferences(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(serde_json::json!({
        "reduce_motion": state.runtime.tui_reduce_motion().map_err(ApiError::from)?,
        "message_roles": state.runtime.tui_message_roles().map_err(ApiError::from)?,
        "onboarding_version": state.runtime.tui_onboarding_version().map_err(ApiError::from)?,
    })))
}

#[derive(Deserialize)]
struct SessionEditorWorkspaceBody {
    state: String,
}

fn validate_editor_workspace_state(state: &str) -> Result<(), ApiError> {
    if state.len() > 128 * 1024 {
        return Err(ApiError(
            "editor workspace state exceeds 128 KiB".to_owned(),
        ));
    }
    let value: serde_json::Value = serde_json::from_str(state)
        .map_err(|_| ApiError("editor workspace state must be valid JSON".to_owned()))?;
    if value["version"].as_u64() != Some(1) {
        return Err(ApiError(
            "unsupported editor workspace state version".to_owned(),
        ));
    }
    let safe_relative = |value: &serde_json::Value| {
        let path = std::path::Path::new(value.as_str()?);
        (!path.as_os_str().is_empty()
            && !path.is_absolute()
            && path
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_)))
            && !path
                .components()
                .any(|component| component.as_os_str() == ".git"))
        .then_some(())
    };
    if let Some(active) = value.get("active").filter(|active| !active.is_null())
        && safe_relative(active).is_none()
    {
        return Err(ApiError(
            "editor workspace active path is invalid".to_owned(),
        ));
    }
    if let Some(documents) = value.get("documents") {
        let Some(documents) = documents.as_array() else {
            return Err(ApiError(
                "editor workspace documents must be an array".to_owned(),
            ));
        };
        if documents.len() > 64 {
            return Err(ApiError(
                "editor workspace has more than 64 documents".to_owned(),
            ));
        }
        if documents
            .iter()
            .any(|document| safe_relative(&document["path"]).is_none())
        {
            return Err(ApiError(
                "editor workspace document path is invalid".to_owned(),
            ));
        }
    }
    Ok(())
}

async fn session_editor_workspace(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = SessionId::parse(&id)?;
    ensure_session(&state, &headers, &id)?;
    let key = format!("daemon-session:{}", id.as_str());
    let stored = state
        .runtime
        .tui_editor_workspace(&key)
        .map_err(ApiError::from)?;
    if let Some(value) = stored.as_deref() {
        validate_editor_workspace_state(value)?;
    }
    Ok(Json(serde_json::json!({"state":stored})))
}

async fn update_session_editor_workspace(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SessionEditorWorkspaceBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = SessionId::parse(&id)?;
    ensure_session(&state, &headers, &id)?;
    validate_editor_workspace_state(&body.state)?;
    let key = format!("daemon-session:{}", id.as_str());
    state
        .runtime
        .set_tui_editor_workspace(&key, &body.state)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"saved":true,"session_id":id})))
}

#[derive(Deserialize)]
struct TuiPreferencesBody {
    reduce_motion: Option<bool>,
    message_roles: Option<bool>,
    onboarding_version: Option<u32>,
}

async fn update_tui_preferences(
    State(state): State<AppState>,
    Json(body): Json<TuiPreferencesBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(enabled) = body.reduce_motion {
        state
            .runtime
            .set_tui_reduce_motion(enabled)
            .map_err(ApiError::from)?;
    }
    if let Some(enabled) = body.message_roles {
        state
            .runtime
            .set_tui_message_roles(enabled)
            .map_err(ApiError::from)?;
    }
    if let Some(version) = body.onboarding_version {
        state
            .runtime
            .complete_tui_onboarding(version)
            .map_err(ApiError::from)?;
    }
    tui_preferences(State(state)).await
}

async fn settings(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Json<serde_json::Value> {
    let plugins = state.runtime.list_plugins(&state.workspace);
    // Logged-in PassPort users default to the PassPort provider (`blora`).
    let logged_in = current_user(&state, &headers).ok().flatten().is_some();
    let default_provider = if logged_in {
        blora_model::PASSPORT_MODEL_NAME.to_owned()
    } else {
        std::env::var("BLORA_PROVIDER").unwrap_or_else(|_| "openai".to_owned())
    };
    let has_api_key = logged_in
        || std::env::var("BLORA_API_KEY").is_ok()
        || std::env::var("OPENAI_API_KEY").is_ok()
        || std::env::var("ANTHROPIC_API_KEY").is_ok()
        || std::env::var("GEMINI_API_KEY").is_ok();
    Json(serde_json::json!({
        "provider": default_provider,
        "provider_display": if logged_in {
            blora_model::PASSPORT_PROVIDER_DISPLAY_NAME.to_owned()
        } else {
            default_provider.clone()
        },
        "model": std::env::var("BLORA_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_owned()),
        "has_api_key": has_api_key,
        "mcp": std::env::var("BLORA_MCP_COMMAND").is_ok(),
        "worktree": std::env::var("BLORA_WORKTREE").is_ok(),
        "exec": std::env::var("BLORA_EXEC").unwrap_or_else(|_| "local".to_owned()),
        "max_tokens": std::env::var("BLORA_MAX_TOKENS").ok(),
        "gateway": state.require_auth,
        "remote_configured": std::env::var_os("BLORA_REMOTE").is_some(),
        "plugins": plugins.iter().map(|plugin| plugin.name.clone()).collect::<Vec<_>>(),
    }))
}

fn bearer_token(headers: &HttpHeaderMap) -> String {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned()
}

fn current_user(
    state: &AppState,
    headers: &HttpHeaderMap,
) -> Result<Option<blora_storage::UserRecord>, ApiError> {
    if state.require_auth {
        let token = bearer_token(headers);
        if token.is_empty() {
            return Err(ApiError::unauthorized());
        }
        let user = state
            .runtime
            .user_by_token(&token)
            .map_err(ApiError::from)?
            .ok_or_else(ApiError::unauthorized)?;
        return Ok(Some(user));
    }
    if state.passport.is_some() && cookie_value(headers, "blora_passport_user").is_some() {
        let username =
            passport_session_username(state, headers).ok_or_else(ApiError::unauthorized)?;
        let user = state
            .runtime
            .user_by_passport_username(&username)
            .map_err(ApiError::from)?
            .ok_or_else(ApiError::unauthorized)?;
        return Ok(Some(user));
    }

    Ok(None)
}

fn ensure_session(
    state: &AppState,
    headers: &HttpHeaderMap,
    session_id: &SessionId,
) -> Result<(), ApiError> {
    workbench::session_workspace(state, session_id)?;
    let Some(user) = current_user(state, headers)? else {
        return Ok(());
    };
    match state
        .runtime
        .session_user_id(session_id)
        .map_err(ApiError::from)?
    {
        Some(owner) if owner != user.id => Err(ApiError::forbidden()),
        None if state.require_auth => Err(ApiError::forbidden()),
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
struct LoginBody {
    token: String,
}

async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user = state
        .runtime
        .user_by_token(&body.token)
        .map_err(ApiError::from)?
        .ok_or_else(ApiError::unauthorized)?;
    Ok(Json(
        serde_json::json!({"ok": true, "id": user.id, "name": user.name}),
    ))
}

async fn marketplace() -> Result<Json<serde_json::Value>, ApiError> {
    let market = blora_runtime::load_index().map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "name": market.name,
        "plugins": market.plugins.iter().map(|plugin| serde_json::json!({
            "name": plugin.name,
            "description": plugin.description,
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct InstallBody {
    name: String,
}

async fn install_market_plugin(
    State(state): State<AppState>,
    Json(body): Json<InstallBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.require_auth {
        return Err(ApiError::forbidden());
    }
    let path =
        blora_runtime::install_plugin(&state.workspace, &body.name).map_err(ApiError::from)?;
    Ok(Json(
        serde_json::json!({"installed": body.name, "path": path.display().to_string()}),
    ))
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Response {
    ws.on_upgrade(move |socket| ws_loop(socket, state, headers))
}

async fn ws_loop(mut socket: WebSocket, state: AppState, headers: HttpHeaderMap) {
    while let Some(Ok(message)) = socket.recv().await {
        let Message::Text(text) = message else {
            continue;
        };
        let value: serde_json::Value =
            serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
        let op = value
            .get("op")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let reply = match op {
            "cancel" => {
                if let Some(id) = value.get("session_id").and_then(serde_json::Value::as_str) {
                    let authorized = SessionId::parse(id)
                        .ok()
                        .is_some_and(|id| ensure_session(&state, &headers, &id).is_ok());
                    if !authorized {
                        let _ = socket
                            .send(Message::Text(
                                serde_json::json!({"error":"forbidden"}).to_string().into(),
                            ))
                            .await;
                        continue;
                    }
                    if let Some(token) = state
                        .cancels
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(id)
                    {
                        token.cancel();
                    }
                }
                serde_json::json!({"ok": true, "op": "cancel"})
            }
            "approve" => {
                let id = value
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let allow = value
                    .get("allow")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let authorized = state
                    .runtime
                    .pending_approvals_all()
                    .ok()
                    .and_then(|rows| rows.into_iter().find(|row| row.id.as_str() == id))
                    .is_some_and(|row| ensure_session(&state, &headers, &row.session_id).is_ok());
                if !authorized {
                    let _ = socket
                        .send(Message::Text(
                            serde_json::json!({"error":"forbidden"}).to_string().into(),
                        ))
                        .await;
                    continue;
                }
                let runtime = state.runtime.clone();
                let parsed = blora_types::ApprovalId::parse(id);
                let result = tokio::task::spawn_blocking(move || {
                    parsed
                        .ok()
                        .and_then(|id| runtime.resolve_approval(&id, allow).ok())
                })
                .await;
                serde_json::json!({"ok": result.ok().flatten().is_some(), "op": "approve"})
            }
            _ => serde_json::json!({"error": format!("unknown op {op}")}),
        };
        if socket
            .send(Message::Text(reply.to_string().into()))
            .await
            .is_err()
        {
            break;
        }
    }
}

struct ApiError(String);

impl ApiError {
    fn payload_too_large(message: impl Into<String>) -> Self {
        Self(format!("payload_too_large: {}", message.into()))
    }

    fn not_found(message: &str) -> Self {
        Self(format!("not_found: {message}"))
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self(format!("conflict: {}", message.into()))
    }

    fn unauthorized() -> Self {
        Self("unauthorized".to_owned())
    }

    fn forbidden() -> Self {
        Self("forbidden".to_owned())
    }
}

impl From<blora_types::BloraError> for ApiError {
    fn from(value: blora_types::BloraError) -> Self {
        Self(value.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.0.as_str() {
            "unauthorized" => StatusCode::UNAUTHORIZED,
            "forbidden" => StatusCode::FORBIDDEN,
            message if message.starts_with("not_found:") => StatusCode::NOT_FOUND,
            message if message.starts_with("conflict:") => StatusCode::CONFLICT,
            message if message.starts_with("payload_too_large:") => StatusCode::PAYLOAD_TOO_LARGE,
            _ => StatusCode::BAD_REQUEST,
        };
        (status, self.0).into_response()
    }
}

#[cfg(test)]
#[path = "server/tests.rs"]
mod tests;
