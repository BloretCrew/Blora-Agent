// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::{Path, PathBuf};

use clap::Subcommand;

use blora_github::{
    AgentDriver, AgentRequest, AgentResponse, AuthConfig, CommandRepo, Config, DEFAULT_MENTIONS,
    GithubApi, Status, TokenCache, UreqHttp, WorkflowOptions, execute, install_instructions_for,
    install_workflow,
};
use blora_runtime::{CancelToken, PermissionMode, RunOptions, Runtime, RuntimeConfig};
use blora_session::TranscriptItem;

#[derive(Debug, Subcommand)]
pub(crate) enum GithubCommands {
    /// Write `.github/workflows/blora.yml` into the workspace.
    Install {
        /// Replace an existing workflow file.
        #[arg(long)]
        force: bool,
        /// Provider written into the workflow. Empty keeps the runner environment.
        #[arg(long)]
        provider: Option<String>,
        /// Model written into the workflow.
        #[arg(long)]
        model: Option<String>,
        /// Workflow permissions: auto, acceptEdits, default, plan, or bypassPermissions.
        #[arg(long, default_value = "auto")]
        permission: String,
        /// Comma-separated trigger phrases.
        #[arg(long, default_value = blora_github::DEFAULT_MENTIONS)]
        mentions: String,
        /// Generate a workflow that uses GitHub Actions OIDC token exchange.
        #[arg(long)]
        use_oidc: bool,
        /// OIDC token-exchange endpoint written into the workflow.
        #[arg(long)]
        oidc_exchange_url: Option<String>,
        /// OIDC audience written into the workflow.
        #[arg(long)]
        oidc_audience: Option<String>,
        /// Use the workflow's GITHUB_TOKEN instead of exchanging OIDC.
        #[arg(long)]
        use_github_token: bool,
        /// GitHub App ID written into the workflow through BLORA_GITHUB_APP_ID.
        #[arg(long)]
        app_id: Option<String>,
        /// GitHub App private-key secret name written into the workflow.
        #[arg(long)]
        app_private_key_secret: Option<String>,
        /// Authenticate to CrewRouter model gateway with GitHub Actions OIDC
        /// instead of BLORA_API_KEY, using the given CrewRouter base URL.
        #[arg(long, value_name = "URL")]
        crewrouter_oidc: Option<String>,
    },
    /// Handle one GitHub event. Used by the GitHub Action.
    Run {
        /// Event JSON. Defaults to `GITHUB_EVENT_PATH`.
        #[arg(long)]
        event: Option<PathBuf>,
        /// GitHub token. Defaults to `BLORA_GITHUB_TOKEN` or `GITHUB_TOKEN`.
        #[arg(long)]
        token: Option<String>,
        /// Print the prompt and do not call the model or push.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show the resolved GitHub auth source and workflow presence.
    Doctor {
        /// Repository in owner/name form. Defaults to GITHUB_REPOSITORY.
        #[arg(long)]
        repository: Option<String>,
    },
}

pub(super) fn dispatch(
    command: GithubCommands,
    home: Option<&Path>,
    workspace: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        GithubCommands::Install {
            force,
            provider,
            model,
            permission,
            mentions,
            use_oidc,
            oidc_exchange_url,
            oidc_audience,
            use_github_token,
            app_id,
            app_private_key_secret,
            crewrouter_oidc,
        } => {
            let workspace = workspace.unwrap_or(std::env::current_dir()?);
            install(
                &workspace,
                force,
                provider,
                model,
                permission,
                mentions,
                use_oidc,
                oidc_exchange_url,
                oidc_audience,
                use_github_token,
                app_id,
                app_private_key_secret,
                crewrouter_oidc,
            )
        }
        GithubCommands::Run {
            event,
            token,
            dry_run,
        } => run(event, token, dry_run, workspace, home),
        GithubCommands::Doctor { repository } => doctor(home, workspace, repository),
    }
}
use blora_storage::CreateSession;
use blora_types::{Mode, SessionId};

pub fn install(
    workspace: &Path,
    force: bool,
    provider: Option<String>,
    model: Option<String>,
    permission: String,
    mentions: String,
    use_oidc: bool,
    oidc_exchange_url: Option<String>,
    oidc_audience: Option<String>,
    use_github_token: bool,
    app_id: Option<String>,
    app_private_key_secret: Option<String>,
    crewrouter_oidc: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    crate::startup::parse_permission(&permission)?;
    let crewrouter_oidc_base = match crewrouter_oidc {
        Some(url) if !url.trim().is_empty() => {
            blora_crewrouter::normalize_base_url(url.trim()).map_err(|err| err.to_string())?
        }
        _ => String::new(),
    };
    let opts = WorkflowOptions {
        provider: provider.unwrap_or_default(),
        model: model.unwrap_or_default(),
        permission,
        mentions: blora_github_mentions(&mentions),
        action_ref: "main".into(),
        use_oidc,
        oidc_exchange_url: oidc_exchange_url.unwrap_or_default(),
        oidc_audience: oidc_audience.unwrap_or_else(|| "blora-agent".into()),
        use_github_token,
        app_id: app_id.unwrap_or_default(),
        app_private_key_secret: app_private_key_secret.unwrap_or_default(),
        crewrouter_oidc_base,
    };
    let path = install_workflow(workspace, &opts, force)?;
    println!("{}", install_instructions_for(&opts, &path));
    Ok(())
}

pub fn run(
    event: Option<PathBuf>,
    token: Option<String>,
    dry_run: bool,
    workspace: Option<PathBuf>,
    home: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace.unwrap_or(std::env::current_dir()?);
    let event_path = event
        .or_else(|| std::env::var("GITHUB_EVENT_PATH").ok().map(PathBuf::from))
        .ok_or("找不到 GitHub 事件。Actions 会提供 GITHUB_EVENT_PATH，本地试跑请传入 --event。")?;
    let raw = std::fs::read_to_string(&event_path)
        .map_err(|err| format!("无法读取 {}：{err}", event_path.display()))?;
    let event_json: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| format!("GitHub 事件不是 JSON：{err}"))?;
    let permission = env_nonempty("BLORA_GITHUB_PERMISSION")
        .unwrap_or_else(|| PermissionMode::default().as_str().to_owned());
    crate::startup::parse_permission(&permission)?;
    let max_turns = env_nonempty("BLORA_GITHUB_MAX_TURNS")
        .as_deref()
        .map(str::parse::<u32>)
        .transpose()
        .map_err(|_| "BLORA_GITHUB_MAX_TURNS 必须是正整数".to_string())?
        .unwrap_or(24);
    let token = token.or_else(|| env_nonempty("BLORA_GITHUB_TOKEN"));
    let attachment_dir = std::env::var_os("RUNNER_TEMP")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("blora-attachments");
    let session_export_path =
        std::env::var_os("RUNNER_TEMP").map(|dir| PathBuf::from(dir).join("blora-session.json"));
    let mut config = Config::new(event_json);
    config.event_name = env_nonempty("GITHUB_EVENT_NAME");
    config.repository = env_nonempty("GITHUB_REPOSITORY");
    config.actor = env_nonempty("GITHUB_ACTOR");
    config.run_id = env_nonempty("GITHUB_RUN_ID").unwrap_or_else(|| "local".into());
    config.delivery_id =
        env_nonempty("GITHUB_DELIVERY_ID").or_else(|| env_nonempty("GITHUB_EVENT_DELIVERY_ID"));
    config.ignored_bots = env_nonempty("BLORA_IGNORE_BOTS")
        .map(|raw| blora_github_mentions(&raw))
        .unwrap_or_else(|| vec!["blora-agent[bot]".into()]);
    config.token = token;
    config.mentions = blora_github_mentions(
        env_nonempty("MENTIONS")
            .as_deref()
            .unwrap_or(DEFAULT_MENTIONS),
    );
    config.prompt_override = env_nonempty("PROMPT");
    config.permission = permission;
    config.provider = env_nonempty("BLORA_PROVIDER").unwrap_or_default();
    config.model = env_nonempty("BLORA_MODEL").unwrap_or_default();
    config.crewrouter_oidc_base = env_nonempty("BLORA_CREWROUTER_OIDC_BASE").unwrap_or_default();
    if !config.crewrouter_oidc_base.is_empty() && config.provider.is_empty() {
        config.provider = "crewrouter".into();
    }
    config.max_turns = max_turns;
    config.dry_run = dry_run;
    config.attachment_dir = attachment_dir;
    config.session_export_path = session_export_path;
    config.workspace = workspace.clone();
    config.now = chrono::Utc::now();

    let auth = AuthConfig::from_env();
    config.api_base = auth.api_base.clone();
    config.git_host = auth.git_host.clone();
    if config.token.is_none() && !config.dry_run {
        if let Some(repository) = config.repository.as_deref() {
            let cache = TokenCache::new();
            let resolved = cache.resolve(&auth, &UreqHttp, repository)?;
            config.token = Some(resolved.token);
            config.api_base = resolved.api_base;
            config.git_host = resolved.git_host;
        }
    }

    let child_env = credential_env(&config)?;
    let mut runtime_config = RuntimeConfig::legacy();
    runtime_config.child_env = child_env;
    let runtime = Runtime::with_config(super::open_store(home)?, runtime_config);

    let report = execute(
        &config,
        &UreqHttp,
        &CommandRepo::new(&workspace),
        &RuntimeAgent { runtime: &runtime },
    )?;
    match report.status {
        Status::Failed => Err(report.detail.into()),
        Status::DryRun => {
            println!("{}", report.prompt);
            Ok(())
        }
        Status::Skipped | Status::Completed => {
            println!("{}", report.detail);
            Ok(())
        }
    }
}

pub fn doctor(
    _home: Option<&Path>,
    workspace: Option<PathBuf>,
    repository: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let repository = repository
        .or_else(|| env_nonempty("GITHUB_REPOSITORY"))
        .ok_or("需要 --repository owner/name，或设置 GITHUB_REPOSITORY。")?;
    let auth = AuthConfig::from_env();
    let cache = TokenCache::new();
    let resolved = cache.resolve(&auth, &UreqHttp, &repository)?;
    let workspace = workspace.unwrap_or(std::env::current_dir()?);
    let workflow = workspace.join(".github/workflows/blora.yml");
    let token_details = describe_token(&resolved.token);
    let repository_check = match repository.split_once('/') {
        Some((owner, repo)) if !owner.is_empty() && !repo.is_empty() && !repo.contains('/') => {
            let api = GithubApi::new(&UreqHttp, &resolved.token, &resolved.api_base);
            let repository = api.repository(owner, repo)?;
            let name = repository
                .get("full_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let actor_check = env_nonempty("GITHUB_ACTOR").map_or_else(
                || "no GITHUB_ACTOR check".to_owned(),
                |actor| match api.permission(owner, repo, &actor) {
                    Ok(permission) if permission == "write" || permission == "admin" => {
                        format!("{actor}: {permission}")
                    }
                    Ok(permission) => format!("{actor}: {permission} (write permission required)"),
                    Err(error) => format!("{actor}: check unavailable ({error})"),
                },
            );
            format!("readable as {name} ({actor_check})")
        }
        _ => "repository name must be owner/name".into(),
    };
    println!("GitHub repository: {repository}");
    println!("Authentication: {}", resolved.source.label());
    println!("API base: {}", resolved.api_base);
    println!("Git host: {}", resolved.git_host);
    println!("Token: {token_details}");
    if let Some(expires_at) = resolved.expires_at {
        println!("Token expires at: {expires_at}");
    }
    println!("Repository check: {repository_check}");
    println!(
        "Workflow: {}",
        if workflow.exists() {
            format!("found ({})", workflow.display())
        } else {
            format!(
                "missing ({}); run `blora github install`",
                workflow.display()
            )
        }
    );
    Ok(())
}

fn describe_token(token: &str) -> String {
    if token.starts_with("ghs_") {
        "present (GitHub App installation token)".into()
    } else if token.starts_with("ghp_") || token.starts_with("github_pat_") {
        "present (GitHub personal access token)".into()
    } else if token.starts_with("gho_") {
        "present (GitHub OAuth token)".into()
    } else if token.starts_with("ghu_") {
        "present (GitHub user-to-server token)".into()
    } else {
        "present".into()
    }
}

fn blora_github_mentions(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn credential_env(
    config: &Config,
) -> Result<std::collections::BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let Some(token) = config.token.as_deref().filter(|token| !token.is_empty()) else {
        return Ok(std::collections::BTreeMap::new());
    };
    let dir = std::env::var_os("RUNNER_TEMP")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&dir).map_err(|err| format!("无法创建临时凭证目录：{err}"))?;
    let token_path = dir.join("blora-git-token");
    let askpass_path = dir.join("blora-git-askpass.sh");
    std::fs::write(&token_path, token).map_err(|err| format!("无法写入临时 Git 凭证：{err}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|err| format!("无法保护临时 Git 凭证权限：{err}"))?;
    }
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  *sername*) printf '%s\\n' x-access-token ;;\n  *) cat \"{}\" ;;\nesac\n",
        token_path.display()
    );
    std::fs::write(&askpass_path, script).map_err(|err| format!("无法写入 Git askpass：{err}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&askpass_path, std::fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("无法保护 Git askpass 权限：{err}"))?;
    }
    let mut env = std::collections::BTreeMap::new();
    env.insert("GH_TOKEN".into(), token.to_string());
    env.insert("GITHUB_TOKEN".into(), token.to_string());
    env.insert("GIT_ASKPASS".into(), askpass_path.display().to_string());
    env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
    Ok(env)
}

struct RuntimeAgent<'a> {
    runtime: &'a Runtime,
}

impl AgentDriver for RuntimeAgent<'_> {
    fn run(&self, request: &AgentRequest<'_>) -> Result<AgentResponse, blora_github::GithubError> {
        let permission = PermissionMode::parse(request.permission).ok_or_else(|| {
            blora_github::GithubError::new(format!("无法识别的权限模式：{}", request.permission))
        })?;
        let session_id = self
            .runtime
            .create_session(CreateSession {
                title: Some(request.title.to_string()),
                workspace_path: request.workspace.display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .map_err(|err| blora_github::GithubError::new(err.to_string()))?;
        self.runtime
            .run(
                &session_id,
                request.prompt,
                &CancelToken::new(),
                &RunOptions {
                    model: request.model.to_string(),
                    auto_approve: permission.auto_approve(),
                    interactive: false,
                    can_ask: false,
                    max_turns: request.max_turns.max(1),
                    provider: request.provider.to_string(),
                    read_only: request.read_only,
                    worktree: false,
                    passport_user_token: None,
                    permission: Some(permission),
                    attachments: Vec::new(),
                    output_schema: None,
                    tool_allowlist: None,
                    tool_denylist: std::collections::BTreeSet::new(),
                    model_token_limits: Default::default(),
                    recap: None,
                    internal: false,
                },
            )
            .map_err(|err| blora_github::GithubError::new(err.to_string()))?;
        let projection = self
            .runtime
            .show_session(&session_id)
            .map_err(|err| blora_github::GithubError::new(err.to_string()))?;
        let text = projection
            .transcript
            .iter()
            .rev()
            .find_map(|item| match item {
                TranscriptItem::Assistant { text, .. } if !text.trim().is_empty() => {
                    Some(text.clone())
                }
                _ => None,
            })
            .unwrap_or_default();
        Ok(AgentResponse {
            session_id: session_id.to_string(),
            text,
        })
    }

    fn export(&self, session_id: &str, path: &Path) -> Result<(), blora_github::GithubError> {
        let id = SessionId::parse(session_id)
            .map_err(|err| blora_github::GithubError::new(err.to_string()))?;
        let value = self
            .runtime
            .export_session(&id)
            .map_err(|err| blora_github::GithubError::new(err.to_string()))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| blora_github::GithubError::new(format!("导出会话失败：{err}")))?;
        }
        let body = serde_json::to_string_pretty(&value)
            .map_err(|err| blora_github::GithubError::new(format!("导出会话失败：{err}")))?;
        std::fs::write(path, body)
            .map_err(|err| blora_github::GithubError::new(format!("导出会话失败：{err}")))?;
        Ok(())
    }
}
