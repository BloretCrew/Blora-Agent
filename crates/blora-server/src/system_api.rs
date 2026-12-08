// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Health, runtime integrations, and effective server settings endpoints.

use super::*;

pub(super) async fn health(instance_id: Option<String>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "service": "blora-daemon",
        "protocol_version": 1,
        "status": "ready",
        "instance_id": instance_id,
        "capabilities": ["sessions.read", "sessions.create", "sessions.search", "sessions.previews", "runs.status", "runs.cancel_by_request", "events.history", "clients.lease", "daemon.atomic_stop", "runs.interrupted", "runs.recovery_checklist", "connector.status", "connector.pair", "connector.reconnect", "connector.unpair"],
    }))
}

pub(super) async fn mcp_servers(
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

pub(super) async fn plugins(State(state): State<AppState>) -> Json<serde_json::Value> {
    let plugins = state.runtime.list_plugins(&state.workspace);
    Json(serde_json::json!({
        "plugins": plugins.iter().map(|plugin| plugin.name.clone()).collect::<Vec<_>>(),
    }))
}

pub(super) async fn settings(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Json<serde_json::Value> {
    let plugins = state.runtime.list_plugins(&state.workspace);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn health_advertises_connector_capabilities() {
        let Json(value) = health(None).await;
        let capabilities = value["capabilities"].as_array().unwrap();
        for capability in [
            "connector.status",
            "connector.pair",
            "connector.reconnect",
            "connector.unpair",
        ] {
            assert!(
                capabilities
                    .iter()
                    .any(|item| item.as_str() == Some(capability)),
                "health is missing {capability}"
            );
        }
    }
}
