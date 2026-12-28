// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! HTTP server binding, runtime pump, shared state initialization, and shutdown.

use crate::{AppState, app_routes, auth_api, connector, daemon_api};
use blora_runtime::Runtime;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;

pub(super) async fn serve_with_shutdown<F>(
    runtime: Arc<Runtime>,
    bind: SocketAddr,
    workspace: PathBuf,
    require_auth: bool,
    shutdown: F,
    connector_home: Option<PathBuf>,
) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|err| err.to_string())?;
    serve_with_listener_and_control(
        runtime,
        listener,
        workspace,
        require_auth,
        shutdown,
        None,
        None,
        connector_home,
    )
    .await
}

pub(super) async fn serve_with_listener_and_control<F>(
    runtime: Arc<Runtime>,
    listener: TcpListener,
    workspace: PathBuf,
    require_auth: bool,
    shutdown: F,
    control_token: impl Into<Option<String>>,
    instance_id: impl Into<Option<String>>,
    connector_home: Option<PathBuf>,
) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let control_token = control_token.into();
    let instance_id = instance_id.into();
    let bind = listener.local_addr().map_err(|err| err.to_string())?;
    let daemon_mode = control_token.is_some();
    let non_loopback = !bind.ip().is_loopback();
    if !daemon_mode && !require_auth && non_loopback {
        return Err("single-user server requires a loopback bind address".to_owned());
    }
    let (network_config, access_token) = if daemon_mode {
        let (config, token) =
            crate::network_api::runtime_config_for_start(connector_home.as_deref(), bind)?;
        if non_loopback {
            if !bind.ip().is_unspecified() {
                return Err(
                    "network exposure requires a wildcard bind address (0.0.0.0 or ::)".to_owned(),
                );
            }
            if !config.listen_scope.is_lan() || !config.auth_required {
                return Err(
                    "network exposure requires LAN scope with token authentication enabled"
                        .to_owned(),
                );
            }
            if token.as_deref().is_none_or(str::is_empty) {
                return Err("network exposure requires a daemon access token".to_owned());
            }
        }
        (config, token)
    } else {
        (Default::default(), None)
    };
    let runtime = if require_auth {
        Arc::new(runtime.for_multi_user())
    } else {
        runtime
    };
    let recovery_runtime = runtime.clone();
    tokio::task::spawn_blocking(move || recovery_runtime.reconcile_stale_agents())
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    let task_recovery_runtime = runtime.clone();
    tokio::task::spawn_blocking(move || task_recovery_runtime.recover_agent_follow_up_tasks())
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    let wakeup_runtime = runtime.clone();
    tokio::task::spawn_blocking(move || wakeup_runtime.recover_agent_message_wakeups())
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    let team_recovery_runtime = runtime.clone();
    tokio::task::spawn_blocking(move || {
        team_recovery_runtime.reconcile_stale_team_dispatches(chrono::Duration::seconds(300))
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    let interrupted_recovery_runtime = runtime.clone();
    tokio::task::spawn_blocking(move || {
        interrupted_recovery_runtime.recover_interrupted_run_requests()
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let tick_runtime = runtime.clone();
    let maintenance_file = connector_home
        .as_ref()
        .map(|home| home.join("maintenance.json"));
    let maintenance = maintenance_file
        .as_ref()
        .is_some_and(|path| maintenance_requested(path));
    let pump_maintenance = Arc::new(std::sync::atomic::AtomicBool::new(maintenance));
    let pump_flag = pump_maintenance.clone();
    let pump = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            if pump_flag.load(std::sync::atomic::Ordering::SeqCst) {
                continue;
            }
            let runtime = tick_runtime.clone();
            if tokio::task::spawn_blocking(move || runtime.pump())
                .await
                .is_err()
            {
                tracing::error!("runtime pump task panicked");
            }
        }
    });
    let runtime_for_shutdown = runtime.clone();
    let channels_root =
        blora_types::channels::ChannelStore::default_root(connector_home.as_deref());
    let channels_base = if bind.ip().is_unspecified() {
        format!("http://127.0.0.1:{}", bind.port())
    } else {
        format!("http://{bind}")
    };
    let state = AppState {
        runtime,
        workspace,
        cancels: Arc::new(Mutex::new(HashMap::new())),
        require_auth,
        passport: auth_api::passport_config(),
        device_attempts: Arc::new(Mutex::new(HashMap::new())),
        passport_sessions: Arc::new(Mutex::new(HashMap::new())),
        clients: Arc::new(Mutex::new(HashMap::new())),
        run_admission: Arc::new(Mutex::new(())),
        shutdown: control_token.as_ref().map(|_| shutdown_tx.clone()),
        daemon_mode,
        stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        maintenance: pump_maintenance,
        maintenance_file: maintenance_file.clone(),
        control_token,
        desktop_tickets: Arc::default(),
        desktop_sessions: Arc::default(),
        connector: connector::ConnectorManager::from_env_for_home(true, connector_home.as_deref()),
        network: Arc::new(Mutex::new(crate::network_api::DaemonNetworkRuntime {
            home: connector_home,
            bind: Some(bind),
            config: network_config,
            access_token,
            failed_auth: HashMap::new(),
            pairing: None,
            lan_sessions: HashMap::new(),
        })),
    };
    let connector_task = connector::spawn_connector_task(state.clone(), shutdown_rx.clone());
    let update_scheduler_handle = if daemon_mode {
        state
            .maintenance_file
            .as_ref()
            .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
            .map(|home| crate::update_scheduler::spawn_scheduler(home, shutdown_rx.clone()))
    } else {
        None
    };
    let channels_mgr =
        crate::channels::ChannelManager::new(channels_root, state.workspace.clone(), channels_base);
    let channels_mgr_start = channels_mgr.clone();
    let state_for_channels = state.clone();
    let channels_start_task = tokio::spawn(async move {
        channels_mgr_start.start_all(state_for_channels).await;
    });
    let channels_mgr_stop = channels_mgr.clone();
    let mut channels_stop_rx = shutdown_rx.clone();
    let channels_stop_watcher = tokio::spawn(async move {
        loop {
            if *channels_stop_rx.borrow() || channels_stop_rx.changed().await.is_err() {
                break;
            }
        }
        channels_mgr_stop.stop_all().await;
    });
    tracing::info!(
        "listening on {}",
        listener.local_addr().map_err(|err| err.to_string())?
    );
    let signal_state = state.clone();
    let signal_shutdown = shutdown_tx.clone();
    let combined_shutdown = async move {
        tokio::select! {
            _ = shutdown => {
                if signal_state.daemon_mode {
                    match daemon_api::drain(&signal_state, true).await {
                        Ok(()) => {}
                        Err(error) => {
                            tracing::error!(message = %error.0, "daemon signal drain did not complete");
                            if signal_state.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(30),
                                    shutdown_rx.wait_for(|stopping| *stopping),
                                ).await;
                            }
                        }
                    }
                }
                signal_shutdown.send_replace(true);
            },
            _ = async { let _ = shutdown_rx.wait_for(|stopping| *stopping).await; } => {},
        }
    };
    let router = app_routes::build(state.clone(), instance_id, Some(channels_mgr.clone()));
    let result = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(combined_shutdown)
    .await
    .map_err(|err| err.to_string());
    pump.abort();
    let _ = pump.await;
    if let Some(handle) = update_scheduler_handle {
        handle.abort();
        let _ = handle.await;
    }
    state.connector.stop_active();
    let _ = connector_task.await;
    channels_stop_watcher.abort();
    channels_mgr.stop_all().await;
    let _ = channels_start_task.await;
    if !daemon_mode {
        runtime_for_shutdown.request_subagent_shutdown();
        let stopped = tokio::time::timeout(Duration::from_secs(30), async {
            while runtime_for_shutdown.subagent_shutdown_pending()? {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Ok::<_, blora_types::BloraError>(())
        })
        .await;
        match stopped {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(error.to_string()),
            Err(_) => return Err("subagents did not stop within 30 seconds".to_owned()),
        }
    }
    runtime_for_shutdown.shutdown_mcp_managers();
    result
}

pub(crate) fn maintenance_requested(path: &std::path::Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => !metadata.file_type().is_symlink() && metadata.is_file(),
        Err(_) => false,
    }
}
