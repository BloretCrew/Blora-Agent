// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::{Path, PathBuf};
use std::str::FromStr;

use blora_types::update::{UpdateChannel, UpdateMode, UpdateStatus};
use serde_json::{Value, json};

use crate::cli_schema::UpdateCommands;

pub(crate) fn dispatch(
    home: &Path,
    command: Option<UpdateCommands>,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let command = command.unwrap_or(UpdateCommands::Status { json: false });
    match command {
        UpdateCommands::Status { json } => {
            let status = load_status(&home)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_status_human(&status);
            }
            Ok(())
        }
        UpdateCommands::Check { channel } => {
            let channel = channel
                .map(|c| UpdateChannel::from_str(&c))
                .transpose()
                .map_err(|e| format!("{e}"))?;
            let status = if let Some(base) = running_daemon_with_update_api(&home) {
                let body = channel
                    .map(|c| json!({"channel": c}))
                    .unwrap_or_else(|| json!({}));
                call_daemon(&base, &home, "POST", "/api/update/check", Some(body))?
                    .to::<UpdateStatus>()?
            } else {
                let updater = blora_updater::Updater::from_home(home.clone());
                let _ = updater.check(channel, true);
                updater.status()
            };
            print_status_human(&status);
            Ok(())
        }
        UpdateCommands::Now {
            version,
            channel,
            force,
            yes,
        } => {
            let channel_enum = channel
                .map(|c| UpdateChannel::from_str(&c))
                .transpose()
                .map_err(|e| format!("{e}"))?;
            if !yes && !force && stdin_is_tty() {
                print!("即将下载并切换 Blora Agent 版本（会重启后台 daemon）。继续？[y/N] ");
                use std::io::Write;
                std::io::stdout().flush()?;
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                if !matches!(line.trim(), "y" | "Y" | "yes" | "是") {
                    println!("已取消");
                    return Ok(());
                }
            }
            if let Some(base) = running_daemon_with_update_api(&home) {
                let body = json!({
                    "version": version,
                    "channel": channel_enum,
                    "force": force,
                });
                let value = call_daemon(&base, &home, "POST", "/api/update/apply", Some(body))?;
                println!(
                    "已开始应用更新：{}（后台 daemon 将自动重启为新版本）",
                    value
                        .get("target")
                        .and_then(|v| v.as_str())
                        .unwrap_or("latest")
                );
            } else {
                let updater = blora_updater::Updater::from_home(home.clone());
                let ch = channel_enum.unwrap_or_else(|| updater.load_config().channel);
                let result_version = updater.apply_staged(version.as_deref(), ch, force, false)?;
                println!("已更新到 {result_version}（下次启动 daemon 时生效）");
            }
            Ok(())
        }
        UpdateCommands::Rollback { yes } => {
            if !yes && stdin_is_tty() {
                print!("确认回滚到上一版本并重启后台 daemon？[y/N] ");
                use std::io::Write;
                std::io::stdout().flush()?;
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                if !matches!(line.trim(), "y" | "Y" | "yes") {
                    println!("已取消");
                    return Ok(());
                }
            }
            if let Some(base) = running_daemon_with_update_api(&home) {
                let value = call_daemon(
                    &base,
                    &home,
                    "POST",
                    "/api/update/rollback",
                    Some(json!({})),
                )?;
                println!(
                    "已开始回滚到上一版本 {}",
                    value.get("target").and_then(|v| v.as_str()).unwrap_or("")
                );
            } else {
                let updater = blora_updater::Updater::from_home(home.clone());
                let version = updater.rollback(false)?;
                println!("已回滚到 {version}");
            }
            Ok(())
        }
        UpdateCommands::Config {
            mode,
            channel,
            interval_hours,
            clear_dismissed,
        } => {
            let mode = mode
                .map(|m| UpdateMode::from_str(&m))
                .transpose()
                .map_err(|e| format!("{e}"))?;
            let channel = channel
                .map(|c| UpdateChannel::from_str(&c))
                .transpose()
                .map_err(|e| format!("{e}"))?;
            let config = if let Some(base) = running_daemon_with_update_api(&home) {
                let mut body = json!({ "clear_dismissed": clear_dismissed });
                if let Some(m) = mode {
                    body["mode"] = json!(m);
                }
                if let Some(c) = channel {
                    body["channel"] = json!(c);
                }
                if let Some(h) = interval_hours {
                    body["check_interval_hours"] = json!(h);
                }
                call_daemon(&base, &home, "PUT", "/api/update/config", Some(body))?
                    .to::<blora_types::update::UpdateConfig>()?
            } else {
                let updater = blora_updater::Updater::from_home(home.clone());
                let dismissed = if clear_dismissed { Some(None) } else { None };
                updater.update_config(mode, channel, interval_hours, dismissed)?
            };
            println!("{}", serde_json::to_string_pretty(&config)?);
            Ok(())
        }
        UpdateCommands::Helper {
            action,
            target,
            exe_path,
            lifecycle_root,
            restart_daemon: explicit_restart,
            no_restart_daemon,
            pointer_switch,
            force,
        } => {
            let restart_daemon = explicit_restart || !no_restart_daemon;
            let action = match action.as_str() {
                "rollback" => blora_updater::HelperAction::Rollback,
                _ => blora_updater::HelperAction::Apply,
            };
            let options = blora_updater::UpdaterOptions::from_env(home.clone());
            let args = blora_updater::HelperArgs {
                home: home.clone(),
                target_version: target,
                action,
                force,
                restart_daemon,
                exe_path: exe_path.clone(),
                lifecycle_root,
                pointer_switch,
            };
            let version = blora_updater::run_helper(options, &args)?;
            println!("helper finished: {version}");
            Ok(())
        }
    }
}

trait ValueExt {
    fn to<T: serde::de::DeserializeOwned>(self) -> Result<T, Box<dyn std::error::Error>>;
}

impl ValueExt for Value {
    fn to<T: serde::de::DeserializeOwned>(self) -> Result<T, Box<dyn std::error::Error>> {
        Ok(serde_json::from_value(self)?)
    }
}

fn load_status(home: &Path) -> Result<UpdateStatus, Box<dyn std::error::Error>> {
    if let Some(base) = running_daemon_with_update_api(home) {
        if let Ok(value) = call_daemon(&base, home, "GET", "/api/update/status", None) {
            if let Ok(status) = serde_json::from_value::<UpdateStatus>(value) {
                return Ok(status);
            }
        }
    }
    Ok(blora_updater::Updater::from_home(home.to_path_buf()).status())
}

fn print_status_human(status: &UpdateStatus) {
    println!("当前版本：    {}", status.current_version);
    println!(
        "安装方式：    {} ({})",
        status.install_method.label, status.install_method.kind
    );
    println!(
        "更新模式：    {}（staged=自动下载并在空闲/重启时生效, notify=仅提示, off=关闭）",
        status.config.mode
    );
    println!("更新频道：    {}", status.config.channel);
    if let Some(av) = &status.runtime.available_version {
        println!("最新可用版：  {av}");
    }
    if let Some(sv) = &status.runtime.staged_version {
        println!("已暂存版本：  {sv}（已下载校验，等待空闲或重启生效）");
    }
    if let Some(prev) = &status.runtime.previous_version {
        println!("上一版本：    {prev}");
    }
    if status.runtime.phase.as_ref().is_some_and(|p| p.is_busy()) {
        println!(
            "阶段：        {}（{}%）",
            status.runtime.phase.as_ref().unwrap(),
            status.runtime.progress_percent.unwrap_or(0)
        );
    }
    if let Some(err) = &status.runtime.last_error {
        println!("最近错误：    {err}");
    }
    if status.auto_update_disabled {
        println!("自动更新环境开关已关闭（BLORA_DISABLE_AUTOUPDATER / BLORA_OFFLINE）");
    }
}

fn running_daemon_with_update_api(home: &Path) -> Option<String> {
    let (addr, _pid) = crate::daemon::read_discovery(home).ok().flatten()?;
    let endpoint = addr.to_string();
    let health = ureq::get(&format!("http://{endpoint}/health"))
        .call()
        .ok()?
        .into_json::<Value>()
        .ok()?;
    let caps = health.get("capabilities")?.as_array()?;
    let supported = caps.iter().any(|c| c.as_str() == Some("update.management"));
    if supported { Some(endpoint) } else { None }
}

fn read_control_token(home: &Path) -> Option<String> {
    std::fs::read_to_string(home.join("daemon.control"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn call_daemon(
    endpoint: &str,
    home: &Path,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let url = format!("http://{endpoint}{path}");
    let mut req = match method {
        "GET" => ureq::get(&url),
        "PUT" => ureq::put(&url),
        _ => ureq::post(&url),
    };
    if let Some(token) = read_control_token(home) {
        req = req
            .set("x-blora-daemon-control", &token)
            .set("Authorization", &format!("Bearer {token}"));
    }
    let response = match body {
        Some(value) => req.send_json(value),
        None => req.call(),
    };
    match response {
        Ok(resp) => {
            let text = resp.into_string()?;
            if text.trim().is_empty() {
                Ok(Value::Null)
            } else {
                Ok(serde_json::from_str(&text)?)
            }
        }
        Err(ureq::Error::Status(code, resp)) => {
            let msg = resp.into_string().unwrap_or_default();
            Err(format!("更新请求失败（HTTP {code}）：{msg}").into())
        }
        Err(err) => Err(format!("无法连接 daemon：{err}").into()),
    }
}

fn stdin_is_tty() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

pub(crate) fn preferred_daemon_executable(home: &Path) -> PathBuf {
    let fallback = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("blora"));
    let store = blora_updater::state::StateStore::new(home.to_path_buf());
    if let Some(pointer) = store.read_active_pointer() {
        let candidate = home
            .join("updates")
            .join("releases")
            .join(&pointer.current)
            .join("bin")
            .join(if cfg!(windows) { "blora.exe" } else { "blora" });
        if candidate.is_file() {
            return candidate;
        }
    }
    fallback
}
