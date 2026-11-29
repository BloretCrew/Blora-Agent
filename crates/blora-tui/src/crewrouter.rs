// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Isolated TUI utilities for editing and persisting a CrewRouter connection.

use crate::view;

pub(super) fn apply_model_library(
    dialog: &mut view::ProviderDialog,
    result: Result<blora_crewrouter::ModelLibrary, blora_types::BloraError>,
) {
    match result {
        Ok(library) => {
            dialog.crew_library = Some(library);
            dialog.loading = false;
            dialog.error = None;
            dialog.crew_team_selected = 0;
            dialog.crew_provider_selected = 0;
            dialog.crew_model_selected = 0;
        }
        Err(error) => {
            dialog.loading = false;
            dialog.error = Some(format!("CrewRouter Team 目录载入失败：{error}"));
        }
    }
}

pub(super) fn apply_provider_models(
    dialog: &mut view::ProviderDialog,
    team_index: usize,
    provider_index: usize,
    result: Result<Vec<blora_crewrouter::CrewModel>, blora_types::BloraError>,
) {
    match result {
        Ok(models) => {
            if let Some(provider) = dialog
                .crew_library
                .as_mut()
                .and_then(|library| library.teams.get_mut(team_index))
                .and_then(|team| team.providers.get_mut(provider_index))
            {
                provider.models = models;
                provider.models_loaded = true;
            }
            dialog.loading = false;
            dialog.error = None;
        }
        Err(error) => {
            dialog.loading = false;
            dialog.error = Some(error.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider_dialog() -> view::ProviderDialog {
        view::ProviderDialog {
            options: Vec::new(),
            crew_library: None,
            crew_team_selected: 3,
            crew_provider_selected: 4,
            crew_model_selected: 5,
            crew_nav: view::CrewNav::Models,
            crew_filter: String::new(),
            selected: 0,
            search: String::new(),
            search_cursor: 0,
            loading: true,
            error: None,
            pane: view::ProviderPane::Models,
            model_selected: 0,
            confirmation: None,
            fullscreen: false,
            minimized: false,
        }
    }

    #[test]
    fn model_library_result_resets_selection_and_reports_failures() {
        let mut dialog = provider_dialog();
        let library = serde_json::from_value(
            serde_json::json!({"teams":[],"starred_models":[],"total_models":0}),
        )
        .unwrap();
        apply_model_library(&mut dialog, Ok(library));
        assert!(dialog.crew_library.is_some());
        assert_eq!(dialog.crew_team_selected, 0);
        assert_eq!(dialog.crew_provider_selected, 0);
        assert_eq!(dialog.crew_model_selected, 0);
        assert!(!dialog.loading);
        assert!(dialog.error.is_none());

        dialog.loading = true;
        apply_model_library(
            &mut dialog,
            Err(blora_types::BloraError::Other("offline".to_owned())),
        );
        assert!(!dialog.loading);
        assert!(dialog.error.as_deref().unwrap().contains("offline"));
    }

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
