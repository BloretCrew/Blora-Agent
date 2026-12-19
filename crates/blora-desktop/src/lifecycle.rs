// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Resumable desktop installation transactions.
//!
//! A desktop install is a sequence of filesystem, service, and daemon state
//! changes rather than one atomic operation. Every step that changes the
//! active release is recorded in `transaction.json` before it runs, so an
//! interrupted update can be completed in the opposite direction on the next
//! invocation without guessing what happened.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use fs4::FileExt;
use serde::{Deserialize, Serialize};

use crate::install::{
    self, ACTIVE, Activation, InstallError, MANIFEST, activate, activate_launcher,
    install_launcher, remove_installed_tree, remove_launcher, remove_staged,
};
use crate::release::{ReleaseError, read_manifest};
use crate::service::{self, CommandRunner};
use crate::{
    DesktopError, LocalService, bootstrap_url, discover, service_ready, set_maintenance,
    wait_for_ready,
};

pub const TRANSACTION: &str = "transaction.json";
pub const BIN_NAME: &str = "blora";

#[derive(Debug, Clone)]
pub struct InstallPaths {
    pub install_root: PathBuf,
    pub bin_dir: PathBuf,
    pub home: PathBuf,
    pub user_home: PathBuf,
}

impl InstallPaths {
    /// Paths used by the packaged desktop application. Tests and the CLI can
    /// override these values and pass them in directly.
    pub fn defaults() -> Result<Self, LifecycleError> {
        let user_home = dirs::home_dir().ok_or(LifecycleError::CannotResolveHome)?;
        let home = std::env::var_os("BLORA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join(".blora"));
        let install_root = default_install_root(&user_home);
        let bin_dir = default_bin_dir(&user_home);
        Ok(Self {
            install_root,
            bin_dir,
            home,
            user_home,
        })
    }

    pub fn with_install_root(mut self, path: impl Into<PathBuf>) -> Self {
        self.install_root = path.into();
        self
    }

    pub fn with_bin_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.bin_dir = path.into();
        self
    }

    pub fn with_home(mut self, path: impl Into<PathBuf>) -> Self {
        self.home = path.into();
        self
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LifecycleOptions {
    pub wait_timeout: Duration,
    pub poll_interval: Duration,
}

impl Default for LifecycleOptions {
    fn default() -> Self {
        Self {
            wait_timeout: Duration::from_secs(30),
            poll_interval: Duration::from_millis(100),
        }
    }
}

#[derive(Debug)]
pub enum LifecycleError {
    CannotResolveHome,
    Install(InstallError),
    Release(ReleaseError),
    Desktop(DesktopError),
    Service(String),
    LockTimeout,
    InvalidTransaction,
    InvalidUninstallTarget,
    InvalidState(String),
    Io(std::io::Error),
}

impl From<InstallError> for LifecycleError {
    fn from(error: InstallError) -> Self {
        Self::Install(error)
    }
}

impl From<ReleaseError> for LifecycleError {
    fn from(error: ReleaseError) -> Self {
        Self::Release(error)
    }
}

impl From<DesktopError> for LifecycleError {
    fn from(error: DesktopError) -> Self {
        Self::Desktop(error)
    }
}

impl From<std::io::Error> for LifecycleError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for LifecycleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CannotResolveHome => formatter.write_str("无法确定当前用户主目录"),
            Self::Install(error) => write!(formatter, "安装状态错误：{error}"),
            Self::Release(error) => write!(formatter, "发布包校验失败：{error:?}"),
            Self::Desktop(error) => write!(formatter, "后台服务错误：{error}"),
            Self::Service(error) => write!(formatter, "后台服务命令失败：{error}"),
            Self::LockTimeout => formatter.write_str("后台服务未在超时时间内释放数据目录锁"),
            Self::InvalidTransaction => formatter.write_str("桌面端更新事务记录无效"),
            Self::InvalidUninstallTarget => formatter.write_str("拒绝删除不安全的数据目录"),
            Self::InvalidState(message) => write!(formatter, "桌面端安装状态无效：{message}"),
            Self::Io(error) => write!(formatter, "文件系统错误：{error}"),
        }
    }
}

impl std::error::Error for LifecycleError {}

/// The tiny daemon surface needed by the lifecycle. Keeping this behind a
/// trait lets the lifecycle tests exercise stop/start/lock/backup ordering
/// without binding a real daemon on every platform.
pub trait DaemonControl {
    fn discover(&self, home: &Path) -> Result<LocalService, DesktopError>;
    fn set_maintenance(&self, service: &LocalService, enabled: bool) -> Result<(), DesktopError>;
    fn begin_update(&self, service: &LocalService) -> Result<(), DesktopError>;
    fn bootstrap_url(&self, service: &LocalService) -> Result<url::Url, DesktopError>;

    fn wait_ready(
        &self,
        home: &Path,
        timeout: Duration,
        _poll_interval: Duration,
    ) -> Result<LocalService, DesktopError> {
        wait_for_ready(home, timeout, service_ready)
    }
}

pub struct SystemDaemonControl;

impl DaemonControl for SystemDaemonControl {
    fn discover(&self, home: &Path) -> Result<LocalService, DesktopError> {
        discover(home)
    }

    fn set_maintenance(&self, service: &LocalService, enabled: bool) -> Result<(), DesktopError> {
        set_maintenance(service, enabled)
    }

    fn begin_update(&self, service: &LocalService) -> Result<(), DesktopError> {
        crate::begin_update(service)
    }

    fn bootstrap_url(&self, service: &LocalService) -> Result<url::Url, DesktopError> {
        bootstrap_url(service)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TransactionOperation {
    Install,
    Update,
    Rollback,
    Uninstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TransactionPhase {
    Staged,
    MaintenanceEntered,
    ServiceStopped,
    SnapshotCreated,
    ActivationStarted,
    ServiceStarted,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Transaction {
    operation: TransactionOperation,
    phase: TransactionPhase,
    previous_version: Option<String>,
    current_version: Option<String>,
    target_version: Option<String>,
    recovery_snapshot: Option<String>,
    service_was_running: bool,
    previous_maintenance: bool,
    purge_data: bool,
}

struct Updater<'a> {
    paths: &'a InstallPaths,
    runner: &'a dyn CommandRunner,
    daemon: &'a dyn DaemonControl,
    options: LifecycleOptions,
}

pub fn install(
    source: &Path,
    paths: &InstallPaths,
    runner: &dyn CommandRunner,
    daemon: &dyn DaemonControl,
    options: LifecycleOptions,
) -> Result<String, LifecycleError> {
    Updater::new(paths, runner, daemon, options).install(source)
}

pub fn update(
    source: &Path,
    paths: &InstallPaths,
    runner: &dyn CommandRunner,
    daemon: &dyn DaemonControl,
    options: LifecycleOptions,
) -> Result<String, LifecycleError> {
    Updater::new(paths, runner, daemon, options).update(source)
}

pub fn rollback(
    paths: &InstallPaths,
    runner: &dyn CommandRunner,
    daemon: &dyn DaemonControl,
    options: LifecycleOptions,
) -> Result<String, LifecycleError> {
    Updater::new(paths, runner, daemon, options).rollback()
}

pub fn uninstall(
    paths: &InstallPaths,
    runner: &dyn CommandRunner,
    daemon: &dyn DaemonControl,
    purge_data: bool,
    options: LifecycleOptions,
) -> Result<(), LifecycleError> {
    Updater::new(paths, runner, daemon, options).uninstall(purge_data)
}

pub fn recover_interrupted(
    paths: &InstallPaths,
    runner: &dyn CommandRunner,
    daemon: &dyn DaemonControl,
    options: LifecycleOptions,
) -> Result<Option<String>, LifecycleError> {
    Updater::new(paths, runner, daemon, options).recover_interrupted()
}

impl<'a> Updater<'a> {
    fn new(
        paths: &'a InstallPaths,
        runner: &'a dyn CommandRunner,
        daemon: &'a dyn DaemonControl,
        options: LifecycleOptions,
    ) -> Self {
        Self {
            paths,
            runner,
            daemon,
            options,
        }
    }

    fn install(&self, source: &Path) -> Result<String, LifecycleError> {
        self.recover_interrupted()?;
        if fs::symlink_metadata(&self.paths.install_root).is_ok() {
            return Err(InstallError::AlreadyInstalled.into());
        }
        let manifest = read_manifest(source, &source.join(MANIFEST))?;
        let version = manifest.version.clone();
        // Reject a foreign launcher before creating the release directory. The
        // installer must never take ownership of an existing `blora` command.
        ensure_no_foreign_launcher(&self.paths.bin_dir)?;
        install::stage(&self.paths.install_root, &version, source)?;
        let transaction = Transaction {
            operation: TransactionOperation::Install,
            phase: TransactionPhase::Staged,
            previous_version: None,
            current_version: None,
            target_version: Some(version.clone()),
            recovery_snapshot: None,
            service_was_running: false,
            previous_maintenance: false,
            purge_data: false,
        };
        if let Err(error) = self.install_transaction(transaction, source) {
            if self.clean_failed_install(&version).is_err() {
                return Err(error);
            }
            return Err(error);
        }
        Ok(version)
    }

    fn install_transaction(
        &self,
        mut transaction: Transaction,
        _source: &Path,
    ) -> Result<(), LifecycleError> {
        self.write_transaction(&transaction)?;
        let version = transaction
            .target_version
            .clone()
            .ok_or(LifecycleError::InvalidTransaction)?;
        activate(&self.paths.install_root, &version)?;
        activate_launcher(&self.paths.install_root)?;
        install_launcher(
            &self.paths.install_root,
            &self.paths.bin_dir,
            BIN_NAME,
            is_windows(),
        )?;
        transaction.phase = TransactionPhase::ActivationStarted;
        self.write_transaction(&transaction)?;
        let executable = installed_blora(&self.paths.install_root, &version);
        service::install(
            &executable,
            &self.paths.home,
            &self.paths.user_home,
            self.runner,
        )
        .map_err(LifecycleError::Service)?;
        self.wait_for_service()?;
        transaction.phase = TransactionPhase::Completed;
        self.write_transaction(&transaction)?;
        self.clear_transaction()?;
        Ok(())
    }

    fn update(&self, source: &Path) -> Result<String, LifecycleError> {
        self.recover_interrupted()?;
        let state = install::activation(&self.paths.install_root)?;
        if state.updating {
            return Err(LifecycleError::InvalidState(
                "an activation is still marked as updating".into(),
            ));
        }
        let manifest = read_manifest(source, &source.join(MANIFEST))?;
        let version = manifest.version.clone();
        if version == state.current {
            return Err(InstallError::VersionConflict.into());
        }
        let previous = Some(state.current.clone());
        let target = version.clone();
        let before = self.daemon_snapshot()?;
        install::stage(&self.paths.install_root, &version, source)?;
        let transaction = Transaction {
            operation: TransactionOperation::Update,
            phase: TransactionPhase::Staged,
            previous_version: previous.clone(),
            current_version: previous,
            target_version: Some(target.clone()),
            recovery_snapshot: None,
            service_was_running: before.running,
            previous_maintenance: before.maintenance,
            purge_data: false,
        };
        if let Err(error) = self.switch_release(transaction, &version, true) {
            if self.transaction_path().exists() {
                if let Err(recovery) = self.recover_release_update(&version) {
                    return Err(LifecycleError::InvalidState(format!(
                        "{error}; update recovery failed: {recovery}"
                    )));
                }
            } else {
                let _ = remove_staged(&self.paths.install_root, &version);
            }
            return Err(error);
        }
        Ok(version)
    }

    fn rollback(&self) -> Result<String, LifecycleError> {
        self.recover_interrupted()?;
        let state = install::activation(&self.paths.install_root)?;
        let target = state.previous.ok_or(InstallError::NoActiveRelease)?;
        let before = self.daemon_snapshot()?;
        let transaction = Transaction {
            operation: TransactionOperation::Rollback,
            phase: TransactionPhase::Staged,
            previous_version: Some(state.current.clone()),
            current_version: Some(state.current.clone()),
            target_version: Some(target.clone()),
            recovery_snapshot: None,
            service_was_running: before.running,
            previous_maintenance: before.maintenance,
            purge_data: false,
        };
        self.switch_release(transaction, &target, false)?;
        Ok(target)
    }

    fn switch_release(
        &self,
        mut transaction: Transaction,
        target: &str,
        update_previous: bool,
    ) -> Result<(), LifecycleError> {
        self.write_transaction(&transaction)?;
        if transaction.service_was_running {
            let service = self.daemon.discover(&self.paths.home)?;
            if !transaction.previous_maintenance {
                self.daemon.begin_update(&service)?;
            }
            transaction.phase = TransactionPhase::MaintenanceEntered;
            self.write_transaction(&transaction)?;
        }
        if transaction.service_was_running {
            service::stop(self.runner).map_err(LifecycleError::Service)?;
            transaction.phase = TransactionPhase::ServiceStopped;
            self.write_transaction(&transaction)?;
        }
        self.wait_for_home_lock()?;
        let snapshot = self.create_snapshot()?;
        if snapshot.is_some() {
            transaction.recovery_snapshot = snapshot
                .as_ref()
                .and_then(|path| path.strip_prefix(&self.paths.install_root).ok())
                .map(|path| path.to_string_lossy().replace('\\', "/"));
            transaction.phase = TransactionPhase::SnapshotCreated;
            self.write_transaction(&transaction)?;
        }
        let activation = if update_previous {
            begin_activation_from(&self.paths.install_root, target)
        } else {
            let previous = transaction.previous_version.clone();
            install::activate(&self.paths.install_root, target).map(|mut activation| {
                activation.previous = previous;
                activation
            })
        }?;
        debug_assert_eq!(activation.current, target);
        activate_launcher(&self.paths.install_root)?;
        self.configure_service(target)?;
        transaction.phase = TransactionPhase::ActivationStarted;
        self.write_transaction(&transaction)?;
        if transaction.service_was_running {
            service::start(&self.paths.user_home, self.runner).map_err(LifecycleError::Service)?;
            self.wait_for_service()?;
            transaction.phase = TransactionPhase::ServiceStarted;
            self.write_transaction(&transaction)?;
            if let Ok(service) = self.daemon.discover(&self.paths.home) {
                let _ = self.daemon.set_maintenance(&service, false);
            }
        } else if let Ok(service) = self.daemon.discover(&self.paths.home) {
            let _ = self.daemon.set_maintenance(&service, false);
        }
        if update_previous {
            install::finish_activation(&self.paths.install_root)?;
        }
        transaction.phase = TransactionPhase::Completed;
        self.write_transaction(&transaction)?;
        self.remove_snapshot(&transaction);
        self.clear_transaction()?;
        Ok(())
    }

    fn uninstall(&self, purge_data: bool) -> Result<(), LifecycleError> {
        self.recover_interrupted()?;
        let before = self.daemon_snapshot()?;
        if before.running {
            let service = self.daemon.discover(&self.paths.home)?;
            if !before.maintenance {
                self.daemon.begin_update(&service)?;
            }
        }
        let transaction = Transaction {
            operation: TransactionOperation::Uninstall,
            phase: TransactionPhase::ServiceStopped,
            previous_version: install::activation(&self.paths.install_root)
                .ok()
                .map(|state| state.current),
            current_version: None,
            target_version: None,
            recovery_snapshot: None,
            service_was_running: before.running,
            previous_maintenance: before.maintenance,
            purge_data,
        };
        self.write_transaction(&transaction)?;
        service::uninstall(&self.paths.user_home, self.runner).map_err(LifecycleError::Service)?;
        self.wait_for_home_lock()?;
        remove_launcher(&self.paths.bin_dir, BIN_NAME, is_windows())?;
        remove_installed_tree(&self.paths.install_root, true)?;
        let _ = fs::remove_file(self.paths.install_root.join(TRANSACTION));
        let _ = fs::remove_dir(&self.paths.install_root);
        if purge_data {
            validate_purge_target(self.paths)?;
            if self.paths.home.exists() {
                fs::remove_dir_all(&self.paths.home)?;
            }
        }
        self.clear_transaction()?;
        Ok(())
    }

    fn recover_interrupted(&self) -> Result<Option<String>, LifecycleError> {
        if self.transaction_path().exists() {
            if let Ok(transaction) = self.read_transaction() {
                return self.rollback_transaction(transaction).map(Some);
            }
        }
        // Older installers only wrote `active.json.updating`, without the
        // transaction log. Preserve compatibility with those installations.
        match install::activation(&self.paths.install_root) {
            Ok(state) if state.updating => {
                let previous = state.previous.ok_or(InstallError::NoActiveRelease)?;
                let _ = service::stop(self.runner);
                self.wait_for_home_lock()?;
                activate(&self.paths.install_root, &previous)?;
                activate_launcher(&self.paths.install_root)?;
                let _ = self.configure_service(&previous);
                let _ = service::start(&self.paths.user_home, self.runner);
                let _ = self.wait_ready();
                Ok(Some(previous))
            }
            Ok(state) => {
                self.cleanup_staged(&state.current);
                Ok(None)
            }
            Err(InstallError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn rollback_transaction(&self, transaction: Transaction) -> Result<String, LifecycleError> {
        match transaction.operation {
            TransactionOperation::Install => {
                let version = transaction
                    .target_version
                    .as_deref()
                    .ok_or(LifecycleError::InvalidTransaction)?;
                let _ = service::uninstall(&self.paths.user_home, self.runner);
                self.wait_for_home_lock()?;
                let _ = remove_launcher(&self.paths.bin_dir, BIN_NAME, is_windows());
                self.clean_failed_install(version)?;
                self.clear_transaction()?;
                Ok(version.to_owned())
            }
            TransactionOperation::Update | TransactionOperation::Rollback => {
                let target = transaction
                    .target_version
                    .as_deref()
                    .ok_or(LifecycleError::InvalidTransaction)?;
                if transaction.phase < TransactionPhase::ServiceStopped {
                    if transaction.service_was_running
                        && let Ok(service) = self.daemon.discover(&self.paths.home)
                    {
                        let _ = self.daemon.set_maintenance(&service, false);
                    }
                    remove_staged(&self.paths.install_root, target)?;
                    self.clear_transaction()?;
                    return Ok(transaction
                        .previous_version
                        .clone()
                        .unwrap_or_else(|| target.to_owned()));
                }
                let _ = service::stop(self.runner);
                self.wait_for_home_lock()?;
                if let Some(previous) = transaction.previous_version.as_deref() {
                    activate(&self.paths.install_root, previous)?;
                    activate_launcher(&self.paths.install_root)?;
                    self.restore_snapshot(&transaction)?;
                    let _ = self.configure_service(previous);
                    if transaction.service_was_running {
                        let _ = service::start(&self.paths.user_home, self.runner);
                        let _ = self.wait_ready();
                        if let Ok(service) = self.daemon.discover(&self.paths.home) {
                            let _ = self.daemon.set_maintenance(&service, false);
                        }
                    }
                    remove_staged(&self.paths.install_root, target)?;
                    self.clear_transaction()?;
                    return Ok(previous.to_owned());
                }
                self.clear_transaction()?;
                Ok(target.to_owned())
            }
            TransactionOperation::Uninstall => {
                let _ = service::uninstall(&self.paths.user_home, self.runner);
                self.wait_for_home_lock()?;
                let _ = remove_launcher(&self.paths.bin_dir, BIN_NAME, is_windows());
                let _ = remove_installed_tree(&self.paths.install_root, true);
                if transaction.purge_data {
                    validate_purge_target(self.paths)?;
                    if self.paths.home.is_dir() {
                        let _ = fs::remove_dir_all(&self.paths.home);
                    }
                }
                self.clear_transaction()?;
                Ok(String::new())
            }
        }
    }

    fn recover_release_update(&self, target: &str) -> Result<(), LifecycleError> {
        if let Ok(transaction) = self.read_transaction() {
            self.rollback_transaction(transaction)?;
        } else {
            remove_staged(&self.paths.install_root, target)?;
        }
        Ok(())
    }

    fn clean_failed_install(&self, version: &str) -> Result<(), LifecycleError> {
        let _ = service::uninstall(&self.paths.user_home, self.runner);
        self.wait_for_home_lock()?;
        let _ = remove_launcher(&self.paths.bin_dir, BIN_NAME, is_windows());
        let _ = remove_staged(&self.paths.install_root, version);
        if let Ok(dir) = fs::read_dir(&self.paths.install_root.join("releases")) {
            for entry in dir.flatten() {
                if entry.file_name().to_string_lossy().starts_with('.') {
                    let path = entry.path();
                    if path.is_dir() {
                        let _ = fs::remove_dir_all(path);
                    } else {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
        let _ = fs::remove_file(self.paths.install_root.join(install::ACTIVE));
        let _ = fs::remove_file(self.paths.install_root.join("current"));
        if self.paths.install_root.is_dir() {
            let _ = fs::remove_dir_all(&self.paths.install_root);
        }
        Ok(())
    }

    fn configure_service(&self, version: &str) -> Result<(), LifecycleError> {
        let executable = installed_blora(&self.paths.install_root, version);
        service::update(
            &executable,
            &self.paths.home,
            &self.paths.user_home,
            self.runner,
        )
        .map(|_| ())
        .map_err(LifecycleError::Service)
    }

    fn daemon_snapshot(&self) -> Result<DaemonSnapshot, LifecycleError> {
        match self.daemon.discover(&self.paths.home) {
            Ok(service) => {
                let maintenance = self
                    .daemon_status(&service)
                    .map(|status| status["maintenance"].as_bool().unwrap_or(false))
                    .unwrap_or(false);
                Ok(DaemonSnapshot {
                    running: true,
                    maintenance,
                })
            }
            Err(DesktopError::NotRunning) => Ok(DaemonSnapshot {
                running: false,
                maintenance: false,
            }),
            Err(error) => Err(error.into()),
        }
    }

    fn daemon_status(&self, service: &LocalService) -> Result<serde_json::Value, DesktopError> {
        crate::daemon_status(service)
    }

    fn wait_for_service(&self) -> Result<(), LifecycleError> {
        self.wait_ready()
    }

    fn wait_ready(&self) -> Result<(), LifecycleError> {
        self.daemon.wait_ready(
            &self.paths.home,
            self.options.wait_timeout,
            self.options.poll_interval,
        )?;
        Ok(())
    }

    fn wait_for_home_lock(&self) -> Result<(), LifecycleError> {
        let deadline = Instant::now() + self.options.wait_timeout;
        let path = self.paths.home.join("daemon.lock");
        loop {
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                    return Err(LifecycleError::InvalidUninstallTarget);
                }
                Ok(_) => {
                    let file = OpenOptions::new()
                        .create(true)
                        .truncate(false)
                        .read(true)
                        .write(true)
                        .open(&path)?;
                    if FileExt::try_lock(&file).is_ok() {
                        let _ = FileExt::unlock(&file);
                        return Ok(());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error.into()),
            }
            if Instant::now() >= deadline {
                return Err(LifecycleError::LockTimeout);
            }
            std::thread::sleep(self.options.poll_interval);
        }
    }

    fn create_snapshot(&self) -> Result<Option<PathBuf>, LifecycleError> {
        let source = self.paths.home.join("state.sqlite");
        if !source.is_file() {
            return Ok(None);
        }
        let recovery = self.paths.install_root.join("recovery");
        fs::create_dir_all(&recovery)?;
        let snapshot = recovery.join("state.sqlite");
        if snapshot.exists() {
            fs::remove_file(&snapshot)?;
        }
        crate::state_backup::create(&self.paths.home, &snapshot)
            .map(Some)
            .map_err(|error| match error {
                crate::state_backup::BackupError::Io(error) => LifecycleError::Io(error),
                other => LifecycleError::InvalidState(other.to_string()),
            })
    }

    fn restore_snapshot(&self, transaction: &Transaction) -> Result<(), LifecycleError> {
        let Some(relative) = transaction.recovery_snapshot.as_deref() else {
            return Ok(());
        };
        if !safe_relative(relative) {
            return Err(LifecycleError::InvalidTransaction);
        }
        let snapshot = self.paths.install_root.join(relative);
        if snapshot.is_file() {
            crate::state_backup::restore(&self.paths.home, &snapshot).map_err(
                |error| match error {
                    crate::state_backup::BackupError::Io(error) => LifecycleError::Io(error),
                    other => LifecycleError::InvalidState(other.to_string()),
                },
            )?;
        }
        Ok(())
    }

    fn remove_snapshot(&self, transaction: &Transaction) {
        if let Some(relative) = transaction.recovery_snapshot.as_deref()
            && safe_relative(relative)
        {
            let snapshot = self.paths.install_root.join(relative);
            let _ = fs::remove_file(&snapshot);
            for suffix in ["-wal", "-shm"] {
                let _ = fs::remove_file(PathBuf::from(format!("{}{suffix}", snapshot.display())));
            }
            if let Some(parent) = snapshot.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }

    fn cleanup_staged(&self, current: &str) {
        let releases = self.paths.install_root.join("releases");
        let Ok(entries) = fs::read_dir(releases) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == current {
                continue;
            }
            if name.split('.').any(|part| part == "tmp") {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    fn transaction_path(&self) -> PathBuf {
        self.paths.install_root.join(TRANSACTION)
    }

    fn read_transaction(&self) -> Result<Transaction, LifecycleError> {
        let bytes = fs::read(self.transaction_path())?;
        serde_json::from_slice(&bytes).map_err(|_| LifecycleError::InvalidTransaction)
    }

    fn write_transaction(&self, transaction: &Transaction) -> Result<(), LifecycleError> {
        fs::create_dir_all(&self.paths.install_root)?;
        let mut bytes =
            serde_json::to_vec(transaction).map_err(|_| LifecycleError::InvalidTransaction)?;
        bytes.push(b'\n');
        write_atomic(&self.transaction_path(), &bytes)?;
        Ok(())
    }

    fn clear_transaction(&self) -> Result<(), LifecycleError> {
        match fs::remove_file(self.transaction_path()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        sync_directory(&self.paths.install_root);
        Ok(())
    }
}

struct DaemonSnapshot {
    running: bool,
    maintenance: bool,
}

fn begin_activation_from(root: &Path, target: &str) -> Result<Activation, InstallError> {
    let previous = install::current(root).ok();
    if !root.join("releases").join(target).is_dir() {
        return Err(InstallError::NoActiveRelease);
    }
    let activation = Activation {
        current: target.to_owned(),
        previous,
        updating: true,
    };
    write_activation_from(root, activation)
}

fn write_activation_from(root: &Path, activation: Activation) -> Result<Activation, InstallError> {
    let mut bytes = serde_json::to_vec(&activation).map_err(|_| InstallError::InvalidState)?;
    bytes.push(b'\n');
    write_atomic(&root.join(ACTIVE), &bytes).map_err(|error| InstallError::Io(error))?;
    Ok(activation)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "file has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".{}.{}.tmp", file_name(path), std::process::id()));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)?;
    sync_directory(parent);
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_owned())
}

fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn ensure_no_foreign_launcher(bin_dir: &Path) -> Result<(), InstallError> {
    let target = if is_windows() {
        bin_dir.join(format!("{BIN_NAME}.cmd"))
    } else {
        bin_dir.join(BIN_NAME)
    };
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(InstallError::UnknownLauncher);
    }
    let bytes = fs::read(&target)?;
    if bytes
        .windows(b"blora launcher v1".len())
        .any(|window| window == b"blora launcher v1")
    {
        Ok(())
    } else {
        Err(InstallError::UnknownLauncher)
    }
}

fn installed_blora(root: &Path, version: &str) -> PathBuf {
    root.join("releases")
        .join(version)
        .join("bin")
        .join(if is_windows() { "blora.exe" } else { "blora" })
}

fn is_windows() -> bool {
    cfg!(windows)
}

fn safe_relative(path: &str) -> bool {
    let path = Path::new(path);
    !path.is_absolute()
        && !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn validate_purge_target(paths: &InstallPaths) -> Result<(), LifecycleError> {
    let home = &paths.home;
    if !is_safe_deletable(home) {
        return Err(LifecycleError::InvalidUninstallTarget);
    }
    let forbidden = [&paths.user_home, &paths.install_root, &paths.bin_dir];
    for protected in forbidden {
        if paths_equal(home, protected)
            || is_ancestor(home, protected)
            || is_ancestor(protected, home) && paths_equal(home, protected)
        {
            return Err(LifecycleError::InvalidUninstallTarget);
        }
    }
    if is_ancestor(home, &paths.install_root) || is_ancestor(home, &paths.bin_dir) {
        return Err(LifecycleError::InvalidUninstallTarget);
    }
    Ok(())
}

fn is_safe_deletable(path: &Path) -> bool {
    if path.as_os_str().is_empty()
        || path == Path::new("/")
        || path.parent().is_none()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        || !path
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
    {
        return false;
    }
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return false;
        }
    }
    true
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    left == right
        || left
            .canonicalize()
            .ok()
            .is_some_and(|left| right.canonicalize().ok().is_some_and(|right| left == right))
}

fn is_ancestor(parent: &Path, child: &Path) -> bool {
    if child == parent {
        return true;
    }
    if child.starts_with(parent) {
        return true;
    }
    match (parent.canonicalize(), child.canonicalize()) {
        (Ok(parent), Ok(child)) => child.starts_with(parent),
        _ => false,
    }
}

fn default_install_root(user_home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        return user_home.join("Library/Application Support/Blora/Desktop");
    }
    #[cfg(target_os = "windows")]
    {
        return std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join("AppData/Local"))
            .join("Blora/Desktop");
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join(".local/share"))
            .join("blora-desktop");
    }
    #[allow(unreachable_code)]
    user_home.join(".local/share/blora-desktop")
}

fn default_bin_dir(user_home: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join("AppData/Local"));
        return local.join("Blora/bin");
    }
    user_home.join(".local/bin")
}

/// The lifecycle tests substitute their own daemon implementation and service
/// runner. They intentionally assert the same phases the real updater uses.
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct RecordingRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
        fail: RefCell<Option<String>>,
    }

    impl RecordingRunner {
        fn contains(&self, needle: &str) -> bool {
            self.calls.borrow().iter().any(|(program, args)| {
                program.contains(needle) || args.iter().any(|arg| arg.contains(needle))
            })
        }

        fn clear(&self) {
            self.calls.borrow_mut().clear();
        }
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
            self.calls.borrow_mut().push((
                program.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            ));
            if let Some(failure) = self.fail.borrow().as_deref()
                && (program == failure || args.iter().any(|arg| *arg == failure))
            {
                return Err(format!("injected failure for {failure}"));
            }
            Ok(())
        }
    }

    struct FakeDaemon {
        running: RefCell<bool>,
        maintenance: RefCell<bool>,
        fail_begin: RefCell<bool>,
        fail_after_begin: RefCell<bool>,
    }

    impl Default for FakeDaemon {
        fn default() -> Self {
            Self {
                running: RefCell::new(true),
                maintenance: RefCell::new(false),
                fail_begin: RefCell::new(false),
                fail_after_begin: RefCell::new(false),
            }
        }
    }

    impl DaemonControl for FakeDaemon {
        fn discover(&self, home: &Path) -> Result<LocalService, DesktopError> {
            if !*self.running.borrow() {
                return Err(DesktopError::NotRunning);
            }
            Ok(LocalService {
                home: home.to_path_buf(),
                pid: 42,
                endpoint: url::Url::parse("http://127.0.0.1:8787").unwrap(),
                instance_id: Some("test-instance".into()),
            })
        }

        fn set_maintenance(
            &self,
            _service: &LocalService,
            enabled: bool,
        ) -> Result<(), DesktopError> {
            *self.maintenance.borrow_mut() = enabled;
            Ok(())
        }

        fn begin_update(&self, _service: &LocalService) -> Result<(), DesktopError> {
            if *self.fail_begin.borrow() {
                return Err(DesktopError::Busy);
            }
            *self.maintenance.borrow_mut() = true;
            if *self.fail_after_begin.borrow() {
                return Err(DesktopError::Unavailable);
            }
            Ok(())
        }

        fn bootstrap_url(&self, service: &LocalService) -> Result<url::Url, DesktopError> {
            Ok(service.endpoint.clone())
        }

        fn wait_ready(
            &self,
            home: &Path,
            _timeout: Duration,
            _poll_interval: Duration,
        ) -> Result<LocalService, DesktopError> {
            self.discover(home)
        }
    }

    fn binary(name: &str) -> String {
        if cfg!(windows) {
            format!("bin/{name}.exe")
        } else {
            format!("bin/{name}")
        }
    }

    fn write_release(source: &Path, version: &str) {
        let daemon = binary("blora");
        let desktop = binary("blora-desktop");
        fs::create_dir_all(source.join("bin")).unwrap();
        fs::write(source.join(&daemon), b"blora").unwrap();
        fs::write(source.join(&desktop), b"desktop").unwrap();
        let manifest = serde_json::json!({
            "version": version,
            "target_os": std::env::consts::OS,
            "target_arch": std::env::consts::ARCH,
            "files": [
                {"path": daemon, "sha256": crate::release::digest_for_test(b"blora")},
                {"path": desktop, "sha256": crate::release::digest_for_test(b"desktop")}
            ]
        });
        fs::write(
            source.join(MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn fixture(
        version: &str,
    ) -> (
        tempfile::TempDir,
        InstallPaths,
        PathBuf,
        RecordingRunner,
        FakeDaemon,
    ) {
        let root = tempfile::tempdir().unwrap();
        let paths = InstallPaths {
            install_root: root.path().join("install"),
            bin_dir: root.path().join("bin"),
            home: root.path().join("home"),
            user_home: root.path().join("user"),
        };
        fs::create_dir_all(&paths.home).unwrap();
        fs::write(paths.home.join("state.sqlite"), b"old-state").unwrap();
        let source = root.path().join(format!("source-{version}"));
        write_release(&source, version);
        (
            root,
            paths,
            source,
            RecordingRunner::default(),
            FakeDaemon::default(),
        )
    }

    fn options() -> LifecycleOptions {
        LifecycleOptions {
            wait_timeout: Duration::from_millis(100),
            poll_interval: Duration::from_millis(5),
        }
    }

    fn service_path(paths: &InstallPaths) -> PathBuf {
        #[cfg(target_os = "linux")]
        return service::systemd_path(&paths.user_home);
        #[cfg(target_os = "macos")]
        return service::launch_agent_path(&paths.user_home);
        #[cfg(target_os = "windows")]
        return service::windows_task_path(&paths.user_home);
        #[allow(unreachable_code)]
        unreachable!("unsupported test platform")
    }

    fn expected_service_definition(paths: &InstallPaths, version: &str) -> String {
        let executable = installed_blora(&paths.install_root, version);
        #[cfg(target_os = "linux")]
        return service::systemd_user_unit(&executable, &paths.home);
        #[cfg(target_os = "macos")]
        return service::launch_agent(&executable, &paths.home);
        #[cfg(target_os = "windows")]
        return service::windows_login_task(&executable, &paths.home);
        #[allow(unreachable_code)]
        unreachable!("unsupported test platform")
    }

    fn install_failure() -> &'static str {
        #[cfg(target_os = "linux")]
        return "enable";
        #[cfg(target_os = "macos")]
        return "bootstrap";
        #[cfg(target_os = "windows")]
        return "/Create";
        #[allow(unreachable_code)]
        unreachable!("unsupported test platform")
    }

    fn start_failure() -> &'static str {
        #[cfg(target_os = "linux")]
        return "start";
        #[cfg(target_os = "macos")]
        return "kickstart";
        #[cfg(target_os = "windows")]
        return "/Run";
        #[allow(unreachable_code)]
        unreachable!("unsupported test platform")
    }

    fn start_command() -> &'static str {
        #[cfg(target_os = "linux")]
        return "start";
        #[cfg(target_os = "macos")]
        return "kickstart";
        #[cfg(target_os = "windows")]
        return "/Run";
        #[allow(unreachable_code)]
        unreachable!("unsupported test platform")
    }

    #[test]
    fn install_stages_launchers_registers_service_and_commits() {
        let (_root, paths, source, runner, daemon) = fixture("v1");
        let version = install(&source, &paths, &runner, &daemon, options()).unwrap();
        assert_eq!(version, "v1");
        assert_eq!(install::current(&paths.install_root).unwrap(), "v1");
        assert!(paths.install_root.join("current").exists());
        assert!(
            paths
                .bin_dir
                .join(if is_windows() { "blora.cmd" } else { "blora" })
                .is_file()
        );
        assert!(runner.contains(install_failure()));
        assert_eq!(
            fs::read_to_string(service_path(&paths)).unwrap(),
            expected_service_definition(&paths, "v1")
        );
        assert!(!paths.install_root.join(TRANSACTION).exists());
    }

    #[test]
    fn failed_install_removes_service_launcher_and_release_but_keeps_data() {
        let (_root, paths, source, runner, daemon) = fixture("v1");
        runner.fail.borrow_mut().replace(install_failure().into());
        assert!(install(&source, &paths, &runner, &daemon, options()).is_err());
        assert!(!paths.install_root.exists());
        assert!(
            !paths
                .bin_dir
                .join(if is_windows() { "blora.cmd" } else { "blora" })
                .exists()
        );
        assert!(paths.home.join("state.sqlite").is_file());
    }

    #[test]
    fn update_restores_previous_release_and_database_after_failure() {
        let (_root, paths, source1, runner, daemon) = fixture("v1");
        install(&source1, &paths, &runner, &daemon, options()).unwrap();
        let source2 = source1.parent().unwrap().join("source-v2");
        write_release(&source2, "v2");
        runner.fail.borrow_mut().replace(start_failure().into());
        assert!(update(&source2, &paths, &runner, &daemon, options()).is_err());
        assert_eq!(install::current(&paths.install_root).unwrap(), "v1");
        assert_eq!(
            fs::read_to_string(service_path(&paths)).unwrap(),
            expected_service_definition(&paths, "v1")
        );
        assert_eq!(
            fs::read(paths.home.join("state.sqlite")).unwrap(),
            b"old-state"
        );
        assert!(!paths.install_root.join("releases/v2").exists());
        assert!(!paths.install_root.join(TRANSACTION).exists());
    }

    #[test]
    fn update_success_switches_version_and_removes_transaction() {
        let (_root, paths, source1, runner, daemon) = fixture("v1");
        install(&source1, &paths, &runner, &daemon, options()).unwrap();
        let source2 = source1.parent().unwrap().join("source-v2");
        write_release(&source2, "v2");
        update(&source2, &paths, &runner, &daemon, options()).unwrap();
        assert_eq!(install::current(&paths.install_root).unwrap(), "v2");
        assert_eq!(
            fs::read_to_string(service_path(&paths)).unwrap(),
            expected_service_definition(&paths, "v2")
        );
        assert!(!paths.install_root.join(TRANSACTION).exists());
    }

    #[test]
    fn update_with_stopped_service_only_rewrites_service_definition() {
        let (_root, paths, source1, runner, daemon) = fixture("v1");
        install(&source1, &paths, &runner, &daemon, options()).unwrap();
        *daemon.running.borrow_mut() = false;
        let source2 = source1.parent().unwrap().join("source-v2");
        write_release(&source2, "v2");
        runner.clear();
        update(&source2, &paths, &runner, &daemon, options()).unwrap();
        assert_eq!(
            fs::read_to_string(service_path(&paths)).unwrap(),
            expected_service_definition(&paths, "v2")
        );
        assert!(!runner.contains(start_command()));
    }

    #[test]
    fn interrupted_update_recovers_once_and_is_idempotent() {
        let (_root, paths, source1, runner, daemon) = fixture("v1");
        install(&source1, &paths, &runner, &daemon, options()).unwrap();
        let source2 = source1.parent().unwrap().join("source-v2");
        write_release(&source2, "v2");
        install::stage(&paths.install_root, "v2", &source2).unwrap();
        install::begin_activation(&paths.install_root, "v2").unwrap();
        activate_launcher(&paths.install_root).unwrap();
        let transaction = Transaction {
            operation: TransactionOperation::Update,
            phase: TransactionPhase::ActivationStarted,
            previous_version: Some("v1".into()),
            current_version: Some("v1".into()),
            target_version: Some("v2".into()),
            recovery_snapshot: None,
            service_was_running: true,
            previous_maintenance: false,
            purge_data: false,
        };
        fs::write(
            paths.install_root.join(TRANSACTION),
            serde_json::to_vec(&transaction).unwrap(),
        )
        .unwrap();
        assert_eq!(
            recover_interrupted(&paths, &runner, &daemon, options())
                .unwrap()
                .as_deref(),
            Some("v1")
        );
        assert_eq!(install::current(&paths.install_root).unwrap(), "v1");
        assert_eq!(
            recover_interrupted(&paths, &runner, &daemon, options()).unwrap(),
            None
        );
    }

    #[test]
    fn rollback_switches_to_previous_release() {
        let (_root, paths, source1, runner, daemon) = fixture("v1");
        install(&source1, &paths, &runner, &daemon, options()).unwrap();
        let source2 = source1.parent().unwrap().join("source-v2");
        write_release(&source2, "v2");
        update(&source2, &paths, &runner, &daemon, options()).unwrap();
        let version = rollback(&paths, &runner, &daemon, options()).unwrap();
        assert_eq!(version, "v1");
        assert_eq!(install::current(&paths.install_root).unwrap(), "v1");
        assert_eq!(
            fs::read_to_string(service_path(&paths)).unwrap(),
            expected_service_definition(&paths, "v1")
        );
    }

    #[test]
    fn owned_launcher_is_accepted_and_tampered_launcher_is_rejected() {
        let (_root, paths, source, _runner, _daemon) = fixture("v1");
        install::stage(&paths.install_root, "v1", &source).unwrap();
        install::activate(&paths.install_root, "v1").unwrap();
        install::activate_launcher(&paths.install_root).unwrap();
        install_launcher(&paths.install_root, &paths.bin_dir, BIN_NAME, is_windows()).unwrap();
        assert!(ensure_no_foreign_launcher(&paths.bin_dir).is_ok());
        let launcher = paths
            .bin_dir
            .join(if is_windows() { "blora.cmd" } else { "blora" });
        fs::write(&launcher, b"#!/bin/sh\necho foreign\n").unwrap();
        assert!(matches!(
            ensure_no_foreign_launcher(&paths.bin_dir),
            Err(InstallError::UnknownLauncher)
        ));
    }

    #[test]
    fn uninstall_keeps_home_data_by_default_and_rejects_unsafe_purge() {
        let (_root, paths, source1, runner, daemon) = fixture("v1");
        install(&source1, &paths, &runner, &daemon, options()).unwrap();
        uninstall(&paths, &runner, &daemon, false, options()).unwrap();
        assert!(paths.home.join("state.sqlite").is_file());
        assert!(!paths.install_root.exists());

        let unsafe_paths = InstallPaths {
            home: PathBuf::from("/"),
            ..paths
        };
        assert!(matches!(
            validate_purge_target(&unsafe_paths),
            Err(LifecycleError::InvalidUninstallTarget)
        ));
    }

    #[test]
    fn foreign_launcher_is_not_overwritten() {
        let (_root, paths, source, runner, daemon) = fixture("v1");
        fs::create_dir_all(&paths.bin_dir).unwrap();
        fs::write(
            paths
                .bin_dir
                .join(if is_windows() { "blora.cmd" } else { "blora" }),
            b"#!/bin/sh\necho foreign\n",
        )
        .unwrap();
        assert!(install(&source, &paths, &runner, &daemon, options()).is_err());
        assert_eq!(
            fs::read(
                paths
                    .bin_dir
                    .join(if is_windows() { "blora.cmd" } else { "blora" })
            )
            .unwrap(),
            b"#!/bin/sh\necho foreign\n"
        );
    }

    #[test]
    fn home_lock_wait_times_out_while_another_owner_holds_lock() {
        let (_root, paths, _source, runner, daemon) = fixture("v1");
        fs::create_dir_all(&paths.home).unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(paths.home.join("daemon.lock"))
            .unwrap();
        FileExt::lock(&lock).unwrap();
        let updater = Updater::new(&paths, &runner, &daemon, options());
        assert!(matches!(
            updater.wait_for_home_lock(),
            Err(LifecycleError::LockTimeout)
        ));
        drop(lock);
    }
}
