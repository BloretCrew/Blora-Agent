// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session run status API and safe interrupted-run evidence projection.

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunBody {
    prompt: String,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
    #[serde(default)]
    auto_approve: bool,
    #[serde(default)]
    permission_mode: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    worktree: bool,
    #[serde(default)]
    attachments: Vec<blora_content::AttachmentRef>,
    #[serde(default)]
    output_schema: Option<Value>,
}

pub(super) struct CancelMapCleanup {
    pub(super) map: Arc<Mutex<HashMap<String, CancelToken>>>,
    pub(super) id: String,
}

impl Drop for CancelMapCleanup {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions/{id}/run", post(run_session))
        .route("/api/sessions/{id}/runs", post(start_session_run))
        .route(
            "/api/sessions/{id}/runs/{request_id}",
            get(session_run_status),
        )
        .route(
            "/api/sessions/{id}/runs/{request_id}/cancel",
            post(cancel_run_request),
        )
        .route(
            "/api/sessions/{id}/runs/{request_id}/recovery-ack",
            post(acknowledge_interrupted_run),
        )
}

#[derive(Serialize)]
pub(super) struct RunStatus {
    session_id: String,
    request_id: String,
    run_id: Option<String>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_replacement_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_guidance: Option<crate::run_recovery::Guidance>,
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
    let recovery_guidance =
        interrupted.then(|| crate::run_recovery::guidance(&events, record.run_id.as_deref()));
    Ok(Json(RunStatus {
        session_id: id,
        request_id,
        run_id: record.run_id,
        status: record.status,
        recovery_replacement_request_id,
        recovery_guidance,
    }))
}

/// Cancel exactly the run admitted under `request_id`.
///
/// The ledger check and the active-token lookup happen under the run-admission
/// lock, so another admitted run cannot replace this request between the state
/// check and `CancelToken::cancel`. Repeated cancellation of still-active
/// requests is idempotent; terminal requests return `409 run_not_active`
/// instead of cancelling whichever run happens to be active now.
pub(super) async fn cancel_run_request(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, request_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let _admission = state
        .run_admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let record = state
        .runtime
        .get_run_request(&session_id, &request_id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found("run_request_not_found"))?;
    if record.status != "running" {
        return Err(ApiError::conflict("run_not_active"));
    }
    let token = state
        .cancels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&id)
        .cloned();
    let Some(token) = token else {
        return Err(ApiError::conflict("run_not_active"));
    };
    token.cancel();
    Ok(Json(serde_json::json!({
        "cancelled": true,
        "session_id": id,
        "request_id": request_id,
        "run_id": record.run_id,
    })))
}

#[derive(Deserialize)]
pub(super) struct RecoveryAckBody {
    client_id: String,
    replacement_request_id: String,
    history_reviewed: bool,
    tool_evidence_reviewed: bool,
    workspace_reviewed: bool,
    external_systems_reviewed: bool,
}

#[derive(Serialize)]
pub(super) struct RecoveryAckResponse {
    acknowledged: bool,
    side_effects_verified: bool,
    sequence: u64,
    history_reviewed: bool,
    tool_evidence_reviewed: bool,
    workspace_reviewed: bool,
    external_systems_reviewed: bool,
}

pub(super) async fn acknowledge_interrupted_run(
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
pub(super) async fn start_session_run(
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

pub(crate) fn submit_run(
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
        hasher.update(options.provider.as_bytes());
        hasher.update(options.model.as_bytes());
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
    // Pin the run id before spawning: the first canonical event (`run.started`)
    // must already be correlatable to this request by the connector relay.
    // A paused run is resumed under its existing id so the session stays one
    // logical run.
    let paused_run = state
        .runtime
        .last_paused_run(&session_id)
        .map_err(ApiError::from)?;
    let resuming = paused_run.is_some();
    let execution_id = paused_run.unwrap_or_else(RunId::generate);
    if let Err(error) = state.runtime.finish_run_request(
        &session_id,
        &request_id,
        Some(execution_id.as_str()),
        "running",
    ) {
        state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
        return Err(ApiError::from(error));
    }
    let runtime = state.runtime.clone();
    let cancels = state.cancels.clone();
    let request_id_for_task = request_id.clone();
    let id_for_task = id.clone();
    let execution_id_for_task = execution_id.clone();
    tokio::task::spawn_blocking(move || {
        let _cleanup = CancelMapCleanup {
            map: cancels,
            id: id_for_task,
        };
        let receiver = runtime.subscribe();
        let monitor_runtime = runtime.clone();
        let monitor_session = session_id.clone();
        let monitor_request_id = request_id_for_task.clone();
        let execution_id = execution_id_for_task;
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
                        if event.event_type == "run.started" {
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
                if resuming {
                    runtime.resume_paused_run_with_id(
                        &session_id,
                        execution_id.clone(),
                        &prompt,
                        &cancel,
                        &options,
                    )
                } else {
                    runtime.run_with_id(
                        &session_id,
                        execution_id.clone(),
                        &prompt,
                        &cancel,
                        &options,
                    )
                }
            } else if resuming {
                runtime.resume_foreground_run_with_id(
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
            // A paused run is non-terminal in the runtime and resumes under the
            // same id. Close this request so it cannot block the resume; the
            // recap notification already told the user why it stopped.
            Some(blora_types::RunStatus::Paused) => "cancelled",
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
            run_id: Some(execution_id.to_string()),
        }),
    ))
}

pub(super) async fn run_session(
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
    // Logged-in PassPort users run on the PassPort provider by default.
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
