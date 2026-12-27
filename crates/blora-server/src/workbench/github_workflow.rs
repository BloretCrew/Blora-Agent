// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! GitHub Actions workflow configuration endpoints (shared by Web and TUI).

use super::*;
use blora_github::{WorkflowOptions, install_instructions_for, install_workflow, render_workflow};
use std::path::Path;

pub(super) const WORKFLOW_RELATIVE_PATH: &str = ".github/workflows/blora.yml";

#[derive(Default, Deserialize)]
pub(super) struct WorkflowQuery {
    #[serde(default)]
    session: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct WorkflowBody {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    crewrouter_base_url: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    permission: String,
    #[serde(default)]
    mentions: String,
    #[serde(default)]
    force: bool,
}

fn reject_control(value: &str, label: &str) -> Result<(), ApiError> {
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err(ApiError(format!("{label} 不能包含换行或控制字符")));
    }
    Ok(())
}

fn build_options(body: &WorkflowBody) -> Result<WorkflowOptions, ApiError> {
    for (value, label) in [
        (&body.crewrouter_base_url, "CrewRouter 地址"),
        (&body.provider, "供应商"),
        (&body.model, "模型"),
        (&body.permission, "权限模式"),
        (&body.mentions, "触发词"),
    ] {
        reject_control(value, label)?;
    }
    let permission = body.permission.trim();
    let permission = if permission.is_empty() {
        "auto"
    } else {
        permission
    };
    if !matches!(permission, "auto" | "acceptEdits" | "default" | "plan") {
        return Err(ApiError(
            "权限模式仅支持 auto、acceptEdits、default 或 plan".to_owned(),
        ));
    }
    let mentions = blora_github_mentions(&body.mentions);
    if mentions.is_empty() {
        return Err(ApiError("至少保留一个触发词".to_owned()));
    }
    let mut options = WorkflowOptions {
        model: body.model.trim().to_owned(),
        permission: permission.to_owned(),
        mentions,
        ..WorkflowOptions::default()
    };
    match body.mode.trim() {
        "crewrouter-oidc" => {
            let raw_base = body.crewrouter_base_url.trim();
            let raw_base = if raw_base.is_empty() {
                "https://crewrouter.com"
            } else {
                raw_base
            };
            let url = blora_crewrouter::normalize_base_url(raw_base)
                .map_err(|error| ApiError(error.to_string()))?;
            options.crewrouter_oidc_base = url;
            options.provider = "crewrouter".into();
        }
        "" | "api-key" => {
            options.provider = body.provider.trim().to_owned();
        }
        other => {
            return Err(ApiError(format!(
                "未知的鉴权方式 {other}（支持 crewrouter-oidc 或 api-key）"
            )));
        }
    }
    Ok(options)
}

fn blora_github_mentions(raw: &str) -> Vec<String> {
    let raw = if raw.trim().is_empty() {
        blora_github::DEFAULT_MENTIONS
    } else {
        raw
    };
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn quoted_field(yaml: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    for line in yaml.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            let value = rest.trim();
            if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
                let inner = &value[1..value.len() - 1];
                return Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"));
            }
            return Some(value.to_owned());
        }
    }
    None
}

fn plain_field(yaml: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    yaml.lines().map(str::trim).find_map(|line| {
        line.strip_prefix(&prefix)
            .map(|rest| rest.trim().to_owned())
    })
}

#[derive(Serialize)]
pub(super) struct WorkflowConfigView {
    mode: String,
    crewrouter_base_url: String,
    provider: String,
    model: String,
    permission: String,
    mentions: String,
}

fn config_from_yaml(yaml: &str, fallback_url: &str) -> WorkflowConfigView {
    let oidc_base = quoted_field(yaml, "BLORA_CREWROUTER_OIDC_BASE")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let provider = quoted_field(yaml, "BLORA_PROVIDER").unwrap_or_default();
    let model = quoted_field(yaml, "BLORA_MODEL").unwrap_or_default();
    let permission = plain_field(yaml, "permission").unwrap_or_else(|| "auto".into());
    let mentions = quoted_field(yaml, "mentions")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| blora_github::DEFAULT_MENTIONS.to_owned());
    let mode = if !oidc_base.is_empty() {
        "crewrouter-oidc"
    } else {
        "api-key"
    };
    WorkflowConfigView {
        mode: mode.to_owned(),
        crewrouter_base_url: if oidc_base.is_empty() {
            fallback_url.to_owned()
        } else {
            oidc_base
        },
        provider,
        model,
        permission,
        mentions,
    }
}

fn default_config(fallback_url: &str) -> WorkflowConfigView {
    WorkflowConfigView {
        mode: if fallback_url.is_empty() {
            "api-key".into()
        } else {
            "crewrouter-oidc".into()
        },
        crewrouter_base_url: fallback_url.to_owned(),
        provider: String::new(),
        model: String::new(),
        permission: "auto".into(),
        mentions: blora_github::DEFAULT_MENTIONS.to_owned(),
    }
}

fn read_existing(workspace: &Path) -> Result<Option<String>, ApiError> {
    let target = validate_write_target(workspace, WORKFLOW_RELATIVE_PATH)?;
    if !target.exists() {
        return Ok(None);
    }
    if !target.is_file() {
        return Err(ApiError(format!("{WORKFLOW_RELATIVE_PATH} 不是普通文件")));
    }
    std::fs::read_to_string(&target)
        .map(Some)
        .map_err(|error| ApiError(format!("读取工作流文件失败：{error}")))
}

pub(super) async fn get_workflow(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<WorkflowQuery>,
) -> Result<Json<Value>, ApiError> {
    let workspace = query_workspace(&state, &headers, query.session.as_deref())?;
    blocking(move || {
        let existing = read_existing(&workspace)?;
        let crewrouter_base = blora_crewrouter::load_connection()
            .ok()
            .flatten()
            .map(|connection| connection.base_url)
            .unwrap_or_default();
        let config = match &existing {
            Some(yaml) => config_from_yaml(yaml, &crewrouter_base),
            None => default_config(&crewrouter_base),
        };
        let git_repo = workspace.join(".git").exists();
        Ok(Json(json!({
            "exists": existing.is_some(),
            "path": WORKFLOW_RELATIVE_PATH,
            "yaml": existing,
            "config": config,
            "crewrouter_base_url": crewrouter_base,
            "git_repo": git_repo,
        })))
    })
    .await
}

pub(super) async fn preview_workflow(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<WorkflowQuery>,
    Json(body): Json<WorkflowBody>,
) -> Result<Json<Value>, ApiError> {
    let _ = query_workspace(&state, &headers, query.session.as_deref())?;
    blocking(move || {
        let options = build_options(&body)?;
        Ok(Json(json!({
            "path": WORKFLOW_RELATIVE_PATH,
            "yaml": render_workflow(&options),
            "instructions": install_instructions_for(&options, Path::new(WORKFLOW_RELATIVE_PATH)),
        })))
    })
    .await
}

pub(super) async fn save_workflow(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<WorkflowQuery>,
    Json(body): Json<WorkflowBody>,
) -> Result<Json<Value>, ApiError> {
    let workspace = query_workspace(&state, &headers, query.session.as_deref())?;
    blocking(move || {
        let options = build_options(&body)?;
        let yaml = render_workflow(&options);
        let instructions = install_instructions_for(&options, Path::new(WORKFLOW_RELATIVE_PATH));
        match install_workflow(&workspace, &options, body.force) {
            Ok(_) => Ok(Json(json!({
                "written": true,
                "exists": true,
                "path": WORKFLOW_RELATIVE_PATH,
                "yaml": yaml,
                "instructions": instructions,
            }))),
            Err(error) if error.message.contains("已存在") => {
                Err(ApiError::conflict(error.message))
            }
            Err(error) => Err(ApiError(error.message)),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_body() -> WorkflowBody {
        WorkflowBody {
            mode: "api-key".into(),
            crewrouter_base_url: String::new(),
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            permission: "auto".into(),
            mentions: String::new(),
            force: false,
        }
    }

    #[test]
    fn build_options_validates_and_normalizes_modes() {
        let options = build_options(&base_body()).unwrap();
        assert_eq!(options.provider, "openai");
        assert_eq!(options.model, "gpt-4o-mini");
        assert!(options.crewrouter_oidc_base.is_empty());
        assert_eq!(options.mentions, vec!["/blora", "/ba", "@blora"]);

        let mut oidc = base_body();
        oidc.mode = "crewrouter-oidc".into();
        oidc.crewrouter_base_url = "https://router.example.com/".into();
        let options = build_options(&oidc).unwrap();
        assert_eq!(options.crewrouter_oidc_base, "https://router.example.com");
        assert_eq!(options.provider, "crewrouter");

        oidc.crewrouter_base_url = "http://public.example.com".into();
        assert!(build_options(&oidc).is_err(), "public http URL rejected");

        let mut bad = base_body();
        bad.permission = "yolo".into();
        assert!(build_options(&bad).is_err());
        bad = base_body();
        bad.model = "gpt\n4".into();
        assert!(build_options(&bad).is_err());
    }

    #[test]
    fn rendered_workflow_round_trips_into_config_view() {
        let mut oidc = base_body();
        oidc.mode = "crewrouter-oidc".into();
        oidc.crewrouter_base_url = "https://router.example.com".into();
        let yaml = render_workflow(&build_options(&oidc).unwrap());
        let view = config_from_yaml(&yaml, "");
        assert_eq!(view.mode, "crewrouter-oidc");
        assert_eq!(view.crewrouter_base_url, "https://router.example.com");
        assert_eq!(view.permission, "auto");
        assert_eq!(view.mentions, "/blora,/ba,@blora");

        let yaml = render_workflow(&build_options(&base_body()).unwrap());
        let view = config_from_yaml(&yaml, "https://fallback.example.com");
        assert_eq!(view.mode, "api-key");
        assert_eq!(view.provider, "openai");
        assert_eq!(view.model, "gpt-4o-mini");
        assert_eq!(view.crewrouter_base_url, "https://fallback.example.com");
    }
}
