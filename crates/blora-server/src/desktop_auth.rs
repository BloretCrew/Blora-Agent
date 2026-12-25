// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Short-lived bootstrap exchange for a local desktop WebView.

use super::*;
use crate::auth_policy::daemon_control_authorized;
use axum::http::StatusCode;
use axum::response::IntoResponse;

const TICKET_LIFETIME: Duration = Duration::from_secs(30);
const SESSION_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

pub(super) async fn create_ticket(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !state.daemon_mode || !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    let now = std::time::Instant::now();
    let ticket = uuid::Uuid::new_v4().to_string();
    let mut tickets = state
        .desktop_tickets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    tickets.retain(|_, expiry| *expiry > now);
    tickets.insert(ticket.clone(), now + TICKET_LIFETIME);
    Ok(Json(
        json!({"ticket": ticket, "path": "/desktop/session", "expires_in": 30}),
    ))
}

pub(super) async fn exchange(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let now = std::time::Instant::now();
    let ticket = query.get("ticket").map(String::as_str).unwrap_or_default();
    let accepted = {
        let mut tickets = state
            .desktop_tickets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tickets.remove(ticket).is_some_and(|expiry| expiry > now)
    };
    if !accepted {
        return (
            StatusCode::UNAUTHORIZED,
            "登录地址已失效，请重新打开 Blora Agent",
        )
            .into_response();
    }
    let session = uuid::Uuid::new_v4().to_string();
    let mut sessions = state
        .desktop_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sessions.retain(|_, expiry| *expiry > now);
    sessions.insert(session.clone(), now + SESSION_LIFETIME);
    drop(sessions);
    let cookie = format!(
        "blora_desktop_session={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        SESSION_LIFETIME.as_secs()
    );
    let mut response = axum::response::Redirect::to("/").into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("UUID and numeric cookie are valid header values"),
    );
    response
}

pub(super) fn authorized(state: &AppState, headers: &HttpHeaderMap) -> bool {
    let Some(session) = crate::auth_policy::cookie_value(headers, "blora_desktop_session") else {
        return false;
    };
    let now = std::time::Instant::now();
    let mut sessions = state
        .desktop_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sessions.retain(|_, expiry| *expiry > now);
    sessions.contains_key(&session)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> AppState {
        let dir = tempfile::tempdir().unwrap();
        let store = blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap();
        let runtime = Arc::new(blora_runtime::Runtime::new(store));
        AppState {
            runtime,
            workspace: dir.keep(),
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
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Default::default(),
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance_file: None,
        }
    }

    #[tokio::test]
    async fn a_desktop_ticket_is_single_use() {
        let state = state();
        let headers = HttpHeaderMap::from_iter([(
            axum::http::HeaderName::from_static("x-blora-daemon-control"),
            HeaderValue::from_static("control"),
        )]);
        let Json(created) = create_ticket(State(state.clone()), headers).await.unwrap();
        let query = HashMap::from([(
            "ticket".to_owned(),
            created["ticket"].as_str().unwrap().to_owned(),
        )]);
        assert_eq!(
            exchange(State(state.clone()), Query(query.clone()))
                .await
                .status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            exchange(State(state), Query(query)).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn the_control_token_is_required_to_create_a_ticket() {
        let state = state();
        let rejected = create_ticket(State(state.clone()), HttpHeaderMap::new())
            .await
            .unwrap_err();
        assert_eq!(rejected.into_response().status(), StatusCode::UNAUTHORIZED);
        assert!(state.desktop_tickets.lock().unwrap().is_empty());
    }
}
