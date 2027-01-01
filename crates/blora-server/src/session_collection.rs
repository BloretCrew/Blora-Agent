// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session collection, search, preview, and creation endpoints.

use super::*;
use blora_storage::CreateSession;
use session_json::{SessionJson, SessionListItem, to_json};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/search", get(search_session_page))
        .route("/api/sessions/previews", post(session_previews))
}

#[derive(Deserialize)]
pub(crate) struct CreateBody {
    pub(crate) title: Option<String>,
    pub(crate) workspace: Option<String>,
    pub(crate) mode: Option<String>,
    #[serde(default)]
    pub(crate) provider: Option<String>,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) permission_mode: Option<String>,
    #[serde(default)]
    pub(crate) kind: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct SessionListQuery {
    q: Option<String>,
    #[serde(default)]
    include_children: bool,
    #[serde(default)]
    include_side: bool,
}

#[derive(Deserialize)]
pub(super) struct SessionSearchQuery {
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
pub(super) struct SessionPreviewsBody {
    ids: Vec<String>,
}

fn default_session_search_limit() -> usize {
    20
}

pub(super) async fn search_session_page(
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
    let runtime = state.runtime.clone();
    let search_q = query.q.clone();
    let owned_user_id = user.map(|user| user.id);
    let (hits, next) = tokio::task::spawn_blocking(move || {
        runtime.session_search_page_for_user(
            &search_q,
            limit,
            owned_user_id.as_deref(),
            cursor.as_ref(),
        )
    })
    .await
    .map_err(|error| ApiError(error.to_string()))?
    .map_err(ApiError::from)?;
    let hits = hits
        .into_iter()
        .filter(|hit| {
            SessionId::parse(&hit.session_id)
                .ok()
                .is_some_and(|session_id| {
                    !state.runtime.is_side_session(&session_id).unwrap_or(false)
                        && ensure_session(&state, &headers, &session_id).is_ok()
                })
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

pub(super) async fn session_previews(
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
    let runtime = state.runtime.clone();
    let preview_ids = ids.clone();
    let previews = tokio::task::spawn_blocking(move || {
        runtime.session_message_previews(&preview_ids)
    })
    .await
    .map_err(|error| ApiError(error.to_string()))?
    .map_err(ApiError::from)?
    .into_iter()
        .filter(|(id, _, _)| ensure_session(&state, &headers, id).is_ok())
        .map(|(id, last_sequence, preview)| {
            serde_json::json!({"id": id, "last_sequence": last_sequence, "preview": preview})
        })
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({"previews": previews})))
}

pub(super) async fn list_sessions(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<SessionListQuery>,
) -> Result<Json<Vec<SessionListItem>>, ApiError> {
    // Visibility is decided uniformly by ensure_session below, independent of
    // include_children. Filtering by user_id only when include_children=false
    // both bypassed user scoping for TUI clients and hid unowned (user_id IS NULL)
    // CLI/TUI sessions from logged-in Passport sessions that ensure_session
    // explicitly allows opening.
    current_user(&state, &headers)?;
    let runtime = state.runtime.clone();
    let search_q = query.q.filter(|value| !value.trim().is_empty());
    let include_children = query.include_children;
    let include_side = query.include_side;
    let sessions = tokio::task::spawn_blocking(move || {
        let sessions = if let Some(q) = search_q {
            runtime.search_sessions_for_user(&q, None)
        } else {
            runtime.list_sessions()
        }?;
        let mut visible = Vec::with_capacity(sessions.len());
        for session in sessions {
            if !include_children && session.parent_session_id.is_some() {
                continue;
            }
            if !include_side && runtime.is_side_session(&session.id).unwrap_or(false) {
                continue;
            }
            visible.push(session);
        }
        Ok::<_, blora_types::BloraError>(visible)
    })
    .await
    .map_err(|error| ApiError(error.to_string()))?
    .map_err(ApiError::from)?;
    let out = sessions
        .into_iter()
        .filter(|session| ensure_session(&state, &headers, &session.id).is_ok())
        .map(|session| SessionListItem {
            id: session.id.to_string(),
            parent_session_id: session.parent_session_id.as_ref().map(ToString::to_string),
            title: session.title,
            workspace_path: session.workspace_path,
            mode: session.mode.as_str().to_owned(),
            status: session.status.as_str().to_owned(),
            updated_at: session.updated_at.to_rfc3339(),
            last_sequence: session.last_sequence,
            run_status: session.latest_run_status.clone(),
            has_user_input: session.has_user_input,
        })
        .collect();
    Ok(Json(out))
}

pub(super) async fn create_session(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<CreateBody>,
) -> Result<Json<SessionJson>, ApiError> {
    let user = current_user(&state, &headers)?;
    if body.kind.as_deref().is_some_and(|kind| kind != "side") {
        return Err(ApiError("invalid session kind".to_owned()));
    }
    let workspace = workbench::bounded_path(&state, body.workspace.as_deref().unwrap_or("."))?
        .display()
        .to_string();
    let new_session_defaults = state
        .runtime
        .new_session_defaults()
        .map_err(ApiError::from)?;
    let mode = match body
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(m) => Mode::parse(m).map_err(ApiError::from)?,
        None if !new_session_defaults.mode.trim().is_empty() => {
            Mode::parse(new_session_defaults.mode.trim()).map_err(ApiError::from)?
        }
        None => Mode::Code,
    };
    let id = state
        .runtime
        .create_session(CreateSession {
            title: body.title,
            workspace_path: workspace.clone(),
            mode,
            parent_session_id: None,
        })
        .map_err(ApiError::from)?;
    // Apply per-session model routing from explicit body fields or new-conversation defaults.
    let route = match (
        body.provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty()),
        body.model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty()),
    ) {
        (Some(provider), Some(model)) => Some((provider.to_owned(), model.to_owned())),
        _ if !new_session_defaults.model.trim().is_empty()
            && !new_session_defaults.provider.trim().is_empty() =>
        {
            Some((
                new_session_defaults.provider.trim().to_owned(),
                new_session_defaults.model.trim().to_owned(),
            ))
        }
        _ => state
            .runtime
            .tui_workspace_default(&workspace)
            .ok()
            .flatten()
            .map(|d| (d.provider, d.model)),
    };
    if let Some((provider, model)) = route {
        state
            .runtime
            .set_session_routing(&id, provider, model)
            .map_err(ApiError::from)?;
    }
    let permission_text = body
        .permission_mode
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let stored = new_session_defaults.permission_mode.trim();
            if stored.is_empty() {
                None
            } else {
                Some(stored.to_owned())
            }
        });
    if let Some(text) = permission_text {
        let mode = blora_runtime::PermissionMode::parse(&text)
            .ok_or_else(|| ApiError(format!("unknown permission_mode: {text}")))?;
        state
            .runtime
            .set_permission_mode(&id, mode, "user")
            .map_err(ApiError::from)?;
    }
    if let Some(user) = user {
        state
            .runtime
            .set_session_user(&id, &user.id)
            .map_err(ApiError::from)?;
    }
    if body.kind.as_deref() == Some("side") {
        state
            .runtime
            .mark_side_session(&id)
            .map_err(ApiError::from)?;
    }
    to_json(&state, &id).map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    fn test_state() -> AppState {
        let runtime = Arc::new(blora_runtime::Runtime::from_store(
            Arc::new(blora_storage::SqliteStore::open_in_memory().unwrap()),
            blora_runtime::RuntimeConfig::legacy(),
        ));
        AppState {
            runtime,
            workspace: std::env::current_dir().unwrap(),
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
            desktop_tickets: Arc::default(),
            desktop_sessions: Arc::default(),
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance_file: None,
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Default::default(),
        }
    }

    #[tokio::test]
    async fn create_session_applies_new_session_defaults() {
        let state = test_state();
        state
            .runtime
            .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                mode: "work".to_owned(),
                permission_mode: "acceptEdits".to_owned(),
                provider: "crewrouter".to_owned(),
                model: "gpt-5".to_owned(),
            })
            .unwrap();

        let created = create_session(
            State(state.clone()),
            HttpHeaderMap::new(),
            Json(CreateBody {
                title: None,
                workspace: None,
                mode: None,
                provider: None,
                model: None,
                permission_mode: None,
                kind: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(created.provider.as_deref(), Some("crewrouter"));
        assert_eq!(created.model.as_deref(), Some("gpt-5"));
        assert_eq!(created.mode, "work");
        assert_eq!(created.permission_mode.as_deref(), Some("acceptEdits"));

        // Explicit fields override defaults.
        let explicit = create_session(
            State(state.clone()),
            HttpHeaderMap::new(),
            Json(CreateBody {
                title: None,
                workspace: None,
                mode: Some("agent".to_owned()),
                provider: Some("openai".to_owned()),
                model: Some("gpt-4o".to_owned()),
                permission_mode: Some("plan".to_owned()),
                kind: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(explicit.provider.as_deref(), Some("openai"));
        assert_eq!(explicit.model.as_deref(), Some("gpt-4o"));
        assert_eq!(explicit.mode, "agent");
        assert_eq!(explicit.permission_mode.as_deref(), Some("plan"));
    }
}
