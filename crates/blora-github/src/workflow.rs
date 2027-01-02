// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::{Path, PathBuf};

use crate::error::{GithubError, Result};
use crate::mention::{self, DEFAULT_MENTIONS};

#[derive(Clone, Debug)]
pub struct WorkflowOptions {
    pub provider: String,
    pub model: String,
    pub permission: String,
    pub mentions: Vec<String>,
    pub action_ref: String,
    /// Generate an Actions OIDC workflow that exchanges a short-lived
    /// GitHub OIDC assertion for an installation token.
    pub use_oidc: bool,
    pub oidc_exchange_url: String,
    pub oidc_audience: String,
    pub use_github_token: bool,
    pub app_id: String,
    pub app_private_key_secret: String,
    /// CrewRouter base URL for GitHub Actions OIDC model authentication.
    /// When set, the workflow exchanges short-lived OIDC tokens instead of
    /// reading `secrets.BLORA_API_KEY`.
    pub crewrouter_oidc_base: String,
}

impl Default for WorkflowOptions {
    fn default() -> Self {
        Self {
            provider: String::new(),
            model: String::new(),
            permission: "auto".into(),
            mentions: mention::parse_mention_list(DEFAULT_MENTIONS),
            action_ref: "main".into(),
            use_oidc: false,
            oidc_exchange_url: String::new(),
            oidc_audience: "blora-agent".into(),
            use_github_token: false,
            app_id: String::new(),
            app_private_key_secret: String::new(),
            crewrouter_oidc_base: String::new(),
        }
    }
}

#[must_use]
pub fn render_workflow(opts: &WorkflowOptions) -> String {
    let mentions = if opts.mentions.is_empty() {
        mention::parse_mention_list(DEFAULT_MENTIONS)
    } else {
        opts.mentions.clone()
    };
    let mut needles = Vec::new();
    for mention in &mentions {
        for variant in variants(mention) {
            if variant.contains('\'') || variant.contains('\n') {
                continue;
            }
            if !needles.iter().any(|existing: &String| existing == &variant) {
                needles.push(variant);
            }
        }
    }
    let condition = needles
        .iter()
        .map(|needle| format!("contains(github.event.comment.body, '{needle}')"))
        .collect::<Vec<_>>()
        .join(" ||\n      ");
    let mention_value = mentions.join(",");
    let permission = if opts.permission.trim().is_empty() {
        "auto"
    } else {
        opts.permission.trim()
    };
    let action_ref = if opts.action_ref.trim().is_empty() {
        "main"
    } else {
        opts.action_ref.trim()
    };
    let crewrouter_oidc_base = opts.crewrouter_oidc_base.trim();
    let crewrouter_oidc = !crewrouter_oidc_base.is_empty();
    let mut extra_env = String::new();
    if !opts.provider.trim().is_empty() {
        extra_env.push_str(&format!(
            "\n          BLORA_PROVIDER: \"{}\"",
            yaml_quote(opts.provider.trim())
        ));
    } else if crewrouter_oidc {
        extra_env.push_str("\n          BLORA_PROVIDER: \"crewrouter\"");
    }
    if crewrouter_oidc {
        extra_env.push_str(&format!(
            "\n          BLORA_CREWROUTER_OIDC_BASE: \"{}\"",
            yaml_quote(crewrouter_oidc_base)
        ));
    }
    if !opts.model.trim().is_empty() {
        extra_env.push_str(&format!(
            "\n          BLORA_MODEL: \"{}\"",
            yaml_quote(opts.model.trim())
        ));
    }
    let mut permissions =
        String::from("      contents: write\n      issues: write\n      pull-requests: write");
    if (opts.use_oidc && !opts.use_github_token) || crewrouter_oidc {
        permissions.push_str("\n      id-token: write");
    }
    let uses_exchange = !opts.use_github_token
        && (!opts.app_id.trim().is_empty()
            || !opts.app_private_key_secret.trim().is_empty()
            || opts.use_oidc);
    let mut action_env = String::new();
    if opts.use_github_token || !uses_exchange {
        action_env.push_str("\n          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}");
    }
    if !opts.use_github_token {
        if !opts.app_id.trim().is_empty() {
            extra_env.push_str(&format!(
                "\n          BLORA_GITHUB_APP_ID: \"{}\"",
                yaml_quote(opts.app_id.trim())
            ));
        }
        let private_key_secret = opts.app_private_key_secret.trim();
        if !private_key_secret.is_empty() {
            extra_env.push_str(&format!(
                "\n          BLORA_GITHUB_APP_PRIVATE_KEY: ${{{{ secrets.{private_key_secret} }}}}"
            ));
        }
    }
    if opts.use_oidc && !opts.use_github_token {
        if !opts.oidc_exchange_url.trim().is_empty() {
            extra_env.push_str(&format!(
                "\n          BLORA_GITHUB_OIDC_EXCHANGE_URL: \"{}\"",
                yaml_quote(opts.oidc_exchange_url.trim())
            ));
        }
        if !opts.oidc_audience.trim().is_empty() {
            extra_env.push_str(&format!(
                "\n          BLORA_GITHUB_OIDC_AUDIENCE: \"{}\"",
                yaml_quote(opts.oidc_audience.trim())
            ));
        }
    }
    if opts.use_github_token {
        extra_env.push_str("\n          BLORA_GITHUB_USE_GITHUB_TOKEN: \"1\"");
    }
    let api_key_env = if crewrouter_oidc {
        String::new()
    } else {
        "          BLORA_API_KEY: ${{ secrets.BLORA_API_KEY }}\n".to_string()
    };
    format!(
        r#"name: blora

on:
  issue_comment:
    types: [created]
  pull_request_review_comment:
    types: [created]

concurrency:
  group: blora-${{{{ github.repository }}}}-${{{{ github.event.issue.number || github.event.pull_request.number || github.event.schedule || github.workflow || github.run_id }}}}
  cancel-in-progress: false

jobs:
  blora:
    if: |
      {condition}
    runs-on: ubuntu-latest
    timeout-minutes: 30
    permissions:
{permissions}
    steps:
      - name: Checkout repository
        uses: actions/checkout@v4
        with:
          fetch-depth: 1
          persist-credentials: false

      - name: Run Blora Agent
        uses: bloret-crew/blora-agent/github@{action_ref}
        env:
{api_key_env}          BLORA_NETWORK: "1"{action_env}{extra_env}
        with:
          mentions: "{mention_quoted}"
          permission: {permission}
"#,
        mention_quoted = yaml_quote(&mention_value),
    )
}

pub fn install_workflow(workspace: &Path, opts: &WorkflowOptions, force: bool) -> Result<PathBuf> {
    install_workflow_at(workspace, opts, ".github/workflows/blora.yml", force)
}

pub fn install_workflow_at(
    workspace: &Path,
    opts: &WorkflowOptions,
    relative_path: &str,
    force: bool,
) -> Result<PathBuf> {
    let relative = relative_path.trim().trim_start_matches('/');
    if relative.is_empty()
        || relative.contains("..")
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == ".")
    {
        return Err(GithubError::new(format!("工作流路径无效：{relative_path}")));
    }
    let path = workspace.join(relative);
    if path.exists() && !force {
        return Err(GithubError::new(format!(
            "工作流已存在：{}。加上 --force 才会覆盖。",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| GithubError::new(format!("无法创建目录：{err}")))?;
    }
    std::fs::write(&path, render_workflow(opts))
        .map_err(|err| GithubError::new(format!("无法写入工作流：{err}")))?;
    Ok(path)
}

#[must_use]
pub fn install_instructions(path: &Path) -> String {
    install_instructions_for(&WorkflowOptions::default(), path)
}

#[must_use]
pub fn install_instructions_for(opts: &WorkflowOptions, path: &Path) -> String {
    if !opts.crewrouter_oidc_base.trim().is_empty() {
        let base = opts.crewrouter_oidc_base.trim();
        return format!(
            "已写入 {}\n\n下一步：\n1. 提交并推送 .github/workflows/blora.yml（无需添加 BLORA_API_KEY secret，使用 GitHub Actions OIDC 向 CrewRouter 换取短期 token）。\n2. 把本仓库绑定到你本人的 CrewRouter API Key：推荐运行 `blora github setup` 用一次浏览器授权完成；也可以登录 CrewRouter 控制台「安全设置 → GitHub Actions 模型绑定」添加。\n3. 管理员需在 CrewRouter 管理后台「系统设置 → 认证 → GitHub Actions OIDC」开启按用户绑定开关（旧版 config.json 的 githubActionsOidc 全局配置模式仍兼容，audience 为 {base}/oauth/github-actions）。\n4. 用有写权限的账号在 Issue 或 Pull Request 的 Conversation 评论区（issue_comment 事件）评论（注意：PR 的 Files 行内评论属于 pull_request_review_comment 事件，请在 Conversation 页评论）。例如：/blora 总结这个问题，或 @blora 修好登录失败。\n\n触发词默认是 /blora、/ba 和 @blora。只有你本人账号的评论会使用你绑定的 Key 计费；Blora 会先校验评论者写权限再换 token，并在运行中自动续期。",
            path.display()
        );
    }
    format!(
        "已写入 {}\n\n下一步：\n1. 提交并推送 .github/workflows/blora.yml\n2. 在仓库的 Actions secrets 里添加 BLORA_API_KEY。需要指定供应商时，重新运行 install 并加上 --provider 与 --model，或在仓库变量里设置 BLORA_PROVIDER 和 BLORA_MODEL。\n3. 用有写权限的账号在 Issue 或 Pull Request 里评论。例如：/blora 总结这个问题，或 @blora 修好登录失败。\n\n触发词默认是 /blora、/ba 和 @blora。评论里的要求决定 Blora 只回复，还是改代码并自动创建或更新 Pull Request。",
        path.display()
    )
}

fn variants(mention: &str) -> Vec<String> {
    let mut out = vec![
        mention.to_string(),
        mention.to_lowercase(),
        mention.to_uppercase(),
    ];
    if let Some(rest) = mention
        .strip_prefix('@')
        .or_else(|| mention.strip_prefix('/'))
    {
        let sigil = &mention[..mention.len() - rest.len()];
        let mut chars = rest.chars();
        if let Some(first) = chars.next() {
            out.push(format!(
                "{sigil}{}{}",
                first.to_uppercase(),
                chars.as_str().to_lowercase()
            ));
        }
    }
    out
}

fn yaml_quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_mentions_at_blora_and_does_not_schedule_itself() {
        let yaml = render_workflow(&WorkflowOptions::default());
        assert!(yaml.contains("@blora"));
        assert!(yaml.contains("/blora"));
        assert!(yaml.contains("/ba"));
        assert!(yaml.contains("contents: write"));
        assert!(yaml.contains("persist-credentials: false"));
        assert!(yaml.contains("BLORA_NETWORK"));
        assert!(!yaml.contains("\n  schedule:"));
        assert!(!yaml.contains("BLORA_PROVIDER"));
        assert!(yaml.contains("blora-${{ github.repository }}-${{ github.event.issue.number"));
        assert!(yaml.contains("github.workflow || github.run_id"));
        assert!(!yaml.contains("github.event.workflow"));
    }

    #[test]
    fn crewrouter_oidc_workflow_uses_id_token_and_omits_static_api_key_secret() {
        let opts = WorkflowOptions {
            crewrouter_oidc_base: "https://router.example.com".into(),
            ..WorkflowOptions::default()
        };
        let yaml = render_workflow(&opts);
        assert!(yaml.contains("id-token: write"));
        assert!(yaml.contains("contents: write"));
        assert!(yaml.contains("issues: write"));
        assert!(yaml.contains("pull-requests: write"));
        assert!(yaml.contains("BLORA_PROVIDER: \"crewrouter\""));
        assert!(yaml.contains("BLORA_CREWROUTER_OIDC_BASE: \"https://router.example.com\""));
        assert!(!yaml.contains("secrets.BLORA_API_KEY"));
        let instructions = install_instructions_for(&opts, Path::new("w.yml"));
        assert!(instructions.contains("issue_comment"));
        assert!(instructions.contains("无需添加 BLORA_API_KEY"));
    }

    #[test]
    fn install_workflow_at_supports_custom_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        let opts = WorkflowOptions {
            crewrouter_oidc_base: "https://router.example.com".into(),
            ..WorkflowOptions::default()
        };
        let path =
            install_workflow_at(dir.path(), &opts, ".github/workflows/custom.yml", false).unwrap();
        assert_eq!(path, dir.path().join(".github/workflows/custom.yml"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("BLORA_CREWROUTER_OIDC_BASE"));
        assert!(
            install_workflow_at(dir.path(), &opts, ".github/workflows/custom.yml", false).is_err()
        );
        assert!(install_workflow_at(dir.path(), &opts, "../escape.yml", true).is_err());
    }

    #[test]
    fn install_refuses_to_overwrite_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let opts = WorkflowOptions {
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            ..WorkflowOptions::default()
        };
        let path = install_workflow(dir.path(), &opts, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("BLORA_PROVIDER"));
        assert!(text.contains("gpt-4o-mini"));
        assert!(install_workflow(dir.path(), &opts, false).is_err());
        assert!(install_workflow(dir.path(), &opts, true).is_ok());
        let message = install_instructions(&path);
        assert!(message.contains("BLORA_API_KEY"));
        assert!(message.contains("@blora"));
    }

    #[test]
    fn oidc_workflow_requests_id_token_without_exposing_github_token() {
        let opts = WorkflowOptions {
            use_oidc: true,
            oidc_exchange_url: "https://blora.example.com/exchange_github_app_token".into(),
            oidc_audience: "blora-agent".into(),
            ..WorkflowOptions::default()
        };
        let yaml = render_workflow(&opts);
        assert!(yaml.contains("id-token: write"));
        assert!(yaml.contains("BLORA_GITHUB_OIDC_EXCHANGE_URL"));
        assert!(yaml.contains("BLORA_GITHUB_OIDC_AUDIENCE"));
        assert!(!yaml.contains("GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}"));
        let github_token = render_workflow(&WorkflowOptions {
            use_github_token: true,
            ..WorkflowOptions::default()
        });
        assert!(github_token.contains("GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}"));
        assert!(github_token.contains("BLORA_GITHUB_USE_GITHUB_TOKEN"));
        assert!(!github_token.contains("id-token: write"));
    }

    #[test]
    fn app_workflow_reads_private_key_from_a_secret() {
        let yaml = render_workflow(&WorkflowOptions {
            app_id: "12345".into(),
            app_private_key_secret: "BLORA_APP_PRIVATE_KEY".into(),
            ..WorkflowOptions::default()
        });
        assert!(yaml.contains("BLORA_GITHUB_APP_ID: \"12345\""));
        assert!(
            yaml.contains("BLORA_GITHUB_APP_PRIVATE_KEY: ${{ secrets.BLORA_APP_PRIVATE_KEY }}")
        );
        assert!(!yaml.contains("GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}"));
    }
}
