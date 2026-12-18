// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::api::GithubApi;
use crate::context::ReactionSite;
use crate::error::Result;
use crate::event::ParsedEvent;
use crate::http::Http;
use crate::prompt;

const MAX_ANNOTATION: usize = 60_000;

pub(super) fn ensure_permission<H: Http>(
    api: &GithubApi<'_, H>,
    event: &ParsedEvent,
) -> Result<Option<String>> {
    if event.is_schedule() {
        return Ok(None);
    }
    let Some(actor) = event.actor.as_deref() else {
        return Ok(Some("这个事件没有触发者，无法确认写权限。".to_string()));
    };
    let level = api.permission(&event.owner, &event.repo, actor)?;
    if level == "admin" || level == "write" {
        return Ok(None);
    }
    Ok(Some(format!("{actor} 对仓库没有写权限，已拒绝执行。")))
}

pub(super) fn watch_reaction<'a, H: Http>(
    api: &'a GithubApi<'a, H>,
    event: &ParsedEvent,
) -> Option<Eyes<'a, H>> {
    if event.is_repo_automation() && event.number.is_none() {
        return None;
    }
    let site = event.reaction_site()?;
    let id = api.add_eyes(&event.owner, &event.repo, &site).ok()?;
    Some(Eyes {
        api,
        owner: event.owner.clone(),
        repo: event.repo.clone(),
        site,
        id,
    })
}

pub(super) fn publish<H: Http>(
    api: &GithubApi<'_, H>,
    event: &ParsedEvent,
    token: &str,
    body: &str,
) {
    let Some(number) = event.number else {
        return;
    };
    let body = prompt::redact(body, token);
    if let Err(err) = api.comment(&event.owner, &event.repo, number, &body) {
        eprintln!(
            "评论没有发到 GitHub：{}",
            prompt::redact(&err.message, token)
        );
        append_step_summary(&format!(
            "Blora 评论发布失败，以下是未能发布的正文：\n\n{body}"
        ));
    } else if body.contains("Pull Request:") {
        append_step_summary(&format!("Blora 本次运行结果：\n\n{body}"));
    }
}

fn append_step_summary(content: &str) {
    let Some(summary) = std::env::var_os("GITHUB_STEP_SUMMARY") else {
        return;
    };
    let excerpt: String = content
        .chars()
        .rev()
        .take(MAX_ANNOTATION)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(summary)
        .and_then(|mut file| {
            use std::io::Write;
            writeln!(file, "{excerpt}")
        });
}

pub(super) struct Eyes<'a, H: Http> {
    api: &'a GithubApi<'a, H>,
    owner: String,
    repo: String,
    site: ReactionSite,
    id: u64,
}

impl<H: Http> Drop for Eyes<'_, H> {
    fn drop(&mut self) {
        let _ = self
            .api
            .delete_reaction(&self.owner, &self.repo, &self.site, self.id);
    }
}
