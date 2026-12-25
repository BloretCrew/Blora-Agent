// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Daemon network exposure and access-token settings endpoints.

use super::*;
use crate::auth_policy::daemon_control_authorized;
use blora_types::daemon_network::{
    DaemonListenScope, DaemonNetworkConfig, daemon_access_token_preview,
    ensure_daemon_access_token, generate_daemon_access_token, load_daemon_network_config,
    network_config_exists, read_daemon_access_token, save_daemon_network_config,
    write_daemon_access_token,
};

/// Runtime state for daemon network exposure and bearer authentication.
#[derive(Default)]
pub(crate) struct DaemonNetworkRuntime {
    pub home: Option<PathBuf>,
    pub bind: Option<SocketAddr>,
    pub config: DaemonNetworkConfig,
    pub access_token: Option<String>,
    pub failed_auth: HashMap<std::net::IpAddr, (u32, std::time::Instant)>,
}

impl DaemonNetworkRuntime {
    pub(crate) fn bearer_authorized(&self, control_token: Option<&str>, supplied: &str) -> bool {
        let control_ok = control_token
            .is_some_and(|expected| crate::auth_policy::constant_time_eq(expected, supplied));
        let access_ok = self.config.auth_required
            && self
                .access_token
                .as_deref()
                .is_some_and(|expected| crate::auth_policy::constant_time_eq(expected, supplied));
        control_ok || access_ok
    }
}

#[derive(Deserialize)]
pub(super) struct NetworkUpdateBody {
    version: u64,
    listen_scope: Option<DaemonListenScope>,
    port: Option<u16>,
    auth_required: Option<bool>,
    rate_limit: Option<bool>,
    #[serde(default)]
    rotate_token: bool,
}

fn same_bind(active: SocketAddr, config: &DaemonNetworkConfig) -> bool {
    match config.listen_scope {
        DaemonListenScope::Loopback => {
            active.ip().is_loopback() && (config.port == 0 || active.port() == config.port)
        }
        DaemonListenScope::Lan => active.ip().is_unspecified() && active.port() == config.port,
    }
}

pub(crate) fn runtime_config_for_start(
    home: Option<&FsPath>,
    bind: SocketAddr,
) -> Result<(DaemonNetworkConfig, Option<String>), String> {
    let Some(home) = home else {
        return Ok((DaemonNetworkConfig::default(), None));
    };
    let exists = network_config_exists(home).map_err(|error| error.to_string())?;
    let config = if exists {
        load_daemon_network_config(home).map_err(|error| error.to_string())?
    } else {
        // No saved settings yet: report the ephemeral loopback mode actually
        // in effect instead of implying a fixed port.
        let mut config = DaemonNetworkConfig::default();
        if bind.ip().is_loopback() {
            config.port = 0;
        }
        config
    };
    let token = read_daemon_access_token(home).map_err(|error| error.to_string())?;
    Ok((config, token))
}

fn network_view(runtime: &DaemonNetworkRuntime) -> Value {
    let config = &runtime.config;
    let restart_required = runtime
        .bind
        .is_some_and(|active| !same_bind(active, config));
    let token = runtime.access_token.as_deref();
    json!({
        "version": config.version,
        "listen_scope": config.listen_scope.as_str(),
        "port": config.port,
        "auth_required": config.auth_required,
        "rate_limit": config.rate_limit,
        "token": token,
        "token_preview": token.map(daemon_access_token_preview),
        "active_bind": runtime.bind.map(|bind| bind.to_string()),
        "restart_required": restart_required,
        "lan_urls": config.lan_urls(),
    })
}

pub(super) async fn read(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    let runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(Json(network_view(&runtime)))
}

pub(super) async fn update(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<NetworkUpdateBody>,
) -> Result<Json<Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if body.version != runtime.config.version {
        return Err(ApiError::conflict(
            "network settings changed; reload before saving",
        ));
    }
    let mut config = runtime.config.clone();
    if let Some(scope) = body.listen_scope {
        config.listen_scope = scope;
    }
    if let Some(port) = body.port {
        config.port = port;
    }
    if let Some(auth_required) = body.auth_required {
        config.auth_required = auth_required;
    }
    if let Some(rate_limit) = body.rate_limit {
        config.rate_limit = rate_limit;
    }
    config
        .validate()
        .map_err(|error| ApiError(format!("invalid network settings: {error}")))?;
    config.version = runtime.config.version.saturating_add(1);
    let needs_token = config.auth_required || config.listen_scope.is_lan();
    let mut access_token = runtime.access_token.clone();
    if body.rotate_token {
        let token = generate_daemon_access_token();
        if let Some(home) = runtime.home.as_ref() {
            write_daemon_access_token(home, &token).map_err(|error| {
                ApiError::internal(&format!("cannot persist access token: {error}"))
            })?;
        }
        access_token = Some(token);
    } else if needs_token && access_token.is_none() {
        let token = runtime
            .home
            .as_ref()
            .map(|home| ensure_daemon_access_token(home))
            .transpose()
            .map_err(|error| ApiError::internal(&format!("cannot persist access token: {error}")))?
            .unwrap_or_else(generate_daemon_access_token);
        access_token = Some(token);
    }
    if let Some(home) = runtime.home.as_ref() {
        save_daemon_network_config(home, &config).map_err(|error| {
            ApiError::internal(&format!("cannot persist network settings: {error}"))
        })?;
    }
    runtime.config = config;
    runtime.access_token = access_token;
    runtime.failed_auth.clear();
    Ok(Json(network_view(&runtime)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};
    use std::path::Path;

    fn headers(token: &str) -> HttpHeaderMap {
        HttpHeaderMap::from_iter([(
            HeaderName::from_static("x-blora-daemon-control"),
            HeaderValue::from_str(token).unwrap(),
        )])
    }

    fn state(home: &Path, bind: SocketAddr) -> AppState {
        let runtime = Arc::new(blora_runtime::Runtime::from_store(
            Arc::new(blora_storage::SqliteStore::open_in_memory().unwrap()),
            blora_runtime::RuntimeConfig::legacy(),
        ));
        AppState {
            runtime,
            workspace: home.to_path_buf(),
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
            maintenance_file: None,
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Arc::new(Mutex::new(DaemonNetworkRuntime {
                home: Some(home.to_path_buf()),
                bind: Some(bind),
                config: DaemonNetworkConfig::default(),
                access_token: None,
                failed_auth: HashMap::new(),
            })),
        }
    }

    fn body(value: Value) -> Json<NetworkUpdateBody> {
        Json(serde_json::from_value(value).unwrap())
    }

    #[test]
    fn same_bind_treats_zero_port_as_current_ephemeral_loopback() {
        let mut config = DaemonNetworkConfig::default();
        config.port = 0;
        assert!(same_bind("127.0.0.1:43210".parse().unwrap(), &config));
        assert!(!same_bind("0.0.0.0:43210".parse().unwrap(), &config));
        config.port = 8787;
        assert!(same_bind("127.0.0.1:8787".parse().unwrap(), &config));
        assert!(!same_bind("127.0.0.1:9000".parse().unwrap(), &config));
        config.listen_scope = DaemonListenScope::Lan;
        assert!(same_bind("0.0.0.0:8787".parse().unwrap(), &config));
        assert!(!same_bind("127.0.0.1:8787".parse().unwrap(), &config));
    }

    #[test]
    fn runtime_bearer_accepts_control_or_access_token_only() {
        let runtime = DaemonNetworkRuntime {
            access_token: Some("bld_access".to_owned()),
            ..Default::default()
        };
        assert!(runtime.bearer_authorized(Some("control"), "control"));
        assert!(runtime.bearer_authorized(Some("control"), "bld_access"));
        assert!(!runtime.bearer_authorized(Some("control"), "wrong"));
        assert!(!runtime.bearer_authorized(Some("control"), ""));
        let disabled = DaemonNetworkRuntime {
            config: DaemonNetworkConfig {
                auth_required: false,
                ..Default::default()
            },
            access_token: Some("bld_access".to_owned()),
            ..Default::default()
        };
        assert!(!disabled.bearer_authorized(Some("control"), "bld_access"));
        assert!(disabled.bearer_authorized(Some("control"), "control"));
    }

    #[test]
    fn runtime_config_without_file_reports_ephemeral_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let (config, token) =
            runtime_config_for_start(Some(dir.path()), "127.0.0.1:43210".parse().unwrap()).unwrap();
        assert_eq!(config.version, 0);
        assert_eq!(config.listen_scope, DaemonListenScope::Loopback);
        assert_eq!(config.port, 0);
        assert!(token.is_none());
    }

    #[tokio::test]
    async fn network_settings_require_control_auth_and_validate_updates() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        assert!(
            read(State(state.clone()), headers("wrong"))
                .await
                .unwrap_err()
                .0
                .contains("unauthorized")
        );
        let initial = read(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        assert_eq!(initial["version"], 0);
        assert_eq!(initial["listen_scope"], "loopback");
        assert_eq!(initial["port"], 8787);
        assert_eq!(initial["token"], serde_json::Value::Null);
        assert_eq!(initial["restart_required"], false);

        let invalid = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 8787,
                "auth_required": false, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(invalid.0.contains("鉴权"));
        let no_port = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 0,
                "auth_required": true, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(no_port.0.contains("端口"));

        let updated = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 9000,
                "auth_required": true, "rate_limit": false, "rotate_token": false
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(updated["version"], 1);
        assert_eq!(updated["listen_scope"], "lan");
        assert_eq!(updated["port"], 9000);
        assert_eq!(updated["rate_limit"], false);
        assert_eq!(updated["restart_required"], true);
        let token = updated["token"].as_str().unwrap().to_owned();
        assert!(token.starts_with("bld_"));
        assert_ne!(updated["token_preview"], token);
        assert_eq!(load_daemon_network_config(dir.path()).unwrap().version, 1);
        assert_eq!(
            read_daemon_access_token(dir.path()).unwrap().as_deref(),
            Some(token.as_str())
        );

        let conflict = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "loopback", "port": 8787,
                "auth_required": true, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(conflict.0.starts_with("conflict:"));

        let rotated = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 1, "listen_scope": "lan", "port": 9000,
                "auth_required": true, "rate_limit": false, "rotate_token": true
            })),
        )
        .await
        .unwrap()
        .0;
        let new_token = rotated["token"].as_str().unwrap().to_owned();
        assert_ne!(new_token, token);
        let network = state
            .network
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!network.bearer_authorized(Some("control"), &token));
        assert!(network.bearer_authorized(Some("control"), &new_token));
        assert!(network.bearer_authorized(Some("control"), "control"));
    }

    #[tokio::test]
    async fn network_control_endpoint_is_local_daemon_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        state.daemon_mode = false;
        assert!(read(State(state), headers("control")).await.is_err());
    }

    #[tokio::test]
    async fn access_token_authorizes_api_and_rate_limits_failures() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        {
            let mut network = state
                .network
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            network.access_token = Some("bld_test_token".to_owned());
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = crate::app_routes::build(state.clone(), None);
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let request = |path: &'static str, bearer: Option<&'static str>| {
            tokio::task::spawn_blocking(move || {
                let mut request = ureq::get(&format!("http://{addr}{path}"));
                if let Some(token) = bearer {
                    request = request.set("Authorization", &format!("Bearer {token}"));
                }
                match request.call() {
                    Ok(response) => response.status(),
                    Err(ureq::Error::Status(status, _)) => status,
                    Err(error) => panic!("request failed: {error}"),
                }
            })
        };
        assert_eq!(request("/api/tui/preferences", None).await.unwrap(), 401);
        assert_eq!(
            request("/api/tui/preferences", Some("control"))
                .await
                .unwrap(),
            200
        );
        assert_eq!(
            request("/api/tui/preferences", Some("bld_test_token"))
                .await
                .unwrap(),
            200
        );
        for _ in 0..20 {
            assert_eq!(
                request("/api/tui/preferences", Some("wrong"))
                    .await
                    .unwrap(),
                401
            );
        }
        assert_eq!(
            request("/api/tui/preferences", Some("wrong"))
                .await
                .unwrap(),
            429
        );
        server.abort();
    }
}
