// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! TUI editor for daemon network exposure and access-token settings.

use crate::view::SettingsDialog;
use serde_json::{Value, json};

pub(crate) const PAGE: usize = 5;
const SCOPES: &[(&str, &str)] = &[
    ("loopback", "仅本机 (127.0.0.1)"),
    ("lan", "局域网 (所有网卡)"),
];
const PORTS: &[(&str, &str)] = &[
    ("0", "自动 (仅回环)"),
    ("8787", "8787"),
    ("9000", "9000"),
    ("8080", "8080"),
    ("3000", "3000"),
];
const AUTH: &[(&str, &str)] = &[("true", "开启（必需）"), ("false", "关闭（仅回环）")];
const SWITCH: &[(&str, &str)] = &[("false", "关闭"), ("true", "开启")];
type Field = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);
pub(crate) const FIELDS: &[Field] = &[
    ("listen_scope", "网卡开放", SCOPES),
    ("port", "监听端口", PORTS),
    ("auth_required", "访问鉴权", AUTH),
    ("rate_limit", "登录失败限速", SWITCH),
];
pub(crate) const PORT: usize = 1;
pub(crate) const TOKEN: usize = FIELDS.len();
pub(crate) const ROTATE: usize = TOKEN + 1;
pub(crate) const SAVE: usize = ROTATE + 1;
pub(crate) const RELOAD: usize = SAVE + 1;
pub(crate) const RESTART: usize = RELOAD + 1;
pub(crate) const ADDRESS: usize = RESTART + 1;
pub(crate) const PAIRING: usize = ADDRESS + 1;
pub(crate) const LAN_SESSIONS: usize = PAIRING + 1;
pub(crate) const RATE_STATUS: usize = LAN_SESSIONS + 1;
pub(crate) const WARNING: usize = RATE_STATUS + 1;
pub(crate) const NOTICE: usize = WARNING + 1;
pub(crate) const ROWS: usize = NOTICE + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkAction {
    Pairing,
    RevokeSessions,
    ClearFailures,
}

fn parse_port(text: &str, lan: bool) -> Option<u16> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = trimmed.parse::<u32>().ok()?;
    if port > u16::MAX as u32 || (port != 0 && port < 1024) || (lan && port == 0) {
        return None;
    }
    Some(port as u16)
}

fn option_key(value: &Value) -> Option<String> {
    match value {
        Value::Bool(enabled) => Some(enabled.to_string()),
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn position(value: &Value, options: &[(&str, &str)]) -> Option<usize> {
    let key = option_key(value)?;
    options.iter().position(|(id, _)| *id == key)
}

fn label(value: Option<&Value>, options: &[(&str, &str)]) -> String {
    value
        .and_then(|value| position(value, options))
        .map(|index| options[index].1.to_owned())
        .unwrap_or_else(|| "—".to_owned())
}

fn set_option(draft: &mut Value, key: &str, next: &str) {
    draft[key] = match key {
        "port" => json!(next.parse::<u16>().unwrap_or(0)),
        "auth_required" | "rate_limit" => json!(next == "true"),
        _ => json!(next),
    };
}

fn normalize(draft: &mut Value) {
    if draft["auth_required"].as_bool() == Some(false) {
        draft["listen_scope"] = json!("loopback");
    }
    if draft["listen_scope"].as_str() == Some("lan") {
        draft["auth_required"] = json!(true);
        if draft["port"].as_u64() == Some(0) {
            draft["port"] = json!(8787);
        }
    }
}

fn same_settings(draft: &Value, current: &Value) -> bool {
    FIELDS
        .iter()
        .all(|&(key, _, _)| draft.get(key) == current.get(key))
        && !draft
            .get("rotate_token")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Editor {
    pub(crate) draft: Option<Value>,
    pub submit: bool,
    pub reload_requested: bool,
    pub saving: bool,
    pub saved: bool,
    pub reveal_token: bool,
    pub port_input: Option<String>,
    pub pending_action: Option<NetworkAction>,
    pub active_action: Option<NetworkAction>,
    pub action_running: bool,
    pub action_message: Option<String>,
    pub action_error: Option<String>,
}

impl SettingsDialog {
    fn network_current(&self) -> Option<&Value> {
        self.network_status.as_ref()?.as_ref().ok()
    }

    pub(crate) fn adjust_network(&mut self, forward: bool) {
        if self.network_editor.port_input.is_some() {
            return;
        }
        let Some(&(key, _, options)) = FIELDS.get(self.selected) else {
            return;
        };
        let Some(current) = self.network_current() else {
            return;
        };
        let mut draft = self
            .network_editor
            .draft
            .clone()
            .unwrap_or_else(|| current.clone());
        let lan_scope = draft["listen_scope"].as_str() == Some("lan");
        let Some(mut index) = position(&draft[key], options) else {
            return;
        };
        let len = options.len();
        let step = if forward { 1 } else { len.saturating_sub(1) };
        let mut chosen = None;
        for _ in 0..len {
            index = (index + step) % len;
            let candidate = options[index].0;
            if key == "port"
                && (lan_scope || draft["listen_scope"].as_str() == Some("lan"))
                && candidate == "0"
            {
                continue;
            }
            chosen = Some(candidate);
            break;
        }
        let Some(next) = chosen else {
            return;
        };
        set_option(&mut draft, key, next);
        normalize(&mut draft);
        self.network_editor.draft = (!same_settings(&draft, current)).then_some(draft);
        self.network_editor.saved = false;
    }

    pub(crate) fn toggle_network_rotate(&mut self) {
        let Some(current) = self.network_current() else {
            return;
        };
        let mut draft = self
            .network_editor
            .draft
            .clone()
            .unwrap_or_else(|| current.clone());
        let next = !draft
            .get("rotate_token")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        draft["rotate_token"] = json!(next);
        self.network_editor.draft = (!same_settings(&draft, current)).then_some(draft);
        self.network_editor.saved = false;
    }

    pub(crate) fn network_dirty(&self) -> bool {
        self.network_editor.draft.is_some()
    }

    pub(crate) fn port_editing(&self) -> bool {
        self.network_editor.port_input.is_some()
    }

    fn apply_port_buffer(&mut self) -> bool {
        let Some(buffer) = self.network_editor.port_input.clone() else {
            return true;
        };
        let Some(current) = self.network_current() else {
            self.network_editor.port_input = None;
            return false;
        };
        let lan = self.network_editor.draft.as_ref().unwrap_or(current)["listen_scope"].as_str()
            == Some("lan");
        let Some(port) = parse_port(&buffer, lan) else {
            return false;
        };
        let mut draft = self
            .network_editor
            .draft
            .clone()
            .unwrap_or_else(|| current.clone());
        draft["port"] = json!(port);
        normalize(&mut draft);
        self.network_editor.draft = (!same_settings(&draft, current)).then_some(draft);
        self.network_editor.saved = false;
        self.network_editor.port_input = None;
        true
    }

    pub(crate) fn stop_network_port_input(&mut self, commit: bool) {
        if commit {
            self.apply_port_buffer();
        }
        self.network_editor.port_input = None;
    }

    pub(crate) fn begin_or_confirm_network_port(&mut self) {
        if !self.daemon.available {
            return;
        }
        if self.network_editor.port_input.is_some() {
            self.apply_port_buffer();
            return;
        }
        let Some(current) = self.network_current() else {
            return;
        };
        let values = self.network_editor.draft.as_ref().unwrap_or(current);
        let port = values["port"].as_u64().unwrap_or(0);
        self.network_editor.port_input = Some(port.to_string());
    }

    pub(crate) fn type_network_port_char(&mut self, ch: char) {
        if !self.daemon.available || self.network_current().is_none() {
            return;
        }
        match self.network_editor.port_input.as_mut() {
            Some(buffer) => {
                if ch.is_ascii_digit() && buffer.len() < 5 {
                    buffer.push(ch);
                }
            }
            None if ch.is_ascii_digit() => {
                self.network_editor.port_input = Some(ch.to_string());
            }
            None => {}
        }
    }

    pub(crate) fn backspace_network_port(&mut self) {
        if let Some(buffer) = self.network_editor.port_input.as_mut() {
            buffer.pop();
        }
    }

    pub(crate) fn request_network_action(&mut self, action: NetworkAction) {
        if !self.daemon.available
            || self.network_editor.saving
            || self.network_editor.action_running
            || self.network_editor.submit
            || self.network_dirty()
        {
            return;
        }
        if action == NetworkAction::Pairing
            && self
                .network_current()
                .and_then(|current| current["auth_required"].as_bool())
                != Some(true)
        {
            self.network_editor.action_error =
                Some("请先将「访问鉴权」设为开启并保存，再生成配对码".to_owned());
            self.network_editor.action_message = None;
            return;
        }
        self.network_editor.pending_action = Some(action);
        self.network_editor.active_action = Some(action);
        self.network_editor.action_running = true;
        self.network_editor.action_error = None;
        self.network_editor.action_message = None;
    }

    pub(crate) fn take_network_action(&mut self) -> Option<NetworkAction> {
        self.network_editor.pending_action.take()
    }

    pub(crate) fn finish_network_action(&mut self, result: Result<Value, String>) {
        let action = self.network_editor.active_action.take();
        self.network_editor.action_running = false;
        match result {
            Ok(view) => {
                self.network_status = Some(Ok(view));
                self.network_editor.action_error = None;
                self.network_editor.action_message = Some(
                    match action {
                        Some(NetworkAction::Pairing) => {
                            "配对码已生成（5 分钟内有效、仅可使用一次）"
                        }
                        Some(NetworkAction::RevokeSessions) => "已撤销全部局域网登录会话",
                        Some(NetworkAction::ClearFailures) => "已清除登录失败与限速计数",
                        None => "已完成",
                    }
                    .to_owned(),
                );
            }
            Err(error) => {
                self.network_editor.action_error = Some(error);
                self.network_editor.action_message = None;
            }
        }
    }

    pub(crate) fn take_network_update(&mut self) -> Option<Value> {
        if !std::mem::take(&mut self.network_editor.submit) {
            return None;
        }
        let draft = self.network_editor.draft.take()?;
        let mut body = json!({
            "version": draft["version"].as_u64()?,
            "rotate_token": draft["rotate_token"].as_bool().unwrap_or(false),
        });
        for &(key, _, _) in FIELDS {
            body[key] = draft[key].clone();
        }
        self.network_status = None;
        self.network_editor.saving = true;
        Some(body)
    }

    pub(crate) fn take_network_reload(&mut self) -> bool {
        let pending = std::mem::take(&mut self.network_editor.reload_requested);
        if pending {
            self.network_status = None;
            self.network_editor = Editor::default();
        }
        pending
    }

    pub(crate) fn finish_network(&mut self, result: Result<Value, String>) {
        self.network_editor = Editor {
            saved: self.network_editor.saving && result.is_ok(),
            ..Editor::default()
        };
        self.network_status = Some(result);
    }

    pub(crate) fn network_rows(&self, tick: u64) -> Vec<(String, String)> {
        let current = self.network_current();
        let values = self.network_editor.draft.as_ref().or(current);
        let mut rows: Vec<_> = FIELDS
            .iter()
            .map(|&(key, label_text, options)| {
                let value = values.and_then(|value| value.get(key));
                let text = if key == "port" {
                    if let Some(buffer) = self.network_editor.port_input.as_ref() {
                        let lan = values.and_then(|v| v["listen_scope"].as_str()) == Some("lan");
                        if parse_port(buffer, lan).is_some() {
                            format!("{buffer}▌")
                        } else {
                            format!("{buffer}▌（端口无效）")
                        }
                    } else if let Some(port) = value
                        .and_then(Value::as_u64)
                        .filter(|_| value.and_then(|v| position(v, options)).is_none())
                    {
                        format!("{port}（自定义）")
                    } else {
                        label(value, options)
                    }
                } else {
                    label(value, options)
                };
                (label_text.to_owned(), text)
            })
            .collect();
        let rotating = self
            .network_editor
            .draft
            .as_ref()
            .and_then(|draft| draft["rotate_token"].as_bool())
            .unwrap_or(false);
        let token = current.and_then(|value| value["token"].as_str());
        let token_display = if rotating {
            "保存后重新生成".to_owned()
        } else {
            match token {
                Some(token) if self.network_editor.reveal_token => token.to_owned(),
                Some(_) => current
                    .and_then(|value| value["token_preview"].as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| "已配置".to_owned()),
                None => "未生成".to_owned(),
            }
        };
        rows.push(("访问令牌".to_owned(), token_display));
        rows.push((
            "轮换访问令牌".to_owned(),
            if rotating {
                "保存时轮换".to_owned()
            } else {
                "保留当前".to_owned()
            },
        ));
        let restart_required = current
            .and_then(|value| value["restart_required"].as_bool())
            .unwrap_or(false);
        let save = if !self.daemon.available {
            "不可用（仅 Daemon 模式）".to_owned()
        } else if self.network_status.is_none() || self.network_editor.saving {
            format!(
                "{} {}",
                crate::view::spinner(tick),
                if self.network_editor.saving {
                    "正在保存"
                } else {
                    "正在读取"
                }
            )
        } else {
            match &self.network_status {
                Some(Err(error)) => format!("错误：{error}"),
                Some(Ok(_)) if self.network_dirty() => "有未保存的更改 · Enter 保存".into(),
                Some(Ok(_)) if self.network_editor.saved => "已保存".into(),
                Some(Ok(_)) if restart_required => "已保存 · 需重启 Daemon 生效".into(),
                _ => "无更改".into(),
            }
        };
        rows.push(("保存到 Daemon".to_owned(), save));
        rows.push((
            "重新读取".to_owned(),
            if self.network_dirty() {
                "放弃更改并刷新"
            } else {
                "刷新设置"
            }
            .into(),
        ));
        let restart = if !self.daemon.available {
            "不可用".to_owned()
        } else if self.network_editor.saving || self.network_editor.submit {
            "处理中".to_owned()
        } else if self.network_dirty() {
            "先保存更改".to_owned()
        } else if self.daemon_confirm == Some(RESTART) {
            "再次 Enter 确认".to_owned()
        } else {
            "Enter 重启 Daemon".to_owned()
        };
        rows.push(("重启 Daemon 应用".to_owned(), restart));
        let scope = values
            .and_then(|value| value["listen_scope"].as_str())
            .unwrap_or("loopback");
        let port = values.and_then(|value| value["port"].as_u64()).unwrap_or(0);
        let address = if scope == "lan" {
            if port == 0 {
                "需选择固定端口".to_owned()
            } else if let Some(Ok(status)) = &self.network_status {
                let urls = status["lan_urls"]
                    .as_array()
                    .map(|urls| {
                        urls.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" · ")
                    })
                    .unwrap_or_default();
                if urls.is_empty() {
                    format!("http://<本机局域网IP>:{port}")
                } else {
                    urls
                }
            } else {
                format!("http://<本机局域网IP>:{port}")
            }
        } else {
            "仅本机（127.0.0.1）".to_owned()
        };
        rows.push(("访问地址".to_owned(), address));
        let warning = if scope == "lan" {
            "需令牌 · 明文 HTTP · 仅限可信局域网或 HTTPS 反向代理".to_owned()
        } else if self.network_dirty() {
            "修改监听范围或端口后需重启 Daemon".to_owned()
        } else {
            "仅回环，未开放网卡".to_owned()
        };
        let busy_action = |action: NetworkAction| {
            self.network_editor.action_running && self.network_editor.active_action == Some(action)
        };
        let guard_reason = if !self.daemon.available {
            Some("不可用（仅 Daemon 模式）")
        } else if self.network_editor.saving || self.network_dirty() {
            Some("先保存或撤销更改")
        } else {
            None
        };
        let pairing_value = if let Some(reason) = guard_reason {
            reason.to_owned()
        } else if busy_action(NetworkAction::Pairing) {
            format!("{} 正在生成", crate::view::spinner(tick))
        } else if let Some(pairing) = current
            .and_then(|value| value.get("pairing"))
            .filter(|entry| entry.is_object())
        {
            let code = pairing["code"].as_str().unwrap_or("—");
            let expires = pairing["expires_in"].as_u64().unwrap_or(0);
            format!("{code} · 剩余 {expires} 秒 · Enter 重新生成")
        } else if current.and_then(|value| value["auth_required"].as_bool()) != Some(true) {
            "需开启访问鉴权（先启用并保存）".to_owned()
        } else {
            "Enter 生成 5 分钟一次性配对码".to_owned()
        };
        rows.push(("局域网登录配对码".to_owned(), pairing_value));

        let session_count = current
            .and_then(|value| value["lan_session_count"].as_u64())
            .unwrap_or(0);
        let sessions_value = if let Some(reason) = guard_reason {
            reason.to_owned()
        } else if busy_action(NetworkAction::RevokeSessions) {
            format!("{} 正在撤销", crate::view::spinner(tick))
        } else if session_count == 0 {
            "0 个活跃会话".to_owned()
        } else if self.daemon_confirm == Some(LAN_SESSIONS) {
            format!("{session_count} 个活跃 · 再次 Enter 确认撤销")
        } else {
            format!("{session_count} 个活跃 · Enter 撤销全部")
        };
        rows.push(("局域网会话".to_owned(), sessions_value));

        let recent_failures = current
            .and_then(|value| value["recent_failures"].as_u64())
            .unwrap_or(0);
        let blocked_count = current
            .and_then(|value| value["blocked_ips"].as_array())
            .map_or(0, Vec::len);
        let rate_value = if let Some(reason) = guard_reason {
            reason.to_owned()
        } else if busy_action(NetworkAction::ClearFailures) {
            format!("{} 正在清除", crate::view::spinner(tick))
        } else if self.daemon_confirm == Some(RATE_STATUS) {
            "再次 Enter 确认清除计数".to_owned()
        } else if blocked_count > 0 {
            format!("{recent_failures} 次失败/分钟 · {blocked_count} 个 IP 限速中 · Enter 清除")
        } else {
            format!("近 1 分钟 {recent_failures} 次失败 · {blocked_count} 个 IP 限速中")
        };
        rows.push(("失败限速状态".to_owned(), rate_value));
        rows.push(("安全提示".to_owned(), warning));
        let notice = if let Some(error) = self.network_editor.action_error.as_ref() {
            format!("错误：{error}")
        } else if let Some(message) = self.network_editor.action_message.as_ref() {
            message.clone()
        } else if self.port_editing() {
            "输入 1024–65535（回环可 0）· Enter 确认 · Esc 取消输入".to_owned()
        } else {
            "远程浏览器访问局域网地址会自动跳转登录页 (/lan-login)".to_owned()
        };
        rows.push(("操作提示".to_owned(), notice));
        debug_assert_eq!(rows.len(), ROWS);
        rows
    }
}
