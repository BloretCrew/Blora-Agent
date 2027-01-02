// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! SnowLuma 一键部署向导（3 步）与部署管理面板（嵌入 `/settings` 渠道分页）。
//!
//! 简化后的流程：
//! 1 安装设置（默认仅连接模式 + 许可协议两项，其余收入「高级选项」）→ 2 下载安装（自动轮询进度）
//! → 3 接入完成（合并原 WebUI 就绪、QQ 接入指引与完成页）。
//! 所有后台网络请求通过 `channels_wizard` 任务队列在非 UI 线程执行；加载动画统一使用星动画。

use crate::channels_wizard::{
    ChannelsInputOutcome, ChannelsScreen, ChannelsState, FormField, JobKey, JobOutcome, plain_char,
    spawn_job, step_back,
};
use crate::daemon_client::DaemonClient;
use crate::view::SettingsDialog;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub(crate) const STEP_TITLES: [&str; 3] = ["安装设置", "下载安装", "接入完成"];
pub(crate) const LAST_STEP: u8 = 3;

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
    OpenWebui,
    ToggleManage,
    BackPanel,
    BackToModes,
    GotoChannels,
    CopyPassword,
    CopyWebuiUrl,
    ToggleAdvanced,
    ShowQqQr,
    ToggleStatusCommand,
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
    pub advanced_expanded: bool,
    pub manage_open: bool,
    pub show_password: bool,
    pub job: Value,
    pub logs: Vec<String>,
    pub test_result: Value,
    pub testing: bool,
    pub uninstall_open: bool,
    pub uninstall_remove_channel: bool,
    pub show_full_qr: bool,
    pub notice: Option<(String, bool)>, // (text, is_error)
    pub last_poll: Option<Instant>,
    pub default_mode: String,
    pub field_cache: HashMap<String, String>,
}

impl Default for SlWizardState {
    fn default() -> Self {
        Self {
            step: 1,
            cursor: 0,
            panel_mode: true,
            text_editing: false,
            fields: Vec::new(),
            advanced_expanded: false,
            manage_open: false,
            show_password: false,
            job: Value::Null,
            logs: Vec::new(),
            test_result: Value::Null,
            testing: false,
            uninstall_open: false,
            uninstall_remove_channel: true,
            show_full_qr: false,
            notice: None,
            last_poll: None,
            default_mode: "websocket".to_owned(),
            field_cache: HashMap::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn field(
    key: &str,
    label: &str,
    value: impl Into<String>,
    secret: bool,
    advanced: bool,
    hint: &str,
) -> FormField {
    FormField {
        key: key.to_owned(),
        label: label.to_owned(),
        value: value.into(),
        secret,
        advanced,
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

fn default_method(status: &Value) -> &'static str {
    let native_ok = status
        .pointer("/platform/nativeSupported")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let docker_ok = status
        .pointer("/docker/available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if native_ok {
        "native"
    } else if docker_ok {
        "docker"
    } else {
        "native"
    }
}

fn build_fields_for_step(
    step: u8,
    status: &Value,
    prev: &[FormField],
    cache: &HashMap<String, String>,
) -> Vec<FormField> {
    if step != 1 {
        return Vec::new();
    }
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
    let method_default = default_method(status);
    vec![
        // 常用项：默认界面只展示这两项
        field(
            "snowluma_mode",
            "连接模式",
            keep("snowluma_mode", &status_str("mode", "websocket")),
            false,
            false,
            "正向 WebSocket（推荐）/ 反向 WS / HTTP+SSE / HTTP 上报（←→ 切换）",
        ),
        field(
            "accept_consent",
            "许可协议",
            keep("accept_consent", "false"),
            false,
            false,
            "同意 SnowLuma《最终用户许可协议》与《隐私政策》（Enter 或 Space 切换）",
        ),
        // 高级项：默认收起
        field(
            "method",
            "部署方式",
            keep("method", method_default),
            false,
            true,
            "native 原生发行包（推荐）/ docker 容器（←→ 切换）",
        ),
        field(
            "flavor",
            "发行版",
            keep("flavor", &status_str("flavor", "full")),
            false,
            true,
            "full 完整版（推荐）/ lite 轻量版（需本机 Node 24.22.1+ 或 26.12.1+）",
        ),
        field(
            "webui_port",
            "WebUI 端口",
            keep("webui_port", &status_u16("webuiPort", 5099)),
            false,
            true,
            "默认 5099，仅绑定 127.0.0.1；被占用时自动换用空闲端口",
        ),
        field(
            "http_port",
            "HTTP 端口",
            keep("http_port", &status_u16("httpPort", 3000)),
            false,
            true,
            "http-sse / http-webhook 模式使用，默认 3000",
        ),
        field(
            "ws_port",
            "WebSocket 端口",
            keep("ws_port", &status_u16("wsPort", 3001)),
            false,
            true,
            "websocket 模式使用，默认 3001",
        ),
        field(
            "token",
            "accessToken",
            keep("token", ""),
            true,
            true,
            "留空自动生成高强度令牌（至少 16 字符）",
        ),
        field(
            "channel_id",
            "渠道 ID",
            keep("channel_id", &status_str("channelId", "snowluma-main")),
            false,
            true,
            "字母/数字/-/_，创建 Blora 渠道 ID",
        ),
        field(
            "channel_name",
            "渠道名称",
            keep("channel_name", ""),
            false,
            true,
            "可选，方便在渠道列表辨认",
        ),
        field(
            "version",
            "版本号",
            keep("version", ""),
            false,
            true,
            "留空自动获取最新正式版，如 2.4.2",
        ),
        field(
            "mirror",
            "GitHub 镜像",
            keep("mirror", ""),
            false,
            true,
            "可选加速前缀，留空直连 GitHub",
        ),
        field(
            "github_repo",
            "GitHub 仓库",
            keep("github_repo", ""),
            false,
            true,
            "默认 TomyJan/SnowLuma（原主仓库已停更下线），一般无需修改",
        ),
        field(
            "local_package",
            "离线安装包",
            keep("local_package", ""),
            false,
            true,
            "本机 .tar.gz / .zip 路径；填后跳过在线下载",
        ),
        field(
            "webhook_base_url",
            "回调地址",
            keep("webhook_base_url", ""),
            false,
            true,
            "反向 WS / HTTP 上报跨机时填 Blora 可达地址前缀",
        ),
        field(
            "workspace",
            "工作区",
            keep("workspace", ""),
            false,
            true,
            "留空使用 daemon 默认工作区",
        ),
        field(
            "permission_mode",
            "权限模式",
            keep("permission_mode", "auto"),
            false,
            true,
            "工具审批策略（←→ 切换）",
        ),
        field(
            "dm_policy",
            "私聊策略",
            keep("dm_policy", "pairing"),
            false,
            true,
            "pairing 配对审批（推荐）",
        ),
        field(
            "group_policy",
            "群聊策略",
            keep("group_policy", "mention"),
            false,
            true,
            "mention 群成员 @ 机器人即可对话",
        ),
        field(
            "allow_all_users",
            "允许所有人",
            keep("allow_all_users", "false"),
            false,
            true,
            "策略为 open 时必须开启",
        ),
        field(
            "webui_password",
            "WebUI 密码",
            keep("webui_password", ""),
            true,
            true,
            "留空自动生成初始密码",
        ),
        field(
            "config_policy",
            "配置策略",
            keep("config_policy", "overwrite"),
            false,
            true,
            "overwrite 备份覆盖 / merge 合并 / skip 跳过",
        ),
        field(
            "auto_start",
            "自动拉起",
            keep("auto_start", "true"),
            false,
            true,
            "随 Blora daemon 启动自动启动 SnowLuma",
        ),
        field(
            "status_command_enabled",
            "#sl 状态回复",
            keep(
                "status_command_enabled",
                if status
                    .get("statusCommandEnabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                {
                    "true"
                } else {
                    "false"
                },
            ),
            false,
            true,
            "允许回复 #sl 状态查询（true 开启 / false 关闭）",
        ),
    ]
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
        "accept_consent" | "auto_start" | "allow_all_users" | "status_command_enabled" => {
            &["true", "false"]
        }
        _ => &[],
    }
}

pub(crate) fn rows(state: &ChannelsState) -> Vec<SlRow> {
    let w = &state.sl_wizard;
    if w.panel_mode {
        let mut rows = vec![
            SlRow::Action(SlAction::ShowQqQr),
            SlRow::Action(SlAction::OpenWebui),
            SlRow::Action(SlAction::TestConnection),
            SlRow::Action(SlAction::ToggleStatusCommand),
            SlRow::Action(SlAction::Refresh),
            SlRow::Action(SlAction::ToggleManage),
        ];
        if w.manage_open {
            rows.push(SlRow::Action(SlAction::StartService));
            rows.push(SlRow::Action(SlAction::StopService));
            rows.push(SlRow::Action(SlAction::RestartService));
            rows.push(SlRow::Action(SlAction::OpenWizard));
            rows.push(SlRow::Action(SlAction::Upgrade));
            if state
                .deploy_status
                .get("previousVersion")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                rows.push(SlRow::Action(SlAction::Rollback));
            }
            rows.push(SlRow::Action(SlAction::CopyWebuiUrl));
            rows.push(SlRow::Action(SlAction::CopyPassword));
            rows.push(SlRow::Action(SlAction::ToggleUninstall));
            if w.uninstall_open {
                rows.push(SlRow::Action(SlAction::ConfirmUninstall));
            }
        }
        return rows;
    }
    match w.step {
        1 => {
            let mut rows: Vec<SlRow> = w
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| !f.advanced)
                .map(|(i, _)| SlRow::Field(i))
                .collect();
            rows.push(SlRow::Action(SlAction::ToggleAdvanced));
            if w.advanced_expanded {
                rows.extend(
                    w.fields
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| f.advanced)
                        .map(|(i, _)| SlRow::Field(i)),
                );
            }
            rows.push(SlRow::Action(SlAction::Next));
            rows.push(SlRow::Action(SlAction::BackToModes));
            rows
        }
        2 => {
            let running = w.job.get("state").and_then(Value::as_str) == Some("running");
            if running {
                vec![SlRow::Action(SlAction::CancelJob)]
            } else {
                vec![
                    SlRow::Action(SlAction::Next),
                    SlRow::Action(SlAction::Prev),
                    SlRow::Action(SlAction::BackPanel),
                ]
            }
        }
        _ => vec![
            SlRow::Action(SlAction::OpenWebui),
            SlRow::Action(SlAction::TestConnection),
            SlRow::Action(SlAction::Refresh),
            SlRow::Action(SlAction::BackPanel),
            SlRow::Action(SlAction::GotoChannels),
        ],
    }
}

pub(crate) fn sl_channel_online(state: &ChannelsState) -> bool {
    state
        .items
        .iter()
        .any(|i| i.config.platform == "snowluma" && i.state == "online")
}

pub(crate) fn action_label(action: SlAction, state: &ChannelsState) -> String {
    let w = &state.sl_wizard;
    match action {
        SlAction::Next => match w.step {
            1 => {
                if state
                    .deploy_status
                    .get("installed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    "开始重新部署 →".to_owned()
                } else {
                    "一键部署并接入 →".to_owned()
                }
            }
            2 => "重试部署 →".to_owned(),
            _ => "完成并返回渠道列表 →".to_owned(),
        },
        SlAction::Prev => "← 返回修改配置".to_owned(),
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
            if w.testing {
                "正在测试 OneBot 连接…".to_owned()
            } else {
                "测试 OneBot 连接（get_login_info）".to_owned()
            }
        }
        SlAction::Refresh => "刷新状态与运行日志".to_owned(),
        SlAction::ToggleUninstall => {
            if w.uninstall_open {
                "收起卸载选项".to_owned()
            } else {
                "卸载 SnowLuma…".to_owned()
            }
        }
        SlAction::ConfirmUninstall => "【确认执行卸载】".to_owned(),
        SlAction::OpenWizard => "重新配置 / 安装向导".to_owned(),
        SlAction::OpenWebui => {
            if state
                .deploy_status
                .get("running")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "打开 SnowLuma 后台（浏览器自动登录）→".to_owned()
            } else {
                "打开 SnowLuma 后台（未运行时可先在更多管理中启动）".to_owned()
            }
        }
        SlAction::ToggleManage => {
            if w.manage_open {
                "收起更多管理 ▴".to_owned()
            } else {
                "更多管理（启停 / 升级 / 密码 / 卸载）▾".to_owned()
            }
        }
        SlAction::BackPanel => "部署管理面板（后台登录 / 启停 / 卸载）".to_owned(),
        SlAction::BackToModes => "返回接入方式选择".to_owned(),
        SlAction::GotoChannels => "完成，返回渠道列表".to_owned(),
        SlAction::CopyPassword => {
            if w.show_password {
                "隐藏 WebUI 备用密码".to_owned()
            } else {
                "显示并复制 WebUI 备用密码（一般无需用到）".to_owned()
            }
        }
        SlAction::CopyWebuiUrl => "复制 WebUI 地址到剪贴板".to_owned(),
        SlAction::ShowQqQr => {
            let has_qr = state
                .deploy_status
                .pointer("/qqRuntime/qrLoginUrl")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if has_qr {
                "显示 QQ 登录二维码（全屏大字，推荐手机 QQ 扫码）".to_owned()
            } else if sl_channel_online(state) {
                "QQ 已登录在线（查看登录与连接状态）".to_owned()
            } else {
                "QQ 登录二维码（等待生成 / 未就绪，点击查看）".to_owned()
            }
        }
        SlAction::ToggleAdvanced => {
            if w.advanced_expanded {
                "收起高级选项（端口 / 版本 / 镜像 / 令牌等）".to_owned()
            } else {
                "高级选项（端口 / 版本 / 镜像 / 令牌等，一般不用改）".to_owned()
            }
        }
        SlAction::ToggleStatusCommand => {
            let enabled = state
                .deploy_status
                .get("statusCommandEnabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if enabled {
                "回复 #sl 状态查询：已开启（Enter 关闭）".to_owned()
            } else {
                "回复 #sl 状态查询：已关闭（Enter 开启）".to_owned()
            }
        }
    }
}

pub(crate) fn open_wizard(settings: &mut SettingsDialog, client: Option<&DaemonClient>, step: u8) {
    settings.channels.screen = ChannelsScreen::Deploy;
    let w = &mut settings.channels.sl_wizard;
    w.panel_mode = false;
    w.step = step.clamp(1, LAST_STEP);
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
    w.manage_open = false;
    w.uninstall_open = false;
    w.show_full_qr = false;
    w.notice = None;
    w.last_poll = None;
    settings.channels.status =
        "管理后台已就绪：选中首行按 Enter 或按 o 打开 WebUI（自动登录） · Esc 返回".to_owned();
    settings.channels.loading = true;
    refresh_background(settings, client, true);
}

pub(crate) fn initial_step1_fields(
    status: &Value,
    cache: &HashMap<String, String>,
) -> Vec<FormField> {
    build_fields_for_step(1, status, &[], cache)
}

pub(crate) fn apply_form_snapshot_to_next_step(state: &mut ChannelsState, next_step: u8) {
    let prev = state.sl_wizard.fields.clone();
    state.sl_wizard.step = next_step.clamp(1, LAST_STEP);
    state.sl_wizard.cursor = 0;
    state.sl_wizard.text_editing = false;
    state.sl_wizard.fields = build_fields_for_step(
        state.sl_wizard.step,
        &state.deploy_status,
        &prev,
        &state.sl_wizard.field_cache,
    );
}

pub(crate) fn validate_step(state: &ChannelsState, step: u8) -> Result<(), String> {
    if step != 1 {
        return Ok(());
    }
    let fields = &state.sl_wizard.fields;
    let port_ok = |key: &str| {
        let v = fv(fields, key).trim();
        v.is_empty() || v.parse::<u16>().is_ok()
    };
    if !port_ok("webui_port") || !port_ok("http_port") || !port_ok("ws_port") {
        return Err("端口必须是 0~65535 的整数（展开高级选项修改，或留默认）".to_owned());
    }
    if !fbool(fields, "accept_consent") {
        return Err(
            "请先勾选同意 SnowLuma《最终用户许可协议》与《隐私政策》（许可协议行按 Enter）"
                .to_owned(),
        );
    }
    let method = fv(fields, "method");
    let native_supported = state
        .deploy_status
        .pointer("/platform/nativeSupported")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if method == "native" && !native_supported && fv(fields, "local_package").trim().is_empty() {
        return Err(
            "当前平台不支持原生发行包；请在高级选项将「部署方式」切换为 docker 或填写离线安装包"
                .to_owned(),
        );
    }
    let cid = fv(fields, "channel_id").trim();
    if !cid.is_empty() && !blora_types::channels::valid_channel_id(cid) {
        return Err("渠道 ID 只能包含字母、数字、-、_（1~64 位）".to_owned());
    }
    let token = fv(fields, "token").trim();
    if !token.is_empty() && token.chars().count() < 16 {
        return Err("accessToken 长度至少 16 个字符（或留空自动生成）".to_owned());
    }
    if (fv(fields, "dm_policy") == "open" || fv(fields, "group_policy") == "open")
        && !fbool(fields, "allow_all_users")
    {
        return Err("高级选项中私聊/群聊策略设为 open 时，须将「允许所有人」设为 true".to_owned());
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
    let consent = bool_v("accept_consent", false);
    let opt_of = |key: &str| opt_str(&lookup(key));
    json!({
        "method": if lookup("method").is_empty() { "native".to_owned() } else { lookup("method") },
        "flavor": if lookup("flavor").is_empty() { "full".to_owned() } else { lookup("flavor") },
        "version": opt_of("version"),
        "mirror": opt_of("mirror"),
        "githubRepo": opt_of("github_repo"),
        "localPackage": opt_of("local_package"),
        "acceptEula": consent,
        "acceptPrivacy": consent,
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
        "statusCommandEnabled": bool_v("status_command_enabled", true),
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
    if !upgrade {
        if let Err(err) = validate_step(&settings.channels, 1) {
            focus_consent_if_needed(settings, &err);
            settings.channels.sl_wizard.notice = Some((err.clone(), true));
            settings.channels.status = err.clone();
            return;
        }
    }
    let Some(client) = require_client_ref(settings, client) else {
        return;
    };
    cache_fields(&mut settings.channels);
    let body = if upgrade {
        let cache = &settings.channels.sl_wizard.field_cache;
        let mirror = cache.get("mirror").cloned();
        let github_repo = cache.get("github_repo").cloned();
        json!({ "version": null, "mirror": mirror, "githubRepo": github_repo })
    } else {
        build_install_body(&settings.channels)
    };
    let dialog = &mut settings.channels;
    dialog.sl_wizard.panel_mode = false;
    dialog.sl_wizard.step = 2;
    dialog.sl_wizard.cursor = 0;
    dialog.sl_wizard.text_editing = false;
    dialog.sl_wizard.notice = None;
    dialog.sl_wizard.fields.clear();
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

fn focus_consent_if_needed(settings: &mut SettingsDialog, err: &str) {
    if !err.contains("许可协议") {
        return;
    }
    let rows_list = rows(&settings.channels);
    for (ri, row) in rows_list.iter().enumerate() {
        if let SlRow::Field(fi) = row
            && settings
                .channels
                .sl_wizard
                .fields
                .get(*fi)
                .is_some_and(|f| f.key == "accept_consent")
        {
            settings.channels.sl_wizard.cursor = ri;
            break;
        }
    }
}

fn back_to_modes(settings: &mut SettingsDialog, client: Option<&DaemonClient>) {
    let _ = client;
    cache_fields(&mut settings.channels);
    let d = &mut settings.channels;
    d.sl_wizard.text_editing = false;
    d.sl_wizard.panel_mode = false;
    d.screen = ChannelsScreen::SnowlumaMode;
    d.status = "SnowLuma · ↑↓ 选择接入方式 · Enter 进入 · c 切换许可协议同意 · Esc 返回".to_owned();
}

fn execute_action(
    settings: &mut SettingsDialog,
    action: SlAction,
    client: Option<&DaemonClient>,
    status: &mut String,
) {
    // Operate directly on settings.channels to avoid overlapping &mut SettingsDialog borrows.
    match action {
        SlAction::Next => match settings.channels.sl_wizard.step {
            1 => {
                submit_deploy(settings, client, false);
            }
            2 => {
                let running = settings
                    .channels
                    .sl_wizard
                    .job
                    .get("state")
                    .and_then(Value::as_str)
                    == Some("running");
                if !running {
                    submit_deploy(settings, client, false);
                }
            }
            _ => execute_action(settings, SlAction::GotoChannels, client, status),
        },
        SlAction::Prev => {
            let step = settings.channels.sl_wizard.step;
            if step == 2 {
                let running = settings
                    .channels
                    .sl_wizard
                    .job
                    .get("state")
                    .and_then(Value::as_str)
                    == Some("running");
                if running {
                    settings.channels.sl_wizard.notice = Some((
                        "任务进行中，请先取消当前部署任务再返回修改".to_owned(),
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
            let s = &mut settings.channels;
            s.status = if s.sl_wizard.step == 1 {
                "第 1/3 步 · 安装设置（默认仅需同意许可协议即可一键部署）".to_owned()
            } else {
                format!(
                    "第 {}/3 步 · {}",
                    s.sl_wizard.step,
                    STEP_TITLES[(s.sl_wizard.step - 1) as usize]
                )
            };
            *status = s.status.clone();
        }
        SlAction::ToggleAdvanced => {
            let w = &mut settings.channels.sl_wizard;
            w.advanced_expanded = !w.advanced_expanded;
            w.text_editing = false;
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
        SlAction::ToggleStatusCommand => {
            if let Some(client) = require_client_ref(settings, client) {
                let enabled = !settings
                    .channels
                    .deploy_status
                    .get("statusCommandEnabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                settings.channels.status = if enabled {
                    "正在开启 #sl 状态回复…".to_owned()
                } else {
                    "正在关闭 #sl 状态回复…".to_owned()
                };
                settings.channels.sl_wizard.notice = None;
                spawn_job(
                    &mut settings.channels,
                    &client,
                    JobKey::DeployStatusCommand,
                    move |client| {
                        JobOutcome::DeployStatusCommand(
                            client
                                .snowluma_deploy_action(
                                    "status-command",
                                    &json!({ "enabled": enabled }),
                                )
                                .map_err(|e| e.to_string()),
                        )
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
        SlAction::ShowQqQr => {
            settings.channels.sl_wizard.show_full_qr = true;
            settings.channels.sl_wizard.last_poll = None;
            settings.channels.status =
                "QQ 扫码登录 · 用手机 QQ 扫描二维码 · q / Esc 返回管理面板".to_owned();
            *status = settings.channels.status.clone();
            refresh_background(settings, client, false);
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
        SlAction::ToggleManage => {
            let w = &mut settings.channels.sl_wizard;
            w.manage_open = !w.manage_open;
            w.uninstall_open = false;
            w.cursor = 0;
        }
        SlAction::OpenWebui => {
            let st = &settings.channels.deploy_status;
            let url = st
                .get("webuiAutoLoginUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| st.get("webuiUrl").and_then(Value::as_str))
                .unwrap_or("")
                .to_owned();
            let msg = if url.is_empty() {
                "暂无 WebUI 地址，请先完成部署".to_owned()
            } else {
                blora_runtime::open_url(&url);
                if st.get("running").and_then(Value::as_bool).unwrap_or(false) {
                    "已打开浏览器并自动登录 SnowLuma 后台；请在「QQ 进程」页确认 QQ 已接入"
                        .to_owned()
                } else {
                    "SnowLuma 当前未运行，已在浏览器打开 WebUI 地址；如需使用请先启动服务"
                        .to_owned()
                }
            };
            settings.channels.status = msg.clone();
            *status = msg;
        }
        SlAction::BackPanel => {
            open_panel(settings, client);
        }
        SlAction::BackToModes => {
            back_to_modes(settings, client);
            *status = settings.channels.status.clone();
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
        SlAction::CopyWebuiUrl => {
            let url = settings
                .channels
                .deploy_status
                .get("webuiUrl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let msg = if url.is_empty() {
                "暂无 WebUI 地址".to_owned()
            } else {
                crate::copy_text_to_clipboard(&url)
            };
            settings.channels.status = msg.clone();
            *status = msg;
        }
    }
}

fn cursor_field_index(state: &ChannelsState) -> Option<usize> {
    let w = &state.sl_wizard;
    match rows(state).get(w.cursor).copied() {
        Some(SlRow::Field(fi)) if fi < w.fields.len() => Some(fi),
        _ => None,
    }
}

pub(crate) fn trigger_primary(
    settings: &mut SettingsDialog,
    client: Option<&DaemonClient>,
    status: &mut String,
) {
    if settings.channels.sl_wizard.text_editing {
        settings.channels.sl_wizard.text_editing = false;
        cache_fields(&mut settings.channels);
        settings.channels.status = "已确认输入".to_owned();
        *status = settings.channels.status.clone();
        return;
    }
    let action = if settings.channels.sl_wizard.panel_mode {
        SlAction::OpenWebui
    } else {
        match settings.channels.sl_wizard.step {
            3 => SlAction::GotoChannels,
            _ => SlAction::Next,
        }
    };
    execute_action(settings, action, client, status);
}

pub(crate) fn handle_deploy_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> ChannelsInputOutcome {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if settings.channels.sl_wizard.text_editing {
        let Some(idx) = cursor_field_index(&settings.channels) else {
            settings.channels.sl_wizard.text_editing = false;
            return ChannelsInputOutcome::Consumed;
        };
        match key.code {
            KeyCode::Enter | KeyCode::Esc => {
                settings.channels.sl_wizard.text_editing = false;
                settings.channels.sl_wizard.notice = None;
                cache_fields(&mut settings.channels);
            }
            KeyCode::Backspace => {
                if let Some(f) = settings.channels.sl_wizard.fields.get_mut(idx) {
                    f.value.pop();
                }
            }
            KeyCode::Char('s' | 'S') if ctrl => {
                settings.channels.sl_wizard.text_editing = false;
                cache_fields(&mut settings.channels);
                execute_action(settings, SlAction::Next, client, status);
                return ChannelsInputOutcome::Consumed;
            }
            KeyCode::Char('v' | 'V') if ctrl => {
                if let Some(text) = crate::read_clipboard_text()
                    && let Some(f) = settings.channels.sl_wizard.fields.get_mut(idx)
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
                if let Some(f) = settings.channels.sl_wizard.fields.get_mut(idx) {
                    f.value.push(ch);
                }
            }
            _ => {}
        }
        settings.channels.status = "输入中 · Enter/Esc 确认输入 · Ctrl+S 确认并一键部署".to_owned();
        *status = settings.channels.status.clone();
        return ChannelsInputOutcome::Consumed;
    }

    let panel = settings.channels.sl_wizard.panel_mode;
    if settings.channels.sl_wizard.show_full_qr {
        match key.code {
            KeyCode::Esc => {
                settings.channels.sl_wizard.show_full_qr = false;
                settings.channels.status = "已返回 SnowLuma 管理面板".to_owned();
                *status = settings.channels.status.clone();
            }
            _ if plain_char(key, 'q') => {
                settings.channels.sl_wizard.show_full_qr = false;
                settings.channels.status = "已返回 SnowLuma 管理面板".to_owned();
                *status = settings.channels.status.clone();
            }
            _ if plain_char(key, 'r') => {
                settings.channels.sl_wizard.last_poll = None;
                settings.channels.status = "正在点击 QQ 刷新按钮并读取新二维码…".to_owned();
                *status = settings.channels.status.clone();
                let client_opt = client.filter(|c| c.supports("channels.manage")).cloned();
                if let Some(c) = client_opt {
                    let c2 = c.clone();
                    spawn_job(&mut settings.channels, &c, JobKey::Deploy, move |_| {
                        JobOutcome::DeployStatus(
                            c2.snowluma_deploy_action("refresh-qq-qr", &serde_json::json!({}))
                                .map_err(|e| e.to_string()),
                        )
                    });
                }
            }
            _ if plain_char(key, 'o') => {
                execute_action(settings, SlAction::OpenWebui, client, status);
            }
            _ if plain_char(key, 't') => {
                execute_action(settings, SlAction::TestConnection, client, status);
            }
            _ => {}
        }
        return ChannelsInputOutcome::Consumed;
    }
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
        KeyCode::Tab => {
            if !panel && settings.channels.sl_wizard.step == 1 {
                if let Some(next_idx) = rows_list
                    .iter()
                    .position(|r| matches!(r, SlRow::Action(SlAction::Next)))
                {
                    settings.channels.sl_wizard.cursor = if cur == next_idx { 0 } else { next_idx };
                }
            }
        }
        KeyCode::Left | KeyCode::Right => {
            let forward = key.code == KeyCode::Right;
            if let Some(SlRow::Field(fi)) = rows_list.get(cur).copied()
                && let Some(f) = settings.channels.sl_wizard.fields.get_mut(fi)
            {
                cycle_field(f, forward);
                settings.channels.sl_wizard.notice = None;
                cache_fields(&mut settings.channels);
            }
        }
        KeyCode::Char(' ') if !panel => {
            if let Some(SlRow::Field(fi)) = rows_list.get(cur).copied()
                && let Some(f) = settings.channels.sl_wizard.fields.get_mut(fi)
                && !choices_for_key(&f.key).is_empty()
            {
                cycle_field(f, true);
                settings.channels.sl_wizard.notice = None;
                cache_fields(&mut settings.channels);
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
                        w.notice = None;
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
            if panel {
                if settings.channels.sl_wizard.uninstall_open {
                    settings.channels.sl_wizard.uninstall_open = false;
                    return ChannelsInputOutcome::Consumed;
                }
                return step_back(&mut settings.channels);
            }
            match settings.channels.sl_wizard.step {
                1 => back_to_modes(settings, client),
                2 => {
                    let running = settings
                        .channels
                        .sl_wizard
                        .job
                        .get("state")
                        .and_then(Value::as_str)
                        == Some("running");
                    if running {
                        open_panel(settings, client);
                    } else {
                        execute_action(settings, SlAction::Prev, client, status);
                    }
                }
                _ => execute_action(settings, SlAction::GotoChannels, client, status),
            }
        }
        _ if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) && !panel => {
            execute_action(settings, SlAction::Next, client, status)
        }
        _ if plain_char(key, 'n') && !panel => {
            execute_action(settings, SlAction::Next, client, status)
        }
        _ if plain_char(key, 'c') && !panel && settings.channels.sl_wizard.step == 1 => {
            if let Some(f) = settings
                .channels
                .sl_wizard
                .fields
                .iter_mut()
                .find(|f| f.key == "accept_consent")
            {
                f.value = if f.value == "true" {
                    "false".into()
                } else {
                    "true".into()
                };
                settings.channels.sl_wizard.notice = None;
                cache_fields(&mut settings.channels);
            }
        }
        _ if plain_char(key, 'r') => execute_action(settings, SlAction::Refresh, client, status),
        _ if plain_char(key, 'o') => execute_action(settings, SlAction::OpenWebui, client, status),
        _ if plain_char(key, 'm') && panel => {
            execute_action(settings, SlAction::ToggleManage, client, status)
        }
        _ if plain_char(key, 'q') && panel => {
            settings.channels.sl_wizard.show_full_qr = true;
            settings.channels.sl_wizard.last_poll = None;
            settings.channels.status =
                "QQ 扫码登录 · 用手机 QQ 扫描二维码 · q / Esc 返回管理面板".to_owned();
            *status = settings.channels.status.clone();
        }
        _ if plain_char(key, 'u') && panel => {
            if !settings.channels.sl_wizard.manage_open {
                settings.channels.sl_wizard.manage_open = true;
            }
            execute_action(settings, SlAction::ToggleUninstall, client, status)
        }
        _ if plain_char(key, 'p') => {
            execute_action(settings, SlAction::CopyPassword, client, status)
        }
        _ if plain_char(key, 't') && (panel || settings.channels.sl_wizard.step == LAST_STEP) => {
            execute_action(settings, SlAction::TestConnection, client, status)
        }
        _ => {}
    }
    ChannelsInputOutcome::Consumed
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
    let Some(idx) = cursor_field_index(dialog) else {
        return;
    };
    let w = &mut dialog.sl_wizard;
    if let Some(f) = w.fields.get_mut(idx)
        && choices_for_key(&f.key).is_empty()
    {
        w.text_editing = true;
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
    settings.channels.sl_wizard.cursor = index;
    match row {
        SlRow::Action(action) => execute_action(settings, action, client, status),
        SlRow::Field(fi) => {
            let w = &mut settings.channels.sl_wizard;
            if let Some(f) = w.fields.get_mut(fi) {
                if choices_for_key(&f.key).is_empty() {
                    w.text_editing = true;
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
                dialog.deploy_status = value.clone();
                if dialog.sl_wizard.panel_mode && dialog.sl_wizard.cursor >= rows(dialog).len() {
                    dialog.sl_wizard.cursor = rows(dialog).len().saturating_sub(1);
                }
                if dialog.sl_wizard.show_full_qr {
                    let has_qr = value
                        .pointer("/qqRuntime/qrLoginUrl")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    dialog.status = if has_qr {
                        "当前二维码已就绪（过期会自动续码，按 r 重新读取）".to_owned()
                    } else {
                        "二维码暂未就绪（QQ 可能已记住账号）：按 r 点击登录按钮 / 刷新二维码，或按 o 打开 WebUI"
                            .to_owned()
                    };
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
                            if let Some(obj) = dialog.deploy_status.as_object_mut() {
                                if let Some(pwd) = value
                                    .pointer("/detail/webuiPassword")
                                    .and_then(Value::as_str)
                                {
                                    obj.insert("webuiPassword".to_owned(), json!(pwd));
                                }
                                for key in ["webuiUrl", "webuiAutoLoginUrl"] {
                                    if let Some(v) = value.pointer(&format!("/detail/{key}")) {
                                        obj.insert(key.to_owned(), v.clone());
                                    }
                                }
                            }
                            if let Some(obj) = dialog.deploy_status.as_object_mut() {
                                obj.insert("installed".to_owned(), json!(true));
                            }
                            if dialog.sl_wizard.step == 2 {
                                apply_form_snapshot_to_next_step(dialog, 3);
                                dialog.sl_wizard.last_poll = None; // 立即触发状态刷新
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
                            dialog.sl_wizard.cursor = 0;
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
                    if value.get("webuiUrl").is_some()
                        && let Some(obj) = dialog.deploy_status.as_object_mut()
                    {
                        for key in ["webuiUrl", "webuiAutoLoginUrl", "running"] {
                            if let Some(v) = value.get(key) {
                                obj.insert(key.to_owned(), v.clone());
                            }
                        }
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
        JobOutcome::DeployStatusCommand(result) => {
            match result {
                Ok(v) => {
                    if let Some(enabled) = v.get("enabled").and_then(Value::as_bool) {
                        if let Some(obj) = dialog.deploy_status.as_object_mut() {
                            obj.insert("statusCommandEnabled".to_owned(), json!(enabled));
                        }
                    }
                    let message = v
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("已更新 #sl 状态回复设置")
                        .to_owned();
                    dialog.sl_wizard.notice = Some((message.clone(), false));
                    dialog.status = message;
                    dialog.sl_wizard.last_poll = None;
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
        let step = dialog.sl_wizard.step;
        let need_status = dialog.sl_wizard.panel_mode || step >= 2;
        if need_status {
            let c = client.clone();
            spawn_job(dialog, client, JobKey::Deploy, move |_| {
                JobOutcome::DeployStatus(c.snowluma_deploy_status().map_err(|e| e.to_string()))
            });
        }
        if step >= 2 || dialog.sl_wizard.panel_mode {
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
        render_sl_size(settings, tick, 130, 44)
    }

    fn render_sl_size(settings: &SettingsDialog, tick: u64, w: u16, h: u16) -> String {
        let theme = Theme::dark();
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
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
    fn panel_q_key_opens_full_qr_in_narrow_window_and_esc_returns() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.screen = ChannelsScreen::Deploy;
        settings.channels.sl_wizard.panel_mode = true;
        settings.channels.sl_wizard.cursor = 0;
        settings.channels.deploy_status = serde_json::json!({
            "installed": true,
            "running": true,
            "qqRuntime": {
                "managed": true,
                "display": ":92",
                "qrLoginUrl": "https://txz.qq.com/p?k=TestKey1234567890abcdef&f=1600001615"
            }
        });

        // In a narrow content area the side QR must not be promised on the right.
        let narrow = render_sl_size(&settings, 0, 72, 26).replace(' ', "");
        assert!(
            narrow.contains("按q"),
            "narrow panel should hint q: {narrow}"
        );
        assert!(!narrow.contains("扫描右侧二维码"), "{narrow}");

        // Press q to open the full QR view and render actual QR blocks.
        let out = press(&mut settings, KeyCode::Char('q'), KeyModifiers::NONE);
        assert!(out.contains("QQ 扫码登录"), "{out}");
        assert!(settings.channels.sl_wizard.show_full_qr);
        let full_raw = render_sl_size(&settings, 0, 72, 26);
        let full = full_raw.replace(' ', "");
        assert!(full.contains("SnowLuma·QQ扫码登录"), "{full}");
        assert!(
            full_raw.contains('█'),
            "full view must render QR blocks: {full_raw}"
        );

        // Esc returns to the management panel instead of closing settings.
        press(&mut settings, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!settings.channels.sl_wizard.show_full_qr);
        assert_eq!(settings.channels.screen, ChannelsScreen::Deploy);
    }

    fn press(settings: &mut SettingsDialog, code: KeyCode, mods: KeyModifiers) -> String {
        let mut status = String::new();
        handle_deploy_key(settings, KeyEvent::new(code, mods), None, &mut status);
        status
    }

    fn move_to_action(settings: &mut SettingsDialog, target: SlAction) {
        let pos = rows(&settings.channels)
            .iter()
            .position(|r| matches!(r, SlRow::Action(a) if *a == target))
            .unwrap();
        settings.channels.sl_wizard.cursor = pos;
    }

    fn set_field(settings: &mut SettingsDialog, key: &str, value: &str) {
        let f = settings
            .channels
            .sl_wizard
            .fields
            .iter_mut()
            .find(|f| f.key == key)
            .unwrap();
        f.value = value.to_owned();
        cache_fields(&mut settings.channels);
    }

    #[test]
    fn snowluma_three_step_wizard_simple_defaults_and_advanced_payload() {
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
            "webuiPassword": "init-pass",
        });

        open_wizard(&mut settings, None, 1);
        // 默认只显示 2 个常用字段 + 高级开关 + 部署/返回两个按钮
        let default_rows = rows(&settings.channels);
        assert_eq!(default_rows.len(), 5);
        assert_eq!(
            default_rows
                .iter()
                .filter(|r| matches!(r, SlRow::Field(_)))
                .count(),
            2
        );
        assert!(
            settings
                .channels
                .sl_wizard
                .fields
                .iter()
                .any(|f| f.advanced)
        );

        // 未同意许可协议时一键部署被拦截，并自动聚焦到许可协议行
        settings.channels.sl_wizard.cursor = 0;
        press(&mut settings, KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(settings.channels.sl_wizard.step, 1);
        let notice = settings.channels.sl_wizard.notice.clone().unwrap().0;
        assert!(notice.contains("许可协议"));
        assert_eq!(
            cursor_field_index(&settings.channels)
                .map(|i| settings.channels.sl_wizard.fields[i].key.clone()),
            Some("accept_consent".to_owned())
        );

        // Enter 一次即可同意协议（同时授权 EULA 与隐私政策）
        press(&mut settings, KeyCode::Enter, KeyModifiers::NONE);
        assert!(fbool(&settings.channels.sl_wizard.fields, "accept_consent"));
        assert!(!settings.channels.sl_wizard.text_editing);

        // 展开高级选项并自定义端口与模式
        move_to_action(&mut settings, SlAction::ToggleAdvanced);
        press(&mut settings, KeyCode::Enter, KeyModifiers::NONE);
        assert!(settings.channels.sl_wizard.advanced_expanded);
        set_field(&mut settings, "webui_port", "15200");
        set_field(&mut settings, "http_port", "13200");
        set_field(&mut settings, "ws_port", "13001");
        set_field(&mut settings, "snowluma_mode", "http-webhook");
        set_field(&mut settings, "status_command_enabled", "false");
        set_field(&mut settings, "github_repo", "TomyJan/SnowLuma");

        assert!(validate_step(&settings.channels, 1).is_ok());
        let body = build_install_body(&settings.channels);
        assert_eq!(body["mode"], "http-webhook");
        assert_eq!(body["statusCommandEnabled"], false);
        assert_eq!(body["githubRepo"], "TomyJan/SnowLuma");
        assert_eq!(body["webuiPort"], 15200);
        assert_eq!(body["httpPort"], 13200);
        assert_eq!(body["wsPort"], 13001);
        assert_eq!(body["acceptEula"], true);
        assert_eq!(body["acceptPrivacy"], true);

        // 模拟进入第 2 步安装中（使用星动画、无盲文转圈符）
        let dialog = &mut settings.channels;
        dialog.sl_wizard.step = 2;
        dialog.sl_wizard.fields.clear();
        dialog.sl_wizard.cursor = 0;
        dialog.sl_wizard.notice = None;
        dialog.sl_wizard.job = json!({
            "id": "job-1", "state": "running", "progress": 45, "stage": "extracting", "message": "解压中"
        });
        let rendered_installing = render_sl_text(&settings, 3);
        let compact: String = rendered_installing.chars().filter(|c| *c != ' ').collect();
        assert!(compact.contains("下载安装") && compact.contains("解压安装"));
        assert!(!rendered_installing.contains('⠋') && !rendered_installing.contains('⣿'));
        assert!(rendered_installing.contains(crate::view::spinner(3)));

        // 完成后自动进入第 3 步（合并 WebUI 就绪、QQ 接入与完成信息）
        apply_job_outcome(
            &mut settings.channels,
            &JobOutcome::DeployJob {
                result: Ok(json!({
                    "id": "job-1", "state": "completed", "progress": 100,
                    "message": "SnowLuma 部署完成",
                    "detail": { "webuiPassword": "new-secret-pass" }
                })),
                submit: false,
            },
        );
        assert_eq!(settings.channels.sl_wizard.step, 3);
        assert_eq!(
            settings.channels.deploy_status["webuiPassword"],
            "new-secret-pass"
        );
        assert!(settings.channels.sl_wizard.fields.is_empty());
        let rendered_done = render_sl_text(&settings, 4);
        let compact_done: String = rendered_done.chars().filter(|c| *c != ' ').collect();
        assert!(rendered_done.contains("WebUI") && rendered_done.contains("QQ"));
        assert!(compact_done.contains("自动登录") && compact_done.contains("无需输密码"));
        assert!(!rendered_done.contains('⠋'));

        // Tab 在第 1 步可直接跳到部署按钮；Esc 返回接入方式选择
        open_wizard(&mut settings, None, 1);
        press(&mut settings, KeyCode::Tab, KeyModifiers::NONE);
        assert!(matches!(
            rows(&settings.channels)[settings.channels.sl_wizard.cursor],
            SlRow::Action(SlAction::Next)
        ));
        press(&mut settings, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(settings.channels.screen, ChannelsScreen::SnowlumaMode);

        open_panel(&mut settings, None);
        settings.channels.deploy_status = json!({
            "installed": true, "running": true, "version": "2.4.2",
            "method": "native", "mode": "websocket",
            "webuiUrl": "http://127.0.0.1:5107",
            "webuiAutoLoginUrl": "http://127.0.0.1:5107/blora-login.html#abc",
            "webuiPassword": "init-pass", "channelId": "snowluma-main",
        });
        settings.channels.sl_wizard.cursor = 0;
        let rendered_panel = render_sl_text(&settings, 4);
        let compact_panel: String = rendered_panel.chars().filter(|c| *c != ' ').collect();
        assert!(compact_panel.contains("SnowLuma部署管理面板"));
        assert!(compact_panel.contains("WebUI地址：http://127.0.0.1:5107"));
        assert!(compact_panel.contains("自动登录免输密码"));
        assert!(compact_panel.contains("更多管理"));
        assert!(!compact_panel.contains("卸载SnowLuma"));
    }

    #[test]
    fn panel_renders_true_webui_port_when_port_fell_back() {
        let mut settings = SettingsDialog::default();
        settings.page = crate::settings::CHANNELS_SETTINGS_PAGE;
        settings.channels.screen = ChannelsScreen::Deploy;
        settings.channels.sl_wizard.panel_mode = true;
        settings.channels.deploy_status = json!({
            "installed": true, "running": true, "version": "2.4.2",
            "method": "native", "mode": "websocket",
            "webuiUrl": "http://127.0.0.1:5107",
            "webuiPassword": "init-pass",
        });
        let rendered = render_sl_text(&settings, 1);
        assert!(rendered.contains("http://127.0.0.1:5107"));
        assert!(!rendered.contains("WebUI 地址：http://127.0.0.1:5099"));
    }

    #[test]
    fn snowluma_entry_mode_screen_consent_and_panel_navigation() {
        use crate::channels_wizard::{ChannelsRow, handle_channels_key, handle_channels_pointer};
        use crate::view::Hit;
        let mut settings = SettingsDialog::default();
        settings.page = crate::settings::CHANNELS_SETTINGS_PAGE;
        settings.channels.initialized = true;
        let mut status = String::new();

        // List -> 'a' -> AddPlatform -> SnowLuma (index 5)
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

        // c 键切换协议同意（此前提示存在但按键失效），进入部署向导后自动带入
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert!(settings.channels.deploy_consent);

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
        assert!(fbool(&settings.channels.sl_wizard.fields, "accept_consent"));

        // 连接模式是选项字段，点击第一行直接切换而不会进入文本输入
        handle_pointer_row(&mut settings, 0, None, &mut status);
        assert!(!settings.channels.sl_wizard.text_editing);

        // Esc 从第 1 步返回接入方式选择（而非突然跳到管理面板）
        handle_deploy_key(
            &mut settings,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::SnowlumaMode);

        // 第 4 个选项「管理已部署的 SnowLuma」可直接进入管理面板
        settings.channels.platform_cursor = 3;
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::Deploy);
        assert!(settings.channels.sl_wizard.panel_mode);

        // 默认面板精简为 6 个主操作（含二维码入口与 #sl 状态回复开关），展开更多管理后才显示卸载等高级项
        assert_eq!(rows(&settings.channels).len(), 6);
        assert!(matches!(
            rows(&settings.channels)[0],
            SlRow::Action(SlAction::ShowQqQr)
        ));
        assert!(matches!(
            rows(&settings.channels)[1],
            SlRow::Action(SlAction::OpenWebui)
        ));
        assert!(
            rows(&settings.channels)
                .iter()
                .any(|r| matches!(r, SlRow::Action(SlAction::ToggleStatusCommand)))
        );
        press(&mut settings, KeyCode::Char('m'), KeyModifiers::NONE);
        assert!(settings.channels.sl_wizard.manage_open);

        // 卸载开关与 Esc 返回链路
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

        // 指针点击第 4 个选项也能打开管理面板
        settings.channels.screen = ChannelsScreen::SnowlumaMode;
        let hit = Hit::ChannelsSettingsRow(ChannelsRow::SnowlumaMode(3));
        handle_channels_pointer(&mut settings, Some(&hit), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Deploy);
        assert!(settings.channels.sl_wizard.panel_mode);
    }

    #[test]
    fn panel_online_hides_stale_not_logged_in_hints() {
        let mut settings = SettingsDialog::default();
        open_panel(&mut settings, None);
        settings.channels.loading = false;
        settings.channels.deploy_status = json!({
            "running": true, "installed": true, "version": "2.4.2",
            "method": "native", "mode": "websocket",
            "webuiUrl": "http://127.0.0.1:5099",
            "qqRuntime": { "managed": true, "display": ":91", "qrLoginUrl": Value::Null }
        });
        let cfg = blora_types::channels::ChannelConfig::new("snowluma", "sl-online");
        let (_, previews) = cfg.redacted();
        settings.channels.items = vec![blora_types::channels::ChannelStatusInfo {
            config: cfg,
            previews,
            state: "online".to_owned(),
            last_error: None,
            connected_at: None,
            platform_permissions: vec![],
            group_permissions: Default::default(),
        }];
        settings.channels.sl_wizard.notice = Some((
            "SnowLuma 运行中但 QQ 尚未登录/加载。请启动 QQ 客户端".to_owned(),
            true,
        ));

        assert_eq!(
            action_label(SlAction::ShowQqQr, &settings.channels),
            "QQ 已登录在线（查看登录与连接状态）"
        );
        let rendered = render_sl_text(&settings, 0);
        let compact: String = rendered.chars().filter(|c| *c != ' ').collect();
        assert!(
            compact.contains("QQ已登录在线：Blora已通过OneBotWebSocket连接"),
            "{compact}"
        );
        assert!(!compact.contains("尚未登录/加载"), "{compact}");
        assert!(!compact.contains("二维码尚未生成或正在刷新"), "{compact}");
    }

    #[test]
    fn panel_shows_clear_diagnosis_and_filters_hook_noise() {
        let mut settings = SettingsDialog::default();
        open_panel(&mut settings, None);
        settings.channels.loading = false;
        settings.channels.deploy_status = json!({
            "running": true, "installed": true, "version": "2.4.2",
            "method": "native", "mode": "websocket",
            "webuiUrl": "http://127.0.0.1:5099",
            "diagnosis": "SnowLuma 运行中，QQ 客户端正在启动并等待登录界面就绪（通常数秒）：稍候会自动显示二维码，也可按 r 刷新或按 o 打开 WebUI 扫码。",
            "qqRuntime": { "managed": true, "qqInstalled": true, "display": ":91", "qrLoginUrl": Value::Null }
        });
        settings.channels.sl_wizard.logs = vec![
            "02:50:37 INFO [App] SnowLuma starting".to_owned(),
            "02:50:46 WARN [Hook] account watch root failed: PID=999999 err=ESRCH".to_owned(),
            "02:50:46 WARN [QQHook.Runtime] Client private-message reporting is unavailable: PID=1 status=-1 reason=2".to_owned(),
        ];
        let rendered = render_sl_text(&settings, 0);
        let compact: String = rendered.chars().filter(|c| *c != ' ').collect();
        assert!(
            compact.contains("QQ客户端正在启动并等待登录界面就绪"),
            "{compact}"
        );
        assert!(compact.contains("SnowLumastarting"), "{compact}");
        assert!(!compact.contains("accountwatchrootfailed"), "{compact}");
        assert!(
            !compact.contains("private-messagereportingisunavailable"),
            "{compact}"
        );
    }
}
