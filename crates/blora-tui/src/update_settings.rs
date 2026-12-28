// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::daemon_client::DaemonClient;
use crate::view::SettingsDialog;
use blora_types::update::{UpdateChannel, UpdateMode, UpdateStatus};
use serde_json::json;

pub(crate) const PAGE: usize = 9;
pub(crate) const ROW_MODE: usize = 0;
pub(crate) const ROW_CHANNEL: usize = 1;
pub(crate) const ROW_INTERVAL: usize = 2;
pub(crate) const ROW_CHECK: usize = 3;
pub(crate) const ROW_APPLY: usize = 4;
pub(crate) const ROW_ROLLBACK: usize = 5;
pub(crate) const ROWS: usize = 6;

#[derive(Clone, Debug)]
pub(crate) enum UpdateRequest {
    Config {
        mode: Option<UpdateMode>,
        channel: Option<UpdateChannel>,
        check_interval_hours: Option<u64>,
    },
    Check,
    Apply {
        force: bool,
    },
    Rollback,
}

#[derive(Debug, Clone)]
pub(crate) struct UpdatePageState {
    pub status: Option<UpdateStatus>,
    pub busy: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub pending_request: Option<UpdateRequest>,
    pub refreshed_once: bool,
}

impl Default for UpdatePageState {
    fn default() -> Self {
        Self {
            status: None,
            busy: false,
            error: None,
            notice: None,
            pending_request: None,
            refreshed_once: false,
        }
    }
}

impl SettingsDialog {
    pub(crate) fn apply_update_page_action(
        &mut self,
        row: usize,
        forward: bool,
        click: bool,
    ) -> Option<UpdateRequest> {
        if self.update_page.busy {
            return None;
        }
        let current = self
            .update_page
            .status
            .as_ref()
            .map(|s| s.config.clone())
            .unwrap_or_default();
        let _ = click;
        match row {
            ROW_MODE => {
                let next = match (current.mode, forward) {
                    (UpdateMode::Staged, true) => UpdateMode::Notify,
                    (UpdateMode::Notify, true) => UpdateMode::Off,
                    (UpdateMode::Off, true) => UpdateMode::Staged,
                    (UpdateMode::Staged, false) => UpdateMode::Off,
                    (UpdateMode::Off, false) => UpdateMode::Notify,
                    (UpdateMode::Notify, false) => UpdateMode::Staged,
                };
                self.update_page.busy = true;
                self.update_page.error = None;
                Some(UpdateRequest::Config {
                    mode: Some(next),
                    channel: None,
                    check_interval_hours: None,
                })
            }
            ROW_CHANNEL => {
                let next = match current.channel {
                    UpdateChannel::Stable => UpdateChannel::Beta,
                    UpdateChannel::Beta => UpdateChannel::Stable,
                };
                self.update_page.busy = true;
                self.update_page.error = None;
                Some(UpdateRequest::Config {
                    mode: None,
                    channel: Some(next),
                    check_interval_hours: None,
                })
            }
            ROW_INTERVAL => {
                let next = if forward {
                    if current.check_interval_hours < 12 {
                        12
                    } else if current.check_interval_hours < 24 {
                        24
                    } else {
                        1
                    }
                } else if current.check_interval_hours > 12 {
                    12
                } else if current.check_interval_hours > 1 {
                    1
                } else {
                    24
                };
                self.update_page.busy = true;
                self.update_page.error = None;
                Some(UpdateRequest::Config {
                    mode: None,
                    channel: None,
                    check_interval_hours: Some(next),
                })
            }
            ROW_CHECK if click => {
                self.update_page.busy = true;
                self.update_page.error = None;
                Some(UpdateRequest::Check)
            }
            ROW_APPLY => {
                if !click && self.daemon_confirm != Some(ROW_APPLY) {
                    self.daemon_confirm = Some(ROW_APPLY);
                    return None;
                }
                self.daemon_confirm = None;
                self.update_page.busy = true;
                self.update_page.error = None;
                Some(UpdateRequest::Apply { force: false })
            }
            ROW_ROLLBACK => {
                if !click && self.daemon_confirm != Some(ROW_ROLLBACK) {
                    self.daemon_confirm = Some(ROW_ROLLBACK);
                    return None;
                }
                self.daemon_confirm = None;
                self.update_page.busy = true;
                self.update_page.error = None;
                Some(UpdateRequest::Rollback)
            }
            _ => None,
        }
    }

    pub(crate) fn apply_update_config_result(&mut self, result: Result<UpdateStatus, String>) {
        self.update_page.busy = false;
        match result {
            Ok(status) => {
                self.update_page.error = None;
                self.update_page.notice = Some("自动更新设置已保存".to_owned());
                self.update_page.status = Some(status);
            }
            Err(error) => self.update_page.error = Some(error),
        }
    }

    pub(crate) fn apply_update_status_refresh(&mut self, result: Result<UpdateStatus, String>) {
        match result {
            Ok(status) => {
                if !self.update_page.busy {
                    self.update_page.error = None;
                }
                self.update_page.status = Some(status);
            }
            Err(error) => {
                if self.update_page.status.is_none() {
                    self.update_page.error = Some(error);
                }
            }
        }
    }
}

pub(crate) fn fetch_status(client: &DaemonClient) -> Result<UpdateStatus, String> {
    client.update_status().map_err(|e| format!("{e}"))
}

pub(crate) fn run_request(client: &DaemonClient, request: UpdateRequest) -> Result<String, String> {
    match request {
        UpdateRequest::Config {
            mode,
            channel,
            check_interval_hours,
        } => {
            let mut body = json!({});
            if let Some(mode) = mode {
                body["mode"] = json!(mode.to_string());
            }
            if let Some(channel) = channel {
                body["channel"] = json!(channel.to_string());
            }
            if let Some(hours) = check_interval_hours {
                body["check_interval_hours"] = json!(hours);
            }
            client
                .update_config(&body)
                .map(|_| "配置已保存".to_owned())
                .map_err(|e| format!("{e}"))
        }
        UpdateRequest::Check => client
            .update_check(None)
            .map(|status| match status.runtime.available_version {
                Some(v) => format!("发现新版本 {v}"),
                None => "当前已是最新版本".to_owned(),
            })
            .map_err(|e| format!("{e}")),
        UpdateRequest::Apply { force } => client
            .update_apply(None, force)
            .map(|v| {
                format!(
                    "已启动更新切换：{}（后台重启完成后将自动重连）",
                    v.get("target")
                        .and_then(|t| t.as_str())
                        .unwrap_or("目标版本")
                )
            })
            .map_err(|e| format!("{e}")),
        UpdateRequest::Rollback => client
            .update_rollback()
            .map(|_| "已启动回滚到上一版本".to_owned())
            .map_err(|e| format!("{e}")),
    }
}

pub(crate) fn refresh_status(client: &DaemonClient) -> Result<UpdateStatus, String> {
    client.update_status().map_err(|e| format!("{e}"))
}
