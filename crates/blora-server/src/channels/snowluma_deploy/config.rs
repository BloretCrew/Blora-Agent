// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Generate SnowLuma OneBot configuration and matching Blora channel config.

use base64::Engine as _;
use blora_types::channels::{
    ChannelConfig, PLATFORM_SNOWLUMA, SNOWLUMA_MODE_HTTP_SSE, SNOWLUMA_MODE_HTTP_WEBHOOK,
    SNOWLUMA_MODE_WEBSOCKET, SNOWLUMA_MODE_WEBSOCKET_REVERSE, normalize_snowluma_mode,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn random_token(bytes: usize) -> String {
    let mut raw = Vec::with_capacity(bytes);
    for _ in 0..(bytes / 16 + 1) {
        raw.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    raw.truncate(bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

pub(crate) fn generate_webui_password() -> String {
    let raw = random_token(12);
    format!("Ba{}#{}", &raw[..8], &raw[8..])
}

fn write_private_json(dir: &Path, path: &Path, value: &Value) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let _ = blora_types::restrict_private_path(dir, true);
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    let temp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("config"),
        std::process::id()
    ));
    fs::write(&temp, &bytes)?;
    let _ = blora_types::restrict_private_path(&temp, false);
    fs::rename(&temp, path)?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OneBotConfigPlan {
    pub mode: String,
    pub token: String,
    pub ws_url: String,
    pub http_base: String,
    pub callback_http_url: String,
    pub callback_ws_url: String,
    pub callback_base: String,
    pub policy: String,
}

impl OneBotConfigPlan {
    pub(crate) fn new(
        channel_id: &str,
        mode: &str,
        access_token: &str,
        callback_base: &str,
        http_port: u16,
        ws_port: u16,
        policy: &str,
    ) -> Result<Self, String> {
        let mode = normalize_snowluma_mode(mode)?.to_owned();
        let token = access_token.trim();
        let token = if token.is_empty() {
            random_token(32)
        } else {
            token.to_owned()
        };
        if token.len() < 16 {
            return Err("SnowLuma accessToken 长度至少 16 个字符".to_owned());
        }
        let ws_url = format!("ws://127.0.0.1:{ws_port}/");
        let http_base = format!("http://127.0.0.1:{http_port}");
        let cb_http = format!(
            "{}/webhooks/snowluma/{}/{}",
            callback_base.trim_end_matches('/'),
            channel_id,
            crate::channels::platforms::snowluma::callback_token(&token)
        );
        let cb_ws = if let Some(rest) = cb_http.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = cb_http.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            cb_http.clone()
        };
        let policy = match policy.trim().to_ascii_lowercase().as_str() {
            "merge" => "merge",
            "skip" => "skip",
            _ => "overwrite",
        }
        .to_owned();
        Ok(Self {
            mode,
            token,
            ws_url,
            http_base,
            callback_http_url: cb_http,
            callback_ws_url: cb_ws,
            callback_base: callback_base.trim_end_matches('/').to_owned(),
            policy,
        })
    }

    pub(crate) fn desired_networks(&self) -> Value {
        match self.mode.as_str() {
            SNOWLUMA_MODE_WEBSOCKET => json!({
                "httpServers": [],
                "httpClients": [],
                "wsServers": [{
                    "name": "blora-ws",
                    "host": "127.0.0.1",
                    "port": url_port(&self.ws_url).unwrap_or(3001),
                    "path": "/",
                    "role": "Universal",
                    "accessToken": self.token,
                    "messageFormat": "array",
                    "reportSelfMessage": false,
                }],
                "wsClients": [],
            }),
            SNOWLUMA_MODE_WEBSOCKET_REVERSE => json!({
                "httpServers": [],
                "httpClients": [],
                "wsServers": [],
                "wsClients": [{
                    "name": "blora-ws-reverse",
                    "url": self.callback_ws_url,
                    "role": "Universal",
                    "reconnectIntervalMs": 5000,
                    "accessToken": self.token,
                    "messageFormat": "array",
                    "reportSelfMessage": false,
                }],
            }),
            SNOWLUMA_MODE_HTTP_SSE => json!({
                "httpServers": [{
                    "name": "blora-http-sse",
                    "host": "127.0.0.1",
                    "port": url_port(&self.http_base).unwrap_or(3000),
                    "path": "/",
                    "enableWebSocket": false,
                    "enableSse": true,
                    "accessToken": self.token,
                    "messageFormat": "array",
                    "reportSelfMessage": false,
                }],
                "httpClients": [],
                "wsServers": [],
                "wsClients": [],
            }),
            SNOWLUMA_MODE_HTTP_WEBHOOK => json!({
                "httpServers": [{
                    "name": "blora-http-api",
                    "host": "127.0.0.1",
                    "port": url_port(&self.http_base).unwrap_or(3000),
                    "path": "/",
                    "enableWebSocket": false,
                    "enableSse": false,
                    "accessToken": self.token,
                    "messageFormat": "array",
                    "reportSelfMessage": false,
                }],
                "httpClients": [{
                    "name": "blora-http-report",
                    "url": self.callback_http_url,
                    "timeoutMs": 5000,
                    "accessToken": self.token,
                    "messageFormat": "array",
                    "reportSelfMessage": false,
                }],
                "wsServers": [],
                "wsClients": [],
            }),
            _ => json!({
                "httpServers": [],
                "httpClients": [],
                "wsServers": [],
                "wsClients": [],
            }),
        }
    }

    pub(crate) fn default_document(&self) -> Value {
        json!({
            "networks": self.desired_networks(),
            "statusCommand": {
                "enabled": true,
                "swallow": false,
                "cooldownSeconds": 5,
                "trigger": "#sl"
            },
            "historySync": { "enabled": false },
            "notifications": { "channelIds": [] }
        })
    }

    pub(crate) fn write(&self, data_dir: &Path) -> std::io::Result<ConfigWriteOutcome> {
        let config_dir = data_dir.join("config");
        fs::create_dir_all(&config_dir)?;
        let path = config_dir.join("onebot.json");
        let existing = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());

        let mut outcome = ConfigWriteOutcome {
            wrote: true,
            backed_up: None,
            merged_existing: false,
            per_uin_files: Vec::new(),
        };

        if let Ok(entries) = fs::read_dir(&config_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("onebot_") && name.ends_with(".json") && name != "onebot.json" {
                    outcome.per_uin_files.push(name);
                }
            }
        }
        outcome.per_uin_files.sort();

        if self.policy == "skip" {
            outcome.wrote = false;
            return Ok(outcome);
        }

        let mut doc = self.default_document();
        if let Some(existing) = &existing {
            if self.policy == "overwrite" {
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let backup = config_dir.join(format!("onebot.json.bak.{stamp}"));
                fs::copy(&path, &backup)?;
                outcome.backed_up = Some(backup.to_string_lossy().to_string());
            } else {
                outcome.merged_existing = true;
                let mut merged = existing.clone();
                if let Some(obj) = merged.as_object_mut() {
                    let desired = self.desired_networks();
                    if let Some(networks) = obj.get_mut("networks").and_then(Value::as_object_mut)
                        && let Some(desired_networks) = desired.as_object()
                    {
                        for (kind, list) in desired_networks {
                            if let Some(arr) = list.as_array()
                                && !arr.is_empty()
                            {
                                let entry_list = networks
                                    .entry(kind.clone())
                                    .or_insert_with(|| Value::Array(Vec::new()));
                                if let Some(existing_arr) = entry_list.as_array_mut() {
                                    for item in arr {
                                        let name =
                                            item.get("name").and_then(Value::as_str).unwrap_or("");
                                        existing_arr.retain(|prev| {
                                            prev.get("name").and_then(Value::as_str) != Some(name)
                                        });
                                        existing_arr.push(item.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                doc = merged;
            }
        }

        write_private_json(&config_dir, &path, &doc)?;
        Ok(outcome)
    }

    pub(crate) fn blora_channel_config(&self, channel_id: &str) -> ChannelConfig {
        let mut cfg = ChannelConfig::new(PLATFORM_SNOWLUMA, channel_id);
        cfg.token = Some(self.token.clone());
        cfg.connection_mode = self.mode.clone();
        match self.mode.as_str() {
            SNOWLUMA_MODE_WEBSOCKET | SNOWLUMA_MODE_WEBSOCKET_REVERSE => {
                cfg.websocket_url = Some(self.ws_url.clone());
            }
            _ => {}
        }
        if self.mode != SNOWLUMA_MODE_WEBSOCKET {
            cfg.base_url = Some(self.http_base.clone());
        }
        if self.mode == SNOWLUMA_MODE_WEBSOCKET_REVERSE || self.mode == SNOWLUMA_MODE_HTTP_WEBHOOK {
            cfg.webhook_base_url = Some(self.callback_base.clone());
        }
        cfg
    }
}

fn url_port(url: &str) -> Option<u16> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host_port = rest.split('/').next().unwrap_or("");
    host_port.rsplit_once(':')?.1.parse::<u16>().ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigWriteOutcome {
    pub wrote: bool,
    pub backed_up: Option<String>,
    pub merged_existing: bool,
    pub per_uin_files: Vec<String>,
}

pub(crate) fn port_in_use(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_millis(200),
    )
    .is_ok()
}

pub(crate) fn pick_free_port(preferred: u16) -> u16 {
    for candidate in preferred..preferred.saturating_add(100).max(preferred + 1) {
        if !port_in_use(candidate)
            && std::net::TcpListener::bind(("127.0.0.1", candidate))
                .ok()
                .is_some()
        {
            return candidate;
        }
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind free port");
    listener.local_addr().map(|a| a.port()).unwrap_or(preferred)
}

pub(crate) fn has_node_runtime() -> Option<String> {
    let output = std::process::Command::new("node")
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub(crate) fn release_has_bundled_node(release_dir: &Path) -> Option<PathBuf> {
    let candidate = if cfg!(windows) {
        release_dir.join("node.exe")
    } else {
        release_dir.join("node")
    };
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_all_four_mode_configs_and_channel_configs() {
        for mode in [
            SNOWLUMA_MODE_WEBSOCKET,
            SNOWLUMA_MODE_WEBSOCKET_REVERSE,
            SNOWLUMA_MODE_HTTP_SSE,
            SNOWLUMA_MODE_HTTP_WEBHOOK,
        ] {
            let plan = OneBotConfigPlan::new(
                "sl-1",
                mode,
                "tok1234567890abcdef",
                "http://127.0.0.1:8788",
                3000,
                3001,
                "overwrite",
            )
            .unwrap();
            assert!(plan.token.len() >= 16);
            let tmp = tempfile::tempdir().unwrap();
            let outcome = plan.write(tmp.path()).unwrap();
            assert!(outcome.wrote);
            let saved: Value = serde_json::from_str(
                &fs::read_to_string(tmp.path().join("config/onebot.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(saved["statusCommand"]["trigger"], "#sl");
            let cfg = plan.blora_channel_config("sl-1");
            cfg.validate(true).unwrap();
            assert_eq!(cfg.snowluma_mode(), mode);
        }
    }

    #[test]
    fn skip_policy_does_not_write_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("config")).unwrap();
        fs::write(tmp.path().join("config/onebot.json"), "{}").unwrap();
        let plan = OneBotConfigPlan::new(
            "sl-1",
            "websocket",
            "tok1234567890abcdef",
            "http://127.0.0.1:8788",
            3000,
            3001,
            "skip",
        )
        .unwrap();
        let outcome = plan.write(tmp.path()).unwrap();
        assert!(!outcome.wrote);
        assert_eq!(
            fs::read_to_string(tmp.path().join("config/onebot.json")).unwrap(),
            "{}"
        );
    }
}
