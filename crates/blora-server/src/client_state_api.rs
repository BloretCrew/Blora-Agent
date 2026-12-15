// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! TUI preference and per-session editor workspace APIs.

use super::*;

const WORKSPACE_KEY_MAX: usize = 1024;
const ROUTE_FIELD_MAX: usize = 200;

#[derive(Deserialize)]
pub(super) struct TuiPreferencesBody {
    reduce_motion: Option<bool>,
    message_roles: Option<bool>,
    onboarding_version: Option<u32>,
    #[serde(default)]
    permission_mode: Option<String>,
    permission_shadow_evaluation: Option<bool>,
    workspace: Option<String>,
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ShadowLabelBody {
    verdict: String,
}

pub(super) fn validate_workspace_key(value: &str) -> Result<String, ApiError> {
    let value = value.trim();
    if value.is_empty() || value.len() > WORKSPACE_KEY_MAX || value.chars().any(char::is_control) {
        return Err(ApiError("invalid workspace key".to_owned()));
    }
    Ok(value.to_owned())
}

fn validate_route_field(name: &str, value: &str) -> Result<String, ApiError> {
    let value = value.trim();
    if value.is_empty() || value.len() > ROUTE_FIELD_MAX || value.chars().any(char::is_control) {
        return Err(ApiError(format!("invalid {name}")));
    }
    Ok(value.to_owned())
}

fn preferences_json(
    state: &AppState,
    workspace: Option<&str>,
) -> Result<serde_json::Value, ApiError> {
    let workspace_default = match workspace {
        Some(key) => state
            .runtime
            .tui_workspace_default(key)
            .map_err(ApiError::from)?,
        None => None,
    };
    Ok(serde_json::json!({
        "reduce_motion": state.runtime.tui_reduce_motion().map_err(ApiError::from)?,
        "message_roles": state.runtime.tui_message_roles().map_err(ApiError::from)?,
        "onboarding_version": state.runtime.tui_onboarding_version().map_err(ApiError::from)?,
        "permission_mode": state.runtime.tui_permission_mode().map_err(ApiError::from)?,
        "permission_shadow_evaluation": state.runtime.tui_shadow_evaluation().map_err(ApiError::from)?,
        "permission_shadow_evaluations": state.runtime.list_shadow_evaluations(50).map_err(ApiError::from)?,
        "workspace_provider": workspace_default.as_ref().map(|default| default.provider.clone()),
        "workspace_model": workspace_default.as_ref().map(|default| default.model.clone()),
    }))
}

pub(super) async fn tui_preferences(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let workspace = match query.get("workspace").map(String::as_str) {
        Some(raw) if !raw.trim().is_empty() => Some(validate_workspace_key(raw)?),
        _ => None,
    };
    preferences_json(&state, workspace.as_deref()).map(Json)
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
    if let Some(version) = body.onboarding_version {
        state
            .runtime
            .complete_tui_onboarding(version)
            .map_err(ApiError::from)?;
    }
    if let Some(mode) = body.permission_mode {
        let parsed = blora_runtime::PermissionMode::parse(&mode)
            .ok_or_else(|| ApiError("unknown permission_mode".to_owned()))?;
        state
            .runtime
            .set_tui_permission_mode(parsed.as_str())
            .map_err(ApiError::from)?;
    }
    if let Some(enabled) = body.permission_shadow_evaluation {
        state
            .runtime
            .set_tui_shadow_evaluation(enabled)
            .map_err(ApiError::from)?;
    }
    let has_route_fields = body.provider.is_some() || body.model.is_some();
    let workspace = body
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if has_route_fields && workspace.is_none() {
        return Err(ApiError(
            "workspace is required with provider/model".to_owned(),
        ));
    }
    let Some(workspace) = workspace else {
        return preferences_json(&state, None).map(Json);
    };
    let workspace = validate_workspace_key(workspace)?;
    match (body.provider.as_deref(), body.model.as_deref()) {
        (Some(provider), Some(model)) => {
            let provider = validate_route_field("provider", provider)?;
            let model = validate_route_field("model", model)?;
            state
                .runtime
                .set_tui_workspace_default(&workspace, &provider, &model)
                .map_err(ApiError::from)?;
        }
        (None, None) => {}
        _ => {
            return Err(ApiError(
                "provider and model must be sent together".to_owned(),
            ));
        }
    }
    preferences_json(&state, Some(&workspace)).map(Json)
}

pub(super) async fn label_shadow_evaluation(
    State(state): State<AppState>,
    Path(candidate_id): Path<String>,
    Json(body): Json<ShadowLabelBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !matches!(body.verdict.as_str(), "allow" | "deny" | "ask") {
        return Err(ApiError("invalid shadow verdict".to_owned()));
    }
    state
        .runtime
        .label_shadow_evaluation(&candidate_id, &body.verdict)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"saved": true})))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_tui_preferences_requests_without_permission_mode_still_decode() {
        let body: TuiPreferencesBody = serde_json::from_str(
            r#"{"reduce_motion":true,"message_roles":false,"onboarding_version":2}"#,
        )
        .unwrap();
        assert!(body.permission_mode.is_none());
        assert!(body.permission_shadow_evaluation.is_none());
        assert_eq!(body.reduce_motion, Some(true));
        assert_eq!(body.message_roles, Some(false));
    }

    #[test]
    fn workspace_keys_reject_empty_control_and_oversized_values() {
        assert_eq!(
            validate_workspace_key("  /work/project  ").ok().as_deref(),
            Some("/work/project")
        );
        assert!(validate_workspace_key("").is_err());
        assert!(validate_workspace_key("   ").is_err());
        assert!(validate_workspace_key("/work/\u{0}bad").is_err());
        assert!(validate_workspace_key(&"a".repeat(WORKSPACE_KEY_MAX + 1)).is_err());
        assert!(validate_workspace_key("/work/项目").is_ok());
    }

    #[test]
    fn route_fields_are_trimmed_and_bounded() {
        assert_eq!(
            validate_route_field("provider", " openai ").ok().as_deref(),
            Some("openai")
        );
        assert!(validate_route_field("provider", "   ").is_err());
        assert!(validate_route_field("model", "m\u{7}").is_err());
        assert!(validate_route_field("model", &"m".repeat(ROUTE_FIELD_MAX + 1)).is_err());
    }
}
