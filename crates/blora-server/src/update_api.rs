// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap as HttpHeaderMap;
use blora_types::update::{UpdateChannel, UpdateMode};
use serde::Deserialize;

use crate::auth_policy::daemon_control_authorized;
use crate::{ApiError, AppState};
use blora_updater::{Updater, UpdaterOptions};

fn updater_for(home: &std::path::Path) -> Updater {
    Updater::new(UpdaterOptions::from_env(home.to_path_buf()))
}

fn updater_home(state: &AppState) -> std::path::PathBuf {
    state
        .maintenance_file
        .as_ref()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
        .or_else(|| std::env::var_os("BLORA_HOME").map(std::path::PathBuf::from))
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join(".blora")
        })
}

fn authorize(state: &AppState, headers: &HttpHeaderMap) -> Result<(), ApiError> {
    if !state.daemon_mode {
        if state.require_auth {
            crate::auth_policy::current_user(state, headers)?;
        }
        return Ok(());
    }
    let bearer_control_ok = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .zip(state.control_token.as_deref())
        .is_some_and(|(supplied, expected)| supplied == expected);
    if daemon_control_authorized(state, headers)
        || bearer_control_ok
        || crate::desktop_auth::authorized(state, headers)
        || crate::network_api::lan_session_authorized(state, headers)
    {
        return Ok(());
    }
    Err(ApiError::unauthorized())
}

pub(super) async fn status(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<blora_types::update::UpdateStatus>, ApiError> {
    authorize(&state, &headers)?;
    let home = updater_home(&state);
    let result = tokio::task::spawn_blocking(move || updater_for(&home).status())
        .await
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize, Default)]
pub(super) struct CheckBody {
    pub channel: Option<UpdateChannel>,
}

pub(super) async fn check(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    body: Option<Json<CheckBody>>,
) -> Result<Json<blora_types::update::UpdateStatus>, ApiError> {
    authorize(&state, &headers)?;
    let channel = body.and_then(|Json(b)| b.channel);
    let home = updater_home(&state);
    let result = tokio::task::spawn_blocking(move || {
        let updater = updater_for(&home);
        let _ = updater.check(channel, true);
        updater.status()
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
pub(super) struct ApplyBody {
    pub version: Option<String>,
    pub channel: Option<UpdateChannel>,
    #[serde(default)]
    pub force: bool,
}

pub(super) async fn apply(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    body: Option<Json<ApplyBody>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&state, &headers)?;
    if !state.daemon_mode {
        return Err(ApiError::conflict(
            "auto-update apply is only supported on daemon",
        ));
    }
    let (version, channel, force) = match body.map(|Json(b)| b) {
        Some(b) => (b.version, b.channel, b.force),
        None => (None, None, false),
    };
    let home = updater_home(&state);
    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let updater = updater_for(&home);
        let channel = channel.unwrap_or_else(|| updater.load_config().channel);
        updater
            .apply_staged(version.as_deref(), channel, force, true)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))?;
    match result {
        Ok(target) => Ok(Json(serde_json::json!({"started": true, "target": target}))),
        Err(err) if err.contains("正在进行中") => Err(ApiError::conflict(&err)),
        Err(err) if err.contains("活动任务") || err.contains("active") => {
            Err(ApiError::conflict(&err))
        }
        Err(err) => Err(ApiError::internal(&err)),
    }
}

#[derive(Deserialize, Default)]
pub(super) struct RollbackBody {
    #[serde(default)]
    pub force: bool,
}

pub(super) async fn rollback(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    body: Option<Json<RollbackBody>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&state, &headers)?;
    if !state.daemon_mode {
        return Err(ApiError::conflict(
            "rollback restart is only supported on daemon",
        ));
    }
    let force = body.map(|Json(b)| b.force).unwrap_or(false);
    let home = updater_home(&state);
    let result = tokio::task::spawn_blocking(move || {
        updater_for(&home)
            .rollback_with_options(true, force)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))?;
    match result {
        Ok(target) => Ok(Json(serde_json::json!({"started": true, "target": target}))),
        Err(err) => Err(ApiError::internal(&err)),
    }
}

#[derive(Deserialize)]
pub(super) struct ConfigBody {
    pub mode: Option<UpdateMode>,
    pub channel: Option<UpdateChannel>,
    pub check_interval_hours: Option<u64>,
    #[serde(default)]
    pub dismissed_version: Option<String>,
    #[serde(default)]
    pub clear_dismissed: bool,
}

pub(super) async fn update_config(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<ConfigBody>,
) -> Result<Json<blora_types::update::UpdateConfig>, ApiError> {
    authorize(&state, &headers)?;
    let home = updater_home(&state);
    let dismissed = if body.clear_dismissed {
        Some(None)
    } else {
        body.dismissed_version.map(Some)
    };
    let config = tokio::task::spawn_blocking(move || {
        updater_for(&home).update_config(
            body.mode,
            body.channel,
            body.check_interval_hours,
            dismissed,
        )
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))?
    .map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};
    use axum::response::IntoResponse;
    use std::sync::{Arc, Mutex};

    fn state(dir: &std::path::Path, home: &std::path::Path) -> AppState {
        let store = Arc::new(blora_storage::SqliteStore::open(dir.join("state.sqlite")).unwrap());
        let runtime = Arc::new(blora_runtime::Runtime::from_store(
            store,
            blora_runtime::RuntimeConfig::legacy(),
        ));
        AppState {
            runtime,
            workspace: dir.to_path_buf(),
            cancels: Arc::default(),
            require_auth: false,
            passport: None,
            device_attempts: Arc::default(),
            passport_sessions: Arc::default(),
            clients: Arc::default(),
            run_admission: Arc::default(),
            shutdown: None,
            control_token: Some("update-test-control".into()),
            daemon_mode: true,
            desktop_tickets: Arc::default(),
            desktop_sessions: Arc::default(),
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance_file: Some(home.join("maintenance.json")),
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Default::default(),
        }
    }

    fn control_headers() -> HttpHeaderMap {
        HttpHeaderMap::from_iter([(
            HeaderName::from_static("x-blora-daemon-control"),
            HeaderValue::from_static("update-test-control"),
        )])
    }

    #[tokio::test]
    async fn update_config_and_status_enforce_control_auth() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let state = state(dir.path(), &home);

        // Wrong token rejected.
        let err = update_config(
            State(state.clone()),
            HttpHeaderMap::new(),
            Json(ConfigBody {
                mode: Some(UpdateMode::Notify),
                channel: Some(UpdateChannel::Beta),
                check_interval_hours: None,
                dismissed_version: None,
                clear_dismissed: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.into_response().status(),
            axum::http::StatusCode::UNAUTHORIZED
        );

        // Valid token updates config.
        let cfg = update_config(
            State(state.clone()),
            control_headers(),
            Json(ConfigBody {
                mode: Some(UpdateMode::Notify),
                channel: Some(UpdateChannel::Beta),
                check_interval_hours: Some(2),
                dismissed_version: None,
                clear_dismissed: false,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(cfg.mode, UpdateMode::Notify);
        assert_eq!(cfg.channel, UpdateChannel::Beta);
        assert_eq!(cfg.check_interval_hours, 2);
        assert!(home.join("update.json").is_file());

        // GET status reflects saved config.
        let status = status(State(state.clone()), control_headers())
            .await
            .unwrap()
            .0;
        assert_eq!(status.config.mode, UpdateMode::Notify);
        assert_eq!(status.config.channel, UpdateChannel::Beta);
    }

    #[tokio::test]
    async fn health_capability_lists_update_management() {
        let Json(value) = crate::system_api::health(None).await;
        let caps = value
            .get("capabilities")
            .and_then(|c| c.as_array())
            .unwrap();
        assert!(caps.iter().any(|v| v.as_str() == Some("update.management")));
    }
}
