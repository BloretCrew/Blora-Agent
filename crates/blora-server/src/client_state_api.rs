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
    new_session_mode: Option<String>,
    new_session_permission_mode: Option<String>,
    new_session_provider: Option<String>,
    new_session_model: Option<String>,
    #[serde(default)]
    appearance: Option<std::collections::BTreeMap<String, String>>,
    /// Partial update of per-purpose model routes. An entry with an empty `model` clears that
    /// purpose; an empty map clears every route.
    #[serde(default)]
    model_routes: Option<std::collections::BTreeMap<String, ModelRouteBody>>,
}

#[derive(Deserialize)]
pub(super) struct ModelRouteBody {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
}

const APPEARANCE_TEXT_PREFIX: &str = "appearance-";

fn validate_appearance(
    update: &std::collections::BTreeMap<String, String>,
) -> Result<(), ApiError> {
    for (key, value) in update {
        let valid = match key.as_str() {
            "theme_palette" => matches!(
                value.as_str(),
                "mineral"
                    | "ice"
                    | "sand"
                    | "sage"
                    | "iris"
                    | "rose"
                    | "coral"
                    | "indigo"
                    | "graphite"
                    | "mono"
                    | "circuit"
                    | "dusk"
            ),
            "theme_scheme" => matches!(value.as_str(), "auto" | "dark" | "light" | "plain"),
            "focus_mode"
            | "hide_empty_sessions"
            | "hide_tools"
            | "user_message_tint"
            | "markdown_block_spacing"
            | "info_panel_bars" => matches!(value.as_str(), "true" | "false"),
            "image_protocol" => matches!(value.as_str(), "auto" | "kitty" | "unicode" | "off"),
            "inline_video" => matches!(value.as_str(), "poster" | "play" | "off"),
            _ => false,
        };
        if !valid {
            return Err(ApiError(format!(
                "invalid appearance preference {key}={value}"
            )));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct ShadowLabelBody {
    verdict: String,
}

fn validate_model_routes(
    update: &std::collections::BTreeMap<String, ModelRouteBody>,
) -> Result<Vec<(blora_runtime::ModelPurpose, blora_runtime::ModelRoute)>, ApiError> {
    let mut validated = Vec::with_capacity(update.len());
    for (key, route) in update {
        let purpose = blora_runtime::ModelPurpose::parse(key)
            .ok_or_else(|| ApiError(format!("unknown model purpose {key}")))?;
        let check = |name: &str, value: &str| -> Result<String, ApiError> {
            let value = value.trim();
            if value.len() > ROUTE_FIELD_MAX || value.chars().any(char::is_control) {
                return Err(ApiError(format!("invalid model route {name}")));
            }
            Ok(value.to_owned())
        };
        let model = check("model", &route.model)?;
        let provider = check("provider", &route.provider)?;
        if !model.is_empty() && provider.is_empty() {
            return Err(ApiError(
                "model route provider is required when model is set".to_owned(),
            ));
        }
        validated.push((purpose, blora_runtime::ModelRoute { provider, model }));
    }
    Ok(validated)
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
    let new_session = state
        .runtime
        .new_session_defaults()
        .map_err(ApiError::from)?;
    let model_routes = state.runtime.model_routes().map_err(ApiError::from)?;
    let mut appearance = std::collections::BTreeMap::new();
    for key in [
        "theme_palette",
        "theme_scheme",
        "focus_mode",
        "hide_empty_sessions",
        "hide_tools",
        "image_protocol",
        "inline_video",
        "user_message_tint",
        "markdown_block_spacing",
        "info_panel_bars",
    ] {
        if let Some(value) = state
            .runtime
            .tui_text_preference(&format!("{APPEARANCE_TEXT_PREFIX}{key}"))
            .map_err(ApiError::from)?
        {
            appearance.insert(key.to_owned(), value);
        }
    }
    Ok(serde_json::json!({
        "appearance": appearance,
        "reduce_motion": state.runtime.tui_reduce_motion().map_err(ApiError::from)?,
        "message_roles": state.runtime.tui_message_roles().map_err(ApiError::from)?,
        "onboarding_version": state.runtime.tui_onboarding_version().map_err(ApiError::from)?,
        "permission_mode": state.runtime.tui_permission_mode().map_err(ApiError::from)?,
        "permission_shadow_evaluation": state.runtime.tui_shadow_evaluation().map_err(ApiError::from)?,
        "permission_shadow_evaluations": state.runtime.list_shadow_evaluations(50).map_err(ApiError::from)?,
        "workspace_provider": workspace_default.as_ref().map(|default| default.provider.clone()),
        "workspace_model": workspace_default.as_ref().map(|default| default.model.clone()),
        "new_session_mode": new_session.mode,
        "new_session_permission_mode": new_session.permission_mode,
        "new_session_provider": new_session.provider,
        "new_session_model": new_session.model,
        "model_routes": model_routes,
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
    let permission_mode = body
        .permission_mode
        .as_deref()
        .map(|mode| {
            blora_runtime::PermissionMode::parse(mode)
                .ok_or_else(|| ApiError("unknown permission_mode".to_owned()))
        })
        .transpose()?;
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
    let workspace = workspace.map(validate_workspace_key).transpose()?;
    let route = match (body.provider.as_deref(), body.model.as_deref()) {
        (Some(provider), Some(model)) => Some((
            validate_route_field("provider", provider)?,
            validate_route_field("model", model)?,
        )),
        (None, None) => None,
        _ => {
            return Err(ApiError(
                "provider and model must be sent together".to_owned(),
            ));
        }
    };
    let new_session_update = if body.new_session_mode.is_some()
        || body.new_session_permission_mode.is_some()
        || body.new_session_provider.is_some()
        || body.new_session_model.is_some()
    {
        let current = state
            .runtime
            .new_session_defaults()
            .map_err(ApiError::from)?;
        let next_mode = body.new_session_mode.unwrap_or(current.mode);
        let next_perm = body
            .new_session_permission_mode
            .unwrap_or(current.permission_mode);
        let (next_provider, next_model) = match body.new_session_model {
            Some(ref m) if m.trim().is_empty() => (String::new(), String::new()),
            Some(m) => (body.new_session_provider.unwrap_or_default(), m),
            None => match body.new_session_provider {
                Some(p) => (p, current.model),
                None => (current.provider, current.model),
            },
        };
        Some(blora_storage::NewSessionDefaults {
            mode: next_mode,
            permission_mode: next_perm,
            provider: next_provider,
            model: next_model,
        })
    } else {
        None
    };
    if let Some(appearance) = &body.appearance {
        validate_appearance(appearance)?;
    }
    let model_route_updates = match &body.model_routes {
        Some(update) => validate_model_routes(update)?,
        None => Vec::new(),
    };
    if let Some(defaults) = &new_session_update {
        // Validate and normalize before any other preference is written.
        state
            .runtime
            .save_new_session_defaults(defaults)
            .map_err(|e| ApiError(e.to_string()))?;
    }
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
    if let Some(parsed) = permission_mode {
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
    if let Some(appearance) = &body.appearance {
        for (key, value) in appearance {
            state
                .runtime
                .set_tui_text_preference(&format!("{APPEARANCE_TEXT_PREFIX}{key}"), value)
                .map_err(ApiError::from)?;
        }
    }
    if body.model_routes.as_ref().is_some_and(|map| map.is_empty()) {
        state.runtime.clear_model_routes().map_err(ApiError::from)?;
    }
    for (purpose, route) in &model_route_updates {
        state
            .runtime
            .set_model_route(*purpose, &route.provider, &route.model)
            .map_err(ApiError::from)?;
    }
    let Some(workspace) = workspace else {
        return preferences_json(&state, None).map(Json);
    };
    if let Some((provider, model)) = route {
        state
            .runtime
            .set_tui_workspace_default(&workspace, &provider, &model)
            .map_err(ApiError::from)?;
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
    fn shadow_preference_field_decodes_both_values_and_omission() {
        let enabled: TuiPreferencesBody =
            serde_json::from_str(r#"{"permission_shadow_evaluation":true}"#).unwrap();
        let disabled: TuiPreferencesBody =
            serde_json::from_str(r#"{"permission_shadow_evaluation":false}"#).unwrap();
        let legacy: TuiPreferencesBody = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(enabled.permission_shadow_evaluation, Some(true));
        assert_eq!(disabled.permission_shadow_evaluation, Some(false));
        assert_eq!(legacy.permission_shadow_evaluation, None);
    }

    #[tokio::test]
    async fn shadow_preference_update_is_persisted_and_returned() {
        let runtime = Arc::new(blora_runtime::Runtime::from_store(
            Arc::new(blora_storage::SqliteStore::open_in_memory().unwrap()),
            blora_runtime::RuntimeConfig::legacy(),
        ));
        let state = AppState {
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
        };
        let response = update_tui_preferences(
            State(state.clone()),
            Json(TuiPreferencesBody {
                reduce_motion: None,
                message_roles: None,
                onboarding_version: None,
                permission_mode: None,
                permission_shadow_evaluation: Some(true),
                workspace: None,
                provider: None,
                model: None,
                new_session_mode: None,
                new_session_permission_mode: None,
                new_session_provider: None,
                new_session_model: None,
                appearance: None,
                model_routes: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(response.0["permission_shadow_evaluation"], true);
        assert_eq!(state.runtime.tui_shadow_evaluation().unwrap(), true);
        assert_eq!(
            preferences_json(&state, None).unwrap()["permission_shadow_evaluation"],
            true
        );
    }

    #[tokio::test]
    async fn appearance_preferences_round_trip_and_validate() {
        let state = test_state();
        let update: TuiPreferencesBody = serde_json::from_str(
            r#"{"appearance":{"theme_palette":"dusk","theme_scheme":"dark","focus_mode":"true"}}"#,
        )
        .unwrap();
        let saved = update_tui_preferences(State(state.clone()), Json(update))
            .await
            .unwrap();
        assert_eq!(saved.0["appearance"]["theme_palette"], "dusk");
        assert_eq!(saved.0["appearance"]["theme_scheme"], "dark");
        assert_eq!(saved.0["appearance"]["focus_mode"], "true");

        let empty: TuiPreferencesBody = serde_json::from_str("{}").unwrap();
        let reread = update_tui_preferences(State(state.clone()), Json(empty))
            .await
            .unwrap();
        assert_eq!(reread.0["appearance"]["theme_palette"], "dusk");

        let bad: TuiPreferencesBody =
            serde_json::from_str(r#"{"appearance":{"theme_palette":"neon"}}"#).unwrap();
        assert!(
            update_tui_preferences(State(state.clone()), Json(bad))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn model_routes_round_trip_and_validate() {
        let state = test_state();
        let update: TuiPreferencesBody = serde_json::from_str(
            r#"{"model_routes":{"subagent":{"provider":"crewrouter","model":"anthropic/claude-sonnet-4"},"title":{"provider":"openai","model":"gpt-4.1-mini"}}}"#,
        )
        .unwrap();
        let saved = update_tui_preferences(State(state.clone()), Json(update))
            .await
            .unwrap();
        assert_eq!(
            saved.0["model_routes"]["subagent"]["model"],
            "anthropic/claude-sonnet-4"
        );
        assert_eq!(saved.0["model_routes"]["title"]["provider"], "openai");

        // Empty model clears a single purpose without touching the others.
        let clear_one: TuiPreferencesBody =
            serde_json::from_str(r#"{"model_routes":{"title":{"model":""}}}"#).unwrap();
        let after_one = update_tui_preferences(State(state.clone()), Json(clear_one))
            .await
            .unwrap();
        assert!(after_one.0["model_routes"].get("title").is_none());
        assert_eq!(
            after_one.0["model_routes"]["subagent"]["provider"],
            "crewrouter"
        );

        // Invalid purpose or missing provider rejects without clobbering stored values.
        let unknown: TuiPreferencesBody =
            serde_json::from_str(r#"{"model_routes":{"nope":{"provider":"p","model":"m"}}}"#)
                .unwrap();
        assert!(
            update_tui_preferences(State(state.clone()), Json(unknown))
                .await
                .is_err()
        );
        let no_provider: TuiPreferencesBody =
            serde_json::from_str(r#"{"model_routes":{"recap":{"provider":"","model":"m"}}}"#)
                .unwrap();
        assert!(
            update_tui_preferences(State(state.clone()), Json(no_provider))
                .await
                .is_err()
        );
        assert_eq!(state.runtime.model_routes().unwrap().len(), 1);

        // Empty map clears every route.
        let clear_all: TuiPreferencesBody = serde_json::from_str(r#"{"model_routes":{}}"#).unwrap();
        let after_all = update_tui_preferences(State(state.clone()), Json(clear_all))
            .await
            .unwrap();
        assert_eq!(after_all.0["model_routes"], serde_json::json!({}));
        assert!(state.runtime.model_routes().unwrap().is_empty());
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

    #[tokio::test]
    async fn new_session_defaults_round_trip_via_preferences_api() {
        let state = test_state();
        let empty: TuiPreferencesBody = serde_json::from_str("{}").unwrap();
        let before = update_tui_preferences(State(state.clone()), Json(empty))
            .await
            .unwrap();
        assert_eq!(before.0["new_session_mode"], "");
        assert_eq!(before.0["new_session_model"], "");

        let update: TuiPreferencesBody = serde_json::from_str(
            r#"{"new_session_mode":"work","new_session_permission_mode":"acceptEdits","new_session_model":"crewrouter/gpt-5"}"#,
        )
        .unwrap();
        let saved = update_tui_preferences(State(state.clone()), Json(update))
            .await
            .unwrap();
        assert_eq!(saved.0["new_session_mode"], "work");
        assert_eq!(saved.0["new_session_permission_mode"], "acceptEdits");
        assert_eq!(saved.0["new_session_provider"], "crewrouter");
        assert_eq!(saved.0["new_session_model"], "gpt-5");

        // Partial update keeps untouched fields, clearing model clears both parts.
        let partial: TuiPreferencesBody =
            serde_json::from_str(r#"{"new_session_mode":"agent"}"#).unwrap();
        let after_partial = update_tui_preferences(State(state.clone()), Json(partial))
            .await
            .unwrap();
        assert_eq!(after_partial.0["new_session_mode"], "agent");
        assert_eq!(after_partial.0["new_session_model"], "gpt-5");

        // Invalid permission rejects without clobbering stored values or reduce_motion.
        let bad: TuiPreferencesBody = serde_json::from_str(
            r#"{"reduce_motion":true,"new_session_permission_mode":"not-a-perm"}"#,
        )
        .unwrap();
        assert!(
            update_tui_preferences(State(state.clone()), Json(bad))
                .await
                .is_err()
        );
        assert!(!state.runtime.tui_reduce_motion().unwrap());

        let clear: TuiPreferencesBody =
            serde_json::from_str(r#"{"new_session_model":""}"#).unwrap();
        let cleared = update_tui_preferences(State(state.clone()), Json(clear))
            .await
            .unwrap();
        assert_eq!(cleared.0["new_session_model"], "");
        assert_eq!(cleared.0["new_session_provider"], "");
        assert_eq!(cleared.0["new_session_mode"], "agent");
    }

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
    async fn invalid_tui_preferences_do_not_partially_write() {
        let state = test_state();
        state.runtime.set_tui_reduce_motion(false).unwrap();
        state.runtime.set_tui_permission_mode("auto").unwrap();
        let bodies = [
            r#"{"reduce_motion":true,"permission_mode":"not-a-mode"}"#,
            r#"{"reduce_motion":true,"workspace":"/work/\u0000bad"}"#,
            r#"{"reduce_motion":true,"workspace":"/work/project","provider":"openai"}"#,
            r#"{"reduce_motion":true,"workspace":"/work/project","provider":"  ","model":"gpt"}"#,
            r#"{"reduce_motion":true,"workspace":"/work/project","provider":"openai","model":"\u0007"}"#,
        ];
        for body in bodies {
            let parsed: TuiPreferencesBody = serde_json::from_str(body).unwrap();
            assert!(
                update_tui_preferences(State(state.clone()), Json(parsed))
                    .await
                    .is_err(),
                "{body}"
            );
            assert!(!state.runtime.tui_reduce_motion().unwrap(), "{body}");
            assert_eq!(
                state.runtime.tui_permission_mode().unwrap().as_deref(),
                Some("auto"),
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn valid_tui_preferences_update_globally_and_per_workspace() {
        let state = test_state();
        let response = update_tui_preferences(
            State(state.clone()),
            Json(serde_json::from_str(
                r#"{"reduce_motion":true,"permission_mode":"acceptEdits","workspace":"/work/project","provider":"openai","model":"gpt"}"#,
            ).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(response.0["reduce_motion"], true);
        assert_eq!(response.0["permission_mode"], "acceptEdits");
        assert_eq!(response.0["workspace_provider"], "openai");
        assert_eq!(response.0["workspace_model"], "gpt");
    }
}
