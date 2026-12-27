// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `/channels` IM 渠道管理面板：状态机、非阻塞后台任务、二维码渲染与按键分发。

use crate::daemon_client::{DaemonClient, DaemonClientError};
use crate::dialogs::DialogId;
use crate::view::{ChannelsAction, Hit};
use blora_types::channels::{
    ChannelConfig, ChannelSecretPreviews, ChannelStatusInfo, PairingSnapshot, QrLoginStartResponse,
    QrLoginStatusResponse,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qrcode::QrCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const PLATFORM_WEIXIN: &str = "weixin";
pub const PLATFORM_FEISHU: &str = "feishu";
pub const PLATFORM_WECOM: &str = "wecom";
pub const PLATFORM_BLUEBUBBLES: &str = "bluebubbles";

pub const SUPPORTED_PLATFORMS: [&str; 4] = [
    PLATFORM_WEIXIN,
    PLATFORM_FEISHU,
    PLATFORM_WECOM,
    PLATFORM_BLUEBUBBLES,
];

const LIST_POLL_INTERVAL: Duration = Duration::from_secs(4);
const QR_POLL_INTERVAL: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelsTab {
    Channels,
    Pairing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelsMode {
    List,
    PlatformPick,
    EditForm,
    WeixinQr,
    FeishuQr,
    ConfirmDelete(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormField {
    pub key: String,
    pub label: String,
    pub value: String,
    pub secret: bool,
    pub hint: String,
}

impl FormField {
    fn new(key: &str, label: &str, value: String, secret: bool, hint: &str) -> Self {
        Self {
            key: key.to_owned(),
            label: label.to_owned(),
            value,
            secret,
            hint: hint.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingSelection {
    Pending { channel_id: String, user_id: String },
    Approved { channel_id: String, user_id: String },
}

pub fn platform_label(platform: &str) -> &'static str {
    match platform {
        PLATFORM_WEIXIN => "个人微信 (iLink)",
        PLATFORM_FEISHU => "飞书 / Lark",
        PLATFORM_WECOM => "企业微信 AI Bot",
        PLATFORM_BLUEBUBBLES => "iMessage (BlueBubbles)",
        _ => "未知平台",
    }
}

pub fn platform_hint(platform: &str) -> &'static str {
    match platform {
        PLATFORM_WEIXIN => "扫码登录微信，自动获取并保存凭证",
        PLATFORM_FEISHU => "扫码一键建应用（表单内 Ctrl+Q），或手填 App ID / Secret",
        PLATFORM_WECOM => "填写企业微信 AI Bot 的 bot_id 与 secret",
        PLATFORM_BLUEBUBBLES => "连接 Mac 上的 BlueBubbles 服务收发 iMessage",
        _ => "",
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

fn secret_hint(preview: Option<&str>, extra: &str) -> String {
    match preview.filter(|p| !p.is_empty()) {
        Some(preview) => format!("密码留空保留原值（当前 {preview}）。{extra}"),
        None => format!("密码输入时不回显；留空表示不修改。{extra}"),
    }
}

/// 按平台构造编辑表单字段。`include_id` 为 true（新建）时首项包含可编辑的渠道 id。
pub fn build_form_fields(
    cfg: &ChannelConfig,
    previews: &ChannelSecretPreviews,
    include_id: bool,
) -> Vec<FormField> {
    let mut fields = Vec::new();
    if include_id {
        fields.push(FormField::new(
            "id",
            "渠道 ID",
            cfg.id.clone(),
            false,
            "唯一标识（字母/数字/-/_），创建后不可修改",
        ));
    }
    fields.push(FormField::new(
        "name",
        "显示名称",
        cfg.name.clone().unwrap_or_default(),
        false,
        "可选备注名，留空使用渠道 ID",
    ));
    fields.push(FormField::new(
        "workspace",
        "工作目录",
        cfg.workspace.clone().unwrap_or_default(),
        false,
        "可选，Agent 处理消息时绑定的工作区路径",
    ));
    fields.push(FormField::new(
        "dm_policy",
        "私聊策略",
        cfg.dm_policy.clone(),
        false,
        "pairing(配对审批) / allowlist(白名单) / open(开放) / disabled；左右键切换",
    ));
    fields.push(FormField::new(
        "group_policy",
        "群聊策略",
        cfg.group_policy.clone(),
        false,
        "disabled / mention(需@) / allowlist / open / pairing；左右键切换",
    ));
    fields.push(FormField::new(
        "allow_all_users",
        "允许所有用户",
        cfg.allow_all_users.to_string(),
        false,
        "true / false；策略设为 open 时需同时为 true，左右键切换",
    ));
    fields.push(FormField::new(
        "allowed_users",
        "用户白名单",
        cfg.allowed_users.join(", "),
        false,
        "逗号分隔的用户 ID 列表",
    ));

    match cfg.platform.as_str() {
        PLATFORM_WEIXIN => {
            fields.push(FormField::new(
                "base_url",
                "接口地址",
                cfg.base_url
                    .clone()
                    .unwrap_or_else(|| "https://ilinkai.weixin.qq.com".to_owned()),
                false,
                "微信使用扫码登录获取凭证（按 Ctrl+Q 扫码/重新扫码），一般无需改地址",
            ));
        }
        PLATFORM_FEISHU => {
            fields.push(FormField::new(
                "app_id",
                "App ID",
                cfg.app_id.clone().unwrap_or_default(),
                false,
                "飞书开放平台应用的 App ID；也可按 Ctrl+Q 扫码一键建应用",
            ));
            fields.push(FormField::new(
                "app_secret",
                "App Secret",
                String::new(),
                true,
                &secret_hint(
                    previews.app_secret_preview.as_deref(),
                    "Ctrl+Q 可扫码建应用",
                ),
            ));
            fields.push(FormField::new(
                "domain",
                "站点域名",
                if cfg.domain == "lark" {
                    "lark"
                } else {
                    "feishu"
                }
                .to_owned(),
                false,
                "feishu(国内飞书) / lark(海外 Lark)；左右键切换",
            ));
            fields.push(FormField::new(
                "require_mention",
                "群聊需@机器人",
                cfg.require_mention.to_string(),
                false,
                "true / false；左右键切换",
            ));
        }
        PLATFORM_WECOM => {
            fields.push(FormField::new(
                "bot_id",
                "Bot ID",
                cfg.bot_id.clone().unwrap_or_default(),
                false,
                "企业微信智能机器人 bot_id",
            ));
            fields.push(FormField::new(
                "secret",
                "Secret",
                String::new(),
                true,
                &secret_hint(previews.secret_preview.as_deref(), "企业微信 AI Bot 密钥"),
            ));
        }
        PLATFORM_BLUEBUBBLES => {
            fields.push(FormField::new(
                "server_url",
                "服务地址",
                cfg.server_url.clone().unwrap_or_default(),
                false,
                "BlueBubbles 服务地址，例如 http://192.168.1.10:1234",
            ));
            fields.push(FormField::new(
                "password",
                "密码",
                String::new(),
                true,
                &secret_hint(
                    previews.password_preview.as_deref(),
                    "BlueBubbles 服务端密码",
                ),
            ));
            fields.push(FormField::new(
                "webhook_base_url",
                "Webhook 回调地址",
                cfg.webhook_base_url.clone().unwrap_or_default(),
                false,
                "BlueBubbles 可访问到本机 daemon 的地址前缀",
            ));
            fields.push(FormField::new(
                "webhook_listen",
                "Webhook 监听",
                cfg.webhook_listen.clone().unwrap_or_default(),
                false,
                "host:port 格式，例如 0.0.0.0:8645",
            ));
            fields.push(FormField::new(
                "mention_patterns",
                "提及匹配规则",
                cfg.mention_patterns.join(", "),
                false,
                "逗号分隔的正则或关键词，用于群聊触发",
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
        Some("true" | "1" | "yes" | "是") => true,
        Some("false" | "0" | "no" | "否") => false,
        _ => fallback,
    }
}

/// 将表单字段合并回 `ChannelConfig`。留空的 secret 字段转为 `None`，由服务端保留原密钥。
pub fn apply_form_fields(base: &ChannelConfig, fields: &[FormField]) -> ChannelConfig {
    let mut cfg = base.clone();
    if let Some(id) = field_value(fields, "id") {
        cfg.id = id.trim().to_owned();
    }
    if let Some(value) = field_value(fields, "name") {
        cfg.name = opt_string(value);
    }
    if let Some(value) = field_value(fields, "workspace") {
        cfg.workspace = opt_string(value);
    }
    if let Some(value) = field_value(fields, "dm_policy") {
        cfg.dm_policy = value.trim().to_ascii_lowercase();
    }
    if let Some(value) = field_value(fields, "group_policy") {
        cfg.group_policy = value.trim().to_ascii_lowercase();
    }
    cfg.allow_all_users = field_bool(fields, "allow_all_users", cfg.allow_all_users);
    if let Some(value) = field_value(fields, "allowed_users") {
        cfg.allowed_users = parse_csv(value);
    }
    if let Some(value) = field_value(fields, "base_url") {
        cfg.base_url = opt_string(value);
    }
    if let Some(value) = field_value(fields, "app_id") {
        cfg.app_id = opt_string(value);
    }
    if let Some(value) = field_value(fields, "app_secret") {
        // 空字符串 -> None，服务端 preserve_omitted_secrets 会保留原密钥。
        cfg.app_secret = opt_string(value);
    }
    if let Some(value) = field_value(fields, "domain") {
        cfg.domain = if value.trim() == "lark" {
            "lark"
        } else {
            "feishu"
        }
        .to_owned();
    }
    cfg.require_mention = field_bool(fields, "require_mention", cfg.require_mention);
    if let Some(value) = field_value(fields, "bot_id") {
        cfg.bot_id = opt_string(value);
    }
    if let Some(value) = field_value(fields, "secret") {
        cfg.secret = opt_string(value);
    }
    if let Some(value) = field_value(fields, "server_url") {
        cfg.server_url = opt_string(value);
    }
    if let Some(value) = field_value(fields, "password") {
        cfg.password = opt_string(value);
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
    cfg
}

fn field_choices(key: &str) -> &'static [&'static str] {
    match key {
        "dm_policy" => &["pairing", "allowlist", "open", "disabled"],
        "group_policy" => &["disabled", "mention", "allowlist", "open", "pairing"],
        "domain" => &["feishu", "lark"],
        "require_mention" | "allow_all_users" => &["true", "false"],
        _ => &[],
    }
}

/// 用 Unicode 半块字符渲染二维码（带 2 模块白边），每个字符串元素对应一行终端文本。
/// 在视图中以黑前景 + 白背景绘制即可被手机摄像头正常识别。
pub fn qr_halfblock_rows(url: &str) -> Vec<String> {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QrKind {
    Weixin,
    Feishu,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JobKey {
    List,
    Pairing,
    Mutation(u64),
    QrStart(QrKind),
    QrPoll(QrKind, String),
}

struct JobResult {
    key: JobKey,
    outcome: JobOutcome,
}

enum JobOutcome {
    List(Result<Vec<ChannelStatusInfo>, String>),
    Pairing(Result<PairingSnapshot, String>),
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
}

struct ChannelsJobs {
    tx: mpsc::Sender<JobResult>,
    rx: mpsc::Receiver<JobResult>,
    active: Vec<JobKey>,
    last_refresh: Option<Instant>,
    last_qr_poll: Option<Instant>,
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
            last_qr_poll: None,
            next_mutation_seq: 1,
        }
    }

    fn is_active(&self, key: &JobKey) -> bool {
        self.active.iter().any(|item| item == key)
    }
}

static CHANNELS_WAKE: std::sync::OnceLock<crate::event_pump::WakeSender> =
    std::sync::OnceLock::new();

fn channels_wake() -> Option<crate::event_pump::WakeSender> {
    CHANNELS_WAKE.get().cloned()
}

pub(super) fn set_channels_wake(wake: crate::event_pump::WakeSender) {
    let _ = CHANNELS_WAKE.set(wake);
}

fn error_text(err: &DaemonClientError) -> String {
    match err {
        DaemonClientError::UnsupportedCapability { .. } => {
            "当前后台服务不支持 IM 渠道管理，请升级或重启新版 daemon（blora daemon stop 后重新打开）".to_owned()
        }
        other => other.to_string(),
    }
}

fn no_client_message() -> String {
    "当前未连接后台 Daemon，无法管理 IM 渠道；请启动 daemon 并使用 daemon 模式进入".to_owned()
}

fn spawn_job<F>(dialog: &mut ChannelsDialog, client: &DaemonClient, key: JobKey, work: F)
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
    dialog: &mut ChannelsDialog,
    client: Option<&DaemonClient>,
    show_spinner: bool,
) {
    let Some(client) = client else {
        dialog.loading = false;
        dialog.error = Some(no_client_message());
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

fn spawn_pairing_refresh(
    dialog: &mut ChannelsDialog,
    client: Option<&DaemonClient>,
    record_poll_time: bool,
) {
    let Some(client) = client else {
        return;
    };
    if record_poll_time {
        dialog.jobs.last_refresh = Some(Instant::now());
    }
    spawn_job(dialog, client, JobKey::Pairing, |client| {
        JobOutcome::Pairing(
            client
                .channels_pairing_list(None)
                .map_err(|err| error_text(&err)),
        )
    });
}

fn refresh_both(dialog: &mut ChannelsDialog, client: Option<&DaemonClient>, show_spinner: bool) {
    spawn_list_refresh(dialog, client, show_spinner);
    spawn_pairing_refresh(dialog, client, false);
}

// ---------------------------------------------------------------------------
// 对话框状态
// ---------------------------------------------------------------------------

pub struct ChannelsDialog {
    pub tab: ChannelsTab,
    pub mode: ChannelsMode,
    pub items: Vec<ChannelStatusInfo>,
    pub selected: usize,
    pub fields: Vec<FormField>,
    pub field_cursor: usize,
    pub pairing: PairingSnapshot,
    pub pairing_cursor: usize,
    pub loading: bool,
    pub busy: bool,
    pub status: String,
    pub error: Option<String>,
    pub qr_url: Option<String>,
    pub qr_login_id: Option<String>,
    pub qr_state: String,
    pub qr_message: Option<String>,
    pub fullscreen: bool,
    pub minimized: bool,
    pub daemon_attached: bool,
    base_config: ChannelConfig,
    is_new: bool,
    editing_id: Option<String>,
    platform_cursor: usize,
    qr_target_channel: Option<String>,
    qr_base_url: Option<String>,
    jobs: ChannelsJobs,
}

impl ChannelsDialog {
    pub fn is_editing_new(&self) -> bool {
        self.is_new
    }

    pub fn base_config_platform(&self) -> &str {
        &self.base_config.platform
    }

    pub fn editing_id_label(&self) -> String {
        self.editing_id
            .clone()
            .unwrap_or_else(|| self.base_config.id.clone())
    }

    pub fn platform_selected(&self) -> usize {
        self.platform_cursor
    }

    pub fn selected_item(&self) -> Option<&ChannelStatusInfo> {
        self.items.get(self.selected)
    }

    pub fn pairing_total(&self) -> usize {
        self.pairing.pending.len() + self.pairing.approved.len()
    }

    pub fn pairing_selection(&self) -> Option<PairingSelection> {
        let pending_len = self.pairing.pending.len();
        if self.pairing_cursor < pending_len {
            let item = self.pairing.pending.get(self.pairing_cursor)?;
            Some(PairingSelection::Pending {
                channel_id: item.channel_id.clone(),
                user_id: item.user_id.clone(),
            })
        } else {
            let item = self
                .pairing
                .approved
                .get(self.pairing_cursor.saturating_sub(pending_len))?;
            Some(PairingSelection::Approved {
                channel_id: item.channel_id.clone(),
                user_id: item.user_id.clone(),
            })
        }
    }

    pub fn move_selection(&mut self, down: bool) {
        let max_idx = match self.mode {
            ChannelsMode::List => match self.tab {
                ChannelsTab::Channels => self.items.len().saturating_sub(1),
                ChannelsTab::Pairing => self.pairing_total().saturating_sub(1),
            },
            ChannelsMode::EditForm => self.fields.len().saturating_sub(1),
            ChannelsMode::PlatformPick => SUPPORTED_PLATFORMS.len() - 1,
            _ => return,
        };
        let cursor = match self.mode {
            ChannelsMode::List => match self.tab {
                ChannelsTab::Channels => &mut self.selected,
                ChannelsTab::Pairing => &mut self.pairing_cursor,
            },
            ChannelsMode::EditForm => &mut self.field_cursor,
            ChannelsMode::PlatformPick => &mut self.platform_cursor,
            _ => return,
        };
        *cursor = if down {
            cursor.saturating_add(1).min(max_idx)
        } else {
            cursor.saturating_sub(1)
        };
    }

    pub fn animating(&self) -> bool {
        self.loading
            || self.busy
            || (matches!(self.mode, ChannelsMode::WeixinQr | ChannelsMode::FeishuQr)
                && matches!(self.qr_state.as_str(), "wait" | "scanned" | "starting"))
    }

    fn clamp_cursors(&mut self) {
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.pairing_cursor = self
            .pairing_cursor
            .min(self.pairing_total().saturating_sub(1));
        self.field_cursor = self.field_cursor.min(self.fields.len().saturating_sub(1));
    }

    fn active_qr_kind(&self) -> Option<QrKind> {
        match self.mode {
            ChannelsMode::WeixinQr => Some(QrKind::Weixin),
            ChannelsMode::FeishuQr => Some(QrKind::Feishu),
            _ => None,
        }
    }
}

fn suggest_channel_id(items: &[ChannelStatusInfo], platform: &str) -> String {
    let prefix = match platform {
        PLATFORM_WEIXIN => "weixin",
        PLATFORM_FEISHU => "feishu",
        PLATFORM_WECOM => "wecom",
        PLATFORM_BLUEBUBBLES => "imessage",
        _ => "channel",
    };
    for n in 1..=999 {
        let candidate = format!("{prefix}-{n}");
        if !items.iter().any(|item| item.config.id == candidate) {
            return candidate;
        }
    }
    format!("{prefix}-new")
}

fn open_new_edit_form(dialog: &mut ChannelsDialog, platform: &str) {
    let id = suggest_channel_id(&dialog.items, platform);
    let mut cfg = ChannelConfig::new(platform, &id);
    if platform == PLATFORM_FEISHU {
        cfg.domain = "feishu".to_owned();
    }
    dialog.base_config = cfg.clone();
    dialog.is_new = true;
    dialog.editing_id = None;
    dialog.fields = build_form_fields(&cfg, &ChannelSecretPreviews::default(), true);
    dialog.field_cursor = 0;
    dialog.mode = ChannelsMode::EditForm;
    dialog.error = None;
    dialog.status = match platform {
        PLATFORM_WEIXIN => "微信请直接扫码登录（列表按 q，或表单按 Ctrl+Q）".to_owned(),
        PLATFORM_FEISHU => "按 Ctrl+Q 扫码一键创建飞书应用，或填写凭证后 Ctrl+S 保存".to_owned(),
        _ => format!(
            "新增{}：填写完成后按 Ctrl+S 或最后一项 Enter 保存",
            platform_label(platform)
        ),
    };
}

fn open_selected_edit_form(dialog: &mut ChannelsDialog) {
    let Some(info) = dialog.selected_item().cloned() else {
        dialog.status = "当前没有可编辑的渠道，按 a 新增".to_owned();
        return;
    };
    dialog.base_config = info.config.clone();
    dialog.is_new = false;
    dialog.editing_id = Some(info.config.id.clone());
    dialog.fields = build_form_fields(&info.config, &info.previews, false);
    dialog.field_cursor = 0;
    dialog.mode = ChannelsMode::EditForm;
    dialog.error = None;
    dialog.status = format!("编辑渠道 {} · Ctrl+S 保存 · Esc 返回", info.config.id);
}

/// 打开渠道管理弹窗（仅创建状态并派发异步拉取任务，不在 UI 线程做阻塞请求）。
pub fn open_channels_dialog(client: Option<&DaemonClient>) -> ChannelsDialog {
    let mut dialog = ChannelsDialog {
        tab: ChannelsTab::Channels,
        mode: ChannelsMode::List,
        items: Vec::new(),
        selected: 0,
        fields: Vec::new(),
        field_cursor: 0,
        pairing: PairingSnapshot {
            pending: Vec::new(),
            approved: Vec::new(),
        },
        pairing_cursor: 0,
        loading: client.is_some(),
        busy: false,
        status: String::new(),
        error: None,
        qr_url: None,
        qr_login_id: None,
        qr_state: String::new(),
        qr_message: None,
        fullscreen: false,
        minimized: false,
        daemon_attached: client.is_some(),
        base_config: ChannelConfig::default(),
        is_new: false,
        editing_id: None,
        platform_cursor: 0,
        qr_target_channel: None,
        qr_base_url: None,
        jobs: ChannelsJobs::new(),
    };
    match client {
        Some(client) if client.supports("channels.manage") => {
            dialog.status = "正在加载渠道与配对信息…".to_owned();
            refresh_both(&mut dialog, Some(client), true);
        }
        Some(_) => {
            dialog.loading = false;
            dialog.error = Some(
                "当前后台服务版本过旧，不支持 channels.manage；请重启新版 daemon 后再试".to_owned(),
            );
            dialog.status = "daemon 不支持 IM 渠道管理".to_owned();
        }
        None => {
            dialog.loading = false;
            dialog.status = "未连接后台 Daemon：IM 渠道与配对数据需在 daemon 模式下管理".to_owned();
        }
    }
    dialog
}

#[derive(Default)]
pub struct ChannelsService {
    pub changed: bool,
    pub status: Option<String>,
}

fn apply_job_result(dialog: &mut ChannelsDialog, job: JobResult, service: &mut ChannelsService) {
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
                        dialog.status = format!("共 {} 个渠道", dialog.items.len());
                    }
                }
                Err(err) => {
                    if !dialog.daemon_attached || dialog.error.is_none() {
                        dialog.error = Some(err);
                    } else {
                        dialog.status = format!("刷新渠道失败：{err}");
                    }
                }
            }
        }
        JobOutcome::Pairing(result) => match result {
            Ok(snapshot) => {
                dialog.pairing = snapshot;
                dialog.clamp_cursors();
            }
            Err(err) => {
                if dialog.tab == ChannelsTab::Pairing {
                    dialog.status = format!("获取配对列表失败：{err}");
                }
            }
        },
        JobOutcome::Saved { result, is_create } => {
            dialog.busy = false;
            match result {
                Ok(info) => {
                    let id = info.config.id.clone();
                    dialog.mode = ChannelsMode::List;
                    dialog.tab = ChannelsTab::Channels;
                    dialog.error = None;
                    let msg = if is_create {
                        format!("已创建渠道 {id}（{}）", info.state)
                    } else {
                        format!("已保存渠道 {id}（{}）", info.state)
                    };
                    dialog.status = msg.clone();
                    service.status = Some(msg);
                    dialog.jobs.last_refresh = None;
                }
                Err(err) => {
                    dialog.error = Some(format!("保存渠道失败：{err}"));
                }
            }
        }
        JobOutcome::Deleted(result) => {
            dialog.busy = false;
            match result {
                Ok(()) => {
                    dialog.mode = ChannelsMode::List;
                    let msg = "已删除渠道".to_owned();
                    dialog.status = msg.clone();
                    service.status = Some(msg);
                    dialog.jobs.last_refresh = None;
                }
                Err(err) => {
                    dialog.mode = ChannelsMode::List;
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
                    dialog.jobs.last_refresh = None;
                    let msg = format!("已{verb}渠道 {id}");
                    dialog.status = msg.clone();
                    service.status = Some(msg);
                }
                Err(err) => {
                    dialog.error = Some(format!("{verb}失败：{err}"));
                }
            }
        }
        JobOutcome::PairingChanged(result) => {
            dialog.busy = false;
            match result {
                Ok(msg) => {
                    dialog.status = msg.clone();
                    service.status = Some(msg);
                }
                Err(err) => {
                    dialog.error = Some(err.clone());
                    dialog.status = err;
                }
            }
            dialog.jobs.last_refresh = None;
        }
        JobOutcome::QrStarted { kind, result } => {
            if dialog.active_qr_kind() != Some(kind) {
                return;
            }
            if !matches!(dialog.qr_state.as_str(), "starting") && dialog.qr_login_id.is_some() {
                return;
            }
            dialog.loading = false;
            match result {
                Ok(resp) => {
                    dialog.qr_login_id = Some(resp.login_id);
                    dialog.qr_url = Some(resp.qr_url);
                    dialog.qr_state = "wait".to_owned();
                    dialog.qr_message = None;
                    dialog.jobs.last_qr_poll = None;
                    dialog.error = None;
                    dialog.status = if kind == QrKind::Weixin {
                        "请使用微信扫描二维码登录".to_owned()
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
        JobOutcome::QrPolled {
            kind,
            login_id,
            result,
        } => {
            if dialog.active_qr_kind() != Some(kind)
                || dialog.qr_login_id.as_deref() != Some(login_id.as_str())
            {
                return;
            }
            if !matches!(dialog.qr_state.as_str(), "wait" | "scanned") {
                return;
            }
            match result {
                Ok(resp) => apply_qr_status(dialog, resp, service),
                Err(err) => {
                    dialog.qr_message = Some(format!("查询扫码状态失败：{err}"));
                    // 下一轮继续轮询，单次网络抖动不终止扫码。
                    dialog.jobs.last_qr_poll = Some(Instant::now());
                }
            }
        }
    }
}

fn apply_qr_status(
    dialog: &mut ChannelsDialog,
    resp: QrLoginStatusResponse,
    service: &mut ChannelsService,
) {
    let qr_kind = dialog.active_qr_kind();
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
            dialog.status = "已扫码，请在手机端确认登录/授权…".to_owned();
        }
        "expired" => {
            dialog.qr_state = "expired".to_owned();
            dialog.qr_message = Some("二维码已过期，按 r 或 Enter 重新生成二维码".to_owned());
            dialog.status = "二维码已过期".to_owned();
        }
        "confirmed" => {
            dialog.qr_state = "confirmed".to_owned();
            dialog.mode = ChannelsMode::List;
            dialog.tab = ChannelsTab::Channels;
            dialog.qr_login_id = None;
            dialog.qr_url = None;
            let msg = match resp.message {
                Some(text) if !text.trim().is_empty() => text,
                _ if qr_kind == Some(QrKind::Feishu) => {
                    "飞书应用创建成功，渠道已自动启动".to_owned()
                }
                _ => "微信扫码登录成功，渠道已自动创建并启动".to_owned(),
            };
            dialog.status = msg.clone();
            service.status = Some(msg);
            dialog.jobs.last_refresh = None;
        }
        "failed" => {
            dialog.qr_state = "failed".to_owned();
            dialog.qr_message = Some(
                resp.message
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| "操作失败，请重试".to_owned()),
            );
            dialog.status = "扫码流程失败，按 r 重试或 Esc 返回".to_owned();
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
pub fn service_channels_dialog(
    dialog: Option<&mut ChannelsDialog>,
    client: Option<&DaemonClient>,
) -> ChannelsService {
    let mut service = ChannelsService::default();
    let Some(dialog) = dialog else {
        return service;
    };
    let mut drained = Vec::new();
    while let Ok(job) = dialog.jobs.rx.try_recv() {
        drained.push(job);
    }
    let mut pending_pairing_refresh = false;
    for job in drained {
        if matches!(job.outcome, JobOutcome::PairingChanged(_)) {
            pending_pairing_refresh = true;
        }
        dialog.jobs.active.retain(|key| *key != job.key);
        apply_job_result(dialog, job, &mut service);
    }

    let Some(client) = client else {
        return service;
    };
    if !client.supports("channels.manage") {
        return service;
    }

    if pending_pairing_refresh {
        spawn_pairing_refresh(dialog, Some(client), false);
    }

    match dialog.mode {
        ChannelsMode::List => {
            let due = dialog
                .jobs
                .last_refresh
                .is_none_or(|last| last.elapsed() >= LIST_POLL_INTERVAL);
            if due {
                dialog.jobs.last_refresh = Some(Instant::now());
                spawn_list_refresh(dialog, Some(client), false);
                spawn_pairing_refresh(dialog, Some(client), false);
            }
        }
        ChannelsMode::WeixinQr | ChannelsMode::FeishuQr => {
            let active = matches!(dialog.qr_state.as_str(), "wait" | "scanned");
            if active && let Some(login_id) = dialog.qr_login_id.clone() {
                let due = dialog
                    .jobs
                    .last_qr_poll
                    .is_none_or(|last| last.elapsed() >= QR_POLL_INTERVAL);
                if due {
                    dialog.jobs.last_qr_poll = Some(Instant::now());
                    let kind = if matches!(dialog.mode, ChannelsMode::WeixinQr) {
                        QrKind::Weixin
                    } else {
                        QrKind::Feishu
                    };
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
    dialog: &mut ChannelsDialog,
    kind: QrKind,
    target_channel: Option<String>,
    base_url: Option<String>,
    client: Option<&DaemonClient>,
    status: &mut String,
) {
    dialog.qr_target_channel = target_channel.clone();
    dialog.qr_base_url = base_url.clone();
    dialog.qr_login_id = None;
    dialog.qr_url = None;
    dialog.qr_message = None;
    dialog.qr_state = "starting".to_owned();
    dialog.loading = true;
    dialog.error = None;
    dialog.mode = match kind {
        QrKind::Weixin => ChannelsMode::WeixinQr,
        QrKind::Feishu => ChannelsMode::FeishuQr,
    };
    let msg = match kind {
        QrKind::Weixin => "正在获取微信登录二维码…",
        QrKind::Feishu => "正在生成飞书应用创建二维码…",
    };
    dialog.status = msg.to_owned();
    let Some(client) = client else {
        dialog.loading = false;
        dialog.qr_state = "failed".to_owned();
        dialog.qr_message = Some(no_client_message());
        return;
    };
    dialog.jobs.last_qr_poll = Some(Instant::now());
    let start_target = target_channel.clone();
    let start_base = base_url.clone();
    spawn_job(dialog, client, JobKey::QrStart(kind), move |client| {
        let result = match kind {
            QrKind::Weixin => {
                client.weixin_qr_start(start_target.as_deref(), start_base.as_deref())
            }
            QrKind::Feishu => client.feishu_onboard_start(None, None),
        }
        .map_err(|err| error_text(&err));
        JobOutcome::QrStarted { kind, result }
    });
    *status = msg.to_owned();
}

fn require_client(
    dialog: &mut ChannelsDialog,
    client: Option<&DaemonClient>,
) -> Option<DaemonClient> {
    match client {
        Some(client) => Some(client.clone()),
        None => {
            dialog.error = Some(no_client_message());
            None
        }
    }
}

fn next_mutation_job(dialog: &mut ChannelsDialog) -> JobKey {
    loop {
        let seq = dialog.jobs.next_mutation_seq.max(1);
        dialog.jobs.next_mutation_seq = seq.wrapping_add(1).max(1);
        let key = JobKey::Mutation(seq);
        if !dialog.jobs.is_active(&key) {
            return key;
        }
    }
}

fn do_channel_action(
    dialog: &mut ChannelsDialog,
    client: Option<&DaemonClient>,
    action: &'static str,
    verb: &'static str,
    status: &mut String,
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
    let key = next_mutation_job(dialog);
    spawn_job(dialog, &client, key, move |client| JobOutcome::ActionDone {
        result: client
            .channel_action(&id, action)
            .map_err(|err| error_text(&err)),
        verb,
    });
    *status = dialog.status.clone();
}

fn do_edit_or_approve(
    dialog: &mut ChannelsDialog,
    client: Option<&DaemonClient>,
    status: &mut String,
) {
    match dialog.tab {
        ChannelsTab::Channels => open_selected_edit_form(dialog),
        ChannelsTab::Pairing => do_approve(dialog, client, status),
    }
}

fn do_approve(dialog: &mut ChannelsDialog, client: Option<&DaemonClient>, status: &mut String) {
    if dialog.busy {
        return;
    }
    let Some(PairingSelection::Pending {
        channel_id,
        user_id,
    }) = dialog.pairing_selection()
    else {
        dialog.status = if dialog.tab == ChannelsTab::Pairing {
            "选中项不是待批准请求（已批准用户可按 d/x 撤销）".to_owned()
        } else {
            dialog.status.clone()
        };
        return;
    };
    let Some(client) = require_client(dialog, client) else {
        return;
    };
    dialog.busy = true;
    dialog.error = None;
    let msg = format!("正在批准用户 {user_id}…");
    dialog.status = msg.clone();
    let key = next_mutation_job(dialog);
    spawn_job(dialog, &client, key, move |client| {
        JobOutcome::PairingChanged(
            client
                .channels_pairing_approve(&channel_id, &user_id)
                .map(|_| format!("已批准用户 {user_id}"))
                .map_err(|err| format!("批准失败：{}", error_text(&err))),
        )
    });
    *status = msg;
}

fn do_revoke(dialog: &mut ChannelsDialog, client: Option<&DaemonClient>, status: &mut String) {
    if dialog.busy {
        return;
    }
    match dialog.pairing_selection() {
        Some(PairingSelection::Approved {
            channel_id,
            user_id,
        }) => {
            let Some(client) = require_client(dialog, client) else {
                return;
            };
            dialog.busy = true;
            dialog.error = None;
            let msg = format!("正在撤销用户 {user_id} 的访问权限…");
            dialog.status = msg.clone();
            let key = next_mutation_job(dialog);
            spawn_job(dialog, &client, key, move |client| {
                JobOutcome::PairingChanged(
                    client
                        .channels_pairing_revoke(&channel_id, &user_id)
                        .map(|_| format!("已撤销用户 {user_id} 的授权"))
                        .map_err(|err| format!("撤销失败：{}", error_text(&err))),
                )
            });
            *status = msg;
        }
        Some(PairingSelection::Pending { .. }) => {
            dialog.status = "待批准请求按 Enter/a 批准；无需操作时会自动过期失效".to_owned();
        }
        None => {
            dialog.status = "当前没有配对记录".to_owned();
        }
    }
}

fn submit_form(dialog: &mut ChannelsDialog, client: Option<&DaemonClient>, status: &mut String) {
    if dialog.busy {
        return;
    }
    let cfg = apply_form_fields(&dialog.base_config, &dialog.fields);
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
    let msg = dialog.status.clone();
    let key = next_mutation_job(dialog);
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
    *status = msg;
}

fn launch_form_qr(dialog: &mut ChannelsDialog, client: Option<&DaemonClient>, status: &mut String) {
    match dialog.base_config.platform.as_str() {
        PLATFORM_WEIXIN => {
            let base_url = field_value(&dialog.fields, "base_url")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let target = dialog.editing_id.clone();
            start_qr_login(dialog, QrKind::Weixin, target, base_url, client, status);
        }
        PLATFORM_FEISHU => {
            start_qr_login(dialog, QrKind::Feishu, None, None, client, status);
        }
        _ => {
            dialog.status = "当前平台使用密钥凭证配置，无需扫码登录".to_owned();
        }
    }
}

fn delete_selected(dialog: &mut ChannelsDialog) {
    if let Some(id) = dialog.selected_item().map(|item| item.config.id.clone()) {
        dialog.mode = ChannelsMode::ConfirmDelete(id);
        dialog.status = "按 y 确认删除，其他任意键取消".to_owned();
    }
}

fn execute_delete(
    dialog: &mut ChannelsDialog,
    id: &str,
    client: Option<&DaemonClient>,
    status: &mut String,
) {
    let Some(client) = require_client(dialog, client) else {
        dialog.mode = ChannelsMode::List;
        return;
    };
    let id_owned = id.to_owned();
    dialog.busy = true;
    dialog.error = None;
    dialog.mode = ChannelsMode::List;
    let msg = format!("正在删除渠道 {id_owned}…");
    dialog.status = msg.clone();
    let key = next_mutation_job(dialog);
    spawn_job(dialog, &client, key, move |client| {
        JobOutcome::Deleted(
            client
                .channel_delete(&id_owned)
                .map(|_| ())
                .map_err(|err| error_text(&err)),
        )
    });
    *status = msg;
}

pub fn paste_text(dialog: &mut ChannelsDialog, text: &str) {
    if dialog.minimized || dialog.mode != ChannelsMode::EditForm {
        return;
    }
    if let Some(field) = dialog.fields.get_mut(dialog.field_cursor) {
        for c in text.chars() {
            if c != '\r' && c != '\n' {
                field.value.push(c);
            }
        }
    }
}

pub fn paste_text_slot(slot: &mut Option<ChannelsDialog>, text: &str) {
    if let Some(dialog) = slot.as_mut() {
        paste_text(dialog, text);
    }
}

fn step_back(dialog: &mut ChannelsDialog, status: &mut String) -> bool {
    match dialog.mode {
        ChannelsMode::List => {
            *status = "已关闭 IM 渠道管理".to_owned();
            return true;
        }
        ChannelsMode::WeixinQr | ChannelsMode::FeishuQr => {
            dialog.mode = ChannelsMode::List;
            dialog.qr_login_id = None;
            dialog.qr_url = None;
            dialog.qr_state.clear();
            dialog.qr_message = None;
            dialog.loading = false;
            dialog.status = "已退出扫码流程（已开始的扫码可稍后在渠道列表中重试）".to_owned();
        }
        _ => {
            dialog.mode = ChannelsMode::List;
            dialog.error = None;
            dialog.status = "按 Enter/e 编辑选中渠道，或 a 新增渠道".to_owned();
        }
    }
    false
}

fn handle_list_key(
    dialog: &mut ChannelsDialog,
    key: KeyEvent,
    client: Option<&DaemonClient>,
    status: &mut String,
) -> Option<bool> {
    // 返回 None 表示该按键不属于列表专属逻辑，继续走通用逻辑。
    let plain_char = |c: char| {
        matches!(key.code, KeyCode::Char(ch) if ch == c)
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    };
    let shift_char = |c: char| matches!(key.code, KeyCode::Char(ch) if ch == c);

    if key.code == KeyCode::F(5) {
        refresh_both(dialog, client, true);
        dialog.status = "正在刷新渠道与配对列表…".to_owned();
        return Some(true);
    }
    if dialog.tab == ChannelsTab::Channels {
        if plain_char('s') || plain_char('r') {
            let running = dialog
                .selected_item()
                .is_some_and(|i| is_running_state(&i.state));
            if running {
                do_channel_action(dialog, client, "stop", "停止", status);
            } else {
                do_channel_action(dialog, client, "start", "启动", status);
            }
            return Some(true);
        }
        if shift_char('R') {
            do_channel_action(dialog, client, "restart", "重启", status);
            return Some(true);
        }
        if plain_char('u') {
            refresh_both(dialog, client, true);
            dialog.status = "正在刷新渠道与配对列表…".to_owned();
            return Some(true);
        }
        if plain_char('a') || plain_char('n') {
            dialog.mode = ChannelsMode::PlatformPick;
            dialog.platform_cursor = 0;
            dialog.error = None;
            dialog.status = "选择要接入的平台（↑↓ 选择，Enter 确认，Esc 返回）".to_owned();
            return Some(true);
        }
        if plain_char('e') {
            do_edit_or_approve(dialog, client, status);
            return Some(true);
        }
        if plain_char('d') {
            delete_selected(dialog);
            return Some(true);
        }
        if plain_char('q') {
            if let Some(item) = dialog.selected_item() {
                match item.config.platform.as_str() {
                    PLATFORM_WEIXIN => {
                        let target = Some(item.config.id.clone());
                        let base_url = item.config.base_url.clone();
                        start_qr_login(dialog, QrKind::Weixin, target, base_url, client, status);
                    }
                    PLATFORM_FEISHU => {
                        start_qr_login(dialog, QrKind::Feishu, None, None, client, status);
                    }
                    _ => dialog.status = "该平台请使用密钥凭证，按 e 进入编辑".to_owned(),
                }
            } else {
                dialog.status = "请先选择渠道，或按 a 新增微信渠道扫码".to_owned();
            }
            return Some(true);
        }
    } else {
        if plain_char('a') {
            do_approve(dialog, client, status);
            return Some(true);
        }
        if plain_char('d') || plain_char('x') {
            do_revoke(dialog, client, status);
            return Some(true);
        }
        if plain_char('u') {
            spawn_pairing_refresh(dialog, client, false);
            dialog.status = "正在刷新配对列表…".to_owned();
            return Some(true);
        }
    }
    None
}

pub fn scroll_channels_dialog(dialog: &mut ChannelsDialog, up: bool) {
    if dialog.minimized {
        return;
    }
    dialog.move_selection(!up);
}

pub fn dispatch_key(
    top_dialog: Option<DialogId>,
    slot: &mut Option<ChannelsDialog>,
    key: KeyEvent,
    status: &mut String,
    client: Option<&DaemonClient>,
) -> bool {
    if top_dialog != Some(DialogId::Channels) {
        return false;
    }
    let Some(dialog) = slot.as_mut() else {
        return false;
    };
    if dialog.minimized {
        match key.code {
            KeyCode::Esc => {
                *slot = None;
                *status = "已关闭 IM 渠道管理".to_owned();
            }
            KeyCode::Enter => dialog.minimized = false,
            _ => {}
        }
        return true;
    }

    if key.code == KeyCode::Char('v') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if let Some(text) = crate::read_clipboard_text() {
            paste_text(dialog, &text);
        }
        return true;
    }

    if key.code == KeyCode::Esc {
        if dialog.mode == ChannelsMode::List {
            *slot = None;
            *status = "已关闭 IM 渠道管理".to_owned();
        } else {
            step_back(dialog, status);
        }
        return true;
    }

    if let ChannelsMode::ConfirmDelete(id) = dialog.mode.clone() {
        if matches!(key.code, KeyCode::Char('y' | 'Y')) {
            execute_delete(dialog, &id, client, status);
        } else {
            dialog.mode = ChannelsMode::List;
            dialog.status = "已取消删除".to_owned();
        }
        return true;
    }

    match dialog.mode.clone() {
        ChannelsMode::List => {
            match key.code {
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                    dialog.tab = match dialog.tab {
                        ChannelsTab::Channels => ChannelsTab::Pairing,
                        ChannelsTab::Pairing => ChannelsTab::Channels,
                    };
                    dialog.clamp_cursors();
                    dialog.error = None;
                    if dialog.tab == ChannelsTab::Pairing {
                        spawn_pairing_refresh(dialog, client, false);
                        dialog.status =
                            "配对审批：Enter/a 批准待批准用户 · d/x 撤销已授权用户 · Tab 返回渠道"
                                .to_owned();
                    } else {
                        dialog.status =
                            "渠道列表：Enter/e 编辑 · s/r 启停 · R 重启 · a 新增 · d 删除"
                                .to_owned();
                    }
                    return true;
                }
                KeyCode::Up => {
                    dialog.move_selection(false);
                    return true;
                }
                KeyCode::Down => {
                    dialog.move_selection(true);
                    return true;
                }
                KeyCode::Enter => {
                    do_edit_or_approve(dialog, client, status);
                    return true;
                }
                _ => {}
            }
            let plain = !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            if plain {
                match key.code {
                    KeyCode::Char('k') => {
                        dialog.move_selection(false);
                        return true;
                    }
                    KeyCode::Char('j') => {
                        dialog.move_selection(true);
                        return true;
                    }
                    _ => {}
                }
            }
            if let Some(consumed) = handle_list_key(dialog, key, client, status) {
                return consumed;
            }
            true
        }
        ChannelsMode::PlatformPick => {
            match key.code {
                KeyCode::Up => dialog.move_selection(false),
                KeyCode::Down => dialog.move_selection(true),
                KeyCode::Left => {
                    dialog.platform_cursor = dialog.platform_cursor.saturating_sub(1);
                }
                KeyCode::Right => {
                    dialog.platform_cursor =
                        (dialog.platform_cursor + 1).min(SUPPORTED_PLATFORMS.len() - 1);
                }
                KeyCode::Enter => {
                    let platform = SUPPORTED_PLATFORMS
                        .get(dialog.platform_cursor)
                        .copied()
                        .unwrap_or(PLATFORM_WEIXIN);
                    match platform {
                        PLATFORM_WEIXIN => {
                            start_qr_login(dialog, QrKind::Weixin, None, None, client, status);
                        }
                        _ => open_new_edit_form(dialog, platform),
                    }
                }
                KeyCode::Char('q')
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    match SUPPORTED_PLATFORMS
                        .get(dialog.platform_cursor)
                        .copied()
                        .unwrap_or(PLATFORM_WEIXIN)
                    {
                        PLATFORM_WEIXIN => {
                            start_qr_login(dialog, QrKind::Weixin, None, None, client, status);
                        }
                        PLATFORM_FEISHU => {
                            start_qr_login(dialog, QrKind::Feishu, None, None, client, status);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            true
        }
        ChannelsMode::EditForm => {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Char('s') if ctrl => {
                    submit_form(dialog, client, status);
                    true
                }
                KeyCode::Char('q') if ctrl => {
                    launch_form_qr(dialog, client, status);
                    true
                }
                KeyCode::F(2) => {
                    launch_form_qr(dialog, client, status);
                    true
                }
                KeyCode::Up | KeyCode::BackTab => {
                    dialog.move_selection(false);
                    if key.code == KeyCode::BackTab && dialog.field_cursor == 0 {
                        dialog.field_cursor = dialog.fields.len().saturating_sub(1);
                    }
                    true
                }
                KeyCode::Down | KeyCode::Tab => {
                    dialog.move_selection(true);
                    if key.code == KeyCode::Tab {
                        let len = dialog.fields.len().max(1);
                        dialog.field_cursor = (dialog.field_cursor + 1) % len;
                    }
                    true
                }
                KeyCode::Enter => {
                    if dialog.field_cursor + 1 < dialog.fields.len() {
                        dialog.field_cursor += 1;
                    } else {
                        submit_form(dialog, client, status);
                    }
                    true
                }
                KeyCode::Left | KeyCode::Right => {
                    let forward = key.code == KeyCode::Right;
                    if let Some(field) = dialog.fields.get_mut(dialog.field_cursor) {
                        let choices = field_choices(&field.key);
                        if !choices.is_empty() {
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
                    }
                    true
                }
                KeyCode::Backspace => {
                    if let Some(field) = dialog.fields.get_mut(dialog.field_cursor) {
                        field.value.pop();
                    }
                    true
                }
                KeyCode::Char(c)
                    if !c.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if let Some(field) = dialog.fields.get_mut(dialog.field_cursor) {
                        field.value.push(c);
                    }
                    true
                }
                _ => true,
            }
        }
        ChannelsMode::WeixinQr | ChannelsMode::FeishuQr => {
            if matches!(key.code, KeyCode::Char('r') | KeyCode::Enter)
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                let retryable = matches!(dialog.qr_state.as_str(), "expired" | "failed");
                let manual_refresh = matches!(key.code, KeyCode::Char('r'));
                if retryable || manual_refresh {
                    if dialog.active_qr_kind() == Some(QrKind::Weixin) {
                        start_qr_login(
                            dialog,
                            QrKind::Weixin,
                            dialog.qr_target_channel.clone(),
                            dialog.qr_base_url.clone(),
                            client,
                            status,
                        );
                    } else {
                        start_qr_login(dialog, QrKind::Feishu, None, None, client, status);
                    }
                }
            }
            true
        }
        ChannelsMode::ConfirmDelete(_) => true,
    }
}

pub fn dispatch_pointer(
    top_dialog: Option<DialogId>,
    slot: &mut Option<ChannelsDialog>,
    hit: Option<&Hit>,
    status: &mut String,
    client: Option<&DaemonClient>,
) -> bool {
    if top_dialog != Some(DialogId::Channels) || slot.is_none() {
        return false;
    }
    let Some(dialog) = slot.as_mut() else {
        return false;
    };
    match hit {
        Some(Hit::TrafficClose) => {
            *slot = None;
            *status = "已关闭 IM 渠道管理".to_owned();
            return true;
        }
        Some(Hit::TrafficMinimize) => {
            dialog.minimized = true;
            dialog.fullscreen = false;
            return true;
        }
        Some(Hit::TrafficOpenBrowser) => {
            dialog.fullscreen = !dialog.fullscreen;
            dialog.minimized = false;
            return true;
        }
        _ => {}
    }
    let Some(Hit::ChannelsAction(action)) = hit else {
        return false;
    };
    if dialog.minimized {
        return true;
    }
    match *action {
        ChannelsAction::SelectTab(tab) => {
            dialog.tab = tab;
            dialog.clamp_cursors();
            if dialog.mode != ChannelsMode::List {
                dialog.mode = ChannelsMode::List;
            }
            if tab == ChannelsTab::Pairing {
                spawn_pairing_refresh(dialog, client, false);
            }
        }
        ChannelsAction::ChannelRow(idx) => {
            dialog.mode = ChannelsMode::List;
            dialog.tab = ChannelsTab::Channels;
            dialog.selected = idx.min(dialog.items.len().saturating_sub(1));
        }
        ChannelsAction::PlatformRow(idx) => {
            dialog.platform_cursor = idx.min(SUPPORTED_PLATFORMS.len() - 1);
        }
        ChannelsAction::FieldRow(idx) => {
            dialog.field_cursor = idx.min(dialog.fields.len().saturating_sub(1));
        }
        ChannelsAction::PairingRow(idx) => {
            dialog.pairing_cursor = idx.min(dialog.pairing_total().saturating_sub(1));
        }
        ChannelsAction::StartStop => {
            let running = dialog
                .selected_item()
                .is_some_and(|i| is_running_state(&i.state));
            if running {
                do_channel_action(dialog, client, "stop", "停止", status);
            } else {
                do_channel_action(dialog, client, "start", "启动", status);
            }
        }
        ChannelsAction::Restart => {
            do_channel_action(dialog, client, "restart", "重启", status);
        }
        ChannelsAction::Refresh => refresh_both(dialog, client, true),
        ChannelsAction::Add => {
            dialog.tab = ChannelsTab::Channels;
            dialog.mode = ChannelsMode::PlatformPick;
            dialog.platform_cursor = 0;
            dialog.error = None;
        }
        ChannelsAction::Edit => do_edit_or_approve(dialog, client, status),
        ChannelsAction::Delete => {
            if dialog.tab == ChannelsTab::Pairing {
                do_revoke(dialog, client, status);
            } else {
                delete_selected(dialog);
            }
        }
        ChannelsAction::Save => submit_form(dialog, client, status),
        ChannelsAction::QrLogin => launch_form_qr(dialog, client, status),
        ChannelsAction::Approve => do_approve(dialog, client, status),
        ChannelsAction::Revoke => do_revoke(dialog, client, status),
        ChannelsAction::Back => {
            if step_back(dialog, status) {
                *slot = None;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_info(id: &str, platform: &str) -> ChannelStatusInfo {
        ChannelStatusInfo {
            config: ChannelConfig::new(platform, id),
            previews: ChannelSecretPreviews::default(),
            state: "stopped".to_owned(),
            last_error: None,
            connected_at: None,
        }
    }

    #[test]
    fn channels_form_fields_cover_each_platform_and_mask_secrets() {
        let wx = ChannelConfig::new("weixin", "wx-1");
        let wx_fields = build_form_fields(&wx, &ChannelSecretPreviews::default(), false);
        assert!(wx_fields.iter().any(|f| f.key == "base_url"));
        assert!(!wx_fields.iter().any(|f| f.key == "id"));

        let mut fs = ChannelConfig::new("feishu", "fs-1");
        fs.app_id = Some("cli_123".into());
        let fs_fields = build_form_fields(&fs, &ChannelSecretPreviews::default(), false);
        for key in ["name", "dm_policy", "app_id", "app_secret", "domain"] {
            assert!(fs_fields.iter().any(|f| f.key == key), "missing {key}");
        }
        let secret = fs_fields.iter().find(|f| f.key == "app_secret").unwrap();
        assert!(secret.secret && secret.value.is_empty());

        let wc = build_form_fields(
            &ChannelConfig::new("wecom", "wc-1"),
            &ChannelSecretPreviews::default(),
            true,
        );
        assert_eq!(wc[0].key, "id");
        assert!(wc.iter().any(|f| f.key == "bot_id" && f.secret == false));
        assert!(wc.iter().any(|f| f.key == "secret" && f.secret));

        let bb = build_form_fields(
            &ChannelConfig::new("bluebubbles", "bb-1"),
            &ChannelSecretPreviews::default(),
            false,
        );
        for key in [
            "server_url",
            "password",
            "webhook_base_url",
            "webhook_listen",
        ] {
            assert!(bb.iter().any(|f| f.key == key), "missing {key}");
        }
    }

    #[test]
    fn channels_blank_secret_becomes_none_and_policies_sanitize() {
        let mut base = ChannelConfig::new("feishu", "fs-main");
        base.app_secret = Some("original".into());
        let mut fields = build_form_fields(&base, &ChannelSecretPreviews::default(), false);
        for f in &mut fields {
            match f.key.as_str() {
                "name" => f.value = "  团队机器人  ".into(),
                "dm_policy" => f.value = "open".into(),
                "allow_all_users" => f.value = "true".into(),
                "allowed_users" => f.value = "u1, u2，u3, ".into(),
                "app_secret" => f.value.clear(),
                _ => {}
            }
        }
        let cfg = apply_form_fields(&base, &fields);
        assert_eq!(
            cfg.app_secret, None,
            "blank secret must become None for server preserve"
        );
        assert_eq!(cfg.name.as_deref(), Some("团队机器人"));
        assert_eq!(cfg.dm_policy, "open");
        assert!(cfg.allow_all_users);
        assert_eq!(cfg.allowed_users, vec!["u1", "u2", "u3"]);
        assert!(cfg.validate(false).is_ok());

        // 非空 secret 正常写入新值。
        let mut fields2 = fields.clone();
        fields2
            .iter_mut()
            .find(|f| f.key == "app_secret")
            .unwrap()
            .value = "new-secret".into();
        let cfg2 = apply_form_fields(&base, &fields2);
        assert_eq!(cfg2.app_secret.as_deref(), Some("new-secret"));
    }

    #[test]
    fn channels_qr_halfblock_renders_blocks_with_quiet_zone() {
        let rows = qr_halfblock_rows("https://ilinkai.weixin.qq.com/login?token=abc123");
        assert!(rows.len() > 8, "expected multi-row QR, got {rows:?}");
        let joined = rows.join("\n");
        assert!(
            joined.contains('█'),
            "QR must contain dark block characters"
        );
        assert!(
            rows[0].chars().all(|c| c == ' '),
            "quiet zone row must be light"
        );
        assert_eq!(
            rows[0].chars().count(),
            rows[rows.len() - 1].chars().count()
        );
        assert!(qr_halfblock_rows("").is_empty());
    }

    #[test]
    fn channels_pairing_and_list_selection_bounds_clamp() {
        let mut dialog = open_channels_dialog(None);
        assert_eq!(dialog.selected, 0);
        dialog.move_selection(true);
        assert_eq!(dialog.selected, 0);

        dialog.items = vec![sample_info("a", "wecom"), sample_info("b", "wecom")];
        for _ in 0..5 {
            dialog.move_selection(true);
        }
        assert_eq!(dialog.selected, 1);
        for _ in 0..5 {
            dialog.move_selection(false);
        }
        assert_eq!(dialog.selected, 0);

        dialog.tab = ChannelsTab::Pairing;
        dialog.pairing.pending = vec![blora_types::channels::PendingPairingView {
            channel_id: "a".into(),
            platform: "wecom".into(),
            user_id: "u-pending".into(),
            user_name: None,
            created_at_ms: 0,
            expires_at_ms: chrono::Utc::now().timestamp_millis() + 60_000,
        }];
        dialog.pairing.approved = vec![blora_types::channels::ApprovedUser {
            channel_id: "a".into(),
            platform: "wecom".into(),
            user_id: "u-approved".into(),
            user_name: None,
            approved_at_ms: 1,
        }];
        dialog.pairing_cursor = 0;
        assert!(matches!(
            dialog.pairing_selection(),
            Some(PairingSelection::Pending { .. })
        ));
        dialog.move_selection(true);
        assert!(matches!(
            dialog.pairing_selection(),
            Some(PairingSelection::Approved { .. })
        ));
        dialog.move_selection(true);
        assert_eq!(
            dialog.pairing_cursor, 1,
            "cursor clamps at last pairing entry"
        );
        assert_eq!(dialog.pairing_total(), 2);
    }

    #[test]
    fn channels_key_flow_navigation_and_delete_confirm_without_client() {
        let mut slot = Some(open_channels_dialog(None));
        let mut status = String::new();
        // 新增 -> 平台选择 -> Esc 返回。
        assert!(dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            &mut status,
            None,
        ));
        assert_eq!(slot.as_ref().unwrap().mode, ChannelsMode::PlatformPick);
        // 切到企业微信并 Enter 进入表单。
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut status,
            None,
        );
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut status,
            None,
        );
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut status,
            None,
        );
        {
            let d = slot.as_ref().unwrap();
            assert_eq!(d.mode, ChannelsMode::EditForm);
            assert_eq!(d.base_config.platform, PLATFORM_WECOM);
        }
        // 在 Secret 字段输入 'q' 不应触发扫码，而是作为普通字符输入。
        {
            let d = slot.as_mut().unwrap();
            d.field_cursor = d.fields.iter().position(|f| f.key == "secret").unwrap();
        }
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &mut status,
            None,
        );
        assert_eq!(slot.as_ref().unwrap().mode, ChannelsMode::EditForm);
        assert_eq!(
            slot.as_ref()
                .unwrap()
                .fields
                .iter()
                .find(|f| f.key == "secret")
                .unwrap()
                .value,
            "q"
        );

        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut status,
            None,
        );
        assert_eq!(slot.as_ref().unwrap().mode, ChannelsMode::List);

        // 无渠道时按 d 不进入确认删除；塞入假数据后验证非 y 键取消。
        slot.as_mut().unwrap().items = vec![sample_info("wc-1", "wecom")];
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
            &mut status,
            None,
        );
        assert_eq!(
            slot.as_ref().unwrap().mode,
            ChannelsMode::ConfirmDelete("wc-1".into())
        );
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut status,
            None,
        );
        assert_eq!(slot.as_ref().unwrap().mode, ChannelsMode::List);
        assert!(slot.is_some());

        // Tab 切换配对子页，再 Esc 两次关闭。
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            &mut status,
            None,
        );
        assert_eq!(slot.as_ref().unwrap().tab, ChannelsTab::Pairing);
        dispatch_key(
            Some(DialogId::Channels),
            &mut slot,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut status,
            None,
        );
        assert!(slot.is_none());
        assert!(!dispatch_key(
            Some(DialogId::Connect),
            &mut slot,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut status,
            None,
        ));
    }

    #[test]
    fn channels_dialog_renders_with_star_spinner_and_no_braille() {
        use crate::view::render_channels_dialog;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::layout::Rect;

        let mut dialog = open_channels_dialog(None);
        dialog.loading = true;
        dialog.status = "正在加载渠道列表".to_owned();
        let theme = crate::theme::Theme::dark();
        let mut terminal = Terminal::new(TestBackend::new(110, 40)).unwrap();
        terminal
            .draw(|frame| {
                render_channels_dialog(frame, Rect::new(0, 0, 110, 40), &dialog, None, &theme, 0);
            })
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(compact.contains("渠道"), "{text}");
        assert!(!compact.contains('⠋') && !compact.contains('⠙') && !compact.contains('⠹'));
    }

    #[test]
    fn channels_slash_command_and_im_alias_are_registered() {
        assert_eq!(
            crate::slash::resolve("channels").map(|spec| spec.name),
            Some("channels")
        );
        assert_eq!(
            crate::slash::resolve("im").map(|spec| spec.name),
            Some("channels")
        );
    }
}
