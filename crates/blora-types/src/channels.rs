// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared IM channel configuration, 0600 JSON storage, session mapping, and pairing store.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const PLATFORM_WEIXIN: &str = "weixin";
pub const PLATFORM_FEISHU: &str = "feishu";
pub const PLATFORM_WECOM: &str = "wecom";
pub const PLATFORM_BLUEBUBBLES: &str = "bluebubbles";
pub const PLATFORM_QQ: &str = "qq";
pub const PLATFORM_SNOWLUMA: &str = "snowluma";
pub const SUPPORTED_PLATFORMS: [&str; 6] = [
    PLATFORM_WEIXIN,
    PLATFORM_FEISHU,
    PLATFORM_WECOM,
    PLATFORM_BLUEBUBBLES,
    PLATFORM_QQ,
    PLATFORM_SNOWLUMA,
];

pub const SNOWLUMA_MODE_WEBSOCKET: &str = "websocket";
pub const SNOWLUMA_MODE_WEBSOCKET_REVERSE: &str = "websocket-reverse";
pub const SNOWLUMA_MODE_HTTP_SSE: &str = "http-sse";
pub const SNOWLUMA_MODE_HTTP_WEBHOOK: &str = "http-webhook";
pub const SNOWLUMA_CONNECTION_MODES: [&str; 4] = [
    SNOWLUMA_MODE_WEBSOCKET,
    SNOWLUMA_MODE_WEBSOCKET_REVERSE,
    SNOWLUMA_MODE_HTTP_SSE,
    SNOWLUMA_MODE_HTTP_WEBHOOK,
];
pub const SNOWLUMA_DEFAULT_BASE_URL: &str = "http://127.0.0.1:3000";
pub const SNOWLUMA_DEFAULT_WEBSOCKET_URL: &str = "ws://127.0.0.1:3001/";

fn default_permission_mode() -> String {
    "auto".to_owned()
}
fn default_dm_policy() -> String {
    "pairing".to_owned()
}
fn default_group_policy() -> String {
    "disabled".to_owned()
}
fn default_feishu_domain() -> String {
    "feishu".to_owned()
}
fn default_connection_mode() -> String {
    "websocket".to_owned()
}
fn default_timeline_retention_days() -> u32 {
    7
}
fn default_timeline_max_messages_per_group() -> u32 {
    2000
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ChannelConfig {
    pub id: String,
    pub platform: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub workspace: Option<String>,
    pub permission_mode: String,
    pub dm_policy: String,
    pub group_policy: String,
    pub allow_all_users: bool,
    pub allowed_users: Vec<String>,
    pub group_allowed_ids: Vec<String>,
    pub require_mention: bool,
    // WeChat (iLink)
    pub account_id: Option<String>,
    pub token: Option<String>,
    pub base_url: Option<String>,
    pub cdn_base_url: Option<String>,
    pub split_multiline: bool,
    // Feishu / Lark
    pub app_id: Option<String>,
    pub app_secret: Option<String>,
    pub domain: String,
    pub connection_mode: String,
    pub encrypt_key: Option<String>,
    pub verification_token: Option<String>,
    // WeCom AI Bot
    pub bot_id: Option<String>,
    pub secret: Option<String>,
    pub websocket_url: Option<String>,
    // BlueBubbles (iMessage)
    pub server_url: Option<String>,
    pub password: Option<String>,
    pub webhook_base_url: Option<String>,
    pub webhook_listen: Option<String>,
    pub send_read_receipts: bool,
    pub mention_patterns: Vec<String>,
    // Group chat wake classifier and timeline retention defaults (QQ / group-aware channels)
    pub wake_classifier_provider: Option<String>,
    pub wake_classifier_model: Option<String>,
    #[serde(default = "default_timeline_retention_days")]
    pub timeline_retention_days: u32,
    #[serde(default = "default_timeline_max_messages_per_group")]
    pub timeline_max_messages_per_group: u32,
    /// Whether to automatically prune old local group messages. Off by default
    /// so the local archive keeps every message; retention fields only apply
    /// when this is enabled.
    #[serde(default)]
    pub timeline_auto_prune: bool,
    /// Optional QQ Ark/card template id. When set, outbound QQ messages may try an Ark card
    /// first and degrade to Markdown/text on failure.
    pub ark_template_id: Option<String>,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            platform: String::new(),
            name: None,
            enabled: true,
            workspace: None,
            permission_mode: default_permission_mode(),
            dm_policy: default_dm_policy(),
            group_policy: default_group_policy(),
            allow_all_users: false,
            allowed_users: Vec::new(),
            group_allowed_ids: Vec::new(),
            require_mention: true,
            account_id: None,
            token: None,
            base_url: None,
            cdn_base_url: None,
            split_multiline: false,
            app_id: None,
            app_secret: None,
            domain: default_feishu_domain(),
            connection_mode: default_connection_mode(),
            encrypt_key: None,
            verification_token: None,
            bot_id: None,
            secret: None,
            websocket_url: None,
            server_url: None,
            password: None,
            webhook_base_url: None,
            webhook_listen: None,
            send_read_receipts: true,
            mention_patterns: Vec::new(),
            wake_classifier_provider: None,
            wake_classifier_model: None,
            timeline_retention_days: default_timeline_retention_days(),
            timeline_max_messages_per_group: default_timeline_max_messages_per_group(),
            timeline_auto_prune: false,
            ark_template_id: None,
        }
    }
}

pub fn valid_channel_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn safe_qq_base_url(raw: &str) -> bool {
    let t = raw.trim();
    t.starts_with("https://")
        || t.starts_with("http://127.0.0.1")
        || t.starts_with("http://localhost")
        || t.starts_with("http://[::1]")
}

fn valid_http_url(raw: &str) -> bool {
    let t = raw.trim();
    let rest = t
        .strip_prefix("http://")
        .or_else(|| t.strip_prefix("https://"));
    rest.is_some_and(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        !host.is_empty() && !host.starts_with(':')
    })
}

fn valid_ws_url(raw: &str) -> bool {
    let t = raw.trim();
    let rest = t.strip_prefix("ws://").or_else(|| t.strip_prefix("wss://"));
    rest.is_some_and(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        !host.is_empty() && !host.starts_with(':')
    })
}

/// Normalize SnowLuma OneBot transport mode aliases to canonical mode strings.
pub fn normalize_snowluma_mode(raw: &str) -> Result<&'static str, String> {
    let mode = raw.trim().to_ascii_lowercase();
    let canonical = match mode.as_str() {
        "" | "websocket" | "ws" | "ws-client" | "forward-ws" | "ws-forward" => {
            SNOWLUMA_MODE_WEBSOCKET
        }
        "websocket-reverse" | "ws-reverse" | "reverse-ws" | "ws-server" | "reverse" => {
            SNOWLUMA_MODE_WEBSOCKET_REVERSE
        }
        "http-sse" | "sse" | "http_sse" => SNOWLUMA_MODE_HTTP_SSE,
        "http-webhook" | "webhook" | "http" | "http-client" | "http-post" => {
            SNOWLUMA_MODE_HTTP_WEBHOOK
        }
        other => {
            return Err(format!(
                "未知 SnowLuma 连接模式 {other}（支持：{}）",
                SNOWLUMA_CONNECTION_MODES.join(", ")
            ));
        }
    };
    Ok(canonical)
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn redact_preview(value: &Option<String>) -> Option<String> {
    let text = non_empty(value)?;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 8 {
        return Some("***".to_owned());
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    Some(format!("{prefix}…{suffix}"))
}

impl ChannelConfig {
    pub fn new(platform: &str, id: &str) -> Self {
        Self {
            id: id.to_owned(),
            platform: platform.to_owned(),
            domain: if platform == PLATFORM_QQ {
                "qq".to_owned()
            } else {
                default_feishu_domain()
            },
            ..Self::default()
        }
    }

    /// Apply environment variable overrides for secrets and endpoints.
    pub fn apply_env_overrides(&mut self) {
        let set = |key: &str, target: &mut Option<String>| {
            if let Ok(value) = std::env::var(key)
                && !value.trim().is_empty()
            {
                *target = Some(value);
            }
        };
        match self.platform.as_str() {
            PLATFORM_WEIXIN => {
                set("BLORA_WEIXIN_TOKEN", &mut self.token);
                set("BLORA_WEIXIN_ACCOUNT_ID", &mut self.account_id);
                set("BLORA_WEIXIN_BASE_URL", &mut self.base_url);
            }
            PLATFORM_FEISHU => {
                set("BLORA_FEISHU_APP_ID", &mut self.app_id);
                set("BLORA_FEISHU_APP_SECRET", &mut self.app_secret);
                if let Ok(domain) = std::env::var("BLORA_FEISHU_DOMAIN")
                    && (domain == "feishu" || domain == "lark")
                {
                    self.domain = domain;
                }
            }
            PLATFORM_WECOM => {
                set("BLORA_WECOM_BOT_ID", &mut self.bot_id);
                set("BLORA_WECOM_SECRET", &mut self.secret);
            }
            PLATFORM_BLUEBUBBLES => {
                set("BLORA_BLUEBUBBLES_SERVER_URL", &mut self.server_url);
                set("BLORA_BLUEBUBBLES_PASSWORD", &mut self.password);
            }
            PLATFORM_QQ => {
                set("BLORA_QQ_APP_ID", &mut self.app_id);
                set("BLORA_QQ_APP_SECRET", &mut self.app_secret);
                set("BLORA_QQ_BASE_URL", &mut self.base_url);
            }
            PLATFORM_SNOWLUMA => {
                set("BLORA_SNOWLUMA_TOKEN", &mut self.token);
                set("BLORA_SNOWLUMA_BASE_URL", &mut self.base_url);
                set("BLORA_SNOWLUMA_WEBSOCKET_URL", &mut self.websocket_url);
                if let Ok(mode) = std::env::var("BLORA_SNOWLUMA_CONNECTION_MODE")
                    && !mode.trim().is_empty()
                {
                    self.connection_mode = mode;
                }
            }
            _ => {}
        }
    }

    /// Validate id, platform, policies, and required platform credentials.
    pub fn validate(&self, require_credentials: bool) -> Result<(), String> {
        if !valid_channel_id(&self.id) {
            return Err("渠道 id 只能包含字母、数字、-、_（1~64 位），例如 feishu-main".to_owned());
        }
        if !SUPPORTED_PLATFORMS.contains(&self.platform.as_str()) {
            return Err(format!(
                "暂不支持的平台 {}（当前支持：{}）",
                self.platform,
                SUPPORTED_PLATFORMS.join(", ")
            ));
        }
        for policy in [&self.dm_policy] {
            if !matches!(
                policy.as_str(),
                "pairing" | "allowlist" | "open" | "disabled"
            ) {
                return Err(format!("未知 dm_policy: {policy}"));
            }
        }
        if !matches!(
            self.group_policy.as_str(),
            "disabled" | "mention" | "allowlist" | "open" | "pairing"
        ) {
            return Err(format!("未知 group_policy: {}", self.group_policy));
        }
        if (self.dm_policy == "open" || self.group_policy == "open") && !self.allow_all_users {
            return Err(
                "dm_policy/group_policy 设为 open 时必须同时设置 allowAllUsers=true（防止误开放）"
                    .to_owned(),
            );
        }
        if !require_credentials {
            return Ok(());
        }
        match self.platform.as_str() {
            PLATFORM_WEIXIN => {
                if non_empty(&self.token).is_none() || non_empty(&self.account_id).is_none() {
                    return Err("微信渠道缺少 token 或 accountId（请先扫码登录）".to_owned());
                }
            }
            PLATFORM_FEISHU => {
                if self.connection_mode != "websocket" {
                    return Err(
                        "当前飞书渠道仅支持 connectionMode=websocket（长连接模式）".to_owned()
                    );
                }
                if !matches!(self.domain.as_str(), "feishu" | "lark") {
                    return Err("飞书 domain 只能是 feishu 或 lark".to_owned());
                }
                if non_empty(&self.app_id).is_none() || non_empty(&self.app_secret).is_none() {
                    return Err("飞书渠道缺少 appId 或 appSecret".to_owned());
                }
            }
            PLATFORM_WECOM => {
                if non_empty(&self.bot_id).is_none() || non_empty(&self.secret).is_none() {
                    return Err("企微 AI Bot 缺少 botId 或 secret".to_owned());
                }
            }
            PLATFORM_BLUEBUBBLES => {
                if non_empty(&self.server_url).is_none() || non_empty(&self.password).is_none() {
                    return Err("BlueBubbles 缺少 serverUrl 或 password".to_owned());
                }
                if let Some(listen) = non_empty(&self.webhook_listen) {
                    listen.parse::<std::net::SocketAddr>().map_err(|_| {
                        format!("webhookListen 必须是 host:port 格式（当前: {listen}）")
                    })?;
                }
            }
            PLATFORM_QQ => {
                if non_empty(&self.app_id).is_none() || non_empty(&self.app_secret).is_none() {
                    return Err(
                        "QQ 官方机器人缺少 appId 或 appSecret（请在 QQ 开放平台 q.qq.com 获取）"
                            .to_owned(),
                    );
                }
                if let Some(custom) = non_empty(&self.base_url)
                    && !safe_qq_base_url(custom)
                {
                    return Err(
                        "QQ baseUrl 自定义地址必须使用 https://（回环本机测试可用 http://127.0.0.1）"
                            .to_owned(),
                    );
                }
            }
            PLATFORM_SNOWLUMA => {
                if non_empty(&self.token).is_none() {
                    return Err(
                        "SnowLuma 渠道缺少 accessToken（请在 SnowLuma WebUI 的 OneBot 网络配置中复制 accessToken）"
                            .to_owned(),
                    );
                }
                let mode = normalize_snowluma_mode(&self.connection_mode)?;
                match mode {
                    SNOWLUMA_MODE_WEBSOCKET => {
                        let url = self.snowluma_ws_url();
                        if !valid_ws_url(&url) {
                            return Err(format!(
                                "SnowLuma websocketUrl 必须是 ws:// 或 wss:// 地址（当前: {url}）"
                            ));
                        }
                    }
                    SNOWLUMA_MODE_WEBSOCKET_REVERSE | SNOWLUMA_MODE_HTTP_WEBHOOK => {
                        if mode == SNOWLUMA_MODE_HTTP_WEBHOOK {
                            let url = self.snowluma_http_base();
                            if !valid_http_url(&url) {
                                return Err(format!(
                                    "SnowLuma baseUrl 必须是 http:// 或 https:// 地址（当前: {url}）"
                                ));
                            }
                        }
                        if let Some(listen) = non_empty(&self.webhook_listen) {
                            listen.parse::<std::net::SocketAddr>().map_err(|_| {
                                format!("webhookListen 必须是 host:port 格式（当前: {listen}）")
                            })?;
                        }
                    }
                    SNOWLUMA_MODE_HTTP_SSE => {
                        let url = self.snowluma_http_base();
                        if !valid_http_url(&url) {
                            return Err(format!(
                                "SnowLuma baseUrl 必须是 http:// 或 https:// 地址（当前: {url}）"
                            ));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Merge secrets that were omitted (or blank) in an update payload.
    pub fn preserve_omitted_secrets(&mut self, existing: &Self) {
        for (field, old) in [
            (&mut self.token, &existing.token),
            (&mut self.app_secret, &existing.app_secret),
            (&mut self.secret, &existing.secret),
            (&mut self.password, &existing.password),
            (&mut self.encrypt_key, &existing.encrypt_key),
            (&mut self.verification_token, &existing.verification_token),
        ] {
            if non_empty(field).is_none() && non_empty(old).is_some() {
                *field = old.clone();
            }
        }
    }

    /// Redacted view safe for API responses: secret fields cleared, previews set.
    pub fn redacted(&self) -> (Self, ChannelSecretPreviews) {
        let previews = ChannelSecretPreviews {
            token_preview: redact_preview(&self.token),
            app_secret_preview: redact_preview(&self.app_secret),
            secret_preview: redact_preview(&self.secret),
            password_preview: redact_preview(&self.password),
        };
        let mut clone = self.clone();
        clone.token = None;
        clone.app_secret = None;
        clone.secret = None;
        clone.password = None;
        clone.encrypt_key = None;
        clone.verification_token = None;
        (clone, previews)
    }

    /// Default base URL for the WeChat iLink API.
    pub fn weixin_base_url(&self) -> String {
        non_empty(&self.base_url)
            .unwrap_or("https://ilinkai.weixin.qq.com")
            .trim_end_matches('/')
            .to_owned()
    }

    pub fn wecom_websocket_url(&self) -> String {
        non_empty(&self.websocket_url)
            .unwrap_or("wss://openws.work.weixin.qq.com")
            .to_owned()
    }

    pub fn feishu_open_base(&self) -> String {
        if self.domain == "lark" {
            "https://open.larksuite.com".to_owned()
        } else {
            "https://open.feishu.cn".to_owned()
        }
    }

    /// QQ Open Platform REST base URL (`domain == "sandbox"` selects the sandbox environment).
    pub fn qq_api_base(&self) -> String {
        if let Some(custom) = non_empty(&self.base_url) {
            return custom.trim_end_matches('/').to_owned();
        }
        if self.qq_is_sandbox() {
            "https://sandbox.api.sgroup.qq.com".to_owned()
        } else {
            "https://api.bot.qq.com".to_owned()
        }
    }

    pub fn qq_is_sandbox(&self) -> bool {
        non_empty(&self.base_url).is_none() && self.domain.trim() == "sandbox"
    }

    /// Canonical SnowLuma OneBot transport mode.
    pub fn snowluma_mode(&self) -> String {
        normalize_snowluma_mode(&self.connection_mode)
            .unwrap_or(SNOWLUMA_MODE_WEBSOCKET)
            .to_owned()
    }

    pub fn snowluma_http_base(&self) -> String {
        non_empty(&self.base_url)
            .unwrap_or(SNOWLUMA_DEFAULT_BASE_URL)
            .trim_end_matches('/')
            .to_owned()
    }

    pub fn snowluma_ws_url(&self) -> String {
        non_empty(&self.websocket_url)
            .unwrap_or(SNOWLUMA_DEFAULT_WEBSOCKET_URL)
            .to_owned()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSecretPreviews {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_secret_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_preview: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelPermissionStatus {
    Available,
    Unavailable,
    Unknown,
    Disabled,
}

impl ChannelPermissionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
            Self::Disabled => "disabled",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "可用",
            Self::Unavailable => "不可用",
            Self::Unknown => "未检测",
            Self::Disabled => "已关闭",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelPermissionInfo {
    pub id: String,
    pub label: String,
    pub status: ChannelPermissionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl ChannelPermissionInfo {
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        status: ChannelPermissionStatus,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            status,
            detail: None,
            code: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelStatusInfo {
    pub config: ChannelConfig,
    #[serde(flatten)]
    pub previews: ChannelSecretPreviews,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<String>,
    #[serde(default)]
    pub platform_permissions: Vec<ChannelPermissionInfo>,
    #[serde(default)]
    pub group_permissions: BTreeMap<String, Vec<ChannelPermissionInfo>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrLoginStartResponse {
    pub login_id: String,
    pub qr_url: String,
    pub expires_at_ms: i64,
    /// Inline SVG QR code rendered locally by the daemon (never sent to third-party QR services).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_svg: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrLoginStatusResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_svg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingSnapshot {
    pub pending: Vec<PendingPairingView>,
    pub approved: Vec<ApprovedUser>,
}

// ---------------------------------------------------------------------------
// Private JSON file helpers (0600, atomic, no symlinks)
// ---------------------------------------------------------------------------

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    crate::restrict_private_path(dir, true)?;
    Ok(())
}

fn read_private_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    if !crate::daemon_network::reject_symlink_or_nonfile(path, "channel file")? {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)?;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "channel file permissions too broad (expected 0600): {}",
                    path.display()
                ),
            ));
        }
    }
    fs::read(path).map(Some)
}

fn write_private_json<T: Serialize>(dir: &Path, path: &Path, value: &T) -> io::Result<()> {
    ensure_private_dir(dir)?;
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    crate::daemon_network::reject_symlink_or_nonfile(path, "channel file")?;
    crate::daemon_network::write_private_atomic(dir, path, &bytes)
}

fn remove_private_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to remove non-regular file: {}", path.display()),
        )),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn write_text_atomic(dir: &Path, path: &Path, text: &str) -> io::Result<()> {
    ensure_private_dir(dir)?;
    crate::daemon_network::write_private_atomic(dir, path, text.as_bytes())
}

// ---------------------------------------------------------------------------
// ChannelStore: per-instance <root>/instances/<id>.json + sessions + weixin state
// ---------------------------------------------------------------------------

pub struct ChannelStore {
    root: PathBuf,
    lock: Mutex<()>,
}

impl ChannelStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            lock: Mutex::new(()),
        }
    }

    /// Resolve the default root `<blora_home>/channels` from explicit home or env.
    pub fn default_root(home: Option<&Path>) -> PathBuf {
        if let Some(path) = std::env::var_os("BLORA_CHANNELS_DIR").filter(|v| !v.is_empty()) {
            return PathBuf::from(path);
        }
        let base = match home {
            Some(home) => home.to_path_buf(),
            None => std::env::var_os("BLORA_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    let home = std::env::var_os("HOME")
                        .or_else(|| std::env::var_os("USERPROFILE"))
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("."));
                    home.join(".blora")
                }),
        };
        base.join("channels")
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn instances_dir(&self) -> PathBuf {
        self.root.join("instances")
    }

    fn config_path(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_channel_id(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid channel id: {id}"),
            ));
        }
        Ok(self.instances_dir().join(format!("{id}.json")))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn list(&self) -> io::Result<Vec<ChannelConfig>> {
        let _guard = self.lock();
        let dir = self.instances_dir();
        let mut entries: Vec<fs::DirEntry> = match fs::read_dir(&dir) {
            Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        entries.sort_by_key(|entry| entry.file_name());
        let mut configs = Vec::new();
        for entry in entries {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Some(bytes) = read_private_bytes(&path)? {
                let mut cfg: ChannelConfig = serde_json::from_slice(&bytes).map_err(|err| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid channel config {}: {err}", path.display()),
                    )
                })?;
                if cfg.id.is_empty()
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                {
                    cfg.id = stem.to_owned();
                }
                cfg.apply_env_overrides();
                configs.push(cfg);
            }
        }
        Ok(configs)
    }

    pub fn get(&self, id: &str) -> io::Result<Option<ChannelConfig>> {
        let _guard = self.lock();
        self.get_locked(id)
    }

    fn get_locked(&self, id: &str) -> io::Result<Option<ChannelConfig>> {
        let path = self.config_path(id)?;
        let Some(bytes) = read_private_bytes(&path)? else {
            return Ok(None);
        };
        let mut cfg: ChannelConfig = serde_json::from_slice(&bytes).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid channel config {}: {err}", path.display()),
            )
        })?;
        cfg.apply_env_overrides();
        Ok(Some(cfg))
    }

    pub fn save(&self, cfg: &ChannelConfig) -> io::Result<()> {
        let _guard = self.lock();
        let path = self.config_path(&cfg.id)?;
        write_private_json(&self.instances_dir(), &path, cfg)
    }

    pub fn delete(&self, id: &str) -> io::Result<()> {
        let _guard = self.lock();
        let path = self.config_path(id)?;
        remove_private_file(&path)
    }

    /// Read a small JSON blob scoped to a channel (e.g. WeChat tokens or typing cache).
    pub fn load_state<T: serde::de::DeserializeOwned>(
        &self,
        channel_id: &str,
        name: &str,
    ) -> io::Result<Option<T>> {
        let path = self.state_path(channel_id, name)?;
        let Some(bytes) = read_private_bytes(&path)? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    pub fn save_state<T: Serialize>(
        &self,
        channel_id: &str,
        name: &str,
        value: &T,
    ) -> io::Result<()> {
        let path = self.state_path(channel_id, name)?;
        let dir = self.root.join("state");
        write_private_json(&dir, &path, value)
    }

    pub fn load_cursor(&self, account_id: &str) -> String {
        let safe: String = account_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(96)
            .collect();
        let path = self.root.join("state").join(format!("{safe}.cursor"));
        fs::read_to_string(path)
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    pub fn save_cursor(&self, account_id: &str, cursor: &str) -> io::Result<()> {
        let safe: String = account_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(96)
            .collect();
        let dir = self.root.join("state");
        let path = dir.join(format!("{safe}.cursor"));
        write_text_atomic(&dir, &path, cursor)
    }

    fn state_path(&self, channel_id: &str, name: &str) -> io::Result<PathBuf> {
        if !valid_channel_id(channel_id) || !valid_channel_id(name) || name.len() > 48 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid state key",
            ));
        }
        Ok(self
            .root
            .join("state")
            .join(format!("{channel_id}-{name}.json")))
    }
}

// ---------------------------------------------------------------------------
// SessionMapStore: chat session key -> Blora SessionId string
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionMapFile {
    entries: HashMap<String, String>,
}

pub struct SessionMapStore {
    path: PathBuf,
    entries: Mutex<HashMap<String, String>>,
}

impl SessionMapStore {
    pub fn load(root: &Path) -> Self {
        let path = root.join("sessions.json");
        let entries = read_private_bytes(&path)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<SessionMapFile>(&bytes).ok())
            .map(|file| file.entries)
            .unwrap_or_default();
        Self {
            path,
            entries: Mutex::new(entries),
        }
    }

    fn save_locked(&self, map: &HashMap<String, String>) -> io::Result<()> {
        let dir = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        write_private_json(
            &dir,
            &self.path,
            &SessionMapFile {
                entries: map.clone(),
            },
        )
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(key)
            .cloned()
    }

    pub fn set(&self, key: &str, session_id: &str) -> io::Result<()> {
        let mut map = self.entries.lock().unwrap_or_else(|err| err.into_inner());
        map.insert(key.to_owned(), session_id.to_owned());
        self.save_locked(&map)
    }

    pub fn remove(&self, key: &str) -> io::Result<()> {
        let mut map = self.entries.lock().unwrap_or_else(|err| err.into_inner());
        map.remove(key);
        self.save_locked(&map)
    }

    /// Remove every mapping whose key starts with `prefix`, returning how many
    /// entries were removed.
    pub fn remove_with_prefix(&self, prefix: &str) -> io::Result<usize> {
        let mut map = self.entries.lock().unwrap_or_else(|err| err.into_inner());
        let before = map.len();
        map.retain(|key, _| !key.starts_with(prefix));
        let removed = before - map.len();
        if removed > 0 {
            self.save_locked(&map)?;
        }
        Ok(removed)
    }
}

// ---------------------------------------------------------------------------
// PairingStore: DM pairing codes + approved users
// ---------------------------------------------------------------------------

const PAIRING_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_TTL_MS: i64 = 60 * 60 * 1000;
const REQUEST_INTERVAL_MS: i64 = 10 * 60 * 1000;
const MAX_PENDING_PER_CHANNEL: usize = 3;
const MAX_FAILURES: u32 = 5;
const LOCKOUT_MS: i64 = 60 * 60 * 1000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPairingView {
    pub channel_id: String,
    pub platform: String,
    pub user_id: String,
    pub user_name: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedUser {
    pub channel_id: String,
    pub platform: String,
    pub user_id: String,
    pub user_name: Option<String>,
    pub approved_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredPending {
    #[serde(flatten)]
    view: PendingPairingView,
    salt: String,
    code_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingFile {
    entries: Vec<StoredPending>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ApprovedFile {
    entries: Vec<ApprovedUser>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingIssue {
    /// Newly generated plaintext code (returned once, never persisted).
    Issued { code: String, expires_at_ms: i64 },
    /// An unexpired code is already pending for this user.
    AlreadyPending { expires_at_ms: i64 },
    /// Requested too soon after a previous code attempt.
    TooSoon { retry_after_secs: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingApproveOutcome {
    Approved { user_id: String },
    InvalidOrExpired,
    Locked { remaining_secs: u64 },
}

pub struct PairingStore {
    dir: PathBuf,
    pending_path: PathBuf,
    approved_path: PathBuf,
    pending: Mutex<Vec<StoredPending>>,
    approved: Mutex<Vec<ApprovedUser>>,
    attempts: Mutex<HashMap<String, (u32, i64)>>,
}

impl PairingStore {
    pub fn load(root: &Path) -> Self {
        let dir = root.join("pairing");
        let pending_path = dir.join("pending.json");
        let approved_path = dir.join("approved.json");
        let pending = read_private_bytes(&pending_path)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<PendingFile>(&bytes).ok())
            .map(|f| f.entries)
            .unwrap_or_default();
        let approved = read_private_bytes(&approved_path)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<ApprovedFile>(&bytes).ok())
            .map(|f| f.entries)
            .unwrap_or_default();
        Self {
            dir,
            pending_path,
            approved_path,
            pending: Mutex::new(pending),
            approved: Mutex::new(approved),
            attempts: Mutex::new(HashMap::new()),
        }
    }

    fn hash_code(salt: &str, code: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(salt.as_bytes());
        hasher.update(b":");
        hasher.update(code.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }

    fn generate_code() -> String {
        let mut out = String::with_capacity(8);
        while out.len() < 8 {
            for byte in uuid::Uuid::new_v4().as_bytes() {
                // Rejection sampling keeps modulo uniform (32 * 8 == 256 is exact).
                out.push(PAIRING_ALPHABET[(byte % 32) as usize] as char);
                if out.len() == 8 {
                    break;
                }
            }
        }
        out
    }

    fn persist_pending(&self, entries: &[StoredPending]) -> io::Result<()> {
        write_private_json(
            &self.dir,
            &self.pending_path,
            &PendingFile {
                entries: entries.to_vec(),
            },
        )
    }

    fn persist_approved(&self, entries: &[ApprovedUser]) -> io::Result<()> {
        write_private_json(
            &self.dir,
            &self.approved_path,
            &ApprovedFile {
                entries: entries.to_vec(),
            },
        )
    }

    pub fn is_approved(&self, channel_id: &str, user_id: &str) -> bool {
        self.approved
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .any(|entry| entry.channel_id == channel_id && entry.user_id == user_id)
    }

    /// Nickname remembered for an already-approved user (never grants access).
    pub fn approved_user_name(&self, user_id: &str) -> Option<String> {
        self.approved
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .find(|entry| entry.user_id == user_id)
            .and_then(|entry| entry.user_name.as_deref().map(str::trim))
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    }

    /// Cache a learned display name onto existing approved records only.
    pub fn remember_user_name(&self, user_id: &str, user_name: &str) -> io::Result<()> {
        let name = user_name.trim();
        if name.is_empty() || name == user_id.trim() {
            return Ok(());
        }
        let mut approved = self.approved.lock().unwrap_or_else(|err| err.into_inner());
        if !approved.iter().any(|entry| {
            entry.user_id == user_id && entry.user_name.as_deref().map(str::trim) != Some(name)
        }) {
            return Ok(());
        }
        let mut next = approved.clone();
        for entry in next.iter_mut().filter(|e| e.user_id == user_id) {
            entry.user_name = Some(name.to_owned());
        }
        self.persist_approved(&next)?;
        *approved = next;
        Ok(())
    }

    pub fn issue_or_existing(
        &self,
        cfg: &ChannelConfig,
        user_id: &str,
        user_name: Option<String>,
        now_ms: i64,
    ) -> io::Result<PairingIssue> {
        let mut pending = self.pending.lock().unwrap_or_else(|err| err.into_inner());
        let before = pending.len();
        pending.retain(|entry| entry.view.expires_at_ms > now_ms);
        if pending.len() != before {
            self.persist_pending(&pending)?;
        }

        if let Some(existing) = pending
            .iter()
            .find(|entry| entry.view.channel_id == cfg.id && entry.view.user_id == user_id)
        {
            return Ok(PairingIssue::AlreadyPending {
                expires_at_ms: existing.view.expires_at_ms,
            });
        }

        let recent = pending.iter().any(|entry| {
            entry.view.channel_id == cfg.id
                && entry.view.user_id == user_id
                && now_ms - entry.view.created_at_ms < REQUEST_INTERVAL_MS
        });
        if recent {
            return Ok(PairingIssue::TooSoon {
                retry_after_secs: (REQUEST_INTERVAL_MS / 1000) as u64,
            });
        }

        let code = Self::generate_code();
        let salt = uuid::Uuid::new_v4().simple().to_string();
        let code_hash = Self::hash_code(&salt, &code);
        let expires_at_ms = now_ms + CODE_TTL_MS;

        // Keep at most MAX_PENDING_PER_CHANNEL pending codes per channel (drop oldest).
        let mut channel_indices: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.view.channel_id == cfg.id)
            .map(|(idx, _)| idx)
            .collect();
        while channel_indices.len() >= MAX_PENDING_PER_CHANNEL {
            if let Some(oldest_idx) = channel_indices.first().copied() {
                pending.remove(oldest_idx);
                channel_indices = pending
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| entry.view.channel_id == cfg.id)
                    .map(|(idx, _)| idx)
                    .collect();
            } else {
                break;
            }
        }

        pending.push(StoredPending {
            view: PendingPairingView {
                channel_id: cfg.id.clone(),
                platform: cfg.platform.clone(),
                user_id: user_id.to_owned(),
                user_name,
                created_at_ms: now_ms,
                expires_at_ms,
            },
            salt,
            code_hash,
        });
        self.persist_pending(&pending)?;
        Ok(PairingIssue::Issued {
            code,
            expires_at_ms,
        })
    }

    pub fn approve_with_code(
        &self,
        channel_id: &str,
        code: &str,
        now_ms: i64,
    ) -> io::Result<PairingApproveOutcome> {
        let normalized: String = code
            .trim()
            .to_ascii_uppercase()
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();

        let mut attempts = self.attempts.lock().unwrap_or_else(|err| err.into_inner());
        let entry_attempts = attempts.entry(channel_id.to_owned()).or_insert((0, 0));
        if entry_attempts.1 > now_ms {
            return Ok(PairingApproveOutcome::Locked {
                remaining_secs: ((entry_attempts.1 - now_ms) / 1000).max(1) as u64,
            });
        }

        let mut pending = self.pending.lock().unwrap_or_else(|err| err.into_inner());
        pending.retain(|item| item.view.expires_at_ms > now_ms);
        let matched = pending.iter().position(|item| {
            item.view.channel_id == channel_id
                && Self::constant_time_eq(
                    Self::hash_code(&item.salt, &normalized).as_bytes(),
                    item.code_hash.as_bytes(),
                )
        });

        let Some(index) = matched else {
            self.persist_pending(&pending)?;
            entry_attempts.0 += 1;
            if entry_attempts.0 >= MAX_FAILURES {
                entry_attempts.0 = 0;
                entry_attempts.1 = now_ms + LOCKOUT_MS;
                return Ok(PairingApproveOutcome::Locked {
                    remaining_secs: (LOCKOUT_MS / 1000) as u64,
                });
            }
            return Ok(PairingApproveOutcome::InvalidOrExpired);
        };

        entry_attempts.0 = 0;
        entry_attempts.1 = 0;
        let approved_entry = pending.remove(index);
        self.persist_pending(&pending)?;
        drop(pending);
        self.add_approved(ApprovedUser {
            channel_id: approved_entry.view.channel_id,
            platform: approved_entry.view.platform,
            user_id: approved_entry.view.user_id.clone(),
            user_name: approved_entry.view.user_name,
            approved_at_ms: now_ms,
        })?;
        Ok(PairingApproveOutcome::Approved {
            user_id: approved_entry.view.user_id,
        })
    }

    pub fn approve_user(
        &self,
        channel_id: &str,
        user_id: &str,
        now_ms: i64,
    ) -> io::Result<Option<String>> {
        let mut pending = self.pending.lock().unwrap_or_else(|err| err.into_inner());
        let found = pending
            .iter()
            .find(|item| item.view.channel_id == channel_id && item.view.user_id == user_id)
            .map(|item| (item.view.platform.clone(), item.view.user_name.clone()));
        pending
            .retain(|item| !(item.view.channel_id == channel_id && item.view.user_id == user_id));
        self.persist_pending(&pending)?;
        drop(pending);

        let (platform, user_name) = match found {
            Some(found) => found,
            None => ("unknown".to_owned(), None),
        };
        self.add_approved(ApprovedUser {
            channel_id: channel_id.to_owned(),
            platform,
            user_id: user_id.to_owned(),
            user_name,
            approved_at_ms: now_ms,
        })?;
        Ok(Some(user_id.to_owned()))
    }

    fn add_approved(&self, entry: ApprovedUser) -> io::Result<()> {
        let mut approved = self.approved.lock().unwrap_or_else(|err| err.into_inner());
        approved
            .retain(|item| !(item.channel_id == entry.channel_id && item.user_id == entry.user_id));
        approved.push(entry);
        self.persist_approved(&approved)
    }

    pub fn revoke(&self, channel_id: &str, user_id: &str) -> io::Result<()> {
        let mut approved = self.approved.lock().unwrap_or_else(|err| err.into_inner());
        approved.retain(|item| !(item.channel_id == channel_id && item.user_id == user_id));
        self.persist_approved(&approved)
    }

    pub fn snapshot(
        &self,
        channel_filter: Option<&str>,
        now_ms: i64,
    ) -> io::Result<PairingSnapshot> {
        let mut pending = self.pending.lock().unwrap_or_else(|err| err.into_inner());
        let before = pending.len();
        pending.retain(|item| item.view.expires_at_ms > now_ms);
        if pending.len() != before {
            self.persist_pending(&pending)?;
        }
        let pending_views = pending
            .iter()
            .map(|item| &item.view)
            .filter(|view| channel_filter.is_none_or(|cid| view.channel_id == cid))
            .cloned()
            .collect();
        let approved = self
            .approved
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .filter(|entry| channel_filter.is_none_or(|cid| entry.channel_id == cid))
            .cloned()
            .collect();
        Ok(PairingSnapshot {
            pending: pending_views,
            approved,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_validation_and_secret_redaction() {
        assert_eq!(PAIRING_ALPHABET.len(), 32);
        let mut cfg = ChannelConfig::new("feishu", "feishu-main");
        cfg.app_id = Some("cli_123".into());
        cfg.app_secret = Some("very-secret-value-123456".into());
        cfg.validate(true).unwrap();
        let (redacted, previews) = cfg.redacted();
        assert!(redacted.app_secret.is_none());
        assert_eq!(previews.app_secret_preview.as_deref(), Some("very…3456"));
        assert!(
            !serde_json::to_string(&redacted)
                .unwrap()
                .contains("very-secret")
        );

        cfg.dm_policy = "open".into();
        assert!(cfg.validate(true).is_err());
        cfg.allow_all_users = true;
        assert!(cfg.validate(true).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn channel_store_enforces_0600_and_roundtrips() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(tmp.path().join("channels"));
        let mut cfg = ChannelConfig::new("wecom", "wecom-1");
        cfg.bot_id = Some("bot1".into());
        cfg.secret = Some("s3cr3t".into());
        store.save(&cfg).unwrap();
        let path = tmp.path().join("channels/instances/wecom-1.json");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            store.get("wecom-1").unwrap().unwrap().secret.as_deref(),
            Some("s3cr3t")
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.get("wecom-1").is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(store.get("../escape").is_err());
    }

    #[test]
    fn pairing_rate_limits_lockout_and_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PairingStore::load(tmp.path());
        let cfg = ChannelConfig::new("weixin", "wx-1");
        let now = 1_700_000_000_000i64;
        let first = store.issue_or_existing(&cfg, "userA", None, now).unwrap();
        let code = match first {
            PairingIssue::Issued { code, .. } => code,
            other => panic!("unexpected issue: {other:?}"),
        };
        assert_eq!(code.len(), 8);
        // Re-request for same user returns existing, not a second code.
        assert!(matches!(
            store
                .issue_or_existing(&cfg, "userA", None, now + 1000)
                .unwrap(),
            PairingIssue::AlreadyPending { .. }
        ));
        // Wrong code attempts eventually lock.
        for _ in 0..4 {
            assert_eq!(
                store.approve_with_code("wx-1", "ZZZZZZZZ", now).unwrap(),
                PairingApproveOutcome::InvalidOrExpired
            );
        }
        assert!(matches!(
            store.approve_with_code("wx-1", "ZZZZZZZZ", now).unwrap(),
            PairingApproveOutcome::Locked { .. }
        ));
        assert!(matches!(
            store.approve_with_code("wx-1", &code, now).unwrap(),
            PairingApproveOutcome::Locked { .. }
        ));
        // After lockout expires, the 1h code has also expired.
        let later = now + LOCKOUT_MS + 10;
        assert_eq!(
            store
                .approve_with_code("wx-1", &code.to_lowercase(), later)
                .unwrap(),
            PairingApproveOutcome::InvalidOrExpired
        );
        // Fresh code on another channel approves with case-insensitive match and persists.
        let cfg2 = ChannelConfig::new("weixin", "wx-2");
        let code2 = match store
            .issue_or_existing(&cfg2, "userA", None, later)
            .unwrap()
        {
            PairingIssue::Issued { code, .. } => code,
            other => panic!("unexpected issue: {other:?}"),
        };
        assert_eq!(
            store
                .approve_with_code("wx-2", &code2.to_lowercase(), later + 1000)
                .unwrap(),
            PairingApproveOutcome::Approved {
                user_id: "userA".into()
            }
        );
        assert!(store.is_approved("wx-2", "userA"));
        // Reload from disk.
        let reloaded = PairingStore::load(tmp.path());
        assert!(reloaded.is_approved("wx-2", "userA"));
        reloaded.revoke("wx-2", "userA").unwrap();
        assert!(!PairingStore::load(tmp.path()).is_approved("wx-2", "userA"));
    }

    #[test]
    fn qq_validation_urls_and_secret_redaction() {
        let mut cfg = ChannelConfig::new("qq", "qq-main");
        assert_eq!(cfg.qq_api_base(), "https://api.bot.qq.com");
        assert!(!cfg.qq_is_sandbox());
        assert!(cfg.validate(true).is_err());

        cfg.app_id = Some("102012345".to_owned());
        cfg.app_secret = Some("qq-secret-abcdef123456".to_owned());
        assert!(cfg.validate(true).is_ok());
        assert_eq!(cfg.qq_api_base(), "https://api.bot.qq.com");

        cfg.domain = "sandbox".to_owned();
        assert!(cfg.qq_is_sandbox());
        assert_eq!(cfg.qq_api_base(), "https://sandbox.api.sgroup.qq.com");

        let (red, prev) = cfg.redacted();
        assert!(red.app_secret.is_none());
        assert!(prev.app_secret_preview.is_some());
        assert!(
            !serde_json::to_string(&red)
                .unwrap()
                .contains("abcdef123456")
        );

        let mut upd = cfg.clone();
        upd.app_secret = None;
        upd.preserve_omitted_secrets(&cfg);
        assert_eq!(upd.app_secret.as_deref(), Some("qq-secret-abcdef123456"));

        upd.base_url = Some("http://evil.example.com".to_owned());
        assert!(upd.validate(true).is_err());
        upd.base_url = Some("http://127.0.0.1:8080".to_owned());
        assert!(upd.validate(true).is_ok());
        assert_eq!(upd.qq_api_base(), "http://127.0.0.1:8080");
    }
}

// ---------------------------------------------------------------------------
// GroupStore: group-level authorization + per-group member scope
// ---------------------------------------------------------------------------

/// Group access scope once the group itself is approved:
/// - `authorized`: only users already authorized for DM (`allowedUsers` / pairing) may use the bot in this group.
/// - `all`: any member in this group may use the bot (tool approvals still restricted to DM-authorized users).
pub const GROUP_SCOPE_AUTHORIZED: &str = "authorized";
pub const GROUP_SCOPE_ALL: &str = "all";

pub const GROUP_MODE_MENTION: &str = "mention";
pub const GROUP_MODE_OBSERVE: &str = "observe";
pub const GROUP_MODE_PROACTIVE: &str = "proactive";
pub const GROUP_MODES: [&str; 3] = [GROUP_MODE_MENTION, GROUP_MODE_OBSERVE, GROUP_MODE_PROACTIVE];

fn default_group_mode() -> String {
    GROUP_MODE_MENTION.to_owned()
}
fn default_proactive_min_interval_secs() -> u64 {
    60
}
fn default_proactive_max_per_hour() -> u32 {
    3
}

pub fn valid_group_mode(mode: &str) -> bool {
    GROUP_MODES.contains(&mode)
}

/// Parse a `HH:MM-HH:MM` quiet-hours window into minutes since midnight.
pub fn parse_quiet_hours(raw: &str) -> Option<(u32, u32)> {
    let (start, end) = raw.trim().split_once('-')?;
    let parse_hm = |value: &str| -> Option<u32> {
        let (h, m) = value.trim().split_once(':')?;
        let h: u32 = h.parse().ok()?;
        let m: u32 = m.parse().ok()?;
        if h > 23 || m > 59 {
            return None;
        }
        Some(h * 60 + m)
    };
    Some((parse_hm(start)?, parse_hm(end)?))
}

pub fn valid_quiet_hours(raw: &str) -> bool {
    parse_quiet_hours(raw).is_some()
}

/// Whether `now_minutes` (minutes since local midnight) falls inside the window.
/// Windows crossing midnight (e.g. `23:00-08:00`) are supported.
pub fn quiet_hours_active(raw: &str, now_minutes: u32) -> bool {
    let Some((start, end)) = parse_quiet_hours(raw) else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        now_minutes >= start && now_minutes < end
    } else {
        now_minutes >= start || now_minutes < end
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GroupAuthView {
    pub channel_id: String,
    pub platform: String,
    /// Group identifier used by the platform adapter (for QQ this is `group_openid`).
    pub group_id: String,
    /// `pending` (awaiting admin approval in Web/TUI) or `approved` (granted).
    pub status: String,
    /// `authorized` (only DM-authorized members) or `all` (everyone in this group).
    pub member_scope: String,
    pub requester_id: String,
    pub requester_name: Option<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at_ms: Option<i64>,
    /// `mention` (default, @ only), `observe` (record timeline), or `proactive` (timeline + wake gate).
    #[serde(default = "default_group_mode")]
    pub group_mode: String,
    #[serde(default = "default_proactive_min_interval_secs")]
    pub proactive_min_interval_secs: u64,
    #[serde(default = "default_proactive_max_per_hour")]
    pub proactive_max_per_hour: u32,
    /// Optional quiet-hours window such as `23:00-08:00`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<String>,
    #[serde(default)]
    pub wake_keywords: Vec<String>,
    #[serde(default)]
    pub wake_aliases: Vec<String>,
    #[serde(default)]
    pub allow_at_all: bool,
    /// Optional random sampling probability for proactive wakes (0.0 disables).
    #[serde(default)]
    pub wake_sample_probability: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_classifier_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_classifier_model: Option<String>,
    /// Periodic patrol interval in seconds; 0 disables patrol.
    #[serde(default)]
    pub patrol_interval_secs: u64,
}

impl Default for GroupAuthView {
    fn default() -> Self {
        Self {
            channel_id: String::new(),
            platform: String::new(),
            group_id: String::new(),
            status: String::new(),
            member_scope: String::new(),
            requester_id: String::new(),
            requester_name: None,
            created_at_ms: 0,
            approved_at_ms: None,
            group_mode: default_group_mode(),
            proactive_min_interval_secs: default_proactive_min_interval_secs(),
            proactive_max_per_hour: default_proactive_max_per_hour(),
            quiet_hours: None,
            wake_keywords: Vec::new(),
            wake_aliases: Vec::new(),
            allow_at_all: false,
            wake_sample_probability: 0.0,
            wake_classifier_provider: None,
            wake_classifier_model: None,
            patrol_interval_secs: 0,
        }
    }
}

impl GroupAuthView {
    pub fn mode_label(&self) -> &'static str {
        if self.status != "approved" {
            "待批准"
        } else if self.member_scope == GROUP_SCOPE_ALL {
            "所有人可用"
        } else {
            "仅私聊已授权成员可用"
        }
    }

    pub fn group_mode_label(&self) -> &'static str {
        match self.group_mode.as_str() {
            GROUP_MODE_OBSERVE => "观察模式",
            GROUP_MODE_PROACTIVE => "主动模式",
            _ => "仅 @ 模式",
        }
    }

    pub fn records_timeline(&self) -> bool {
        self.status == "approved"
    }

    pub fn proactive_enabled(&self) -> bool {
        self.status == "approved" && self.group_mode == GROUP_MODE_PROACTIVE
    }
}

/// Partial update for per-group wake/proactive settings; `None` leaves the field unchanged.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GroupSettingsPatch {
    pub group_mode: Option<String>,
    pub proactive_min_interval_secs: Option<u64>,
    pub proactive_max_per_hour: Option<u32>,
    pub quiet_hours: Option<String>,
    pub wake_keywords: Option<Vec<String>>,
    pub wake_aliases: Option<Vec<String>>,
    pub allow_at_all: Option<bool>,
    pub wake_sample_probability: Option<f64>,
    pub wake_classifier_provider: Option<String>,
    pub wake_classifier_model: Option<String>,
    pub patrol_interval_secs: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GroupSnapshot {
    pub pending: Vec<GroupAuthView>,
    pub approved: Vec<GroupAuthView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GroupFile {
    entries: Vec<GroupAuthView>,
}

/// Outcome of a group mention check for an unauthorized (pending) group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupTouchOutcome {
    /// Newly recorded as a pending group authorization request from a DM-authorized user.
    RegisteredPending,
    /// Group is already in the pending list (no duplicate entry, repeat notice may be rate-limited).
    AlreadyPending { first_registration: bool },
}

pub struct GroupStore {
    dir: PathBuf,
    path: PathBuf,
    entries: Mutex<Vec<GroupAuthView>>,
}

impl GroupStore {
    pub fn load(root: &Path) -> Self {
        let dir = root.join("groups");
        let path = dir.join("groups.json");
        let entries = read_private_bytes(&path)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<GroupFile>(&bytes).ok())
            .map(|f| f.entries)
            .unwrap_or_default();
        Self {
            dir,
            path,
            entries: Mutex::new(entries),
        }
    }

    fn persist_locked(&self, entries: &[GroupAuthView]) -> io::Result<()> {
        write_private_json(
            &self.dir,
            &self.path,
            &GroupFile {
                entries: entries.to_vec(),
            },
        )
    }

    pub fn is_group_approved(&self, channel_id: &str, group_id: &str) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|g| g.channel_id == channel_id && g.group_id == group_id && g.status == "approved")
    }

    /// Returns `Some(member_scope)` if the group is approved.
    pub fn approved_scope(&self, channel_id: &str, group_id: &str) -> Option<String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|g| {
                g.channel_id == channel_id && g.group_id == group_id && g.status == "approved"
            })
            .map(|g| g.member_scope.clone())
    }

    pub fn get(&self, channel_id: &str, group_id: &str) -> Option<GroupAuthView> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|g| g.channel_id == channel_id && g.group_id == group_id)
            .cloned()
    }

    /// Return all approved group IDs for a channel (used by platform adapters to
    /// refresh per-group permission state).
    pub fn approved_group_ids(&self, channel_id: &str) -> Vec<String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|g| g.channel_id == channel_id && g.status == "approved")
            .map(|g| g.group_id.clone())
            .collect()
    }

    /// Record a group authorization request from a DM-authorized user.
    /// Does not touch `member_scope` if the entry already exists.
    pub fn register_pending(
        &self,
        channel_id: &str,
        platform: &str,
        group_id: &str,
        requester_id: &str,
        requester_name: Option<String>,
        now_ms: i64,
    ) -> io::Result<GroupTouchOutcome> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = entries
            .iter()
            .find(|g| g.channel_id == channel_id && g.group_id == group_id)
        {
            return Ok(GroupTouchOutcome::AlreadyPending {
                first_registration: existing.status != "approved"
                    && existing.requester_id != requester_id,
            });
        }
        entries.push(GroupAuthView {
            channel_id: channel_id.to_owned(),
            platform: platform.to_owned(),
            group_id: group_id.to_owned(),
            status: "pending".to_owned(),
            member_scope: GROUP_SCOPE_AUTHORIZED.to_owned(),
            requester_id: requester_id.to_owned(),
            requester_name,
            created_at_ms: now_ms,
            approved_at_ms: None,
            ..GroupAuthView::default()
        });
        self.persist_locked(&entries)?;
        Ok(GroupTouchOutcome::RegisteredPending)
    }

    /// Approve (or upsert as approved) a group with a specific member scope.
    pub fn approve_group(
        &self,
        channel_id: &str,
        platform: &str,
        group_id: &str,
        member_scope: Option<&str>,
        requester: Option<(String, Option<String>)>,
        now_ms: i64,
    ) -> io::Result<GroupAuthView> {
        let scope = match member_scope {
            Some(GROUP_SCOPE_ALL) => GROUP_SCOPE_ALL,
            Some(GROUP_SCOPE_AUTHORIZED) => GROUP_SCOPE_AUTHORIZED,
            _ => GROUP_SCOPE_AUTHORIZED,
        };
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let existing_idx = entries
            .iter()
            .position(|g| g.channel_id == channel_id && g.group_id == group_id);
        if let Some(idx) = existing_idx {
            let e = &mut entries[idx];
            e.status = "approved".to_owned();
            // Only overwrite scope when explicitly supplied.
            if let Some(s) = member_scope {
                e.member_scope = if s == GROUP_SCOPE_ALL {
                    GROUP_SCOPE_ALL
                } else {
                    GROUP_SCOPE_AUTHORIZED
                }
                .to_owned();
            } else if !matches!(
                e.member_scope.as_str(),
                GROUP_SCOPE_ALL | GROUP_SCOPE_AUTHORIZED
            ) {
                e.member_scope = GROUP_SCOPE_AUTHORIZED.to_owned();
            }
            if e.approved_at_ms.is_none() {
                e.approved_at_ms = Some(now_ms);
            }
        } else {
            let (req_id, req_name) = requester.unwrap_or_default();
            entries.push(GroupAuthView {
                channel_id: channel_id.to_owned(),
                platform: platform.to_owned(),
                group_id: group_id.to_owned(),
                status: "approved".to_owned(),
                member_scope: scope.to_owned(),
                requester_id: req_id,
                requester_name: req_name,
                created_at_ms: now_ms,
                approved_at_ms: Some(now_ms),
                ..GroupAuthView::default()
            });
        }
        let view = entries
            .iter()
            .find(|g| g.channel_id == channel_id && g.group_id == group_id)
            .cloned()
            .expect("just upserted group entry");
        self.persist_locked(&entries)?;
        Ok(view)
    }

    pub fn set_member_scope(
        &self,
        channel_id: &str,
        group_id: &str,
        member_scope: &str,
    ) -> io::Result<Option<GroupAuthView>> {
        let scope = if member_scope == GROUP_SCOPE_ALL {
            GROUP_SCOPE_ALL
        } else {
            GROUP_SCOPE_AUTHORIZED
        };
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = entries.iter_mut().find(|g| {
            g.channel_id == channel_id && g.group_id == group_id && g.status == "approved"
        }) {
            e.member_scope = scope.to_owned();
            let view = e.clone();
            self.persist_locked(&entries)?;
            return Ok(Some(view));
        }
        Ok(None)
    }

    pub fn set_group_mode(
        &self,
        channel_id: &str,
        group_id: &str,
        group_mode: &str,
    ) -> io::Result<Option<GroupAuthView>> {
        if !valid_group_mode(group_mode) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid group mode: {group_mode}"),
            ));
        }
        self.update_group_settings(
            channel_id,
            group_id,
            GroupSettingsPatch {
                group_mode: Some(group_mode.to_owned()),
                ..GroupSettingsPatch::default()
            },
        )
    }

    pub fn update_group_settings(
        &self,
        channel_id: &str,
        group_id: &str,
        patch: GroupSettingsPatch,
    ) -> io::Result<Option<GroupAuthView>> {
        if let Some(mode) = patch.group_mode.as_deref()
            && !valid_group_mode(mode)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid group mode: {mode}"),
            ));
        }
        if let Some(secs) = patch.proactive_min_interval_secs
            && secs < 5
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "proactiveMinIntervalSecs must be >= 5",
            ));
        }
        if let Some(max) = patch.proactive_max_per_hour
            && max == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "proactiveMaxPerHour must be >= 1",
            ));
        }
        if let Some(hours) = patch.quiet_hours.as_deref()
            && !hours.trim().is_empty()
            && !valid_quiet_hours(hours)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "quietHours must use HH:MM-HH:MM (e.g. 23:00-08:00)",
            ));
        }
        if let Some(probability) = patch.wake_sample_probability
            && !(0.0..=1.0).contains(&probability)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "wakeSampleProbability must be between 0.0 and 1.0",
            ));
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let Some(e) = entries.iter_mut().find(|g| {
            g.channel_id == channel_id && g.group_id == group_id && g.status == "approved"
        }) else {
            return Ok(None);
        };
        if let Some(mode) = patch.group_mode {
            e.group_mode = mode;
        }
        if let Some(secs) = patch.proactive_min_interval_secs {
            e.proactive_min_interval_secs = secs;
        }
        if let Some(max) = patch.proactive_max_per_hour {
            e.proactive_max_per_hour = max;
        }
        if let Some(hours) = patch.quiet_hours {
            let trimmed = hours.trim();
            e.quiet_hours = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            };
        }
        if let Some(keywords) = patch.wake_keywords {
            e.wake_keywords = keywords
                .into_iter()
                .map(|k| k.trim().to_owned())
                .filter(|k| !k.is_empty())
                .collect();
        }
        if let Some(aliases) = patch.wake_aliases {
            e.wake_aliases = aliases
                .into_iter()
                .map(|a| a.trim().to_owned())
                .filter(|a| !a.is_empty())
                .collect();
        }
        if let Some(allow) = patch.allow_at_all {
            e.allow_at_all = allow;
        }
        if let Some(probability) = patch.wake_sample_probability {
            e.wake_sample_probability = probability;
        }
        if let Some(provider) = patch.wake_classifier_provider {
            let trimmed = provider.trim();
            e.wake_classifier_provider = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            };
        }
        if let Some(model) = patch.wake_classifier_model {
            let trimmed = model.trim();
            e.wake_classifier_model = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            };
        }
        if let Some(secs) = patch.patrol_interval_secs {
            e.patrol_interval_secs = secs;
        }
        let view = e.clone();
        self.persist_locked(&entries)?;
        Ok(Some(view))
    }

    /// Revoke group authorization (removes from both pending and approved).
    pub fn revoke_group(&self, channel_id: &str, group_id: &str) -> io::Result<bool> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let before = entries.len();
        entries.retain(|g| !(g.channel_id == channel_id && g.group_id == group_id));
        let removed = entries.len() != before;
        if removed {
            self.persist_locked(&entries)?;
        }
        Ok(removed)
    }

    pub fn snapshot(&self, channel_filter: Option<&str>) -> GroupSnapshot {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = Vec::new();
        let mut approved = Vec::new();
        for g in entries
            .iter()
            .filter(|g| channel_filter.is_none_or(|cid| g.channel_id == cid))
        {
            if g.status == "approved" {
                approved.push(g.clone());
            } else {
                pending.push(g.clone());
            }
        }
        GroupSnapshot { pending, approved }
    }
}

#[cfg(test)]
mod group_store_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn group_store_lifecycle_and_0600_persistence() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store = GroupStore::load(tmp.path());
        assert_eq!(
            store
                .register_pending("c1", "qq", "G1", "u1", Some("小明".into()), 1000)
                .unwrap(),
            GroupTouchOutcome::RegisteredPending
        );
        assert!(!store.is_group_approved("c1", "G1"));
        assert!(store.approved_scope("c1", "G1").is_none());
        assert_eq!(store.snapshot(Some("c1")).pending.len(), 1);

        // Default member scope must be "authorized" (not open to everyone).
        let v = store
            .approve_group("c1", "qq", "G1", None, None, 2000)
            .unwrap();
        assert_eq!(v.status, "approved");
        assert_eq!(v.member_scope, GROUP_SCOPE_AUTHORIZED);
        assert_eq!(
            store.approved_scope("c1", "G1").as_deref(),
            Some("authorized")
        );
        assert_eq!(store.snapshot(Some("c1")).pending.len(), 0);
        assert_eq!(store.snapshot(Some("c1")).approved.len(), 1);

        // Switch scope to all, then back, then revoke; reload from disk each time to verify persistence.
        assert_eq!(
            store
                .set_member_scope("c1", "G1", "all")
                .unwrap()
                .unwrap()
                .member_scope,
            "all"
        );
        assert_eq!(
            GroupStore::load(tmp.path())
                .approved_scope("c1", "G1")
                .as_deref(),
            Some("all")
        );
        // Re-approving without explicit scope preserves "all".
        store
            .approve_group("c1", "qq", "G1", None, None, 3000)
            .unwrap();
        assert_eq!(store.approved_scope("c1", "G1").as_deref(), Some("all"));

        let file = tmp.path().join("groups/groups.json");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(store.revoke_group("c1", "G1").unwrap());
        assert!(!store.is_group_approved("c1", "G1"));
        assert!(
            GroupStore::load(tmp.path())
                .snapshot(Some("c1"))
                .approved
                .is_empty()
        );
    }

    #[test]
    fn group_settings_roundtrip_and_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let store = GroupStore::load(tmp.path());
        store
            .approve_group("c1", "qq", "G1", None, None, 1000)
            .unwrap();
        let default = store.get("c1", "G1").unwrap();
        assert_eq!(default.group_mode, GROUP_MODE_MENTION);
        assert_eq!(default.proactive_min_interval_secs, 60);
        assert_eq!(default.proactive_max_per_hour, 3);
        assert!(!default.allow_at_all);
        assert!(default.records_timeline());
        assert!(!default.proactive_enabled());

        let updated = store
            .update_group_settings(
                "c1",
                "G1",
                GroupSettingsPatch {
                    group_mode: Some(GROUP_MODE_PROACTIVE.to_owned()),
                    proactive_min_interval_secs: Some(30),
                    proactive_max_per_hour: Some(5),
                    quiet_hours: Some("23:00-08:00".to_owned()),
                    wake_keywords: Some(vec![
                        " 帮我 ".to_owned(),
                        "".to_owned(),
                        "总结".to_owned(),
                    ]),
                    wake_aliases: Some(vec!["小布".to_owned()]),
                    allow_at_all: Some(true),
                    wake_sample_probability: Some(0.25),
                    wake_classifier_provider: Some(" openai ".to_owned()),
                    wake_classifier_model: Some(" gpt-4o-mini ".to_owned()),
                    patrol_interval_secs: Some(120),
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated.group_mode, GROUP_MODE_PROACTIVE);
        assert!(updated.proactive_enabled());
        assert!(updated.records_timeline());
        assert_eq!(updated.proactive_min_interval_secs, 30);
        assert_eq!(updated.proactive_max_per_hour, 5);
        assert_eq!(updated.quiet_hours.as_deref(), Some("23:00-08:00"));
        assert_eq!(updated.wake_keywords, vec!["帮我", "总结"]);
        assert_eq!(updated.wake_aliases, vec!["小布"]);
        assert!(updated.allow_at_all);
        assert_eq!(updated.wake_sample_probability, 0.25);
        assert_eq!(updated.wake_classifier_provider.as_deref(), Some("openai"));
        assert_eq!(
            updated.wake_classifier_model.as_deref(),
            Some("gpt-4o-mini")
        );
        assert_eq!(updated.patrol_interval_secs, 120);

        // Reload from disk preserves the new fields (serde defaults keep old files compatible).
        let reloaded = GroupStore::load(tmp.path()).get("c1", "G1").unwrap();
        assert_eq!(reloaded, updated);

        // Empty strings clear optional values.
        let cleared = store
            .update_group_settings(
                "c1",
                "G1",
                GroupSettingsPatch {
                    quiet_hours: Some(String::new()),
                    wake_classifier_provider: Some(String::new()),
                    wake_classifier_model: Some(String::new()),
                    ..GroupSettingsPatch::default()
                },
            )
            .unwrap()
            .unwrap();
        assert!(cleared.quiet_hours.is_none());
        assert!(cleared.wake_classifier_provider.is_none());
        assert!(cleared.wake_classifier_model.is_none());

        // Invalid values are rejected.
        assert!(
            store
                .update_group_settings(
                    "c1",
                    "G1",
                    GroupSettingsPatch {
                        group_mode: Some("invalid".to_owned()),
                        ..GroupSettingsPatch::default()
                    },
                )
                .is_err()
        );
        assert!(
            store
                .update_group_settings(
                    "c1",
                    "G1",
                    GroupSettingsPatch {
                        proactive_min_interval_secs: Some(1),
                        ..GroupSettingsPatch::default()
                    },
                )
                .is_err()
        );
        assert!(
            store
                .update_group_settings(
                    "c1",
                    "G1",
                    GroupSettingsPatch {
                        quiet_hours: Some("25:00-08:00".to_owned()),
                        ..GroupSettingsPatch::default()
                    },
                )
                .is_err()
        );
        assert!(
            store
                .update_group_settings(
                    "c1",
                    "missing",
                    GroupSettingsPatch {
                        group_mode: Some(GROUP_MODE_OBSERVE.to_owned()),
                        ..GroupSettingsPatch::default()
                    },
                )
                .unwrap()
                .is_none()
        );

        // Quiet-hours parsing and cross-midnight windows.
        assert_eq!(parse_quiet_hours("23:00-08:00"), Some((1380, 480)));
        assert!(quiet_hours_active("23:00-08:00", 23 * 60 + 30));
        assert!(quiet_hours_active("23:00-08:00", 7 * 60 + 59));
        assert!(!quiet_hours_active("23:00-08:00", 8 * 60));
        assert!(quiet_hours_active("09:00-17:00", 12 * 60));
        assert!(!quiet_hours_active("09:00-17:00", 18 * 60));
        assert!(!quiet_hours_active("bad", 0));
    }

    #[test]
    fn legacy_group_json_defaults_new_fields() {
        let parsed: GroupAuthView = serde_json::from_str(
            r#"{"channelId":"c1","platform":"qq","groupId":"G1","status":"approved","memberScope":"authorized","requesterId":"u1","createdAtMs":1}"#,
        )
        .unwrap();
        assert_eq!(parsed.group_mode, GROUP_MODE_MENTION);
        assert_eq!(parsed.proactive_min_interval_secs, 60);
        assert_eq!(parsed.proactive_max_per_hour, 3);
        assert!(parsed.quiet_hours.is_none());
        assert!(parsed.wake_keywords.is_empty());
        assert!(!parsed.allow_at_all);
        assert_eq!(parsed.patrol_interval_secs, 0);

        let cfg = ChannelConfig::default();
        assert_eq!(cfg.timeline_retention_days, 7);
        assert_eq!(cfg.timeline_max_messages_per_group, 2000);
        assert!(cfg.ark_template_id.is_none());
    }

    #[test]
    fn channel_status_info_serializes_platform_permissions() {
        let mut status = ChannelStatusInfo {
            config: ChannelConfig::new("qq", "qq-perm"),
            previews: ChannelSecretPreviews::default(),
            state: "online".to_owned(),
            last_error: None,
            connected_at: None,
            platform_permissions: vec![
                ChannelPermissionInfo::new(
                    "qq.group_base",
                    "群聊/C2C 基础事件",
                    ChannelPermissionStatus::Available,
                )
                .with_code("1<<25"),
                ChannelPermissionInfo::new(
                    "qq.interaction_events",
                    "互动事件",
                    ChannelPermissionStatus::Unavailable,
                )
                .with_detail("4014"),
            ],
            group_permissions: BTreeMap::from([(
                "G1".to_owned(),
                vec![ChannelPermissionInfo::new(
                    "qq.group.proactive",
                    "群内主动消息",
                    ChannelPermissionStatus::Disabled,
                )],
            )]),
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["platformPermissions"][0]["status"], "available");
        assert_eq!(json["platformPermissions"][1]["status"], "unavailable");
        assert_eq!(json["groupPermissions"]["G1"][0]["status"], "disabled");
        let roundtrip: ChannelStatusInfo = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip.platform_permissions.len(), 2);

        status.platform_permissions.clear();
        status.group_permissions.clear();
        let empty_json = serde_json::to_value(&status).unwrap();
        assert!(empty_json.get("platformPermissions").is_some());
        let legacy: ChannelStatusInfo = serde_json::from_str(
            r#"{"config":{"id":"qq-perm","platform":"qq"},"state":"stopped"}"#,
        )
        .unwrap();
        assert!(legacy.platform_permissions.is_empty());
    }

    #[test]
    fn snowluma_mode_validation_and_helpers() {
        use super::{
            SNOWLUMA_MODE_HTTP_SSE, SNOWLUMA_MODE_HTTP_WEBHOOK, SNOWLUMA_MODE_WEBSOCKET,
            SNOWLUMA_MODE_WEBSOCKET_REVERSE,
        };
        assert_eq!(normalize_snowluma_mode("ws").unwrap(), "websocket");
        assert_eq!(
            normalize_snowluma_mode("reverse-ws").unwrap(),
            "websocket-reverse"
        );
        assert_eq!(normalize_snowluma_mode("SSE").unwrap(), "http-sse");
        assert_eq!(normalize_snowluma_mode("webhook").unwrap(), "http-webhook");
        assert!(normalize_snowluma_mode("grpc").is_err());

        let mut cfg = ChannelConfig::new(PLATFORM_SNOWLUMA, "sl-main");
        assert!(SUPPORTED_PLATFORMS.contains(&PLATFORM_SNOWLUMA));
        assert!(cfg.validate(true).is_err());
        cfg.token = Some("super-secret-token-123456".to_owned());
        assert!(cfg.validate(true).is_ok());
        assert_eq!(cfg.snowluma_mode(), SNOWLUMA_MODE_WEBSOCKET);
        assert_eq!(cfg.snowluma_ws_url(), "ws://127.0.0.1:3001/");
        assert_eq!(cfg.snowluma_http_base(), "http://127.0.0.1:3000");

        cfg.connection_mode = SNOWLUMA_MODE_HTTP_SSE.to_owned();
        cfg.base_url = Some("ftp://bad".to_owned());
        assert!(cfg.validate(true).is_err());
        cfg.base_url = Some("http://127.0.0.1:3000".to_owned());
        assert!(cfg.validate(true).is_ok());

        cfg.connection_mode = SNOWLUMA_MODE_HTTP_WEBHOOK.to_owned();
        cfg.webhook_listen = Some("not-an-addr".to_owned());
        assert!(cfg.validate(true).is_err());
        cfg.webhook_listen = Some("127.0.0.1:8765".to_owned());
        assert!(cfg.validate(true).is_ok());

        cfg.connection_mode = SNOWLUMA_MODE_WEBSOCKET_REVERSE.to_owned();
        assert!(cfg.validate(true).is_ok());
        cfg.connection_mode = SNOWLUMA_MODE_WEBSOCKET.to_owned();
        cfg.websocket_url = Some("https://wrong-scheme".to_owned());
        assert!(cfg.validate(true).is_err());
        let (redacted, previews) = cfg.redacted();
        assert!(redacted.token.is_none());
        assert_eq!(previews.token_preview.as_deref(), Some("supe…3456"));
    }
}
