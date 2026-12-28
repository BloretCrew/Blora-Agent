// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Blora Agent self-update engine: release discovery, verified staging,
//! atomic activation through an external helper, and rollback.

pub mod apply;
pub mod extract;
pub mod github;
pub mod install_method;
pub mod state;
pub mod version;

pub use apply::{HelperAction, HelperArgs, apply_on_startup, run_helper, spawn_helper};
pub use install_method::{InstallMethod, detect_install_method};
pub use version::{ReleaseCandidate, select_release};

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blora_types::update::{
    InstallMethodInfo, UpdateChannel, UpdateConfig, UpdateMode, UpdatePhase, UpdateRuntimeState,
    UpdateStatus,
};
use sha2::Digest;

pub const DEFAULT_REPO: &str = "BloretCrew/Blora-Agent";
pub const DEFAULT_API_BASE: &str = "https://api.github.com";
pub const MAX_FAILURE_ATTEMPTS: u32 = 3;
pub const CHECK_CACHE_TTL_SECS: u64 = 3600;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("更新操作正在进行中，请稍后再试")]
    Busy,
    #[error("当前安装方式不支持自动更新：{0}")]
    UnsupportedInstall(String),
    #[error("当前频道暂无新版本：{0}")]
    NoUpdate(String),
    #[error("版本 '{0}' 的归档或 SHA256SUMS 缺失")]
    MissingAsset(String),
    #[error("SHA-256 校验失败：{0}")]
    DigestMismatch(String),
    #[error("发布包校验或解压失败：{0}")]
    InvalidPackage(String),
    #[error("GitHub 请求失败：{0}")]
    Http(String),
    #[error("GitHub API 请求额度已用尽，预计重置时间 {0}")]
    RateLimited(u64),
    #[error("更新切换或健康检查失败：{0}")]
    ApplyFailed(String),
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 序列化失败：{0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, UpdateError>;

#[derive(Debug, Clone)]
pub struct UpdaterOptions {
    pub home: PathBuf,
    pub current_version: String,
    pub repo: String,
    pub api_base: String,
    pub download_base: Option<String>,
    pub exe_path: PathBuf,
    pub env_installer: Option<String>,
    pub env_npm_package_dir: Option<PathBuf>,
    pub env_npm_wrapper: Option<String>,
    pub env_install_root: Option<PathBuf>,
    pub disable_auto_update: bool,
    pub offline: bool,
    pub channel_override: Option<UpdateChannel>,
    pub disable_staged_env: bool,
    pub check_cache_ttl_secs: u64,
}

impl UpdaterOptions {
    pub fn from_env(home: PathBuf) -> Self {
        let env_str = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let truthy = |name: &str| {
            env_str(name)
                .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "on"))
                .unwrap_or(false)
        };
        let channel_override =
            env_str("BLORA_UPDATE_CHANNEL").and_then(|v| UpdateChannel::from_str(&v).ok());
        let disable_auto_update =
            truthy("BLORA_DISABLE_AUTOUPDATER") || truthy("BLORA_DISABLE_UPDATE_CHECK");
        let offline = truthy("BLORA_OFFLINE");
        let download_base = env_str("BLORA_UPDATE_DOWNLOAD_BASE").or_else(|| {
            std::env::var("BLORA_DOWNLOAD_BASE_URL")
                .ok()
                .map(|s| s.trim().trim_end_matches('/').to_owned())
                .filter(|s| !s.is_empty())
        });
        Self {
            home,
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            repo: env_str("BLORA_UPDATE_REPO").unwrap_or_else(|| DEFAULT_REPO.to_owned()),
            api_base: env_str("BLORA_UPDATE_API_BASE")
                .unwrap_or_else(|| DEFAULT_API_BASE.to_owned()),
            download_base,
            exe_path: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("blora")),
            env_installer: env_str("BLORA_INSTALLER"),
            env_npm_package_dir: env_str("BLORA_NPM_PACKAGE_DIR").map(PathBuf::from),
            env_npm_wrapper: env_str("BLORA_NPM_WRAPPER"),
            env_install_root: env_str("BLORA_INSTALL_ROOT").map(PathBuf::from),
            disable_auto_update,
            offline,
            channel_override,
            disable_staged_env: truthy("BLORA_DISABLE_STAGED_UPDATE"),
            check_cache_ttl_secs: CHECK_CACHE_TTL_SECS,
        }
    }
}

pub struct Updater {
    pub options: UpdaterOptions,
}

impl Updater {
    pub fn new(options: UpdaterOptions) -> Self {
        Self { options }
    }

    pub fn from_home(home: PathBuf) -> Self {
        Self::new(UpdaterOptions::from_env(home))
    }

    pub fn home(&self) -> &Path {
        &self.options.home
    }

    pub fn updates_dir(&self) -> PathBuf {
        self.options.home.join("updates")
    }

    pub fn releases_dir(&self) -> PathBuf {
        self.updates_dir().join("releases")
    }

    pub fn release_dir(&self, version: &str) -> PathBuf {
        self.releases_dir().join(version)
    }

    pub fn staged_binary(&self, version: &str) -> PathBuf {
        self.release_dir(version).join("bin").join(bin_name())
    }

    pub fn state(&self) -> state::StateStore {
        state::StateStore::new(self.options.home.clone())
    }

    pub fn install_method(&self) -> InstallMethod {
        install_method::detect_with_options(&self.options)
    }

    pub fn install_method_info(&self) -> InstallMethodInfo {
        self.install_method().info()
    }

    pub fn load_config(&self) -> UpdateConfig {
        self.state().load_config()
    }

    pub fn save_config(&self, config: &UpdateConfig) -> Result<()> {
        self.state().save_config(config)
    }

    pub fn update_config(
        &self,
        mode: Option<UpdateMode>,
        channel: Option<UpdateChannel>,
        check_interval_hours: Option<u64>,
        dismissed_version: Option<Option<String>>,
    ) -> Result<UpdateConfig> {
        let mut config = self.load_config();
        if let Some(mode) = mode {
            config.mode = mode;
        }
        if let Some(channel) = channel {
            config.channel = channel;
        }
        if let Some(hours) = check_interval_hours {
            config.check_interval_hours = hours.max(1).min(24 * 30);
        }
        if let Some(dismissed) = dismissed_version {
            config.dismissed_version = dismissed;
        }
        self.save_config(&config)?;
        Ok(config)
    }

    pub fn effective_channel(&self, config: &UpdateConfig) -> UpdateChannel {
        self.options.channel_override.unwrap_or(config.channel)
    }

    pub fn load_runtime(&self) -> UpdateRuntimeState {
        let mut runtime = self.state().load_runtime();
        runtime.current_version = self.options.current_version.clone();
        runtime
    }

    pub fn status(&self) -> UpdateStatus {
        let config = self.load_config();
        let runtime = self.load_runtime();
        let install_method = self.install_method();
        let staged_path = runtime.staged_version.as_ref().and_then(|ver| {
            let dir = self.release_dir(ver);
            let bin = self.staged_binary(ver);
            if bin.is_file() || dir.join("blora-release.json").is_file() {
                Some(dir.to_string_lossy().into_owned())
            } else {
                None
            }
        });
        let supports_apply = install_method.supports_apply()
            && !(self.options.disable_auto_update && config.mode != UpdateMode::Off);
        UpdateStatus {
            current_version: self.options.current_version.clone(),
            config,
            install_method: install_method.info(),
            runtime,
            auto_update_disabled: self.options.disable_auto_update || self.options.offline,
            staged_path,
            supports_apply,
        }
    }

    pub fn check(
        &self,
        channel_override: Option<UpdateChannel>,
        force_network: bool,
    ) -> Result<Option<ReleaseCandidate>> {
        let _guard = self.state().lock_blocking(Duration::from_secs(30))?;
        let config = self.load_config();
        let channel = channel_override
            .or(self.options.channel_override)
            .unwrap_or(config.channel);
        let mut runtime = self.load_runtime();
        if runtime.phase == Some(UpdatePhase::Applying) {
            return Ok(runtime.available_version.as_deref().and_then(|v| {
                self.state()
                    .load_cached_candidate(v, channel)
                    .ok()
                    .flatten()
            }));
        }
        runtime.phase = Some(UpdatePhase::Checking);
        runtime.last_error = None;
        let _ = self.state().save_runtime(&runtime);

        let client =
            github::GithubClient::new(self.options.repo.clone(), self.options.api_base.clone());
        let result = client.list_releases(
            &self.options.home,
            self.options.check_cache_ttl_secs,
            force_network,
        );
        match result {
            Ok((releases, rate_limit_reset)) => {
                runtime.rate_limit_reset_at = rate_limit_reset;
                runtime.last_checked_at = Some(now_secs());
                let selected = select_release(&releases, channel, &self.options.current_version);
                if let Some(candidate) = &selected {
                    let _ = self.state().save_candidate_cache(candidate, channel);
                    runtime.available_version = Some(candidate.version.clone());
                    runtime.release_url = Some(candidate.html_url.clone());
                    runtime.release_notes = Some(truncate(&candidate.body, 2000));
                    if runtime.staged_version.as_deref().is_some_and(|staged| {
                        staged != candidate.version && !self.release_dir(staged).exists()
                    }) {
                        runtime.staged_version = None;
                    }
                    if runtime.phase != Some(UpdatePhase::Staged)
                        && runtime.staged_version.as_deref() != Some(candidate.version.as_str())
                    {
                        runtime.phase = Some(UpdatePhase::Idle);
                    }
                } else {
                    runtime.available_version = None;
                    runtime.phase = Some(UpdatePhase::Idle);
                }
                self.state().save_runtime(&runtime)?;
                Ok(selected)
            }
            Err(error) => {
                runtime.phase = if runtime.staged_version.is_some() {
                    Some(UpdatePhase::Staged)
                } else {
                    Some(UpdatePhase::Failed)
                };
                runtime.last_error = Some(error.to_string());
                self.state().save_runtime(&runtime)?;
                Err(error)
            }
        }
    }

    /// Download and stage a specific version (or look up the best candidate for `channel`).
    pub fn stage(&self, target_version: Option<&str>, channel: UpdateChannel) -> Result<PathBuf> {
        let release_dir = match target_version {
            Some(version) => {
                let dir = self.release_dir(version);
                if self.staged_binary(version).is_file()
                    || (dir.join("blora-release.json").is_file()
                        && dir.join("bin").join(desktop_bin_name()).is_file())
                {
                    return Ok(dir);
                }
                let releases = github::GithubClient::new(
                    self.options.repo.clone(),
                    self.options.api_base.clone(),
                )
                .list_releases(&self.options.home, self.options.check_cache_ttl_secs, true)?
                .0;
                let candidate = releases
                    .into_iter()
                    .find(|r| !r.draft && version::strip_v(&r.tag_name) == version)
                    .ok_or_else(|| UpdateError::NoUpdate(version.to_owned()))?;
                let candidate = ReleaseCandidate::from_api(&candidate, channel)
                    .ok_or_else(|| UpdateError::NoUpdate(version.to_owned()))?;
                self.stage_candidate(&candidate)?
            }
            None => {
                let candidate = self
                    .check(Some(channel), false)?
                    .ok_or_else(|| UpdateError::NoUpdate(channel.to_string()))?;
                self.stage_candidate(&candidate)?
            }
        };
        Ok(release_dir)
    }

    pub fn stage_candidate(&self, candidate: &ReleaseCandidate) -> Result<PathBuf> {
        let target = self.release_dir(&candidate.version);
        let expected_bin = target
            .join("bin")
            .join(self.install_method().staged_bin_name());
        if expected_bin.is_file() {
            let mut runtime = self.load_runtime();
            runtime.staged_version = Some(candidate.version.clone());
            runtime.phase = Some(UpdatePhase::Staged);
            runtime.last_error = None;
            self.state().save_runtime(&runtime)?;
            return Ok(target);
        }

        let lock = self.state().lock_blocking(Duration::from_secs(300))?;
        if expected_bin.is_file() {
            drop(lock);
            let mut runtime = self.load_runtime();
            runtime.staged_version = Some(candidate.version.clone());
            runtime.phase = Some(UpdatePhase::Staged);
            self.state().save_runtime(&runtime)?;
            return Ok(target);
        }

        let client =
            github::GithubClient::new(self.options.repo.clone(), self.options.api_base.clone());
        let mut runtime = self.load_runtime();
        runtime.phase = Some(UpdatePhase::Downloading);
        runtime.progress_percent = Some(5);
        runtime.available_version = Some(candidate.version.clone());
        runtime.release_url = Some(candidate.html_url.clone());
        runtime.release_notes = Some(truncate(&candidate.body, 2000));
        runtime.last_error = None;
        self.state().save_runtime(&runtime)?;

        let result = (|| -> Result<PathBuf> {
            let sums = client.download_sha256sums(
                &self.options.home,
                &candidate.tag_name,
                self.options.download_base.as_deref(),
            )?;
            let asset_name = self.install_method().asset_name(&candidate.version);
            let expected_digest = extract::find_digest_in_sums(&sums, &asset_name)
                .ok_or_else(|| UpdateError::MissingAsset(asset_name.clone()))?;
            runtime.progress_percent = Some(20);
            self.state().save_runtime(&runtime)?;
            let archive_path = client.download_asset(
                &self.options.home,
                &candidate.tag_name,
                &asset_name,
                self.options.download_base.as_deref(),
            )?;
            runtime.progress_percent = Some(70);
            runtime.phase = Some(UpdatePhase::Verifying);
            self.state().save_runtime(&runtime)?;
            let actual_digest = sha256_file(&archive_path)?;
            if !actual_digest.eq_ignore_ascii_case(&expected_digest) {
                return Err(UpdateError::DigestMismatch(asset_name));
            }

            let staging_tmp = self.releases_dir().join(format!(
                ".staging-{}-{}.tmp",
                candidate.version,
                std::process::id()
            ));
            if staging_tmp.exists() {
                let _ = std::fs::remove_dir_all(&staging_tmp);
            }
            std::fs::create_dir_all(&staging_tmp)?;
            let install = self.install_method();
            let unpack_result = extract::unpack_and_verify(
                &archive_path,
                &staging_tmp,
                install.is_desktop_lifecycle(),
                &candidate.version,
            );
            if let Err(error) = unpack_result {
                let _ = std::fs::remove_dir_all(&staging_tmp);
                return Err(error);
            }
            let staged_bin = staging_tmp.join("bin").join(install.staged_bin_name());
            extract::smoke_test_binary(&staged_bin, &candidate.version)?;
            if target.exists() {
                let _ = std::fs::remove_dir_all(&target);
            }
            std::fs::rename(&staging_tmp, &target).map_err(|err| {
                let _ = std::fs::remove_dir_all(&staging_tmp);
                err
            })?;
            Ok(target)
        })();

        match result {
            Ok(path) => {
                runtime.phase = Some(UpdatePhase::Staged);
                runtime.staged_version = Some(candidate.version.clone());
                runtime.progress_percent = Some(100);
                runtime.failure_version = Some(candidate.version.clone());
                runtime.failure_attempts = 0;
                runtime.last_error = None;
                self.state().save_runtime(&runtime)?;
                drop(lock);
                Ok(path)
            }
            Err(error) => {
                runtime.phase = Some(UpdatePhase::Failed);
                runtime.last_error = Some(error.to_string());
                let _ = self.state().save_runtime(&runtime);
                Err(error)
            }
        }
    }

    pub fn apply_staged(
        &self,
        target_version: Option<&str>,
        channel: UpdateChannel,
        force: bool,
        detached: bool,
    ) -> Result<String> {
        if !self.install_method().supports_apply() {
            return Err(UpdateError::UnsupportedInstall(
                self.install_method().info().label,
            ));
        }
        let target = match target_version {
            Some(ver) => ver.to_owned(),
            None => self
                .load_runtime()
                .staged_version
                .filter(|v| self.staged_binary(v).is_file())
                .unwrap_or_else(String::new),
        };
        let version = if target.is_empty() {
            self.stage(None, channel)?;
            self.load_runtime()
                .staged_version
                .ok_or_else(|| UpdateError::NoUpdate(channel.to_string()))?
        } else {
            self.stage(Some(&target), channel)?;
            target
        };

        if detached {
            self.mark_applying(&version)?;
            apply::spawn_helper(
                self,
                &HelperArgs {
                    home: self.options.home.clone(),
                    target_version: version.clone(),
                    action: HelperAction::Apply,
                    force,
                    restart_daemon: true,
                    exe_path: self.options.exe_path.clone(),
                    lifecycle_root: match self.install_method() {
                        InstallMethod::DesktopLifecycle { install_root } => Some(install_root),
                        _ => None,
                    },
                    pointer_switch: self.install_method().uses_pointer_switch(),
                },
            )?;
            return Ok(version);
        }
        apply::apply_now_sync(self, &version, force)
    }

    fn mark_applying(&self, version: &str) -> Result<()> {
        let mut runtime = self.load_runtime();
        runtime.phase = Some(UpdatePhase::Applying);
        runtime.staged_version = Some(version.to_owned());
        runtime.last_error = None;
        self.state().save_runtime(&runtime)
    }

    pub fn rollback(&self, detached: bool) -> Result<String> {
        self.rollback_with_options(detached, true)
    }

    pub fn rollback_with_options(&self, detached: bool, force: bool) -> Result<String> {
        if !self.install_method().supports_apply() {
            return Err(UpdateError::UnsupportedInstall(
                self.install_method().info().label,
            ));
        }
        if detached {
            let args = HelperArgs {
                home: self.options.home.clone(),
                target_version: self.load_runtime().previous_version.unwrap_or_default(),
                action: HelperAction::Rollback,
                force,
                restart_daemon: true,
                exe_path: self.options.exe_path.clone(),
                lifecycle_root: match self.install_method() {
                    InstallMethod::DesktopLifecycle { install_root } => Some(install_root),
                    _ => None,
                },
                pointer_switch: self.install_method().uses_pointer_switch(),
            };
            apply::spawn_helper(self, &args)?;
            return Ok(args.target_version);
        }
        apply::rollback_now_sync(self)
    }

    /// One pass of the background scheduler: check -> stage -> idle auto-apply.
    /// Returns a short human-readable outcome label.
    pub fn background_tick(&self) -> String {
        if self.options.offline || self.options.disable_auto_update {
            return "disabled".to_owned();
        }
        let config = self.load_config();
        if config.mode == UpdateMode::Off {
            return "off".to_owned();
        }
        if !self.install_method().supports_apply() {
            // Still check when notify-only is meaningful, e.g. DesktopBundle.
            if matches!(self.install_method(), InstallMethod::DesktopBundle { .. }) {
                let _ = self.check(None, false);
                return "notify-only-install".to_owned();
            }
            return "unsupported-install".to_owned();
        }

        let channel = self.effective_channel(&config);
        let candidate = match self.check(None, false) {
            Ok(Some(candidate)) => candidate,
            Ok(None) => return "up-to-date".to_owned(),
            Err(error) => return format!("check-error: {error}"),
        };

        if config.dismissed_version.as_deref() == Some(candidate.version.as_str())
            && self.load_runtime().staged_version.as_deref() != Some(candidate.version.as_str())
        {
            return "dismissed".to_owned();
        }

        if config.mode == UpdateMode::Notify {
            return format!("notify:{}", candidate.version);
        }

        // Staged mode: ensure binary is staged and verified on disk.
        if self.load_runtime().staged_version.as_deref() != Some(candidate.version.as_str())
            || !self.staged_binary(&candidate.version).is_file()
        {
            if let Err(error) = self.stage_candidate(&candidate) {
                return format!("stage-error: {error}");
            }
        }

        let runtime = self.load_runtime();
        if runtime.failure_version.as_deref() == Some(candidate.version.as_str())
            && runtime.failure_attempts >= MAX_FAILURE_ATTEMPTS
        {
            return "failure-cap-reached".to_owned();
        }

        if apply::daemon_has_active_work(&self.options.home) {
            return format!("staged-waiting-idle:{}", candidate.version);
        }

        match self.apply_staged(Some(&candidate.version), channel, false, true) {
            Ok(ver) => format!("apply-started:{ver}"),
            Err(error) => format!("apply-error:{error}"),
        }
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn bin_name() -> &'static str {
    if cfg!(windows) { "blora.exe" } else { "blora" }
}

pub fn desktop_bin_name() -> &'static str {
    if cfg!(windows) {
        "blora-desktop.exe"
    } else {
        "blora-desktop"
    }
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(hex_lower(&bytes))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex_lower(bytes)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect::<String>() + "…"
}
