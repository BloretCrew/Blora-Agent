// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Settings dialog GitHub Actions workflow page (`/settings` → GitHub tab).

use crate::view::{self, SettingsDialog};
use serde_json::{Value, json};

pub(crate) const PAGE: usize = 10;
pub(crate) const MODE: usize = 0;
pub(crate) const BASE_URL: usize = 1;
pub(crate) const PROVIDER: usize = 2;
pub(crate) const MODEL: usize = 3;
pub(crate) const PERMISSION: usize = 4;
pub(crate) const MENTIONS: usize = 5;
pub(crate) const PREVIEW: usize = 6;
pub(crate) const WRITE: usize = 7;
pub(crate) const RELOAD: usize = 8;
pub(crate) const ROWS: usize = 9;

pub(crate) const PERMISSIONS: [&str; 4] = ["auto", "acceptEdits", "default", "plan"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Load,
    Preview,
    Install,
}

#[derive(Clone, Debug)]
pub(crate) enum Request {
    Load,
    Preview(Value),
    Install(Value),
}

impl Request {
    pub(crate) fn kind(&self) -> Kind {
        match self {
            Self::Load => Kind::Load,
            Self::Preview(_) => Kind::Preview,
            Self::Install(_) => Kind::Install,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Editor {
    pub session: Option<blora_types::SessionId>,
    pub mode: String,
    pub crewrouter_base_url: String,
    pub provider: String,
    pub model: String,
    pub permission: String,
    pub mentions: String,
    pub exists: bool,
    pub loaded: bool,
    pub dirty: bool,
    pub need_load: bool,
    pub pending: Option<Request>,
    pub busy: bool,
    pub busy_kind: Option<Kind>,
    pub input: Option<String>,
    pub input_row: Option<usize>,
    pub overwrite_armed: bool,
    pub status_message: String,
    pub preview_summary: String,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            session: None,
            mode: "crewrouter-oidc".into(),
            crewrouter_base_url: String::new(),
            provider: String::new(),
            model: String::new(),
            permission: "auto".into(),
            mentions: "/blora,/ba,@blora".into(),
            exists: false,
            loaded: false,
            dirty: false,
            need_load: true,
            pending: None,
            busy: false,
            busy_kind: None,
            input: None,
            input_row: None,
            overwrite_armed: false,
            status_message: "尚未读取".into(),
            preview_summary: String::new(),
        }
    }
}

impl Editor {
    pub fn sync_session(&mut self, session: Option<blora_types::SessionId>) {
        if self.session != session {
            let mut fresh = Self::default();
            fresh.session = session.clone();
            fresh.need_load = session.is_some();
            *self = fresh;
        }
    }

    pub fn input_editing(&self) -> bool {
        self.input.is_some()
    }

    pub fn is_text_row(row: usize) -> bool {
        matches!(row, BASE_URL | PROVIDER | MODEL | MENTIONS)
    }

    pub fn take_request(&mut self) -> Option<Request> {
        if self.busy {
            return None;
        }
        let request = if let Some(request) = self.pending.take() {
            request
        } else if self.need_load && self.session.is_some() {
            self.need_load = false;
            Request::Load
        } else {
            return None;
        };
        let kind = request.kind();
        self.busy = true;
        self.busy_kind = Some(kind);
        Some(request)
    }

    pub fn finish(&mut self, kind: Kind, result: Result<Value, String>) {
        self.busy = false;
        self.busy_kind = None;
        match result {
            Err(message) => {
                if message.contains("已存在") || message.contains("conflict:") {
                    self.overwrite_armed = true;
                    self.status_message = "文件已存在：再次按 Enter 确认覆盖".into();
                } else {
                    self.overwrite_armed = false;
                    self.status_message = format!("错误：{message}");
                }
            }
            Ok(value) => match kind {
                Kind::Load => {
                    self.exists = value["exists"].as_bool().unwrap_or(false);
                    if let Some(config) = value.get("config") {
                        if let Some(mode) = config["mode"].as_str() {
                            self.mode = mode.to_owned();
                        }
                        if let Some(url) = config["crewrouter_base_url"].as_str() {
                            self.crewrouter_base_url = url.to_owned();
                        }
                        if let Some(provider) = config["provider"].as_str() {
                            self.provider = provider.to_owned();
                        }
                        if let Some(model) = config["model"].as_str() {
                            self.model = model.to_owned();
                        }
                        if let Some(permission) = config["permission"].as_str() {
                            self.permission = permission.to_owned();
                        }
                        if let Some(mentions) = config["mentions"].as_str() {
                            self.mentions = mentions.to_owned();
                        }
                    }
                    self.dirty = false;
                    self.loaded = true;
                    self.overwrite_armed = false;
                    self.status_message = if self.exists {
                        "已读取现有 .github/workflows/blora.yml".into()
                    } else {
                        "工作流尚未创建".into()
                    };
                }
                Kind::Preview => {
                    let len = value["yaml"].as_str().map(str::len).unwrap_or(0);
                    self.preview_summary = format!("预览已生成（{len} 字符）");
                    self.status_message = "预览完成 · 到「写入工作流」生成文件".into();
                }
                Kind::Install => {
                    self.exists = true;
                    self.dirty = false;
                    self.overwrite_armed = false;
                    self.status_message = "已写入 blora.yml · 提交推送后生效".into();
                }
            },
        }
    }

    fn request_body(&self) -> Value {
        json!({
            "mode": self.mode,
            "crewrouter_base_url": self.crewrouter_base_url,
            "provider": self.provider,
            "model": self.model,
            "permission": self.permission,
            "mentions": self.mentions,
        })
    }

    fn apply_text_buffer(&mut self, row: usize, buffer: String) {
        match row {
            BASE_URL => self.crewrouter_base_url = buffer.trim().to_owned(),
            PROVIDER => self.provider = buffer.trim().to_owned(),
            MODEL => self.model = buffer.trim().to_owned(),
            MENTIONS => self.mentions = buffer.trim().to_owned(),
            _ => return,
        }
        self.dirty = true;
        self.overwrite_armed = false;
    }
}

impl SettingsDialog {
    pub(crate) fn github_adjust(&mut self, forward: bool) {
        let e = &mut self.github_editor;
        if e.busy || e.input.is_some() {
            return;
        }
        match self.selected {
            MODE => {
                e.mode = if e.mode == "crewrouter-oidc" {
                    "api-key".into()
                } else {
                    "crewrouter-oidc".into()
                };
            }
            PERMISSION => {
                let idx = PERMISSIONS
                    .iter()
                    .position(|p| *p == e.permission)
                    .unwrap_or(0);
                let step = if forward { 1 } else { PERMISSIONS.len() - 1 };
                let next = (idx + step) % PERMISSIONS.len();
                e.permission = PERMISSIONS[next].to_owned();
            }
            _ => return,
        }
        e.dirty = true;
        e.overwrite_armed = false;
    }

    pub(crate) fn github_stop_input(&mut self, commit: bool) {
        let e = &mut self.github_editor;
        if let Some(buffer) = e.input.take() {
            if commit && let Some(row) = e.input_row.take() {
                e.apply_text_buffer(row, buffer);
            } else {
                e.input_row = None;
            }
        }
    }

    pub(crate) fn github_begin_or_confirm_input(&mut self) {
        let e = &mut self.github_editor;
        if e.busy || !Editor::is_text_row(self.selected) {
            return;
        }
        if e.input.is_some() {
            self.github_stop_input(true);
            return;
        }
        let current = match self.selected {
            BASE_URL => e.crewrouter_base_url.as_str(),
            PROVIDER => e.provider.as_str(),
            MODEL => e.model.as_str(),
            MENTIONS => e.mentions.as_str(),
            _ => "",
        }
        .to_owned();
        e.input_row = Some(self.selected);
        e.input = Some(current);
    }

    pub(crate) fn github_type_char(&mut self, ch: char) {
        let e = &mut self.github_editor;
        if let Some(buffer) = e.input.as_mut()
            && ch != '\n'
            && ch != '\r'
        {
            buffer.push(ch);
        }
    }

    pub(crate) fn github_backspace(&mut self) {
        if let Some(buffer) = self.github_editor.input.as_mut() {
            buffer.pop();
        }
    }

    pub(crate) fn github_confirm(&mut self) {
        let e = &mut self.github_editor;
        if e.busy {
            return;
        }
        if e.input.is_some() {
            self.github_stop_input(true);
            return;
        }
        match self.selected {
            MODE | PERMISSION => self.github_adjust(true),
            BASE_URL | PROVIDER | MODEL | MENTIONS => self.github_begin_or_confirm_input(),
            PREVIEW => {
                e.preview_summary = "正在生成…".into();
                e.status_message = "正在生成 YAML 预览".into();
                e.pending = Some(Request::Preview(e.request_body()));
            }
            WRITE => {
                if e.exists && !e.overwrite_armed {
                    e.overwrite_armed = true;
                    e.status_message = "文件已存在：再次按 Enter 确认覆盖".into();
                    return;
                }
                let mut body = e.request_body();
                body["force"] = json!(e.overwrite_armed);
                e.overwrite_armed = false;
                e.status_message = "正在写入工作流文件".into();
                e.pending = Some(Request::Install(body));
            }
            RELOAD => {
                e.status_message = "正在读取工作流配置".into();
                e.need_load = true;
            }
            _ => {}
        }
    }

    pub(crate) fn github_rows(&self, tick: u64) -> Vec<(String, String)> {
        let e = &self.github_editor;
        let spinning = |label: &str| format!("{} {label}", view::spinner(tick));
        let row_value = |row: usize, current: &str, placeholder: &str| -> String {
            if e.input_row == Some(row)
                && let Some(buffer) = &e.input
            {
                return format!("{buffer}▏");
            }
            if current.is_empty() {
                placeholder.to_owned()
            } else {
                current.to_owned()
            }
        };
        let mode_label = if e.mode == "crewrouter-oidc" {
            "CrewRouter OIDC（免 API Key）"
        } else {
            "静态 API Key（BLORA_API_KEY）"
        };
        let preview_busy = e.busy && e.busy_kind == Some(Kind::Preview);
        let install_busy = e.busy && e.busy_kind == Some(Kind::Install);
        vec![
            ("鉴权方式".into(), mode_label.into()),
            (
                "CrewRouter 地址".into(),
                row_value(BASE_URL, &e.crewrouter_base_url, "（未设置）"),
            ),
            (
                "供应商".into(),
                if e.mode == "crewrouter-oidc" {
                    "crewrouter（自动）".into()
                } else {
                    row_value(PROVIDER, &e.provider, "默认（openai）")
                },
            ),
            ("模型".into(), row_value(MODEL, &e.model, "默认模型")),
            ("权限模式".into(), e.permission.clone()),
            (
                "触发词".into(),
                row_value(MENTIONS, &e.mentions, "/blora,/ba,@blora"),
            ),
            (
                "预览 YAML".into(),
                if preview_busy {
                    spinning("正在生成预览")
                } else if !e.preview_summary.is_empty() {
                    e.preview_summary.clone()
                } else {
                    "按 Enter 生成预览".into()
                },
            ),
            (
                "写入工作流".into(),
                if install_busy {
                    spinning("正在写入")
                } else if e.overwrite_armed {
                    "已存在 · 再次 Enter 确认覆盖".into()
                } else if e.exists {
                    "已存在 · 按 Enter 更新".into()
                } else {
                    "按 Enter 创建 blora.yml".into()
                },
            ),
            (
                "状态".into(),
                if e.busy {
                    spinning(&e.status_message)
                } else {
                    e.status_message.clone()
                },
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_id() -> blora_types::SessionId {
        blora_types::SessionId::generate()
    }

    #[test]
    fn editor_session_load_and_conflict_flow() {
        let mut dialog = SettingsDialog::new(PAGE);
        let sid = session_id();
        dialog.github_editor.sync_session(Some(sid.clone()));
        let req = dialog.github_editor.take_request().unwrap();
        assert_eq!(req.kind(), Kind::Load);
        assert!(
            dialog.github_editor.take_request().is_none(),
            "busy blocks duplicate"
        );

        dialog.github_editor.finish(
            Kind::Load,
            Ok(json!({
                "exists": false,
                "config": {
                    "mode": "crewrouter-oidc",
                    "crewrouter_base_url": "https://router.example.com",
                    "provider": "crewrouter",
                    "model": "",
                    "permission": "auto",
                    "mentions": "/blora",
                }
            })),
        );
        assert_eq!(
            dialog.github_editor.crewrouter_base_url,
            "https://router.example.com"
        );
        assert!(!dialog.github_editor.busy);

        // Existing workflow write arms overwrite before submitting first time.
        dialog
            .github_editor
            .finish(Kind::Install, Err("conflict: 已存在".into()));
        assert!(dialog.github_editor.overwrite_armed);
        dialog.selected = WRITE;
        dialog.github_confirm(); // armed already -> schedules install
        let req = dialog.github_editor.take_request().unwrap();
        match req {
            Request::Install(body) => assert_eq!(body["force"], json!(true)),
            _ => panic!("expected install request"),
        }
        dialog
            .github_editor
            .finish(Kind::Install, Ok(json!({"written": true})));
        assert!(dialog.github_editor.exists);
        assert!(!dialog.github_editor.overwrite_armed);
    }

    #[test]
    fn text_edit_commit_cancel_and_star_spinner_rows() {
        let mut dialog = SettingsDialog::new(PAGE);
        dialog.selected = MENTIONS;
        dialog.github_begin_or_confirm_input();
        dialog.github_backspace();
        dialog.github_backspace();
        dialog.github_type_char('x');
        dialog.github_stop_input(false);
        assert_eq!(
            dialog.github_editor.mentions, "/blora,/ba,@blora",
            "cancel discards"
        );

        dialog.github_begin_or_confirm_input();
        dialog.github_type_char('1');
        dialog.github_stop_input(true);
        assert_eq!(dialog.github_editor.mentions, "/blora,/ba,@blora1");

        dialog.github_editor.busy = true;
        dialog.github_editor.busy_kind = Some(Kind::Preview);
        let rows = dialog.github_rows(0);
        let spinner_char = view::spinner(0).to_string();
        assert!(
            rows[PREVIEW].1.contains(&spinner_char),
            "uses shared star spinner"
        );
        assert!(!rows[WRITE].1.contains(&spinner_char));
    }
}
