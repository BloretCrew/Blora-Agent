// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! ChannelManager: config persistence, per-channel supervised workers, hot start/stop/restart.

use super::adapter::{AdapterRunContext, ChannelAdapter, ChannelEvent, ChannelState};
use super::authz::{AuthzDecision, check_access, check_group_access};
use super::group_bridge::GroupBridge;
use super::login::LoginManager;
use super::platforms::bluebubbles::{parse_webhook, verify_webhook_token};
use super::platforms::build_adapter;
use super::platforms::snowluma::{self, SnowLumaRegistry, SnowLumaShared};
use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use blora_types::channels::{
    ChannelConfig, ChannelPermissionInfo, ChannelStatusInfo, ChannelStore, GroupStore,
    PairingStore, SessionMapStore,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

pub(crate) struct ChannelManager {
    pub store: Arc<ChannelStore>,
    pub pairing: Arc<PairingStore>,
    pub groups: Arc<GroupStore>,
    group_notices: Mutex<HashMap<String, Instant>>,
    pub sessions: Arc<SessionMapStore>,
    pub login: LoginManager,
    pub default_workspace: PathBuf,
    pub daemon_base: String,
    pub event_tx: mpsc::Sender<ChannelEvent>,
    event_rx: tokio::sync::Mutex<Option<mpsc::Receiver<ChannelEvent>>>,
    running: tokio::sync::Mutex<HashMap<String, RunningChannel>>,
    statuses: Arc<Mutex<HashMap<String, RuntimeStatus>>>,
    dispatcher_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub group_bridge: Arc<GroupBridge>,
    runtime: Mutex<Option<Arc<blora_runtime::Runtime>>>,
    pub(crate) snowluma_registry: Arc<SnowLumaRegistry>,
    pub(crate) snowluma_deploy:
        std::sync::OnceLock<Arc<super::snowluma_deploy::SnowLumaDeployManager>>,
}

struct RunningChannel {
    stop_tx: watch::Sender<bool>,
    adapter: Arc<dyn ChannelAdapter>,
    handle: tokio::task::JoinHandle<()>,
}

#[derive(Clone)]
struct RuntimeStatus {
    state: ChannelState,
    last_error: Option<String>,
    connected_at: Option<String>,
    platform_permissions: Vec<ChannelPermissionInfo>,
    group_permissions: BTreeMap<String, Vec<ChannelPermissionInfo>>,
}

impl RuntimeStatus {
    fn initial(state: ChannelState) -> Self {
        Self {
            state,
            last_error: None,
            connected_at: None,
            platform_permissions: Vec::new(),
            group_permissions: BTreeMap::new(),
        }
    }
}

impl ChannelManager {
    pub fn new(root: PathBuf, default_workspace: PathBuf, daemon_base: String) -> Arc<Self> {
        let store = Arc::new(ChannelStore::new(root.clone()));
        let pairing = Arc::new(PairingStore::load(&root));
        let groups = Arc::new(GroupStore::load(&root));
        let sessions = Arc::new(SessionMapStore::load(&root));
        let (event_tx, event_rx) = mpsc::channel(512);
        Arc::new(Self {
            store,
            pairing,
            groups,
            group_notices: Mutex::new(HashMap::new()),
            sessions,
            login: LoginManager::new(),
            default_workspace,
            daemon_base,
            event_tx,
            event_rx: tokio::sync::Mutex::new(Some(event_rx)),
            running: tokio::sync::Mutex::new(HashMap::new()),
            statuses: Arc::new(Mutex::new(HashMap::new())),
            dispatcher_handle: Mutex::new(None),
            group_bridge: Arc::new(GroupBridge::new()),
            runtime: Mutex::new(None),
            snowluma_registry: Arc::new(SnowLumaRegistry::new()),
            snowluma_deploy: std::sync::OnceLock::new(),
        })
    }

    pub fn set_runtime(&self, runtime: Arc<blora_runtime::Runtime>) {
        *self.runtime.lock().unwrap_or_else(|e| e.into_inner()) = Some(runtime);
    }

    pub fn runtime(&self) -> Option<Arc<blora_runtime::Runtime>> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Start the dispatcher loop and all enabled channels from disk.
    pub async fn start_all(self: &Arc<Self>, app_state: crate::AppState) {
        self.set_runtime(app_state.runtime.clone());
        if let Err(error) =
            app_state
                .runtime
                .register_tool(std::sync::Arc::new(super::im_send::ImSendTool::new(
                    self.clone(),
                    tokio::runtime::Handle::current(),
                )))
        {
            tracing::debug!(error = %error, "im_send host tool not registered (may already exist)");
        }
        if let Err(error) = app_state.runtime.register_tool(std::sync::Arc::new(
            super::im_recall::ImRecallTool::new(self.clone(), tokio::runtime::Handle::current()),
        )) {
            tracing::debug!(error = %error, "im_recall host tool not registered (may already exist)");
        }
        if let Err(error) = app_state.runtime.register_tool(std::sync::Arc::new(
            super::im_search::ImSearchMessagesTool::new(self.clone()),
        )) {
            tracing::debug!(
                error = %error,
                "im_search_messages host tool not registered (may already exist)"
            );
        }
        {
            let mut rx_slot = self.event_rx.lock().await;
            if let Some(rx) = rx_slot.take() {
                let mgr = Arc::clone(self);
                let handle = tokio::spawn(async move {
                    super::dispatcher::run_dispatcher(app_state, Arc::downgrade(&mgr), rx).await;
                });
                *self
                    .dispatcher_handle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(handle);
            }
        }

        if let Ok(configs) = self.store.list() {
            for mut cfg in configs {
                cfg.apply_env_overrides();
                if cfg.enabled {
                    self.start_channel(cfg).await;
                } else {
                    self.update_status(&cfg.id, |s| {
                        s.state = ChannelState::Stopped;
                    });
                }
            }
        }
    }

    fn update_status(&self, channel_id: &str, f: impl FnOnce(&mut RuntimeStatus)) {
        let mut map = self.statuses.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map
            .entry(channel_id.to_owned())
            .or_insert_with(|| RuntimeStatus::initial(ChannelState::Stopped));
        f(entry);
    }

    pub async fn start_channel(&self, mut cfg: ChannelConfig) {
        cfg.apply_env_overrides();
        self.stop_channel(&cfg.id).await;

        let channel_id = cfg.id.clone();
        self.update_status(&channel_id, |s| {
            s.state = ChannelState::Starting;
            s.last_error = None;
        });

        let adapter = match build_adapter(&cfg, self.store.clone(), &self.snowluma_registry) {
            Ok(a) => a,
            Err(err) => {
                self.update_status(&channel_id, |s| {
                    s.state = ChannelState::Error;
                    s.last_error = Some(err);
                });
                return;
            }
        };
        let adapter_for_task = adapter.clone();
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let event_tx = self.event_tx.clone();
        let daemon_base = self.daemon_base.clone();
        let statuses = self.statuses.clone();
        let id_for_cb = channel_id.clone();

        let status_cb: Arc<dyn Fn(ChannelState, Option<String>) + Send + Sync> =
            Arc::new(move |state: ChannelState, err: Option<String>| {
                let mut map = statuses.lock().unwrap_or_else(|e| e.into_inner());
                let entry = map
                    .entry(id_for_cb.clone())
                    .or_insert_with(|| RuntimeStatus::initial(ChannelState::Starting));
                entry.state = state;
                entry.last_error = err;
                if state == ChannelState::Online && entry.connected_at.is_none() {
                    entry.connected_at = Some(chrono::Utc::now().to_rfc3339());
                }
            });

        let permissions_statuses = self.statuses.clone();
        let id_for_permissions = channel_id.clone();
        let permissions_cb: super::adapter::PlatformPermissionsCallback = Arc::new(
            move |platform: Vec<ChannelPermissionInfo>,
                  groups: BTreeMap<String, Vec<ChannelPermissionInfo>>| {
                let mut map = permissions_statuses
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let entry = map
                    .entry(id_for_permissions.clone())
                    .or_insert_with(|| RuntimeStatus::initial(ChannelState::Starting));
                entry.platform_permissions = platform;
                entry.group_permissions = groups;
            },
        );

        let id_for_loop = channel_id.clone();
        let handle = tokio::spawn(async move {
            let mut backoff_secs: u64 = 2;
            loop {
                if *stop_rx.borrow() {
                    break;
                }
                status_cb(ChannelState::Starting, None);
                let ctx = AdapterRunContext {
                    channel_id: id_for_loop.clone(),
                    daemon_base: daemon_base.clone(),
                    inbound: event_tx.clone(),
                    stop: stop_rx.clone(),
                    status: status_cb.clone(),
                    permissions: permissions_cb.clone(),
                };
                let res = adapter_for_task.run(ctx).await;
                if *stop_rx.borrow() {
                    break;
                }
                match res {
                    Ok(()) => break,
                    Err(err) if err.session_expired || !err.retryable => {
                        status_cb(ChannelState::Error, Some(err.message));
                        return;
                    }
                    Err(err) => {
                        status_cb(ChannelState::Reconnecting, Some(err.message));
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                            changed = stop_rx.changed() => {
                                if changed.is_err() || *stop_rx.borrow() {
                                    break;
                                }
                            }
                        }
                        backoff_secs = (backoff_secs * 2).min(60);
                    }
                }
            }
            status_cb(ChannelState::Stopped, None);
        });

        self.running.lock().await.insert(
            channel_id,
            RunningChannel {
                stop_tx,
                adapter,
                handle,
            },
        );
    }

    pub async fn stop_channel(&self, id: &str) {
        let removed = self.running.lock().await.remove(id);
        if let Some(r) = removed {
            let _ = r.stop_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(5), r.adapter.shutdown()).await;
            let mut handle = r.handle;
            if tokio::time::timeout(Duration::from_secs(5), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
            }
        }
        self.update_status(id, |s| {
            s.state = ChannelState::Stopped;
        });
    }

    pub async fn restart_channel(&self, id: &str) -> Result<(), String> {
        let cfg = self
            .store
            .get(id)
            .map_err(|e| format!("读取渠道配置失败: {e}"))?
            .ok_or_else(|| format!("渠道 {id} 不存在"))?;
        if cfg.enabled {
            self.start_channel(cfg).await;
            Ok(())
        } else {
            self.stop_channel(id).await;
            Ok(())
        }
    }

    pub async fn upsert_channel(
        &self,
        mut cfg: ChannelConfig,
    ) -> Result<ChannelStatusInfo, String> {
        cfg.apply_env_overrides();
        cfg.name = cfg
            .name
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        cfg.validate(true)?;
        self.store
            .save(&cfg)
            .map_err(|e| format!("保存渠道配置失败: {e}"))?;
        if cfg.enabled {
            self.start_channel(cfg.clone()).await;
        } else {
            self.stop_channel(&cfg.id).await;
        }
        self.status_info(&cfg.id)
            .await
            .ok_or_else(|| "读取刚保存的渠道状态失败".to_owned())
    }

    pub async fn delete_channel(&self, id: &str) -> Result<(), String> {
        self.stop_channel(id).await;
        self.store
            .delete(id)
            .map_err(|e| format!("删除渠道配置文件失败: {e}"))?;
        self.statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        Ok(())
    }

    pub async fn stop_all(&self) {
        let ids: Vec<String> = self.running.lock().await.keys().cloned().collect();
        for id in ids {
            self.stop_channel(&id).await;
        }
        if let Some(deploy) = self.snowluma_deploy.get() {
            deploy.shutdown().await;
        }
        if let Some(handle) = self
            .dispatcher_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            handle.abort();
        }
    }

    pub async fn get_adapter(&self, channel_id: &str) -> Option<Arc<dyn ChannelAdapter>> {
        self.running
            .lock()
            .await
            .get(channel_id)
            .map(|r| r.adapter.clone())
    }

    /// Best-effort notice to a group chat (e.g. authorization approved / scope changed / revoked).
    pub async fn notify_group(&self, channel_id: &str, group_id: &str, text: &str) {
        let Some(adapter) = self.get_adapter(channel_id).await else {
            return;
        };
        if let Err(err) = adapter.send_group_notice(group_id, text).await {
            tracing::info!(
                channel = %channel_id,
                group = %group_id,
                error = %err.message,
                "群聊通知未送达（渠道未连接或平台拒绝主动消息）"
            );
        }
    }

    /// Evaluate inbound message access (DM pairing + group store authorization with 10-min notice throttle).
    pub fn authorize_message(
        &self,
        cfg: &ChannelConfig,
        msg: &super::adapter::InboundMessage,
        now_ms: i64,
    ) -> AuthzDecision {
        if msg.chat_type == super::adapter::ChatType::Group {
            let key = format!("{}|{}|{}", cfg.id, msg.chat_id, msg.user_id);
            let due = {
                let mut map = self.group_notices.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                if map.len() > 2048 {
                    map.retain(|_, t| now.duration_since(*t) < Duration::from_secs(3600));
                }
                match map.get(&key) {
                    Some(last) if now.duration_since(*last) < Duration::from_secs(600) => false,
                    _ => {
                        map.insert(key, now);
                        true
                    }
                }
            };
            check_group_access(cfg, &self.pairing, &self.groups, msg, now_ms, due)
        } else {
            check_access(cfg, &self.pairing, msg, now_ms)
        }
    }

    pub async fn channel_config(&self, channel_id: &str) -> Option<ChannelConfig> {
        self.store.get(channel_id).ok().flatten()
    }

    /// Validate the SnowLuma callback token and return the active shared adapter state.
    pub(crate) async fn snowluma_shared(
        &self,
        channel_id: &str,
        token: &str,
    ) -> Option<Arc<SnowLumaShared>> {
        let cfg = self.channel_config(channel_id).await?;
        if cfg.platform != blora_types::channels::PLATFORM_SNOWLUMA || !cfg.enabled {
            return None;
        }
        let access = cfg.token.clone().unwrap_or_default();
        if !snowluma::verify_callback_token(access.trim(), token) {
            return None;
        }
        self.snowluma_registry.lookup(channel_id)
    }

    pub async fn status_info(&self, id: &str) -> Option<ChannelStatusInfo> {
        let mut cfg = self.store.get(id).ok().flatten()?;
        cfg.apply_env_overrides();
        Some(self.build_view(cfg).await)
    }

    pub(crate) fn channel_state(&self, id: &str) -> Option<super::adapter::ChannelState> {
        self.statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|status| status.state)
    }

    async fn build_view(&self, mut cfg: ChannelConfig) -> ChannelStatusInfo {
        cfg.apply_env_overrides();
        let (redacted, previews) = cfg.redacted();
        let running = self.running.lock().await.contains_key(&cfg.id);
        let status = self
            .statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cfg.id)
            .cloned();
        let (state, last_error, connected_at, platform_permissions, group_permissions) =
            match status {
                Some(s) => (
                    s.state.as_str().to_owned(),
                    s.last_error,
                    s.connected_at,
                    s.platform_permissions,
                    s.group_permissions,
                ),
                None if running => (
                    "starting".to_owned(),
                    None,
                    None,
                    Vec::new(),
                    BTreeMap::new(),
                ),
                None => (
                    "stopped".to_owned(),
                    None,
                    None,
                    Vec::new(),
                    BTreeMap::new(),
                ),
            };
        ChannelStatusInfo {
            config: redacted,
            previews,
            state,
            last_error,
            connected_at,
            platform_permissions,
            group_permissions,
        }
    }

    pub async fn list_status(&self) -> Vec<ChannelStatusInfo> {
        let mut configs = self.store.list().unwrap_or_default();
        for cfg in &mut configs {
            cfg.apply_env_overrides();
        }
        let mut out = Vec::with_capacity(configs.len());
        for cfg in configs {
            out.push(self.build_view(cfg).await);
        }
        out
    }

    pub async fn handle_bluebubbles_webhook(
        &self,
        channel_id: &str,
        token: &str,
        body_bytes: &[u8],
    ) -> axum::response::Response {
        let cfg = match self.channel_config(channel_id).await {
            Some(c) if c.platform == "bluebubbles" && c.enabled => c,
            _ => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "channel not found"})),
                )
                    .into_response();
            }
        };
        let password = cfg.password.clone().unwrap_or_default();
        if password.is_empty() || !verify_webhook_token(&password, token) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "invalid token"})),
            )
                .into_response();
        }
        let Ok(value) = serde_json::from_slice::<Value>(body_bytes) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid json"})),
            )
                .into_response();
        };
        if let Some(msg) = parse_webhook(channel_id, &cfg.mention_patterns, &value)
            && tokio::time::timeout(
                Duration::from_secs(5),
                self.event_tx.send(ChannelEvent::Message(msg)),
            )
            .await
            .is_err()
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "queue full"})),
            )
                .into_response();
        }
        (StatusCode::OK, Json(json!({"ok": true}))).into_response()
    }
}
