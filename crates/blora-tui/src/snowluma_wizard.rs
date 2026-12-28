// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! SnowLuma 一键部署完整图形化向导（7 步）与部署管理面板（嵌入 `/settings` 渠道分页）。
//!
//! 与 Web 端向导一致的步骤：
//! 1 环境检测 → 2 安装选项与协议 → 3 连接配置 → 4 下载安装 → 5 启动就绪 → 6 QQ 接入 → 7 完成。
//! 所有后台网络请求通过 `channels_wizard` 任务队列在非 UI 线程执行；加载动画统一使用星动画。

use crate::channels_wizard::{
    ChannelsInputOutcome, ChannelsScreen, ChannelsState, FormField, JobKey, JobOutcome, plain_char,
    spawn_job, step_back,
};
use crate::daemon_client::DaemonClient;
use crate::view::SettingsDialog;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) const STEP_TITLES: [&str; 7] = [
    "环境检测",
    "安装选项",
    "连接配置",
    "下载安装",
    "启动就绪",
    "QQ 接入",
    "完成",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlAction {
    Next,
    Prev,
    CancelJob,
    StartService,
    StopService,
    RestartService,
    Upgrade,
    Rollback,
    TestConnection,
    Refresh,
    ToggleUninstall,
    ConfirmUninstall,
    OpenWizard,
    BackPanel,
    GotoChannels,
    CopyPassword,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlRow {
    Field(usize),
    Action(SlAction),
}

#[derive(Clone, Debug)]
pub(crate) struct SlWizardState {
    pub step: u8,
    pub cursor: usize,
    pub panel_mode: bool,
    pub text_editing: bool,
    pub fields: Vec<FormField>,
    pub show_password: bool,
    pub job: Value,
    pub logs: Vec<String>,
    pub test_result: Value,
    pub testing: bool,
    pub uninstall_open: bool,
    pub uninstall_remove_channel: bool,
    pub notice: Option<(String, bool)>, // (text, is_error)
    pub last_poll: Option<Instant>,
    pub default_mode: String,
    pub field_cache: std::collections::HashMap<String, String>,
}

impl Default for SlWizardState {
    fn default() -> Self {
        Self {
            step: 1,
            cursor: 0,
            panel_mode: true,
            text_editing: false,
            fields: Vec::new(),
            show_password: false,
            job: Value::Null,
            logs: Vec::new(),
            test_result: Value::Null,
            testing: false,
            uninstall_open: false,
            uninstall_remove_channel: true,
            notice: None,
            last_poll: None,
            default_mode: "websocket".to_owned(),
            field_cache: std::collections::HashMap::new(),
        }
    }
}

fn field(key: &str, label: &str, value: impl Into<String>, secret: bool, hint: &str) -> FormField {
    FormField {
        key: key.to_owned(),
        label: label.to_owned(),
        value: value.into(),
        secret,
        advanced: false,
        locked: false,
        hint: hint.to_owned(),
    }
}

fn fv<'a>(fields: &'a [FormField], key: &str) -> &'a str {
    fields
        .iter()
        .find(|f| f.key == key)
        .map(|f| f.value.as_str())
        .unwrap_or("")
}

fn fbool(fields: &[FormField], key: &str) -> bool {
    matches!(fv(fields, key), "true" | "1" | "yes")
}

fn opt_str(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

fn build_fields_for_step(
    step: u8,
    status: &Value,
    prev: &[FormField],
    cache: &std::collections::HashMap<String, String>,
) -> Vec<FormField> {
    let keep = |key: &str, default: &str| -> String {
        prev.iter()
            .find(|f| f.key == key)
            .map(|f| f.value.clone())
            .or_else(|| cache.get(key).cloned())
            .unwrap_or_else(|| default.to_owned())
    };
    let status_str = |key: &str, default: &str| {
        status
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default)
            .to_owned()
    };
    let status_u16 = |key: &str, default: u16| {
        status
            .get(key)
            .and_then(Value::as_u64)
            .map(|v| v as u16)
            .unwrap_or(default)
            .to_string()
    };
    match step {
        1 => vec![
            field(
                "webui_port",
                "WebUI 端口",
                keep("webui_port", &status_u16("webuiPort", 5099)),
                false,
                "默认 5099，仅绑定 127.0.0.1；0 表示自动选择",
            ),
            field(
                "http_port",
                "HTTP 端口",
                keep("http_port", &status_u16("httpPort", 3000)),
                false,
                "http-sse / http-webhook 模式使用，默认 3000",
            ),
            field(
                "ws_port",
                "WebSocket 端口",
                keep("ws_port", &status_u16("wsPort", 3001)),
                false,
                "websocket 模式使用，默认 3001",
            ),
        ],
        2 => vec![
            field(
                "method",
                "部署方式",
                keep("method", &status_str("method", "native")),
                false,
                "native 原生发行包（推荐）/ docker 容器（←→ 切换）",
            ),
            field(
                "flavor",
                "发行包类型",
                keep("flavor", &status_str("flavor", "full")),
                false,
                "full 完整版（推荐）/ lite（需本机 Node 24.22.1+ 或 26.12.1+）",
            ),
            field(
                "version",
                "版本号",
                keep("version", ""),
                false,
                "留空自动获取最新正式版，如 2.4.2",
            ),
            field(
                "mirror",
                "GitHub 镜像",
                keep("mirror", ""),
                false,
                "可选加速前缀，留空直连 GitHub",
            ),
            field(
                "local_package",
                "离线安装包",
                keep("local_package", ""),
                false,
                "本机 .tar.gz / .zip 路径；填后跳过在线下载",
            ),
            field(
                "accept_eula",
                "同意 EULA",
                keep("accept_eula", "false"),
                false,
                "SnowLuma 采用非商业许可，必须同意《最终用户许可协议》（←→ 切换）",
            ),
            field(
                "accept_privacy",
                "同意隐私政策",
                keep("accept_privacy", "false"),
                false,
                "阅读并同意《隐私政策》（←→ 切换）",
            ),
        ],
        _ => vec![
            field(
                "snowluma_mode",
                "连接模式",
                keep("snowluma_mode", &status_str("mode", "websocket")),
                false,
                "正向WS / 反向WS / HTTP+SSE / HTTP上报（←→ 切换）",
            ),
            field(
                "token",
                "accessToken",
                keep("token", ""),
                true,
                "留空自动生成高强度令牌（至少 16 字符）",
            ),
            field(
                "channel_id",
                "渠道 ID",
                keep("channel_id", &status_str("channelId", "snowluma-main")),
                false,
                "字母/数字/-/_，创建 Blora 渠道 ID",
            ),
            field(
                "channel_name",
                "渠道名称",
                keep("channel_name", ""),
                false,
                "可选，方便在渠道列表辨认",
            ),
            field(
                "workspace",
                "工作区",
                keep("workspace", ""),
                false,
                "留空使用 daemon 默认工作区",
            ),
            field(
                "permission_mode",
                "权限模式",
                keep("permission_mode", "auto"),
                false,
                "工具审批策略（←→ 切换）",
            ),
            field(
                "dm_policy",
                "私聊策略",
                keep("dm_policy", "pairing"),
                false,
                "pairing 配对审批（推荐）",
            ),
            field(
                "group_policy",
                "群聊策略",
                keep("group_policy", "mention"),
                false,
                "mention 群成员 @ 机器人即可对话",
            ),
            field(
                "webhook_base_url",
                "回调地址",
                keep("webhook_base_url", ""),
                false,
                "反向/上报跨机时填 Blora 可达地址前缀",
            ),
            field(
                "webui_password",
                "WebUI 密码",
                keep("webui_password", ""),
                true,
                "留空自动生成初始密码",
            ),
            field(
                "config_policy",
                "已有配置",
                keep("config_policy", "overwrite"),
                false,
                "overwrite 备份覆盖 / merge 合并 / skip 跳过",
            ),
            field(
                "auto_start",
                "自动拉起",
                keep("auto_start", "true"),
                false,
                "随 Blora daemon 启动自动启动 SnowLuma",
            ),
            field(
                "allow_all_users",
                "允许所有人",
                keep("allow_all_users", "false"),
                false,
                "策略为 open 时必须开启",
            ),
        ],
    }
}

fn choices_for_key(key: &str) -> &'static [&'static str] {
    match key {
        "method" => &["native", "docker"],
        "flavor" => &["full", "lite"],
        "snowluma_mode" => &["websocket", "websocket-reverse", "http-sse", "http-webhook"],
        "permission_mode" => &["auto", "ask", "acceptEdits", "plan", "yolo"],
        "dm_policy" => &["pairing", "allowlist", "open", "disabled"],
        "group_policy" => &["disabled", "mention", "allowlist", "open", "pairing"],
        "config_policy" => &["overwrite", "merge", "skip"],
        "accept_eula" | "accept_privacy" | "auto_start" | "allow_all_users" => &["true", "false"],
        _ => &[],
    }
}

pub(crate) fn rows(state: &ChannelsState) -> Vec<SlRow> {
    let w = &state.sl_wizard;
    if w.panel_mode {
        let mut rows = vec![
            SlRow::Action(SlAction::OpenWizard),
            SlRow::Action(SlAction::StartService),
            SlRow::Action(SlAction::StopService),
            SlRow::Action(SlAction::RestartService),
            SlRow::Action(SlAction::Upgrade),
            SlRow::Action(SlAction::Rollback),
            SlRow::Action(SlAction::TestConnection),
            SlRow::Action(SlAction::Refresh),
            SlRow::Action(SlAction::ToggleUninstall),
        ];
        if w.uninstall_open {
            rows.push(SlRow::Action(SlAction::ConfirmUninstall));
        }
        return rows;
    }
    let mut rows: Vec<SlRow> = (0..w.fields.len()).map(SlRow::Field).collect();
    match w.step {
        1 | 2 | 3 => {
            if w.step > 1 {
                rows.push(SlRow::Action(SlAction::Prev));
            } else {
                rows.push(SlRow::Action(SlAction::BackPanel));
            }
            rows.push(SlRow::Action(SlAction::Next));
        }
        4 => {
            rows.clear();
            let running = w.job.get("state").and_then(Value::as_str) == Some("running");
            if running {
                rows.push(SlRow::Action(SlAction::CancelJob));
            } else {
                rows.push(SlRow::Action(SlAction::Prev));
                rows.push(SlRow::Action(SlAction::Next));
            }
        }
        5 => {
            rows.push(SlRow::Action(SlAction::CopyPassword));
            rows.push(SlRow::Action(SlAction::Refresh));
            rows.push(SlRow::Action(SlAction::Next));
        }
        6 => {
            rows.push(SlRow::Action(SlAction::TestConnection));
            rows.push(SlRow::Action(SlAction::Prev));
            rows.push(SlRow::Action(SlAction::Next));
        }
        _ => {
            rows.push(SlRow::Action(SlAction::GotoChannels));
            rows.push(SlRow::Action(SlAction::BackPanel));
        }
    }
    rows
}

pub(crate) fn action_label(action: SlAction, state: &ChannelsState) -> String {
    match action {
        SlAction::Next => {
            if state.sl_wizard.step == 3 {
                "开始一键部署并继续 →".to_owned()
            } else {
                "下一步 →".to_owned()
            }
        }
        SlAction::Prev => "← 上一步".to_owned(),
        SlAction::CancelJob => "取消当前部署任务".to_owned(),
        SlAction::StartService => "启动 SnowLuma 服务".to_owned(),
        SlAction::StopService => "停止 SnowLuma 服务".to_owned(),
        SlAction::RestartService => "重启 SnowLuma 服务".to_owned(),
        SlAction::Upgrade => "检查并升级到最新版本".to_owned(),
        SlAction::Rollback => {
            let prev = state
                .deploy_status
                .get("previousVersion")
                .and_then(Value::as_str)
                .unwrap_or("无");
            format!("回滚到上一版本（当前可回滚：{prev}）")
        }
        SlAction::TestConnection => {
            if state.sl_wizard.testing {
                "正在测试 OneBot 连接…".to_owned()
            } else {
                "测试 OneBot 连接（get_login_info）".to_owned()
            }
        }
        SlAction::Refresh => "刷新状态与运行日志".to_owned(),
        SlAction::ToggleUninstall => {
            if state.sl_wizard.uninstall_open {
                "收起卸载选项".to_owned()
            } else {
                "卸载 SnowLuma…".to_owned()
            }
        }
        SlAction::ConfirmUninstall => "【确认执行卸载】".to_owned(),
        SlAction::OpenWizard => "进入完整 7 步图形化部署向导".to_owned(),
        SlAction::BackPanel => "返回部署管理面板".to_owned(),
        SlAction::GotoChannels => "返回渠道列表并查看新渠道".to_owned(),
        SlAction::CopyPassword => {
            let label = if state.sl_wizard.show_password {
                "隐藏初始密码并复制到剪贴板"
            } else {
                "显示初始密码并复制到剪贴板"
            };
            label.to_owned()
        }
    }
}

pub(crate) fn open_wizard(settings: &mut SettingsDialog, client: Option<&DaemonClient>, step: u8) {
    settings.channels.screen = ChannelsScreen::Deploy;
    let w = &mut settings.channels.sl_wizard;
    w.panel_mode = false;
    w.step = step.clamp(1, 7);
    w.cursor = 0;
    w.text_editing = false;
    w.notice = None;
    let prev_fields = std::mem::take(&mut w.fields);
    let status = settings.channels.deploy_status.clone();
    w.fields = build_fields_for_step(w.step, &status, &prev_fields, &w.field_cache);
    w.last_poll = None;
    refresh_background(settings, client, true);
}

pub(crate) fn open_panel(settings: &mut SettingsDialog, client: Option<&DaemonClient>) {
    settings.channels.screen = ChannelsScreen::Deploy;
    let w = &mut settings.channels.sl_wizard;
    w.panel_mode = true;
    w.cursor = 0;
    w.text_editing = false;
    w.uninstall_open = false;
    w.notice = None;
    w.last_poll = None;
    settings.channels.loading = true;
    refresh_background(settings, client, true);
}

pub(crate) fn initial_step1_fields(status: &Value) -> Vec<FormField> {
    build_fields_for_step(1, status, &[], &std::collections::HashMap::new())
}

pub(crate) fn apply_form_snapshot_to_next_step(state: &mut ChannelsState, next_step: u8) {
    let prev = state.sl_wizard.fields.clone();
    state.sl_wizard.step = next_step;
    state.sl_wizard.cursor = 0;
    state.sl_wizard.text_editing = false;
    let fields = build_fields_for_step(
        next_step,
        &state.deploy_status,
        &prev,
        &state.sl_wizard.field_cache,
    );
    state.sl_wizard.fields = fields;
}

pub(crate) fn validate_step(state: &ChannelsState, step: u8) -> Result<(), String> {
    let fields = &state.sl_wizard.fields;
    let port_ok = |key: &str| {
        let v = fv(fields, key).trim();
        v.is_empty() || v.parse::<u16>().is_ok()
    };
    if step <= 1 && (!port_ok("webui_port") || !port_ok("http_port") || !port_ok("ws_port")) {
        return Err("端口必须是 0~65535 的整数（0 表示自动选择）".to_owned());
    }
    if step == 2 {
        if !fbool(fields, "accept_eula") || !fbool(fields, "accept_privacy") {
            return Err(
                "请先阅读并同意 SnowLuma《最终用户许可协议》(EULA) 与《隐私政策》（选中该行按 ←→ 切换为 true）"
                    .to_owned(),
            );
        }
        let method = fv(fields, "method");
        let native_supported = state
            .deploy_status
            .pointer("/platform/nativeSupported")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if method == "native" && !native_supported && fv(fields, "local_package").trim().is_empty()
        {
            return Err(
                "当前平台暂不支持原生发行包下载；请选择 docker 部署方式或填写本地离线安装包路径"
                    .to_owned(),
            );
        }
    }
    if step == 3 {
        let cid = fv(fields, "channel_id").trim();
        if !blora_types::channels::valid_channel_id(cid) {
            return Err("渠道 ID 只能包含字母、数字、-、_（1~64 位）".to_owned());
        }
        let token = fv(fields, "token").trim();
        if !token.is_empty() && token.chars().count() < 16 {
            return Err("accessToken 长度至少 16 个字符（或留空自动生成）".to_owned());
        }
        if (fv(fields, "dm_policy") == "open" || fv(fields, "group_policy") == "open")
            && !fbool(fields, "allow_all_users")
        {
            return Err("策略设为 open 时必须将「允许所有人」设为 true".to_owned());
        }
    }
    Ok(())
}

pub(crate) fn build_install_body(state: &ChannelsState) -> Value {
    let w = &state.sl_wizard;
    let fields = &w.fields;
    let lookup = |key: &str| -> String {
        let direct = fv(fields, key);
        if !direct.trim().is_empty() {
            direct.to_owned()
        } else {
            w.field_cache.get(key).cloned().unwrap_or_default()
        }
    };
    let cached_u16 =
        |key: &str, default: u16| lookup(key).trim().parse::<u16>().ok().unwrap_or(default);
    let bool_v = |key: &str, default: bool| {
        let v = lookup(key);
        if v.trim().is_empty() {
            default
        } else {
            matches!(v.as_str(), "true" | "1" | "yes")
        }
    };
    let mode = {
        let m = lookup("snowluma_mode");
        if m.is_empty() {
            "websocket".to_owned()
        } else {
            m
        }
    };
    let opt_of = |key: &str| opt_str(&lookup(key));
    json!({
        "method": if lookup("method").is_empty() { "native".to_owned() } else { lookup("method") },
        "flavor": if lookup("flavor").is_empty() { "full".to_owned() } else { lookup("flavor") },
        "version": opt_of("version"),
        "mirror": opt_of("mirror"),
        "localPackage": opt_of("local_package"),
        "acceptEula": bool_v("accept_eula", false),
        "acceptPrivacy": bool_v("accept_privacy", false),
        "mode": mode,
        "token": opt_of("token"),
        "channelId": if lookup("channel_id").is_empty() { "snowluma-main".to_owned() } else { lookup("channel_id") },
        "channelName": opt_of("channel_name"),
        "workspace": opt_of("workspace"),
        "permissionMode": if lookup("permission_mode").is_empty() { "auto".to_owned() } else { lookup("permission_mode") },
        "dmPolicy": if lookup("dm_policy").is_empty() { "pairing".to_owned() } else { lookup("dm_policy") },
        "groupPolicy": if lookup("group_policy").is_empty() { "mention".to_owned() } else { lookup("group_policy") },
        "webhookBaseUrl": opt_of("webhook_base_url"),
        "webuiPassword": opt_of("webui_password"),
        "configPolicy": if lookup("config_policy").is_empty() { "overwrite".to_owned() } else { lookup("config_policy") },
        "autoStart": bool_v("auto_start", true),
        "allowAllUsers": bool_v("allow_all_users", false),
        "enableChannel": true,
        "webuiPort": cached_u16("webui_port", 5099),
        "httpPort": cached_u16("http_port", 3000),
        "wsPort": cached_u16("ws_port", 3001),
    })
}

fn cache_fields(state: &mut ChannelsState) {
    for f in &state.sl_wizard.fields {
        if !f.value.trim().is_empty() || f.key == "token" || f.key == "webui_password" {
            state
                .sl_wizard
                .field_cache
                .insert(f.key.clone(), f.value.clone());
        }
    }
}

pub(crate) fn refresh_background(
    settings: &mut SettingsDialog,
    client: Option<&DaemonClient>,
    logs: bool,
) {
    let Some(client) = require_client_ref(settings, client) else {
        return;
    };
    let dialog = &mut settings.channels;
    spawn_job(dialog, &client, JobKey::Deploy, move |client| {
        JobOutcome::DeployStatus(client.snowluma_deploy_status().map_err(|e| e.to_string()))
    });
    if logs {
        spawn_job(
            &mut settings.channels,
            &client,
            JobKey::DeployLogs,
            move |client| {
                JobOutcome::DeployLogs(client.snowluma_deploy_logs(40).map_err(|e| e.to_string()))
            },
        );
    }
}

fn require_client_ref(
    settings: &mut SettingsDialog,
    client: Option<&DaemonClient>,
) -> Option<crate::daemon_client::DaemonClient> {
    match client {
        Some(c) if c.supports("channels.manage") => Some(c.clone()),
        _ => {
            let msg = "需要连接支持渠道管理的 Blora daemon（请先启动 daemon）".to_owned();
            settings.channels.sl_wizard.notice = Some((msg.clone(), true));
            settings.channels.status = msg;
            None
        }
    }
}

fn submit_deploy(settings: &mut SettingsDialog, client: Option<&DaemonClient>, upgrade: bool) {
    let Some(client) = require_client_ref(settings, client) else {
        return;
    };
    cache_fields(&mut settings.channels);
    let body = if upgrade {
        let mirror = settings
            .channels
            .sl_wizard
            .field_cache
            .get("mirror")
            .cloned();
        json!({ "version": null, "mirror": mirror })
    } else {
        build_install_body(&settings.channels)
    };
    let dialog = &mut settings.channels;
    dialog.sl_wizard.panel_mode = false;
    dialog.sl_wizard.step = 4;
    dialog.sl_wizard.cursor = 0;
    dialog.sl_wizard.text_editing = false;
    dialog.sl_wizard.notice = None;
    dialog.sl_wizard.job = json!({
        "id": "", "state": "running", "stage": "prepare", "progress": 1,
        "message": "正在提交部署任务…"
    });
    dialog.status = "正在提交 SnowLuma 部署任务…".to_owned();
    dialog.sl_wizard.last_poll = None;
    spawn_job(dialog, &client, JobKey::DeployJob, move |client| {
        let res = if upgrade {
            client.snowluma_deploy_action("upgrade", &body)
        } else {
            client.snowluma_deploy_install(&body)
        };
        JobOutcome::DeployJob {
            result: res.map_err(|e| e.to_string()),
            submit: true,
        }
    });
}

fn execute_action(
    settings: &mut SettingsDialog,
    action: SlAction,
    client: Option<&DaemonClient>,
    status: &mut String,
) {
    // Operate directly on settings.channels to avoid overlapping &mut SettingsDialog borrows.
    match action {
        SlAction::Next => {
            let step = settings.channels.sl_wizard.step;
            if step == 3 {
                if let Err(err) = validate_step(&settings.channels, 3) {
                    settings.channels.sl_wizard.notice = Some((err.clone(), true));
                    settings.channels.status = err.clone();
                    *status = err;
                    return;
                }
                submit_deploy(settings, client, false);
                return;
            }
            if step <= 3
                && let Err(err) = validate_step(&settings.channels, step)
            {
                settings.channels.sl_wizard.notice = Some((err.clone(), true));
                settings.channels.status = err.clone();
                *status = err;
                return;
            }
            let next = (step + 1).min(7);
            apply_form_snapshot_to_next_step(&mut settings.channels, next);
            cache_fields(&mut settings.channels);
            settings.channels.sl_wizard.notice = None;
            if next == 5 || next == 6 {
                refresh_background(settings, client, true);
            }
            settings.channels.status =
                format!("第 {next}/7 步 · {}", STEP_TITLES[(next - 1) as usize]);
            *status = settings.channels.status.clone();
        }
        SlAction::Prev => {
            let step = settings.channels.sl_wizard.step;
            if step == 4 {
                let running = settings
                    .channels
                    .sl_wizard
                    .job
                    .get("state")
                    .and_then(Value::as_str)
                    == Some("running");
                if running {
                    settings.channels.sl_wizard.notice = Some((
                        "任务进行中，请先「取消当前部署任务」后再返回".to_owned(),
                        true,
                    ));
                    settings.channels.status = "任务进行中，请先取消任务".to_owned();
                    *status = settings.channels.status.clone();
                    return;
                }
            }
            cache_fields(&mut settings.channels);
            if step > 1 {
                apply_form_snapshot_to_next_step(&mut settings.channels, step - 1);
                settings.channels.sl_wizard.notice = None;
            }
            settings.channels.status = format!(
                "第 {} 步 · {}",
                settings.channels.sl_wizard.step,
                STEP_TITLES[(settings.channels.sl_wizard.step - 1) as usize]
            );
            *status = settings.channels.status.clone();
        }
        SlAction::CancelJob => {
            let id = settings
                .channels
                .sl_wizard
                .job
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if let Some(client) = require_client_ref(settings, client) {
                spawn_job(
                    &mut settings.channels,
                    &client,
                    JobKey::DeployJob,
                    move |client| JobOutcome::DeployJob {
                        result: client
                            .snowluma_deploy_action("cancel", &json!({ "jobId": id }))
                            .map_err(|e| e.to_string()),
                        submit: false,
                    },
                );
                settings.channels.status = "已请求取消当前部署任务…".to_owned();
            }
            *status = settings.channels.status.clone();
        }
        SlAction::StartService | SlAction::StopService | SlAction::RestartService => {
            let verb = match action {
                SlAction::StartService => "start",
                SlAction::StopService => "stop",
                _ => "restart",
            };
            if let Some(client) = require_client_ref(settings, client) {
                let verb_s = verb.to_owned();
                spawn_job(
                    &mut settings.channels,
                    &client,
                    JobKey::DeployJob,
                    move |client| JobOutcome::DeployJob {
                        result: client
                            .snowluma_deploy_action(&verb_s, &json!({}))
                            .map_err(|e| e.to_string()),
                        submit: false,
                    },
                );
                settings.channels.status = format!("正在执行 {verb}…");
            }
            *status = settings.channels.status.clone();
        }
        SlAction::Upgrade => {
            submit_deploy(settings, client, true);
        }
        SlAction::Rollback => {
            if let Some(client) = require_client_ref(settings, client) {
                settings.channels.status = "正在回滚到上一版本…".to_owned();
                spawn_job(
                    &mut settings.channels,
                    &client,
                    JobKey::DeployJob,
                    move |client| JobOutcome::DeployJob {
                        result: client
                            .snowluma_deploy_action("rollback", &json!({}))
                            .map_err(|e| e.to_string()),
                        submit: false,
                    },
                );
            }
            *status = settings.channels.status.clone();
        }
        SlAction::TestConnection => {
            if settings.channels.sl_wizard.testing {
                return;
            }
            if let Some(client) = require_client_ref(settings, client) {
                settings.channels.sl_wizard.testing = true;
                settings.channels.status = "正在测试 OneBot 连接…".to_owned();
                spawn_job(
                    &mut settings.channels,
                    &client,
                    JobKey::DeployTest,
                    move |client| {
                        JobOutcome::DeployTest(
                            client
                                .snowluma_deploy_action("test", &json!({}))
                                .map_err(|e| e.to_string()),
                        )
                    },
                );
            }
            *status = settings.channels.status.clone();
        }
        SlAction::Refresh => {
            settings.channels.status = "正在刷新 SnowLuma 状态与日志…".to_owned();
            refresh_background(settings, client, true);
            *status = settings.channels.status.clone();
        }
        SlAction::ToggleUninstall => {
            let open = &mut settings.channels.sl_wizard.uninstall_open;
            *open = !*open;
            settings.channels.sl_wizard.cursor = 0;
        }
        SlAction::ConfirmUninstall => {
            if let Some(client) = require_client_ref(settings, client) {
                let remove_channel = settings.channels.sl_wizard.uninstall_remove_channel;
                settings.channels.sl_wizard.uninstall_open = false;
                settings.channels.status = "正在卸载 SnowLuma…".to_owned();
                spawn_job(
                    &mut settings.channels,
                    &client,
                    JobKey::DeployJob,
                    move |client| JobOutcome::DeployJob {
                        result: client
                            .snowluma_deploy_action(
                                "uninstall",
                                &json!({
                                    "purgeData": false,
                                    "removeChannel": remove_channel,
                                    "deleteRuntime": true,
                                }),
                            )
                            .map_err(|e| e.to_string()),
                        submit: false,
                    },
                );
            }
            *status = settings.channels.status.clone();
        }
        SlAction::OpenWizard => {
            open_wizard(settings, client, 1);
        }
        SlAction::BackPanel => {
            open_panel(settings, client);
        }
        SlAction::GotoChannels => {
            let d = &mut settings.channels;
            d.screen = ChannelsScreen::List;
            d.sl_wizard.panel_mode = true;
            d.sl_wizard.text_editing = false;
            d.status = "SnowLuma 向导已完成，可在列表查看渠道连接状态".to_owned();
            d.request_list_refresh();
            *status = d.status.clone();
        }
        SlAction::CopyPassword => {
            let d = &mut settings.channels;
            d.sl_wizard.show_password = !d.sl_wizard.show_password;
            let pwd = d
                .deploy_status
                .get("webuiPassword")
                .and_then(Value::as_str)
                .unwrap_or("");
            let msg = if pwd.is_empty() {
                "暂无 WebUI 初始密码信息".to_owned()
            } else if d.sl_wizard.show_password {
                format!("WebUI 密码已显示；{}", crate::copy_text_to_clipboard(pwd))
            } else {
                "WebUI 密码已隐藏".to_owned()
            };
            d.status = msg.clone();
            *status = msg;
        }
    }
}

pub(crate) fn handle_deploy_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> ChannelsInputOutcome {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if settings.channels.sl_wizard.text_editing {
        let w = &mut settings.channels.sl_wizard;
        let idx = w.cursor.min(w.fields.len().saturating_sub(1));
        match key.code {
            KeyCode::Enter | KeyCode::Esc => {
                w.text_editing = false;
                cache_fields(&mut settings.channels);
            }
            KeyCode::Backspace => {
                if let Some(f) = w.fields.get_mut(idx) {
                    f.value.pop();
                }
            }
            KeyCode::Char('v' | 'V') if ctrl => {
                if let Some(text) = crate::read_clipboard_text()
                    && let Some(f) = w.fields.get_mut(idx)
                {
                    for ch in text.chars() {
                        if ch != '\n' && ch != '\r' {
                            f.value.push(ch);
                        }
                    }
                }
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(f) = w.fields.get_mut(idx) {
                    f.value.push(ch);
                }
            }
            _ => {}
        }
        settings.channels.status = "输入中 · Enter/Esc 确认输入".to_owned();
        *status = settings.channels.status.clone();
        return ChannelsInputOutcome::Consumed;
    }

    let panel = settings.channels.sl_wizard.panel_mode;
    let rows_list = rows(&settings.channels);
    let cur = settings
        .channels
        .sl_wizard
        .cursor
        .min(rows_list.len().saturating_sub(1));
    settings.channels.sl_wizard.cursor = cur;

    match key.code {
        KeyCode::Up => {
            settings.channels.sl_wizard.cursor = cur.saturating_sub(1);
        }
        KeyCode::Down => {
            settings.channels.sl_wizard.cursor = (cur + 1).min(rows_list.len().saturating_sub(1));
        }
        KeyCode::Left | KeyCode::Right => {
            let forward = key.code == KeyCode::Right;
            if let Some(SlRow::Field(fi)) = rows_list.get(cur).copied() {
                if let Some(f) = settings.channels.sl_wizard.fields.get_mut(fi) {
                    cycle_field(f, forward);
                    cache_fields(&mut settings.channels);
                }
            }
        }
        KeyCode::Enter => match rows_list.get(cur).copied() {
            Some(SlRow::Field(fi)) => {
                let w = &mut settings.channels.sl_wizard;
                if let Some(f) = w.fields.get_mut(fi) {
                    if choices_for_key(&f.key).is_empty() {
                        w.text_editing = true;
                        settings.channels.status = format!("正在编辑 {}：Enter 确认", f.label);
                        *status = settings.channels.status.clone();
                    } else {
                        cycle_field(f, true);
                        cache_fields(&mut settings.channels);
                    }
                }
            }
            Some(SlRow::Action(action)) => {
                execute_action(settings, action, client, status);
            }
            None => {}
        },
        KeyCode::Esc => {
            if settings.channels.sl_wizard.panel_mode {
                if settings.channels.sl_wizard.uninstall_open {
                    settings.channels.sl_wizard.uninstall_open = false;
                    return ChannelsInputOutcome::Consumed;
                }
                return step_back(&mut settings.channels);
            } else {
                let step = settings.channels.sl_wizard.step;
                if step == 1 {
                    open_panel(settings, client);
                } else {
                    execute_action(settings, SlAction::Prev, client, status);
                }
            }
        }
        _ if plain_char(key, 'n') && !panel => {
            execute_action(settings, SlAction::Next, settings_client(client), status)
        }
        _ if plain_char(key, 'r') => execute_action(settings, SlAction::Refresh, client, status),
        _ if plain_char(key, 'u') && panel => {
            execute_action(settings, SlAction::ToggleUninstall, client, status)
        }
        _ if plain_char(key, 'p') => {
            execute_action(settings, SlAction::CopyPassword, client, status)
        }
        _ if plain_char(key, 't') => {
            execute_action(settings, SlAction::TestConnection, client, status)
        }
        _ => {}
    }
    ChannelsInputOutcome::Consumed
}

fn settings_client<'a>(
    c: Option<&'a crate::daemon_client::DaemonClient>,
) -> Option<&'a crate::daemon_client::DaemonClient> {
    c
}

fn cycle_field(field: &mut FormField, forward: bool) {
    let opts = choices_for_key(&field.key);
    if opts.is_empty() {
        return;
    }
    let idx = opts
        .iter()
        .position(|o| *o == field.value.trim())
        .unwrap_or(0);
    let next = if forward {
        (idx + 1) % opts.len()
    } else {
        (idx + opts.len() - 1) % opts.len()
    };
    field.value = opts[next].to_owned();
}

pub(crate) fn paste_text(dialog: &mut ChannelsState, text: &str) {
    let w = &mut dialog.sl_wizard;
    w.text_editing = true;
    let idx = w.cursor.min(w.fields.len().saturating_sub(1));
    if let Some(f) = w.fields.get_mut(idx)
        && choices_for_key(&f.key).is_empty()
    {
        for ch in text.chars() {
            if ch != '\r' && ch != '\n' {
                f.value.push(ch);
            }
        }
    }
}

pub(crate) fn handle_pointer_row(
    settings: &mut SettingsDialog,
    index: usize,
    client: Option<&DaemonClient>,
    status: &mut String,
) {
    let rows_list = rows(&settings.channels);
    let Some(row) = rows_list.get(index).copied() else {
        return;
    };
    let already = settings.channels.sl_wizard.cursor == index;
    settings.channels.sl_wizard.cursor = index;
    match row {
        SlRow::Action(action) => execute_action(settings, action, client, status),
        SlRow::Field(fi) => {
            let w = &mut settings.channels.sl_wizard;
            if let Some(f) = w.fields.get_mut(fi) {
                if choices_for_key(&f.key).is_empty() {
                    if already {
                        w.text_editing = true;
                    } else {
                        w.text_editing = true;
                    }
                } else {
                    cycle_field(f, true);
                    cache_fields(&mut settings.channels);
                }
            }
        }
    }
    *status = settings.channels.status.clone();
}

pub(crate) fn apply_job_outcome(dialog: &mut ChannelsState, outcome: &JobOutcome) -> bool {
    match outcome {
        JobOutcome::DeployStatus(result) => {
            dialog.loading = false;
            if let Ok(value) = result {
                let was_step = dialog.sl_wizard.step;
                dialog.deploy_status = value.clone();
                if dialog.sl_wizard.panel_mode
                    && value.get("installed").and_then(Value::as_bool) != Some(true)
                    && was_step == 1
                {
                    // Keep cursor bounded in panel.
                    dialog.sl_wizard.cursor = dialog.sl_wizard.cursor.min(8);
                }
            }
            true
        }
        JobOutcome::DeployLogs(result) => {
            if let Ok(value) = result {
                dialog.sl_wizard.logs = value
                    .get("lines")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
            }
            dialog.screen == ChannelsScreen::Deploy
        }
        JobOutcome::DeployJob { result, submit } => {
            dialog.busy = false;
            match result {
                Ok(value) => {
                    let is_job = value
                        .get("state")
                        .and_then(Value::as_str)
                        .is_some_and(|s| matches!(s, "running" | "completed" | "failed"))
                        && (*submit || value.get("id").is_some() || value.get("stage").is_some());
                    if is_job {
                        let state_str = value.get("state").and_then(Value::as_str).unwrap_or("");
                        dialog.sl_wizard.job = value.clone();
                        if state_str == "completed" {
                            if let Some(pwd) = value
                                .pointer("/detail/webuiPassword")
                                .and_then(Value::as_str)
                            {
                                if let Some(obj) = dialog.deploy_status.as_object_mut() {
                                    obj.insert("webuiPassword".to_owned(), json!(pwd));
                                }
                            }
                            if dialog.sl_wizard.step == 4 {
                                apply_form_snapshot_to_next_step(dialog, 5);
                            }
                            dialog.status = value
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("SnowLuma 部署完成")
                                .to_owned();
                            dialog.sl_wizard.last_poll = None;
                        } else if state_str == "failed" {
                            let msg = value
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("部署失败")
                                .to_owned();
                            dialog.sl_wizard.notice = Some((msg.clone(), true));
                            dialog.status = msg;
                        } else {
                            dialog.status = format!(
                                "{} · {}%",
                                value
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("部署中"),
                                value.get("progress").and_then(Value::as_u64).unwrap_or(0)
                            );
                        }
                        return true;
                    }
                    if dialog.sl_wizard.panel_mode || value.get("channelId").is_some() {
                        dialog.status = value
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("操作已完成")
                            .to_owned();
                    } else {
                        dialog.status = "操作已完成".to_owned();
                    }
                    dialog.sl_wizard.last_poll = None;
                    true
                }
                Err(err) => {
                    dialog.sl_wizard.job["state"] = json!("failed");
                    dialog.sl_wizard.notice = Some((err.clone(), true));
                    dialog.status = err.clone();
                    true
                }
            }
        }
        JobOutcome::DeployTest(result) => {
            dialog.sl_wizard.testing = false;
            match result {
                Ok(v) => {
                    let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                    let hint = v
                        .get("hint")
                        .and_then(Value::as_str)
                        .unwrap_or(if ok {
                            "连接成功"
                        } else {
                            "连接未就绪"
                        })
                        .to_owned();
                    dialog.sl_wizard.notice = Some((hint.clone(), !ok));
                    dialog.sl_wizard.test_result = v.clone();
                    dialog.status = hint;
                }
                Err(err) => {
                    dialog.sl_wizard.notice = Some((err.clone(), true));
                    dialog.status = err.clone();
                }
            }
            true
        }
        _ => false,
    }
}

pub(crate) fn service_tick(
    dialog: &mut ChannelsState,
    client: &crate::daemon_client::DaemonClient,
) {
    if dialog.screen != ChannelsScreen::Deploy {
        return;
    }
    let now = Instant::now();
    let running_job = dialog.sl_wizard.job.get("state").and_then(Value::as_str) == Some("running");
    let job_id = dialog
        .sl_wizard
        .job
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let poll_interval = if running_job { 1 } else { 3 };
    let due = dialog
        .sl_wizard
        .last_poll
        .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(poll_interval));
    if !due {
        return;
    }
    dialog.sl_wizard.last_poll = Some(now);

    if running_job && !job_id.is_empty() {
        let c1 = client.clone();
        let id1 = job_id.clone();
        spawn_job(dialog, &client.clone(), JobKey::DeployJob, move |_| {
            JobOutcome::DeployJob {
                result: c1.snowluma_deploy_job(&id1).map_err(|e| e.to_string()),
                submit: false,
            }
        });
        spawn_job(dialog, client, JobKey::DeployLogs, |client| {
            JobOutcome::DeployLogs(client.snowluma_deploy_logs(40).map_err(|e| e.to_string()))
        });
    } else {
        let need_status = dialog.sl_wizard.panel_mode || dialog.sl_wizard.step >= 4;
        if need_status {
            let c = client.clone();
            spawn_job(dialog, client, JobKey::Deploy, move |_| {
                JobOutcome::DeployStatus(c.snowluma_deploy_status().map_err(|e| e.to_string()))
            });
        }
        if dialog.sl_wizard.step == 5 || dialog.sl_wizard.panel_mode {
            let c2 = client.clone();
            spawn_job(dialog, &c2.clone(), JobKey::DeployLogs, move |_| {
                JobOutcome::DeployLogs(c2.snowluma_deploy_logs(40).map_err(|e| e.to_string()))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels_wizard::ChannelsScreen;
    use crate::theme::Theme;
    use crate::view::HitMap;
    use ratatui::{Terminal, backend::TestBackend};

    fn render_sl_text(settings: &SettingsDialog, tick: u64) -> String {
        let theme = Theme::dark();
        let mut terminal = Terminal::new(TestBackend::new(130, 44)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|frame| {
                crate::view::render_channels_settings(
                    frame,
                    frame.area(),
                    &settings.channels,
                    None,
                    &theme,
                    tick,
                    &mut hits,
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                if let Some(cell) = buf.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn snowluma_seven_step_wizard_guards_steps_and_builds_payload() {
        let mut settings = SettingsDialog::default();
        settings.page = crate::settings::CHANNELS_SETTINGS_PAGE;
        settings.channels.screen = ChannelsScreen::Deploy;
        settings.channels.deploy_status = serde_json::json!({
            "installed": false, "running": false,
            "platform": { "os": "linux", "arch": "x86_64", "nativeSupported": true },
            "node": { "available": true, "version": "v24.22.1" },
            "docker": { "available": true },
            "webuiPort": 5099, "httpPort": 3000, "wsPort": 3001,
            "webuiUrl": "http://127.0.0.1:5099",
            "webuiPassword": "BaAbcdefgh123#xyz",
        });

        // Open step 1 and set custom ports.
        open_wizard(&mut settings, None, 1);
        settings.channels.sl_wizard.fields[0].value = "15200".to_owned();
        settings.channels.sl_wizard.fields[1].value = "13200".to_owned();
        settings.channels.sl_wizard.fields[2].value = "13001".to_owned();

        let mut status = String::new();
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        // Enter on field toggles editing; confirm it.
        assert!(settings.channels.sl_wizard.text_editing);
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert!(!settings.channels.sl_wizard.text_editing);

        // Advance via action Next by placing cursor on action row.
        let next_idx = rows(&settings.channels)
            .iter()
            .position(|r| matches!(r, SlRow::Action(SlAction::Next)))
            .unwrap();
        settings.channels.sl_wizard.cursor = next_idx;
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.sl_wizard.step, 2);

        // Without consent, Next is blocked with notice.
        let next_idx = rows(&settings.channels)
            .iter()
            .position(|r| matches!(r, SlRow::Action(SlAction::Next)))
            .unwrap();
        settings.channels.sl_wizard.cursor = next_idx;
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.sl_wizard.step, 2);
        assert!(settings.channels.sl_wizard.notice.is_some());

        // Enable EULA and privacy via ←→.
        let eula_idx = settings
            .channels
            .sl_wizard
            .fields
            .iter()
            .position(|f| f.key == "accept_eula")
            .unwrap();
        let privacy_idx = settings
            .channels
            .sl_wizard
            .fields
            .iter()
            .position(|f| f.key == "accept_privacy")
            .unwrap();
        settings.channels.sl_wizard.cursor = eula_idx;
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
            None,
            &mut status,
        );
        settings.channels.sl_wizard.cursor = privacy_idx;
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
            None,
            &mut status,
        );

        // Advance to step 3.
        settings.channels.sl_wizard.cursor = rows(&settings.channels)
            .iter()
            .position(|r| matches!(r, SlRow::Action(SlAction::Next)))
            .unwrap();
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.sl_wizard.step, 3);

        // Set mode=http-webhook and channel ID.
        let mode_idx = settings
            .channels
            .sl_wizard
            .fields
            .iter()
            .position(|f| f.key == "snowluma_mode")
            .unwrap();
        settings.channels.sl_wizard.fields[mode_idx].value = "http-webhook".to_owned();
        let cid_idx = settings
            .channels
            .sl_wizard
            .fields
            .iter()
            .position(|f| f.key == "channel_id")
            .unwrap();
        settings.channels.sl_wizard.fields[cid_idx].value = "tui-sl-e2e".to_owned();
        cache_fields(&mut settings.channels);

        let body = build_install_body(&settings.channels);
        assert_eq!(body["mode"], "http-webhook");
        assert_eq!(body["channelId"], "tui-sl-e2e");
        assert_eq!(body["webuiPort"], 15200);
        assert_eq!(body["httpPort"], 13200);
        assert_eq!(body["wsPort"], 13001);
        assert_eq!(body["acceptEula"], true);
        assert_eq!(body["acceptPrivacy"], true);

        // Simulate job submitted then completed -> step 4 advances automatically to step 5.
        let dialog = &mut settings.channels;
        dialog.sl_wizard.job = json!({ "id": "job-1", "state": "running", "progress": 45, "stage": "extracting", "message": "解压中" });
        dialog.sl_wizard.step = 4;
        apply_job_outcome(
            dialog,
            &JobOutcome::DeployJob {
                result: Ok(json!({
                    "id": "job-1", "state": "completed", "progress": 100,
                    "message": "SnowLuma 部署完成",
                    "detail": { "webuiPassword": "BaAbcdefgh123#xyz" }
                })),
                submit: false,
            },
        );
        assert_eq!(dialog.sl_wizard.step, 5);
        assert_eq!(dialog.deploy_status["webuiPassword"], "BaAbcdefgh123#xyz");

        // Step 6 & 7 & panel render checks with star spinner and zero braille.
        for step in 1u8..=7 {
            let status_for_fields = settings.channels.deploy_status.clone();
            let cache = settings.channels.sl_wizard.field_cache.clone();
            let fields = build_fields_for_step(step, &status_for_fields, &[], &cache);
            let dialog = &mut settings.channels;
            dialog.sl_wizard.panel_mode = false;
            dialog.sl_wizard.step = step;
            dialog.sl_wizard.fields = fields;
            dialog.sl_wizard.job = if step == 7 {
                json!({"state": "completed", "progress": 100})
            } else {
                json!({ "state": "running", "progress": 30, "message": "下载中", "stage": "downloading" })
            };
            let rendered = render_sl_text(&settings, 3);
            assert!(
                !rendered.contains('⠋') && !rendered.contains('⣿'),
                "step {step} has no braille"
            );
        }
        open_panel(&mut settings, None);
        let rendered_panel = render_sl_text(&settings, 4);
        assert!(rendered_panel.contains("SnowLuma"));
    }

    #[test]
    fn snowluma_entry_from_add_platform_opens_wizard_and_panel() {
        use crate::channels_wizard::{ChannelsRow, handle_channels_key, handle_channels_pointer};
        use crate::view::Hit;
        let mut settings = SettingsDialog::default();
        settings.page = crate::settings::CHANNELS_SETTINGS_PAGE;
        settings.channels.initialized = true;
        let mut status = String::new();

        // List -> press 'a' -> AddPlatform (SnowLuma index = 5).
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::AddPlatform);
        settings.channels.platform_cursor = 5;
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::SnowlumaMode);

        // Press Enter on first option (full deploy wizard).
        settings.channels.platform_cursor = 0;
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::Deploy);
        assert!(!settings.channels.sl_wizard.panel_mode);
        assert_eq!(settings.channels.sl_wizard.step, 1);

        // Mouse click on first field enters text editing.
        handle_pointer_row(&mut settings, 0, None, &mut status);
        assert!(settings.channels.sl_wizard.text_editing);
        paste_text(&mut settings.channels, "15099");
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert!(!settings.channels.sl_wizard.text_editing);

        // Esc returns to management panel.
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert!(settings.channels.sl_wizard.panel_mode);

        // Toggle uninstall section via action list.
        let toggle_idx = rows(&settings.channels)
            .iter()
            .position(|r| matches!(r, SlRow::Action(SlAction::ToggleUninstall)))
            .unwrap();
        settings.channels.sl_wizard.cursor = toggle_idx;
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert!(settings.channels.sl_wizard.uninstall_open);

        // Esc closes uninstall, next Esc returns to channel list.
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert!(!settings.channels.sl_wizard.uninstall_open);
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::List);

        let _ = (
            handle_channels_pointer,
            Hit::SettingsTab,
            ChannelsRow::Quick,
        );
    }
}
