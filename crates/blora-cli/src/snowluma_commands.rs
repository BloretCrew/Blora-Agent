// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `blora snowluma …`：SnowLuma 部署、状态与生命周期管理。

use crate::cli_schema::SnowlumaCommands;
use blora_tui::daemon_client::DaemonClient;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) fn build_install_body(command: &SnowlumaCommands) -> Option<Value> {
    match command {
        SnowlumaCommands::Deploy {
            mode,
            version,
            flavor,
            method,
            channel_id,
            token,
            webui_port,
            http_port,
            ws_port,
            webhook_base_url,
            local_package,
            mirror,
            github_repo,
            yes_consent,
            ..
        } => {
            let mode_str = mode.as_deref().unwrap_or("websocket");
            Some(json!({
                "mode": mode_str,
                "version": version,
                "flavor": flavor.as_deref().unwrap_or("full"),
                "method": method.as_deref().unwrap_or("native"),
                "channelId": channel_id.as_deref().unwrap_or("snowluma-main"),
                "token": token,
                "webuiPort": webui_port.unwrap_or(5099),
                "httpPort": http_port.unwrap_or(3000),
                "wsPort": ws_port.unwrap_or(3001),
                "webhookBaseUrl": webhook_base_url,
                "localPackage": local_package,
                "mirror": mirror,
                "githubRepo": github_repo,
                "acceptEula": yes_consent,
                "acceptPrivacy": yes_consent,
                "configPolicy": "overwrite",
                "autoStart": true,
                "enableChannel": true,
            }))
        }
        SnowlumaCommands::Upgrade {
            version,
            mirror,
            github_repo,
            ..
        } => Some(json!({
            "version": version,
            "mirror": mirror,
            "githubRepo": github_repo,
        })),
        _ => None,
    }
}

fn daemon_client(home: &Path) -> Result<DaemonClient, Box<dyn std::error::Error>> {
    crate::daemon::read_discovery(home)
        .ok()
        .flatten()
        .ok_or("SnowLuma 部署管理需要 Blora daemon 运行，请先执行 `blora daemon start`。")?;
    Ok(DaemonClient::connect_discovered(home)?)
}

fn wait_for_job(
    client: &DaemonClient,
    id: &str,
    timeout_secs: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    if timeout_secs == 0 {
        println!("任务已提交（任务 ID: {id}）。可使用 `blora snowluma status` 查看进度。");
        return client.snowluma_deploy_job(id).map_err(Into::into);
    }
    let start = Instant::now();
    let mut last_stage = String::new();
    loop {
        let job: Value = client.snowluma_deploy_job(id)?;
        let stage = job
            .get("stage")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let state = job.get("state").and_then(Value::as_str).unwrap_or("");
        if stage != last_stage {
            last_stage = stage;
            let pct = job.get("progress").and_then(Value::as_u64).unwrap_or(0);
            let msg = job.get("message").and_then(Value::as_str).unwrap_or("");
            println!("[{pct}%] {msg}");
        }
        if state == "completed" || state == "failed" {
            if state == "failed" {
                let msg = job
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("部署失败");
                return Err(format!("SnowLuma 部署失败：{msg}").into());
            }
            return Ok(job);
        }
        if start.elapsed() > Duration::from_secs(timeout_secs) {
            return Err(format!(
                "部署任务等待超时（任务仍在后台运行，ID: {id}），可稍后执行 `blora snowluma status` 查看"
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(800));
    }
}

fn print_status(status: &Value) {
    println!("SnowLuma 部署状态：");
    let installed = status
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let running = status
        .get("running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    println!(
        "  已安装：{}    运行中：{}",
        if installed { "是" } else { "否" },
        if running { "是" } else { "否" }
    );
    println!(
        "  方式：{}    版本：{}    连接模式：{}",
        status.get("method").and_then(Value::as_str).unwrap_or("-"),
        status.get("version").and_then(Value::as_str).unwrap_or("-"),
        status.get("mode").and_then(Value::as_str).unwrap_or("-")
    );
    println!(
        "  WebUI：{}",
        status
            .get("webuiUrl")
            .and_then(Value::as_str)
            .unwrap_or("-")
    );
    if let Some(pwd) = status.get("webuiPassword").and_then(Value::as_str) {
        println!("  初始/启动密码：{pwd}（首次登录后请尽快修改）");
    }
    if let Some(cid) = status.get("channelId").and_then(Value::as_str) {
        println!("  Blora 渠道 ID：{cid}");
    }
    if let Some(guidance) = status.get("guidance").and_then(Value::as_str) {
        println!("提示：{guidance}");
    }
}

pub(crate) fn dispatch(
    home_opt: Option<&Path>,
    command: &SnowlumaCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = crate::state_commands::resolve_home(home_opt)?;
    let client = daemon_client(&home)?;

    match command {
        SnowlumaCommands::Status => {
            let status: Value = client.snowluma_deploy_status()?;
            print_status(&status);
            Ok(())
        }
        SnowlumaCommands::Deploy { wait, .. } => {
            let body = build_install_body(command).unwrap_or_else(|| json!({}));
            let job: Value = client.snowluma_deploy_install(&body)?;
            let id = job
                .get("id")
                .and_then(Value::as_str)
                .ok_or("部署接口未返回任务 ID")?;
            let done = wait_for_job(&client, id, *wait)?;
            if *wait > 0 {
                if let Some(detail) = done.get("detail") {
                    if let Some(webui) = detail.get("webuiUrl").and_then(Value::as_str) {
                        println!("WebUI 地址：{webui}");
                    }
                    if let Some(pwd) = detail.get("webuiPassword").and_then(Value::as_str) {
                        println!("WebUI 初始密码：{pwd}");
                    }
                }
                println!(
                    "下一步：启动并登录 QQ 客户端，打开上述 SnowLuma WebUI 确认 QQ 账号已接入（自动加载已开启）。"
                );
            }
            Ok(())
        }
        SnowlumaCommands::Start => {
            let out: Value = client.snowluma_deploy_action("start", &json!({}))?;
            println!(
                "{}",
                out.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("已启动")
            );
            Ok(())
        }
        SnowlumaCommands::Stop => {
            let out: Value = client.snowluma_deploy_action("stop", &json!({}))?;
            println!(
                "{}",
                out.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("已停止")
            );
            Ok(())
        }
        SnowlumaCommands::Restart => {
            let out: Value = client.snowluma_deploy_action("restart", &json!({}))?;
            println!(
                "{}",
                out.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("已重启")
            );
            Ok(())
        }
        SnowlumaCommands::Upgrade { wait, .. } => {
            let body = build_install_body(command).unwrap_or_else(|| json!({}));
            let job: Value = client.snowluma_deploy_action("upgrade", &body)?;
            let id = job
                .get("id")
                .and_then(Value::as_str)
                .ok_or("升级接口未返回任务 ID")?;
            wait_for_job(&client, id, *wait)?;
            println!("SnowLuma 升级完成。");
            Ok(())
        }
        SnowlumaCommands::Rollback => {
            let out: Value = client.snowluma_deploy_action("rollback", &json!({}))?;
            println!(
                "已回滚到版本 {}",
                out.get("version").and_then(Value::as_str).unwrap_or("?")
            );
            Ok(())
        }
        SnowlumaCommands::Logs { tail } => {
            let out: Value = client.snowluma_deploy_logs(*tail)?;
            if let Some(lines) = out.get("lines").and_then(Value::as_array) {
                for line in lines {
                    if let Some(s) = line.as_str() {
                        println!("{s}");
                    }
                }
            }
            Ok(())
        }
        SnowlumaCommands::Uninstall {
            purge_data,
            remove_channel,
            delete_runtime,
            yes,
        } => {
            if !yes {
                return Err("卸载 SnowLuma 需要添加 `--yes` 确认（默认保留数据目录）".into());
            }
            let body = json!({
                "purgeData": purge_data,
                "removeChannel": remove_channel,
                "deleteRuntime": delete_runtime,
            });
            client.snowluma_deploy_action("uninstall", &body)?;
            println!("已执行 SnowLuma 卸载。");
            Ok(())
        }
    }
}

pub(crate) fn deploy_for_channel(
    home: &Path,
    args: &crate::cli_schema::AddChannelArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let client = daemon_client(home)?;
    if !args.yes_consent {
        return Err(
            "SnowLuma --deploy 需添加 `--yes-consent` 确认同意其 EULA 与隐私政策（非商业许可，详见 https://github.com/SnowLuma/SnowLuma 的 EULA.md）"
                .into(),
        );
    }
    let mode = args
        .connection_mode
        .as_deref()
        .unwrap_or("websocket")
        .to_owned();
    let id = args
        .id
        .clone()
        .unwrap_or_else(|| "snowluma-main".to_owned());
    let body = json!({
        "mode": mode,
        "flavor": args.flavor.as_deref().unwrap_or("full"),
        "method": "native",
        "channelId": id,
        "token": args.token,
        "channelName": args.name,
        "workspace": args.workspace,
        "permissionMode": "auto",
        "dmPolicy": args.dm_policy.as_deref().unwrap_or("pairing"),
        "groupPolicy": args.group_policy.as_deref().unwrap_or("mention"),
        "acceptEula": args.yes_consent,
        "acceptPrivacy": args.yes_consent,
        "localPackage": args.local_package,
        "baseUrl": args.base_url,
        "webhookBaseUrl": args.webhook_base_url,
        "configPolicy": "overwrite",
        "autoStart": true,
        "enableChannel": true,
    });
    let job: Value = client.snowluma_deploy_install(&body)?;
    let job_id = job
        .get("id")
        .and_then(Value::as_str)
        .ok_or("部署接口未返回任务 ID")?;
    println!("已提交 SnowLuma 部署任务（ID: {job_id}），正在等待完成…");
    let done = wait_for_job(&client, job_id, 240)?;
    println!("SnowLuma 渠道 {id} 已部署并启动。");
    if let Some(webui) = done.pointer("/detail/webuiUrl").and_then(Value::as_str) {
        println!("SnowLuma WebUI：{webui}");
    }
    if let Some(pwd) = done
        .pointer("/detail/webuiPassword")
        .and_then(Value::as_str)
    {
        println!("WebUI 初始密码：{pwd}");
    }
    println!("请启动并登录 QQ 客户端，并在 SnowLuma WebUI 确认 QQ 账号已接入。");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn parses_snowluma_deploy_and_status() {
        let cli = crate::cli_schema::Cli::try_parse_from([
            "blora",
            "snowluma",
            "deploy",
            "--mode",
            "http-sse",
            "--flavor",
            "lite",
            "--channel-id",
            "sl-one",
            "--github-repo",
            "TomyJan/SnowLuma",
            "--yes-consent",
            "--wait",
            "30",
        ])
        .unwrap();
        let Some(crate::cli_schema::Commands::Snowluma {
            command: cmd @ SnowlumaCommands::Deploy { .. },
        }) = cli.command
        else {
            panic!("expected snowluma deploy");
        };
        let body = build_install_body(&cmd).unwrap();
        assert_eq!(body["mode"], "http-sse");
        assert_eq!(body["flavor"], "lite");
        assert_eq!(body["channelId"], "sl-one");
        assert_eq!(body["githubRepo"], "TomyJan/SnowLuma");
        assert_eq!(body["acceptEula"], true);
    }
}
