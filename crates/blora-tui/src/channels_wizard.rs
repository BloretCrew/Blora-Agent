// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `/settings` 渠道分页状态机：非阻塞后台 HTTP 任务、二维码与分步表单。

use crate::daemon_client::{DaemonClient, DaemonClientError};
use crate::view::{Hit, SettingsDialog};
use blora_storage::{GroupMessageRecord, GroupWakeLogRecord};
use blora_types::channels::{
    ChannelConfig, ChannelPermissionInfo, ChannelSecretPreviews, ChannelStatusInfo, GroupAuthView,
    GroupSettingsPatch, GroupSnapshot, PairingSnapshot, QrLoginStartResponse,
    QrLoginStatusResponse,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qrcode::QrCode;
use std::fmt;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(crate) const PLATFORM_WEIXIN: &str = "weixin";
pub(crate) const PLATFORM_FEISHU: &str = "feishu";
pub(crate) const PLATFORM_WECOM: &str = "wecom";
pub(crate) const PLATFORM_BLUEBUBBLES: &str = "bluebubbles";
pub(crate) const PLATFORM_QQ: &str = "qq";
pub(crate) const PLATFORM_SNOWLUMA: &str = "snowluma";

pub(crate) const SUPPORTED_PLATFORMS: [&str; 6] = [
    PLATFORM_WEIXIN,
    PLATFORM_FEISHU,
    PLATFORM_WECOM,
    PLATFORM_BLUEBUBBLES,
    PLATFORM_QQ,
    PLATFORM_SNOWLUMA,
];

const LIST_POLL_INTERVAL: Duration = Duration::from_secs(4);
const QR_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const QR_RESTART_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChannelsScreen {
    List,
    Detail,
    Permissions,
    DeleteConfirm,
    AddPlatform,
    AddFeishuMode,
    SnowlumaMode,
    Deploy,
    Edit,
    Qr,
    Pairing,
    Groups,
    Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditReturn {
    List,
    Detail,
    AddPlatform,
    AddFeishuMode,
    SnowlumaMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PairingSection {
    Pending,
    Approved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QrKind {
    Weixin,
    Feishu,
}

/// Clickable rows inside the channels settings page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChannelsRow {
    Item(usize),
    Menu(usize),
    Platform(usize),
    FeishuMode(usize),
    SnowlumaMode(usize),
    SnowlumaWizardRow(usize),
    Field(usize),
    Confirm(usize),
    PairingPending(usize),
    PairingApproved(usize),
    GroupPending(usize),
    GroupApproved(usize),
    GroupScopePick {
        index: usize,
        scope: &'static str,
    },
    GroupApproveWith {
        index: usize,
        scope: &'static str,
    },
    GroupRevokeBtn(usize),
    GroupItem(usize),
    GroupField(usize),
    PairingApproveBtn(usize),
    PairingRevokeBtn(usize),
    Permission(usize),
    /// Clickable quick-action button in the settings quick bar.
    Quick(ChannelsQuick),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChannelsQuick {
    Add,
    Pairing,
    Groups,
    Group,
    Refresh,
    Back,
    Save,
    QrRefresh,
    Approve,
    ApproveAll,
    Revoke,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChannelsInputOutcome {
    Consumed,
    CloseSettings,
    PassThrough,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FormRow {
    Field(usize),
    AdvancedToggle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FormField {
    pub key: String,
    pub label: String,
    pub value: String,
    pub secret: bool,
    pub advanced: bool,
    pub locked: bool,
    pub hint: String,
}

impl FormField {
    #[allow(clippy::too_many_arguments)]
    fn new(
        key: &str,
        label: &str,
        value: String,
        secret: bool,
        advanced: bool,
        locked: bool,
        hint: &str,
    ) -> Self {
        Self {
            key: key.to_owned(),
            label: label.to_owned(),
            value,
            secret,
            advanced,
            locked,
            hint: hint.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailItem {
    ToggleRunning,
    Edit,
    QrLogin,
    SnowLumaPanel,
    Permissions,
    Pairing,
    Delete,
    Back,
}

pub(crate) fn platform_label(platform: &str) -> &'static str {
    match platform {
        PLATFORM_WEIXIN => "个人微信",
        PLATFORM_FEISHU => "飞书 / Lark",
        PLATFORM_WECOM => "企业微信 AI Bot",
        PLATFORM_BLUEBUBBLES => "iMessage / BlueBubbles",
        PLATFORM_QQ => "QQ 官方机器人",
        PLATFORM_SNOWLUMA => "SnowLuma (OneBot v11)",
        _ => "未知平台",
    }
}

fn platform_short_name(platform: &str) -> &'static str {
    match platform {
        PLATFORM_WEIXIN => "微信",
        PLATFORM_FEISHU => "飞书",
        PLATFORM_WECOM => "企微",
        PLATFORM_BLUEBUBBLES => "iMessage",
        PLATFORM_QQ => "QQ",
        PLATFORM_SNOWLUMA => "SnowLuma",
        _ => "渠道",
    }
}

pub(crate) fn permission_mode_label(mode: &str) -> &'static str {
    match mode {
        "auto" => "自动模式",
        "ask" | "default" => "每次询问",
        "acceptEdits" => "允许编辑",
        "plan" => "计划（只读）",
        "yolo" | "bypassPermissions" => "全自动",
        _ => "",
    }
}

pub(crate) fn dm_policy_label(policy: &str) -> &'static str {
    match policy {
        "pairing" => "配对码审批",
        "allowlist" => "仅白名单",
        "open" => "开放私聊",
        "disabled" => "关闭私聊",
        _ => "",
    }
}

pub(crate) fn group_policy_label(policy: &str) -> &'static str {
    match policy {
        "disabled" => "关闭群聊",
        "mention" => "群内 @ 机器人",
        "allowlist" => "仅白名单成员",
        "pairing" => "群成员配对审批",
        "open" => "群内完全开放",
        _ => "",
    }
}

pub(crate) fn permission_mode_hint(mode: &str) -> &'static str {
    match mode {
        "auto" => "默认，高风险操作需审批",
        "ask" => "每次写和执行都审批",
        "acceptEdits" => "自动接受文件编辑",
        "plan" => "计划模式，只读规划",
        "yolo" => "全自动执行（谨慎）",
        _ => "",
    }
}

pub(crate) fn dm_policy_hint(policy: &str) -> &'static str {
    match policy {
        "pairing" => "配对码审批（推荐）",
        "allowlist" => "仅白名单用户可用",
        "open" => "开放（需允许所有用户）",
        "disabled" => "关闭私聊",
        _ => "",
    }
}

pub(crate) fn group_policy_hint(policy: &str) -> &'static str {
    match policy {
        "disabled" => "关闭群聊（不接收任何群消息）",
        _ => "开启群聊（具体哪些群可用，请到「群聊授权」设置）",
    }
}

fn is_running_state(state: &str) -> bool {
    matches!(state, "online" | "starting" | "reconnecting")
}

fn opt_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn parse_csv(value: &str) -> Vec<String> {
    value
        .split([',', '，'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn secret_placeholder(preview: Option<&str>, is_new: bool) -> String {
    match preview.filter(|p| !p.is_empty()) {
        Some(p) if !is_new => format!("已配置（{p}，留空保持不变）"),
        None if !is_new => "已配置（留空保持不变）".to_owned(),
        _ => "输入密钥；扫码登录可自动获取".to_owned(),
    }
}

/// 构造按平台分组的表单字段：常用字段在前，高级字段标记 `advanced` 默认收起。
pub(crate) fn build_form_fields(
    cfg: &ChannelConfig,
    previews: &ChannelSecretPreviews,
    include_id: bool,
) -> Vec<FormField> {
    let mut fields = Vec::new();
    fields.push(FormField::new(
        "name",
        "名称",
        cfg.name.clone().unwrap_or_default(),
        false,
        false,
        false,
        "备注名称，留空显示渠道 ID",
    ));
    fields.push(FormField::new(
        "id",
        "渠道 ID",
        cfg.id.clone(),
        false,
        false,
        !include_id,
        if include_id {
            "字母、数字、-、_，创建后不可修改"
        } else {
            "已有渠道 ID 不可修改"
        },
    ));
    fields.push(FormField::new(
        "workspace",
        "工作区",
        cfg.workspace.clone().unwrap_or_default(),
        false,
        false,
        false,
        "Agent 处理消息的工作目录，留空用 daemon 默认",
    ));
    fields.push(FormField::new(
        "permission_mode",
        "权限模式",
        if cfg.permission_mode.is_empty() {
            "auto".to_owned()
        } else {
            cfg.permission_mode.clone()
        },
        false,
        false,
        false,
        "←→ 切换权限模式",
    ));
    fields.push(FormField::new(
        "dm_policy",
        "私聊策略",
        cfg.dm_policy.clone(),
        false,
        false,
        false,
        "open 需同时在高级设置开启「允许所有用户」",
    ));
    match cfg.platform.as_str() {
        PLATFORM_WEIXIN => {
            fields.push(FormField::new(
                "account_id",
                "账号 ID",
                cfg.account_id.clone().unwrap_or_default(),
                false,
                false,
                false,
                "扫码登录自动写入，一般无需手填",
            ));
            fields.push(FormField::new(
                "token",
                "Token",
                String::new(),
                true,
                false,
                false,
                &secret_placeholder(previews.token_preview.as_deref(), include_id),
            ));
            fields.push(FormField::new(
                "base_url",
                "接口地址",
                cfg.base_url
                    .clone()
                    .unwrap_or_else(|| "https://ilinkai.weixin.qq.com".to_owned()),
                false,
                false,
                false,
                "微信 iLink 接口地址，通常保持默认",
            ));
        }
        PLATFORM_FEISHU => {
            fields.push(FormField::new(
                "app_id",
                "App ID",
                cfg.app_id.clone().unwrap_or_default(),
                false,
                false,
                false,
                "飞书开放平台应用 App ID",
            ));
            fields.push(FormField::new(
                "app_secret",
                "App Secret",
                String::new(),
                true,
                false,
                false,
                &secret_placeholder(previews.app_secret_preview.as_deref(), include_id),
            ));
            fields.push(FormField::new(
                "domain",
                "站点域名",
                if cfg.domain == "lark" {
                    "lark".to_owned()
                } else {
                    "feishu".to_owned()
                },
                false,
                false,
                false,
                "feishu 国内飞书 / lark 海外 Lark，←→ 切换",
            ));
        }
        PLATFORM_WECOM => {
            fields.push(FormField::new(
                "bot_id",
                "Bot ID",
                cfg.bot_id.clone().unwrap_or_default(),
                false,
                false,
                false,
                "企业微信智能机器人 Bot ID",
            ));
            fields.push(FormField::new(
                "secret",
                "Secret",
                String::new(),
                true,
                false,
                false,
                &secret_placeholder(previews.secret_preview.as_deref(), include_id),
            ));
        }
        PLATFORM_QQ => {
            fields.push(FormField::new(
                "app_id",
                "App ID",
                cfg.app_id.clone().unwrap_or_default(),
                false,
                false,
                false,
                "QQ 开放平台 q.qq.com 机器人的 AppID",
            ));
            fields.push(FormField::new(
                "app_secret",
                "App Secret",
                String::new(),
                true,
                false,
                false,
                &secret_placeholder(previews.app_secret_preview.as_deref(), include_id),
            ));
            fields.push(FormField::new(
                "sandbox",
                "沙箱环境",
                (cfg.domain == "sandbox").to_string(),
                false,
                true,
                false,
                "true 使用 QQ 沙箱接口联调，正式群上线用 false（←→ 切换）",
            ));
        }
        PLATFORM_SNOWLUMA => {
            fields.push(FormField::new(
                "snowluma_mode",
                "连接模式",
                cfg.snowluma_mode(),
                false,
                false,
                false,
                "websocket 正向WS / websocket-reverse 反向WS / http-sse 事件流 / http-webhook 上报（←→ 切换）",
            ));
            fields.push(FormField::new(
                "token",
                "accessToken",
                String::new(),
                true,
                false,
                false,
                &secret_placeholder(previews.token_preview.as_deref(), include_id),
            ));
            fields.push(FormField::new(
                "websocket_url",
                "WebSocket 地址",
                cfg.websocket_url
                    .clone()
                    .unwrap_or_else(|| "ws://127.0.0.1:3001/".to_owned()),
                false,
                false,
                false,
                "SnowLuma wsServers 地址（websocket 模式必填）",
            ));
            fields.push(FormField::new(
                "base_url",
                "HTTP 服务地址",
                cfg.base_url
                    .clone()
                    .unwrap_or_else(|| "http://127.0.0.1:3000".to_owned()),
                false,
                false,
                false,
                "SnowLuma httpServers 地址（http-sse / http-webhook 使用）",
            ));
            fields.push(FormField::new(
                "webhook_base_url",
                "回调基础地址",
                cfg.webhook_base_url.clone().unwrap_or_default(),
                false,
                true,
                false,
                "Blora daemon 可达地址（反向WS/上报时供 SnowLuma 连接）",
            ));
            fields.push(FormField::new(
                "webhook_listen",
                "独立回调监听",
                cfg.webhook_listen.clone().unwrap_or_default(),
                false,
                true,
                false,
                "可选 host:port，如 0.0.0.0:8765；留空使用主 daemon 路由",
            ));
        }
        PLATFORM_BLUEBUBBLES => {
            fields.push(FormField::new(
                "server_url",
                "服务地址",
                cfg.server_url.clone().unwrap_or_default(),
                false,
                false,
                false,
                "BlueBubbles 地址，如 http://192.168.1.10:1234",
            ));
            fields.push(FormField::new(
                "password",
                "密码",
                String::new(),
                true,
                false,
                false,
                &secret_placeholder(previews.password_preview.as_deref(), include_id),
            ));
        }
        _ => {}
    }

    // 高级设置（默认折叠）
    fields.push(FormField::new(
        "allow_all_users",
        "允许所有用户",
        cfg.allow_all_users.to_string(),
        false,
        true,
        false,
        "私聊或群策略为 open 时必须开启（true）",
    ));
    fields.push(FormField::new(
        "allowed_users",
        "用户白名单",
        cfg.allowed_users.join(", "),
        false,
        true,
        false,
        "逗号分隔的用户 ID（私聊策略为 allowlist 时生效）",
    ));
    fields.push(FormField::new(
        "group_policy",
        "群聊开关",
        cfg.group_policy.clone(),
        false,
        cfg.platform != PLATFORM_QQ && cfg.platform != PLATFORM_SNOWLUMA,
        false,
        if cfg.platform == PLATFORM_SNOWLUMA {
            "SnowLuma 接入 QQ 原生会话，群内支持 @机器人触发或 observe/proactive 群模式"
        } else if cfg.platform == PLATFORM_QQ {
            "QQ 群聊需 @机器人触发：推荐 mention 开启群聊，disabled 关闭"
        } else {
            "←→ 切换群聊触发策略"
        },
    ));
    fields.push(FormField::new(
        "require_mention",
        "群聊需 @",
        cfg.require_mention.to_string(),
        false,
        true,
        false,
        "true 时群里需 @ 机器人才响应",
    ));
    fields.push(FormField::new(
        "group_allowed_ids",
        "群白名单",
        cfg.group_allowed_ids.join(", "),
        false,
        true,
        false,
        "兼容旧配置：群聊准入以「群授权」列表为准，通常无需填写",
    ));
    match cfg.platform.as_str() {
        PLATFORM_WEIXIN => {
            fields.push(FormField::new(
                "split_multiline",
                "多行分段发送",
                cfg.split_multiline.to_string(),
                false,
                true,
                false,
                "true 时把多行长回复拆成多条发送",
            ));
        }
        PLATFORM_BLUEBUBBLES => {
            fields.push(FormField::new(
                "webhook_base_url",
                "Webhook 回调地址",
                cfg.webhook_base_url.clone().unwrap_or_default(),
                false,
                true,
                false,
                "BlueBubbles 可访问到本机 daemon 的地址前缀",
            ));
            fields.push(FormField::new(
                "webhook_listen",
                "Webhook 监听",
                cfg.webhook_listen.clone().unwrap_or_default(),
                false,
                true,
                false,
                "host:port 格式，例如 0.0.0.0:8645",
            ));
            fields.push(FormField::new(
                "mention_patterns",
                "提及匹配规则",
                cfg.mention_patterns.join(", "),
                false,
                true,
                false,
                "逗号分隔的关键词或正则",
            ));
        }
        _ => {}
    }
    fields
}

fn field_value<'a>(fields: &'a [FormField], key: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|field| field.key == key)
        .map(|field| field.value.as_str())
}

fn field_bool(fields: &[FormField], key: &str, fallback: bool) -> bool {
    match field_value(fields, key).map(str::trim) {
        Some("true" | "1" | "yes") => true,
        Some("false" | "0" | "no") => false,
        _ => fallback,
    }
}

/// 把表单合并回 `ChannelConfig` 副本。
///
/// 安全约束：所有密钥字段只取表单新输入；表单未修改时一律为 `None`（而非后端脱敏预览或原值），
/// 由服务端 `preserve_omitted_secrets` 恢复原密钥，绝不提交掩码字符串。
pub(crate) fn apply_form_fields(base: &ChannelConfig, fields: &[FormField]) -> ChannelConfig {
    let mut cfg = base.clone();
    if let Some(id) = field_value(fields, "id") {
        if !id.trim().is_empty() {
            cfg.id = id.trim().to_owned();
        } else if cfg.id.is_empty() {
            cfg.id = String::new();
        }
    }
    if let Some(value) = field_value(fields, "name") {
        cfg.name = opt_string(value);
    }
    if let Some(value) = field_value(fields, "workspace") {
        cfg.workspace = opt_string(value);
    }
    if let Some(value) = field_value(fields, "permission_mode") {
        cfg.permission_mode = value.trim().to_owned();
    }
    if let Some(value) = field_value(fields, "dm_policy") {
        cfg.dm_policy = value.trim().to_ascii_lowercase();
    }
    if let Some(value) = field_value(fields, "group_policy") {
        cfg.group_policy = value.trim().to_ascii_lowercase();
    }
    cfg.allow_all_users = field_bool(fields, "allow_all_users", cfg.allow_all_users);
    cfg.require_mention = field_bool(fields, "require_mention", cfg.require_mention);
    if let Some(value) = field_value(fields, "allowed_users") {
        cfg.allowed_users = parse_csv(value);
    }
    if let Some(value) = field_value(fields, "group_allowed_ids") {
        cfg.group_allowed_ids = parse_csv(value);
    }
    if let Some(value) = field_value(fields, "base_url") {
        cfg.base_url = opt_string(value);
    }
    if field_value(fields, "sandbox").is_some() {
        cfg.domain = if field_bool(fields, "sandbox", false) {
            "sandbox".to_owned()
        } else {
            "qq".to_owned()
        };
    }
    if let Some(value) = field_value(fields, "account_id") {
        cfg.account_id = opt_string(value);
    }
    if let Some(value) = field_value(fields, "app_id") {
        cfg.app_id = opt_string(value);
    }
    if let Some(value) = field_value(fields, "snowluma_mode") {
        if let Ok(mode) = blora_types::channels::normalize_snowluma_mode(value) {
            cfg.connection_mode = mode.to_owned();
        }
    }
    if let Some(value) = field_value(fields, "websocket_url") {
        cfg.websocket_url = opt_string(value);
    }
    if let Some(value) = field_value(fields, "domain") {
        cfg.domain = if value.trim() == "lark" {
            "lark".to_owned()
        } else {
            "feishu".to_owned()
        };
    }
    if let Some(value) = field_value(fields, "bot_id") {
        cfg.bot_id = opt_string(value);
    }
    if let Some(value) = field_value(fields, "server_url") {
        cfg.server_url = opt_string(value);
    }
    if let Some(value) = field_value(fields, "webhook_base_url") {
        cfg.webhook_base_url = opt_string(value);
    }
    if let Some(value) = field_value(fields, "webhook_listen") {
        cfg.webhook_listen = opt_string(value);
    }
    if let Some(value) = field_value(fields, "mention_patterns") {
        cfg.mention_patterns = parse_csv(value);
    }
    cfg.split_multiline = field_bool(fields, "split_multiline", cfg.split_multiline);

    cfg.token = opt_string(field_value(fields, "token").unwrap_or(""));
    cfg.app_secret = opt_string(field_value(fields, "app_secret").unwrap_or(""));
    cfg.secret = opt_string(field_value(fields, "secret").unwrap_or(""));
    cfg.password = opt_string(field_value(fields, "password").unwrap_or(""));
    cfg.encrypt_key = None;
    cfg.verification_token = None;
    cfg
}

fn field_choices(key: &str) -> &'static [&'static str] {
    match key {
        "permission_mode" => &["auto", "ask", "acceptEdits", "plan", "yolo"],
        "dm_policy" => &["pairing", "allowlist", "open", "disabled"],
        "group_policy" => &["disabled", "mention", "allowlist", "open", "pairing"],
        "domain" => &["feishu", "lark"],
        "snowluma_mode" => &["websocket", "websocket-reverse", "http-sse", "http-webhook"],
        "require_mention" | "allow_all_users" | "split_multiline" | "sandbox" => &["true", "false"],
        _ => &[],
    }
}

/// 用 Unicode 半块字符渲染二维码（带 2 模块白边）。
pub(crate) fn qr_halfblock_rows(url: &str) -> Vec<String> {
    if url.trim().is_empty() {
        return Vec::new();
    }
    let Ok(code) = QrCode::new(url.as_bytes()) else {
        return Vec::new();
    };
    const QUIET: usize = 2;
    let side = code.width() + QUIET * 2;
    let dark = |x: usize, y: usize| -> bool {
        if x < QUIET || y < QUIET || x >= QUIET + code.width() || y >= QUIET + code.width() {
            return false;
        }
        code[(x - QUIET, y - QUIET)] == qrcode::Color::Dark
    };
    let mut rows = Vec::with_capacity(side.div_ceil(2));
    let mut y = 0usize;
    while y < side {
        let mut line = String::with_capacity(side);
        for x in 0..side {
            let top = dark(x, y);
            let bottom = y + 1 < side && dark(x, y + 1);
            let ch = match (top, bottom) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            line.push(ch);
        }
        rows.push(line);
        y += 2;
    }
    rows
}

// ---------------------------------------------------------------------------
// 后台任务队列（UI 线程绝不阻塞 HTTP）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JobKey {
    List,
    Pairing,
    Mutation(u64),
    QrStart(QrKind),
    QrPoll(QrKind, String),
    Group,
    GroupMutation(u64),
    Deploy,
    DeployJob,
    DeployLogs,
    DeployTest,
    DeployStatusCommand,
}

struct JobResult {
    key: JobKey,
    outcome: JobOutcome,
}

pub(crate) enum JobOutcome {
    List(Result<Vec<ChannelStatusInfo>, String>),
    Pairing(Result<PairingSnapshot, String>),
    Groups(Result<GroupSnapshot, String>),
    GroupData {
        online: bool,
        groups: GroupSnapshot,
        timeline: Vec<GroupMessageRecord>,
        logs: Vec<GroupWakeLogRecord>,
        selected_key: Option<String>,
    },
    GroupUpdated(Result<String, String>),
    Saved {
        result: Result<ChannelStatusInfo, String>,
        is_create: bool,
    },
    Deleted(Result<(), String>),
    ActionDone {
        result: Result<ChannelStatusInfo, String>,
        verb: &'static str,
    },
    PairingChanged(Result<String, String>),
    QrStarted {
        kind: QrKind,
        result: Result<QrLoginStartResponse, String>,
    },
    QrPolled {
        kind: QrKind,
        login_id: String,
        result: Result<QrLoginStatusResponse, String>,
    },
    DeployStatus(Result<serde_json::Value, String>),
    DeployJob {
        result: Result<serde_json::Value, String>,
        submit: bool,
    },
    DeployLogs(Result<serde_json::Value, String>),
    DeployTest(Result<serde_json::Value, String>),
    DeployStatusCommand(Result<serde_json::Value, String>),
}

struct ChannelsJobs {
    tx: mpsc::Sender<JobResult>,
    rx: mpsc::Receiver<JobResult>,
    active: Vec<JobKey>,
    last_refresh: Option<Instant>,
    last_pairing_refresh: Option<Instant>,
    last_groups_refresh: Option<Instant>,
    last_qr_poll: Option<Instant>,
    last_qr_restart: Option<Instant>,
    last_group_refresh: Option<Instant>,
    next_mutation_seq: u64,
}

impl ChannelsJobs {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            active: Vec::new(),
            last_refresh: None,
            last_pairing_refresh: None,
            last_groups_refresh: None,
            last_qr_poll: None,
            last_qr_restart: None,
            last_group_refresh: None,
            next_mutation_seq: 1,
        }
    }

    fn is_active(&self, key: &JobKey) -> bool {
        self.active.iter().any(|item| item == key)
    }
}

impl Clone for ChannelsJobs {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl fmt::Debug for ChannelsJobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelsJobs")
            .field("active", &self.active)
            .finish()
    }
}

static CHANNELS_WAKE: std::sync::OnceLock<crate::event_pump::WakeSender> =
    std::sync::OnceLock::new();

fn channels_wake() -> Option<crate::event_pump::WakeSender> {
    CHANNELS_WAKE.get().cloned()
}

pub(crate) fn set_channels_wake(wake: crate::event_pump::WakeSender) {
    let _ = CHANNELS_WAKE.set(wake);
}

fn error_text(err: &DaemonClientError) -> String {
    match err {
        DaemonClientError::UnsupportedCapability { .. } => {
            "当前后台服务不支持 IM 渠道管理，请升级或重启新版 daemon".to_owned()
        }
        other => other.to_string(),
    }
}

fn no_client_message() -> String {
    "未连接后台 Daemon：渠道管理需在 daemon 模式下使用".to_owned()
}

pub(crate) fn spawn_job<F>(dialog: &mut ChannelsState, client: &DaemonClient, key: JobKey, work: F)
where
    F: FnOnce(DaemonClient) -> JobOutcome + Send + 'static,
{
    if dialog.jobs.is_active(&key) {
        return;
    }
    dialog.jobs.active.push(key.clone());
    let tx = dialog.jobs.tx.clone();
    let client = client.clone();
    let wake = channels_wake();
    std::thread::spawn(move || {
        let outcome = work(client);
        let _ = tx.send(JobResult { key, outcome });
        if let Some(wake) = wake {
            wake.notify();
        }
    });
}

fn spawn_list_refresh(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
    show_spinner: bool,
) {
    let Some(client) = client else {
        dialog.loading = false;
        dialog.status = no_client_message();
        return;
    };
    if show_spinner {
        dialog.loading = true;
    }
    dialog.jobs.last_refresh = Some(Instant::now());
    spawn_job(dialog, client, JobKey::List, |client| {
        JobOutcome::List(client.channels_list().map_err(|err| error_text(&err)))
    });
}

fn spawn_pairing_refresh(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    let Some(client) = client else {
        dialog.pairing_loading = false;
        return;
    };
    dialog.pairing_loading = true;
    dialog.jobs.last_pairing_refresh = Some(Instant::now());
    spawn_job(dialog, client, JobKey::Pairing, |client| {
        JobOutcome::Pairing(
            client
                .channels_pairing_list(None)
                .map_err(|err| error_text(&err)),
        )
    });
}

fn spawn_groups_refresh(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    let Some(client) = client else { return };
    dialog.jobs.last_groups_refresh = Some(Instant::now());
    spawn_job(dialog, client, JobKey::Pairing, |client| {
        JobOutcome::Groups(
            client
                .channels_groups_list(None)
                .map_err(|err| error_text(&err)),
        )
    });
}

fn spawn_group_refresh(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    let Some(client) = client else { return };
    let selected = dialog
        .selected_group()
        .map(|g| (g.channel_id.clone(), g.group_id.clone()));
    let selected_key = dialog.selected_group_key();
    dialog.jobs.last_group_refresh = Some(Instant::now());
    spawn_job(dialog, client, JobKey::Group, move |client| {
        let online = client
            .channels_qq_status()
            .ok()
            .and_then(|value| value.get("online").and_then(serde_json::Value::as_bool))
            .unwrap_or(false);
        let groups = client.channels_groups_list(None).unwrap_or_default();
        let (timeline, logs) = if let Some((channel_id, group_id)) = &selected {
            (
                client
                    .channels_group_timeline(channel_id, group_id, 80, None)
                    .unwrap_or_default(),
                client
                    .channels_group_wake_logs(Some(channel_id), Some(group_id), 60)
                    .unwrap_or_default(),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        JobOutcome::GroupData {
            online,
            groups,
            timeline,
            logs,
            selected_key,
        }
    });
}

fn refresh_both(dialog: &mut ChannelsState, client: Option<&DaemonClient>, show_spinner: bool) {
    spawn_list_refresh(dialog, client, show_spinner);
    spawn_pairing_refresh(dialog, client);
    spawn_groups_refresh(dialog, client);
}

fn next_mutation_job_key(dialog: &mut ChannelsState) -> JobKey {
    loop {
        let seq = dialog.jobs.next_mutation_seq.max(1);
        dialog.jobs.next_mutation_seq = seq.wrapping_add(1).max(1);
        let key = JobKey::Mutation(seq);
        if !dialog.jobs.is_active(&key) {
            return key;
        }
    }
}

// ---------------------------------------------------------------------------
// 面板状态
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct ChannelsState {
    pub screen: ChannelsScreen,
    pub items: Vec<ChannelStatusInfo>,
    pub selected: usize,
    pub detail_cursor: usize,
    pub permissions_cursor: usize,
    pub confirm_cursor: usize,
    pub platform_cursor: usize,
    pub feishu_mode_cursor: usize,
    pub fields: Vec<FormField>,
    pub field_cursor: usize,
    pub advanced_expanded: bool,
    pub text_editing: bool,
    pub is_new: bool,
    pub edit_return: EditReturn,
    pub pairing: PairingSnapshot,
    pub groups: GroupSnapshot,
    pub groups_cursor: usize,
    pub group_online: bool,
    pub group_cursor: usize,
    pub group_field: usize,
    pub group_edit: Option<(usize, String)>,
    pub group_timeline: Vec<GroupMessageRecord>,
    pub group_logs: Vec<GroupWakeLogRecord>,
    pub group_selected_key: Option<String>,
    pub group_pending_hint: bool,
    pub pairing_section: PairingSection,
    pub pairing_cursor: usize,
    pub loading: bool,
    pub pairing_loading: bool,
    pub busy: bool,
    pub status: String,
    pub error: Option<String>,
    pub qr_url: Option<String>,
    pub qr_login_id: Option<String>,
    pub qr_state: String,
    pub qr_message: Option<String>,
    pub qr_kind: QrKind,
    pub initialized: bool,
    pub deploy_status: serde_json::Value,
    pub deploy_job_id: Option<String>,
    pub deploy_cursor: usize,
    pub deploy_flavor: String,
    pub deploy_mode: String,
    pub deploy_consent: bool,
    pub sl_wizard: crate::snowluma_wizard::SlWizardState,
    base_config: ChannelConfig,
    editing_id: Option<String>,
    qr_target_channel: Option<String>,
    qr_base_url: Option<String>,
    pub(crate) jobs: ChannelsJobs,
}

impl Default for ChannelsState {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn suggest_channel_id(items: &[ChannelStatusInfo], platform: &str) -> String {
    let base = match platform {
        PLATFORM_WEIXIN => "weixin-main",
        PLATFORM_FEISHU => "feishu-main",
        PLATFORM_WECOM => "wecom-main",
        PLATFORM_BLUEBUBBLES => "bluebubbles-main",
        PLATFORM_QQ => "qq-main",
        PLATFORM_SNOWLUMA => "snowluma-main",
        _ => "channel-main",
    };
    if !items.iter().any(|item| item.config.id == base) {
        return base.to_owned();
    }
    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if !items.iter().any(|item| item.config.id == candidate) {
            return candidate;
        }
    }
    format!("{base}-new")
}

impl ChannelsState {
    pub(crate) fn new() -> Self {
        Self {
            screen: ChannelsScreen::List,
            items: Vec::new(),
            selected: 0,
            detail_cursor: 0,
            permissions_cursor: 0,
            confirm_cursor: 1,
            platform_cursor: 0,
            feishu_mode_cursor: 0,
            fields: Vec::new(),
            field_cursor: 0,
            advanced_expanded: false,
            text_editing: false,
            is_new: false,
            edit_return: EditReturn::List,
            groups: GroupSnapshot {
                pending: Vec::new(),
                approved: Vec::new(),
            },
            groups_cursor: 0,
            group_online: false,
            group_cursor: 0,
            group_field: 0,
            group_edit: None,
            group_timeline: Vec::new(),
            group_logs: Vec::new(),
            group_selected_key: None,
            group_pending_hint: false,
            pairing: PairingSnapshot {
                pending: Vec::new(),
                approved: Vec::new(),
            },
            pairing_section: PairingSection::Pending,
            pairing_cursor: 0,
            loading: false,
            pairing_loading: false,
            busy: false,
            status: String::new(),
            error: None,
            qr_url: None,
            qr_login_id: None,
            qr_state: String::new(),
            qr_message: None,
            qr_kind: QrKind::Weixin,
            deploy_status: serde_json::Value::Null,
            deploy_job_id: None,
            deploy_cursor: 0,
            deploy_flavor: "full".to_owned(),
            deploy_mode: "websocket".to_owned(),
            deploy_consent: false,
            sl_wizard: crate::snowluma_wizard::SlWizardState::default(),
            initialized: false,
            base_config: ChannelConfig::default(),
            editing_id: None,
            qr_target_channel: None,
            qr_base_url: None,
            jobs: ChannelsJobs::new(),
        }
    }

    pub(crate) fn selected_item(&self) -> Option<&ChannelStatusInfo> {
        self.items.get(self.selected)
    }

    pub(crate) fn base_config_platform(&self) -> &str {
        &self.base_config.platform
    }

    pub(crate) fn animating(&self) -> bool {
        let sl_busy = self.screen == ChannelsScreen::Deploy
            && (self.sl_wizard.testing
                || self
                    .sl_wizard
                    .job
                    .get("state")
                    .and_then(serde_json::Value::as_str)
                    == Some("running"));
        sl_busy
            || self.loading
            || self.busy
            || (self.screen == ChannelsScreen::Qr
                && matches!(
                    self.qr_state.as_str(),
                    "starting" | "wait" | "scanned" | "expired"
                ))
    }

    pub(crate) fn form_rows(&self) -> Vec<FormRow> {
        let mut rows = Vec::new();
        for (index, field) in self.fields.iter().enumerate() {
            if !field.advanced {
                rows.push(FormRow::Field(index));
            }
        }
        rows.push(FormRow::AdvancedToggle);
        if self.advanced_expanded {
            for (index, field) in self.fields.iter().enumerate() {
                if field.advanced {
                    rows.push(FormRow::Field(index));
                }
            }
        }
        rows
    }

    #[cfg(test)]
    pub(crate) fn visible_form_field_keys(&self) -> Vec<&str> {
        self.form_rows()
            .into_iter()
            .filter_map(|row| match row {
                FormRow::Field(index) => self.fields.get(index).map(|f| f.key.as_str()),
                FormRow::AdvancedToggle => None,
            })
            .collect()
    }

    fn detail_actions(&self) -> Vec<(DetailItem, &'static str)> {
        let mut menu = Vec::new();
        if let Some(item) = self.selected_item() {
            menu.push((
                DetailItem::ToggleRunning,
                if is_running_state(&item.state) {
                    "停止渠道"
                } else {
                    "启动渠道"
                },
            ));
        }
        menu.push((DetailItem::Edit, "编辑渠道"));
        if let Some(item) = self.selected_item() {
            match item.config.platform.as_str() {
                PLATFORM_WEIXIN => {
                    menu.push((DetailItem::QrLogin, "微信扫码登录 / 重新扫码"));
                }
                PLATFORM_FEISHU => {
                    menu.push((DetailItem::QrLogin, "飞书扫码建应用"));
                }
                PLATFORM_SNOWLUMA => {
                    menu.push((DetailItem::SnowLumaPanel, "QQ 扫码登录 / SnowLuma 管理面板"));
                }
                _ => {}
            }
            if !item.platform_permissions.is_empty() || item.config.platform == PLATFORM_QQ {
                menu.push((DetailItem::Permissions, "查看平台权限"));
            }
        }
        menu.push((DetailItem::Pairing, "私聊授权管理"));
        menu.push((DetailItem::Delete, "删除渠道"));
        menu.push((DetailItem::Back, "返回渠道列表"));
        menu
    }

    pub(crate) fn detail_menu_labels(&self) -> Vec<&'static str> {
        self.detail_actions()
            .into_iter()
            .map(|(_, label)| label)
            .collect()
    }

    pub(crate) fn form_row_hint(&self, row_index: usize) -> Option<String> {
        match self.form_rows().get(row_index) {
            Some(FormRow::Field(index)) => self.fields.get(*index).map(|f| f.hint.clone()),
            Some(FormRow::AdvancedToggle) => {
                Some("包含允许所有用户、白名单、群聊策略等平台高级项".to_owned())
            }
            None => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn active_form_field(&self) -> Option<&FormField> {
        match self.form_rows().get(self.field_cursor) {
            Some(FormRow::Field(index)) => self.fields.get(*index),
            _ => None,
        }
    }

    fn active_form_field_mut(&mut self) -> Option<&mut FormField> {
        let field_index = match self.form_rows().get(self.field_cursor) {
            Some(FormRow::Field(index)) => *index,
            _ => return None,
        };
        self.fields.get_mut(field_index)
    }

    fn active_pairing_len(&self) -> usize {
        match self.pairing_section {
            PairingSection::Pending => self.pairing.pending.len(),
            PairingSection::Approved => self.pairing.approved.len(),
        }
    }

    fn clamp_cursors(&mut self) {
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.detail_cursor = self
            .detail_cursor
            .min(self.detail_actions().len().saturating_sub(1));
        self.permissions_cursor = self
            .permissions_cursor
            .min(self.selected_permissions().len().saturating_sub(1));
        self.pairing_cursor = self
            .pairing_cursor
            .min(self.active_pairing_len().saturating_sub(1));
        self.field_cursor = self
            .field_cursor
            .min(self.form_rows().len().saturating_sub(1));
        self.group_cursor = self
            .group_cursor
            .min(self.groups.approved.len().saturating_sub(1));
        self.group_field = self.group_field.min(GROUP_ROW_COUNT.saturating_sub(1));
    }

    pub(crate) fn request_list_refresh(&mut self) {
        self.jobs.last_refresh = None;
    }

    pub(crate) fn qq_online(&self) -> bool {
        self.items.iter().any(|item| {
            (item.config.platform == PLATFORM_QQ || item.config.platform == PLATFORM_SNOWLUMA)
                && item.state == "online"
                && item.connected_at.is_some()
        })
    }

    pub(crate) fn selected_group(&self) -> Option<&GroupAuthView> {
        self.groups.approved.get(
            self.group_cursor
                .min(self.groups.approved.len().saturating_sub(1)),
        )
    }

    pub(crate) fn selected_group_key(&self) -> Option<String> {
        self.selected_group()
            .map(|g| format!("{}::{}", g.channel_id, g.group_id))
    }

    pub(crate) fn selected_permissions(&self) -> &[ChannelPermissionInfo] {
        self.selected_item()
            .map(|item| item.platform_permissions.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn group_permissions_for(
        &self,
        channel_id: &str,
        group_id: &str,
    ) -> &[ChannelPermissionInfo] {
        self.items
            .iter()
            .find(|item| item.config.id == channel_id)
            .and_then(|item| item.group_permissions.get(group_id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

pub(crate) const GROUP_FIELD_COUNT: usize = 11;
/// 群聊页可选行数：第 0 行是「当前群聊」选择器，第 1..=11 行对应 0..11 号配置字段。
pub(crate) const GROUP_ROW_COUNT: usize = GROUP_FIELD_COUNT + 1;

pub(crate) const fn group_row_for_field(field: usize) -> usize {
    field + 1
}

pub(crate) const fn group_field_for_row(row: usize) -> Option<usize> {
    if row == 0 || row > GROUP_FIELD_COUNT {
        None
    } else {
        Some(row - 1)
    }
}

fn screen_menu_len(dialog: &ChannelsState) -> usize {
    match dialog.screen {
        ChannelsScreen::List => dialog.items.len(),
        ChannelsScreen::Detail => dialog.detail_actions().len(),
        ChannelsScreen::Permissions => dialog.selected_permissions().len(),
        ChannelsScreen::DeleteConfirm => 2,
        ChannelsScreen::AddPlatform => SUPPORTED_PLATFORMS.len(),
        ChannelsScreen::AddFeishuMode => 2,
        ChannelsScreen::SnowlumaMode => 4,
        ChannelsScreen::Deploy => crate::snowluma_wizard::rows(dialog).len(),
        ChannelsScreen::Edit => dialog.form_rows().len(),
        ChannelsScreen::Pairing => dialog.active_pairing_len(),
        ChannelsScreen::Groups => dialog.groups.pending.len() + dialog.groups.approved.len(),
        ChannelsScreen::Group => dialog.groups.approved.len(),
        ChannelsScreen::Qr => 0,
    }
}

fn screen_cursor_mut(dialog: &mut ChannelsState) -> Option<&mut usize> {
    match dialog.screen {
        ChannelsScreen::List => Some(&mut dialog.selected),
        ChannelsScreen::Detail => Some(&mut dialog.detail_cursor),
        ChannelsScreen::Permissions => Some(&mut dialog.permissions_cursor),
        ChannelsScreen::DeleteConfirm => Some(&mut dialog.confirm_cursor),
        ChannelsScreen::AddPlatform => Some(&mut dialog.platform_cursor),
        ChannelsScreen::AddFeishuMode => Some(&mut dialog.feishu_mode_cursor),
        ChannelsScreen::SnowlumaMode => Some(&mut dialog.platform_cursor),
        ChannelsScreen::Deploy => Some(&mut dialog.sl_wizard.cursor),
        ChannelsScreen::Edit => Some(&mut dialog.field_cursor),
        ChannelsScreen::Pairing => Some(&mut dialog.pairing_cursor),
        ChannelsScreen::Groups => Some(&mut dialog.groups_cursor),
        ChannelsScreen::Group => Some(&mut dialog.group_cursor),
        ChannelsScreen::Qr => None,
    }
}

pub(crate) fn scroll_channels(state: &mut ChannelsState, up: bool) {
    if state.screen == ChannelsScreen::Edit && state.text_editing {
        return;
    }
    let max_idx = screen_menu_len(state).saturating_sub(1);
    if let Some(cursor) = screen_cursor_mut(state) {
        *cursor = if up {
            cursor.saturating_sub(1)
        } else {
            cursor.saturating_add(1).min(max_idx)
        };
    }
}

pub(crate) fn step_back(dialog: &mut ChannelsState) -> ChannelsInputOutcome {
    dialog.text_editing = false;
    dialog.sl_wizard.show_full_qr = false;
    dialog.error = None;
    match dialog.screen {
        ChannelsScreen::List => return ChannelsInputOutcome::CloseSettings,
        ChannelsScreen::Detail
        | ChannelsScreen::Pairing
        | ChannelsScreen::Groups
        | ChannelsScreen::Group
        | ChannelsScreen::AddPlatform => {
            dialog.screen = ChannelsScreen::List;
            dialog.status.clear();
        }
        ChannelsScreen::Permissions => {
            dialog.screen = if dialog.selected_item().is_some() {
                ChannelsScreen::Detail
            } else {
                ChannelsScreen::List
            };
            dialog.status.clear();
        }
        ChannelsScreen::DeleteConfirm => {
            dialog.screen = if dialog.selected_item().is_some() {
                ChannelsScreen::Detail
            } else {
                ChannelsScreen::List
            };
        }
        ChannelsScreen::AddFeishuMode | ChannelsScreen::SnowlumaMode => {
            dialog.screen = ChannelsScreen::AddPlatform;
        }
        ChannelsScreen::Deploy => {
            if dialog.sl_wizard.text_editing {
                dialog.sl_wizard.text_editing = false;
            } else if !dialog.sl_wizard.panel_mode {
                match dialog.sl_wizard.step {
                    1 => {
                        dialog.screen = ChannelsScreen::SnowlumaMode;
                    }
                    2 => {
                        dialog.sl_wizard.panel_mode = true;
                        dialog.sl_wizard.cursor = 0;
                    }
                    _ => {
                        dialog.screen = ChannelsScreen::List;
                        dialog.sl_wizard.panel_mode = true;
                        dialog.request_list_refresh();
                    }
                }
            } else if dialog.sl_wizard.uninstall_open {
                dialog.sl_wizard.uninstall_open = false;
            } else {
                dialog.screen = ChannelsScreen::List;
            }
            dialog.status.clear();
        }
        ChannelsScreen::Edit => {
            dialog.screen = match dialog.edit_return {
                EditReturn::List => ChannelsScreen::List,
                EditReturn::Detail if dialog.selected_item().is_some() => ChannelsScreen::Detail,
                EditReturn::Detail => ChannelsScreen::List,
                EditReturn::AddPlatform => ChannelsScreen::AddPlatform,
                EditReturn::AddFeishuMode => ChannelsScreen::AddFeishuMode,
                EditReturn::SnowlumaMode => ChannelsScreen::SnowlumaMode,
            };
            dialog.status = "已放弃未保存的修改".to_owned();
        }
        ChannelsScreen::Qr => {
            dialog.screen = ChannelsScreen::List;
            dialog.qr_login_id = None;
            dialog.qr_url = None;
            dialog.qr_state.clear();
            dialog.qr_message = None;
            dialog.loading = false;
            dialog.status = "已退出扫码流程".to_owned();
        }
    }
    ChannelsInputOutcome::Consumed
}

/// 当渠道分页首次激活时后台拉取数据（切换分页再回来保留已加载数据）。
pub(crate) fn init_channels_panel(state: &mut ChannelsState, client: Option<&DaemonClient>) {
    if state.initialized {
        return;
    }
    state.initialized = true;
    match client {
        Some(client) if client.supports("channels.manage") => {
            state.status = "正在加载渠道与配对信息…".to_owned();
            refresh_both(state, Some(client), true);
        }
        Some(_) => {
            state.loading = false;
            state.status = "当前后台服务版本过旧，不支持渠道管理；请重启新版 daemon".to_owned();
        }
        None => {
            state.loading = false;
            state.status = no_client_message();
        }
    }
}

pub(crate) struct ChannelsService {
    pub changed: bool,
    pub status: Option<String>,
}

fn apply_job_result(
    dialog: &mut ChannelsState,
    job: JobResult,
    client: Option<&DaemonClient>,
    service: &mut ChannelsService,
) {
    service.changed = true;
    match job.outcome {
        JobOutcome::List(result) => {
            dialog.loading = false;
            match result {
                Ok(items) => {
                    let prev_id = dialog.selected_item().map(|item| item.config.id.clone());
                    dialog.items = items;
                    if let Some(id) = prev_id
                        && let Some(idx) = dialog.items.iter().position(|item| item.config.id == id)
                    {
                        dialog.selected = idx;
                    }
                    dialog.clamp_cursors();
                    if dialog.status.starts_with("正在加载") {
                        dialog.status.clear();
                    }
                }
                Err(err) => {
                    if dialog.screen != ChannelsScreen::Edit {
                        dialog.error = Some(err);
                    }
                }
            }
        }
        JobOutcome::Pairing(result) => {
            dialog.pairing_loading = false;
            match result {
                Ok(snapshot) => {
                    dialog.pairing = snapshot;
                    dialog.clamp_cursors();
                }
                Err(err) => {
                    if dialog.screen == ChannelsScreen::Pairing {
                        dialog.status = format!("获取配对列表失败：{err}");
                    }
                }
            }
        }
        JobOutcome::Groups(result) => {
            if let Ok(snapshot) = result {
                dialog.groups = snapshot;
                dialog.clamp_cursors();
            }
        }
        JobOutcome::GroupData {
            online,
            groups,
            timeline,
            logs,
            selected_key,
        } => {
            dialog.group_online = online;
            dialog.groups = groups;
            if let Some(key) = selected_key
                && let Some(idx) = dialog
                    .groups
                    .approved
                    .iter()
                    .position(|g| format!("{}::{}", g.channel_id, g.group_id) == key)
            {
                dialog.group_cursor = idx;
            }
            dialog.clamp_cursors();
            dialog.group_timeline = timeline;
            dialog.group_logs = logs;
            dialog.group_pending_hint = !dialog.groups.pending.is_empty();
        }
        JobOutcome::GroupUpdated(result) => {
            dialog.busy = false;
            match result {
                Ok(msg) => {
                    dialog.status = msg.clone();
                    dialog.error = None;
                    service.status = Some(msg);
                }
                Err(err) => {
                    dialog.error = Some(err.clone());
                    dialog.status = err;
                }
            }
            spawn_group_refresh(dialog, client);
        }
        JobOutcome::Saved { result, is_create } => {
            dialog.busy = false;
            match result {
                Ok(info) => {
                    let id = info.config.id.clone();
                    if let Some(slot) = dialog.items.iter_mut().find(|item| item.config.id == id) {
                        *slot = info;
                    }
                    dialog.screen = ChannelsScreen::List;
                    dialog.text_editing = false;
                    dialog.error = None;
                    let msg = if is_create {
                        format!("已创建渠道 {id}")
                    } else {
                        format!("已保存渠道 {id}")
                    };
                    dialog.status = msg.clone();
                    service.status = Some(msg);
                    spawn_list_refresh(dialog, client, false);
                }
                Err(err) => {
                    dialog.error = Some(format!("保存失败：{err}"));
                }
            }
        }
        JobOutcome::Deleted(result) => {
            dialog.busy = false;
            match result {
                Ok(()) => {
                    dialog.screen = ChannelsScreen::List;
                    dialog.selected = dialog.selected.min(dialog.items.len().saturating_sub(1));
                    dialog.error = None;
                    let msg = "已删除渠道".to_owned();
                    dialog.status = msg.clone();
                    service.status = Some(msg);
                    spawn_list_refresh(dialog, client, false);
                }
                Err(err) => {
                    dialog.screen = ChannelsScreen::List;
                    dialog.error = Some(format!("删除渠道失败：{err}"));
                }
            }
        }
        JobOutcome::ActionDone { result, verb } => {
            dialog.busy = false;
            match result {
                Ok(info) => {
                    let id = info.config.id.clone();
                    if let Some(slot) = dialog.items.iter_mut().find(|item| item.config.id == id) {
                        *slot = info;
                    }
                    dialog.error = None;
                    let msg = format!("已{verb}渠道 {id}");
                    dialog.status = msg.clone();
                    service.status = Some(msg);
                    spawn_list_refresh(dialog, client, false);
                }
                Err(err) => {
                    dialog.error = Some(format!("{verb}失败：{err}"));
                    spawn_list_refresh(dialog, client, false);
                }
            }
        }
        JobOutcome::PairingChanged(result) => {
            dialog.busy = false;
            match result {
                Ok(msg) => {
                    dialog.status = msg.clone();
                    dialog.error = None;
                    service.status = Some(msg);
                }
                Err(err) => {
                    dialog.error = Some(err.clone());
                    dialog.status = err;
                }
            }
            spawn_pairing_refresh(dialog, client);
        }
        JobOutcome::QrStarted { kind, result } => {
            if dialog.screen != ChannelsScreen::Qr || dialog.qr_kind != kind {
                return;
            }
            if !matches!(dialog.qr_state.as_str(), "starting") && dialog.qr_login_id.is_some() {
                return;
            }
            dialog.loading = false;
            dialog.jobs.last_qr_restart = Some(Instant::now());
            match result {
                Ok(resp) => {
                    dialog.qr_login_id = Some(resp.login_id);
                    dialog.qr_url = Some(resp.qr_url);
                    dialog.qr_state = "wait".to_owned();
                    dialog.qr_message = None;
                    dialog.jobs.last_qr_poll = None;
                    dialog.error = None;
                    dialog.status = if kind == QrKind::Weixin {
                        "等待扫码…".to_owned()
                    } else {
                        "请使用飞书扫描二维码创建应用".to_owned()
                    };
                }
                Err(err) => {
                    dialog.qr_state = "failed".to_owned();
                    dialog.qr_message = Some(err);
                    dialog.status = "获取二维码失败，按 r 重试或 Esc 返回".to_owned();
                }
            }
        }
        JobOutcome::DeployStatus(_) => {
            let changed = crate::snowluma_wizard::apply_job_outcome(dialog, &job.outcome);
            if dialog.sl_wizard.show_full_qr {
                service.status = Some(dialog.status.clone());
            }
            service.changed |= changed;
        }
        JobOutcome::DeployJob { .. }
        | JobOutcome::DeployLogs(_)
        | JobOutcome::DeployTest(_)
        | JobOutcome::DeployStatusCommand(_) => {
            let changed = crate::snowluma_wizard::apply_job_outcome(dialog, &job.outcome);
            service.changed |= changed;
        }
        JobOutcome::QrPolled {
            kind,
            login_id,
            result,
        } => {
            if dialog.screen != ChannelsScreen::Qr
                || dialog.qr_kind != kind
                || dialog.qr_login_id.as_deref() != Some(login_id.as_str())
            {
                return;
            }
            if !matches!(dialog.qr_state.as_str(), "wait" | "scanned") {
                return;
            }
            match result {
                Ok(resp) => apply_qr_status(dialog, resp, client, service),
                Err(err) => {
                    dialog.qr_message = Some(format!("查询扫码状态失败：{err}"));
                    dialog.jobs.last_qr_poll = Some(Instant::now());
                }
            }
        }
    }
}

fn apply_qr_status(
    dialog: &mut ChannelsState,
    resp: QrLoginStatusResponse,
    client: Option<&DaemonClient>,
    service: &mut ChannelsService,
) {
    if let Some(url) = resp.qr_url.clone() {
        dialog.qr_url = Some(url);
    }
    match resp.status.as_str() {
        "wait" => {
            dialog.qr_state = "wait".to_owned();
            dialog.qr_message = resp.message;
            dialog.status = "等待扫码…".to_owned();
        }
        "scanned" => {
            dialog.qr_state = "scanned".to_owned();
            dialog.qr_message = resp.message;
            dialog.status = "已扫码，请在手机确认…".to_owned();
        }
        "expired" => {
            dialog.qr_state = "expired".to_owned();
            dialog.qr_message = Some("二维码已过期，正在自动刷新…".to_owned());
            dialog.status = "二维码已过期，正在自动刷新…".to_owned();
        }
        "confirmed" => {
            dialog.screen = ChannelsScreen::List;
            dialog.qr_login_id = None;
            dialog.qr_url = None;
            dialog.qr_state = "confirmed".to_owned();
            dialog.qr_message = None;
            dialog.loading = false;
            dialog.error = None;
            let msg = "渠道添加成功".to_owned();
            dialog.status = msg.clone();
            service.status = Some(msg);
            dialog.jobs.last_refresh = None;
            spawn_list_refresh(dialog, client, false);
        }
        "failed" => {
            dialog.qr_state = "failed".to_owned();
            dialog.qr_message = Some(
                resp.message
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| "扫码失败，请按 r 重试".to_owned()),
            );
            dialog.status = "扫码失败，按 r 重新获取二维码或 Esc 返回".to_owned();
        }
        other => {
            dialog.qr_state = other.to_owned();
            if let Some(text) = resp.message {
                dialog.qr_message = Some(text);
            }
        }
    }
}

/// 每帧调用：收取后台任务结果，并调度列表定时刷新与二维码轮询。
pub(crate) fn service_channels_state(
    slot: Option<&mut ChannelsState>,
    client: Option<&DaemonClient>,
    active: bool,
    group_active: bool,
) -> ChannelsService {
    let mut service = ChannelsService {
        changed: false,
        status: None,
    };
    let Some(dialog) = slot else {
        return service;
    };
    let mut drained = Vec::new();
    while let Ok(job) = dialog.jobs.rx.try_recv() {
        drained.push(job);
    }
    for job in drained {
        dialog.jobs.active.retain(|key| *key != job.key);
        apply_job_result(dialog, job, client, &mut service);
    }

    let Some(client) = client else {
        if active && !dialog.initialized {
            init_channels_panel(dialog, None);
            service.changed = true;
        }
        return service;
    };
    if !client.supports("channels.manage") {
        if active && !dialog.initialized {
            init_channels_panel(dialog, Some(client));
            service.changed = true;
        }
        return service;
    }

    if active && !dialog.initialized {
        init_channels_panel(dialog, Some(client));
        service.changed = true;
    }

    if group_active || dialog.screen == ChannelsScreen::Group {
        let due = dialog
            .jobs
            .last_group_refresh
            .is_none_or(|last| last.elapsed() >= LIST_POLL_INTERVAL);
        if due {
            spawn_group_refresh(dialog, Some(client));
        }
    }

    match dialog.screen {
        ChannelsScreen::List if active => {
            let due = dialog
                .jobs
                .last_refresh
                .is_none_or(|last| last.elapsed() >= LIST_POLL_INTERVAL);
            if due {
                spawn_list_refresh(dialog, Some(client), false);
            }
        }
        ChannelsScreen::Deploy => {
            crate::snowluma_wizard::service_tick(dialog, client);
        }
        ChannelsScreen::Detail if active => {
            let is_snowluma = dialog
                .selected_item()
                .is_some_and(|item| item.config.platform == PLATFORM_SNOWLUMA);
            let due = dialog
                .sl_wizard
                .last_poll
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(3));
            if is_snowluma && due && !dialog.loading {
                dialog.sl_wizard.last_poll = Some(Instant::now());
                refresh_snowluma_state(dialog, Some(client));
            }
        }
        ChannelsScreen::Qr => {
            if dialog.qr_state == "expired" {
                let due = dialog
                    .jobs
                    .last_qr_restart
                    .is_none_or(|last| last.elapsed() >= QR_RESTART_INTERVAL);
                if due {
                    dialog.jobs.last_qr_restart = Some(Instant::now());
                    let kind = dialog.qr_kind;
                    let target = dialog.qr_target_channel.clone();
                    let base_url = dialog.qr_base_url.clone();
                    start_qr_login(dialog, kind, target, base_url, Some(client));
                }
            } else if matches!(dialog.qr_state.as_str(), "wait" | "scanned")
                && let Some(login_id) = dialog.qr_login_id.clone()
            {
                let due = dialog
                    .jobs
                    .last_qr_poll
                    .is_none_or(|last| last.elapsed() >= QR_POLL_INTERVAL);
                if due {
                    dialog.jobs.last_qr_poll = Some(Instant::now());
                    let kind = dialog.qr_kind;
                    let key = JobKey::QrPoll(kind, login_id.clone());
                    spawn_job(dialog, client, key, move |client| {
                        let result = match kind {
                            QrKind::Weixin => client.weixin_qr_status(&login_id),
                            QrKind::Feishu => client.feishu_onboard_status(&login_id),
                        }
                        .map_err(|err| error_text(&err));
                        JobOutcome::QrPolled {
                            kind,
                            login_id,
                            result,
                        }
                    });
                }
            }
        }
        _ => {}
    }
    service
}

// ---------------------------------------------------------------------------
// 用户操作
// ---------------------------------------------------------------------------

fn start_qr_login(
    dialog: &mut ChannelsState,
    kind: QrKind,
    target_channel: Option<String>,
    base_url: Option<String>,
    client: Option<&DaemonClient>,
) {
    dialog.qr_kind = kind;
    dialog.qr_target_channel = target_channel.clone();
    dialog.qr_base_url = base_url.clone();
    dialog.qr_login_id = None;
    dialog.qr_url = None;
    dialog.qr_message = None;
    dialog.qr_state = "starting".to_owned();
    dialog.loading = true;
    dialog.busy = false;
    dialog.error = None;
    dialog.screen = ChannelsScreen::Qr;
    dialog.status = match kind {
        QrKind::Weixin => "正在获取微信二维码…".to_owned(),
        QrKind::Feishu => "正在生成飞书建应用二维码…".to_owned(),
    };
    let Some(client) = client else {
        dialog.loading = false;
        dialog.qr_state = "failed".to_owned();
        dialog.qr_message = Some(no_client_message());
        return;
    };
    dialog.jobs.last_qr_poll = Some(Instant::now());
    spawn_job(dialog, client, JobKey::QrStart(kind), move |client| {
        let result = match kind {
            QrKind::Weixin => {
                client.weixin_qr_start(target_channel.as_deref(), base_url.as_deref())
            }
            QrKind::Feishu => {
                client.feishu_onboard_start(target_channel.as_deref(), base_url.as_deref())
            }
        }
        .map_err(|err| error_text(&err));
        JobOutcome::QrStarted { kind, result }
    });
}

fn require_client(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
) -> Option<DaemonClient> {
    match client {
        Some(client) if client.supports("channels.manage") => Some(client.clone()),
        Some(_) => {
            dialog.error = Some("当前后台服务不支持渠道管理，请重启新版 daemon".to_owned());
            None
        }
        None => {
            dialog.error = Some(no_client_message());
            None
        }
    }
}

fn open_new_edit_form(dialog: &mut ChannelsState, platform: &str, return_to: EditReturn) {
    let id = suggest_channel_id(&dialog.items, platform);
    let mut cfg = ChannelConfig::new(platform, &id);
    cfg.permission_mode = "auto".to_owned();
    dialog.base_config = cfg.clone();
    dialog.is_new = true;
    dialog.editing_id = None;
    dialog.fields = build_form_fields(&cfg, &ChannelSecretPreviews::default(), true);
    dialog.field_cursor = 0;
    dialog.advanced_expanded = false;
    dialog.text_editing = false;
    dialog.edit_return = return_to;
    dialog.error = None;
    dialog.screen = ChannelsScreen::Edit;
    dialog.status = format!("填写{}信息，Ctrl+S 保存", platform_short_name(platform));
}

fn open_selected_edit_form(dialog: &mut ChannelsState, return_to: EditReturn) {
    let Some(info) = dialog.selected_item().cloned() else {
        dialog.status = "请先选择渠道".to_owned();
        return;
    };
    dialog.base_config = info.config.clone();
    dialog.is_new = false;
    dialog.editing_id = Some(info.config.id.clone());
    dialog.fields = build_form_fields(&info.config, &info.previews, false);
    dialog.field_cursor = 0;
    dialog.advanced_expanded = false;
    dialog.text_editing = false;
    dialog.edit_return = return_to;
    dialog.error = None;
    dialog.screen = ChannelsScreen::Edit;
    dialog.status = format!("编辑 {} · Ctrl+S 保存", info.config.id);
}

fn do_channel_action(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
    action: &'static str,
    verb: &'static str,
) {
    if dialog.busy {
        return;
    }
    let Some(item) = dialog.selected_item() else {
        dialog.status = "暂无渠道可操作，按 a 新增".to_owned();
        return;
    };
    let id = item.config.id.clone();
    let Some(client) = require_client(dialog, client) else {
        return;
    };
    dialog.busy = true;
    dialog.error = None;
    dialog.status = format!("正在{verb}渠道 {id}…");
    let key = next_mutation_job_key(dialog);
    spawn_job(dialog, &client, key, move |client| JobOutcome::ActionDone {
        result: client
            .channel_action(&id, action)
            .map_err(|err| error_text(&err)),
        verb,
    });
}

fn submit_form(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    if dialog.busy {
        return;
    }
    dialog.text_editing = false;
    let cfg = apply_form_fields(&dialog.base_config, &dialog.fields);
    if cfg.dm_policy == "open" && !cfg.allow_all_users {
        dialog.error =
            Some("私聊策略为 open（开放）时，请展开高级设置并开启「允许所有用户」".to_owned());
        return;
    }
    if let Err(err) = cfg.validate(false) {
        dialog.error = Some(err);
        return;
    }
    let Some(client) = require_client(dialog, client) else {
        return;
    };
    dialog.busy = true;
    dialog.error = None;
    let is_new = dialog.is_new;
    let target_id = dialog.editing_id.clone().unwrap_or_else(|| cfg.id.clone());
    dialog.status = if is_new {
        format!("正在创建渠道 {}…", cfg.id)
    } else {
        format!("正在保存渠道 {target_id}…")
    };
    let key = next_mutation_job_key(dialog);
    spawn_job(dialog, &client, key, move |client| {
        let result = if is_new {
            client.channel_create(&cfg)
        } else {
            client.channel_update(&target_id, &cfg)
        }
        .map_err(|err| error_text(&err));
        JobOutcome::Saved {
            result,
            is_create: is_new,
        }
    });
}

fn execute_delete(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    if dialog.busy {
        return;
    }
    let Some(id) = dialog.selected_item().map(|item| item.config.id.clone()) else {
        dialog.screen = ChannelsScreen::List;
        return;
    };
    let Some(client) = require_client(dialog, client) else {
        dialog.screen = ChannelsScreen::List;
        return;
    };
    dialog.busy = true;
    dialog.error = None;
    dialog.screen = ChannelsScreen::List;
    dialog.status = format!("正在删除渠道 {id}…");
    let key = next_mutation_job_key(dialog);
    spawn_job(dialog, &client, key, move |client| {
        JobOutcome::Deleted(
            client
                .channel_delete(&id)
                .map(|_| ())
                .map_err(|err| error_text(&err)),
        )
    });
}

fn do_approve(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    if dialog.busy {
        return;
    }
    let Some(item) = dialog.pairing.pending.get(dialog.pairing_cursor) else {
        dialog.status = "没有待批准的用户（←→ 可切换分区查看已授权用户）".to_owned();
        return;
    };
    let channel_id = item.channel_id.clone();
    let user_id = item.user_id.clone();
    let Some(client) = require_client(dialog, client) else {
        return;
    };
    dialog.busy = true;
    dialog.error = None;
    dialog.status = format!("正在批准用户 {user_id}…");
    let key = next_mutation_job_key(dialog);
    spawn_job(dialog, &client, key, move |client| {
        JobOutcome::PairingChanged(
            client
                .channels_pairing_approve(&channel_id, &user_id)
                .map(|_| format!("已批准用户 {user_id}"))
                .map_err(|err| format!("批准失败：{}", error_text(&err))),
        )
    });
}

fn do_revoke(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    if dialog.busy {
        return;
    }
    let Some(item) = dialog.pairing.approved.get(dialog.pairing_cursor) else {
        dialog.status = "没有可撤销的已授权用户（←→ 切换分区，x 撤销授权）".to_owned();
        return;
    };
    let channel_id = item.channel_id.clone();
    let user_id = item.user_id.clone();
    let Some(client) = require_client(dialog, client) else {
        return;
    };
    dialog.busy = true;
    dialog.error = None;
    dialog.status = format!("正在撤销用户 {user_id} 的授权…");
    let key = next_mutation_job_key(dialog);
    spawn_job(dialog, &client, key, move |client| {
        JobOutcome::PairingChanged(
            client
                .channels_pairing_revoke(&channel_id, &user_id)
                .map(|_| format!("已撤销用户 {user_id} 的授权"))
                .map_err(|err| format!("撤销失败：{}", error_text(&err))),
        )
    });
}

fn execute_detail_action(
    dialog: &mut ChannelsState,
    action: DetailItem,
    client: Option<&DaemonClient>,
) {
    match action {
        DetailItem::ToggleRunning => {
            let running = dialog
                .selected_item()
                .is_some_and(|item| is_running_state(&item.state));
            if running {
                do_channel_action(dialog, client, "stop", "停止");
            } else {
                do_channel_action(dialog, client, "start", "启动");
            }
        }
        DetailItem::Edit => open_selected_edit_form(dialog, EditReturn::Detail),
        DetailItem::Permissions => {
            dialog.screen = ChannelsScreen::Permissions;
            dialog.permissions_cursor = 0;
            dialog.error = None;
        }
        DetailItem::QrLogin => match dialog.selected_item() {
            Some(item) if item.config.platform == PLATFORM_WEIXIN => {
                let target = Some(item.config.id.clone());
                let base_url = item.config.base_url.clone();
                start_qr_login(dialog, QrKind::Weixin, target, base_url, client);
            }
            Some(item) if item.config.platform == PLATFORM_FEISHU => {
                start_qr_login(
                    dialog,
                    QrKind::Feishu,
                    Some(item.config.id.clone()),
                    None,
                    client,
                );
            }
            _ => {}
        },
        DetailItem::SnowLumaPanel => open_snowluma_panel(dialog, client),
        DetailItem::Pairing => {
            dialog.screen = ChannelsScreen::Pairing;
            dialog.pairing_section = PairingSection::Pending;
            dialog.pairing_cursor = 0;
            dialog.error = None;
            spawn_pairing_refresh(dialog, client);
        }
        DetailItem::Delete => {
            dialog.screen = ChannelsScreen::DeleteConfirm;
            dialog.confirm_cursor = 1;
            dialog.error = None;
        }
        DetailItem::Back => {
            dialog.screen = ChannelsScreen::List;
        }
    }
}

fn choose_platform(dialog: &mut ChannelsState, index: usize, client: Option<&DaemonClient>) {
    match SUPPORTED_PLATFORMS.get(index).copied() {
        Some(PLATFORM_WEIXIN) => start_qr_login(dialog, QrKind::Weixin, None, None, client),
        Some(PLATFORM_FEISHU) => {
            dialog.screen = ChannelsScreen::AddFeishuMode;
            dialog.feishu_mode_cursor = 0;
            dialog.error = None;
        }
        Some(PLATFORM_SNOWLUMA) => {
            dialog.screen = ChannelsScreen::SnowlumaMode;
            dialog.platform_cursor = 0;
            dialog.deploy_mode = "websocket".to_owned();
            dialog.deploy_flavor = "full".to_owned();
            dialog.deploy_consent = false;
            dialog.status = "选择 SnowLuma 接入方式（推荐部署向导）".to_owned();
        }
        Some(platform) => open_new_edit_form(dialog, platform, EditReturn::AddPlatform),
        None => {}
    }
}

fn cycle_choice_field(field: &mut FormField, forward: bool) {
    let choices = field_choices(&field.key);
    if choices.is_empty() {
        return;
    }
    let cur = choices
        .iter()
        .position(|item| *item == field.value.trim())
        .unwrap_or(0);
    let next = if forward {
        (cur + 1) % choices.len()
    } else {
        (cur + choices.len() - 1) % choices.len()
    };
    field.value = choices[next].to_owned();
}

pub(crate) fn paste_channels_text(dialog: &mut ChannelsState, text: &str) {
    if dialog.screen != ChannelsScreen::Edit {
        return;
    }
    dialog.text_editing = true;
    if let Some(field) = dialog.active_form_field_mut()
        && !field.locked
        && field_choices(&field.key).is_empty()
    {
        for ch in text.chars() {
            if ch != '\r' && ch != '\n' {
                field.value.push(ch);
            }
        }
    }
}

pub(crate) fn plain_char(key: KeyEvent, c: char) -> bool {
    matches!(key.code, KeyCode::Char(ch) if ch == c)
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn handle_edit_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
) -> ChannelsInputOutcome {
    let dialog = &mut settings.channels;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) {
        submit_form(dialog, client);
        return ChannelsInputOutcome::Consumed;
    }
    if ctrl && matches!(key.code, KeyCode::Char('v' | 'V')) {
        if let Some(text) = crate::read_clipboard_text() {
            paste_channels_text(dialog, &text);
        }
        return ChannelsInputOutcome::Consumed;
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        && key.code != KeyCode::Esc
    {
        return ChannelsInputOutcome::PassThrough;
    }

    if dialog.text_editing {
        match key.code {
            KeyCode::Enter | KeyCode::Esc => dialog.text_editing = false,
            KeyCode::Backspace => {
                if let Some(field) = dialog.active_form_field_mut() {
                    field.value.pop();
                }
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(field) = dialog.active_form_field_mut()
                    && !field.locked
                {
                    field.value.push(ch);
                }
            }
            KeyCode::Tab => {
                dialog.text_editing = false;
                settings.next_page(crate::settings::SETTINGS_PAGE_COUNT);
            }
            _ => {}
        }
        return ChannelsInputOutcome::Consumed;
    }

    match key.code {
        KeyCode::Up => scroll_channels(dialog, true),
        KeyCode::Down => scroll_channels(dialog, false),
        KeyCode::Left | KeyCode::Right => {
            let forward = key.code == KeyCode::Right;
            if matches!(
                dialog.form_rows().get(dialog.field_cursor),
                Some(FormRow::AdvancedToggle)
            ) {
                dialog.advanced_expanded = forward;
                dialog.clamp_cursors();
            } else if let Some(field) = dialog.active_form_field_mut() {
                cycle_choice_field(field, forward);
            }
        }
        KeyCode::Enter => {
            if matches!(
                dialog.form_rows().get(dialog.field_cursor),
                Some(FormRow::AdvancedToggle)
            ) {
                dialog.advanced_expanded = !dialog.advanced_expanded;
                dialog.clamp_cursors();
            } else if let Some(field) = dialog.active_form_field_mut() {
                if field.locked {
                    dialog.status = "渠道 ID 创建后不可修改".to_owned();
                } else if field_choices(&field.key).is_empty() {
                    dialog.text_editing = true;
                    dialog.status = "输入后按 Enter 或 Esc 确认，Ctrl+S 保存".to_owned();
                } else {
                    cycle_choice_field(field, true);
                }
            }
        }
        KeyCode::Esc => return step_back(dialog),
        _ => {}
    }
    ChannelsInputOutcome::Consumed
}

fn open_groups_screen(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    dialog.screen = ChannelsScreen::Groups;
    dialog.groups_cursor = 0;
    dialog.error = None;
    spawn_groups_refresh(dialog, client);
}

fn selected_group_target(dialog: &ChannelsState) -> Option<(String, String, bool)> {
    let plen = dialog.groups.pending.len();
    let cur = dialog.groups_cursor;
    if cur < plen {
        dialog
            .groups
            .pending
            .get(cur)
            .map(|g| (g.channel_id.clone(), g.group_id.clone(), true))
    } else {
        dialog
            .groups
            .approved
            .get(cur - plen)
            .map(|g| (g.channel_id.clone(), g.group_id.clone(), false))
    }
}

fn handle_groups_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
) -> ChannelsInputOutcome {
    let dialog = &mut settings.channels;
    match key.code {
        KeyCode::Up => scroll_channels(dialog, true),
        KeyCode::Down => scroll_channels(dialog, false),
        KeyCode::Left | KeyCode::Right => {
            let forward = key.code == KeyCode::Right;
            let plen = dialog.groups.pending.len();
            if let Some(g) = dialog
                .groups
                .approved
                .get(dialog.groups_cursor.saturating_sub(plen))
                .filter(|_| dialog.groups_cursor >= plen)
            {
                let (cid, gid) = (g.channel_id.clone(), g.group_id.clone());
                let next = if forward { "authorized" } else { "all" };
                if g.member_scope != next {
                    group_set_scope(dialog, client, cid, gid, next);
                }
            }
        }
        KeyCode::Enter => group_approve_selected(dialog, client, Some("all")),
        KeyCode::Char('a') if plain_char(key, 'a') => {
            group_approve_selected(dialog, client, Some("authorized"))
        }
        KeyCode::Char('m') if plain_char(key, 'm') => {
            toggle_selected_group_scope(dialog, client);
        }
        KeyCode::Char('x') | KeyCode::Delete => {
            if let Some((cid, gid, _)) = selected_group_target(dialog) {
                group_revoke_entry(dialog, client, cid, gid);
            } else {
                dialog.status = "当前没有可移除的群记录".to_owned();
            }
        }
        KeyCode::Char('r') if plain_char(key, 'r') => {
            spawn_groups_refresh(dialog, client);
            dialog.status = "正在刷新群授权…".to_owned();
        }
        KeyCode::Esc => return step_back(dialog),
        _ if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            return ChannelsInputOutcome::PassThrough;
        }
        _ => {}
    }
    ChannelsInputOutcome::Consumed
}

fn handle_group_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> ChannelsInputOutcome {
    let dialog = &mut settings.channels;
    if let Some((field, mut buffer)) = dialog.group_edit.take() {
        match key.code {
            KeyCode::Enter => {
                commit_group_field_edit(dialog, client, field, buffer);
            }
            KeyCode::Esc => {
                dialog.status = "已取消编辑".to_owned();
            }
            KeyCode::Backspace => {
                buffer.pop();
                dialog.group_edit = Some((field, buffer));
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                buffer.push(ch);
                dialog.group_edit = Some((field, buffer));
            }
            _ => {
                dialog.group_edit = Some((field, buffer));
            }
        }
        return ChannelsInputOutcome::Consumed;
    }
    match key.code {
        KeyCode::Up => {
            dialog.group_field = dialog.group_field.saturating_sub(1);
        }
        KeyCode::Down => {
            dialog.group_field = (dialog.group_field + 1).min(GROUP_ROW_COUNT - 1);
        }
        KeyCode::Left | KeyCode::Right => {
            let forward = key.code == KeyCode::Right;
            if dialog.group_field == 0 {
                switch_group(dialog, client, forward);
                status.clone_from(&dialog.status);
                return ChannelsInputOutcome::Consumed;
            }
            let Some(field) = group_field_for_row(dialog.group_field) else {
                return ChannelsInputOutcome::Consumed;
            };
            let Some(group) = dialog.selected_group().cloned() else {
                dialog.status = "暂无已批准群聊".to_owned();
                return ChannelsInputOutcome::Consumed;
            };
            match field {
                0 => {
                    let next = cycle_group_mode(&group.group_mode, forward);
                    submit_group_patch(
                        dialog,
                        client,
                        group.channel_id.clone(),
                        group.group_id.clone(),
                        GroupSettingsPatch {
                            group_mode: Some(next.to_owned()),
                            ..GroupSettingsPatch::default()
                        },
                    );
                }
                6 => {
                    if group.allow_at_all != forward {
                        submit_group_patch(
                            dialog,
                            client,
                            group.channel_id.clone(),
                            group.group_id.clone(),
                            GroupSettingsPatch {
                                allow_at_all: Some(forward),
                                ..GroupSettingsPatch::default()
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        KeyCode::Enter => {
            if dialog.group_field == 0 {
                switch_group(dialog, client, true);
                status.clone_from(&dialog.status);
                return ChannelsInputOutcome::Consumed;
            }
            let Some(field) = group_field_for_row(dialog.group_field) else {
                return ChannelsInputOutcome::Consumed;
            };
            let Some(group) = dialog.selected_group().cloned() else {
                dialog.status = "暂无已批准群聊".to_owned();
                return ChannelsInputOutcome::Consumed;
            };
            match field {
                0 => {
                    let next = cycle_group_mode(&group.group_mode, true);
                    submit_group_patch(
                        dialog,
                        client,
                        group.channel_id.clone(),
                        group.group_id.clone(),
                        GroupSettingsPatch {
                            group_mode: Some(next.to_owned()),
                            ..GroupSettingsPatch::default()
                        },
                    );
                }
                6 => submit_group_patch(
                    dialog,
                    client,
                    group.channel_id.clone(),
                    group.group_id.clone(),
                    GroupSettingsPatch {
                        allow_at_all: Some(!group.allow_at_all),
                        ..GroupSettingsPatch::default()
                    },
                ),
                field => {
                    dialog.group_edit = Some((field, group_field_value(&group, field)));
                    dialog.status = "输入后按 Enter 保存，Esc 取消".to_owned();
                }
            }
        }
        KeyCode::Char('r') if plain_char(key, 'r') => {
            dialog.jobs.last_group_refresh = None;
            spawn_group_refresh(dialog, client);
            dialog.status = "正在刷新群聊数据…".to_owned();
        }
        KeyCode::Char('c') if plain_char(key, 'c') => {
            if let Some(group) = dialog.selected_group().cloned() {
                let Some(client) = require_client(dialog, client) else {
                    return ChannelsInputOutcome::Consumed;
                };
                let key = next_group_mutation_key(dialog);
                let (cid, gid) = (group.channel_id.clone(), group.group_id.clone());
                dialog.busy = true;
                dialog.status = format!("正在清空群 {} 时间线…", group.group_id);
                spawn_job(dialog, &client, key, move |client| {
                    JobOutcome::GroupUpdated(
                        client
                            .channels_group_clear_timeline(&cid, &gid)
                            .map(|_| format!("已清空群 {gid} 时间线"))
                            .map_err(|err| error_text(&err)),
                    )
                });
            }
        }
        KeyCode::Esc => {
            if settings.page == crate::settings::GROUP_SETTINGS_PAGE {
                return ChannelsInputOutcome::PassThrough;
            }
            return step_back(dialog);
        }
        _ if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            return ChannelsInputOutcome::PassThrough;
        }
        _ => {}
    }
    status.clone_from(&dialog.status);
    ChannelsInputOutcome::Consumed
}

fn switch_group(dialog: &mut ChannelsState, client: Option<&DaemonClient>, forward: bool) {
    let len = dialog.groups.approved.len();
    if len == 0 {
        dialog.status = "暂无已批准群聊".to_owned();
        return;
    }
    let current = dialog.group_cursor.min(len - 1);
    dialog.group_cursor = if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    };
    dialog.group_timeline.clear();
    dialog.group_logs.clear();
    spawn_group_refresh(dialog, client);
}

fn cycle_group_mode(current: &str, forward: bool) -> &'static str {
    const MODES: [&str; 3] = ["mention", "observe", "proactive"];
    let Some(index) = MODES.iter().position(|mode| *mode == current) else {
        return "mention";
    };
    let next = if forward {
        (index + 1) % MODES.len()
    } else {
        (index + MODES.len() - 1) % MODES.len()
    };
    MODES[next]
}

pub(crate) fn group_field_value(group: &GroupAuthView, field: usize) -> String {
    match field {
        0 => group.group_mode.clone(),
        1 => group.proactive_min_interval_secs.to_string(),
        2 => group.proactive_max_per_hour.to_string(),
        3 => group.quiet_hours.clone().unwrap_or_default(),
        4 => group.wake_keywords.join(", "),
        5 => group.wake_aliases.join(", "),
        6 => if group.allow_at_all { "true" } else { "false" }.to_owned(),
        7 => group.wake_classifier_provider.clone().unwrap_or_default(),
        8 => group.wake_classifier_model.clone().unwrap_or_default(),
        9 => group.patrol_interval_secs.to_string(),
        10 => format!("{:.2}", group.wake_sample_probability),
        _ => String::new(),
    }
}

fn next_group_mutation_key(dialog: &mut ChannelsState) -> JobKey {
    loop {
        let seq = dialog.jobs.next_mutation_seq.max(1);
        dialog.jobs.next_mutation_seq = seq.wrapping_add(1).max(1);
        let key = JobKey::GroupMutation(seq);
        if !dialog.jobs.is_active(&key) {
            return key;
        }
    }
}

fn submit_group_patch(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
    channel_id: String,
    group_id: String,
    patch: GroupSettingsPatch,
) {
    if dialog.busy {
        return;
    }
    let Some(client) = require_client(dialog, client) else {
        return;
    };
    let key = next_group_mutation_key(dialog);
    dialog.busy = true;
    dialog.error = None;
    dialog.status = format!("正在更新群 {group_id}…");
    spawn_job(dialog, &client, key, move |client| {
        JobOutcome::GroupUpdated(
            client
                .channels_group_settings(&channel_id, &group_id, &patch)
                .map(|view| {
                    format!(
                        "已更新群 {}：{}（{}）",
                        view.group_id,
                        view.group_mode_label(),
                        view.group_mode
                    )
                })
                .map_err(|err| error_text(&err)),
        )
    });
}

fn commit_group_field_edit(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
    field: usize,
    buffer: String,
) {
    let Some(group) = dialog.selected_group().cloned() else {
        return;
    };
    let value = buffer.trim().to_owned();
    let parse_list = |raw: &str| -> Vec<String> {
        raw.split([',', '\n', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let patch = match field {
        1 => match value.parse::<u64>() {
            Ok(n) if n >= 5 => GroupSettingsPatch {
                proactive_min_interval_secs: Some(n),
                ..GroupSettingsPatch::default()
            },
            _ => {
                dialog.status = "最小间隔必须是不小于 5 的整数".to_owned();
                return;
            }
        },
        2 => match value.parse::<u32>() {
            Ok(n) if n >= 1 => GroupSettingsPatch {
                proactive_max_per_hour: Some(n),
                ..GroupSettingsPatch::default()
            },
            _ => {
                dialog.status = "每小时上限必须是不小于 1 的整数".to_owned();
                return;
            }
        },
        3 => GroupSettingsPatch {
            quiet_hours: Some(value.clone()),
            ..GroupSettingsPatch::default()
        },
        4 => GroupSettingsPatch {
            wake_keywords: Some(parse_list(&value)),
            ..GroupSettingsPatch::default()
        },
        5 => GroupSettingsPatch {
            wake_aliases: Some(parse_list(&value)),
            ..GroupSettingsPatch::default()
        },
        7 => GroupSettingsPatch {
            wake_classifier_provider: Some(value.clone()),
            ..GroupSettingsPatch::default()
        },
        8 => GroupSettingsPatch {
            wake_classifier_model: Some(value.clone()),
            ..GroupSettingsPatch::default()
        },
        9 => match value.parse::<u64>() {
            Ok(n) => GroupSettingsPatch {
                patrol_interval_secs: Some(n),
                ..GroupSettingsPatch::default()
            },
            Err(_) => {
                dialog.status = "巡场间隔必须是非负整数（0 关闭）".to_owned();
                return;
            }
        },
        10 => match value.parse::<f64>() {
            Ok(p) if (0.0..=1.0).contains(&p) => GroupSettingsPatch {
                wake_sample_probability: Some(p),
                ..GroupSettingsPatch::default()
            },
            _ => {
                dialog.status = "抽样概率必须是 0 到 1 之间的数字".to_owned();
                return;
            }
        },
        _ => return,
    };
    submit_group_patch(
        dialog,
        client,
        group.channel_id.clone(),
        group.group_id.clone(),
        patch,
    );
}

fn toggle_selected_group_scope(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    if let Some((cid, gid, is_pending)) = selected_group_target(dialog) {
        if is_pending {
            group_approve_selected(dialog, client, Some("authorized"));
            return;
        }
        let cur_scope = dialog
            .groups
            .approved
            .iter()
            .find(|g| g.group_id == gid && g.channel_id == cid)
            .map(|g| g.member_scope.as_str())
            .unwrap_or("authorized");
        let next = if cur_scope == "all" {
            "authorized"
        } else {
            "all"
        };
        group_set_scope(dialog, client, cid, gid, next);
    } else {
        dialog.status = "请先选择一个群".to_owned();
    }
}

fn group_approve_selected(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
    scope: Option<&str>,
) {
    if let Some((cid, gid, is_pending)) = selected_group_target(dialog) {
        if !is_pending {
            toggle_selected_group_scope(dialog, client);
            return;
        }
        let scope = scope.unwrap_or("all");
        if let Some(client) = client {
            match client.channels_group_approve(&cid, &gid, Some(scope)) {
                Ok(v) => {
                    dialog.status = format!(
                        "已允许群 {} 使用（{}）",
                        short_group_id(&v.group_id),
                        scope_label(&v.member_scope)
                    );
                    dialog.error = None;
                }
                Err(e) => {
                    dialog.status = format!("批准群失败：{e}");
                    dialog.error = Some(format!("批准群失败：{e}"));
                }
            }
            spawn_groups_refresh(dialog, Some(client));
        }
    } else {
        dialog.status = "当前没有待批准的群申请".to_owned();
    }
}

pub(crate) fn short_group_id(gid: &str) -> String {
    let chars: Vec<char> = gid.chars().collect();
    if chars.len() <= 16 {
        return gid.to_owned();
    }
    let tail: String = chars[chars.len() - 6..].iter().collect();
    format!("{}…{}", chars[..8].iter().collect::<String>(), tail)
}

pub(crate) fn scope_label(scope: &str) -> &'static str {
    if scope == "all" {
        "所有人可用"
    } else {
        "仅私聊已授权成员"
    }
}

fn group_set_scope(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
    cid: String,
    gid: String,
    scope: &str,
) {
    if let Some(client) = client {
        match client.channels_group_scope(&cid, &gid, scope) {
            Ok(v) => {
                dialog.status = format!(
                    "已把群 {} 设为「{}」",
                    short_group_id(&v.group_id),
                    scope_label(&v.member_scope)
                );
                dialog.error = None;
            }
            Err(e) => dialog.error = Some(format!("切换群权限失败：{e}")),
        }
        spawn_groups_refresh(dialog, Some(client));
    }
}

fn group_revoke_entry(
    dialog: &mut ChannelsState,
    client: Option<&DaemonClient>,
    cid: String,
    gid: String,
) {
    if let Some(client) = client {
        match client.channels_group_revoke(&cid, &gid) {
            Ok(_) => {
                dialog.status =
                    format!("已移除群 {} 的授权（群内将不能使用）", short_group_id(&gid));
                dialog.error = None;
            }
            Err(e) => dialog.error = Some(format!("移除失败：{e}")),
        }
        spawn_groups_refresh(dialog, Some(client));
    }
}

fn do_approve_user_at(dialog: &mut ChannelsState, client: Option<&DaemonClient>, index: usize) {
    dialog.pairing_section = PairingSection::Pending;
    dialog.pairing_cursor = index;
    do_approve(dialog, client);
}

fn do_revoke_user_at(dialog: &mut ChannelsState, client: Option<&DaemonClient>, index: usize) {
    dialog.pairing_section = PairingSection::Approved;
    dialog.pairing_cursor = index;
    do_revoke(dialog, client);
}

fn handle_pairing_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
) -> ChannelsInputOutcome {
    let dialog = &mut settings.channels;
    match key.code {
        KeyCode::Up => scroll_channels(dialog, true),
        KeyCode::Down => scroll_channels(dialog, false),
        KeyCode::Left | KeyCode::Right => {
            dialog.pairing_section = match dialog.pairing_section {
                PairingSection::Pending => PairingSection::Approved,
                PairingSection::Approved => PairingSection::Pending,
            };
            let len = match dialog.pairing_section {
                PairingSection::Pending => dialog.pairing.pending.len(),
                PairingSection::Approved => dialog.pairing.approved.len(),
            };
            dialog.pairing_cursor = dialog.pairing_cursor.min(len.saturating_sub(1));
            dialog.error = None;
        }
        KeyCode::Char('b') if plain_char(key, 'b') => {
            dialog.pairing_section = match dialog.pairing_section {
                PairingSection::Pending => PairingSection::Approved,
                PairingSection::Approved => PairingSection::Pending,
            };
            dialog.pairing_cursor = 0;
        }
        KeyCode::Enter => do_approve(dialog, client),
        KeyCode::Char('x') if plain_char(key, 'x') => do_revoke(dialog, client),
        KeyCode::Char('r') if plain_char(key, 'r') => {
            spawn_pairing_refresh(dialog, client);
            dialog.status = "正在刷新私聊授权列表…".to_owned();
        }
        KeyCode::Esc => return step_back(dialog),
        _ if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            return ChannelsInputOutcome::PassThrough;
        }
        _ => {}
    }
    ChannelsInputOutcome::Consumed
}

/// 渠道分页按键处理；仅在 `settings.page == CHANNELS_SETTINGS_PAGE` 或群聊分页时接管。
pub(crate) fn handle_channels_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> ChannelsInputOutcome {
    if !(settings.page == crate::settings::CHANNELS_SETTINGS_PAGE
        || settings.page == crate::settings::GROUP_SETTINGS_PAGE)
        || settings.minimized
    {
        return ChannelsInputOutcome::PassThrough;
    }
    if key.code == KeyCode::Tab {
        if settings.channels.text_editing {
            settings.channels.text_editing = false;
        }
        settings.channels.group_edit = None;
        settings.next_page(crate::settings::SETTINGS_PAGE_COUNT);
        *status = "已切换设置分页".to_owned();
        return ChannelsInputOutcome::Consumed;
    }
    if key.code == KeyCode::BackTab {
        settings.channels.text_editing = false;
        settings.channels.group_edit = None;
        let count = crate::settings::SETTINGS_PAGE_COUNT;
        settings.page = (settings.page + count - 1) % count;
        settings.selected = 0;
        return ChannelsInputOutcome::Consumed;
    }
    if settings.page == crate::settings::GROUP_SETTINGS_PAGE {
        return handle_group_key(settings, key, client, status);
    }

    match settings.channels.screen {
        ChannelsScreen::Edit => return handle_edit_key(settings, key, client),
        ChannelsScreen::Pairing => return handle_pairing_key(settings, key, client),
        ChannelsScreen::Groups => return handle_groups_key(settings, key, client),
        ChannelsScreen::Group => return handle_group_key(settings, key, client, status),
        ChannelsScreen::SnowlumaMode => {
            return handle_snowluma_mode_key(settings, key, client, status);
        }
        ChannelsScreen::Deploy => {
            return crate::snowluma_wizard::handle_deploy_key(settings, key, client, status);
        }
        _ => {}
    }

    let dialog = &mut settings.channels;
    match dialog.screen {
        ChannelsScreen::List => match key.code {
            KeyCode::Up => scroll_channels(dialog, true),
            KeyCode::Down => scroll_channels(dialog, false),
            KeyCode::Enter => {
                if dialog.selected_item().is_some() {
                    dialog.screen = ChannelsScreen::Detail;
                    dialog.detail_cursor = 0;
                    dialog.error = None;
                } else {
                    dialog.status = "尚未配置渠道，按 a 添加渠道".to_owned();
                }
            }
            KeyCode::Esc => return step_back(dialog),
            _ if plain_char(key, 'a') => {
                dialog.screen = ChannelsScreen::AddPlatform;
                dialog.platform_cursor = 0;
                dialog.error = None;
            }
            _ if plain_char(key, 'g') => {
                open_groups_screen(dialog, client);
            }
            _ if plain_char(key, 'G') => {
                if dialog.qq_online() {
                    settings.page = crate::settings::GROUP_SETTINGS_PAGE;
                    dialog.screen = ChannelsScreen::Group;
                    dialog.group_edit = None;
                    dialog.jobs.last_group_refresh = None;
                    dialog.status = "正在加载群聊监控数据…".to_owned();
                } else {
                    dialog.status =
                        "QQ / SnowLuma 渠道未在线，群聊监控入口需至少一个在线".to_owned();
                }
            }
            _ if plain_char(key, 'p') => {
                dialog.screen = ChannelsScreen::Pairing;
                dialog.pairing_section = PairingSection::Pending;
                dialog.pairing_cursor = 0;
                dialog.error = None;
                spawn_pairing_refresh(dialog, client);
            }
            _ if plain_char(key, 'r') || key.code == KeyCode::F(5) => {
                refresh_both(dialog, client, true);
                dialog.status = "正在刷新渠道列表…".to_owned();
            }
            _ if plain_char(key, 'j') => scroll_channels(dialog, false),
            _ if plain_char(key, 'k') => scroll_channels(dialog, true),
            _ if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                return ChannelsInputOutcome::PassThrough;
            }
            _ => {}
        },
        ChannelsScreen::Detail => match key.code {
            KeyCode::Up => scroll_channels(dialog, true),
            KeyCode::Down => scroll_channels(dialog, false),
            KeyCode::Enter => {
                let items = dialog.detail_actions();
                if let Some((action, _)) = items.get(dialog.detail_cursor).copied() {
                    execute_detail_action(dialog, action, client);
                }
            }
            KeyCode::Esc => return step_back(dialog),
            _ if plain_char(key, 'r') => {
                spawn_list_refresh(dialog, client, true);
                dialog.status = "正在刷新渠道状态…".to_owned();
            }
            _ if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                return ChannelsInputOutcome::PassThrough;
            }
            _ => {}
        },
        ChannelsScreen::Permissions => match key.code {
            KeyCode::Up => scroll_channels(dialog, true),
            KeyCode::Down => scroll_channels(dialog, false),
            KeyCode::Esc => return step_back(dialog),
            _ if plain_char(key, 'r') => {
                spawn_list_refresh(dialog, client, true);
                dialog.status = "正在刷新平台权限…".to_owned();
            }
            _ if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                return ChannelsInputOutcome::PassThrough;
            }
            _ => {}
        },
        ChannelsScreen::DeleteConfirm => match key.code {
            KeyCode::Up | KeyCode::Left => {
                dialog.confirm_cursor = dialog.confirm_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Right => {
                dialog.confirm_cursor = (dialog.confirm_cursor + 1).min(1);
            }
            KeyCode::Enter => {
                if dialog.confirm_cursor == 0 {
                    execute_delete(dialog, client);
                } else {
                    step_back(dialog);
                }
            }
            KeyCode::Esc => return step_back(dialog),
            _ if plain_char(key, 'y') => execute_delete(dialog, client),
            _ => {}
        },
        ChannelsScreen::AddPlatform => match key.code {
            KeyCode::Up => scroll_channels(dialog, true),
            KeyCode::Down => scroll_channels(dialog, false),
            KeyCode::Enter => {
                let cursor = dialog.platform_cursor;
                choose_platform(dialog, cursor, client);
            }
            KeyCode::Esc => return step_back(dialog),
            _ if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                return ChannelsInputOutcome::PassThrough;
            }
            _ => {}
        },
        ChannelsScreen::AddFeishuMode => match key.code {
            KeyCode::Up => scroll_channels(dialog, true),
            KeyCode::Down => scroll_channels(dialog, false),
            KeyCode::Enter => {
                if dialog.feishu_mode_cursor == 0 {
                    start_qr_login(dialog, QrKind::Feishu, None, None, client);
                } else {
                    open_new_edit_form(dialog, PLATFORM_FEISHU, EditReturn::AddFeishuMode);
                }
            }
            KeyCode::Esc => return step_back(dialog),
            _ if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                return ChannelsInputOutcome::PassThrough;
            }
            _ => {}
        },
        ChannelsScreen::Qr => {
            if plain_char(key, 'r') {
                let kind = dialog.qr_kind;
                let target = dialog.qr_target_channel.clone();
                let base_url = dialog.qr_base_url.clone();
                start_qr_login(dialog, kind, target, base_url, client);
            } else if key.code == KeyCode::Esc {
                return step_back(dialog);
            }
        }
        _ => {}
    }
    status.clone_from(&settings.channels.status);
    ChannelsInputOutcome::Consumed
}

fn start_snowluma_deploy(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    dialog.sl_wizard.default_mode = dialog.deploy_mode.clone();
    dialog.sl_wizard.panel_mode = false;
    dialog.sl_wizard.step = 1;
    dialog.sl_wizard.cursor = 0;
    dialog.sl_wizard.text_editing = false;
    dialog.sl_wizard.advanced_expanded = false;
    dialog.sl_wizard.notice = None;
    dialog.sl_wizard.job = serde_json::Value::Null;
    dialog.sl_wizard.field_cache.clear();
    dialog
        .sl_wizard
        .field_cache
        .insert("flavor".into(), dialog.deploy_flavor.clone());
    dialog
        .sl_wizard
        .field_cache
        .insert("snowluma_mode".into(), dialog.deploy_mode.clone());
    dialog.sl_wizard.field_cache.insert(
        "accept_consent".into(),
        if dialog.deploy_consent {
            "true"
        } else {
            "false"
        }
        .into(),
    );
    let status = dialog.deploy_status.clone();
    dialog.sl_wizard.fields =
        crate::snowluma_wizard::initial_step1_fields(&status, &dialog.sl_wizard.field_cache);
    dialog.screen = ChannelsScreen::Deploy;
    dialog.sl_wizard.last_poll = None;
    dialog.status = "SnowLuma · 默认配置即可一键部署（Ctrl+S 或选中「一键部署并接入」）".to_owned();
    refresh_snowluma_state(dialog, client);
}

fn open_snowluma_panel(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    dialog.screen = ChannelsScreen::Deploy;
    dialog.sl_wizard.panel_mode = true;
    dialog.sl_wizard.show_full_qr = false;
    dialog.sl_wizard.cursor = 0;
    dialog.sl_wizard.text_editing = false;
    dialog.sl_wizard.uninstall_open = false;
    dialog.sl_wizard.manage_open = false;
    dialog.sl_wizard.last_poll = None;
    dialog.status =
        "SnowLuma 管理后台 · Enter / o 打开 WebUI 自动登录 · m 更多管理 · Esc 返回".to_owned();
    refresh_snowluma_state(dialog, client);
}

fn refresh_snowluma_state(dialog: &mut ChannelsState, client: Option<&DaemonClient>) {
    let Some(client) = client.filter(|c| c.supports("channels.manage")).cloned() else {
        return;
    };
    dialog.loading = true;
    spawn_job(dialog, &client, JobKey::Deploy, move |client| {
        JobOutcome::DeployStatus(client.snowluma_deploy_status().map_err(|e| error_text(&e)))
    });
}

fn open_snowluma_manual_form(dialog: &mut ChannelsState) {
    let mut cfg = ChannelConfig::new(
        PLATFORM_SNOWLUMA,
        &suggest_channel_id(&dialog.items, PLATFORM_SNOWLUMA),
    );
    cfg.connection_mode = dialog.deploy_mode.clone();
    open_new_edit_form(dialog, PLATFORM_SNOWLUMA, EditReturn::SnowlumaMode);
    dialog.base_config = cfg.clone();
    dialog.fields = build_form_fields(&cfg, &ChannelSecretPreviews::default(), true);
}

fn handle_snowluma_mode_key(
    settings: &mut SettingsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> ChannelsInputOutcome {
    let dialog = &mut settings.channels;
    match key.code {
        KeyCode::Up => dialog.platform_cursor = dialog.platform_cursor.saturating_sub(1),
        KeyCode::Down => dialog.platform_cursor = (dialog.platform_cursor + 1).min(3),
        KeyCode::Esc => return step_back(dialog),
        KeyCode::Enter => match dialog.platform_cursor {
            0 | 1 => {
                dialog.deploy_flavor = if dialog.platform_cursor == 1 {
                    "lite".to_owned()
                } else {
                    "full".to_owned()
                };
                start_snowluma_deploy(dialog, client);
                *status = dialog.status.clone();
                return ChannelsInputOutcome::Consumed;
            }
            2 => {
                open_snowluma_manual_form(dialog);
                status.clone_from(&dialog.status);
                return ChannelsInputOutcome::Consumed;
            }
            _ => {
                open_snowluma_panel(dialog, client);
                *status = dialog.status.clone();
                return ChannelsInputOutcome::Consumed;
            }
        },
        _ if plain_char(key, 'm') => {
            let modes = ["websocket", "websocket-reverse", "http-sse", "http-webhook"];
            let cur = modes
                .iter()
                .position(|m| *m == dialog.deploy_mode)
                .unwrap_or(0);
            dialog.deploy_mode = modes[(cur + 1) % modes.len()].to_owned();
        }
        _ if plain_char(key, 'c') => {
            dialog.deploy_consent = !dialog.deploy_consent;
        }
        _ if plain_char(key, 'o') => {
            open_snowluma_panel(dialog, client);
            *status = dialog.status.clone();
            return ChannelsInputOutcome::Consumed;
        }
        _ => {}
    }
    dialog.status = format!(
        "SnowLuma · 默认模式 {}（m 切换）· 许可协议：{}（c 切换）",
        dialog.deploy_mode,
        if dialog.deploy_consent {
            "已同意"
        } else {
            "未同意"
        },
    );
    *status = dialog.status.clone();
    ChannelsInputOutcome::Consumed
}

pub(crate) fn handle_channels_paste(settings: &mut SettingsDialog, text: &str) -> bool {
    if !(settings.page == crate::settings::CHANNELS_SETTINGS_PAGE
        || settings.page == crate::settings::GROUP_SETTINGS_PAGE)
    {
        return false;
    }
    if settings.page == crate::settings::GROUP_SETTINGS_PAGE
        || settings.channels.screen == ChannelsScreen::Group
    {
        if let Some((field, buffer)) = settings.channels.group_edit.take() {
            settings.channels.group_edit = Some((field, format!("{buffer}{text}")));
            return true;
        }
        return false;
    }
    if settings.channels.screen == ChannelsScreen::Deploy {
        crate::snowluma_wizard::paste_text(&mut settings.channels, text);
        return true;
    }
    if settings.channels.screen != ChannelsScreen::Edit {
        return false;
    }
    paste_channels_text(&mut settings.channels, text);
    true
}

pub(crate) fn handle_channels_pointer(
    settings: &mut SettingsDialog,
    hit: Option<&Hit>,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> ChannelsInputOutcome {
    if !(settings.page == crate::settings::CHANNELS_SETTINGS_PAGE
        || settings.page == crate::settings::GROUP_SETTINGS_PAGE)
        || settings.minimized
    {
        return ChannelsInputOutcome::PassThrough;
    }
    let Some(hit) = hit else {
        return ChannelsInputOutcome::PassThrough;
    };
    if let Hit::SettingsTab(index) = hit {
        settings.channels.text_editing = false;
        settings.channels.group_edit = None;
        settings.select_page(*index, crate::settings::SETTINGS_PAGE_COUNT);
        return ChannelsInputOutcome::Consumed;
    }
    let Hit::ChannelsSettingsRow(row) = hit else {
        return ChannelsInputOutcome::PassThrough;
    };
    if let ChannelsRow::Quick(action) = row {
        settings.channels.text_editing = false;
        return run_quick_action(settings, *action, client, status);
    }
    if settings.channels.text_editing {
        settings.channels.text_editing = false;
    }
    let group_page = settings.page == crate::settings::GROUP_SETTINGS_PAGE;
    let dialog = &mut settings.channels;
    match (*row, dialog.screen) {
        (ChannelsRow::GroupItem(index), _)
            if group_page || dialog.screen == ChannelsScreen::Group =>
        {
            if index < dialog.groups.approved.len() {
                dialog.group_cursor = index;
                dialog.group_timeline.clear();
                dialog.group_logs.clear();
                spawn_group_refresh(dialog, client);
            }
        }
        (ChannelsRow::GroupField(index), _)
            if group_page || dialog.screen == ChannelsScreen::Group =>
        {
            dialog.group_field = index.min(GROUP_ROW_COUNT - 1);
        }
        (ChannelsRow::Item(index), ChannelsScreen::List) => {
            if index < dialog.items.len() {
                dialog.selected = index;
                dialog.screen = ChannelsScreen::Detail;
                dialog.detail_cursor = 0;
            }
        }
        (ChannelsRow::Menu(index), ChannelsScreen::Detail) => {
            if index < dialog.detail_actions().len() {
                let execute = dialog.detail_cursor == index;
                dialog.detail_cursor = index;
                if execute {
                    if let Some((action, _)) = dialog.detail_actions().get(index).copied() {
                        execute_detail_action(dialog, action, client);
                    }
                }
            }
        }
        (ChannelsRow::Permission(index), ChannelsScreen::Permissions) => {
            if index < dialog.selected_permissions().len() {
                dialog.permissions_cursor = index;
            }
        }
        (ChannelsRow::Menu(index), ChannelsScreen::DeleteConfirm) => {
            if index < 2 {
                dialog.confirm_cursor = index;
            }
        }
        (ChannelsRow::Platform(index), ChannelsScreen::AddPlatform) => {
            if index < SUPPORTED_PLATFORMS.len() {
                dialog.platform_cursor = index;
                choose_platform(dialog, index, client);
            }
        }
        (ChannelsRow::SnowlumaWizardRow(index), ChannelsScreen::Deploy) => {
            crate::snowluma_wizard::handle_pointer_row(settings, index, client, status);
            return ChannelsInputOutcome::Consumed;
        }
        (ChannelsRow::SnowlumaMode(index), ChannelsScreen::SnowlumaMode) => {
            if index < 4 {
                dialog.platform_cursor = index;
                match index {
                    2 => open_snowluma_manual_form(dialog),
                    3 => open_snowluma_panel(dialog, client),
                    _ => {
                        dialog.deploy_flavor = if index == 1 {
                            "lite".to_owned()
                        } else {
                            "full".to_owned()
                        };
                        start_snowluma_deploy(dialog, client);
                    }
                }
            }
        }
        (ChannelsRow::FeishuMode(index), ChannelsScreen::AddFeishuMode) => {
            if index < 2 {
                dialog.feishu_mode_cursor = index;
            }
        }
        (ChannelsRow::Field(index), ChannelsScreen::Edit) => {
            if index < dialog.form_rows().len() {
                dialog.field_cursor = index;
            }
        }
        (ChannelsRow::PairingPending(index), ChannelsScreen::Pairing) => {
            dialog.pairing_section = PairingSection::Pending;
            if index < dialog.pairing.pending.len() {
                dialog.pairing_cursor = index;
            }
        }
        (ChannelsRow::PairingApproved(index), ChannelsScreen::Pairing) => {
            dialog.pairing_section = PairingSection::Approved;
            if index < dialog.pairing.approved.len() {
                dialog.pairing_cursor = index;
            }
        }
        (ChannelsRow::GroupPending(index), ChannelsScreen::Groups) => {
            if index < dialog.groups.pending.len() {
                dialog.groups_cursor = index;
            }
        }
        (ChannelsRow::GroupApproved(index), ChannelsScreen::Groups) => {
            let flat = dialog.groups.pending.len() + index;
            if flat < dialog.groups.pending.len() + dialog.groups.approved.len() {
                dialog.groups_cursor = flat;
            }
        }
        (ChannelsRow::GroupScopePick { index, scope }, ChannelsScreen::Groups) => {
            let flat = dialog.groups.pending.len() + index;
            if let Some(g) = dialog.groups.approved.get(index) {
                dialog.groups_cursor = flat;
                let (cid, gid) = (g.channel_id.clone(), g.group_id.clone());
                group_set_scope(dialog, client, cid, gid, scope);
            }
        }
        (ChannelsRow::GroupApproveWith { index, scope }, ChannelsScreen::Groups) => {
            if index < dialog.groups.pending.len() {
                dialog.groups_cursor = index;
                group_approve_selected(dialog, client, Some(scope));
            }
        }
        (ChannelsRow::GroupRevokeBtn(index), ChannelsScreen::Groups) => {
            let target = if index < dialog.groups.pending.len() {
                dialog
                    .groups
                    .pending
                    .get(index)
                    .map(|g| (g.channel_id.clone(), g.group_id.clone()))
            } else {
                dialog
                    .groups
                    .approved
                    .get(index - dialog.groups.pending.len())
                    .map(|g| (g.channel_id.clone(), g.group_id.clone()))
            };
            if let Some((cid, gid)) = target {
                group_revoke_entry(dialog, client, cid, gid);
            }
        }
        (ChannelsRow::PairingApproveBtn(index), ChannelsScreen::Pairing) => {
            do_approve_user_at(dialog, client, index);
        }
        (ChannelsRow::PairingRevokeBtn(index), ChannelsScreen::Pairing) => {
            do_revoke_user_at(dialog, client, index);
        }
        _ => return ChannelsInputOutcome::PassThrough,
    }
    status.clone_from(&dialog.status);
    if dialog.error.is_some() {
        if let Some(err) = &dialog.error {
            *status = err.clone();
        }
    }
    ChannelsInputOutcome::Consumed
}

fn run_quick_action(
    settings: &mut SettingsDialog,
    action: ChannelsQuick,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> ChannelsInputOutcome {
    if settings.page == crate::settings::GROUP_SETTINGS_PAGE
        || settings.channels.screen == ChannelsScreen::Group
    {
        let key = match action {
            ChannelsQuick::Refresh => KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            ChannelsQuick::Revoke => KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
            ChannelsQuick::Back => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            _ => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        };
        return handle_channels_key(settings, key, client, status);
    }
    if matches!(action, ChannelsQuick::Group) {
        if settings.channels.qq_online() {
            settings.page = crate::settings::GROUP_SETTINGS_PAGE;
            settings.channels.screen = ChannelsScreen::Group;
            settings.channels.group_edit = None;
            settings.channels.jobs.last_group_refresh = None;
            settings.channels.status = "正在加载群聊监控数据…".to_owned();
        } else {
            settings.channels.status =
                "QQ / SnowLuma 渠道未在线，群聊监控入口需至少一个在线".to_owned();
        }
        *status = settings.channels.status.clone();
        return ChannelsInputOutcome::Consumed;
    }
    if settings.channels.screen == ChannelsScreen::Groups {
        let key = match action {
            ChannelsQuick::Approve => Some(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            ChannelsQuick::ApproveAll => {
                Some(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
            }
            ChannelsQuick::Revoke => Some(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            _ => None,
        };
        if let Some(key) = key {
            return handle_channels_key(settings, key, client, status);
        }
    }
    if settings.channels.screen == ChannelsScreen::Deploy {
        if matches!(action, ChannelsQuick::Save) {
            crate::snowluma_wizard::trigger_primary(settings, client, status);
            return ChannelsInputOutcome::Consumed;
        }
        let key = match action {
            ChannelsQuick::Back => {
                if settings.channels.sl_wizard.text_editing {
                    settings.channels.sl_wizard.text_editing = false;
                    settings.channels.status = "已确认输入".to_owned();
                    *status = settings.channels.status.clone();
                    return ChannelsInputOutcome::Consumed;
                }
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
            }
            ChannelsQuick::Refresh => KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            _ => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        };
        return handle_channels_key(settings, key, client, status);
    }
    if settings.channels.screen == ChannelsScreen::Pairing {
        let dialog = &mut settings.channels;
        match action {
            ChannelsQuick::Approve => {
                dialog.pairing_section = PairingSection::Pending;
                dialog.pairing_cursor = dialog
                    .pairing_cursor
                    .min(dialog.pairing.pending.len().saturating_sub(1));
            }
            ChannelsQuick::Revoke => {
                dialog.pairing_section = PairingSection::Approved;
                dialog.pairing_cursor = dialog
                    .pairing_cursor
                    .min(dialog.pairing.approved.len().saturating_sub(1));
            }
            _ => {}
        }
    }
    let key = match action {
        ChannelsQuick::Add => KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        ChannelsQuick::Pairing => KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        ChannelsQuick::Groups => KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        ChannelsQuick::Group => KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE),
        ChannelsQuick::Refresh | ChannelsQuick::QrRefresh => {
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)
        }
        ChannelsQuick::Back => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        ChannelsQuick::Save => KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        ChannelsQuick::Approve => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        ChannelsQuick::ApproveAll => KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        ChannelsQuick::Revoke => KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
    };
    handle_channels_key(settings, key, client, status)
}

/// 供渲染与提示共用的当前屏上下文提示。
pub(crate) fn channels_hint(settings: &SettingsDialog) -> &'static str {
    let dialog = &settings.channels;
    if dialog.screen == ChannelsScreen::Edit && dialog.text_editing {
        return "输入中 · Enter/Esc 确认输入 · Ctrl+S 保存 · Tab 切页";
    }
    match dialog.screen {
        ChannelsScreen::List => {
            "↑↓ 选择 · Enter 管理 · a 新增 · p 私聊授权 · g 群聊授权 · r 刷新 · Esc 返回"
        }
        ChannelsScreen::Detail => "↑↓ 选择 · Enter 执行 · Esc 返回列表",
        ChannelsScreen::Permissions => "↑↓ 浏览权限 · r 刷新 · Esc 返回详情",
        ChannelsScreen::DeleteConfirm => "↑↓ 选择 · Enter 确认/取消 · Esc 取消删除",
        ChannelsScreen::AddPlatform => "↑↓ 选择平台 · Enter 下一步 · Esc 返回列表 · Tab 切页",
        ChannelsScreen::AddFeishuMode => "↑↓ 选择方式 · Enter 下一步 · Esc 返回 · Tab 切页",
        ChannelsScreen::SnowlumaMode => {
            "↑↓ 选择 · Enter 进入/管理 · m 切默认模式 · c 同意协议 · Esc 返回"
        }
        ChannelsScreen::Deploy => {
            if settings.channels.sl_wizard.text_editing {
                "输入中 · Enter/Esc 确认输入 · Ctrl+V 粘贴 · Ctrl+S 确认并部署"
            } else if settings.channels.sl_wizard.panel_mode {
                "↑↓ 选择 · Enter 执行 · p 密码 · u 卸载 · r 刷新 · Esc 返回"
            } else if settings.channels.sl_wizard.step == 1 {
                "↑↓ 选择 · Enter/←→ 修改 · Ctrl+S 一键部署 · Esc 返回"
            } else {
                "↑↓ 选择 · Enter 执行 · Esc 返回/完成 · r 刷新"
            }
        }
        ChannelsScreen::Edit => "↑↓ 字段 · ←→ 选项/展开 · Enter 编辑 · Ctrl+S 保存 · Esc 返回",
        ChannelsScreen::Qr => "r 重新获取二维码 · Esc 返回列表",
        ChannelsScreen::Pairing => {
            "点击右侧按钮批准/撤销 · ↑↓ 选择 · ←→ 切栏 · Enter 批准 · Esc 返回"
        }
        ChannelsScreen::Groups => {
            "直接点击权限按钮即可切换 · ↑↓ 选择 · Enter 批准为所有人可用 · Esc 返回"
        }
        ChannelsScreen::Group => {
            "↑↓ 选行 · ←→ 切换/调整 · Enter 编辑/切换 · r 刷新 · c 清空时间线 · Esc 返回"
        }
    }
}

pub(crate) fn group_hint(settings: &SettingsDialog) -> &'static str {
    let dialog = &settings.channels;
    if dialog.group_edit.is_some() {
        return "输入中 · Enter 保存 · Esc 取消 · Tab 切页";
    }
    if !(dialog.group_online || dialog.qq_online()) {
        return "QQ 渠道未在线 · 请先在渠道分页连接 QQ 机器人 · Tab 切页";
    }
    if dialog.group_field == 0 {
        return "↑↓ 选行 · ←→ 切换群聊 · Enter 下一个群 · r 刷新 · c 清空时间线 · Tab 切页";
    }
    "↑↓ 选行 · ←→ 调整/切换 · Enter 编辑/切换 · r 刷新 · c 清空时间线 · Tab 切页"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::{DialogId, DialogStack};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    fn sample_info(id: &str, platform: &str, state: &str) -> ChannelStatusInfo {
        ChannelStatusInfo {
            config: ChannelConfig::new(platform, id),
            previews: ChannelSecretPreviews::default(),
            state: state.to_owned(),
            last_error: None,
            connected_at: None,
            platform_permissions: Vec::new(),
            group_permissions: Default::default(),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn render_channels(settings: &SettingsDialog, tick: u64) -> String {
        compact_text(settings, tick).0
    }

    fn compact_text(settings: &SettingsDialog, tick: u64) -> (String, crate::view::HitMap) {
        use crate::theme::Theme;
        use crate::view::FrameModel;
        let theme = Theme::dark();
        let sidebar = crate::view::SidebarState::default();
        let mut terminal = Terminal::new(TestBackend::new(110, 40)).unwrap();
        let mut out_hits = crate::view::HitMap::default();
        terminal
            .draw(|frame| {
                let model = FrameModel {
                    suppress_cursor: false,
                    dialog_stack: &[DialogId::Settings],
                    workspace: std::path::Path::new("."),
                    sessions: &[],
                    index: 0,
                    sidebar: &sidebar,
                    right_panel: None,
                    mobile_drawer: Default::default(),
                    drawer_progress: 0.0,
                    projection: None,
                    pending: &[],
                    input: "",
                    status: "",
                    notice: None,
                    paste_preview: None,
                    image_attachments: &[],
                    image_zoom: None,
                    passport_dialog: None,
                    provider_dialog: None,
                    add_provider_dialog: None,
                    theme_dialog: None,
                    connect_dialog: None,
                    context_dialog: None,
                    harness_dialog: None,
                    mcp_dialog: None,
                    permission_dialog: None,
                    settings_dialog: Some(settings),
                    tool_dialog: None,
                    tool_detail_dialog: None,
                    slash_hits: &[],
                    slash_selected: 0,
                    mentions: None,
                    search: None,
                    hide_tools: false,
                    message_roles: false,
                    reduce_motion: true,
                    scroll: 0,
                    permission_mode: blora_policy::PermissionMode::Auto,
                    model: "",
                    provider: "",
                    mode_menu: None,
                    project_picker: None,
                    folder_picker: None,
                    question_dialog: None,
                    session_picker: None,
                    git_dialog: None,
                    git_status: None,
                    user_label: "you",
                    running: false,
                    tick,
                    pointer: None,
                    text_selection: None,
                };
                out_hits = crate::view::render_settings_page(
                    frame,
                    Rect::new(0, 0, 110, 40),
                    &model,
                    settings,
                    &theme,
                );
            })
            .unwrap();
        let mut text = String::new();
        for cell in &terminal.backend().buffer().content {
            for ch in cell.symbol().chars() {
                if !ch.is_whitespace() {
                    text.push(ch);
                }
            }
        }
        (text, out_hits)
    }

    fn assert_no_braille(text: &str) {
        assert!(
            !text.chars().any(|c| ('\u{2800}'..='\u{28FF}').contains(&c)),
            "rendered text must not contain braille spinner characters: {text}"
        );
    }

    #[test]
    fn channels_permissions_screen_and_group_permissions_render() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        let mut item = sample_info("qq-1", PLATFORM_QQ, "online");
        item.platform_permissions = vec![
            ChannelPermissionInfo::new(
                "qq.group_base",
                "群聊/C2C 基础事件",
                blora_types::channels::ChannelPermissionStatus::Available,
            )
            .with_code("1<<25"),
            ChannelPermissionInfo::new(
                "qq.interaction_events",
                "消息按钮互动事件",
                blora_types::channels::ChannelPermissionStatus::Unavailable,
            )
            .with_code("1<<26")
            .with_detail("4014 未开通"),
        ];
        item.group_permissions.insert(
            "G1".to_owned(),
            vec![
                ChannelPermissionInfo::new(
                    "qq.group.recv_scope",
                    "群聊全量消息",
                    blora_types::channels::ChannelPermissionStatus::Unknown,
                )
                .with_detail("待同步"),
            ],
        );
        settings.channels.items = vec![item];
        let list_text = render_channels(&settings, 0);
        assert!(list_text.contains("权限1可用"), "{list_text}");
        assert!(list_text.contains("1不可用"), "{list_text}");

        settings.channels.screen = ChannelsScreen::Detail;
        let detail_text = render_channels(&settings, 0);
        assert!(detail_text.contains("平台权限"), "{detail_text}");
        assert!(detail_text.contains("查看平台权限"), "{detail_text}");

        let mut status = String::new();
        let menu = settings.channels.detail_menu_labels();
        let perm_idx = menu
            .iter()
            .position(|label| *label == "查看平台权限")
            .expect("permissions menu item");
        settings.channels.detail_cursor = perm_idx;
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Permissions);
        let perm_text = render_channels(&settings, 0);
        assert_no_braille(&perm_text);
        assert!(perm_text.contains("群聊/C2C基础事件"), "{perm_text}");
        assert!(perm_text.contains("1<<26"), "{perm_text}");

        handle_channels_key(&mut settings, key(KeyCode::Down), None, &mut status);
        let second_perm_text = render_channels(&settings, 0);
        assert!(
            second_perm_text.contains("4014未开通"),
            "{second_perm_text}"
        );

        handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Detail);

        // Group page renders per-group permission items.
        settings.page = crate::settings::GROUP_SETTINGS_PAGE;
        settings.channels.screen = ChannelsScreen::Group;
        settings.channels.group_online = true;
        settings.channels.groups.approved = vec![GroupAuthView {
            channel_id: "qq-1".to_owned(),
            platform: PLATFORM_QQ.to_owned(),
            group_id: "G1".to_owned(),
            status: "approved".to_owned(),
            member_scope: "all".to_owned(),
            group_mode: "mention".to_owned(),
            ..GroupAuthView::default()
        }];
        let group_text = render_channels(&settings, 0);
        assert!(group_text.contains("平台权限"), "{group_text}");
        assert!(group_text.contains("群聊全量消息"), "{group_text}");
    }

    #[test]
    fn channels_default_list_is_clean_and_navigation_screens_flow() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.items = vec![
            sample_info("fs-1", "feishu", "online"),
            sample_info("wc-1", "wecom", "stopped"),
        ];
        let list_text = render_channels(&settings, 0);
        assert_no_braille(&list_text);
        assert!(list_text.contains("消息渠道"));
        assert!(list_text.contains("飞书"));
        assert!(list_text.contains("●"));
        assert!(
            !list_text.contains("Token"),
            "list must not contain form fields"
        );
        assert!(!list_text.contains("WebHook") && !list_text.contains("允许所有用户"));

        let mut status = String::new();
        // a -> AddPlatform -> select wecom (index 2) -> Edit
        assert_eq!(
            handle_channels_key(&mut settings, key(KeyCode::Char('a')), None, &mut status),
            ChannelsInputOutcome::Consumed
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::AddPlatform);
        assert!(render_channels(&settings, 0).contains("个人微信"));
        settings.channels.platform_cursor = 2;
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Edit);
        assert_eq!(settings.channels.base_config_platform(), PLATFORM_WECOM);
        assert!(settings.channels.base_config.id.starts_with("wecom"));

        // Advanced fields collapsed by default.
        let keys = settings.channels.visible_form_field_keys();
        assert!(!keys.contains(&"allow_all_users"));
        assert!(!keys.contains(&"group_policy"));
        assert!(keys.contains(&"name") && keys.contains(&"dm_policy"));
        assert!(settings.channels.form_rows().len() <= 9);

        // Esc leaves Edit (not closes settings), then Esc on List closes settings.
        handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::AddPlatform);
        handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::List);
        assert_eq!(
            handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status),
            ChannelsInputOutcome::CloseSettings
        );
    }

    #[test]
    fn channels_feishu_platform_choice_offers_qr_or_manual_form() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        let mut status = String::new();
        settings.channels.screen = ChannelsScreen::AddPlatform;
        settings.channels.platform_cursor = 1;
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::AddFeishuMode);
        settings.channels.feishu_mode_cursor = 1;
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Edit);
        assert_eq!(settings.channels.base_config_platform(), PLATFORM_FEISHU);
        handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::AddFeishuMode);

        settings.channels.platform_cursor = 0;
        settings.channels.screen = ChannelsScreen::AddPlatform;
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Qr);
        // 无 daemon client 时后台任务立即失败并给出提示，不阻塞 UI。
        assert_eq!(settings.channels.qr_state, "failed");
    }

    #[test]
    fn channels_detail_menu_reflects_running_and_delete_defaults_to_cancel() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.items = vec![sample_info("wx-1", "weixin", "online")];
        settings.channels.screen = ChannelsScreen::Detail;
        let labels = settings.channels.detail_menu_labels();
        assert_eq!(labels[0], "停止渠道");
        assert!(labels.contains(&"微信扫码登录 / 重新扫码"));

        settings.channels.items[0].state = "stopped".to_owned();
        let labels = settings.channels.detail_menu_labels();
        assert_eq!(labels[0], "启动渠道");

        // Detail menu: find 删除渠道 and Enter -> DeleteConfirm with cursor on 取消.
        let delete_idx = labels.iter().position(|l| *l == "删除渠道").unwrap();
        settings.channels.detail_cursor = delete_idx;
        let mut status = String::new();
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::DeleteConfirm);
        assert_eq!(settings.channels.confirm_cursor, 1, "取消 must be default");
        // Enter on default (取消) must NOT delete and returns to Detail.
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Detail);
        assert_eq!(settings.channels.items.len(), 1);
        let del_text = render_channels(&settings, 0);
        assert_no_braille(&del_text);
    }

    #[test]
    fn snowluma_detail_shows_qr_and_panel_menu_entry() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.items = vec![sample_info("snowluma-main", "snowluma", "reconnecting")];
        settings.channels.items[0].last_error =
            Some("连接 SnowLuma WebSocket 失败: Connection refused".to_owned());
        settings.channels.deploy_status = serde_json::json!({
            "qqRuntime": {
                "managed": true,
                "qrLoginUrl": "https://txz.qq.com/p?k=TestKey1234567890abcdef&f=1600001615"
            }
        });
        settings.channels.screen = ChannelsScreen::Detail;
        let text = render_channels(&settings, 0);
        assert!(text.contains("用手机QQ扫码登录"), "{text}");
        assert!(text.contains("请用手机QQ扫描右侧二维码登录"), "{text}");

        let labels = settings.channels.detail_menu_labels();
        let idx = labels
            .iter()
            .position(|l| *l == "QQ 扫码登录 / SnowLuma 管理面板")
            .expect("snowluma panel menu item");
        settings.channels.detail_cursor = idx;
        let mut status = String::new();
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Deploy);
        assert!(settings.channels.sl_wizard.panel_mode);
    }

    #[test]
    fn channels_edit_secrets_are_never_prefilled_or_submitted_as_previews() {
        let mut base = ChannelConfig::new("feishu", "fs-main");
        // Simulate even a polluted base config carrying masked previews / old secrets.
        base.app_secret = Some("abcd…wxyz".to_owned());
        base.token = Some("tok-orig".to_owned());
        base.encrypt_key = Some("enc-key".to_owned());
        let previews = ChannelSecretPreviews {
            app_secret_preview: Some("abcd…wxyz".to_owned()),
            ..ChannelSecretPreviews::default()
        };
        let fields = build_form_fields(&base, &previews, false);
        let secret = fields.iter().find(|f| f.key == "app_secret").unwrap();
        assert!(secret.value.is_empty(), "secret field never prefilled");
        assert!(secret.hint.contains("已配置"));

        let cfg = apply_form_fields(&base, &fields);
        assert_eq!(cfg.app_secret, None, "unchanged secret must submit None");
        assert_eq!(cfg.token, None, "unrelated secret must submit None");
        assert_eq!(cfg.encrypt_key, None);
        assert_eq!(cfg.verification_token, None);

        // Explicit new secret is kept.
        let mut fields2 = fields.clone();
        fields2
            .iter_mut()
            .find(|f| f.key == "app_secret")
            .unwrap()
            .value = "new-secret".to_owned();
        let cfg2 = apply_form_fields(&base, &fields2);
        assert_eq!(cfg2.app_secret.as_deref(), Some("new-secret"));

        // Editing field id is locked on existing channel.
        let id_field = fields.iter().find(|f| f.key == "id").unwrap();
        assert!(id_field.locked);
    }

    #[test]
    fn channels_open_dm_policy_requires_allow_all_users_and_form_typing_is_isolated() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        let mut status = String::new();
        settings.channels.items.clear();
        open_new_edit_form(
            &mut settings.channels,
            PLATFORM_WECOM,
            EditReturn::AddPlatform,
        );
        let dm_idx = settings
            .channels
            .form_rows()
            .iter()
            .position(|row| matches!(row, FormRow::Field(i) if settings.channels.fields[*i].key == "dm_policy"))
            .unwrap();
        settings.channels.field_cursor = dm_idx;
        // cycle pairing -> allowlist -> open
        handle_channels_key(&mut settings, key(KeyCode::Right), None, &mut status);
        handle_channels_key(&mut settings, key(KeyCode::Right), None, &mut status);
        assert_eq!(settings.channels.active_form_field().unwrap().value, "open");
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            None,
            &mut status,
        );
        assert!(
            settings
                .channels
                .error
                .as_deref()
                .unwrap_or("")
                .contains("允许所有用户")
        );

        // Text editing consumes 'a' instead of jumping to AddPlatform; Esc confirms text only.
        let secret_idx = settings
            .channels
            .form_rows()
            .iter()
            .position(|row| matches!(row, FormRow::Field(i) if settings.channels.fields[*i].key == "secret"))
            .unwrap();
        settings.channels.field_cursor = secret_idx;
        settings.channels.text_editing = false;
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert!(settings.channels.text_editing);
        handle_channels_key(&mut settings, key(KeyCode::Char('a')), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Edit);
        assert_eq!(settings.channels.active_form_field().unwrap().value, "a");
        handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status);
        assert!(!settings.channels.text_editing);
        assert_eq!(settings.channels.screen, ChannelsScreen::Edit);
    }

    #[test]
    fn channels_tab_switch_preserves_subscreen_and_data() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.items = vec![sample_info("a", "wecom", "online")];
        settings.channels.screen = ChannelsScreen::Detail;
        let mut status = String::new();
        handle_channels_key(&mut settings, key(KeyCode::Tab), None, &mut status);
        assert_ne!(settings.page, crate::settings::CHANNELS_SETTINGS_PAGE);
        assert_eq!(settings.channels.screen, ChannelsScreen::Detail);
        assert_eq!(settings.channels.items.len(), 1);
    }

    #[test]
    fn channels_qr_and_loading_render_with_star_spinner_only() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.screen = ChannelsScreen::Qr;
        settings.channels.qr_kind = QrKind::Weixin;
        settings.channels.qr_state = "wait".to_owned();
        settings.channels.qr_url =
            Some("https://ilinkai.weixin.qq.com/login?token=abc123".to_owned());
        for tick in 0..12u64 {
            let text = render_channels(&settings, tick);
            assert_no_braille(&text);
            assert!(text.contains("等待扫码"));
            assert!(
                text.contains(crate::view::spinner(tick)),
                "tick {tick} must render star spinner"
            );
        }
        // Other screens also render without braille indicators.
        for screen in [
            ChannelsScreen::List,
            ChannelsScreen::Detail,
            ChannelsScreen::Edit,
            ChannelsScreen::Pairing,
        ] {
            settings.channels.screen = screen;
            settings.channels.fields = build_form_fields(
                &ChannelConfig::new(PLATFORM_WEIXIN, "w1"),
                &ChannelSecretPreviews::default(),
                true,
            );
            assert_no_braille(&render_channels(&settings, 3));
        }
        let spin = crate::view::spinner(0);
        assert!(matches!(spin, '✦' | '✧' | '✩' | '✪' | '✫'));
    }

    #[test]
    fn channels_pairing_sections_switch_with_arrows_and_navigate() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        let mut status = String::new();
        settings.channels.pairing.pending = vec![blora_types::channels::PendingPairingView {
            channel_id: "wx-1".into(),
            platform: "weixin".into(),
            user_id: "u1".into(),
            user_name: None,
            created_at_ms: 0,
            expires_at_ms: 0,
        }];
        settings.channels.pairing.approved = vec![blora_types::channels::ApprovedUser {
            channel_id: "wx-1".into(),
            platform: "weixin".into(),
            user_id: "u2".into(),
            user_name: None,
            approved_at_ms: 1,
        }];
        settings.channels.screen = ChannelsScreen::Pairing;
        handle_channels_key(&mut settings, key(KeyCode::Right), None, &mut status);
        assert_eq!(settings.channels.pairing_section, PairingSection::Approved);
        let text = render_channels(&settings, 0);
        assert!(text.contains("u1") && text.contains("u2"));
        assert_no_braille(&text);
        handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::List);
    }

    #[test]
    fn slash_channels_and_im_open_settings_channels_page() {
        assert_eq!(
            crate::slash::resolve("channels").map(|s| s.name),
            Some("channels")
        );
        assert_eq!(
            crate::slash::resolve("im").map(|s| s.name),
            Some("channels")
        );

        for command in ["/channels", "/im"] {
            let runtime =
                blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
            let mut reduce_motion = false;
            let mut message_roles = true;
            let mut permission = blora_policy::PermissionMode::Auto;
            let mut confirmation = permission;
            let mut panel = crate::right_panel::RightPanel::default();
            let mut sessions = Vec::new();
            let mut index = 0;
            let mut search = None;
            let mut hide_tools = false;
            let mut model = String::new();
            let mut provider = String::new();
            let session_id = blora_types::SessionId::generate();
            let main_permission = permission;
            let outcome = crate::slash_commands::slash(crate::slash_commands::SlashContext {
                runtime: &runtime,
                daemon: None,
                approval_backend: &runtime,
                session_usage_backend: &runtime,
                display_preferences: &runtime,
                reduce_motion: &mut reduce_motion,
                message_roles: &mut message_roles,
                command,
                session_id: &session_id,
                permission_mode: &mut permission,
                main_permission,
                main_permission_owner: true,
                permission_panel: &mut panel,
                permission_confirmation: &mut confirmation,
                sessions: &mut sessions,
                index: &mut index,
                workspace: std::path::Path::new("."),
                cancel: &crate::CancelToken::new(),
                search: &mut search,
                hide_tools: &mut hide_tools,
                model: &mut model,
                provider: &mut provider,
            });
            assert!(matches!(
                outcome,
                crate::slash_outcome::SlashOutcome::ChannelsSettings
            ));
            let mut dialog_stack = DialogStack::default();
            let mut settings_dialog = None;
            let mut right_panel = crate::right_panel::RightPanel::default();
            let cancel = crate::CancelToken::new();
            let mut notice = None;
            let mut status = String::new();
            let mut provider_dialog = None;
            let mut theme_dialog = None;
            let mut connect_dialog = None;
            let mut account_logged_in = false;
            let mut account_username = String::new();
            let mut account_needs_login = false;
            let mut onboarding = None;
            let mut mcp_dialog = None;
            let applied = crate::slash_outcome::apply_slash(
                outcome,
                crate::slash_outcome::SlashApplyContext {
                    right_panel: &mut right_panel,
                    dialog_stack: &mut dialog_stack,
                    settings_dialog: &mut settings_dialog,
                    cancel: &cancel,
                    notice: &mut notice,
                    status: &mut status,
                    provider_dialog: &mut provider_dialog,
                    provider_override: "",
                    model_override: "",
                    logged_in: false,
                    theme_dialog: &mut theme_dialog,
                    connect_dialog: &mut connect_dialog,
                    account_logged_in: &mut account_logged_in,
                    account_username: &mut account_username,
                    account_needs_login: &mut account_needs_login,
                    onboarding: &mut onboarding,
                    mcp_dialog: &mut mcp_dialog,
                },
            );
            assert!(!applied);
            assert_eq!(dialog_stack.top(), Some(DialogId::Settings));
            let dialog = settings_dialog.unwrap();
            assert_eq!(dialog.page, crate::settings::CHANNELS_SETTINGS_PAGE);
        }
    }

    #[test]
    fn channels_qr_halfblock_dimensions_and_quiet_zone() {
        use unicode_width::UnicodeWidthStr;
        let rows = qr_halfblock_rows("https://ilinkai.weixin.qq.com/login?token=abc123");
        assert!(rows.len() > 8);
        assert!(rows[0].chars().all(|c| c == ' '));
        assert!(rows.iter().all(|r| r.width() == rows[0].width()));
        assert_eq!(rows[0].width(), rows[rows.len() - 1].width());
        assert!(rows.iter().any(|r| r.contains('█')));
        assert!(qr_halfblock_rows("").is_empty());
    }

    #[test]
    fn settings_page_count_and_tab_labels_include_channels() {
        assert_eq!(
            crate::settings::SETTINGS_PAGE_COUNT,
            crate::settings::SETTINGS_PAGES.len()
        );
        assert_eq!(crate::settings::SETTINGS_PAGE_COUNT, 11);
        assert_eq!(crate::settings::CHANNELS_SETTINGS_PAGE, 6);
        assert_eq!(crate::settings::NEW_SESSION_PAGE, 7);
        assert_eq!(crate::settings::GROUP_SETTINGS_PAGE, 8);
        let settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        let text = render_channels(&settings, 0);
        assert!(text.contains("渠道"));
        assert!(text.contains("还没有渠道"));
        assert!(text.contains("添加渠道"));
        let group_settings = SettingsDialog::new(crate::settings::GROUP_SETTINGS_PAGE);
        let group_text = render_channels(&group_settings, 0);
        assert!(group_text.contains("群聊监控"));
        assert!(group_text.contains("QQ未在线") || group_text.contains("QQ在线"));
    }

    #[test]
    fn channels_advanced_toggle_expands_via_keyboard_and_hits_map_rows() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        open_new_edit_form(
            &mut settings.channels,
            PLATFORM_BLUEBUBBLES,
            EditReturn::AddPlatform,
        );
        let mut status = String::new();
        // Move cursor to AdvancedToggle (last common row).
        while !matches!(
            settings
                .channels
                .form_rows()
                .get(settings.channels.field_cursor),
            Some(FormRow::AdvancedToggle)
        ) {
            handle_channels_key(&mut settings, key(KeyCode::Down), None, &mut status);
        }
        assert!(!settings.channels.advanced_expanded);
        handle_channels_key(&mut settings, key(KeyCode::Right), None, &mut status);
        assert!(settings.channels.advanced_expanded);
        let keys = settings.channels.visible_form_field_keys();
        for expected in [
            "allow_all_users",
            "allowed_users",
            "group_policy",
            "require_mention",
            "group_allowed_ids",
            "webhook_base_url",
            "webhook_listen",
            "mention_patterns",
        ] {
            assert!(keys.contains(&expected), "missing advanced {expected}");
        }
        handle_channels_key(&mut settings, key(KeyCode::Left), None, &mut status);
        assert!(!settings.channels.advanced_expanded);

        // List screen mouse hit maps to ChannelsSettingsRow.
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.items = vec![
            sample_info("a", "wecom", "online"),
            sample_info("b", "wecom", "stopped"),
        ];
        settings.channels.initialized = true;
        let (compact, hits) = compact_text(&settings, 0);
        assert!(!compact.contains("尚未配置渠道"));
        let found = hits
            .settings_channel_rows
            .iter()
            .find(|(_, row)| *row == ChannelsRow::Item(1))
            .map(|(rect, _)| *rect)
            .expect("row hit rect");
        assert_eq!(
            hits.hit(found.x, found.y),
            Some(Hit::ChannelsSettingsRow(ChannelsRow::Item(1)))
        );
        let mut status2 = String::new();
        handle_channels_pointer(
            &mut settings,
            Some(&Hit::ChannelsSettingsRow(ChannelsRow::Item(1))),
            None,
            &mut status2,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::Detail);
        assert_eq!(settings.channels.selected, 1);
    }

    #[test]
    fn quick_action_buttons_drive_same_flow_as_keys() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.initialized = true;
        settings.channels.loading = false;
        let mut status = String::new();
        let add_hit = Hit::ChannelsSettingsRow(ChannelsRow::Quick(ChannelsQuick::Add));
        let out = handle_channels_pointer(&mut settings, Some(&add_hit), None, &mut status);
        assert_eq!(out, ChannelsInputOutcome::Consumed);
        assert_eq!(settings.channels.screen, ChannelsScreen::AddPlatform);

        let back_hit = Hit::ChannelsSettingsRow(ChannelsRow::Quick(ChannelsQuick::Back));
        handle_channels_pointer(&mut settings, Some(&back_hit), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::List);

        let pair_hit = Hit::ChannelsSettingsRow(ChannelsRow::Quick(ChannelsQuick::Pairing));
        handle_channels_pointer(&mut settings, Some(&pair_hit), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Pairing);

        // Pairing screen Back returns to List, never closes whole settings accidentally.
        handle_channels_pointer(&mut settings, Some(&back_hit), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::List);

        // Top-level List Back closes settings.
        let out = handle_channels_pointer(&mut settings, Some(&back_hit), None, &mut status);
        assert_eq!(out, ChannelsInputOutcome::CloseSettings);
    }

    #[test]
    fn qq_platform_add_flow_and_sandbox_choice() {
        assert_eq!(SUPPORTED_PLATFORMS.len(), 6);
        assert_eq!(SUPPORTED_PLATFORMS[4], PLATFORM_QQ);

        let mut dialog = ChannelsState::new();
        choose_platform(&mut dialog, 4, None);
        assert_eq!(dialog.screen, ChannelsScreen::Edit);
        assert_eq!(dialog.base_config_platform(), PLATFORM_QQ);
        assert!(dialog.base_config.id.starts_with("qq-"));

        let keys: Vec<&str> = dialog.fields.iter().map(|f| f.key.as_str()).collect();
        assert!(keys.contains(&"app_id"));
        assert!(keys.contains(&"app_secret"));
        assert!(keys.contains(&"sandbox"));
        let gp = dialog
            .fields
            .iter()
            .find(|f| f.key == "group_policy")
            .unwrap();
        assert!(!gp.advanced, "QQ 群聊策略应在常用区直接可见");

        // 索引 2 仍为企微，老入口回归不变
        let mut wecom_dialog = ChannelsState::new();
        choose_platform(&mut wecom_dialog, 2, None);
        assert_eq!(wecom_dialog.base_config_platform(), PLATFORM_WECOM);

        // sandbox 选项写回 domain
        let mut cfg = ChannelConfig::new(PLATFORM_QQ, "qq-sb");
        cfg.app_id = Some("1020".into());
        cfg.app_secret = Some("sec".into());
        let mut fields = build_form_fields(&cfg, &ChannelSecretPreviews::default(), true);
        for f in &mut fields {
            if f.key == "sandbox" {
                f.value = "true".to_owned();
            }
            if f.key == "group_policy" {
                f.value = "mention".to_owned();
            }
        }
        let mut updated = apply_form_fields(&cfg, &fields);
        assert_eq!(updated.domain, "sandbox");
        assert!(updated.qq_is_sandbox());
        assert_eq!(updated.group_policy, "mention");
        // 密钥输入框留空时由保存流程调用 preserve_omitted_secrets 保留原密钥。
        assert!(updated.validate(true).is_err());
        updated.preserve_omitted_secrets(&cfg);
        assert_eq!(updated.app_secret.as_deref(), Some("sec"));
        assert!(updated.validate(true).is_ok());

        for f in &mut fields {
            if f.key == "sandbox" {
                f.value = "false".to_owned();
            }
        }
        let prod = apply_form_fields(&updated, &fields);
        assert_eq!(prod.domain, "qq");
        assert!(!prod.qq_is_sandbox());
    }

    #[test]
    fn groups_screen_opens_via_g_or_quick_button_and_lists_scopes() {
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        let mut status = String::new();
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::Groups);

        settings.channels.groups = GroupSnapshot {
            pending: vec![blora_types::channels::GroupAuthView {
                channel_id: "qq-main".into(),
                platform: "qq".into(),
                group_id: "G_P1".into(),
                status: "pending".into(),
                member_scope: "authorized".into(),
                requester_id: "u1".into(),
                requester_name: Some("小明".into()),
                created_at_ms: 100,
                approved_at_ms: None,
                ..Default::default()
            }],
            approved: vec![blora_types::channels::GroupAuthView {
                channel_id: "qq-main".into(),
                platform: "qq".into(),
                group_id: "G_A1".into(),
                status: "approved".into(),
                member_scope: "all".into(),
                requester_id: "u2".into(),
                requester_name: None,
                created_at_ms: 200,
                approved_at_ms: Some(300),
                ..Default::default()
            }],
        };
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.groups_cursor, 1);

        // Esc returns to List
        handle_channels_key(
            &mut settings,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            None,
            &mut status,
        );
        assert_eq!(settings.channels.screen, ChannelsScreen::List);

        // Quick bar Groups button opens it again via pointer
        let hit = Hit::ChannelsSettingsRow(ChannelsRow::Quick(ChannelsQuick::Groups));
        handle_channels_pointer(&mut settings, Some(&hit), None, &mut status);
        assert_eq!(settings.channels.screen, ChannelsScreen::Groups);
    }

    #[test]
    fn group_scope_pill_click_posts_scope_change_and_renders_pills() {
        use crate::theme::Theme;
        use crate::view::HitMap;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let posts = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let posts_bg = Arc::clone(&posts);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            while !stop_bg.load(std::sync::atomic::Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut raw = Vec::new();
                let mut byte = [0u8; 1];
                while !raw.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).is_err() {
                        break;
                    }
                    raw.push(byte[0]);
                }
                let headers = String::from_utf8_lossy(&raw).to_string();
                let len = headers
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body_bytes = vec![0u8; len];
                let _ = stream.read_exact(&mut body_bytes);
                raw.extend_from_slice(&body_bytes);
                let req = String::from_utf8_lossy(&raw).to_string();
                let resp = if req.starts_with("GET /health ") {
                    serde_json::json!({
                        "service": "blora-daemon",
                        "protocol_version": 1,
                        "status": "ready",
                        "capabilities": [
                            "channels.manage",
                            "sessions.read",
                            "sessions.create",
                            "sessions.search",
                            "sessions.previews",
                            "events.history",
                            "clients.lease",
                            "runs.recovery_checklist"
                        ]
                    })
                    .to_string()
                } else if req.starts_with("GET /api/channels/groups") {
                    serde_json::json!({"pending": [], "approved": []}).to_string()
                } else if let Some(body) = req.split_once("\r\n\r\n").map(|(_, b)| b) {
                    let v: serde_json::Value =
                        serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
                    if req.starts_with("POST /api/channels/groups/scope ")
                        || req.starts_with("POST /api/channels/groups ")
                    {
                        posts_bg.lock().unwrap().push(v.clone());
                    }
                    serde_json::json!({
                        "channelId": v.get("channelId").cloned().unwrap_or_else(|| serde_json::json!("qq-main")),
                        "platform": "qq",
                        "groupId": v.get("groupId").cloned().unwrap_or_else(|| serde_json::json!("G_A1")),
                        "status": "approved",
                        "memberScope": v.get("memberScope").cloned().unwrap_or_else(|| serde_json::json!("all")),
                        "requesterId": "u2",
                        "createdAtMs": 200,
                    })
                    .to_string()
                } else {
                    "{}".to_owned()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
            }
        });

        let client = crate::daemon_client::DaemonClient::connect(endpoint).unwrap();
        let mut settings = SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        settings.channels.screen = ChannelsScreen::Groups;
        settings.channels.groups.approved = vec![blora_types::channels::GroupAuthView {
            channel_id: "qq-main".into(),
            platform: "qq".into(),
            group_id: "G_A1".into(),
            status: "approved".into(),
            member_scope: "authorized".into(),
            requester_id: "u2".into(),
            requester_name: None,
            created_at_ms: 200,
            approved_at_ms: Some(300),
            ..Default::default()
        }];
        settings.channels.groups.pending = vec![blora_types::channels::GroupAuthView {
            channel_id: "qq-main".into(),
            platform: "qq".into(),
            group_id: "G_P1".into(),
            status: "pending".into(),
            member_scope: "authorized".into(),
            requester_id: "u1".into(),
            requester_name: Some("小明".into()),
            created_at_ms: 100,
            approved_at_ms: None,
            ..Default::default()
        }];

        let theme = Theme::dark();
        let mut hits = HitMap::default();
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                crate::view::render_channels_settings(
                    frame,
                    Rect::new(0, 0, 100, 24),
                    &settings.channels,
                    None,
                    &theme,
                    0,
                    &mut hits,
                );
            })
            .unwrap();
        let rendered: String = (0..28)
            .map(|y| {
                (0..100)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let compact: String = rendered.chars().filter(|c| *c != ' ').collect();
        assert!(compact.contains("所有人可用"), "{rendered}");
        assert!(compact.contains("仅私聊授权成员"), "{rendered}");

        // Verify clicking through HitMap resolves the scope pill (not the row underneath).
        let pill_rect = hits
            .settings_channel_rows
            .iter()
            .find(|(_, r)| matches!(r, ChannelsRow::GroupScopePick { scope: "all", .. }))
            .map(|(rect, _)| *rect)
            .expect("all-scope pill hit");
        assert_eq!(
            hits.hit(pill_rect.x + 1, pill_rect.y),
            Some(Hit::ChannelsSettingsRow(ChannelsRow::GroupScopePick {
                index: 0,
                scope: "all"
            }))
        );
        let mut status = String::new();
        handle_channels_pointer(
            &mut settings,
            Some(&Hit::ChannelsSettingsRow(ChannelsRow::GroupScopePick {
                index: 0,
                scope: "all",
            })),
            Some(&client),
            &mut status,
        );
        handle_channels_pointer(
            &mut settings,
            Some(&Hit::ChannelsSettingsRow(ChannelsRow::GroupApproveWith {
                index: 0,
                scope: "all",
            })),
            Some(&client),
            &mut status,
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while posts.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(endpoint);
        server.join().unwrap();

        let posts = posts.lock().unwrap();
        assert!(
            posts.len() >= 2,
            "expected scope + approve posts, got {posts:?}"
        );
        assert_eq!(posts[0]["groupId"], "G_A1");
        assert_eq!(posts[0]["memberScope"], "all");
        assert_eq!(posts[1]["groupId"], "G_P1");
        assert_eq!(posts[1]["memberScope"], "all");
    }

    #[test]
    fn group_page_renders_online_groups_timeline_logs_and_edits_fields() {
        let mut settings = SettingsDialog::new(crate::settings::GROUP_SETTINGS_PAGE);
        settings
            .channels
            .items
            .push(sample_info("qq-main", "qq", "online"));
        settings.channels.group_online = true;
        settings.channels.groups.approved.push(GroupAuthView {
            channel_id: "qq-main".to_owned(),
            platform: "qq".to_owned(),
            group_id: "G1".to_owned(),
            status: "approved".to_owned(),
            member_scope: "all".to_owned(),
            group_mode: "proactive".to_owned(),
            wake_keywords: vec!["总结".to_owned()],
            allow_at_all: true,
            ..GroupAuthView::default()
        });
        let now = chrono::Utc::now();
        settings.channels.group_timeline.push(GroupMessageRecord {
            seq: 1,
            id: "gm-1".to_owned(),
            channel_id: "qq-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: "M1".to_owned(),
            timestamp: now,
            sender_id: "U1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: Some("member".to_owned()),
            content: "时间线消息".to_owned(),
            mentions: vec![],
            reply_to_message_id: None,
            attachments: "[]".to_owned(),
            mentioned_bot: false,
            consumed_at: None,
            created_at: now,
            recalled_at: None,
        });
        settings.channels.group_logs.push(GroupWakeLogRecord {
            seq: 1,
            id: "gw-1".to_owned(),
            channel_id: "qq-main".to_owned(),
            group_id: "G1".to_owned(),
            timestamp: now,
            trigger: "keyword:总结".to_owned(),
            decision: "wake".to_owned(),
            reason: "keyword:总结".to_owned(),
            run_id: Some("run-1".to_owned()),
            details: "{}".to_owned(),
        });

        let text = render_channels(&settings, 0);
        assert!(text.contains("QQ在线"), "{text}");
        assert!(text.contains("当前群聊"), "{text}");
        assert!(text.contains("G1"));
        assert!(text.contains("主动模式"));
        assert!(text.contains("时间线消息"));
        assert!(text.contains("keyword:总结"));

        let mut status = String::new();
        handle_channels_key(&mut settings, key(KeyCode::Down), None, &mut status);
        assert_eq!(settings.channels.group_field, 1);
        // 第 1 行是群模式字段，Enter 会循环切换模式；再下移到「最小发言间隔」字段再编辑。
        handle_channels_key(&mut settings, key(KeyCode::Down), None, &mut status);
        assert_eq!(settings.channels.group_field, 2);
        handle_channels_key(&mut settings, key(KeyCode::Enter), None, &mut status);
        assert_eq!(
            settings.channels.group_edit.as_ref().map(|(f, _)| *f),
            Some(1)
        );
        handle_channels_key(&mut settings, key(KeyCode::Esc), None, &mut status);
        assert!(settings.channels.group_edit.is_none());
    }

    #[test]
    fn snowluma_fields_and_deploy_screen_round_trip() {
        let mut cfg = ChannelConfig::new(PLATFORM_SNOWLUMA, "snowluma-main");
        cfg.connection_mode = "websocket".to_owned();
        cfg.token = Some("tok1234567890abcdef".to_owned());
        assert_eq!(platform_label(PLATFORM_SNOWLUMA), "SnowLuma (OneBot v11)");
        assert_eq!(suggest_channel_id(&[], PLATFORM_SNOWLUMA), "snowluma-main");
        let mut fields = build_form_fields(&cfg, &ChannelSecretPreviews::default(), true);
        for f in fields.iter_mut() {
            match f.key.as_str() {
                "snowluma_mode" => f.value = "http-sse".to_owned(),
                "token" => f.value = "newtok1234567890abcdef".to_owned(),
                "base_url" => f.value = "http://127.0.0.1:3999".to_owned(),
                _ => {}
            }
        }
        let applied = apply_form_fields(&cfg, &fields);
        assert_eq!(applied.snowluma_mode(), "http-sse");
        assert_eq!(applied.token.as_deref(), Some("newtok1234567890abcdef"));
        assert_eq!(applied.base_url.as_deref(), Some("http://127.0.0.1:3999"));
        assert!(SUPPORTED_PLATFORMS.contains(&PLATFORM_SNOWLUMA));
    }
}
