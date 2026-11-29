// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Provider setup wizard state transitions, validation, and persistence.

use crate::crewrouter;
use crate::provider_dialog::open_provider_dialog;
use crate::view;
use blora_runtime::Runtime;
use blora_types::SessionId;

pub(super) fn open_crewrouter_setup_dialog() -> view::AddProviderDialog {
    crewrouter::open_connection_dialog()
}

pub(super) fn open_add_provider_dialog() -> view::AddProviderDialog {
    // The dialog is displayed before fetching the remote provider catalog.
    let catalog = blora_catalog::cached_catalog();
    view::AddProviderDialog {
        step: view::AddProviderStep::Catalog,
        catalog,
        selected: 0,
        filter: String::new(),
        custom_id: String::new(),
        custom_base: String::new(),
        api_key: String::new(),
        auth_mode: view::CrewAuthMode::Choose,
        cancel_token: None,
        device_code: None,
        oauth_waiting: false,
        format: blora_catalog::MessageFormat::Openai,
        preview_models: Vec::new(),
        resolved_base: String::new(),
        error: None,
        loading: false,
        fullscreen: false,
        minimized: false,
    }
}

pub(super) fn apply_catalog_result(
    dialog: Option<&mut view::AddProviderDialog>,
    catalog: Vec<blora_catalog::CatalogEntry>,
    error: Option<String>,
) {
    if let Some(dialog) = dialog {
        dialog.catalog = catalog;
        dialog.error = error;
        dialog.loading = false;
        dialog.clamp_catalog_selected();
    }
}

pub(super) enum AddAdvance {
    Stay,
    Saved(blora_catalog::SavedProvider),
    Fail(String),
}

pub(super) fn add_step_buffer(dialog: &mut view::AddProviderDialog) -> &mut String {
    match dialog.step {
        view::AddProviderStep::Catalog => &mut dialog.filter,
        view::AddProviderStep::CustomId => &mut dialog.custom_id,
        view::AddProviderStep::CustomBase => &mut dialog.custom_base,
        view::AddProviderStep::ApiKey => &mut dialog.api_key,
        view::AddProviderStep::Review => &mut dialog.custom_id,
    }
}

pub(super) fn cycle_format(
    current: blora_catalog::MessageFormat,
    delta: i8,
) -> blora_catalog::MessageFormat {
    let all = blora_catalog::MessageFormat::ALL;
    let idx = all.iter().position(|item| *item == current).unwrap_or(0) as i8;
    let next = (idx + delta).rem_euclid(all.len() as i8) as usize;
    all[next]
}

pub(super) fn accept_saved_provider(
    saved: blora_catalog::SavedProvider,
    provider_override: &mut String,
    model_override: &mut String,
    provider_dialog: &mut Option<view::ProviderDialog>,
    logged_in: bool,
    runtime: &Runtime,
    session_id: Option<&SessionId>,
) -> String {
    *provider_override = saved.id.clone();
    if let Some(model) = saved.models.first() {
        *model_override = if saved.id == "crewrouter" {
            "auto".to_owned()
        } else {
            model.id.clone()
        };
    }
    if let Some(session_id) = session_id {
        let _ = runtime.set_session_routing(
            session_id,
            provider_override.clone(),
            model_override.clone(),
        );
    }
    let chrome = provider_dialog
        .as_ref()
        .map(|dialog| (dialog.fullscreen, dialog.minimized));
    let mut updated = open_provider_dialog(provider_override, model_override, logged_in);
    if let Some((fullscreen, minimized)) = chrome {
        updated.fullscreen = fullscreen;
        updated.minimized = minimized;
    }
    *provider_dialog = Some(updated);
    format!(
        "已添加供应商 {}（{} 个模型）",
        saved.name,
        saved.models.len()
    )
}

pub(super) fn advance_add_provider(dialog: &mut view::AddProviderDialog) -> AddAdvance {
    dialog.error = None;
    match dialog.step {
        view::AddProviderStep::Catalog if dialog.custom_id.eq_ignore_ascii_case("crewrouter") => {
            dialog.step = view::AddProviderStep::CustomId;
            AddAdvance::Stay
        }
        view::AddProviderStep::Catalog => {
            if dialog.is_custom() {
                dialog.step = view::AddProviderStep::CustomId;
                AddAdvance::Stay
            } else if let Some(entry) = dialog.catalog_entry().cloned() {
                dialog.format = entry.format();
                dialog.custom_id = entry.id.clone();
                if let Some(api) = entry.api.clone().filter(|api| !api.trim().is_empty()) {
                    dialog.custom_base = api;
                } else {
                    dialog.custom_base.clear();
                }
                dialog.step = if dialog.needs_base_step() {
                    view::AddProviderStep::CustomBase
                } else {
                    view::AddProviderStep::ApiKey
                };
                AddAdvance::Stay
            } else {
                AddAdvance::Fail("目录为空，可选手动添加".to_owned())
            }
        }
        view::AddProviderStep::CustomId if dialog.custom_id.eq_ignore_ascii_case("crewrouter") => {
            dialog.step = view::AddProviderStep::CustomBase;
            AddAdvance::Stay
        }
        view::AddProviderStep::CustomId => {
            let id = dialog.custom_id.trim().to_ascii_lowercase();
            if !id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
                || id.is_empty()
            {
                return AddAdvance::Fail("id 只能用小写字母、数字、连字符或下划线".to_owned());
            }
            dialog.custom_id = id;
            dialog.step = view::AddProviderStep::CustomBase;
            AddAdvance::Stay
        }
        view::AddProviderStep::CustomBase => {
            let base = dialog.custom_base.trim();
            if dialog.custom_id.eq_ignore_ascii_case("crewrouter") {
                if !base.is_empty() {
                    match blora_crewrouter::normalize_base_url(base) {
                        Ok(value) => dialog.custom_base = value,
                        Err(error) => return AddAdvance::Fail(error.to_string()),
                    }
                } else if blora_crewrouter::load_connection().ok().flatten().is_none() {
                    return AddAdvance::Fail("首次连接必须填写 CrewRouter 实例根 URL".into());
                }
                dialog.step = view::AddProviderStep::ApiKey;
                return AddAdvance::Stay;
            }
            if base.is_empty() {
                return AddAdvance::Fail("需要 API 基址".to_owned());
            }
            if !(base.starts_with("https://") || base.starts_with("http://")) {
                return AddAdvance::Fail("基址需要以 http:// 或 https:// 开头".to_owned());
            }
            dialog.custom_base = base.trim_end_matches('/').to_owned();
            dialog.step = view::AddProviderStep::ApiKey;
            AddAdvance::Stay
        }
        view::AddProviderStep::ApiKey => {
            if dialog.api_key.trim().is_empty() {
                return AddAdvance::Fail("需要 API key".to_owned());
            }
            dialog.step = view::AddProviderStep::Review;
            refresh_add_preview(dialog);
            AddAdvance::Stay
        }
        view::AddProviderStep::Review => finish_add_provider(dialog),
    }
}

pub(super) fn add_provider_draft(
    dialog: &view::AddProviderDialog,
) -> std::result::Result<(String, String, blora_catalog::CatalogEntry, String), String> {
    let (id, name, entry) = if dialog.is_custom() {
        let id = dialog.custom_id.trim().to_owned();
        if id.is_empty() {
            return Err("未填写供应商 id".to_owned());
        }
        (
            id.clone(),
            id.clone(),
            blora_catalog::CatalogEntry {
                id: id.clone(),
                name: id,
                api: Some(dialog.custom_base.clone()),
                env: Vec::new(),
                npm: None,
                models: Vec::new(),
            },
        )
    } else if let Some(entry) = dialog.catalog_entry().cloned() {
        (entry.id.clone(), entry.name.clone(), entry)
    } else {
        return Err("未选择供应商".to_owned());
    };
    let mut base = dialog.custom_base.trim().trim_end_matches('/').to_owned();
    if matches!(
        dialog.format,
        blora_catalog::MessageFormat::Openai | blora_catalog::MessageFormat::Responses
    ) {
        if let Some(with_v1) = blora_catalog::openai_base_candidates(&base)
            .into_iter()
            .find(|candidate| candidate.ends_with("/v1"))
        {
            if !base.ends_with("/v1") {
                base = with_v1;
            }
        }
    }
    Ok((id, name, entry, base))
}

pub(super) fn refresh_add_preview(dialog: &mut view::AddProviderDialog) {
    match add_provider_draft(dialog) {
        Ok((_, _, entry, base)) => {
            dialog.resolved_base = base.clone();
            match blora_catalog::resolve_models(&entry, dialog.format, &dialog.api_key, &base) {
                Ok(models) => {
                    dialog.preview_models = models;
                    if dialog.preview_models.is_empty() {
                        dialog.error =
                            Some("没有列出模型。可按 ←→ 切换格式，或返回修改基址。".to_owned());
                    } else {
                        dialog.error = None;
                    }
                }
                Err(err) => {
                    dialog.preview_models.clear();
                    dialog.error = Some(format!("拉取模型失败：{err}"));
                }
            }
        }
        Err(err) => {
            dialog.preview_models.clear();
            dialog.error = Some(err);
        }
    }
}

pub(super) fn finish_add_provider(dialog: &view::AddProviderDialog) -> AddAdvance {
    if dialog.custom_id.eq_ignore_ascii_case("crewrouter") {
        let existing = blora_crewrouter::load_connection().ok().flatten();
        if dialog.api_key.trim().is_empty()
            && existing.is_some()
            && (dialog.custom_base.trim().is_empty()
                || existing.as_ref().is_some_and(|connection| {
                    connection.base_url == dialog.custom_base.trim().trim_end_matches('/')
                }))
        {
            let connection = existing.unwrap();
            let _ = crewrouter::connect(&connection.base_url, "");
            let models = blora_crewrouter::Client::new(connection.clone())
                .model_library()
                .unwrap_or_default();
            return AddAdvance::Saved(blora_catalog::SavedProvider {
                id: "crewrouter".into(),
                name: "CrewRouter".into(),
                api_key: String::new(),
                base_url: connection.base_url,
                format: blora_catalog::MessageFormat::Openai,
                models: vec![blora_catalog::CatalogModel {
                    id: "auto".into(),
                    name: format!("已连接 · {} 个可用模型", models.len()),
                    context: None,
                }],
            });
        }
        return match crewrouter::connect(&dialog.custom_base, &dialog.api_key) {
            crewrouter::ConnectResult::Connected { model_count } => {
                AddAdvance::Saved(blora_catalog::SavedProvider {
                    id: "crewrouter".into(),
                    name: "CrewRouter".into(),
                    api_key: String::new(),
                    base_url: dialog.custom_base.clone(),
                    format: blora_catalog::MessageFormat::Openai,
                    models: vec![blora_catalog::CatalogModel {
                        id: "auto".into(),
                        name: format!("已连接 · {model_count} 个可用模型"),
                        context: None,
                    }],
                })
            }
            crewrouter::ConnectResult::Failed(error) => AddAdvance::Fail(error),
        };
    }
    let (id, name, mut entry, base) = match add_provider_draft(dialog) {
        Ok(draft) => draft,
        Err(err) => return AddAdvance::Fail(err),
    };
    let models = if dialog.preview_models.is_empty() {
        match blora_catalog::resolve_models(&entry, dialog.format, &dialog.api_key, &base) {
            Ok(models) => models,
            Err(err) => return AddAdvance::Fail(format!("拉取模型失败：{err}")),
        }
    } else {
        dialog.preview_models.clone()
    };
    if models.is_empty()
        && matches!(
            dialog.format,
            blora_catalog::MessageFormat::Openai | blora_catalog::MessageFormat::Responses
        )
    {
        return AddAdvance::Fail(
            "没有可保存的模型。请确认基址（通常以 /v1 结尾）和密钥。".to_owned(),
        );
    }
    entry.models = models.clone();
    let saved = blora_catalog::SavedProvider {
        id,
        name,
        api_key: dialog.api_key.clone(),
        base_url: base,
        format: dialog.format,
        models,
    };
    if let Err(err) = blora_catalog::save_provider(saved.clone()) {
        return AddAdvance::Fail(err.to_string());
    }
    AddAdvance::Saved(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_entry(id: &str) -> blora_catalog::CatalogEntry {
        blora_catalog::CatalogEntry {
            id: id.to_owned(),
            name: id.to_owned(),
            api: None,
            env: Vec::new(),
            npm: None,
            models: Vec::new(),
        }
    }

    #[test]
    fn catalog_result_updates_loading_error_and_selection() {
        let mut dialog = open_add_provider_dialog();
        dialog.selected = 10;
        dialog.loading = true;
        apply_catalog_result(
            Some(&mut dialog),
            vec![catalog_entry("provider")],
            Some("offline".to_owned()),
        );
        assert_eq!(dialog.catalog.len(), 1);
        assert_eq!(dialog.selected, 1);
        assert_eq!(dialog.error.as_deref(), Some("offline"));
        assert!(!dialog.loading);

        dialog.loading = true;
        apply_catalog_result(Some(&mut dialog), vec![catalog_entry("fresh")], None);
        assert_eq!(dialog.catalog[0].id, "fresh");
        assert_eq!(dialog.error, None);
        assert!(!dialog.loading);

        apply_catalog_result(None, vec![catalog_entry("ignored")], None);
        assert_eq!(dialog.catalog.len(), 1);
    }
}
