// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::{Path, PathBuf};

use clap::Subcommand;

use blora_github::{
    AgentDriver, AgentRequest, AgentResponse, AuthConfig, CommandRepo, Config, DEFAULT_MENTIONS,
    GithubApi, Status, TokenCache, UreqHttp, WorkflowOptions, execute, install_instructions_for,
    install_workflow, install_workflow_at,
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
    /// 一次浏览器授权：绑定仓库到你的 CrewRouter API Key 并生成工作流。
    Setup {
        /// CrewRouter 地址。默认使用本地已登录的 CrewRouter 地址。
        #[arg(long, value_name = "URL")]
        server: Option<String>,
        /// GitHub 仓库（owner/repo）。默认从当前工作区的 git origin 推断。
        #[arg(long)]
        repository: Option<String>,
        /// 写入工作流文件的路径。
        #[arg(long, default_value = ".github/workflows/blora.yml")]
        workflow_path: String,
        /// 覆盖已存在的工作流文件。
        #[arg(long)]
        force: bool,
        /// 写入工作流的供应商（可选）。
        #[arg(long)]
        provider: Option<String>,
        /// 写入工作流的模型（可选）。
        #[arg(long)]
        model: Option<String>,
        /// 工作流权限：auto、acceptEdits、default、plan 或 bypassPermissions。
        #[arg(long, default_value = "auto")]
        permission: String,
        /// 逗号分隔的触发词。
        #[arg(long, default_value = blora_github::DEFAULT_MENTIONS)]
        mentions: String,
        /// 账户未关联 GitHub 登录时，用于创建绑定的 GitHub 用户名。
        #[arg(long)]
        github_username: Option<String>,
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
        GithubCommands::Setup {
            server,
            repository,
            workflow_path,
            force,
            provider,
            model,
            permission,
            mentions,
            github_username,
        } => {
            let workspace = workspace.unwrap_or(std::env::current_dir()?);
            setup(
                &workspace,
                server,
                repository,
                workflow_path,
                force,
                provider,
                model,
                permission,
                mentions,
                github_username,
            )
        }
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

#[allow(clippy::too_many_arguments)]
pub fn setup(
    workspace: &Path,
    server: Option<String>,
    repository: Option<String>,
    workflow_path: String,
    force: bool,
    provider: Option<String>,
    model: Option<String>,
    permission: String,
    mentions: String,
    github_username: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    crate::startup::parse_permission(&permission)?;
    let base = resolve_crewrouter_base(server)?;
    let repository = match repository {
        Some(raw) => normalize_repository(&raw)
            .ok_or_else(|| format!("仓库格式无效：{raw}（需要 owner/repo）"))?,
        None => detect_repository(workspace)?,
    };
    let workflow_path = normalize_workflow_path(&workflow_path)?;
    let target = workspace.join(&workflow_path);
    if target.exists() && !force {
        return Err(format!(
            "工作流已存在：{}。加上 --force 才会覆盖。",
            target.display()
        )
        .into());
    }

    let device = blora_crewrouter::request_device_code_with_client(
        &base,
        blora_crewrouter::GITHUB_ACTIONS_CLIENT_ID,
        blora_crewrouter::GITHUB_ACTIONS_SETUP_SCOPE,
    )
    .map_err(|error| format!("申请设备码失败：{error}"))?;
    let verification = blora_crewrouter::verification_url_with_params(
        &device,
        &[
            ("gh_repo", repository.as_str()),
            ("gh_workflow", workflow_path.as_str()),
        ],
    );
    println!("请在浏览器打开以下链接，登录 CrewRouter 并确认仓库与 API Key：");
    println!("  {verification}");
    println!(
        "用户码：{}（也可以打开 {} 手动输入）",
        device.user_code, device.verification_uri
    );
    println!("等待浏览器确认…（Ctrl+C 取消）");

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let credential = blora_crewrouter::poll_until_authorized_with_client(
        &base,
        &device,
        blora_crewrouter::GITHUB_ACTIONS_CLIENT_ID,
        &cancel,
    )
    .map_err(|error| format!("设备授权失败：{error}"))?;

    // The token from this device flow only carries the binding scopes; never
    // overwrite the user's full CrewRouter login configuration with it.
    let mut server_enabled = None;
    let mut binding = None;
    match blora_crewrouter::fetch_github_actions_bindings(&base, &credential.access_token) {
        Ok(status) => {
            server_enabled = Some(status.server_enabled);
            binding = status
                .bindings
                .into_iter()
                .find(|item| item.repository.eq_ignore_ascii_case(&repository));
            if !status.server_enabled {
                eprintln!("提示：管理员尚未开启 GitHub Actions OIDC 开关，开启后评论才会生效。");
            }
        }
        Err(error) => {
            eprintln!("提示：未能读取仓库绑定状态（{error}），将尝试直接创建绑定。");
        }
    }
    let binding = match binding {
        Some(binding) => binding,
        None => blora_crewrouter::create_github_actions_binding(
            &base,
            &credential.access_token,
            &repository,
            &workflow_path,
            credential.api_key_id.as_deref(),
            github_username.as_deref(),
        )
        .map_err(|error| format!("创建仓库绑定失败：{error}"))?,
    };

    let opts = WorkflowOptions {
        provider: provider.unwrap_or_default(),
        model: model.unwrap_or_default(),
        permission,
        mentions: blora_github_mentions(&mentions),
        action_ref: "main".into(),
        use_oidc: false,
        oidc_exchange_url: String::new(),
        oidc_audience: "blora-agent".into(),
        use_github_token: false,
        app_id: String::new(),
        app_private_key_secret: String::new(),
        crewrouter_oidc_base: base.clone(),
    };
    let path = install_workflow_at(workspace, &opts, &workflow_path, force)?;
    let actor = if binding.github_login.trim().is_empty() {
        "你本人".to_owned()
    } else {
        format!("@{}", binding.github_login.trim())
    };
    let key = if binding.key_name.trim().is_empty() {
        binding
            .api_key_id
            .map(|id| format!("API Key #{id}"))
            .unwrap_or_else(|| "已绑定的 API Key".to_owned())
    } else {
        match binding.api_key_id {
            Some(id) => format!("{}（#{id}）", binding.key_name.trim()),
            None => binding.key_name.trim().to_owned(),
        }
    };
    println!("已绑定仓库  {repository} → {key}（GitHub {actor}）");
    println!("已写入 {}", path.display());
    println!();
    println!("下一步：");
    println!("1. 提交并推送 {workflow_path}：");
    println!(
        "   git add {workflow_path} && git commit -m \"Add Blora GitHub workflow\" && git push"
    );
    println!(
        "2. 用有写权限的账号在 Issue 或 Pull Request 的 Conversation 评论区评论，例如：/blora 总结这个问题"
    );
    println!("只有 {actor} 在该仓库的评论会使用你的 Key 计费；其他人的评论不会消耗你的额度。");
    if server_enabled == Some(false) {
        println!(
            "提醒：请管理员在 CrewRouter 管理后台「系统设置 → 认证 → GitHub Actions OIDC」开启开关。"
        );
    }
    Ok(())
}

fn resolve_crewrouter_base(server: Option<String>) -> Result<String, Box<dyn std::error::Error>> {
    let raw = server
        .filter(|value| !value.trim().is_empty())
        .or_else(|| env_nonempty("BLORA_CREWROUTER_OIDC_BASE"))
        .or_else(|| {
            blora_crewrouter::load_connection()
                .ok()
                .flatten()
                .map(|connection| connection.base_url)
        })
        .ok_or(
            "未找到 CrewRouter 地址：请先运行 `blora connect login`，或用 --server 指定地址。",
        )?;
    blora_crewrouter::normalize_base_url(&raw)
        .map_err(|error| format!("CrewRouter 地址无效：{error}").into())
}

fn detect_repository(workspace: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["remote", "get-url", "origin"])
        .output()
        .map_err(|error| format!("无法运行 git 获取 origin：{error}"))?;
    if !output.status.success() {
        return Err("未找到 git origin，请用 --repository owner/repo 指定仓库。".into());
    }
    let url = String::from_utf8_lossy(&output.stdout);
    let url = url.trim();
    parse_github_repository(url).ok_or_else(|| {
        format!("无法从 origin 推断 GitHub 仓库：{url}；请用 --repository owner/repo 指定。").into()
    })
}

fn parse_github_repository(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let path = trimmed
        .strip_prefix("git@github.com:")
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
        .or_else(|| trimmed.strip_prefix("https://github.com/"))
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("github.com/"))
        .unwrap_or(trimmed);
    normalize_repository(path.trim_end_matches(".git"))
}

fn normalize_repository(raw: &str) -> Option<String> {
    let cleaned = raw.trim().trim_end_matches('/').trim_end_matches(".git");
    let mut parts = cleaned.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let valid = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    };
    (valid(owner) && valid(repo)).then(|| format!("{owner}/{repo}"))
}

fn normalize_workflow_path(raw: &str) -> Result<String, Box<dyn std::error::Error>> {
    let cleaned = raw.trim().trim_start_matches('/');
    let valid = cleaned
        .strip_prefix(".github/workflows/")
        .is_some_and(|rest| {
            !rest.is_empty()
                && (rest.ends_with(".yml") || rest.ends_with(".yaml"))
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        });
    if !valid {
        return Err(
            format!("工作流路径无效：{raw}（必须形如 .github/workflows/blora.yml）").into(),
        );
    }
    Ok(cleaned.to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_origin_variants() {
        assert_eq!(
            parse_github_repository("git@github.com:acme/app.git").as_deref(),
            Some("acme/app")
        );
        assert_eq!(
            parse_github_repository("https://github.com/acme/app.git").as_deref(),
            Some("acme/app")
        );
        assert_eq!(
            parse_github_repository("ssh://git@github.com/acme/app").as_deref(),
            Some("acme/app")
        );
        assert_eq!(
            parse_github_repository("acme/app").as_deref(),
            Some("acme/app")
        );
        assert_eq!(parse_github_repository("git@gitlab.com:acme/app.git"), None);
        assert_eq!(parse_github_repository("https://github.com/acme"), None);
    }

    #[test]
    fn validates_workflow_path() {
        assert_eq!(
            normalize_workflow_path(".github/workflows/blora.yml").unwrap(),
            ".github/workflows/blora.yml"
        );
        assert_eq!(
            normalize_workflow_path("/.github/workflows/blora.yaml").unwrap(),
            ".github/workflows/blora.yaml"
        );
        assert!(normalize_workflow_path("blora.yml").is_err());
        assert!(normalize_workflow_path(".github/workflows/../evil.yml").is_err());
        assert!(normalize_workflow_path(".github/workflows/sub/blora.yml").is_err());
    }
}

#[cfg(test)]
mod setup_flow_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buffer.len() >= end + 4 + length {
                            break;
                        }
                    } else if buffer.len() > 64 * 1024 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buffer).into_owned()
    }

    fn reply_json(stream: &mut std::net::TcpStream, body: &str) {
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
    }

    #[test]
    fn setup_completes_device_flow_binding_and_workflow_generation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let base = format!("http://{address}");
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let server_seen = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                let first_line = request.lines().next().unwrap_or("").to_owned();
                server_seen.lock().unwrap().push(request.clone());
                if first_line.starts_with("POST /oauth/device/code ") {
                    reply_json(
                        &mut stream,
                        r#"{"device_code":"dev_gh","user_code":"GH12-3456","verification_uri":"http://example/oauth/device","verification_uri_complete":"http://example/oauth/device?user_code=GH12-3456","expires_in":60,"interval":1}"#,
                    );
                } else if first_line.starts_with("POST /oauth/token ") {
                    reply_json(
                        &mut stream,
                        r#"{"access_token":"crh_gh","token_type":"Bearer","expires_in":900,"scope":"gateway:invoke github_actions:manage","api_key_id":42}"#,
                    );
                } else if first_line.starts_with("GET /api/user/github-actions-bindings ") {
                    reply_json(
                        &mut stream,
                        r#"{"serverEnabled":true,"bindings":[],"allowedRepositories":[],"crewrouterBaseUrl":"http://example","oidcAudience":"http://example/oauth/github-actions"}"#,
                    );
                } else if first_line.starts_with("POST /api/user/github-actions-bindings ") {
                    reply_json(
                        &mut stream,
                        r#"{"binding":{"id":9,"repository":"acme/app","githubLogin":"octocat","apiKeyId":42,"keyName":"My Key","workflowPath":".github/workflows/blora.yml"},"bindings":[]}"#,
                    );
                } else {
                    panic!("unexpected request: {request}");
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        setup(
            dir.path(),
            Some(base.clone()),
            Some("acme/app".into()),
            ".github/workflows/blora.yml".into(),
            false,
            None,
            None,
            "auto".into(),
            blora_github::DEFAULT_MENTIONS.into(),
            None,
        )
        .unwrap();
        server.join().unwrap();

        let workflow =
            std::fs::read_to_string(dir.path().join(".github/workflows/blora.yml")).unwrap();
        assert!(workflow.contains(&format!("BLORA_CREWROUTER_OIDC_BASE: \"{base}\"")));
        assert!(workflow.contains("BLORA_PROVIDER: \"crewrouter\""));
        assert!(workflow.contains("id-token: write"));
        assert!(!workflow.contains("secrets.BLORA_API_KEY"));

        let requests = seen.lock().unwrap().clone();
        assert!(
            requests[0].starts_with("POST /oauth/device/code "),
            "{}",
            requests[0]
        );
        assert!(requests[0].contains("client_id=blora-github-actions"));
        assert!(requests[0].contains("scope=gateway%3Ainvoke%20github_actions%3Amanage"));
        assert!(
            requests[1].starts_with("POST /oauth/token "),
            "{}",
            requests[1]
        );
        assert!(requests[1].contains("client_id=blora-github-actions"));
        assert!(requests[2].starts_with("GET /api/user/github-actions-bindings "));
        assert!(
            requests[2]
                .to_ascii_lowercase()
                .contains("authorization: bearer crh_gh")
        );
        assert!(requests[3].starts_with("POST /api/user/github-actions-bindings "));
        assert!(requests[3].contains("\"repository\":\"acme/app\""));
        assert!(requests[3].contains("\"apiKeyId\":42"));
    }

    #[test]
    fn setup_refuses_existing_workflow_before_requesting_device_code() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(".github/workflows/blora.yml");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "existing").unwrap();
        let error = setup(
            dir.path(),
            Some("http://127.0.0.1:1".into()),
            Some("acme/app".into()),
            ".github/workflows/blora.yml".into(),
            false,
            None,
            None,
            "auto".into(),
            blora_github::DEFAULT_MENTIONS.into(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("工作流已存在"), "{error}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "existing");
    }
}
