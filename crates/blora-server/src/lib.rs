// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Local HTTP API. The Web UI only talks to this surface.

mod workbench;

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
use blora_types::{AgentId, ApprovalId, Mode, SessionId, TaskId, TeamId, TeamTaskId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
#[derive(Clone)]
struct AppState {
    runtime: Arc<Runtime>,
    workspace: PathBuf,
    cancels: Arc<Mutex<HashMap<String, CancelToken>>>,
    require_auth: bool,
    passport: Option<PassportConfig>,
    device_attempts: Arc<Mutex<HashMap<String, DeviceAttempt>>>,
    passport_sessions: Arc<Mutex<HashMap<String, (String, std::time::Instant)>>>,
}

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
}

#[derive(Serialize)]
struct SessionJson {
    run_status: Option<String>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<blora_content::AttachmentRef>,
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
    let tick_runtime = runtime.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            let runtime = tick_runtime.clone();
            let _ = tokio::task::spawn_blocking(move || runtime.pump()).await;
        }
    });
    let state = AppState {
        runtime,
        workspace,
        cancels: Arc::new(Mutex::new(HashMap::new())),
        require_auth,
        passport: passport_config(),
        device_attempts: Arc::new(Mutex::new(HashMap::new())),
        passport_sessions: Arc::new(Mutex::new(HashMap::new())),
    };
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|err| err.to_string())?;
    tracing::info!("listening on {bind}");
    axum::serve(listener, app(state))
        .await
        .map_err(|err| err.to_string())
}

fn app(state: AppState) -> Router {
    Router::new()
        .merge(workbench::routes())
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
        .route("/api/sessions/{id}/events", get(session_events))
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
        .route("/api/usage", get(usage))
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
        .route("/api/workspace/file", get(workspace_file))
        .route("/api/settings", get(settings))
        .route("/api/login", post(login))
        .route(
            "/api/marketplace",
            get(marketplace).post(install_market_plugin),
        )
        .route("/ws", get(ws_upgrade))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            gateway_auth,
        ))
        .layer(CorsLayer::new())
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
    if state.require_auth && ((path.starts_with("/api/") && !public_api) || path == "/ws") {
        if let Err(err) = current_user(&state, request.headers()) {
            return err.into_response();
        }
    }
    next.run(request).await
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
    let Some(disk) = resolve_vendor(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match std::fs::read_to_string(&disk) {
        Ok(body) if path.ends_with(".css") => css_owned(body),
        Ok(body) => js_owned(body),
        Err(_) if path == "blora.css" => css(
            ":root { --blora-background:#faf7f8; --blora-text:#2a1f24; --blora-primary:#9f5964; }",
        ),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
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

fn vendor_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../blora-design")
}

fn resolve_vendor(request: &str) -> Option<PathBuf> {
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
    let root = vendor_root();
    let disk = match request {
        "layout.css" | "layout.global.js" => {
            root.join("addons/layout/dist").join(path.file_name()?)
        }
        "theming.css" | "theming.global.js" => {
            root.join("addons/theming/dist").join(path.file_name()?)
        }
        "markdown.css" | "markdown.global.js" => {
            root.join("addons/markdown/dist").join(path.file_name()?)
        }
        _ => root.join("packages/blora-design/dist").join(path),
    };
    disk.is_file().then_some(disk)
}

#[derive(Deserialize)]
struct SessionListQuery {
    q: Option<String>,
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
}

#[derive(Deserialize)]
struct PermissionBody {
    permission_mode: String,
}

async fn set_permission(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<PermissionBody>,
) -> Result<Json<Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let mode = PermissionMode::parse(&body.permission_mode)
        .ok_or_else(|| ApiError(format!("unknown permission_mode: {}", body.permission_mode)))?;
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
) -> Result<Json<SessionJson>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    workbench::idle(&state, &session_id)?;
    let mode = Mode::parse(&body.mode).map_err(ApiError::from)?;
    state
        .runtime
        .set_session_mode(&session_id, mode)
        .map_err(ApiError::from)?;
    to_json(&state, &session_id).map(Json)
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

async fn run_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RunBody>,
) -> Result<Json<SessionJson>, ApiError> {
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
        let mut active = state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.contains_key(&id) {
            return Err(ApiError("session is running".to_owned()));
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

async fn session_events(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Sse<impl tokio_stream::Stream<Item = std::result::Result<Event, Infallible>>>, ApiError>
{
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let runtime = state.runtime.clone();
    let (tx, rx) = mpsc::channel::<std::result::Result<Event, Infallible>>(64);
    // Subscribe before the initial snapshot so nothing appended in between is lost.
    let receiver = runtime.subscribe();
    tokio::task::spawn_blocking(move || {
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
        let Ok(projection) = runtime.show_session(&session_id) else {
            return;
        };
        let status = projection
            .runs
            .last()
            .map(|run| run.status.as_str().to_owned());
        if tx
            .blocking_send(Ok(make(
                projection.last_sequence,
                "snapshot",
                status.as_deref(),
                serde_json::Value::Null,
            )))
            .is_err()
        {
            return;
        }
        loop {
            match receiver.recv_timeout(Duration::from_secs(15)) {
                Ok(event) if event.session_id == session_id => {
                    let status = runtime
                        .show_session(&session_id)
                        .ok()
                        .and_then(|p| p.runs.last().map(|run| run.status.as_str().to_owned()));
                    // Small payloads ride along so clients can render deltas without a
                    // round trip; bulky tool output is fetched on demand instead.
                    let payload = if event.event_type == "tool.output" {
                        serde_json::Value::Null
                    } else {
                        event.payload.clone()
                    };
                    if tx
                        .blocking_send(Ok(make(
                            event.sequence,
                            &event.event_type,
                            status.as_deref(),
                            payload,
                        )))
                        .is_err()
                    {
                        return;
                    }
                }
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if tx.is_closed() {
                        return;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default()))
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
    let contents = state
        .runtime
        .read_workspace_file(&workspace, &query.path)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "path": query.path,
        "contents": contents,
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
    let session_id = query.session.as_deref().map(SessionId::parse).transpose()?;
    if let Some(id) = &session_id {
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

async fn plugins(State(state): State<AppState>) -> Json<serde_json::Value> {
    let plugins = state.runtime.list_plugins(&state.workspace);
    Json(serde_json::json!({
        "plugins": plugins.iter().map(|plugin| plugin.name.clone()).collect::<Vec<_>>(),
    }))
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
    Ok(SessionJson {
        run_status: projection
            .runs
            .last()
            .map(|run| run.status.as_str().to_owned()),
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
                    out.push(TranscriptJson {
                        kind: "tools".to_owned(),
                        text: if session.mode == Mode::Imagine {
                            imagine_tool_text(&group)
                        } else {
                            blora_session::summarize_tool_run(&group, false)
                        },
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
                    },
                    TranscriptItem::Assistant { text, .. } => TranscriptJson {
                        kind: "assistant".to_owned(),
                        text: text.clone(),
                        attachments: Vec::new(),
                    },
                    TranscriptItem::Tool { .. } => unreachable!(),
                    TranscriptItem::System { summary, .. } => TranscriptJson {
                        kind: "system".to_owned(),
                        text: summary.clone(),
                        attachments: Vec::new(),
                    },
                    TranscriptItem::Reasoning { text, .. } => TranscriptJson {
                        kind: "reasoning".to_owned(),
                        text: text.clone(),
                        attachments: Vec::new(),
                    },
                    TranscriptItem::Question {
                        question,
                        answer,
                        status,
                        ..
                    } => TranscriptJson {
                        kind: format!("question.{status}"),
                        text: match answer {
                            Some(answer) => format!("{question}\n→ {answer}"),
                            None => question.clone(),
                        },
                        attachments: Vec::new(),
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

fn css_owned(body: String) -> Response {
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

fn js_owned(body: String) -> Response {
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

        for action in ["status", "files", "diff", "log"] {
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
        assert!(
            json["transcript"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["kind"] == "question.pending")
        );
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
        // The design sources are a separate checkout (see .gitignore), so skip
        // instead of failing on machines that only have the product repo.
        let Some(path) = resolve_vendor("components/alert/alert.css") else {
            eprintln!("skipping: blora-design checkout is not present");
            return;
        };
        assert!(path.ends_with("alert.css"));
        assert!(std::fs::read_to_string(path).unwrap().contains("blora"));
    }

    #[test]
    fn serves_foundation_imports_and_addons() {
        // Path traversal and extension checks do not depend on the design
        // checkout, so keep them unconditional.
        assert!(resolve_vendor("../secret.css").is_none());
        assert!(resolve_vendor("components/alert/alert.rs").is_none());
        if resolve_vendor("tokens.css").is_none() {
            eprintln!("skipping: blora-design checkout is not present");
            return;
        }
        assert!(resolve_vendor("tokens.css").is_some());
        assert!(resolve_vendor("foundations/reset.css").is_some());
        assert!(resolve_vendor("foundations/base.css").is_some());
        assert!(resolve_vendor("foundations/layout.css").is_some());
        assert!(
            resolve_vendor("layout.css")
                .unwrap()
                .to_string_lossy()
                .contains("addons/layout")
        );
        assert!(
            resolve_vendor("markdown.css")
                .unwrap()
                .to_string_lossy()
                .contains("addons/markdown")
        );
        assert!(resolve_vendor("markdown.global.js").is_some());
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
    fn blora_css_imports_are_on_disk() {
        let Some(path) = resolve_vendor("blora.css") else {
            eprintln!("skipping: blora-design checkout is not present");
            return;
        };
        let css = std::fs::read_to_string(path).unwrap();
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
