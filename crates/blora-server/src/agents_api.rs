// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session-authorized subagent control endpoints.

use super::*;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions/{id}/agents", get(list_agents))
        .route("/api/agents/{id}/steer", post(steer_agent))
        .route("/api/agents/{id}/cancel", post(cancel_agent))
        .route("/api/agents/{id}/resume", post(resume_agent))
}
use crate::run_controls::SteerBody;
use blora_runtime::RunOptions;
use blora_types::AgentId;

fn agent_error(error: blora_types::BloraError) -> ApiError {
    use blora_types::BloraError;
    match error {
        BloraError::AgentNotFound(_) | BloraError::SessionNotFound(_) => {
            ApiError::not_found(&error.to_string())
        }
        BloraError::IllegalTransition { .. } | BloraError::Policy(_) => {
            ApiError::conflict(error.to_string())
        }
        BloraError::AgentCapacity(message) => ApiError::too_many_requests(message),
        BloraError::Cancelled => ApiError::unavailable("subagent execution is shutting down"),
        BloraError::Storage(_) | BloraError::Event(_) => {
            ApiError::internal("subagent state could not be persisted or loaded")
        }
        _ => ApiError::from(error),
    }
}

#[cfg(test)]
mod tests {
    use super::agent_error;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use blora_types::BloraError;

    fn status(error: BloraError) -> StatusCode {
        agent_error(error).into_response().status()
    }

    #[test]
    fn resume_errors_map_to_actionable_http_statuses() {
        assert_eq!(
            status(BloraError::AgentNotFound("agent".to_owned())),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(BloraError::IllegalTransition {
                from: "running".to_owned(),
                to: "resumed".to_owned(),
            }),
            StatusCode::CONFLICT
        );
        assert_eq!(
            status(BloraError::AgentCapacity("capacity exhausted".to_owned())),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            status(BloraError::Storage("write failed".to_owned())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}

#[derive(Deserialize, Default)]
pub(super) struct AgentListQuery {
    status: Option<String>,
    #[serde(default)]
    include_descendants: bool,
}

#[derive(Serialize)]
pub(super) struct AgentJson {
    agent_id: String,
    parent_session_id: String,
    child_session_id: String,
    role: String,
    status: String,
    summary: Option<String>,
    depth: u32,
    duration_ms: u64,
    input_tokens: u64,
    output_tokens: u64,
    tokens: u64,
    turns: u32,
    progress: Option<String>,
    cancel_requested: bool,
    owner_online: bool,
}

pub(super) async fn list_agents(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Query(query): Query<AgentListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let status = query.status.as_deref();
    if status.is_some_and(|status| {
        !matches!(
            status,
            "queued" | "running" | "completed" | "failed" | "cancelled" | "interrupted"
        )
    }) {
        return Err(ApiError("unsupported agent status filter".to_owned()));
    }
    let agents = state
        .runtime
        .list_subagent_details(&session_id, status, query.include_descendants)
        .map_err(agent_error)?
        .into_iter()
        .map(|agent| AgentJson {
            agent_id: agent.agent_id.to_string(),
            parent_session_id: agent.parent_session_id.to_string(),
            child_session_id: agent.child_session_id.to_string(),
            role: agent.role,
            status: agent.status,
            summary: agent.summary,
            depth: agent.depth,
            duration_ms: agent.duration_ms,
            input_tokens: agent.input_tokens,
            output_tokens: agent.output_tokens,
            tokens: agent.input_tokens.saturating_add(agent.output_tokens),
            turns: agent.turns,
            progress: agent.progress,
            cancel_requested: agent.cancel_requested,
            owner_online: agent.owner_online,
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "session_id": session_id,
        "include_descendants": query.include_descendants,
        "status": status,
        "agents": agents,
    })))
}

#[derive(Deserialize)]
pub(super) struct ResumeAgentBody {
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

fn ensure_agent(
    state: &AppState,
    headers: &HttpHeaderMap,
    agent_id: &AgentId,
) -> Result<blora_storage::AgentRecord, ApiError> {
    let agent = state.runtime.get_subagent(agent_id).map_err(agent_error)?;
    ensure_session(state, headers, &agent.parent_session_id)?;
    Ok(agent)
}

pub(super) async fn resume_agent(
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
    let _admission = state
        .run_admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(ApiError::unavailable("daemon is stopping"));
    }
    let run_id = state
        .runtime
        .resume_subagent_with_run(&agent_id, &body.prompt, &options)
        .map_err(agent_error)?;
    Ok(Json(
        serde_json::json!({ "agent_id": agent_id, "resumed": true, "run_id": run_id }),
    ))
}

pub(super) async fn steer_agent(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SteerBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent_id = AgentId::parse(&id).map_err(ApiError::from)?;
    ensure_agent(&state, &headers, &agent_id)?;
    let message_id = state
        .runtime
        .queue_subagent_steer(&agent_id, &body.message)
        .map_err(agent_error)?
        .ok_or_else(|| ApiError::conflict("subagent is not accepting messages"))?;
    Ok(Json(
        json!({"queued": true, "agent_id": id, "message_id": message_id.to_string()}),
    ))
}

pub(super) async fn cancel_agent(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let agent_id = AgentId::parse(&id).map_err(ApiError::from)?;
    ensure_agent(&state, &headers, &agent_id)?;
    let (outcome, owner_online) = state
        .runtime
        .request_subagent_cancel_with_owner(&agent_id)
        .map_err(agent_error)?;
    let outcome = match outcome {
        blora_runtime::SubagentCancel::Requested => {
            json!({"status": "requested", "cancel_requested": true})
        }
        blora_runtime::SubagentCancel::AlreadyRequested => {
            json!({"status": "already_requested", "cancel_requested": true})
        }
        blora_runtime::SubagentCancel::AlreadyTerminal => {
            json!({"status": "already_terminal", "cancel_requested": false})
        }
    };
    Ok(Json(
        json!({"agent_id": id, "outcome": outcome, "owner_online": owner_online}),
    ))
}
