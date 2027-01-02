// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! One-click SnowLuma deployment manager and HTTP API routes (`/api/snowluma/deploy/*`).

pub(crate) mod archive;
pub(crate) mod config;
pub(crate) mod process;
pub(crate) mod qq_runtime;
pub(crate) mod release;

use super::manager::ChannelManager;
use axum::extract::{Extension, Path, Query};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use blora_types::channels::{
    ChannelConfig, PLATFORM_SNOWLUMA, SNOWLUMA_MODE_HTTP_SSE, SNOWLUMA_MODE_HTTP_WEBHOOK,
    SNOWLUMA_MODE_WEBSOCKET, SNOWLUMA_MODE_WEBSOCKET_REVERSE,
};
use config::{pick_free_port, port_in_use};
use process::{ProcessSupervisor, docker_available, remove_dir_checked};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_stream::StreamExt as _;

static JOB_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JobStatus {
    pub id: String,
    pub kind: String,
    pub state: String,
    pub stage: String,
    pub progress: u8,
    pub message: String,
    pub detail: Value,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    #[serde(skip_serializing)]
    cancel: Arc<AtomicBool>,
}

impl JobStatus {}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct InstallRequest {
    pub version: Option<String>,
    pub flavor: String,
    pub method: String,
    pub docker_image: String,
    pub mode: String,
    pub token: Option<String>,
    pub channel_id: String,
    pub channel_name: Option<String>,
    pub workspace: Option<String>,
    pub permission_mode: String,
    pub dm_policy: String,
    pub group_policy: String,
    pub webhook_base_url: Option<String>,
    pub webui_port: u16,
    pub http_port: u16,
    pub ws_port: u16,
    pub webui_password: Option<String>,
    pub config_policy: String,
    pub auto_start: bool,
    pub accept_eula: bool,
    pub accept_privacy: bool,
    pub local_package: Option<String>,
    pub mirror: Option<String>,
    pub install_root: Option<String>,
    pub github_repo: Option<String>,
    pub api_base: Option<String>,
    pub release_base: Option<String>,
    pub enable_channel: bool,
    pub status_command_enabled: Option<bool>,
}

impl Default for InstallRequest {
    fn default() -> Self {
        Self {
            version: None,
            flavor: "full".to_owned(),
            method: "native".to_owned(),
            docker_image: process::DOCKER_IMAGE_DEFAULT.to_owned(),
            mode: SNOWLUMA_MODE_WEBSOCKET.to_owned(),
            token: None,
            channel_id: "snowluma-main".to_owned(),
            channel_name: None,
            workspace: None,
            permission_mode: "auto".to_owned(),
            dm_policy: "pairing".to_owned(),
            group_policy: "mention".to_owned(),
            webhook_base_url: None,
            webui_port: 5099,
            http_port: 3000,
            ws_port: 3001,
            webui_password: None,
            config_policy: "overwrite".to_owned(),
            auto_start: true,
            accept_eula: false,
            accept_privacy: false,
            local_package: None,
            mirror: None,
            install_root: None,
            github_repo: None,
            api_base: None,
            release_base: None,
            enable_channel: true,
            status_command_enabled: None,
        }
    }
}

pub(crate) struct SnowLumaDeployManager {
    pub(crate) supervisor: Arc<ProcessSupervisor>,
    mgr: Arc<ChannelManager>,
    jobs: Mutex<std::collections::HashMap<String, JobStatus>>,
    events_tx: tokio::sync::broadcast::Sender<String>,
    pub(crate) daemon_base: String,
}

impl SnowLumaDeployManager {
    pub(crate) fn new(root: PathBuf, mgr: Arc<ChannelManager>, daemon_base: String) -> Arc<Self> {
        let supervisor = Arc::new(ProcessSupervisor::new(root));
        let (events_tx, _) = tokio::sync::broadcast::channel(512);
        let manager = Arc::new(Self {
            supervisor,
            mgr,
            jobs: Mutex::new(std::collections::HashMap::new()),
            events_tx,
            daemon_base,
        });
        Self::spawn_autostart(&manager);
        manager
    }

    #[allow(dead_code)]
    pub(crate) fn root_dir(&self) -> PathBuf {
        self.supervisor.deploy_root()
    }

    pub(crate) async fn shutdown(&self) {
        let _ = tokio::task::spawn_blocking({
            let sup = self.supervisor.clone();
            move || sup.stop()
        })
        .await;
    }

    fn spawn_autostart(manager: &Arc<Self>) {
        let me = Arc::clone(manager);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let state = me.supervisor.state_snapshot();
            if state.auto_start
                && state.installed
                && matches!(state.method.as_str(), "native" | "docker")
            {
                let outcome = tokio::task::spawn_blocking({
                    let sup = me.supervisor.clone();
                    move || sup.start_for_autostart()
                })
                .await;
                match outcome {
                    Ok(Ok(true)) => {
                        me.supervisor
                            .append_log("auto-started SnowLuma with daemon");
                    }
                    Ok(Ok(false)) => {}
                    Ok(Err(err)) => {
                        me.supervisor
                            .append_log(&format!("auto-start SnowLuma failed: {err}"));
                    }
                    Err(err) => {
                        me.supervisor
                            .append_log(&format!("auto-start SnowLuma task failed: {err}"));
                    }
                }
            }
        });
    }

    fn publish(&self, snapshot: &JobStatus) {
        if let Ok(text) = serde_json::to_string(snapshot) {
            let _ = self.events_tx.send(text);
        }
    }

    fn update_job(&self, id: &str, f: impl FnOnce(&mut JobStatus)) -> JobStatus {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let entry = jobs.get_mut(id).expect("job exists");
        f(entry);
        let snapshot = entry.clone();
        drop(jobs);
        self.publish(&snapshot);
        snapshot
    }

    pub(crate) fn job(&self, id: &str) -> Option<JobStatus> {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    fn create_job(&self, kind: &str) -> JobStatus {
        let seq = JOB_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("job-{}-{seq}", uuid::Uuid::new_v4().simple());
        let job = JobStatus {
            id: id.clone(),
            kind: kind.to_owned(),
            state: "running".to_owned(),
            stage: "prepare".to_owned(),
            progress: 0,
            message: "准备开始".to_owned(),
            detail: Value::Null,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            finished_at_ms: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, job.clone());
        self.publish(&job);
        job
    }

    pub(crate) fn status_json(&self) -> Value {
        let state = self.supervisor.state_snapshot();
        let running = self.supervisor.is_running();
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let native_supported = release::target_triple_for(os, arch).is_some();
        let docker_ok = docker_available();
        let node_version = config::has_node_runtime();
        let per_uin: Vec<String> = {
            let config_dir = self.supervisor.data_dir().join("config");
            let mut names: Vec<String> = fs::read_dir(&config_dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().to_string();
                    (name.starts_with("onebot_")
                        && name.ends_with(".json")
                        && name != "onebot.json")
                        .then_some(name)
                })
                .collect();
            names.sort();
            names
        };
        let mut releases: Vec<String> = fs::read_dir(self.supervisor.releases_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                (e.path().is_dir() && !name.starts_with('.')).then_some(name)
            })
            .collect();
        releases.sort();
        let qq_runtime = self.supervisor.qq_runtime_snapshot();
        let qq_qr_ready = qq_runtime
            .pointer("/qrLoginUrl")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let qq_managed = qq_runtime
            .get("managed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let qq_installed = qq_runtime
            .get("qqInstalled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let qq_bootstrapping = qq_runtime
            .get("bootstrapping")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let qq_last_error = qq_runtime
            .get("lastError")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let channel_online = state
            .channel_id
            .as_deref()
            .and_then(|id| self.mgr.channel_state(id))
            .is_some_and(|s| s.as_str() == "online");
        let diagnosis = if !state.installed {
            "尚未安装 SnowLuma：请先完成部署向导。".to_owned()
        } else if !running {
            "SnowLuma 当前未运行：展开「更多管理」点击启动，或重启 Blora daemon 自动拉起。"
                .to_owned()
        } else if channel_online {
            "SnowLuma 与 QQ 已在线：可直接在 QQ 私聊或群内 @ 机器人对话。".to_owned()
        } else if let Some(err) = qq_last_error {
            format!("QQ 托管客户端启动失败：{err}")
        } else if qq_bootstrapping {
            "正在下载并安装官方 QQ 客户端，请稍候…".to_owned()
        } else if !qq_installed {
            "未检测到 QQ 客户端：Blora 启动 SnowLuma 时会自动下载安装官方 Linux QQ。".to_owned()
        } else if qq_qr_ready {
            "QQ 已启动并生成登录二维码：用手机 QQ 扫码登录（按 q 可全屏显示二维码）。".to_owned()
        } else if qq_managed {
            "SnowLuma 运行中，QQ 客户端正在启动并等待登录界面就绪（通常数秒）：稍候会自动显示二维码，也可按 r 刷新或按 o 打开 WebUI 扫码。".to_owned()
        } else {
            "SnowLuma 运行中，但 QQ 客户端尚未接入：请确认 QQ 已安装并登录，或重新启动服务。"
                .to_owned()
        };
        json!({
            "installed": state.installed,
            "running": running,
            "state": if running { "running" } else if state.installed { "stopped" } else { "not_installed" },
            "method": state.method,
            "version": state.version,
            "previousVersion": state.previous_version,
            "flavor": state.flavor,
            "mode": state.mode,
            "channelId": state.channel_id,
            "channelOnline": channel_online,
            "diagnosis": diagnosis,
            "webuiUrl": self.supervisor.webui_url(),
            "webuiAutoLoginUrl": self.supervisor.auto_login_url(),
            "webuiHost": state.webui_host,
            "webuiPort": state.webui_port,
            "httpPort": state.http_port,
            "wsPort": state.ws_port,
            "webuiPassword": state.webui_password,
            "qqRuntime": qq_runtime,
            "autoStart": state.auto_start,
            "statusCommandEnabled": state.status_command_enabled,
            "installDir": state.install_dir,
            "deployRoot": self.supervisor.deploy_root(),
            "releases": releases,
            "perUinConfigs": per_uin,
            "platform": { "os": os, "arch": arch, "nativeSupported": native_supported },
            "docker": { "available": docker_ok },
            "node": { "available": node_version.is_some(), "version": node_version },
            "ports": {
                "webui": port_in_use(state.webui_port),
                "http": port_in_use(state.http_port),
                "ws": port_in_use(state.ws_port),
            },
            "guidance": "请先在本机启动并登录 QQ 客户端，然后打开 SnowLuma WebUI 查看 QQ 进程（已开启自动加载），在「QQ 进程」页面确认账号已接入后再测试连接。"
        })
    }

    pub(crate) fn list_releases(
        &self,
        mirror: Option<String>,
        github_repo: Option<String>,
    ) -> Result<Value, String> {
        let state = self.supervisor.state_snapshot();
        let source = release::ReleaseSource {
            repo: opt_nonempty(github_repo).or_else(|| opt_nonempty(state.github_repo)),
            mirror: opt_nonempty(mirror).or_else(|| opt_nonempty(state.mirror)),
            api_base: None,
            release_base: None,
        };
        let info = release::fetch_release(&source, None)?;
        Ok(serde_json::to_value(info).unwrap_or(Value::Null))
    }

    pub(crate) fn start_install(
        self: &Arc<Self>,
        req: InstallRequest,
    ) -> Result<JobStatus, String> {
        validate_install_request(&req, false)?;
        let job = self.create_job("install");
        let me = Arc::clone(self);
        let id = job.id.clone();
        tokio::spawn(async move {
            me.run_install(&id, req, false).await;
        });
        Ok(job)
    }

    pub(crate) fn start_upgrade(
        self: &Arc<Self>,
        version: Option<String>,
        mirror: Option<String>,
        github_repo: Option<String>,
    ) -> Result<JobStatus, String> {
        let mut req = InstallRequest::default();
        let state = self.supervisor.state_snapshot();
        req.version = version;
        req.mirror = opt_nonempty(mirror).or_else(|| opt_nonempty(state.mirror.clone()));
        req.github_repo =
            opt_nonempty(github_repo).or_else(|| opt_nonempty(state.github_repo.clone()));
        req.mode = state.mode.clone();
        req.channel_id = state
            .channel_id
            .clone()
            .unwrap_or_else(|| "snowluma-main".to_owned());
        req.webui_port = state.webui_port;
        req.http_port = state.http_port;
        req.ws_port = state.ws_port;
        req.webui_password = state.webui_password.clone();
        req.accept_eula = state.accept_consent;
        req.accept_privacy = state.accept_consent;
        req.auto_start = state.auto_start;
        req.flavor = state.flavor.clone();
        req.method = state.method.clone();
        validate_install_request(&req, true)?;
        let job = self.create_job("upgrade");
        let me = Arc::clone(self);
        let id = job.id.clone();
        tokio::spawn(async move {
            me.run_install(&id, req, true).await;
        });
        Ok(job)
    }

    async fn run_install(&self, id: &str, req: InstallRequest, is_upgrade: bool) {
        let _lock = match self.supervisor.acquire_operation_lock() {
            Ok(lock) => lock,
            Err(err) => {
                self.fail_job(id, err);
                return;
            }
        };
        let cancel_flag = self
            .job(id)
            .map(|j| j.cancel)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let cancelled = || cancel_flag.load(Ordering::Relaxed);

        let mode = match config::OneBotConfigPlan::new(
            &req.channel_id,
            &req.mode,
            req.token.as_deref().unwrap_or(""),
            req.webhook_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.daemon_base),
            req.http_port,
            req.ws_port,
            &req.config_policy,
        ) {
            Ok(plan) => plan,
            Err(err) => {
                self.fail_job(id, err);
                return;
            }
        };

        let state_snapshot = self.supervisor.state_snapshot();
        let prev_github_repo = state_snapshot.github_repo.clone();
        let prev_mirror = state_snapshot.mirror.clone();
        let mut root_dir = req
            .install_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| state_snapshot.install_dir.clone());

        let mut next_state = state_snapshot;
        next_state.method = if req.method == "docker" {
            "docker".into()
        } else {
            "native".into()
        };
        next_state.flavor = req.flavor.clone();
        next_state.docker_image = if req.docker_image.trim().is_empty() {
            process::DOCKER_IMAGE_DEFAULT.to_owned()
        } else {
            req.docker_image.clone()
        };
        next_state.install_dir = root_dir.clone();
        next_state.webui_port = if req.webui_port == 0 {
            5099
        } else {
            req.webui_port
        };
        next_state.http_port = if req.http_port == 0 {
            3000
        } else {
            req.http_port
        };
        next_state.ws_port = if req.ws_port == 0 { 3001 } else { req.ws_port };
        if let Some(pwd) = req
            .webui_password
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            next_state.webui_password = Some(pwd.to_owned());
        } else if next_state.webui_password.is_none() {
            next_state.webui_password = Some(config::generate_webui_password());
        }
        next_state.mode = mode.mode.clone();
        next_state.channel_id = Some(req.channel_id.clone());
        next_state.auto_start = req.auto_start;
        if let Some(enabled) = req.status_command_enabled {
            next_state.status_command_enabled = enabled;
        }
        next_state.accept_consent = req.accept_eula && req.accept_privacy;
        next_state.github_repo =
            opt_nonempty(req.github_repo.clone()).or_else(|| opt_nonempty(prev_github_repo));
        next_state.mirror = opt_nonempty(req.mirror.clone()).or_else(|| opt_nonempty(prev_mirror));
        // Persist the source choice immediately so retries and upgrades from the
        // management panel reuse it even when the download step fails.
        if next_state.method != "docker" {
            let _ = self.supervisor.save_state(next_state.clone());
        }

        // Port conflict avoidance (only when not already running our own instance).
        if !self.supervisor.is_running() {
            if port_in_use(next_state.webui_port) {
                next_state.webui_port = pick_free_port(next_state.webui_port);
            }
            if port_in_use(next_state.http_port) {
                next_state.http_port = pick_free_port(next_state.http_port);
            }
            if port_in_use(next_state.ws_port) {
                next_state.ws_port = pick_free_port(next_state.ws_port);
            }
        }
        let mode = match config::OneBotConfigPlan::new(
            &req.channel_id,
            &req.mode,
            &mode.token,
            req.webhook_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.daemon_base),
            next_state.http_port,
            next_state.ws_port,
            &req.config_policy,
        ) {
            Ok(plan) => plan.with_status_command_enabled(next_state.status_command_enabled),
            Err(err) => {
                self.fail_job(id, err);
                return;
            }
        };

        let runtime_dir = if next_state.method == "docker" {
            None
        } else if let Some(local) = req
            .local_package
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let archive_path = PathBuf::from(local);
            if !archive_path.is_file() {
                self.fail_job(id, format!("本地安装包不存在: {local}"));
                return;
            }
            self.update_job(id, |j| {
                j.stage = "verifying".into();
                j.progress = 10;
                j.message = "校验本地安装包".into();
            });
            let sha = release::sha256_file(&archive_path).unwrap_or_default();
            let staging = self
                .supervisor
                .deploy_root()
                .join(format!("staging-local-{}", uuid::Uuid::new_v4().simple()));
            if let Err(err) = archive::extract_archive(&archive_path, &staging, 20000) {
                self.fail_job(id, format!("解压本地安装包失败: {err}"));
                return;
            }
            let version = read_package_version(&staging).unwrap_or_else(|| {
                let hash = &sha[..12.min(sha.len())];
                format!("local-{hash}")
            });
            let target = self.supervisor.releases_dir().join(&version);
            next_state.previous_version = next_state.version.clone();
            next_state.version = Some(version.clone());
            if !is_upgrade {
                next_state.previous_version = None;
            }
            Some((staging, target))
        } else {
            self.update_job(id, |j| {
                j.stage = "downloading_meta".into();
                j.progress = 5;
                j.message = "获取 SnowLuma 发布信息".into();
            });
            let source = release::ReleaseSource {
                repo: next_state.github_repo.clone(),
                mirror: next_state.mirror.clone(),
                api_base: req.api_base.clone(),
                release_base: req.release_base.clone(),
            };
            let info = match release::fetch_release(&source, req.version.as_deref()) {
                Ok(info) => info,
                Err(err) => {
                    self.fail_job(id, err);
                    return;
                }
            };
            let Some(asset) = release::pick_asset(
                &info.assets,
                &info.version,
                std::env::consts::OS,
                std::env::consts::ARCH,
                &req.flavor,
            ) else {
                self.fail_job(
                    id,
                    format!(
                        "未找到匹配 {}-{}（{} 版）的发布包；可改用 Docker 模式",
                        std::env::consts::OS,
                        std::env::consts::ARCH,
                        req.flavor
                    ),
                );
                return;
            };
            let downloads = self.supervisor.downloads_dir();
            let archive_path = downloads.join(&asset.name);
            if archive_path.is_file()
                && let Ok(existing_sha) = release::sha256_file(&archive_path)
                && existing_sha.eq_ignore_ascii_case(&asset.sha256)
            {
                self.update_job(id, |j| {
                    j.stage = "verifying".into();
                    j.progress = 50;
                    j.message = "复用已校验的缓存安装包".into();
                });
            } else {
                self.update_job(id, |j| {
                    j.stage = "downloading".into();
                    j.progress = 15;
                    j.message = format!("下载 {}（{} MB）", asset.name, asset.size / 1024 / 1024);
                });
                if cancelled() {
                    self.fail_job(id, "安装任务已取消".into());
                    return;
                }
                let asset_for_dl = asset.clone();
                let archive_for_dl = archive_path.clone();
                let mirror_for_dl = next_state.mirror.clone();
                let dl_cancel = Arc::clone(&cancel_flag);
                let dl_res = tokio::task::spawn_blocking(move || {
                    release::download_verified(
                        &asset_for_dl,
                        &archive_for_dl,
                        mirror_for_dl.as_deref(),
                        &|| dl_cancel.load(Ordering::Relaxed),
                    )
                })
                .await;
                if let Err(err) = match dl_res {
                    Ok(res) => res,
                    Err(e) => Err(format!("下载任务异常: {e}")),
                } {
                    self.fail_job(id, err);
                    return;
                }
            }
            if cancelled() {
                self.fail_job(id, "安装任务已取消".into());
                return;
            }
            self.update_job(id, |j| {
                j.stage = "extracting".into();
                j.progress = 60;
                j.message = "SHA-256 校验通过，开始安全解压".into();
            });
            let staging = self
                .supervisor
                .deploy_root()
                .join(format!("staging-{}", uuid::Uuid::new_v4().simple()));
            let ext_src = archive_path.clone();
            let ext_dst = staging.clone();
            let ext_res = tokio::task::spawn_blocking(move || {
                archive::extract_archive(&ext_src, &ext_dst, 20000)
            })
            .await;
            let ext_ok = matches!(ext_res, Ok(Ok(_)));
            if !ext_ok {
                let msg = match ext_res {
                    Ok(Err(e)) => format!("解压失败: {e}"),
                    Err(e) => format!("解压任务异常: {e}"),
                    Ok(Ok(_)) => String::new(),
                };
                self.fail_job(id, msg);
                return;
            }
            let version = info.version.clone();
            let target = self.supervisor.releases_dir().join(&version);
            next_state.previous_version = next_state.version.clone();
            next_state.version = Some(version.clone());
            Some((staging, target))
        };

        if next_state.method != "docker"
            && let Some((staging, target)) = runtime_dir
        {
            self.update_job(id, |j| {
                j.stage = "installing".into();
                j.progress = 72;
                j.message = "安装运行时".into();
            });
            if target.exists() {
                if let Err(err) = remove_dir_checked(&self.supervisor.releases_dir(), &target) {
                    let _ = remove_dir_checked(&self.supervisor.deploy_root(), &staging);
                    self.fail_job(id, err);
                    return;
                }
            }
            if let Some(parent) = target.parent() {
                if let Err(err) = std::fs::create_dir_all(parent) {
                    self.fail_job(id, format!("创建运行时目录失败: {err}"));
                    return;
                }
            }
            if let Err(err) = std::fs::rename(&staging, &target) {
                let _ = remove_dir_checked(&self.supervisor.deploy_root(), &staging);
                self.fail_job(id, format!("激活运行时版本失败: {err}"));
                return;
            }
            root_dir.clone_from(&target);
        } else {
            // Keep stable release dir pointer for docker.
            next_state.install_dir = root_dir;
        }

        self.update_job(id, |j| {
            j.stage = "configuring".into();
            j.progress = 80;
            j.message = "生成 SnowLuma OneBot 配置与 Blora 渠道".into();
        });

        let config_outcome = match mode.write(&self.supervisor.data_dir()) {
            Ok(outcome) => outcome,
            Err(err) => {
                self.fail_job(id, format!("写入 OneBot 配置失败: {err}"));
                return;
            }
        };
        if mode.policy != "skip" {
            if let Err(err) = config::apply_status_command_enabled(
                &self.supervisor.data_dir(),
                next_state.status_command_enabled,
            ) {
                self.supervisor
                    .append_log(&format!("failed to sync #sl statusCommand setting: {err}"));
            }
        }
        next_state.webui_port = next_state.webui_port.max(1);
        next_state.installed = true;
        if next_state.method == "native" {
            next_state.install_dir = self
                .supervisor
                .releases_dir()
                .join(next_state.version.as_deref().unwrap_or(""));
        }
        if let Err(err) = self.supervisor.save_state(next_state.clone()) {
            self.fail_job(id, err);
            return;
        }

        self.update_job(id, |j| {
            j.stage = "starting".into();
            j.progress = 88;
            j.message = "启动 SnowLuma 服务".into();
        });

        let _ = tokio::task::spawn_blocking({
            let sup = self.supervisor.clone();
            move || sup.stop()
        })
        .await;
        let start_res = tokio::task::spawn_blocking({
            let sup = self.supervisor.clone();
            move || sup.start()
        })
        .await;
        let start_err = match start_res {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(e) => Some(e.to_string()),
        };
        if let Some(err) = start_err {
            // Rollback to previous version when upgrade fails to start.
            if is_upgrade && let Some(prev) = next_state.previous_version.clone() {
                let mut rollback = next_state.clone();
                rollback.version = Some(prev);
                let _ = self.supervisor.save_state(rollback.clone());
                let sup = self.supervisor.clone();
                let _ = tokio::task::spawn_blocking(move || sup.start()).await;
            }
            self.fail_job(id, format!("SnowLuma 启动失败: {err}"));
            return;
        }
        let healthy = tokio::task::spawn_blocking({
            let sup = self.supervisor.clone();
            let cancel = Arc::clone(&cancel_flag);
            move || sup.check_health(Duration::from_secs(25), &cancel)
        })
        .await
        .unwrap_or(false);
        if !healthy {
            let tail = self.supervisor.read_logs(30).join("\n");
            self.supervisor
                .append_log(&format!("health check failed, logs:\n{tail}"));
        }

        // Save and start Blora channel.
        let mut cfg = mode.blora_channel_config(&req.channel_id);
        cfg.name = req.channel_name.clone();
        cfg.workspace = req.workspace.clone();
        cfg.permission_mode = req.permission_mode.clone();
        cfg.dm_policy = req.dm_policy.clone();
        cfg.group_policy = req.group_policy.clone();
        if !cfg.allow_all_users && (cfg.dm_policy == "open" || cfg.group_policy == "open") {
            cfg.allow_all_users = true;
        }
        cfg.enabled = req.enable_channel;
        let channel_info = self.mgr.upsert_channel(cfg).await;

        self.update_job(id, |j| {
            j.stage = "ready".into();
            j.progress = 100;
            j.state = "completed".to_owned();
            j.message = if config_outcome.per_uin_files.is_empty() {
                "SnowLuma 部署完成，渠道已配置并启动".to_owned()
            } else {
                format!(
                    "SnowLuma 部署完成；检测到按账号配置文件（{}），其优先级高于全局 onebot.json，请在 WebUI 中确认对应账号的网络配置",
                    config_outcome.per_uin_files.join(", ")
                )
            };
            j.detail = json!({
                "webuiUrl": self.supervisor.webui_url(),
                "webuiAutoLoginUrl": self.supervisor.auto_login_url(),
                "webuiPassword": next_state.webui_password,
                "version": next_state.version,
                "channel": channel_info.as_ref().ok(),
                "channelError": channel_info.as_ref().err(),
                "healthy": healthy,
                "callbackHttp": mode.callback_http_url,
                "callbackWs": mode.callback_ws_url,
                "oneBotToken": mode.token,
                "config": {
                    "wrote": config_outcome.wrote,
                    "backedUp": config_outcome.backed_up,
                    "mergedExisting": config_outcome.merged_existing,
                    "perUinFiles": config_outcome.per_uin_files,
                }
            });
            j.finished_at_ms = Some(chrono::Utc::now().timestamp_millis());
        });
    }

    fn fail_job(&self, id: &str, message: String) {
        self.supervisor
            .append_log(&format!("job {id} failed: {message}"));
        self.update_job(id, |j| {
            j.state = "failed".to_owned();
            j.message = message;
            j.finished_at_ms = Some(chrono::Utc::now().timestamp_millis());
        });
    }

    pub(crate) fn cancel_job(&self, id: Option<&str>) -> Value {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let mut cancelled_ids = Vec::new();
        for job in jobs.values_mut() {
            if job.state == "running" && id.is_none_or(|target| job.id == target) {
                job.cancel.store(true, Ordering::Relaxed);
                cancelled_ids.push(job.id.clone());
            }
        }
        drop(jobs);
        json!({"cancelled": cancelled_ids})
    }

    pub(crate) fn set_status_command_enabled(&self, enabled: bool) -> Result<Value, String> {
        let _lock = self.supervisor.acquire_operation_lock()?;
        let mut state = self.supervisor.state_snapshot();
        let updated_files =
            config::apply_status_command_enabled(&self.supervisor.data_dir(), enabled)?;
        state.status_command_enabled = enabled;
        self.supervisor.save_state(state)?;
        let was_running = self.supervisor.is_running();
        let mut restarted = false;
        if was_running && !updated_files.is_empty() {
            self.supervisor.restart()?;
            let _ = self
                .supervisor
                .check_health(Duration::from_secs(15), &AtomicBool::new(false));
            restarted = true;
        }
        let action = if enabled {
            "已开启 #sl 状态回复"
        } else {
            "已关闭 #sl 状态回复"
        };
        let message = if updated_files.is_empty() {
            format!("{action}；未找到 SnowLuma 配置文件，将在下次部署或重新配置后生效")
        } else if restarted {
            format!("{action}，已重启 SnowLuma 生效")
        } else if was_running {
            format!("{action}，配置文件已更新")
        } else {
            format!("{action}，SnowLuma 下次启动时生效")
        };
        Ok(json!({
            "ok": true,
            "enabled": enabled,
            "updatedFiles": updated_files,
            "restarted": restarted,
            "message": message
        }))
    }

    pub(crate) fn process_action(&self, action: &str) -> Result<Value, String> {
        let _lock = self.supervisor.acquire_operation_lock()?;
        let msg = match action {
            "start" => {
                self.supervisor.start()?;
                self.supervisor
                    .check_health(Duration::from_secs(15), &AtomicBool::new(false));
                "SnowLuma 已启动"
            }
            "stop" => {
                self.supervisor.stop()?;
                "SnowLuma 已停止"
            }
            "restart" => {
                self.supervisor.restart()?;
                self.supervisor
                    .check_health(Duration::from_secs(15), &AtomicBool::new(false));
                "SnowLuma 已重启"
            }
            other => return Err(format!("不支持的进程操作: {other}")),
        };
        Ok(json!({
            "ok": true,
            "message": msg,
            "running": self.supervisor.is_running(),
            "webuiUrl": self.supervisor.webui_url(),
            "webuiAutoLoginUrl": self.supervisor.auto_login_url(),
        }))
    }

    pub(crate) fn rollback(&self) -> Result<Value, String> {
        let _lock = self.supervisor.acquire_operation_lock()?;
        let state = self.supervisor.state_snapshot();
        let Some(prev) = state.previous_version.clone() else {
            return Err("没有可回滚的历史版本".to_owned());
        };
        if !self.supervisor.releases_dir().join(&prev).is_dir() {
            return Err(format!("上一版本目录不存在: {prev}"));
        }
        self.supervisor.stop()?;
        let mut next = state.clone();
        next.version = Some(prev.clone());
        next.previous_version = state.version.clone();
        self.supervisor.save_state(next)?;
        self.supervisor.start()?;
        Ok(json!({"ok": true, "version": prev}))
    }

    pub(crate) async fn uninstall(
        &self,
        purge_data: bool,
        remove_channel: bool,
        delete_runtime: bool,
    ) -> Result<Value, String> {
        let _lock = self.supervisor.acquire_operation_lock()?;
        tokio::task::spawn_blocking({
            let sup = self.supervisor.clone();
            move || sup.stop()
        })
        .await
        .map_err(|e| e.to_string())??;
        let state = self.supervisor.state_snapshot();
        if state.method == "docker" {
            let _ = std::process::Command::new("docker")
                .args(["rm", "-f", "blora-snowluma"])
                .output();
        }
        if remove_channel && let Some(cid) = state.channel_id.as_deref() {
            self.mgr.delete_channel(cid).await?;
        }
        if purge_data {
            remove_dir_checked(&self.supervisor.deploy_root(), &self.supervisor.data_dir())?;
        }
        if delete_runtime {
            remove_dir_checked(
                &self.supervisor.deploy_root(),
                &self.supervisor.releases_dir(),
            )?;
            let mut next = state.clone();
            next.installed = false;
            next.version = None;
            next.previous_version = None;
            next.channel_id = None;
            self.supervisor.save_state(next)?;
        }
        Ok(json!({"ok": true, "purgedData": purge_data, "removedChannel": remove_channel}))
    }

    pub(crate) async fn configure_channel(&self, mut cfg: ChannelConfig) -> Result<Value, String> {
        cfg.platform = PLATFORM_SNOWLUMA.to_owned();
        let info = self.mgr.upsert_channel(cfg).await?;
        Ok(serde_json::to_value(info).unwrap_or(Value::Null))
    }

    pub(crate) async fn test_connection(&self) -> Value {
        let state = self.supervisor.state_snapshot();
        let Some(channel_id) = state.channel_id.as_deref() else {
            return json!({"ok": false, "message": "尚未配置关联渠道"});
        };
        let channel_cfg = self.mgr.store.get(channel_id).ok().flatten();
        let Some(cfg) = channel_cfg else {
            return json!({"ok": false, "message": format!("渠道 {channel_id} 不存在")});
        };
        let token = cfg.token.clone().unwrap_or_default();
        let base = cfg.snowluma_http_base();
        let webui_url = format!("{}/api/auth/state", self.supervisor.webui_url());
        let webui_reachable = tokio::task::spawn_blocking(move || {
            ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(3))
                .build()
                .get(&webui_url)
                .call()
                .is_ok()
        })
        .await
        .unwrap_or(false);
        let ws_mode = cfg.connection_mode == "websocket";
        let onebot = if ws_mode {
            None
        } else {
            Some(tokio::task::spawn_blocking(move || transport_http_test(&base, &token)).await)
        };
        let info = self.mgr.status_info(channel_id).await;
        let channel_online = info.as_ref().is_some_and(|i| i.state == "online");
        let (onebot_ok, onebot_detail) = match onebot {
            Some(Ok(Ok(data))) => (true, data),
            Some(Ok(Err(err))) => (channel_online, json!({"error": err})),
            Some(Err(err)) => (channel_online, json!({"error": err.to_string()})),
            None => (
                channel_online,
                json!({
                    "transport": "websocket",
                    "channelState": info.as_ref().map(|i| i.state.clone()),
                    "lastError": info.as_ref().and_then(|i| i.last_error.clone()),
                }),
            ),
        };
        let hint = if onebot_ok {
            "SnowLuma 与 QQ 会话已在线，可以直接在私聊或群聊中使用"
        } else if ws_mode {
            "SnowLuma 正在运行，但 Blora 的 WebSocket 渠道尚未连上 OneBot（请确认手机 QQ 已扫码登录，并在 SnowLuma 网络配置中开启 WebSocket 服务）"
        } else {
            "SnowLuma 运行中但 QQ 尚未登录/加载。请启动 QQ 客户端并打开 SnowLuma WebUI 加载对应 QQ 进程。"
        };
        json!({
            "ok": onebot_ok,
            "webuiReachable": webui_reachable,
            "oneBotOnline": onebot_ok,
            "loginInfo": onebot_detail,
            "channelId": channel_id,
            "hint": hint
        })
    }
}

fn transport_http_test(base: &str, token: &str) -> Result<Value, String> {
    super::platforms::snowluma::transport::http_action(base, token, "get_login_info", json!({}))
        .map_err(|e| e.message)
}

fn read_package_version(dir: &FsPath) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("release.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value
        .get("version")
        .or_else(|| value.get("tag_name"))
        .and_then(Value::as_str)
        .map(|v| v.trim_start_matches('v').to_owned())
        .filter(|v| !v.is_empty())
}

fn opt_nonempty(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn validate_install_request(req: &InstallRequest, upgrade: bool) -> Result<(), String> {
    if let Some(repo) = opt_nonempty(req.github_repo.clone()) {
        release::validate_repo(&repo)?;
    }
    if req.method != "docker" && !req.accept_eula && !upgrade {
        // Consent is checked against accept_eula && accept_privacy; both required for first install.
    }
    if !upgrade && req.method != "docker" && !(req.accept_eula && req.accept_privacy) {
        return Err(
            "安装 SnowLuma 前需勾选同意其《最终用户许可协议》(EULA) 与《隐私政策》".to_owned(),
        );
    }
    if !upgrade && req.method == "docker" && !(req.accept_eula && req.accept_privacy) {
        return Err("使用 Docker 部署 SnowLuma 同样需要同意其 EULA 与隐私政策".to_owned());
    }
    let mode = blora_types::channels::normalize_snowluma_mode(&req.mode)?;
    if mode == SNOWLUMA_MODE_WEBSOCKET_REVERSE || mode == SNOWLUMA_MODE_HTTP_WEBHOOK {
        if req.channel_id.trim().is_empty()
            || !blora_types::channels::valid_channel_id(&req.channel_id)
        {
            return Err("渠道 ID 只能包含字母、数字、-、_（1~64 位）".to_owned());
        }
    }
    Ok(())
}

pub(crate) fn routes<S: Clone + Send + Sync + 'static>(
    manager: Arc<SnowLumaDeployManager>,
) -> Router<S> {
    Router::new()
        .route("/api/snowluma/deploy/status", get(status_handler))
        .route("/api/snowluma/deploy/releases", get(releases_handler))
        .route("/api/snowluma/deploy/install", post(install_handler))
        .route("/api/snowluma/deploy/job/{id}", get(job_handler))
        .route("/api/snowluma/deploy/events", get(events_handler))
        .route("/api/snowluma/deploy/cancel", post(cancel_handler))
        .route("/api/snowluma/deploy/start", post(process_start))
        .route("/api/snowluma/deploy/stop", post(process_stop))
        .route("/api/snowluma/deploy/restart", post(process_restart))
        .route("/api/snowluma/deploy/upgrade", post(upgrade_handler))
        .route("/api/snowluma/deploy/rollback", post(rollback_handler))
        .route("/api/snowluma/deploy/uninstall", post(uninstall_handler))
        .route("/api/snowluma/deploy/logs", get(logs_handler))
        .route(
            "/api/snowluma/deploy/configure-channel",
            post(configure_channel_handler),
        )
        .route(
            "/api/snowluma/deploy/status-command",
            post(status_command_handler),
        )
        .route("/api/snowluma/deploy/test", post(test_handler))
        .route(
            "/api/snowluma/deploy/refresh-qq-qr",
            post(refresh_qq_qr_handler),
        )
        .layer(Extension(manager))
}

fn err_resp(status: StatusCode, err: String) -> axum::response::Response {
    (status, Json(json!({"error": err}))).into_response()
}

fn ok_json(value: Value) -> axum::response::Response {
    (StatusCode::OK, Json(value)).into_response()
}

async fn status_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    tokio::task::spawn_blocking(move || ok_json(mgr.status_json()))
        .await
        .unwrap_or_else(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ReleasesQuery {
    mirror: Option<String>,
    #[serde(alias = "github_repo")]
    github_repo: Option<String>,
}

async fn releases_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Query(query): Query<ReleasesQuery>,
) -> axum::response::Response {
    match mgr.list_releases(query.mirror, query.github_repo) {
        Ok(v) => ok_json(v),
        Err(err) => err_resp(StatusCode::BAD_GATEWAY, err),
    }
}

async fn install_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Json(body): Json<InstallRequest>,
) -> axum::response::Response {
    match mgr.start_install(body) {
        Ok(job) => (
            StatusCode::ACCEPTED,
            Json(serde_json::to_value(job).unwrap_or(Value::Null)),
        )
            .into_response(),
        Err(err) => err_resp(StatusCode::BAD_REQUEST, err),
    }
}

async fn job_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match mgr.job(&id) {
        Some(job) => ok_json(serde_json::to_value(job).unwrap_or(Value::Null)),
        None => err_resp(StatusCode::NOT_FOUND, format!("部署任务 {id} 不存在")),
    }
}

async fn events_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    let mut rx = mgr.events_tx.subscribe();
    let (tx, out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(text) => {
                    if tx.send(text).is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let stream = tokio_stream::wrappers::UnboundedReceiverStream::new(out_rx)
        .map(|text| Ok::<Event, std::convert::Infallible>(Event::default().data(text)));
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CancelBody {
    job_id: Option<String>,
}

async fn cancel_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    body: Option<Json<CancelBody>>,
) -> axum::response::Response {
    let job_id = body.and_then(|b| b.0.job_id);
    ok_json(mgr.cancel_job(job_id.as_deref()))
}

async fn process_start(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    match tokio::task::spawn_blocking(move || mgr.process_action("start")).await {
        Ok(Ok(v)) => ok_json(v),
        Ok(Err(err)) => err_resp(StatusCode::BAD_REQUEST, err),
        Err(err) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn process_stop(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    match tokio::task::spawn_blocking(move || mgr.process_action("stop")).await {
        Ok(Ok(v)) => ok_json(v),
        Ok(Err(err)) => err_resp(StatusCode::BAD_REQUEST, err),
        Err(err) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn process_restart(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    match tokio::task::spawn_blocking(move || mgr.process_action("restart")).await {
        Ok(Ok(v)) => ok_json(v),
        Ok(Err(err)) => err_resp(StatusCode::BAD_REQUEST, err),
        Err(err) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct StatusCommandBody {
    enabled: Option<bool>,
}

async fn status_command_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Json(body): Json<StatusCommandBody>,
) -> axum::response::Response {
    let Some(enabled) = body.enabled else {
        return err_resp(StatusCode::BAD_REQUEST, "缺少 enabled 布尔参数".to_owned());
    };
    match tokio::task::spawn_blocking(move || mgr.set_status_command_enabled(enabled)).await {
        Ok(Ok(v)) => ok_json(v),
        Ok(Err(err)) => err_resp(StatusCode::BAD_REQUEST, err),
        Err(err) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct UpgradeBody {
    version: Option<String>,
    mirror: Option<String>,
    #[serde(alias = "github_repo")]
    github_repo: Option<String>,
}

async fn upgrade_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Json(body): Json<UpgradeBody>,
) -> axum::response::Response {
    match mgr.start_upgrade(body.version, body.mirror, body.github_repo) {
        Ok(job) => (
            StatusCode::ACCEPTED,
            Json(serde_json::to_value(job).unwrap_or(Value::Null)),
        )
            .into_response(),
        Err(err) => err_resp(StatusCode::BAD_REQUEST, err),
    }
}

async fn rollback_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    match tokio::task::spawn_blocking(move || mgr.rollback()).await {
        Ok(Ok(v)) => ok_json(v),
        Ok(Err(err)) => err_resp(StatusCode::BAD_REQUEST, err),
        Err(err) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct UninstallBody {
    purge_data: bool,
    remove_channel: bool,
    delete_runtime: bool,
}

async fn uninstall_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Json(body): Json<UninstallBody>,
) -> axum::response::Response {
    match mgr
        .uninstall(body.purge_data, body.remove_channel, body.delete_runtime)
        .await
    {
        Ok(v) => ok_json(v),
        Err(err) => err_resp(StatusCode::BAD_REQUEST, err),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LogsQuery {
    tail: usize,
}

async fn logs_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Query(query): Query<LogsQuery>,
) -> axum::response::Response {
    let tail = if query.tail == 0 { 200 } else { query.tail };
    ok_json(json!({"lines": mgr.supervisor.read_logs(tail)}))
}

async fn configure_channel_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
    Json(cfg): Json<ChannelConfig>,
) -> axum::response::Response {
    match mgr.configure_channel(cfg).await {
        Ok(v) => ok_json(v),
        Err(err) => err_resp(StatusCode::BAD_REQUEST, err),
    }
}

async fn test_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    ok_json(mgr.test_connection().await)
}

async fn refresh_qq_qr_handler(
    Extension(mgr): Extension<Arc<SnowLumaDeployManager>>,
) -> axum::response::Response {
    let sup = mgr.supervisor.clone();
    let _ = tokio::task::spawn_blocking(move || sup.refresh_qq_qr()).await;
    ok_json(mgr.status_json())
}

#[allow(dead_code)]
fn _unused_mode_consts() {
    let _ = (SNOWLUMA_MODE_WEBSOCKET, SNOWLUMA_MODE_HTTP_SSE);
}
