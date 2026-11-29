// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session run status API and safe interrupted-run evidence projection.

use super::*;
use std::collections::HashMap;

#[derive(Serialize)]
pub(super) struct RunStatus {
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

pub(super) async fn session_run_status(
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
