// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Local HTTP API. The Web UI only talks to this surface.

mod sdk;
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
use axum::response::{Html, IntoResponse, Response};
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

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const APP_JS: &str = include_str!("../../../web/app.js");
const ONBOARDING_JS: &str = include_str!("../../../web/onboarding.js");
const IMAGINE_JS: &str = include_str!("../../../web/imagine.js");
const APP_CSS: &str = include_str!("../../../web/app.css");
const THINKING_ORBS_ENGINE: &str = include_str!("../../../web/vendor/thinking-orbs.engine.js");
const THINKING_ORBS_HOST: &str = include_str!("../../../web/thinking-orbs-host.js");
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

#[derive(Serialize)]
struct SessionListItem {
    id: String,
    title: Option<String>,
    workspace_path: String,
    mode: String,
    status: String,
    updated_at: String,
    last_sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_status: Option<String>,
}

#[derive(Serialize)]
struct ToolCallDetail {
    name: String,
    status: String,
}

#[derive(Serialize)]
struct SessionJson {
    run_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    interrupted_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_replacement_request_id: Option<String>,
    harness: blora_types::HarnessKind,
    provider: Option<String>,
    model: Option<String>,
    external_model: Option<String>,
    external_sessions: serde_json::Value,
    id: String,
    title: Option<String>,
    workspace_path: String,
    mode: String,
    status: String,
    last_sequence: u64,
    input_tokens: u64,
    output_tokens: u64,
    permission_mode: Option<String>,
    shell_cwd: Option<String>,
    plan: Vec<PlanStepJson>,
    plan_note: Option<String>,
    structured_output: Option<Value>,
    compaction_count: u32,
    pending_input: Option<blora_session::PendingInput>,
    transcript: Vec<TranscriptJson>,
    tasks: Vec<TaskJson>,
    subagents: Vec<SubagentJson>,
}

#[derive(Serialize)]
struct PlanStepJson {
    title: String,
    status: String,
}

#[derive(Serialize)]
struct TranscriptJson {
    kind: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<TranscriptDetail>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<blora_content::AttachmentRef>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TranscriptDetail {
    Tools {
        calls: Vec<ToolCallDetail>,
    },
    Question {
        options: Vec<String>,
        status: String,
    },
}

#[derive(Serialize)]
struct TaskJson {
    id: String,
    title: String,
    status: String,
    session_id: String,
    attempt: u32,
    cron: Option<String>,
}

#[derive(Serialize)]
struct SubagentJson {
    id: String,
    role: String,
    status: String,
    summary: Option<String>,
    child_session_id: Option<String>,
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
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/imagine.js", get(imagine_js))
        .route("/app.css", get(app_css))
        .route("/thinking-orbs-host.js", get(thinking_orbs_host))
        .route("/vendor/thinking-orbs.engine.js", get(thinking_orbs_engine))
        .route("/vendor/{*path}", get(vendor_asset))
        .route("/favicon.svg", get(favicon))
        .route("/favicon.ico", get(favicon))
        .route("/auth/start", get(passport_start))
        .route("/api/auth/url", get(passport_url))
        .route("/api/auth/device", get(passport_device))
        .route("/api/auth/device/poll", post(passport_device_poll))
        .route("/api/auth/device/cancel", post(passport_device_cancel))
        .route("/onboarding.js", get(|| async { js(ONBOARDING_JS) }))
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

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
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

async fn app_js() -> Response {
    js(APP_JS)
}

async fn imagine_js() -> Response {
    js(IMAGINE_JS)
}

async fn app_css() -> Response {
    css(APP_CSS)
}

async fn thinking_orbs_engine() -> Response {
    js(THINKING_ORBS_ENGINE)
}

async fn thinking_orbs_host() -> Response {
    js(THINKING_ORBS_HOST)
}

async fn vendor_asset(Path(path): Path<String>) -> Response {
    let Some(body) = resolve_vendor(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if path.ends_with(".css") {
        css(body)
    } else {
        js(body)
    }
}

const FAVICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="8" fill="#9f5964"/><text x="16" y="22" text-anchor="middle" font-size="14" font-family="system-ui,sans-serif" fill="#faf7f8">BA</text></svg>"##;

async fn favicon() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/svg+xml; charset=utf-8"),
    );
    (headers, FAVICON_SVG).into_response()
}

mod vendor_assets {
    include!(concat!(env!("OUT_DIR"), "/vendor_assets.rs"));
}

fn resolve_vendor(request: &str) -> Option<&'static str> {
    let request = request.trim_start_matches('/');
    if request.is_empty() {
        return None;
    }
    let path = FsPath::new(request);
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::Prefix(_) | Component::RootDir
        )
    }) {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    if !matches!(ext, "css" | "js") {
        return None;
    }
    let relative = request;
    vendor_assets::VENDOR_ASSETS
        .iter()
        .find_map(|(path, contents)| (*path == relative).then_some(*contents))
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

fn task_json(task: blora_storage::TaskRecord) -> TaskJson {
    TaskJson {
        id: task.id.to_string(),
        title: task.title,
        status: task.status.as_str().to_owned(),
        session_id: task.session_id.to_string(),
        attempt: task.attempt,
        cron: task.cron,
    }
}

/// Imagine gallery reads image paths and failures, not the coding-tool summary.
fn imagine_tool_text(group: &[&blora_session::TranscriptItem]) -> String {
    let mut lines = Vec::new();
    for item in group {
        let blora_session::TranscriptItem::Tool {
            name,
            status,
            output,
            ..
        } = item
        else {
            continue;
        };
        if status == "failed" || status == "error" {
            lines.push(
                output
                    .clone()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| format!("{name} 失败")),
            );
            continue;
        }
        if let Some(output) = output {
            for line in output.lines() {
                if line.contains(".blora/images/") {
                    lines.push(line.trim().to_owned());
                }
            }
        }
    }
    if lines.is_empty() {
        blora_session::summarize_tool_run(group, false)
    } else {
        lines.join("\n")
    }
}

fn to_json(state: &AppState, id: &SessionId) -> Result<SessionJson, ApiError> {
    let projection = state.runtime.show_session(id).map_err(ApiError::from)?;
    let session = projection
        .session
        .ok_or_else(|| ApiError("session missing".to_owned()))?;
    let requests = state
        .daemon_mode
        .then(|| state.runtime.list_run_requests(id))
        .transpose()
        .map_err(ApiError::from)?;
    let latest_request = requests.as_ref().and_then(|items| items.last());
    let interrupted_request_id = if let Some(requests) = requests.as_ref() {
        let latest_unassociated = latest_request
            .filter(|request| request.status == "interrupted" && request.run_id.is_none());
        latest_unassociated
            .or_else(|| {
                projection.runs.last().and_then(|run| {
                    requests.iter().find(|request| {
                        request.status == "interrupted"
                            && request.run_id.as_deref() == Some(run.id.as_str())
                    })
                })
            })
            .or_else(|| latest_request.filter(|request| request.status == "interrupted"))
            .map(|request| request.request_id.clone())
    } else {
        None
    };
    let recovery_replacement_request_id = if let Some(request_id) = interrupted_request_id.as_ref()
    {
        state
            .runtime
            .events(id)
            .map_err(ApiError::from)?
            .into_iter()
            .rev()
            .find(|event| {
                event.event_type == "run.recovery.acknowledged"
                    && event.payload["request_id"] == *request_id
            })
            .and_then(|event| {
                event.payload["replacement_request_id"]
                    .as_str()
                    .map(str::to_owned)
            })
    } else {
        None
    };
    let run_status = if interrupted_request_id.is_some() {
        Some("interrupted".to_owned())
    } else {
        projection
            .runs
            .last()
            .map(|run| run.status.as_str().to_owned())
    };
    Ok(SessionJson {
        run_status,
        interrupted_request_id,
        recovery_replacement_request_id,
        harness: projection.harness,
        provider: projection.provider.clone(),
        model: projection.model.clone(),
        external_model: projection.external_model.clone(),
        external_sessions: serde_json::to_value(&projection.external_sessions)
            .map_err(|err| ApiError(err.to_string()))?,
        id: session.id.to_string(),
        title: session.title,
        workspace_path: session.workspace_path,
        mode: session.mode.as_str().to_owned(),
        status: session.status.as_str().to_owned(),
        last_sequence: projection.last_sequence,
        input_tokens: projection.input_tokens,
        output_tokens: projection.output_tokens,
        permission_mode: projection.permission_mode.clone(),
        shell_cwd: projection.shell_cwd.clone(),
        plan: projection
            .plan
            .iter()
            .map(|step| PlanStepJson {
                title: step.title.clone(),
                status: step.status.clone(),
            })
            .collect(),
        plan_note: projection.plan_note.clone(),
        structured_output: projection.structured_output.clone(),
        compaction_count: projection.compaction_count,
        pending_input: projection.pending_input.clone(),
        transcript: {
            let items = projection.transcript;
            let mut out = Vec::new();
            let mut index = 0usize;
            while index < items.len() {
                if matches!(items[index], TranscriptItem::Tool { .. }) {
                    let start = index;
                    index += 1;
                    while index < items.len() && matches!(items[index], TranscriptItem::Tool { .. })
                    {
                        index += 1;
                    }
                    let group: Vec<&TranscriptItem> = items[start..index].iter().collect();
                    let calls = group
                        .iter()
                        .filter_map(|item| match item {
                            TranscriptItem::Tool { name, status, .. } => Some(ToolCallDetail {
                                name: name.clone(),
                                status: status.clone(),
                            }),
                            _ => None,
                        })
                        .collect();
                    out.push(TranscriptJson {
                        kind: "tools".to_owned(),
                        text: if session.mode == Mode::Imagine {
                            imagine_tool_text(&group)
                        } else {
                            blora_session::summarize_tool_run(&group, false)
                        },
                        details: Some(TranscriptDetail::Tools { calls }),
                        attachments: group
                            .iter()
                            .filter_map(|item| match item {
                                TranscriptItem::Tool { attachments, .. } => {
                                    Some(attachments.clone())
                                }
                                _ => None,
                            })
                            .flatten()
                            .collect(),
                    });
                    continue;
                }
                out.push(match &items[index] {
                    TranscriptItem::User {
                        text, attachments, ..
                    } => TranscriptJson {
                        kind: "user".to_owned(),
                        text: text.clone(),
                        attachments: attachments.clone(),
                        details: None,
                    },
                    TranscriptItem::Assistant { text, .. } => TranscriptJson {
                        kind: "assistant".to_owned(),
                        text: text.clone(),
                        attachments: Vec::new(),
                        details: None,
                    },
                    TranscriptItem::Tool { .. } => unreachable!(),
                    TranscriptItem::System { summary, .. } => TranscriptJson {
                        kind: "system".to_owned(),
                        text: summary.clone(),
                        attachments: Vec::new(),
                        details: None,
                    },
                    TranscriptItem::Reasoning { text, .. } => TranscriptJson {
                        kind: "reasoning".to_owned(),
                        text: text.clone(),
                        attachments: Vec::new(),
                        details: None,
                    },
                    TranscriptItem::Question {
                        question,
                        answer,
                        options,
                        status,
                        ..
                    } => TranscriptJson {
                        kind: format!("question.{status}"),
                        text: match answer {
                            Some(answer) => format!("{question}\n→ {answer}"),
                            None => question.clone(),
                        },
                        attachments: Vec::new(),
                        details: Some(TranscriptDetail::Question {
                            options: options.clone(),
                            status: status.clone(),
                        }),
                    },
                    TranscriptItem::Routing {
                        from_provider,
                        to_provider,
                        from_model,
                        to_model,
                        at,
                        ..
                    } => TranscriptJson {
                        kind: "routing".to_owned(),
                        text: format_routing_notice(
                            from_provider.as_deref(),
                            to_provider,
                            from_model.as_deref(),
                            to_model,
                            *at,
                        ),
                        attachments: Vec::new(),
                        details: None,
                    },
                });
                index += 1;
            }
            out
        },
        tasks: projection
            .tasks
            .into_iter()
            .map(|task| TaskJson {
                id: task.id.to_string(),
                title: task.title,
                status: task.status.as_str().to_owned(),
                session_id: id.to_string(),
                attempt: 0,
                cron: None,
            })
            .collect(),
        subagents: projection
            .subagents
            .into_iter()
            .map(|agent| SubagentJson {
                id: agent.id.to_string(),
                role: agent.role,
                status: agent.status,
                summary: agent.summary,
                child_session_id: agent.child_session_id.map(|value| value.to_string()),
            })
            .collect(),
    })
}

fn format_routing_notice(
    from_provider: Option<&str>,
    to_provider: &str,
    from_model: Option<&str>,
    to_model: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> String {
    format!(
        "{}  {}",
        relative_zh(at, chrono::Utc::now()),
        format_routing_switch(from_provider, to_provider, from_model, to_model)
    )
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

fn css(body: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/css; charset=utf-8"),
    );
    (headers, body).into_response()
}

fn js(body: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    (headers, body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_map_cleanup_removes_session_after_panic() {
        let map = Arc::new(Mutex::new(HashMap::new()));
        map.lock()
            .unwrap()
            .insert("ses_panic".to_owned(), CancelToken::new());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe({
            let map = map.clone();
            move || {
                let _cleanup = CancelMapCleanup {
                    map,
                    id: "ses_panic".to_owned(),
                };
                panic!("simulated run task panic");
            }
        }));
        assert!(result.is_err());
        assert!(!map.lock().unwrap().contains_key("ses_panic"));
    }

    #[derive(Clone, Default)]
    struct MockOAuth {
        issued: Arc<std::sync::atomic::AtomicUsize>,
        calls: Arc<Mutex<Vec<String>>>,
        replies: Arc<Mutex<HashMap<String, Vec<serde_json::Value>>>>,
        gate: Arc<tokio::sync::Notify>,
        entered: Arc<tokio::sync::Notify>,
        blocked: Arc<std::sync::atomic::AtomicBool>,
    }

    async fn mock_device(State(mock): State<MockOAuth>) -> Json<serde_json::Value> {
        let n = mock
            .issued
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Json(
            serde_json::json!({"device_code":format!("dc{n}"),"user_code":format!("USER{n}"),
            "verification_uri":"https://passport.example/verify","expires_in":600,"interval":1}),
        )
    }

    async fn mock_token(State(mock): State<MockOAuth>, body: String) -> Response {
        assert!(body.contains("client_id=test") && body.contains("client_secret=secret"));
        let code = body
            .split('&')
            .find_map(|part| part.strip_prefix("device_code="))
            .unwrap()
            .to_owned();
        mock.calls.lock().unwrap().push(code.clone());
        if mock.blocked.load(std::sync::atomic::Ordering::SeqCst) {
            mock.entered.notify_one();
            mock.gate.notified().await;
        }
        let value = mock
            .replies
            .lock()
            .unwrap()
            .get_mut(&code)
            .and_then(|rows| {
                if rows.is_empty() {
                    None
                } else {
                    Some(rows.remove(0))
                }
            })
            .unwrap_or_else(|| serde_json::json!({"error":"authorization_pending"}));
        let status = if value.get("error").is_some() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::OK
        };
        (status, Json(value)).into_response()
    }

    async fn mock_user(headers: HttpHeaderMap) -> Json<serde_json::Value> {
        assert_eq!(
            headers.get(header::AUTHORIZATION).unwrap(),
            "Bearer access-test"
        );
        Json(
            serde_json::json!({"username":"alice","nickname":"Alice","email":"alice@example.test"}),
        )
    }

    struct OAuthHarness {
        _dir: tempfile::TempDir,
        state: AppState,
        mock: MockOAuth,
        base: String,
        servers: Vec<tokio::task::JoinHandle<()>>,
    }

    impl Drop for OAuthHarness {
        fn drop(&mut self) {
            for server in &self.servers {
                server.abort();
            }
        }
    }

    impl OAuthHarness {
        async fn with_state(state: AppState) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let router = app(state.clone());
            let server = tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            Self {
                _dir: dir,
                state,
                mock: MockOAuth::default(),
                base,
                servers: vec![server],
            }
        }

        async fn new(require_auth: bool) -> Self {
            let mock = MockOAuth::default();
            let oauth = Router::new()
                .route("/oauth/device/code", post(mock_device))
                .route("/oauth/token", post(mock_token))
                .route("/oauth/userinfo", get(mock_user))
                .with_state(mock.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let oauth_base = format!("http://{}", listener.local_addr().unwrap());
            let oauth_server = tokio::spawn(async move {
                axum::serve(listener, oauth).await.unwrap();
            });
            let dir = tempfile::tempdir().unwrap();
            let runtime = Arc::new(Runtime::new(
                blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap(),
            ));
            let state = AppState {
                runtime,
                workspace: dir.path().to_path_buf(),
                cancels: Arc::new(Mutex::new(HashMap::new())),
                require_auth,
                passport: Some(PassportConfig::new("test", "secret", oauth_base).unwrap()),
                device_attempts: Arc::new(Mutex::new(HashMap::new())),
                passport_sessions: Arc::new(Mutex::new(HashMap::new())),
                clients: Arc::new(Mutex::new(HashMap::new())),
                run_admission: Arc::new(Mutex::new(())),
                shutdown: None,
                control_token: None,
                daemon_mode: false,
                stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            };
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let router = app(state.clone());
            let server = tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            Self {
                _dir: dir,
                state,
                mock,
                base,
                servers: vec![oauth_server, server],
            }
        }

        async fn control_json_request(
            &self,
            path: &str,
            token: &str,
            body: serde_json::Value,
        ) -> (u16, String) {
            let url = format!("{}{path}", self.base);
            let token = token.to_owned();
            tokio::task::spawn_blocking(move || {
                let response = match ureq::post(&url)
                    .set("X-Blora-Daemon-Control", &token)
                    .send_json(body)
                {
                    Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                    Err(error) => panic!("{error}"),
                };
                (response.status(), response.into_string().unwrap())
            })
            .await
            .unwrap()
        }

        async fn control_request(&self, path: &str, token: &str, post: bool) -> (u16, String) {
            let url = format!("{}{path}", self.base);
            let token = token.to_owned();
            tokio::task::spawn_blocking(move || {
                let request = if post {
                    ureq::post(&url)
                } else {
                    ureq::get(&url)
                }
                .set("X-Blora-Daemon-Control", &token);
                let response = match request.call() {
                    Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                    Err(error) => panic!("{error}"),
                };
                (response.status(), response.into_string().unwrap())
            })
            .await
            .unwrap()
        }

        async fn request(
            &self,
            path: &str,
            cookie: &str,
            body: Option<serde_json::Value>,
            bearer: &str,
        ) -> (u16, String, String) {
            let url = format!("{}{path}", self.base);
            let cookie = cookie.to_owned();
            let bearer = bearer.to_owned();
            tokio::task::spawn_blocking(move || {
                let mut request = if body.is_some() {
                    ureq::post(&url)
                } else {
                    ureq::get(&url)
                };
                if !cookie.is_empty() {
                    request = request.set("Cookie", &cookie);
                }
                if !bearer.is_empty() {
                    request = request.set("Authorization", &format!("Bearer {bearer}"));
                }
                let result = match body {
                    Some(body) => request
                        .set("Content-Type", "application/json")
                        .send_string(&body.to_string()),
                    None => request.call(),
                };
                let response = match result {
                    Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                    Err(err) => panic!("{err}"),
                };
                let status = response.status();
                let cookie = response.header("Set-Cookie").unwrap_or("").to_owned();
                (status, cookie, response.into_string().unwrap())
            })
            .await
            .unwrap()
        }

        async fn put_json(
            &self,
            path: &str,
            body: serde_json::Value,
            bearer: &str,
        ) -> (u16, String) {
            let url = format!("{}{path}", self.base);
            let bearer = bearer.to_owned();
            tokio::task::spawn_blocking(move || {
                let response = match ureq::put(&url)
                    .set("Content-Type", "application/json")
                    .set("Authorization", &format!("Bearer {bearer}"))
                    .send_string(&body.to_string())
                {
                    Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                    Err(error) => panic!("{error}"),
                };
                (response.status(), response.into_string().unwrap())
            })
            .await
            .unwrap()
        }

        async fn delete(&self, path: &str) -> (u16, String) {
            let url = format!("{}{path}", self.base);
            tokio::task::spawn_blocking(move || {
                let response = match ureq::request("DELETE", &url).call() {
                    Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                    Err(err) => panic!("{err}"),
                };
                let status = response.status();
                (status, response.into_string().unwrap())
            })
            .await
            .unwrap()
        }

        async fn start(&self, cookie: &str) -> (String, String) {
            let (status, cookie, body) = self.request("/api/auth/device", cookie, None, "").await;
            assert_eq!(status, 200, "{body}");
            assert!(cookie.contains("HttpOnly; SameSite=Strict"));
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert!(body.get("device_code").is_none());
            (
                body["attempt_id"].as_str().unwrap().to_owned(),
                cookie.split(';').next().unwrap().to_owned(),
            )
        }

        fn ready(&self, id: &str) {
            self.state
                .device_attempts
                .lock()
                .unwrap()
                .get_mut(id)
                .unwrap()
                .next_poll = std::time::Instant::now();
        }

        fn reply(&self, id: &str, value: serde_json::Value) {
            let attempts = self.state.device_attempts.lock().unwrap();
            let device = &attempts[id].device;
            let code = self
                .state
                .passport
                .as_ref()
                .unwrap()
                .device_code(device)
                .to_owned();
            self.mock
                .replies
                .lock()
                .unwrap()
                .entry(code)
                .or_default()
                .push(value);
        }

        async fn poll(&self, id: &str, cookie: &str) -> (u16, String, String) {
            self.request(
                "/api/auth/device/poll",
                cookie,
                Some(serde_json::json!({"attempt_id":id})),
                "",
            )
            .await
        }

        fn addr(&self) -> String {
            self.base
                .strip_prefix("http://")
                .expect("harness base is http")
                .to_owned()
        }

        /// Send a raw HTTP/1.1 request so tests control `Host` and `Origin`
        /// exactly; `ureq` always derives `Host` from the URL.
        async fn raw(&self, request: String) -> (u16, String) {
            let addr = self.addr();
            let text = tokio::task::spawn_blocking(move || {
                use std::io::{Read, Write};
                let mut stream = std::net::TcpStream::connect(&addr).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                stream.write_all(request.as_bytes()).unwrap();
                stream.flush().unwrap();
                let mut buf = Vec::new();
                let _ = stream.read_to_end(&mut buf);
                String::from_utf8_lossy(&buf).into_owned()
            })
            .await
            .unwrap();
            let status = text
                .split_whitespace()
                .nth(1)
                .and_then(|code| code.parse().ok())
                .unwrap_or(0);
            (status, text)
        }
    }

    #[test]
    fn loopback_host_detection() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:8787",
            "127.0.0.2:1",
            "localhost",
            "LOCALHOST:8787",
            "[::1]",
            "[::1]:8787",
        ] {
            assert!(host_is_loopback(host), "{host} should be loopback");
        }
        for host in [
            "",
            "evil.example",
            "evil.example:8787",
            "127.0.0.1.evil.example",
            "0.0.0.0:8787",
            "[::ffff:127.0.0.1]:8787",
        ] {
            assert!(!host_is_loopback(host), "{host} should not be loopback");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_user_rejects_dns_rebinding_host() {
        let h = OAuthHarness::new(false).await;
        let port = h.addr().rsplit(':').next().unwrap().to_owned();
        let (status, body) = h
            .raw(format!(
                "GET /api/sessions HTTP/1.1\r\nHost: evil.example:{port}\r\n\
                 Origin: http://evil.example:{port}\r\nConnection: close\r\n\r\n"
            ))
            .await;
        assert_eq!(status, 403, "{body}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_user_rejects_missing_host() {
        let h = OAuthHarness::new(false).await;
        // HTTP/1.0 permits an absent Host header; HTTP/1.1 would be rejected by
        // hyper before the middleware runs.
        let (status, body) = h
            .raw("GET /api/sessions HTTP/1.0\r\nConnection: close\r\n\r\n".to_owned())
            .await;
        assert_eq!(status, 403, "{body}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_user_accepts_loopback_hosts() {
        let h = OAuthHarness::new(false).await;
        let port = h.addr().rsplit(':').next().unwrap().to_owned();
        for host in [
            format!("127.0.0.1:{port}"),
            format!("localhost:{port}"),
            format!("[::1]:{port}"),
        ] {
            let (status, body) = h
                .raw(format!(
                    "GET /api/sessions HTTP/1.1\r\nHost: {host}\r\n\
                     Connection: close\r\n\r\n"
                ))
                .await;
            assert_eq!(status, 200, "{host}: {body}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_user_rejects_cross_origin_requests() {
        let h = OAuthHarness::new(false).await;
        let port = h.addr().rsplit(':').next().unwrap().to_owned();
        let (status, body) = h
            .raw(format!(
                "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                 Origin: http://evil.example\r\nConnection: close\r\n\r\n"
            ))
            .await;
        assert_eq!(status, 403, "{body}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_control_server_rejects_non_loopback_listener() {
        let Some(address) = std::net::UdpSocket::bind("0.0.0.0:0")
            .ok()
            .and_then(|socket| socket.local_addr().ok())
            .filter(|address| !address.ip().is_loopback())
        else {
            return;
        };
        let listener = match TcpListener::bind(address).await {
            Ok(listener) => listener,
            Err(_) => return,
        };
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(Runtime::new(
            blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap(),
        ));
        let error = serve_with_listener_and_control(
            runtime,
            listener,
            dir.path().to_path_buf(),
            false,
            std::future::pending(),
            "control-token".to_owned(),
            "test-instance".to_owned(),
        )
        .await
        .unwrap_err();
        assert!(error.contains("requires a loopback bind address"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_control_routes_require_token_and_stop_gracefully() {
        let h = OAuthHarness::new(false).await;
        let (status, _) = h.control_request("/daemon/status", "wrong", false).await;
        assert_eq!(status, 401);

        let (shutdown, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let state = AppState {
            runtime: h.state.runtime.clone(),
            workspace: h.state.workspace.clone(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: Some(shutdown.clone()),
            control_token: Some("private-test-token".to_owned()),
            daemon_mode: true,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let router = app(state);
        let response = daemon_status(State(h.state.clone()), HttpHeaderMap::new()).await;
        assert!(response.is_err());
        let unauthorized_stop = daemon_stop(
            State(h.state.clone()),
            HttpHeaderMap::new(),
            Json(DaemonStopBody {
                stop_running: false,
            }),
        )
        .await;
        assert!(unauthorized_stop.is_err());
        let authorized = HttpHeaderMap::from_iter([(
            "x-blora-daemon-control".parse().unwrap(),
            "private-test-token".parse().unwrap(),
        )]);
        let authorized_state = shutdown_test_state(
            h.state.runtime.clone(),
            &h.state.workspace,
            shutdown.clone(),
        );
        let active_cancel = CancelToken::new();
        authorized_state
            .cancels
            .lock()
            .unwrap()
            .insert("ses_active".to_owned(), active_cancel.clone());
        let rejected = daemon_stop(
            State(authorized_state.clone()),
            authorized.clone(),
            Json(DaemonStopBody {
                stop_running: false,
            }),
        )
        .await;
        assert!(rejected.is_err());
        assert!(!*shutdown_rx.borrow());
        let cleanup_cancels = authorized_state.cancels.clone();
        let cleanup_token = active_cancel.clone();
        tokio::spawn(async move {
            while !cleanup_token.is_cancelled() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            cleanup_cancels.lock().unwrap().remove("ses_active");
        });
        let accepted = daemon_stop(
            State(authorized_state.clone()),
            authorized,
            Json(DaemonStopBody { stop_running: true }),
        )
        .await;
        assert!(accepted.is_ok());
        assert!(active_cancel.is_cancelled());
        assert!(
            authorized_state
                .stopping
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        assert!(*shutdown_rx.borrow_and_update());
        let _ = router;
    }

    fn shutdown_test_state(
        runtime: Arc<Runtime>,
        workspace: &FsPath,
        shutdown: tokio::sync::watch::Sender<bool>,
    ) -> AppState {
        AppState {
            runtime,
            workspace: workspace.to_path_buf(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: Some(shutdown),
            control_token: Some("private-test-token".to_owned()),
            daemon_mode: true,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_stop_route_rejects_new_run_after_stopping_is_latched() {
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"stop-admission"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let session_id = created["id"].as_str().unwrap();
        let (shutdown, shutdown_rx) = tokio::sync::watch::channel(false);
        let mut state = shutdown_test_state(h.state.runtime.clone(), &h.state.workspace, shutdown);
        state.control_token = Some("stop-route-token".to_owned());
        let daemon_harness = OAuthHarness::with_state(state).await;
        let url = format!("{}/api/sessions/{session_id}/events", daemon_harness.base);
        let (ready, ready_rx) = tokio::sync::oneshot::channel();
        let stream = tokio::task::spawn_blocking(move || {
            use std::io::{BufRead, BufReader};
            let response = ureq::get(&url)
                .timeout(Duration::from_secs(10))
                .set("Authorization", "Bearer stop-route-token")
                .call()
                .unwrap();
            let mut reader = BufReader::new(response.into_reader());
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            assert!(line.contains("snapshot"));
            ready.send(()).unwrap();
            while reader.read_line(&mut line).unwrap() > 0 {
                line.clear();
            }
        });
        tokio::time::timeout(Duration::from_secs(3), ready_rx)
            .await
            .unwrap()
            .unwrap();
        let (stop_status, stop_body) = daemon_harness
            .control_json_request(
                "/daemon/stop",
                "stop-route-token",
                serde_json::json!({"stop_running":false}),
            )
            .await;
        assert_eq!(stop_status, 200, "{stop_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stop_body).unwrap()["stopping"],
            true
        );
        assert!(*shutdown_rx.borrow());
        tokio::time::timeout(Duration::from_secs(3), stream)
            .await
            .unwrap()
            .unwrap();
        let (run_status, _, run_body) = daemon_harness
            .request(
                &format!("/api/sessions/{session_id}/runs"),
                "",
                Some(serde_json::json!({
                    "request_id":"late-run",
                    "prompt":"must be rejected",
                    "mock":true
                })),
                "stop-route-token",
            )
            .await;
        assert_eq!(run_status, 409, "{run_body}");
        assert!(run_body.contains("daemon is stopping"));
        assert!(
            h.state
                .runtime
                .get_run_request(&SessionId::parse(session_id).unwrap(), "late-run")
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_picker_search_and_preview_http_endpoints_are_bounded_and_authorized() {
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"picker-session"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();
        let session_id = SessionId::parse(id).unwrap();
        for text in [
            "needle first result",
            "needle second result",
            "latest preview",
        ] {
            h.state
                .runtime
                .append_event(
                    &session_id,
                    None,
                    blora_events::KnownPayload::UserInput(blora_events::UserInput {
                        text: text.to_owned(),
                        ..blora_events::UserInput::default()
                    }),
                )
                .unwrap();
        }
        let (status, _, first_body) = h
            .request("/api/sessions/search?q=needle&limit=1", "", None, "")
            .await;
        assert_eq!(status, 200, "{first_body}");
        let first: serde_json::Value = serde_json::from_str(&first_body).unwrap();
        assert_eq!(first["hits"].as_array().unwrap().len(), 1);
        assert_eq!(first["hits"][0]["session_id"], id);
        assert!(first["next_cursor"].is_string());
        let cursor = first["next_cursor"].as_str().unwrap();
        let (status, _, second_body) = h
            .request(
                &format!("/api/sessions/search?q=needle&limit=1&cursor={cursor}"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(status, 200, "{second_body}");
        let second: serde_json::Value = serde_json::from_str(&second_body).unwrap();
        assert_eq!(second["hits"].as_array().unwrap().len(), 1);
        assert_ne!(first["hits"][0]["snippet"], second["hits"][0]["snippet"]);
        assert_eq!(
            h.request(
                &format!("/api/sessions/search?q=other&cursor={cursor}"),
                "",
                None,
                "",
            )
            .await
            .0,
            400
        );
        let (status, _, preview_body) = h
            .request(
                "/api/sessions/previews",
                "",
                Some(serde_json::json!({"ids":[id]})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{preview_body}");
        let previews: serde_json::Value = serde_json::from_str(&preview_body).unwrap();
        assert_eq!(previews["previews"][0]["id"], id);
        assert!(
            previews["previews"][0]["preview"]
                .as_str()
                .unwrap()
                .contains("latest preview")
        );
        assert_eq!(
            h.request(
                "/api/sessions/previews",
                "",
                Some(serde_json::json!({"ids":vec![id; 51]})),
                "",
            )
            .await
            .0,
            400
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_picker_search_and_previews_hide_other_users_sessions() {
        let h = OAuthHarness::new(true).await;
        let (owner, owner_token) = h.state.runtime.create_user("picker-owner").unwrap();
        let (other, other_token) = h.state.runtime.create_user("picker-other").unwrap();
        let hidden_session = h
            .state
            .runtime
            .create_session(CreateSession {
                title: Some("private picker hit".to_owned()),
                workspace_path: h.state.workspace.display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        h.state
            .runtime
            .set_session_user(&hidden_session, &other.id)
            .unwrap();
        h.state
            .runtime
            .append_event(
                &hidden_session,
                None,
                blora_events::KnownPayload::UserInput(blora_events::UserInput {
                    text: "private-only-picker-marker".to_owned(),
                    ..blora_events::UserInput::default()
                }),
            )
            .unwrap();
        let visible_session = h
            .state
            .runtime
            .create_session(CreateSession {
                title: Some("visible picker hit".to_owned()),
                workspace_path: h.state.workspace.display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        h.state
            .runtime
            .set_session_user(&visible_session, &owner.id)
            .unwrap();
        h.state
            .runtime
            .append_event(
                &visible_session,
                None,
                blora_events::KnownPayload::UserInput(blora_events::UserInput {
                    text: "visible-picker-marker".to_owned(),
                    ..blora_events::UserInput::default()
                }),
            )
            .unwrap();

        let (owner_status, _, owner_search) = h
            .request(
                "/api/sessions/search?q=picker-marker",
                "",
                None,
                &owner_token,
            )
            .await;
        assert_eq!(owner_status, 200, "{owner_search}");
        let owner_search: serde_json::Value = serde_json::from_str(&owner_search).unwrap();
        assert_eq!(owner_search["hits"].as_array().unwrap().len(), 1);
        assert_eq!(
            owner_search["hits"][0]["session_id"],
            visible_session.to_string()
        );

        let (other_status, _, other_search) = h
            .request(
                "/api/sessions/search?q=picker-marker",
                "",
                None,
                &other_token,
            )
            .await;
        assert_eq!(other_status, 200, "{other_search}");
        let other_search: serde_json::Value = serde_json::from_str(&other_search).unwrap();
        assert_eq!(other_search["hits"].as_array().unwrap().len(), 1);
        assert_eq!(
            other_search["hits"][0]["session_id"],
            hidden_session.to_string()
        );

        let (preview_status, _, previews_body) = h
            .request(
                "/api/sessions/previews",
                "",
                Some(serde_json::json!({"ids":[hidden_session]})),
                &owner_token,
            )
            .await;
        assert_eq!(preview_status, 200, "{previews_body}");
        let previews: serde_json::Value = serde_json::from_str(&previews_body).unwrap();
        assert!(previews["previews"].as_array().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_projection_marks_interrupted_ledger_run_without_rewriting_events() {
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"recovery-test"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let session_id = SessionId::parse(created["id"].as_str().unwrap()).unwrap();
        let run_id = h
            .state
            .runtime
            .run_mock(
                &session_id,
                "recovery probe",
                &CancelToken::new(),
                &blora_runtime::MockRunOptions::default(),
            )
            .unwrap();
        h.state
            .runtime
            .reserve_run_request(&session_id, "recover-req", "prompt-hash")
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                Some(&run_id),
                blora_events::KnownPayload::InputRequested(blora_events::InputRequested {
                    request_id: "pending-after-restart".to_owned(),
                    question: "Continue deployment?".to_owned(),
                    options: Vec::new(),
                    call_id: None,
                    questions: Vec::new(),
                }),
            )
            .unwrap();
        h.state
            .runtime
            .finish_run_request(
                &session_id,
                "recover-req",
                Some(run_id.as_str()),
                "interrupted",
            )
            .unwrap();

        let daemon_state = AppState {
            runtime: h.state.runtime.clone(),
            workspace: h.state.workspace.clone(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: Some("recovery-token".to_owned()),
            daemon_mode: true,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let daemon_json =
            to_json(&daemon_state, &session_id).unwrap_or_else(|err| panic!("{}", err.0));
        assert_eq!(daemon_json.run_status.as_deref(), Some("interrupted"));
        assert_eq!(
            daemon_json
                .pending_input
                .as_ref()
                .map(|input| input.request_id.as_str()),
            Some("pending-after-restart")
        );
        let daemon_harness = OAuthHarness::with_state(daemon_state).await;
        let (list_status, _, list_body) = daemon_harness
            .request("/api/sessions", "", None, "recovery-token")
            .await;
        assert_eq!(list_status, 200, "{list_body}");
        let listed: serde_json::Value = serde_json::from_str(&list_body).unwrap();
        assert_eq!(listed[0]["run_status"], "interrupted");
        let (answer_status, _, answer_body) = daemon_harness
            .request(
                &format!("/api/sessions/{session_id}/input"),
                "",
                Some(serde_json::json!({
                    "request_id":"pending-after-restart",
                    "answer":"yes"
                })),
                "recovery-token",
            )
            .await;
        assert_eq!(answer_status, 409, "{answer_body}");
        assert!(answer_body.contains("interrupted question cannot be answered"));
        let web_json = to_json(&h.state, &session_id).unwrap_or_else(|err| panic!("{}", err.0));
        assert_eq!(web_json.run_status.as_deref(), Some("completed"));
        assert!(h.state.runtime.last_sequence(&session_id).unwrap() > 0);

        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"recovery-before-run-created"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let pre_run_id = SessionId::parse(created["id"].as_str().unwrap()).unwrap();
        let old_run_id = h
            .state
            .runtime
            .run_mock(
                &pre_run_id,
                "completed before crash window",
                &CancelToken::new(),
                &blora_runtime::MockRunOptions::default(),
            )
            .unwrap();
        h.state
            .runtime
            .reserve_run_request(&pre_run_id, "old-completed-request", "old-hash")
            .unwrap();
        h.state
            .runtime
            .finish_run_request(
                &pre_run_id,
                "old-completed-request",
                Some(old_run_id.as_str()),
                "succeeded",
            )
            .unwrap();
        let sequence_before = h.state.runtime.last_sequence(&pre_run_id).unwrap();
        h.state
            .runtime
            .reserve_run_request(&pre_run_id, "registered-no-run-id", "private-hash")
            .unwrap();
        h.state.runtime.recover_interrupted_run_requests().unwrap();
        let pre_run_json =
            to_json(&daemon_harness.state, &pre_run_id).unwrap_or_else(|err| panic!("{}", err.0));
        assert_eq!(pre_run_json.run_status.as_deref(), Some("interrupted"));
        assert_eq!(
            h.state.runtime.last_sequence(&pre_run_id).unwrap(),
            sequence_before,
            "recovery must not append a synthetic run event"
        );
        let canonical_projection = h.state.runtime.show_session(&pre_run_id).unwrap();
        assert_eq!(canonical_projection.runs.len(), 1);
        assert_eq!(canonical_projection.runs[0].status.as_str(), "completed");
        let ledger = h
            .state
            .runtime
            .get_run_request(&pre_run_id, "registered-no-run-id")
            .unwrap()
            .unwrap();
        assert_eq!(ledger.status, "interrupted");
        assert_eq!(ledger.run_id, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupted_pending_approval_is_visible_but_cannot_be_resolved() {
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"approval-recovery"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let session_id = created["id"].as_str().unwrap().to_owned();
        let (accepted_status, _, accepted_body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs"),
                "",
                Some(serde_json::json!({
                    "request_id":"approval-recovery-request",
                    "prompt":"WRITE_FILE please",
                    "mock":true
                })),
                "",
            )
            .await;
        assert_eq!(accepted_status, 202, "{accepted_body}");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let approval = loop {
            let pending = h
                .state
                .runtime
                .pending_approvals(&SessionId::parse(&session_id).unwrap())
                .unwrap();
            if let Some(approval) = pending.into_iter().next() {
                break approval;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "approval was not requested"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(approval.status, "pending");
        h.state.runtime.recover_interrupted_run_requests().unwrap();
        let run_id = h
            .state
            .runtime
            .show_session(&approval.session_id)
            .unwrap()
            .runs
            .last()
            .unwrap()
            .id
            .to_string();
        h.state
            .runtime
            .finish_run_request(
                &approval.session_id,
                "approval-recovery-request",
                Some(&run_id),
                "interrupted",
            )
            .unwrap();

        let daemon_state = AppState {
            runtime: h.state.runtime.clone(),
            workspace: h.state.workspace.clone(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: Some("approval-recovery-token".to_owned()),
            daemon_mode: true,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let daemon_harness = OAuthHarness::with_state(daemon_state).await;
        let (list_status, _, list_body) = daemon_harness
            .request(
                &format!("/api/approvals?session={session_id}"),
                "",
                None,
                "approval-recovery-token",
            )
            .await;
        assert_eq!(list_status, 200, "{list_body}");
        let approvals: serde_json::Value = serde_json::from_str(&list_body).unwrap();
        assert_eq!(approvals.as_array().unwrap().len(), 1);
        assert_eq!(approvals[0]["status"], "pending");

        let (resolve_status, _, resolve_body) = daemon_harness
            .request(
                &format!("/api/approvals/{}/resolve", approval.id),
                "",
                Some(serde_json::json!({"allow":true})),
                "approval-recovery-token",
            )
            .await;
        assert_eq!(resolve_status, 409, "{resolve_body}");
        assert!(resolve_body.contains("cannot resume an interrupted run"));
        assert_eq!(
            h.state
                .runtime
                .pending_approvals(&approval.session_id)
                .unwrap()[0]
                .status,
            "pending"
        );
        let _ = h
            .request(
                &format!("/api/sessions/{session_id}/cancel"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_api_rejects_cross_origin_requests_even_with_bearer() {
        let h = OAuthHarness::new(false).await;
        let mut state = h.state.clone();
        state.daemon_mode = true;
        state.control_token = Some("origin-test-token".to_owned());
        let daemon_harness = OAuthHarness::with_state(state).await;
        let url = format!("{}/api/sessions", daemon_harness.base);
        let host = daemon_harness.base.trim_start_matches("http://").to_owned();
        let origin_request = |origin: String| {
            let url = url.clone();
            std::thread::spawn(move || {
                let response = match ureq::get(&url)
                    .set("Authorization", "Bearer origin-test-token")
                    .set("Origin", &origin)
                    .call()
                {
                    Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                    Err(error) => panic!("{error}"),
                };
                response.status()
            })
        };
        assert_eq!(
            tokio::task::spawn_blocking({
                let evil = origin_request("https://attacker.example".to_owned());
                move || evil.join().unwrap()
            })
            .await
            .unwrap(),
            403
        );
        assert_eq!(
            tokio::task::spawn_blocking({
                let same = origin_request(format!("http://{host}"));
                move || same.join().unwrap()
            })
            .await
            .unwrap(),
            200
        );
        let post_url = url.clone();
        let cross_origin_post = tokio::task::spawn_blocking(move || {
            match ureq::post(&post_url)
                .set("Authorization", "Bearer origin-test-token")
                .set("Origin", "https://attacker.example")
                .send_json(serde_json::json!({"title":"must-not-be-created"}))
            {
                Ok(response) => response.status(),
                Err(ureq::Error::Status(status, _)) => status,
                Err(error) => panic!("{error}"),
            }
        })
        .await
        .unwrap();
        assert_eq!(cross_origin_post, 403);
        assert!(h.state.runtime.list_sessions().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_cors_preflight_does_not_allow_cross_origin_api_access() {
        let h = OAuthHarness::new(false).await;
        let mut state = h.state.clone();
        state.daemon_mode = true;
        state.control_token = Some("cors-test-token".to_owned());
        let harness = OAuthHarness::with_state(state).await;
        let url = format!("{}/api/sessions", harness.base);
        let response = tokio::task::spawn_blocking(move || {
            let response = match ureq::request("OPTIONS", &url)
                .set("Origin", "https://attacker.example")
                .set("Access-Control-Request-Method", "GET")
                .set("Access-Control-Request-Headers", "authorization")
                .call()
            {
                Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                Err(error) => panic!("{error}"),
            };
            (
                response.status(),
                response
                    .header("Access-Control-Allow-Origin")
                    .map(str::to_owned),
                response
                    .header("Access-Control-Allow-Credentials")
                    .map(str::to_owned),
            )
        })
        .await
        .unwrap();
        assert_ne!(response.0, 200);
        assert!(response.1.is_none());
        assert!(response.2.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupted_pending_input_remains_visible_but_cannot_be_answered() {
        let h = OAuthHarness::new(false).await;
        let (_, _, body) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"question-recovery"})),
                "",
            )
            .await;
        let created: serde_json::Value = serde_json::from_str(&body).unwrap();
        let session_id = SessionId::parse(created["id"].as_str().unwrap()).unwrap();
        let run_id = RunId::generate();
        h.state
            .runtime
            .reserve_run_request(&session_id, "req_question_interrupted", "prompt-hash")
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                Some(&run_id),
                blora_events::KnownPayload::RunCreated(blora_events::RunCreated {
                    mode: Mode::Code,
                    model: Some("mock".to_owned()),
                    permission_mode: None,
                }),
            )
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                Some(&run_id),
                blora_events::KnownPayload::InputRequested(blora_events::InputRequested {
                    request_id: "ask_interrupted".to_owned(),
                    question: "Continue deployment?".to_owned(),
                    options: vec!["yes".to_owned(), "no".to_owned()],
                    call_id: Some("call-question".to_owned()),
                    questions: Vec::new(),
                }),
            )
            .unwrap();
        h.state
            .runtime
            .finish_run_request(
                &session_id,
                "req_question_interrupted",
                Some(run_id.as_str()),
                "interrupted",
            )
            .unwrap();

        let mut daemon_state = h.state.clone();
        daemon_state.daemon_mode = true;
        daemon_state.control_token = Some("question-recovery-token".to_owned());
        let daemon_harness = OAuthHarness::with_state(daemon_state).await;
        let route = format!("/api/sessions/{session_id}");
        let (snapshot_status, _, snapshot_body) = daemon_harness
            .request(&route, "", None, "question-recovery-token")
            .await;
        assert_eq!(snapshot_status, 200, "{snapshot_body}");
        let snapshot: serde_json::Value = serde_json::from_str(&snapshot_body).unwrap();
        assert_eq!(snapshot["run_status"], "interrupted");
        assert_eq!(snapshot["pending_input"]["request_id"], "ask_interrupted");

        let (answer_status, _, answer_body) = daemon_harness
            .request(
                &format!("/api/sessions/{session_id}/input"),
                "",
                Some(serde_json::json!({
                    "request_id":"ask_interrupted",
                    "answer":"yes"
                })),
                "question-recovery-token",
            )
            .await;
        assert_eq!(answer_status, 409, "{answer_body}");
        assert!(answer_body.contains("interrupted question cannot be answered"));
        assert_eq!(
            h.state
                .runtime
                .show_session(&session_id)
                .unwrap()
                .pending_input
                .unwrap()
                .request_id,
            "ask_interrupted"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupted_run_guidance_lists_only_safe_tool_lifecycle_evidence() {
        let h = OAuthHarness::new(false).await;
        let (_, _, body) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"recovery-tool-evidence"})),
                "",
            )
            .await;
        let created: serde_json::Value = serde_json::from_str(&body).unwrap();
        let session_id = SessionId::parse(created["id"].as_str().unwrap()).unwrap();
        let run_id = RunId::generate();
        h.state
            .runtime
            .reserve_run_request(&session_id, "req_tool_evidence", "prompt-hash")
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                Some(&run_id),
                blora_events::KnownPayload::RunCreated(blora_events::RunCreated {
                    mode: Mode::Code,
                    model: Some("mock".to_owned()),
                    permission_mode: None,
                }),
            )
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                Some(&run_id),
                blora_events::KnownPayload::ToolRequested(blora_events::ToolRequested {
                    tool: "write_file".to_owned(),
                    arguments: serde_json::json!({"path":"secret-path","content":"secret-args"}),
                    call_id: Some("call-1".to_owned()),
                }),
            )
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                Some(&run_id),
                blora_events::KnownPayload::ToolStarted(blora_events::ToolStarted {
                    tool: "write_file".to_owned(),
                }),
            )
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                Some(&run_id),
                blora_events::KnownPayload::ToolOutput(blora_events::ToolOutput {
                    text: "secret-output".to_owned(),
                    call_id: Some("call-1".to_owned()),
                    truncated: false,
                    ..blora_events::ToolOutput::default()
                }),
            )
            .unwrap();
        h.state
            .runtime
            .finish_run_request(
                &session_id,
                "req_tool_evidence",
                Some(run_id.as_str()),
                "interrupted",
            )
            .unwrap();

        let (status, _, body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_tool_evidence"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let status: serde_json::Value = serde_json::from_str(&body).unwrap();
        let records = status["recovery_guidance"]["recorded_tools"]
            .as_array()
            .unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["event"], "requested");
        assert_eq!(records[1]["event"], "started");
        assert_eq!(records[2]["event"], "output_recorded");
        assert!(records.iter().all(|record| record["tool"] == "write_file"));
        assert!(
            records[0]["sequence"].as_u64().unwrap() < records[1]["sequence"].as_u64().unwrap()
        );
        assert!(
            records[1]["sequence"].as_u64().unwrap() < records[2]["sequence"].as_u64().unwrap()
        );
        assert!(
            records[0]["verification_focus"]
                .as_str()
                .unwrap()
                .contains("workspace file")
        );
        assert!(!body.contains("secret-path"));
        assert!(!body.contains("secret-args"));
        assert!(!body.contains("secret-output"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recovery_ack_requires_live_session_lease_and_persists_user_audit_event() {
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"recovery-audit"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let session_id = SessionId::parse(created["id"].as_str().unwrap()).unwrap();
        h.state
            .runtime
            .reserve_run_request(&session_id, "req_interrupted", "private-hash")
            .unwrap();
        h.state
            .runtime
            .finish_run_request(&session_id, "req_interrupted", None, "interrupted")
            .unwrap();
        let client_id = "client-recovery-review";
        let started_sequence = h.state.runtime.last_sequence(&session_id).unwrap();

        let (status, _, _) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(status, 404, "ack without a live lease must fail closed");

        h.state.clients.lock().unwrap().insert(
            client_id.to_owned(),
            ClientLease {
                session_id: session_id.to_string(),
                expires_at: std::time::Instant::now() + CLIENT_LEASE_TTL,
            },
        );
        let (partial_status, _, partial_body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id":client_id,
                    "replacement_request_id":"req_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":false
                })),
                "",
            )
            .await;
        assert_eq!(partial_status, 400, "{partial_body}");
        assert!(partial_body.contains("all recovery review checklist items"));
        assert_eq!(
            h.state.runtime.last_sequence(&session_id).unwrap(),
            started_sequence
        );

        let (long_id_status, _, _) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"x".repeat(251),
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(
            long_id_status, 400,
            "replacement ID must fit run submission limit"
        );
        assert_eq!(
            h.state.runtime.last_sequence(&session_id).unwrap(),
            started_sequence
        );

        let (status, _, body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let receipt: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(receipt["acknowledged"], true);
        assert_eq!(receipt["side_effects_verified"], false);
        assert_eq!(receipt["sequence"], started_sequence + 1);
        assert_eq!(receipt["history_reviewed"], true);
        assert_eq!(receipt["tool_evidence_reviewed"], true);
        assert_eq!(receipt["workspace_reviewed"], true);
        assert_eq!(receipt["external_systems_reviewed"], true);
        let events = h.state.runtime.events(&session_id).unwrap();
        let event = events.last().unwrap();
        assert_eq!(event.event_type, "run.recovery.acknowledged");
        assert_eq!(event.actor, blora_types::Actor::User);
        assert_eq!(event.payload["request_id"], "req_interrupted");
        assert_eq!(event.payload["replacement_request_id"], "req_replacement");
        assert_eq!(event.payload["side_effects_verified"], false);
        assert_eq!(event.payload["history_reviewed"], true);
        assert_eq!(event.payload["tool_evidence_reviewed"], true);
        assert_eq!(event.payload["workspace_reviewed"], true);
        assert_eq!(event.payload["external_systems_reviewed"], true);
        assert_eq!(event.payload.as_object().unwrap().len(), 7);
        assert!(
            event.metadata.is_empty(),
            "lease client ID must not enter canonical audit history"
        );
        let (history_status, _, history_body) = h
            .request(
                &format!(
                    "/api/sessions/{session_id}/events/history?after={}&limit=10",
                    started_sequence
                ),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(history_status, 200, "{history_body}");
        let history: serde_json::Value = serde_json::from_str(&history_body).unwrap();
        let audit = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["type"] == "run.recovery.acknowledged")
            .expect("recovery acknowledgment must be visible in canonical history");
        assert_eq!(audit["payload"]["request_id"], "req_interrupted");
        assert_eq!(
            audit["payload"]["replacement_request_id"],
            "req_replacement"
        );
        assert_eq!(audit["payload"]["side_effects_verified"], false);
        let mut daemon_state = h.state.clone();
        daemon_state.daemon_mode = true;
        daemon_state.control_token = Some("recovery-audit-token".to_owned());
        let daemon_harness = OAuthHarness::with_state(daemon_state).await;
        let (snapshot_status, _, snapshot_body) = daemon_harness
            .request(
                &format!("/api/sessions/{session_id}"),
                "",
                None,
                "recovery-audit-token",
            )
            .await;
        assert_eq!(snapshot_status, 200, "{snapshot_body}");
        let snapshot: serde_json::Value = serde_json::from_str(&snapshot_body).unwrap();
        assert_eq!(snapshot["interrupted_request_id"], "req_interrupted");
        assert_eq!(
            snapshot["recovery_replacement_request_id"],
            "req_replacement"
        );
        let (status_code, _, status_body) = daemon_harness
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted"),
                "",
                None,
                "recovery-audit-token",
            )
            .await;
        assert_eq!(status_code, 200, "{status_body}");
        let status: serde_json::Value = serde_json::from_str(&status_body).unwrap();
        assert_eq!(status["recovery_guidance"]["outcome"], "unknown");
        assert_eq!(status["recovery_guidance"]["automatic_replay"], false);
        assert_eq!(
            status["recovery_guidance"]["recorded_tools"],
            serde_json::json!([])
        );
        assert_eq!(
            status["recovery_guidance"]["checks"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            status["recovery_guidance"]["next_step"],
            "only after explicit user review, start a new run with a new request_id"
        );
        h.state
            .runtime
            .reserve_run_request(&session_id, "req_replacement", "another-hash")
            .unwrap();
        h.state
            .runtime
            .finish_run_request(&session_id, "req_replacement", None, "succeeded")
            .unwrap();
        h.state
            .runtime
            .reserve_run_request(&session_id, "req_already_used", "old-hash")
            .unwrap();
        h.state
            .runtime
            .finish_run_request(&session_id, "req_already_used", None, "interrupted")
            .unwrap();
        let (reused_status, _, _) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_already_used/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(reused_status, 400, "replacement request IDs must be unused");

        let (retry_status, _, retry_body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(retry_status, 200, "{retry_body}");
        let retry: serde_json::Value = serde_json::from_str(&retry_body).unwrap();
        assert_eq!(retry["sequence"], receipt["sequence"]);
        assert_eq!(
            h.state.runtime.last_sequence(&session_id).unwrap(),
            receipt["sequence"]
        );
        let (changed_checklist_status, _, changed_checklist_body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":false
                })),
                "",
            )
            .await;
        assert_eq!(changed_checklist_status, 400, "{changed_checklist_body}");

        let (conflict_status, _, _) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_interrupted/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_other",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(conflict_status, 400);
        assert_eq!(
            h.state.runtime.last_sequence(&session_id).unwrap(),
            receipt["sequence"]
        );

        for request_id in ["req_shared_a", "req_shared_b"] {
            h.state
                .runtime
                .reserve_run_request(&session_id, request_id, "unused-hash")
                .unwrap();
            h.state
                .runtime
                .finish_run_request(&session_id, request_id, None, "interrupted")
                .unwrap();
        }
        let (first_binding_status, _, first_binding_body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_shared_a/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_shared_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(first_binding_status, 200, "{first_binding_body}");
        let before_collision = h.state.runtime.last_sequence(&session_id).unwrap();
        let (collision_status, _, collision_body) = h
            .request(
                &format!("/api/sessions/{session_id}/runs/req_shared_b/recovery-ack"),
                "",
                Some(serde_json::json!({
                    "client_id": client_id,
                    "replacement_request_id":"req_shared_replacement",
                    "history_reviewed":true,
                    "tool_evidence_reviewed":true,
                    "workspace_reviewed":true,
                    "external_systems_reviewed":true
                })),
                "",
            )
            .await;
        assert_eq!(collision_status, 400, "replacement ID is already bound");
        assert!(collision_body.contains("already bound"));
        assert_eq!(
            h.state.runtime.last_sequence(&session_id).unwrap(),
            before_collision
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_exit_atomically_preserves_work_for_other_clients() {
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"atomic-exit"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let session_id = created["id"].as_str().unwrap();
        let lease1: serde_json::Value = serde_json::from_str(
            &h.request(
                &format!("/api/sessions/{session_id}/clients"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await
            .2,
        )
        .unwrap();
        let lease2: serde_json::Value = serde_json::from_str(
            &h.request(
                &format!("/api/sessions/{session_id}/clients"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await
            .2,
        )
        .unwrap();
        let cancel = CancelToken::new();
        h.state
            .cancels
            .lock()
            .unwrap()
            .insert(session_id.to_owned(), cancel.clone());
        let (first_status, _, first_body) = h
            .request(
                &format!(
                    "/api/sessions/{session_id}/clients/{}/exit",
                    lease1["client_id"].as_str().unwrap()
                ),
                "",
                Some(serde_json::json!({"decision":"stop"})),
                "",
            )
            .await;
        assert_eq!(first_status, 200, "{first_body}");
        let first: serde_json::Value = serde_json::from_str(&first_body).unwrap();
        assert_eq!(first["remaining_clients"], 1);
        assert_eq!(first["work_cancelled"], false);
        assert!(!cancel.is_cancelled());
        let lease3: serde_json::Value = serde_json::from_str(
            &h.request(
                &format!("/api/sessions/{session_id}/clients"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await
            .2,
        )
        .unwrap();
        let (cancel_exit_status, _, cancel_exit_body) = h
            .request(
                &format!(
                    "/api/sessions/{session_id}/clients/{}/exit",
                    lease3["client_id"].as_str().unwrap()
                ),
                "",
                Some(serde_json::json!({"decision":"cancel"})),
                "",
            )
            .await;
        assert_eq!(cancel_exit_status, 200, "{cancel_exit_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&cancel_exit_body).unwrap()["exit_cancelled"],
            true
        );
        assert!(!cancel.is_cancelled());

        let (middle_status, _, middle_body) = h
            .request(
                &format!(
                    "/api/sessions/{session_id}/clients/{}/exit",
                    lease2["client_id"].as_str().unwrap()
                ),
                "",
                Some(serde_json::json!({"decision":"stop"})),
                "",
            )
            .await;
        assert_eq!(middle_status, 200, "{middle_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&middle_body).unwrap()["work_cancelled"],
            false
        );
        assert!(!cancel.is_cancelled());

        let (last_status, _, last_body) = h
            .request(
                &format!(
                    "/api/sessions/{session_id}/clients/{}/exit",
                    lease3["client_id"].as_str().unwrap()
                ),
                "",
                Some(serde_json::json!({"decision":"stop"})),
                "",
            )
            .await;
        assert_eq!(last_status, 200, "{last_body}");
        let last: serde_json::Value = serde_json::from_str(&last_body).unwrap();
        assert_eq!(last["remaining_clients"], 0);
        assert_eq!(last["work_cancelled"], true);
        assert!(cancel.is_cancelled());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_mode_requires_bearer_token_for_session_api() {
        let h = OAuthHarness::new(false).await;
        let state = AppState {
            runtime: h.state.runtime.clone(),
            workspace: h.state.workspace.clone(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: Some("daemon-test-token".to_owned()),
            daemon_mode: true,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let harness = OAuthHarness::with_state(state).await;
        assert_eq!(harness.request("/api/sessions", "", None, "").await.0, 401);
        assert_eq!(
            harness
                .request("/api/sessions", "", None, "daemon-test-token")
                .await
                .0,
            200
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_usage_activity_is_bearer_protected_user_scoped_and_bounded() {
        use blora_events::{KnownPayload, RunCreated, UsageRecorded};

        let h = OAuthHarness::new(true).await;
        let (owner, owner_token) = h.state.runtime.create_user("usage-owner").unwrap();
        let (other, _other_token) = h.state.runtime.create_user("usage-other").unwrap();
        let make_usage_session = |title: &str, user_id: &str, tokens: u64| {
            let session = h
                .state
                .runtime
                .create_session(CreateSession {
                    title: Some(title.to_owned()),
                    workspace_path: h.state.workspace.display().to_string(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            h.state.runtime.set_session_user(&session, user_id).unwrap();
            let run = blora_types::RunId::generate();
            h.state
                .runtime
                .append_event(
                    &session,
                    Some(&run),
                    KnownPayload::RunCreated(RunCreated {
                        mode: Mode::Code,
                        model: Some(title.to_owned()),
                        permission_mode: None,
                    }),
                )
                .unwrap();
            h.state
                .runtime
                .append_event(
                    &session,
                    Some(&run),
                    KnownPayload::UsageRecorded(UsageRecorded {
                        input_tokens: tokens,
                        output_tokens: 1,
                        cached_tokens: 0,
                    }),
                )
                .unwrap();
            session
        };
        let own = make_usage_session("private-model-own", &owner.id, 7);
        let second_own = make_usage_session("private-model-own-second", &owner.id, 11);
        let _other = make_usage_session("private-model-other", &other.id, 99);
        assert_eq!(h.request("/api/usage/activity", "", None, "").await.0, 401);
        let (status, _, body) = h
            .request("/api/usage/activity?limit=10", "", None, &owner_token)
            .await;
        assert_eq!(status, 200, "{body}");
        let activity: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(activity["truncated"], false);
        assert_eq!(activity["samples"].as_array().unwrap().len(), 2);
        assert_eq!(activity["samples"][0]["session_id"], own.as_str());
        assert_eq!(activity["samples"][0]["model"], "private-model-own");
        assert_eq!(activity["samples"][1]["session_id"], second_own.as_str());
        assert_eq!(activity["sessions"].as_array().unwrap().len(), 2);
        assert_eq!(activity["sessions"][0]["id"], own.as_str());
        assert_eq!(activity["sessions"][1]["id"], second_own.as_str());
        let (status, _, body) = h
            .request("/api/usage/activity?limit=1", "", None, &owner_token)
            .await;
        assert_eq!(status, 413, "{body}");
        assert!(body.contains("usage activity exceeds the requested 1 row limit"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_tui_preferences_are_bearer_protected_and_persistent() {
        let h = OAuthHarness::new(false).await;
        let state = AppState {
            runtime: h.state.runtime.clone(),
            workspace: h.state.workspace.clone(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: Some("prefs-test-token".to_owned()),
            daemon_mode: true,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let harness = OAuthHarness::with_state(state).await;
        assert_eq!(
            harness
                .request("/api/tui/preferences", "", None, "")
                .await
                .0,
            401
        );
        let (status, _, body) = harness
            .request("/api/tui/preferences", "", None, "prefs-test-token")
            .await;
        assert_eq!(status, 200, "{body}");
        let initial: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(initial["reduce_motion"], false);
        assert_eq!(initial["message_roles"], true);
        assert_eq!(initial["onboarding_version"], 0);

        let (status, _, body) = harness
            .request(
                "/api/tui/preferences",
                "",
                Some(serde_json::json!({
                    "reduce_motion":true,
                    "message_roles":false,
                    "onboarding_version":2
                })),
                "prefs-test-token",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let updated: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(updated["reduce_motion"], true);
        assert_eq!(updated["message_roles"], false);
        assert_eq!(updated["onboarding_version"], 2);

        let (status, _, body) = harness
            .request(
                "/api/tui/preferences",
                "",
                Some(serde_json::json!({"onboarding_version":1})),
                "prefs-test-token",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let unchanged: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(unchanged["onboarding_version"], 2);
        assert_eq!(unchanged["reduce_motion"], true);
        assert_eq!(unchanged["message_roles"], false);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_editor_workspace_state_is_bearer_protected_session_scoped_and_bounded() {
        let h = OAuthHarness::new(false).await;
        let (_, _, first_body) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"editor-state-first"})),
                "",
            )
            .await;
        let (_, _, second_body) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"editor-state-second"})),
                "",
            )
            .await;
        let first: serde_json::Value = serde_json::from_str(&first_body).unwrap();
        let second: serde_json::Value = serde_json::from_str(&second_body).unwrap();
        let first_id = first["id"].as_str().unwrap();
        let second_id = second["id"].as_str().unwrap();

        let mut state = h.state.clone();
        state.daemon_mode = true;
        state.control_token = Some("editor-state-token".to_owned());
        let daemon_harness = OAuthHarness::with_state(state).await;
        let first_route = format!("/api/sessions/{first_id}/tui/editor-workspace");
        let second_route = format!("/api/sessions/{second_id}/tui/editor-workspace");
        assert_eq!(
            daemon_harness.request(&first_route, "", None, "").await.0,
            401
        );
        let (initial_status, _, initial_body) = daemon_harness
            .request(&first_route, "", None, "editor-state-token")
            .await;
        assert_eq!(initial_status, 200, "{initial_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&initial_body).unwrap()["state"],
            serde_json::Value::Null
        );

        let state = serde_json::json!({"version":1,"documents":[{"path":"src/main.rs","row":4,"column":2,"scroll":1,"horizontal":0}],"active":"src/main.rs"}).to_string();
        let (save_status, save_body) = daemon_harness
            .put_json(
                &first_route,
                serde_json::json!({"state":state}),
                "editor-state-token",
            )
            .await;
        assert_eq!(save_status, 200, "{save_body}");
        assert_eq!(
            h.state
                .runtime
                .tui_editor_workspace(&format!("daemon-session:{first_id}"))
                .unwrap()
                .as_deref(),
            Some(state.as_str())
        );
        let (_, _, reread_body) = daemon_harness
            .request(&first_route, "", None, "editor-state-token")
            .await;
        let reread: serde_json::Value = serde_json::from_str(&reread_body).unwrap();
        let reread_state: serde_json::Value =
            serde_json::from_str(reread["state"].as_str().unwrap()).unwrap();
        assert_eq!(reread_state["active"], "src/main.rs");
        let (_, _, isolated_body) = daemon_harness
            .request(&second_route, "", None, "editor-state-token")
            .await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&isolated_body).unwrap()["state"],
            serde_json::Value::Null
        );

        let traversal = serde_json::json!({"version":1,"documents":[{"path":"../outside.rs"}],"active":"../outside.rs"}).to_string();
        let (traversal_status, traversal_body) = daemon_harness
            .put_json(
                &first_route,
                serde_json::json!({"state":traversal}),
                "editor-state-token",
            )
            .await;
        assert_eq!(traversal_status, 400, "{traversal_body}");
        let oversized = "x".repeat(128 * 1024 + 1);
        let (oversized_status, oversized_body) = daemon_harness
            .put_json(
                &first_route,
                serde_json::json!({"state":oversized}),
                "editor-state-token",
            )
            .await;
        assert_eq!(oversized_status, 400, "{oversized_body}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workbench_git_sync_requires_confirmation_clean_pull_and_uses_upstream() {
        let h = OAuthHarness::new(false).await;
        let workspace = h.state.workspace.join("project");
        std::fs::create_dir(&workspace).unwrap();
        let git_root = tempfile::tempdir().unwrap();
        let root = git_root.path();
        let remote = root.join("origin.git");
        let other = root.join("other");
        let git = |path: &FsPath, args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} in {} failed: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        git(&root, &["init", "--bare", "origin.git"]);
        git(&workspace, &["init", "--initial-branch=main"]);
        git(&workspace, &["config", "user.name", "Git Sync Test"]);
        git(
            &workspace,
            &["config", "user.email", "sync@example.invalid"],
        );
        std::fs::write(workspace.join("README.md"), "base\n").unwrap();
        git(&workspace, &["add", "README.md"]);
        git(&workspace, &["commit", "-m", "base"]);
        git(
            &workspace,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&workspace, &["push", "-u", "origin", "main"]);

        let (_, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"workspace":"project"})),
                "",
            )
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();
        let route = format!("/api/sessions/{id}/git/sync");
        let unconfirmed = h
            .request(
                &route,
                "",
                Some(serde_json::json!({"direction":"pull"})),
                "",
            )
            .await;
        assert_eq!(unconfirmed.0, 400, "{}", unconfirmed.2);

        std::fs::write(workspace.join("README.md"), "local dirty\n").unwrap();
        let dirty_pull = h
            .request(
                &route,
                "",
                Some(serde_json::json!({"confirmed":true,"direction":"pull"})),
                "",
            )
            .await;
        assert_eq!(dirty_pull.0, 400, "{}", dirty_pull.2);
        assert_eq!(
            std::fs::read_to_string(workspace.join("README.md")).unwrap(),
            "local dirty\n"
        );
        std::fs::write(workspace.join("README.md"), "base\n").unwrap();

        git(&root, &["clone", "--branch", "main", "origin.git", "other"]);
        git(&other, &["config", "user.name", "Git Sync Test"]);
        git(&other, &["config", "user.email", "sync@example.invalid"]);
        std::fs::write(other.join("README.md"), "remote fast-forward\n").unwrap();
        git(&other, &["commit", "-am", "remote change"]);
        git(&other, &["push", "origin", "main"]);
        assert!(
            git(&workspace, &["status", "--porcelain"]).is_empty(),
            "worktree must be clean before pull"
        );
        let pulled = h
            .request(
                &route,
                "",
                Some(serde_json::json!({"confirmed":true,"direction":"pull"})),
                "",
            )
            .await;
        assert_eq!(pulled.0, 200, "{}", pulled.2);
        assert_eq!(
            std::fs::read_to_string(workspace.join("README.md")).unwrap(),
            "remote fast-forward\n"
        );

        std::fs::write(workspace.join("README.md"), "local push\n").unwrap();
        git(&workspace, &["commit", "-am", "local change"]);
        let pushed = h
            .request(
                &route,
                "",
                Some(serde_json::json!({"confirmed":true,"direction":"push"})),
                "",
            )
            .await;
        assert_eq!(pushed.0, 200, "{}", pushed.2);
        assert_eq!(git(&remote, &["show", "main:README.md"]), "local push\n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workbench_api_rejects_unsafe_paths_and_unconfirmed_mutations() {
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"api-test"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();
        assert_eq!(created["harness"], "blora");
        for route in ["context", "diagnostics", "extensions", "memory"] {
            assert_eq!(
                h.request(&format!("/api/sessions/{id}/{route}"), "", None, "")
                    .await
                    .0,
                200
            );
        }
        assert_eq!(
            h.request("/api/directories?path=..", "", None, "").await.0,
            403
        );
        assert_eq!(
            h.request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"workspace":"/"})),
                ""
            )
            .await
            .0,
            403
        );
        assert_eq!(h.request(&format!("/api/sessions/{id}/run"), "", Some(serde_json::json!({"prompt":"hello", "mock":true, "permission_mode":"bypassPermissions"})), "").await.0, 400);
        assert!(h.state.cancels.lock().unwrap().is_empty());
        assert_eq!(
            h.request(
                &format!("/api/sessions/{id}/memory"),
                "",
                Some(serde_json::json!({"action":"remember", "key":"test", "value":"value"})),
                ""
            )
            .await
            .0,
            200
        );
        assert_eq!(
            h.request(
                &format!("/api/sessions/{id}/checkpoint"),
                "",
                Some(serde_json::json!({})),
                ""
            )
            .await
            .0,
            200
        );
        h.state
            .cancels
            .lock()
            .unwrap()
            .insert(id.to_owned(), CancelToken::new());
        assert_eq!(
            h.request(
                &format!("/api/sessions/{id}/harness"),
                "",
                Some(serde_json::json!({"harness":"blora"})),
                ""
            )
            .await
            .0,
            400
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workbench_gateway_requires_authentication() {
        let h = OAuthHarness::new(true).await;
        for path in [
            "/api/providers",
            "/api/providers/catalog",
            "/api/harnesses",
            "/api/directories",
            "/api/projects",
        ] {
            assert_eq!(h.request(path, "", None, "").await.0, 401, "{path}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_mode_rejects_stale_sequence_without_overwriting_the_winner() {
        let harness = OAuthHarness::new(false).await;
        let (status, _, body) = harness
            .request("/api/sessions", "", Some(json!({})), "")
            .await;
        assert_eq!(status, 200, "{body}");
        let initial: Value = serde_json::from_str(&body).unwrap();
        let id = initial["id"].as_str().unwrap();
        let sequence = initial["last_sequence"].as_u64().unwrap();
        let path = format!("/api/sessions/{id}/mode");
        let first = harness.request(
            &path,
            "",
            Some(json!({"mode":"agent", "expected_sequence":sequence})),
            "",
        );
        let second = harness.request(
            &path,
            "",
            Some(json!({"mode":"work", "expected_sequence":sequence})),
            "",
        );
        let (first, second) = tokio::join!(first, second);
        let (winner, stale) = if first.0 == 200 {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(winner.0, 200, "{}", winner.2);
        assert_eq!(stale.0, 409, "{}", stale.2);
        let winner: Value = serde_json::from_str(&winner.2).unwrap();
        let conflict: Value = serde_json::from_str(&stale.2).unwrap();
        assert_eq!(conflict["code"], "stale_session_sequence");
        assert_eq!(conflict["session_id"], id);
        assert_eq!(conflict["current_sequence"], winner["last_sequence"]);
        assert_eq!(conflict["current_state"], winner["status"]);
        let (_, _, body) = harness
            .request(&format!("/api/sessions/{id}"), "", None, "")
            .await;
        let current: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(current["mode"], winner["mode"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_fork_archive_resume_routes_persist_expected_events() {
        let h = OAuthHarness::new(false).await;
        let (status, _, body) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"lifecycle-source"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let source: serde_json::Value = serde_json::from_str(&body).unwrap();
        let source_id = source["id"].as_str().unwrap();

        let (fork_status, _, fork_body) = h
            .request(
                &format!("/api/sessions/{source_id}/fork"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(fork_status, 200, "{fork_body}");
        let fork: serde_json::Value = serde_json::from_str(&fork_body).unwrap();
        let fork_id = fork["id"].as_str().unwrap();
        assert_ne!(fork_id, source_id);

        let (archive_status, _, archive_body) = h
            .request(
                &format!("/api/sessions/{fork_id}/archive"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(archive_status, 200, "{archive_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&archive_body).unwrap()["archived"],
            fork_id
        );
        let (resume_status, _, resume_body) = h
            .request(
                &format!("/api/sessions/{fork_id}/resume"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(resume_status, 200, "{resume_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&resume_body).unwrap()["resumed"],
            fork_id
        );

        let events = h
            .state
            .runtime
            .events(&SessionId::parse(fork_id).unwrap())
            .unwrap();
        let event_types = events
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>();
        assert!(event_types.contains(&"session.archived"));
        assert!(event_types.contains(&"session.resumed"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workbench_git_requires_confirmation_and_commits_only_selected_files() {
        let h = OAuthHarness::new(false).await;
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&h.state.workspace)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        git(&["init"]);
        git(&["config", "user.name", "API Test"]);
        git(&["config", "user.email", "api@example.invalid"]);
        std::fs::write(h.state.workspace.join("中文 文件.txt"), "selected").unwrap();
        std::fs::write(h.state.workspace.join("unselected.txt"), "not selected").unwrap();
        let (_, _, created) = h
            .request("/api/sessions", "", Some(serde_json::json!({})), "")
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();
        let route = format!("/api/sessions/{id}/git/commit");
        let body = serde_json::json!({"message":"selected", "files":["中文 文件.txt"]});
        assert_eq!(h.request(&route, "", Some(body), "").await.0, 400);
        assert_eq!(h.request(&route, "", Some(serde_json::json!({"confirmed":true,"message":"selected", "files":["../secret"]})), "").await.0, 400);
        assert_eq!(h.request(&route, "", Some(serde_json::json!({"confirmed":true,"message":"selected", "files":[".git/config"]})), "").await.0, 400);
        let result = h.request(&route, "", Some(serde_json::json!({"confirmed":true,"message":"selected", "files":["中文 文件.txt"]})), "").await;
        assert_eq!(result.0, 200, "{}", result.2);
        assert_eq!(
            git(&[
                "-c",
                "core.quotepath=false",
                "ls-tree",
                "--name-only",
                "HEAD"
            ]),
            "中文 文件.txt\n"
        );
        assert!(git(&["status", "--porcelain"]).contains("unselected.txt"));
        git(&["mv", "中文 文件.txt", "重命名 文件.txt"]);
        let files = h
            .request(&format!("/api/sessions/{id}/git/files"), "", None, "")
            .await;
        assert_eq!(files.0, 200, "{}", files.2);
        let files: serde_json::Value = serde_json::from_str(&files.2).unwrap();
        assert!(
            files["files"].as_array().unwrap().iter().any(
                |file| file["path"] == "重命名 文件.txt" && file["old_path"] == "中文 文件.txt"
            )
        );
        assert!(
            files["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["path"] == "unselected.txt" && file["status"] == "??")
        );

        for action in ["status", "files", "diff", "log", "panel"] {
            assert_eq!(
                h.request(&format!("/api/sessions/{id}/git/{action}"), "", None, "")
                    .await
                    .0,
                200
            );
        }
        assert_eq!(
            h.request(
                &format!("/api/sessions/{id}/git/sync"),
                "",
                Some(serde_json::json!({"confirmed":true,"direction":"pull"})),
                ""
            )
            .await
            .0,
            400
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_snapshot_transcript_details_omit_tool_arguments_and_output() {
        let h = OAuthHarness::new(false).await;
        let (_, _, created) = h
            .request("/api/sessions", "", Some(serde_json::json!({})), "")
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = SessionId::parse(created["id"].as_str().unwrap()).unwrap();
        let run = blora_types::RunId::generate();
        let runtime = h.state.runtime.clone();
        let emit = |payload: blora_events::KnownPayload| {
            runtime.append_event(&id, Some(&run), payload).unwrap();
        };
        emit(blora_events::KnownPayload::RunCreated(
            blora_events::RunCreated {
                mode: Mode::Code,
                model: None,
                permission_mode: None,
            },
        ));
        emit(blora_events::KnownPayload::ToolRequested(
            blora_events::ToolRequested {
                tool: "read_file".to_owned(),
                arguments: serde_json::json!({"path":"/private/secret.txt"}),
                call_id: Some("call_safe_meta".to_owned()),
            },
        ));
        emit(blora_events::KnownPayload::ToolCompleted(
            blora_events::ToolCompleted {
                tool: "read_file".to_owned(),
                ok: true,
            },
        ));

        let snapshot = match to_json(&h.state, &id) {
            Ok(snapshot) => serde_json::to_value(snapshot).unwrap(),
            Err(error) => panic!("failed to serialize test session snapshot: {}", error.0),
        };
        let tool_entry = snapshot["transcript"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "tools")
            .expect("tool transcript entry");
        assert_eq!(
            tool_entry["details"]["calls"],
            serde_json::json!([{"name":"read_file","status":"completed"}])
        );
        let encoded = tool_entry.to_string();
        assert!(!encoded.contains("/private/secret.txt"));
        assert!(!encoded.contains("output"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn input_endpoint_answers_open_question_and_exposes_state() {
        let h = OAuthHarness::new(false).await;
        let (_, _, created) = h
            .request("/api/sessions", "", Some(serde_json::json!({})), "")
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        assert_eq!(created["compaction_count"], 0);
        assert!(created["pending_input"].is_null());
        let id = created["id"].as_str().unwrap().to_owned();
        let session = SessionId::parse(&id).unwrap();
        let run = blora_types::RunId::generate();
        let runtime = h.state.runtime.clone();
        let emit = |payload: blora_events::KnownPayload| {
            runtime.append_event(&session, Some(&run), payload).unwrap();
        };
        emit(blora_events::KnownPayload::RunCreated(
            blora_events::RunCreated {
                mode: Mode::Code,
                model: None,
                permission_mode: None,
            },
        ));
        emit(blora_events::KnownPayload::RunStarted(
            blora_events::RunStarted { model: None },
        ));
        emit(blora_events::KnownPayload::InputRequested(
            blora_events::InputRequested {
                request_id: "ask_1".to_owned(),
                question: "Ship it?".to_owned(),
                options: vec!["Yes".to_owned(), "No".to_owned()],
                call_id: None,
                questions: Vec::new(),
            },
        ));
        let (_, _, body) = h
            .request(&format!("/api/sessions/{id}"), "", None, "")
            .await;
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["pending_input"]["question"], "Ship it?");
        assert_eq!(json["run_status"], "waiting_input");
        let transcript = json["transcript"].as_array().unwrap();
        let question = transcript
            .iter()
            .find(|item| item["kind"] == "question.pending")
            .expect("question transcript entry");
        assert_eq!(question["details"]["type"], "question");
        assert_eq!(
            question["details"]["options"],
            serde_json::json!(["Yes", "No"])
        );
        assert_eq!(question["details"]["status"], "pending");
        let route = format!("/api/sessions/{id}/input");
        let wrong = h
            .request(
                &route,
                "",
                Some(serde_json::json!({"request_id":"nope","answer":"x"})),
                "",
            )
            .await;
        assert_eq!(wrong.0, 400, "{}", wrong.2);
        let ok = h
            .request(
                &route,
                "",
                Some(serde_json::json!({"request_id":"ask_1","answer":"Yes"})),
                "",
            )
            .await;
        assert_eq!(ok.0, 200, "{}", ok.2);
        let (_, _, body) = h
            .request(&format!("/api/sessions/{id}"), "", None, "")
            .await;
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(json["pending_input"].is_null());
        assert_eq!(json["run_status"], "running");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_file_put_requires_matching_revision_and_stays_in_session_root() {
        let h = OAuthHarness::new(false).await;
        let project = h.state.workspace.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("edit.txt"), "before").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                project.join("edit.txt"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        let (_, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"workspace":"project"})),
                "",
            )
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();

        let read = h
            .request(
                &format!("/api/workspace/file?session={id}&path=edit.txt"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(read.0, 200, "{}", read.2);
        let read: serde_json::Value = serde_json::from_str(&read.2).unwrap();
        assert_eq!(read["contents"], "before");
        let revision = read["revision"].as_str().unwrap();

        let (write_status, write_body) = h
            .put_json(
                "/api/workspace/file",
                serde_json::json!({
                    "session":id,
                    "path":"edit.txt",
                    "contents":"after",
                    "expected_revision":revision
                }),
                "",
            )
            .await;
        assert_eq!(write_status, 200, "{write_body}");
        let receipt: serde_json::Value = serde_json::from_str(&write_body).unwrap();
        assert_eq!(receipt["written"], true);
        assert_eq!(
            std::fs::read_to_string(project.join("edit.txt")).unwrap(),
            "after"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(project.join("edit.txt"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }

        let (stale_status, stale_body) = h
            .put_json(
                "/api/workspace/file",
                serde_json::json!({
                    "session":id,
                    "path":"edit.txt",
                    "contents":"stale overwrite",
                    "expected_revision":revision
                }),
                "",
            )
            .await;
        assert_eq!(stale_status, 409, "{stale_body}");
        assert_eq!(
            std::fs::read_to_string(project.join("edit.txt")).unwrap(),
            "after"
        );

        let (escape_status, escape_body) = h
            .put_json(
                "/api/workspace/file",
                serde_json::json!({
                    "session":id,
                    "path":"../outside.txt",
                    "contents":"escape",
                    "expected_revision":"absent"
                }),
                "",
            )
            .await;
        assert_eq!(escape_status, 403, "{escape_body}");
        assert!(!h.state.workspace.join("outside.txt").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = h.state.workspace.join("outside-sentinel.txt");
            std::fs::write(&outside, "unchanged").unwrap();
            symlink(&outside, project.join("link.txt")).unwrap();
            let (symlink_status, symlink_body) = h
                .put_json(
                    "/api/workspace/file",
                    serde_json::json!({
                        "session":id,
                        "path":"link.txt",
                        "contents":"overwrite",
                        "expected_revision":"absent"
                    }),
                    "",
                )
                .await;
            assert_eq!(symlink_status, 403, "{symlink_body}");
            assert_eq!(std::fs::read_to_string(outside).unwrap(), "unchanged");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_file_put_serializes_concurrent_writers_at_the_expected_revision() {
        let h = OAuthHarness::new(false).await;
        let project = h.state.workspace.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("race.txt"), "base").unwrap();
        let (_, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"workspace":"project"})),
                "",
            )
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let session_id = created["id"].as_str().unwrap().to_owned();
        let (_, _, read_body) = h
            .request(
                &format!("/api/workspace/file?session={session_id}&path=race.txt"),
                "",
                None,
                "",
            )
            .await;
        let revision = serde_json::from_str::<serde_json::Value>(&read_body).unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let a = h.put_json(
            "/api/workspace/file",
            serde_json::json!({
                "session":session_id,
                "path":"race.txt",
                "contents":"writer-a",
                "expected_revision":revision
            }),
            "",
        );
        let b = h.put_json(
            "/api/workspace/file",
            serde_json::json!({
                "session":session_id,
                "path":"race.txt",
                "contents":"writer-b",
                "expected_revision":revision
            }),
            "",
        );
        let (a, b) = tokio::join!(a, b);
        let statuses = [a.0, b.0];
        assert_eq!(
            statuses.iter().filter(|status| **status == 200).count(),
            1,
            "{statuses:?}"
        );
        assert_eq!(
            statuses.iter().filter(|status| **status == 409).count(),
            1,
            "{statuses:?}"
        );
        let final_text = std::fs::read_to_string(project.join("race.txt")).unwrap();
        assert!(final_text == "writer-a" || final_text == "writer-b");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workbench_session_workspace_and_actions_protocol() {
        let h = OAuthHarness::new(false).await;
        let sub = h.state.workspace.join("project");
        std::fs::create_dir(&sub).unwrap();
        // Runtime paths are canonicalized; /var is a symlink to /private/var on macOS.
        let sub = sub.canonicalize().unwrap();
        std::fs::write(sub.join("文件.txt"), "project contents").unwrap();
        let (_, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"workspace":"project"})),
                "",
            )
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        assert!(created["run_status"].is_null());
        let id = created["id"].as_str().unwrap();
        let snapshot = h
            .request(&format!("/api/workspace?session={id}"), "", None, "")
            .await;
        assert_eq!(snapshot.0, 200, "{}", snapshot.2);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&snapshot.2).unwrap()["path"],
            sub.to_string_lossy().as_ref()
        );
        let file = h
            .request(
                &format!("/api/workspace/file?session={id}&path=%E6%96%87%E4%BB%B6.txt"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(file.0, 200, "{}", file.2);
        assert!(file.2.contains("project contents"));
        std::fs::create_dir(sub.join(".git")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&h.state.workspace, sub.join("linked")).unwrap();
        let directory = format!("/api/sessions/{id}/workspace/directory");
        let (status, _, body) = h.request(&directory, "", None, "").await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["entries"],
            serde_json::json!([{"name":"文件.txt", "directory":false}])
        );
        for path in ["%2E%2E", "%2F", ".git"] {
            assert_eq!(
                h.request(&format!("{directory}?path={path}"), "", None, "")
                    .await
                    .0,
                403,
                "{path}"
            );
        }
        #[cfg(unix)]
        assert_eq!(
            h.request(&format!("{directory}?path=linked"), "", None, "")
                .await
                .0,
            403
        );
        std::fs::remove_dir(sub.join(".git")).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(sub.join("linked")).unwrap();
        let outside = h.state.workspace.join("outside-secret.txt");
        std::fs::write(&outside, "must not be exposed").unwrap();
        for path in ["../outside-secret.txt", "%2E%2E%2Foutside-secret.txt"] {
            let response = h
                .request(
                    &format!("/api/workspace/file?session={id}&path={path}"),
                    "",
                    None,
                    "",
                )
                .await;
            assert!(
                (400..500).contains(&response.0),
                "path={path}: {}",
                response.2
            );
        }
        let absolute = h
            .request(
                &format!(
                    "/api/workspace/file?session={id}&path={}",
                    outside.display()
                ),
                "",
                None,
                "",
            )
            .await;
        assert!((400..500).contains(&absolute.0), "{}", absolute.2);
        let list_escape = h
            .request(
                &format!("/api/workspace/list?session={id}&path=%2E%2E"),
                "",
                None,
                "",
            )
            .await;
        assert!((400..500).contains(&list_escape.0), "{}", list_escape.2);
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap(),
            "must not be exposed"
        );
        let dirs = h
            .request("/api/directories?path=project", "", None, "")
            .await;
        let dirs: serde_json::Value = serde_json::from_str(&dirs.2).unwrap();
        assert_eq!(dirs["files"][0]["name"], "文件.txt");
        let action_route = format!("/api/sessions/{id}/actions");
        assert_eq!(
            h.request(
                &action_route,
                "",
                Some(serde_json::json!({"action":"init"})),
                ""
            )
            .await
            .0,
            400
        );
        for action in ["init", "distill", "users"] {
            let result = h
                .request(
                    &action_route,
                    "",
                    Some(serde_json::json!({"action":action,"confirmed":true})),
                    "",
                )
                .await;
            assert_eq!(result.0, 200, "{}", result.2);
        }
        std::fs::create_dir_all(sub.join(".blora/plugins")).unwrap();
        std::fs::write(sub.join(".blora/plugins/test.json"), "{}").unwrap();
        assert_eq!(
            h.request(
                &action_route,
                "",
                Some(serde_json::json!({"action":"uninstall","name":"test","confirmed":true})),
                ""
            )
            .await
            .0,
            200
        );
        assert!(!sub.join(".blora/plugins/test.json").exists());
        assert_eq!(
            h.request(
                &action_route,
                "",
                Some(serde_json::json!({"action":"uninstall","name":"../secret","confirmed":true})),
                ""
            )
            .await
            .0,
            400
        );
        let extensions = h
            .request(&format!("/api/sessions/{id}/extensions"), "", None, "")
            .await;
        let extensions: serde_json::Value = serde_json::from_str(&extensions.2).unwrap();
        assert!(
            extensions["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "read_file")
        );
        let mode_result = h
            .request(
                &format!("/api/sessions/{id}/mode"),
                "",
                Some(serde_json::json!({"mode":"imagine"})),
                "",
            )
            .await;
        assert_eq!(mode_result.0, 200);
        let imagine = h
            .request(&format!("/api/sessions/{id}/extensions"), "", None, "")
            .await;
        let imagine: serde_json::Value = serde_json::from_str(&imagine.2).unwrap();
        assert_eq!(imagine["tools"].as_array().unwrap().len(), 4);
        let imagine_names = imagine["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect::<Vec<_>>();
        assert!(imagine_names.contains(&"generate_image"));
        assert!(imagine_names.contains(&"edit_image"));
        assert!(imagine_names.contains(&"generate_video"));
        assert!(imagine_names.contains(&"text_to_speech"));
        assert_eq!(
            h.request(
                &format!("/api/sessions/{id}/mode"),
                "",
                Some(serde_json::json!({"mode":"code"})),
                ""
            )
            .await
            .0,
            200
        );
        let (user, token) = h.state.runtime.create_user("safe-list").unwrap();
        let users = h
            .request(
                &action_route,
                "",
                Some(serde_json::json!({"action":"users","confirmed":true})),
                "",
            )
            .await;
        assert!(!users.2.contains(&token) && !users.2.contains(&user.token_hash));
        assert!(!users.2.contains("token") && !users.2.contains("passport"));
        let run = h
            .request(
                &format!("/api/sessions/{id}/run"),
                "",
                Some(serde_json::json!({"prompt":"hello","mock":true})),
                "",
            )
            .await;
        assert_eq!(run.0, 200, "{}", run.2);
        let run: serde_json::Value = serde_json::from_str(&run.2).unwrap();
        let projection = h
            .state
            .runtime
            .show_session(&SessionId::parse(id).unwrap())
            .unwrap();
        assert_eq!(
            run["run_status"],
            projection.runs.last().unwrap().status.as_str()
        );
        let tools = h
            .request(&format!("/api/sessions/{id}/tool-details"), "", None, "")
            .await;
        assert_eq!(tools.0, 200);
        let tools: serde_json::Value = serde_json::from_str(&tools.2).unwrap();
        assert_eq!(
            tools["tools"],
            serde_json::to_value(
                projection
                    .transcript
                    .iter()
                    .filter(|item| matches!(item, TranscriptItem::Tool { .. }))
                    .collect::<Vec<_>>()
            )
            .unwrap()
        );
        h.state
            .cancels
            .lock()
            .unwrap()
            .insert(id.to_owned(), CancelToken::new());
        for action in ["init", "distill", "uninstall"] {
            assert_eq!(
                h.request(
                    &action_route,
                    "",
                    Some(serde_json::json!({"action":action,"name":"test","confirmed":true})),
                    ""
                )
                .await
                .0,
                400
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_gateway_checks_session_owner_and_restricts_actions() {
        let h = OAuthHarness::new(true).await;
        let (_, token) = h.state.runtime.create_user("owner").unwrap();
        let (_, other) = h.state.runtime.create_user("other").unwrap();
        let (_, _, created) = h
            .request("/api/sessions", "", Some(serde_json::json!({})), &token)
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();
        for route in [
            format!("/api/workspace?session={id}"),
            format!("/api/workspace/file?path=missing&session={id}"),
            format!("/api/sessions/{id}/tool-details"),
        ] {
            assert_eq!(h.request(&route, "", None, &other).await.0, 403, "{route}");
        }
        assert_eq!(h.request("/api/workspace", "", None, &token).await.0, 400);
        for action in ["init", "uninstall", "users"] {
            assert_eq!(
                h.request(
                    &format!("/api/sessions/{id}/actions"),
                    "",
                    Some(serde_json::json!({"action":action,"name":"test","confirmed":true})),
                    &token
                )
                .await
                .0,
                403
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn actions_and_file_browser_reject_outside_symlinks() {
        use std::os::unix::fs::symlink;
        let h = OAuthHarness::new(false).await;
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "outside sentinel").unwrap();
        symlink(outside.path(), h.state.workspace.join(".blora")).unwrap();
        symlink(
            outside.path().join("secret"),
            h.state.workspace.join("external-file"),
        )
        .unwrap();
        let (_, _, created) = h
            .request("/api/sessions", "", Some(serde_json::json!({})), "")
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();
        for action in ["init", "distill", "uninstall"] {
            assert_eq!(
                h.request(
                    &format!("/api/sessions/{id}/actions"),
                    "",
                    Some(serde_json::json!({"action":action,"name":"test","confirmed":true})),
                    ""
                )
                .await
                .0,
                403
            );
        }
        assert!(!outside.path().join("memory.md").exists());
        let dirs = h.request("/api/directories", "", None, "").await;
        assert!(!dirs.2.contains("external-file"));
    }

    fn success_token() -> serde_json::Value {
        serde_json::json!({"access_token":"access-test","refresh_token":"refresh-test","expires_in":3600})
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn device_owners_are_isolated_and_cancel_is_idempotent() {
        let h = OAuthHarness::new(false).await;
        let (a, ca) = h.start("blora_device_owner=attacker-chosen").await;
        let (b, cb) = h.start("").await;
        assert_ne!(ca, "blora_device_owner=attacker-chosen");
        assert_ne!(ca, cb);
        assert_eq!(h.poll(&a, "").await.0, 401);
        assert_eq!(h.poll(&a, &cb).await.0, 401);
        assert_eq!(
            h.request(
                "/api/auth/device/cancel",
                &cb,
                Some(serde_json::json!({"attempt_id":a})),
                ""
            )
            .await
            .0,
            204
        );
        assert!(h.state.device_attempts.lock().unwrap().contains_key(&a));
        let (replacement, _) = h.start(&ca).await;
        assert_eq!(h.poll(&a, &ca).await.0, 401);
        assert!(h.state.device_attempts.lock().unwrap().contains_key(&b));
        for _ in 0..2 {
            assert_eq!(
                h.request(
                    "/api/auth/device/cancel",
                    &ca,
                    Some(serde_json::json!({"attempt_id":replacement})),
                    ""
                )
                .await
                .0,
                204
            );
        }
        assert_eq!(h.poll(&replacement, &ca).await.0, 401);
        assert!(h.mock.calls.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn device_pending_slowdown_expiry_and_terminal_error() {
        let h = OAuthHarness::new(false).await;
        let (id, cookie) = h.start("").await;
        assert!(h.poll(&id, &cookie).await.2.contains("pending"));
        assert!(h.mock.calls.lock().unwrap().is_empty());
        h.ready(&id);
        assert!(h.poll(&id, &cookie).await.2.contains("pending"));
        h.reply(&id, serde_json::json!({"error":"slow_down"}));
        h.ready(&id);
        let (_, _, body) = h.poll(&id, &cookie).await;
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["status"], "slow_down");
        assert_eq!(body["interval"], 6);
        h.poll(&id, &cookie).await;
        assert_eq!(h.mock.calls.lock().unwrap().len(), 2);
        h.state
            .device_attempts
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .deadline = std::time::Instant::now();
        let expired = h.poll(&id, &cookie).await;
        assert_eq!(expired.0, 400);
        assert_eq!(expired.2, "expired_token");
        assert_eq!(h.poll(&id, &cookie).await.0, 401);
        let (id, cookie) = h.start("").await;
        h.reply(&id, serde_json::json!({"error":"access_denied"}));
        h.ready(&id);
        assert_eq!(h.poll(&id, &cookie).await.0, 400);
        assert_eq!(h.poll(&id, &cookie).await.0, 401);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn device_success_persists_credentials_and_gateway_requires_bearer() {
        for require_auth in [false, true] {
            let h = OAuthHarness::new(require_auth).await;
            let (id, owner) = h.start("").await;
            h.reply(&id, success_token());
            h.ready(&id);
            let (status, cookie, body) = h.poll(&id, &owner).await;
            assert_eq!(status, 200, "{body}");
            assert!(cookie.contains("HttpOnly; SameSite=Lax"));
            assert!(!cookie.contains("alice"));
            assert!(!body.contains("access-test") && !body.contains("refresh-test"));
            let user = h
                .state
                .runtime
                .user_by_passport_username("alice")
                .unwrap()
                .unwrap();
            assert_eq!(user.passport_app_token.as_deref(), Some("access-test"));
            assert_eq!(user.passport_refresh_token.as_deref(), Some("refresh-test"));
            assert!(user.passport_token_expires_at.unwrap() > chrono::Utc::now());
            assert_eq!(h.poll(&id, &owner).await.0, 401);
            let cookie = cookie.split(';').next().unwrap();
            let me = h.request("/api/auth/me", cookie, None, "").await;
            assert_eq!(me.0, 200);
            assert!(me.2.contains("\"credentials_valid\":true"));
            assert_eq!(
                h.request("/api/auth/me", "blora_passport_user=alice", None, "")
                    .await
                    .0,
                401
            );
            assert_eq!(
                h.request("/api/sessions", cookie, None, "").await.0,
                if require_auth { 401 } else { 200 }
            );
            if require_auth {
                assert_eq!(h.request("/api/sessions", "", None, "invalid").await.0, 401);
                for path in [
                    "/api/workspace",
                    "/api/workspace/file?path=secret",
                    "/api/tasks",
                    "/api/usage",
                    "/api/artifacts",
                    "/api/plugins",
                    "/ws",
                ] {
                    assert_eq!(h.request(path, cookie, None, "").await.0, 401, "{path}");
                }
                assert_eq!(h.request("/api/settings", "", None, "").await.0, 200);
                let (_, token) = h.state.runtime.create_user("gateway").unwrap();
                assert_eq!(
                    h.request("/api/sessions", cookie, None, &token).await.0,
                    200
                );
            }
            h.state
                .runtime
                .upsert_passport_user(
                    "alice",
                    Some("Alice"),
                    None,
                    None,
                    None,
                    None,
                    Some(chrono::Utc::now() - chrono::Duration::minutes(5)),
                )
                .unwrap();
            let invalid = h.request("/api/auth/me", cookie, None, "").await;
            assert_eq!(invalid.0, 200);
            assert!(invalid.2.contains("\"credentials_valid\":false"));
            assert_eq!(
                h.request("/api/auth/logout", cookie, Some(serde_json::json!({})), "")
                    .await
                    .0,
                204
            );
            assert_eq!(h.request("/api/auth/me", cookie, None, "").await.0, 401);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_and_expiry_discard_inflight_success() {
        for cancel in [true, false] {
            let h = OAuthHarness::new(false).await;
            let (id, cookie) = h.start("").await;
            h.reply(&id, success_token());
            h.ready(&id);
            h.mock
                .blocked
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let poll = h.poll(&id, &cookie);
            let intervene = async {
                tokio::time::timeout(Duration::from_secs(5), h.mock.entered.notified())
                    .await
                    .unwrap();
                assert!(h.poll(&id, &cookie).await.2.contains("pending"));
                if cancel {
                    assert_eq!(
                        h.request(
                            "/api/auth/device/cancel",
                            &cookie,
                            Some(serde_json::json!({"attempt_id":id})),
                            ""
                        )
                        .await
                        .0,
                        204
                    );
                } else {
                    h.state
                        .device_attempts
                        .lock()
                        .unwrap()
                        .get_mut(&id)
                        .unwrap()
                        .deadline = std::time::Instant::now();
                }
                h.mock.gate.notify_one();
            };
            let ((status, cookie, _), ()) = tokio::join!(poll, intervene);
            assert_eq!(status, 400);
            assert!(cookie.is_empty());
            assert!(
                h.state
                    .runtime
                    .user_by_passport_username("alice")
                    .unwrap()
                    .is_none()
            );
            assert_eq!(h.mock.calls.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn logout_revokes_pending_attempt_and_invalid_token_expiry_cannot_persist() {
        let h = OAuthHarness::new(false).await;
        let (id, owner) = h.start("").await;
        assert_eq!(
            h.request("/api/auth/logout", &owner, Some(serde_json::json!({})), "")
                .await
                .0,
            204
        );
        assert_eq!(h.poll(&id, &owner).await.0, 401);
        let (id, owner) = h.start(&owner).await;
        h.reply(
            &id,
            serde_json::json!({"access_token":"access-test","expires_in":u64::MAX}),
        );
        h.ready(&id);
        let (status, cookie, body) = h.poll(&id, &owner).await;
        assert_eq!(status, 400);
        assert!(body.contains("invalid token expiry"));
        assert!(cookie.is_empty());
        assert!(!h.state.device_attempts.lock().unwrap().contains_key(&id));
        assert!(
            h.state
                .runtime
                .user_by_passport_username("alice")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn oauth_expiry_rejects_overflow() {
        assert!(passport_token_expiry(Some(u64::MAX)).is_err());
        assert!(passport_token_expiry(Some(i64::MAX as u64)).is_err());
        assert!(passport_token_expiry(None).is_ok_and(|expiry| expiry > chrono::Utc::now()));
    }

    #[test]
    fn serves_nested_component_css() {
        let css = resolve_vendor("components/alert/alert.css").expect("embedded alert stylesheet");
        assert!(css.contains("blora"));
    }

    #[test]
    fn serves_foundation_imports_and_addons() {
        assert!(resolve_vendor("../secret.css").is_none());
        assert!(resolve_vendor("components/alert/alert.rs").is_none());
        assert!(resolve_vendor("tokens.css").is_some());
        assert!(resolve_vendor("foundations/reset.css").is_some());
        assert!(resolve_vendor("foundations/base.css").is_some());
        assert!(resolve_vendor("foundations/layout.css").is_some());
        assert!(!resolve_vendor("layout.css").unwrap().is_empty());
        assert!(!resolve_vendor("markdown.css").unwrap().is_empty());
        assert!(resolve_vendor("markdown.global.js").is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_client_leases_cover_two_clients_and_atomic_last_leave() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(Runtime::new(
            blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap(),
        ));
        let id = runtime
            .create_session(CreateSession {
                title: Some("leases".into()),
                workspace_path: dir.path().display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let state = AppState {
            runtime,
            workspace: dir.path().to_path_buf(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: None,
            daemon_mode: false,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let h = OAuthHarness::with_state(state).await;
        let (s1, _, c1) = h
            .request(
                &format!("/api/sessions/{id}/clients"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        let (s2, _, c2) = h
            .request(
                &format!("/api/sessions/{id}/clients"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(s1, 200, "{c1}");
        assert_eq!(s2, 200, "{c2}");
        let c1: serde_json::Value = serde_json::from_str(&c1).unwrap();
        let c2: serde_json::Value = serde_json::from_str(&c2).unwrap();
        let id1 = c1["client_id"].as_str().unwrap();
        let id2 = c2["client_id"].as_str().unwrap();
        assert_ne!(id1, id2);
        let (count_status, _, count_body) = h
            .request(&format!("/api/sessions/{id}/clients"), "", None, "")
            .await;
        assert_eq!(count_status, 200, "{count_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&count_body).unwrap()["clients"],
            2
        );

        let (wrong_session_status, _, _) = h
            .request(
                &format!("/api/sessions/ses_other/clients/{id1}"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(wrong_session_status, 400);
        let (wrong_client_status, _, _) = h
            .request(
                &format!("/api/sessions/{id}/clients/not-a-client"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(wrong_client_status, 400);
        let (wrong_disconnect_status, wrong_disconnect) = h
            .delete(&format!("/api/sessions/ses_other/clients/{id1}/leave"))
            .await;
        assert_eq!(wrong_disconnect_status, 400, "{wrong_disconnect}");
        assert!(wrong_disconnect.contains("session not found"));

        let (status, _, heartbeat) = h
            .request(
                &format!("/api/sessions/{id}/clients/{id1}"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{heartbeat}");
        let (status, remaining) = h
            .delete(&format!("/api/sessions/{id}/clients/{id1}/leave"))
            .await;
        assert_eq!(status, 200, "{remaining}");
        let remaining: serde_json::Value = serde_json::from_str(&remaining).unwrap();
        assert_eq!(remaining["disconnected"], true);
        assert_eq!(remaining["remaining_clients"], 1);
        assert_eq!(remaining["last_client"], false);
        let (count_status, _, count_body) = h
            .request(&format!("/api/sessions/{id}/clients"), "", None, "")
            .await;
        assert_eq!(count_status, 200, "{count_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&count_body).unwrap()["clients"],
            1
        );

        let (status, remaining) = h
            .delete(&format!("/api/sessions/{id}/clients/{id2}/leave"))
            .await;
        assert_eq!(status, 200, "{remaining}");
        let remaining: serde_json::Value = serde_json::from_str(&remaining).unwrap();
        assert_eq!(remaining["disconnected"], true);
        assert_eq!(remaining["remaining_clients"], 0);
        assert_eq!(remaining["last_client"], true);
        let (count_status, _, count_body) = h
            .request(&format!("/api/sessions/{id}/clients"), "", None, "")
            .await;
        assert_eq!(count_status, 200, "{count_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&count_body).unwrap()["clients"],
            0
        );

        let (status, repeat) = h
            .delete(&format!("/api/sessions/{id}/clients/{id2}/leave"))
            .await;
        assert_eq!(status, 200, "{repeat}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&repeat).unwrap()["disconnected"],
            false
        );

        let (expired_status, _, expired_body) = h
            .request(
                &format!("/api/sessions/{id}/clients"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(expired_status, 200, "{expired_body}");
        let expired: serde_json::Value = serde_json::from_str(&expired_body).unwrap();
        let expired_client = expired["client_id"].as_str().unwrap().to_owned();
        h.state
            .clients
            .lock()
            .unwrap()
            .get_mut(&expired_client)
            .unwrap()
            .expires_at = std::time::Instant::now() - Duration::from_secs(1);
        let (expired_heartbeat, _, _) = h
            .request(
                &format!("/api/sessions/{id}/clients/{expired_client}"),
                "",
                Some(serde_json::json!({})),
                "",
            )
            .await;
        assert_eq!(expired_heartbeat, 400);
        let (expired_exit, _, _) = h
            .request(
                &format!("/api/sessions/{id}/clients/{expired_client}/exit"),
                "",
                Some(serde_json::json!({"decision":"stop"})),
                "",
            )
            .await;
        assert_eq!(expired_exit, 404);
        let (count_status, _, count_body) = h
            .request(&format!("/api/sessions/{id}/clients"), "", None, "")
            .await;
        assert_eq!(count_status, 200, "{count_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&count_body).unwrap()["clients"],
            0
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn event_history_is_bounded_and_ordered() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(
            blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap(),
        );
        let id = runtime
            .create_session(CreateSession {
                title: Some("history".into()),
                workspace_path: dir.path().display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        for n in 0..5 {
            runtime
                .append_event(
                    &id,
                    None,
                    blora_events::KnownPayload::UserInput(blora_events::UserInput {
                        text: format!("m{n}"),
                        ..blora_events::UserInput::default()
                    }),
                )
                .unwrap();
        }
        let events = runtime.events_after_limit(&id, 2, 2).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].sequence, 3);
        assert_eq!(events[1].sequence, 4);
        assert!(runtime.events_after_limit(&id, 99, 3).unwrap().is_empty());

        let state = AppState {
            runtime: Arc::new(runtime),
            workspace: dir.path().to_path_buf(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: None,
            daemon_mode: false,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let h = OAuthHarness::with_state(state).await;
        let (status, _, page) = h
            .request(
                &format!("/api/sessions/{id}/events/history?after=2&limit=2"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(status, 200, "{page}");
        let page: serde_json::Value = serde_json::from_str(&page).unwrap();
        assert_eq!(page["events"].as_array().unwrap().len(), 2);
        assert_eq!(page["events"][0]["sequence"], 3);
        assert_eq!(page["events"][1]["sequence"], 4);
        assert_eq!(page["next_after"], 4);
        assert_eq!(page["has_more"], true);
        let (status, _, page) = h
            .request(
                &format!("/api/sessions/{id}/events/history?after=999&limit=2"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(status, 200, "{page}");
        let page: serde_json::Value = serde_json::from_str(&page).unwrap();
        assert!(page["events"].as_array().unwrap().is_empty());
        assert_eq!(page["next_after"], 999);
        let after = u64::MAX;
        let (status, _, page) = h
            .request(
                &format!("/api/sessions/{id}/events/history?after={after}&limit=2"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(status, 200, "{page}");
        let page: serde_json::Value = serde_json::from_str(&page).unwrap();
        assert!(page["events"].as_array().unwrap().is_empty());
        assert_eq!(page["next_after"], after);
        assert_eq!(page["has_more"], false);

        for n in 5..210 {
            h.state
                .runtime
                .append_event(
                    &id,
                    None,
                    blora_events::KnownPayload::UserInput(blora_events::UserInput {
                        text: format!("paged-{n}"),
                        ..blora_events::UserInput::default()
                    }),
                )
                .unwrap();
        }
        let mut cursor = 0u64;
        let mut sequences = Vec::new();
        loop {
            let (status, _, body) = h
                .request(
                    &format!("/api/sessions/{id}/events/history?after={cursor}&limit=100"),
                    "",
                    None,
                    "",
                )
                .await;
            assert_eq!(status, 200, "{body}");
            let page: serde_json::Value = serde_json::from_str(&body).unwrap();
            for event in page["events"].as_array().unwrap() {
                sequences.push(event["sequence"].as_u64().unwrap());
            }
            let next_after = page["next_after"].as_u64().unwrap();
            if !page["has_more"].as_bool().unwrap() {
                break;
            }
            assert!(next_after > cursor, "history cursor did not advance");
            cursor = next_after;
        }
        assert_eq!(sequences.len(), 211);
        assert!(sequences.windows(2).all(|pair| pair[1] == pair[0] + 1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sse_cursor_replays_history_then_continues_live_without_gaps() {
        use std::io::{BufRead, BufReader};
        let h = OAuthHarness::new(false).await;
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"sse-cursor"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        for number in 0..3 {
            h.state
                .runtime
                .append_event(
                    &SessionId::parse(&id).unwrap(),
                    None,
                    blora_events::KnownPayload::UserInput(blora_events::UserInput {
                        text: format!("history-{number}"),
                        ..blora_events::UserInput::default()
                    }),
                )
                .unwrap();
        }
        let start_after = 1u64;
        let (history_seen_tx, history_seen_rx) = std::sync::mpsc::channel();
        let stream_base = h.base.clone();
        let stream_id = id.clone();
        let stream = std::thread::spawn(move || {
            let response = ureq::get(&format!(
                "{stream_base}/api/sessions/{stream_id}/events?after={start_after}"
            ))
            .timeout(Duration::from_secs(10))
            .call()
            .unwrap();
            let mut reader = BufReader::new(response.into_reader());
            let mut sequences = Vec::new();
            let mut history_signalled = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let Some(json) = line.strip_prefix("data: ") else {
                    continue;
                };
                let event: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
                let sequence = event["sequence"].as_u64().unwrap();
                if event["type"] == "snapshot"
                    || event["type"] == "heartbeat"
                    || event["type"] == "resync_required"
                {
                    continue;
                }
                sequences.push(sequence);
                if sequence == 4 && !history_signalled {
                    history_signalled = true;
                    history_seen_tx.send(()).unwrap();
                }
                if sequence == 8 {
                    break;
                }
            }
            sequences
        });
        history_seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("history replay did not reach sequence 4");
        let live_started = std::time::Instant::now();
        h.state
            .runtime
            .append_event(
                &SessionId::parse(&id).unwrap(),
                None,
                blora_events::KnownPayload::UserInput(blora_events::UserInput {
                    text: "live-after-replay".to_owned(),
                    ..blora_events::UserInput::default()
                }),
            )
            .unwrap();
        let store =
            blora_storage::SqliteStore::open(h.state.workspace.join("state.sqlite")).unwrap();
        let session_id = SessionId::parse(&id).unwrap();
        store
            .append(blora_events::NewEvent::new(
                session_id.clone(),
                blora_events::KnownPayload::UserInput(blora_events::UserInput {
                    text: "missing-live-notification".to_owned(),
                    ..blora_events::UserInput::default()
                }),
            ))
            .unwrap();
        h.state
            .runtime
            .append_event(
                &session_id,
                None,
                blora_events::KnownPayload::UserInput(blora_events::UserInput {
                    text: "notified-after-gap".to_owned(),
                    ..blora_events::UserInput::default()
                }),
            )
            .unwrap();
        store
            .append(blora_events::NewEvent::new(
                session_id,
                blora_events::KnownPayload::UserInput(blora_events::UserInput {
                    text: "missing-tail-notification".to_owned(),
                    ..blora_events::UserInput::default()
                }),
            ))
            .unwrap();
        let sequences = stream.join().unwrap();
        assert!(live_started.elapsed() < Duration::from_secs(5));
        assert_eq!(sequences, vec![2, 3, 4, 5, 6, 7, 8]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_run_submission_returns_accepted_and_rejects_duplicate_active_run() {
        let h = OAuthHarness::new(false).await;
        let (missing_session_status, _, _) = h
            .request(
                "/api/sessions/ses_missing/runs",
                "",
                Some(serde_json::json!({"prompt":"must not run","mock":true})),
                "",
            )
            .await;
        assert_eq!(missing_session_status, 400);
        let (invalid_id_status, _, _) = h
            .request(
                "/api/sessions/not-a-session/runs",
                "",
                Some(serde_json::json!({"prompt":"must not run","mock":true})),
                "",
            )
            .await;
        assert_eq!(invalid_id_status, 400);
        let (status, _, created) = h
            .request(
                "/api/sessions",
                "",
                Some(serde_json::json!({"title":"async-run"})),
                "",
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let created: serde_json::Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_str().unwrap();
        let (permission_status, _, permission_body) = h
            .request(
                &format!("/api/sessions/{id}/runs"),
                "",
                Some(serde_json::json!({
                    "prompt":"must not run",
                    "mock":true,
                    "auto_approve":true,
                    "confirmed":false,
                    "request_id":"unconfirmed-request"
                })),
                "",
            )
            .await;
        assert_eq!(permission_status, 400, "{permission_body}");
        assert!(h.state.cancels.lock().unwrap().is_empty());
        assert!(
            h.state
                .runtime
                .get_run_request(&SessionId::parse(id).unwrap(), "unconfirmed-request")
                .unwrap()
                .is_none()
        );
        let (status, _, body) = h.request(&format!("/api/sessions/{id}/runs"), "", Some(serde_json::json!({"prompt":"hello", "mock":true, "auto_approve":true, "confirmed":true})), "").await;
        assert_eq!(status, 202, "{body}");
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["status"], "accepted");
        let request_id = body["request_id"].as_str().unwrap();
        let (run_status_code, _, run_status_body) = h
            .request(
                &format!("/api/sessions/{id}/runs/{request_id}"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(run_status_code, 200, "{run_status_body}");
        let run_status: serde_json::Value = serde_json::from_str(&run_status_body).unwrap();
        assert!(matches!(
            run_status["status"].as_str(),
            Some("running" | "succeeded")
        ));
        assert!(
            body["request_id"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
        let (second_status, _, second_body) = h.request(&format!("/api/sessions/{id}/runs"), "", Some(serde_json::json!({"prompt":"again", "mock":true, "auto_approve":true, "confirmed":true})), "").await;
        assert_eq!(second_status, 409, "{second_body}");
        for _ in 0..100 {
            if !h.state.cancels.lock().unwrap().contains_key(id) {
                let projection = h
                    .state
                    .runtime
                    .show_session(&SessionId::parse(id).unwrap())
                    .unwrap();
                if projection
                    .runs
                    .last()
                    .is_some_and(|run| run.status.is_terminal())
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let request_id = "retry-req-1";
        let request = serde_json::json!({"prompt":"idempotent", "mock":true, "auto_approve":true, "confirmed":true, "request_id":request_id});
        let (first_status, _, first_body) = h
            .request(
                &format!("/api/sessions/{id}/runs"),
                "",
                Some(request.clone()),
                "",
            )
            .await;
        assert_eq!(first_status, 202, "{first_body}");
        let first: serde_json::Value = serde_json::from_str(&first_body).unwrap();
        assert!(first["run_id"].is_null());
        for (field, value) in [
            ("worktree", json!(true)),
            ("model", json!("other-model")),
            ("permission_mode", json!("plan")),
        ] {
            let mut changed = request.clone();
            changed[field] = value;
            let (status, _, body) = h
                .request(&format!("/api/sessions/{id}/runs"), "", Some(changed), "")
                .await;
            assert_eq!(status, 409, "{field}: {body}");
        }
        let (retry_status, _, retry_body) = h
            .request(
                &format!("/api/sessions/{id}/runs"),
                "",
                Some(request.clone()),
                "",
            )
            .await;
        assert_eq!(retry_status, 202, "{retry_body}");
        let retry: serde_json::Value = serde_json::from_str(&retry_body).unwrap();
        assert_eq!(retry["request_id"], first["request_id"]);
        for _ in 0..100 {
            if !h.state.cancels.lock().unwrap().contains_key(id) {
                let projection = h
                    .state
                    .runtime
                    .show_session(&SessionId::parse(id).unwrap())
                    .unwrap();
                if projection
                    .runs
                    .last()
                    .is_some_and(|run| run.status.is_terminal())
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (replay_status, _, replay_body) = h
            .request(&format!("/api/sessions/{id}/runs"), "", Some(request), "")
            .await;
        assert_eq!(replay_status, 202, "{replay_body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&replay_body).unwrap()["request_id"],
            first["request_id"]
        );
        let (persisted_status_code, _, persisted_body) = h
            .request(
                &format!("/api/sessions/{id}/runs/{request_id}"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(persisted_status_code, 200, "{persisted_body}");
        let persisted: serde_json::Value = serde_json::from_str(&persisted_body).unwrap();
        assert!(matches!(
            persisted["status"].as_str(),
            Some("running" | "succeeded")
        ));
        let (mismatch_status, _, mismatch_body) = h.request(&format!("/api/sessions/{id}/runs"), "", Some(serde_json::json!({"prompt":"different", "mock":true, "auto_approve":true, "confirmed":true, "request_id":request_id})), "").await;
        assert_eq!(mismatch_status, 409, "{mismatch_body}");
        for _ in 0..100 {
            let (status_code, _, body) = h
                .request(
                    &format!("/api/sessions/{id}/runs/{request_id}"),
                    "",
                    None,
                    "",
                )
                .await;
            if status_code == 200 {
                let status: serde_json::Value = serde_json::from_str(&body).unwrap();
                if status["status"] == "succeeded"
                    && status["run_id"]
                        .as_str()
                        .is_some_and(|run_id| run_id.starts_with("run_"))
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (persisted_status_code, _, persisted_body) = h
            .request(
                &format!("/api/sessions/{id}/runs/{request_id}"),
                "",
                None,
                "",
            )
            .await;
        assert_eq!(persisted_status_code, 200, "{persisted_body}");
        let persisted: serde_json::Value = serde_json::from_str(&persisted_body).unwrap();
        assert_eq!(persisted["status"], "succeeded");
        let run_id = persisted["run_id"].as_str().unwrap();
        h.state
            .runtime
            .finish_run_request(
                &SessionId::parse(id).unwrap(),
                request_id,
                Some(run_id),
                "interrupted",
            )
            .unwrap();
        let mut daemon_state = h.state.clone();
        daemon_state.daemon_mode = true;
        daemon_state.cancels = Arc::new(Mutex::new(HashMap::new()));
        let daemon_harness = OAuthHarness::with_state(daemon_state).await;
        let (interrupted_retry, _, interrupted_body) = daemon_harness
            .request(
                &format!("/api/sessions/{id}/runs"),
                "",
                Some(serde_json::json!({
                    "prompt":"idempotent",
                    "mock":true,
                    "auto_approve":true,
                    "confirmed":true,
                    "request_id":request_id
                })),
                "",
            )
            .await;
        assert_eq!(interrupted_retry, 409, "{interrupted_body}");
        assert!(interrupted_body.contains("inspect session before retrying"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_serves_css_and_sessions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "hello").unwrap();
        let store = blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap();
        let runtime = Arc::new(Runtime::new(store));
        let state = AppState {
            runtime,
            workspace: dir.path().to_path_buf(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: None,
            daemon_mode: false,
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app(state)).await.ok();
        });
        let (css_status, session_id, contents, listed) = tokio::task::spawn_blocking(move || {
            let css_url = format!("http://{addr}/vendor/components/button/button.css");
            let mut css_status = 0;
            for _ in 0..40 {
                match ureq::get(&css_url).call() {
                    Ok(ok) => {
                        css_status = ok.status();
                        break;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(25)),
                }
            }
            let created: serde_json::Value = ureq::post(&format!("http://{addr}/api/sessions"))
                .set("Content-Type", "application/json")
                .send_string(r#"{"title":"it"}"#)
                .unwrap()
                .into_json()
                .unwrap();
            let listed: serde_json::Value = ureq::get(&format!("http://{addr}/api/sessions"))
                .call()
                .unwrap()
                .into_json()
                .unwrap();
            let file: serde_json::Value =
                ureq::get(&format!("http://{addr}/api/workspace/file?path=README.md"))
                    .call()
                    .unwrap()
                    .into_json()
                    .unwrap();
            (
                css_status,
                created["id"].as_str().unwrap_or_default().to_owned(),
                file["contents"].as_str().unwrap_or_default().to_owned(),
                listed,
            )
        })
        .await
        .unwrap();
        if resolve_vendor("components/button/button.css").is_some() {
            assert_eq!(css_status, 200);
        }
        assert!(session_id.starts_with("ses_"));
        assert!(listed.as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"].as_str() == Some(session_id.as_str()))
                && rows.iter().all(|row| row.get("transcript").is_none())
        }));
        assert_eq!(contents, "hello");
        assert!(THINKING_ORBS_ENGINE.contains("resolvePreset"));
        assert!(THINKING_ORBS_HOST.contains("attachThinkingOrb"));
    }

    #[test]
    fn blora_css_imports_are_embedded() {
        let css = resolve_vendor("blora.css").expect("embedded design stylesheet");
        for line in css.lines() {
            let Some(rest) = line.trim().strip_prefix("@import \"") else {
                continue;
            };
            let href = rest.split('"').next().unwrap_or_default();
            let href = href.trim_start_matches("./");
            assert!(
                resolve_vendor(href).is_some(),
                "missing vendor file for @import {href}"
            );
        }
    }
}
