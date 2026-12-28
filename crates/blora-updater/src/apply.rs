// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use blora_types::update::{UpdateMode, UpdatePhase};
use serde::{Deserialize, Serialize};

use crate::install_method::InstallMethod;
use crate::state::{atomic_write_json, replace_file};
use crate::{Result, UpdateError, Updater, UpdaterOptions, bin_name, now_secs, truncate};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperAction {
    Apply,
    Rollback,
}

#[derive(Debug, Clone)]
pub struct HelperArgs {
    pub home: PathBuf,
    pub target_version: String,
    pub action: HelperAction,
    pub force: bool,
    pub restart_daemon: bool,
    pub exe_path: PathBuf,
    pub lifecycle_root: Option<PathBuf>,
    pub pointer_switch: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct BackupRecord {
    version: String,
    target_path: String,
    backup_path: String,
    #[serde(default)]
    pointer_previous: Option<String>,
    #[serde(default)]
    lifecycle: bool,
}

fn backup_dir(home: &Path) -> PathBuf {
    home.join("updates").join("backups")
}

fn read_last_backup(home: &Path) -> Option<BackupRecord> {
    fs::read(backup_dir(home).join("last.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// Spawn a detached `blora update __helper` process so the daemon can be stopped safely.
pub fn spawn_helper(updater: &Updater, args: &HelperArgs) -> Result<u32> {
    let home = &args.home;
    let log_dir = home.join("updates");
    fs::create_dir_all(&log_dir)?;
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("helper.log"))?;
    let log_err = log_file.try_clone()?;

    let _ = updater;
    let helper_exe = std::env::current_exe().unwrap_or_else(|_| args.exe_path.clone());

    let mut command = Command::new(&helper_exe);
    command
        .arg("--home")
        .arg(home)
        .arg("update")
        .arg("__helper")
        .arg("--action")
        .arg(match args.action {
            HelperAction::Apply => "apply",
            HelperAction::Rollback => "rollback",
        })
        .arg("--target")
        .arg(&args.target_version)
        .arg("--exe-path")
        .arg(&args.exe_path)
        .arg(if args.restart_daemon {
            "--restart-daemon"
        } else {
            "--no-restart-daemon"
        })
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    if args.force {
        command.arg("--force");
    }
    if let Some(root) = &args.lifecycle_root {
        command.arg("--lifecycle-root").arg(root);
    }
    if args.pointer_switch {
        command.arg("--pointer-switch");
    }

    // Strip staged-mode pointer env if any, helper runs the staged binary explicitly.
    command.env("BLORA_UPDATE_HELPER", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
    let child = command
        .spawn()
        .map_err(|e| UpdateError::ApplyFailed(format!("无法启动更新 helper：{e}")))?;
    Ok(child.id())
}

/// Synchronously run the detached helper action (invoked by `blora update __helper`).
pub fn run_helper(options: UpdaterOptions, args: &HelperArgs) -> Result<String> {
    let updater = Updater::new(options);
    let lock = updater.state().lock_blocking(Duration::from_secs(60))?;

    let mut runtime = updater.load_runtime();
    runtime.phase = Some(UpdatePhase::Applying);
    runtime.progress_percent = Some(85);
    runtime.last_error = None;
    let _ = updater.state().save_runtime(&runtime);

    let result = match args.action {
        HelperAction::Apply => perform_apply(&updater, args),
        HelperAction::Rollback => perform_rollback(&updater, args),
    };

    drop(lock);
    match result {
        Ok(version) => {
            let mut runtime = updater.load_runtime();
            runtime.phase = Some(UpdatePhase::Applied);
            runtime.current_version = version.clone();
            runtime.last_applied_at = Some(now_secs());
            runtime.progress_percent = Some(100);
            runtime.last_error = None;
            runtime.failure_attempts = 0;
            if updater.options.current_version != version {
                runtime.current_version = version.clone();
            }
            let _ = updater.state().save_runtime(&runtime);
            Ok(version)
        }
        Err(error) => {
            let mut runtime = updater.load_runtime();
            runtime.phase = Some(UpdatePhase::Failed);
            runtime.last_error = Some(error.to_string());
            runtime.progress_percent = None;
            runtime.failure_version = Some(args.target_version.clone());
            runtime.failure_attempts = runtime.failure_attempts.saturating_add(1);
            let _ = updater.state().save_runtime(&runtime);
            Err(error)
        }
    }
}

fn perform_apply(updater: &Updater, args: &HelperArgs) -> Result<String> {
    let method = if let Some(root) = &args.lifecycle_root {
        InstallMethod::DesktopLifecycle {
            install_root: root.clone(),
        }
    } else {
        detect_method_for_exe(&args.exe_path, args.pointer_switch)
    };

    let staged_dir = updater.release_dir(&args.target_version);
    if !staged_dir.is_dir() {
        return Err(UpdateError::ApplyFailed(format!(
            "暂存目录不存在：{}",
            staged_dir.display()
        )));
    }

    if let InstallMethod::DesktopLifecycle { install_root } = &method {
        return apply_desktop_lifecycle(updater, install_root, &staged_dir);
    }

    let daemon_was_running = discover_endpoint(&args.home).is_some();
    let should_restart = args.restart_daemon;

    // 1. Enter maintenance on the running daemon so no new work starts while stopping.
    if daemon_was_running {
        if let Err(error) = set_maintenance(&args.home, true, true) {
            if error.contains("409") || error.contains("active") {
                return Err(UpdateError::ApplyFailed(format!(
                    "daemon 当前有活动任务，未执行切换：{error}"
                )));
            }
            return Err(UpdateError::ApplyFailed(format!(
                "无法进入维护模式：{error}"
            )));
        }
    }

    // 2. Stop running daemon gracefully and wait for home lock release.
    if daemon_was_running {
        stop_daemon_and_wait(&args.home, args.force)?;
    }

    // 3. Switch binary or pointer.
    let previous_version = updater.load_runtime().current_version;
    let previous_pointer = updater.state().read_active_pointer();
    let mut backup = BackupRecord {
        version: previous_version.clone(),
        target_path: String::new(),
        backup_path: String::new(),
        pointer_previous: previous_pointer.as_ref().map(|p| p.current.clone()),
        lifecycle: false,
    };

    let new_bin_for_spawn = if args.pointer_switch {
        updater
            .state()
            .write_active_pointer(&args.target_version, Some(previous_version.clone()))?;
        staged_dir.join("bin").join(bin_name())
    } else {
        let target_exe = canonical_target(&args.exe_path);
        let backup_subdir =
            backup_dir(&args.home).join(format!("{}-{}", previous_version, now_secs()));
        fs::create_dir_all(&backup_subdir)?;
        let backup_file = backup_subdir.join(bin_name());
        fs::copy(&target_exe, &backup_file)?;
        backup.target_path = target_exe.to_string_lossy().into_owned();
        backup.backup_path = backup_file.to_string_lossy().into_owned();
        atomic_write_json(&backup_dir(&args.home).join("last.json"), &backup, true)?;

        let staged_bin = staged_dir.join("bin").join(bin_name());
        atomic_replace_binary(&staged_bin, &target_exe)?;
        target_exe
    };

    // 4. Restart daemon from the new binary and verify /health version.
    if should_restart {
        match restart_and_verify(&args.home, &new_bin_for_spawn, &args.target_version) {
            Ok(()) => {
                if let Err(err) = set_maintenance(&args.home, false, false) {
                    eprintln!("warning: 已更新成功，但解除维护模式失败：{err}");
                }
                // Clear any leftover maintenance file on disk after successful start.
                let _ = fs::remove_file(args.home.join("maintenance.json"));
                return Ok(args.target_version.clone());
            }
            Err(health_err) => {
                let rollback_result = rollback_switched_binary(
                    &args.home,
                    &args.exe_path,
                    args.pointer_switch,
                    &previous_pointer.map(|p| p.current),
                    &previous_version,
                    &backup,
                    &previous_version,
                );
                let _ = restart_old_binary(&args.home, &previous_version, should_restart);
                return Err(UpdateError::ApplyFailed(format!(
                    "新版本健康检查失败（{health_err}）；回滚结果：{}",
                    rollback_result
                )));
            }
        }
    }

    Ok(args.target_version.clone())
}

fn rollback_switched_binary(
    home: &Path,
    exe_path: &Path,
    pointer_switch: bool,
    prev_pointer_current: &Option<String>,
    previous_version: &str,
    backup: &BackupRecord,
    _expected: &str,
) -> String {
    if pointer_switch {
        if let Some(prev) = prev_pointer_current {
            return match StateStoreExt::write_pointer(home, prev) {
                Ok(()) => format!("指针已恢复至 {prev}"),
                Err(e) => format!("恢复指针失败：{e}"),
            };
        }
        return "无历史指针可恢复".into();
    }
    let target = canonical_target(exe_path);
    if backup.backup_path.is_empty() {
        return "缺少二进制备份".into();
    }
    match atomic_replace_binary(Path::new(&backup.backup_path), &target) {
        Ok(()) => format!("二进制已恢复至 {previous_version}（{}）", target.display()),
        Err(e) => format!("恢复二进制失败：{e}"),
    }
}

struct StateStoreExt;
impl StateStoreExt {
    fn write_pointer(home: &Path, version: &str) -> Result<()> {
        let store = crate::state::StateStore::new(home.to_path_buf());
        let prev = store.read_active_pointer().and_then(|p| p.previous);
        store.write_active_pointer(version, prev)
    }
}

fn restart_old_binary(home: &Path, old_version: &str, should_restart: bool) -> Result<()> {
    let _ = fs::remove_file(home.join("maintenance.json"));
    if !should_restart {
        return Ok(());
    }
    // Locate staged old version or best available binary.
    let candidates = [home
        .join("updates")
        .join("releases")
        .join(old_version)
        .join("bin")
        .join(bin_name())];
    for candidate in candidates {
        if candidate.is_file() {
            return start_daemon_binary(home, &candidate).and_then(|_| {
                wait_for_health(home, None, Duration::from_secs(30))
                    .map(|_| ())
                    .map_err(UpdateError::ApplyFailed)
            });
        }
    }
    // Try binary at PATH or stored in backup.
    if let Some(backup) = read_last_backup(home) {
        if !backup.backup_path.is_empty() && Path::new(&backup.backup_path).is_file() {
            return start_daemon_binary(home, Path::new(&backup.backup_path)).and_then(|_| {
                wait_for_health(home, None, Duration::from_secs(30))
                    .map(|_| ())
                    .map_err(UpdateError::ApplyFailed)
            });
        }
    }
    Err(UpdateError::ApplyFailed(
        "找不到可恢复的旧版本二进制".into(),
    ))
}

fn apply_desktop_lifecycle(
    updater: &Updater,
    install_root: &Path,
    staged_dir: &Path,
) -> Result<String> {
    let _ = updater;
    let mut paths = blora_desktop::lifecycle::InstallPaths::defaults()
        .map_err(|e| UpdateError::ApplyFailed(format!("解析桌面安装路径失败：{e:?}")))?
        .with_install_root(install_root.to_path_buf());
    if let Some(home) = std::env::var_os("BLORA_HOME") {
        paths = paths.with_home(PathBuf::from(home));
    }
    let runner = blora_desktop::service::SystemCommandRunner;
    let daemon = blora_desktop::lifecycle::SystemDaemonControl;
    let _ = blora_desktop::lifecycle::recover_interrupted(
        &paths,
        &runner,
        &daemon,
        blora_desktop::lifecycle::LifecycleOptions::default(),
    );
    let version = blora_desktop::lifecycle::update(
        staged_dir,
        &paths,
        &runner,
        &daemon,
        blora_desktop::lifecycle::LifecycleOptions {
            wait_timeout: Duration::from_secs(45),
            poll_interval: Duration::from_millis(200),
        },
    )
    .map_err(|e| UpdateError::ApplyFailed(format!("桌面生命周期切换失败：{e:?}")))?;
    // Ensure maintenance marker is cleared on home as well.
    let _ = fs::remove_file(&paths.home.join("maintenance.json"));
    Ok(version)
}

fn perform_rollback(updater: &Updater, args: &HelperArgs) -> Result<String> {
    if let Some(root) = &args.lifecycle_root {
        let mut paths = blora_desktop::lifecycle::InstallPaths::defaults()
            .map_err(|e| UpdateError::ApplyFailed(format!("解析桌面路径失败：{e:?}")))?
            .with_install_root(root.clone())
            .with_home(args.home.clone());
        let runner = blora_desktop::service::SystemCommandRunner;
        let daemon = blora_desktop::lifecycle::SystemDaemonControl;
        let version = blora_desktop::lifecycle::rollback(
            &paths,
            &runner,
            &daemon,
            blora_desktop::lifecycle::LifecycleOptions {
                wait_timeout: Duration::from_secs(45),
                poll_interval: Duration::from_millis(200),
            },
        )
        .map_err(|e| UpdateError::ApplyFailed(format!("桌面回滚失败：{e:?}")))?;
        paths.home = args.home.clone();
        let _ = fs::remove_file(args.home.join("maintenance.json"));
        return Ok(version);
    }

    let daemon_running = discover_endpoint(&args.home).is_some();
    if daemon_running {
        set_maintenance(&args.home, true, false).map_err(UpdateError::ApplyFailed)?;
        stop_daemon_and_wait(&args.home, true)?;
    }

    if args.pointer_switch {
        let pointer = updater
            .state()
            .read_active_pointer()
            .ok_or_else(|| UpdateError::ApplyFailed("当前无版本指针记录".into()))?;
        let previous = pointer
            .previous
            .clone()
            .ok_or_else(|| UpdateError::ApplyFailed("当前无上一版本可回滚".into()))?;
        let prev_bin = updater.staged_binary(&previous);
        if !prev_bin.is_file() {
            return Err(UpdateError::ApplyFailed(format!(
                "上一版本暂存二进制不存在：{}",
                prev_bin.display()
            )));
        }
        updater
            .state()
            .write_active_pointer(&previous, Some(pointer.current.clone()))?;
        let mut runtime = updater.load_runtime();
        runtime.previous_version = Some(pointer.current);
        runtime.staged_version = None;
        let _ = updater.state().save_runtime(&runtime);

        if daemon_running || args.restart_daemon {
            restart_and_verify(&args.home, &prev_bin, &previous)
                .map_err(|e| UpdateError::ApplyFailed(format!("回滚后重启失败：{e}")))?;
        }
        return Ok(previous);
    }

    let backup = read_last_backup(&args.home)
        .ok_or_else(|| UpdateError::ApplyFailed("没有找到可回滚的二进制备份".into()))?;
    let target = if backup.target_path.is_empty() {
        canonical_target(&args.exe_path)
    } else {
        PathBuf::from(&backup.target_path)
    };
    atomic_replace_binary(Path::new(&backup.backup_path), &target)?;
    if daemon_running || args.restart_daemon {
        restart_and_verify(&args.home, &target, &backup.version)
            .map_err(|e| UpdateError::ApplyFailed(format!("回滚后重启失败：{e}")))?;
    }
    let mut runtime = updater.load_runtime();
    runtime.staged_version = None;
    runtime.previous_version = Some(args.target_version.clone());
    let _ = updater.state().save_runtime(&runtime);
    Ok(backup.version)
}

/// Local, zero-network activation before daemon start (or TUI daemon startup).
/// Returns `Some(new_binary_path)` when a switch occurred and the caller should re-exec/spawn into it.
pub fn apply_on_startup(home: &Path) -> Result<Option<PathBuf>> {
    let options = UpdaterOptions::from_env(home.to_path_buf());
    if options.disable_auto_update {
        return Ok(None);
    }
    let updater = Updater::new(options.clone());
    let config = updater.load_config();
    if config.mode != UpdateMode::Staged || !updater.install_method().supports_apply() {
        return Ok(None);
    }
    let Some(staged) = updater.load_runtime().staged_version else {
        return Ok(None);
    };
    if staged == options.current_version {
        return Ok(None);
    }
    if updater.load_runtime().failure_version.as_deref() == Some(staged.as_str())
        && updater.load_runtime().failure_attempts >= crate::MAX_FAILURE_ATTEMPTS
    {
        return Ok(None);
    }

    // Only switch when daemon is not currently running.
    if home_lock_held(home) {
        return Ok(None);
    }

    let method = updater.install_method();
    if method.is_desktop_lifecycle() {
        // Desktop lifecycle activation is done via `blora desktop update` / helper, not raw startup.
        return Ok(None);
    }

    let staged_bin = staged_dir_bin(&updater, &staged);
    if !staged_bin.is_file() {
        return Ok(None);
    }

    let _guard = updater.state().try_lock()?;
    if method.uses_pointer_switch() {
        let prev = updater
            .state()
            .read_active_pointer()
            .map(|p| p.current)
            .unwrap_or_else(|| options.current_version.clone());
        updater
            .state()
            .write_active_pointer(&staged, Some(prev.clone()))?;
        let mut runtime = updater.load_runtime();
        runtime.staged_version = None;
        runtime.previous_version = Some(prev);
        runtime.phase = Some(UpdatePhase::Applied);
        let _ = updater.state().save_runtime(&runtime);
        return Ok(Some(staged_bin));
    }

    let target_exe = canonical_target(&options.exe_path);
    // Replace on disk; caller can re-exec target_exe if current_exe() != target_exe.
    let backup_subdir = backup_dir(home).join(format!(
        "startup-{old}-{ts}",
        old = options.current_version,
        ts = now_secs()
    ));
    fs::create_dir_all(&backup_subdir)?;
    let backup_file = backup_subdir.join(bin_name());
    fs::copy(&target_exe, &backup_file)?;
    let backup = BackupRecord {
        version: options.current_version.clone(),
        target_path: target_exe.to_string_lossy().into_owned(),
        backup_path: backup_file.to_string_lossy().into_owned(),
        pointer_previous: None,
        lifecycle: false,
    };
    atomic_write_json(
        &backup_dir(&updater.options.home).join("last.json"),
        &backup,
        true,
    )?;
    atomic_replace_binary(&staged_bin, &target_exe)?;
    let mut runtime = updater.load_runtime();
    runtime.staged_version = None;
    runtime.phase = Some(UpdatePhase::Applied);
    let _ = updater.state().save_runtime(&runtime);

    if target_exe != options.exe_path {
        return Ok(Some(target_exe));
    }
    Ok(None)
}

fn staged_dir_bin(updater: &Updater, version: &str) -> PathBuf {
    updater.staged_binary(version)
}

fn detect_method_for_exe(exe_path: &Path, pointer_switch: bool) -> InstallMethod {
    if pointer_switch {
        InstallMethod::Npm {
            package_dir: None,
            legacy_wrapper: false,
            exe_path: exe_path.to_path_buf(),
        }
    } else {
        InstallMethod::Standalone {
            exe_path: exe_path.to_path_buf(),
        }
    }
}

fn canonical_target(exe_path: &Path) -> PathBuf {
    exe_path
        .canonicalize()
        .unwrap_or_else(|_| exe_path.to_path_buf())
}

fn atomic_replace_binary(staged_bin: &Path, target: &Path) -> Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| UpdateError::ApplyFailed("目标二进制路径无父目录".into()))?;
    let tmp = parent.join(format!(
        ".{}.{}.new",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("blora"),
        std::process::id()
    ));
    fs::copy(staged_bin, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    }
    match replace_file(&tmp, target) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(UpdateError::ApplyFailed(format!(
                "替换二进制 {} 失败：{e}",
                target.display()
            )))
        }
    }
}

fn home_lock_held(home: &Path) -> bool {
    let lock_path = home.join("daemon.lock");
    let Ok(file) = OpenOptions::new().read(true).write(true).open(lock_path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

#[derive(Debug, serde::Deserialize)]
struct DiscoveryFile {
    pid: u32,
    endpoint: String,
}

pub fn discover_endpoint(home: &Path) -> Option<(u32, String)> {
    let bytes = fs::read(home.join("daemon.json")).ok()?;
    let record: DiscoveryFile = serde_json::from_slice(&bytes).ok()?;
    Some((record.pid, record.endpoint))
}

fn read_control_token(home: &Path) -> Option<String> {
    fs::read_to_string(home.join("daemon.control"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn set_maintenance(
    home: &Path,
    enabled: bool,
    require_idle: bool,
) -> std::result::Result<(), String> {
    let Some((_, endpoint)) = discover_endpoint(home) else {
        return Ok(());
    };
    let Some(token) = read_control_token(home) else {
        return Err("找不到 daemon.control 控制令牌".into());
    };
    let url = format!("http://{endpoint}/daemon/maintenance");
    ureq::post(&url)
        .set("x-blora-daemon-control", &token)
        .send_json(serde_json::json!({"enabled": enabled, "require_idle": require_idle}))
        .map(|_| ())
        .map_err(|e| format!("{e}"))
}

pub fn stop_daemon_and_wait(home: &Path, stop_running: bool) -> Result<()> {
    if let Some((_, endpoint)) = discover_endpoint(home) {
        let token = read_control_token(home).ok_or_else(|| {
            UpdateError::ApplyFailed("无法读取 daemon.control，拒绝强杀进程".into())
        })?;
        let url = format!("http://{endpoint}/daemon/stop");
        match ureq::post(&url)
            .set("x-blora-daemon-control", &token)
            .send_json(serde_json::json!({"stop_running": stop_running}))
        {
            Ok(_) => {}
            Err(ureq::Error::Status(409, _)) if !stop_running => {
                return Err(UpdateError::ApplyFailed(
                    "daemon 有活动任务，未强制中断（可传 force/stop_running）".into(),
                ));
            }
            Err(error) => {
                // Daemon may already be stopping or exited.
                if discover_endpoint(home).is_some() {
                    return Err(UpdateError::ApplyFailed(format!(
                        "停止 daemon 失败：{error}"
                    )));
                }
            }
        }
    }

    let deadline = Instant::now() + Duration::from_secs(35);
    while Instant::now() < deadline {
        if discover_endpoint(home).is_none() && !home_lock_held(home) {
            // Give the OS a moment to release executable mappings.
            std::thread::sleep(Duration::from_millis(200));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(UpdateError::ApplyFailed(
        "等待 daemon 释放 home 锁超时（35 秒）".into(),
    ))
}

pub fn start_daemon_binary(home: &Path, binary: &Path) -> Result<u32> {
    let bind = blora_types::daemon_network::resolve_tui_bind(home)
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "127.0.0.1:8787".to_owned());
    let mut command = Command::new(binary);
    command
        .arg("--home")
        .arg(home)
        .arg("daemon")
        .arg("start")
        .arg("--background")
        .arg("--bind")
        .arg(&bind)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
    let output = command
        .output()
        .map_err(|e| UpdateError::ApplyFailed(format!("启动 daemon 失败：{e}")))?;
    if !output.status.success() {
        return Err(UpdateError::ApplyFailed(format!(
            "启动新 daemon 返回非零：{}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let pid = discover_endpoint(home).map(|(pid, _)| pid).unwrap_or(0);
    Ok(pid)
}

fn restart_and_verify(
    home: &Path,
    binary: &Path,
    expected_version: &str,
) -> std::result::Result<(), String> {
    start_daemon_binary(home, binary).map_err(|e| e.to_string())?;
    let version = wait_for_health(home, Some(expected_version), Duration::from_secs(45))?;
    if version != expected_version {
        return Err(format!(
            "健康检查返回版本 {version}，期望 {expected_version}"
        ));
    }
    Ok(())
}

pub fn wait_for_health(
    home: &Path,
    expected_version: Option<&str>,
    timeout: Duration,
) -> std::result::Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("尚未就绪");
    while Instant::now() < deadline {
        if let Some((_, endpoint)) = discover_endpoint(home) {
            let url = format!("http://{endpoint}/health");
            if let Ok(response) = ureq::get(&url).call() {
                if let Ok(value) = response.into_json::<serde_json::Value>() {
                    if value.get("status").and_then(|v| v.as_str()) == Some("ready") {
                        let version = value
                            .get("version")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned();
                        if expected_version.is_none_or(|want| want == version) {
                            return Ok(version);
                        }
                        last_err = format!("健康检查版本为 {version}");
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(last_err)
}

/// Clean up stale staging directories and downloads older than 24 hours.
pub fn cleanup_stale(updater: &Updater) {
    let keep_current =
        updater.staged_binary(&updater.load_runtime().staged_version.unwrap_or_default());
    let releases_dir = updater.releases_dir();
    if let Ok(entries) = fs::read_dir(&releases_dir) {
        let runtime = updater.load_runtime();
        let current_dir = updater
            .state()
            .read_active_pointer()
            .map(|p| updater.release_dir(&p.current));
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".staging-") {
                if is_older_than_secs(&path, 24 * 3600) {
                    let _ = fs::remove_dir_all(&path);
                }
                continue;
            }
            let is_kept = Some(path.clone()) == current_dir
                || runtime.previous_version.as_deref() == Some(name.as_str())
                || runtime.staged_version.as_deref() == Some(name.as_str())
                || keep_current.starts_with(&path);
            if !is_kept && is_older_than_secs(&path, 24 * 3600) {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
}

fn is_older_than_secs(path: &Path, secs: u64) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age.as_secs() >= secs)
        .unwrap_or(false)
}

pub fn format_error_short(error: &UpdateError) -> String {
    truncate(&error.to_string(), 300)
}

/// Perform a synchronous apply (used when daemon is not running or tests need blocking results).
pub fn apply_now_sync(updater: &Updater, target_version: &str, force: bool) -> Result<String> {
    let restart_daemon = discover_endpoint(&updater.options.home).is_some();
    let args = HelperArgs {
        home: updater.options.home.clone(),
        target_version: target_version.to_owned(),
        action: HelperAction::Apply,
        force,
        restart_daemon,
        exe_path: updater.options.exe_path.clone(),
        lifecycle_root: match updater.install_method() {
            InstallMethod::DesktopLifecycle { install_root } => Some(install_root),
            _ => None,
        },
        pointer_switch: updater.install_method().uses_pointer_switch(),
    };
    run_helper(updater.options.clone(), &args)
}

pub fn rollback_now_sync(updater: &Updater) -> Result<String> {
    let previous = updater
        .load_runtime()
        .previous_version
        .or_else(|| {
            updater
                .state()
                .read_active_pointer()
                .and_then(|p| p.previous)
        })
        .unwrap_or_default();
    let args = HelperArgs {
        home: updater.options.home.clone(),
        target_version: previous,
        action: HelperAction::Rollback,
        force: true,
        restart_daemon: discover_endpoint(&updater.options.home).is_some(),
        exe_path: updater.options.exe_path.clone(),
        lifecycle_root: match updater.install_method() {
            InstallMethod::DesktopLifecycle { install_root } => Some(install_root),
            _ => None,
        },
        pointer_switch: updater.install_method().uses_pointer_switch(),
    };
    run_helper(updater.options.clone(), &args)
}

/// Whether the local daemon (if running) currently has active work.
pub fn daemon_has_active_work(home: &Path) -> bool {
    let Some((_, endpoint)) = discover_endpoint(home) else {
        return false;
    };
    let Some(token) = read_control_token(home) else {
        return false;
    };
    let url = format!("http://{endpoint}/daemon/status");
    ureq::get(&url)
        .set("x-blora-daemon-control", &token)
        .call()
        .ok()
        .and_then(|r| r.into_json::<serde_json::Value>().ok())
        .map(|v| {
            let runs = v
                .get("active_runs")
                .and_then(|a| a.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            let agents = v
                .get("active_agents")
                .and_then(|a| a.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            runs || agents
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_types::update::UpdateConfig;

    #[test]
    fn lock_is_exclusive_and_active_pointer_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::state::StateStore::new(dir.path().to_path_buf());
        let guard = store.try_lock().unwrap();
        assert!(guard.is_some());
        assert!(store.try_lock().unwrap().is_none());
        drop(guard);
        assert!(store.try_lock().unwrap().is_some());

        store
            .write_active_pointer("1.2.3", Some("1.2.2".into()))
            .unwrap();
        let p = store.read_active_pointer().unwrap();
        assert_eq!(p.current, "1.2.3");
        assert_eq!(p.previous.as_deref(), Some("1.2.2"));
        let _ = UpdateConfig::default();
    }

    #[cfg(unix)]
    #[test]
    fn standalone_apply_switches_binary_and_rollback_restores_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        // Fake target binary on disk reporting v1.
        let target = dir.path().join("bin/blora");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"#!/bin/sh\necho blora 1.0.0\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Stage v2 into <home>/updates/releases/2.0.0/bin/blora and record backup so rollback works.
        let staged_dir = home.join("updates/releases/2.0.0");
        std::fs::create_dir_all(staged_dir.join("bin")).unwrap();
        std::fs::write(
            staged_dir.join("bin/blora"),
            b"#!/bin/sh\necho blora 2.0.0\n",
        )
        .unwrap();
        std::fs::set_permissions(
            staged_dir.join("bin/blora"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let mut opts = UpdaterOptions::from_env(home.clone());
        opts.home = home.clone();
        opts.current_version = "1.0.0".into();
        opts.exe_path = target.clone();
        opts.env_installer = Some("npm".into());
        opts.env_npm_wrapper = Some("1".into()); // legacy -> binary replacement, no restart daemon
        let updater = Updater::new(opts);

        let mut rt = updater.load_runtime();
        rt.current_version = "1.0.0".into();
        rt.previous_version = None;
        updater.state().save_runtime(&rt).unwrap();

        // Pre-populate last.json backup path through direct apply path (daemon not running -> no restart)
        let applied = apply_now_sync(&updater, "2.0.0", false).unwrap();
        assert_eq!(applied, "2.0.0");
        let out = std::process::Command::new(&target).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("2.0.0"));

        // Rollback restores backup (daemon not running -> no restart)
        let store = updater.state();
        let backup_raw = std::fs::read_to_string(backup_dir(&home).join("last.json")).unwrap();
        let mut backup: BackupRecord = serde_json::from_str(&backup_raw).unwrap();
        backup.version = "1.0.0".into();
        atomic_write_json(&backup_dir(&home).join("last.json"), &backup, true).unwrap();
        let _ = store;
        let rolled = rollback_now_sync(&updater).unwrap();
        assert_eq!(rolled, "1.0.0");
        let out2 = std::process::Command::new(&target).output().unwrap();
        assert!(String::from_utf8_lossy(&out2.stdout).contains("1.0.0"));
    }
}
