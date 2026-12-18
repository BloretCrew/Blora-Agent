// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::error::{GithubError, Result};
use crate::event::ParsedEvent;
use crate::git::{self, Repo, Snapshot};
use crate::http::Http;
use crate::prompt;

use crate::api::GithubApi;

use super::branch::PreparedBranch;
use super::context::Loaded;
use super::{AgentDriver, AgentRequest, Config, token_of};

pub(super) fn preserve_edits<H: Http, R: Repo, A: AgentDriver>(
    api: &GithubApi<'_, H>,
    repo: &R,
    agent: &A,
    config: &Config,
    baseline: &Snapshot,
    after: &Snapshot,
    prepared: &PreparedBranch,
    loaded: &Loaded,
    event: &ParsedEvent,
    reply: &str,
) -> Result<(String, bool, Option<u64>)> {
    if after.branch != prepared.branch || after.branch == "HEAD" {
        eprintln!(
            "当前分支是 {}，与准备好的 {} 不同，不代为推送。",
            after.branch, prepared.branch
        );
        return Ok((String::new(), false, None));
    }
    let title = loaded
        .issue
        .as_ref()
        .map(|issue| issue.title.clone())
        .or_else(|| loaded.pull.as_ref().map(|pull| pull.title.clone()))
        .unwrap_or_default();
    if after.dirty {
        let subject = summarize(agent, config, reply, event.number, &title);
        let coauthor = event.actor.as_deref().filter(|_| !event.is_schedule());
        if !repo.commit_changes(&subject, coauthor)? {
            return Ok((String::new(), false, None));
        }
    } else if after.head == baseline.head {
        return Ok((String::new(), false, None));
    }
    let branch = repo.snapshot()?.branch;
    if git::refuse_default_push(
        &branch,
        &prepared.remote,
        &event.full_name(),
        &loaded.default_branch,
    ) {
        return Ok((
            format!("当前分支 {branch} 是默认分支，没有推送。"),
            false,
            None,
        ));
    }
    if let Err(err) = repo.push(
        &config.git_host,
        &prepared.remote,
        &branch,
        token_of(config)?,
    ) {
        let stat = repo.diff_stat().unwrap_or_default();
        return Err(GithubError::new(format!("改动没有推送：{err}\n\n{stat}")));
    }
    let pr_number = if let Some(number) = prepared.existing_pr {
        Some(number)
    } else if prepared.remote == event.full_name() {
        let base = if loaded.default_branch.is_empty() {
            "main"
        } else {
            loaded.default_branch.as_str()
        };
        let title = if title.trim().is_empty() {
            if let Some(number) = event.number {
                format!("Blora: 处理 #{number}")
            } else if event.is_schedule() {
                "Blora: 定时任务改动".to_string()
            } else {
                "Blora: 自动任务改动".to_string()
            }
        } else {
            title.clone()
        };
        let body = if reply.trim().is_empty() {
            "由 Blora Agent 自动创建的 Pull Request。"
        } else {
            reply
        };
        if let Some(existing) = api.find_pull_request(&event.owner, &event.repo, &branch, base)? {
            api.update_pull_request(&event.owner, &event.repo, existing, &title, body)?;
            Some(existing)
        } else {
            Some(api.create_pull_request(&event.owner, &event.repo, &title, &branch, base, body)?)
        }
    } else {
        None
    };
    let message = if let Some(number) = pr_number {
        format!("改动已推送到 `{branch}`，并创建或更新 Pull Request #{number}。")
    } else {
        format!("改动已推送到 `{branch}`。")
    };
    Ok((message, true, pr_number))
}

fn summarize<A: AgentDriver>(
    agent: &A,
    config: &Config,
    reply: &str,
    number: Option<u64>,
    title: &str,
) -> String {
    let clipped: String = reply.chars().take(4_000).collect();
    let prompt = format!("用不超过 60 个字符概括下面的工作，只输出这一句：\n\n{clipped}");
    let summary = agent
        .run(&AgentRequest {
            workspace: &config.workspace,
            title: "GitHub 提交说明",
            prompt: &prompt,
            permission: "plan",
            provider: &config.provider,
            model: &config.model,
            max_turns: 1,
            read_only: true,
        })
        .ok()
        .map(|response| prompt::one_line(&response.text, 72))
        .filter(|line| line != "blora");
    summary.unwrap_or_else(|| prompt::fallback_subject(number, title))
}
