// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Daemon status and graceful shutdown control endpoints.

use super::*;
use crate::auth_policy::daemon_control_authorized;

pub(super) async fn status(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    let mut active_runs = state
        .cancels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    active_runs.sort();
    let active_agents = state
        .runtime
        .list_running_agents()
        .map_err(ApiError::from)?
        .into_iter()
        .map(|agent| agent.id.to_string())
        .collect::<Vec<_>>();
    let mut active_sessions = Vec::new();
    let mut waiting_sessions = Vec::new();
    let mut interrupted_requests = Vec::new();
    for session in state.runtime.list_sessions().map_err(ApiError::from)? {
        let id = session.id.as_str();
        if active_runs
            .binary_search_by(|active| active.as_str().cmp(id))
            .is_ok()
        {
            let projection = state
                .runtime
                .show_session(&session.id)
                .map_err(ApiError::from)?;
            let run = projection
                .runs
                .last()
                .filter(|run| !run.status.is_terminal());
            let status = run.map_or("starting_or_finalizing", |run| run.status.as_str());
            if matches!(status, "waiting_approval" | "waiting_input") {
                waiting_sessions.push(id.to_owned());
            }
            active_sessions.push(
                json!({"session_id": id, "status": status, "run_id": run.map(|run| &run.id)}),
            );
        }
        if state.daemon_mode {
            for request in state
                .runtime
                .list_run_requests(&session.id)
                .map_err(ApiError::from)?
            {
                if request.status == "interrupted" {
                    interrupted_requests.push(json!({"session_id": id, "request_id": request.request_id, "run_id": request.run_id}));
                }
            }
        }
    }
    let (bind, listen_scope, auth_required, access_token_configured, lan_urls) = {
        let network = state
            .network
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            network.bind.map(|bind| bind.to_string()),
            network.config.listen_scope.as_str(),
            network.config.auth_required,
            network.access_token.is_some(),
            network.config.lan_urls(),
        )
    };
    Ok(Json(
        json!({"active_runs": active_runs, "active_agents": active_agents,
        "waiting_sessions": waiting_sessions, "active_sessions": active_sessions,
        "interrupted_requests": interrupted_requests,
        "maintenance": state.maintenance.load(std::sync::atomic::Ordering::SeqCst),
        "network": {
            "bind": bind,
            "listen_scope": listen_scope,
            "auth_required": auth_required,
            "access_token_configured": access_token_configured,
            "lan_urls": lan_urls,
        }}),
    ))
}

#[derive(Deserialize)]
pub(super) struct DaemonStopBody {
    #[serde(default)]
    pub(super) stop_running: bool,
}

pub(super) async fn stop(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<DaemonStopBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    drain(&state, body.stop_running).await?;
    Ok(Json(json!({"stopping": true})))
}

#[derive(Deserialize)]
pub(super) struct MaintenanceBody {
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) require_idle: bool,
}

/// Maintenance is distinct from stopping: it gates admission without clearing
/// the flag if the current process is stopped during an update.
pub(super) async fn maintenance(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<MaintenanceBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    let _admission = state
        .run_admission
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if body.enabled && body.require_idle && has_active_work(&state)? {
        return Err(ApiError::conflict("daemon has active work"));
    }
    persist_maintenance(state.maintenance_file.as_deref(), body.enabled)?;
    state
        .maintenance
        .store(body.enabled, std::sync::atomic::Ordering::SeqCst);
    Ok(Json(json!({"maintenance": body.enabled})))
}

fn has_active_work(state: &AppState) -> Result<bool, ApiError> {
    if !state
        .cancels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_empty()
    {
        return Ok(true);
    }
    let active_agent = !state
        .runtime
        .list_running_agents()
        .map_err(ApiError::from)?
        .is_empty();
    Ok(active_agent)
}

fn persist_maintenance(path: Option<&FsPath>, enabled: bool) -> Result<(), ApiError> {
    let Some(path) = path else {
        return Ok(());
    };
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && (metadata.file_type().is_symlink() || !metadata.is_file())
    {
        return Err(ApiError::internal(
            "maintenance state is not a regular file",
        ));
    }
    if !enabled {
        match std::fs::symlink_metadata(path) {
            Ok(_) => std::fs::remove_file(path)
                .map_err(|_| ApiError::internal("cannot clear maintenance state"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ApiError::internal("cannot clear maintenance state")),
        }
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| ApiError::internal("invalid maintenance path"))?;
    std::fs::create_dir_all(parent)
        .map_err(|_| ApiError::internal("cannot create maintenance directory"))?;
    let temporary = parent.join(format!(".maintenance.{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options
        .open(&temporary)
        .map_err(|_| ApiError::internal("cannot write maintenance state"))?;
    file.write_all(b"updating\n")
        .and_then(|()| file.sync_all())
        .map_err(|_| ApiError::internal("cannot write maintenance state"))?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
            .map_err(|_| ApiError::internal("cannot secure maintenance state"))?;
    }
    std::fs::rename(&temporary, path)
        .map_err(|_| ApiError::internal("cannot persist maintenance state"))?;
    sync_directory(parent);
    Ok(())
}

fn sync_directory(path: &FsPath) {
    #[cfg(unix)]
    if let Ok(directory) = std::fs::File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub(super) async fn drain(state: &AppState, stop_running: bool) -> Result<(), ApiError> {
    drain_with_timeout(state, stop_running, Duration::from_secs(30)).await
}

pub(super) async fn drain_with_timeout(
    state: &AppState,
    stop_running: bool,
    timeout: Duration,
) -> Result<(), ApiError> {
    {
        let _admission = state
            .run_admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ApiError::conflict("daemon is already stopping"));
        }
        let active = state
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        if !active.is_empty() && !stop_running {
            return Err(ApiError::conflict(format!(
                "daemon has active runs: {}",
                active.join(", ")
            )));
        }
        if !stop_running
            && state
                .runtime
                .subagent_shutdown_pending()
                .map_err(ApiError::from)?
        {
            return Err(ApiError::conflict("daemon has active subagents"));
        }
        state
            .stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if stop_running {
            let tokens = state
                .cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .cloned()
                .collect::<Vec<_>>();
            for token in &tokens {
                token.cancel();
            }
        }
        state.runtime.request_subagent_shutdown();
    }
    let completed = tokio::time::timeout(timeout, async {
        loop {
            let idle = state
                .cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty();
            if idle
                && !state
                    .runtime
                    .subagent_shutdown_pending()
                    .map_err(ApiError::from)?
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    if !matches!(completed, Ok(Ok(()))) {
        state
            .stopping
            .store(false, std::sync::atomic::Ordering::SeqCst);
        return completed.unwrap_or_else(|_| {
            Err(ApiError::conflict(format!(
                "cancel requested, but active runs or subagents did not stop within {} seconds",
                timeout.as_secs_f64()
            )))
        });
    }
    state.runtime.shutdown_mcp_managers();
    if let Some(shutdown) = &state.shutdown {
        shutdown.send_replace(true);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(dir: &FsPath, home: &FsPath) -> (AppState, Arc<blora_storage::SqliteStore>) {
        let store = Arc::new(blora_storage::SqliteStore::open(dir.join("state.sqlite")).unwrap());
        let runtime = Arc::new(blora_runtime::Runtime::from_store(
            store.clone(),
            blora_runtime::RuntimeConfig::legacy(),
        ));
        let state = AppState {
            runtime: runtime.clone(),
            workspace: dir.to_path_buf(),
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
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance_file: Some(home.join("maintenance.json")),
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Default::default(),
        };
        (state, store)
    }

    fn headers() -> HttpHeaderMap {
        HttpHeaderMap::from_iter([(
            axum::http::HeaderName::from_static("x-blora-daemon-control"),
            HeaderValue::from_static("control"),
        )])
    }

    fn body(enabled: bool, require_idle: bool) -> Json<MaintenanceBody> {
        Json(MaintenanceBody {
            enabled,
            require_idle,
        })
    }

    fn insert_running_agent(
        runtime: &blora_runtime::Runtime,
        store: &blora_storage::SqliteStore,
        dir: &FsPath,
    ) {
        let parent = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: dir.display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: dir.display().to_string(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let now = chrono::Utc::now();
        store
            .insert_agent(&blora_storage::AgentRecord {
                id: blora_types::AgentId::generate(),
                parent_session_id: parent,
                child_session_id: child,
                role: "worker".into(),
                depth: 1,
                status: "running".into(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: Some(std::process::id()),
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
    }

    #[tokio::test]
    async fn maintenance_rejects_an_active_run_with_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (state, _store) = state(dir.path(), &home);
        state
            .cancels
            .lock()
            .unwrap()
            .insert("ses_active".into(), CancelToken::new().into());
        let error = maintenance(State(state), headers(), body(true, true))
            .await
            .unwrap_err();
        assert_eq!(error.into_response().status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn maintenance_rejects_an_active_subagent_with_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (state, store) = state(dir.path(), &home);
        insert_running_agent(&state.runtime, &store, dir.path());
        let error = maintenance(State(state), headers(), body(true, true))
            .await
            .unwrap_err();
        assert_eq!(error.into_response().status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn maintenance_persists_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (state, _store) = state(dir.path(), &home);
        maintenance(State(state.clone()), headers(), body(true, true))
            .await
            .unwrap();
        let marker = home.join("maintenance.json");
        assert!(marker.is_file());
        assert!(state.maintenance.load(std::sync::atomic::Ordering::SeqCst));
        assert!(crate::server_runtime::maintenance_requested(&marker));

        maintenance(State(state), headers(), body(false, false))
            .await
            .unwrap();
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn maintenance_refuses_a_symlink_marker() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let target = dir.path().join("target.json");
        std::fs::write(&target, b"keep").unwrap();
        symlink(&target, home.join("maintenance.json")).unwrap();
        let (state, _store) = state(dir.path(), &home);
        for enabled in [true, false] {
            let error = maintenance(State(state.clone()), headers(), body(enabled, false))
                .await
                .unwrap_err();
            assert_eq!(
                error.into_response().status(),
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
        assert!(target.is_file());
    }
}
