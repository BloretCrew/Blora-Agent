// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared IM channel configuration, 0600 JSON storage, session mapping, and pairing store.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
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
pub const SUPPORTED_PLATFORMS: [&str; 5] = [
    PLATFORM_WEIXIN,
    PLATFORM_FEISHU,
    PLATFORM_WECOM,
    PLATFORM_BLUEBUBBLES,
    PLATFORM_QQ,
];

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
}
