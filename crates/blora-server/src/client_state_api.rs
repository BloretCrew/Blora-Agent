// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! TUI preference and per-session editor workspace APIs.

use super::*;

#[derive(Deserialize)]
pub(super) struct TuiPreferencesBody {
    reduce_motion: Option<bool>,
    message_roles: Option<bool>,
    sidebar_mode: Option<String>,
    sidebar_attention_scope: Option<String>,
    onboarding_version: Option<u32>,
}

pub(super) async fn tui_preferences(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(serde_json::json!({
        "reduce_motion": state.runtime.tui_reduce_motion().map_err(ApiError::from)?,
        "message_roles": state.runtime.tui_message_roles().map_err(ApiError::from)?,
        "sidebar_mode": state.runtime.tui_sidebar_mode().map_err(ApiError::from)?,
        "sidebar_attention_scope": state.runtime.tui_sidebar_attention_scope().map_err(ApiError::from)?,
        "onboarding_version": state.runtime.tui_onboarding_version().map_err(ApiError::from)?,
    })))
}

pub(super) async fn update_tui_preferences(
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
    if let Some(mode) = body.sidebar_mode {
        state
            .runtime
            .set_tui_sidebar_mode(&mode)
            .map_err(ApiError::from)?;
    }
    if let Some(scope) = body.sidebar_attention_scope {
        state
            .runtime
            .set_tui_sidebar_attention_scope(&scope)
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

pub(super) async fn session_editor_workspace(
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
        session_editor_workspace::validate_editor_workspace_state(value)?;
    }
    Ok(Json(serde_json::json!({"state":stored})))
}

pub(super) async fn update_session_editor_workspace(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<session_editor_workspace::SessionEditorWorkspaceBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = SessionId::parse(&id)?;
    ensure_session(&state, &headers, &id)?;
    session_editor_workspace::validate_editor_workspace_state(&body.state)?;
    let key = format!("daemon-session:{}", id.as_str());
    state
        .runtime
        .set_tui_editor_workspace(&key, &body.state)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"saved":true,"session_id":id})))
}
