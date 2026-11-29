// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Provider catalog choices and provider-dialog state transitions.

use crate::right_panel;
use crate::view;
use blora_runtime::Runtime;
use blora_types::{Result, SessionId};

/// Built-in list is Bloret PassPort plus any saved vendors. Extra vendors
/// come from the add-provider wizard.
pub(super) fn provider_options(
    provider_override: &str,
    logged_in: bool,
) -> Vec<view::ProviderOption> {
    let override_id = provider_override.trim().to_owned();
    let current = |id: &str| {
        if override_id.is_empty() {
            id.eq_ignore_ascii_case("blora")
        } else {
            override_id.eq_ignore_ascii_case(id)
        }
    };
    let mut entries: Vec<view::ProviderOption> = vec![view::ProviderOption {
        id: "blora".to_owned(),
        display: "Bloret PassPort".to_owned(),
        hint: if logged_in {
            "默认 · 200 次/天".to_owned()
        } else {
            "未登录 · /login 或回车登录".to_owned()
        },
        available: logged_in,
        models: models_for_provider("blora"),
    }];
    for saved in blora_catalog::load_saved() {
        if saved.id.eq_ignore_ascii_case("crewrouter") {
            continue;
        }
        if entries
            .iter()
            .any(|option| option.id.eq_ignore_ascii_case(&saved.id))
        {
            continue;
        }
        // Use only persisted model data here; probing provider endpoints while
        // constructing this dialog would block the terminal UI thread.
        entries.push(view::ProviderOption {
            id: saved.id.clone(),
            display: saved.name.clone(),
            hint: saved.format.label().to_owned(),
            available: !saved.api_key.is_empty(),
            models: saved
                .models
                .into_iter()
                .map(|model| view::ModelOption {
                    id: model.id,
                    display: model.name,
                    hint: String::new(),

                    selectable: true,

                    team_id: None,

                    provider_id: None,

                    price_hint: String::new(),

                    performance_hint: String::new(),

                    description: String::new(),

                    starred: false,

                    model: None,
                })
                .collect(),
        });
    }
    let crewrouter_connection = blora_crewrouter::load_connection();
    if let Ok(Some(connection)) = crewrouter_connection.as_ref() {
        // Do not synchronously fetch the remote model library here. This
        // function runs while constructing the modal on the UI thread.
        entries.push(view::ProviderOption {
            id: "crewrouter".to_owned(),
            display: "CrewRouter".to_owned(),
            hint: format!("{} · 已连接", connection.base_url),
            available: true,
            models: Vec::new(),
        });
    } else {
        let hint = match crewrouter_connection {
            Err(error) => format!("CrewRouter 配置不可用：{error}"),
            _ => "配置实例 URL 和 API Key".to_owned(),
        };
        entries.push(view::ProviderOption {
            id: "crewrouter".to_owned(),
            display: "连接 CrewRouter…".to_owned(),
            hint,
            available: false,
            models: Vec::new(),
        });
    }
    entries.push(view::ProviderOption {
        id: blora_catalog::ADD_PROVIDER_ID.to_owned(),
        display: "+ 添加供应商".to_owned(),
        hint: "从 models.dev 接入".to_owned(),
        available: true,
        models: Vec::new(),
    });
    entries
        .into_iter()
        .map(|mut option| {
            if current(&option.id) {
                option.hint = format!("当前 · {}", option.hint);
            }
            option
        })
        .collect()
}

pub(super) fn models_for_provider(id: &str) -> Vec<view::ModelOption> {
    let catalog_id = if id.is_empty() { "openai" } else { id };
    let from_catalog = blora_catalog::cached_catalog()
        .into_iter()
        .find(|entry| entry.id.eq_ignore_ascii_case(catalog_id))
        .map(|entry| {
            entry
                .models
                .into_iter()
                .map(|model| view::ModelOption {
                    id: model.id,
                    display: model.name,
                    hint: String::new(),

                    selectable: true,

                    team_id: None,

                    provider_id: None,

                    price_hint: String::new(),

                    performance_hint: String::new(),

                    description: String::new(),

                    starred: false,

                    model: None,
                })
                .collect::<Vec<_>>()
        })
        .filter(|models: &Vec<_>| !models.is_empty());
    if let Some(models) = from_catalog {
        return models;
    }
    match catalog_id {
        "blora" => vec![view::ModelOption {
            id: blora_model::PASSPORT_MODEL_NAME.to_owned(),
            display: blora_model::PASSPORT_PROVIDER_DISPLAY_NAME.to_owned(),
            hint: String::new(),

            selectable: true,

            team_id: None,

            provider_id: None,

            price_hint: String::new(),

            performance_hint: String::new(),

            description: String::new(),

            starred: false,

            model: None,
        }],
        "anthropic" => vec![view::ModelOption {
            id: "claude-3-5-sonnet-latest".to_owned(),
            display: "claude-3-5-sonnet-latest".to_owned(),
            hint: String::new(),

            selectable: true,

            team_id: None,

            provider_id: None,

            price_hint: String::new(),

            performance_hint: String::new(),

            description: String::new(),

            starred: false,

            model: None,
        }],
        "gemini" => vec![view::ModelOption {
            id: "gemini-2.0-flash".to_owned(),
            display: "gemini-2.0-flash".to_owned(),
            hint: String::new(),

            selectable: true,

            team_id: None,

            provider_id: None,

            price_hint: String::new(),

            performance_hint: String::new(),

            description: String::new(),

            starred: false,

            model: None,
        }],
        _ => vec![
            view::ModelOption {
                id: "gpt-4o".to_owned(),
                display: "gpt-4o".to_owned(),
                hint: String::new(),

                selectable: true,

                team_id: None,

                provider_id: None,

                price_hint: String::new(),

                performance_hint: String::new(),

                description: String::new(),

                starred: false,

                model: None,
            },
            view::ModelOption {
                id: "gpt-4o-mini".to_owned(),
                display: "gpt-4o-mini".to_owned(),
                hint: String::new(),

                selectable: true,

                team_id: None,

                provider_id: None,

                price_hint: String::new(),

                performance_hint: String::new(),

                description: String::new(),

                starred: false,

                model: None,
            },
        ],
    }
}

pub(super) fn open_provider_dialog(
    provider_override: &str,
    model_override: &str,
    logged_in: bool,
) -> view::ProviderDialog {
    let options = provider_options(provider_override, logged_in);
    let selected = options
        .iter()
        .position(|option| {
            if provider_override.is_empty() {
                option.id.eq_ignore_ascii_case("blora")
            } else {
                option.id.eq_ignore_ascii_case(provider_override)
            }
        })
        .or_else(|| {
            options
                .iter()
                .position(|option| option.id != blora_catalog::ADD_PROVIDER_ID)
        })
        .unwrap_or(0);
    let model_selected = options
        .get(selected)
        .map(|option| {
            option
                .models
                .iter()
                .position(|model| model.id == model_override)
                .unwrap_or(0)
        })
        .unwrap_or(0);
    view::ProviderDialog {
        crew_library: None,
        crew_team_selected: 0,
        crew_provider_selected: 0,
        crew_model_selected: 0,
        crew_nav: view::CrewNav::Teams,
        crew_filter: String::new(),
        options,
        selected,
        search: String::new(),
        search_cursor: 0,
        loading: false,
        error: None,
        pane: view::ProviderPane::Providers,
        model_selected,
        confirmation: None,
        fullscreen: false,
        minimized: false,
    }
}

pub(super) fn commit_owned_provider_dialog(
    panel: &mut right_panel::RightPanel,
    dialog: &mut view::ProviderDialog,
    provider: &mut String,
    model: &mut String,
    runtime: &Runtime,
    main: Option<&SessionId>,
) -> Option<String> {
    match panel.control_owner.clone() {
        right_panel::ControlOwner::Main => {
            commit_provider_dialog(dialog, provider, model, runtime, main)
        }
        right_panel::ControlOwner::Side(id) => {
            let chat = panel.chat.as_mut().filter(|chat| chat.id == id)?;
            let (old_model, old_provider) = chat.route().unwrap_or((model, provider));
            let mut side_model = old_model.to_owned();
            let mut side_provider = old_provider.to_owned();
            let status = commit_provider_dialog(
                dialog,
                &mut side_provider,
                &mut side_model,
                runtime,
                Some(&id),
            )?;
            chat.set_route(side_model, side_provider);
            Some(status)
        }
    }
}

pub(super) fn commit_provider_dialog(
    dialog: &mut view::ProviderDialog,
    provider_override: &mut String,
    model_override: &mut String,
    runtime: &Runtime,
    session_id: Option<&SessionId>,
) -> Option<String> {
    if dialog.confirmation.is_some() {
        return Some("请先完成 CrewRouter 模型切换确认".to_owned());
    }
    let option = dialog.current()?;
    if option.id == "crewrouter" && blora_crewrouter::load_connection().ok().flatten().is_none() {
        return None;
    }
    if option.id == blora_catalog::ADD_PROVIDER_ID {
        return None;
    }
    if !option.available {
        return None;
    }
    if option.id == "crewrouter" {
        let selected_tree_model = dialog
            .filtered_crew_models()
            .nth(dialog.crew_model_selected);
        if selected_tree_model.is_some_and(|model| !model.provider_enabled || model.is_hidden)
            || (dialog.crew_nav == view::CrewNav::Models && selected_tree_model.is_none())
        {
            return Some("没有可用的匹配模型".to_owned());
        }
        let model_id = selected_tree_model
            .map(|m| m.model_id.clone())
            .or_else(|| {
                option
                    .models
                    .get(dialog.model_selected)
                    .map(|m| m.id.clone())
            })?;
        let connection = match blora_crewrouter::load_connection().ok().flatten() {
            Some(connection) => connection,
            None => return Some("请先连接 CrewRouter".to_owned()),
        };
        let client = blora_crewrouter::Client::new(connection.clone());
        let keys = match client.list_keys() {
            Ok(keys) => keys,
            Err(error) => {
                return Some(format!(
                    "无法读取 CrewRouter API Key（需 keys.read）：{error}"
                ));
            }
        };
        let oauth_key_id = connection
            .oauth
            .as_ref()
            .and_then(|o| o.api_key_id.as_deref());
        let key = keys
            .iter()
            .find(|key| {
                key.is_owner
                    && (connection.key_id.as_deref() == Some(key.id.as_str())
                        || oauth_key_id == Some(key.id.as_str()))
            })
            .or_else(|| {
                keys.iter().find(|key| {
                    key.is_owner && key.key_value.as_deref() == Some(connection.api_key.as_str())
                })
            });
        let Some(key) = key else {
            return Some("当前 CrewRouter 凭据无法确定可管理的本人 Key；请使用具备 keys.read/keys.write 权限的 Key".to_owned());
        };
        let direct_key_match = key.key_value.as_deref() == Some(connection.api_key.as_str());
        let oauth_scoped = oauth_key_id == Some(key.id.as_str());
        let harness_scoped = !direct_key_match
            && !oauth_scoped
            && connection.key_id.as_deref() == Some(key.id.as_str());
        if !direct_key_match && !oauth_scoped && !harness_scoped {
            return Some(
                "当前 CrewRouter Key 无法安全绑定到本人 API Key；请用本人 Key 重新连接".to_owned(),
            );
        }
        if harness_scoped {
            dialog.confirmation = Some(view::RoutingConfirmation {
                model_id: model_id.clone(),
                queue: Vec::new(),
                key_name: key.name.clone(),
                key_id: key.id.clone(),
                harness: Some("deepseek_harness".to_owned()),
            });
        } else if oauth_scoped {
            dialog.confirmation = Some(view::RoutingConfirmation {
                model_id: model_id.clone(),
                queue: Vec::new(),
                key_name: key.name.clone(),
                key_id: key.id.clone(),
                harness: None,
            });
        } else {
            let mut queue = key.model_ids.clone();
            if queue.is_empty() {
                if let Some(current) = &key.current_model_id {
                    queue.push(current.clone());
                }
            }
            queue.retain(|item| item != &model_id);
            queue.insert(0, model_id.clone());
            queue.truncate(10);
            dialog.confirmation = Some(view::RoutingConfirmation {
                model_id,
                queue,
                key_name: key.name.clone(),
                key_id: key.id.clone(),
                harness: None,
            });
        }
        return Some(format!("请确认 CrewRouter Key「{}」路由队列变更", key.name));
    }
    *provider_override = option.id.clone();
    if let Some(model) = option.models.get(dialog.model_selected) {
        *model_override = model.id.clone();
    }
    if let Some(session_id) = session_id {
        if let Err(err) =
            runtime.set_session_routing(session_id, option.id.clone(), model_override.clone())
        {
            return Some(err.to_string());
        }
    }
    Some(if model_override.is_empty() {
        format!("provider={}", option.display)
    } else {
        format!("provider={}  model={model_override}", option.display)
    })
}

pub(super) fn usable_passport_token(
    runtime: &Runtime,
    user: &blora_storage::UserRecord,
) -> Result<Option<String>> {
    let Some(access_token) = user
        .passport_app_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return Ok(None);
    };
    let refresh_soon = user
        .passport_token_expires_at
        .is_some_and(|expires| expires <= chrono::Utc::now() + chrono::Duration::minutes(2));
    if !refresh_soon {
        return Ok(Some(access_token.to_owned()));
    }
    let Some(refresh_token) = user
        .passport_refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return Ok(None);
    };
    let config = blora_auth::PassportConfig::from_env()
        .map_err(|err| blora_types::BloraError::Other(err.to_string()))?;
    match config.refresh_access_token(refresh_token) {
        Ok(refreshed) => {
            let expires_at = refreshed
                .expires_in
                .map(|seconds| chrono::Utc::now() + chrono::Duration::seconds(seconds as i64));
            runtime.refresh_passport_token(
                user.passport_username.as_deref().unwrap_or_default(),
                &refreshed.access_token,
                refreshed.refresh_token.as_deref(),
                expires_at,
            )?;
            Ok(Some(refreshed.access_token))
        }
        Err(err) => Err(blora_types::BloraError::Other(format!(
            "PassPort 令牌刷新失败：{err}"
        ))),
    }
}

pub(crate) fn passport_login_required(provider: &str, user_token: Option<&str>) -> bool {
    let provider = provider.trim();
    let uses_passport = provider.is_empty()
        || matches!(
            provider.to_ascii_lowercase().as_str(),
            "blora" | "passport" | "bloret-passport" | "bloret passport"
        );
    uses_passport && !user_token.is_some_and(|token| !token.trim().is_empty())
}
