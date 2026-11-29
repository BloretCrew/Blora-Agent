// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Isolated TUI utilities for editing and persisting a CrewRouter connection.

use crate::view;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connection_dialog_skips_models_dev_and_starts_at_intro() {
        let dialog = open_connection_dialog();
        assert_eq!(dialog.auth_mode, view::CrewAuthMode::Choose);
        assert_eq!(dialog.custom_id, "crewrouter");
        assert!(dialog.catalog.is_empty());
        assert!(dialog.api_key.is_empty());
        assert_eq!(dialog.step, view::AddProviderStep::Catalog);
        assert!(dialog.error.as_deref().unwrap().contains("选择 OAuth"));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectResult {
    Connected { model_count: usize },
    Failed(String),
}

pub fn open_connection_dialog() -> view::AddProviderDialog {
    view::AddProviderDialog {
        step: view::AddProviderStep::Catalog,
        catalog: Vec::new(),
        selected: 0,
        filter: String::new(),
        custom_id: "crewrouter".to_owned(),
        custom_base: String::new(),
        api_key: String::new(),
        auth_mode: view::CrewAuthMode::Choose,
        cancel_token: None,
        device_code: None,
        oauth_waiting: false,
        format: blora_catalog::MessageFormat::Openai,
        preview_models: Vec::new(),
        resolved_base: String::new(),
        error: Some("CrewRouter 连接：选择 OAuth 设备授权（推荐）或本人 API Key。".to_owned()),
        loading: false,
        fullscreen: false,
        minimized: false,
    }
}

pub fn connect(base: &str, api_key: &str) -> ConnectResult {
    let mut connection = match blora_crewrouter::Connection::new(base, api_key) {
        Ok(value) => value,
        Err(error) => return ConnectResult::Failed(error.to_string()),
    };
    let client = blora_crewrouter::Client::new(connection.clone());
    if let Err(error) = client.validate_instance() {
        return ConnectResult::Failed(format!("CrewRouter 实例验证失败：{error}"));
    }
    let models = match client.model_library() {
        Ok(value) => value,
        Err(error) => return ConnectResult::Failed(format!("无法读取 CrewRouter 模型库：{error}")),
    };
    match client.list_keys() {
        Ok(keys) => {
            let Some(key) = keys.iter().find(|key| {
                key.is_owner && key.key_value.as_deref() == Some(connection.api_key.as_str())
            }) else {
                return ConnectResult::Failed("无法将 API Key 安全关联到本人 Key；需要 keys.read、keys.secret 并使用本人 Key。DeepSeek Harness 专属 Key 可先在 CrewRouter 控制台配置 harness 绑定。".to_owned());
            };
            connection.key_id = Some(key.id.clone());
        }
        Err(error) => {
            return ConnectResult::Failed(format!(
                "连接成功但无法读取/关联本人 API Key（需 keys.read、keys.secret）：{error}"
            ));
        }
    }
    match blora_crewrouter::save_connection(&connection) {
        Ok(()) => ConnectResult::Connected {
            model_count: models.len(),
        },
        Err(error) => ConnectResult::Failed(format!("连接成功但无法安全保存凭据：{error}")),
    }
}
